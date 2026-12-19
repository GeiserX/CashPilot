//! Startup `ActivityPurge` (`app/database.py:purge_activity_raw`).
//!
//! Note: `activity_hourly` is already populated on worker ingest (`app/database.py:6236-6245`);
//! rolling raw sightings up here would double-count. The spike check and ipgeo refresh
//! (`app/main.py:_run_activity_hourly`) are CARRIED in `PLAN.md`.

use cashpilot_scheduler::Outcome;
use chrono::Utc;

use crate::ServerJobs;

/// Startup `ActivityPurge` — deletes `activity_dest_raw` older than 24h, removes activity rows
/// belonging to deleted workers (`activity_dest_raw`, `activity_samples`, `activity_hourly`),
/// and checkpoints the WAL (`PRAGMA wal_checkpoint(TRUNCATE)`).
pub async fn run_activity_purge(jobs: &ServerJobs) -> Outcome {
    match jobs.store.purge_activity_raw(Utc::now().timestamp()) {
        Ok(_) => Outcome::Success,
        Err(_) => Outcome::Failed,
    }
}
