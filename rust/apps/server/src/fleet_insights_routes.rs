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
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use base64::Engine;
use cashpilot_server_jobs::LiveRates;
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, NaiveDateTime, Utc};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    fleet_bridge::is_phone_system_info, live_routes, status_routes::all_worker_containers,
};

const COLLECTOR_ARGS: &[(&str, &[&str])] = &[
    ("2miners-etc", &["address"]),
    ("anyone-protocol", &["fingerprints"]),
    ("bitping", &["email", "password"]),
    (
        "bytelixir",
        &["session_cookie", "?remember_web", "?xsrf_token"],
    ),
    ("earnapp", &["oauth_token"]),
    ("earnfm", &["email", "password"]),
    ("grass", &["access_token"]),
    ("herominers-kas", &["address"]),
    ("honeygain", &["email", "password"]),
    ("idlepay", &["email", "password"]),
    ("iproyal", &["email", "password"]),
    ("mysterium", &["email", "password"]),
    ("ocean", &["address"]),
    ("packetstream", &["auth_token"]),
    ("proxyrack", &["api_key"]),
    ("repocket", &["email", "password"]),
    ("salad", &["auth_cookie"]),
    ("storj", &["?api_url"]),
    ("supportxmr", &["address"]),
    ("traffmonetizer", &["token"]),
    ("unmineable", &["address", "coin"]),
];

const HOURS_PER_MONTH: f64 = 730.0;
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
    fixed_now: Option<DateTime<Utc>>,
}

fn error_json(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

fn now_utc(fixed_now: Option<DateTime<Utc>>) -> DateTime<Utc> {
    fixed_now.unwrap_or_else(Utc::now)
}

fn parse_stamp(raw: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S"))
        .ok()
        .map(|ndt| ndt.and_utc())
}

fn jwt_times(value: &str) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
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
        DateTime::from_timestamp(secs as i64, 0)
    };
    let exp = stamp("exp");
    if exp.is_none() {
        return (None, None);
    }
    (stamp("iat"), exp)
}

/// Port of `app/main.py:api_credential_health` (`GET /api/credentials/health`).
async fn get_credentials_health(State(state): State<InsightsState>) -> Response {
    let now = now_utc(state.fixed_now);
    let updated: BTreeMap<String, String> = state.store.with_connection(|conn| {
        let mut out = BTreeMap::new();
        if let Ok(mut stmt) =
            conn.prepare("SELECT key, COALESCE(updated_at, '') FROM config WHERE value != ''")
            && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (k, v) in rows.flatten() {
                if !v.is_empty() {
                    out.insert(k, v);
                }
            }
        }
        out
    });
    let values = state.store.get_all_config().unwrap_or_default();

    let mut rows = Vec::new();
    for &(slug, args) in COLLECTOR_ARGS {
        for &arg in args {
            let field = arg.trim_start_matches('?');
            let key = format!("{slug}_{field}");
            let Some(stamp) = updated.get(&key) else {
                continue;
            };
            let Some(dt) = parse_stamp(stamp) else {
                continue;
            };
            let age_hours = (now - dt).num_seconds() as f64 / 3600.0;
            let mut hours_total: Option<i64> = None;
            let mut status = "no_known_expiry";

            let val = values.get(&key).map(String::as_str).unwrap_or("");
            let (iat, exp) = jwt_times(val);
            if let Some(exp_dt) = exp {
                let rem_hours = (exp_dt - now).num_seconds() as f64 / 3600.0;
                let span_hours = iat
                    .filter(|i| exp_dt > *i)
                    .map(|i| (exp_dt - i).num_seconds() as f64 / 3600.0);
                let warn_hours = span_hours.map_or(48.0, |s| (s * 0.25).max(48.0));
                if rem_hours <= 0.0 {
                    status = "likely_expired";
                } else if rem_hours <= warn_hours {
                    status = "expiring_soon";
                } else {
                    status = "fresh";
                }
                if let Some(s) = span_hours {
                    hours_total = Some(s.round() as i64);
                }
            }

            let mut entry = json!({
                "service": slug,
                "field": field,
                "age_hours": (age_hours * 10.0).round() / 10.0,
                "expected_lifetime_hours": hours_total,
                "status": status,
            });
            if let Some(exp_dt) = exp
                && let Some(obj) = entry.as_object_mut()
            {
                obj.insert("expires_at".to_owned(), json!(exp_dt.to_rfc3339()));
            }
            rows.push(entry);
        }
    }
    (StatusCode::OK, Json(Value::Array(rows))).into_response()
}

#[derive(Deserialize)]
struct PreflightQuery {
    worker_id: Option<i64>,
    planned: Option<String>,
    instances: Option<i64>,
}

fn severity(v: &str) -> u8 {
    match v {
        "will_earn_nothing" => 3,
        "reduced_earnings" => 2,
        "check_these" => 1,
        _ => 0,
    }
}

/// Port of `app/main.py:api_service_preflight` (`GET /api/services/{slug}/preflight`).
async fn get_service_preflight(
    State(state): State<InsightsState>,
    Path(slug): Path<String>,
    Query(q): Query<PreflightQuery>,
) -> Response {
    let cat = live_routes::load_catalog();
    let Some(svc) = cat.get(&slug) else {
        return error_json(StatusCode::NOT_FOUND, &format!("Unknown service '{slug}'"));
    };
    let data = svc.data();
    let name = data
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(slug.as_str());
    let reqs = data.get("requirements").and_then(Value::as_object);

    let mut sys_info = json!({});
    let mut already_deployed = BTreeSet::new();
    let mut replacing = false;

    if let Some(wid) = q.worker_id {
        let worker_row: Option<(String, String)> = state.store.with_connection(|conn| {
            conn.query_row(
                "SELECT COALESCE(containers, '[]'), COALESCE(system_info, '{}') FROM workers WHERE id = ?1",
                params![wid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .ok()
        });
        let Some((containers_raw, sys_raw)) = worker_row else {
            return error_json(StatusCode::NOT_FOUND, &format!("Unknown worker {wid}"));
        };
        sys_info = serde_json::from_str(&sys_raw).unwrap_or_else(|_| json!({}));
        let mut running_here = 0i64;
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&containers_raw) {
            for c in items {
                let cslug = c
                    .get("slug")
                    .and_then(Value::as_str)
                    .or_else(|| c.get("service").and_then(Value::as_str))
                    .unwrap_or("");
                let running = c
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.eq_ignore_ascii_case("running"));
                if running && !cslug.is_empty() {
                    already_deployed.insert(cslug.to_owned());
                    if cslug == slug {
                        running_here += 1;
                    }
                }
            }
        }
        let mut instances = q.instances;
        if instances.is_none() && running_here > 0 {
            instances = state
                .store
                .get_deployment_spec(&slug, wid)
                .ok()
                .flatten()
                .and_then(|s| s.get("instances").and_then(Value::as_i64))
                .or(Some(1));
        }
        replacing = running_here > 0 && instances.is_none_or(|i| i <= running_here);
    } else if let Ok(deps) = state.store.list_deployments() {
        for d in deps {
            already_deployed.insert(d.slug);
        }
    }
    let _ = q.planned;

    let mut findings: Vec<Value> = Vec::new();
    let mut worst = "looks_fine";
    let mut push_finding = |verdict: &'static str, msg: String| {
        if severity(verdict) > severity(worst) {
            worst = verdict;
        }
        findings.push(json!({ "verdict": verdict, "message": msg }));
    };

    if already_deployed.contains(&slug) && !replacing {
        if reqs
            .and_then(|r| r.get("devices_per_ip"))
            .and_then(Value::as_i64)
            == Some(1)
        {
            push_finding(
                "will_earn_nothing",
                format!(
                    "{name} is already running on this machine and allows only one device per IP."
                ),
            );
        } else {
            push_finding(
                "reduced_earnings",
                format!(
                    "{name} is already running on this machine; a second instance shares the same connection."
                ),
            );
        }
    }
    if reqs
        .and_then(|r| r.get("container_prohibited"))
        .is_some_and(|v| !v.is_null() && v != &json!(false))
    {
        push_finding(
            "will_earn_nothing",
            "The provider forbids running this software in Docker.".to_owned(),
        );
    }
    if let Some(min_storage) = reqs
        .and_then(|r| r.get("min_storage"))
        .and_then(Value::as_str)
        && !min_storage.is_empty()
    {
        push_finding(
            "check_these",
            format!("Needs at least {min_storage} of disk space."),
        );
    }
    let net_type = sys_info
        .get("egress_network_type")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_ascii_lowercase();
    let residential = reqs
        .and_then(|r| r.get("residential_ip"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let vps_allowed = reqs
        .and_then(|r| r.get("vps_allowed"))
        .and_then(Value::as_bool);
    if residential && vps_allowed == Some(false) {
        if net_type == "hosting" {
            push_finding(
                "will_earn_nothing",
                "This machine identifies itself as a hosted VPS/datacentre IP.".to_owned(),
            );
        } else {
            push_finding(
                "check_these",
                "Needs a residential IP; VPS/datacentre IPs are rejected.".to_owned(),
            );
        }
    }
    if let Some(min_bw) = reqs
        .and_then(|r| r.get("min_bandwidth"))
        .and_then(Value::as_str)
        && !min_bw.is_empty()
    {
        push_finding("check_these", format!("Wants at least {min_bw} bandwidth."));
    }
    if let Some(note) = reqs.and_then(|r| r.get("note")).and_then(Value::as_str)
        && !note.is_empty()
    {
        push_finding("check_these", note.to_owned());
    }

    let mut not_checked = vec!["connection speed", "available disk"];
    if net_type == "unknown" || net_type.is_empty() {
        not_checked.insert(0, "egress IP type");
    }
    let summary = match worst {
        "will_earn_nothing" => format!("{name} is unlikely to earn on this machine."),
        "reduced_earnings" => format!("{name} may earn less than expected here."),
        "check_these" => format!("Check the requirements below before deploying {name}."),
        _ => format!("{name} looks fine for this machine."),
    };
    (
        StatusCode::OK,
        Json(json!({
            "slug": slug,
            "verdict": worst,
            "summary": summary,
            "findings": findings,
            "not_checked": not_checked,
            "worker_arch": sys_info.get("arch").cloned().unwrap_or(Value::Null),
            "blocking": false,
        })),
    )
        .into_response()
}

/// Port of `app/main.py:api_fleet_economics` (`GET /api/fleet/economics`).
async fn get_fleet_economics(State(state): State<InsightsState>) -> Response {
    let config = state.store.get_all_config().unwrap_or_default();
    let tariff_local: f64 = config
        .get("power_price_per_kwh")
        .or_else(|| config.get("electricity_price_per_kwh"))
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(0.0);
    let tariff_currency = config
        .get("power_currency")
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "EUR".to_owned());

    let rates_snap = state.rates.snapshot();
    let mut price_usd = tariff_local;
    let mut fx_ok = true;
    if tariff_local > 0.0 && tariff_currency != "USD" {
        if let Some(usd) = rates_snap.to_usd(tariff_local, &tariff_currency) {
            price_usd = usd;
        } else {
            fx_ok = false;
        }
    }

    let containers = all_worker_containers(&state.store);
    let mut hosts: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for c in &containers {
        if let Some(slug) = c.get("slug").and_then(Value::as_str)
            && let Some(wid) = c.get("_worker_id").and_then(Value::as_i64)
        {
            hosts.entry(slug.to_owned()).or_default().push(wid);
        }
    }

    let workers = state.store.list_workers().unwrap_or_default();
    let mut machines = Vec::new();
    let mut total_gross = 0.0f64;
    let mut total_cost = 0.0f64;
    let mut any_cost = false;

    for w in &workers {
        let wid = w.id;
        let name = if w.name.is_empty() {
            format!("worker {wid}")
        } else {
            w.name.clone()
        };
        let cid = if w.client_id.is_empty() {
            wid.to_string()
        } else {
            w.client_id.clone()
        };
        let watts: Option<f64> = config
            .get(&format!("worker_{cid}_watts"))
            .or_else(|| config.get(&format!("worker_{wid}_watts")))
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0);

        let online = w.status == "online";
        let monthly_gross = if online { Some(0.0f64) } else { None };
        let (verdict, monthly_cost, monthly_net) = match (monthly_gross, watts) {
            (None, _) => ("unknown", None, None),
            (Some(g), Some(wt)) if fx_ok && price_usd > 0.0 => {
                let c = (wt / 1000.0) * HOURS_PER_MONTH * price_usd;
                let net = g - c;
                total_gross += g;
                total_cost += c;
                any_cost = true;
                let v = if net < 0.0 {
                    "losing_money"
                } else if net < c * 0.1 {
                    "marginal"
                } else {
                    "profitable"
                };
                (
                    v,
                    Some((c * 10000.0).round() / 10000.0),
                    Some((net * 10000.0).round() / 10000.0),
                )
            }
            (Some(g), _) => {
                total_gross += g;
                ("unknown", None, None)
            }
        };
        machines.push(json!({
            "machine": name,
            "kind": "machine",
            "client_id": cid,
            "verdict": verdict,
            "monthly_gross": monthly_gross,
            "monthly_cost": monthly_cost,
            "monthly_net": monthly_net,
            "watts": watts,
            "break_even_watts": Value::Null,
            "break_even_tariff": Value::Null,
            "summary": if !online {
                format!("{name} is not reporting; CashPilot cannot see its earnings.")
            } else {
                format!("{name}: enter power draw and tariff to compute net economics.")
            },
        }));
    }

    let mut summary = json!({
        "machines": machines,
        "total_monthly_gross": (total_gross * 10000.0).round() / 10000.0,
        "total_monthly_cost": if any_cost { json!((total_cost * 10000.0).round() / 10000.0) } else { Value::Null },
        "total_monthly_net": if any_cost { json!(((total_gross - total_cost) * 10000.0).round() / 10000.0) } else { Value::Null },
        "lan_miners": [],
        "lan_miners_monthly_cost": Value::Null,
        "currency": "USD",
        "tariff_currency": tariff_currency,
        "tariff_price_per_kwh": if tariff_local > 0.0 { json!(tariff_local) } else { Value::Null },
    });
    if !fx_ok && let Some(obj) = summary.as_object_mut() {
        obj.insert("fx_unavailable".to_owned(), json!(true));
        obj.insert(
            "cost_unavailable_reason".to_owned(),
            json!(format!(
                "Your electricity tariff is in {tariff_currency} and earnings are recorded in USD. \
                 No {tariff_currency}-to-USD rate is available right now, so a running cost would be two different currencies subtracted from each other."
            )),
        );
    }
    (StatusCode::OK, Json(summary)).into_response()
}

#[derive(Deserialize)]
struct UsageQuery {
    #[serde(default = "default_usage_days")]
    days: i64,
    worker_id: Option<i64>,
    container: Option<String>,
}

fn default_usage_days() -> i64 {
    7
}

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
async fn get_usage(State(state): State<InsightsState>, Query(q): Query<UsageQuery>) -> Response {
    let days = q.days.clamp(1, 30);
    let step: i64 = if days <= 7 { 3600 } else { 6 * 3600 };
    let now_ts = now_utc(state.fixed_now).timestamp();
    let now_point = (now_ts / step) * step;
    let count = (days * 86400) / step;
    let hours: Vec<i64> = (0..count).rev().map(|i| now_point - i * step).collect();
    let since = hours.first().copied().unwrap_or(now_point);

    let cat = live_routes::load_catalog();
    let workers_all = state.store.list_workers().unwrap_or_default();
    let mut workers: BTreeMap<i64, (String, String)> = BTreeMap::new();
    for w in workers_all {
        let info: Value = serde_json::from_str(&w.system_info_json).unwrap_or_else(|_| json!({}));
        if !is_phone_system_info(Some(&info)) {
            workers.insert(w.id, (w.name, w.status));
        }
    }

    let rows: Vec<(i64, String, i64, String, UsageAgg)> = state.store.with_connection(|conn| {
        let mut out = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT worker_id, container, hour, slug, beats, cpu_sum, cpu_n, mem_sum, mem_n, \
             rx_bytes, tx_bytes, net_seconds, no_counters, traffic_lost \
             FROM usage_hourly WHERE hour >= ?1 ORDER BY hour",
        ) && let Ok(mapped) = stmt.query_map(params![since], |r| {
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
                    rx_bytes: r.get(9)?,
                    tx_bytes: r.get(10)?,
                    net_seconds: r.get(11)?,
                    no_counters: r.get(12)?,
                    traffic_lost: r.get(13)?,
                },
            ))
        }) {
            for row in mapped.flatten() {
                if workers.contains_key(&row.0) {
                    out.push(row);
                }
            }
        }
        out
    });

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
                entry.rx_bytes = Some(entry.rx_bytes.unwrap_or(0) + rx);
            }
            if let Some(tx) = agg.tx_bytes {
                entry.tx_bytes = Some(entry.tx_bytes.unwrap_or(0) + tx);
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
                rx_total += rx;
                tx_total += tx;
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
async fn get_isolation_guide() -> Response {
    let cat = live_routes::load_catalog();
    let mut isolatable = Vec::new();
    let mut needs_exceptions = Vec::new();
    let mut not_isolatable = Vec::new();

    for svc in cat.services() {
        let slug = svc.slug();
        let data = svc.data();
        let name = data.get("name").and_then(Value::as_str).unwrap_or(slug);
        let docker = data.get("docker").and_then(Value::as_object);
        let host_net = docker
            .and_then(|d| d.get("network_mode"))
            .and_then(Value::as_str)
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("host"));
        let mut exceptions = Vec::new();
        if host_net {
            exceptions.push(json!({
                "kind": "host_network",
                "detail": "Runs on the host network; a container bridge cannot isolate it.",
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
                        "detail": format!("Port {ps} must accept inbound connections."),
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
                "detail": format!("Port {default_val}/udp must accept inbound connections."),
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
                    "detail": format!("CashPilot reads this service's earnings via {}.", url_args.join(", ")),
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
async fn get_update_status() -> Response {
    let enabled = !matches!(
        std::env::var("CASHPILOT_UPDATE_CHECK")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "0" | "off" | "false" | "no"
    );
    let current = std::env::var("CASHPILOT_VERSION")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "dev".to_owned());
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
            fixed_now,
        })
}
