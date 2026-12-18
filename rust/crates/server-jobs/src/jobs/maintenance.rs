//! Jobs 6, 7, 10: `data_retention` (wired to `account_history::retain` with `busy_timeout`
//! and health warning surfacing per CARRIED.md), `rate_backfill`, and `db_vacuum`.

use std::time::Duration;

use cashpilot_account_history::{RetainError, retain};
use cashpilot_scheduler::Outcome;
use chrono::Utc;

use crate::ServerJobs;

/// Default retention window (400 days, matching Python `app/main.py`).
pub const DEFAULT_RETENTION_DAYS: i64 = 400;

/// Job 6: `data_retention` — runs `account_history::retain` with a SQLite `busy_timeout`.
/// On `RetainError::WouldChangeReport` or `RetainError::Incomplete`, surfaces the failure
/// to both `RuntimeHealth.retention_warning` AND the durable `alerts` table (never just a log line).
pub async fn run_data_retention(jobs: &ServerJobs) -> Outcome {
    let today_days = Utc::now().timestamp().div_euclid(86_400);
    let cutoff = today_days - DEFAULT_RETENTION_DAYS;
    run_data_retention_with_cutoff(jobs, cutoff).await
}

pub async fn run_data_retention_with_cutoff(jobs: &ServerJobs, cutoff_day: i64) -> Outcome {
    let result = jobs.store.with_connection_mut(|conn| {
        // CARRIED.md: retention takes BEGIN IMMEDIATE even on a no-op; ensure busy_timeout is set.
        let _ = conn.busy_timeout(Duration::from_secs(30));
        retain(conn, cutoff_day)
    });
    match result {
        Ok(_report) => {
            if let Ok(mut h) = jobs.health.lock() {
                h.retention_warning = None;
            }
            Outcome::Success
        }
        Err(err @ (RetainError::WouldChangeReport { .. } | RetainError::Incomplete { .. })) => {
            let msg = format!("Data retention stopped safely: {err}");
            if let Ok(mut h) = jobs.health.lock() {
                h.retention_warning = Some(msg.clone());
            }
            let subject = match &err {
                RetainError::WouldChangeReport { platform, .. }
                | RetainError::Incomplete { platform } => platform.as_str(),
                _ => "earnings",
            };
            let _ = jobs
                .store
                .record_alert("retention", subject, &msg, Some("shape"), true);
            Outcome::Failed
        }
        Err(err) => {
            let msg = format!("Data retention failed: {err}");
            if let Ok(mut h) = jobs.health.lock() {
                h.retention_warning = Some(msg);
            }
            Outcome::Failed
        }
    }
}

/// Job 7: `rate_backfill` — backfills missing `fx_rate_usd` on unpriced `earnings` rows
/// using the cached USD exchange rates (`app/main.py:3966`).
pub async fn run_rate_backfill(jobs: &ServerJobs) -> Outcome {
    let Ok(unpriced) = jobs.store.list_unpriced_earnings(200) else {
        return Outcome::Failed;
    };
    let rates = jobs
        .health
        .lock()
        .map(|h| h.exchange_rates_usd.clone())
        .unwrap_or_default();
    for row in unpriced {
        let rate = if row.currency.eq_ignore_ascii_case("USD") {
            Some(1.0)
        } else {
            rates.get(&row.currency.to_ascii_uppercase()).copied()
        };
        if let Some(fx) = rate.filter(|v| v.is_finite() && *v > 0.0) {
            let _ = jobs.store.backfill_earning_fx_rate(row.id, fx);
        }
    }
    Outcome::Success
}

/// Job 10: `db_vacuum` — runs SQLite `VACUUM` (`app/main.py:4000`).
pub async fn run_db_vacuum(jobs: &ServerJobs) -> Outcome {
    match jobs.store.vacuum() {
        Ok(()) => Outcome::Success,
        Err(_) => Outcome::Failed,
    }
}
