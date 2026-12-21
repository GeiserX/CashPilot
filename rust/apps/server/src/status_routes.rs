//! Live `ServerStore`-backed status and deploy device-names preview routes.
//!
//! - `GET /api/status` (`app/main.py:5319-5324`)
//! - `POST /api/deploy/{slug}/device-names` (`app/main.py:6385-6419`)
use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_store_server::ServerStore;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{
    custom_services_routes::{as_service_view, load_custom_service},
    fleet_bridge::is_phone_system_info,
    live_routes,
};

#[derive(Clone)]
struct StatusState {
    store: Arc<ServerStore>,
}

fn error_json(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

fn is_desktop_info(info: &Value) -> bool {
    info.get("device_type").and_then(Value::as_str) == Some("desktop")
        || info
            .get("client_kind")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("desktop"))
}

fn parse_json_obj(raw: Option<&str>) -> Value {
    raw.and_then(|s| serde_json::from_str::<Value>(s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

fn parse_json_arr(raw: Option<&str>) -> Vec<Value> {
    raw.and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

/// Port of `app/main.py:_get_all_worker_containers` (`GET /api/status`).
pub fn all_worker_containers(store: &ServerStore) -> Vec<Value> {
    let cat = live_routes::load_catalog();
    let workers = store.with_connection(|conn| {
        let mut out = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, name, url, status, containers, system_info FROM workers WHERE status = 'online' ORDER BY id",
        ) && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        }) {
            for row in rows.flatten() {
                out.push(row);
            }
        }
        out
    });

    let mut result = Vec::new();
    for (wid, wname, wurl, containers_raw, sys_raw) in workers {
        let info = parse_json_obj(sys_raw.as_deref());
        let is_android = is_phone_system_info(Some(&info));
        let is_desktop = is_desktop_info(&info);
        let has_docker = info
            .get("docker_available")
            .and_then(Value::as_bool)
            .unwrap_or(!is_android);
        let can_command = wurl.as_deref().is_some_and(|u| !u.trim().is_empty());
        let desktop_report_only = is_desktop && !can_command;
        let arch = info.get("arch").cloned().unwrap_or(Value::Null);
        let iso_mode = info
            .get("isolation")
            .and_then(|i| i.get("mode"))
            .cloned()
            .unwrap_or(Value::Null);
        let node = if wname.is_empty() {
            format!("worker {wid}")
        } else {
            wname
        };

        for item in parse_json_arr(containers_raw.as_deref()) {
            let Some(mut obj) = item.as_object().cloned() else {
                continue;
            };
            let slug = obj
                .get("slug")
                .and_then(Value::as_str)
                .or_else(|| obj.get("service").and_then(Value::as_str))
                .unwrap_or("")
                .to_owned();
            if slug.is_empty() {
                continue;
            }
            let cat_svc = cat.get(&slug);
            let category = obj
                .get("category")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    cat_svc.and_then(|s| {
                        s.data()
                            .get("category")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                })
                .unwrap_or_else(|| {
                    if slug.starts_with("custom-") {
                        "custom".to_owned()
                    } else {
                        "other".to_owned()
                    }
                });
            obj.entry("slug".to_owned()).or_insert_with(|| json!(slug));
            obj.insert("category".to_owned(), json!(category));
            obj.insert("_worker_id".to_owned(), json!(wid));
            obj.insert("_node".to_owned(), json!(node));
            obj.insert("_is_android".to_owned(), json!(is_android));
            obj.insert("_has_docker".to_owned(), json!(has_docker));
            obj.insert("_can_command".to_owned(), json!(can_command));
            obj.insert(
                "_desktop_report_only".to_owned(),
                json!(desktop_report_only),
            );
            obj.insert("_arch".to_owned(), arch.clone());
            obj.insert("_isolation_mode".to_owned(), iso_mode.clone());
            result.push(Value::Object(obj));
        }

        // Proxied copies reported in system_info.proxied
        if let Some(proxied) = info.get("proxied").and_then(Value::as_array) {
            for item in proxied {
                let Some(mut obj) = item.as_object().cloned() else {
                    continue;
                };
                obj.insert("_worker_id".to_owned(), json!(wid));
                obj.insert("_node".to_owned(), json!(node));
                obj.insert("_is_android".to_owned(), json!(is_android));
                obj.insert("_has_docker".to_owned(), json!(has_docker));
                obj.insert("_can_command".to_owned(), json!(can_command));
                obj.insert(
                    "_desktop_report_only".to_owned(),
                    json!(desktop_report_only),
                );
                obj.insert("_arch".to_owned(), arch.clone());
                result.push(Value::Object(obj));
            }
        }
    }
    result
}

/// Port of `app/main.py:api_status` (`GET /api/status`).
async fn get_status(State(state): State<StatusState>) -> Response {
    (
        StatusCode::OK,
        Json(Value::Array(all_worker_containers(&state.store))),
    )
        .into_response()
}

#[derive(Deserialize)]
struct WorkerQuery {
    worker_id: Option<i64>,
}

#[derive(Deserialize, Default)]
struct DeployDeviceNamesBody {
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    hostname: Option<String>,
}

fn resolve_worker_id(store: &ServerStore, requested: Option<i64>) -> Result<i64, Response> {
    if let Some(id) = requested {
        return Ok(id);
    }
    let online: Vec<i64> = store.with_connection(|conn| {
        let mut out = Vec::new();
        if let Ok(mut stmt) = conn
            .prepare("SELECT id, url, system_info FROM workers WHERE status = 'online' ORDER BY id")
            && let Ok(rows) = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
        {
            for (wid, url, sys) in rows.flatten() {
                if url.as_deref().is_some_and(|u| !u.trim().is_empty())
                    && !is_desktop_info(&parse_json_obj(sys.as_deref()))
                {
                    out.push(wid);
                }
            }
        }
        out
    });
    if online.len() == 1 {
        Ok(online[0])
    } else if online.is_empty() {
        Err(error_json(
            StatusCode::BAD_REQUEST,
            "No online Docker worker available.",
        ))
    } else {
        Err(error_json(
            StatusCode::BAD_REQUEST,
            "Multiple workers are online; specify worker_id.",
        ))
    }
}

fn sanitize_hostname_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

/// Port of `app/main.py:api_deploy_device_names` (`POST /api/deploy/{slug}/device-names`).
async fn post_deploy_device_names(
    State(state): State<StatusState>,
    Path(slug): Path<String>,
    Query(query): Query<WorkerQuery>,
    Json(body): Json<DeployDeviceNamesBody>,
) -> Response {
    let worker_id = match resolve_worker_id(&state.store, query.worker_id) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let cat = live_routes::load_catalog();
    let svc_val = if let Some(svc) = cat.get(&slug) {
        svc.data().clone()
    } else if let Some(def) = load_custom_service(&state.store, &slug) {
        as_service_view(&slug, &def, true)
    } else {
        return error_json(
            StatusCode::NOT_FOUND,
            &format!("Service '{slug}' not found."),
        );
    };

    let recorded_spec: Option<Value> = state
        .store
        .get_deployment_spec(&slug, worker_id)
        .ok()
        .flatten();
    let recorded_env: Map<String, Value> = recorded_spec
        .as_ref()
        .and_then(|s| s.get("env").and_then(Value::as_object).cloned())
        .unwrap_or_default();

    let worker_name: String = state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT name FROM workers WHERE id = ?1",
            params![worker_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| format!("node {worker_id}"))
    });

    let prefix = state
        .store
        .get_config("hostname_prefix")
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "cashpilot".to_owned());
    let target_host = body
        .hostname
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let safe = sanitize_hostname_slug(&worker_name);
            if safe.is_empty() {
                format!("{prefix}-node{worker_id}")
            } else {
                format!("{prefix}-{safe}")
            }
        });

    let docker_env = svc_val
        .get("docker")
        .and_then(|d| d.get("env"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut renames = Vec::new();
    for var in &docker_env {
        let key = var.get("key").and_then(Value::as_str).unwrap_or("");
        let default = var.get("default").and_then(Value::as_str).unwrap_or("");
        if key.is_empty() || !default.contains("{hostname}") {
            continue;
        }
        if body.env.get(key).is_some_and(|v| !v.trim().is_empty()) {
            continue;
        }
        if let Some(old_val) = recorded_env.get(key).and_then(Value::as_str) {
            let new_val = default.replace("{hostname}", &target_host);
            if old_val != new_val && old_val.contains(&format!("{prefix}-{prefix}")) {
                renames.push(json!({
                    "key": key,
                    "label": var.get("label").and_then(Value::as_str).unwrap_or(key),
                    "old": old_val,
                    "new": new_val,
                }));
            }
        }
    }

    let missing: Vec<String> = if renames.is_empty() {
        Vec::new()
    } else {
        docker_env
            .iter()
            .filter_map(|var| {
                let req = var
                    .get("required")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !req {
                    return None;
                }
                let key = var.get("key").and_then(Value::as_str)?;
                let has_body = body.env.get(key).is_some_and(|v| !v.trim().is_empty());
                let has_rec = recorded_env
                    .get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|v| !v.trim().is_empty());
                if !has_body && !has_rec {
                    Some(
                        var.get("label")
                            .and_then(Value::as_str)
                            .unwrap_or(key)
                            .to_owned(),
                    )
                } else {
                    None
                }
            })
            .collect()
    };

    let route_id = recorded_spec
        .as_ref()
        .and_then(|s| s.get("route").and_then(Value::as_i64));
    let copies: Vec<String> = state.store.with_connection(|conn| {
        let mut out = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT proxy_id FROM proxied_copies \
             WHERE worker_id = ?1 AND slug = ?2 AND rename_pending != 0 AND removing_since IS NULL \
             ORDER BY proxy_id",
        ) && let Ok(rows) = stmt.query_map(params![worker_id, slug], |r| r.get::<_, i64>(0))
        {
            for pid in rows.flatten() {
                if Some(pid) != route_id {
                    out.push(format!("proxied copy p{pid}"));
                }
            }
        }
        out
    });

    (
        StatusCode::OK,
        Json(json!({
            "worker": worker_name,
            "renames": renames,
            "missing": missing,
            "copies": copies,
        })),
    )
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
