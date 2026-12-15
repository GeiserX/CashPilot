//! Blocking payout ledgers for migrated synthetic SQLite handles.
//! Callers supply UTC instants and prepare manual calendar dates separately.

pub mod desktop;
pub mod server;

use std::fmt;

use cashpilot_payouts::{Payout, manual::NaiveDate};
use rusqlite::{Connection, Row};

#[derive(Debug)]
pub enum Error {
    /// Answer this platform's outstanding question before adding a manual row.
    Pending(i64),
    InvalidPayout,
    InvalidDay,
    UnsupportedSchema,
    Sqlite(rusqlite::Error),
    Desktop(cashpilot_store_desktop::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending(id) => write!(f, "payout {id} is pending"),
            Self::InvalidPayout => f.write_str("invalid platform, payout amount or currency"),
            Self::InvalidDay => f.write_str("invalid payout calendar day"),
            Self::UnsupportedSchema => f.write_str("unsupported payout schema"),
            Self::Sqlite(_) => f.write_str("payout database operation failed"),
            Self::Desktop(_) => f.write_str("Desktop payout write failed"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(e) => Some(e),
            Self::Desktop(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Preserve the original timestamps, including fractional seconds. Server
/// confirmation is determined by the flag even for legacy rows without a stamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recorded {
    Server {
        detected_at: String,
        confirmed: bool,
        confirmed_at: Option<String>,
    },
    Desktop {
        created_at: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub id: i64,
    pub platform: String,
    pub amount: f64,
    pub currency: String,
    pub fx_rate_usd: Option<f64>,
    pub method: String,
    pub paid_on: NaiveDate,
    pub recorded: Recorded,
}

impl Record {
    pub fn confirmed(&self) -> bool {
        match &self.recorded {
            Recorded::Server { confirmed, .. } => *confirmed,
            Recorded::Desktop { .. } => true,
        }
    }

    /// Borrow a row for cashpilot_payouts lifetime and dashboard calculations.
    pub fn as_payout(&self) -> Payout<'_> {
        Payout {
            amount: self.amount,
            currency: &self.currency,
            fx_rate_usd: self.fx_rate_usd,
            confirmed: self.confirmed(),
        }
    }

    fn read(row: &Row<'_>, recorded: Recorded) -> Result<Self> {
        let day: String = row.get("paid_on")?;
        let paid_on = NaiveDate::parse_from_str(&day, "%Y-%m-%d").map_err(|_| Error::InvalidDay)?;
        if day.len() != 10 || paid_on.to_string() != day {
            return Err(Error::InvalidDay);
        }
        Ok(Self {
            id: row.get("id")?,
            platform: row.get("platform")?,
            amount: row.get("amount")?,
            currency: row.get("currency")?,
            fx_rate_usd: row.get("fx_rate_usd")?,
            method: row.get("method")?,
            paid_on,
            recorded,
        })
    }
}

fn validate(platform: &str, amount: f64, currency: &str) -> Result<()> {
    if platform.trim().is_empty()
        || !amount.is_finite()
        || amount <= 0.0
        || currency.trim().is_empty()
    {
        return Err(Error::InvalidPayout);
    }
    Ok(())
}

// Neither pinned schema has account IDs. A future tagged ledger needs a
// scoped adapter even if it still carries the old version stamp.
fn check_schema<F: Fn(i32) -> bool>(db: &Connection, accepts: F, required: &str) -> Result<()> {
    let actual: i32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let compatible: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_xinfo('payouts') WHERE name = ?1 COLLATE NOCASE)
         AND NOT EXISTS (SELECT 1 FROM pragma_table_xinfo('payouts') WHERE name = 'account_id' COLLATE NOCASE)",
        [required],
        |row| row.get(0),
    )?;
    if !accepts(actual) || !compatible {
        return Err(Error::UnsupportedSchema);
    }
    Ok(())
}
