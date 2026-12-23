//! Hourly `ProxyCapResets` job (`app/main.py:_run_proxy_cap_resets`, `_reset_proxy`,
//! `_release_capped_copies`, `_restart_capped_copies`; `app/proxies.py:reset_due`, `reset_state`).
//!
//! Starts a new traffic period for every proxy whose reset day has arrived, releases
//! copies stopped by the cap under the shared per-copy lock, and also retries copies
//! still marked `stopped_by_cap = 1` on uncapped proxies (e.g., when a worker was
//! unreachable when the owner lifted the cap).

use std::collections::BTreeMap;

use cashpilot_scheduler::Outcome;
use chrono::{Datelike, NaiveDate, Utc};
use rusqlite::params;
use serde_json::{Value, json};

use crate::ServerJobs;
use crate::jobs::windowed_signals::ProxiedStartError;

/// Port of `app/proxies.py:reset_state`.
pub fn reset_state(state: &Value, today: NaiveDate) -> Value {
    let mut obj = state.as_object().cloned().unwrap_or_default();
    obj.insert("used_bytes".to_owned(), json!(0));
    obj.insert("period_start".to_owned(), json!(today.to_string()));
    obj.remove("capped_at");
    obj.remove("cap_reason");
    Value::Object(obj)
}

/// Port of `app/proxies.py:reset_due`.
pub fn reset_due(definition: &Value, state: &Value, today: NaiveDate) -> bool {
    let Some(day) = definition
        .get("reset_day")
        .and_then(Value::as_u64)
        .and_then(|d| u32::try_from(d).ok())
        .filter(|&d| d >= 1)
    else {
        return false;
    };
    let clamp_date = |year: i32, month: u32, d: u32| -> NaiveDate {
        let mut try_d = d.min(31);
        while try_d >= 1 {
            if let Some(dt) = NaiveDate::from_ymd_opt(year, month, try_d) {
                return dt;
            }
            try_d -= 1;
        }
        NaiveDate::from_ymd_opt(year, month, 1).unwrap()
    };
    let boundary = if today.day() >= day {
        clamp_date(today.year(), today.month(), day)
    } else {
        let (prev_year, prev_month) = if today.month() == 1 {
            (today.year() - 1, 12)
        } else {
            (today.year(), today.month() - 1)
        };
        clamp_date(prev_year, prev_month, day)
    };
    let Some(start_str) = state.get("period_start").and_then(Value::as_str) else {
        return true;
    };
    match NaiveDate::parse_from_str(start_str.trim(), "%Y-%m-%d") {
        Ok(start) => start < boundary,
        Err(_) => true,
    }
}

fn is_capped(state: &Value) -> bool {
    state
        .get("capped_at")
        .is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.is_empty()))
}

fn copy_reported_running(worker_system_info: &Value, proxy_id: i64, slug: &str) -> bool {
    let Some(entries) = worker_system_info.get("proxied").and_then(Value::as_array) else {
        return false;
    };
    entries.iter().filter_map(Value::as_object).any(|e| {
        let pid_ok = e.get("proxy_id").and_then(Value::as_i64) == Some(proxy_id);
        let slug_ok = e
            .get("slug")
            .and_then(Value::as_str)
            .or_else(|| e.get("service").and_then(Value::as_str))
            == Some(slug);
        if !pid_ok || !slug_ok {
            return false;
        }
        let s = e.get("status").and_then(Value::as_str).unwrap_or_default();
        let ts = e
            .get("tunnel_status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        matches!(s, "running" | "restarting") || matches!(ts, "running" | "restarting")
    })
}

async fn release_capped_copies_for_proxy(
    jobs: &ServerJobs,
    proxy_id: i64,
    definition: &Value,
    worker_infos: &BTreeMap<i64, Value>,
    clear_alert: bool,
) {
    if clear_alert {
        let store = jobs.store.clone();
        let subj = proxy_id.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            store.with_connection(|c| {
                c.execute(
                    "DELETE FROM alerts WHERE kind = 'proxy_cap' AND subject = ?1",
                    [subj],
                )
            })
        })
        .await;
    }

    let pending_copies: Vec<(i64, String)> = {
        let store = jobs.store.clone();
        tokio::task::spawn_blocking(move || {
            store.with_connection(|c| -> rusqlite::Result<Vec<(i64, String)>> {
                let mut stmt = c.prepare(
                    "SELECT worker_id, slug FROM proxied_copies
                     WHERE proxy_id = ?1 AND stopped_by_cap = 1 AND removing_since IS NULL
                     ORDER BY worker_id, slug",
                )?;
                let rows = stmt.query_map([proxy_id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?;
                rows.collect()
            })
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
    };

    if pending_copies.is_empty() {
        return;
    }

    for (wid, slug) in pending_copies {
        let _copy_guard = crate::fleet_state::proxied_copy_lock(proxy_id, wid, &slug)
            .lock_owned()
            .await;

        // Re-check DB state inside the per-copy lock: proxy may have re-capped or copy
        // may now be removing/cleared.
        let (still_pending, still_uncapped) = {
            let store = jobs.store.clone();
            let slug_c = slug.clone();
            tokio::task::spawn_blocking(move || {
                store.with_connection(|c| -> rusqlite::Result<(bool, bool)> {
                    let pending: i64 = c
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM proxied_copies
                             WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3
                               AND stopped_by_cap = 1 AND removing_since IS NULL)",
                            params![proxy_id, wid, slug_c],
                            |r| r.get(0),
                        )
                        .unwrap_or(0);
                    let state_raw: Option<String> = c
                        .query_row("SELECT state FROM proxies WHERE id = ?1", [proxy_id], |r| {
                            r.get(0)
                        })
                        .ok();
                    let uncapped = state_raw
                        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                        .is_some_and(|v| !is_capped(&v));
                    Ok((pending == 1, uncapped))
                })
            })
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or((false, false))
        };
        if !still_uncapped {
            return;
        }
        if !still_pending {
            continue;
        }

        // If the worker's heartbeat already reports this copy running, clear stopped_by_cap
        // without issuing a redundant start.
        if worker_infos
            .get(&wid)
            .is_some_and(|info| copy_reported_running(info, proxy_id, &slug))
        {
            let store = jobs.store.clone();
            let slug_c = slug.clone();
            let _ = tokio::task::spawn_blocking(move || {
                store.with_connection(|c| {
                    c.execute(
                        "UPDATE proxied_copies SET stopped_by_cap = 0
                         WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
                        params![proxy_id, wid, slug_c],
                    )
                })
            })
            .await;
            continue;
        }

        let Some(caller) = jobs.worker_caller.get() else {
            eprintln!("ProxyCapResets: worker_caller is not bound; cannot start {slug}");
            continue;
        };
        match caller
            .start_proxied_copy(wid, slug.clone(), proxy_id, definition.clone())
            .await
        {
            Ok(()) => {
                jobs.fleet
                    .clear_proxy_start_needs_approval(proxy_id, wid, &slug);
                // Re-check proxy is still uncapped before clearing stopped_by_cap.
                let store = jobs.store.clone();
                let slug_c = slug.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    store.with_connection(|c| -> rusqlite::Result<()> {
                        let state_raw: Option<String> = c
                            .query_row("SELECT state FROM proxies WHERE id = ?1", [proxy_id], |r| {
                                r.get(0)
                            })
                            .ok();
                        let uncapped = state_raw
                            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                            .is_some_and(|v| !is_capped(&v));
                        if uncapped {
                            c.execute(
                                "UPDATE proxied_copies SET stopped_by_cap = 0
                                 WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
                                params![proxy_id, wid, slug_c],
                            )?;
                        }
                        Ok(())
                    })
                })
                .await;
            }
            Err(ProxiedStartError::TunnelTripped) => {
                let store = jobs.store.clone();
                let slug_c = slug.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    store.with_connection(|c| {
                        c.execute(
                            "UPDATE proxied_copies SET stopped_by_cap = 0
                             WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
                            params![proxy_id, wid, slug_c],
                        )
                    })
                })
                .await;
            }
            Err(ProxiedStartError::NeedsApproval) => {
                jobs.fleet
                    .record_proxy_start_needs_approval(proxy_id, wid, &slug);
            }
            Err(ProxiedStartError::Other(code)) => {
                eprintln!(
                    "ProxyCapResets: could not restart {slug} through proxy {proxy_id} on worker {wid} (HTTP {code}); will retry"
                );
            }
        }
    }
}

/// Job: `ProxyCapResets` (`app/main.py:_run_proxy_cap_resets`).
pub async fn run_proxy_cap_resets(jobs: &ServerJobs) -> Outcome {
    run_proxy_cap_resets_on(jobs, Utc::now().date_naive()).await
}

type ProxyRow = (i64, String, String);
type LoadedProxiesAndWorkers = (Vec<ProxyRow>, BTreeMap<i64, Value>);

/// Deterministic entry point for tests.
pub async fn run_proxy_cap_resets_on(jobs: &ServerJobs, today: NaiveDate) -> Outcome {
    let loaded = {
        let store = jobs.store.clone();
        tokio::task::spawn_blocking(move || {
            store.with_connection(|c| -> rusqlite::Result<LoadedProxiesAndWorkers> {
                let mut p_stmt = c.prepare(
                    "SELECT id, definition_encrypted, COALESCE(state, '{}') FROM proxies ORDER BY id",
                )?;
                let proxies: Vec<ProxyRow> = p_stmt
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                        .collect::<rusqlite::Result<_>>()?;
                    let mut w_stmt =
                        c.prepare("SELECT id, COALESCE(system_info, '{}') FROM workers")?;
                    let mut w_map = BTreeMap::new();
                    for row in w_stmt.query_map([], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                    })? {
                        let (id, raw) = row?;
                        let val = serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null);
                        w_map.insert(id, val);
                    }
                    Ok((proxies, w_map))
                },
            )
        })
        .await
        .ok()
        .and_then(Result::ok)
    };
    let Some((proxies, worker_infos)) = loaded else {
        eprintln!("ProxyCapResets: failed to load proxies");
        return Outcome::Failed;
    };

    for (pid, def_enc, state_raw) in proxies {
        let Ok(def_plain) = jobs.store.fernet().decrypt_value(&def_enc) else {
            continue;
        };
        let Ok(def) = serde_json::from_str::<Value>(&def_plain) else {
            continue;
        };
        let state = serde_json::from_str::<Value>(&state_raw).unwrap_or_else(|_| json!({}));
        if reset_due(&def, &state, today) {
            let new_state = reset_state(&state, today);
            let store = jobs.store.clone();
            let new_state_str = new_state.to_string();
            let saved = tokio::task::spawn_blocking(move || {
                store.with_connection(|c| {
                    c.execute(
                        "UPDATE proxies SET state = ?1 WHERE id = ?2",
                        params![new_state_str, pid],
                    )
                })
            })
            .await
            .is_ok_and(|r| r.is_ok());
            if saved {
                release_capped_copies_for_proxy(jobs, pid, &def, &worker_infos, true).await;
            }
        } else if !is_capped(&state) {
            // Uncapped proxy may still have copies stuck with `stopped_by_cap = 1` if the worker
            // was unreachable when the cap was lifted; retry them now.
            release_capped_copies_for_proxy(jobs, pid, &def, &worker_infos, false).await;
        }
    }

    Outcome::Success
}
