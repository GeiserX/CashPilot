//! Live `ServerStore`-backed bridges for earnings, config, workers, and verified Caller forwarding.
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::{Arc, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Extension, Path, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use cashpilot_earnings::Day;
use cashpilot_earnings_api::{Context as EarningsContext, Snapshot as EarningsSnapshot};
use cashpilot_server_auth::{AuthMethod, Principal, Role};
use cashpilot_server_jobs::LiveRates;
use cashpilot_store_server::{PREFIX_REMOVED_DEPLOYMENT, ServerStore, is_secret_config_key};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::fleet_bridge::{enrollment_state, known_catalog_slugs};

/// Exact collector argument table from `app/collectors/__init__.py:_COLLECTOR_ARGS`.
pub(crate) const COLLECTOR_ARGS: &[(&str, &[&str])] = &[
    ("anyone-protocol", &["fingerprints"]),
    ("honeygain", &["email", "password"]),
    ("earnapp", &["oauth_token"]),
    ("iproyal", &["email", "password"]),
    ("mysterium", &["email", "password"]),
    ("storj", &["?api_url"]),
    ("traffmonetizer", &["token"]),
    ("repocket", &["email", "password"]),
    ("proxyrack", &["api_key"]),
    ("bitping", &["email", "password"]),
    ("earnfm", &["email", "password"]),
    ("idlepay", &["email", "password"]),
    ("packetstream", &["auth_token"]),
    ("grass", &["access_token"]),
    (
        "bytelixir",
        &["session_cookie", "?remember_web", "?xsrf_token"],
    ),
    ("salad", &["auth_cookie"]),
    ("ocean", &["address"]),
    ("supportxmr", &["address"]),
    ("herominers-kas", &["address"]),
    ("herominers-prl", &["address"]),
    ("herominers-quantus", &["address"]),
    ("2miners-etc", &["address"]),
    ("unmineable", &["address", "coin"]),
];

/// Supported fiat currencies from `app/exchange_rates.py:FRANKFURTER_CURRENCIES`.
const FRANKFURTER_CURRENCIES: &[&str] = &[
    "AUD", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "EUR", "GBP", "HKD", "HUF", "IDR", "ILS",
    "INR", "ISK", "JPY", "KRW", "MXN", "MYR", "NOK", "NZD", "PHP", "PLN", "RON", "SEK", "SGD",
    "THB", "TRY", "USD", "ZAR",
];

fn collector_args_for(slug: &str) -> Option<&'static [&'static str]> {
    COLLECTOR_ARGS
        .iter()
        .find(|(s, _)| *s == slug)
        .map(|(_, args)| *args)
}

/// Owned confirmed cash-out row for discontinued-service balance adjustment.
pub(crate) struct OwnedCashout {
    pub(crate) amount: f64,
    pub(crate) currency: String,
    pub(crate) fx_rate_usd: Option<f64>,
    pub(crate) paid_at: String,
}

impl OwnedCashout {
    pub(crate) fn as_entry(&self) -> cashpilot_payouts::CashoutEntry<'_> {
        cashpilot_payouts::CashoutEntry {
            amount: self.amount,
            currency: self.currency.as_str(),
            fx_rate_usd: self.fx_rate_usd,
            confirmed: true,
            paid_at: self.paid_at.as_str(),
        }
    }
}

/// Shared guard: discontinued in catalog, not a per-node earnings service, and has no rows in `node_earnings`.
pub(crate) fn is_discontinued_non_node(
    catalog: &cashpilot_catalog::Catalog,
    node_platforms: &BTreeSet<String>,
    slug: &str,
) -> bool {
    let Some(svc) = catalog.get(slug) else {
        return false;
    };
    svc.is_discontinued()
        && svc.data()["collector"]["per_node_earnings"] != true
        && !node_platforms.contains(slug)
}

/// Confirmed payouts, node-earnings platforms, and newest reading day per platform
/// (across all accounts, including retired ones).
pub(crate) struct DiscontinuedContext {
    pub(crate) cashouts: BTreeMap<String, Vec<OwnedCashout>>,
    pub(crate) node_platforms: BTreeSet<String>,
    pub(crate) newest_reading_day: BTreeMap<String, Day>,
}

/// Load discontinued cash-out context from SQLite, propagating any query error.
pub(crate) fn load_discontinued_context(
    conn: &rusqlite::Connection,
) -> rusqlite::Result<DiscontinuedContext> {
    let mut node_platforms = BTreeSet::new();
    {
        let mut stmt = conn.prepare("SELECT DISTINCT platform FROM node_earnings")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for r in rows {
            node_platforms.insert(r?);
        }
    }
    let mut cashouts: BTreeMap<String, Vec<OwnedCashout>> = BTreeMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT platform, amount, currency, fx_rate_usd, COALESCE(detected_at, '')
             FROM payouts WHERE confirmed = 1 ORDER BY detected_at, id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                OwnedCashout {
                    amount: r.get::<_, f64>(1)?,
                    currency: r.get::<_, String>(2)?,
                    fx_rate_usd: r.get::<_, Option<f64>>(3)?,
                    paid_at: r.get::<_, String>(4)?,
                },
            ))
        })?;
        for r in rows {
            let (platform, row) = r?;
            cashouts.entry(platform).or_default().push(row);
        }
    }
    let mut newest_reading_day: BTreeMap<String, Day> = BTreeMap::new();
    {
        let mut stmt =
            conn.prepare("SELECT platform, MAX(date) FROM earnings GROUP BY platform")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for r in rows {
            let (platform, date) = r?;
            if let Some(day) = cashpilot_payouts::utc_day(&date) {
                newest_reading_day.insert(platform, day);
            }
        }
    }
    Ok(DiscontinuedContext {
        cashouts,
        node_platforms,
        newest_reading_day,
    })
}

/// Read holdings, latest reading days and cash-outs at the same SQLite revision.
pub(crate) fn current_balances(
    store: &ServerStore,
    catalog: &cashpilot_catalog::Catalog,
    rates: Option<&cashpilot_pricing::Rates>,
    today: &str,
) -> rusqlite::Result<Vec<cashpilot_store_server::ops::CurrentBalance>> {
    let db = store.connection_lock();
    let snapshot = db.unchecked_transaction()?;
    let mut rows = ServerStore::current_balances_on(&snapshot, None, Some(today))?;
    adjust_current_balances(&snapshot, catalog, rates, &mut rows)?;
    snapshot.commit()?;
    Ok(rows)
}

fn adjust_current_balances(
    db: &rusqlite::Connection,
    catalog: &cashpilot_catalog::Catalog,
    rates: Option<&cashpilot_pricing::Rates>,
    balances: &mut [cashpilot_store_server::ops::CurrentBalance],
) -> rusqlite::Result<()> {
    if !balances
        .iter()
        .any(|b| catalog.is_discontinued(&b.platform))
    {
        return Ok(());
    }
    let ctx = load_discontinued_context(db)?;
    let mut by_platform: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, row) in balances.iter().enumerate() {
        if is_discontinued_non_node(catalog, &ctx.node_platforms, &row.platform) {
            by_platform
                .entry(row.platform.clone())
                .or_default()
                .push(idx);
        }
    }
    for (platform, idxs) in by_platform {
        let Some(crows) = ctx.cashouts.get(&platform) else {
            continue;
        };
        let last_day = ctx.newest_reading_day.get(&platform).copied().or_else(|| {
            idxs.iter()
                .filter_map(|&i| cashpilot_payouts::utc_day(&balances[i].date))
                .max()
        });
        let Some(last_day) = last_day else {
            continue;
        };
        let entries: Vec<_> = crows.iter().map(OwnedCashout::as_entry).collect();
        let holdings: Vec<cashpilot_payouts::Holding<'_>> = idxs
            .iter()
            .map(|&i| {
                let row = &balances[i];
                cashpilot_payouts::Holding {
                    currency: row.currency.as_str(),
                    balance: row.balance,
                    recorded_fx_rate_usd: row.fx_rate_usd,
                    live_fx_rate_usd: rates.and_then(|r| r.server_to_usd(1.0, &row.currency)),
                }
            })
            .collect();
        let adjusted =
            cashpilot_payouts::discontinued_balances(&holdings, last_day, true, &entries);
        for (&idx, new_bal) in idxs.iter().zip(adjusted) {
            balances[idx].balance = new_bal;
        }
    }
    Ok(())
}

/// Apply `discontinued_balances` once per service across JSON earnings-summary rows
/// (`platform`, `balance`, `currency`, `date`, `priced_usd`, `fx_rate_usd`), scaling
/// `priced_usd` proportionally when a balance decreases.
pub(crate) fn adjust_earnings_summary_rows(
    conn: &rusqlite::Connection,
    catalog: &cashpilot_catalog::Catalog,
    rates: Option<&cashpilot_pricing::Rates>,
    rows: &mut [Value],
) -> rusqlite::Result<()> {
    let has_dead = rows.iter().any(|r| {
        r["platform"]
            .as_str()
            .is_some_and(|p| catalog.is_discontinued(p))
    });
    if !has_dead {
        return Ok(());
    }
    let ctx = load_discontinued_context(conn)?;
    let mut by_platform: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, row) in rows.iter().enumerate() {
        if let Some(platform) = row["platform"].as_str()
            && is_discontinued_non_node(catalog, &ctx.node_platforms, platform)
        {
            by_platform
                .entry(platform.to_owned())
                .or_default()
                .push(idx);
        }
    }
    for (platform, idxs) in by_platform {
        let Some(crows) = ctx.cashouts.get(&platform) else {
            continue;
        };
        let last_day = ctx.newest_reading_day.get(&platform).copied().or_else(|| {
            idxs.iter()
                .filter_map(|&i| {
                    rows[i]["date"]
                        .as_str()
                        .and_then(cashpilot_payouts::utc_day)
                })
                .max()
        });
        let Some(last_day) = last_day else {
            continue;
        };
        let entries: Vec<_> = crows.iter().map(OwnedCashout::as_entry).collect();
        let raw_info: Vec<(String, f64, Option<f64>)> = idxs
            .iter()
            .map(|&i| {
                let ccy = rows[i]["currency"].as_str().unwrap_or("USD").to_owned();
                let bal = rows[i]["balance"].as_f64().unwrap_or(0.0);
                let rec = rows[i]["fx_rate_usd"].as_f64();
                (ccy, bal, rec)
            })
            .collect();
        let holdings: Vec<cashpilot_payouts::Holding<'_>> = raw_info
            .iter()
            .map(|(ccy, bal, rec)| cashpilot_payouts::Holding {
                currency: ccy.as_str(),
                balance: *bal,
                recorded_fx_rate_usd: *rec,
                live_fx_rate_usd: rates.and_then(|r| r.server_to_usd(1.0, ccy)),
            })
            .collect();
        let adjusted =
            cashpilot_payouts::discontinued_balances(&holdings, last_day, true, &entries);
        for ((&idx, (_, raw_bal, _)), new_bal) in idxs.iter().zip(raw_info.iter()).zip(adjusted) {
            if new_bal < *raw_bal && *raw_bal > 0.0 {
                rows[idx]["balance"] = json!(new_bal);
                if let Some(priced) = rows[idx]["priced_usd"].as_f64() {
                    rows[idx]["priced_usd"] = if new_bal == 0.0 {
                        json!(0.0)
                    } else {
                        json!(priced * (new_bal / *raw_bal))
                    };
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Build the snapshot through the UTC day containing `now` (Unix seconds). The ledger comes from
/// `cashpilot_account_history::load`, the same strict reader as `dashboard-store`: a close without
/// a `source_accounts` row, a bad date, a duplicate stream-day, a bad account ID or a bad rule
/// fails the whole read. `None` becomes a 503, so the summary never shows a total that silently
/// dropped history. Persisted `account_rules` and `source_accounts.retired` are applied by the
/// loader.
pub(crate) fn load_earnings_snapshot_at_locale(
    store: &ServerStore,
    live_rates: &LiveRates,
    now: i64,
    locale: &str,
) -> Option<Arc<EarningsSnapshot>> {
    let through: Day = now.div_euclid(86_400);
    let (catalog, catalog_source) = crate::live_routes::loaded_catalog();
    let (
        step,
        cutoff_ledger,
        platforms,
        active_services,
        payout_rows,
        bonuses,
        confirmed_by_platform,
        email_since,
        confirmed_cashouts,
        node_platforms,
        node_totals,
    ) = store.with_connection(|conn| {
        // One read snapshot for the history and its platform list. `prepare_cached` and `load`
        // reuse this transaction because the connection is no longer in autocommit mode.
        let snapshot =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Deferred)
                .ok()?;
        let step = cashpilot_account_history::prepare_cached(&snapshot).ok()?;
        let platforms: BTreeSet<String> = match &step {
            cashpilot_account_history::CacheStep::Hit(c) => c.platforms().iter().cloned().collect(),
            cashpilot_account_history::CacheStep::Miss(p) => p.platforms().clone(),
        };
        let cutoff_ledger = match &step {
            cashpilot_account_history::CacheStep::Hit(c) if !c.exact_at(through) => {
                Some(cashpilot_account_history::load(&snapshot).ok()?)
            }
            _ => None,
        };

        // Count active (running) services from online workers' heartbeats only
        // (`app/main.py:11486-11490`, `_parse_worker_containers(online_only=True)` at `app/main.py:317-322`).
        let mut active: usize = 0;
        if let Ok(mut wstmt) = conn.prepare(
            "SELECT COALESCE(containers, '[]'), COALESCE(apps, '[]'), COALESCE(system_info, '{}') \
             FROM workers WHERE status = 'online'",
        ) && let Ok(wrows) = wstmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        }) {
            for (c_raw, a_raw, si_raw) in wrows.flatten() {
                let si = crate::placement::decode_info_lossy(Some(&si_raw));
                if is_android_info(&si) {
                    if let Ok(Value::Array(apps)) = serde_json::from_str::<Value>(&a_raw) {
                        active += apps
                            .iter()
                            .filter(|a| a.get("running").and_then(Value::as_bool) == Some(true))
                            .count();
                    }
                } else if let Ok(Value::Array(containers)) = serde_json::from_str::<Value>(&c_raw) {
                    active += containers
                        .iter()
                        .filter(|c| c.get("status").and_then(Value::as_str) == Some("running"))
                        .count();
                }
            }
        }

        let node_totals = match cashpilot_store_server::ops::node_totals_from_conn(&snapshot) {
            Ok(totals) => totals,
            Err(err) => {
                eprintln!("Could not read per-node totals: {err}");
                BTreeMap::new()
            }
        };

        let mut payout_rows: Vec<(f64, String, Option<f64>, bool)> = Vec::new();
        if let Ok(mut pstmt) = conn.prepare(
            "SELECT platform, amount, currency, fx_rate_usd, COALESCE(confirmed, 0) FROM payouts WHERE confirmed = 1",
        ) && let Ok(prows) = pstmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<f64>>(3)?,
                r.get::<_, i64>(4)? != 0,
            ))
        }) {
            for (platform, amount, currency, fx_rate_usd, confirmed) in prows.flatten() {
                if !node_totals.contains_key(&platform) {
                    payout_rows.push((amount, currency, fx_rate_usd, confirmed));
                }
            }
        }

        // Signup bonus offsets from the same snapshot (`app/main.py:11413-11436`).
        let bonuses: BTreeMap<String, String> = {
            let mut stmt = snapshot
                .prepare(
                    "SELECT key, value FROM config \
                     WHERE key LIKE '%\\_signup\\_bonus' ESCAPE '\\'",
                )
                .ok()?;
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .ok()?
                .filter_map(|row| {
                    row.map(|(k, v)| {
                        k.strip_suffix("_signup_bonus")
                            .map(|slug| (slug.to_owned(), v))
                    })
                    .transpose()
                })
                .collect::<rusqlite::Result<_>>()
                .ok()?
        };

        // Confirmed payouts and email timestamps for after-first payout tier
        // (`crates/payout-api/src/progress.rs:179-202`).
        let mut confirmed_by_platform: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if let Ok(mut stmt) = snapshot.prepare(
            "SELECT platform, detected_at FROM payouts \
             WHERE confirmed = 1 AND detected_at IS NOT NULL",
        ) && let Ok(rows) = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        }) {
            for (platform, detected_at) in rows.flatten() {
                confirmed_by_platform
                    .entry(platform)
                    .or_default()
                    .push(detected_at);
            }
        }
        let mut email_since: BTreeMap<String, String> = BTreeMap::new();
        if let Ok(mut stmt) = snapshot.prepare(
            "SELECT key, updated_at FROM config \
             WHERE key LIKE '%\\_email' ESCAPE '\\' AND updated_at IS NOT NULL",
        ) && let Ok(rows) = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        }) {
            for (k, updated_at) in rows.flatten() {
                if let Some(slug) = k.strip_suffix("_email") {
                    email_since.insert(slug.to_owned(), updated_at);
                }
            }
        }

        let (confirmed_cashouts, node_platforms) = if platforms.iter().any(|p| catalog.is_discontinued(p)) {
            let disc = load_discontinued_context(&snapshot).ok()?;
            (disc.cashouts, disc.node_platforms)
        } else {
            (BTreeMap::new(), BTreeSet::new())
        };
        snapshot.commit().ok()?;
        Some((
            step,
            cutoff_ledger,
            platforms,
            active,
            payout_rows,
            bonuses,
            confirmed_by_platform,
            email_since,
            confirmed_cashouts,
            node_platforms,
            node_totals,
        ))
    })?;

    let rates = live_rates.snapshot();

    let mut payouts: Vec<cashpilot_payouts::Payout<'_>> = payout_rows
        .iter()
        .map(
            |(amount, currency, fx_rate_usd, confirmed)| cashpilot_payouts::Payout {
                amount: *amount,
                currency: currency.as_str(),
                fx_rate_usd: *fx_rate_usd,
                confirmed: *confirmed,
            },
        )
        .collect();
    for nt in node_totals.values() {
        if nt.settled_gross <= 0.0 {
            continue;
        }
        let settled_usd = nt
            .settled
            .and_then(|settled| rates.server_to_usd(settled, &nt.currency));
        if let Some(usd) = settled_usd {
            payouts.push(cashpilot_payouts::Payout {
                amount: usd,
                currency: "USD",
                fx_rate_usd: Some(1.0),
                confirmed: true,
            });
        } else {
            payouts.push(cashpilot_payouts::Payout {
                amount: 0.0,
                currency: "__UNPRICED__",
                fx_rate_usd: None,
                confirmed: true,
            });
        }
    }

    let overlay = crate::live_routes::catalog_overlay(catalog_source.as_deref(), locale);
    let eligibility = crate::eligibility::compute_eligibility_from_store(store, catalog, &rates);

    let mut slugs: BTreeSet<String> = platforms.iter().cloned().collect();
    slugs.extend(bonuses.keys().cloned());

    let localized_svcs: BTreeMap<String, Value> = slugs
        .iter()
        .filter_map(|slug| {
            let svc = catalog.get(slug)?;
            Some((slug.clone(), overlay.localized(svc)))
        })
        .collect();

    let alias_lists: BTreeMap<String, Vec<&str>> = localized_svcs
        .iter()
        .map(|(slug, data)| {
            let aliases = data
                .get("cashout")
                .and_then(|c| c.get("currency_aliases"))
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect::<Vec<&str>>())
                .unwrap_or_default();
            (slug.clone(), aliases)
        })
        .collect();

    let services = slugs
        .iter()
        .map(|slug| {
            let data = localized_svcs.get(slug);
            let cashout_val = data.and_then(|d| d.get("cashout"));
            let aliases = alias_lists.get(slug).map(Vec::as_slice).unwrap_or(&[]);
            let min_after_first = cashout_val
                .and_then(|co| co.get("min_after_first"))
                .and_then(Value::as_f64);
            let after_first = min_after_first.is_some()
                && email_since
                    .get(slug)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|stamp| {
                        confirmed_by_platform
                            .get(slug)
                            .is_some_and(|dates| dates.iter().any(|d| d > stamp))
                    });
            let tier = if after_first {
                cashpilot_payouts::Tier::AfterFirst
            } else {
                cashpilot_payouts::Tier::FirstOrUnknown
            };
            let cashout = cashout_val.map(|co| cashpilot_payouts::Cashout {
                min_amount: co.get("min_amount").and_then(Value::as_f64),
                min_after_first,
                min_exclusive: co
                    .get("min_exclusive")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                currency: co.get("currency").and_then(Value::as_str).unwrap_or(""),
                currency_aliases: aliases,
                prefer_payout_currency: co
                    .get("prefer_payout_currency")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            });
            let dashboard_url = if eligibility.link_shown(slug, catalog) {
                cashout_val
                    .and_then(|co| co.get("dashboard_url"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            } else {
                ""
            };
            let notes = cashout_val
                .and_then(|co| co.get("notes"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let method = cashout_val
                .and_then(|co| co.get("method"))
                .and_then(Value::as_str);
            (
                slug.clone(),
                cashpilot_earnings_api::Service {
                    name: data.and_then(|d| d.get("name").and_then(Value::as_str)),
                    signup_bonus: bonuses.get(slug).map(String::as_str),
                    cashout,
                    tier,
                    method,
                    dashboard_url,
                    notes,
                    discontinued: is_discontinued_non_node(catalog, &node_platforms, slug),
                },
            )
        })
        .collect();
    let discontinued_cashouts: BTreeMap<String, Vec<cashpilot_payouts::CashoutEntry<'_>>> =
        confirmed_cashouts
            .iter()
            .filter(|(slug, _)| is_discontinued_non_node(catalog, &node_platforms, slug))
            .map(|(slug, rows)| {
                (
                    slug.clone(),
                    rows.iter().map(OwnedCashout::as_entry).collect(),
                )
            })
            .collect();
    let ctx = EarningsContext {
        services,
        rates,
        active_services: Some(active_services),
        payouts: Some(&payouts),
        discontinued_cashouts,
    };
    if let Some(ledger) = cutoff_ledger {
        let platform_refs: Vec<&str> = platforms.iter().map(String::as_str).collect();
        EarningsSnapshot::from_mapped_ledger(&ledger, &platform_refs, through, ctx)
            .ok()
            .map(Arc::new)
    } else if !step.exact_at(through) {
        match step {
            cashpilot_account_history::CacheStep::Miss(pending) => {
                let platform_refs: Vec<&str> = platforms.iter().map(String::as_str).collect();
                let snap = EarningsSnapshot::from_mapped_ledger(
                    pending.ledger(),
                    &platform_refs,
                    through,
                    ctx,
                )
                .ok()
                .map(Arc::new);
                let _ = pending.finish();
                snap
            }
            cashpilot_account_history::CacheStep::Hit(_) => None,
        }
    } else {
        let cached = step.finish();
        EarningsSnapshot::from_mapped_compact_reports(cached.iter(), through, ctx)
            .ok()
            .map(Arc::new)
    }
}

/// Forward the verified `Principal` (set by `enforce_server_auth`) into the `Caller`
/// extension types expected by every mounted API crate.
pub(crate) async fn inject_verified_callers(mut request: Request, next: Next) -> Response {
    let exts = request.extensions_mut();
    exts.remove::<cashpilot_preferences_api::Caller>();
    exts.remove::<cashpilot_reading_health::Caller>();
    exts.remove::<cashpilot_payout_api::Caller>();
    exts.remove::<cashpilot_income_api::Caller>();
    exts.remove::<cashpilot_notification_api::Caller>();
    exts.remove::<cashpilot_net_earnings::Caller>();
    exts.remove::<cashpilot_supporter_api::Caller>();
    exts.remove::<cashpilot_updates_api::Caller>();

    if let Some(principal) = request.extensions().get::<Principal>().cloned() {
        let role = principal.role.as_str().to_owned();
        let exts = request.extensions_mut();
        exts.insert(cashpilot_preferences_api::Caller {
            uid: principal.uid,
            role: role.clone(),
        });
        exts.insert(cashpilot_supporter_api::Caller {
            uid: principal.uid,
            username: principal.username.clone(),
            role: role.clone(),
        });
        exts.insert(cashpilot_updates_api::Caller {
            uid: principal.uid,
            role,
        });
        exts.insert(match principal.role {
            Role::Reader => cashpilot_reading_health::Caller::Reader,
            Role::Fleet => cashpilot_reading_health::Caller::Fleet,
            Role::Viewer => cashpilot_reading_health::Caller::Viewer,
            Role::Writer => cashpilot_reading_health::Caller::Writer,
            Role::Owner if principal.method == AuthMethod::Bearer => {
                cashpilot_reading_health::Caller::Admin
            }
            Role::Owner => cashpilot_reading_health::Caller::Owner,
        });
        exts.insert(match principal.role {
            Role::Reader => cashpilot_payout_api::Caller::Reader,
            Role::Fleet => cashpilot_payout_api::Caller::Fleet,
            Role::Viewer => cashpilot_payout_api::Caller::Viewer,
            Role::Writer => cashpilot_payout_api::Caller::Writer,
            Role::Owner => cashpilot_payout_api::Caller::Owner,
        });
        exts.insert(match principal.role {
            Role::Reader => cashpilot_income_api::Caller::Reader,
            Role::Fleet => cashpilot_income_api::Caller::Fleet,
            Role::Viewer => cashpilot_income_api::Caller::Viewer,
            Role::Writer => cashpilot_income_api::Caller::Writer,
            Role::Owner if principal.method == AuthMethod::Bearer => {
                cashpilot_income_api::Caller::Admin
            }
            Role::Owner => cashpilot_income_api::Caller::Owner {
                uid: principal.uid,
                name: "owner",
            },
        });
        exts.insert(match principal.role {
            Role::Reader => cashpilot_notification_api::Caller::Reader,
            Role::Fleet => cashpilot_notification_api::Caller::Fleet,
            Role::Viewer => cashpilot_notification_api::Caller::Viewer,
            Role::Writer => cashpilot_notification_api::Caller::Writer,
            Role::Owner if principal.method == AuthMethod::Bearer => {
                cashpilot_notification_api::Caller::Admin
            }
            Role::Owner => cashpilot_notification_api::Caller::Owner {
                uid: principal.uid,
                name: "owner",
            },
        });
        exts.insert(match principal.role {
            Role::Reader => cashpilot_net_earnings::Caller::Reader,
            Role::Fleet => cashpilot_net_earnings::Caller::Fleet,
            Role::Viewer => cashpilot_net_earnings::Caller::Viewer,
            Role::Writer => cashpilot_net_earnings::Caller::Writer,
            Role::Owner => cashpilot_net_earnings::Caller::Owner,
        });
    }
    next.run(request).await
}

#[derive(Clone)]
struct ConfigState {
    store: Arc<ServerStore>,
    rates: Option<cashpilot_server_jobs::LiveRates>,
    fleet: Option<cashpilot_server_jobs::FleetHealthState>,
}

/// Real `ServerStore`-backed `/api/config` and `/api/config/{slug}` routes (matching `app/main.py`).
#[cfg(test)]
pub(crate) fn config_routes(store: Arc<ServerStore>) -> Router {
    config_routes_with_state(store, None, None)
}

pub(crate) fn config_routes_with_state(
    store: Arc<ServerStore>,
    rates: Option<cashpilot_server_jobs::LiveRates>,
    fleet: Option<cashpilot_server_jobs::FleetHealthState>,
) -> Router {
    Router::new()
        .route("/api/config", get(get_config).post(post_config))
        .route("/api/config/{slug}", delete(delete_config_slug))
        .with_state(ConfigState {
            store,
            rates,
            fleet,
        })
}

/// Port of `app/database.py:get_config_masked` (`app/main.py:15144`).
/// Returns non-secret values plus `_secrets: {secret_key: bool}` with NO secret values.
async fn get_config(State(state): State<ConfigState>) -> Response {
    let store = state.store;
    let res = store.with_connection(|conn| -> rusqlite::Result<Value> {
        let mut stmt = conn.prepare("SELECT key, value FROM config ORDER BY key")?;
        // Read the storage class first: a mapped secret can stay a BLOB and must still report
        // as set (3.x `bool(r["value"])`, `app/database.py:2999-3000`), without its value ever
        // entering the response. Non-secret values keep the TEXT-only read.
        let rows = stmt.query_map([], |r| {
            let key: String = r.get(0)?;
            let (text, present) = match r.get_ref(1)? {
                rusqlite::types::ValueRef::Text(b) => {
                    (Some(String::from_utf8_lossy(b).into_owned()), !b.is_empty())
                }
                rusqlite::types::ValueRef::Blob(b) => (None, !b.is_empty()),
                rusqlite::types::ValueRef::Integer(i) => (None, i != 0),
                rusqlite::types::ValueRef::Real(f) => (None, f != 0.0),
                rusqlite::types::ValueRef::Null => (None, false),
            };
            Ok((key, text, present))
        })?;
        let mut out = Map::new();
        let mut secrets_set = Map::new();
        for row in rows.flatten() {
            let (key, text, present) = row;
            if is_secret_config_key(&key) {
                secrets_set.insert(key, Value::Bool(present));
            } else if let Some(val) = text {
                out.insert(key, Value::String(val));
            }
        }
        out.insert("_secrets".to_owned(), Value::Object(secrets_set));
        Ok(Value::Object(out))
    });
    match res {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct ExpectedTariff {
    price: String,
    currency: String,
}

#[derive(Deserialize)]
struct ConfigUpdate {
    data: BTreeMap<String, String>,
    #[serde(default)]
    expected_tariff: Option<ExpectedTariff>,
}

fn parse_heat_months(raw: Option<&str>) -> Option<Vec<u8>> {
    let s = raw.unwrap_or("");
    let tokens: Vec<&str> = s.split(',').map(str::trim).collect();
    if !tokens.iter().any(|t| !t.is_empty()) {
        return None;
    }
    let mut out = Vec::new();
    for tok in tokens {
        if tok.is_empty() || !tok.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let m: u8 = tok.parse().ok()?;
        if !(1..=12).contains(&m) {
            return None;
        }
        out.push(m);
    }
    Some(out)
}

/// Port of `app/main.py:_refuse_heat_without_months`.
fn refuse_heat_without_months(
    sanitized: &BTreeMap<String, String>,
    before: &BTreeMap<String, String>,
) -> Result<(), Response> {
    let mut merged = before.clone();
    for (k, v) in sanitized {
        merged.insert(k.clone(), v.clone());
    }
    for key in sanitized.keys() {
        let prefix = if let Some(p) = key.strip_suffix("_heat_months") {
            p
        } else if let Some(p) = key.strip_suffix("_heat") {
            p
        } else {
            continue;
        };
        let valid_prefix = (prefix.starts_with("worker_") && prefix.len() > "worker_".len())
            || (prefix.starts_with("power_device_") && prefix.len() > "power_device_".len());
        if !valid_prefix {
            continue;
        }
        let source = merged
            .get(&format!("{prefix}_heat"))
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if source.is_empty() || source == "none" {
            continue;
        }
        let months = merged
            .get(&format!("{prefix}_heat_months"))
            .map(String::as_str);
        if parse_heat_months(months).is_none() {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "Pick the months you heat." })),
            )
                .into_response());
        }
    }
    Ok(())
}

fn sanitize_credential(value: &str) -> String {
    let mut v = value.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        v = &v[1..v.len() - 1];
    }
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        v = &v[1..v.len() - 1];
    }
    if v.contains("%3D")
        || v.contains("%3d")
        || v.contains("%2F")
        || v.contains("%2f")
        || v.contains("%2B")
        || v.contains("%2b")
    {
        return percent_decode_str(v);
    }
    v.to_owned()
}

fn percent_decode_str(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_three_upper_ascii(s: &str) -> bool {
    s.len() == 3 && s.bytes().all(|b| b.is_ascii_uppercase())
}

fn tariff_currency_code(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed {
        "€" => "EUR".to_owned(),
        "£" => "GBP".to_owned(),
        other => other.to_ascii_uppercase(),
    }
}

fn check_upgrade_modes(data: &mut BTreeMap<String, String>) -> Result<(), Response> {
    let keys: Vec<String> = data
        .keys()
        .filter(|k| k.starts_with("worker_") && k.ends_with("_upgrade_mode"))
        .cloned()
        .collect();
    for key in keys {
        let mode = data
            .get(&key)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if mode != "announce" && mode != "managed" {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "Invalid upgrade mode; expected 'announce' or 'managed'" })),
            )
                .into_response());
        }
        data.insert(key, mode);
    }
    Ok(())
}

fn is_supported_fiat(code: &str, rates: Option<&cashpilot_server_jobs::LiveRates>) -> bool {
    if let Some(live) = rates {
        let cache = live.cache_snapshot();
        if cache.fiat_last_fetch > 0.0 || cache.fiat.len() > 1 {
            return code == "USD" || cache.fiat.contains_key(code);
        }
    }
    FRANKFURTER_CURRENCIES.contains(&code)
}

fn check_power_currency(
    data: &mut BTreeMap<String, String>,
    headers: &axum::http::HeaderMap,
    rates: Option<&cashpilot_server_jobs::LiveRates>,
) -> Result<(), Response> {
    let Some(raw) = data.get("power_currency").cloned() else {
        return Ok(());
    };
    let code = tariff_currency_code(&raw);
    if !code.is_empty() && (!is_three_upper_ascii(&code) || !is_supported_fiat(&code, rates)) {
        let detail = crate::metadata_routes::tr(
            headers,
            "api.power_currency_invalid",
            &json!({ "value": raw.trim() }),
        );
        return Err((StatusCode::BAD_REQUEST, Json(json!({ "detail": detail }))).into_response());
    }
    data.insert("power_currency".to_owned(), code);
    Ok(())
}

fn pair_rent_currencies(data: &mut BTreeMap<String, String>) -> Result<(), Response> {
    let cur_keys: Vec<String> = data
        .keys()
        .filter(|k| k.starts_with("worker_") && k.ends_with("_rent_currency"))
        .cloned()
        .collect();
    for key in cur_keys {
        let code = data
            .get(&key)
            .map(|s| s.trim().to_ascii_uppercase())
            .unwrap_or_default();
        if !code.is_empty() && !is_three_upper_ascii(&code) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "Rent currency must be a 3-letter ISO code" })),
            )
                .into_response());
        }
        data.insert(key, code);
    }
    let rent_keys: Vec<String> = data
        .keys()
        .filter(|k| k.starts_with("worker_") && k.ends_with("_rent"))
        .cloned()
        .collect();
    for key in rent_keys {
        if data.get(&key).is_some_and(|v| v.trim().is_empty()) {
            data.insert(format!("{key}_currency"), String::new());
        }
    }
    Ok(())
}

fn clean_ip_check_mode(raw: &str) -> Result<String, Response> {
    let mode = raw.trim().to_ascii_lowercase();
    match mode.as_str() {
        "off" | "local" | "online" => Ok(mode),
        _ => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "Invalid IP check mode" })),
        )
            .into_response()),
    }
}

const ENC_PREFIX: &str = "enc:";

fn import_waiting_key(slug: &str) -> String {
    format!("_import_waiting:{slug}")
}

fn removed_deployment_key(slug: &str) -> String {
    format!("{PREFIX_REMOVED_DEPLOYMENT}{slug}")
}

fn read_config_map(
    conn: &rusqlite::Connection,
    store: &ServerStore,
    decrypt_secrets: bool,
) -> rusqlite::Result<BTreeMap<String, String>> {
    let mut stmt = conn.prepare("SELECT key, value FROM config")?;
    let rows = stmt.query_map([], |r| {
        let key: String = r.get(0)?;
        let val = match r.get_ref(1)? {
            rusqlite::types::ValueRef::Text(b) => String::from_utf8_lossy(b).into_owned(),
            rusqlite::types::ValueRef::Blob(b) => String::from_utf8_lossy(b).into_owned(),
            rusqlite::types::ValueRef::Integer(i) => i.to_string(),
            rusqlite::types::ValueRef::Real(f) => f.to_string(),
            rusqlite::types::ValueRef::Null => String::new(),
        };
        Ok((key, val))
    })?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (k, v) = row?;
        let final_v = if decrypt_secrets && is_secret_config_key(&k) && v.starts_with(ENC_PREFIX) {
            // 3.x `_decrypt_checked` yields "" when the key does not match (`app/database.py:525-543`).
            store.fernet().decrypt_value(&v).unwrap_or_default()
        } else {
            v
        };
        out.insert(k, final_v);
    }
    Ok(out)
}

/// Config keys that scope a repeat payout tier: `{slug}_email` for every catalog service with
/// `cashout.min_after_first` (port of `app/catalog.py:payout_account_key`, `app/catalog.py:1308-1312`).
fn payout_account_keys() -> &'static BTreeSet<String> {
    static KEYS: OnceLock<BTreeSet<String>> = OnceLock::new();
    KEYS.get_or_init(|| {
        crate::live_routes::load_catalog()
            .services()
            .iter()
            .filter(|svc| {
                svc.data()
                    .get("cashout")
                    .and_then(|c| c.get("min_after_first"))
                    .is_some_and(|v| !v.is_null())
            })
            .map(|svc| format!("{}_email", svc.slug()))
            .collect()
    })
}

/// Upsert one config key inside the caller's open transaction through
/// `ServerStore::set_config_with_scope_in`, so ciphertext reuse, empty-secret encryption and the
/// ephemeral-key refusal stay in one place. A payout `_email` key is written scoped, as 3.x
/// `_config_write_values` does (`app/database.py:3022-3025`).
fn upsert_config_in_tx(
    conn: &rusqlite::Connection,
    store: &ServerStore,
    key: &str,
    value: &str,
) -> Result<(), String> {
    let scoped = payout_account_keys().contains(key);
    store
        .set_config_with_scope_in(conn, key, value, scoped)
        .map_err(|e| e.to_string())
}

enum ConfigTxOutcome {
    Committed(Value),
    Conflict(Value),
    Rejected(Response),
    InternalError,
}

/// Port of `app/main.py:api_set_config` (`app/main.py:15286-15383`).
async fn post_config(
    State(state): State<ConfigState>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Response {
    let store = state.store;
    let Ok(parsed) = serde_json::from_slice::<ConfigUpdate>(&body) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };

    // Check upgrade modes BEFORE credential sanitization (which strips quotes).
    let mut raw_check = parsed.data.clone();
    if let Err(resp) = check_upgrade_modes(&mut raw_check) {
        return resp;
    }

    let mut sanitized: BTreeMap<String, String> = parsed
        .data
        .into_iter()
        .map(|(k, v)| (k, sanitize_credential(&v)))
        .collect();

    if let Some(mode_val) = sanitized.get("ip_check_mode").cloned() {
        match clean_ip_check_mode(&mode_val) {
            Ok(cleaned) => {
                sanitized.insert("ip_check_mode".to_owned(), cleaned);
            }
            Err(resp) => return resp,
        }
    }

    if let Err(resp) = pair_rent_currencies(&mut sanitized) {
        return resp;
    }
    if let Err(resp) = check_power_currency(&mut sanitized, &headers, state.rates.as_ref()) {
        return resp;
    }
    if let Err(resp) = check_upgrade_modes(&mut sanitized) {
        return resp;
    }

    let clears_tariff = sanitized.get("power_price_per_kwh").map(String::as_str) == Some("")
        && sanitized
            .get("electricity_price_per_kwh")
            .map(String::as_str)
            == Some("");
    let checks_tariff = parsed.expected_tariff.is_some()
        && (sanitized.is_empty()
            || sanitized.contains_key("power_price_per_kwh")
            || sanitized.contains_key("electricity_price_per_kwh")
            || sanitized.contains_key("power_currency"));

    // End import login waits for any collector slug whose credentials are saved here.
    let end_wait_slugs: Vec<&str> = COLLECTOR_ARGS
        .iter()
        .map(|(slug, _)| *slug)
        .filter(|slug| {
            let prefix = format!("{slug}_");
            sanitized.keys().any(|k| k.starts_with(&prefix))
        })
        .collect();
    let known = known_catalog_slugs();
    let cat = crate::live_routes::load_catalog();

    let outcome = store.with_connection_mut(|conn| -> ConfigTxOutcome {
        if conn.execute_batch("BEGIN IMMEDIATE").is_err() {
            return ConfigTxOutcome::InternalError;
        }
        let inner = (|| -> Result<ConfigTxOutcome, ()> {
            let before = read_config_map(conn, &store, false).map_err(|_| ())?;
            if let Err(resp) = refuse_heat_without_months(&sanitized, &before) {
                return Ok(ConfigTxOutcome::Rejected(resp));
            }

            let response_json = if clears_tariff || checks_tariff {
                let price = before
                    .get("power_price_per_kwh")
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        before
                            .get("electricity_price_per_kwh")
                            .filter(|s| !s.is_empty())
                    })
                    .cloned()
                    .unwrap_or_default();
                let currency = before
                    .get("power_currency")
                    .cloned()
                    .unwrap_or_default();
                if let Some(ref exp) = parsed.expected_tariff
                    && (exp.price != price || exp.currency != currency)
                {
                    return Ok(ConfigTxOutcome::Conflict(json!({
                        "status": "conflict",
                        "power_price_per_kwh": price,
                        "power_currency": currency,
                        "saved": false,
                    })));
                }
                if sanitized.is_empty() {
                    return Ok(ConfigTxOutcome::Committed(json!({ "status": "saved" })));
                }
                let mut updated_tariff = before.clone();
                for (k, v) in &sanitized {
                    updated_tariff.insert(k.clone(), v.clone());
                }
                let cleared = !price.is_empty()
                    && updated_tariff
                        .get("power_price_per_kwh")
                        .is_none_or(String::is_empty)
                    && updated_tariff
                        .get("electricity_price_per_kwh")
                        .is_none_or(String::is_empty);
                json!({ "status": if cleared { "cleared" } else { "saved" } })
            } else {
                json!({ "status": "saved" })
            };

            for (k, v) in &sanitized {
                upsert_config_in_tx(conn, &store, k, v).map_err(|_| ())?;
            }
            for slug in &end_wait_slugs {
                let removed_key = removed_deployment_key(slug);
                let wait_key = import_waiting_key(slug);
                conn.execute(
                    "DELETE FROM config WHERE key = ?1 AND EXISTS (SELECT 1 FROM config WHERE key = ?2)",
                    rusqlite::params![&removed_key, &wait_key],
                )
                .map_err(|_| ())?;
                conn.execute("DELETE FROM config WHERE key = ?1", [&wait_key])
                    .map_err(|_| ())?;
            }

            // Auto-create "external" deployment rows inside the same transaction so a
            // lookup or insert failure rolls back the credential save instead of leaving
            // an apparently configured service untracked (`app/main.py:15327-15377`).
            let merged = read_config_map(conn, &store, true).map_err(|_| ())?;
            let removed: HashSet<&str> = merged
                .keys()
                .filter_map(|k| k.strip_prefix(PREFIX_REMOVED_DEPLOYMENT))
                .collect();
            for (slug, args) in COLLECTOR_ARGS {
                let prefix = format!("{slug}_");
                if !sanitized.keys().any(|k| k.starts_with(&prefix)) {
                    continue;
                }
                // Re-add a removed service only if one of its values changed or a secret was supplied.
                if removed.contains(slug)
                    && !sanitized.iter().any(|(k, v)| {
                        k.starts_with(&prefix)
                            && !v.is_empty()
                            && (before.get(k) != Some(v) || is_secret_config_key(k))
                    })
                {
                    continue;
                }
                if !known.is_empty() && !known.contains(*slug) {
                    continue;
                }
                if cat.is_discontinued(slug) {
                    continue;
                }
                let required: Vec<&str> = args
                    .iter()
                    .copied()
                    .filter(|a| !a.starts_with('?'))
                    .collect();
                let complete = !required.is_empty()
                    && required.iter().all(|arg| {
                        let key = format!("{slug}_{arg}");
                        merged.get(&key).is_some_and(|v| !v.trim().is_empty())
                    });
                if complete {
                    let exists = conn
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM deployments WHERE slug = ?1)",
                            [slug],
                            |r| r.get::<_, i64>(0),
                        )
                        .map_err(|_| ())?
                        != 0;
                    if !exists {
                        conn.execute(
                            "INSERT INTO deployments (slug, container_id, status) VALUES (?1, '', 'external')",
                            [slug],
                        )
                        .map_err(|_| ())?;
                    }
                }
            }

            Ok(ConfigTxOutcome::Committed(response_json))
        })();

        match inner {
            Ok(ConfigTxOutcome::Committed(val)) => {
                if conn.execute_batch("COMMIT").is_err() {
                    let _ = conn.execute_batch("ROLLBACK");
                    ConfigTxOutcome::InternalError
                } else {
                    ConfigTxOutcome::Committed(val)
                }
            }
            Ok(other @ (ConfigTxOutcome::Conflict(_) | ConfigTxOutcome::Rejected(_))) => {
                let _ = conn.execute_batch("ROLLBACK");
                other
            }
            Ok(ConfigTxOutcome::InternalError) | Err(()) => {
                let _ = conn.execute_batch("ROLLBACK");
                ConfigTxOutcome::InternalError
            }
        }
    });

    match outcome {
        ConfigTxOutcome::Committed(val) => {
            recheck_claim_consent(&store);
            (StatusCode::OK, Json(val)).into_response()
        }
        ConfigTxOutcome::Conflict(val) => (StatusCode::OK, Json(val)).into_response(),
        ConfigTxOutcome::Rejected(resp) => resp,
        ConfigTxOutcome::InternalError => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Port of `app/main.py:api_clear_service_config` (`app/main.py:15427-15480`).
/// Deletes only the service's known collector keys (+ signup_bonus + import_waiting),
/// never `LIKE '{slug}_%'`, and returns 404 for unknown slugs.
async fn delete_config_slug(
    State(state): State<ConfigState>,
    Path(slug): Path<String>,
) -> Response {
    let ConfigState { store, fleet, .. } = state;
    let Some(arg_keys) = collector_args_for(&slug) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Unknown service" })),
        )
            .into_response();
    };

    let mut config_keys: Vec<String> = arg_keys
        .iter()
        .map(|a| format!("{slug}_{}", a.trim_start_matches('?')))
        .collect();
    config_keys.push(format!("{slug}_signup_bonus"));
    config_keys.push(import_waiting_key(&slug));

    let clear_guard = match &fleet {
        Some(f) => Some(f.login_clear_lock.lock().await),
        None => None,
    };
    if let Some(f) = &fleet {
        f.bump_login_clear(&slug);
    }

    let res = store.with_connection_mut(|conn| -> rusqlite::Result<()> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let tx = (|| -> rusqlite::Result<()> {
            for key in &config_keys {
                conn.execute("DELETE FROM config WHERE key = ?1", [key])?;
            }
            let status: Option<String> = conn
                .query_row(
                    "SELECT status FROM deployments WHERE slug = ?1",
                    [&slug],
                    |r| r.get(0),
                )
                .ok();
            if status.as_deref() == Some("external") {
                crate::deployment_forget::forget_records(&store, conn, &slug, None)?;
            }
            conn.execute(
                "DELETE FROM alerts WHERE kind IN ('collector', 'notice') AND subject = ?1",
                [&slug],
            )?;
            Ok(())
        })();
        // A COMMIT that fails can leave the transaction open on the shared connection.
        match tx.and_then(|()| conn.execute_batch("COMMIT")) {
            Ok(()) => Ok(()),
            Err(e) => {
                if !conn.is_autocommit() {
                    let _ = conn.execute_batch("ROLLBACK");
                }
                Err(e)
            }
        }
    });

    if res.is_ok()
        && let Some(f) = &fleet
    {
        f.prune_cleared_bell_alerts(&slug);
    }
    drop(clear_guard);

    match res {
        Ok(()) => {
            recheck_claim_consent(&store);
            (StatusCode::OK, Json(json!({ "status": "cleared" }))).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Best-effort port of `app/routers/claims.py:recheck_consent` (`app/main.py:15415-15425`).
/// Ends auto-claim consent at once when a service's saved login was removed or changed.
/// A login that cannot be decrypted is neither, so it keeps consent (3.x `_login_gone`).
fn recheck_claim_consent(store: &ServerStore) {
    recheck_claim_consent_with_hook(store, || {});
}

fn recheck_claim_consent_with_hook<F: FnOnce()>(store: &ServerStore, between_reads: F) {
    type ClaimConsentRow = (String, Option<String>, Option<String>);
    let rows_res: rusqlite::Result<Vec<ClaimConsentRow>> = store.with_connection(|conn| {
        let mut stmt = conn
            .prepare("SELECT slug, enabled_at, login_fp FROM claim_state WHERE auto_enabled = 1")?;
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        mapped.collect()
    });
    let rows = match rows_res {
        Ok(r) => r,
        Err(_) => {
            eprintln!(
                "Daily rewards: could not recheck auto-claim consent: claim_state read failed"
            );
            return;
        }
    };
    if rows.is_empty() {
        return;
    }
    between_reads();
    let settings = match store.config_snapshot() {
        Ok(settings) => settings,
        Err(_) => {
            eprintln!("Daily rewards: could not recheck auto-claim consent: config read failed");
            return;
        }
    };
    let config = settings.values;
    let now = Utc::now().to_rfc3339();
    for (slug, enabled_at, stored_fp) in rows {
        let reason = if !cashpilot_collectors_live::has_credentials(&slug, &config) {
            let prefix = format!("{slug}_");
            if settings
                .unreadable_keys
                .iter()
                .any(|key| key.starts_with(&prefix))
            {
                continue;
            }
            "no_credentials"
        } else {
            let stored = stored_fp.as_deref().filter(|s| !s.is_empty());
            let current = cashpilot_collectors_live::login_fingerprint(&slug, &config);
            if stored.is_none() || current.as_deref() != stored {
                "login_changed"
            } else {
                continue;
            }
        };
        let update_res = store.with_connection_mut(|conn| -> rusqlite::Result<()> {
            let changed = conn.execute(
                "UPDATE claim_state
                 SET auto_enabled = 0, next_attempt_at = NULL, updated_at = datetime('now')
                 WHERE slug = ?1 AND auto_enabled = 1 AND enabled_at IS ?2",
                rusqlite::params![&slug, &enabled_at],
            )?;
            if changed > 0 {
                if let Err(err) = conn.execute(
                    "INSERT INTO claim_log (slug, at, trigger, result, detail)
                     VALUES (?1, ?2, 'system', 'turned_off', ?3)",
                    rusqlite::params![&slug, &now, reason],
                ) {
                    eprintln!(
                        "Daily rewards: could not record consent lapse log for {slug}: {}",
                        err.sqlite_error_code()
                            .map(|c| format!("{c:?}"))
                            .unwrap_or_else(|| "sqlite_error".to_owned())
                    );
                }
                if let Err(err) = conn.execute(
                    "INSERT INTO audit_events (action, target, outcome, detail)
                     VALUES ('reward_auto_off', ?1, 'not_offered', ?2)",
                    rusqlite::params![&slug, reason],
                ) {
                    eprintln!(
                        "Daily rewards: could not record consent lapse audit for {slug}: {}",
                        err.sqlite_error_code()
                            .map(|c| format!("{c:?}"))
                            .unwrap_or_else(|| "sqlite_error".to_owned())
                    );
                }
            }
            Ok(())
        });
        if let Err(err) = update_res {
            eprintln!(
                "Daily rewards: could not recheck auto-claim consent for {slug}: {}",
                err.sqlite_error_code()
                    .map(|c| format!("{c:?}"))
                    .unwrap_or_else(|| "sqlite_error".to_owned())
            );
        }
    }
}

/// Real `ServerStore`-backed `/api/workers` directory routes for companion calls.
#[derive(Clone)]
struct WorkerDirectoryState {
    store: Arc<ServerStore>,
    fixed_now: Option<DateTime<Utc>>,
}

pub(crate) fn worker_directory_routes(
    store: Arc<ServerStore>,
    fixed_now: Option<DateTime<Utc>>,
) -> Router {
    Router::new()
        .route("/api/workers", get(list_workers))
        .route(
            "/api/workers/{worker_id}",
            get(get_worker).delete(delete_worker),
        )
        .with_state(WorkerDirectoryState { store, fixed_now })
}

fn is_android_info(si: &Value) -> bool {
    crate::fleet_bridge::is_phone_system_info(Some(si))
}

fn is_desktop_info(si: &Value) -> bool {
    si.get("device_type").and_then(Value::as_str) == Some("desktop")
}

/// Snapshot of app/version.py current(), display() and series() for this server.
pub(crate) struct Release {
    pub current: String,
    pub display: String,
    pub series: Option<String>,
}

static RELEASE: OnceLock<Release> = OnceLock::new();

impl Release {
    fn new(current: &str) -> Self {
        let series = version_series(current);
        let display = if series.is_some() && !current.starts_with('v') {
            format!("v{current}")
        } else {
            current.to_owned()
        };
        Self {
            current: current.to_owned(),
            display,
            series,
        }
    }
}

/// The CLI has already read the environment into ServerSettings.
pub fn install_release(current: &str) {
    RELEASE.get_or_init(|| Release::new(current));
}

pub(crate) fn release() -> &'static Release {
    // Direct router hosts build without the CLI. The version route initializes
    // this once during construction, before the first request.
    RELEASE.get_or_init(|| {
        let raw = std::env::var("CASHPILOT_VERSION").ok();
        Release::new(cashpilot_config::ServerSettings::release_version(
            raw.as_deref(),
        ))
    })
}

fn is_ascii_release_digits(part: &str) -> bool {
    !part.is_empty() && part.len() <= 9 && part.bytes().all(|b| b.is_ascii_digit())
}

fn is_release_str(text: &str) -> bool {
    !text.is_empty() && text != "dev" && text != "latest"
}

fn version_series(raw: &str) -> Option<String> {
    let text = raw.trim();
    let text = text.strip_prefix('v').unwrap_or(text);
    if !is_release_str(text) {
        return None;
    }
    let mut parts = text.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    if !is_ascii_release_digits(major) || !is_ascii_release_digits(minor) {
        return None;
    }
    Some(format!("{major}.{minor}"))
}

fn has_clean_release_tuple(raw: &str) -> bool {
    let text = raw.trim();
    let text = text.strip_prefix('v').unwrap_or(text);
    if !is_release_str(text) {
        return false;
    }
    let parts: Vec<&str> = text.split('.').collect();
    !parts.is_empty() && parts.iter().all(|p| is_ascii_release_digits(p))
}

/// Port of `app/version.py:skewed`: compares `MAJOR.MINOR` release series only
/// when both sides are clean releases.
fn versions_skewed(reference: Option<&str>, worker_ver: Option<&str>) -> bool {
    let (Some(r), Some(w)) = (reference, worker_ver) else {
        return false;
    };
    let (Some(rs), Some(ws)) = (version_series(r), version_series(w)) else {
        return false;
    };
    if !has_clean_release_tuple(r) || !has_clean_release_tuple(w) {
        return false;
    }
    rs != ws
}

const PRIVATE_HOSTS_TEXT: &str = "localhost, a LAN, link-local or Tailscale IP (10.x.x.x, 172.16-31.x.x, 192.168.x.x, 169.254.x.x, 100.64-127.x.x, or IPv6 fc00::/7 or fe80::/10), a single-label name such as cashpilot-ui, or a name under .local, .lan, .home.arpa, .internal or .ts.net";
const PRIVATE_SUFFIXES: &[&str] = &[".local", ".lan", ".home.arpa", ".internal", ".ts.net"];

fn cleartext_allowed_host(raw_host: &str) -> bool {
    let host = raw_host
        .to_ascii_lowercase()
        .strip_prefix('[')
        .unwrap_or(&raw_host.to_ascii_lowercase())
        .to_owned();
    let host = host.strip_suffix(']').unwrap_or(&host);
    let host = host.trim_end_matches('.');
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b':' | b'-'))
    {
        return false;
    }
    if host == "localhost" {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        let normalized = match ip {
            std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => std::net::IpAddr::V4(v4),
                None => std::net::IpAddr::V6(v6),
            },
            v4 => v4,
        };
        return match normalized {
            std::net::IpAddr::V4(v4) => {
                let o = v4.octets();
                o[0] == 127
                    || o[0] == 10
                    || (o[0] == 172 && (16..=31).contains(&o[1]))
                    || (o[0] == 192 && o[1] == 168)
                    || (o[0] == 169 && o[1] == 254)
                    || (o[0] == 100 && (64..=127).contains(&o[1]))
            }
            std::net::IpAddr::V6(v6) => {
                let s = v6.segments();
                v6.is_loopback() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80
            }
        };
    }
    if host.contains('.') {
        return PRIVATE_SUFFIXES
            .iter()
            .any(|sfx| host.ends_with(sfx) && host.len() > sfx.len());
    }
    if host.contains(':') {
        return false;
    }
    let is_numeric = host.bytes().all(|b| b.is_ascii_digit())
        || host
            .strip_prefix("0x")
            .is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_hexdigit()));
    !is_numeric
}

/// Port of `app/worker_proxy.py:plain_http_refusal` + `app/cleartext.py`.
fn plain_http_refusal(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return Some(
            "This worker's address cannot be parsed, so CashPilot Club sends it nothing."
                .to_owned(),
        );
    };
    let scheme = parsed.scheme();
    if !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let host = parsed.host_str().unwrap_or("");
    if !host.is_empty() && cleartext_allowed_host(host) {
        return None;
    }
    let display_host = if host.is_empty() { "(no host)" } else { host };
    Some(format!(
        "This worker's address is plain http:// to {display_host}, which is not a private address, \
         so CashPilotClub sends it nothing: its key would cross the internet unencrypted. On that \
         worker, set CASHPILOT_WORKER_URL to an https:// address, or to an http:// address on your \
         own network: {PRIVATE_HOSTS_TEXT}."
    ))
}

fn worker_upgrade_lock(si: &Value) -> Option<bool> {
    let features = si.get("features")?.as_array()?;
    let has_flag = features.iter().any(|f| f.as_str() == Some("upgrade_lock"));
    if !has_flag {
        return None;
    }
    si.get("upgrade_lock").and_then(Value::as_bool)
}

struct WorkerRow {
    id: i64,
    name: String,
    url: String,
    client_id: String,
    status: String,
    last_heartbeat: Option<String>,
    containers_raw: String,
    apps_raw: String,
    system_info_raw: String,
    key_confirmed: i64,
    key_issued_at: Option<String>,
    registered_at: Option<String>,
}

fn default_rent_currency(config: &BTreeMap<String, String>) -> Option<String> {
    if let Some(raw) = config.get("power_currency").map(|v| v.trim())
        && !raw.is_empty()
    {
        let code = match raw {
            "€" => "EUR".to_owned(),
            "£" => "GBP".to_owned(),
            other => other.to_ascii_uppercase(),
        };
        return Some(code);
    }
    let price_raw = config
        .get("power_price_per_kwh")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            config
                .get("electricity_price_per_kwh")
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
        });
    let has_price = price_raw
        .and_then(|v| v.parse::<f64>().ok())
        .is_some_and(|n| n.is_finite() && n > 0.0);
    has_price.then(|| "EUR".to_owned())
}

fn build_worker_json(
    row: WorkerRow,
    config: &BTreeMap<String, String>,
    show_pool_user: bool,
    include_fleet_fields: bool,
    now: DateTime<Utc>,
    updates: Option<&cashpilot_server_jobs::UpdateCheckState>,
) -> Value {
    let containers: Value = serde_json::from_str(&row.containers_raw).unwrap_or(json!([]));
    let apps: Value = serde_json::from_str(&row.apps_raw).unwrap_or(json!([]));
    let mut system_info = crate::placement::decode_info_lossy(Some(&row.system_info_raw));
    cashpilot_fleet_summary_api::miners::public_worker_miners(&mut system_info, show_pool_user);

    let android = is_android_info(&system_info);
    let (container_count, running_count) = if android {
        let arr = apps.as_array();
        let total = arr.map_or(0, Vec::len);
        let running = arr.map_or(0, |a| {
            a.iter()
                .filter(|item| item.get("running").and_then(Value::as_bool) == Some(true))
                .count()
        });
        (total, running)
    } else {
        let arr = containers.as_array();
        let total = arr.map_or(0, Vec::len);
        let running = arr.map_or(0, |a| {
            a.iter()
                .filter(|item| item.get("status").and_then(Value::as_str) == Some("running"))
                .count()
        });
        (total, running)
    };

    let enrollment = enrollment_state(row.key_issued_at.as_deref(), row.key_confirmed != 0, now);
    let locked_out = enrollment == "incomplete";

    let mut obj = Map::new();
    obj.insert("id".to_owned(), json!(row.id));
    obj.insert("name".to_owned(), json!(row.name));
    obj.insert("url".to_owned(), json!(row.url));
    obj.insert("client_id".to_owned(), json!(row.client_id));
    obj.insert("status".to_owned(), json!(row.status));
    obj.insert("last_heartbeat".to_owned(), json!(row.last_heartbeat));
    obj.insert("containers".to_owned(), containers);
    obj.insert("apps".to_owned(), apps);
    obj.insert("system_info".to_owned(), system_info.clone());
    obj.insert("container_count".to_owned(), json!(container_count));
    obj.insert("running_count".to_owned(), json!(running_count));
    obj.insert("key_confirmed".to_owned(), json!(row.key_confirmed));
    obj.insert("key_issued_at".to_owned(), json!(row.key_issued_at));
    obj.insert("registered_at".to_owned(), json!(row.registered_at));
    obj.insert("enrollment".to_owned(), json!(enrollment));
    obj.insert("locked_out".to_owned(), json!(locked_out));

    if include_fleet_fields {
        let ui_version = &release().current;
        let worker_ver = system_info.get("version").and_then(Value::as_str);
        let android_latest = updates.and_then(|u| u.android_tag());
        let server_latest = updates.and_then(|u| u.latest_tag());
        let desktop = is_desktop_info(&system_info);
        let reference: Option<&str> = if android {
            android_latest.as_deref()
        } else if desktop {
            None
        } else {
            Some(ui_version.as_str())
        };
        let latest: Option<&str> = if android {
            android_latest.as_deref()
        } else if desktop {
            None
        } else {
            server_latest.as_deref()
        };
        let upgrade_mode = if row.client_id.is_empty() {
            "announce"
        } else if config
            .get(&format!("worker_{}_upgrade_mode", row.client_id))
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("managed"))
        {
            "managed"
        } else {
            "announce"
        };
        let watts = config
            .get(&format!("worker_{}_watts", row.client_id))
            .or_else(|| config.get(&format!("worker_{}_watts", row.id)))
            .and_then(|v| v.trim().parse::<f64>().ok());
        let dedicated = config
            .get(&format!("worker_{}_dedicated", row.client_id))
            .or_else(|| config.get(&format!("worker_{}_dedicated", row.id)))
            .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"));
        // Port of `app/main.py:_worker_is_metered` + `app/power.py:is_metered`.
        let unmetered_key = format!("worker_{}_unmetered", row.client_id);
        let is_metered = match config
            .get(&unmetered_key)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
        {
            Some(v) => !(v == "1" || v.eq_ignore_ascii_case("true")),
            None => system_info
                .get("metered")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        };
        let unmetered = !is_metered;
        let rent = config
            .get(&format!("worker_{}_rent", row.client_id))
            .or_else(|| config.get(&format!("worker_{}_rent", row.id)))
            .and_then(|v| v.trim().parse::<f64>().ok());
        let rent_currency = config
            .get(&format!("worker_{}_rent_currency", row.client_id))
            .or_else(|| config.get(&format!("worker_{}_rent_currency", row.id)))
            .map(|v| v.trim().to_ascii_uppercase())
            .filter(|v| !v.is_empty())
            .or_else(|| default_rent_currency(config));
        let url_refused = if row.url.is_empty() {
            None
        } else {
            plain_http_refusal(&row.url)
        };

        obj.insert("ui_version".to_owned(), json!(ui_version));
        obj.insert("reference_version".to_owned(), json!(reference));
        obj.insert(
            "version_skew".to_owned(),
            json!(versions_skewed(reference, worker_ver)),
        );
        obj.insert("latest_version".to_owned(), json!(latest));
        obj.insert(
            "update_available".to_owned(),
            json!(latest.is_some_and(|l| {
                worker_ver.is_some_and(|w| cashpilot_server_jobs::is_newer_release(l, w))
            })),
        );
        obj.insert("upgrade_mode".to_owned(), json!(upgrade_mode));
        obj.insert(
            "upgrade_lock".to_owned(),
            json!(worker_upgrade_lock(&system_info)),
        );
        obj.insert("watts".to_owned(), json!(watts));
        obj.insert("dedicated".to_owned(), json!(dedicated));
        obj.insert("unmetered".to_owned(), json!(unmetered));
        obj.insert("rent".to_owned(), json!(rent));
        obj.insert("rent_currency".to_owned(), json!(rent_currency));
        obj.insert("url_refused".to_owned(), json!(url_refused));
        obj.insert("egress_score".to_owned(), Value::Null);
    }

    Value::Object(obj)
}

async fn list_workers(
    State(state): State<WorkerDirectoryState>,
    principal: Option<Extension<Principal>>,
    updates: Option<Extension<cashpilot_server_jobs::UpdateCheckState>>,
) -> Response {
    let show_pool_user = principal.as_ref().is_some_and(|p| p.role == Role::Owner);
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let updates_ref = updates.as_ref().map(|Extension(u)| u);
    let res = state.store.with_connection(|conn| -> rusqlite::Result<Vec<Value>> {
        let mut config = BTreeMap::new();
        if let Ok(mut cstmt) = conn.prepare("SELECT key, value FROM config")
            && let Ok(crows) =
                cstmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (k, v) in crows.flatten() {
                config.insert(k, v);
            }
        }
        let mut stmt = conn.prepare(
            "SELECT id, name, COALESCE(url, ''), COALESCE(client_id, ''), COALESCE(status, 'online'), \
             last_heartbeat, COALESCE(containers, '[]'), COALESCE(apps, '[]'), \
             COALESCE(system_info, '{}'), COALESCE(key_confirmed, 0), key_issued_at, registered_at \
             FROM workers ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(WorkerRow {
                id: r.get(0)?,
                name: r.get(1)?,
                url: r.get(2)?,
                client_id: r.get(3)?,
                status: r.get(4)?,
                last_heartbeat: r.get(5)?,
                containers_raw: r.get(6)?,
                apps_raw: r.get(7)?,
                system_info_raw: r.get(8)?,
                key_confirmed: r.get(9)?,
                key_issued_at: r.get(10)?,
                registered_at: r.get(11)?,
            })
        })?;
        let mut placements_by_worker: BTreeMap<i64, std::collections::BTreeSet<String>> =
            BTreeMap::new();
        // A copy behind a proxy can be all that is left of a service on a box.
        let mut pstmt = conn.prepare(
            "SELECT slug, worker_id FROM deployment_specs UNION SELECT slug, worker_id FROM proxied_copies",
        )?;
        let prows = pstmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for prow in prows {
            let (slug, wid) = prow?;
            if !slug.is_empty() {
                placements_by_worker.entry(wid).or_default().insert(slug);
            }
        }
        let mut out = Vec::new();
        for row in rows {
            let row = row?;
            let wid = row.id;
            let mut obj = build_worker_json(
                row,
                &config,
                show_pool_user,
                true,
                now,
                updates_ref,
            );
            if let Some(map) = obj.as_object_mut() {
                let slugs: Vec<String> = placements_by_worker
                    .remove(&wid)
                    .map(|s| s.into_iter().collect())
                    .unwrap_or_default();
                map.insert("deployed_slugs".to_owned(), json!(slugs));
            }
            crate::fleet_links::annotate(conn, wid, &mut obj)?;
            out.push(obj);
        }
        Ok(out)
    });
    match res {
        Ok(list) => (StatusCode::OK, Json(Value::Array(list))).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn get_worker(
    State(state): State<WorkerDirectoryState>,
    principal: Option<Extension<Principal>>,
    Path(worker_id): Path<i64>,
) -> Response {
    let show_pool_user = principal.as_ref().is_some_and(|p| p.role == Role::Owner);
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let res = state.store.with_connection(|conn| -> rusqlite::Result<Option<Value>> {
        let mut stmt = conn.prepare(
            "SELECT id, name, COALESCE(url, ''), COALESCE(client_id, ''), COALESCE(status, 'online'), \
             last_heartbeat, COALESCE(containers, '[]'), COALESCE(apps, '[]'), \
             COALESCE(system_info, '{}'), COALESCE(key_confirmed, 0), key_issued_at, registered_at \
             FROM workers WHERE id = ?1",
        )?;
        let mut rows = stmt.query_map([worker_id], |r| {
            Ok(WorkerRow {
                id: r.get(0)?,
                name: r.get(1)?,
                url: r.get(2)?,
                client_id: r.get(3)?,
                status: r.get(4)?,
                last_heartbeat: r.get(5)?,
                containers_raw: r.get(6)?,
                apps_raw: r.get(7)?,
                system_info_raw: r.get(8)?,
                key_confirmed: r.get(9)?,
                key_issued_at: r.get(10)?,
                registered_at: r.get(11)?,
            })
        })?;
        match rows.next() {
            Some(Ok(row)) => {
                let mut worker = build_worker_json(
                    row,
                    &BTreeMap::new(),
                    show_pool_user,
                    false,
                    now,
                    None,
                );
                crate::fleet_links::annotate(conn, worker_id, &mut worker)?;
                Ok(Some(worker))
            }
            Some(Err(e)) => Err(e),
            None => Ok(None),
        }
    });
    match res {
        Ok(Some(w)) => (StatusCode::OK, Json(w)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Worker not found" })),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Port of `app/database.py:delete_worker` (`app/database.py:5059-5116`) in one
/// `BEGIN IMMEDIATE` transaction: retire active device_identities, unbind enrollment_tokens,
/// clear per-worker upgrade_mode, delete worker, delete proxied_copies, and delete activity rows.
pub(crate) fn delete_worker_tx(
    store: &ServerStore,
    worker_id: i64,
) -> Result<bool, cashpilot_store_server::StoreError> {
    store.delete_worker_tx(worker_id)
}

async fn delete_worker(
    State(state): State<WorkerDirectoryState>,
    Path(worker_id): Path<i64>,
) -> Response {
    let catalog = crate::live_routes::load_catalog();
    let id_keys = catalog.all_identity_keys();
    match state
        .store
        .delete_worker_with_identities_tx(worker_id, &id_keys)
    {
        Ok(true) => {
            crate::fleet_links::close_worker(&state.store, worker_id);
            (StatusCode::OK, Json(json!({ "status": "deleted" }))).into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Worker not found" })),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": "Database error" })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::header};
    use cashpilot_store_server::{FernetKey, KeySource};
    use rusqlite::OptionalExtension;
    use tower::ServiceExt;

    fn make_ephemeral_store() -> (tempfile::TempDir, Arc<ServerStore>) {
        let dir = tempfile::tempdir().unwrap();
        // main.rs stays the only store opener in src/ (tests/serve_lock.rs), so migrate the file directly.
        let db_path = dir.path().join(cashpilot_store_server::SERVER_DB_FILENAME);
        cashpilot_store_server::upgrade_to_v4(&db_path).unwrap();
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let fernet = FernetKey::generate().unwrap();
        let store = ServerStore::from_connection(conn, fernet, KeySource::Generated, true).unwrap();
        (dir, Arc::new(store))
    }

    #[test]
    fn discontinued_cashouts_follow_payment_time_then_id() {
        let (_dir, store) = make_ephemeral_store();
        store.with_connection(|db| {
            db.execute_batch(
                "INSERT INTO payouts (platform, amount, currency, confirmed, method, detected_at)
                 VALUES ('repocket', 3, 'USD', 1, '', '2026-06-12'),
                        ('repocket', 1, 'USD', 1, '', '2026-06-11'),
                        ('repocket', 2, 'USD', 1, '', '2026-06-11')",
            )
            .unwrap();
            for reverse in [false, true] {
                db.pragma_update(None, "reverse_unordered_selects", reverse)
                    .unwrap();
                let rows = load_discontinued_context(db).unwrap();
                let amounts: Vec<_> = rows.cashouts["repocket"].iter().map(|r| r.amount).collect();
                assert_eq!(amounts, [1.0, 2.0, 3.0]);
            }
        });
    }

    fn synth_secret(prefix: &str) -> String {
        format!("{prefix}-{}-val", 67890)
    }

    /// Major 2 (`store_bridge.rs:652`): tariff transaction must fail closed on ephemeral-key
    /// secret writes with NO plaintext fallback and roll back the tariff update.
    #[tokio::test]
    async fn tariff_secret_save_fails_closed_on_ephemeral_key_without_plaintext() {
        let (_dir, store) = make_ephemeral_store();
        store.set_config("power_price_per_kwh", "0.20").unwrap();
        store.set_config("power_currency", "USD").unwrap();
        let app = config_routes(store.clone());
        let pw = synth_secret("hg-eph");

        let resp = app
            .oneshot(
                Request::post("/api/config")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "data": {
                                "power_price_per_kwh": "0.25",
                                "honeygain_password": pw,
                            },
                            "expected_tariff": { "price": "0.20", "currency": "USD" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);

        let (raw_pw, price): (Option<String>, Option<String>) = store.with_connection(|conn| {
            let p = conn
                .query_row(
                    "SELECT value FROM config WHERE key = 'honeygain_password'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .unwrap();
            let pr = conn
                .query_row(
                    "SELECT value FROM config WHERE key = 'power_price_per_kwh'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .unwrap();
            (p, pr)
        });
        assert_eq!(
            raw_pw, None,
            "secret must never be written (plaintext or ciphertext) on ephemeral key"
        );
        assert_eq!(
            price.as_deref(),
            Some("0.20"),
            "tariff update must roll back when secret write fails"
        );
    }

    /// Major 4 (`store_bridge.rs:715`): ordinary config save must be atomic so a failed secret
    /// write rolls back earlier non-secret updates in the same request.
    #[tokio::test]
    async fn ordinary_config_save_is_atomic_on_secret_write_failure() {
        let (_dir, store) = make_ephemeral_store();
        store
            .set_config("honeygain_email", "old@example.com")
            .unwrap();
        let app = config_routes(store.clone());
        let pw = synth_secret("hg-atom");

        let resp = app
            .oneshot(
                Request::post("/api/config")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "data": {
                                "honeygain_email": "new@example.com",
                                "honeygain_password": pw,
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            store.get_config("honeygain_email").unwrap().as_deref(),
            Some("old@example.com"),
            "non-secret update must roll back when secret write fails"
        );
        assert_eq!(store.get_config("honeygain_password").unwrap(), None);
    }

    #[tokio::test]
    async fn workers_route_reports_reference_skew_latest_and_update_available() {
        let (_dir, store) = make_ephemeral_store();
        store
            .with_connection(|conn| -> rusqlite::Result<()> {
                conn.execute(
                    "INSERT INTO workers (name, url, client_id, status, system_info) VALUES (?1, ?2, ?3, 'online', ?4)",
                    rusqlite::params![
                        "srv-old",
                        "http://192.168.1.10:9090",
                        "w-srv-old",
                        json!({"version": "4.0.0", "os": "Linux"}).to_string(),
                    ],
                )?;
                conn.execute(
                    "INSERT INTO workers (name, url, client_id, status, system_info) VALUES (?1, ?2, ?3, 'online', ?4)",
                    rusqlite::params![
                        "phone-old",
                        "",
                        "w-phone-old",
                        json!({"version": "1.4.0", "device_type": "android", "os": "Android"}).to_string(),
                    ],
                )?;
                conn.execute(
                    "INSERT INTO workers (name, url, client_id, status, system_info) VALUES (?1, ?2, ?3, 'online', ?4)",
                    rusqlite::params![
                        "desk-node",
                        "",
                        "w-desk",
                        json!({"version": "0.9.0", "device_type": "desktop", "os": "Windows"}).to_string(),
                    ],
                )?;
                Ok(())
            })
            .unwrap();

        let updates = cashpilot_server_jobs::UpdateCheckState::new(true);
        updates.set_latest_tag("v4.2.0".to_owned());
        updates.set_android_tag("v1.5.0".to_owned());

        let app = worker_directory_routes(store.clone(), None).layer(axum::Extension(updates));
        let resp = app
            .oneshot(Request::get("/api/workers").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let workers: Vec<Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(workers.len(), 3);

        let srv = workers.iter().find(|w| w["name"] == "srv-old").unwrap();
        assert_eq!(srv["reference_version"], json!(release().current));
        assert_eq!(srv["latest_version"], json!("v4.2.0"));
        assert_eq!(srv["update_available"], json!(true));

        let phone = workers.iter().find(|w| w["name"] == "phone-old").unwrap();
        assert_eq!(phone["reference_version"], json!("v1.5.0"));
        assert_eq!(phone["version_skew"], json!(true));
        assert_eq!(phone["latest_version"], json!("v1.5.0"));
        assert_eq!(phone["update_available"], json!(true));

        let desk = workers.iter().find(|w| w["name"] == "desk-node").unwrap();
        assert_eq!(desk["reference_version"], Value::Null);
        assert_eq!(desk["version_skew"], json!(false));
        assert_eq!(desk["latest_version"], Value::Null);
        assert_eq!(desk["update_available"], json!(false));
    }

    #[tokio::test]
    async fn a_worker_address_that_cannot_be_parsed_is_named_and_the_others_still_show() {
        let (_dir, store) = make_ephemeral_store();
        store.with_connection(|c| {
            c.execute_batch(
                "INSERT INTO workers (name, url, client_id, status) VALUES \
                 ('broken', 'http://[bad', 'w-1', 'online'), \
                 ('home', 'http://192.168.1.10:8081', 'w-2', 'online'), \
                 ('public', 'http://203.0.113.7:8081', 'w-3', 'online');",
            )
            .unwrap();
        });
        let resp = worker_directory_routes(store, None)
            .oneshot(Request::get("/api/workers").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let workers: Vec<Value> = serde_json::from_slice(&body).unwrap();
        for (name, refused) in [
            ("broken", Some("cannot be parsed")),
            ("home", None),
            ("public", Some("plain http:// to 203.0.113.7")),
        ] {
            let row = workers.iter().find(|w| w["name"] == name).unwrap();
            let shown = row["url_refused"].as_str();
            match refused {
                Some(words) => assert!(shown.is_some_and(|s| s.contains(words)), "{row}"),
                None => assert_eq!(shown, None, "{row}"),
            }
        }
    }

    #[test]
    fn recheck_claim_consent_interleaving_keeps_new_consent_and_lapses_changed_login() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) =
            ServerStore::open(dir.path(), cashpilot_store_server::OpenOptions::default()).unwrap();
        let cfg_a = BTreeMap::from([
            ("honeygain_email".to_owned(), "a@example.com".to_owned()),
            ("honeygain_password".to_owned(), "pw1".to_owned()),
        ]);
        let cfg_b = BTreeMap::from([
            ("honeygain_email".to_owned(), "b@example.com".to_owned()),
            ("honeygain_password".to_owned(), "pw1".to_owned()),
        ]);
        let fp_a = cashpilot_collectors_live::login_fingerprint("honeygain", &cfg_a).unwrap();
        let fp_b = cashpilot_collectors_live::login_fingerprint("honeygain", &cfg_b).unwrap();

        // Interleaving 1: between the two reads of an unrelated save, the owner switches to
        // login B and grants fresh consent (enabled_at = 't2'). Consent for B must stay on.
        store
            .set_config("honeygain_email", "a@example.com")
            .unwrap();
        store.set_config("honeygain_password", "pw1").unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO claim_state (slug, auto_enabled, enabled_at, login_fp)
                 VALUES ('honeygain', 1, 't1', ?1)",
                [&fp_a],
            )
            .unwrap();
        });
        recheck_claim_consent_with_hook(&store, || {
            store
                .set_config("honeygain_email", "b@example.com")
                .unwrap();
            store.with_connection(|conn| {
                conn.execute(
                    "UPDATE claim_state SET auto_enabled = 1, enabled_at = 't2', login_fp = ?1 WHERE slug = 'honeygain'",
                    [&fp_b],
                )
                .unwrap();
            });
        });
        let (on_after_1, enabled_at_1): (i64, String) = store.with_connection(|conn| {
            conn.query_row(
                "SELECT auto_enabled, enabled_at FROM claim_state WHERE slug = 'honeygain'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        });
        assert_eq!(
            (on_after_1, enabled_at_1.as_str()),
            (1, "t2"),
            "unrelated save must not switch off a newer consent granted between its two reads"
        );

        // Interleaving 2 (reverse): login changes to B between the two reads without a new
        // consent. The stale consent for A must be switched off.
        store
            .set_config("honeygain_email", "a@example.com")
            .unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "UPDATE claim_state SET auto_enabled = 1, enabled_at = 't3', login_fp = ?1 WHERE slug = 'honeygain'",
                [&fp_a],
            )
            .unwrap();
        });
        recheck_claim_consent_with_hook(&store, || {
            store
                .set_config("honeygain_email", "b@example.com")
                .unwrap();
        });
        let on_after_2: i64 = store.with_connection(|conn| {
            conn.query_row(
                "SELECT auto_enabled FROM claim_state WHERE slug = 'honeygain'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(
            on_after_2, 0,
            "login changed between the two reads without re-consent must lapse consent"
        );
    }

    #[test]
    fn recheck_claim_consent_keeps_consent_while_the_login_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) =
            ServerStore::open(dir.path(), cashpilot_store_server::OpenOptions::default()).unwrap();
        store
            .set_config("honeygain_email", "a@example.com")
            .unwrap();
        store.set_config("honeygain_password", "pw1").unwrap();
        let fp = cashpilot_collectors_live::login_fingerprint(
            "honeygain",
            &store.get_all_config().unwrap(),
        )
        .unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO claim_state (slug, auto_enabled, enabled_at, login_fp, next_attempt_at)
                 VALUES ('honeygain', 1, 't1', ?1, 't9')",
                [&fp],
            )
            .unwrap();
            conn.execute(
                "UPDATE config SET value = 'enc:not-a-token' WHERE key = 'honeygain_password'",
                [],
            )
            .unwrap();
        });
        let state = || -> (i64, Option<String>) {
            store.with_connection(|conn| {
                conn.query_row(
                    "SELECT auto_enabled, next_attempt_at FROM claim_state WHERE slug = 'honeygain'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
            })
        };

        recheck_claim_consent(&store);
        assert_eq!(
            state(),
            (1, Some("t9".to_owned())),
            "an unreadable password is not a removed login"
        );

        store.delete_config("honeygain_password").unwrap();
        recheck_claim_consent(&store);
        assert_eq!(state(), (0, None), "a removed password ends consent");
    }
}
