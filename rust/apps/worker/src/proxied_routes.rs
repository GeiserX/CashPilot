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
use serde_json::{Map, Value, json};

use crate::{
    guards::{detail, not_ported},
    i18n::t,
    lenient,
    read_routes::parse_path_i64,
    state::WorkerState,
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

/// The proxied copy paths need `app/proxy_tunnel.py` (the tunnel sidecar, its shared
/// namespace, the start/stop markers and the recovery rules), which this worker does not
/// carry yet. Each such route checks its request as 3.x does and then refuses, before any
/// Docker call, instead of reporting work it did not do. CARRIED in `rust/PLAN.md`.
fn proxied_not_ported(slug: &str, proxy_id: i64) -> Response {
    not_ported(format!(
        "This worker cannot manage the copy of {slug} through proxy {proxy_id} yet: its proxied \
         copy support is not ported. Nothing was changed."
    ))
}

/// Count a running copy deploy for as long as the guard lives (`_copy_deploys`).
struct CopyDeploy<'a> {
    state: &'a WorkerState,
    key: (String, i64),
}

impl Drop for CopyDeploy<'_> {
    fn drop(&mut self) {
        let mut deploys = self
            .state
            .copy_deploys
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = deploys.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                deploys.remove(&self.key);
            }
        }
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
    let val = match lenient::pyjson_to_value_for_shape(&parsed, &lenient::PROXIED_DEPLOY_SHAPE) {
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
    if earner
        .get("image")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        return lenient::validation_error(
            json!(["body", "earner", "image"]),
            "missing",
            "Field required",
        )
        .into_response();
    }
    if earner.get("runtime_choice").is_some_and(|v| !v.is_null()) {
        return detail(
            StatusCode::BAD_REQUEST,
            t("worker.copy_routed_through_proxy_runs", json!({})),
        );
    }
    let key = (slug.clone(), proxy_id);
    {
        let removals = state
            .copy_removals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if removals.get(&key).copied().unwrap_or(0) > 0 {
            return detail(
                StatusCode::CONFLICT,
                t(
                    "worker.removal_through_proxy_running_worker",
                    json!({"slug": slug, "proxy_id": proxy_id}),
                ),
            );
        }
    }
    {
        let mut deploys = state.copy_deploys.lock().unwrap_or_else(|e| e.into_inner());
        *deploys.entry(key.clone()).or_insert(0) += 1;
    }
    let _deploying = CopyDeploy { state: &state, key };
    if let Err(resp) = validate_proxy_object(proxy) {
        return resp;
    }
    proxied_not_ported(&slug, proxy_id)
}

async fn api_proxied_stop(
    State(_state): State<Arc<WorkerState>>,
    Path((slug, raw_proxy_id)): Path<(String, String)>,
) -> Response {
    let proxy_id = match parse_path_i64(&raw_proxy_id, "proxy_id") {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    proxied_not_ported(&slug, proxy_id)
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
        let val = match lenient::pyjson_to_value_for_shape(&parsed, &lenient::PROXIED_START_SHAPE) {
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
                    || !proof
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                    || !ct_eq_secret(proof, &expected_mac)
                {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "detail": {
                                "error": "invalid_proxy_start_approval",
                                "message": t("worker.approval_does_not_match_requested", json!({})),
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
    proxied_not_ported(&slug, proxy_id)
}

async fn api_proxied_restart(
    State(_state): State<Arc<WorkerState>>,
    Path((slug, raw_proxy_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let proxy_id = match parse_path_i64(&raw_proxy_id, "proxy_id") {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    match lenient::parse_optional_body(&body) {
        Ok(Some(parsed)) => {
            if let Err(err) =
                lenient::pyjson_to_value_for_shape(&parsed, &lenient::PROXIED_RESTART_SHAPE)
            {
                return err.into_response();
            }
        }
        Ok(None) => {}
        Err(err) => return err.into_response(),
    }
    proxied_not_ported(&slug, proxy_id)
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
            // 503 keeps the removal pending in the UI, which asks again with each heartbeat.
            return detail(
                StatusCode::SERVICE_UNAVAILABLE,
                t(
                    "worker.deploy_through_proxy_still_running",
                    json!({"slug": slug, "proxy_id": proxy_id}),
                ),
            );
        }
    }
    proxied_not_ported(&slug, proxy_id)
}

async fn api_proxy_test(body: Bytes) -> Response {
    if body.is_empty() || body.trim_ascii() == b"null" {
        return lenient::validation_error(json!(["body"]), "missing", "Field required")
            .into_response();
    }
    let parsed = match lenient::parse_body(&body) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let val = match lenient::pyjson_to_value_for_shape(&parsed, &lenient::PROXY_TEST_SHAPE) {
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
    let proxy = match obj.get("proxy") {
        None => {
            return lenient::validation_error(
                json!(["body", "proxy"]),
                "missing",
                "Field required",
            )
            .into_response();
        }
        Some(Value::Object(proxy)) => proxy,
        _ => {
            return lenient::validation_error(
                json!(["body", "proxy"]),
                "model_attributes_type",
                "Input should be a valid dictionary or object to extract fields from",
            )
            .into_response();
        }
    };
    let errors = cashpilot_worker_api::proxy_errors(proxy);
    if !errors.is_empty() {
        return detail(StatusCode::UNPROCESSABLE_ENTITY, errors);
    }
    if let Err(message) = proxy_test::validate(proxy) {
        return detail(StatusCode::BAD_REQUEST, message);
    }
    // proxy_tunnel.test creates a fresh, credential-provisioned sidecar.
    // An existing tunnel says nothing about the supplied configuration.
    detail(
        StatusCode::INTERNAL_SERVER_ERROR,
        t("worker.proxied_copy_operation_failed", json!({})),
    )
}

mod proxy_test;
