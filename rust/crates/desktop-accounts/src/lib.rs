//! Opt-in Desktop account imports on a caller-owned synthetic SQLite database.

mod schema;

use rusqlite::{Connection, params};
use std::fmt;

pub use schema::{upgrade, upgrade_in_transaction};

#[derive(Debug)]
pub enum Error {
    IncompatibleSchema,
    JournalingDisabled,
    InvalidWindow,
    Sqlite(rusqlite::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IncompatibleSchema => f.write_str("incompatible Desktop earnings schema"),
            Self::JournalingDisabled => f.write_str("SQLite rollback requires journaling"),
            Self::InvalidWindow => f.write_str("date window outside SQLite's supported range"),
            Self::Sqlite(_) => f.write_str("Desktop account database operation failed"),
        }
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

#[derive(Clone, Debug, PartialEq)]
pub struct Balance {
    pub platform: String,
    pub currency: String,
    pub day: String,
    pub account_id: String,
    pub pool_address_hash: String,
    pub balance: f64,
    pub fx_rate_usd: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Batch {
    pub rows: Vec<Balance>,
    /// Zero when caught up. A positive bound can cover only filtered rows.
    pub through: i64,
}

/// Return the last successful insert per platform, account and UTC day since
/// this pair's checkpoint. The lower date bound is inclusive, even for zero days.
/// Reading a batch never advances the checkpoint.
pub fn pending(
    db: &Connection,
    target: &str,
    client: &str,
    days: u32,
    now_unix: i64,
) -> Result<Batch, Error> {
    // Capture the unfiltered maximum before selecting closes. Later inserts
    // cannot displace a close or be acknowledged by this batch.
    let (after, through, cutoff): (i64, i64, Option<String>) = db.query_row(
        "SELECT COALESCE((SELECT through_id FROM main.earnings_imports
                          WHERE target = ?1 AND client = ?2), 0),
                COALESCE(MAX(id), 0), date(?3, 'unixepoch', ?4)
         FROM main.earnings",
        params![target, client, now_unix, format!("-{days} days")],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if after >= through {
        return Ok(Batch::default());
    }
    let cutoff = cutoff.ok_or(Error::InvalidWindow)?;
    let mut stmt = db.prepare(
        "SELECT platform, currency, date(created_at) AS day, balance,
                pool_address_hash, fx_rate_usd, account_id
         FROM main.earnings WHERE id IN (
             SELECT MAX(id) FROM main.earnings
             WHERE id > ?1 AND id <= ?2 AND account_id <> '' AND error = ''
               AND date(created_at) >= ?3
             GROUP BY platform, account_id, date(created_at)
         ) ORDER BY day, platform, id",
    )?;
    let rows = stmt
        .query_map(params![after, through, cutoff], |row| {
            let rate: Option<f64> = row.get(5)?;
            Ok(Balance {
                platform: row.get(0)?,
                currency: row.get(1)?,
                day: row.get(2)?,
                balance: row.get(3)?,
                pool_address_hash: row.get(4)?,
                fx_rate_usd: rate.filter(|v| v.is_finite() && *v > 0.0),
                account_id: row.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Batch { rows, through })
}

/// Acknowledge the returned bound only after the entire batch succeeds.
/// Repeated or out-of-order acknowledgements cannot rewind a pair.
pub fn confirm(db: &mut Connection, target: &str, client: &str, through: i64) -> Result<(), Error> {
    db.execute(
        "INSERT INTO main.earnings_imports(target, client, through_id) VALUES(?1, ?2, ?3)
         ON CONFLICT(target, client) DO UPDATE SET through_id = MAX(through_id, excluded.through_id)",
        params![target, client, through],
    )?;
    Ok(())
}
