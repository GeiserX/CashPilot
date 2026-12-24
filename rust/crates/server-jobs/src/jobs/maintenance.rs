//! Jobs 6, 7, 10: `data_retention` (`app/database.py:purge_old_data`, `_purge_other_expired`),
//! `rate_backfill` (`app/main.py:_run_rate_backfill`, `app/exchange_rates.py:fetch_daily_usd_prices`,
//! `app/database.py:currencies_missing_rates`, `fill_missing_rates`),
//! and `db_vacuum` (`app/database.py:vacuum_database`).

use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use cashpilot_account_history::{RetainError, retain_in_tx, retain_in_tx_at};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_scheduler::Outcome;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde_json::{Value, json};

use crate::ServerJobs;

/// Retention refusal i18n message key (`app/main.py:3055`).
pub const ALERT_RETENTION_KEY: &str = "alert.retention";

static EN_MESSAGES: LazyLock<Value> = LazyLock::new(|| {
    let raw = cashpilot_bundled_assets::locale_json("en").expect("bundled app/i18n/en.json");
    serde_json::from_slice(raw).expect("valid bundled app/i18n/en.json")
});

fn format_retention_alert(locale: &str, platform: &str, figure: &str, day: Option<&str>) -> String {
    let active = cashpilot_bundled_assets::locale_json(locale)
        .and_then(|raw| serde_json::from_slice::<Value>(raw).ok())
        .unwrap_or(Value::Null);
    let catalog = cashpilot_i18n::Catalog::web(locale, &EN_MESSAGES, &active);
    catalog.t(
        ALERT_RETENTION_KEY,
        &json!({
            "platform": platform,
            "figure": figure,
            "day": day.unwrap_or("none"),
        }),
    )
}

/// Default retention window (400 days, `app/database.py:RETENTION_DAYS`).
pub const DEFAULT_RETENTION_DAYS: i64 = 400;
/// Health check sample retention (`app/database.py:HEALTH_CHECK_RETENTION_DAYS`).
pub const HEALTH_CHECK_RETENTION_DAYS: i64 = 95;
/// Usage hourly retention (`app/database.py:USAGE_RETENTION_DAYS`).
pub const USAGE_RETENTION_DAYS: i64 = 35;
/// Activity samples & hourly retention (`app/database.py:ACTIVITY_RETENTION_DAYS`).
pub const ACTIVITY_RETENTION_DAYS: i64 = 35;
/// Data retention transaction budget (`app/database.py:PURGE_BUDGET_S = 60`).
pub const PURGE_BUDGET_SECS: u64 = 60;

/// Rate backfill history window (`app/exchange_rates.py:HISTORY_DAYS = 365`).
pub const RATE_BACKFILL_HISTORY_DAYS: i64 = 365;
const DAY_MS: i64 = 86_400_000;

pub use super::exchange_rates::{CRYPTO_IDS, DEFAULT_COINGECKO_BASE};

fn coingecko_id(currency: &str) -> Option<&'static str> {
    let upper = currency.trim().to_ascii_uppercase();
    CRYPTO_IDS
        .iter()
        .find(|&&(code, _)| code == upper)
        .map(|&(_, id)| id)
}

/// Port of `app/database.py:_purge_other_expired`:
/// deletes expired rows from `health_events` (400d and 95d for check samples),
/// `alerts`, `usage_hourly`, `usage_counters`, `activity_samples`, `activity_hourly`,
/// `audit_events`, and `claim_log`, inside the caller's retention transaction.
fn purge_other_expired_in_tx(tx: &Transaction<'_>, now: DateTime<Utc>) -> rusqlite::Result<usize> {
    let cutoff = format!("-{DEFAULT_RETENTION_DAYS} days");
    let check_cutoff = format!("-{HEALTH_CHECK_RETENTION_DAYS} days");
    let now_unix = now.timestamp();
    let usage_cutoff = now_unix - USAGE_RETENTION_DAYS * 86_400;
    let counter_cutoff = now_unix as f64 - 86_400.0;
    let activity_cutoff = now_unix - ACTIVITY_RETENTION_DAYS * 86_400;
    let claim_cutoff = (now - chrono::Duration::days(DEFAULT_RETENTION_DAYS)).to_rfc3339();

    let mut deleted = 0usize;
    deleted += tx.execute(
        "DELETE FROM health_events WHERE created_at < datetime('now', ?1)",
        [&cutoff],
    )?;
    deleted += tx.execute(
        "DELETE FROM health_events
         WHERE event IN ('check_ok', 'check_down') AND created_at < datetime('now', ?1)",
        [&check_cutoff],
    )?;
    deleted += tx.execute(
        "DELETE FROM alerts WHERE created_at < datetime('now', ?1)",
        [&cutoff],
    )?;
    deleted += tx.execute("DELETE FROM usage_hourly WHERE hour < ?1", [usage_cutoff])?;
    deleted += tx.execute(
        "DELETE FROM usage_counters WHERE seen_at < ?1",
        [counter_cutoff],
    )?;
    deleted += tx.execute(
        "DELETE FROM activity_samples WHERE window_end < ?1",
        [activity_cutoff],
    )?;
    deleted += tx.execute(
        "DELETE FROM activity_hourly WHERE hour < ?1",
        [activity_cutoff],
    )?;
    deleted += tx.execute(
        "DELETE FROM audit_events WHERE created_at < datetime('now', ?1)",
        [&cutoff],
    )?;
    deleted += tx.execute("DELETE FROM claim_log WHERE at < ?1", [&claim_cutoff])?;
    Ok(deleted)
}

/// Job 6: `data_retention` — runs `retain_in_tx`, deletes `node_earnings` of expired platforms,
/// and runs all of `_purge_other_expired` in a single `BEGIN IMMEDIATE` transaction with a 60s
/// budget, restoring the connection's previous `busy_timeout` afterwards.
/// Clears any stored `retention` alert on success; surfaces `WouldChangeReport`/`Incomplete`
/// to both `RuntimeHealth.retention_warning` and the `alerts` table.
pub async fn run_data_retention(jobs: &ServerJobs) -> Outcome {
    let cutoff_utc = (Utc::now() - chrono::Duration::days(DEFAULT_RETENTION_DAYS))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    run_data_retention_with_cutoff_str_and_budget(
        jobs,
        &cutoff_utc,
        Duration::from_secs(PURGE_BUDGET_SECS),
    )
    .await
}

pub async fn run_data_retention_with_cutoff(jobs: &ServerJobs, cutoff_day: i64) -> Outcome {
    run_data_retention_with_cutoff_and_budget(
        jobs,
        cutoff_day,
        Duration::from_secs(PURGE_BUDGET_SECS),
    )
    .await
}

/// Run `pass` on `conn` under the retention budget: `busy_timeout` set to the budget and a
/// progress handler that interrupts any statement once the deadline passes.
///
/// 3.x `app/database.py:_purge_once` cancels the purge when `asyncio.timeout` expires, not only
/// between steps. SQLite's progress handler interrupts a running statement with
/// SQLITE_INTERRUPT once the deadline passes, so a slow scan cannot hold the write lock past
/// the budget. The commit stays outside the budget, as in 3.x.
fn with_retention_budget<R>(
    conn: &mut Connection,
    budget: Duration,
    pass: impl FnOnce(&mut Connection, Instant) -> R,
) -> R {
    let prev_busy_ms: i64 = conn
        .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
        .unwrap_or(0);
    let _ = conn.busy_timeout(budget);
    let deadline = Instant::now() + budget;
    conn.progress_handler(1_000, Some(move || Instant::now() >= deadline));
    // Cleanup lives in `Drop`, so it runs on every path out of `pass`: success, error, early
    // return and panic, like the `finally` in 3.x `_purge_once`.
    let guard = RetentionBudgetGuard {
        conn,
        prev_busy: Duration::from_millis(prev_busy_ms.max(0) as u64),
    };
    pass(&mut *guard.conn, deadline)
}

/// Restores the shared store connection after a budgeted retention pass.
struct RetentionBudgetGuard<'a> {
    conn: &'a mut Connection,
    prev_busy: Duration,
}

impl Drop for RetentionBudgetGuard<'_> {
    fn drop(&mut self) {
        // Clear the handler first, so the rollback below cannot be interrupted.
        self.conn.progress_handler(0, None::<fn() -> bool>);
        if !self.conn.is_autocommit() {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
        let _ = self.conn.busy_timeout(self.prev_busy);
    }
}

pub async fn run_data_retention_with_cutoff_and_budget(
    jobs: &ServerJobs,
    cutoff_day: i64,
    budget: Duration,
) -> Outcome {
    run_data_retention_inner(jobs, budget, |tx| retain_in_tx(tx, cutoff_day)).await
}

async fn run_data_retention_with_cutoff_str_and_budget(
    jobs: &ServerJobs,
    cutoff_utc: &str,
    budget: Duration,
) -> Outcome {
    run_data_retention_inner(jobs, budget, |tx| retain_in_tx_at(tx, cutoff_utc)).await
}

async fn run_data_retention_inner(
    jobs: &ServerJobs,
    budget: Duration,
    retain_fn: impl FnOnce(
        &Transaction<'_>,
    ) -> Result<cashpilot_account_history::RetainReport, RetainError>,
) -> Outcome {
    let now = Utc::now();
    let result = jobs.store.with_connection_mut(|conn| {
        with_retention_budget(conn, budget, |conn, deadline| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let report = retain_fn(&tx)?;
            if Instant::now() >= deadline {
                return Err(RetainError::Sqlite(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
                    Some("data retention exceeded its 60 s budget".to_owned()),
                )));
            }
            let mut total = report.earnings;
            // `_EXPIRED_PROVIDER_ROWS` (`app/database.py:6497,6614`): expired platforms lose their node_earnings too.
            for platform in &report.removed {
                total += tx.execute("DELETE FROM node_earnings WHERE platform = ?1", [platform])?;
            }
            total += purge_other_expired_in_tx(&tx, now)?;
            if Instant::now() >= deadline {
                return Err(RetainError::Sqlite(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
                    Some("data retention exceeded its 60 s budget".to_owned()),
                )));
            }
            tx.progress_handler(0, None::<fn() -> bool>);
            tx.commit()?;
            Ok(total)
        })
    });

    match result {
        Ok(_deleted) => {
            if let Ok(mut h) = jobs.health.lock() {
                h.retention_warning = None;
            }
            let _ = jobs.store.clear_alerts(Some("retention"), None);
            Outcome::Success
        }
        Err(err @ (RetainError::WouldChangeReport { .. } | RetainError::Incomplete { .. })) => {
            let (subject, figure, day) = match &err {
                RetainError::WouldChangeReport {
                    table,
                    platform,
                    day,
                } => (platform.as_str(), *table, day.as_deref()),
                RetainError::Incomplete { platform } => (platform.as_str(), "earnings", None),
                _ => ("earnings", "earnings", None),
            };
            let locale = jobs
                .health
                .lock()
                .map(|h| h.background_locale.clone())
                .unwrap_or_else(|_| "en".to_owned());
            let msg = format_retention_alert(&locale, subject, figure, day);
            if let Ok(mut h) = jobs.health.lock() {
                h.retention_warning = Some(msg.clone());
            }
            let _ = jobs.store.clear_alerts(Some("retention"), None);
            // 3.x `app/main.py:3060`: `await database.record_alert("retention", refused.platform, message)`
            // stores `category = NULL`.
            let _ = jobs
                .store
                .record_alert("retention", subject, &msg, None, None);
            Outcome::Failed
        }
        Err(_err) => {
            // 3.x `app/main.py:3063-3069`: a deferred budget overrun or generic error must
            // leave any earlier `retention_warning` untouched.
            Outcome::Failed
        }
    }
}

/// Port of `app/exchange_rates.py:fetch_daily_usd_prices`:
/// fetches daily USD prices from CoinGecko's `market_chart` endpoint and keeps ONLY
/// exact 00:00 UTC midnight points (`stamp_ms % 86_400_000 == 0`), so today's trailing
/// live point can never stand in for a historic day.
pub async fn fetch_daily_usd_prices(
    currency: &str,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> BTreeMap<String, f64> {
    let Some(coin) = coingecko_id(currency) else {
        return BTreeMap::new();
    };
    let base = overrides.resolve("exchange_rates", DEFAULT_COINGECKO_BASE);
    let url = format!(
        "{base}/api/v3/coins/{coin}/market_chart?vs_currency=usd&days={RATE_BACKFILL_HISTORY_DAYS}&interval=daily"
    );
    let Ok(resp) = client.get(&url, &[], None, true).await else {
        return BTreeMap::new();
    };
    if resp.status != 200 {
        return BTreeMap::new();
    }
    let data = resp.json();
    let Some(points) = data.get("prices").and_then(|v| v.as_array()) else {
        return BTreeMap::new();
    };
    let mut prices = BTreeMap::new();
    for pair in points {
        let Some(arr) = pair.as_array() else {
            continue;
        };
        if arr.len() < 2 {
            continue;
        }
        let Some(stamp_ms) = arr[0]
            .as_i64()
            .or_else(|| arr[0].as_f64().map(|f| f as i64))
        else {
            continue;
        };
        let Some(price) = arr[1].as_f64() else {
            continue;
        };
        // Only exact 00:00 UTC midnight points are used (`int(stamp) % _DAY_MS == 0`).
        if stamp_ms % DAY_MS != 0 {
            continue;
        }
        if let Some(dt) = DateTime::<Utc>::from_timestamp_millis(stamp_ms) {
            let day = dt.format("%Y-%m-%d").to_string();
            prices.entry(day).or_insert(price);
        }
    }
    prices
}

/// Job 7: `rate_backfill` (`app/main.py:_run_rate_backfill`):
/// finds crypto currencies missing `fx_rate_usd` in `earnings` or `payouts` within the last
/// 365 days, fetches each day's own historical USD price from CoinGecko `market_chart`,
/// and fills only NULL rows matching those exact dates. Never writes today's rate into
/// historic rows.
pub async fn run_rate_backfill(jobs: &ServerJobs) -> Outcome {
    let tickers: Vec<&str> = CRYPTO_IDS.iter().map(|&(code, _)| code).collect();
    let Ok(missing) = jobs
        .store
        .currencies_missing_rates(&tickers, RATE_BACKFILL_HISTORY_DAYS)
    else {
        return Outcome::Failed;
    };
    for currency in missing {
        let prices = fetch_daily_usd_prices(&currency, &jobs.client, &jobs.overrides).await;
        if !prices.is_empty() && jobs.store.fill_missing_rates(&currency, &prices).is_err() {
            return Outcome::Failed;
        }
    }
    Outcome::Success
}

/// Job 10: `db_vacuum` (`app/database.py:vacuum_database`).
pub async fn run_db_vacuum(jobs: &ServerJobs) -> Outcome {
    match jobs.store.vacuum() {
        Ok(()) => Outcome::Success,
        Err(_) => Outcome::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    /// A panic inside the budgeted pass must not leave the progress handler installed, the
    /// budget's busy_timeout in place, or a transaction open on the shared store connection
    /// (3.x `_purge_once` rolls back and cleans up in a `finally`).
    #[test]
    fn retention_budget_is_cleared_when_the_pass_panics() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.busy_timeout(Duration::from_millis(1_234)).unwrap();
        conn.execute_batch("CREATE TABLE t(x INTEGER)").unwrap();

        let panicked = catch_unwind(AssertUnwindSafe(|| {
            with_retention_budget(&mut conn, Duration::ZERO, |conn, _deadline| {
                conn.execute_batch("BEGIN IMMEDIATE; INSERT INTO t VALUES (1);")
                    .unwrap();
                panic!("forced panic inside the retention pass");
            })
        }));
        assert!(panicked.is_err(), "the pass must have panicked");

        // A statement that needs far more than 1 000 VM steps: it fails with SQLITE_INTERRUPT
        // if the expired-deadline progress handler is still installed.
        let n: i64 = conn
            .query_row(
                "WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 100000) \
                 SELECT count(*) FROM c",
                [],
                |row| row.get(0),
            )
            .expect("later statements on the same connection must run normally");
        assert_eq!(n, 100_000);
        assert!(
            conn.is_autocommit(),
            "the open transaction must be rolled back"
        );
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM t", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            rows, 0,
            "the panicked pass must not leave its writes behind"
        );
        let busy: i64 = conn
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(busy, 1_234, "busy_timeout must be restored");
    }
}
