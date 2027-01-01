//! Blocking balance adapters for migrated, synthetic databases.
//! Callers supply the trusted stream and observation time in Unix seconds.
//! Daily loaders provide ledger inputs. Pool history retains intraday observations.

use cashpilot_collectors::{Output, State};
use cashpilot_earnings::{Reading, Stream};
use cashpilot_store_desktop::{Error as StoreError, Store};
use cashpilot_store_server::LEGACY_3X_SCHEMA_PIN;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::fmt;

/// The Desktop file has a single implicit local source.
pub const DESKTOP_SOURCE: &str = "desktop";

/// One successful Desktop pool observation, including the original insert ID.
#[derive(Clone, Debug, PartialEq)]
pub struct PoolRow {
    pub id: i64,
    pub stream: Stream,
    pub reading: Reading,
    /// Opaque selector, possibly empty on historical rows.
    pub pool_hash: String,
}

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
            Self::UnsupportedAccount => "this store does not accept account IDs",
            Self::UnsupportedSource => "Desktop accepts only its local source",
            Self::UnsupportedNodes => "node settlement accounting is unavailable",
            Self::UnsupportedPool => "unsupported Desktop pool or missing pool hash",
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

fn check_server_schema(db: &Connection) -> Result<()> {
    let actual: i32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    // Never project a future tagged table onto legacy streams, even if the
    // version stamp was left unchanged.
    let tagged: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_xinfo('earnings')
                        WHERE name = 'account_id' COLLATE NOCASE)",
        [],
        |row| row.get(0),
    )?;
    // Legacy v21-only untagged reader. Tagged v22/v23 databases use cashpilot_account_history.
    if actual != LEGACY_3X_SCHEMA_PIN || tagged {
        return Err(Error::UnsupportedSchema);
    }
    Ok(())
}

// The handle determines the mode. A peer can upgrade a baseline file after
// open, so recheck the layout in the same snapshot as the read or append.
fn desktop_schema_matches(db: &Connection, accounts: bool) -> rusqlite::Result<bool> {
    let version: i32 = db.query_row("PRAGMA main.user_version", [], |row| row.get(0))?;
    let application: i32 = db.query_row("PRAGMA main.application_id", [], |row| row.get(0))?;
    let column: Option<bool> = db
        .query_row(
            "SELECT type='TEXT' AND [notnull]=1 AND dflt_value IS quote('') AND hidden=0
             FROM pragma_table_xinfo('earnings','main') WHERE name='account_id' COLLATE NOCASE",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let tables: i32 = db.query_row(
        "SELECT count(*) FROM main.sqlite_schema
         WHERE type='table' AND name IN ('earnings_accounts', 'earnings_imports')",
        [],
        |row| row.get(0),
    )?;
    let layout_matches = if accounts {
        column == Some(true) && tables == 2
    } else {
        column.is_none() && tables == 0
    };
    Ok(version == 0 && application == 0 && layout_matches)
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
    if stream.account_id().is_some() {
        return Err(Error::UnsupportedAccount);
    }
    let value = collect(stream, output, at, fx_rate_usd)?;
    check_server_schema(db)?;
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

/// The active payout address for these providers cannot be inferred from a stream ID.
pub fn is_desktop_pool(platform: &str) -> bool {
    matches!(
        platform,
        "2miners-etc"
            | "herominers-kas"
            | "herominers-prl"
            | "herominers-quantus"
            | "ocean"
            | "supportxmr"
            | "unmineable"
    )
}

/// Append one successful local observation through the Desktop writer lock.
/// Only a store opened with `Store::open_with_accounts` accepts a caller-supplied
/// UUID. An omitted ID stays unassigned even on that layout.
pub fn write_desktop(
    store: &mut Store,
    stream: &Stream,
    output: &Output,
    at: i64,
    fx_rate_usd: Option<f64>,
) -> Result<()> {
    append_desktop(store, stream, output, at, fx_rate_usd, None)
}

/// Append a pool reading using the caller's already-resolved, nonblank hash.
/// Any payout address in the collector output is ignored.
pub fn write_desktop_pool(
    store: &mut Store,
    stream: &Stream,
    output: &Output,
    at: i64,
    fx_rate_usd: Option<f64>,
    pool_hash: &str,
) -> Result<()> {
    append_desktop(store, stream, output, at, fx_rate_usd, Some(pool_hash))
}

fn append_desktop(
    store: &mut Store,
    stream: &Stream,
    output: &Output,
    at: i64,
    fx_rate_usd: Option<f64>,
    pool_hash: Option<&str>,
) -> Result<()> {
    let accounts = store.has_accounts();
    if !accounts && stream.account_id().is_some() {
        return Err(Error::UnsupportedAccount);
    }
    let value = collect(stream, output, at, fx_rate_usd)?;
    if stream.source() != DESKTOP_SOURCE {
        return Err(Error::UnsupportedSource);
    }
    let pool = is_desktop_pool(stream.platform());
    let hash = match pool_hash {
        Some(hash) if pool && !hash.trim().is_empty() => hash,
        None if !pool && output.payout_address.is_none() => "",
        _ => return Err(Error::UnsupportedPool),
    };
    store
        .write(|tx| {
            if !desktop_schema_matches(tx, accounts)? {
                return Err(StoreError::Unsupported("earnings layout changed".into()));
            }
            if let Some(account) = stream.account_id() {
                tx.execute(
                    "INSERT INTO main.earnings(
                         platform, balance, currency, fx_rate_usd, created_at, pool_address_hash, account_id)
                     VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%SZ', ?5, 'unixepoch'), ?6, ?7)",
                    params![
                        stream.platform(), value.balance, value.currency,
                        value.fx_rate_usd, at, hash, account
                    ],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO main.earnings(
                         platform, balance, currency, fx_rate_usd, created_at, pool_address_hash)
                     VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%SZ', ?5, 'unixepoch'), ?6)",
                    params![
                        stream.platform(), value.balance, value.currency,
                        value.fx_rate_usd, at, hash
                    ],
                )?;
            }
            Ok(())
        })
        .map_err(|error| match error {
            StoreError::Unsupported(_) => Error::UnsupportedSchema,
            other => Error::Desktop(other),
        })
}

/// Keep every server source, including parallel readings on the same date.
pub fn load_server(db: &Connection) -> Result<Vec<(Stream, Reading)>> {
    check_server_schema(db)?;
    load(
        db,
        "SELECT platform, source,
                CASE WHEN date = date(date, '+0 days') THEN unixepoch(date) / 86400 END,
                balance, currency, earned, fx_rate_usd, ''
         FROM earnings ORDER BY date, id",
        [],
    )
}

/// Read the last successful insert per platform, local account and UTC day.
/// Keep unassigned closes separate. Intraday rows and failures stay on disk.
pub fn load_desktop(store: &Store) -> Result<Vec<(Stream, Reading)>> {
    desktop_snapshot(store, |db, account| {
        load(
            db,
            &format!(
                "SELECT platform, ?1, unixepoch(date(created_at)) / 86400,
                        balance, currency, NULL, fx_rate_usd, {account}
                 FROM main.earnings WHERE id IN (
                     SELECT MAX(id) FROM main.earnings WHERE error = '' AND date(created_at) IS NOT NULL
                     GROUP BY platform, date(created_at), {account}
                 ) ORDER BY date(created_at), id"
            ),
            [DESKTOP_SOURCE],
        )
    })
}

/// Return every success for a supported Desktop pool through the inclusive
/// UTC epoch day, ordered by day and insert ID across all accounts and hashes.
pub fn load_pool(store: &Store, slug: &str, through: i64) -> Result<Vec<PoolRow>> {
    if !is_desktop_pool(slug) {
        return Err(Error::UnsupportedPool);
    }
    desktop_snapshot(store, |db, account| {
        let mut stmt = db.prepare(&format!(
            "SELECT platform, ?1, unixepoch(date(created_at)) / 86400 AS day,
                    balance, currency, NULL, fx_rate_usd, {account}, id, pool_address_hash
             FROM main.earnings
             WHERE platform = ?2 AND error = '' AND date(created_at) IS NOT NULL AND unixepoch(date(created_at)) / 86400 <= ?3
             ORDER BY day, id"
        ))?;
        let mut rows = stmt.query(params![DESKTOP_SOURCE, slug, through])?;
        let mut values = Vec::new();
        while let Some(row) = rows.next()? {
            let (stream, reading) = decode(row)?;
            values.push(PoolRow {
                id: row.get(8)?,
                stream,
                reading,
                pool_hash: row.get(9)?,
            });
        }
        Ok(values)
    })
}

// Keep layout checks and reads together, borrowing the caller's snapshot if present.
fn desktop_snapshot<T>(
    store: &Store,
    read: impl FnOnce(&Connection, &str) -> Result<T>,
) -> Result<T> {
    let db = store.connection();
    let snapshot = if db.is_autocommit() {
        Some(Transaction::new_unchecked(
            db,
            TransactionBehavior::Deferred,
        )?)
    } else {
        None
    };
    let accounts = store.has_accounts();
    if !desktop_schema_matches(db, accounts)? {
        return Err(Error::UnsupportedSchema);
    }
    let account = if accounts { "account_id" } else { "''" };
    let rows = read(db, account)?;
    if let Some(snapshot) = snapshot {
        snapshot.commit()?;
    }
    Ok(rows)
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
        values.push(decode(row)?);
    }
    Ok(values)
}

fn decode(row: &rusqlite::Row<'_>) -> Result<(Stream, Reading)> {
    let account: String = row.get(7)?;
    let stream = Stream::new(
        &row.get::<_, String>(0)?,
        &row.get::<_, String>(1)?,
        (!account.is_empty()).then_some(account.as_str()),
    )
    .map_err(|_| Error::InvalidReading)?;
    let value = reading(
        row.get(2)?,
        row.get(3)?,
        &row.get::<_, String>(4)?,
        row.get(5)?,
        row.get(6)?,
    )?;
    Ok((stream, value))
}
