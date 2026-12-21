//! Live `ServerStore`-backed routes for net earnings, income CSV export, and tax-export reminder.
//!
//! - `GET /api/earnings/net` (`app/main.py:12578`)
//! - `GET /api/earnings/income.csv` (`app/main.py:13336`)
//! - `POST /api/reminders/tax-export/done` (`app/main.py:12415`)
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

use axum::{
    Extension, Json, Router,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use cashpilot_account_history::Error as HistoryError;
use cashpilot_earnings::Day;
use cashpilot_income_export::{
    Error as ExportError, Payout as ExportPayout, Provider as ExportProvider,
    Request as ExportRequest, Service as ExportService, TAX_REMINDER_KEY, parse_day,
};
use cashpilot_net_earnings::{
    Container as NetContainer, Earning as NetEarning, Inventory as NetInventory,
    Service as NetService, Snapshot as NetSnapshot, Worker as NetWorker,
};
use cashpilot_server_auth::{AuthMethod, Principal};
use cashpilot_server_jobs::LiveRates;
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::{live_routes, metadata_routes::t_detail};

/// Maximum length of a single field in `audit_events` (`app/database.py:7446`).
const AUDIT_FIELD_MAX: usize = 300;

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Append one row to `audit_events` matching 3.x `app/database.py:add_audit_event`.
pub(crate) fn add_audit_event(
    store: &ServerStore,
    action: &str,
    target: &str,
    outcome: &str,
    actor: Option<&Principal>,
    worker_id: Option<i64>,
    detail: &str,
) -> Result<(), String> {
    let (actor_name, actor_uid) = match actor {
        Some(p) if p.method == AuthMethod::Bearer => (Some("api".to_owned()), Some(0i64)),
        Some(p) => (
            Some(truncate_chars(&p.username, AUDIT_FIELD_MAX)),
            Some(p.uid),
        ),
        None => (None, None),
    };
    let action = truncate_chars(action, AUDIT_FIELD_MAX);
    let target = truncate_chars(target, AUDIT_FIELD_MAX);
    let outcome = truncate_chars(outcome, AUDIT_FIELD_MAX);
    let detail = truncate_chars(detail, AUDIT_FIELD_MAX);
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO audit_events (action, target, outcome, actor, actor_uid, worker_id, detail) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![action, target, outcome, actor_name, actor_uid, worker_id, detail],
        )
        .map(|_| ())
        .map_err(|e| format!("insert audit_events: {e}"))
    })
}

fn now_utc(fixed_now: Option<DateTime<Utc>>) -> DateTime<Utc> {
    fixed_now.unwrap_or_else(Utc::now)
}

fn now_day(fixed_now: Option<DateTime<Utc>>) -> Day {
    now_utc(fixed_now).timestamp().div_euclid(86_400)
}

fn iso_day(day: Day) -> String {
    DateTime::from_timestamp(day * 86_400, 0)
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// A container's CPU reading as 3.x reads it: null is unread; otherwise
/// `float(value or 0.0)`.
fn cpu_reading(v: &Value) -> Result<Option<f64>, HistoryError> {
    let cpu = match v {
        Value::Null => return Ok(None),
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::String(t) if t.is_empty() => Some(0.0),
        Value::String(t) => Some(
            t.trim()
                .parse::<f64>()
                .map_err(|_| HistoryError::InvalidHistory)?,
        ),
        _ => None,
    };
    cpu.filter(|n| n.is_finite())
        .map(Some)
        .ok_or(HistoryError::InvalidHistory)
}

fn earning_platforms(tx: &rusqlite::Connection) -> rusqlite::Result<BTreeSet<String>> {
    let mut stmt = tx.prepare("SELECT DISTINCT platform FROM main.earnings")?;
    stmt.query_map([], |r| r.get(0))?.collect()
}

/// Build a live `cashpilot_net_earnings::Snapshot` from `ServerStore`, `Catalog`, and `LiveRates`
/// for trailing `days` (`app/main.py:12578-12820`).
fn build_net_snapshot(
    store: &ServerStore,
    live_rates: &LiveRates,
    fixed_now: Option<DateTime<Utc>>,
    days: i64,
) -> Result<NetSnapshot, HistoryError> {
    let window_days = days.max(1);
    let through = now_day(fixed_now);
    let since = through - window_days;

    let (config, earned, external_slugs, workers, readings) =
        store.with_connection(|conn| -> Result<_, HistoryError> {
            let tx = rusqlite::Transaction::new_unchecked(
                conn,
                rusqlite::TransactionBehavior::Deferred,
            )?;
            let ledger = cashpilot_account_history::load(&tx)?;
            let config = {
                let mut stmt = tx.prepare("SELECT key, value FROM config")?;
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<BTreeMap<String, String>>>()?
            };
            let platforms = earning_platforms(&tx)?;

            let mut earned = BTreeMap::new();
            for platform in platforms {
                let report = ledger.report(&platform, through);
                if report.days.range(since..=through).next().is_none() {
                    continue;
                }
                let mut sum = 0.0;
                let mut measured = false;
                for &(open_day, close_day, usd) in &report.priced_spans {
                    if open_day >= since && close_day <= through {
                        sum += usd;
                        measured = true;
                    }
                }
                earned.insert(
                    platform,
                    NetEarning {
                        usd: Some(sum),
                        measured,
                    },
                );
            }

            let external_slugs = {
                let mut stmt =
                    tx.prepare("SELECT slug FROM deployments WHERE status = 'external'")?;
                stmt.query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<BTreeSet<String>>>()?
            };

            // 3.x `api_earnings_net`: `_get_all_worker_containers()` (online workers'
            // containers, routed copies and Android apps) and every worker's row
            // for its metering and draw (app/main.py:317-484,12605-12702).
            let rows = crate::placement::list_workers_read(&tx)?;
            let readings = crate::placement::worker_containers(&rows);
            let workers: Vec<NetWorker> = rows
                .iter()
                .map(|w| {
                    let info = &w.info;
                    NetWorker {
                        id: w.id,
                        client_id: w.client_id.clone().unwrap_or_default(),
                        // power.is_metered: `bool(info["metered"])` when present, else metered.
                        metered: info
                            .get("metered")
                            .filter(|v| !v.is_null())
                            .map(|v| crate::placement::truthy(Some(v))),
                        // `float(info.get("host_tdp_watts") or host_tdp)`.
                        host_tdp_watts: info
                            .get("host_tdp_watts")
                            .filter(|v| crate::placement::truthy(Some(v)))
                            .and_then(|v| match v {
                                Value::Number(n) => n.as_f64(),
                                Value::Bool(b) => Some(f64::from(u8::from(*b))),
                                Value::String(t) => t.trim().parse::<f64>().ok(),
                                _ => None,
                            }),
                    }
                })
                .collect();

            tx.commit()?;
            Ok((config, earned, external_slugs, workers, readings))
        })?;

    let cat = live_routes::load_catalog();
    let mut services = BTreeMap::new();
    for svc in cat.services() {
        let data = svc.data();
        let slug = svc.slug();
        let miner = data
            .get("mining")
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty());
        let mining_category = data.get("category").and_then(Value::as_str) == Some("mining");
        let gpu = data
            .get("requirements")
            .and_then(|r| r.get("gpu"))
            .and_then(Value::as_bool)
            == Some(true);
        let accrued = data
            .get("collector")
            .and_then(|c| c.get("accrual"))
            .and_then(Value::as_str)
            == Some("pool");
        let external = external_slugs.contains(slug);
        services.insert(
            slug.to_owned(),
            NetService {
                miner,
                mining_category,
                gpu,
                accrued,
                external,
            },
        );
    }
    for slug in &external_slugs {
        services.entry(slug.clone()).or_insert(NetService {
            external: true,
            ..Default::default()
        });
    }

    let mut snapshot = NetSnapshot {
        config,
        rates: live_rates.snapshot(),
        earned,
        services,
        inventory: None,
    };
    let metered: BTreeSet<_> = workers
        .iter()
        .filter(|w| snapshot.is_metered(w))
        .map(|w| w.id)
        .collect();
    let mut containers = Vec::with_capacity(readings.len());
    for c in readings {
        let status = crate::placement::py_str(&c.status);
        // 3.x converts CPU only for running containers on metered hosts.
        let cpu_percent =
            if status.eq_ignore_ascii_case("running") && metered.contains(&c.worker_id) {
                cpu_reading(&c.cpu_percent)?
            } else {
                None
            };
        containers.push(NetContainer {
            worker_id: Some(c.worker_id),
            slug: c.slug,
            service: String::new(),
            status,
            cpu_percent,
        });
    }
    snapshot.inventory = Some(NetInventory {
        workers,
        containers,
    });
    Ok(snapshot)
}

#[derive(Clone)]
struct IncomeState {
    store: Arc<ServerStore>,
    rates: LiveRates,
    fixed_now: Option<DateTime<Utc>>,
}

/// Frankfurter's supported fiat universe. Unknown three-letter codes are a 400,
/// while a known series that could not be fetched is a 502.
fn supported_daily_fiat(currency: &str) -> bool {
    matches!(
        currency,
        "AUD"
            | "BGN"
            | "BRL"
            | "CAD"
            | "CHF"
            | "CNY"
            | "CZK"
            | "DKK"
            | "EUR"
            | "GBP"
            | "HKD"
            | "HUF"
            | "IDR"
            | "ILS"
            | "INR"
            | "ISK"
            | "JPY"
            | "KRW"
            | "MXN"
            | "MYR"
            | "NOK"
            | "NZD"
            | "PHP"
            | "PLN"
            | "RON"
            | "SEK"
            | "SGD"
            | "THB"
            | "TRY"
            | "USD"
            | "ZAR"
    )
}

fn is_iso_date_shape(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn invalid_date_response(headers: &HeaderMap, start: &str, end: &str) -> Response {
    for (name, value) in [("start", start), ("end", end)] {
        if value.is_empty() {
            continue;
        }
        let key = if !is_iso_date_shape(value) {
            "api.must_use_yyyy_mm_dd"
        } else if value.starts_with("0000-") || parse_day(value).is_err() {
            "api.must_real_calendar_date"
        } else {
            continue;
        };
        return t_detail(headers, StatusCode::BAD_REQUEST, key, &json!({"name":name}));
    }
    crate::pycompat::internal_server_error()
}

fn export_error_response(
    headers: &HeaderMap,
    reason: ExportError,
    start: &str,
    end: &str,
    currency: &str,
) -> Response {
    let (key, params) = match reason {
        ExportError::UnknownFormat => (
            "api.income_format_unknown",
            json!({"formats":"cashpilot, koinly-cash, koinly-accrual"}),
        ),
        ExportError::InvalidDate => return invalid_date_response(headers, start, end),
        ExportError::FutureEnd => ("api.end_date_cannot_future_utc", json!({})),
        ExportError::ReversedRange
            if currency.len() == 3 && currency.bytes().all(|c| c.is_ascii_uppercase()) =>
        {
            ("api.start_date_must_before_end", json!({}))
        }
        ExportError::InvalidCurrency | ExportError::ReversedRange => {
            ("api.currency_must_have_three_uppercase", json!({}))
        }
        ExportError::NoFinishedMonth => ("api.koinly_no_finished_month", json!({"days":400})),
        ExportError::UnknownFiat => ("api.no_daily_ecb_rate_date", json!({"currency":currency})),
        ExportError::RatesUnavailable => {
            return t_detail(
                headers,
                StatusCode::BAD_GATEWAY,
                "api.could_not_get_daily_exchange",
                &json!({}),
            );
        }
    };
    t_detail(headers, StatusCode::BAD_REQUEST, key, &params)
}

struct OwnedPayoutRow {
    id: i64,
    platform: String,
    amount: f64,
    currency: String,
    fx_rate_usd: Option<f64>,
    confirmed: bool,
    method: String,
    detected_at: String,
}

/// Port of `app/main.py:api_income_csv` (`GET /api/earnings/income.csv`).
async fn get_income_csv(
    State(state): State<IncomeState>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    principal: Option<Extension<Principal>>,
) -> Response {
    if method != Method::GET {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET")],
            Json(json!({ "detail": "Method Not Allowed" })),
        )
            .into_response();
    }

    let query: HashMap<String, String> =
        url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
    let start_raw = query.get("start").map(String::as_str).unwrap_or("");
    let end_raw = query.get("end").map(String::as_str).unwrap_or("");
    let currency = query.get("currency").map(String::as_str).unwrap_or("USD");
    let format = query
        .get("format")
        .map(String::as_str)
        .unwrap_or("cashpilot");

    let today = now_day(state.fixed_now);
    let req = match ExportRequest::server(start_raw, end_raw, currency, format, today) {
        Ok(r) => r,
        Err(reason) => {
            return export_error_response(&headers, reason, start_raw, end_raw, currency);
        }
    };
    let (win_start, win_end) = req.window();

    let loaded = state
        .store
        .with_connection(|conn| -> Result<_, HistoryError> {
            let tx = rusqlite::Transaction::new_unchecked(
                conn,
                rusqlite::TransactionBehavior::Deferred,
            )?;
            let ledger = cashpilot_account_history::load(&tx)?;
            let platforms = earning_platforms(&tx)?;
            let mut reports = Vec::new();
            for platform in platforms {
                let report = ledger.report(&platform, win_end);
                reports.push((platform, report));
            }

            let payouts = {
                let mut stmt = tx.prepare(
                    "SELECT id, platform, amount, currency, fx_rate_usd, COALESCE(confirmed, 0), \
             COALESCE(method, ''), COALESCE(detected_at, '') \
             FROM payouts WHERE confirmed = 1 ORDER BY detected_at, id",
                )?;
                stmt.query_map([], |r| {
                    Ok(OwnedPayoutRow {
                        id: r.get(0)?,
                        platform: r.get(1)?,
                        amount: r.get(2)?,
                        currency: r.get(3)?,
                        fx_rate_usd: r.get(4)?,
                        confirmed: r.get::<_, i64>(5)? != 0,
                        method: r.get(6)?,
                        detected_at: r.get(7)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
            };
            tx.commit()?;
            Ok((reports, payouts))
        });

    let Ok((reports, payout_rows)) = loaded else {
        return crate::pycompat::internal_server_error();
    };

    let cat = live_routes::load_catalog();
    let meta_for = |slug: &str| -> (&'static str, bool) {
        match cat.get(slug) {
            Some(svc) => {
                let category = match svc.data().get("category").and_then(Value::as_str) {
                    Some("mining") => "mining",
                    Some("depin") => "depin",
                    Some("bandwidth") => "bandwidth",
                    Some("storage") => "storage",
                    Some("compute") => "compute",
                    _ => "",
                };
                let pool = svc
                    .data()
                    .get("collector")
                    .and_then(|c| c.get("accrual"))
                    .and_then(Value::as_str)
                    == Some("pool");
                (category, pool)
            }
            None => ("", false),
        }
    };

    let providers: Vec<ExportProvider<'_>> = reports
        .iter()
        .map(|(slug, report)| {
            let (category, pool) = meta_for(slug);
            ExportProvider {
                service: ExportService {
                    slug: slug.as_str(),
                    category,
                    pool,
                },
                report,
            }
        })
        .collect();

    let payouts: Vec<ExportPayout<'_>> = payout_rows
        .iter()
        .map(|p| {
            let (category, pool) = meta_for(&p.platform);
            ExportPayout {
                service: ExportService {
                    slug: p.platform.as_str(),
                    category,
                    pool,
                },
                id: p.id,
                confirmed: p.confirmed,
                at: p.detected_at.as_str(),
                currency: p.currency.as_str(),
                amount: p.amount,
                fx_rate_usd: p.fx_rate_usd,
                method: p.method.as_str(),
            }
        })
        .collect();

    // 3.x prices every row at its own day's ECB rate, supplied by the daily
    // series cache. Unknown fiats are rejected as 400 and unavailable series as
    // 502 before the audit is written. One live quote is never a daily rate.
    let daily_rates = state.rates.clone();
    let csv = match req.build(&providers, &payouts, |unit, first, last| {
        if !supported_daily_fiat(unit) {
            return Err(ExportError::UnknownFiat);
        }
        daily_rates
            .daily_fiat_rates(unit, first, last)
            .ok_or(ExportError::RatesUnavailable)
    }) {
        Ok(c) => c,
        Err(ExportError::InvalidDate) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
        }
        Err(reason) => {
            return export_error_response(&headers, reason, start_raw, end_raw, currency);
        }
    };

    let first_str = iso_day(win_start.or(csv.first_day).unwrap_or(win_end));
    let end_str = iso_day(win_end);
    let detail = if format == "cashpilot" {
        currency.to_owned()
    } else {
        format!("{currency} {format}")
    };
    let actor = principal.as_ref().map(|Extension(p)| p);
    if add_audit_event(
        &state.store,
        "income_export",
        &format!("{first_str}..{end_str}"),
        "exported",
        actor,
        None,
        &detail,
    )
    .is_err()
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
    }

    let name = if format == "cashpilot" {
        "income"
    } else {
        format
    };
    let disposition = format!(
        "attachment; filename=\"{name}-{first_str}_{end_str}-{currency}-cashpilotclub.csv\""
    );
    let body = csv.chunks.concat();
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        body,
    )
        .into_response()
}

/// 3.x `_obligation_zone`: an IANA zone, or none when unset, UTC or unknown.
/// Python's ZoneInfo keys are case-sensitive, so the name must match exactly.
pub(crate) fn obligation_zone(name: Option<&str>) -> Option<jiff::tz::TimeZone> {
    let name = name.filter(|n| !n.is_empty())?;
    let stripped = name.trim_matches(crate::pycompat::py_space);
    if stripped.to_uppercase() == "UTC" {
        return None;
    }
    let tz = jiff::tz::db().get(stripped).ok()?;
    (tz.iana_name() == Some(stripped)).then_some(tz)
}

/// 3.x `_obligations_now().date()`: today in the first owner's timezone, then
/// the container's `TZ`, then UTC (app/main.py:11732-11743).
fn obligations_today(store: &ServerStore, now: DateTime<Utc>) -> String {
    let owner: Option<String> = store.with_connection(|conn| {
        conn.query_row(
            "SELECT p.timezone FROM users u JOIN user_preferences p ON p.user_id = u.id \
             WHERE u.role = 'owner' ORDER BY u.id LIMIT 1",
            [],
            |r| r.get::<_, Option<rusqlite::types::Value>>(0),
        )
        .ok()
        .flatten()
        .and_then(|v| match v {
            rusqlite::types::Value::Text(t) if !t.is_empty() => Some(t),
            rusqlite::types::Value::Integer(i) if i != 0 => Some(i.to_string()),
            _ => None,
        })
    });
    let env_tz = std::env::var("TZ").ok();
    let zone = obligation_zone(owner.as_deref()).or_else(|| obligation_zone(env_tz.as_deref()));
    match (zone, jiff::Timestamp::from_second(now.timestamp())) {
        (Some(tz), Ok(ts)) => ts.to_zoned_datetime(tz).date().to_string(),
        _ => now.format("%Y-%m-%d").to_string(),
    }
}

/// Port of `app/main.py:api_tax_reminder_done` (`POST /api/reminders/tax-export/done`).
async fn post_tax_reminder_done(
    State(state): State<IncomeState>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let today = obligations_today(&state.store, now_utc(state.fixed_now));
    if state.store.set_config(TAX_REMINDER_KEY, &today).is_err() {
        return crate::pycompat::internal_server_error();
    }
    let actor = principal.as_ref().map(|Extension(p)| p);
    if add_audit_event(
        &state.store,
        "tax_reminder_done",
        TAX_REMINDER_KEY,
        "ok",
        actor,
        None,
        &today,
    )
    .is_err()
    {
        return crate::pycompat::internal_server_error();
    }
    (StatusCode::OK, Json(json!({ "done_on": today }))).into_response()
}

pub(crate) fn routes(
    store: Arc<ServerStore>,
    rates: LiveRates,
    fixed_now: Option<DateTime<Utc>>,
) -> Router {
    let net_store = store.clone();
    let net_rates = rates.clone();
    let net_router = cashpilot_net_earnings::live_router(move |days| {
        build_net_snapshot(&net_store, &net_rates, fixed_now, days)
    });

    let income_state = IncomeState {
        store,
        rates,
        fixed_now,
    };

    Router::new()
        .route("/api/earnings/income.csv", any(get_income_csv))
        .route(
            "/api/reminders/tax-export/done",
            post(post_tax_reminder_done),
        )
        .with_state(income_state)
        .merge(net_router)
}

#[test]
fn review_only_empty_cpu_is_zero() {
    assert_eq!(cpu_reading(&json!("")).unwrap(), Some(0.0));
    assert!(cpu_reading(&json!("  ")).is_err());
}
