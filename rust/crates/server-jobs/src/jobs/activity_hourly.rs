//! Startup step `RefreshActivityBell` and hourly job `ActivityHourly`:
//! 1. Purge raw remote addresses > 24 h and rows of removed workers (`PRAGMA secure_delete = ON`).
//! 2. Detect hourly byte/connection spikes for non-Android workers opted into Activity,
//!    recording bell-only `activity_spike` alerts in `_background_locale`.
//! 3. Refresh `ipgeo.sqlite` when due and at least one worker is opted in.
//! 4. Refresh the live 24-hour Activity bell cache.
//!
//! Port of `app/main.py:_refresh_activity_bell`,
//! `_activity_spikes` (`:15589-15631`), `_run_activity_hourly` (`:15643-15668`),
//! and `app/activity_ui.py:53-58, 223-271`.

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
use cashpilot_scheduler::Outcome;
use cashpilot_store_server::WorkerFullRow;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Value, json};

use crate::ServerJobs;
use crate::jobs::ip_checks::refresh_ipgeo_if_due;
use crate::jobs::stale_workers::is_android_info;
use crate::network_state::ActivityBellEntry;
use crate::notify::{background_locale, device_masks, translate};

pub const SPIKE_COOLDOWN_HOURS: u32 = 12;
pub const SPIKE_MIN_HOURS: usize = 72;
pub const SPIKE_RATIO: f64 = 10.0;
pub const SPIKE_BYTES_FLOOR: f64 = 1024.0 * 1024.0 * 1024.0;
pub const SPIKE_OPENS_FLOOR: f64 = 2000.0;
pub const ACTIVITY_BELL_LIMIT: u32 = 500;

fn is_truthy_flag(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Port of `app/activity_ui.py:enabled(config, worker)`.
pub fn activity_enabled(config: &BTreeMap<String, String>, worker: &WorkerFullRow) -> bool {
    let cid_or_id = if worker.client_id.is_empty() {
        worker.id.to_string()
    } else {
        worker.client_id.clone()
    };
    let keys = [
        format!("worker_{cid_or_id}_activity"),
        format!("worker_{}_activity", worker.id),
    ];
    for key in &keys {
        if let Some(val) = config.get(key)
            && !val.trim().is_empty()
        {
            return is_truthy_flag(val);
        }
    }
    false
}

fn median_f64(mut vals: Vec<f64>) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        Some(vals[mid])
    } else {
        Some((vals[mid - 1] + vals[mid]) / 2.0)
    }
}

/// Port of `app/activity_ui.py:spike(history, latest, floor)`.
pub fn is_spike(history: &[Option<f64>], latest: Option<f64>, floor: f64) -> bool {
    let Some(latest) = latest else {
        return false;
    };
    let usable: Vec<f64> = history.iter().copied().flatten().collect();
    if usable.len() < SPIKE_MIN_HOURS {
        return false;
    }
    let Some(med) = median_f64(usable) else {
        return false;
    };
    latest > floor && latest > SPIKE_RATIO * med
}

/// Port of `app/activity_ui.py:human_bytes`.
pub fn human_bytes(mut n: f64) -> String {
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if n.abs() < 1024.0 || unit == "TiB" {
            return if unit == "B" {
                format!("{} B", n as i64)
            } else {
                format!("{n:.1} {unit}")
            };
        }
        n /= 1024.0;
    }
    format!("{n:.1} TiB")
}

/// Startup step `RefreshActivityBell` (`app/main.py:_refresh_activity_bell`).
pub fn refresh_activity_bell(jobs: &ServerJobs, now: DateTime<Utc>) {
    let masks = device_masks(&jobs.catalog, None);
    let Ok(stored) = jobs.store.with_connection_mut(|conn| {
        let ns = NotificationStore::new(conn, &masks)?;
        ns.list_alerts(ACTIVITY_BELL_LIMIT)
    }) else {
        return;
    };
    let cutoff = (now - ChronoDuration::days(1))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut bell = Vec::new();
    for a in stored {
        if !a.kind.starts_with("activity_") || a.created_at.replace('T', " ") < cutoff {
            continue;
        }
        if !seen.insert(a.subject.clone()) {
            continue;
        }
        let platform = a.subject.split(':').nth(1).unwrap_or(&a.subject).to_owned();
        bell.push(ActivityBellEntry {
            kind: a.kind,
            platform,
            subject: a.subject,
            error: a.message,
        });
    }
    jobs.activity_bell.set(bell);
}

/// Port of `app/main.py:_activity_spikes`.
fn check_activity_spikes(jobs: &ServerJobs, workers: &[WorkerFullRow], now: DateTime<Utc>) {
    let now_secs = now.timestamp();
    let last_hour = now_secs.div_euclid(3600) * 3600 - 3600;
    let since = last_hour - 7 * 86_400;
    let opens = jobs
        .store
        .get_activity_opens_hourly(since)
        .unwrap_or_default();
    let locale = background_locale(jobs);
    let masks = device_masks(&jobs.catalog, None);

    for w in workers {
        let cid = if w.client_id.is_empty() {
            w.id.to_string()
        } else {
            w.client_id.clone()
        };
        let box_name = if w.name.is_empty() {
            cid.as_str()
        } else {
            w.name.as_str()
        };
        let mut per: BTreeMap<(String, &'static str), BTreeMap<i64, Option<f64>>> = BTreeMap::new();
        if let Ok(usage) = jobs.store.get_usage_hourly_bytes_for_worker(since, w.id) {
            for r in usage {
                per.entry((r.container.clone(), "received"))
                    .or_default()
                    .insert(r.hour, r.rx_bytes.map(|v| v as f64));
                per.entry((r.container, "sent"))
                    .or_default()
                    .insert(r.hour, r.tx_bytes.map(|v| v as f64));
            }
        }
        for r in &opens {
            if r.worker_id == w.id {
                per.entry((r.container.clone(), "opens"))
                    .or_default()
                    .insert(r.hour, r.opens.map(|v| v as f64));
            }
        }

        for ((container, what), hours) in per {
            let latest = hours.get(&last_hour).copied().flatten();
            let history: Vec<Option<f64>> = hours
                .iter()
                .filter(|&(&h, _)| h < last_hour)
                .map(|(_, &v)| v)
                .collect();
            let floor = if what == "opens" {
                SPIKE_OPENS_FLOOR
            } else {
                SPIKE_BYTES_FLOOR
            };
            if !is_spike(&history, latest, floor) {
                continue;
            }
            let latest_val = latest.unwrap_or(0.0);
            let message = translate(
                &locale,
                "alert.activity.spike",
                &[
                    ("box", json!(box_name)),
                    ("container", json!(container)),
                    ("what", json!(what)),
                    ("count", json!(latest_val as i64)),
                    ("amount", json!(human_bytes(latest_val))),
                    ("ratio", json!(SPIKE_RATIO as i64)),
                ],
            );
            let kind_suffix = if what == "opens" { "opens" } else { "bytes" };
            let subject = format!("{cid}:{container}:{kind_suffix}");
            let mut alert = StoreAlert::new("activity_spike", &subject, &message);
            alert.cooldown_hours = SPIKE_COOLDOWN_HOURS;
            let _ = jobs.store.with_connection_mut(|conn| {
                let mut ns = NotificationStore::new(conn, &masks)?;
                ns.record_alert(&alert, now)
            });
        }
    }
}

/// Job: `ActivityHourly` (`app/main.py:_run_activity_hourly`).
pub async fn run_activity_hourly(jobs: &ServerJobs) -> Outcome {
    run_activity_hourly_at(jobs, Utc::now(), None).await
}

/// Deterministic entry point for tests.
pub async fn run_activity_hourly_at(
    jobs: &ServerJobs,
    now: DateTime<Utc>,
    ipgeo_min_rows_override: Option<usize>,
) -> Outcome {
    let mut had_error = false;

    // 1. Always purge raw addresses past 24 h and rows of removed boxes; log and continue
    //    on failure so spike alerts, ipgeo refresh, and bell updates still run.
    let purge_res = {
        let store = jobs.store.clone();
        let ts = now.timestamp();
        tokio::task::spawn_blocking(move || store.purge_activity_raw(ts))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()))
    };
    if let Err(err) = purge_res {
        eprintln!("Activity raw address purge failed: {err}");
        jobs.mark_job_error_logged(cashpilot_scheduler::Job::ActivityHourly);
        had_error = true;
    }

    // 2. Find non-Android workers opted into Activity (on the blocking pool).
    let loaded = {
        let store = jobs.store.clone();
        tokio::task::spawn_blocking(move || {
            let config = store.get_all_config().map_err(|e| e.to_string())?;
            let workers = store.list_workers_full().map_err(|e| e.to_string())?;
            Ok::<_, String>((config, workers))
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r)
    };
    let (config, workers) = match loaded {
        Ok(pair) => pair,
        Err(err) => {
            eprintln!("ActivityHourly: failed to load config/workers: {err}");
            jobs.mark_job_error_logged(cashpilot_scheduler::Job::ActivityHourly);
            return Outcome::Failed;
        }
    };
    let opted: Vec<WorkerFullRow> = workers
        .into_iter()
        .filter(|w| {
            let info: Value = serde_json::from_str(&w.system_info_json).unwrap_or(Value::Null);
            !is_android_info(&info) && activity_enabled(&config, w)
        })
        .collect();

    // 3. Spike detection + ipgeo refresh when at least one worker is opted in.
    if !opted.is_empty() {
        let jobs_c = jobs.clone();
        let opted_c = opted.clone();
        let _ = tokio::task::spawn_blocking(move || {
            check_activity_spikes(&jobs_c, &opted_c, now);
        })
        .await;
        let now_u64 = u64::try_from(now.timestamp().max(0)).unwrap_or(0);
        let _ = refresh_ipgeo_if_due(jobs, now_u64, ipgeo_min_rows_override).await;
    }

    // 4. Refresh the live 24h Activity bell cache.
    {
        let jobs_c = jobs.clone();
        let _ = tokio::task::spawn_blocking(move || {
            refresh_activity_bell(&jobs_c, now);
        })
        .await;
    }
    if had_error {
        Outcome::Failed
    } else {
        Outcome::Success
    }
}
