//! Job 1: `collect` — runs all configured live collectors with store-built `Context`
//! (account-scoped previous balance), resolves `collector_account()`
//! and `payout_account()` guards before collecting, rejects stale readings if the account
//! changed during collection, persists readings and per-node figures to `ServerStore`,
//! clears collector alerts on recovery, records deduped alerts on failure, and notifies
//! the scheduler `Gather` handle before post-processing.
//!
//! Remaining divergences from 3.x (`_read_node_figures` / `_attach_node_readings`,
//! `_detect_payout`, unlinked-device / warning notices including `device_ids` wiring,
//! disabled-account alert suppression, `notify.redact`, `observed_on`, `fx_rate_usd`
//! without the carried `exchange_rates` job, and concurrency) are recorded as CARRIED
//! in `rust/docs/b17b-p3-t1-PLAN.md`.

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_collectors_live::{
    COLLECTOR_SLUGS, Context, ErrorKind, Output, State, account_setting, collect_one,
    has_credentials,
};
use cashpilot_notifications::DeviceMasks;
use cashpilot_scheduler::Outcome;
use cashpilot_scheduler_runtime::Gather;
use cashpilot_store_server::{NewEarning, PayoutAccount};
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

    let mut streams: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut payout_accounts: BTreeMap<String, PayoutAccount> = BTreeMap::new();
    let mut results: Vec<(String, Output)> = Vec::new();

    let slugs: Vec<&str> = deployments
        .iter()
        .map(|dep| dep.slug.as_str())
        .filter(|slug| COLLECTOR_SLUGS.contains(slug) && has_credentials(slug, &config))
        .collect();

    // 3.x `_collect_all` resolves every collector_account() / payout_account()
    // before any collector runs, inside the run-wide `try`: a store error there
    // aborts the whole run (success = False, platforms_ok = 0) and records no
    // per-platform alert (app/main.py:2650-2657, 3003-3007).
    for &slug in &slugs {
        let optional = jobs.account_setting_optional(slug);
        if let Some(setting) = account_setting(slug, &config, optional) {
            let expected = config.get(&setting).map(String::as_str).unwrap_or("");
            let Ok(stream) = jobs.store.collector_account(slug, &setting, expected) else {
                return Outcome::Failed;
            };
            streams.insert(slug.to_owned(), stream);
        }
        if let Some(key) = jobs.payout_account_key(slug) {
            let Ok(account) = jobs.store.payout_account(&key) else {
                return Outcome::Failed;
            };
            if let Some(acc) = account
                && config.get(&key).map(String::as_str) == Some(acc.value.as_str())
            {
                payout_accounts.insert(slug.to_owned(), acc);
            }
        }
    }

    for &slug in &slugs {
        let stream_id = streams.get(slug).and_then(|s| s.as_deref());
        // 3.x Bytelixir reads its baseline by account_id only (bytelixir.py:241).
        let previous_balance = jobs
            .store
            .get_latest_balance(slug, None, None, stream_id)
            .ok()
            .flatten();
        let context = Context {
            // Unlinked-device / warning notices and worker node-earnings reads
            // (`_attach_node_readings` / `_read_node_figures`) are CARRIED in
            // rust/docs/b17b-p3-t1-PLAN.md.
            device_ids: BTreeSet::new(),
            node_readings: None,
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
        let stream = streams.get(&slug).and_then(|s| s.as_deref());
        if streams.contains_key(&slug) && stream.is_none() {
            continue;
        }
        let account = payout_accounts.get(&slug);
        if let Some(account_key) = jobs.payout_account_key(&slug) {
            // 3.x short-circuits on a missing start account, and a store error from
            // the re-read propagates to the run-wide handler (app/main.py:2716-2718).
            let Some(start) = account else {
                continue;
            };
            let Ok(current) = jobs.store.payout_account(&account_key) else {
                return Outcome::Failed;
            };
            if current.as_ref() != Some(start) {
                continue;
            }
        }

        match out.state {
            State::Reading => {
                let currency = out.currency.as_deref().unwrap_or("USD");
                let fx_rate_usd = if currency.eq_ignore_ascii_case("USD") {
                    Some(1.0)
                } else {
                    rates_snapshot.get(&currency.to_ascii_uppercase()).copied()
                };
                let accepted = if let Some(ref nodes) = out.nodes
                    && !nodes.is_empty()
                {
                    match jobs.store.record_node_figures(&slug, nodes, currency) {
                        Ok(totals) => jobs
                            .store
                            .save_earning(&NewEarning {
                                platform: &slug,
                                balance: totals.balance,
                                currency,
                                date: &today,
                                fx_rate_usd,
                                source: "server",
                                earned: Some(totals.earned),
                                payout_address: out.payout_address.as_deref(),
                                account_id: stream,
                                collector: stream.is_some(),
                                account,
                            })
                            .unwrap_or(false),
                        Err(_) => false,
                    }
                } else if let Some(balance) = out.balance {
                    jobs.store
                        .save_earning(&NewEarning {
                            platform: &slug,
                            balance,
                            currency,
                            date: &today,
                            fx_rate_usd,
                            source: "server",
                            earned: None,
                            payout_address: out.payout_address.as_deref(),
                            account_id: stream,
                            collector: stream.is_some(),
                            account,
                        })
                        .unwrap_or(false)
                } else {
                    true
                };
                if !accepted {
                    // Account changed during collection: discard stale reading and do not clear alerts.
                    continue;
                }
                platforms_ok += 1;
                // Recovery clears any stored collector alert so the next failure alerts immediately.
                let _ = jobs.store.clear_alerts(Some("collector"), Some(&slug));
            }
            State::Error => {
                let cat = out.error_kind.and_then(|k| match k {
                    ErrorKind::Auth => Some("auth"),
                    ErrorKind::Transient => Some("transient"),
                    ErrorKind::Shape => Some("shape"),
                    ErrorKind::Unread => None,
                });
                let masks = DeviceMasks::from_catalog(
                    jobs.catalog.services().iter().map(|s| s.data()),
                    None,
                );
                let safe_error = masks.redact(&out.error);
                let _ = jobs
                    .store
                    .record_alert("collector", &slug, &safe_error, cat, None);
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
