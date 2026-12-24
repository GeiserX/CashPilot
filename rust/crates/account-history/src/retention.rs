//! Retention of expired platforms' closes, with a fail-closed input check.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use cashpilot_earnings::Day;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::Error;

/// What one retention pass removed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetainReport {
    /// Expired platforms, in name order. Only their `earnings` rows go.
    pub removed: Vec<String>,
    /// Platforms with a close on or after the cutoff. They keep every row.
    pub kept: usize,
    /// Deleted `earnings` rows.
    pub earnings: usize,
}

#[derive(Debug)]
pub enum RetainError {
    JournalingDisabled,
    /// The history has an invalid close date, or the result did not load.
    History(Error),
    /// The delete changed rows that the reports of this platform read.
    WouldChangeReport {
        table: &'static str,
        platform: String,
        day: Option<String>,
    },
    /// Closes of an expired platform were still present after the delete.
    Incomplete {
        platform: String,
    },
    Sqlite(rusqlite::Error),
}

impl fmt::Display for RetainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::JournalingDisabled => f.write_str("SQLite rollback requires journaling"),
            Self::History(error) => error.fmt(f),
            Self::WouldChangeReport {
                table,
                platform,
                day: Some(day),
            } => write!(
                f,
                "retention would change {table} rows of platform {platform} on {day}"
            ),
            Self::WouldChangeReport {
                table,
                platform,
                day: None,
            } => write!(
                f,
                "retention would change {table} rows of platform {platform}"
            ),
            Self::Incomplete { platform } => {
                write!(f, "retention left closes of expired platform {platform}")
            }
            Self::Sqlite(_) => f.write_str("cannot retain account history"),
        }
    }
}

impl std::error::Error for RetainError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::History(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for RetainError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

// Each platform with rows in `earnings`, whether any row was written on or
// after the UTC cutoff (`created_at >= ?1`), and whether any row was written
// before it (`created_at < ?1`). A platform stays whole while any of its rows
// was written inside the retention window, regardless of reading `date`. A row
// with no write time cannot be shown to be old, so it keeps its platform too.
const PLATFORMS: &str = "SELECT platform,
       max(CASE WHEN created_at >= ?1 OR created_at IS NULL THEN 1 ELSE 0 END),
       max(CASE WHEN created_at < ?1 THEN 1 ELSE 0 END)
    FROM main.earnings
    GROUP BY platform ORDER BY platform";

const ALL_PLATFORMS: &str = "SELECT DISTINCT platform FROM main.earnings ORDER BY platform";

const DELETE: &str = "DELETE FROM main.earnings WHERE platform = ?1";

const REMAINS: &str = "SELECT EXISTS(SELECT 1 FROM main.earnings WHERE platform = ?1)";

// Every input of `replay`, plus `node_sources`, whole and in primary-key
// order. The first column names the platform the row belongs to.
const INPUTS: [(&str, &str); 4] = [
    (
        "earnings",
        "SELECT platform, * FROM main.earnings ORDER BY id",
    ),
    (
        "source_accounts",
        "SELECT platform, * FROM main.source_accounts ORDER BY id",
    ),
    (
        "account_rules",
        "SELECT coalesce(a.platform, ''), r.*
         FROM main.account_rules r LEFT JOIN main.source_accounts a ON a.id = r.stream
         ORDER BY r.stream, r.effective",
    ),
    (
        "node_sources",
        "SELECT platform, * FROM main.node_sources
         ORDER BY platform, worker_id, account_id, node",
    ),
];

/// One stored value. Reals compare by their bits, so equal means identical.
#[derive(Debug, Eq, PartialEq)]
enum Cell {
    Null,
    Integer(i64),
    Real(u64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

impl From<ValueRef<'_>> for Cell {
    fn from(value: ValueRef<'_>) -> Self {
        match value {
            ValueRef::Null => Self::Null,
            ValueRef::Integer(value) => Self::Integer(value),
            ValueRef::Real(value) => Self::Real(value.to_bits()),
            ValueRef::Text(value) => Self::Text(value.to_vec()),
            ValueRef::Blob(value) => Self::Blob(value.to_vec()),
        }
    }
}

/// Rows per table and platform, each list in primary-key order, plus the
/// optional column index of the date/effective field in each row's `Vec<Cell>`.
struct Inputs {
    rows: BTreeMap<(&'static str, String), Vec<Vec<Cell>>>,
    day_col: BTreeMap<&'static str, usize>,
}

fn inputs(db: &Connection) -> rusqlite::Result<Inputs> {
    let mut rows_map = BTreeMap::<(&'static str, String), Vec<Vec<Cell>>>::new();
    let mut day_col = BTreeMap::new();
    for (table, sql) in INPUTS {
        let mut statement = db.prepare(sql)?;
        let width = statement.column_count();
        let day_idx = match table {
            "earnings" => statement.column_index("date").ok(),
            "account_rules" => statement.column_index("effective").ok(),
            _ => None,
        };
        if let Some(idx) = day_idx.filter(|&i| i >= 1) {
            day_col.insert(table, idx - 1);
        }
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let cells = (1..width)
                .map(|index| row.get_ref(index).map(Cell::from))
                .collect::<Result<_, _>>()?;
            rows_map
                .entry((table, row.get(0)?))
                .or_default()
                .push(cells);
        }
    }
    Ok(Inputs {
        rows: rows_map,
        day_col,
    })
}

fn changed_day(
    before: Option<&Vec<Vec<Cell>>>,
    after: Option<&Vec<Vec<Cell>>>,
    day_idx: Option<usize>,
) -> Option<String> {
    let idx = day_idx?;
    let b = before.map(Vec::as_slice).unwrap_or_default();
    let a = after.map(Vec::as_slice).unwrap_or_default();
    let diff_row = b
        .iter()
        .zip(a.iter())
        .find_map(|(r1, r2)| (r1 != r2).then_some(r1))
        .or_else(|| b.get(a.len()))
        .or_else(|| a.get(b.len()))?;
    match diff_row.get(idx) {
        Some(Cell::Text(bytes)) => std::str::from_utf8(bytes)
            .ok()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        _ => None,
    }
}

/// Delete the closes of every platform whose `earnings` rows were all written
/// (`created_at`) before `cutoff`, a UTC day since 1970-01-01. A platform with
/// any row written on or after the cutoff keeps all of its rows regardless of
/// reading `date`. Registrations, rules and node registrations stay for every
/// platform, so a retired account stays retired and a returning platform keeps
/// its mapping decisions.
///
/// Takes its own immediate transaction and returns at once, writing nothing,
/// when no platform expired. Before it commits, it rereads every row of
/// `earnings`, `source_accounts`, `account_rules` and `node_sources` and
/// requires them to equal the rows from before the delete, apart from the
/// expired platforms' closes, which must be gone. Anything else rolls the
/// whole pass back.
///
/// Equal rows imply equal reports. `replay` reads only `earnings` joined to
/// `source_accounts` and `account_rules` joined to `source_accounts`, in
/// `ORDER BY e.date, e.id` and rule key order, and files each close and rule
/// under its own platform in `Ledger.providers`. A provider's ordinals and
/// groups (`next_ordinal`, `next_group`) are counted per provider, and a
/// report reads one provider. So a kept platform gets the same closes, rules
/// and retirements in the same order, and every report it gives, through any
/// day, is unchanged. Comparing rows also costs O(rows), and unlike comparing
/// reports it cannot be fooled by a report figure that is NaN or stopped by an
/// unrelated invalid reading date.
pub fn retain(db: &mut Connection, cutoff: Day) -> Result<RetainReport, RetainError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let report = retain_in_tx(&tx, cutoff)?;
    if !report.removed.is_empty() {
        tx.commit()?;
    }
    Ok(report)
}

/// Same as [`retain`], running inside a caller-owned `BEGIN IMMEDIATE` transaction
/// so the caller can purge companion tables (`node_earnings`, `_purge_other_expired`)
/// atomically in the same transaction before committing.
pub fn retain_in_tx(tx: &Transaction<'_>, cutoff: Day) -> Result<RetainReport, RetainError> {
    let cutoff_utc: Option<String> = cutoff.checked_mul(86_400).and_then(|secs| {
        tx.query_row("SELECT datetime(?1, 'unixepoch')", [secs], |row| {
            row.get::<_, Option<String>>(0)
        })
        .ok()
        .flatten()
    });
    match cutoff_utc {
        Some(ts) => retain_in_tx_at(tx, &ts),
        None if cutoff < 0 => {
            check_preconditions(tx)?;
            let mut stmt = tx.prepare(ALL_PLATFORMS)?;
            let kept = stmt.query_map([], |_| Ok(()))?.count();
            Ok(RetainReport {
                removed: Vec::new(),
                kept,
                earnings: 0,
            })
        }
        None => retain_in_tx_at(tx, "9999-12-31 23:59:59"),
    }
}

fn check_preconditions(tx: &Transaction<'_>) -> Result<(), RetainError> {
    let mode: String = tx.query_row("PRAGMA main.journal_mode", [], |row| row.get(0))?;
    if mode == "off" {
        return Err(RetainError::JournalingDisabled);
    }
    let version: i32 = tx.query_row("PRAGMA main.user_version", [], |row| row.get(0))?;
    if !cashpilot_store_server::is_supported_account_version(version) {
        return Err(RetainError::History(Error::UnsupportedSchema));
    }
    Ok(())
}

/// Retain every platform that has at least one `earnings` row with
/// `created_at >= cutoff_utc` (formatted as UTC `YYYY-MM-DD HH:MM:SS`),
/// deleting all `earnings` rows of platforms whose rows were all written
/// before `cutoff_utc`.
///
/// One invalid reading `date` does not stop the purge for other providers.
/// Before returning, every row of `earnings`, `source_accounts`,
/// `account_rules` and `node_sources` for kept platforms is verified unchanged.
pub fn retain_in_tx_at(
    tx: &Transaction<'_>,
    cutoff_utc: &str,
) -> Result<RetainReport, RetainError> {
    check_preconditions(tx)?;

    let mut report = RetainReport::default();
    let mut platforms = tx.prepare(PLATFORMS)?;
    let mut rows = platforms.query([cutoff_utc])?;
    while let Some(row) = rows.next()? {
        let has_recent: i64 = row.get(1)?;
        let has_expired: i64 = row.get(2)?;
        if has_recent > 0 || has_expired == 0 {
            report.kept += 1;
        } else {
            report.removed.push(row.get(0)?);
        }
    }
    drop(rows);
    drop(platforms);
    if report.removed.is_empty() {
        return Ok(report);
    }

    let mut before = inputs(tx)?;
    let removed: BTreeSet<&str> = report.removed.iter().map(String::as_str).collect();
    before
        .rows
        .retain(|(table, platform), _| *table != "earnings" || !removed.contains(&**platform));
    for platform in &report.removed {
        report.earnings += tx.execute(DELETE, [platform])?;
    }
    for platform in &report.removed {
        if tx.query_row(REMAINS, [platform], |row| row.get(0))? {
            return Err(RetainError::Incomplete {
                platform: platform.clone(),
            });
        }
    }
    let after = inputs(tx)?;
    let changed = before
        .rows
        .keys()
        .chain(after.rows.keys())
        .find(|key| before.rows.get(*key) != after.rows.get(*key))
        .map(|key| {
            let day = changed_day(
                before.rows.get(key),
                after.rows.get(key),
                before.day_col.get(key.0).copied(),
            );
            (key.0, key.1.clone(), day)
        });
    // Free both copies before returning.
    drop(before);
    drop(after);
    if let Some((table, platform, day)) = changed {
        return Err(RetainError::WouldChangeReport {
            table,
            platform,
            day,
        });
    }
    Ok(report)
}
