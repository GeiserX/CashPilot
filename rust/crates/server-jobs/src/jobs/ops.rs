//! Jobs 14, 15, 16, 18, 19: `proxy_cap_resets`, `obligations`, `exchange_rates`,
//! `claims_tick`, and `restore_sweep` (`app/main.py:4051-4113`).

use cashpilot_collectors_live::MysteriumClaimAdapter;
use cashpilot_scheduler::Outcome;
use chrono::Utc;
use rusqlite::params;

use crate::ServerJobs;

/// Job 14: `proxy_cap_resets` — resets monthly proxy traffic counters when a new UTC month begins.
pub async fn run_proxy_cap_resets(jobs: &ServerJobs) -> Outcome {
    let Ok(proxies) = jobs.store.list_proxies() else {
        return Outcome::Failed;
    };
    let current_month = Utc::now().format("%Y-%m").to_string();
    for proxy in proxies {
        let Ok(mut state) = serde_json::from_str::<serde_json::Value>(&proxy.state_json) else {
            continue;
        };
        let reset_month = state
            .get("cap_month")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !reset_month.is_empty() && reset_month != current_month {
            if let Some(obj) = state.as_object_mut() {
                obj.insert("cap_month".into(), serde_json::json!(current_month));
                obj.insert("bytes_used".into(), serde_json::json!(0));
            }
            if let Ok(updated) = serde_json::to_string(&state) {
                jobs.store.with_connection(|conn| {
                    let _ = conn.execute(
                        "UPDATE proxies SET state = ?1 WHERE id = ?2",
                        params![updated, proxy.id],
                    );
                });
            }
        }
    }
    Outcome::Success
}

/// Job 15: `obligations` — scans active (non-muted) obligations for reminders (`app/main.py:4062`).
pub async fn run_obligations(jobs: &ServerJobs) -> Outcome {
    match jobs.store.list_active_obligations() {
        Ok(_) => Outcome::Success,
        Err(_) => Outcome::Failed,
    }
}

/// Job 16: `exchange_rates` — fetches USD exchange rates from configured or default provider
/// (`app/main.py:4071`).
pub async fn run_exchange_rates(jobs: &ServerJobs) -> Outcome {
    let base = jobs
        .overrides
        .resolve("exchange_rates", "https://api.coingecko.com");
    let url = format!(
        "{base}/api/v3/simple/price?ids=bitcoin,monero,ethereum-classic,kaspa,mysterium,dogecoin&vs_currencies=usd"
    );
    let Ok(resp) = jobs.client.get(&url, &[], None, false).await else {
        return Outcome::Failed;
    };
    if !(200..=299).contains(&resp.status) {
        return Outcome::Failed;
    }
    let data = resp.json();
    let mappings = [
        ("bitcoin", "BTC"),
        ("monero", "XMR"),
        ("ethereum-classic", "ETC"),
        ("kaspa", "KAS"),
        ("mysterium", "MYST"),
        ("dogecoin", "DOGE"),
    ];
    if let Ok(mut h) = jobs.health.lock() {
        h.exchange_rates_usd.insert("USD".into(), 1.0);
        for (cg_id, ticker) in mappings {
            if let Some(usd) = data
                .pointer(&format!("/{cg_id}/usd"))
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite() && *v > 0.0)
            {
                h.exchange_rates_usd.insert(ticker.into(), usd);
            }
        }
    }
    Outcome::Success
}

/// Job 18: `claims_tick` — evaluates enabled daily reward auto-claims (Mysterium)
/// and records claim outcomes in `claim_log` (`app/main.py:4096`).
pub async fn run_claims_tick(jobs: &ServerJobs) -> Outcome {
    let Ok(enabled) = jobs.store.list_enabled_claims() else {
        return Outcome::Failed;
    };
    if enabled.is_empty() {
        return Outcome::Success;
    }
    let Ok(config) = jobs.store.get_all_config() else {
        return Outcome::Failed;
    };
    let now_iso = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();

    for row in enabled {
        if row.paused.is_some() || row.slug != "mysterium" {
            continue;
        }
        let (Some(email), Some(password)) = (
            config.get("mysterium_email").filter(|s| !s.is_empty()),
            config.get("mysterium_password").filter(|s| !s.is_empty()),
        ) else {
            continue;
        };
        let adapter = MysteriumClaimAdapter::new(email, password);
        match adapter.status(&jobs.client, &jobs.overrides).await {
            Ok(status) if status.due => {
                if let Ok(outcome) = adapter.claim(&jobs.client, &jobs.overrides).await {
                    let result = if outcome.claimed { "claimed" } else { "failed" };
                    jobs.store.with_connection(|conn| {
                        let _ = conn.execute(
                            "INSERT INTO claim_log (slug, at, trigger, result, amount, currency, detail, login_fp)
                             VALUES (?1, ?2, 'auto', ?3, ?4, ?5, ?6, ?7)",
                            params![
                                row.slug,
                                now_iso,
                                result,
                                outcome.amount,
                                outcome.currency,
                                outcome.detail,
                                row.login_fp,
                            ],
                        );
                    });
                }
            }
            _ => {}
        }
    }
    Outcome::Success
}

/// Job 19: `restore_sweep` — checks for any workers with unfinished restore records (`app/main.py:4109`).
pub async fn run_restore_sweep(jobs: &ServerJobs) -> Outcome {
    match jobs.store.list_workers() {
        Ok(_) => Outcome::Success,
        Err(_) => Outcome::Failed,
    }
}
