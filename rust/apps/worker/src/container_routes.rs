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
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, Query, State},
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
    deploy, guards,
    i18n::t,
    lenient, lifecycle,
    read_routes::{container_name, parse_path_i64, validate_instance},
    restore,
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
        .route(
            "/api/containers/{slug}/wallet-seed",
            post(crate::wallet_seed::api_wallet_seed),
        )
        .route(
            "/api/containers/{slug}/backup",
            post(crate::state_backup::api_backup),
        )
        .route(
            "/api/containers/{slug}/backup/verify",
            // 3.x reads this body whole, with no limit (rust/PLAN.md section 7): a bundle of
            // the largest export must fit, so it gets the restore cap, not axum's 2 MiB.
            post(crate::state_backup::api_backup_verify)
                .layer(DefaultBodyLimit::max(crate::state_backup::MAX_RESTORE_BODY)),
        )
        // `api_restore` counts the body itself, as `_read_capped` does.
        .route(
            "/api/containers/{slug}/restore",
            post(api_restore).layer(DefaultBodyLimit::disable()),
        )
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
    crate::deploy::handle_deploy(state, slug, body, true).await
}

async fn api_deploy_container_checked(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    crate::deploy::handle_deploy(state, slug, body, false).await
}

fn is_floating_ref(image_ref: &str) -> bool {
    !image_ref.is_empty() && !image_ref.contains("@sha256:") && !image_ref.starts_with("sha256:")
}

/// `orchestrator._repo_name`: a repository as Docker Hub spells it in full, so two spellings
/// of one repository compare equal.
fn repo_name(name: &str) -> String {
    let mut parts: Vec<&str> = name.split('/').collect();
    if parts[0] == "index.docker.io" {
        parts[0] = "docker.io";
    }
    if parts.len() == 1
        || (!parts[0].contains('.') && !parts[0].contains(':') && parts[0] != "localhost")
    {
        parts.insert(0, "docker.io");
    }
    if parts[0] == "docker.io" && parts.len() == 2 {
        parts.insert(1, "library");
    }
    parts.join("/")
}

/// `orchestrator._repo_digest`: the registry digest `img` was pulled as for the repository of
/// `image_ref`, or "" when none is that repository's: no digest beats a wrong one.
fn repo_digest_for_ref(img: &Value, image_ref: &str) -> String {
    // The tag goes, a registry port stays: only a colon after the last slash starts a tag.
    let repo = match image_ref.rfind(':') {
        Some(colon) if Some(colon) > image_ref.rfind('/') => &image_ref[..colon],
        _ => image_ref,
    };
    let want = repo_name(repo);
    img.get("RepoDigests")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|d| d.split_once('@'))
        .find(|(name, _)| repo_name(name) == want)
        .map(|(_, sha)| sha.to_owned())
        .unwrap_or_default()
}

/// worker_api.api_image_check and log_redaction.redact_urls. A signed
/// request can use any query key. Cutting the raw URL first could leave
/// the login in the result without the @ that identifies it.
/// 3.x's answer to a `DockerException` on the image check (`worker_api.api_image_check`).
fn docker_did_not_answer() -> Response {
    crate::guards::detail(
        StatusCode::SERVICE_UNAVAILABLE,
        "The worker's Docker daemon did not answer.",
    )
}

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
        Err(_) => return docker_did_not_answer(),
    };
    if found.is_empty() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("Container for {slug} not found")})),
        )
            .into_response();
    }

    // 3.x `orchestrator.check_image` reads each inspected container's `Config.Image` (not
    // the list's `Image`, which Docker rewrites to the old `sha256:...` ID once a tag moves).
    let mut refs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for c in &found {
        let cid = c.get("Id").and_then(Value::as_str).unwrap_or("");
        if cid.is_empty() {
            return docker_did_not_answer();
        }
        let inspect_res = state.docker.inspect_container(cid).await;
        state.record_docker_result(&inspect_res);
        let Ok(inspected) = inspect_res else {
            return docker_did_not_answer();
        };
        let img = inspected
            .pointer("/Config/Image")
            .and_then(Value::as_str)
            .unwrap_or("");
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

    match state
        .pull_image_shared(&image_ref, state.image_check_timeout)
        .await
    {
        Ok(()) => {}
        // A pull stream line that is not JSON: docker-py cannot decode it, and 3.x answers
        // the DockerException with 503.
        Err(DockerError::Protocol(_) | DockerError::Connect(_)) => return docker_did_not_answer(),
        Err(DockerError::Timeout) => {
            return image_check_error(
                "check",
                &image_ref,
                DockerError::Api {
                    status: 502,
                    message: format!(
                        "the pull took longer than {} s",
                        state.image_check_timeout.as_secs()
                    ),
                },
            );
        }
        Err(err) => return image_check_error("check", &image_ref, err),
    }
    let latest_img = match state.docker.inspect_image(&image_ref).await {
        Ok(v) => v,
        Err(DockerError::Connect(_) | DockerError::Protocol(_) | DockerError::NotFound(_)) => {
            return docker_did_not_answer();
        }
        Err(err) => return image_check_error("inspect", &image_ref, err),
    };
    // Deliberate deviation (rust/PLAN.md section 7): 3.x reports an image with no id as the
    // newest build (`"latest": {"id": null}`). An image Docker cannot name is no answer, so
    // the check refuses it as it refuses an undecodable reply.
    let Some(latest_id) = latest_img
        .get("Id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
    else {
        return docker_did_not_answer();
    };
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
        let mut copy = json!({
            "instance": instance,
            "container_id": cid,
            "status": status,
            "image_id": image_id,
            "digest": digest,
        });
        // Running under its set-aside name: started by hand after an update could not give it
        // its name back. The update consumer skips it rather than updating it.
        if crate::guards::name_of(c) == format!("{}-replaced", container_name(&slug, instance)) {
            copy["set_aside"] = json!(true);
        }
        copies.push(copy);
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

fn py_repr_value(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_owned(),
        Some(Value::String(s)) => guards::py_repr(s),
        Some(Value::Bool(true)) => "True".to_owned(),
        Some(Value::Bool(false)) => "False".to_owned(),
        Some(other) => other.to_string(),
    }
}

async fn api_restore(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    // `_read_capped(request, MAX_RESTORE_BODY)`: refuse declared or streamed bodies over the cap.
    if let Some(declared) = headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        && !declared.is_empty()
        && declared.bytes().all(|b| b.is_ascii_digit())
        && declared
            .parse::<usize>()
            .is_ok_and(|n| n > crate::state_backup::MAX_RESTORE_BODY)
    {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({"detail": t("worker.restore_request_larger_than_any", json!({}))})),
        )
            .into_response();
    }
    let Ok(body) = axum::body::to_bytes(body, crate::state_backup::MAX_RESTORE_BODY).await else {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({"detail": t("worker.restore_request_larger_than_any", json!({}))})),
        )
            .into_response();
    };
    // `api_restore` reads the body with `json.loads` by hand: a body too deep to parse raises
    // `RecursionError`, which its `except ValueError` does not catch, so 3.x answers 500.
    let parsed = match lenient::parse_body_checked(&body) {
        Ok(v) => v,
        Err(lenient::BodyError::TooDeep) => return guards::internal_server_error(),
        Err(lenient::BodyError::Invalid(_)) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": t("worker.expected_json_object", json!({}))})),
            )
                .into_response();
        }
    };
    drop(body);
    let cashpilot_worker_api::lenient_json::PyJson::Object(entries) = &parsed else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": t("worker.expected_json_object", json!({}))})),
        )
            .into_response();
    };
    let dedup = lenient::dedup_object_entries(entries);
    let mut bundle_b64_val: Option<String> = None;
    let mut passphrase_val: Option<String> = None;
    let mut approval_val: Option<String> = None;
    let mut rest_entries: Vec<(
        cashpilot_worker_api::lenient_json::PyString,
        cashpilot_worker_api::lenient_json::PyJson,
    )> = Vec::with_capacity(dedup.len());
    for (k, v) in dedup {
        match k.as_str() {
            "bundle_b64" => {
                if let cashpilot_worker_api::lenient_json::PyJson::String(s) = v {
                    let text = match s {
                        cashpilot_worker_api::lenient_json::PyString::Utf8(u) => u.clone(),
                        cashpilot_worker_api::lenient_json::PyString::Wtf16(u) => {
                            String::from_utf16_lossy(u)
                        }
                    };
                    if !text.is_empty() {
                        bundle_b64_val = Some(text);
                    }
                }
            }
            "passphrase" => {
                if let cashpilot_worker_api::lenient_json::PyJson::String(s) = v {
                    let text = match s {
                        cashpilot_worker_api::lenient_json::PyString::Utf8(u) => u.clone(),
                        cashpilot_worker_api::lenient_json::PyString::Wtf16(u) => {
                            String::from_utf16_lossy(u)
                        }
                    };
                    if !text.is_empty() {
                        passphrase_val = Some(text);
                    }
                }
            }
            "approval" => {
                if let cashpilot_worker_api::lenient_json::PyJson::String(s) = v {
                    let text = match s {
                        cashpilot_worker_api::lenient_json::PyString::Utf8(u) => u.clone(),
                        cashpilot_worker_api::lenient_json::PyString::Wtf16(u) => {
                            String::from_utf16_lossy(u)
                        }
                    };
                    if !text.is_empty() {
                        approval_val = Some(text);
                    }
                }
            }
            _ => {
                rest_entries.push((
                    cashpilot_worker_api::lenient_json::PyString::Utf8(k),
                    v.clone(),
                ));
            }
        }
    }
    let (Some(bundle_b64), Some(passphrase), Some(approval)) =
        (bundle_b64_val, passphrase_val, approval_val)
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": t("worker.restore_needs_file_passphrase_approval", json!({}))})),
        )
            .into_response();
    };
    drop(parsed);
    let rest_obj = cashpilot_worker_api::lenient_json::PyJson::Object(rest_entries);
    let val = match lenient::pyjson_to_value_for_shape(&rest_obj, &lenient::DEPLOY_SHAPE) {
        Ok(v) => v,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": t("worker.deploy_spec_restore_malformed", json!({}))})),
            )
                .into_response();
        }
    };
    drop(rest_obj);
    let Some(obj) = val.as_object() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": t("worker.deploy_spec_restore_malformed", json!({}))})),
        )
            .into_response();
    };
    if !obj.get("image").is_some_and(Value::is_string) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": t("worker.deploy_spec_restore_malformed", json!({}))})),
        )
            .into_response();
    }
    let spec = match deploy::extract_deploy_spec(obj, false) {
        Ok(s) => s,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": t("worker.deploy_spec_restore_malformed", json!({}))})),
            )
                .into_response();
        }
    };
    if spec.instance != 1 || spec.approval.is_some() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": t("worker.restore_creates_first_copy_catalog", json!({}))})),
        )
            .into_response();
    }
    if let Err(resp) = lifecycle::validate_deploy_spec(&state, &slug, obj).await {
        return resp;
    }
    let has_critical =
        guards::critical_volume_targets(&state, &slug).is_some_and(|m| !m.is_empty());
    let Some(targets) = restore::restore_targets(&state, &slug) else {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "detail": t("worker.cannot_restored_dashboard_keeps_state", json!({"slug": slug}))
            })),
        )
            .into_response();
    };
    if !has_critical {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "detail": t("worker.cannot_restored_dashboard_keeps_state", json!({"slug": slug}))
            })),
        )
            .into_response();
    }
    let found = deploy::critical_spec_deviations(&state, &slug, &spec);
    if !found.is_empty() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "detail": t(
                    "worker.restore_runs_exactly_worker_s",
                    json!({"slug": slug, "found": found.join("; ")})
                )
            })),
        )
            .into_response();
    }
    let mut mounted: HashMap<String, String> = HashMap::new();
    for (source, m) in &spec.volumes {
        let bind = m.get("bind").map(String::as_str).unwrap_or("");
        mounted.insert(guards::norm_mount(bind), source.clone());
    }
    for (target, volume) in &targets {
        if mounted.get(&guards::norm_mount(target)).map(String::as_str) != Some(volume.as_str()) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "detail": t(
                        "worker.restore_writes_into_volume_worker",
                        json!({"target": target, "volume": volume, "slug": slug})
                    )
                })),
            )
                .into_response();
        }
    }
    let Ok(bundle) = STANDARD.decode(&bundle_b64) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": t("worker.backup_file_not_valid_base64", json!({}))})),
        )
            .into_response();
    };
    drop(bundle_b64);
    // Check fence isolation mode before spending the one-time approval:
    // - Docker unreachable -> 503 with `nothing_restored_2`, approval kept.
    // - Mode problem (off / legacy / unsupported) -> 409, approval kept.
    // - Mode `on` and operator network pass here and let `start_restored` decide whether the
    //   fence is confirmed now (`started: true`) or waits for the guard (`started: false`).
    if guards::fence_gated(&state, &slug) {
        match crate::lan_fence::resolve_mode(&state).await {
            Ok(mode) => {
                if let Some(problem) =
                    crate::lan_fence::mode_problem(mode, &guards::service_name(&state, &slug))
                {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "detail": t(
                                "err.orchestrator.not_deployed_running_container_not",
                                json!({"slug": slug, "problem": problem})
                            ),
                            "restored": false,
                        })),
                    )
                        .into_response();
                }
            }
            Err(exc) => {
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr(),
                    "WARN: Restore of {slug}: Docker cannot be reached: {exc}"
                );
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "detail": t(
                            "err.orchestrator.nothing_restored_2",
                            json!({"docker_unreachable_text": guards::docker_unreachable_text(&state)})
                        ),
                        "restored": false,
                    })),
                )
                    .into_response();
            }
        }
    }
    let digest = hex::encode(Sha256::digest(&bundle));
    let wk = state.own_worker_key();
    let wk = wk.as_ref().map(|s| s.expose());
    let target = step_up::restore_target(&slug, &state.client_id, &digest);
    if let Err(err) = step_up::check(
        &state.step_up_nonces,
        wk,
        Some(&approval),
        step_up::ACTION_RESTORE,
        &target,
        None,
    ) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "detail": {
                    "error": "step_up_rejected",
                    "message": t("worker.nothing_restored", json!({"exc": err.to_string()}))
                }
            })),
        )
            .into_response();
    }

    let locale = crate::i18n::current_locale();
    let slug_for_open = slug.clone();
    let opened = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let header = crate::state_backup::read_header(&bundle)?;
        if header.get("mode").and_then(Value::as_str) != Some(cashpilot_backup::MODE_PASSPHRASE) {
            return Err("MODE_NOT_PASSPHRASE".to_owned());
        }
        let payload = crate::state_backup::open_bundle(&bundle, Some(&passphrase), None)?;
        drop(passphrase);
        let meta_slug = header
            .get("metadata")
            .and_then(Value::as_object)
            .and_then(|m| m.get("slug"));
        if meta_slug.and_then(Value::as_str) != Some(slug_for_open.as_str()) {
            return Err(format!("WRONG_SLUG:{}", py_repr_value(meta_slug)));
        }
        let mut checked = crate::state_backup::check_archives(&payload)?;
        let archives = cashpilot_backup::split_archives(&payload).map_err(|err| {
            let trimmed = err.strip_prefix("backup: ").unwrap_or(&err);
            let mut chars = trimmed.chars();
            let mut sentence = match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            };
            if !sentence.ends_with('.') {
                sentence.push('.');
            }
            sentence
        })?;
        let mut split_entries: Vec<(String, char, u64)> = Vec::new();
        for archive_bytes in archives.values() {
            let parsed_entries = cashpilot_backup::read_entries(archive_bytes)
                .map_err(|err| format!("The backup's archive is damaged: {err}"))?;
            for entry in parsed_entries {
                let norm = entry.name.trim_end_matches('/').to_owned();
                let sz = if entry.kind == '0' {
                    entry.data.len() as u64
                } else {
                    0
                };
                split_entries.push((norm, entry.kind, sz));
            }
        }
        checked.sort();
        split_entries.sort();
        if checked != split_entries {
            return Err(
                "The backup's archive is damaged: inconsistent archive entries.".to_owned(),
            );
        }
        drop(payload);
        Ok(archives)
    })
    .await;

    let archives = match opened {
        Ok(Ok(a)) => a,
        Ok(Err(code)) if code == "MODE_NOT_PASSPHRASE" => {
            let exc = t("worker.file_sealed_key_not_passphrase", json!({}));
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": t("worker.nothing_restored_2", json!({"exc": exc}))})),
            )
                .into_response();
        }
        Ok(Err(code)) if code.starts_with("WRONG_SLUG:") => {
            let repr = code.trim_start_matches("WRONG_SLUG:");
            let exc = t("worker.backup_not", json!({"slug": repr, "slug2": slug}));
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": t("worker.nothing_restored_2", json!({"exc": exc}))})),
            )
                .into_response();
        }
        Ok(Err(exc)) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": t("worker.nothing_restored_2", json!({"exc": exc}))})),
            )
                .into_response();
        }
        Err(_) => {
            return guards::internal_server_error();
        }
    };

    // Run the mutating restore in a detached tracked task so a client disconnect mid-restore
    // never cancels cleanup or leaves containers/marks inconsistent.
    let target_volumes: Vec<String> = targets.values().cloned().collect();
    let docker_touched = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let started_ok = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let touched_task = docker_touched.clone();
    let started_task = started_ok.clone();
    let state_task = state.clone();
    let slug_task = slug.clone();
    let handle = tokio::spawn(crate::i18n::with_locale(locale, async move {
        let _cleanup_guard = state_task.register_cleanup_task(format!("restore:{slug_task}"));
        let res = restore::restore_state_tracked(
            state_task.clone(),
            slug_task,
            archives,
            spec,
            touched_task,
            started_task,
        )
        .await;
        if res.is_ok() {
            state_task.refresh_outside_earners().await;
        }
        res
    }));

    match handle.await {
        Ok(Ok(mut result)) => {
            if let Some(map) = result.as_object_mut() {
                map.insert("status".to_owned(), json!("restored"));
                map.insert("bundle_sha256".to_owned(), json!(digest));
            }
            Json(result).into_response()
        }
        Ok(Err(exc)) => {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "WARN: Restore of {slug} refused or undone: {}",
                exc.detail
            );
            if !exc.left.is_empty() {
                (
                    exc.status,
                    Json(json!({"detail": exc.detail, "left": exc.left})),
                )
                    .into_response()
            } else {
                (
                    exc.status,
                    Json(json!({"detail": exc.detail, "restored": false})),
                )
                    .into_response()
            }
        }
        Err(_) => {
            // Never return an unmarked 500 once the restore task started:
            // - After start_restored succeeded: node is running, do not mark unfinished, report `left`.
            // - After Docker was touched before start: keep unfinished mark, name kept volumes in note & `left`.
            // - Before Docker was touched: nothing touched, report `restored: false`.
            if started_ok.load(std::sync::atomic::Ordering::Acquire) {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"detail": "Internal server error", "left": target_volumes})),
                )
                    .into_response()
            } else if docker_touched.load(std::sync::atomic::Ordering::Acquire) {
                guards::mark_restore_unfinished(&state, &slug, true, &target_volumes);
                let kept_note = format!(
                    " {}",
                    t(
                        "err.orchestrator.restore_note.kept",
                        json!({
                            "names": target_volumes.join(", "),
                            "n": target_volumes.len(),
                            "slug": slug,
                        })
                    )
                );
                let detail = t(
                    "err.orchestrator.restore_failed_undone",
                    json!({"note": kept_note}),
                );
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"detail": detail, "left": target_volumes})),
                )
                    .into_response()
            } else {
                let detail = t(
                    "err.orchestrator.restore_failed_undone",
                    json!({"note": ""}),
                );
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"detail": detail, "restored": false})),
                )
                    .into_response()
            }
        }
    }
}

#[cfg(test)]
mod repo_digest_tests {
    use super::*;

    /// `_repo_digest` on the same inputs: the whole repository must match, a registry port is
    /// part of it, and another repository's digest is never reported.
    #[test]
    fn repo_digest_matches_the_whole_repository() {
        let img = json!({"RepoDigests": [
            "acme/node-tools@sha256:tools",
            "registry.example:5000/acme/node@sha256:ported",
            "docker.io/library/node@sha256:hub",
        ]});
        assert_eq!(repo_digest_for_ref(&img, "acme/node:latest"), "");
        assert_eq!(repo_digest_for_ref(&img, "node:22"), "sha256:hub");
        assert_eq!(
            repo_digest_for_ref(&img, "registry.example:5000/acme/node:1.2"),
            "sha256:ported"
        );
        assert_eq!(
            repo_digest_for_ref(&img, "registry.example:5000/acme/node"),
            "sha256:ported"
        );
        let other = json!({"RepoDigests": ["acme/node-tools@sha256:tools"]});
        assert_eq!(repo_digest_for_ref(&other, "acme/node"), "");
    }
}
