//! Live `ServerStore`-backed status and deploy device-names preview routes.
//!
//! - `GET /api/status` (`app/main.py:5319-5324`, `_parse_worker_containers`)
//! - `POST /api/deploy/{slug}/device-names` (`app/main.py:6385-6432`)
use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_store_server::{ServerStore, WorkerRow};
use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value, json};

use crate::{
    custom_services_routes::{as_service, load_custom_service},
    live_routes,
    s6a_support::{
        Tr, check_field, detail, get_or, internal_error, is_android, is_desktop, list_workers,
        model_body, parse_json_list, py_display, py_str, query_int, reword, routed_entries,
        system_info, truthy, validation, worker_apps,
    },
};

#[derive(Clone)]
struct StatusState {
    store: Arc<ServerStore>,
}

/// `layers_ui.fence(container, info)`.
fn layer_fence(c: &Value, info: &Value) -> Value {
    let Some(network) = c.get("network").filter(|n| !n.is_null()) else {
        return Value::Null;
    };
    let iso = info
        .get("isolation")
        .filter(|i| i.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mode = iso.get("mode").filter(|m| !m.is_null());
    let Some(mode) = mode else {
        return Value::Null;
    };
    if network == "cashpilot-isolated" {
        if mode != "on" {
            return json!(false);
        }
        let state = iso
            .get("fence")
            .filter(|f| f.is_object())
            .and_then(|f| f.get("state"))
            .filter(|s| !s.is_null());
        return match state {
            Some(s) if s == "applied" => json!(true),
            None => Value::Null,
            Some(s) if s == "n/a" => Value::Null,
            Some(_) => json!(false),
        };
    }
    json!(mode == "operator" && Some(network) == iso.get("network"))
}

/// `layers_ui.kind(runtime, report)`.
fn layer_kind(runtime: Option<&Value>, report: Option<&Value>) -> Value {
    let Some(runtime) = runtime.and_then(Value::as_str).filter(|r| !r.is_empty()) else {
        return Value::Null;
    };
    let facts = report
        .filter(|r| r.is_object())
        .and_then(|r| r.get("runtimes"))
        .and_then(Value::as_array);
    for fact in facts.into_iter().flatten().filter(|f| f.is_object()) {
        if fact.get("name").and_then(Value::as_str) == Some(runtime) {
            return json!(if truthy(fact.get("gvisor")) {
                "gvisor"
            } else {
                "runc"
            });
        }
    }
    json!(if runtime.starts_with("runsc") {
        "gvisor"
    } else {
        "runc"
    })
}

/// `_android_app_status(running)`.
fn android_status(running: Option<&Value>) -> &'static str {
    match running {
        None | Some(Value::Null) => "unknown",
        r if truthy(r) => "running",
        _ => "stopped",
    }
}

/// Port of `app/main.py:_parse_worker_containers` over every online worker,
/// in 3.x's `list_workers()` order (by name).
pub(crate) fn all_worker_containers(
    store: &ServerStore,
    tr: Tr,
) -> Result<Vec<Value>, rusqlite::Error> {
    let workers = list_workers(store)?;
    let apps = worker_apps(store)?;
    Ok(parse_worker_containers(&workers, &apps, tr))
}

fn parse_worker_containers(
    workers: &[WorkerRow],
    apps: &BTreeMap<i64, String>,
    tr: Tr,
) -> Vec<Value> {
    let mut result = Vec::new();
    for w in workers {
        if w.status != "online" {
            continue;
        }
        let info = system_info(w);
        let has_docker = get_or(&info, "docker_available", json!(false));
        let android = is_android(&info);
        let desktop = is_desktop(&info);
        let can_command = if desktop {
            !w.url.is_empty()
        } else {
            truthy(Some(&has_docker))
        };
        let report_only = desktop && !can_command;
        let node = w.name.clone();
        let arch = get_or(&info, "arch", Value::Null);

        if !android {
            for c in parse_json_list(&w.containers_json) {
                if !c.is_object() {
                    continue;
                }
                let Some(slug) = c
                    .get("slug")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                let iso_mode = info
                    .get("isolation")
                    .filter(|i| i.is_object())
                    .and_then(|i| i.get("mode"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let deployed_by = match c.get("deployed_by") {
                    v if truthy(v) => v.cloned().unwrap_or(Value::Null),
                    _ => json!(node),
                };
                let instance = match c.get("instance") {
                    v if truthy(v) => v.cloned().unwrap_or(Value::Null),
                    _ => json!(1),
                };
                result.push(json!({
                    "slug": slug,
                    "name": get_or(&c, "name", json!(slug)),
                    "status": get_or(&c, "status", json!("unknown")),
                    "image": get_or(&c, "image", json!("")),
                    "cpu_percent": get_or(&c, "cpu_percent", json!(0)),
                    "memory_mb": get_or(&c, "memory_mb", json!(0)),
                    "net_rx_bytes": get_or(&c, "net_rx_bytes", Value::Null),
                    "net_tx_bytes": get_or(&c, "net_tx_bytes", Value::Null),
                    "category": "",
                    "deployed_by": deployed_by,
                    "instance": instance,
                    "advertised_address": get_or(&c, "advertised_address", Value::Null),
                    "finished_at": get_or(&c, "finished_at", Value::Null),
                    "exit_code": get_or(&c, "exit_code", Value::Null),
                    "restart_policy": get_or(&c, "restart_policy", Value::Null),
                    "fatal": get_or(&c, "fatal", Value::Null),
                    "fatal_at": get_or(&c, "fatal_at", Value::Null),
                    "held": reword(tr, c.get("held"), c.get("held_reason")),
                    "shape": get_or(&c, "shape", Value::Null),
                    "_arch": arch,
                    "_layers": {
                        "fence": layer_fence(&c, &info),
                        "runtime": layer_kind(c.get("runtime"), info.get("layers")),
                    },
                    "_isolation_mode": iso_mode,
                    "_node": node,
                    "_worker_id": w.id,
                    "_has_docker": has_docker,
                    "_can_command": can_command,
                    "_desktop_report_only": report_only,
                    "_is_android": false,
                }));
            }
            for e in routed_entries(&info) {
                let Some(rslug) = e
                    .get("slug")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                let name = match py_str(e.get("name")) {
                    n if n.is_empty() => py_display(&get_or(&e, "slug", Value::Null)),
                    n => n,
                };
                let status = match py_str(e.get("status")) {
                    s if s.is_empty() => "unknown".to_owned(),
                    s => s,
                };
                result.push(json!({
                    "slug": rslug,
                    "name": name,
                    "status": status,
                    "image": py_str(e.get("image")),
                    "cpu_percent": get_or(&e, "cpu_percent", Value::Null),
                    "memory_mb": get_or(&e, "memory_mb", Value::Null),
                    "net_rx_bytes": get_or(&e, "net_rx_bytes", Value::Null),
                    "net_tx_bytes": get_or(&e, "net_tx_bytes", Value::Null),
                    "category": "",
                    "deployed_by": node,
                    "instance": 1,
                    "route": {
                        "proxy_id": get_or(&e, "proxy_id", Value::Null),
                        "exit_ip": get_or(&e, "exit_ip", Value::Null),
                        "exit_country": get_or(&e, "exit_country", Value::Null),
                        "tunnel_status": get_or(&e, "tunnel_status", Value::Null),
                        "held": get_or(&e, "held", Value::Null),
                    },
                    "_arch": arch,
                    "_node": node,
                    "_worker_id": w.id,
                    "_has_docker": has_docker,
                    "_can_command": can_command,
                    "_desktop_report_only": report_only,
                    "_is_android": false,
                }));
            }
        } else {
            let raw = apps.get(&w.id).map_or("[]", String::as_str);
            for a in parse_json_list(raw) {
                if !a.is_object() {
                    continue;
                }
                let Some(slug) = a
                    .get("slug")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                result.push(json!({
                    "slug": slug,
                    "name": slug,
                    "status": android_status(a.get("running")),
                    "image": "",
                    "cpu_percent": 0,
                    "memory_mb": 0,
                    "category": "",
                    "deployed_by": node,
                    "_node": node,
                    "_worker_id": w.id,
                    "_has_docker": false,
                    "_is_android": true,
                    "_net_tx_24h": get_or(&a, "net_tx_24h", json!(0)),
                    "_net_rx_24h": get_or(&a, "net_rx_24h", json!(0)),
                }));
            }
        }
    }
    result
}

/// Port of `app/main.py:api_status` (`GET /api/status`).
async fn get_status(State(state): State<StatusState>, tr: Tr) -> Response {
    match all_worker_containers(&state.store, tr) {
        Ok(rows) => (StatusCode::OK, Json(Value::Array(rows))).into_response(),
        Err(_) => internal_error(),
    }
}

/// `_resolve_worker_id`: the one online Docker worker with a command URL.
fn resolve_worker_id(store: &ServerStore, requested: Option<i64>, tr: Tr) -> Result<i64, Response> {
    if let Some(id) = requested {
        return Ok(id);
    }
    let workers = list_workers(store).map_err(|_| internal_error())?;
    let online: Vec<i64> = workers
        .iter()
        .filter(|w| w.status == "online" && !w.url.is_empty() && !is_desktop(&system_info(w)))
        .map(|w| w.id)
        .collect();
    match online.as_slice() {
        [one] => Ok(*one),
        [] => Err(detail(
            StatusCode::SERVICE_UNAVAILABLE,
            tr.s("api.no_workers_online_can_receive"),
        )),
        _ => Err(detail(
            StatusCode::BAD_REQUEST,
            tr.s("api.worker_id_required_multiple_workers"),
        )),
    }
}

/// `CASHPILOT_HOSTNAME_PREFIX`, as 3.x reads it at import.
fn hostname_prefix() -> String {
    std::env::var("CASHPILOT_HOSTNAME_PREFIX").unwrap_or_else(|_| "cashpilot".to_owned())
}

/// `device_name_suffix(client_id)`: 8 hex characters of a hash of the client id.
pub(crate) fn device_name_suffix(client_id: &str) -> String {
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        format!("cashpilot-device-name:{client_id}").as_bytes(),
    );
    hex::encode(digest.as_ref())[..8].to_owned()
}

/// `_device_hostname(worker, worker_id)`.
fn device_hostname(client_id: Option<&str>, worker_id: i64) -> String {
    let lowered = hostname_prefix().to_lowercase();
    let mut cleaned = String::new();
    let mut in_run = false;
    for ch in lowered.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' {
            cleaned.push(ch);
            in_run = false;
        } else if !in_run {
            cleaned.push('-');
            in_run = true;
        }
    }
    let cut: String = cleaned.trim_matches('-').chars().take(32).collect();
    let prefix = match cut.trim_matches('-') {
        "" => "cashpilot".to_owned(),
        p => p.to_owned(),
    };
    let identity = client_id
        .filter(|c| !c.is_empty())
        .map_or_else(|| format!("worker-id:{worker_id}"), str::to_owned);
    format!("{prefix}-{}", device_name_suffix(&identity))
}

/// `str(var.get(key, ""))`.
fn var_text(var: &Value, key: &str) -> String {
    py_display(&get_or(var, key, json!("")))
}

/// Port of `app/main.py:api_deploy_device_names`.
async fn post_deploy_device_names(
    State(state): State<StatusState>,
    Path(slug): Path<String>,
    RawQuery(query): RawQuery,
    tr: Tr,
    bytes: Bytes,
) -> Response {
    let store = &state.store;
    // FastAPI validates the query and the body together before the handler.
    let mut errors = Vec::new();
    let worker_param = match query_int(query.as_deref(), "worker_id", false) {
        Ok(v) => v,
        Err(_) => {
            errors.push(crate::s6a_support::issue(
                json!(["query", "worker_id"]),
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
                None,
            ));
            None
        }
    };
    let body = match model_body(&bytes, false) {
        Ok(b) => b,
        Err(resp) if errors.is_empty() => return resp,
        Err(_) => Map::new(),
    };
    for (name, kind) in [
        ("env", "dict[str,str]"),
        ("replace_existing", "strictbool"),
        ("expected_containers", "dict[str,str]?"),
        ("hostname", "str?"),
        ("instances", "int?"),
        ("image", "str?"),
        ("rename_devices", "bool"),
        ("step_up_password", "str?"),
        ("route", "int?"),
        ("route_acknowledged", "list[str]?"),
        ("allow_shared_identity", "bool"),
        ("wallet_seed", "object?"),
    ] {
        let key_loc = (name == "env").then_some("<environment key>");
        check_field(&body, name, kind, false, key_loc, &mut errors);
    }
    if !errors.is_empty() {
        return validation(errors);
    }
    let posted_env: BTreeMap<String, String> = body
        .get("env")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
                .collect()
        })
        .unwrap_or_default();
    let hostname = body
        .get("hostname")
        .and_then(Value::as_str)
        .filter(|h| !h.is_empty());

    let worker_id = match resolve_worker_id(store, worker_param, tr) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let svc = match live_routes::load_catalog().get(&slug) {
        Some(svc) => svc.data().clone(),
        None => match load_custom_service(store, &slug) {
            Ok(Some(def)) => as_service(&slug, &def, true),
            Ok(None) => {
                return detail(
                    StatusCode::NOT_FOUND,
                    tr.t("api.service_not_found", json!({ "slug": slug })),
                );
            }
            Err(resp) => return resp,
        },
    };
    let Ok(recorded) = store.get_deployment_spec(&slug, worker_id) else {
        return internal_error();
    };
    let worker: Option<(String, String, String)> = match store.with_connection(|conn| {
        conn.query_row(
            "SELECT COALESCE(name, ''), COALESCE(client_id, ''), COALESCE(containers, '[]') \
             FROM workers WHERE id = ?1",
            params![worker_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
    }) {
        Ok(w) => w,
        Err(_) => return internal_error(),
    };
    let docker_env: Vec<Value> = svc
        .get("docker")
        .and_then(|d| d.get("env"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    // `_device_names`: a typed hostname renames nothing.
    let mut renames: Vec<Value> = Vec::new();
    if hostname.is_none() {
        let own = device_hostname(worker.as_ref().map(|w| w.1.as_str()), worker_id);
        let templated: Vec<&Value> = docker_env
            .iter()
            .filter(|v| var_text(v, "default").contains("{hostname}") && !truthy(v.get("secret")))
            .collect();
        let running_unrecorded = recorded.is_none()
            && worker.as_ref().is_some_and(|w| {
                parse_json_list(&w.2)
                    .iter()
                    .any(|c| c.get("slug").and_then(Value::as_str) == Some(slug.as_str()))
            });
        let recorded_env = recorded.as_ref().and_then(|r| r.get("env"));
        let prefix = hostname_prefix();
        for var in templated {
            let key = py_str(var.get("key"));
            let template = var_text(var, "default");
            let posted = posted_env.get(&key).map_or("", |v| v.trim());
            if !posted.is_empty() && posted != template {
                continue;
            }
            let legacy = template.replace("{hostname}", &prefix);
            let old = if let Some(Value::Object(env)) = recorded_env {
                match env.get(&key).and_then(Value::as_str) {
                    Some(old) if old == legacy || old == template => old.to_owned(),
                    _ => continue,
                }
            } else if running_unrecorded {
                legacy
            } else {
                continue;
            };
            let new = template.replace("{hostname}", &own);
            if old != new {
                let label = match py_str(var.get("label")) {
                    l if l.is_empty() => key.clone(),
                    l => l,
                };
                renames.push(json!({ "key": key, "label": label, "old": old, "new": new }));
            }
        }
    }

    // `_missing_required`, only when something would be renamed.
    let mut missing = Vec::new();
    if !renames.is_empty() {
        let recorded_env = recorded
            .as_ref()
            .and_then(|r| r.get("env"))
            .filter(|e| truthy(Some(e)))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let mut env: BTreeMap<String, String> = docker_env
            .iter()
            .map(|v| (py_str(v.get("key")), var_text(v, "default")))
            .collect();
        for (k, v) in &posted_env {
            if !v.trim().is_empty() {
                env.insert(k.clone(), v.trim().to_owned());
            }
        }
        for var in &docker_env {
            let key = py_str(var.get("key"));
            if truthy(var.get("required"))
                && env.get(&key).is_none_or(|v| v.trim().is_empty())
                && var_text(&recorded_env, &key).trim().is_empty()
            {
                missing.push(get_or(var, "label", json!(key)));
            }
        }
    }

    // `_copies_to_rename`.
    let route = recorded
        .as_ref()
        .and_then(|r| r.get("route"))
        .and_then(|r| r.get("proxy_id"))
        .and_then(Value::as_i64)
        .filter(|p| *p > 0);
    let copies: Result<Vec<String>, rusqlite::Error> = store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT proxy_id FROM proxied_copies \
             WHERE worker_id = ?1 AND slug = ?2 AND rename_pending \
             AND COALESCE(removing_since, '') = '' ORDER BY proxy_id, worker_id, slug",
        )?;
        let rows = stmt.query_map(params![worker_id, slug], |r| r.get::<_, i64>(0))?;
        let mut out = Vec::new();
        for pid in rows {
            let pid = pid?;
            if Some(pid) != route {
                out.push(format!("proxied copy p{pid}"));
            }
        }
        Ok(out)
    });
    let Ok(copies) = copies else {
        return internal_error();
    };
    let worker_name = worker
        .as_ref()
        .map(|w| w.0.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("node {worker_id}"));
    Json(json!({
        "worker": worker_name,
        "renames": renames,
        "missing": missing,
        "copies": copies,
    }))
    .into_response()
}

pub fn routes(store: Arc<ServerStore>) -> Router {
    Router::new()
        .route("/api/status", get(get_status))
        .route(
            "/api/deploy/{slug}/device-names",
            post(post_deploy_device_names),
        )
        .with_state(StatusState { store })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_name_suffix_matches_3x() {
        // sha256("cashpilot-device-name:cid-alpha")[:8], as the 3.x harness saw it.
        assert_eq!(device_name_suffix("cid-alpha"), "0724a819");
    }
}
