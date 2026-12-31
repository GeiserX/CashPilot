//! Live `ServerStore` + `Catalog`-backed fleet insight & env-info routes:
//!
//! - `GET /api/credentials/health` (`app/main.py:12425`, `app/credential_expiry.py`)
//! - `GET /api/services/{slug}/preflight` (`app/main.py:12438`, `app/preflight.py`)
//! - `GET /api/fleet/economics` (`app/main.py:13535`, `app/machine_economics.py`)
//! - `GET /api/usage` (`app/main.py:13811`)
//! - `GET /api/fleet/isolation-guide` (`app/main.py:13930`, `app/lan_isolation.py`)
//! - `GET /api/env-info` (`app/main.py:14991`)
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::Engine;
use cashpilot_earnings::{Day, Ledger, Reading, Stream};
use cashpilot_fleet_summary_api::Snapshot;
use cashpilot_server_auth::GuardDeferred;
use cashpilot_server_jobs::LiveRates;
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, Utc};
use rusqlite::params;
use serde_json::{Map, Value, json};

use crate::{fleet_bridge::is_phone_system_info, live_routes};

/// `app/collectors/__init__.py:_COLLECTOR_ARGS`, in its insertion order (the
/// credential report walks it in this order).
const COLLECTOR_ARGS: &[(&str, &[&str])] = &[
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

const RFC1918_AND_LINK_LOCAL: &[&str] = &[
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
];
const DEFAULT_NETWORK_NAME: &str = "cashpilot-isolated";
const BRIDGE_INTERFACE: &str = "cp-isolated";

#[derive(Clone)]
struct InsightsState {
    store: Arc<ServerStore>,
    rates: LiveRates,
    /// Wired for the carried `GET /api/fleet/economics` earnings-attribution port.
    #[allow(dead_code)]
    network_stats: Option<cashpilot_server_jobs::NetworkStatsState>,
    fixed_now: Option<DateTime<Utc>>,
}

fn error_json(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

fn now_utc(fixed_now: Option<DateTime<Utc>>) -> DateTime<Utc> {
    fixed_now.unwrap_or_else(Utc::now)
}

/// `datetime.fromisoformat(stamp).replace(tzinfo=UTC)`: an offset in the
/// stamp is dropped, not applied, exactly as 3.x does.
fn parse_stamp(raw: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.naive_local().and_utc());
    }
    [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M",
    ]
    .iter()
    .find_map(|f| NaiveDateTime::parse_from_str(raw, f).ok())
    .or_else(|| {
        chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.and_hms_opt(0, 0, 0))
    })
    .map(|ndt| ndt.and_utc())
}

/// `datetime.isoformat()` of an aware UTC stamp.
fn py_isoformat(dt: DateTime<Utc>) -> String {
    if dt.timestamp_subsec_micros() == 0 {
        dt.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
    } else {
        dt.format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string()
    }
}

fn hours_between(later: DateTime<Utc>, earlier: DateTime<Utc>) -> f64 {
    (later - earlier).num_microseconds().map_or_else(
        || (later - earlier).num_seconds() as f64,
        |us| us as f64 / 1e6,
    ) / 3600.0
}

pub(crate) fn jwt_times(value: &str) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
    let parts: Vec<&str> = value.trim().split('.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty()) {
        return (None, None);
    }
    let Ok(raw) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(parts[1]) else {
        return (None, None);
    };
    let Ok(Value::Object(claims)) = serde_json::from_slice::<Value>(&raw) else {
        return (None, None);
    };
    let stamp = |k: &str| -> Option<DateTime<Utc>> {
        let secs = claims.get(k)?.as_f64()?;
        if !secs.is_finite() {
            return None;
        }
        let whole = secs.floor();
        let micros = ((secs - whole) * 1e6).round() as u32;
        DateTime::from_timestamp(whole as i64, micros.min(999_999) * 1000)
    };
    let exp = stamp("exp");
    if exp.is_none() {
        return (None, None);
    }
    (stamp("iat"), exp)
}

/// Port of `app/main.py:api_credential_health` (`GET /api/credentials/health`),
/// which is `_credential_report` over `app/credential_expiry.py:report`.
///
/// 3.x's `rejected` set comes from `_collector_alerts`, an in-memory list the
/// Rust server does not keep yet (see `deployed.rs`), so it is empty here.
async fn get_credentials_health(State(state): State<InsightsState>) -> Response {
    let now = now_utc(state.fixed_now);
    let updated: rusqlite::Result<BTreeMap<String, String>> = state.store.with_connection(|conn| {
        let mut stmt =
            conn.prepare("SELECT key, updated_at FROM config WHERE updated_at IS NOT NULL")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, crate::s6a_support::sql_value(r, 1)?))
        })?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (k, v) = row?;
            let v = match v {
                Value::String(s) => s,
                other => crate::s6a_support::py_str(Some(&other)),
            };
            out.insert(k, v);
        }
        Ok(out)
    });
    let Ok(updated) = updated else {
        return crate::s6a_support::internal_error();
    };
    // 3.x: "a value-less report is still a report".
    let values = state.store.get_all_config().unwrap_or_default();
    let Ok(waiting) = state.store.import_waiting_slugs() else {
        return crate::s6a_support::internal_error();
    };
    let rejected = crate::deployed::rejected_credentials(&state.store, now);
    let cat = crate::live_routes::load_catalog();

    let mut rows = Vec::new();
    for &(slug, args) in COLLECTOR_ARGS {
        if cat.is_discontinued(slug) {
            continue;
        }
        let durable = cashpilot_collectors_live::durable_alternative(slug);
        let missing_durable: Vec<&str> = durable
            .iter()
            .copied()
            .filter(|f| !updated.contains_key(&format!("{slug}_{f}")))
            .collect();
        for &arg in args {
            let field = arg.trim_start_matches('?');
            let key = format!("{slug}_{field}");
            let Some(stamp) = updated.get(&key).filter(|s| !s.is_empty()) else {
                continue;
            };
            let meta = cashpilot_collectors_live::credential_lifetime(slug, field);
            let mut hours_total: Option<i64> = meta.and_then(|m| m.hours).map(i64::from);
            let Some(dt) = parse_stamp(stamp) else {
                continue;
            };
            let age_hours = hours_between(now, dt);
            let mut status = match hours_total {
                None => "no_known_expiry",
                Some(t) if age_hours >= t as f64 => "likely_expired",
                Some(t) if age_hours >= t as f64 * 0.75 => "expiring_soon",
                Some(_) => "fresh",
            };

            let val = values.get(&key).map(String::as_str).unwrap_or("");
            let (iat, exp) = jwt_times(val);
            if let Some(exp_dt) = exp {
                let rem_hours = hours_between(exp_dt, now);
                let span_hours = iat
                    .filter(|i| exp_dt > *i)
                    .map(|i| hours_between(exp_dt, i))
                    .filter(|s| *s != 0.0);
                let warn_hours = span_hours.map_or(48.0, |s| (s * 0.25).max(48.0));
                status = if rem_hours <= 0.0 {
                    "likely_expired"
                } else if rem_hours <= warn_hours {
                    "expiring_soon"
                } else {
                    "fresh"
                };
                if let Some(s) = span_hours {
                    hours_total = Some(s.round_ties_even() as i64);
                }
            }

            let mut why: Option<String> = meta.map(|m| m.why.to_owned()).filter(|w| !w.is_empty());
            let covered = !durable.is_empty()
                && missing_durable.is_empty()
                && !meta.is_some_and(|m| m.durable);
            if covered && exp.is_none() {
                status = "no_known_expiry";
                hours_total = None;
                why = Some(format!(
                    "Short-lived on its own, but re-created on every run from the saved {}, so its age does not matter.",
                    durable.join(" and ")
                ));
            }
            if rejected.contains(slug) {
                status = "likely_expired";
                why = Some(
                    "The provider rejected the saved credentials on the last run, so they need replacing whatever their age."
                        .to_owned(),
                );
            }

            let mut entry = serde_json::Map::new();
            entry.insert("service".into(), json!(slug));
            entry.insert("field".into(), json!(field));
            entry.insert("age_hours".into(), json!(py_round1(age_hours)));
            entry.insert("expected_lifetime_hours".into(), json!(hours_total));
            entry.insert("status".into(), json!(status));
            if let Some(exp_dt) = exp {
                entry.insert("expires_at".into(), json!(py_isoformat(exp_dt)));
            }
            if let Some(w) = why {
                entry.insert("why".into(), json!(w));
            }
            if !missing_durable.is_empty()
                && hours_total.is_some()
                && !meta.is_some_and(|m| m.durable)
            {
                entry.insert("durable_alternative_missing".into(), json!(missing_durable));
            }
            if !waiting.contains(slug) {
                rows.push(Value::Object(entry));
            }
        }
    }
    (StatusCode::OK, Json(Value::Array(rows))).into_response()
}

/// Python's `round(x, 1)` (round half to even on the decimal repr).
fn py_round1(x: f64) -> f64 {
    format!("{x:.1}").parse().unwrap_or(x)
}

/// A worker row decoded the way 3.x's `_decoded_worker` decodes it, plus the
/// Android `apps` column.
fn decoded_worker(w: &cashpilot_store_server::WorkerRow, apps: Option<&String>) -> Value {
    use crate::s6a_support::{parse_json_list, system_info};
    json!({
        "id": w.id,
        "client_id": w.client_id,
        "name": w.name,
        "status": w.status,
        "containers": parse_json_list(&w.containers_json),
        "system_info": system_info(w),
        "apps": apps.map(|a| parse_json_list(a)).unwrap_or_default(),
    })
}

/// `egress.egress_of`: the worker's public egress IP, or None when unknown.
fn egress_of(w: &Value) -> Option<String> {
    w["system_info"]["egress_ip"]
        .as_str()
        .and_then(cashpilot_store_server::public_ip)
}

/// Port of `app/main.py:api_service_preflight` (`GET /api/services/{slug}/preflight`)
/// over `app/preflight.py:assess`, shared with the deployment crate.
async fn get_service_preflight(
    State(state): State<InsightsState>,
    tr: crate::s6a_support::Tr,
    deferred: Option<Extension<GuardDeferred>>,
    Path(slug): Path<String>,
    uri: axum::http::Uri,
) -> Response {
    use crate::s6a_support::{internal_error, issue, parse_query_int, query_last, validation};
    let query = uri.query();
    let mut errors = Vec::new();
    let mut int_param = |name: &str| -> Option<i64> {
        let raw = query_last(query, name)?;
        let parsed = parse_query_int(&raw);
        if parsed.is_none() {
            errors.push(issue(
                json!(["query", name]),
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
                None,
            ));
        }
        parsed
    };
    let worker_id = int_param("worker_id");
    let instances = int_param("instances");
    if !errors.is_empty() {
        return validation(errors);
    }
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let planned = query_last(query, "planned").unwrap_or_default();

    let cat = live_routes::load_catalog();
    let Some(svc) = cat.get(&slug) else {
        return error_json(
            StatusCode::NOT_FOUND,
            &tr.t("api.unknown_service", json!({ "slug": slug })),
        );
    };
    let service = svc.data();

    let fleet = match worker_id {
        None => {
            let Ok(deployed) = state.store.list_deployments() else {
                return internal_error();
            };
            json!({
                "deployments": deployed.iter().map(|d| json!({ "slug": d.slug })).collect::<Vec<_>>(),
            })
        }
        Some(_) => {
            let (Ok(workers), Ok(apps)) = (
                crate::s6a_support::list_workers(&state.store),
                crate::s6a_support::worker_apps(&state.store),
            ) else {
                return internal_error();
            };
            json!({
                "workers": workers.iter().map(|w| decoded_worker(w, apps.get(&w.id))).collect::<Vec<_>>(),
            })
        }
    };

    let mut resolved = instances;
    if let Some(wid) = worker_id {
        let Some(worker) = fleet["workers"]
            .as_array()
            .and_then(|ws| ws.iter().find(|w| w["id"] == wid))
        else {
            return error_json(
                StatusCode::NOT_FOUND,
                &tr.t("api.unknown_worker", json!({ "worker_id": wid })),
            );
        };
        let running_here = worker["containers"].as_array().map_or(0, |cs| {
            cs.iter()
                .filter(|c| {
                    c.is_object()
                        && crate::s6a_support::container_slug(c) == slug
                        && crate::s6a_support::py_str(c.get("status")).to_lowercase() == "running"
                })
                .count()
        });
        if instances.is_none() && running_here > 0 {
            let Ok(recorded) = state.store.get_deployment_spec(&slug, wid) else {
                return internal_error();
            };
            let raw = recorded
                .as_ref()
                .and_then(|r| r.get("instances"))
                .filter(|v| crate::s6a_support::truthy(Some(v)))
                .cloned()
                .unwrap_or(json!(1));
            resolved = Some(crate::s6a_support::py_int(&raw).unwrap_or(1));
        }
    }

    let body = cashpilot_deployment_api::assess_with(
        service,
        cat,
        &tr.messages(),
        &fleet,
        worker_id,
        &planned,
        resolved,
        &egress_of,
    );
    (StatusCode::OK, Json(body)).into_response()
}

fn parse_earnings_day(date: &str) -> Option<Day> {
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    Some(
        day.and_hms_opt(0, 0, 0)?
            .and_utc()
            .timestamp()
            .div_euclid(86_400),
    )
}

fn earnings_stream(platform: &str, source: &str, account_id: &str) -> Option<Stream> {
    if account_id.is_empty() {
        return Stream::new(platform, source, None).ok();
    }
    if let Ok(stream) = Stream::new(platform, source, Some(account_id)) {
        return Some(stream);
    }
    let digest = ring::digest::digest(&ring::digest::SHA256, account_id.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest.as_ref()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let synthetic = format!(
        "{}-{}-{}-{}-{}",
        hex::encode(&bytes[0..4]),
        hex::encode(&bytes[4..6]),
        hex::encode(&bytes[6..8]),
        hex::encode(&bytes[8..10]),
        hex::encode(&bytes[10..16]),
    );
    Stream::new(platform, source, Some(&synthetic)).ok()
}

fn days_in_spans(mut spans: Vec<(Day, Day)>) -> i64 {
    spans.sort_unstable();
    let mut days = 0i64;
    let mut end: Option<Day> = None;
    for (mut first, last) in spans {
        if let Some(prev_end) = end
            && first < prev_end
        {
            first = prev_end;
        }
        if last > first {
            days += last - first;
            end = Some(last);
        }
    }
    days
}

struct LiveEarningsWindow {
    earned: Map<String, Value>,
    measured: Vec<Value>,
    covered_days: Map<String, Value>,
}

fn live_earnings_window(
    store: &ServerStore,
    today: Day,
    days: Day,
) -> Result<LiveEarningsWindow, rusqlite::Error> {
    store.with_connection(|conn| {
        let cutoff = today - days.max(1);
        let cutoff_str = NaiveDate::from_num_days_from_ce_opt((cutoff + 719_163) as i32)
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_default();
        let mut ledger = Ledger::account_mapping();
        let mut platforms: BTreeSet<String> = BTreeSet::new();
        let mut loaded: BTreeSet<Stream> = BTreeSet::new();
        let mut max_day = today;
        let mut stmt = conn.prepare(
            "SELECT platform, date, balance, currency, fx_rate_usd, earned, \
                    COALESCE(source, 'server'), COALESCE(account_id, '') \
             FROM earnings \
             WHERE date >= ?1 \
             ORDER BY date, id",
        )?;
        let rows = stmt.query_map(params![cutoff_str], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<f64>>(4)?,
                r.get::<_, Option<f64>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;
        for row in rows {
            let (platform, date, balance, currency, fx_rate_usd, earned, source, account_id) = row?;
            if let Some(day) = parse_earnings_day(&date)
                && let Some(stream) = earnings_stream(&platform, &source, &account_id)
                && ledger
                    .upsert(
                        &stream,
                        Reading {
                            day,
                            balance,
                            currency,
                            earned,
                            fx_rate_usd,
                        },
                    )
                    .is_ok()
            {
                max_day = max_day.max(day);
                platforms.insert(platform);
                loaded.insert(stream);
            }
        }

        let mut rules: Vec<(Stream, Day, String)> = Vec::new();
        let mut rstmt = conn.prepare(
            "SELECT a.platform, a.source, a.account_id, r.effective, r.canonical \
             FROM account_rules r \
             JOIN source_accounts a ON a.id = r.stream \
             ORDER BY a.platform, r.effective, r.stream",
        )?;
        let rrows = rstmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        for row in rrows {
            let (platform, source, account_id, effective, canonical) = row?;
            if let Some(day) = parse_earnings_day(&effective)
                && let Some(stream) = earnings_stream(&platform, &source, &account_id)
                && loaded.contains(&stream)
                && !canonical.trim().is_empty()
            {
                rules.push((stream, day, canonical));
            }
        }
        let _ = ledger.restore_rules(rules);

        let mut ret_stmt = conn.prepare(
            "SELECT platform, source, account_id FROM source_accounts WHERE retired != 0",
        )?;
        let ret_rows = ret_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in ret_rows {
            let (platform, source, account_id) = row?;
            if let Some(stream) = earnings_stream(&platform, &source, &account_id)
                && loaded.contains(&stream)
            {
                let _ = ledger.retire(&stream);
            }
        }

        let has_payouts: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'payouts')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if has_payouts {
            let mut pstmt = conn.prepare(
                "SELECT platform, amount, COALESCE(currency, 'USD'), COALESCE(detected_at, '') \
                 FROM payouts WHERE COALESCE(confirmed, 0) != 0 ORDER BY detected_at, id",
            )?;
            let prows = pstmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for row in prows {
                let (platform, amount, raw_currency, detected_at) = row?;
                if let Some(day) = cashpilot_earnings::parse_utc_day(&detected_at) {
                    let currency = if raw_currency.trim().is_empty() {
                        "USD".to_owned()
                    } else {
                        raw_currency
                    };
                    let _ = ledger.add_payout(
                        &platform,
                        cashpilot_earnings::Payout {
                            day,
                            amount,
                            currency,
                        },
                    );
                }
            }
        }

        let mut earned = Map::new();
        let mut measured = Vec::new();
        let mut covered_days = Map::new();
        for slug in platforms {
            let report = ledger.report(&slug, max_day);
            let mut spans = Vec::new();
            for &(since, day, _) in &report.priced_spans {
                if since >= cutoff && day >= cutoff {
                    spans.push((since, day));
                }
            }
            let is_measured = !spans.is_empty();
            let mut usd = 0.0;
            for &(since, day, amount) in &report.priced_spans {
                if day >= cutoff && since < cutoff {
                    usd -= amount;
                }
            }
            for figures in report.days.range(cutoff..).map(|(_, figures)| figures) {
                if let Some(amount) = figures.accrued_usd {
                    usd += amount;
                }
            }
            earned.insert(slug.clone(), json!(usd.max(0.0)));
            if is_measured {
                measured.push(json!(slug));
                covered_days.insert(slug, json!(days_in_spans(spans)));
            }
        }
        Ok(LiveEarningsWindow {
            earned,
            measured,
            covered_days,
        })
    })
}

/// Port of `app/main.py:api_fleet_economics` (`GET /api/fleet/economics`).
async fn get_fleet_economics(State(state): State<InsightsState>, headers: HeaderMap) -> Response {
    let Ok(config) = state.store.get_all_config() else {
        return crate::s6a_support::internal_error();
    };
    let workers_res: Result<Vec<Value>, rusqlite::Error> = state.store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, client_id, name, status, COALESCE(containers, '[]'), \
                    COALESCE(apps, '[]'), COALESCE(system_info, '{}'), \
                    COALESCE(key_confirmed, 1), key_issued_at \
             FROM workers ORDER BY name",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "client_id": row.get::<_, String>(1)?,
                "name": row.get::<_, String>(2)?,
                "status": row.get::<_, String>(3)?,
                "containers": row.get::<_, String>(4)?,
                "apps": row.get::<_, String>(5)?,
                "system_info": row.get::<_, String>(6)?,
                "key_confirmed": row.get::<_, i64>(7)? != 0,
                "key_issued_at": row.get::<_, Option<String>>(8)?,
            }))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    });
    let Ok(workers) = workers_res else {
        return crate::s6a_support::internal_error();
    };
    let Ok(deployments) = state.store.list_deployments() else {
        return crate::s6a_support::internal_error();
    };

    let now = now_utc(state.fixed_now);
    let today_day: Day = now.timestamp().div_euclid(86_400);
    let today_local = if state.fixed_now.is_some() {
        now.date_naive()
    } else {
        now.with_timezone(&Local).date_naive()
    };
    let Ok(window) = live_earnings_window(&state.store, today_day, 30) else {
        return crate::s6a_support::internal_error();
    };

    let rates_snap = state.rates.snapshot();
    let mut rates_usd = Map::new();
    let mut fiat_currencies = Vec::new();
    for (code, &units_per_usd) in &rates_snap.fiat {
        if units_per_usd.is_finite() && units_per_usd > 0.0 {
            let usd_per_unit = 1.0 / units_per_usd;
            if usd_per_unit.is_finite() && usd_per_unit > 0.0 {
                rates_usd.insert(code.clone(), json!(usd_per_unit));
                fiat_currencies.push(code.clone());
            }
        }
    }
    for (code, &usd_per_unit) in &rates_snap.crypto_usd {
        if usd_per_unit.is_finite() && usd_per_unit > 0.0 {
            rates_usd.insert(code.clone(), json!(usd_per_unit));
        }
    }

    let services: Vec<Value> = live_routes::load_catalog()
        .services()
        .iter()
        .map(|s| s.data().clone())
        .collect();
    let deployment_rows: Vec<Value> = deployments
        .into_iter()
        .map(|d| json!({ "slug": d.slug, "status": d.status }))
        .collect();

    let observations = json!({
        "now": now.timestamp(),
        "today": today_local.format("%Y-%m-%d").to_string(),
        "config": config,
        "workers": workers,
        "deployments": deployment_rows,
        "services": services,
        "rates_usd": rates_usd,
        "fiat_currencies": fiat_currencies,
        "earned": window.earned,
        "measured": window.measured,
        "covered_days": window.covered_days,
    });
    let locale = cashpilot_server_auth::resolve_locale(&headers);
    let summary = Snapshot::new(observations).economics_in(locale, &|key, params| {
        crate::metadata_routes::tr(&headers, key, params)
    });
    (StatusCode::OK, Json(summary)).into_response()
}

/// `days: int = 7, worker_id: int | None = None, container: str | None = None`,
/// validated together the way FastAPI does (a 422 that keeps each input).
struct UsageQuery {
    days: i64,
    worker_id: Option<i64>,
    container: Option<String>,
}

impl UsageQuery {
    fn parse(query: Option<&str>) -> Result<Self, Response> {
        use crate::s6a_support::{issue, parse_query_int, query_last, validation};
        let mut errors = Vec::new();
        let mut int_param = |name: &str| -> Option<i64> {
            let raw = query_last(query, name)?;
            let parsed = parse_query_int(&raw);
            if parsed.is_none() {
                errors.push(issue(
                    json!(["query", name]),
                    "int_parsing",
                    "Input should be a valid integer, unable to parse string as an integer",
                    Some(json!(raw)),
                ));
            }
            parsed
        };
        let days = int_param("days");
        let worker_id = int_param("worker_id");
        if !errors.is_empty() {
            return Err(validation(errors));
        }
        Ok(Self {
            days: days.unwrap_or(7),
            worker_id,
            container: query_last(query, "container"),
        })
    }
}

use cashpilot_store_server::ops::opt_i64_from_sql;

/// `(worker_id, container, hour, slug, totals)` of one `usage_hourly` row.
type UsageRow = (i64, String, i64, String, UsageAgg);

struct UsageAgg {
    beats: i64,
    cpu_sum: f64,
    cpu_n: i64,
    mem_sum: f64,
    mem_n: i64,
    rx_bytes: Option<i64>,
    tx_bytes: Option<i64>,
    net_seconds: f64,
    no_counters: i64,
    traffic_lost: i64,
}

/// Port of `app/main.py:api_usage` (`GET /api/usage`).
async fn get_usage(
    State(state): State<InsightsState>,
    deferred: Option<Extension<GuardDeferred>>,
    uri: axum::http::Uri,
) -> Response {
    let q = match UsageQuery::parse(uri.query()) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let days = q.days.clamp(1, 30);
    let step: i64 = if days <= 7 { 3600 } else { 6 * 3600 };
    let now_ts = now_utc(state.fixed_now).timestamp();
    let now_point = (now_ts / step) * step;
    let count = (days * 86400) / step;
    let hours: Vec<i64> = (0..count).rev().map(|i| now_point - i * step).collect();
    let since = hours.first().copied().unwrap_or(now_point);

    let cat = live_routes::load_catalog();
    let Ok(workers_all) = state.store.list_workers() else {
        return crate::s6a_support::internal_error();
    };
    let mut workers: BTreeMap<i64, (String, String)> = BTreeMap::new();
    for w in workers_all {
        let info = crate::placement::decode_info_lossy(Some(&w.system_info_json));
        if !is_phone_system_info(Some(&info)) {
            workers.insert(w.id, (w.name, w.status));
        }
    }

    let rows: rusqlite::Result<Vec<UsageRow>> = state.store.with_connection(|conn| {
        let mut out = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT worker_id, container, hour, slug, beats, cpu_sum, cpu_n, mem_sum, mem_n, \
             rx_bytes, tx_bytes, net_seconds, no_counters, traffic_lost \
             FROM usage_hourly WHERE hour >= ?1 ORDER BY hour",
        )?;
        let mapped = stmt.query_map(params![since], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                UsageAgg {
                    beats: r.get(4)?,
                    cpu_sum: r.get(5)?,
                    cpu_n: r.get(6)?,
                    mem_sum: r.get(7)?,
                    mem_n: r.get(8)?,
                    rx_bytes: opt_i64_from_sql(r, 9)?,
                    tx_bytes: opt_i64_from_sql(r, 10)?,
                    net_seconds: r.get(11)?,
                    no_counters: r.get(12)?,
                    traffic_lost: r.get(13)?,
                },
            ))
        })?;
        for row in mapped {
            let row = row?;
            if workers.contains_key(&row.0) {
                out.push(row);
            }
        }
        Ok(out)
    });
    let Ok(rows) = rows else {
        return crate::s6a_support::internal_error();
    };

    let mut by_worker: BTreeMap<i64, BTreeMap<String, (String, bool)>> = BTreeMap::new();
    for (wid, container, _, slug, agg) in &rows {
        let entry = by_worker
            .entry(*wid)
            .or_default()
            .entry(container.clone())
            .or_insert_with(|| (slug.clone(), false));
        entry.0 = slug.clone();
        entry.1 = entry.1 || agg.no_counters > 0;
    }

    let mut sorted_workers: Vec<(i64, String, String)> = workers
        .iter()
        .map(|(&wid, (n, st))| (wid, n.clone(), st.clone()))
        .collect();
    sorted_workers.sort_by_key(|a| a.1.to_ascii_lowercase());

    let mut servers = Vec::new();
    for (wid, wname, status) in &sorted_workers {
        let containers: Vec<Value> = by_worker
            .get(wid)
            .map(|m| {
                m.iter()
                    .map(|(cname, (slug, no_c))| {
                        let service_name = cat
                            .get(slug)
                            .and_then(|s| s.data().get("name").and_then(Value::as_str))
                            .unwrap_or(slug.as_str());
                        json!({
                            "name": cname,
                            "slug": slug,
                            "no_counters": no_c,
                            "service": service_name,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        servers.push(json!({
            "worker_id": wid,
            "name": if wname.is_empty() { format!("worker {wid}") } else { wname.clone() },
            "status": status,
            "containers": containers,
        }));
    }

    let selected_wid = match q.worker_id {
        Some(wid) if workers.contains_key(&wid) => Some(wid),
        _ => servers
            .iter()
            .find(|s| !s["containers"].as_array().is_none_or(Vec::is_empty))
            .or_else(|| servers.first())
            .and_then(|s| s["worker_id"].as_i64()),
    };
    let selected_container = q.container.filter(|c| {
        selected_wid
            .and_then(|wid| by_worker.get(&wid))
            .is_some_and(|m| m.contains_key(c))
    });

    let mut per_hour: BTreeMap<i64, Vec<UsageAgg>> = BTreeMap::new();
    if let Some(wid) = selected_wid {
        let mut merged: BTreeMap<(i64, String), UsageAgg> = BTreeMap::new();
        for (r_wid, r_container, r_hour, _, agg) in rows {
            if r_wid != wid {
                continue;
            }
            if selected_container
                .as_deref()
                .is_some_and(|c| c != r_container)
            {
                continue;
            }
            let pt = (r_hour / step) * step;
            let entry = merged.entry((pt, r_container)).or_insert(UsageAgg {
                beats: 0,
                cpu_sum: 0.0,
                cpu_n: 0,
                mem_sum: 0.0,
                mem_n: 0,
                rx_bytes: None,
                tx_bytes: None,
                net_seconds: 0.0,
                no_counters: 0,
                traffic_lost: 0,
            });
            entry.beats += agg.beats;
            entry.cpu_sum += agg.cpu_sum;
            entry.cpu_n += agg.cpu_n;
            entry.mem_sum += agg.mem_sum;
            entry.mem_n += agg.mem_n;
            entry.net_seconds += agg.net_seconds;
            entry.no_counters += agg.no_counters;
            entry.traffic_lost += agg.traffic_lost;
            if let Some(rx) = agg.rx_bytes {
                entry.rx_bytes = Some(entry.rx_bytes.unwrap_or(0).saturating_add(rx));
            }
            if let Some(tx) = agg.tx_bytes {
                entry.tx_bytes = Some(entry.tx_bytes.unwrap_or(0).saturating_add(tx));
            }
        }
        for ((pt, _), agg) in merged {
            per_hour.entry(pt).or_default().push(agg);
        }
    }

    let mut cpu_percent = Vec::with_capacity(hours.len());
    let mut memory_mb = Vec::with_capacity(hours.len());
    let mut rx_rate = Vec::with_capacity(hours.len());
    let mut tx_rate = Vec::with_capacity(hours.len());
    let mut rx_bytes = Vec::with_capacity(hours.len());
    let mut tx_bytes = Vec::with_capacity(hours.len());
    let mut traffic_partial = Vec::with_capacity(hours.len());
    let mut cpu_partial = Vec::with_capacity(hours.len());
    let mut memory_partial = Vec::with_capacity(hours.len());

    for &h in &hours {
        let Some(aggs) = per_hour.get(&h) else {
            cpu_percent.push(Value::Null);
            memory_mb.push(Value::Null);
            rx_rate.push(Value::Null);
            tx_rate.push(Value::Null);
            rx_bytes.push(Value::Null);
            tx_bytes.push(Value::Null);
            traffic_partial.push(Value::Null);
            cpu_partial.push(Value::Null);
            memory_partial.push(Value::Null);
            continue;
        };
        let mut cpu_total = 0.0f64;
        let mut has_cpu = false;
        let mut mem_total = 0.0f64;
        let mut has_mem = false;
        let mut rx_total = 0i64;
        let mut tx_total = 0i64;
        let mut has_net = false;
        let mut net_sec_max = 0.0f64;
        let mut c_partial = false;
        let mut m_partial = false;
        let mut t_partial = false;

        for a in aggs {
            if a.cpu_n > 0 {
                cpu_total += a.cpu_sum / a.cpu_n as f64;
                has_cpu = true;
            }
            if a.cpu_n < a.beats {
                c_partial = true;
            }
            if a.mem_n > 0 {
                mem_total += a.mem_sum / a.mem_n as f64;
                has_mem = true;
            }
            if a.mem_n < a.beats {
                m_partial = true;
            }
            if let (Some(rx), Some(tx)) = (a.rx_bytes, a.tx_bytes) {
                rx_total = rx_total.saturating_add(rx);
                tx_total = tx_total.saturating_add(tx);
                has_net = true;
            }
            if a.net_seconds > net_sec_max {
                net_sec_max = a.net_seconds;
            }
            if a.no_counters > 0 || a.traffic_lost > 0 {
                t_partial = true;
            }
        }
        cpu_percent.push(if has_cpu {
            json!((cpu_total * 100.0).round() / 100.0)
        } else {
            Value::Null
        });
        memory_mb.push(if has_mem {
            json!((mem_total * 100.0).round() / 100.0)
        } else {
            Value::Null
        });
        if has_net {
            rx_bytes.push(json!(rx_total));
            tx_bytes.push(json!(tx_total));
            if net_sec_max > 0.0 {
                rx_rate.push(json!(
                    ((rx_total as f64 / net_sec_max) * 100.0).round() / 100.0
                ));
                tx_rate.push(json!(
                    ((tx_total as f64 / net_sec_max) * 100.0).round() / 100.0
                ));
            } else {
                rx_rate.push(Value::Null);
                tx_rate.push(Value::Null);
            }
        } else {
            rx_bytes.push(Value::Null);
            tx_bytes.push(Value::Null);
            rx_rate.push(Value::Null);
            tx_rate.push(Value::Null);
        }
        traffic_partial.push(json!(t_partial));
        cpu_partial.push(json!(c_partial));
        memory_partial.push(json!(m_partial));
    }

    (
        StatusCode::OK,
        Json(json!({
            "days": days,
            "step": step,
            "hours": hours,
            "servers": servers,
            "worker_id": selected_wid,
            "container": selected_container,
            "series": {
                "cpu_percent": cpu_percent,
                "memory_mb": memory_mb,
                "rx_rate": rx_rate,
                "tx_rate": tx_rate,
                "rx_bytes": rx_bytes,
                "tx_bytes": tx_bytes,
                "traffic_partial": traffic_partial,
                "cpu_partial": cpu_partial,
                "memory_partial": memory_partial,
            }
        })),
    )
        .into_response()
}

/// Port of `app/main.py:api_isolation_guide` (`GET /api/fleet/isolation-guide`).
async fn get_isolation_guide(tr: crate::s6a_support::Tr) -> Response {
    let cat = live_routes::load_catalog();
    let mut isolatable = Vec::new();
    let mut needs_exceptions = Vec::new();
    let mut not_isolatable = Vec::new();

    for svc in cat.services() {
        let slug = svc.slug();
        let data = svc.data();
        let name = data.get("name").and_then(Value::as_str).unwrap_or(slug);
        let docker = data.get("docker").and_then(Value::as_object);
        // No image means no container, so a bridge says nothing about the service.
        if docker
            .and_then(|d| d.get("image"))
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            continue;
        }
        let host_net = docker
            .and_then(|d| d.get("network_mode"))
            .and_then(Value::as_str)
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("host"));
        let mut exceptions = Vec::new();
        if host_net {
            exceptions.push(json!({
                "kind": "host_network",
                "detail": tr.s("lan_isolation.service_runs_host_network_container"),
            }));
        }
        if let Some(ports) = docker
            .and_then(|d| d.get("ports"))
            .and_then(Value::as_array)
        {
            for p in ports {
                if let Some(ps) = p.as_str()
                    && !ps.starts_with("127.0.0.1:")
                    && !ps.starts_with("::1:")
                {
                    exceptions.push(json!({
                        "kind": "inbound_port",
                        "detail": tr.t("lan_isolation.port_must_accept_inbound_connections", json!({ "port": ps })),
                    }));
                }
            }
        }
        if let Some(rng) = docker
            .and_then(|d| d.get("udp_port_range"))
            .and_then(Value::as_object)
            && let Some(env_key) = rng.get("env").and_then(Value::as_str)
            && let Some(default_val) = docker
                .and_then(|d| d.get("env"))
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find(|v| v.get("key").and_then(Value::as_str) == Some(env_key))
                        .and_then(|v| v.get("default").and_then(Value::as_str))
                })
            && !default_val.is_empty()
        {
            exceptions.push(json!({
                "kind": "inbound_port",
                "detail": tr.t(
                    "lan_isolation.port_must_accept_inbound_connections",
                    json!({ "port": format!("{default_val}/udp") }),
                ),
            }));
        }
        if let Some((_, args)) = COLLECTOR_ARGS.iter().find(|(s, _)| *s == slug) {
            let url_args: Vec<&str> = args
                .iter()
                .map(|a| a.trim_start_matches('?'))
                .filter(|a| a.to_ascii_lowercase().contains("url"))
                .collect();
            if !url_args.is_empty() {
                exceptions.push(json!({
                    "kind": "collector_reachability",
                    "detail": tr.t(
                        "lan_isolation.cashpilot_reads_service_s_earnings",
                        json!({ "url_args": url_args.join(", ") }),
                    ),
                }));
            }
        }

        let (verdict, summary) = if host_net {
            (
                "not_isolatable",
                format!(
                    "{name} runs on the host network, so it shares the host's interfaces directly and a container bridge cannot contain it. Isolating it means a VLAN or a separate machine."
                ),
            )
        } else if !exceptions.is_empty() {
            (
                "needs_exceptions",
                format!(
                    "{name} can run on an isolated bridge, but {} exception(s) must be allowed through or it will stop working.",
                    exceptions.len()
                ),
            )
        } else {
            (
                "isolatable",
                format!(
                    "{name} needs no inbound access and can be confined to an isolated bridge as-is."
                ),
            )
        };
        let assessment = json!({
            "slug": slug,
            "verdict": verdict,
            "exceptions": exceptions,
            "blocked_destinations": RFC1918_AND_LINK_LOCAL,
            "network_name": DEFAULT_NETWORK_NAME,
            "bridge_interface": BRIDGE_INTERFACE,
            "summary": summary,
        });
        match verdict {
            "isolatable" => isolatable.push(json!(slug)),
            "needs_exceptions" => needs_exceptions.push(assessment),
            _ => not_isolatable.push(assessment),
        }
    }

    let blocked_lines: String = RFC1918_AND_LINK_LOCAL
        .iter()
        .map(|cidr| format!("#   {cidr}"))
        .collect::<Vec<_>>()
        .join("\n");
    let compose_snippet = format!(
        "networks:\n  {DEFAULT_NETWORK_NAME}:\n    name: {DEFAULT_NETWORK_NAME}\n    driver: bridge\n    driver_opts:\n      com.docker.network.bridge.name: \"{BRIDGE_INTERFACE}\"\n\n\
         # Docker alone does NOT stop a container reaching your LAN. Add host firewall\n\
         # rules on the {BRIDGE_INTERFACE} interface denying these destinations:\n\
         {blocked_lines}\n\
         # ...while still allowing the exceptions listed for each service, or the\n\
         # services that need inbound ports will silently stop earning.\n"
    );

    (
        StatusCode::OK,
        Json(json!({
            "network_name": DEFAULT_NETWORK_NAME,
            "blocked_destinations": RFC1918_AND_LINK_LOCAL,
            "compose_snippet": compose_snippet,
            "isolatable": isolatable,
            "needs_exceptions": needs_exceptions,
            "not_isolatable": not_isolatable,
        })),
    )
        .into_response()
}

/// Port of `app/main.py:api_update_status` (`GET /api/update-status`, `app/update_check.py:351-387`).
async fn get_update_status(
    updates: Option<axum::extract::Extension<cashpilot_server_jobs::UpdateCheckState>>,
) -> Response {
    let current = std::env::var("CASHPILOT_VERSION")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "dev".to_owned());
    if let Some(axum::extract::Extension(state)) = updates {
        return (StatusCode::OK, Json(state.status_json(&current))).into_response();
    }
    let enabled = !matches!(
        std::env::var("CASHPILOT_UPDATE_CHECK")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "0" | "off" | "false" | "no"
    );
    (
        StatusCode::OK,
        Json(json!({
            "enabled": enabled,
            "known": false,
            "current": current,
            "latest": Value::Null,
            "behind": false,
            "security": false,
            "security_latest": Value::Null,
        })),
    )
        .into_response()
}

pub fn routes(
    store: Arc<ServerStore>,
    rates: LiveRates,
    fixed_now: Option<DateTime<Utc>>,
) -> Router {
    routes_with_network_stats(store, rates, None, fixed_now)
}

pub fn routes_with_network_stats(
    store: Arc<ServerStore>,
    rates: LiveRates,
    network_stats: Option<cashpilot_server_jobs::NetworkStatsState>,
    fixed_now: Option<DateTime<Utc>>,
) -> Router {
    Router::new()
        .route("/api/credentials/health", get(get_credentials_health))
        .route("/api/services/{slug}/preflight", get(get_service_preflight))
        .route("/api/fleet/economics", get(get_fleet_economics))
        .route("/api/usage", get(get_usage))
        .route("/api/fleet/isolation-guide", get(get_isolation_guide))
        .route("/api/update-status", get(get_update_status))
        .with_state(InsightsState {
            store,
            rates,
            network_stats,
            fixed_now,
        })
}
