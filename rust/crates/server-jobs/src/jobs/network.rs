//! Startup `ActivityPurge` (`app/database.py:purge_activity_raw`) and hourly
//! `PrivacyPurge` (24 h raw activity purge + 30-day IP-check cache purge,
//! both with `PRAGMA secure_delete = ON`).
//!
//! Note: `activity_hourly` spike detection / ipgeo refresh (`app/main.py:_run_activity_hourly`)
//! and `ip_checks_hourly` list / ipgeo refresh (`app/main.py:_run_ip_checks_hourly`) remain
//! CARRIED in `rust/docs/b17b-p3-t1-PLAN.md`.

use cashpilot_scheduler::Outcome;
use chrono::Utc;

use crate::ServerJobs;

/// Startup `ActivityPurge` — deletes `activity_dest_raw` older than 24 h, removes activity rows
/// belonging to deleted workers (`activity_dest_raw`, `activity_samples`, `activity_hourly`)
/// with `PRAGMA secure_delete = ON`, and checkpoints the WAL (`PRAGMA wal_checkpoint(TRUNCATE)`).
pub async fn run_activity_purge(jobs: &ServerJobs) -> Outcome {
    match jobs.store.purge_activity_raw(Utc::now().timestamp()) {
        Ok(_) => Outcome::Success,
        Err(_) => Outcome::Failed,
    }
}

/// Hourly `PrivacyPurge` — enforces both privacy retention guarantees every hour:
/// 1. `activity_dest_raw` older than 24 h + orphaned worker activity rows (`PRAGMA secure_delete = ON`),
/// 2. 30-day `ipq-cache.sqlite` purge (`app/ip_quality.py:purge`, `PRAGMA secure_delete = ON`).
pub async fn run_privacy_purge(jobs: &ServerJobs) -> Outcome {
    run_privacy_purge_at(jobs, Utc::now().timestamp()).await
}

pub async fn run_privacy_purge_at(jobs: &ServerJobs, now_unix: i64) -> Outcome {
    let activity = jobs.store.purge_activity_raw(now_unix);
    let ip_checks = jobs.store.purge_ip_checks_cache(now_unix as f64);
    match (activity, ip_checks) {
        (Ok(_), Ok(_)) => Outcome::Success,
        _ => Outcome::Failed,
    }
}
