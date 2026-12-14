//! CashPilot c3c833f4, app/database.py payout operations.

use cashpilot_payouts::{
    Probable,
    manual::{Entry, NaiveDate},
};
use cashpilot_store_server::{ACCOUNTS_SCHEMA_VERSION, SCHEMA_VERSION, V4_SCHEMA_VERSION};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Params, TransactionBehavior, params};

use crate::{Error, Record, Recorded, Result, check_schema, validate};

/// Snapshot for the server's optional config guard. A changed timestamp
/// invalidates even a switch back to the same value. Use synthetic values only.
#[derive(Clone, Copy)]
pub struct Account<'a> {
    pub key: &'a str,
    pub value: &'a str,
    pub updated_at: Option<&'a str>,
}

fn guard(account: Option<Account<'_>>) -> [Option<&str>; 3] {
    account.map_or([None; 3], |a| [Some(a.key), Some(a.value), a.updated_at])
}

fn check(db: &Connection) -> Result<()> {
    check_schema(
        db,
        &[SCHEMA_VERSION, ACCOUNTS_SCHEMA_VERSION, V4_SCHEMA_VERSION],
        "confirmed",
    )
}

fn timestamp(now: DateTime<Utc>) -> String {
    now.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Return None for a stale observation or an existing pending question.
/// Detection never confirms a payout. The guard and insert are one statement.
pub fn record_probable(
    db: &Connection,
    platform: &str,
    probable: &Probable,
    currency: &str,
    fx_rate_usd: Option<f64>,
    account: Option<Account<'_>>,
    now: DateTime<Utc>,
) -> Result<Option<i64>> {
    validate(platform, probable.amount, currency)?;
    check(db)?;
    let [key, value, updated_at] = guard(account);
    let detected_at = if account.is_some() {
        now.format("%Y-%m-%d %H:%M:%S%.3f").to_string()
    } else {
        timestamp(now)
    };
    let count = db.execute(
        "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, detected_at)
         SELECT ?1, ?2, ?3, ?4, ?5
         WHERE (?6 IS NULL OR EXISTS (
             SELECT 1 FROM config WHERE key = ?6 AND value = ?7 AND updated_at IS ?8
         )) AND NOT EXISTS (
             SELECT 1 FROM payouts WHERE platform = ?1 AND confirmed = 0
         )",
        params![
            platform,
            probable.amount,
            currency,
            fx_rate_usd,
            detected_at,
            key,
            value,
            updated_at
        ],
    )?;
    Ok((count != 0).then(|| db.last_insert_rowid()))
}

/// Insert a prepared server entry as confirmed. Only an explicit day is
/// anchored at noon. The writer lock covers both the pending check and insert.
pub fn add_manual(
    db: &mut Connection,
    platform: &str,
    entry: &Entry,
    now: DateTime<Utc>,
) -> Result<i64> {
    validate(platform, entry.amount, &entry.currency)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check(&tx)?;
    let pending = tx
        .query_row(
            "SELECT id FROM payouts WHERE platform = ?1 AND confirmed = 0 LIMIT 1",
            [platform],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = pending {
        return Err(Error::Pending(id));
    }
    let confirmed_at = timestamp(now);
    let detected_at = entry
        .explicit_date
        .then(|| format!("{} 12:00:00", entry.paid_on));
    tx.execute(
        "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at, confirmed_at)
         VALUES (?1, ?2, ?3, ?4, 1, ?5, COALESCE(?6, ?7), ?7)",
        params![platform, entry.amount, entry.currency, entry.fx_rate_usd, entry.method, detected_at, confirmed_at],
    )?;
    let id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(id)
}

/// A human answer can change only a pending row, exactly once.
pub fn confirm(db: &Connection, id: i64, method: &str, now: DateTime<Utc>) -> Result<bool> {
    check(db)?;
    Ok(db.execute(
        "UPDATE payouts SET confirmed = 1, method = ?1, confirmed_at = ?2
         WHERE id = ?3 AND confirmed = 0",
        params![method, timestamp(now), id],
    )? != 0)
}

/// Rejection removes the pending question entirely.
pub fn reject(db: &Connection, id: i64) -> Result<bool> {
    check(db)?;
    Ok(db.execute("DELETE FROM payouts WHERE id = ?1 AND confirmed = 0", [id])? != 0)
}

/// Remove a mistaken confirmation or manual entry. Pending rows need reject.
pub fn delete_confirmed(db: &Connection, id: i64) -> Result<bool> {
    check(db)?;
    Ok(db.execute("DELETE FROM payouts WHERE id = ?1 AND confirmed = 1", [id])? != 0)
}

/// Undo a recent transient drop and its durable alert together. Supply the
/// rise since the previous reading (balance_change), and normally 24 hours.
pub fn withdraw_recovered(
    db: &mut Connection,
    platform: &str,
    regained: f64,
    within_hours: u32,
    currency: Option<&str>,
    account: Option<Account<'_>>,
    now: DateTime<Utc>,
) -> Result<bool> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check(&tx)?;
    let [key, value, updated_at] = guard(account);
    let currency = currency.map(|unit| if unit.is_empty() { "USD" } else { unit });
    let removed = tx.execute(
        "DELETE FROM payouts WHERE platform = ?1 AND confirmed = 0 AND amount <= ?2
         AND detected_at >= datetime(?3, ?4)
         AND (?5 IS NULL OR UPPER(COALESCE(currency, 'USD')) = UPPER(?5))
         AND (?6 IS NULL OR detected_at > (
             SELECT COALESCE(updated_at, '') FROM config
             WHERE key = ?6 AND value = ?7 AND updated_at IS ?8
         ))",
        params![
            platform,
            regained,
            timestamp(now),
            format!("-{within_hours} hours"),
            currency,
            key,
            value,
            updated_at
        ],
    )?;
    if removed != 0 {
        tx.execute(
            "DELETE FROM alerts WHERE kind = 'payout' AND subject = ?1",
            [platform],
        )?;
    }
    tx.commit()?;
    Ok(removed != 0)
}

fn rows(db: &Connection, clause: &str, args: impl Params) -> Result<Vec<Record>> {
    check(db)?;
    let mut stmt = db.prepare(&format!(
        "SELECT id, platform, amount, currency, fx_rate_usd, method,
                substr(detected_at, 1, 10) AS paid_on, detected_at, confirmed, confirmed_at
         FROM payouts {clause}"
    ))?;
    stmt.query_and_then(args, |row| {
        Record::read(
            row,
            Recorded::Server {
                detected_at: row.get("detected_at")?,
                confirmed: row.get("confirmed")?,
                confirmed_at: row.get("confirmed_at")?,
            },
        )
    })?
    .collect()
}

/// Newest detection first. An empty platform selects all platforms.
pub fn list(db: &Connection, platform: &str, confirmed_only: bool) -> Result<Vec<Record>> {
    rows(
        db,
        "WHERE (?1 = '' OR platform = ?1) AND (?2 = 0 OR confirmed = 1)
         ORDER BY detected_at DESC",
        params![platform, confirmed_only],
    )
}

/// Inclusive export window, oldest detection first. Preserve the recorded
/// calendar prefix even for a legacy timestamp with an explicit offset.
pub fn confirmed_in_range(
    db: &Connection,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<Record>> {
    rows(
        db,
        "WHERE confirmed = 1 AND substr(detected_at, 1, 10) BETWEEN ?1 AND ?2
         ORDER BY detected_at, id",
        [start.to_string(), end.to_string()],
    )
}
