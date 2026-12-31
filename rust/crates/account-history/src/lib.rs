//! Read a snapshot of the server's account history into the shared ledger.
//! The caller owns the connection, migration and reporting horizon.
//! Only the explicit [retain] operation deletes history.

use std::collections::{BTreeMap, btree_map::Entry};
use std::fmt;

use cashpilot_earnings::{Day, Ledger, Reading, Stream};
use rusqlite::{Connection, Transaction, TransactionBehavior};

mod retention;
pub use retention::{RetainError, RetainReport, retain, retain_in_tx, retain_in_tx_at};

#[derive(Debug)]
pub enum Error {
    UnsupportedSchema,
    InvalidHistory,
    Ledger(cashpilot_earnings::Error),
    Sqlite(rusqlite::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedSchema => "expected server account schema v22",
            Self::InvalidHistory => "invalid account registration, date or duplicate close",
            Self::Ledger(_) => "ledger rejected account history",
            Self::Sqlite(_) => "cannot read account history",
        })
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

/// Load every retained close and persisted decision, including future changes.
/// Reuse a caller's transaction or take a deferred read snapshot so that the
/// registry, readings and rules always describe the same database revision.
pub fn load(db: &Connection) -> Result<Ledger, Error> {
    if !db.is_autocommit() {
        return replay(db);
    }
    let snapshot = Transaction::new_unchecked(db, TransactionBehavior::Deferred)?;
    let ledger = replay(&snapshot)?;
    snapshot.commit()?;
    Ok(ledger)
}

struct Account {
    stream: Stream,
    retired: bool,
    last_day: Option<Day>,
}

fn replay(db: &Connection) -> Result<Ledger, Error> {
    let version: i32 = db.query_row("PRAGMA main.user_version", [], |row| row.get(0))?;
    if !cashpilot_store_server::is_supported_account_version(version) {
        return Err(Error::UnsupportedSchema);
    }

    let mut ledger = Ledger::default();
    let mut accounts = BTreeMap::new();
    // Insert every close in ID order within its day, before restoring rules.
    // This preserves the legacy tie-break even across mapping boundaries.
    // A missing registration must fail the load, never hide a close.
    let mut closes = db.prepare(
        "SELECT a.id, e.platform, e.source, e.account_id, a.retired,
                CASE WHEN e.date >= '0001-01-01' AND e.date = date(e.date, '+0 days')
                     THEN unixepoch(e.date) / 86400 END,
                e.balance, e.currency, e.earned, e.fx_rate_usd
         FROM main.earnings e LEFT JOIN main.source_accounts a USING(platform, source, account_id)
         ORDER BY e.date, e.id",
    )?;
    let mut rows = closes.query([])?;
    while let Some(row) = rows.next()? {
        let id = row
            .get::<_, Option<String>>(0)?
            .ok_or(Error::InvalidHistory)?;
        let account = match accounts.entry(id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let local_id: String = row.get(3)?;
                let stream = Stream::new(
                    &row.get::<_, String>(1)?,
                    &row.get::<_, String>(2)?,
                    (!local_id.is_empty()).then_some(local_id.as_str()),
                )
                .map_err(Error::Ledger)?;
                entry.insert(Account {
                    stream,
                    retired: row.get(4)?,
                    last_day: None,
                })
            }
        };
        let day = row.get::<_, Option<Day>>(5)?.ok_or(Error::InvalidHistory)?;
        if account.last_day.replace(day) == Some(day) {
            return Err(Error::InvalidHistory);
        }
        let reading = Reading {
            day,
            balance: row.get(6)?,
            currency: row.get(7)?,
            earned: row.get(8)?,
            fx_rate_usd: row.get(9)?,
        };
        ledger
            .upsert(&account.stream, reading)
            .map_err(Error::Ledger)?;
    }

    // Read each decision once, even when it spans many closes or starts
    // after the most recent one. Retention may have purged an entire stream.
    let mut decisions = db.prepare(
        "SELECT a.id,
                CASE WHEN r.effective >= '0001-01-01' AND r.effective = date(r.effective, '+0 days')
                     THEN unixepoch(r.effective) / 86400 END,
                r.canonical
         FROM main.account_rules r LEFT JOIN main.source_accounts a ON a.id = r.stream
         ORDER BY r.stream, r.effective",
    )?;
    let mut rows = decisions.query([])?;
    let mut rules = Vec::new();
    while let Some(row) = rows.next()? {
        let id = row
            .get::<_, Option<String>>(0)?
            .ok_or(Error::InvalidHistory)?;
        if let Some(account) = accounts.get(&id) {
            let day = row.get::<_, Option<Day>>(1)?.ok_or(Error::InvalidHistory)?;
            rules.push((account.stream.clone(), day, row.get::<_, String>(2)?));
        }
    }
    ledger.restore_rules(rules).map_err(Error::Ledger)?;
    for account in accounts.into_values().filter(|a| a.retired) {
        ledger.retire(&account.stream).map_err(Error::Ledger)?;
    }

    add_confirmed_payouts(db, &mut ledger)?;
    Ok(ledger)
}

/// Read confirmed server payouts (all platforms or one platform) as UTC-day
/// [`cashpilot_earnings::Payout`] values. Returns an empty vector on minimal
/// schemas that do not include a `payouts` table.
pub fn load_confirmed_payouts(
    db: &Connection,
    platform: Option<&str>,
) -> rusqlite::Result<Vec<(String, cashpilot_earnings::Payout)>> {
    let has_payouts: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'table' AND name = 'payouts')",
        [],
        |row| row.get(0),
    )?;
    if !has_payouts {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let collect_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<_> {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, f64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    };
    let raw_rows: Vec<(String, f64, String, String)> = if let Some(slug) = platform {
        let mut stmt = db.prepare(
            "SELECT platform, amount, COALESCE(currency, 'USD'), COALESCE(detected_at, '')
             FROM main.payouts
             WHERE platform = ?1 AND COALESCE(confirmed, 0) != 0
             ORDER BY detected_at, id",
        )?;
        stmt.query_map([slug], collect_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut stmt = db.prepare(
            "SELECT platform, amount, COALESCE(currency, 'USD'), COALESCE(detected_at, '')
             FROM main.payouts
             WHERE COALESCE(confirmed, 0) != 0
             ORDER BY detected_at, id",
        )?;
        stmt.query_map([], collect_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (plat, amount, raw_currency, detected_at) in raw_rows {
        if !amount.is_finite() || amount <= 0.0 {
            continue;
        }
        let Some(day) = cashpilot_earnings::parse_utc_day(&detected_at) else {
            continue;
        };
        let trimmed = raw_currency.trim();
        let currency = if trimmed.is_empty() {
            "USD".to_owned()
        } else {
            trimmed.to_ascii_uppercase()
        };
        out.push((
            plat,
            cashpilot_earnings::Payout {
                day,
                amount,
                currency,
            },
        ));
    }
    Ok(out)
}

/// Load all confirmed server payouts from `db` into `ledger`.
pub fn add_confirmed_payouts(db: &Connection, ledger: &mut Ledger) -> rusqlite::Result<()> {
    for (platform, payout) in load_confirmed_payouts(db, None)? {
        let _ = ledger.add_payout(&platform, payout);
    }
    Ok(())
}
