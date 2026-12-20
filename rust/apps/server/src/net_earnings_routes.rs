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
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use cashpilot_earnings::Day;
use cashpilot_income_export::{
    Error as ExportError, Payout as ExportPayout, Provider as ExportProvider, Rates as ExportRates,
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

use crate::live_routes;

/// Maximum length of a single field in `audit_events` (`app/database.py:7446`).
const AUDIT_FIELD_MAX: usize = 300;

/// Supported fiat currencies for ECB daily rates (`app/exchange_rates.py:FRANKFURTER_CURRENCIES`).
const FRANKFURTER_CURRENCIES: &[&str] = &[
    "AUD", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "EUR", "GBP", "HKD", "HUF", "IDR", "ILS",
    "INR", "ISK", "JPY", "KRW", "MXN", "MYR", "NOK", "NZD", "PHP", "PLN", "RON", "SEK", "SGD",
    "THB", "TRY", "USD", "ZAR",
];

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

/// Build a live `cashpilot_net_earnings::Snapshot` from `ServerStore`, `Catalog`, and `LiveRates`
/// for trailing `days` (`app/main.py:12578-12820`).
fn build_net_snapshot(
    store: &ServerStore,
    live_rates: &LiveRates,
    fixed_now: Option<DateTime<Utc>>,
    days: i64,
) -> Option<NetSnapshot> {
    let window_days = days.max(1);
    let through = now_day(fixed_now);
    let since = through - window_days;

    let (config, earned, external_slugs, workers, containers) = store.with_connection(|conn| {
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Deferred)
                .ok()?;
        let ledger = cashpilot_account_history::load(&tx).ok()?;

        let mut config = BTreeMap::new();
        if let Ok(mut stmt) = tx.prepare("SELECT key, value FROM config")
            && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (k, v) in rows.flatten() {
                config.insert(k, v);
            }
        }

        let platforms: BTreeSet<String> = {
            let mut stmt = tx
                .prepare("SELECT DISTINCT platform FROM main.earnings")
                .ok()?;
            stmt.query_map([], |r| r.get::<_, String>(0))
                .ok()?
                .collect::<rusqlite::Result<_>>()
                .ok()?
        };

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

        let mut external_slugs = BTreeSet::new();
        if let Ok(mut stmt) = tx.prepare("SELECT slug FROM deployments WHERE status = 'external'")
            && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
        {
            for slug in rows.flatten() {
                external_slugs.insert(slug);
            }
        }

        let mut workers = Vec::new();
        let mut containers = Vec::new();
        if let Ok(mut stmt) = tx.prepare(
            "SELECT id, client_id, COALESCE(status, 'offline'), COALESCE(containers, '[]'), \
             COALESCE(system_info, '{}') FROM workers",
        ) && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        }) {
            for (id, client_id, status, c_raw, si_raw) in rows.flatten() {
                let si: Value = serde_json::from_str(&si_raw).unwrap_or(json!({}));
                let host_tdp_watts = si.get("host_tdp_watts").and_then(Value::as_f64);
                let metered = si.get("metered").and_then(Value::as_bool).or_else(|| {
                    si.get("hosting_type").and_then(Value::as_str).map(|h| {
                        !matches!(
                            h.to_ascii_lowercase().as_str(),
                            "vps" | "cloud" | "dedicated"
                        )
                    })
                });
                workers.push(NetWorker {
                    id,
                    client_id,
                    metered,
                    host_tdp_watts,
                });
                if status == "online"
                    && let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&c_raw)
                {
                    for item in items {
                        let slug = item
                            .get("slug")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let service = item
                            .get("service")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let c_status = item
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let cpu_percent = item.get("cpu_percent").and_then(Value::as_f64);
                        containers.push(NetContainer {
                            worker_id: Some(id),
                            slug,
                            service,
                            status: c_status,
                            cpu_percent,
                        });
                    }
                }
            }
        }

        tx.commit().ok()?;
        Some((config, earned, external_slugs, workers, containers))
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

    Some(NetSnapshot {
        config,
        rates: live_rates.snapshot(),
        earned,
        services,
        inventory: Some(NetInventory {
            workers,
            containers,
        }),
    })
}

#[derive(Clone)]
struct IncomeState {
    store: Arc<ServerStore>,
    rates: LiveRates,
    fixed_now: Option<DateTime<Utc>>,
}

fn error_json(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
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

fn invalid_date_response(start: &str, end: &str) -> Response {
    for (name, value) in [("start", start), ("end", end)] {
        if value.is_empty() {
            continue;
        }
        if !is_iso_date_shape(value) {
            return error_json(
                StatusCode::BAD_REQUEST,
                &format!("{name} must use YYYY-MM-DD."),
            );
        }
        if value.starts_with("0000-") || parse_day(value).is_err() {
            return error_json(
                StatusCode::BAD_REQUEST,
                &format!("{name} must be a real calendar date."),
            );
        }
    }
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

fn export_error_response(reason: ExportError, start: &str, end: &str, currency: &str) -> Response {
    let detail = match reason {
        ExportError::UnknownFormat => {
            "format must be one of cashpilot, koinly-cash, koinly-accrual."
        }
        ExportError::InvalidDate => return invalid_date_response(start, end),
        ExportError::FutureEnd => "The end date cannot be in the future (UTC).",
        ExportError::ReversedRange
            if currency.len() == 3 && currency.bytes().all(|c| c.is_ascii_uppercase()) =>
        {
            "The start date must be on or before the end date."
        }
        ExportError::InvalidCurrency | ExportError::ReversedRange => {
            "Currency must have three uppercase letters, such as USD."
        }
        ExportError::NoFinishedMonth => concat!(
            "No whole, finished UTC month in this range can go in the file. ",
            "The current month is left out until it ends, and a month is left out ",
            "if the 400-day deletion can remove one of its readings."
        ),
        ExportError::UnknownFiat => {
            return error_json(
                StatusCode::BAD_REQUEST,
                &format!(
                    "No daily ECB rate for {currency} in this date range. Export in USD or choose a supported currency."
                ),
            );
        }
        ExportError::RatesUnavailable => {
            return error_json(
                StatusCode::BAD_GATEWAY,
                "Could not get the daily exchange rates. Try again or export in USD.",
            );
        }
    };
    error_json(StatusCode::BAD_REQUEST, detail)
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
        Err(reason) => return export_error_response(reason, start_raw, end_raw, currency),
    };
    let (win_start, win_end) = req.window();

    let loaded = state.store.with_connection(|conn| {
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Deferred)
                .ok()?;
        let ledger = cashpilot_account_history::load(&tx).ok()?;
        let platforms: BTreeSet<String> = {
            let mut stmt = tx
                .prepare("SELECT DISTINCT platform FROM main.earnings")
                .ok()?;
            stmt.query_map([], |r| r.get::<_, String>(0))
                .ok()?
                .collect::<rusqlite::Result<_>>()
                .ok()?
        };
        let mut reports = Vec::new();
        for platform in platforms {
            let report = ledger.report(&platform, win_end);
            reports.push((platform, report));
        }

        let mut payouts = Vec::new();
        if let Ok(mut stmt) = tx.prepare(
            "SELECT id, platform, amount, currency, fx_rate_usd, COALESCE(confirmed, 0), \
             COALESCE(method, ''), COALESCE(detected_at, '') \
             FROM payouts WHERE confirmed = 1 ORDER BY detected_at, id",
        ) && let Ok(rows) = stmt.query_map([], |r| {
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
        }) {
            payouts.extend(rows.flatten());
        }
        tx.commit().ok()?;
        Some((reports, payouts))
    });

    let Some((reports, payout_rows)) = loaded else {
        return error_json(
            StatusCode::SERVICE_UNAVAILABLE,
            "Earnings history unavailable",
        );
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

    let live_fiat = state.rates.snapshot().fiat;
    let csv = match req.build(&providers, &payouts, |unit, first, _last| {
        if !FRANKFURTER_CURRENCIES.contains(&unit) {
            return Err(ExportError::UnknownFiat);
        }
        let rate = live_fiat
            .get(unit)
            .copied()
            .filter(|r| r.is_finite() && *r > 0.0)
            .ok_or(ExportError::RatesUnavailable)?;
        let mut rates = ExportRates::new();
        rates.insert(first, rate);
        Ok(rates)
    }) {
        Ok(c) => c,
        Err(ExportError::InvalidDate) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
        }
        Err(reason) => return export_error_response(reason, start_raw, end_raw, currency),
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

/// Port of `app/main.py:api_tax_reminder_done` (`POST /api/reminders/tax-export/done`).
async fn post_tax_reminder_done(
    State(state): State<IncomeState>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let today = now_utc(state.fixed_now).format("%Y-%m-%d").to_string();
    if let Err(e) = state.store.set_config(TAX_REMINDER_KEY, &today) {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("failed to save reminder state: {e}"),
        );
    }
    let actor = principal.as_ref().map(|Extension(p)| p);
    if let Err(e) = add_audit_event(
        &state.store,
        "tax_reminder_done",
        TAX_REMINDER_KEY,
        "ok",
        actor,
        None,
        &today,
    ) {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, &e);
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
    let net_router = cashpilot_net_earnings::demo_router(move |days| {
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
