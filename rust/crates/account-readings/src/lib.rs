//! Blocking balance writes for an already upgraded v22 server.
//! The host supplies the source, UTC clock and any source-local UUIDv4.

use std::fmt;

use cashpilot_account_schema::SCHEMA_VERSION;
use cashpilot_collectors::{Output, State};
use cashpilot_earnings::{Day, Reading, Stream};
use rusqlite::{Connection, TransactionBehavior, params};

const DAY: i64 = 86_400;
// Calendar years 0001 through 9999, matching account-history.
const FIRST_DAY: Day = -719_162;
const LAST_DAY: Day = 2_932_896;

/// A catalog-resolved worker observation. No source or mapping can be specified
/// here. Omit the local ID only for a legacy stream.
#[derive(Clone, Debug)]
pub struct WorkerReading<'a> {
    pub platform: &'a str,
    pub account_id: Option<&'a str>,
    pub reading: Reading,
}

#[derive(Debug)]
pub enum Error {
    InvalidSource,
    InvalidStream,
    InvalidReading,
    NoReading(State),
    UnsupportedSettlement,
    StaleStream,
    UnsupportedSchema,
    JournalingDisabled,
    Sqlite(rusqlite::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSource => "invalid source for this write",
            Self::InvalidStream => "invalid platform or source-local account",
            Self::InvalidReading => "invalid date, amount, currency or quote",
            Self::NoReading(_) => "collector returned no reading",
            Self::UnsupportedSettlement => "balance writes cannot perform node settlement",
            Self::StaleStream => "retired stream or collector account changed",
            Self::UnsupportedSchema => "expected server account schema v22",
            Self::JournalingDisabled => "SQLite rollback requires journaling",
            Self::Sqlite(_) => "account reading write failed",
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

type Result<T> = std::result::Result<T, Error>;

/// Record one trusted balance. The observation day can precede the write
/// timestamp (Unix seconds). For an in-flight collector use [write_collector].
pub fn write_balance(
    db: &mut Connection,
    stream: &Stream,
    reading: &Reading,
    payout_address: Option<&str>,
    now: i64,
) -> Result<()> {
    let close = Close::new(stream.clone(), reading, now)?;
    persist(db, &[close], Origin::Balance(payout_address), now)
}

/// Record a successful local collector output. A tagged collector must still
/// own its pre-existing server registration when the write lock is taken.
pub fn write_collector(
    db: &mut Connection,
    stream: &Stream,
    output: &Output,
    at: i64,
    fx_rate_usd: Option<f64>,
) -> Result<()> {
    if stream.source() != "server" {
        return Err(Error::InvalidSource);
    }
    if output.nodes.is_some() {
        return Err(Error::UnsupportedSettlement);
    }
    if output.state != State::Reading {
        return Err(Error::NoReading(output.state));
    }
    if output.error_kind.is_some() || !output.error.is_empty() {
        return Err(Error::InvalidReading);
    }
    let reading = Reading {
        day: at.div_euclid(DAY),
        balance: output.balance.ok_or(Error::InvalidReading)?,
        currency: output.currency.clone().ok_or(Error::InvalidReading)?,
        earned: None,
        fx_rate_usd,
    };
    let close = Close::new(stream.clone(), &reading, at)?;
    persist(
        db,
        &[close],
        Origin::Collector(output.payout_address.as_deref()),
        at,
    )
}

/// Import an ordered batch from one trusted worker. Returns the input count
/// on commit, including retries and multiple updates to the same daily key.
/// The host handles wire decoding, catalog filtering and request size limits.
pub fn import_worker(
    db: &mut Connection,
    source: &str,
    rows: &[WorkerReading<'_>],
    now: i64,
) -> Result<usize> {
    if source.trim().is_empty() || source != source.trim() || source == "server" {
        return Err(Error::InvalidSource);
    }
    if rows.is_empty() {
        return Ok(0);
    }
    let mut closes = Vec::with_capacity(rows.len());
    for row in rows {
        let stream =
            Stream::new(row.platform, source, row.account_id).map_err(|_| Error::InvalidStream)?;
        if row
            .reading
            .fx_rate_usd
            .is_some_and(|rate| !rate.is_finite())
        {
            return Err(Error::InvalidReading);
        }
        let mut close = Close::new(stream, &row.reading, now)?;
        // Python stores the supplied worker quote verbatim. In particular, a
        // missing USD quote allows a later same-balance import to backfill it.
        // The ledger separately applies USD parity when valuing the reading.
        close.rate = row.reading.fx_rate_usd;
        // The import endpoint uppercases supplied units without stripping spaces.
        close.currency = row.reading.currency.to_uppercase();
        closes.push(close);
    }
    persist(db, &closes, Origin::Worker, now)?;
    Ok(rows.len())
}

enum Origin<'a> {
    Balance(Option<&'a str>),
    Collector(Option<&'a str>),
    Worker,
}

struct Close {
    stream: Stream,
    day: Day,
    balance: f64,
    currency: String,
    rate: Option<f64>,
}

impl Close {
    fn new(stream: Stream, reading: &Reading, now: i64) -> Result<Self> {
        if stream.platform() != stream.platform().trim()
            || stream.source() != stream.source().trim()
        {
            return Err(Error::InvalidStream);
        }
        if stream.platform().eq_ignore_ascii_case("mysterium") || reading.earned.is_some() {
            return Err(Error::UnsupportedSettlement);
        }
        let currency = reading.currency.trim().to_ascii_uppercase();
        let today = now.div_euclid(DAY);
        if !(FIRST_DAY..=LAST_DAY).contains(&today)
            || !(FIRST_DAY..=today).contains(&reading.day)
            || !reading.balance.is_finite()
            || currency.is_empty()
        {
            return Err(Error::InvalidReading);
        }
        let rate = if currency == "USD" {
            Some(1.0)
        } else {
            reading
                .fx_rate_usd
                .filter(|rate| rate.is_finite() && *rate > 0.0)
        };
        Ok(Self {
            stream,
            day: reading.day,
            balance: reading.balance,
            currency,
            rate,
        })
    }
}

fn persist(db: &mut Connection, closes: &[Close], origin: Origin<'_>, now: i64) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i32 = tx.query_row("PRAGMA main.user_version", [], |row| row.get(0))?;
    if version != SCHEMA_VERSION
        || !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='trigger'
          AND name='register_earning_account' AND tbl_name='earnings')",
            [],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Err(Error::UnsupportedSchema);
    }
    let mode: String = tx.query_row("PRAGMA main.journal_mode", [], |row| row.get(0))?;
    if mode == "off" {
        return Err(Error::JournalingDisabled);
    }

    // Validate database-dependent conditions for the entire batch under the
    // same lock as the writes. No earlier upsert can mask a settlement conflict.
    {
        let mut check = tx.prepare(
            "SELECT EXISTS(SELECT 1 FROM main.source_accounts
                       WHERE platform=?1 AND source=?2 AND account_id=?3 AND retired<>0),
                    EXISTS(SELECT 1 FROM main.collector_accounts
                       WHERE platform=?1 AND account_id=?3),
                    EXISTS(SELECT 1 FROM main.earnings
                       WHERE platform=?1 AND source=?2 AND account_id=?3
                         AND date=date(?4,'unixepoch') AND earned IS NOT NULL AND currency<>?5)",
        )?;
        for close in closes {
            let stream = &close.stream;
            let (retired, current, incompatible): (bool, bool, bool) = check.query_row(
                params![
                    stream.platform(),
                    stream.source(),
                    stream.account_id().unwrap_or(""),
                    close.day * DAY,
                    close.currency
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            if retired
                || (matches!(origin, Origin::Collector(_))
                    && stream.account_id().is_some()
                    && !current)
            {
                return Err(Error::StaleStream);
            }
            if incompatible {
                return Err(Error::UnsupportedSettlement);
            }
        }
    }
    {
        let address = match origin {
            Origin::Balance(address) | Origin::Collector(address) => address,
            Origin::Worker => None,
        };
        let mut write = tx.prepare(include_str!("upsert.sql"))?;
        for close in closes {
            let stream = &close.stream;
            let low = (!matches!(origin, Origin::Worker)).then_some(close.balance);
            write.execute(params![
                stream.platform(),
                stream.source(),
                stream.account_id().unwrap_or(""),
                close.day * DAY,
                close.balance,
                close.currency,
                close.rate,
                now,
                address,
                low
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}
