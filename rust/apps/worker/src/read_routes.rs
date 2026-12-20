//! Read routes for the live 8081 worker HTTP listener, backed by `DockerClient` and `WorkerState`.
//!
//! Matches 3.x `app/worker_api.py`:
//! - `GET /` (line 1653)
//! - `GET /api/status` (line 3118)
//! - `GET /api/containers` (line 3140)
//! - `GET /api/containers/{slug}/deploy-checked` (line 3184)
//! - `GET /api/proxied/{slug}/{proxy_id}/deploy` (line 3193)
//! - `GET /api/containers/{slug}/logs` (line 3651)
//! - `GET /api/proxied/{slug}/{proxy_id}/logs` (line 3026)
//! - `GET /api/runtimes` (line 3941)
//! - `GET /api/payout-addresses` (line 4047)
//! - `GET /api/node-earnings` (line 4082)
//! - `GET /api/health-probes` (line 4102)
//! - `GET /api/update/info` (line 4121)

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::get,
};
use cashpilot_worker_runtime::{DockerError, MANAGED_LABEL};
use regex::Regex;
use serde_json::{Value, json};

use crate::state::{
    LABEL_CATEGORY, LABEL_DEPLOYED_BY, LABEL_INSTANCE, LABEL_PROXIED, LABEL_SERVICE, MAX_INSTANCES,
    WorkerState,
};

pub const RUNTIME_NOTE: &str = "Selecting a non-default runtime is an advanced, unsupported choice. It is not a hardening recommendation — see the docs for why.";
pub const MANUAL_UPDATE_CMD: &str = "docker compose pull && docker compose up -d";

pub fn routes() -> Router<Arc<WorkerState>> {
    Router::new()
        .route("/", get(worker_status_page))
        .route("/api/status", get(api_worker_status))
        .route("/api/containers", get(api_list_containers))
        .route(
            "/api/containers/{slug}/deploy-checked",
            get(api_checked_deploy_state),
        )
        .route(
            "/api/proxied/{slug}/{proxy_id}/deploy",
            get(api_proxied_deploy_state),
        )
        .route("/api/containers/{slug}/logs", get(api_container_logs))
        .route("/api/proxied/{slug}/{proxy_id}/logs", get(api_proxied_logs))
        .route("/api/runtimes", get(api_runtimes))
        .route("/api/payout-addresses", get(api_payout_addresses))
        .route("/api/node-earnings", get(api_node_earnings))
        .route("/api/health-probes", get(api_health_probes))
        .route("/api/update/info", get(api_update_info))
}

/// Container naming convention matching `app/orchestrator.py:_container_name`.
pub fn container_name(slug: &str, instance: i64) -> String {
    if instance <= 1 {
        format!("cashpilot-{slug}")
    } else {
        format!("cashpilot-{slug}-{instance}")
    }
}

/// Proxied earner container naming convention matching `app/proxy_tunnel.py:earner_name`.
pub fn proxied_earner_name(slug: &str, proxy_id: i64) -> String {
    format!("cashpilot-{slug}-p{proxy_id}")
}

/// Proxied tunnel container naming convention matching `app/proxy_tunnel.py:tunnel_name`.
pub fn proxied_tunnel_name(slug: &str, proxy_id: i64) -> String {
    format!("cashpilot-tunnel-{slug}-p{proxy_id}")
}

pub fn validate_instance(instance: i64) -> Result<(), (StatusCode, Json<Value>)> {
    if !(1..=MAX_INSTANCES).contains(&instance) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": format!("Instance must be between 1 and {MAX_INSTANCES}")
            })),
        ));
    }
    Ok(())
}

pub fn parse_query_i64(
    params: &HashMap<String, String>,
    key: &str,
    default: i64,
) -> Result<i64, (StatusCode, Json<Value>)> {
    let Some(raw) = params.get(key) else {
        return Ok(default);
    };
    raw.trim().parse::<i64>().map_err(|_| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "detail": [{
                    "type": "int_parsing",
                    "loc": ["query", key],
                    "msg": "Input should be a valid integer, unable to parse string as an integer",
                    "input": raw
                }]
            })),
        )
    })
}

pub fn parse_query_f64(
    params: &HashMap<String, String>,
    key: &str,
    default: f64,
) -> Result<f64, (StatusCode, Json<Value>)> {
    let Some(raw) = params.get(key) else {
        return Ok(default);
    };
    raw.trim().parse::<f64>().map_err(|_| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "detail": [{
                    "type": "float_parsing",
                    "loc": ["query", key],
                    "msg": "Input should be a valid number, unable to parse string as a number",
                    "input": raw
                }]
            })),
        )
    })
}

pub fn parse_path_i64(raw: &str, key: &str) -> Result<i64, (StatusCode, Json<Value>)> {
    raw.trim().parse::<i64>().map_err(|_| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "detail": [{
                    "type": "int_parsing",
                    "loc": ["path", key],
                    "msg": "Input should be a valid integer, unable to parse string as an integer",
                    "input": raw
                }]
            })),
        )
    })
}

/// Fetch live CashPilot-managed containers from Docker and project them to 3.x's JSON shape
/// (`app/orchestrator.py:get_status_light`).
pub async fn list_managed_containers(state: &WorkerState) -> Result<Vec<Value>, DockerError> {
    let filters = json!({ "label": [format!("{MANAGED_LABEL}=true")] });
    let res = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    state.record_docker_result(&res);
    let raw_list = res?;
    let mut rows = Vec::new();
    for c in raw_list {
        let labels = c.get("Labels").and_then(Value::as_object);
        if labels
            .and_then(|m| m.get(LABEL_PROXIED))
            .and_then(Value::as_str)
            == Some("true")
        {
            continue;
        }
        let slug = labels
            .and_then(|m| m.get(LABEL_SERVICE))
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let name = c
            .get("Names")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(|s| s.trim_start_matches('/'))
            .unwrap_or("");
        let status = c.get("State").and_then(Value::as_str).unwrap_or("unknown");
        let image = c
            .get("Image")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| c.get("ImageID").and_then(Value::as_str))
            .unwrap_or("");
        let full_id = c.get("Id").and_then(Value::as_str).unwrap_or("");
        let short_id: String = full_id.chars().take(12).collect();
        let deployed_by = labels
            .and_then(|m| m.get(LABEL_DEPLOYED_BY))
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let category = labels
            .and_then(|m| m.get(LABEL_CATEGORY))
            .and_then(Value::as_str)
            .unwrap_or("");
        let instance: i64 = labels
            .and_then(|m| m.get(LABEL_INSTANCE))
            .and_then(Value::as_str)
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(1)
            .max(1);
        let created = c
            .get("Created")
            .map(|v| match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            })
            .unwrap_or_default();
        let runtime = c
            .get("HostConfig")
            .and_then(|h| h.get("Runtime"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let network = c
            .get("HostConfig")
            .and_then(|h| h.get("NetworkMode"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());

        rows.push(json!({
            "slug": slug,
            "name": name,
            "status": status,
            "image": image,
            "cpu_percent": 0.0,
            "memory_mb": 0.0,
            "created": created,
            "container_id": short_id,
            "deployed_by": deployed_by,
            "category": category,
            "instance": instance,
            "runtime": runtime,
            "network": network,
        }));
    }
    Ok(rows)
}

async fn docker_available(state: &WorkerState) -> bool {
    let res = state.docker.ping().await;
    state.record_docker_result(&res);
    res.is_ok()
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

async fn worker_status_page(State(state): State<Arc<WorkerState>>) -> Html<String> {
    let containers = list_managed_containers(&state).await.unwrap_or_default();
    let available = docker_available(&state).await;
    let (ui_connected, last_heartbeat, last_error) = {
        let h = state.health.lock().unwrap_or_else(|e| e.into_inner());
        (
            h.ui_connected,
            h.last_heartbeat.clone(),
            h.last_error_text.clone(),
        )
    };
    let docker_access = if state.docker_proxied {
        "socket proxy"
    } else {
        "direct socket (root on this host)"
    };
    let mut rows_html = String::new();
    for c in &containers {
        let slug = c["slug"].as_str().unwrap_or("unknown");
        let status = c["status"].as_str().unwrap_or("unknown");
        let image = c["image"].as_str().unwrap_or("");
        let cpu = c["cpu_percent"].as_f64().unwrap_or(0.0);
        let mem = c["memory_mb"].as_f64().unwrap_or(0.0);
        let color = if status == "running" {
            "#22c55e"
        } else {
            "#ef4444"
        };
        rows_html.push_str(&format!(
            "<tr><td>{}</td><td><span style=\"color:{color}\">{}</span></td><td>{}</td><td>{cpu}%</td><td>{mem} MB</td></tr>",
            escape_html(slug),
            escape_html(status),
            escape_html(image),
        ));
    }
    if rows_html.is_empty() {
        rows_html.push_str(
            "<tr><td colspan=\"5\" style=\"text-align:center;color:#6b7280\">No managed containers</td></tr>",
        );
    }
    let ui_status = if ui_connected {
        format!(
            "<span style=\"color:#22c55e\">Connected</span> to <code>{}</code>",
            escape_html(&state.ui_url)
        )
    } else if !last_error.is_empty() {
        format!(
            "<span style=\"color:#ef4444\">Disconnected</span> — {}",
            escape_html(&last_error)
        )
    } else {
        "<span style=\"color:#ef4444\">Disconnected</span>".to_owned()
    };
    let docker_text = if available {
        "Available"
    } else {
        "Not available"
    };
    let html = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>CashPilotClub Worker — {}</title>\n</head>\n<body>\n<h1>CashPilotClub Worker</h1>\n<div class=\"card\">\n<h2>Worker Info</h2>\n<div class=\"info\">\n<div><label>Name</label><span>{}</span></div>\n<div><label>ID</label><span>{}</span></div>\n<div><label>Docker</label><span>{docker_text}</span></div>\n<div><label>Docker access</label><span>{}</span></div>\n<div><label>UI Connection</label><span>{ui_status}</span></div>\n<div><label>Last Heartbeat</label><span>{}</span></div>\n</div>\n</div>\n<div class=\"card\">\n<h2>Managed Containers ({})</h2>\n<table><thead><tr><th>Service</th><th>Status</th><th>Image</th><th>CPU</th><th>Memory</th></tr></thead><tbody>{rows_html}</tbody></table>\n</div>\n</body>\n</html>",
        escape_html(&state.auth.worker_name),
        escape_html(&state.auth.worker_name),
        escape_html(&state.client_id),
        escape_html(docker_access),
        escape_html(&last_heartbeat),
        containers.len(),
    );
    Html(html)
}

async fn api_worker_status(State(state): State<Arc<WorkerState>>) -> Json<Value> {
    let containers = list_managed_containers(&state).await.unwrap_or_default();
    let running_count = containers
        .iter()
        .filter(|c| c.get("status").and_then(Value::as_str) == Some("running"))
        .count();
    let available = docker_available(&state).await;
    let ui_connected = state
        .health
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ui_connected;
    Json(json!({
        "name": state.auth.worker_name,
        "client_id": state.client_id,
        "docker_available": available,
        "ui_connected": ui_connected,
        "proxied_only": state.proxied_only,
        "container_count": containers.len(),
        "running_count": running_count,
    }))
}

async fn api_list_containers(State(state): State<Arc<WorkerState>>) -> Response {
    match list_managed_containers(&state).await {
        Ok(rows) => Json(rows).into_response(),
        Err(err) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": err.to_string()})),
        )
            .into_response(),
    }
}

async fn lookup_deploy_target(
    state: &WorkerState,
    name: &str,
) -> Result<String, (StatusCode, Json<Value>)> {
    let res = state.docker.inspect_container(name).await;
    state.record_docker_result(&res);
    match res {
        Ok(val) => Ok(val
            .get("Id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("none")
            .to_owned()),
        Err(DockerError::NotFound(_)) => Ok("none".to_owned()),
        Err(_) => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": "Could not look up the deploy target in Docker"})),
        )),
    }
}

async fn api_checked_deploy_state(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let instance = match parse_query_i64(&params, "instance", 1) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = validate_instance(instance) {
        return err.into_response();
    }
    let name = container_name(&slug, instance);
    match lookup_deploy_target(&state, &name).await {
        Ok(target) => Json(json!({
            "exists": target != "none",
            "expected_container": target,
        }))
        .into_response(),
        Err(err) => err.into_response(),
    }
}

async fn api_proxied_deploy_state(
    State(state): State<Arc<WorkerState>>,
    Path((slug, raw_proxy_id)): Path<(String, String)>,
) -> Response {
    let proxy_id = match parse_path_i64(&raw_proxy_id, "proxy_id") {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let name = proxied_earner_name(&slug, proxy_id);
    match lookup_deploy_target(&state, &name).await {
        Ok(target) => Json(json!({"expected_container": target})).into_response(),
        Err(err) => err.into_response(),
    }
}

fn compile_log_filter(
    match_pat: &str,
    since_hours: f64,
) -> Result<Option<Regex>, (StatusCode, Json<Value>)> {
    if match_pat.is_empty() || since_hours <= 0.0 || !since_hours.is_finite() {
        return Ok(None);
    }
    if match_pat.chars().count() > 200 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "match is too long"})),
        ));
    }
    Regex::new(match_pat).map(Some).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "match is not a valid regular expression"})),
        )
    })
}

async fn fetch_logs(
    state: &WorkerState,
    name: &str,
    not_found_msg: String,
    lines: usize,
    filter: Option<Regex>,
    since_hours: f64,
) -> Response {
    if let Some(re) = filter {
        let clamped_hours = since_hours.min(24.0);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let since = now.saturating_sub((clamped_hours * 3600.0) as i64);
        let res = state
            .docker
            .container_logs(name, None, Some(since), true)
            .await;
        state.record_docker_result(&res);
        match res {
            Ok(raw) => {
                let mut kept: VecDeque<&str> = VecDeque::with_capacity(lines.min(1000));
                for line in raw.lines() {
                    if re.is_match(line) {
                        if kept.len() == lines {
                            kept.pop_front();
                        }
                        kept.push_back(line);
                    }
                }
                let joined = kept.into_iter().collect::<Vec<_>>().join("\n");
                Json(json!({"logs": joined, "filtered": true})).into_response()
            }
            Err(DockerError::NotFound(_)) => (
                StatusCode::NOT_FOUND,
                Json(json!({"detail": not_found_msg})),
            )
                .into_response(),
            Err(err) => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"detail": err.to_string()})),
            )
                .into_response(),
        }
    } else {
        let res = state
            .docker
            .container_logs(name, Some(lines), None, true)
            .await;
        state.record_docker_result(&res);
        match res {
            Ok(logs) => Json(json!({"logs": logs})).into_response(),
            Err(DockerError::NotFound(_)) => (
                StatusCode::NOT_FOUND,
                Json(json!({"detail": not_found_msg})),
            )
                .into_response(),
            Err(err) => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"detail": err.to_string()})),
            )
                .into_response(),
        }
    }
}

async fn api_container_logs(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let instance = match parse_query_i64(&params, "instance", 1) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = validate_instance(instance) {
        return err.into_response();
    }
    let lines = match parse_query_i64(&params, "lines", 50) {
        Ok(v) => v.clamp(1, 1000) as usize,
        Err(err) => return err.into_response(),
    };
    let since_hours = match parse_query_f64(&params, "since_hours", 0.0) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let match_pat = params.get("match").map(String::as_str).unwrap_or("");
    let filter = match compile_log_filter(match_pat, since_hours) {
        Ok(f) => f,
        Err(err) => return err.into_response(),
    };
    let name = container_name(&slug, instance);
    fetch_logs(
        &state,
        &name,
        format!("Container for {slug} not found"),
        lines,
        filter,
        since_hours,
    )
    .await
}

async fn api_proxied_logs(
    State(state): State<Arc<WorkerState>>,
    Path((slug, raw_proxy_id)): Path<(String, String)>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let proxy_id = match parse_path_i64(&raw_proxy_id, "proxy_id") {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let lines = match parse_query_i64(&params, "lines", 50) {
        Ok(v) => v.clamp(1, 1000) as usize,
        Err(err) => return err.into_response(),
    };
    let since_hours = match parse_query_f64(&params, "since_hours", 0.0) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let match_pat = params.get("match").map(String::as_str).unwrap_or("");
    let filter = match compile_log_filter(match_pat, since_hours) {
        Ok(f) => f,
        Err(err) => return err.into_response(),
    };
    let name = proxied_earner_name(&slug, proxy_id);
    fetch_logs(
        &state,
        &name,
        format!("Proxied copy of {slug} through proxy {proxy_id} not found"),
        lines,
        filter,
        since_hours,
    )
    .await
}

async fn api_runtimes(State(state): State<Arc<WorkerState>>) -> Response {
    let res = state.docker.info().await;
    state.record_docker_result(&res);
    let info = match res {
        Ok(info) => info,
        Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"detail": "The Docker daemon is not answering."})),
            )
                .into_response();
        }
    };
    let available: BTreeSet<String> = info
        .get("Runtimes")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let default = state.container_runtime.as_deref().filter(|s| !s.is_empty());
    Json(json!({
        "available": available,
        "default": default,
        "supported": false,
        "note": RUNTIME_NOTE,
    }))
    .into_response()
}

async fn api_payout_addresses(State(_state): State<Arc<WorkerState>>) -> Json<Value> {
    Json(json!({"addresses": []}))
}

async fn api_node_earnings(State(_state): State<Arc<WorkerState>>) -> Json<Value> {
    Json(json!({"nodes": []}))
}

async fn api_health_probes(State(_state): State<Arc<WorkerState>>) -> Json<Value> {
    Json(json!({"probes": []}))
}

async fn api_update_info(State(state): State<Arc<WorkerState>>) -> Response {
    let res = state.docker.ping().await;
    state.record_docker_result(&res);
    if let Err(err) = res {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": err.to_string()})),
        )
            .into_response();
    }
    // Check if the worker container carries Docker Compose labels.
    let containers = state.docker.list_containers(true).await.unwrap_or_default();
    let own = containers.iter().find(|c| {
        c.get("Labels")
            .and_then(Value::as_object)
            .and_then(|l| l.get("com.docker.compose.service"))
            .and_then(Value::as_str)
            .is_some_and(|svc| svc.contains("worker"))
    });
    if let Some(c) = own {
        let labels = c.get("Labels").and_then(Value::as_object);
        let project = labels
            .and_then(|l| l.get("com.docker.compose.project"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let working_dir = labels
            .and_then(|l| l.get("com.docker.compose.project.working_dir"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let config_files = labels
            .and_then(|l| l.get("com.docker.compose.project.config_files"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !project.is_empty() && !working_dir.is_empty() {
            return Json(json!({
                "can_update": true,
                "method": "compose",
                "compose_project": project,
                "working_dir": working_dir,
                "config_files": config_files,
                "manual_command": MANUAL_UPDATE_CMD,
                "reason": "",
            }))
            .into_response();
        }
    }
    Json(json!({
        "can_update": false,
        "method": "manual",
        "manual_command": MANUAL_UPDATE_CMD,
        "reason": "This worker was not started with Docker Compose, so it cannot update itself.",
    }))
    .into_response()
}
