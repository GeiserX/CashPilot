//! Job 1: `collect` — runs all configured live collectors with store-built `Context`
//! (deployed device IDs, stored node readings, previous balance), persists readings and
//! per-node figures to `ServerStore`, clears collector alerts on recovery, records deduped
//! alerts on failure, and notifies the scheduler `Gather` handle before post-processing.

use cashpilot_collectors_live::{
    COLLECTOR_SLUGS, Context, ErrorKind, State, collect_one, has_credentials,
};
use cashpilot_scheduler::Outcome;
use cashpilot_scheduler_runtime::Gather;
use cashpilot_store_server::NewEarning;
use chrono::Utc;

use crate::ServerJobs;

pub async fn run_collect(jobs: &ServerJobs, gather: Option<Gather>) -> Outcome {
    let Ok(config) = jobs.store.get_all_config() else {
        return Outcome::Failed;
    };
    let Ok(deployments) = jobs.store.list_deployments() else {
        return Outcome::Failed;
    };

    let now = Utc::now();
    let today = now.format("%Y-%m-%d").to_string();
    let now_unix = Some(now.timestamp());

    let rates_snapshot = jobs
        .health
        .lock()
        .map(|h| h.exchange_rates_usd.clone())
        .unwrap_or_default();

    let mut results = Vec::new();
    for dep in &deployments {
        let slug = dep.slug.as_str();
        if !COLLECTOR_SLUGS.contains(&slug) || !has_credentials(slug, &config) {
            continue;
        }
        let device_ids = jobs.store.deployed_device_ids(slug).unwrap_or_default();
        let node_list = jobs.store.list_node_readings(slug).unwrap_or_default();
        let node_readings = if node_list.is_empty() {
            None
        } else {
            Some(node_list)
        };
        let previous_balance = jobs.store.latest_balance(slug).ok().flatten();
        let context = Context {
            device_ids,
            node_readings,
            previous_balance,
        };
        let out = collect_one(
            slug,
            &config,
            context,
            now_unix,
            &jobs.client,
            &jobs.overrides,
        )
        .await;
        results.push((slug.to_owned(), out));
    }

    if let Some(g) = gather {
        let _ = g.finished().await;
    }

    let configured = results.len();
    let mut platforms_ok = 0usize;
    for (slug, out) in results {
        match out.state {
            State::Reading => {
                platforms_ok += 1;
                // Recovery clears any stored collector alert so the next failure alerts immediately.
                let _ = jobs.store.clear_alerts(Some("collector"), Some(&slug));

                let currency = out.currency.as_deref().unwrap_or("USD");
                let fx_rate_usd = if currency.eq_ignore_ascii_case("USD") {
                    Some(1.0)
                } else {
                    rates_snapshot.get(&currency.to_ascii_uppercase()).copied()
                };
                if let Some(ref nodes) = out.nodes
                    && !nodes.is_empty()
                {
                    if let Ok((total_balance, total_earned)) =
                        jobs.store.record_node_figures(&slug, nodes, currency)
                    {
                        let _ = jobs.store.save_earning(&NewEarning {
                            platform: &slug,
                            balance: total_balance,
                            currency,
                            date: &today,
                            fx_rate_usd,
                            source: "server",
                            earned: Some(total_earned),
                            payout_address: out.payout_address.as_deref(),
                        });
                    }
                } else if let Some(balance) = out.balance {
                    let _ = jobs.store.save_earning(&NewEarning {
                        platform: &slug,
                        balance,
                        currency,
                        date: &today,
                        fx_rate_usd,
                        source: "server",
                        earned: None,
                        payout_address: out.payout_address.as_deref(),
                    });
                }
            }
            State::Error => {
                let cat = out.error_kind.and_then(|k| match k {
                    ErrorKind::Auth => Some("auth"),
                    ErrorKind::Transient => Some("transient"),
                    ErrorKind::Shape => Some("shape"),
                    ErrorKind::Unread => None,
                });
                let _ = jobs
                    .store
                    .record_alert("collector", &slug, &out.error, cat, None);
            }
            State::Unknown => {
                platforms_ok += 1;
            }
        }
    }

    Outcome::Collection {
        configured,
        platforms_ok,
    }
}
