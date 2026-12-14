//! Whole-platform retention with a fail-closed report check.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use cashpilot_earnings::{Day, Ledger};
use rusqlite::{Connection, TransactionBehavior};

use super::{Error, replay};

/// What one retention pass removed. Every count is a number of deleted rows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetainReport {
    /// Expired platforms, removed whole, in name order.
    pub removed: Vec<String>,
    /// Platforms that kept every row.
    pub kept: usize,
    pub earnings: usize,
    pub source_accounts: usize,
    pub account_rules: usize,
    pub node_sources: usize,
}

#[derive(Debug)]
pub enum RetainError {
    JournalingDisabled,
    /// The snapshot did not load, before or after the delete.
    History(Error),
    /// The delete changed the report of a kept platform through this UTC day.
    WouldChangeReport {
        platform: String,
        day: Day,
    },
    /// Rows of an expired platform were still present after the delete.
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
            Self::WouldChangeReport { platform, day } => write!(
                f,
                "retention would change the {platform} report through day {day}"
            ),
            Self::Incomplete { platform } => {
                write!(f, "retention left rows of expired platform {platform}")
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

// Every platform that owns a row in a table this pass may delete from, with
// the first and last UTC day of its closes. Only `replay` validates dates, so
// it must run first.
const PLATFORMS: &str = "SELECT p.platform, min(e.day), max(e.day)
    FROM (SELECT platform FROM main.earnings
          UNION SELECT platform FROM main.source_accounts
          UNION SELECT platform FROM main.node_sources) p
    LEFT JOIN (SELECT platform, unixepoch(date) / 86400 AS day FROM main.earnings) e
        USING(platform)
    GROUP BY p.platform";

// A report beyond the last close changes only where a rule starts.
const RULE_DAYS: &str = "SELECT DISTINCT a.platform, unixepoch(r.effective) / 86400
    FROM main.account_rules r JOIN main.source_accounts a ON a.id = r.stream
    WHERE unixepoch(r.effective) IS NOT NULL";

// Rules first: they are found through the registrations deleted last.
const DELETES: [&str; 4] = [
    "DELETE FROM main.account_rules
     WHERE stream IN (SELECT id FROM main.source_accounts WHERE platform = ?1)",
    "DELETE FROM main.earnings WHERE platform = ?1",
    "DELETE FROM main.node_sources WHERE platform = ?1",
    "DELETE FROM main.source_accounts WHERE platform = ?1",
];

const REMAINS: &str = "SELECT EXISTS(SELECT 1 FROM main.earnings WHERE platform = ?1)
    OR EXISTS(SELECT 1 FROM main.source_accounts WHERE platform = ?1)
    OR EXISTS(SELECT 1 FROM main.node_sources WHERE platform = ?1)";

/// Delete every platform with no close on or after `cutoff`, a UTC day since
/// 1970-01-01. A platform with any such close keeps all of its rows.
///
/// Takes its own immediate transaction. Before it commits, it reloads the
/// snapshot and compares each kept platform's report with the one from before
/// the delete, through every day from the cutoff to the last close and every
/// later rule start. Any difference rolls the whole pass back.
pub fn retain(db: &mut Connection, cutoff: Day) -> Result<RetainReport, RetainError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mode: String = tx.query_row("PRAGMA main.journal_mode", [], |row| row.get(0))?;
    if mode == "off" {
        return Err(RetainError::JournalingDisabled);
    }
    let before = replay(&tx).map_err(RetainError::History)?;

    // Through days to compare per kept platform, and its last close.
    let mut kept = BTreeMap::<String, (Day, BTreeSet<Day>)>::new();
    let mut report = RetainReport::default();
    let mut platforms = tx.prepare(PLATFORMS)?;
    let mut rows = platforms.query([])?;
    while let Some(row) = rows.next()? {
        let platform: String = row.get(0)?;
        match (row.get::<_, Option<Day>>(1)?, row.get::<_, Option<Day>>(2)?) {
            (Some(first), Some(last)) if last >= cutoff => {
                kept.insert(platform, (last, (cutoff.max(first)..=last).collect()));
            }
            _ => report.removed.push(platform),
        }
    }
    drop(rows);
    drop(platforms);
    let mut rules = tx.prepare(RULE_DAYS)?;
    let mut rows = rules.query([])?;
    while let Some(row) = rows.next()? {
        if let Some((last, days)) = kept.get_mut(&row.get::<_, String>(0)?) {
            let day: Day = row.get(1)?;
            if day > *last {
                days.insert(day);
            }
        }
    }
    drop(rows);
    drop(rules);

    for platform in &report.removed {
        let counts = DELETES
            .iter()
            .map(|sql| tx.execute(sql, [platform]))
            .collect::<Result<Vec<_>, _>>()?;
        report.account_rules += counts[0];
        report.earnings += counts[1];
        report.node_sources += counts[2];
        report.source_accounts += counts[3];
    }

    let after = replay(&tx).map_err(RetainError::History)?;
    for platform in &report.removed {
        if tx.query_row(REMAINS, [platform], |row| row.get(0))? {
            return Err(RetainError::Incomplete {
                platform: platform.clone(),
            });
        }
    }
    check(&before, &after, &kept)?;
    report.kept = kept.len();
    tx.commit()?;
    Ok(report)
}

fn check(
    before: &Ledger,
    after: &Ledger,
    kept: &BTreeMap<String, (Day, BTreeSet<Day>)>,
) -> Result<(), RetainError> {
    for (platform, (_, days)) in kept {
        for &day in days {
            if before.report(platform, day) != after.report(platform, day) {
                return Err(RetainError::WouldChangeReport {
                    platform: platform.clone(),
                    day,
                });
            }
        }
    }
    Ok(())
}
