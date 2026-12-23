//! Job: `StaleWorkers` — mark stale workers offline, purge unenrolled workers
//! offline > 1 hour, push localized offline alerts once per episode (with 6 h
//! per-worker push floor), and clear offline alerts only after sustained
//! recovery (3 consecutive online sweeps).
//!
//! Port of `app/main.py:_check_stale_workers` (`:3010-3094`),
//! `_raise_worker_offline_alert` (`:3556-3597`), `_worker_id_now` (`:3537-3552`),
//! and `_stale_after_seconds` (`:3616-3631`).

use std::time::Instant;

use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
use cashpilot_scheduler::Outcome;
use cashpilot_store_server::WorkerFullRow;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Value, json};

use crate::ServerJobs;
use crate::fleet_state::{STREAK_CLEARED, SUSTAINED_RECOVERY_SWEEPS, WORKER_OFFLINE_PUSH_COOLDOWN};
use crate::notify::{background_locale, device_masks, spawn_push_alert, translate};
use crate::startup::parse_timestamp;

/// Docker / Desktop worker stale threshold (`app/constants.py:STALE_WORKER_SECONDS = 180`).
pub const STALE_WORKER_SECONDS: i64 = 180;
/// Android phone stale threshold (`app/main.py:STALE_ANDROID_WORKER_SECONDS = 45 * 60`).
pub const STALE_ANDROID_WORKER_SECONDS: i64 = 45 * 60;
/// Purge threshold for never-enrolled offline workers (`1 hour`).
pub const PURGE_UNENROLLED_AFTER_SECS: i64 = 3600;

pub(crate) fn is_android_info(info: &Value) -> bool {
    if info.get("device_type").and_then(Value::as_str) == Some("android") {
        return true;
    }
    info.get("os")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("android"))
}

pub(crate) fn stale_after_seconds(worker: &WorkerFullRow) -> i64 {
    let info: Value = serde_json::from_str(&worker.system_info_json).unwrap_or(Value::Null);
    if is_android_info(&info) {
        STALE_ANDROID_WORKER_SECONDS
    } else {
        STALE_WORKER_SECONDS
    }
}

fn worker_cid(w: &WorkerFullRow) -> String {
    if !w.client_id.is_empty() {
        w.client_id.clone()
    } else {
        w.name.clone()
    }
}

/// Follow a phone `client_id` move after writing an alert (`_worker_id_now`, `main.py:3537-3552`).
fn worker_id_now(jobs: &ServerJobs, worker_id: i64, cid: &str) -> String {
    let Ok(Some(current)) = jobs.store.get_worker_client_id(worker_id) else {
        return cid.to_owned();
    };
    if current.is_empty() || current == cid {
        return cid.to_owned();
    }
    let masks = device_masks(&jobs.catalog, None);
    let _ = jobs.store.with_connection_mut(|conn| {
        let ns = NotificationStore::new(conn, &masks)?;
        ns.move_worker_alerts(cid, &current)
    });
    jobs.fleet.rename_worker_client_id(cid, &current);
    current
}

fn raise_worker_offline_alert(
    jobs: &ServerJobs,
    w: &WorkerFullRow,
    now_utc: DateTime<Utc>,
    now_mono: Instant,
) {
    let initial_cid = worker_cid(w);
    let locale = background_locale(jobs);
    let minutes = stale_after_seconds(w) / 60;
    let display_name = if w.name.is_empty() {
        initial_cid.as_str()
    } else {
        w.name.as_str()
    };
    let msg = translate(
        &locale,
        "alert.worker.offline",
        &[("name", json!(display_name)), ("minutes", json!(minutes))],
    );
    let masks = device_masks(&jobs.catalog, None);
    let alert_id = jobs
        .store
        .with_connection_mut(|conn| {
            let mut ns = NotificationStore::new(conn, &masks)?;
            ns.record_alert(&StoreAlert::new("worker", &initial_cid, &msg), now_utc)
        })
        .ok()
        .flatten();
    let cid = worker_id_now(jobs, w.id, &initial_cid);
    if let Some(alert_id) = alert_id {
        let allow_push = {
            let mut g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
            let allowed = g.worker_last_offline_push.get(&cid).is_none_or(|last| {
                now_mono.saturating_duration_since(*last) >= WORKER_OFFLINE_PUSH_COOLDOWN
            });
            if allowed {
                g.worker_last_offline_push.insert(cid.clone(), now_mono);
            }
            allowed
        };
        if allow_push {
            let title = translate(
                &locale,
                "alert.title.worker_offline",
                &[("name", json!(display_name))],
            );
            spawn_push_alert(jobs, "worker", &cid, &title, &msg, alert_id, None, now_utc);
        }
    }
}

pub async fn run_stale_workers(jobs: &ServerJobs) -> Outcome {
    run_stale_workers_at(jobs, Utc::now(), Instant::now()).await
}

/// Deterministic entry point for tests (custom UTC wall clock + monotonic clock).
pub async fn run_stale_workers_at(
    jobs: &ServerJobs,
    now_utc: DateTime<Utc>,
    now_mono: Instant,
) -> Outcome {
    let jobs = jobs.clone();
    tokio::task::spawn_blocking(move || run_stale_workers_sync(&jobs, now_utc, now_mono))
        .await
        .unwrap_or(Outcome::Failed)
}

fn run_stale_workers_sync(jobs: &ServerJobs, now_utc: DateTime<Utc>, now_mono: Instant) -> Outcome {
    let Ok(workers) = jobs.store.list_workers_full() else {
        return Outcome::Failed;
    };
    let purge_cutoff = now_utc - ChronoDuration::seconds(PURGE_UNENROLLED_AFTER_SECS);
    let masks = device_masks(&jobs.catalog, None);

    for w in &workers {
        let Some(last_hb) = w.last_heartbeat.as_deref().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(last) = parse_timestamp(Some(last_hb)) else {
            continue;
        };
        let cid = worker_cid(w);
        let cutoff = now_utc - ChronoDuration::seconds(stale_after_seconds(w));

        if w.status == "online" && last < cutoff {
            if let Ok(mut g) = jobs.fleet.inner.lock() {
                g.worker_online_streak.remove(&cid);
            }
            match jobs.store.mark_worker_offline_if_unchanged(w.id, last_hb) {
                Ok(true) => {
                    eprintln!("Marked stale worker '{}' (id={}) offline", w.name, w.id);
                    raise_worker_offline_alert(jobs, w, now_utc, now_mono);
                }
                Ok(false) => {
                    // Recovery heartbeat won the race.
                }
                Err(_) => {}
            }
        } else if w.status == "offline" {
            if let Ok(mut g) = jobs.fleet.inner.lock() {
                g.worker_online_streak.remove(&cid);
            }
            if last < purge_cutoff && !w.has_api_key {
                let mut secret_keys: std::collections::BTreeSet<String> =
                    std::collections::BTreeSet::new();
                for svc in jobs.catalog.services() {
                    if let Some(env) = svc
                        .data()
                        .get("docker")
                        .and_then(|d| d.get("env"))
                        .and_then(Value::as_array)
                    {
                        for var in env.iter().filter_map(Value::as_object) {
                            if var.get("secret") == Some(&Value::Bool(true))
                                && let Some(k) = var.get("key").and_then(Value::as_str)
                            {
                                secret_keys.insert(k.to_owned());
                            }
                        }
                    }
                }
                let mut id_keys: std::collections::BTreeMap<String, Vec<String>> =
                    std::collections::BTreeMap::new();
                for svc in jobs.catalog.services() {
                    let Some(env) = svc
                        .data()
                        .get("docker")
                        .and_then(|d| d.get("env"))
                        .and_then(Value::as_array)
                    else {
                        continue;
                    };
                    let mut keys = Vec::new();
                    for var in env.iter().filter_map(Value::as_object) {
                        if (var.get("per_device") == Some(&Value::Bool(true))
                            || var.get("identifier") == Some(&Value::Bool(true)))
                            && let Some(k) = var
                                .get("key")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty() && !secret_keys.contains(*s))
                            && !keys.iter().any(|existing: &String| existing == k)
                        {
                            keys.push(k.to_owned());
                        }
                    }
                    if !keys.is_empty() {
                        id_keys.insert(svc.slug().to_owned(), keys);
                    }
                }
                if let Ok(true) = jobs
                    .store
                    .delete_stale_unenrolled_worker_with_identities_tx(w.id, last_hb, &id_keys)
                {
                    eprintln!(
                        "Purged stale unenrolled worker '{}' (id={}) after 1h offline",
                        w.name, w.id
                    );
                }
            } else {
                raise_worker_offline_alert(jobs, w, now_utc, now_mono);
            }
        } else if w.status == "online" {
            let should_clear = {
                let mut g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
                let streak = *g.worker_online_streak.get(&cid).unwrap_or(&0);
                if streak == STREAK_CLEARED {
                    false
                } else {
                    let next = streak + 1;
                    g.worker_online_streak.insert(cid.clone(), next);
                    next >= SUSTAINED_RECOVERY_SWEEPS
                }
            };
            if should_clear {
                let cleared = jobs.store.with_connection_mut(|conn| {
                    let ns = NotificationStore::new(conn, &masks)?;
                    ns.clear_alerts(Some("worker"), Some(&cid))
                });
                if cleared.is_ok()
                    && let Ok(mut g) = jobs.fleet.inner.lock()
                {
                    g.worker_online_streak.insert(cid, STREAK_CLEARED);
                }
            }
        }
    }

    Outcome::Success
}
