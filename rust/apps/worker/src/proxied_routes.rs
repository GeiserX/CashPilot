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

use std::{collections::BTreeMap, sync::Arc, time::Instant};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{delete, post},
};
use cashpilot_server_auth::ct_eq_secret;
use cashpilot_tunnel_spec::{public_ip, redact};
use serde_json::{Map, Value, json};

use crate::{
    guards::detail,
    i18n::{current_locale, t, with_locale},
    lenient,
    proxy_tunnel::{ProxyError, ops},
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

/// Count a running copy deploy for as long as the guard lives (`_copy_deploys`).
struct CopyDeploy {
    state: Arc<WorkerState>,
    key: (String, i64),
}

impl Drop for CopyDeploy {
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

/// Count a running copy removal for as long as the guard lives (`_copy_removals`).
struct CopyRemoval {
    state: Arc<WorkerState>,
    key: (String, i64),
}

impl Drop for CopyRemoval {
    fn drop(&mut self) {
        let mut removals = self
            .state
            .copy_removals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = removals.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                removals.remove(&self.key);
            }
        }
    }
}

fn old_ui_target_error(
    worker_version: &str,
    expected_explicit: bool,
    then: &str,
) -> Option<Response> {
    if expected_explicit {
        return None;
    }
    let shown =
        if worker_version.is_empty() || worker_version == "dev" || worker_version == "latest" {
            "none"
        } else {
            worker_version
        };
    Some(detail(
        StatusCode::CONFLICT,
        t(
            "worker.worker_runs_replaces_existing_container",
            json!({"version": shown, "then": then}),
        ),
    ))
}

#[allow(clippy::too_many_arguments)]
fn map_proxy_error_response(
    err: ProxyError,
    state: &WorkerState,
    slug: &str,
    proxy_id: i64,
    secrets: &[String],
    report_stopped: bool,
    legacy_start_path: bool,
    expected_explicit: bool,
    then: &str,
) -> Response {
    match err {
        ProxyError::DeployTargetChanged { actual, message } => {
            if legacy_start_path
                && let Some(resp) = old_ui_target_error(&state.version, expected_explicit, then)
            {
                return resp;
            }
            detail(
                StatusCode::CONFLICT,
                json!({
                    "error": "deploy_target_changed",
                    "message": redact::redact(&message, secrets),
                    "current_container": actual,
                }),
            )
        }
        ProxyError::StartTargetsChanged { targets } => {
            if legacy_start_path
                && let Some(resp) = old_ui_target_error(&state.version, expected_explicit, then)
            {
                return resp;
            }
            let approval =
                step_up::sign_proxy_start(&state.proxy_start_key, slug, proxy_id, &targets);
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "detail": {
                        "error": "confirm_proxy_start_targets",
                        "message": "Starting this copy requires replacing the listed containers in its shared tunnel.",
                        "expected_containers": targets,
                        "group_approval": approval,
                    }
                })),
            )
                .into_response()
        }
        ProxyError::Tunnel {
            status: StatusCode::CONFLICT,
            message,
        } => {
            if let Ok(mut parsed) = serde_json::from_str::<Value>(&message)
                && parsed.get("error").and_then(Value::as_str) == Some("routed_copy_may_exist")
            {
                if let Some(msg) = parsed.get("message").and_then(Value::as_str) {
                    let redacted = redact::redact(msg, secrets);
                    parsed["message"] = Value::String(redacted);
                }
                return detail(StatusCode::CONFLICT, parsed);
            }
            detail(StatusCode::CONFLICT, redact::redact(&message, secrets))
        }
        other => other.into_response(secrets, report_stopped),
    }
}

async fn api_proxied_deploy(
    State(state): State<Arc<WorkerState>>,
    Path((slug, raw_proxy_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let deadline = Instant::now() + state.deploy_deadline;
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
    {
        let mut starts = state.copy_starts.lock().unwrap_or_else(|e| e.into_inner());
        *starts.entry(key.clone()).or_insert(0) += 1;
    }
    let deploying_guard = CopyDeploy {
        state: state.clone(),
        key,
    };
    if let Err(resp) = validate_proxied(&state, &slug, proxy_id, obj, earner, proxy).await {
        return resp;
    }
    // Critical spec check runs last: it spends the signed step-up approval, which
    // any refusal above must not consume.
    let critical_spec = crate::proxy_tunnel::ops::build_proxied_deploy_spec(earner, "", None);
    if let Err(crate::deploy::DeployError::Response(resp)) =
        crate::deploy::validate_critical_spec(&state, &slug, &critical_spec)
    {
        return resp;
    }

    let locale = current_locale();
    let routed = obj.get("routed").and_then(Value::as_bool).unwrap_or(false);
    let only_if_running = obj
        .get("only_if_running")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let expected_explicit = obj.contains_key("expected_container");
    let expected_container = obj
        .get("expected_container")
        .and_then(Value::as_str)
        .unwrap_or("none")
        .to_owned();
    let earner_owned = earner.clone();
    let proxy_owned = proxy.clone();
    let secrets = redact::proxy_secret_values(&proxy_owned);
    let state_task = state.clone();
    let slug_task = slug.clone();

    let handle = tokio::spawn(with_locale(locale, async move {
        let _cleanup = state_task.register_cleanup_task(format!(
            "proxied deploy of {}",
            cashpilot_tunnel_spec::earner_name(&slug_task, proxy_id)
        ));
        let _guard = deploying_guard;
        let own_ip = ops::own_egress_ip_for_copy(
            &state_task,
            &cashpilot_tunnel_spec::earner_name(&slug_task, proxy_id),
        )
        .await;
        let res = if routed {
            ops::deploy_routed(
                &state_task,
                &slug_task,
                proxy_id,
                &earner_owned,
                &proxy_owned,
                own_ip.as_deref(),
                only_if_running,
                deadline,
                Some(expected_container.as_str()),
            )
            .await
        } else {
            ops::deploy(
                &state_task,
                &slug_task,
                proxy_id,
                &earner_owned,
                &proxy_owned,
                own_ip.as_deref(),
                only_if_running,
                Some(expected_container.as_str()),
                deadline,
            )
            .await
        };
        match res {
            Ok(mut out) => {
                if let Some(m) = out.as_object_mut() {
                    m.insert("status".to_owned(), json!("deployed"));
                }
                Json(out).into_response()
            }
            Err(err) => map_proxy_error_response(
                err,
                &state_task,
                &slug_task,
                proxy_id,
                &secrets,
                false,
                true,
                expected_explicit,
                "redeploy",
            ),
        }
    }));

    match handle.await {
        Ok(resp) => resp,
        Err(_) => detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            t("worker.proxied_copy_operation_failed", json!({})),
        ),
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
    let locale = current_locale();
    let state_task = state.clone();
    let slug_task = slug.clone();
    let handle = tokio::spawn(with_locale(locale, async move {
        let _cleanup = state_task.register_cleanup_task(format!(
            "proxied stop of {}",
            cashpilot_tunnel_spec::earner_name(&slug_task, proxy_id)
        ));
        match ops::stop(&state_task, &slug_task, proxy_id).await {
            Ok(mut out) => {
                if let Some(m) = out.as_object_mut() {
                    m.insert("status".to_owned(), json!("stopped"));
                }
                Json(out).into_response()
            }
            Err(err) => err.into_response(&[], false),
        }
    }));
    match handle.await {
        Ok(resp) => resp,
        Err(_) => detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            t("worker.proxied_copy_operation_failed", json!({})),
        ),
    }
}

async fn api_proxied_start(
    State(state): State<Arc<WorkerState>>,
    uri: Uri,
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
    let mut proxy_owned: Option<Map<String, Value>> = None;
    let mut expected_container: Option<String> = None;
    let mut expected_explicit = false;
    let mut expected_containers: Option<BTreeMap<String, String>> = None;
    let mut unless_tripped = false;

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
                expected_containers = Some(targets);
            }
            if let Some(proxy) = obj.get("proxy").and_then(Value::as_object) {
                if let Err(resp) = validate_proxy_object(proxy) {
                    return resp;
                }
                proxy_owned = Some(proxy.clone());
            }
            if obj.contains_key("expected_container") {
                expected_explicit = true;
                expected_container = obj
                    .get("expected_container")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
            }
            unless_tripped = obj
                .get("unless_tripped")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        }
    }

    let legacy_start_path = uri.path().ends_with("/start");
    let locale = current_locale();
    let secrets = proxy_owned
        .as_ref()
        .map(redact::proxy_secret_values)
        .unwrap_or_default();
    let state_task = state.clone();
    let slug_task = slug.clone();

    let handle = tokio::spawn(with_locale(locale, async move {
        let _cleanup = state_task.register_cleanup_task(format!(
            "proxied start of {}",
            cashpilot_tunnel_spec::earner_name(&slug_task, proxy_id)
        ));
        let name = cashpilot_tunnel_spec::earner_name(&slug_task, proxy_id);
        let own_ip = if proxy_owned.is_some()
            || crate::proxy_tunnel::watchdog::held_by_watchdog(&state_task, &name)
        {
            ops::own_egress_ip_for_copy(&state_task, &name).await
        } else {
            None
        };
        match ops::start(
            &state_task,
            &slug_task,
            proxy_id,
            proxy_owned.as_ref(),
            own_ip.as_deref(),
            expected_container.as_deref(),
            expected_containers.as_ref(),
            unless_tripped,
        )
        .await
        {
            Ok(mut out) => {
                if let Some(m) = out.as_object_mut() {
                    m.insert("status".to_owned(), json!("started"));
                }
                Json(out).into_response()
            }
            Err(err) => map_proxy_error_response(
                err,
                &state_task,
                &slug_task,
                proxy_id,
                &secrets,
                false,
                legacy_start_path,
                expected_explicit,
                "start",
            ),
        }
    }));

    match handle.await {
        Ok(resp) => resp,
        Err(_) => detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            t("worker.proxied_copy_operation_failed", json!({})),
        ),
    }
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
    let mut report_stopped = false;
    match lenient::parse_optional_body(&body) {
        Ok(None) | Ok(Some(cashpilot_worker_api::lenient_json::PyJson::Null)) => {}
        Ok(Some(parsed)) => {
            match lenient::pyjson_to_value_for_shape(&parsed, &lenient::PROXIED_RESTART_SHAPE) {
                Ok(v) => {
                    report_stopped = v
                        .get("report_stopped")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                }
                Err(err) => return err.into_response(),
            }
        }
        Err(err) => return err.into_response(),
    }
    let locale = current_locale();
    let state_task = state.clone();
    let slug_task = slug.clone();
    let handle = tokio::spawn(with_locale(locale, async move {
        let _cleanup = state_task.register_cleanup_task(format!(
            "proxied restart of {}",
            cashpilot_tunnel_spec::earner_name(&slug_task, proxy_id)
        ));
        match ops::restart(&state_task, &slug_task, proxy_id).await {
            Ok(mut out) => {
                if let Some(m) = out.as_object_mut() {
                    m.insert("status".to_owned(), json!("restarted"));
                }
                Json(out).into_response()
            }
            Err(err) => err.into_response(&[], report_stopped),
        }
    }));
    match handle.await {
        Ok(resp) => resp,
        Err(_) => detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            t("worker.proxied_copy_operation_failed", json!({})),
        ),
    }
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
            return detail(
                StatusCode::SERVICE_UNAVAILABLE,
                t(
                    "worker.deploy_through_proxy_still_running",
                    json!({"slug": slug, "proxy_id": proxy_id}),
                ),
            );
        }
    }
    {
        let mut removals = state
            .copy_removals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *removals.entry(key.clone()).or_insert(0) += 1;
    }
    let removal_guard = CopyRemoval {
        state: state.clone(),
        key,
    };
    let locale = current_locale();
    let state_task = state.clone();
    let slug_task = slug.clone();
    let handle = tokio::spawn(with_locale(locale, async move {
        let _cleanup = state_task.register_cleanup_task(format!(
            "proxied remove of {}",
            cashpilot_tunnel_spec::earner_name(&slug_task, proxy_id)
        ));
        let _guard = removal_guard;
        match ops::remove(&state_task, &slug_task, proxy_id).await {
            Ok(removed) => {
                Json(json!({"status": "removed", "containers": removed})).into_response()
            }
            Err(err) => err.into_response(&[], false),
        }
    }));
    match handle.await {
        Ok(resp) => resp,
        Err(_) => detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            t("worker.proxied_copy_operation_failed", json!({})),
        ),
    }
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

    let locale = current_locale();
    let proxy_owned = proxy.clone();
    let secrets = redact::proxy_secret_values(&proxy_owned);
    let state_task = state.clone();
    let handle = tokio::spawn(with_locale(locale, async move {
        let _cleanup = state_task.register_cleanup_task("proxied test".to_owned());
        let own_ip = ops::own_egress_ip_async(&state_task).await;
        match ops::test_proxy(&state_task, &proxy_owned, own_ip.as_deref()).await {
            Ok(result) => {
                let ip_str = result.get("ip").and_then(Value::as_str);
                if public_ip(ip_str).is_none() {
                    return detail(
                        StatusCode::CONFLICT,
                        t("worker.tunnel_came_up_but_exit", json!({})),
                    );
                }
                Json(json!({
                    "exit_ip": result["ip"],
                    "country": result.get("country").and_then(Value::as_str).unwrap_or(""),
                    "ms": result.get("ms"),
                }))
                .into_response()
            }
            Err(err) => err.into_response(&secrets, false),
        }
    }));
    match handle.await {
        Ok(resp) => resp,
        Err(_) => detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            t("worker.proxied_copy_operation_failed", json!({})),
        ),
    }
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
