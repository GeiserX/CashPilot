//! Owner decisions for a trusted, upgraded server SQLite snapshot.
#![forbid(unsafe_code)]

mod storage;

use std::{borrow::BorrowMut, fmt, sync::Arc};

use cashpilot_account_history::load;
use cashpilot_earnings as earnings;
pub use earnings::{Review, Scope};
use rusqlite::{Connection, TransactionBehavior};

/// A trusted host supplies the principal separately from the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    Anonymous,
    Reader,
    Worker,
    Owner(u64),
}

impl Caller {
    fn owner(self) -> Result<u64, Error> {
        match self {
            Self::Owner(id) if id != 0 => Ok(id),
            _ => Err(Error::OwnerRequired),
        }
    }
}

/// Host clock in UTC Unix seconds. Confirm samples it after acquiring the write lock.
pub trait Clock {
    fn now(&self) -> i64;
}

impl<F: Fn() -> i64> Clock for F {
    fn now(&self) -> i64 {
        self()
    }
}

/// Registry key for one (platform, source, local account) triple.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StreamId(String);

impl StreamId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, PartialEq)]
pub struct Account {
    pub id: StreamId,
    pub platform: String,
    pub source_label: String,
    pub account_id: Option<String>,
    pub first_date: String,
    pub last_date: String,
    pub balance: f64,
    pub currency: String,
    pub retired: bool,
    pub canonical_id: Option<String>,
    pub pending_canonical_id: Option<String>,
    pub pending_date: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub ids: Vec<StreamId>,
    pub scope: Scope,
}

impl Selection {
    fn normalized(&self) -> Result<Self, Error> {
        if !(1..=256).contains(&self.ids.len()) {
            return Err(Error::InvalidSelection);
        }
        let mut selection = self.clone();
        selection.ids.sort();
        if selection.ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Error::InvalidSelection);
        }
        Ok(selection)
    }
}

/// Opaque in-process proposal. Only a successful commit consumes it.
pub struct Preview {
    issuer: Arc<()>,
    owner: u64,
    issued_at: i64,
    selection: Selection,
    platform: String,
    revision: [u8; 32],
    proposal: earnings::Preview,
    used: bool,
}

impl Preview {
    pub fn review(&self) -> &Review {
        self.proposal.review()
    }

    pub fn selection(&self) -> &Selection {
        &self.selection
    }
}

#[derive(Debug)]
pub enum Error {
    OwnerRequired,
    InvalidSelection,
    NotApproved,
    StalePreview,
    InvalidClock,
    JournalingDisabled,
    IncompleteWrite,
    History(cashpilot_account_history::Error),
    Sqlite(rusqlite::Error),
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OwnerRequired => "owner required",
            Self::InvalidSelection => "select distinct retained streams on one platform",
            Self::NotApproved => "explicit approval required",
            Self::StalePreview => "preview no longer valid",
            Self::InvalidClock => "UTC date outside supported range",
            Self::JournalingDisabled => "SQLite rollback requires journaling",
            Self::IncompleteWrite => "could not save the entire decision",
            Self::History(_) => "cannot load account history",
            Self::Sqlite(_) => "account database operation failed",
        })
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::History(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

/// Borrows the host's connection for the lifetime of the service.
pub type Service<'db, C> = DecisionService<&'db mut Connection, C>;

/// Owns the connection across host calls. Keep this instance to confirm its previews.
pub type OwnedService<C> = DecisionService<Connection, C>;

/// Shared implementation for [`Service`] and [`OwnedService`].
pub struct DecisionService<Db, C> {
    db: Db,
    clock: C,
    issuer: Arc<()>,
}

impl<'db, C: Clock> Service<'db, C> {
    pub fn new(db: &'db mut Connection, clock: C) -> Self {
        Self::from_connection(db, clock)
    }
}

impl<C: Clock> OwnedService<C> {
    /// Takes an already open, idle connection. Operations check the schema on use.
    pub fn open(db: Connection, clock: C) -> Self {
        Self::from_connection(db, clock)
    }
}

impl<Db: BorrowMut<Connection>, C: Clock> DecisionService<Db, C> {
    fn from_connection(db: Db, clock: C) -> Self {
        Self {
            db,
            clock,
            issuer: Arc::new(()),
        }
    }

    pub fn accounts(&mut self, caller: Caller) -> Result<Vec<Account>, Error> {
        caller.owner()?;
        let tx = self.db.borrow_mut().transaction()?;
        storage::check_schema(&tx)?;
        let accounts = storage::accounts(&tx, self.clock.now())?;
        tx.commit()?;
        Ok(accounts)
    }

    pub fn preview(&mut self, caller: Caller, selection: &Selection) -> Result<Preview, Error> {
        let owner = caller.owner()?;
        let selection = selection.normalized()?;
        let tx = self.db.borrow_mut().transaction()?;
        storage::check_schema(&tx)?;
        let issued_at = self.clock.now();
        storage::date(&tx, issued_at, selection.scope == Scope::Future)?;
        let resolved = storage::resolve(&tx, &selection)?;
        let platform = resolved.streams[0].platform().to_owned();
        let revision = storage::revision(&tx, &platform)?;
        let proposal = load(&tx)
            .map_err(Error::History)?
            .preview(owner, issued_at, &resolved)
            .map_err(|_| Error::InvalidSelection)?;
        tx.commit()?;
        Ok(Preview {
            issuer: self.issuer.clone(),
            owner,
            issued_at,
            selection,
            platform,
            revision,
            proposal,
            used: false,
        })
    }

    pub fn confirm(
        &mut self,
        caller: Caller,
        selection: &Selection,
        preview: &mut Preview,
        approve: bool,
    ) -> Result<(), Error> {
        let owner = caller.owner()?;
        if !approve {
            return Err(Error::NotApproved);
        }
        if preview.used
            || !Arc::ptr_eq(&self.issuer, &preview.issuer)
            || owner != preview.owner
            || selection.normalized().map_err(|_| Error::StalePreview)? != preview.selection
        {
            return Err(Error::StalePreview);
        }

        let tx = self
            .db
            .borrow_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        storage::check_schema(&tx)?;
        // Check the complete provider state, even for a future-only decision
        // whose before and after figures are identical.
        if storage::revision(&tx, &preview.platform)? != preview.revision {
            return Err(Error::StalePreview);
        }
        let now = self.clock.now();
        if now.div_euclid(86400) != preview.issued_at.div_euclid(86400)
            || !(0..=900).contains(&now.saturating_sub(preview.issued_at))
        {
            return Err(Error::StalePreview);
        }
        storage::save(&tx, &preview.selection, now)?;
        tx.commit()?;
        preview.used = true;
        Ok(())
    }
}
