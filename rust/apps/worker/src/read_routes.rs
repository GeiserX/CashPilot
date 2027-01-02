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

use crate::{
    guards::{
        LABEL_PROXY, LABEL_ROLE, ROLE_TUNNEL, detail, docker_failure, docker_unreachable_text,
        find_container, internal_server_error, is_managed, is_proxied, label, lookup_failure,
    },
    i18n::t,
    state::{
        LABEL_CATEGORY, LABEL_DEPLOYED_BY, LABEL_INSTANCE, LABEL_SERVICE, MAX_INSTANCES,
        WorkerState,
    },
};

pub const RUNTIME_NOTE: &str = "Selecting a non-default runtime is an advanced, unsupported choice. It is not a hardening recommendation — see the docs for why.";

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
        .route(
            "/api/payout-addresses",
            get(crate::node_reads::api_payout_addresses),
        )
        .route(
            "/api/node-earnings",
            get(crate::node_reads::api_node_earnings),
        )
        .route(
            "/api/health-probes",
            get(crate::node_reads::api_health_probes),
        )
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

/// A proxy's shared tunnel, `app/proxy_tunnel.py:tunnel_name` (`cashpilot-tunnel-p<id>`).
pub fn proxied_tunnel_name(proxy_id: i64) -> String {
    format!("cashpilot-tunnel-p{proxy_id}")
}

pub fn validate_instance(instance: i64) -> Result<(), (StatusCode, Json<Value>)> {
    if !(1..=MAX_INSTANCES).contains(&instance) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": format!("instance must be between 1 and {MAX_INSTANCES}")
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

/// Fetch raw Docker summaries for all CashPilot-managed containers and record
/// the `Managed`-scoped listing outage (`app/lan_fence.py:_managed`).
pub async fn list_managed_containers_raw(state: &WorkerState) -> Result<Vec<Value>, DockerError> {
    let filters = json!({ "label": [format!("{MANAGED_LABEL}=true")] });
    let res = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    state.record_listing_result_scoped(&res, crate::state::ListingOutageScope::Managed);
    res
}

/// Fetch live CashPilot-managed containers from Docker and project them to 3.x's JSON shape
/// (`app/orchestrator.py:get_status_light`).
pub async fn list_managed_containers(state: &WorkerState) -> Result<Vec<Value>, DockerError> {
    let raw_list = list_managed_containers_raw(state).await?;
    let mut rows = Vec::new();
    for c in raw_list {
        // `get_status_light` lists proxied copies and tunnels apart (`is_proxied`), and skips
        // restore helpers (`LABEL_RESTORE == "helper"`).
        if is_proxied(&c)
            || label(&c, crate::guards::LABEL_RESTORE) == Some("helper")
            || crate::desktops::is_browser(&c)
        {
            continue;
        }
        let labels = c.get("Labels").and_then(Value::as_object);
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

        let mut row = json!({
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
        });
        if let Some(digest) = crate::identity::container_identity_digest(state, full_id, slug).await
        {
            row["identity_digest"] = json!(digest);
        }
        let held_entry = state
            .isolation
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .held_entry(name);
        if let Some((held_text, held_reason)) = held_entry {
            row["held"] = json!(held_text);
            if let Some(wired) = held_reason {
                row["held_reason"] = wired;
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

async fn docker_available(state: &WorkerState) -> bool {
    let res = state.docker.ping().await;
    state.record_ping_result(&res);
    res.is_ok()
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// What the status page says about the way to Docker: a raw socket beside the proxy, one this
/// worker cannot open, and a proxy whose policy is not this release's.
async fn docker_access_text(state: &WorkerState) -> String {
    let policy_current = proxy_policy_current(state);
    // Only the steps against an old policy depend on how this worker was installed.
    let compose_managed =
        policy_current != Some(false) || compose_managed(self_container(state).await.as_ref());
    cashpilot_worker_api::docker_access_text(&json!({
        "proxied": state.docker_proxied,
        "raw_socket": state.raw_socket.to_string_lossy(),
        "raw_socket_mounted": raw_socket_mounted(&state.raw_socket),
        "raw_socket_usable": raw_socket_usable(&state.raw_socket),
        "proxy_policy_current": policy_current,
        "compose_managed": compose_managed,
        "version": state.version,
    }))
}

async fn worker_status_page(State(state): State<Arc<WorkerState>>) -> Html<String> {
    let containers = crate::status::get_status_cached(&state).await;
    let available = docker_available(&state).await;
    let (ui_connected, last_heartbeat, last_error) = {
        let h = state.health.lock().unwrap_or_else(|e| e.into_inner());
        (
            h.ui_connected,
            h.last_heartbeat.clone(),
            h.last_error_text.clone(),
        )
    };
    let docker_access = docker_access_text(&state).await;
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
        let safe_ui_url = crate::heartbeat::redact_userinfo(&state.ui_url);
        format!(
            "<span style=\"color:#22c55e\">Connected</span> to <code>{}</code>",
            escape_html(&safe_ui_url)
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
    let worker_name = state.worker_name();
    let html = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>CashPilotClub Worker — {}</title>\n</head>\n<body>\n<h1>CashPilotClub Worker</h1>\n<div class=\"card\">\n<h2>Worker Info</h2>\n<div class=\"info\">\n<div><label>Name</label><span>{}</span></div>\n<div><label>ID</label><span>{}</span></div>\n<div><label>Docker</label><span>{docker_text}</span></div>\n<div><label>Docker access</label><span>{}</span></div>\n<div><label>UI Connection</label><span>{ui_status}</span></div>\n<div><label>Last Heartbeat</label><span>{}</span></div>\n</div>\n</div>\n<div class=\"card\">\n<h2>Managed Containers ({})</h2>\n<table><thead><tr><th>Service</th><th>Status</th><th>Image</th><th>CPU</th><th>Memory</th></tr></thead><tbody>{rows_html}</tbody></table>\n</div>\n</body>\n</html>",
        escape_html(&worker_name),
        escape_html(&worker_name),
        escape_html(&state.client_id),
        escape_html(&docker_access),
        escape_html(&last_heartbeat),
        containers.len(),
    );
    Html(html)
}

async fn api_worker_status(State(state): State<Arc<WorkerState>>) -> Json<Value> {
    let containers = crate::status::get_status_cached(&state).await;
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
        "name": state.worker_name(),
        "client_id": state.client_id,
        "docker_available": available,
        "ui_connected": ui_connected,
        "proxied_only": state.proxied_only,
        "container_count": containers.len(),
        "running_count": running_count,
    }))
}

/// `get_status_cached` returns cached full status (falling back to `get_status_light`) and
/// marks any listing outage for the health check; the route never answers 503 for it.
async fn api_list_containers(State(state): State<Arc<WorkerState>>) -> Response {
    Json(crate::status::get_status_cached(&state).await).into_response()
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
            Json(json!({"detail": t("worker.could_not_look_up_deploy", json!({}))})),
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
    // `not since_hours <= 0`: NaN passes in 3.x as well, and then reads no window.
    if match_pat.is_empty() || since_hours <= 0.0 {
        return Ok(None);
    }
    if match_pat.chars().count() > 200 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": t("worker.match_too_long", json!({}))})),
        ));
    }
    Regex::new(match_pat).map(Some).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": t("worker.match_not_valid_regular_expression", json!({}))})),
        )
    })
}

/// Why a log read failed: 3.x maps each to its route's own answer.
enum LogFailure {
    Docker(DockerError),
    /// `collections.deque(maxlen=lines)` with a negative `lines`.
    NegativeMaxlen,
}

/// `orchestrator.get_service_logs`: the last `lines` lines (all of them for a negative
/// count, as docker-py sends `tail=all` then).
async fn tail_logs(state: &WorkerState, id: &str, lines: i64) -> Result<String, LogFailure> {
    let tail = usize::try_from(lines).ok();
    let res = state.docker.container_logs_text(id, tail, None, true).await;
    state.record_docker_result(&res);
    res.map_err(LogFailure::Docker)
}

/// `orchestrator.grep_container_logs`: the window since `since_hours` read as a stream,
/// split on `\n`, filtered line by line and only the last `lines` matches kept, so a large
/// window never sits in memory at once and never reads as an unreachable Docker.
async fn grep_logs(
    state: &WorkerState,
    id: &str,
    re: &Regex,
    since_hours: f64,
    lines: i64,
) -> Result<String, LogFailure> {
    let Ok(cap) = usize::try_from(lines) else {
        return Err(LogFailure::NegativeMaxlen);
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let since = (now - since_hours * 3600.0) as i64;
    let mut kept: VecDeque<String> = VecDeque::with_capacity(cap.min(1000));
    let res = state
        .docker
        .container_log_lines(id, Some(since), true, |line| {
            if cap > 0 && re.is_match(line) {
                if kept.len() == cap {
                    kept.pop_front();
                }
                kept.push_back(line.to_owned());
            }
        })
        .await;
    state.record_docker_result(&res);
    res.map_err(LogFailure::Docker)?;
    Ok(kept.into_iter().collect::<Vec<_>>().join("\n"))
}

async fn api_container_logs(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let lines = match parse_query_i64(&params, "lines", 50) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let instance = match parse_query_i64(&params, "instance", 1) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let since_hours = match parse_query_f64(&params, "since_hours", 0.0) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = validate_instance(instance) {
        return err.into_response();
    }
    let match_pat = params.get("match").map(String::as_str).unwrap_or("");
    let filter = match compile_log_filter(match_pat, since_hours) {
        Ok(f) => f,
        Err(err) => return err.into_response(),
    };
    // `_find_container`: only the managed copy `instance` of this slug, never the worker,
    // the UI, the socket proxy, an unlabelled `cashpilot-*` container or a proxied copy.
    let container = match find_container(&state, &slug, instance).await {
        Ok(c) => c,
        Err(err) => return lookup_failure(&state, err),
    };
    let id = container.get("Id").and_then(Value::as_str).unwrap_or("");
    let lines = lines.min(1000);
    let read = match &filter {
        Some(re) => grep_logs(&state, id, re, since_hours.min(24.0), lines).await,
        None => tail_logs(&state, id, lines).await,
    };
    match read {
        Ok(logs) if filter.is_some() => {
            Json(json!({"logs": logs, "filtered": true})).into_response()
        }
        Ok(logs) => Json(json!({"logs": logs})).into_response(),
        // `except ValueError` in the route: 404 with the exception's text.
        Err(LogFailure::NegativeMaxlen) => {
            detail(StatusCode::NOT_FOUND, "maxlen must be non-negative")
        }
        Err(LogFailure::Docker(err)) => docker_failure(&state, err),
    }
}

/// `orchestrator.proxy_refusal`: the socket proxy's refusal as a sentence, or None.
pub fn proxy_refusal(err: &DockerError) -> Option<String> {
    let DockerError::Api {
        status: 403,
        message,
    } = err
    else {
        return None;
    };
    let message = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if !message.contains("sockguard") && !message.contains("policy denied") {
        return None;
    }
    let reason: String = message.chars().take(300).collect();
    let mut text = t("worker.socket_proxy_refused", json!({"reason": reason}));
    let lower = reason.to_lowercase();
    if lower.contains("bind") || lower.contains("mount") {
        text.push(' ');
        text.push_str(&t(
            "worker.socket_proxy_bind_hint",
            json!({"env": "CASHPILOT_PROXY_BIND_MOUNTS"}),
        ));
    }
    Some(text)
}

/// `worker_api._proxy_http_error` for the Docker failures a proxied read can meet.
pub fn proxy_docker_error(state: &WorkerState, err: DockerError) -> Response {
    match err {
        DockerError::Connect(_)
        | DockerError::Timeout
        | DockerError::Protocol(_)
        | DockerError::InvalidEndpoint(_) => detail(
            StatusCode::SERVICE_UNAVAILABLE,
            docker_unreachable_text(state),
        ),
        DockerError::Api { .. } | DockerError::NotFound(_) => {
            if let Some(refusal) = proxy_refusal(&err) {
                return detail(StatusCode::FORBIDDEN, refusal);
            }
            let reason = match &err {
                DockerError::Api { message, .. } => message.clone(),
                other => other.to_string(),
            };
            let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
            let reason: String = reason.chars().take(300).collect();
            detail(
                StatusCode::CONFLICT,
                t("worker.docker_refused_container", json!({"reason": reason})),
            )
        }
        DockerError::ResponseTooLarge { .. } => detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            t("worker.proxied_copy_operation_failed", json!({})),
        ),
    }
}

/// `proxy_tunnel._earner_or_raise`: the copy's earner, labelled as 3.x labels it
/// (`cashpilot.managed=true`, `cashpilot.service=<slug>`, `cashpilot.proxy=<id>`, not a tunnel).
pub async fn proxied_earner(
    state: &WorkerState,
    slug: &str,
    proxy_id: i64,
) -> Result<Value, Response> {
    let res = state
        .docker
        .inspect_container(&proxied_earner_name(slug, proxy_id))
        .await;
    state.record_docker_result(&res);
    let found = match res {
        Ok(c) => Some(c),
        Err(DockerError::NotFound(_)) => None,
        Err(err) => return Err(proxy_docker_error(state, err)),
    };
    if let Some(c) = found {
        let ours = is_managed(&c)
            && label(&c, LABEL_SERVICE) == Some(slug)
            && label(&c, LABEL_PROXY) == Some(proxy_id.to_string().as_str())
            && label(&c, LABEL_ROLE) != Some(ROLE_TUNNEL);
        if ours {
            return Ok(c);
        }
    }
    Err(detail(
        StatusCode::NOT_FOUND,
        t(
            "err.proxy_tunnel.no_proxied_copy_through_proxy",
            json!({"slug": slug, "proxy_id": proxy_id}),
        ),
    ))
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
        Ok(v) => v.clamp(1, 1000),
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
    let earner = match proxied_earner(&state, &slug, proxy_id).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let id = earner.get("Id").and_then(Value::as_str).unwrap_or("");
    let read = match &filter {
        Some(re) => grep_logs(&state, id, re, since_hours.min(24.0), lines).await,
        None => tail_logs(&state, id, lines).await,
    };
    match read {
        Ok(logs) if filter.is_some() => {
            Json(json!({"logs": logs, "filtered": true})).into_response()
        }
        Ok(logs) => Json(json!({"logs": logs})).into_response(),
        Err(LogFailure::NegativeMaxlen) => internal_server_error(),
        Err(LogFailure::Docker(err)) => proxy_docker_error(&state, err),
    }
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

/// `version.current()`: `CASHPILOT_VERSION`, or `dev`.
pub(crate) fn release_current() -> String {
    std::env::var("CASHPILOT_VERSION")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "dev".to_owned())
}

fn is_release_digits(part: &str) -> bool {
    !part.is_empty() && part.len() <= 9 && part.bytes().all(|b| b.is_ascii_digit())
}

/// `version.display(value)`: `v<X.Y...>` for a release, the raw value (or `dev`) otherwise.
pub(crate) fn release_display_of(raw: &str) -> String {
    let trimmed = raw.trim();
    let value = if trimmed.is_empty() { "dev" } else { trimmed };
    let text = value.strip_prefix('v').unwrap_or(value);
    let release = !matches!(text, "" | "dev" | "latest");
    let parts: Vec<&str> = text.split('.').collect();
    if release && parts.len() >= 2 && parts[..2].iter().all(|p| is_release_digits(p)) {
        format!("v{text}")
    } else {
        value.to_owned()
    }
}

/// `orchestrator._self_container`: the worker's own container by hostname, then by its
/// documented name. Any error reads as "not this one".
async fn self_container(state: &WorkerState) -> Option<Value> {
    for candidate in [state.hostname.as_str(), "cashpilot-worker"] {
        if candidate.is_empty() {
            continue;
        }
        let res = state.docker.inspect_container(candidate).await;
        state.record_docker_result(&res);
        if let Ok(c) = res {
            return Some(c);
        }
    }
    None
}

fn compose_label<'a>(c: &'a Value, key: &str) -> &'a str {
    c.pointer("/Config/Labels")
        .and_then(|l| l.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// `_worker_compose_managed`: from the project label; unknown counts as Compose.
fn compose_managed(me: Option<&Value>) -> bool {
    me.is_none_or(|c| !compose_label(c, "com.docker.compose.project").is_empty())
}

fn config_image(c: &Value) -> String {
    c.pointer("/Config/Image")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// This process's effective uid, effective gid and supplementary groups, from
/// `/proc/self/status` (the worker runs on Linux). Only the unix branch of
/// [`raw_socket_usable`] asks.
#[cfg(unix)]
fn process_ids() -> Option<(u32, u32, Vec<u32>)> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let field = |name: &str| -> Option<Vec<u32>> {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .map(|rest| {
                rest.split_whitespace()
                    .filter_map(|v| v.parse().ok())
                    .collect()
            })
    };
    let uid = *field("Uid:")?.get(1)?;
    let gid = *field("Gid:")?.get(1)?;
    Some((uid, gid, field("Groups:").unwrap_or_default()))
}

/// `orchestrator.raw_socket_mounted`: the host's raw Docker socket is in this container.
fn raw_socket_mounted(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata(path).is_ok_and(|m| m.file_type().is_socket())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// `orchestrator.raw_socket_usable`: the raw socket is mounted here and this process may
/// write it (`os.access(W_OK)`), judged by the file's owner, group and mode.
fn raw_socket_usable(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        if !meta.file_type().is_socket() {
            return false;
        }
        let Some((uid, gid, groups)) = process_ids() else {
            // No /proc: connect() succeeds exactly when the socket is writable to us.
            return std::os::unix::net::UnixStream::connect(path).is_ok();
        };
        let mode = meta.mode();
        if uid == 0 {
            return true;
        }
        if meta.uid() == uid {
            mode & 0o200 != 0
        } else if meta.gid() == gid || groups.contains(&meta.gid()) {
            mode & 0o020 != 0
        } else {
            mode & 0o002 != 0
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// `orchestrator.proxy_policy_current`: None when not proxied, else whether the digest the
/// socket proxy wrote matches this worker's policy.
pub(crate) fn proxy_policy_current(state: &WorkerState) -> Option<bool> {
    if !state.docker_proxied {
        return None;
    }
    let Ok(expected) = cashpilot_socket_policy::digest() else {
        return Some(false);
    };
    let Ok(actual) = std::fs::read_to_string(&state.proxy_digest_path) else {
        return Some(false);
    };
    let actual = actual.trim();
    Some(!actual.is_empty() && actual == expected)
}

/// `orchestrator.proxy_policy_fix`: how to bring the proxy's policy up to this image's.
fn proxy_policy_fix(state: &WorkerState, compose_managed: bool) -> Value {
    if proxy_policy_current(state) != Some(false) {
        return Value::Null;
    }
    let trimmed = state.version.trim();
    let current = if trimmed.is_empty() { "dev" } else { trimmed };
    let parts: Vec<&str> = current.split('.').collect();
    let release = parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let tag = if release { current } else { "latest" };
    let reference = if release {
        format!("v{current}")
    } else {
        "main".to_owned()
    };
    let display = release_display_of(current);
    if !compose_managed {
        return json!({
            "kind": "unraid",
            "release": display,
            "command": format!("drumsergio/cashpilot-socket-proxy:{tag}"),
            "url": format!("https://github.com/GeiserX/CashPilot/blob/{reference}/docs/app-stores.md#unraid-community-applications"),
        });
    }
    json!({
        "kind": "compose",
        "release": display,
        "command": "docker compose pull cashpilot-socket-proxy cashpilot-worker",
        "url": format!("https://github.com/GeiserX/CashPilot/blob/{reference}/docker-compose.yml"),
        "recreate": "docker compose up -d --force-recreate cashpilot-socket-proxy cashpilot-worker",
    })
}

/// `orchestrator.docker_access`: `"socket"`, `"proxy"`, or `"proxy_and_socket"`.
pub(crate) fn docker_access_label(state: &WorkerState) -> &'static str {
    if !state.docker_proxied {
        "socket"
    } else if raw_socket_usable(&state.raw_socket) {
        "proxy_and_socket"
    } else {
        "proxy"
    }
}

/// `orchestrator.upgrade_locked`: `CASHPILOT_UPGRADE_MODE` set and not `managed`.
pub(crate) fn upgrade_locked(state: &WorkerState) -> bool {
    match state.upgrade_mode.as_deref() {
        None | Some("") => false,
        Some(raw) => raw.trim().to_lowercase() != "managed",
    }
}

/// `GET /api/update/info`, `orchestrator.self_update_info`: what an update here would do.
async fn api_update_info(State(state): State<Arc<WorkerState>>) -> Response {
    // `_get_client` pings first: an unreachable daemon is the route's 503.
    let ping = state.docker.ping().await;
    state.record_ping_result(&ping);
    if ping.is_err() {
        return detail(
            StatusCode::SERVICE_UNAVAILABLE,
            docker_unreachable_text(&state),
        );
    }
    let locked = upgrade_locked(&state);
    let me = self_container(&state).await;
    let docker_access = if !state.docker_proxied {
        "socket"
    } else if raw_socket_usable(&state.raw_socket) {
        "proxy_and_socket"
    } else {
        "proxy"
    };
    let fix_compose = compose_managed(me.as_ref());
    let mut info = json!({
        "compose_managed": false,
        "working_dir": "",
        "project": "",
        "worker_image": "",
        "ui_image": "",
        "updater_running": false,
        "docker_access": docker_access,
        "proxy_policy_current": proxy_policy_current(&state),
        "proxy_policy_fix": proxy_policy_fix(&state, fix_compose),
        "upgrade_lock": locked,
    });
    if let Some(c) = &me {
        let working_dir = compose_label(c, "com.docker.compose.project.working_dir");
        info["compose_managed"] = json!(!working_dir.is_empty());
        info["working_dir"] = json!(working_dir);
        info["project"] = json!(compose_label(c, "com.docker.compose.project"));
        info["worker_image"] = json!(config_image(c));
    }
    let ui = state.docker.inspect_container("cashpilot-ui").await;
    state.record_docker_result(&ui);
    match ui {
        Ok(c) => info["ui_image"] = json!(config_image(&c)),
        Err(DockerError::NotFound(_)) => {}
        Err(err @ DockerError::Api { .. }) => {
            info["ui_by_hand"] = json!(proxy_refusal(&err).is_some());
        }
        Err(err) => return docker_failure(&state, err),
    }
    let updater = state
        .docker
        .inspect_container(crate::guards::UPDATER_NAME)
        .await;
    state.record_docker_result(&updater);
    match updater {
        Ok(c) => {
            info["updater_running"] =
                json!(c.pointer("/State/Status").and_then(Value::as_str) == Some("running"));
        }
        Err(DockerError::NotFound(_) | DockerError::Api { .. }) => {}
        Err(err) => return docker_failure(&state, err),
    }
    Json(info).into_response()
}
