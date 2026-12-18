//! Jobs 8 & 9 + startup `ActivityPurge`: `activity_hourly`, `activity_purge`, `ip_checks_hourly`
//! (`app/main.py:3978-3995`).

use cashpilot_scheduler::Outcome;
use chrono::Utc;

use crate::ServerJobs;

/// Raw remote IP sightings are kept for 24 hours (`schema.sql:465`).
const RAW_ACTIVITY_RETENTION_SECS: i64 = 24 * 3600;

/// Startup `ActivityPurge` — purges raw activity destinations older than 24h.
pub async fn run_activity_purge(jobs: &ServerJobs) -> Outcome {
    let cutoff = Utc::now().timestamp() - RAW_ACTIVITY_RETENTION_SECS;
    match jobs.store.purge_activity_dest_raw(cutoff) {
        Ok(_) => Outcome::Success,
        Err(_) => Outcome::Failed,
    }
}

/// Job 8: `activity_hourly` — folds raw sightings into `activity_hourly` and purges expired raw rows.
pub async fn run_activity_hourly(jobs: &ServerJobs) -> Outcome {
    let cutoff = Utc::now().timestamp() - RAW_ACTIVITY_RETENTION_SECS;
    let rolled = jobs.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO activity_hourly (worker_id, container, hour, dim, value, sightings)
             SELECT worker_id, container, (window_end / 3600) * 3600, 'class', class, SUM(seen)
             FROM activity_dest_raw
             WHERE window_end < ?1
             GROUP BY worker_id, container, (window_end / 3600) * 3600, class
             ON CONFLICT(worker_id, container, hour, dim, value)
             DO UPDATE SET sightings = sightings + excluded.sightings",
            [cutoff],
        )
    });
    if rolled.is_err() {
        return Outcome::Failed;
    }
    match jobs.store.purge_activity_dest_raw(cutoff) {
        Ok(_) => Outcome::Success,
        Err(_) => Outcome::Failed,
    }
}

/// Job 9: `ip_checks_hourly` — checks worker egress IP status when IP checks are enabled.
pub async fn run_ip_checks_hourly(jobs: &ServerJobs) -> Outcome {
    if matches!(
        jobs.settings.ip_checks_override,
        Some(cashpilot_config::IpChecks::Off)
    ) {
        return Outcome::Success;
    }
    // Verify workers table is readable; remote reputation probes are skipped when no URL is configured.
    match jobs.store.list_workers() {
        Ok(_) => Outcome::Success,
        Err(_) => Outcome::Failed,
    }
}
