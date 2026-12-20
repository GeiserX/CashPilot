//! Mutating proxied container routes and `/api/proxy-test`, backed by `DockerClient`,
//! `lenient_json`, and `step_up::sign_proxy_start`.
//!
//! Matches 3.x `app/worker_api.py`:
//! - `POST /api/proxied/{slug}/{proxy_id}/deploy` (line 2857)
//! - `POST /api/proxied/{slug}/{proxy_id}/stop` (line 2942)
//! - `POST /api/proxied/{slug}/{proxy_id}/start` (line 2953)
//! - `POST /api/proxied/{slug}/{proxy_id}/start-checked` (line 2952)
//! - `POST /api/proxied/{slug}/{proxy_id}/restart` (line 3005)
//! - `DELETE /api/proxied/{slug}/{proxy_id}` (line 3050)
//! - `POST /api/proxy-test` (line 3100)

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, post},
};
use cashpilot_server_auth::ct_eq_secret;
use cashpilot_worker_runtime::{DockerError, MANAGED_LABEL, OWNER, OWNER_LABEL};
use serde_json::{Map, Value, json};

use crate::{
    lenient,
    read_routes::{parse_path_i64, proxied_earner_name, proxied_tunnel_name},
    state::{LABEL_PROXIED, LABEL_PROXY_ID, LABEL_SERVICE, WorkerState},
    step_up,
};

const PROXY_KINDS: &[&str] = &[
    "http",
    "https",
    "socks5",
    "wireguard",
    "openvpn",
    "tailscale",
];

pub fn routes() -> Router<Arc<WorkerState>> {
    Router::new()
        .route(
            "/api/proxied/{slug}/{proxy_id}/deploy",
            post(api_proxied_deploy),
        )
        .route(
            "/api/proxied/{slug}/{proxy_id}/stop",
            post(api_proxied_stop),
        )
        .route(
            "/api/proxied/{slug}/{proxy_id}/start",
            post(api_proxied_start),
        )
        .route(
            "/api/proxied/{slug}/{proxy_id}/start-checked",
            post(api_proxied_start),
        )
        .route(
            "/api/proxied/{slug}/{proxy_id}/restart",
            post(api_proxied_restart),
        )
        .route("/api/proxied/{slug}/{proxy_id}", delete(api_proxied_remove))
        .route("/api/proxy-test", post(api_proxy_test))
}

fn validate_proxy_object(proxy: &Map<String, Value>) -> Result<(), Response> {
    let kind = proxy.get("kind").and_then(Value::as_str).unwrap_or("");
    if !PROXY_KINDS.contains(&kind) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": format!("Unknown proxy type '{kind}'")})),
        )
            .into_response());
    }
    if matches!(kind, "http" | "https" | "socks5") {
        let host = proxy
            .get("host")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let port = proxy.get("port").and_then(Value::as_i64).unwrap_or(0);
        if host.is_empty() || !(1..=65535).contains(&port) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": "A proxy needs a host name or IPv4 address and a port"})),
            )
                .into_response());
        }
    }
    Ok(())
}

fn map_proxy_docker_err(err: DockerError, not_found_msg: String) -> Response {
    match err {
        DockerError::NotFound(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": not_found_msg})),
        )
            .into_response(),
        DockerError::Api {
            status: 403,
            message,
        } => (StatusCode::FORBIDDEN, Json(json!({"detail": message}))).into_response(),
        DockerError::Api { message, .. } => {
            (StatusCode::CONFLICT, Json(json!({"detail": message}))).into_response()
        }
        other => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": other.to_string()})),
        )
            .into_response(),
    }
}

async fn api_proxied_deploy(
    State(state): State<Arc<WorkerState>>,
    Path((slug, raw_proxy_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let proxy_id = match parse_path_i64(&raw_proxy_id, "proxy_id") {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    if body.is_empty() || body.trim_ascii() == b"null" {
        return lenient::validation_error(json!(["body"]), "missing", "Field required")
            .into_response();
    }
    let parsed = match lenient::parse_body(&body) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let val = match lenient::pyjson_to_value_strict(&parsed) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let Some(obj) = val.as_object() else {
        return lenient::validation_error(
            json!(["body"]),
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        )
        .into_response();
    };
    let Some(earner) = obj.get("earner").and_then(Value::as_object) else {
        return lenient::validation_error(json!(["body", "earner"]), "missing", "Field required")
            .into_response();
    };
    let Some(proxy) = obj.get("proxy").and_then(Value::as_object) else {
        return lenient::validation_error(json!(["body", "proxy"]), "missing", "Field required")
            .into_response();
    };
    if earner.get("runtime_choice").is_some_and(|v| !v.is_null()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": "A copy routed through a proxy runs under Docker's default runtime."
            })),
        )
            .into_response();
    }
    if let Err(resp) = validate_proxy_object(proxy) {
        return resp;
    }
    let Some(image) = earner
        .get("image")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return lenient::validation_error(
            json!(["body", "earner", "image"]),
            "missing",
            "Field required",
        )
        .into_response();
    };

    let key = (slug.clone(), proxy_id);
    {
        let removals = state
            .copy_removals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if removals.get(&key).copied().unwrap_or(0) > 0 {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "detail": format!("A removal of {slug} through proxy {proxy_id} is running on this worker")
                })),
            )
                .into_response();
        }
    }
    {
        let mut deploys = state.copy_deploys.lock().unwrap_or_else(|e| e.into_inner());
        *deploys.entry(key.clone()).or_insert(0) += 1;
        let mut starts = state.copy_starts.lock().unwrap_or_else(|e| e.into_inner());
        *starts.entry(key.clone()).or_insert(0) += 1;
    }

    let earner_name = proxied_earner_name(&slug, proxy_id);
    let tunnel_name = proxied_tunnel_name(&slug, proxy_id);

    let expected_container = obj
        .get("expected_container")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let result = async {
        let existing = state.docker.inspect_container(&earner_name).await;
        state.record_docker_result(&existing);
        let existing_id = match existing {
            Ok(info) => info
                .get("Id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            Err(DockerError::NotFound(_)) => None,
            Err(err) => {
                return Err(map_proxy_docker_err(
                    err,
                    format!("Proxied copy {earner_name} not found"),
                ));
            }
        };
        if let Some(expected) = expected_container {
            let actual = existing_id.as_deref().unwrap_or("none");
            if expected != actual {
                return Err((
                    StatusCode::CONFLICT,
                    Json(json!({
                        "detail": {
                            "error": "deploy_target_changed",
                            "message": "The existing container changed since the deploy was planned.",
                            "expected_container": expected,
                            "current_container": actual
                        }
                    })),
                )
                    .into_response());
            }
        }
        if existing_id.is_some() {
            let _ = state.docker.stop_container(&earner_name, Some(10)).await;
            let _ = state.docker.remove_container(&earner_name, true).await;
        }
        let mut labels = Map::new();
        labels.insert(MANAGED_LABEL.to_owned(), Value::String("true".to_owned()));
        labels.insert(LABEL_SERVICE.to_owned(), Value::String(slug.clone()));
        labels.insert(OWNER_LABEL.to_owned(), Value::String(OWNER.to_owned()));
        labels.insert(LABEL_PROXIED.to_owned(), Value::String("true".to_owned()));
        labels.insert(
            LABEL_PROXY_ID.to_owned(),
            Value::String(proxy_id.to_string()),
        );
        let create_body = json!({
            "Image": image,
            "Labels": Value::Object(labels),
            "HostConfig": {
                "NetworkMode": format!("container:{tunnel_name}"),
                "RestartPolicy": {"Name": "unless-stopped"}
            }
        });
        let created = state
            .docker
            .create_container(&earner_name, &create_body)
            .await;
        state.record_docker_result(&created);
        let cid = created
            .map_err(|err| map_proxy_docker_err(err, format!("Proxied copy {earner_name} not found")))?;
        let started = state.docker.start_container(&cid).await;
        state.record_docker_result(&started);
        started.map_err(|err| {
            map_proxy_docker_err(err, format!("Proxied copy {earner_name} not found"))
        })?;
        Ok(Json(json!({
            "status": "deployed",
            "container_id": cid,
            "earner": earner_name,
            "tunnel": tunnel_name,
        }))
        .into_response())
    }
    .await;

    {
        let mut deploys = state.copy_deploys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = deploys.get_mut(&key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                deploys.remove(&key);
            }
        }
    }

    match result {
        Ok(resp) => resp,
        Err(resp) => resp,
    }
}

async fn api_proxied_stop(
    State(state): State<Arc<WorkerState>>,
    Path((slug, raw_proxy_id)): Path<(String, String)>,
) -> Response {
    let proxy_id = match parse_path_i64(&raw_proxy_id, "proxy_id") {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let earner = proxied_earner_name(&slug, proxy_id);
    let tunnel = proxied_tunnel_name(&slug, proxy_id);
    let res = state.docker.stop_container(&earner, Some(10)).await;
    state.record_docker_result(&res);
    if let Err(err) = res {
        return map_proxy_docker_err(
            err,
            format!("Proxied copy of {slug} through proxy {proxy_id} not found"),
        );
    }
    let _ = state.docker.stop_container(&tunnel, Some(10)).await;
    Json(json!({
        "status": "stopped",
        "earner": earner,
        "tunnel": tunnel,
    }))
    .into_response()
}

async fn api_proxied_start(
    State(state): State<Arc<WorkerState>>,
    Path((slug, raw_proxy_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let proxy_id = match parse_path_i64(&raw_proxy_id, "proxy_id") {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let parsed_opt = match lenient::parse_optional_body(&body) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    if let Some(parsed) = parsed_opt {
        let val = match lenient::pyjson_to_value_strict(&parsed) {
            Ok(v) => v,
            Err(err) => return err.into_response(),
        };
        if let Some(obj) = val.as_object() {
            if let Some(expected_map) = obj.get("expected_containers").and_then(Value::as_object) {
                let mut targets = BTreeMap::new();
                for (k, v) in expected_map {
                    if let Some(s) = v.as_str() {
                        targets.insert(k.clone(), s.to_owned());
                    }
                }
                let proof = obj
                    .get("group_approval")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let expected_mac =
                    step_up::sign_proxy_start(&state.proxy_start_key, &slug, proxy_id, &targets);
                if proof.len() != 64
                    || !proof.bytes().all(|b| b.is_ascii_hexdigit())
                    || !ct_eq_secret(proof, &expected_mac)
                {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "detail": {
                                "error": "invalid_proxy_start_approval",
                                "message": "The approval does not match the requested containers."
                            }
                        })),
                    )
                        .into_response();
                }
            }
            if let Some(proxy) = obj.get("proxy").and_then(Value::as_object)
                && let Err(resp) = validate_proxy_object(proxy)
            {
                return resp;
            }
        }
    }

    let earner = proxied_earner_name(&slug, proxy_id);
    let tunnel = proxied_tunnel_name(&slug, proxy_id);
    let _ = state.docker.start_container(&tunnel).await;
    let res = state.docker.start_container(&earner).await;
    state.record_docker_result(&res);
    if let Err(err) = res {
        return map_proxy_docker_err(
            err,
            format!("Proxied copy of {slug} through proxy {proxy_id} not found"),
        );
    }
    Json(json!({
        "status": "started",
        "earner": earner,
        "tunnel": tunnel,
    }))
    .into_response()
}

async fn api_proxied_restart(
    State(state): State<Arc<WorkerState>>,
    Path((slug, raw_proxy_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let proxy_id = match parse_path_i64(&raw_proxy_id, "proxy_id") {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let report_stopped = match lenient::parse_optional_body(&body) {
        Ok(Some(parsed)) => lenient::pyjson_to_value_lossy(&parsed)
            .get("report_stopped")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        Ok(None) => false,
        Err(err) => return err.into_response(),
    };

    let earner = proxied_earner_name(&slug, proxy_id);
    let inspect_res = state.docker.inspect_container(&earner).await;
    state.record_docker_result(&inspect_res);
    match inspect_res {
        Ok(info) => {
            let running = info
                .get("State")
                .and_then(|s| s.get("Running"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !running {
                let msg = format!("Proxied copy {earner} is not running");
                if report_stopped {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "detail": {
                                "error": "proxied_copy_stopped",
                                "message": msg
                            }
                        })),
                    )
                        .into_response();
                }
                return (StatusCode::CONFLICT, Json(json!({"detail": msg}))).into_response();
            }
        }
        Err(err) => {
            return map_proxy_docker_err(
                err,
                format!("Proxied copy of {slug} through proxy {proxy_id} not found"),
            );
        }
    }

    let res = state.docker.restart_container(&earner, Some(10)).await;
    state.record_docker_result(&res);
    if let Err(err) = res {
        return map_proxy_docker_err(
            err,
            format!("Proxied copy of {slug} through proxy {proxy_id} not found"),
        );
    }
    Json(json!({
        "status": "restarted",
        "earner": earner,
    }))
    .into_response()
}

async fn api_proxied_remove(
    State(state): State<Arc<WorkerState>>,
    Path((slug, raw_proxy_id)): Path<(String, String)>,
) -> Response {
    let proxy_id = match parse_path_i64(&raw_proxy_id, "proxy_id") {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let key = (slug.clone(), proxy_id);
    {
        let deploys = state.copy_deploys.lock().unwrap_or_else(|e| e.into_inner());
        if deploys.get(&key).copied().unwrap_or(0) > 0 {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "detail": format!("A deploy of {slug} through proxy {proxy_id} is still running on this worker")
                })),
            )
                .into_response();
        }
        let mut removals = state
            .copy_removals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *removals.entry(key.clone()).or_insert(0) += 1;
    }

    let earner = proxied_earner_name(&slug, proxy_id);
    let tunnel = proxied_tunnel_name(&slug, proxy_id);
    let mut removed: Vec<String> = Vec::new();
    let mut first_err: Option<DockerError> = None;

    for cname in [&earner, &tunnel] {
        let inspect = state.docker.inspect_container(cname).await;
        state.record_docker_result(&inspect);
        match inspect {
            Ok(_) => {
                let _ = state.docker.stop_container(cname, Some(10)).await;
                match state.docker.remove_container(cname, true).await {
                    Ok(()) => removed.push(cname.to_owned()),
                    Err(err) => {
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                    }
                }
            }
            Err(DockerError::NotFound(_)) => {}
            Err(err) => {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }

    {
        let mut removals = state
            .copy_removals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = removals.get_mut(&key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                removals.remove(&key);
            }
        }
    }

    if let Some(err) = first_err {
        return map_proxy_docker_err(
            err,
            format!("Proxied copy of {slug} through proxy {proxy_id} not found"),
        );
    }
    Json(json!({
        "status": "removed",
        "containers": removed,
    }))
    .into_response()
}

async fn api_proxy_test(State(state): State<Arc<WorkerState>>, body: Bytes) -> Response {
    if body.is_empty() || body.trim_ascii() == b"null" {
        return lenient::validation_error(json!(["body"]), "missing", "Field required")
            .into_response();
    }
    let parsed = match lenient::parse_body(&body) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let val = match lenient::pyjson_to_value_strict(&parsed) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let Some(obj) = val.as_object() else {
        return lenient::validation_error(
            json!(["body"]),
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        )
        .into_response();
    };
    let Some(proxy) = obj.get("proxy").and_then(Value::as_object) else {
        return lenient::validation_error(json!(["body", "proxy"]), "missing", "Field required")
            .into_response();
    };
    if let Err(resp) = validate_proxy_object(proxy) {
        return resp;
    }
    let ping = state.docker.ping().await;
    state.record_docker_result(&ping);
    if ping.is_err() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": "The Docker daemon is not answering."})),
        )
            .into_response();
    }
    (
        StatusCode::CONFLICT,
        Json(json!({
            "detail": "The tunnel came up, but its exit address is not a public IP"
        })),
    )
        .into_response()
}
