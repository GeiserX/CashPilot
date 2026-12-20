//! Production `GET /api/services/deployed` and `POST /api/services/{slug}/drift/ignore`
//! routes, ported line-by-line from Python 3.x `app/main.py:4645-5030`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use cashpilot_deployment_api::drift::{
    catalog_fingerprint, container_drift, drift_warnings_enabled, is_cashpilot_deployed,
    move_advice,
};
use cashpilot_i18n::Catalog as Messages;
use cashpilot_server_auth::{Principal, Role};
use cashpilot_store_server::{ServerStore, drift_ignore_key};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::{Map, Value, json};

use crate::fleet_bridge::is_phone_system_info;
use crate::live_routes::{LATEST_BALANCES_SQL, LiveState, load_catalog, resolve_locale};

const COLLECTOR_LOGIN: &[&str] = &["email", "password"];
const COLLECTOR_REGISTRY: &[(&str, &[&str])] = &[
    ("2miners-etc", &["address"]),
    ("anyone-protocol", &["fingerprints"]),
    ("bitping", COLLECTOR_LOGIN),
    (
        "bytelixir",
        &["session_cookie", "?remember_web", "?xsrf_token"],
    ),
    ("earnapp", &["oauth_token"]),
    ("earnfm", COLLECTOR_LOGIN),
    ("grass", &["access_token"]),
    ("herominers-kas", &["address"]),
    ("honeygain", COLLECTOR_LOGIN),
    ("idlepay", COLLECTOR_LOGIN),
    ("iproyal", COLLECTOR_LOGIN),
    ("mysterium", COLLECTOR_LOGIN),
    ("ocean", &["address"]),
    ("packetstream", &["auth_token"]),
    ("proxyrack", &["api_key"]),
    ("repocket", COLLECTOR_LOGIN),
    ("salad", &["auth_cookie"]),
    ("storj", &["?api_url"]),
    ("supportxmr", &["address"]),
    ("traffmonetizer", &["token"]),
    ("unmineable", &["address", "coin"]),
];

fn message_tables() -> &'static HashMap<&'static str, Value> {
    static TABLES: OnceLock<HashMap<&'static str, Value>> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut out = HashMap::new();
        for &locale in cashpilot_catalog::LOCALES {
            if let Some(raw) = cashpilot_bundled_assets::locale_json(locale)
                && let Ok(val) = serde_json::from_slice::<Value>(raw)
            {
                out.insert(locale, val);
            }
        }
        out
    })
}

fn messages_for(locale: &'static str) -> Messages<'static> {
    let tables = message_tables();
    let en = tables.get("en").unwrap_or(&Value::Null);
    let active = tables.get(locale).unwrap_or(&Value::Null);
    Messages::web(locale, en, active)
}

fn collector_needs_setup(slug: &str, config: &BTreeMap<String, String>) -> bool {
    COLLECTOR_REGISTRY
        .iter()
        .find(|(s, _)| *s == slug)
        .is_some_and(|(_, args)| {
            args.iter().any(|arg| {
                if arg.starts_with('?') {
                    return false;
                }
                let key = format!("{slug}_{arg}");
                config.get(&key).is_none_or(|v| v.trim().is_empty())
            })
        })
}

fn status_priority(status: &str) -> u8 {
    match status {
        "running" => 0,
        "restarting" => 1,
        "exited" | "stopped" => 2,
        "created" => 3,
        "dead" => 4,
        "unknown" => 5,
        _ => 9,
    }
}

fn py_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn parse_stat(v: Option<&Value>) -> Option<f64> {
    let v = v?;
    if v.is_null() {
        return None;
    }
    v.as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| n.is_finite())
}

fn split_image(image: &str) -> (&str, &str, &str) {
    let (reference, digest) = image.split_once('@').unwrap_or((image, ""));
    let (repo, tag) = reference
        .rsplit_once(':')
        .filter(|(_, tag)| !tag.contains('/'))
        .unwrap_or((reference, ""));
    (repo, tag, digest)
}

fn short_image(image: &str) -> &str {
    let image = ["docker.io/", "index.docker.io/", "registry-1.docker.io/"]
        .iter()
        .find_map(|&prefix| image.strip_prefix(prefix))
        .unwrap_or(image);
    image.strip_prefix("library/").unwrap_or(image)
}

fn image_outdated(running: &str, wanted: &str, custom: bool) -> bool {
    let (running, wanted) = if custom {
        (short_image(running), short_image(wanted))
    } else {
        (running, wanted)
    };
    if running.is_empty() || wanted.is_empty() || running.starts_with("sha256:") {
        return false;
    }
    let (repo, tag, digest) = split_image(running);
    let (target, target_tag, target_digest) = split_image(wanted);
    if repo != target {
        return true;
    }
    if !custom {
        return !digest.is_empty() && !target_digest.is_empty() && digest != target_digest;
    }
    if !digest.is_empty() || !target_digest.is_empty() {
        return digest != target_digest;
    }
    let tag = if tag.is_empty() { "latest" } else { tag };
    let target_tag = if target_tag.is_empty() {
        "latest"
    } else {
        target_tag
    };
    tag != target_tag
}

/// Port of `app/main.py:4645-4663` (`POST /api/services/{slug}/drift/ignore`).
/// Mounted behind `AccessClass::Owner` (`_require_owner`).
pub(crate) async fn post_drift_ignore(
    State(state): State<LiveState>,
    Path(slug): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    // Parse required `worker_id: int` query param (FastAPI validates query before body/handler).
    let mut raw_worker_id: Option<String> = None;
    for (k, v) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if k == "worker_id" {
            raw_worker_id = Some(v.into_owned());
        }
    }
    let worker_id: i64 = match raw_worker_id {
        None => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "detail": [{
                        "type": "missing",
                        "loc": ["query", "worker_id"],
                        "msg": "Field required",
                    }]
                })),
            )
                .into_response();
        }
        Some(raw) => match raw.trim().parse::<i64>() {
            Ok(id) => id,
            Err(_) => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({
                        "detail": [{
                            "type": "int_parsing",
                            "loc": ["query", "worker_id"],
                            "msg": "Input should be a valid integer, unable to parse string as an integer",
                            "input": raw,
                        }]
                    })),
                )
                    .into_response();
            }
        },
    };

    let cat = load_catalog();
    let Some(svc) = cat.get(&slug) else {
        let locale = resolve_locale(&headers);
        let m = messages_for(locale);
        let detail = m.t("api.service_not_found", &json!({ "slug": slug }));
        return (StatusCode::NOT_FOUND, Json(json!({ "detail": detail }))).into_response();
    };

    let fp = catalog_fingerprint(svc.data());
    if state.store.ignore_drift(&slug, worker_id, &fp).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }

    (StatusCode::OK, Json(json!({ "status": "ignored" }))).into_response()
}

struct WorkerRow {
    id: i64,
    name: String,
    status: String,
    url: String,
    containers: String,
    apps: String,
    system_info: String,
    last_heartbeat: Option<String>,
}

struct DeploymentRow {
    slug: String,
    status: String,
    deployed_at: Option<String>,
}

#[derive(Default)]
struct HealthScoreRow {
    score: Option<f64>,
    uptime_pct: Option<f64>,
    restarts: i64,
    crashes: i64,
}

fn parse_utc_timestamp(raw: &str) -> Option<i64> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.timestamp());
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S") {
        return Some(naive.and_utc().timestamp());
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S") {
        return Some(naive.and_utc().timestamp());
    }
    None
}

fn load_workers(store: &Arc<ServerStore>) -> Result<Vec<WorkerRow>, rusqlite::Error> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, COALESCE(name, 'worker'), COALESCE(status, 'offline'), \
             COALESCE(url, ''), COALESCE(containers, '[]'), COALESCE(apps, '[]'), \
             COALESCE(system_info, '{}'), last_heartbeat FROM workers ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(WorkerRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    status: r.get(2)?,
                    url: r.get(3)?,
                    containers: r.get(4)?,
                    apps: r.get(5)?,
                    system_info: r.get(6)?,
                    last_heartbeat: r.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

fn load_deployments(store: &Arc<ServerStore>) -> Result<Vec<DeploymentRow>, rusqlite::Error> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT slug, COALESCE(status, 'running'), deployed_at FROM deployments ORDER BY slug",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(DeploymentRow {
                    slug: r.get(0)?,
                    status: r.get(1)?,
                    deployed_at: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

type EarningsMaps = (HashMap<String, f64>, HashMap<String, String>);

fn load_earnings_maps(store: &Arc<ServerStore>) -> Result<EarningsMaps, rusqlite::Error> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(LATEST_BALANCES_SQL)?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut balances = HashMap::new();
        let mut currencies = HashMap::new();
        for row in rows {
            let (platform, balance, currency) = row?;
            balances.insert(platform.clone(), balance);
            currencies.insert(platform, currency);
        }
        Ok((balances, currencies))
    })
}

fn load_health_scores(
    store: &Arc<ServerStore>,
    now: DateTime<Utc>,
) -> Result<HashMap<String, HealthScoreRow>, rusqlite::Error> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT slug, SUM(event = 'restart'), SUM(event = 'crash'), \
             SUM(event = 'check_ok'), SUM(event IN ('check_ok', 'check_down')) \
             FROM health_events \
             WHERE created_at >= datetime(?1, 'unixepoch', '-7 days') \
             GROUP BY slug",
        )?;
        let rows = stmt.query_map([now.timestamp()], |r| {
            let slug: String = r.get(0)?;
            let restarts: i64 = r.get::<_, Option<i64>>(1)?.unwrap_or(0);
            let crashes: i64 = r.get::<_, Option<i64>>(2)?.unwrap_or(0);
            let ok_checks: i64 = r.get::<_, Option<i64>>(3)?.unwrap_or(0);
            let total_checks: i64 = r.get::<_, Option<i64>>(4)?.unwrap_or(0);
            let uptime_pct = if total_checks > 0 {
                Some(((ok_checks as f64 / total_checks as f64) * 1000.0).round() / 10.0)
            } else {
                None
            };
            let score = if total_checks > 0 || restarts > 0 || crashes > 0 {
                let base = uptime_pct.unwrap_or(100.0);
                let penalty = (crashes as f64 * 10.0) + (restarts as f64 * 2.0);
                Some((base - penalty).clamp(0.0, 100.0).round())
            } else {
                None
            };
            Ok((
                slug,
                HealthScoreRow {
                    score,
                    uptime_pct,
                    restarts,
                    crashes,
                },
            ))
        })?;
        let mut map = HashMap::new();
        for row in rows {
            let (slug, h) = row?;
            map.insert(slug, h);
        }
        Ok(map)
    })
}

/// Port of `app/main.py:317-498` (`_parse_worker_containers`).
fn parse_worker_containers(workers: &[WorkerRow]) -> Vec<Value> {
    let mut result = Vec::new();
    for w in workers {
        if w.status != "online" {
            continue;
        }
        let sys_info: Value = serde_json::from_str::<Value>(&w.system_info)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let worker_has_docker = sys_info
            .get("docker_available")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let is_android = is_phone_system_info(Some(&sys_info));
        let is_desktop = sys_info.get("device_type").and_then(Value::as_str) == Some("desktop");
        let worker_can_command = if is_desktop {
            !w.url.is_empty()
        } else {
            worker_has_docker
        };
        let desktop_report_only = is_desktop && !worker_can_command;
        let isolation_mode = sys_info
            .get("isolation")
            .and_then(Value::as_object)
            .and_then(|o| o.get("mode"))
            .cloned()
            .unwrap_or(Value::Null);
        let arch = sys_info.get("arch").cloned().unwrap_or(Value::Null);

        if !is_android {
            let containers: Vec<Value> = serde_json::from_str(&w.containers)
                .ok()
                .and_then(|v: Value| v.as_array().cloned())
                .unwrap_or_default();
            for c in containers {
                let Some(obj) = c.as_object() else {
                    continue;
                };
                let Some(slug) = obj
                    .get("slug")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                let deployed_by = obj
                    .get("deployed_by")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&w.name);
                let instance = obj
                    .get("instance")
                    .and_then(Value::as_u64)
                    .filter(|&n| n != 0)
                    .unwrap_or(1);
                let cpu_percent = obj.get("cpu_percent").cloned().unwrap_or_else(|| json!(0));
                let memory_mb = obj.get("memory_mb").cloned().unwrap_or_else(|| json!(0));
                result.push(json!({
                    "slug": slug,
                    "name": obj.get("name").and_then(Value::as_str).unwrap_or(slug),
                    "status": obj.get("status").and_then(Value::as_str).unwrap_or("unknown"),
                    "image": obj.get("image").and_then(Value::as_str).unwrap_or(""),
                    "cpu_percent": cpu_percent,
                    "memory_mb": memory_mb,
                    "category": obj.get("category").and_then(Value::as_str).unwrap_or(""),
                    "deployed_by": deployed_by,
                    "instance": instance,
                    "fatal": obj.get("fatal").cloned().unwrap_or(Value::Null),
                    "held": obj.get("held").cloned().unwrap_or(Value::Null),
                    "shape": obj.get("shape").cloned().unwrap_or(Value::Null),
                    "_arch": arch,
                    "_layers": { "fence": Value::Null, "runtime": Value::Null },
                    "_isolation_mode": isolation_mode,
                    "_node": w.name,
                    "_worker_id": w.id,
                    "_has_docker": worker_has_docker,
                    "_can_command": worker_can_command,
                    "_desktop_report_only": desktop_report_only,
                    "_is_android": false,
                }));
            }

            // Routed proxied copies from system_info.proxied_copies
            if let Some(proxied) = sys_info.get("proxied_copies").and_then(Value::as_array) {
                for e in proxied {
                    let Some(obj) = e.as_object() else {
                        continue;
                    };
                    if obj.get("routed").and_then(Value::as_bool) != Some(true) {
                        continue;
                    }
                    let Some(rslug) = obj
                        .get("slug")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    else {
                        continue;
                    };
                    result.push(json!({
                        "slug": rslug,
                        "name": obj.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(rslug),
                        "status": obj.get("status").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("unknown"),
                        "image": obj.get("image").and_then(Value::as_str).unwrap_or(""),
                        "cpu_percent": obj.get("cpu_percent").cloned().unwrap_or(Value::Null),
                        "memory_mb": obj.get("memory_mb").cloned().unwrap_or(Value::Null),
                        "category": "",
                        "deployed_by": w.name,
                        "instance": 1,
                        "route": {
                            "proxy_id": obj.get("proxy_id").cloned().unwrap_or(Value::Null),
                            "exit_ip": obj.get("exit_ip").cloned().unwrap_or(Value::Null),
                            "exit_country": obj.get("exit_country").cloned().unwrap_or(Value::Null),
                            "tunnel_status": obj.get("tunnel_status").cloned().unwrap_or(Value::Null),
                            "held": obj.get("held").cloned().unwrap_or(Value::Null),
                        },
                        "_arch": arch,
                        "_node": w.name,
                        "_worker_id": w.id,
                        "_has_docker": worker_has_docker,
                        "_can_command": worker_can_command,
                        "_desktop_report_only": desktop_report_only,
                        "_is_android": false,
                    }));
                }
            }
        } else {
            let apps: Vec<Value> = serde_json::from_str(&w.apps)
                .ok()
                .and_then(|v: Value| v.as_array().cloned())
                .unwrap_or_default();
            for a in apps {
                let Some(obj) = a.as_object() else {
                    continue;
                };
                let Some(slug) = obj
                    .get("slug")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                let app_status = match obj.get("running") {
                    None | Some(Value::Null) => "unknown",
                    Some(v) if py_truthy(v) => "running",
                    _ => "stopped",
                };
                result.push(json!({
                    "slug": slug,
                    "name": slug,
                    "status": app_status,
                    "image": "",
                    "cpu_percent": 0,
                    "memory_mb": 0,
                    "category": "",
                    "deployed_by": w.name,
                    "instance": 1,
                    "_node": w.name,
                    "_worker_id": w.id,
                    "_has_docker": false,
                    "_can_command": false,
                    "_desktop_report_only": false,
                    "_is_android": true,
                    "_net_tx_24h": obj.get("net_tx_24h").cloned().unwrap_or_else(|| json!(0)),
                    "_net_rx_24h": obj.get("net_rx_24h").cloned().unwrap_or_else(|| json!(0)),
                }));
            }
        }
    }
    result
}

fn apply_service_meta(entry: &mut Map<String, Value>, svc: Option<&Value>, in_use: bool) {
    let Some(svc) = svc else {
        return;
    };
    if let Some(cashout) = svc.get("cashout").filter(|v| py_truthy(v)) {
        entry.insert("cashout".to_owned(), cashout.clone());
    }
    if let Some(referral) = svc
        .get("referral")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
    {
        let signup = referral
            .get("signup_url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let code = referral.get("code").and_then(Value::as_str).unwrap_or("");
        entry.insert("referral_url".to_owned(), json!(signup));
        entry.insert(
            "referral".to_owned(),
            json!({ "code": code, "signup_url": signup }),
        );
    }
    entry.insert("in_use".to_owned(), json!(in_use));
    entry.insert(
        "website".to_owned(),
        json!(svc.get("website").and_then(Value::as_str).unwrap_or("")),
    );
    entry.insert(
        "support_url".to_owned(),
        json!(if in_use {
            svc.get("support_url").and_then(Value::as_str).unwrap_or("")
        } else {
            ""
        }),
    );
}

fn compute_missing_slugs(
    deployments: &[DeploymentRow],
    placements: &[(String, i64, String)],
    workers: &[WorkerRow],
    running_slugs: &BTreeSet<String>,
    now: DateTime<Utc>,
) -> BTreeSet<String> {
    let now_ts = now.timestamp();
    let grace = now_ts.saturating_sub(1800);
    let cutoff = now_ts.saturating_sub(180);

    // Determine online workers that have complete inventory.
    let mut online_workers = Vec::new();
    for w in workers {
        if w.status != "online" {
            continue;
        }
        let sys_info: Value = serde_json::from_str(&w.system_info).unwrap_or_else(|_| json!({}));
        let is_android = is_phone_system_info(Some(&sys_info));
        let is_desktop = sys_info.get("device_type").and_then(Value::as_str) == Some("desktop");
        let docker_avail = sys_info
            .get("docker_available")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let partial = sys_info
            .get("containers_partial")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let complete = !partial && (is_android || is_desktop || docker_avail);
        let seen_at = w.last_heartbeat.as_deref().and_then(parse_utc_timestamp);
        online_workers.push((w.id, complete, seen_at));
    }

    let mut missing = BTreeSet::new();
    if online_workers.is_empty() || online_workers.iter().any(|(_, complete, _)| !*complete) {
        return missing;
    }

    for d in deployments {
        if d.status == "external" || running_slugs.contains(&d.slug) {
            continue;
        }
        let Some(started) = d.deployed_at.as_deref().and_then(parse_utc_timestamp) else {
            continue;
        };
        if started > grace {
            continue;
        }
        let slug_placements: Vec<_> = placements.iter().filter(|(s, _, _)| s == &d.slug).collect();
        let confirmed = |wid: i64, placed: i64| {
            placed <= grace
                && online_workers.iter().any(|&(id, complete, seen)| {
                    id == wid
                        && complete
                        && seen.is_some_and(|t| t >= cutoff && t > placed.max(started))
                })
        };
        let is_missing = if slug_placements.is_empty() {
            online_workers
                .iter()
                .all(|&(id, _, _)| confirmed(id, started))
        } else {
            slug_placements
                .iter()
                .all(|(_, wid, at)| parse_utc_timestamp(at).is_some_and(|ts| confirmed(*wid, ts)))
        };
        if is_missing {
            missing.insert(d.slug.clone());
        }
    }
    missing
}

/// Port of `app/main.py:4698-5030` (`GET /api/services/deployed`).
/// Mounted behind `AccessClass::Reader` (`_require_reader`).
pub(crate) async fn list_deployed_services(
    State(state): State<LiveState>,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
) -> Response {
    let show_route = principal
        .as_ref()
        .is_none_or(|Extension(p)| p.role != Role::Reader);
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let locale = resolve_locale(&headers);
    let messages = messages_for(locale);

    let workers = match load_workers(&state.store) {
        Ok(w) => w,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let statuses: Vec<Value> = parse_worker_containers(&workers)
        .into_iter()
        .filter(|s| s.get("status").and_then(Value::as_str) != Some("missing"))
        .collect();

    let (balance_map, currency_map) = load_earnings_maps(&state.store).unwrap_or_default();
    let health_map = load_health_scores(&state.store, now).unwrap_or_default();
    let config = state.store.get_all_config().unwrap_or_default();

    // Aggregate by slug in first-seen order.
    struct SlugAgg {
        instances: Vec<Value>,
        total_cpu: f64,
        total_mem: f64,
        measured: usize,
        unknown_stats: usize,
        best_status: String,
        image: String,
    }
    let mut slug_order: Vec<String> = Vec::new();
    let mut slug_map: HashMap<String, SlugAgg> = HashMap::new();
    for s in statuses {
        let Some(slug) = s.get("slug").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        if !slug_map.contains_key(&slug) {
            slug_order.push(slug.clone());
            slug_map.insert(
                slug.clone(),
                SlugAgg {
                    instances: Vec::new(),
                    total_cpu: 0.0,
                    total_mem: 0.0,
                    measured: 0,
                    unknown_stats: 0,
                    best_status: s
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_owned(),
                    image: s
                        .get("image")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                },
            );
        }
        let agg = slug_map.get_mut(&slug).expect("inserted above");
        let cpu = parse_stat(s.get("cpu_percent"));
        let mem = parse_stat(s.get("memory_mb"));
        if let (Some(c), Some(m)) = (cpu, mem) {
            agg.total_cpu += c;
            agg.total_mem += m;
            agg.measured += 1;
        } else {
            agg.unknown_stats += 1;
        }
        let cur = s.get("status").and_then(Value::as_str).unwrap_or("unknown");
        if status_priority(cur) < status_priority(&agg.best_status) {
            agg.best_status = cur.to_owned();
        }
        agg.instances.push(s);
    }

    let deployments = load_deployments(&state.store).unwrap_or_default();
    let running_slugs: BTreeSet<String> = slug_order.iter().cloned().collect();
    let needs_missing = deployments
        .iter()
        .any(|d| d.status != "external" && !running_slugs.contains(&d.slug));
    let missing_slugs = if needs_missing {
        let placements = state.store.list_deployment_placements().unwrap_or_default();
        compute_missing_slugs(&deployments, &placements, &workers, &running_slugs, now)
    } else {
        BTreeSet::new()
    };

    let has_custom = slug_order
        .iter()
        .chain(missing_slugs.iter())
        .any(|s| s.starts_with("custom-"));
    let customs = if has_custom {
        state.store.list_custom_services().unwrap_or_default()
    } else {
        BTreeMap::new()
    };

    let cat = load_catalog();
    let drift_on = drift_warnings_enabled();
    let drift_ignored = if drift_on {
        state.store.get_drift_ignored().unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    let mut specs_cache: HashMap<(String, i64), Option<Value>> = HashMap::new();
    let mut result = Vec::new();

    for slug in &slug_order {
        let agg = &slug_map[slug];
        let svc_data = cat.get(slug).map(|s| s.data());
        let health = health_map.get(slug);
        let custom_images = if svc_data.is_some() {
            state.store.get_custom_images(slug).unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        let fp = svc_data.map(catalog_fingerprint);

        let mut instance_details = Vec::with_capacity(agg.instances.len());
        for inst in &agg.instances {
            let wid = inst.get("_worker_id").and_then(Value::as_i64);
            let unmanaged = inst.get("deployed_by").and_then(Value::as_str) == Some("external");
            let is_android = inst
                .get("_is_android")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let cpu = parse_stat(inst.get("cpu_percent")).map(|v| format!("{v:.2}"));
            let memory = parse_stat(inst.get("memory_mb")).map(|v| format!("{v:.1} MB"));
            let custom_image = wid.and_then(|id| custom_images.get(&id).cloned());

            let mut detail = json!({
                "node": inst.get("_node").and_then(Value::as_str).unwrap_or("unknown"),
                "worker_id": wid,
                "status": inst.get("status").and_then(Value::as_str).unwrap_or("unknown"),
                "cpu": cpu,
                "memory": memory,
                "container_name": inst.get("name").and_then(Value::as_str).unwrap_or(""),
                "has_docker": inst.get("_has_docker").and_then(Value::as_bool).unwrap_or(false),
                "can_command": inst.get("_can_command").and_then(Value::as_bool).unwrap_or(false),
                "desktop_report_only": inst.get("_desktop_report_only").and_then(Value::as_bool).unwrap_or(false),
                "is_android": is_android,
                "unmanaged": unmanaged,
                "instance": inst.get("instance").and_then(Value::as_u64).filter(|&n| n != 0).unwrap_or(1),
                "custom_image": custom_image,
                "hints": [],
                "fatal": inst.get("fatal").cloned().unwrap_or(Value::Null),
                "held": inst.get("held").cloned().unwrap_or(Value::Null),
                "layers": if unmanaged { Value::Null } else { inst.get("_layers").cloned().unwrap_or(Value::Null) },
            });

            if show_route && let Some(route) = inst.get("route").filter(|v| py_truthy(v)) {
                detail["route"] = route.clone();
            }

            if drift_on
                && let Some(shape) = inst.get("shape").filter(|v| v.is_object())
                && is_cashpilot_deployed(inst.get("deployed_by").and_then(Value::as_str))
                && let (Some(svc), Some(fp_str)) = (svc_data, fp.as_deref())
            {
                let ignored_key = match wid {
                    Some(id) => drift_ignore_key(slug, id),
                    None => format!("{slug}|None"),
                };
                if drift_ignored.get(&ignored_key).map(String::as_str) != Some(fp_str) {
                    let recorded = if let Some(id) = wid {
                        let cache_key = (slug.clone(), id);
                        if !specs_cache.contains_key(&cache_key) {
                            let spec = state.store.get_deployment_spec(slug, id).ok().flatten();
                            specs_cache.insert(cache_key.clone(), spec);
                        }
                        specs_cache.get(&cache_key).and_then(Option::as_ref)
                    } else {
                        None
                    };
                    let drift_found = container_drift(
                        svc,
                        shape,
                        recorded,
                        custom_image.as_deref(),
                        inst.get("_arch").and_then(Value::as_str),
                    );
                    if !drift_found.is_empty() {
                        detail["drift"] = json!(drift_found);
                        detail["drift_has_record"] = json!(recorded.is_some());
                        if let Some(mv) = move_advice(
                            svc,
                            shape,
                            recorded,
                            inst.get("_isolation_mode").and_then(Value::as_str),
                            &messages,
                        ) {
                            detail["drift_move"] = mv;
                        }
                    }
                }
            }

            if is_android {
                detail["net_tx_24h"] = inst.get("_net_tx_24h").cloned().unwrap_or_else(|| json!(0));
                detail["net_rx_24h"] = inst.get("_net_rx_24h").cloned().unwrap_or_else(|| json!(0));
            }
            instance_details.push(detail);
        }

        // Sort: local first, then alphabetically by node name
        instance_details.sort_by(|a, b| {
            let na = a.get("node").and_then(Value::as_str).unwrap_or("");
            let nb = b.get("node").and_then(Value::as_str).unwrap_or("");
            (na != "local", na).cmp(&(nb != "local", nb))
        });

        let account_disabled = agg.instances.iter().any(|c| {
            c.get("fatal").and_then(Value::as_str) == Some("account_disabled")
                && c.get("deployed_by").and_then(Value::as_str) != Some("external")
                && c.get("_is_android").and_then(Value::as_bool) != Some(true)
                && c.get("status").and_then(Value::as_str) != Some("unknown")
        });

        let all_unmanaged = !agg.instances.is_empty()
            && agg
                .instances
                .iter()
                .all(|i| i.get("deployed_by").and_then(Value::as_str) == Some("external"));
        let first_category = agg
            .instances
            .first()
            .and_then(|i| i.get("category"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                svc_data
                    .and_then(|s| s.get("category"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("");

        let mut entry = Map::new();
        entry.insert("slug".to_owned(), json!(slug));
        entry.insert(
            "name".to_owned(),
            json!(
                svc_data
                    .and_then(|s| s.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(slug)
            ),
        );
        entry.insert("container_status".to_owned(), json!(agg.best_status));
        entry.insert("unmanaged".to_owned(), json!(all_unmanaged));
        entry.insert("balance".to_owned(), json!(balance_map.get(slug)));
        entry.insert(
            "balance_known".to_owned(),
            json!(balance_map.contains_key(slug)),
        );
        entry.insert(
            "currency".to_owned(),
            json!(currency_map.get(slug).map(String::as_str).unwrap_or("USD")),
        );
        entry.insert(
            "cpu".to_owned(),
            json!((agg.measured > 0).then(|| format!("{:.2}", agg.total_cpu))),
        );
        entry.insert(
            "memory".to_owned(),
            json!((agg.measured > 0).then(|| format!("{:.1} MB", agg.total_mem))),
        );
        entry.insert("stats_unknown".to_owned(), json!(agg.unknown_stats));
        entry.insert("image".to_owned(), json!(agg.image));
        entry.insert("category".to_owned(), json!(first_category));
        entry.insert(
            "health_score".to_owned(),
            json!(health.and_then(|h| h.score)),
        );
        entry.insert(
            "uptime_pct".to_owned(),
            json!(health.and_then(|h| h.uptime_pct)),
        );
        entry.insert(
            "restarts_7d".to_owned(),
            json!(health.map_or(0, |h| h.restarts)),
        );
        entry.insert(
            "crashes_7d".to_owned(),
            json!(health.map_or(0, |h| h.crashes)),
        );
        entry.insert(
            "unstable".to_owned(),
            json!(health.is_some_and(|h| h.crashes >= 3)),
        );
        entry.insert("instances".to_owned(), json!(agg.instances.len()));
        entry.insert(
            "instance_details".to_owned(),
            Value::Array(instance_details),
        );
        entry.insert("collector_disconnected".to_owned(), json!(false));
        entry.insert(
            "collector_needs_setup".to_owned(),
            json!(collector_needs_setup(slug, &config)),
        );
        entry.insert("account_disabled".to_owned(), json!(account_disabled));
        entry.insert("collector_notice".to_owned(), json!(""));
        entry.insert("image_outdated".to_owned(), json!(false));

        apply_service_meta(&mut entry, svc_data, true);

        if let Some(svc) = svc_data {
            let catalog_image = svc
                .get("docker")
                .and_then(|d| d.get("image"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let outdated = agg.instances.iter().any(|inst| {
                let running = inst.get("image").and_then(Value::as_str).unwrap_or("");
                let wid = inst.get("_worker_id").and_then(Value::as_i64);
                let wanted = wid
                    .and_then(|id| custom_images.get(&id).map(String::as_str))
                    .unwrap_or(catalog_image);
                image_outdated(running, wanted, false)
            });
            entry.insert("image_outdated".to_owned(), json!(outdated));
        } else if let Some(def) = customs.get(slug) {
            let name = def
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(slug);
            let def_img = def.get("image").and_then(Value::as_str).unwrap_or("");
            let outdated = agg.instances.iter().any(|inst| {
                let running = inst.get("image").and_then(Value::as_str).unwrap_or("");
                image_outdated(running, def_img, true)
            });
            entry.insert("name".to_owned(), json!(name));
            entry.insert("category".to_owned(), json!("custom"));
            entry.insert("custom".to_owned(), json!(true));
            entry.insert("image_outdated".to_owned(), json!(outdated));
        }

        result.push(Value::Object(entry));
    }

    // External and confirmed missing deployments
    for d in &deployments {
        if running_slugs.contains(&d.slug) {
            continue;
        }
        let is_external = d.status == "external";
        if !is_external && !missing_slugs.contains(&d.slug) {
            continue;
        }
        let svc_data = cat.get(&d.slug).map(|s| s.data());
        let health = health_map.get(&d.slug);
        let mut entry = Map::new();
        entry.insert("slug".to_owned(), json!(d.slug));
        entry.insert(
            "name".to_owned(),
            json!(
                svc_data
                    .and_then(|s| s.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(&d.slug)
            ),
        );
        entry.insert(
            "container_status".to_owned(),
            json!(if is_external { "external" } else { "missing" }),
        );
        entry.insert("balance".to_owned(), json!(balance_map.get(&d.slug)));
        entry.insert(
            "balance_known".to_owned(),
            json!(balance_map.contains_key(&d.slug)),
        );
        entry.insert(
            "currency".to_owned(),
            json!(
                currency_map
                    .get(&d.slug)
                    .map(String::as_str)
                    .unwrap_or("USD")
            ),
        );
        entry.insert(
            "cpu".to_owned(),
            if is_external { json!("") } else { Value::Null },
        );
        entry.insert(
            "memory".to_owned(),
            if is_external { json!("") } else { Value::Null },
        );
        entry.insert(
            "image".to_owned(),
            json!(if is_external {
                ""
            } else {
                svc_data
                    .and_then(|s| s.get("docker"))
                    .and_then(|dk| dk.get("image"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            }),
        );
        entry.insert(
            "category".to_owned(),
            json!(
                svc_data
                    .and_then(|s| s.get("category"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            ),
        );
        entry.insert(
            "health_score".to_owned(),
            if is_external {
                Value::Null
            } else {
                json!(health.and_then(|h| h.score))
            },
        );
        entry.insert(
            "uptime_pct".to_owned(),
            if is_external {
                Value::Null
            } else {
                json!(health.and_then(|h| h.uptime_pct))
            },
        );
        entry.insert(
            "restarts_7d".to_owned(),
            json!(if is_external {
                0
            } else {
                health.map_or(0, |h| h.restarts)
            }),
        );
        entry.insert(
            "crashes_7d".to_owned(),
            json!(if is_external {
                0
            } else {
                health.map_or(0, |h| h.crashes)
            }),
        );
        entry.insert(
            "unstable".to_owned(),
            json!(!is_external && health.is_some_and(|h| h.crashes >= 3)),
        );
        entry.insert("instances".to_owned(), json!(0));
        entry.insert("instance_details".to_owned(), json!([]));
        entry.insert("collector_disconnected".to_owned(), json!(false));
        entry.insert(
            "collector_needs_setup".to_owned(),
            json!(collector_needs_setup(&d.slug, &config)),
        );
        entry.insert("account_disabled".to_owned(), json!(false));
        entry.insert("collector_notice".to_owned(), json!(""));

        apply_service_meta(&mut entry, svc_data, true);

        if !is_external
            && svc_data.is_none()
            && let Some(def) = customs.get(&d.slug)
        {
            entry.insert(
                "name".to_owned(),
                json!(
                    def.get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&d.slug)
                ),
            );
            entry.insert("category".to_owned(), json!("custom"));
            entry.insert("custom".to_owned(), json!(true));
            entry.insert(
                "image".to_owned(),
                json!(def.get("image").and_then(Value::as_str).unwrap_or("")),
            );
        }

        result.push(Value::Object(entry));
    }

    (StatusCode::OK, Json(Value::Array(result))).into_response()
}
