//! Mutating container lifecycle, deploy, image-check, wallet-seed, and backup/restore routes
//! backed by `DockerClient`, `lenient_json`, and `step_up` HMAC verification.
//!
//! Matches 3.x `app/worker_api.py`:
//! - `POST /api/containers/{slug}/deploy` (line 3213)
//! - `POST /api/containers/{slug}/deploy-checked` (line 3224)
//! - `POST /api/containers/{slug}/restart` (line 3432)
//! - `POST /api/containers/{slug}/stop` (line 3452)
//! - `POST /api/containers/{slug}/start` (line 3468)
//! - `DELETE /api/containers/{slug}` (line 3513)
//! - `DELETE /api/containers/{slug}/instances/{instance}` (line 3621)
//! - `POST /api/containers/{slug}/image-check` (line 3408)
//! - `POST /api/containers/{slug}/wallet-seed` (line 3366)
//! - `POST /api/containers/{slug}/backup` (line 3709)
//! - `POST /api/containers/{slug}/backup/verify` (line 3762)
//! - `POST /api/containers/{slug}/restore` (line 3819)

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cashpilot_worker_runtime::DockerError;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    lenient, lifecycle,
    read_routes::{container_name, parse_path_i64, proxied_earner_name, validate_instance},
    state::{LABEL_INSTANCE, WorkerState},
    step_up,
};

pub fn routes() -> Router<Arc<WorkerState>> {
    Router::new()
        .route("/api/containers/{slug}/deploy", post(api_deploy_container))
        .route(
            "/api/containers/{slug}/deploy-checked",
            post(api_deploy_container_checked),
        )
        .route(
            "/api/containers/{slug}/restart",
            post(api_restart_container),
        )
        .route("/api/containers/{slug}/stop", post(api_stop_container))
        .route("/api/containers/{slug}/start", post(api_start_container))
        .route("/api/containers/{slug}", delete(api_remove_container))
        .route(
            "/api/containers/{slug}/instances/{instance}",
            delete(api_remove_instance),
        )
        .route("/api/containers/{slug}/image-check", post(api_image_check))
        .route("/api/containers/{slug}/wallet-seed", post(api_wallet_seed))
        .route("/api/containers/{slug}/backup", post(api_backup))
        .route(
            "/api/containers/{slug}/backup/verify",
            post(api_backup_verify),
        )
        .route("/api/containers/{slug}/restore", post(api_restore))
}

fn parse_query_bool(
    params: &HashMap<String, String>,
    key: &str,
    default: bool,
) -> Result<bool, (StatusCode, Json<Value>)> {
    let Some(raw) = params.get(key) else {
        return Ok(default);
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "t" | "yes" | "y" | "on" => Ok(true),
        "0" | "false" | "f" | "no" | "n" | "off" => Ok(false),
        _ => Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "detail": [{
                    "type": "bool_parsing",
                    "loc": ["query", key],
                    "msg": "Input should be a valid boolean, unable to interpret input",
                    "input": raw
                }]
            })),
        )),
    }
}

async fn api_start_container(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    lifecycle::start(state, slug, params).await
}

async fn api_stop_container(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    lifecycle::stop(state, slug, params).await
}

async fn api_restart_container(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    lifecycle::restart(state, slug, params).await
}

async fn api_remove_container(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let delete_volumes = match parse_query_bool(&params, "delete_volumes", false) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let allow_delete_critical = match parse_query_bool(&params, "allow_delete_critical", false) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let only_if_restore_unfinished =
        match parse_query_bool(&params, "only_if_restore_unfinished", false) {
            Ok(v) => v,
            Err(err) => return err.into_response(),
        };
    let flags = lifecycle::RemoveFlags {
        delete_volumes,
        allow_delete_critical,
        only_if_restore_unfinished,
        critical_set: params.get("critical_set").cloned(),
    };
    lifecycle::remove_service(state, slug, flags, headers).await
}

async fn api_remove_instance(
    State(state): State<Arc<WorkerState>>,
    Path((slug, raw_instance)): Path<(String, String)>,
) -> Response {
    let instance = match parse_path_i64(&raw_instance, "instance") {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = validate_instance(instance) {
        return err.into_response();
    }
    lifecycle::remove_instance(state, slug, instance).await
}

async fn api_deploy_container(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    lifecycle::deploy(state, slug, body).await
}

async fn api_deploy_container_checked(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    lifecycle::deploy(state, slug, body).await
}

fn is_floating_ref(image_ref: &str) -> bool {
    !image_ref.is_empty() && !image_ref.contains("@sha256:") && !image_ref.starts_with("sha256:")
}

fn repo_digest_for_ref(img: &Value, image_ref: &str) -> String {
    let repo = image_ref
        .split('@')
        .next()
        .unwrap_or(image_ref)
        .split(':')
        .next()
        .unwrap_or(image_ref);
    let Some(digests) = img.get("RepoDigests").and_then(Value::as_array) else {
        return String::new();
    };
    for d in digests {
        if let Some(s) = d.as_str()
            && let Some((_, sha)) = s.split_once('@')
            && (s.starts_with(repo) || digests.len() == 1)
        {
            return sha.to_owned();
        }
    }
    String::new()
}

/// worker_api.api_image_check and log_redaction.redact_urls. A signed
/// request can use any query key. Cutting the raw URL first could leave
/// the login in the result without the @ that identifies it.
fn image_check_error(operation: &str, image: &str, error: DockerError) -> Response {
    static USERINFO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)(\b[a-z][a-z0-9+.-]*://)[^/?#\s@"]+@"#).unwrap());
    static TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d{6,12}:[A-Za-z0-9_-]{30,}").unwrap());
    static PARAM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)((?:token|api[_-]?key|key|secret|password|passwd|pwd|auth|session|sess|cookie|sig|signature)=)[^&\s"']+"#).unwrap()
    });
    static QUERY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)(https?://[^\s?#'"]+)\?[^\s'"]*"#).unwrap());
    let reason = match error {
        DockerError::Api { message, .. } => message,
        other => other.to_string(),
    };
    let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    let message = format!("Could not {operation} {image}: {reason}");
    let clean = USERINFO.replace_all(&message, "${1}<redacted>@");
    let clean = TOKEN.replace_all(&clean, "<redacted>");
    let clean = PARAM.replace_all(&clean, "${1}<redacted>");
    let clean = QUERY.replace_all(&clean, "${1}?<redacted>");
    let message: String = clean.chars().take(400).collect();
    crate::guards::detail(
        StatusCode::BAD_GATEWAY,
        json!({"error":"image_check_failed","message":message}),
    )
}

async fn api_image_check(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
) -> Response {
    // `service_instances`: managed copies only, never a proxied copy, a tunnel or a
    // container that merely carries the service label; a set-aside container is no copy.
    let list_res = lifecycle::service_instances(&state, &slug).await;
    let found = match list_res {
        Ok(items) => items
            .into_iter()
            .filter(|c| {
                let name = crate::guards::name_of(c);
                let set_aside = format!(
                    "{}-replaced",
                    container_name(&slug, crate::guards::instance_of(c))
                );
                !(name == set_aside && c.get("State").and_then(Value::as_str) != Some("running"))
            })
            .collect::<Vec<_>>(),
        Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"detail": "The worker's Docker daemon did not answer."})),
            )
                .into_response();
        }
    };
    if found.is_empty() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("Container for {slug} not found")})),
        )
            .into_response();
    }

    let mut refs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for c in &found {
        let img = c.get("Image").and_then(Value::as_str).unwrap_or("");
        refs.insert(img.to_owned());
    }
    if refs.len() != 1 {
        return Json(json!({
            "floating": false,
            "reason": "its copies run different images"
        }))
        .into_response();
    }
    let image_ref = refs.into_iter().next().unwrap_or_default();
    if !is_floating_ref(&image_ref) {
        return Json(json!({
            "floating": false,
            "ref": image_ref
        }))
        .into_response();
    }

    if let Err(err) = state.docker.pull_image(&image_ref).await {
        return image_check_error("check", &image_ref, err);
    }
    let latest_img = match state.docker.inspect_image(&image_ref).await {
        Ok(v) => v,
        Err(err) => return image_check_error("inspect", &image_ref, err),
    };
    let latest_id = latest_img
        .get("Id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let latest_digest = repo_digest_for_ref(&latest_img, &image_ref);

    let mut copies = Vec::with_capacity(found.len());
    for c in &found {
        let cid = c.get("Id").and_then(Value::as_str).unwrap_or("");
        let status = c.get("State").and_then(Value::as_str).unwrap_or("");
        let image_id = c.get("ImageID").and_then(Value::as_str).unwrap_or("");
        let instance: i64 = c
            .get("Labels")
            .and_then(Value::as_object)
            .and_then(|l| l.get(LABEL_INSTANCE))
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok())
            .unwrap_or(1)
            .max(1);
        let digest = if !image_id.is_empty() {
            state
                .docker
                .inspect_image(image_id)
                .await
                .map(|img| repo_digest_for_ref(&img, &image_ref))
                .unwrap_or_default()
        } else {
            String::new()
        };
        copies.push(json!({
            "instance": instance,
            "container_id": cid,
            "status": status,
            "image_id": image_id,
            "digest": digest,
        }));
    }

    Json(json!({
        "floating": true,
        "ref": image_ref,
        "latest": {
            "id": latest_id,
            "digest": latest_digest,
        },
        "containers": copies,
    }))
    .into_response()
}

async fn api_wallet_seed(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let token = headers
        .get(step_up::APPROVAL_HEADER)
        .and_then(|v| v.to_str().ok());
    let wk = state.auth.worker_key.as_ref().map(|s| s.expose());
    let target = step_up::reveal_target(&slug, &state.client_id);
    if let Err(err) = step_up::check(
        &state.step_up_nonces,
        wk,
        token,
        step_up::ACTION_REVEAL_WALLET_SEED,
        &target,
        None,
    ) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "detail": {
                    "error": "step_up_rejected",
                    "message": format!("{err}. Nothing was read.")
                }
            })),
        )
            .into_response();
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "detail": {
                "error": "wallet_none",
                "message": format!("{slug} keeps no wallet seed")
            }
        })),
    )
        .into_response()
}

async fn api_backup(
    State(_state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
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
    let has_pass = obj
        .get("passphrase")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let has_pub = obj
        .get("recipient_public_key")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if has_pass == has_pub {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": "Supply either passphrase or recipient_public_key, not both and not neither."
            })),
        )
            .into_response();
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "detail": format!("Service {slug} declares no critical volumes to back up")
        })),
    )
        .into_response()
}

async fn api_backup_verify(
    State(_state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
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
    let bundle_b64 = obj.get("bundle_b64").and_then(Value::as_str).unwrap_or("");
    if bundle_b64.is_empty() || STANDARD.decode(bundle_b64).is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "bundle_b64 is missing or not valid base64"})),
        )
            .into_response();
    }
    let has_pass = obj
        .get("passphrase")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let has_priv = obj
        .get("recipient_private_key")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if has_pass == has_priv {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": "Supply either passphrase or recipient_private_key, not both and not neither."
            })),
        )
            .into_response();
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "detail": format!("Service {slug} declares no critical volumes to verify")
        })),
    )
        .into_response()
}

async fn api_restore(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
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
    let bundle_b64 = obj.get("bundle_b64").and_then(Value::as_str).unwrap_or("");
    let Ok(bundle_bytes) = STANDARD.decode(bundle_b64) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "bundle_b64 is missing or not valid base64", "restored": false})),
        )
            .into_response();
    };
    if bundle_bytes.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "bundle_b64 is empty", "restored": false})),
        )
            .into_response();
    }
    let digest = hex::encode(Sha256::digest(&bundle_bytes));
    let token = obj
        .get("step_up_approval")
        .and_then(Value::as_str)
        .or_else(|| {
            headers
                .get(step_up::APPROVAL_HEADER)
                .and_then(|v| v.to_str().ok())
        });
    let wk = state.auth.worker_key.as_ref().map(|s| s.expose());
    let target = step_up::restore_target(&slug, &state.client_id, &digest);
    if let Err(err) = step_up::check(
        &state.step_up_nonces,
        wk,
        token,
        step_up::ACTION_RESTORE,
        &target,
        None,
    ) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "detail": {
                    "error": "step_up_rejected",
                    "message": format!("{err}. Nothing was restored.")
                },
                "restored": false
            })),
        )
            .into_response();
    }
    let _ = proxied_earner_name(&slug, 1);
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "detail": format!("Service {slug} declares no critical volumes to restore"),
            "restored": false
        })),
    )
        .into_response()
}
