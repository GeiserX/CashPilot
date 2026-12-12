use std::fmt;

use rusqlite::{Connection, TransactionBehavior};

use super::{Error, replay};

#[derive(Debug)]
pub enum RetainError {
    InvalidCutoff,
    InvalidTimestamp,
    JournalingDisabled,
    History(Error),
    Sqlite(rusqlite::Error),
}

impl fmt::Display for RetainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCutoff => f.write_str("invalid UTC retention cutoff"),
            Self::InvalidTimestamp => f.write_str("invalid earnings creation timestamp"),
            Self::JournalingDisabled => f.write_str("SQLite rollback requires journaling"),
            Self::History(error) => error.fmt(f),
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

/// Delete expired earnings from a disposable v22 server copy. Returns the
/// number deleted. The cutoff is an inclusive UTC instant in Unix seconds.
/// Keep older daily winners needed to open retained accrual intervals.
///
/// Takes its own immediate transaction. Loading history never calls this.
pub fn retain(db: &mut Connection, cutoff: i64) -> Result<usize, RetainError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mode: String = tx.query_row("PRAGMA main.journal_mode", [], |row| row.get(0))?;
    if mode == "off" {
        return Err(RetainError::JournalingDisabled);
    }
    let cutoff = tx
        .query_row("SELECT datetime(?1, 'unixepoch')", [cutoff], |row| {
            row.get::<_, Option<String>>(0)
        })?
        .filter(|value| value.as_str() >= "0001-01-01")
        .ok_or(RetainError::InvalidCutoff)?;

    // Validate even expired rows before the inner join can discard an
    // unregistered stream. Drop the temporary ledger before ranking rows.
    replay(&tx).map_err(RetainError::History)?;
    // Lexical comparison is valid for the server's UTC seconds and milliseconds.
    let invalid: bool = tx.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM main.earnings
            WHERE created_at < '0001-01-01'
               OR (created_at IS NOT datetime(created_at, '+0 days')
                   AND created_at IS NOT strftime('%Y-%m-%d %H:%M:%f', created_at, '+0 days'))
         )",
        [],
        |row| row.get(0),
    )?;
    if invalid {
        return Err(RetainError::InvalidTimestamp);
    }
    let deleted = tx.execute(include_str!("retain.sql"), [cutoff])?;
    tx.commit()?;
    Ok(deleted)
}
