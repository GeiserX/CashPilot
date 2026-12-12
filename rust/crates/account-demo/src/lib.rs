//! An isolated account review. There is no entry point for a caller-supplied database.
#![forbid(unsafe_code)]

use cashpilot_account_ui as ui;
use cashpilot_account_workflow::{self as app, Caller, Error};
use cashpilot_earnings::{Reading, Stream};
use cashpilot_store_server::{CredentialMigration, migrate};
use rusqlite::Connection;
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
};

const OWNER: Caller = Caller::Owner(1);
const NOW: i64 = 1_735_689_600;
const SAMPLE_ID: &str = "00000000-0000-4000-8000-000000000001";

// These are short-lived UI references. No registry ID or worker name crosses IPC.
fn key() -> Result<String, Error> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map(|n| format!("sample-{n}"))
        .map_err(|_| Error::Unavailable)
}

fn figures(value: app::Figures) -> ui::Figures {
    ui::Figures {
        balances: value.balances,
        accrued_native: value.accrued_native,
        accrued_usd: value.accrued_usd,
        unpriced: value.unpriced,
    }
}

fn account(row: app::Row, key: String) -> Result<ui::Account, Error> {
    let pending = match row.pending {
        Some(item) => Some(ui::Pending {
            group: item.group,
            effective_date: item
                .effective_date
                .parse()
                .map_err(|_| Error::Unavailable)?,
        }),
        None => None,
    };
    Ok(ui::Account {
        key,
        platform: row.platform,
        source: match row.source {
            app::Source::Server => ui::Source::Server,
            app::Source::Worker => ui::Source::Worker,
        },
        legacy: row.legacy,
        first_date: row.first_date.parse().map_err(|_| Error::Unavailable)?,
        last_date: row.last_date.parse().map_err(|_| Error::Unavailable)?,
        balance: row.balance,
        currency: row.currency,
        retired: row.retired,
        group: row.group,
        pending,
    })
}

pub struct Demo {
    workflow: app::Workflow<fn() -> i64>,
    // The connection must close before the temporary directory is removed.
    _directory: tempfile::TempDir,
    screen: ui::Screen,
    handles: BTreeMap<String, app::RowHandle>,
    pending: Option<app::Proposal>,
}

impl Demo {
    pub fn new() -> Result<Self, Error> {
        let directory = tempfile::tempdir().map_err(|_| Error::Unavailable)?;
        let path = directory.path().join("sample.db");
        migrate(&path, CredentialMigration::SkipForCompatibility)
            .map_err(|_| Error::Unavailable)?;
        let mut db = Connection::open(path).map_err(|_| Error::Unavailable)?;
        cashpilot_account_schema::upgrade(&mut db).map_err(|_| Error::Unavailable)?;
        for source in ["server", "sample-desktop"] {
            let stream =
                Stream::new("repocket", source, Some(SAMPLE_ID)).map_err(|_| Error::Unavailable)?;
            for (ago, balance) in [(2, 10.0), (1, 11.0), (0, 12.0)] {
                let reading = Reading {
                    day: NOW / 86400 - ago,
                    balance,
                    currency: "USD".into(),
                    earned: None,
                    fx_rate_usd: Some(1.0),
                };
                cashpilot_account_readings::write_balance(&mut db, &stream, &reading, None, NOW)
                    .map_err(|_| Error::Unavailable)?;
            }
        }
        Ok(Self {
            workflow: app::Workflow::open(db, || NOW),
            _directory: directory,
            screen: ui::Screen::default(),
            handles: BTreeMap::new(),
            pending: None,
        })
    }

    fn snapshot(&self) -> Result<ui::Screen, Error> {
        self.screen
            .valid()
            .then(|| self.screen.clone())
            .ok_or(Error::Unavailable)
    }

    fn reload(&mut self) -> Result<ui::Screen, Error> {
        self.pending = None;
        self.handles.clear();
        self.screen = ui::Screen::default();
        for row in self.workflow.list(OWNER)? {
            let key = key()?;
            self.handles.insert(key.clone(), row.handle);
            self.screen.accounts.push(account(row, key)?);
        }
        self.snapshot()
    }

    fn preview(&mut self, mut selection: ui::Selection) -> Result<ui::Screen, Error> {
        if selection.ids.is_empty() || selection.ids.len() > self.handles.len() {
            return Err(Error::InvalidSelection);
        }
        selection.ids.sort();
        let rows = selection
            .ids
            .iter()
            .map(|id| self.handles.get(id).copied().ok_or(Error::StaleList))
            .collect::<Result<Vec<_>, _>>()?;
        let scope = match selection.scope {
            ui::Scope::History => app::Scope::History,
            ui::Scope::Future => app::Scope::Future,
        };
        self.pending = None;
        let preview = self.workflow.preview(OWNER, &rows, scope)?;
        self.screen.preview = Some(ui::Preview {
            key: key()?,
            selection,
            effective_date: preview
                .effective_date
                .parse()
                .map_err(|_| Error::Unavailable)?,
            before: figures(preview.before),
            after: figures(preview.after),
            changes: preview
                .changes
                .into_iter()
                .map(|change| {
                    Ok(ui::Change {
                        date: change.date.parse().map_err(|_| Error::Unavailable)?,
                        before: figures(change.before),
                        after: figures(change.after),
                    })
                })
                .collect::<Result<_, Error>>()?,
        });
        self.pending = Some(preview.proposal);
        self.snapshot()
    }

    /// A read invalidates all prior handles. No action accepts authoritative amounts.
    pub fn dispatch(&mut self, action: Option<ui::Response>) -> Result<ui::Screen, Error> {
        let (key, selection) = match action {
            None => return self.reload(),
            Some(ui::Response::Preview(selection)) => return self.preview(selection),
            Some(ui::Response::Cancel { key }) => (key, None),
            Some(ui::Response::Confirm { key, mut selection }) => {
                selection.ids.sort();
                (key, Some(selection))
            }
        };
        let shown = self.screen.preview.as_ref().ok_or(Error::StaleProposal)?;
        if shown.key != key || selection.as_ref().is_some_and(|s| s != &shown.selection) {
            return Err(Error::StaleProposal);
        }
        let proposal = self.pending.take().ok_or(Error::StaleProposal)?;
        if selection.is_some() {
            self.workflow.confirm(OWNER, proposal, true)?;
        } else {
            self.workflow.cancel(OWNER, proposal)?;
        }
        self.reload()
    }
}
