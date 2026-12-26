//! Hourly `ProxyCapResets` job (`app/main.py:_run_proxy_cap_resets`, `_reset_proxy`,
//! `_release_capped_copies`, `app/proxies.py:reset_due`, `reset_state`).
//!
//! 1. Resets proxies whose traffic cap period is due, reading and writing state inside
//!    one `BEGIN IMMEDIATE` transaction so concurrent edits or counter updates are never
//!    overwritten.
//! 2. Retries copies left `stopped_by_cap = 1` on uncapped proxies (e.g., when a worker
//!    was unreachable when an owner lifted a cap), re-reading the proxy definition and
//!    state fresh under each per-copy lock without holding any state lock during the
//!    worker HTTP call, never starting a copy that is being removed (`removing_since`)
//!    or was stopped by the owner (`stopped_by_cap = 0`).

use cashpilot_scheduler::Outcome;
use chrono::{Datelike, NaiveDate, Utc};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

use crate::ServerJobs;
use crate::jobs::windowed_signals::ProxiedStartError;

/// Whether a proxy's traffic cap period is due for a reset (`app/proxies.py:reset_due`).
pub fn reset_due(definition: &Value, state: &Value, today: NaiveDate) -> bool {
    let Some(reset_day) = definition
        .get("reset_day")
        .and_then(Value::as_u64)
        .filter(|&d| (1..=28).contains(&d))
        .map(|d| d as u32)
    else {
        return false;
    };
    let last_reset = state
        .get("period_start")
        .and_then(Value::as_str)
        .and_then(|s| NaiveDate::parse_from_str(s.get(..10).unwrap_or(s), "%Y-%m-%d").ok());

    let cycle_start = if today.day() >= reset_day {
        NaiveDate::from_ymd_opt(today.year(), today.month(), reset_day).unwrap_or(today)
    } else if today.month() == 1 {
        NaiveDate::from_ymd_opt(today.year() - 1, 12, reset_day).unwrap_or(today)
    } else {
        NaiveDate::from_ymd_opt(today.year(), today.month() - 1, reset_day).unwrap_or(today)
    };

    match last_reset {
        None => true,
        Some(prev) => prev < cycle_start,
    }
}

/// Reset a proxy's traffic-period state (`app/proxies.py:reset_state`).
pub fn reset_state(state: &Value, today: NaiveDate) -> Value {
    let mut obj = state.as_object().cloned().unwrap_or_default();
    obj.insert("used_bytes".to_owned(), json!(0));
    obj.insert("period_start".to_owned(), json!(today.to_string()));
    obj.remove("capped_at");
    obj.remove("cap_reason");
    Value::Object(obj)
}

fn is_capped(state: &Value) -> bool {
    state
        .get("capped_at")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

/// Start every `stopped_by_cap = 1` copy of `proxy_id` that is not being removed
/// (`app/main.py:_release_capped_copies`), re-reading the proxy definition and state
/// fresh under each per-copy lock and never holding a DB/state lock during the worker call.
/// Returns `true` on clean completion, `false` if any database operation failed.
async fn release_capped_copies_for_proxy(
    jobs: &ServerJobs,
    proxy_id: i64,
    clear_alert: bool,
) -> bool {
    let mut ok_all = true;
    if clear_alert {
        let store = jobs.store.clone();
        let subj = proxy_id.to_string();
        match tokio::task::spawn_blocking(move || {
            store.clear_alerts(Some("proxy_cap"), Some(&subj))
        })
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                eprintln!(
                    "ProxyCapResets: failed to clear proxy_cap alert for proxy {proxy_id}: {err}"
                );
                ok_all = false;
            }
            Err(err) => {
                eprintln!("ProxyCapResets: clear_alerts task failed for proxy {proxy_id}: {err}");
                ok_all = false;
            }
        }
    }

    let pending_copies: Vec<(i64, String)> = {
        let store = jobs.store.clone();
        match tokio::task::spawn_blocking(move || {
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
        {
            Ok(Ok(rows)) => rows,
            Ok(Err(err)) => {
                eprintln!(
                    "ProxyCapResets: could not list capped copies for proxy {proxy_id}: {err}"
                );
                return false;
            }
            Err(err) => {
                eprintln!(
                    "ProxyCapResets: capped-copy query task failed for proxy {proxy_id}: {err}"
                );
                return false;
            }
        }
    };

    if pending_copies.is_empty() {
        return ok_all;
    }

    for (wid, slug) in pending_copies {
        let _copy_guard = crate::fleet_state::proxied_copy_lock(proxy_id, wid, &slug)
            .lock_owned()
            .await;

        // Re-read proxy definition, proxy state, and copy mark fresh under the per-copy
        // lock (and drop the DB connection before the worker HTTP call).
        let fresh_check: Option<(bool, bool, Value)> = {
            let store = jobs.store.clone();
            let slug_c = slug.clone();
            match tokio::task::spawn_blocking(move || {
                store.with_connection(|c| -> rusqlite::Result<Option<(bool, bool, Value)>> {
                    let pending: i64 = c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM proxied_copies
                         WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3
                           AND stopped_by_cap = 1 AND removing_since IS NULL)",
                        params![proxy_id, wid, slug_c],
                        |r| r.get(0),
                    )?;
                    let proxy_row: Option<(String, String)> = c
                        .query_row(
                            "SELECT definition_encrypted, COALESCE(state, '{}') FROM proxies WHERE id = ?1",
                            [proxy_id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let Some((def_enc, state_raw)) = proxy_row else {
                        return Ok(None);
                    };
                    let state_val =
                        serde_json::from_str::<Value>(&state_raw).unwrap_or_else(|_| json!({}));
                    let uncapped = !is_capped(&state_val);
                    let Ok(def_plain) = store.fernet().decrypt_value(&def_enc) else {
                        return Ok(None);
                    };
                    let Ok(def_val) = serde_json::from_str::<Value>(&def_plain) else {
                        return Ok(None);
                    };
                    Ok(Some((pending == 1, uncapped, def_val)))
                })
            })
            .await
            {
                Ok(Ok(v)) => v,
                Ok(Err(err)) => {
                    eprintln!(
                        "ProxyCapResets: could not re-read proxy {proxy_id} / copy {slug} on worker {wid}: {err}"
                    );
                    ok_all = false;
                    continue;
                }
                Err(err) => {
                    eprintln!(
                        "ProxyCapResets: re-read task failed for proxy {proxy_id} / copy {slug}: {err}"
                    );
                    ok_all = false;
                    continue;
                }
            }
        };
        let Some((still_pending, still_uncapped, fresh_definition)) = fresh_check else {
            return ok_all;
        };
        if !still_uncapped {
            return ok_all;
        }
        if !still_pending {
            continue;
        }

        let Some(caller) = jobs.worker_caller.get() else {
            eprintln!("ProxyCapResets: worker_caller is not bound; cannot start {slug}");
            continue;
        };
        match caller
            .start_proxied_copy(wid, slug.clone(), proxy_id, fresh_definition)
            .await
        {
            Ok(()) => {
                jobs.fleet
                    .clear_proxy_start_needs_approval(proxy_id, wid, &slug);
                // Re-check proxy is still uncapped inside one IMMEDIATE transaction before
                // clearing stopped_by_cap.
                let store = jobs.store.clone();
                let slug_c = slug.clone();
                match tokio::task::spawn_blocking(move || {
                    store.with_connection_mut(|c| -> rusqlite::Result<()> {
                        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
                        let state_raw: Option<String> = tx
                            .query_row("SELECT state FROM proxies WHERE id = ?1", [proxy_id], |r| {
                                r.get(0)
                            })
                            .optional()?;
                        let uncapped = state_raw
                            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                            .is_some_and(|v| !is_capped(&v));
                        if uncapped {
                            tx.execute(
                                "UPDATE proxied_copies SET stopped_by_cap = 0
                                 WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
                                params![proxy_id, wid, slug_c],
                            )?;
                        }
                        tx.commit()
                    })
                })
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        eprintln!(
                            "ProxyCapResets: failed to clear stopped_by_cap for proxy {proxy_id} {slug} on worker {wid}: {err}"
                        );
                        ok_all = false;
                    }
                    Err(err) => {
                        eprintln!(
                            "ProxyCapResets: clear stopped_by_cap task failed for proxy {proxy_id} {slug}: {err}"
                        );
                        ok_all = false;
                    }
                }
            }
            Err(ProxiedStartError::TunnelTripped) => {
                let store = jobs.store.clone();
                let slug_c = slug.clone();
                match tokio::task::spawn_blocking(move || {
                    store.with_connection(|c| {
                        c.execute(
                            "UPDATE proxied_copies SET stopped_by_cap = 0
                             WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
                            params![proxy_id, wid, slug_c],
                        )
                    })
                })
                .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => {
                        eprintln!(
                            "ProxyCapResets: failed to clear stopped_by_cap after tunnel trip for proxy {proxy_id} {slug}: {err}"
                        );
                        ok_all = false;
                    }
                    Err(err) => {
                        eprintln!(
                            "ProxyCapResets: tunnel-trip update task failed for proxy {proxy_id} {slug}: {err}"
                        );
                        ok_all = false;
                    }
                }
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
    ok_all
}

/// Job: `ProxyCapResets` (`app/main.py:_run_proxy_cap_resets`).
pub async fn run_proxy_cap_resets(jobs: &ServerJobs) -> Outcome {
    run_proxy_cap_resets_on(jobs, Utc::now().date_naive()).await
}

enum ProxyAction {
    ResetAndRelease,
    RetryUncapped,
    Skip,
}

/// Deterministic entry point for tests.
pub async fn run_proxy_cap_resets_on(jobs: &ServerJobs, today: NaiveDate) -> Outcome {
    let proxy_ids: Option<Vec<i64>> = {
        let store = jobs.store.clone();
        tokio::task::spawn_blocking(move || {
            store.with_connection(|c| -> rusqlite::Result<Vec<i64>> {
                let mut stmt = c.prepare("SELECT id FROM proxies ORDER BY id")?;
                let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
                rows.collect()
            })
        })
        .await
        .ok()
        .and_then(Result::ok)
    };
    let Some(proxy_ids) = proxy_ids else {
        eprintln!("ProxyCapResets: failed to load proxy ids");
        jobs.mark_job_error_logged(cashpilot_scheduler::Job::ProxyCapResets);
        return Outcome::Failed;
    };

    let mut had_error = false;
    for pid in proxy_ids {
        // Read fresh definition & state and apply any due reset inside ONE IMMEDIATE
        // transaction so concurrent edits or traffic updates are never overwritten.
        let action: ProxyAction = {
            let store = jobs.store.clone();
            match tokio::task::spawn_blocking(move || {
                store.with_connection_mut(|c| -> rusqlite::Result<ProxyAction> {
                    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    let row: Option<(String, String)> = tx
                        .query_row(
                            "SELECT definition_encrypted, COALESCE(state, '{}') FROM proxies WHERE id = ?1",
                            [pid],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let Some((def_enc, state_raw)) = row else {
                        tx.commit()?;
                        return Ok(ProxyAction::Skip);
                    };
                    let Ok(def_plain) = store.fernet().decrypt_value(&def_enc) else {
                        tx.commit()?;
                        return Ok(ProxyAction::Skip);
                    };
                    let Ok(def) = serde_json::from_str::<Value>(&def_plain) else {
                        tx.commit()?;
                        return Ok(ProxyAction::Skip);
                    };
                    let state =
                        serde_json::from_str::<Value>(&state_raw).unwrap_or_else(|_| json!({}));
                    if reset_due(&def, &state, today) {
                        let new_state = reset_state(&state, today);
                        tx.execute(
                            "UPDATE proxies SET state = ?1 WHERE id = ?2",
                            params![new_state.to_string(), pid],
                        )?;
                        tx.commit()?;
                        Ok(ProxyAction::ResetAndRelease)
                    } else if !is_capped(&state) {
                        tx.commit()?;
                        Ok(ProxyAction::RetryUncapped)
                    } else {
                        tx.commit()?;
                        Ok(ProxyAction::Skip)
                    }
                })
            })
            .await
            {
                Ok(Ok(act)) => act,
                Ok(Err(err)) => {
                    eprintln!("ProxyCapResets: failed to check/reset proxy {pid}: {err}");
                    had_error = true;
                    ProxyAction::Skip
                }
                Err(err) => {
                    eprintln!("ProxyCapResets: reset task failed for proxy {pid}: {err}");
                    had_error = true;
                    ProxyAction::Skip
                }
            }
        };

        match action {
            ProxyAction::ResetAndRelease => {
                if !release_capped_copies_for_proxy(jobs, pid, true).await {
                    had_error = true;
                }
            }
            ProxyAction::RetryUncapped => {
                if !release_capped_copies_for_proxy(jobs, pid, false).await {
                    had_error = true;
                }
            }
            ProxyAction::Skip => {}
        }
    }

    if had_error {
        jobs.mark_job_error_logged(cashpilot_scheduler::Job::ProxyCapResets);
        Outcome::Failed
    } else {
        Outcome::Success
    }
}
