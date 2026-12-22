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
    proxy_test::validate(proxy).map_err(|message| detail(StatusCode::BAD_REQUEST, message))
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
    if let Err(resp) = validate_proxied(&state, &slug, proxy_id, obj, earner, proxy).await {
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
    if let Some(parsed) = parsed_opt
        && !matches!(parsed, cashpilot_worker_api::lenient_json::PyJson::Null)
    {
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
        Ok(None) | Ok(Some(cashpilot_worker_api::lenient_json::PyJson::Null)) => {}
        Ok(Some(parsed)) => {
            if let Err(err) =
                lenient::pyjson_to_value_for_shape(&parsed, &lenient::PROXIED_RESTART_SHAPE)
            {
                return err.into_response();
            }
        }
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

fn is_valid_volume_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 255 {
        return false;
    }
    bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn json_truthy(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

/// `_validate_proxied` (`app/worker_api.py:2564-2648`): runs earner & isolation checks in 3.x
/// order, then `validate_deploy_spec`, and checks `proxy` last.
async fn validate_proxied(
    state: &WorkerState,
    slug: &str,
    proxy_id: i64,
    spec: &serde_json::Map<String, Value>,
    earner: &serde_json::Map<String, Value>,
    proxy: &serde_json::Map<String, Value>,
) -> Result<(), Response> {
    let has_ports = earner
        .get("ports")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    let has_net = earner
        .get("network_mode")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if has_ports || has_net {
        return Err(detail(
            StatusCode::BAD_REQUEST,
            t("worker.proxied_copy_cannot_publish_ports", json!({})),
        ));
    }

    let routed = spec.get("routed").and_then(Value::as_bool).unwrap_or(false);
    if !routed && let Some(volumes) = earner.get("volumes").and_then(Value::as_object) {
        let suffix = format!("-p{proxy_id}");
        for source in volumes.keys() {
            if !is_valid_volume_name(source) {
                return Err(detail(
                    StatusCode::BAD_REQUEST,
                    t("worker.proxied_copy_named_volumes_only", json!({})),
                ));
            }
            if !source.ends_with(&suffix) {
                return Err(detail(
                    StatusCode::BAD_REQUEST,
                    t(
                        "worker.proxied_copy_volume_own",
                        json!({"proxy_id": proxy_id.to_string()}),
                    ),
                ));
            }
        }
    }

    let instance = earner.get("instance").and_then(Value::as_i64).unwrap_or(1);
    if instance != 1 {
        return Err(detail(
            StatusCode::BAD_REQUEST,
            t("worker.proxied_copy_has_no_instance", json!({})),
        ));
    }

    let acked: std::collections::BTreeSet<&str> = spec
        .get("acknowledged")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let caps: std::collections::BTreeSet<String> = earner
        .get("cap_add")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    v.as_str().map(|s| {
                        let up = s.to_ascii_uppercase();
                        up.strip_prefix("CAP_").unwrap_or(&up).to_owned()
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let risky: Vec<&str> = ["ALL", "SYS_ADMIN"]
        .into_iter()
        .filter(|c| caps.contains(*c))
        .collect();
    if !risky.is_empty() {
        return Err(detail(
            StatusCode::BAD_REQUEST,
            t(
                "worker.proxied_copy_cannot_hold_could",
                json!({"risky": risky.join(", ")}),
            ),
        ));
    }

    let missing_caps: Vec<&str> = ["NET_ADMIN", "NET_RAW"]
        .into_iter()
        .filter(|c| caps.contains(*c) && !acked.contains(c.to_ascii_lowercase().as_str()))
        .collect();
    if !missing_caps.is_empty() {
        let needs: Vec<String> = missing_caps
            .iter()
            .map(|c| c.to_ascii_lowercase())
            .collect();
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": {
                    "error": "acknowledge_reduced_isolation",
                    "needs": needs,
                    "message": t(
                        "worker.proxied_copy_ack_caps",
                        json!({"caps": missing_caps.join(", ")}),
                    ),
                }
            })),
        )
            .into_response());
    }

    let devices: std::collections::BTreeSet<String> = earner
        .get("devices")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    v.as_str().map(|s| {
                        s.split(':')
                            .next()
                            .unwrap_or("")
                            .trim_end_matches('/')
                            .to_owned()
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if devices.iter().any(|d| d != "/dev/net/tun") {
        return Err(detail(
            StatusCode::BAD_REQUEST,
            t("worker.proxied_copy_gets_no_host", json!({})),
        ));
    }
    if !devices.is_empty() && !acked.contains("tun_device") {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": {
                    "error": "acknowledge_reduced_isolation",
                    "needs": ["tun_device"],
                    "message": t("worker.proxied_copy_ack_tun", json!({})),
                }
            })),
        )
            .into_response());
    }

    if !slug.starts_with("custom-")
        && json_truthy(crate::guards::docker_conf(state, slug).and_then(|d| d.get("gpu")))
    {
        return Err(detail(
            StatusCode::BAD_REQUEST,
            t("worker.proxied_copy_gets_no_gpu", json!({})),
        ));
    }

    let wants_udp =
        json_truthy(crate::guards::docker_conf(state, slug).and_then(|d| d.get("udp_port_range")));
    if wants_udp {
        let kind = proxy.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind != "tailscale" && kind != "wireguard" {
            return Err(detail(
                StatusCode::BAD_REQUEST,
                t("worker.proxied_copy_udp_needs_tailscale", json!({})),
            ));
        }
        if !acked.contains("no_inbound") {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "detail": {
                        "error": "acknowledge_reduced_isolation",
                        "needs": ["no_inbound"],
                        "message": t("worker.proxied_copy_ack_no_inbound", json!({})),
                    }
                })),
            )
                .into_response());
        }
    }

    let proxy_risk = json_truthy(
        crate::guards::service_data(state, slug)
            .and_then(|s| s.get("requirements"))
            .and_then(|r| r.get("proxy_risk")),
    );
    if proxy_risk && !acked.contains("account_risk") {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": {
                    "error": "acknowledge_reduced_isolation",
                    "needs": ["account_risk"],
                    "message": t(
                        "worker.proxied_copy_ack_account_risk",
                        json!({"slug": slug}),
                    ),
                }
            })),
        )
            .into_response());
    }

    crate::lifecycle::validate_deploy_spec(state, slug, earner).await?;
    validate_proxy_object(proxy)
}
