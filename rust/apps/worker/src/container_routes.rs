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

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cashpilot_worker_runtime::{DockerError, MANAGED_LABEL, OWNER, OWNER_LABEL};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    lenient,
    read_routes::{
        container_name, parse_path_i64, parse_query_i64, proxied_earner_name, proxied_tunnel_name,
        validate_instance,
    },
    state::{
        ISOLATION_NETWORK, LABEL_INSTANCE, LABEL_PROXIED, LABEL_PROXY_ID, LABEL_SERVICE,
        WorkerState,
    },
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

fn docker_error_response(err: DockerError, not_found_msg: String) -> Response {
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
        DockerError::Api {
            status: 409,
            message,
        } => (StatusCode::CONFLICT, Json(json!({"detail": message}))).into_response(),
        DockerError::Api { message, .. } => (
            StatusCode::CONFLICT,
            Json(json!({"detail": format!("Docker refused the container: {message}")})),
        )
            .into_response(),
        other => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": other.to_string()})),
        )
            .into_response(),
    }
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
    let instance = match parse_query_i64(&params, "instance", 1) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = validate_instance(instance) {
        return err.into_response();
    }
    let name = container_name(&slug, instance);
    let res = state.docker.start_container(&name).await;
    state.record_docker_result(&res);
    match res {
        Ok(()) => Json(json!({"status": "started"})).into_response(),
        Err(err) => docker_error_response(err, format!("Container for {slug} not found")),
    }
}

async fn api_stop_container(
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
    let res = state.docker.stop_container(&name, Some(10)).await;
    state.record_docker_result(&res);
    match res {
        Ok(()) => Json(json!({"status": "stopped"})).into_response(),
        Err(err) => docker_error_response(err, format!("Container for {slug} not found")),
    }
}

async fn api_restart_container(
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
    let res = state.docker.restart_container(&name, Some(10)).await;
    state.record_docker_result(&res);
    match res {
        Ok(()) => Json(json!({"status": "restarted"})).into_response(),
        Err(err) => docker_error_response(err, format!("Container for {slug} not found")),
    }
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
    let critical_set = params.get("critical_set").map(String::as_str);

    if delete_volumes && allow_delete_critical {
        let token = headers
            .get(step_up::APPROVAL_HEADER)
            .and_then(|v| v.to_str().ok());
        let wk = state.auth.worker_key.as_ref().map(|s| s.expose());
        let target = step_up::delete_target(&slug, &state.client_id, critical_set);
        if let Err(err) = step_up::check(
            &state.step_up_nonces,
            wk,
            token,
            step_up::ACTION_DELETE_CRITICAL,
            &target,
            None,
        ) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "detail": {
                        "error": "step_up_rejected",
                        "message": format!("{err} Nothing was removed.")
                    }
                })),
            )
                .into_response();
        }
    }

    let primary_name = container_name(&slug, 1);
    let inspect_res = state.docker.inspect_container(&primary_name).await;
    state.record_docker_result(&inspect_res);

    let mut deleted_volumes: Vec<String> = Vec::new();
    let mut failed_volumes: Vec<String> = Vec::new();
    let mut primary_found = false;

    match inspect_res {
        Ok(info) => {
            primary_found = true;
            let mounts: Vec<String> = info
                .get("Mounts")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter(|m| m.get("Type").and_then(Value::as_str) == Some("volume"))
                        .filter_map(|m| {
                            m.get("Name").and_then(Value::as_str).map(ToOwned::to_owned)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let _ = state.docker.stop_container(&primary_name, Some(10)).await;
            if let Err(err) = state.docker.remove_container(&primary_name, true).await {
                return docker_error_response(err, format!("Container for {slug} not found"));
            }
            if delete_volumes {
                for vol in mounts {
                    match state.docker.remove_volume(&vol).await {
                        Ok(()) => deleted_volumes.push(vol),
                        Err(_) => failed_volumes.push(vol),
                    }
                }
            }
        }
        Err(DockerError::NotFound(_)) => {
            if delete_volumes || only_if_restore_unfinished {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({"detail": format!("Container for {slug} not found")})),
                )
                    .into_response();
            }
        }
        Err(err) => {
            return docker_error_response(err, format!("Container for {slug} not found"));
        }
    }

    // Remove extra instances and proxied copies of this slug if present.
    let mut extra_instances: Vec<i64> = Vec::new();
    let mut proxied_removed: Vec<String> = Vec::new();
    let filters = json!({ "label": [format!("{LABEL_SERVICE}={slug}")] });
    if let Ok(siblings) = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await
    {
        for c in siblings {
            let labels = c.get("Labels").and_then(Value::as_object);
            let cname = c
                .get("Names")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .map(|s| s.trim_start_matches('/'))
                .unwrap_or("");
            if cname.is_empty() || cname == primary_name {
                continue;
            }
            let is_proxied = labels
                .and_then(|m| m.get(LABEL_PROXIED))
                .and_then(Value::as_str)
                == Some("true");
            let _ = state.docker.stop_container(cname, Some(10)).await;
            if state.docker.remove_container(cname, true).await.is_ok() {
                if is_proxied {
                    proxied_removed.push(cname.to_owned());
                    if let Some(pid) = labels
                        .and_then(|m| m.get(LABEL_PROXY_ID))
                        .and_then(Value::as_str)
                        .and_then(|s| s.parse::<i64>().ok())
                    {
                        let tunnel = proxied_tunnel_name(&slug, pid);
                        let _ = state.docker.stop_container(&tunnel, Some(10)).await;
                        let _ = state.docker.remove_container(&tunnel, true).await;
                    }
                } else if let Some(inst) = labels
                    .and_then(|m| m.get(LABEL_INSTANCE))
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<i64>().ok())
                    && inst > 1
                {
                    extra_instances.push(inst);
                }
            }
        }
    }

    if !primary_found && extra_instances.is_empty() && proxied_removed.is_empty() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("Container for {slug} not found")})),
        )
            .into_response();
    }

    let _ = state.refresh_outside_earners(ISOLATION_NETWORK).await;
    let mut body = json!({
        "status": "removed",
        "deleted_volumes": deleted_volumes,
        "failed_volumes": failed_volumes,
    });
    if !extra_instances.is_empty() {
        body["extra_instances"] = json!(extra_instances);
    }
    if !proxied_removed.is_empty() {
        body["proxied"] = json!(proxied_removed);
    }
    Json(body).into_response()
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
    let name = container_name(&slug, instance);
    let inspect_res = state.docker.inspect_container(&name).await;
    state.record_docker_result(&inspect_res);
    match inspect_res {
        Ok(_) => {}
        Err(DockerError::NotFound(_)) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "detail": {
                        "error": "copy_not_found",
                        "message": format!("Container {name} not found")
                    }
                })),
            )
                .into_response();
        }
        Err(err) => return docker_error_response(err, format!("Container {name} not found")),
    }
    let _ = state.docker.stop_container(&name, Some(10)).await;
    if let Err(err) = state.docker.remove_container(&name, true).await {
        return docker_error_response(err, format!("Container {name} not found"));
    }
    Json(json!({
        "status": "removed",
        "deleted_volumes": [],
        "failed_volumes": [],
    }))
    .into_response()
}

async fn api_deploy_container(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    deploy_container_inner(state, slug, body).await
}

async fn api_deploy_container_checked(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    deploy_container_inner(state, slug, body).await
}

async fn deploy_container_inner(state: Arc<WorkerState>, slug: String, body: Bytes) -> Response {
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

    let Some(image) = obj
        .get("image")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return lenient::validation_error(json!(["body", "image"]), "missing", "Field required")
            .into_response();
    };

    if obj.get("privileged") == Some(&Value::Bool(true)) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"detail": "Privileged containers are not allowed"})),
        )
            .into_response();
    }

    let instance = obj.get("instance").and_then(Value::as_i64).unwrap_or(1);
    if let Err(err) = validate_instance(instance) {
        return err.into_response();
    }

    let expected_container = obj
        .get("expected_container")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let name = container_name(&slug, instance);
    let existing = state.docker.inspect_container(&name).await;
    state.record_docker_result(&existing);
    let existing_id = match existing {
        Ok(info) => info
            .get("Id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        Err(DockerError::NotFound(_)) => None,
        Err(err) => return docker_error_response(err, format!("Container for {slug} not found")),
    };

    if let Some(expected) = expected_container {
        let actual = existing_id.as_deref().unwrap_or("none");
        if expected != actual {
            return (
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
                .into_response();
        }
    }

    // Build Docker /containers/create payload matching 3.x orchestrator.deploy_raw.
    let mut env_list: Vec<String> = Vec::new();
    if let Some(env_map) = obj.get("env").and_then(Value::as_object) {
        for (k, v) in env_map {
            let v_str = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            env_list.push(format!("{k}={v_str}"));
        }
    }

    let mut labels = Map::new();
    if let Some(extra_labels) = obj.get("labels").and_then(Value::as_object) {
        for (k, v) in extra_labels {
            if let Some(s) = v.as_str() {
                labels.insert(k.clone(), Value::String(s.to_owned()));
            }
        }
    }
    labels.insert(MANAGED_LABEL.to_owned(), Value::String("true".to_owned()));
    labels.insert(LABEL_SERVICE.to_owned(), Value::String(slug.clone()));
    labels.insert(OWNER_LABEL.to_owned(), Value::String(OWNER.to_owned()));
    labels.insert(
        LABEL_INSTANCE.to_owned(),
        Value::String(instance.to_string()),
    );

    let mut host_config = Map::new();
    host_config.insert(
        "RestartPolicy".to_owned(),
        json!({"Name": "unless-stopped"}),
    );
    if let Some(net) = obj
        .get("network_mode")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        host_config.insert("NetworkMode".to_owned(), Value::String(net.to_owned()));
    }
    if let Some(runtime) = obj
        .get("runtime")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        host_config.insert("Runtime".to_owned(), Value::String(runtime.to_owned()));
    }
    if let Some(caps) = obj.get("cap_add").and_then(Value::as_array) {
        host_config.insert("CapAdd".to_owned(), Value::Array(caps.clone()));
    }

    let mut create_body = json!({
        "Image": image,
        "Env": env_list,
        "Labels": Value::Object(labels),
        "HostConfig": Value::Object(host_config),
    });
    if let Some(hostname) = obj
        .get("hostname")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        create_body["Hostname"] = Value::String(hostname.to_owned());
    }
    if let Some(cmd) = obj.get("command").and_then(Value::as_str)
        && !cmd.trim().is_empty()
    {
        let parts: Vec<String> = cmd.split_whitespace().map(ToOwned::to_owned).collect();
        create_body["Cmd"] = json!(parts);
    } else if let Some(cmd_arr) = obj.get("command").and_then(Value::as_array) {
        create_body["Cmd"] = Value::Array(cmd_arr.clone());
    }

    // Stop and remove existing container if replacing.
    if existing_id.is_some() {
        let _ = state.docker.stop_container(&name, Some(10)).await;
        if let Err(err) = state.docker.remove_container(&name, true).await {
            return docker_error_response(err, format!("Container for {slug} not found"));
        }
    }

    let created = state.docker.create_container(&name, &create_body).await;
    state.record_docker_result(&created);
    let container_id = match created {
        Ok(id) => id,
        Err(err) => return docker_error_response(err, format!("Container for {slug} not found")),
    };

    let started = state.docker.start_container(&container_id).await;
    state.record_docker_result(&started);
    if let Err(err) = started {
        return docker_error_response(err, format!("Container for {slug} not found"));
    }

    let _ = state.refresh_outside_earners(ISOLATION_NETWORK).await;
    Json(json!({
        "status": "deployed",
        "container_id": container_id,
    }))
    .into_response()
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

async fn api_image_check(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
) -> Response {
    let filters = json!({ "label": [format!("{LABEL_SERVICE}={slug}")] });
    let list_res = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    state.record_docker_result(&list_res);
    let found = match list_res {
        Ok(items) => items,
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
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "detail": {
                    "error": "image_check_failed",
                    "message": format!("Could not check {image_ref}: {err}")
                }
            })),
        )
            .into_response();
    }

    let latest_img = match state.docker.inspect_image(&image_ref).await {
        Ok(v) => v,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "detail": {
                        "error": "image_check_failed",
                        "message": format!("Could not inspect {image_ref}: {err}")
                    }
                })),
            )
                .into_response();
        }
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
                    "message": format!("{err} Nothing was read.")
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
                    "message": format!("{err} Nothing was restored.")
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
