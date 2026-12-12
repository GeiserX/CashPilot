//! Synchronous owner review of account mappings in a trusted, upgraded SQLite copy.
//! Keep one workflow per review session. Only explicit confirmation can write.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use cashpilot_account_decisions as decisions;
pub use cashpilot_earnings::Figures;
use chrono::DateTime;
pub use decisions::{Caller, Clock, Scope};
use rusqlite::Connection;

/// Valid only in the list that issued it. Never persist this as an account identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RowHandle {
    list: u64,
    index: usize,
}

/// A single review in this process. Possession does not confer owner access.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Proposal(u64);

// Allocate independent generations even when two workflows open the same store.
// Stop issuing handles on exhaustion so an old command can never match by wraparound.
fn generation() -> Result<u64, Error> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| Error::Unavailable)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Server,
    Worker,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingGroup {
    pub group: usize,
    pub effective_date: String,
}

/// Dates are UTC calendar dates. Group numbers are for comparison within this list only.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub handle: RowHandle,
    pub platform: String,
    pub source: Source,
    pub legacy: bool,
    pub first_date: String,
    pub last_date: String,
    pub balance: f64,
    pub currency: String,
    pub retired: bool,
    pub group: Option<usize>,
    pub pending: Option<PendingGroup>,
}

/// Platform totals through today and the days whose figures would change.
#[derive(Clone, Debug, PartialEq)]
pub struct Preview {
    pub proposal: Proposal,
    pub selected: Vec<RowHandle>,
    pub scope: Scope,
    pub effective_date: String,
    pub before: Figures,
    pub after: Figures,
    pub changes: Vec<Change>,
}

/// Observed balances and daily gains for one affected UTC date.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub date: String,
    pub before: Figures,
    pub after: Figures,
}

/// Safe for display. SQLite diagnostics and private identifiers stay inside the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    OwnerRequired,
    StaleList,
    InvalidSelection,
    StaleProposal,
    NotApproved,
    Unavailable,
}

impl From<decisions::Error> for Error {
    fn from(error: decisions::Error) -> Self {
        match error {
            decisions::Error::OwnerRequired => Self::OwnerRequired,
            decisions::Error::InvalidSelection => Self::InvalidSelection,
            decisions::Error::StalePreview => Self::StaleProposal,
            decisions::Error::NotApproved => Self::NotApproved,
            _ => Self::Unavailable,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OwnerRequired => "owner required",
            Self::StaleList => "refresh the account list",
            Self::InvalidSelection => "select 1 to 256 distinct rows on one platform",
            Self::StaleProposal => "preview no longer valid",
            Self::NotApproved => "explicit approval required",
            Self::Unavailable => "account operation unavailable",
        })
    }
}

impl std::error::Error for Error {}

struct Listing {
    owner: Caller,
    generation: u64,
    accounts: Vec<decisions::Account>,
    pending: Option<(Proposal, decisions::Preview)>,
}

impl Listing {
    fn rows(&self) -> Vec<Row> {
        let mut groups = BTreeMap::new();
        let mut rows = Vec::with_capacity(self.accounts.len());
        for (index, account) in self.accounts.iter().enumerate() {
            let mut number = |id| {
                let next = groups.len() + 1;
                *groups.entry((&account.platform, id)).or_insert(next)
            };
            let group = account.canonical_id.as_ref().map(&mut number);
            let pending = account
                .pending_canonical_id
                .as_ref()
                .zip(account.pending_date.as_ref())
                .map(|(id, date)| PendingGroup {
                    group: number(id),
                    effective_date: date.clone(),
                });
            rows.push(Row {
                handle: RowHandle {
                    list: self.generation,
                    index,
                },
                platform: account.platform.clone(),
                // The upstream worker label can include a database key or registry prefix.
                source: if account.source_label == "Server" {
                    Source::Server
                } else {
                    Source::Worker
                },
                legacy: account.account_id.is_none(),
                first_date: account.first_date.clone(),
                last_date: account.last_date.clone(),
                balance: account.balance,
                currency: account.currency.clone(),
                retired: account.retired,
                group,
                pending,
            });
        }
        rows
    }

    fn resolve(&self, rows: &[RowHandle], scope: Scope) -> Result<decisions::Selection, Error> {
        if !(1..=256).contains(&rows.len()) {
            return Err(Error::InvalidSelection);
        }
        let mut ids = Vec::with_capacity(rows.len());
        for row in rows {
            if row.list != self.generation {
                return Err(Error::StaleList);
            }
            ids.push(self.accounts[row.index].id.clone());
        }
        // The decision service checks duplicates and platform membership.
        Ok(decisions::Selection { ids, scope })
    }
}

/// Owns the connection, current list and at most one review.
pub struct Workflow<C> {
    service: decisions::OwnedService<C>,
    listing: Option<Listing>,
}

impl<C: Clock> Workflow<C> {
    pub fn open(db: Connection, clock: C) -> Self {
        Self {
            service: decisions::OwnedService::open(db, clock),
            listing: None,
        }
    }

    /// Every refresh discards the previous handles and proposal, even if reading fails.
    pub fn list(&mut self, caller: Caller) -> Result<Vec<Row>, Error> {
        self.listing = None;
        let listing = Listing {
            owner: caller,
            generation: generation()?,
            accounts: self.service.accounts(caller)?,
            pending: None,
        };
        let rows = listing.rows();
        self.listing = Some(listing);
        Ok(rows)
    }

    fn check_owner(&mut self, caller: Caller) -> Result<(), Error> {
        if !matches!(caller, Caller::Owner(id) if id != 0)
            || self
                .listing
                .as_ref()
                .is_some_and(|list| list.owner != caller)
        {
            self.listing = None;
            return Err(Error::OwnerRequired);
        }
        Ok(())
    }

    /// Starting another review invalidates the previous proposal, including on failure.
    pub fn preview(
        &mut self,
        caller: Caller,
        rows: &[RowHandle],
        scope: Scope,
    ) -> Result<Preview, Error> {
        self.check_owner(caller)?;
        let list = self.listing.as_mut().ok_or(Error::StaleList)?;
        list.pending = None;
        let selection = list.resolve(rows, scope)?;
        let preview = self.service.preview(caller, &selection)?;
        // Catch visible changes since list(), including a re-bound registry entry.
        // The decision service checks the complete preview revision again at commit.
        let platform = &list.accounts[rows[0].index].platform;
        let fresh = self.service.accounts(caller)?;
        if !list
            .accounts
            .iter()
            .filter(|a| &a.platform == platform)
            .eq(fresh.iter().filter(|a| &a.platform == platform))
        {
            self.listing = None;
            return Err(Error::StaleList);
        }
        let proposal = Proposal(generation()?);
        let review = preview.review();
        let result = Preview {
            proposal,
            selected: rows.to_vec(),
            scope,
            effective_date: date(review.effective_day)?,
            before: review.before.clone(),
            after: review.after.clone(),
            changes: review
                .changes
                .iter()
                .map(|c| {
                    Ok(Change {
                        date: date(c.day)?,
                        before: c.before.clone(),
                        after: c.after.clone(),
                    })
                })
                .collect::<Result<_, Error>>()?,
        };
        list.pending = Some((proposal, preview));
        Ok(result)
    }

    fn take(&mut self, caller: Caller, proposal: Proposal) -> Result<decisions::Preview, Error> {
        self.check_owner(caller)?;
        self.listing
            .as_mut()
            .and_then(|list| list.pending.take_if(|(id, _)| *id == proposal))
            .map(|(_, preview)| preview)
            .ok_or(Error::StaleProposal)
    }

    /// Discard exactly this proposal. A delayed cancellation cannot cancel a newer review.
    pub fn cancel(&mut self, caller: Caller, proposal: Proposal) -> Result<(), Error> {
        self.take(caller, proposal)?;
        Ok(())
    }

    /// Consume the matching proposal on every attempt. An accepted attempt requires a relist.
    pub fn confirm(
        &mut self,
        caller: Caller,
        proposal: Proposal,
        accepted: bool,
    ) -> Result<(), Error> {
        let mut preview = self.take(caller, proposal)?;
        if !accepted {
            return Err(Error::NotApproved);
        }
        self.listing = None;
        let selection = preview.selection().clone();
        self.service
            .confirm(caller, &selection, &mut preview, accepted)?;
        Ok(())
    }
}

fn date(day: i64) -> Result<String, Error> {
    day.checked_mul(86_400)
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .map(|utc| utc.date_naive().to_string())
        .ok_or(Error::Unavailable)
}
