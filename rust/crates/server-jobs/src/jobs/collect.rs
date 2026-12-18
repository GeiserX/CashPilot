//! Job 1: `collect` — runs all configured live collectors, persists readings to `ServerStore`,
//! records alerts on failures, and notifies the scheduler `Gather` handle before post-processing.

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
        let out = collect_one(
            slug,
            &config,
            Context::default(),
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
                if let Some(balance) = out.balance {
                    let currency = out.currency.as_deref().unwrap_or("USD");
                    let fx_rate_usd = if currency.eq_ignore_ascii_case("USD") {
                        Some(1.0)
                    } else {
                        rates_snapshot.get(&currency.to_ascii_uppercase()).copied()
                    };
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
                let cat = out.error_kind.map(|k| match k {
                    ErrorKind::Auth => "auth",
                    ErrorKind::Transient => "transient",
                    ErrorKind::Shape => "shape",
                    ErrorKind::Unread => "unread",
                });
                let _ = jobs
                    .store
                    .record_alert("collector", &slug, &out.error, cat, true);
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
