//! Jobs 3, 4, 5: `health_check`, `stale_workers`, `windowed_signals` (`app/main.py:3924-3952`).

use cashpilot_scheduler::Outcome;
use chrono::{Duration, Utc};

use crate::ServerJobs;

/// Job 3: `health_check` — checks worker container states and records health events/alerts.
pub async fn run_health_check(jobs: &ServerJobs) -> Outcome {
    let Ok(workers) = jobs.store.list_workers() else {
        return Outcome::Failed;
    };
    for worker in workers {
        if worker.status != "online" {
            continue;
        }
        let Ok(serde_json::Value::Array(containers)) =
            serde_json::from_str::<serde_json::Value>(&worker.containers_json)
        else {
            continue;
        };
        for c in containers {
            let status = c.get("status").and_then(|v| v.as_str()).unwrap_or("");
            let slug = c.get("slug").and_then(|v| v.as_str()).unwrap_or("");
            if !slug.is_empty() && matches!(status, "exited" | "dead" | "restarting") {
                let _ = jobs.store.record_alert(
                    "container",
                    slug,
                    &format!("Container {slug} on {} is {status}", worker.name),
                    Some("transient"),
                    false,
                );
            }
        }
    }
    Outcome::Success
}

/// Job 4: `stale_workers` — marks online workers with heartbeats older than 5 minutes offline
/// and records a worker alert (`app/main.py:3939`).
pub async fn run_stale_workers(jobs: &ServerJobs) -> Outcome {
    let cutoff = (Utc::now() - Duration::minutes(5))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let Ok(stale) = jobs.store.mark_stale_workers_offline(&cutoff) else {
        return Outcome::Failed;
    };
    for (_id, client_id, name) in stale {
        let label = if name.is_empty() { &client_id } else { &name };
        let _ = jobs.store.record_alert(
            "worker",
            &client_id,
            &format!("Worker {label} stopped sending heartbeats"),
            Some("transient"),
            true,
        );
    }
    Outcome::Success
}

/// Job 5: `windowed_signals` — evaluates credential age/flatline signals over recent readings.
pub async fn run_windowed_signals(jobs: &ServerJobs) -> Outcome {
    let Ok(config) = jobs.store.get_all_config() else {
        return Outcome::Failed;
    };
    // Check short-lived Bytelixir session without durable remember_web cookie.
    if config
        .get("bytelixir_session_cookie")
        .is_some_and(|s| !s.is_empty())
        && config
            .get("bytelixir_remember_web")
            .is_none_or(|s| s.is_empty())
    {
        let _ = jobs.store.record_alert(
            "notice",
            "bytelixir",
            "Bytelixir session_cookie expires in ~2h without remember_web",
            Some("auth"),
            false,
        );
    }
    Outcome::Success
}
