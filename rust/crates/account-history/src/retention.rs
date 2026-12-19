//! Retention of expired platforms' closes, with a fail-closed input check.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use cashpilot_earnings::Day;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::{Error, replay};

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
            Self::WouldChangeReport { table, platform } => write!(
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

// Each platform with closes, its last close day and its count of close dates
// that `replay` would reject. The date test matches `replay`.
const PLATFORMS: &str = "SELECT platform, max(day), count(*) - count(day)
    FROM (SELECT platform,
                 CASE WHEN date >= '0001-01-01' AND date = date(date, '+0 days')
                      THEN unixepoch(date) / 86400 END AS day
          FROM main.earnings)
    GROUP BY platform ORDER BY platform";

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

/// Rows per table and platform, each list in primary-key order.
type Inputs = BTreeMap<(&'static str, String), Vec<Vec<Cell>>>;

fn inputs(db: &Connection) -> rusqlite::Result<Inputs> {
    let mut out = Inputs::new();
    for (table, sql) in INPUTS {
        let mut statement = db.prepare(sql)?;
        let width = statement.column_count();
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let cells = (1..width)
                .map(|index| row.get_ref(index).map(Cell::from))
                .collect::<Result<_, _>>()?;
            out.entry((table, row.get(0)?)).or_default().push(cells);
        }
    }
    Ok(out)
}

/// Delete the closes of every platform whose last close is before `cutoff`,
/// a UTC day since 1970-01-01. A platform with a close on or after the cutoff
/// keeps all of its closes. Registrations, rules and node registrations stay
/// for every platform, so a retired account stays retired and a returning
/// platform keeps its mapping decisions.
///
/// Takes its own immediate transaction and returns at once, writing nothing,
/// when no platform expired. Before it commits, it rereads every row of
/// `earnings`, `source_accounts`, `account_rules` and `node_sources` and
/// requires them to equal the rows from before the delete, apart from the
/// expired platforms' closes, which must be gone. Then it requires the result
/// to load. Anything else rolls the whole pass back.
///
/// Equal rows imply equal reports. `replay` reads only `earnings` joined to
/// `source_accounts` and `account_rules` joined to `source_accounts`, in
/// `ORDER BY e.date, e.id` and rule key order, and files each close and rule
/// under its own platform in `Ledger.providers`. A provider's ordinals and
/// groups (`next_ordinal`, `next_group`) are counted per provider, and a
/// report reads one provider. So a kept platform gets the same closes, rules
/// and retirements in the same order, and every report it gives, through any
/// day, is unchanged. Comparing rows also costs O(rows), and unlike comparing
/// reports it cannot be fooled by a report figure that is NaN.
pub fn retain(db: &mut Connection, cutoff: Day) -> Result<RetainReport, RetainError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let report = retain_in_tx(&tx, cutoff)?;
    if !report.removed.is_empty() {
        tx.commit()?;
    }
    Ok(report)
}

/// Same as [`retain`], running inside an caller-owned `BEGIN IMMEDIATE` transaction
/// so the caller can purge companion tables (`node_earnings`, `_purge_other_expired`)
/// atomically in the same transaction before committing.
pub fn retain_in_tx(tx: &Transaction<'_>, cutoff: Day) -> Result<RetainReport, RetainError> {
    let mode: String = tx.query_row("PRAGMA main.journal_mode", [], |row| row.get(0))?;
    if mode == "off" {
        return Err(RetainError::JournalingDisabled);
    }
    let version: i32 = tx.query_row("PRAGMA main.user_version", [], |row| row.get(0))?;
    if !cashpilot_store_server::is_supported_account_version(version) {
        return Err(RetainError::History(Error::UnsupportedSchema));
    }

    let mut report = RetainReport::default();
    let mut platforms = tx.prepare(PLATFORMS)?;
    let mut rows = platforms.query([])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, i64>(2)? > 0 {
            return Err(RetainError::History(Error::InvalidHistory));
        }
        match row.get::<_, Option<Day>>(1)? {
            Some(last) if last >= cutoff => report.kept += 1,
            _ => report.removed.push(row.get(0)?),
        }
    }
    drop(rows);
    drop(platforms);
    if report.removed.is_empty() {
        return Ok(report);
    }

    let mut before = inputs(tx)?;
    let removed: BTreeSet<&str> = report.removed.iter().map(String::as_str).collect();
    before.retain(|(table, platform), _| *table != "earnings" || !removed.contains(&**platform));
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
        .keys()
        .chain(after.keys())
        .find(|key| before.get(*key) != after.get(*key))
        .map(|(table, platform)| (*table, platform.clone()));
    // Free both copies before the load builds a ledger of its own.
    drop(before);
    drop(after);
    if let Some((table, platform)) = changed {
        return Err(RetainError::WouldChangeReport { table, platform });
    }
    replay(tx).map_err(RetainError::History)?;
    Ok(report)
}
