//! CashPilot-Desktop 26eaf87a, internal/store/payouts.go. All rows are manual.

use cashpilot_payouts::manual::{Entry, NaiveDate};
use cashpilot_store_desktop::Store;
use chrono::{DateTime, Utc};
use rusqlite::{Params, params};

use crate::{Error, Record, Recorded, Result, check_schema, validate};

// Go's RFC3339Nano drops all trailing fractional zeros, including the point
// when the instant lands on a whole second.
fn created_at(now: DateTime<Utc>) -> String {
    let stamp = now.format("%Y-%m-%dT%H:%M:%S%.9f").to_string();
    format!("{}Z", stamp.trim_end_matches('0').trim_end_matches('.'))
}

/// Save the prepared calendar day verbatim, independent of the UTC audit time.
pub fn add_manual(
    store: &mut Store,
    platform: &str,
    entry: &Entry,
    now: DateTime<Utc>,
) -> Result<Record> {
    validate(platform, entry.amount, &entry.currency)?;
    check_schema(store.connection(), |v| v == 0, "paid_on")?;
    let rate = entry.fx_rate_usd.filter(|r| r.is_finite() && *r > 0.0);
    let paid_on = entry.paid_on.to_string();
    let created_at = created_at(now);
    store.write(|tx| {
        let row = tx.query_row(
            "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, method, paid_on, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING id",
            params![platform, entry.amount, entry.currency, rate, entry.method, paid_on, created_at],
            |row| row.get(0),
        )?;
        Ok(Record {
            id: row,
            platform: platform.to_owned(),
            amount: entry.amount,
            currency: entry.currency.clone(),
            fx_rate_usd: rate,
            method: entry.method.clone(),
            paid_on: entry.paid_on,
            recorded: Recorded::Desktop { created_at: created_at.clone() },
        })
    }).map_err(Error::Desktop)
}

pub fn delete(store: &mut Store, id: i64) -> Result<bool> {
    check_schema(store.connection(), |v| v == 0, "paid_on")?;
    store
        .write(|tx| Ok(tx.execute("DELETE FROM payouts WHERE id = ?1", [id])? != 0))
        .map_err(Error::Desktop)
}

fn rows(store: &Store, clause: &str, args: impl Params) -> Result<Vec<Record>> {
    let db = store.connection();
    check_schema(db, |v| v == 0, "paid_on")?;
    let mut stmt = db.prepare(&format!(
        "SELECT id, platform, amount, currency, fx_rate_usd, method, paid_on, created_at
         FROM payouts {clause}"
    ))?;
    stmt.query_and_then(args, |row| {
        Record::read(
            row,
            Recorded::Desktop {
                created_at: row.get("created_at")?,
            },
        )
    })?
    .collect()
}

/// Newest day and ID first. An empty platform selects all platforms.
pub fn list(store: &Store, platform: &str) -> Result<Vec<Record>> {
    rows(
        store,
        "WHERE ?1 = '' OR platform = ?1 ORDER BY paid_on DESC, id DESC",
        [platform],
    )
}

/// Inclusive, oldest day and ID first. None removes the lower bound.
pub fn list_in_range(
    store: &Store,
    start: Option<NaiveDate>,
    end: NaiveDate,
) -> Result<Vec<Record>> {
    rows(
        store,
        "WHERE (?1 IS NULL OR paid_on >= ?1) AND paid_on <= ?2 ORDER BY paid_on, id",
        params![start.map(|day| day.to_string()), end.to_string()],
    )
}
