//! Blocking balance adapters for migrated, synthetic databases.
//! Callers supply the trusted stream and observation time in Unix seconds.
//! Loaders return daily inputs for `cashpilot_earnings::Ledger::upsert`.

use cashpilot_collectors::{Output, State};
use cashpilot_earnings::{Reading, Stream};
use cashpilot_store_desktop::Store;
use cashpilot_store_server::SCHEMA_VERSION;
use rusqlite::{Connection, params};
use std::fmt;

/// The Desktop file has a single implicit local source.
pub const DESKTOP_SOURCE: &str = "desktop";

#[derive(Debug)]
pub enum Error {
    NoReading(State),
    InvalidReading,
    UnsupportedAccount,
    UnsupportedSource,
    UnsupportedNodes,
    UnsupportedPool,
    UnsupportedSchema,
    Sqlite(rusqlite::Error),
    Desktop(cashpilot_store_desktop::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoReading(_) => "collector did not return a reading",
            Self::InvalidReading => "invalid balance, currency, counter or stream",
            Self::UnsupportedAccount => "this adapter cannot store account IDs",
            Self::UnsupportedSource => "Desktop accepts only its local source",
            Self::UnsupportedNodes => "node settlement accounting is unavailable",
            Self::UnsupportedPool => "Desktop pool address hashing is unavailable",
            Self::UnsupportedSchema => "unsupported earnings schema",
            Self::Sqlite(_) => "earnings database operation failed",
            Self::Desktop(_) => "Desktop write failed",
        })
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            Self::Desktop(error) => Some(error),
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

fn check_schema(db: &Connection, version: i32) -> Result<()> {
    let actual: i32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    // Never project a future tagged table onto legacy streams, even if the
    // version stamp was left unchanged.
    let tagged: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_xinfo('earnings')
                        WHERE name = 'account_id' COLLATE NOCASE)",
        [],
        |row| row.get(0),
    )?;
    if actual != version || tagged {
        return Err(Error::UnsupportedSchema);
    }
    Ok(())
}

fn reading(
    day: i64,
    balance: f64,
    currency: &str,
    earned: Option<f64>,
    rate: Option<f64>,
) -> Result<Reading> {
    let currency = currency.trim().to_ascii_uppercase();
    if currency.is_empty() || !balance.is_finite() || earned.is_some_and(|v| !v.is_finite()) {
        return Err(Error::InvalidReading);
    }
    let fx_rate_usd = if currency == "USD" {
        Some(1.0)
    } else {
        rate.filter(|v| v.is_finite() && *v > 0.0)
    };
    Ok(Reading {
        day,
        balance,
        currency,
        earned,
        fx_rate_usd,
    })
}

fn collect(stream: &Stream, output: &Output, at: i64, rate: Option<f64>) -> Result<Reading> {
    if stream.account_id().is_some() {
        return Err(Error::UnsupportedAccount);
    }
    if output.state != State::Reading {
        return Err(Error::NoReading(output.state));
    }
    if output.nodes.is_some() || stream.platform() == "mysterium" {
        return Err(Error::UnsupportedNodes);
    }
    if output.error_kind.is_some() || !output.error.is_empty() {
        return Err(Error::InvalidReading);
    }
    reading(
        at.div_euclid(86_400),
        output.balance.ok_or(Error::InvalidReading)?,
        output.currency.as_deref().ok_or(Error::InvalidReading)?,
        None,
        rate,
    )
}

/// Upsert a single observation, scoped to its platform, source and UTC date.
/// The caller supplies a migrated server connection or transaction.
pub fn write_server(
    db: &Connection,
    stream: &Stream,
    output: &Output,
    at: i64,
    fx_rate_usd: Option<f64>,
) -> Result<()> {
    let value = collect(stream, output, at, fx_rate_usd)?;
    check_schema(db, SCHEMA_VERSION)?;
    db.execute(
        include_str!("server.sql"),
        params![
            stream.platform(),
            stream.source(),
            at,
            value.balance,
            value.currency,
            value.fx_rate_usd,
            output.payout_address.as_deref()
        ],
    )?;
    Ok(())
}

/// Append one successful local observation through the Desktop writer lock.
pub fn write_desktop(
    store: &mut Store,
    stream: &Stream,
    output: &Output,
    at: i64,
    fx_rate_usd: Option<f64>,
) -> Result<()> {
    let value = collect(stream, output, at, fx_rate_usd)?;
    if stream.source() != DESKTOP_SOURCE {
        return Err(Error::UnsupportedSource);
    }
    if output.payout_address.is_some()
        || matches!(
            stream.platform(),
            "2miners-etc" | "herominers-kas" | "ocean" | "supportxmr" | "unmineable"
        )
    {
        return Err(Error::UnsupportedPool);
    }
    check_schema(store.connection(), 0)?;
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO earnings(platform, balance, currency, fx_rate_usd, created_at)
             VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%SZ', ?5, 'unixepoch'))",
                params![
                    stream.platform(),
                    value.balance,
                    value.currency,
                    value.fx_rate_usd,
                    at
                ],
            )?;
            Ok(())
        })
        .map_err(Error::Desktop)
}

/// Keep every server source, including parallel readings on the same date.
pub fn load_server(db: &Connection) -> Result<Vec<(Stream, Reading)>> {
    check_schema(db, SCHEMA_VERSION)?;
    load(
        db,
        "SELECT platform, source,
                CASE WHEN date = date(date, '+0 days') THEN unixepoch(date) / 86400 END,
                balance, currency, earned, fx_rate_usd
         FROM earnings ORDER BY date, id",
        [],
    )
}

/// Read the last successful insert per platform and UTC day. Intraday rows,
/// including any failures, remain in the Desktop file.
pub fn load_desktop(store: &Store) -> Result<Vec<(Stream, Reading)>> {
    let db = store.connection();
    check_schema(db, 0)?;
    load(
        db,
        "SELECT platform, ?1, unixepoch(date(created_at)) / 86400,
                balance, currency, NULL, fx_rate_usd
         FROM earnings WHERE id IN (
             SELECT MAX(id) FROM earnings WHERE error = ''
             GROUP BY platform, date(created_at)
         ) ORDER BY date(created_at), id",
        [DESKTOP_SOURCE],
    )
}

fn load(
    db: &Connection,
    sql: &str,
    bindings: impl rusqlite::Params,
) -> Result<Vec<(Stream, Reading)>> {
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query(bindings)?;
    let mut values = Vec::new();
    while let Some(row) = rows.next()? {
        let stream = Stream::new(&row.get::<_, String>(0)?, &row.get::<_, String>(1)?, None)
            .map_err(|_| Error::InvalidReading)?;
        let value = reading(
            row.get(2)?,
            row.get(3)?,
            &row.get::<_, String>(4)?,
            row.get(5)?,
            row.get(6)?,
        )?;
        values.push((stream, value));
    }
    Ok(values)
}
