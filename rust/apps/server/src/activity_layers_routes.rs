//! Live `ServerStore`-backed activity read, security layers, runtime choice,
//! and Secure VM commands routes.
//!
//! - `GET /api/activity/summary` (`app/routers/activity.py:73`)
//! - `GET /api/activity/container` (`app/routers/activity.py:109`)
//! - `GET /api/layers` (`app/routers/layers.py:34`)
//! - `POST /api/workers/{worker_id}/runtime-choice` (`app/routers/layers.py:59`)
//! - `GET /api/workers/{worker_id}/secure-vm/commands` (`app/routers/secure_vm.py:88`)
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    sync::Arc,
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Duration, Utc};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use url::Url;

use crate::{
    custom_services_routes::load_custom_service, fleet_bridge::is_phone_system_info, live_routes,
};

const ACTIVITY_RAW_HOURS: i64 = 24;
const CHOICES: &[&str] = &["runc", "gvisor"];
const FENCE_NETWORK: &str = "cashpilot-isolated";
const VM_FENCE_STALE: f64 = 600.0;

#[derive(Clone)]
struct ActivityLayersState {
    store: Arc<ServerStore>,
    fixed_now: Option<DateTime<Utc>>,
}

fn error_json(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

fn now_utc(fixed_now: Option<DateTime<Utc>>) -> DateTime<Utc> {
    fixed_now.unwrap_or_else(Utc::now)
}

fn parse_info(raw: &str) -> Value {
    serde_json::from_str::<Value>(raw)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

fn parse_containers(raw: &str) -> Vec<Value> {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

fn is_desktop_info(info: &Value) -> bool {
    info.get("device_type").and_then(Value::as_str) == Some("desktop")
        || info
            .get("client_kind")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("desktop"))
}

fn features_set(info: &Value) -> BTreeSet<String> {
    info.get("features")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn is_secure_vm(info: &Value) -> bool {
    features_set(info).contains("secure_vm") && info.get("secure_vm").is_some_and(Value::is_object)
}

fn activity_enabled(config: &BTreeMap<String, String>, wid: i64, client_id: Option<&str>) -> bool {
    let cid = client_id.filter(|s| !s.is_empty());
    let keys = [
        cid.map(|c| format!("worker_{c}_activity")),
        Some(format!("worker_{wid}_activity")),
    ];
    for k in keys.into_iter().flatten() {
        if let Some(v) = config.get(&k) {
            let t = v.trim();
            if !t.is_empty() {
                return matches!(t.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
            }
        }
    }
    false
}

#[derive(Deserialize)]
struct ActivitySummaryQuery {
    #[serde(default = "default_one_day")]
    days: i64,
}

fn default_one_day() -> i64 {
    1
}

/// Port of `app/routers/activity.py:api_activity_summary` (`GET /api/activity/summary`).
async fn get_activity_summary(
    State(state): State<ActivityLayersState>,
    Query(q): Query<ActivitySummaryQuery>,
) -> Response {
    if !matches!(q.days, 1 | 7 | 30) {
        return error_json(StatusCode::BAD_REQUEST, "days must be 1, 7 or 30");
    }
    let now_dt = now_utc(state.fixed_now);
    let now = now_dt.timestamp();
    let since = now - q.days * 86400;
    let since_hour = since - (since % 3600);
    let config = state.store.get_all_config().unwrap_or_default();

    let mut workers: Vec<_> = state
        .store
        .list_workers()
        .unwrap_or_default()
        .into_iter()
        .filter(|w| !is_phone_system_info(Some(&parse_info(&w.system_info_json))))
        .collect();
    workers.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });

    let alert_cutoff = (now_dt - Duration::days(1))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let (mut latest_map, series_map, dims_map, last_windows, alert_counts) =
        state.store.with_connection(|conn| {
            let mut latest_map: BTreeMap<i64, Vec<Value>> = BTreeMap::new();
            let mut last_windows: BTreeMap<i64, i64> = BTreeMap::new();
            if let Ok(mut stmt) = conn.prepare(
                "SELECT worker_id, MAX(window_end) FROM activity_samples GROUP BY worker_id",
            ) && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            {
                for (wid, we) in rows.flatten() {
                    last_windows.insert(wid, we);
                }
            }
            if let Ok(mut stmt) = conn.prepare(
                "SELECT s.worker_id, s.container, s.window_end, s.status, s.reason, s.members, \
                 s.network_mode, s.listen_ports, s.est_max, s.remotes_total, s.truncated, \
                 s.opens, s.attempt_fails \
                 FROM activity_samples s \
                 INNER JOIN (SELECT worker_id, container, MAX(window_end) AS mx \
                             FROM activity_samples WHERE window_end >= ?1 GROUP BY worker_id, container) m \
                 ON s.worker_id = m.worker_id AND s.container = m.container AND s.window_end = m.mx \
                 ORDER BY s.container",
            ) && let Ok(rows) = stmt.query_map(params![since], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    json!({
                        "container": r.get::<_, String>(1)?,
                        "last_window": r.get::<_, i64>(2)?,
                        "status": r.get::<_, String>(3)?,
                        "reason": r.get::<_, String>(4)?,
                        "members": serde_json::from_str::<Value>(&r.get::<_, String>(5)?).unwrap_or_else(|_| json!([])),
                        "network_mode": r.get::<_, String>(6)?,
                        "listen_ports": serde_json::from_str::<Value>(&r.get::<_, String>(7)?).unwrap_or_else(|_| json!([])),
                        "est_max": r.get::<_, Option<i64>>(8)?,
                        "remotes_total": r.get::<_, Option<i64>>(9)?,
                        "truncated": r.get::<_, i64>(10)? != 0,
                        "opens_last": r.get::<_, Option<i64>>(11)?,
                        "attempt_fails_last": r.get::<_, Option<i64>>(12)?,
                    }),
                ))
            }) {
                for (wid, row) in rows.flatten() {
                    latest_map.entry(wid).or_default().push(row);
                }
            }

            let mut series_map: BTreeMap<(i64, String), Vec<Value>> = BTreeMap::new();
            if let Ok(mut stmt) = conn.prepare(
                "SELECT worker_id, container, window_end, opens, attempt_fails, est_max \
                 FROM activity_samples WHERE window_end >= ?1 ORDER BY window_end",
            ) && let Ok(rows) = stmt.query_map(params![since], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    json!([
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ]),
                ))
            }) {
                for (wid, cname, pt) in rows.flatten() {
                    series_map.entry((wid, cname)).or_default().push(pt);
                }
            }

            let mut dims_map: BTreeMap<(i64, String, String), BTreeMap<String, i64>> =
                BTreeMap::new();
            if let Ok(mut stmt) = conn.prepare(
                "SELECT worker_id, container, dim, value, SUM(sightings) \
                 FROM activity_hourly WHERE hour >= ?1 GROUP BY worker_id, container, dim, value",
            ) && let Ok(rows) = stmt.query_map(params![since_hour], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            }) {
                for (wid, cname, dim, val, cnt) in rows.flatten() {
                    *dims_map
                        .entry((wid, cname, dim))
                        .or_default()
                        .entry(val)
                        .or_insert(0) += cnt;
                }
            }

            let mut alert_counts: BTreeMap<String, i64> = BTreeMap::new();
            if let Ok(mut stmt) = conn.prepare(
                "SELECT subject FROM alerts WHERE kind LIKE 'activity_%' AND created_at >= ?1 LIMIT 500",
            ) && let Ok(rows) = stmt.query_map(params![alert_cutoff], |r| r.get::<_, String>(0))
            {
                for subj in rows.flatten() {
                    *alert_counts.entry(subj).or_insert(0) += 1;
                }
            }

            (latest_map, series_map, dims_map, last_windows, alert_counts)
        });

    let top_n = |wid: i64, cname: &str, dim: &str, limit: usize| -> Vec<Value> {
        let mut items: Vec<(String, i64)> = dims_map
            .get(&(wid, cname.to_owned(), dim.to_owned()))
            .map(|m| m.iter().map(|(k, v)| (k.clone(), *v)).collect())
            .unwrap_or_default();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        items
            .into_iter()
            .take(limit)
            .map(|(v, n)| json!([v, n]))
            .collect()
    };

    let mut out_workers = Vec::with_capacity(workers.len());
    for w in workers {
        let info = parse_info(&w.system_info_json);
        let cid = if w.client_id.is_empty() {
            w.id.to_string()
        } else {
            w.client_id.clone()
        };
        let mut containers = Vec::new();
        for mut row in latest_map.remove(&w.id).unwrap_or_default() {
            let cname = row["container"].as_str().unwrap_or("").to_owned();
            let prefix = format!("{cid}:{cname}");
            let alerts: i64 = alert_counts
                .iter()
                .filter(|(s, _)| *s == &prefix || s.starts_with(&format!("{prefix}:")))
                .map(|(_, n)| *n)
                .sum();
            let classes: Map<String, Value> = dims_map
                .get(&(w.id, cname.clone(), "oclass".to_owned()))
                .map(|m| m.iter().map(|(k, v)| (k.clone(), json!(v))).collect())
                .unwrap_or_default();
            let dirs: Map<String, Value> = dims_map
                .get(&(w.id, cname.clone(), "dir".to_owned()))
                .map(|m| m.iter().map(|(k, v)| (k.clone(), json!(v))).collect())
                .unwrap_or_default();
            if let Some(obj) = row.as_object_mut() {
                obj.insert(
                    "series".to_owned(),
                    json!(
                        series_map
                            .get(&(w.id, cname.clone()))
                            .cloned()
                            .unwrap_or_default()
                    ),
                );
                obj.insert(
                    "top_ports".to_owned(),
                    json!(top_n(w.id, &cname, "port", 5)),
                );
                obj.insert("top_asn".to_owned(), json!(top_n(w.id, &cname, "asn", 5)));
                obj.insert("top_cc".to_owned(), json!(top_n(w.id, &cname, "cc", 5)));
                obj.insert("classes".to_owned(), Value::Object(classes));
                obj.insert("dirs".to_owned(), Value::Object(dirs));
                obj.insert("alerts".to_owned(), json!(alerts));
            }
            containers.push(row);
        }
        out_workers.push(json!({
            "worker_id": w.id,
            "name": if w.name.is_empty() { format!("worker {}", w.id) } else { w.name },
            "status": w.status,
            "enabled": activity_enabled(&config, w.id, Some(w.client_id.as_str())),
            "supported": features_set(&info).contains("activity"),
            "last_window": last_windows.get(&w.id).copied(),
            "round": Value::Null,
            "containers": containers,
        }));
    }

    (
        StatusCode::OK,
        Json(json!({
            "days": q.days,
            "now": now,
            "workers": out_workers,
            "asn": { "loaded": false, "entries": 0, "updated_at": Value::Null },
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct ActivityContainerQuery {
    #[serde(default)]
    worker_id: i64,
    #[serde(default)]
    container: String,
    #[serde(default = "default_one_day")]
    days: i64,
}

/// Port of `app/routers/activity.py:api_activity_container` (`GET /api/activity/container`).
async fn get_activity_container(
    State(state): State<ActivityLayersState>,
    Query(q): Query<ActivityContainerQuery>,
) -> Response {
    if q.container.is_empty() {
        return error_json(StatusCode::BAD_REQUEST, "container is required");
    }
    if !matches!(q.days, 1 | 7 | 30) {
        return error_json(StatusCode::BAD_REQUEST, "days must be 1, 7 or 30");
    }
    let worker = state
        .store
        .list_workers()
        .unwrap_or_default()
        .into_iter()
        .find(|w| {
            w.id == q.worker_id && !is_phone_system_info(Some(&parse_info(&w.system_info_json)))
        });
    let Some(w) = worker else {
        return error_json(StatusCode::NOT_FOUND, "Worker not found");
    };
    let now = now_utc(state.fixed_now).timestamp();
    let since = now - q.days * 86400;
    let since_hour = since - (since % 3600);

    let (series, dims, raw) = state.store.with_connection(|conn| {
        let mut series = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT window_end, opens, attempt_fails, est_max FROM activity_samples \
             WHERE worker_id = ?1 AND container = ?2 AND window_end >= ?3 ORDER BY window_end",
        ) && let Ok(rows) = stmt.query_map(params![q.worker_id, q.container, since], |r| {
            Ok(json!([
                r.get::<_, i64>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ]))
        }) {
            for r in rows.flatten() {
                series.push(r);
            }
        }

        let mut dim_totals: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT dim, value, SUM(sightings) FROM activity_hourly \
             WHERE worker_id = ?1 AND container = ?2 AND hour >= ?3 GROUP BY dim, value",
        ) && let Ok(rows) = stmt.query_map(params![q.worker_id, q.container, since_hour], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        }) {
            for (d, v, n) in rows.flatten() {
                *dim_totals.entry(d).or_default().entry(v).or_insert(0) += n;
            }
        }
        let mut dims = Map::new();
        for (dim, vals) in dim_totals {
            let mut items: Vec<(String, i64)> = vals.into_iter().collect();
            items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            dims.insert(
                dim,
                Value::Array(
                    items
                        .into_iter()
                        .take(50)
                        .map(|(v, n)| json!([v, n]))
                        .collect(),
                ),
            );
        }

        let mut raw = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT window_end, dir, proto, ip, port, class, asn, cc, seen \
             FROM activity_dest_raw WHERE worker_id = ?1 AND container = ?2 \
             ORDER BY window_end DESC LIMIT 500",
        ) && let Ok(rows) = stmt.query_map(params![q.worker_id, q.container], |r| {
            Ok(json!({
                "window_end": r.get::<_, i64>(0)?,
                "dir": r.get::<_, String>(1)?,
                "proto": r.get::<_, String>(2)?,
                "ip": r.get::<_, String>(3)?,
                "port": r.get::<_, i64>(4)?,
                "class": r.get::<_, String>(5)?,
                "asn": r.get::<_, String>(6)?,
                "cc": r.get::<_, String>(7)?,
                "seen": r.get::<_, i64>(8)?,
            }))
        }) {
            for r in rows.flatten() {
                raw.push(r);
            }
        }
        (series, Value::Object(dims), raw)
    });

    (
        StatusCode::OK,
        Json(json!({
            "worker_id": q.worker_id,
            "name": w.name,
            "container": q.container,
            "days": q.days,
            "series": series,
            "dims": dims,
            "raw": raw,
            "raw_hours": ACTIVITY_RAW_HOURS,
        })),
    )
        .into_response()
}

fn runtime_config_key(wid: i64, client_id: Option<&str>) -> String {
    let key = client_id
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| wid.to_string());
    format!("worker_{key}_runtime_choice")
}

#[derive(Default)]
struct StoredChoices {
    default: Option<String>,
    earners: BTreeMap<String, Option<String>>,
}

fn load_choices(store: &ServerStore, wid: i64, client_id: Option<&str>) -> StoredChoices {
    let raw = store
        .get_config(&runtime_config_key(wid, client_id))
        .ok()
        .flatten()
        .unwrap_or_default();
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) else {
        return StoredChoices::default();
    };
    let default = obj
        .get("default")
        .and_then(Value::as_str)
        .filter(|s| CHOICES.contains(s))
        .map(str::to_owned);
    let mut earners = BTreeMap::new();
    if let Some(map) = obj.get("earners").and_then(Value::as_object) {
        for (k, v) in map {
            match v {
                Value::Null => {
                    earners.insert(k.clone(), None);
                }
                Value::String(s) if CHOICES.contains(&s.as_str()) => {
                    earners.insert(k.clone(), Some(s.clone()));
                }
                _ => {}
            }
        }
    }
    StoredChoices { default, earners }
}

fn save_choices(
    store: &ServerStore,
    wid: i64,
    client_id: Option<&str>,
    data: &StoredChoices,
) -> Result<(), String> {
    let earners_val: Map<String, Value> = data
        .earners
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let payload = json!({
        "default": data.default,
        "earners": Value::Object(earners_val),
    })
    .to_string();
    store
        .set_config(&runtime_config_key(wid, client_id), &payload)
        .map_err(|e| e.to_string())
}

fn runtime_kind(runtime: Option<&str>, report: Option<&Value>) -> Option<&'static str> {
    let rt = runtime?.trim();
    if rt.is_empty() {
        return None;
    }
    if let Some(runtimes) = report
        .and_then(|r| r.get("runtimes"))
        .and_then(Value::as_array)
    {
        for f in runtimes {
            if f.get("name").and_then(Value::as_str) == Some(rt) {
                return Some(
                    if f.get("gvisor").and_then(Value::as_bool).unwrap_or(false) {
                        "gvisor"
                    } else {
                        "runc"
                    },
                );
            }
        }
    }
    Some(if rt.starts_with("runsc") {
        "gvisor"
    } else {
        "runc"
    })
}

fn gvisor_ready(report: Option<&Value>, net_raw: bool) -> bool {
    let Some(runtimes) = report
        .and_then(|r| r.get("runtimes"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    let allowed: Option<BTreeSet<&str>> = report
        .and_then(|r| r.get("proxy_runtimes"))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect());
    runtimes.iter().any(|f| {
        let gv = f.get("gvisor").and_then(Value::as_bool).unwrap_or(false);
        let hn = f.get("hostnet").and_then(Value::as_bool).unwrap_or(false);
        let nr = f.get("net_raw").and_then(Value::as_bool).unwrap_or(false);
        let name = f.get("name").and_then(Value::as_str).unwrap_or("");
        gv && hn && (nr || !net_raw) && allowed.as_ref().is_none_or(|set| set.contains(name))
    })
}

fn gvisor_state(info: &Value) -> Value {
    let report = info.get("layers").filter(|v| v.is_object());
    let os_name = info.get("os").and_then(Value::as_str).unwrap_or("");
    if os_name.to_ascii_lowercase().contains("unraid") {
        return json!({ "state": "unsupported", "why": "gVisor is not supported on Unraid." });
    }
    if !os_name.is_empty() && !os_name.to_ascii_lowercase().starts_with("linux") {
        return json!({ "state": "unsupported", "why": "gVisor is only available on Linux." });
    }
    if report.is_none() || !features_set(info).contains("runtime_choice") {
        return json!({ "state": "unknown", "why": "Update this worker to manage security layers." });
    }
    if report
        .and_then(|r| r.get("runtimes"))
        .is_none_or(Value::is_null)
    {
        return json!({ "state": "unknown", "why": "Worker could not reach Docker." });
    }
    if gvisor_ready(report, false) {
        return json!({ "state": "installed", "why": "" });
    }
    json!({ "state": "missing", "why": "gVisor is not installed on this host." })
}

fn locked_reason(slug: &str, info: &Value, choice: &str) -> Option<String> {
    let cat = live_routes::load_catalog();
    let svc_data = if slug.is_empty() {
        None
    } else {
        cat.get(slug).map(|s| s.data())
    };
    if let Some(data) = svc_data
        && let Some(req_rt) = data
            .get("docker")
            .and_then(|d| d.get("runtime"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let req_kind = if req_rt.starts_with("runsc") {
            "gvisor"
        } else {
            "runc"
        };
        if req_kind != choice {
            let name = data.get("name").and_then(Value::as_str).unwrap_or(slug);
            return Some(format!("{name} requires runtime '{req_rt}'."));
        }
    }
    let state = gvisor_state(info);
    let st = state["state"].as_str().unwrap_or("unknown");
    if matches!(st, "unknown" | "unsupported") {
        return Some(state["why"].as_str().unwrap_or("Unsupported").to_owned());
    }
    if choice == "gvisor" && st != "installed" {
        return Some("Install gVisor on this host first.".to_owned());
    }
    if choice == "gvisor" && !slug.is_empty() {
        let needs_net_raw = svc_data
            .and_then(|d| d.get("docker"))
            .and_then(|d| d.get("cap_add"))
            .and_then(Value::as_array)
            .is_some_and(|caps| {
                caps.iter().any(|c| {
                    c.as_str().is_some_and(|s| {
                        s.to_ascii_uppercase().trim_start_matches("CAP_") == "NET_RAW"
                    })
                })
            });
        if needs_net_raw && !gvisor_ready(info.get("layers"), true) {
            let name = svc_data
                .and_then(|d| d.get("name").and_then(Value::as_str))
                .unwrap_or(slug);
            return Some(format!(
                "{name} needs NET_RAW, which is not enabled on this host's gVisor runtime."
            ));
        }
    }
    None
}

fn container_fence(container: &Value, info: &Value) -> Option<bool> {
    let network = container.get("network").and_then(Value::as_str)?;
    let iso = info.get("isolation").and_then(Value::as_object)?;
    let mode = iso.get("mode").and_then(Value::as_str)?;
    if network == FENCE_NETWORK {
        if mode != "on" {
            return Some(false);
        }
        let fstate = iso
            .get("fence")
            .and_then(|f| f.get("state"))
            .and_then(Value::as_str);
        return match fstate {
            Some("applied") => Some(true),
            None | Some("n/a") => None,
            _ => Some(false),
        };
    }
    Some(mode == "operator" && iso.get("network").and_then(Value::as_str) == Some(network))
}

fn secure_vm_view(info: &Value, now_f64: f64) -> Value {
    if !is_secure_vm(info) {
        return Value::Null;
    }
    let block = &info["secure_vm"];
    let host = block.get("host").and_then(Value::as_str).unwrap_or("");
    let fence = block.get("fence").filter(|v| v.is_object());
    let mut state = "unknown";
    let mut reason = "";
    if let Some(f) = fence {
        reason = f.get("reason").and_then(Value::as_str).unwrap_or("");
        match f.get("state").and_then(Value::as_str) {
            Some("failed") => state = "failed",
            Some("ok") => {
                if let Some(checked) = f.get("checked_at").and_then(Value::as_f64) {
                    let age = now_f64 - checked;
                    if age >= 0.0 {
                        state = if age <= VM_FENCE_STALE { "ok" } else { "stale" };
                    }
                }
            }
            _ => {}
        }
    }
    json!({
        "host": host,
        "state": state,
        "reason": &reason[..reason.len().min(200)],
    })
}

fn worker_layers_view(
    containers_raw: &str,
    info: &Value,
    stored: &StoredChoices,
    now_f64: f64,
) -> Value {
    let cat = live_routes::load_catalog();
    let report = info.get("layers").filter(|v| v.is_object());
    let vm = secure_vm_view(info, now_f64);
    let vm_bool = match vm.get("state").and_then(Value::as_str) {
        Some("ok") => Some(true),
        Some("failed") => Some(false),
        _ => None,
    };
    let mut earners = Vec::new();
    let mut seen = BTreeSet::new();
    for c in parse_containers(containers_raw) {
        let slug = c.get("slug").and_then(Value::as_str).unwrap_or("");
        if slug.is_empty()
            || !seen.insert(slug.to_owned())
            || c.get("deployed_by").and_then(Value::as_str) == Some("external")
        {
            continue;
        }
        let rt_name = c.get("runtime").and_then(Value::as_str);
        let rt_kind = runtime_kind(rt_name, report);
        let choice = stored.earners.get(slug).and_then(|o| o.as_deref());
        let other = if choice.or(rt_kind).unwrap_or("runc") == "runc" {
            "gvisor"
        } else {
            "runc"
        };
        let service = cat
            .get(slug)
            .and_then(|s| s.data().get("name").and_then(Value::as_str))
            .unwrap_or(slug);
        earners.push(json!({
            "slug": slug,
            "service": service,
            "status": c.get("status").cloned().unwrap_or(Value::Null),
            "runtime": rt_kind,
            "runtime_name": rt_name,
            "fence": container_fence(&c, info),
            "vm": if vm.is_null() { Value::Null } else { json!(vm_bool) },
            "choice": choice,
            "locked": locked_reason(slug, info, other),
        }));
    }
    let state = gvisor_state(info);
    let default_locks = json!({
        "runc": if stored.default.as_deref() == Some("runc") { None } else { locked_reason("", info, "runc") },
        "gvisor": if stored.default.as_deref() == Some("gvisor") { None } else { locked_reason("", info, "gvisor") },
    });
    json!({
        "known": report.is_some(),
        "gvisor": state,
        "check": report.and_then(|r| r.get("gvisor_check")).cloned().unwrap_or(Value::Null),
        "can_check": features_set(info).contains("gvisor_check"),
        "kvm": report.and_then(|r| r.get("kvm")).cloned().unwrap_or(Value::Null),
        "secure_vm": vm,
        "pins": report.and_then(|r| r.get("pins")).cloned().unwrap_or(Value::Null),
        "default": stored.default,
        "default_locks": default_locks,
        "earners": earners,
    })
}

/// Port of `app/routers/layers.py:api_layers` (`GET /api/layers`).
async fn get_layers(State(state): State<ActivityLayersState>) -> Response {
    let now_f64 = now_utc(state.fixed_now).timestamp() as f64;
    let mut views = Map::new();
    for w in state.store.list_workers().unwrap_or_default() {
        let info = parse_info(&w.system_info_json);
        if is_phone_system_info(Some(&info)) || is_desktop_info(&info) {
            continue;
        }
        let stored = load_choices(&state.store, w.id, Some(w.client_id.as_str()));
        views.insert(
            w.id.to_string(),
            worker_layers_view(&w.containers_json, &info, &stored, now_f64),
        );
    }
    let commands = json!({
        "error": "Pinned helper commands are only shown on tagged release builds."
    });
    (
        StatusCode::OK,
        Json(json!({ "workers": Value::Object(views), "commands": commands })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct RuntimeChoiceBody {
    #[serde(default)]
    slug: Option<String>,
    choice: Option<String>,
}

/// Port of `app/routers/layers.py:api_runtime_choice` (`POST /api/workers/{worker_id}/runtime-choice`).
async fn post_runtime_choice(
    State(state): State<ActivityLayersState>,
    Path(worker_id): Path<i64>,
    Json(body): Json<RuntimeChoiceBody>,
) -> Response {
    if let Some(ref c) = body.choice
        && !CHOICES.contains(&c.as_str())
    {
        return error_json(
            StatusCode::BAD_REQUEST,
            "choice takes one of runc, gvisor, or null",
        );
    }
    let worker = state
        .store
        .list_workers()
        .unwrap_or_default()
        .into_iter()
        .find(|w| {
            w.id == worker_id && {
                let info = parse_info(&w.system_info_json);
                !is_phone_system_info(Some(&info)) && !is_desktop_info(&info)
            }
        });
    let Some(w) = worker else {
        return error_json(StatusCode::NOT_FOUND, "Worker not found");
    };
    let info = parse_info(&w.system_info_json);
    if let Some(ref slug) = body.slug {
        let cat = live_routes::load_catalog();
        if cat.get(slug).is_none() && load_custom_service(&state.store, slug).is_none() {
            return error_json(
                StatusCode::NOT_FOUND,
                &format!("Service '{slug}' not found"),
            );
        }
    }
    if let Some(ref choice) = body.choice
        && let Some(why) = locked_reason(body.slug.as_deref().unwrap_or(""), &info, choice)
    {
        return error_json(StatusCode::CONFLICT, &why);
    }

    let mut stored = load_choices(&state.store, w.id, Some(w.client_id.as_str()));
    let report = info.get("layers").filter(|v| v.is_object());
    if let Some(slug) = body.slug {
        stored.earners.insert(slug, body.choice);
    } else {
        for c in parse_containers(&w.containers_json) {
            if c.get("deployed_by").and_then(Value::as_str) == Some("external") {
                continue;
            }
            if let Some(slug) = c.get("slug").and_then(Value::as_str)
                && !slug.is_empty()
                && !stored.earners.contains_key(slug)
            {
                let rk = runtime_kind(c.get("runtime").and_then(Value::as_str), report)
                    .map(str::to_owned);
                stored.earners.insert(slug.to_owned(), rk);
            }
        }
        stored.default = body.choice;
    }
    if let Err(e) = save_choices(&state.store, w.id, Some(w.client_id.as_str()), &stored) {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    let now_f64 = now_utc(state.fixed_now).timestamp() as f64;
    (
        StatusCode::OK,
        Json(worker_layers_view(
            &w.containers_json,
            &info,
            &stored,
            now_f64,
        )),
    )
        .into_response()
}

#[derive(Deserialize)]
struct SecureVmQuery {
    #[serde(default)]
    ui_url: String,
}

fn is_private_or_loopback_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".local") || h.ends_with(".internal") || h.ends_with(".lan")
    {
        return true;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || (v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
            }
            IpAddr::V6(v6) => v6.is_loopback(),
        };
    }
    false
}

/// Port of `app/routers/secure_vm.py:api_secure_vm_commands` (`GET /api/workers/{worker_id}/secure-vm/commands`).
async fn get_secure_vm_commands(
    State(state): State<ActivityLayersState>,
    Path(worker_id): Path<i64>,
    Query(q): Query<SecureVmQuery>,
) -> Response {
    let workers = state.store.list_workers().unwrap_or_default();
    let Some(host) = workers.iter().find(|w| w.id == worker_id) else {
        return error_json(StatusCode::NOT_FOUND, "Worker not found");
    };
    let info = parse_info(&host.system_info_json);
    if is_phone_system_info(Some(&info)) || is_desktop_info(&info) || is_secure_vm(&info) {
        return error_json(
            StatusCode::BAD_REQUEST,
            "This worker cannot host a Secure VM.",
        );
    }
    let same_name = workers
        .iter()
        .filter(|w| w.name == host.name && !is_secure_vm(&parse_info(&w.system_info_json)))
        .count();
    if same_name > 1 {
        return error_json(
            StatusCode::CONFLICT,
            &format!(
                "Two workers are called {}. Rename one, so that a Secure VM can tell which computer is its host.",
                host.name
            ),
        );
    }
    let has_vm = workers.iter().any(|w| {
        let vi = parse_info(&w.system_info_json);
        is_secure_vm(&vi)
            && vi
                .get("secure_vm")
                .and_then(|sv| sv.get("host"))
                .and_then(Value::as_str)
                == Some(host.name.as_str())
    });

    if !has_vm {
        let raw = q.ui_url.trim();
        if raw.is_empty() || raw.len() > 300 || raw.chars().any(char::is_whitespace) {
            return error_json(
                StatusCode::BAD_REQUEST,
                "Enter a valid http:// or https:// UI URL.",
            );
        }
        let Ok(parsed) = Url::parse(raw) else {
            return error_json(
                StatusCode::BAD_REQUEST,
                "Enter a valid http:// or https:// UI URL.",
            );
        };
        if !matches!(parsed.scheme(), "http" | "https")
            || parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.port() == Some(0)
        {
            return error_json(
                StatusCode::BAD_REQUEST,
                "Enter a valid http:// or https:// UI URL.",
            );
        }
        let host_str = parsed.host_str().unwrap_or("");
        if host_str.contains(':') {
            return error_json(
                StatusCode::BAD_REQUEST,
                "The Secure VM installer requires an IPv4 address or hostname, not an IPv6 literal.",
            );
        }
        if parsed.scheme() == "http" && !is_private_or_loopback_host(host_str) {
            return error_json(
                StatusCode::BAD_REQUEST,
                "Plain HTTP is only allowed for private or loopback addresses; use HTTPS for public hosts.",
            );
        }
    }

    let valid_host_name = !host.name.is_empty()
        && host.name.len() <= 64
        && host
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b' ' | b'-'));
    if !has_vm && !valid_host_name {
        return (
            StatusCode::OK,
            Json(json!({ "error": format!("Host worker name '{}' is not valid for --host-worker.", host.name) })),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "error": "Pinned helper commands are only shown on tagged release builds."
        })),
    )
        .into_response()
}

pub fn routes(store: Arc<ServerStore>, fixed_now: Option<DateTime<Utc>>) -> Router {
    Router::new()
        .route("/api/activity/summary", get(get_activity_summary))
        .route("/api/activity/container", get(get_activity_container))
        .route("/api/layers", get(get_layers))
        .route(
            "/api/workers/{worker_id}/runtime-choice",
            post(post_runtime_choice),
        )
        .route(
            "/api/workers/{worker_id}/secure-vm/commands",
            get(get_secure_vm_commands),
        )
        .with_state(ActivityLayersState { store, fixed_now })
}
