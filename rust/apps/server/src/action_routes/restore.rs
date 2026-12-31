//! Server-side deploy spec builder and worker proxy call for `POST /api/restore`
//! (`app/main.py:_deploy` with `restore` and `_proxy_worker_restore`).

use super::*;
use crate::worker_proxy::{
    ACTION_RESTORE, confirmed_worker_key, proxy_to_worker_with_options, restore_target,
    sign_step_up_for,
};

/// Secret payload handed to the worker for one restore call.
/// Deliberately implements no `Debug` and clears its buffers on drop.
pub(crate) struct RestoreWorkerInput {
    pub sha256: String,
    pub bundle_b64: String,
    pub passphrase: String,
    pub allow_plain_http: bool,
}

impl Drop for RestoreWorkerInput {
    fn drop(&mut self) {
        self.bundle_b64.clear();
        self.passphrase.clear();
    }
}

pub(crate) struct RestoreWorkerOutcome {
    pub restored: Value,
    pub state_id: Option<String>,
}

pub(crate) struct RestoreWorkerError {
    pub err: ApiError,
    pub answered: bool,
    pub state_id: Option<String>,
}

/// Port of `_deploy(..., restore=restore)` + `_proxy_worker_restore` for a single
/// catalog service instance restored from a `.cpbackup` bundle.
pub(crate) async fn restore_deploy(
    store: &ServerStore,
    fleet_key: Option<&Secret>,
    slug: &str,
    worker_id: i64,
    input: RestoreWorkerInput,
    locale: &str,
) -> Result<RestoreWorkerOutcome, Box<RestoreWorkerError>> {
    let fail = |err: ApiError| {
        Box::new(RestoreWorkerError {
            err,
            answered: false,
            state_id: None,
        })
    };

    crate::worker_proxy::validate_slug(slug, locale).map_err(fail)?;
    let cat = load_catalog();
    let Some(svc) = cat.get(slug) else {
        return Err(fail(ApiError::new(
            StatusCode::NOT_FOUND,
            tr(locale, "api.service_not_found", json!({"slug": slug})),
        )));
    };
    let data = svc.data();
    let status = text(&data["status"]);
    if is_undeployable(Some(status)) {
        let code = if status == "broken" {
            StatusCode::CONFLICT
        } else {
            StatusCode::GONE
        };
        return Err(fail(ApiError::new(
            code,
            tr(
                locale,
                "api.service_no_longer_available_deployment",
                json!({"slug": slug, "status": status}),
            ),
        )));
    }
    let docker_conf = data.get("docker").cloned().unwrap_or_else(|| json!({}));
    let Some(default_image) = docker_conf
        .get("image")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(fail(ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                locale,
                "api.service_has_no_docker_image",
                json!({"slug": slug}),
            ),
        )));
    };

    let worker = load_worker(store, worker_id);
    let hn = deployment::device_hostname(worker.as_ref(), worker_id);

    let mut env: BTreeMap<String, String> = BTreeMap::new();
    if let Some(vars) = docker_conf.get("env").and_then(Value::as_array) {
        for var in vars {
            if let Some(key) = var.get("key").and_then(Value::as_str) {
                let def = var
                    .get("default")
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default();
                env.insert(key.to_owned(), def);
            }
        }
    }
    for v in env.values_mut() {
        if v.contains("{hostname}") {
            *v = v.replace("{hostname}", &hn);
        }
    }

    if worker.as_ref().is_some_and(WorkerRecord::is_starting) {
        return Err(fail(ApiError::new(
            StatusCode::CONFLICT,
            tr(locale, "api.worker_still_starting", Value::Null),
        )));
    }
    let worker_features = worker
        .as_ref()
        .map(WorkerRecord::features)
        .unwrap_or_default();
    let seed_key = wallet::seed_key(data);
    if let Some(sk) = seed_key {
        // The restored volume brings the wallet seed file (`app/main.py:_wallet_choice`).
        env.remove(sk);
    }

    let mut missing = Vec::new();
    if let Some(vars) = docker_conf.get("env").and_then(Value::as_array) {
        for var in vars {
            if var.get("required").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(key) = var.get("key").and_then(Value::as_str) else {
                continue;
            };
            if seed_key == Some(key) {
                continue;
            }
            let has_val = env.get(key).is_some_and(|v| !v.trim().is_empty());
            if !has_val {
                missing.push(
                    var.get("label")
                        .and_then(Value::as_str)
                        .unwrap_or(key)
                        .to_owned(),
                );
            }
        }
    }
    if !missing.is_empty() {
        return Err(fail(ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                locale,
                "api.missing_required_fields",
                json!({"missing": missing.join(", ")}),
            ),
        )));
    }

    if let Some(grant) = crate::compose::gpu_grant(data)
        && !worker
            .as_ref()
            .is_some_and(|w| w.system_info["gpu_grants"][slug] == grant)
    {
        return Err(fail(ApiError::new(
            StatusCode::CONFLICT,
            tr(
                locale,
                "api.worker_did_not_report_catalog",
                json!({"name": data["name"].as_str().unwrap_or(slug)}),
            ),
        )));
    }

    // Ports
    let mut ports = Map::new();
    if let Some(port_list) = docker_conf.get("ports").and_then(Value::as_array) {
        for p in port_list {
            if let Some(s) = p.as_str() {
                match parse_port_mapping(s) {
                    Ok((k, v)) => {
                        ports.insert(k, v);
                    }
                    Err(e) => {
                        return Err(fail(ApiError::new(
                            StatusCode::BAD_REQUEST,
                            tr(
                                locale,
                                "api.invalid_catalog_port",
                                json!({"slug": slug, "exc": e}),
                            ),
                        )));
                    }
                }
            }
        }
    }

    // Volumes
    let mut volumes = Map::new();
    if let Some(vol_list) = docker_conf.get("volumes").and_then(Value::as_array) {
        for v in vol_list {
            if let Some(raw) = v.as_str()
                && raw.contains(':')
            {
                let parts: Vec<&str> = raw.split(':').collect();
                let host_path = var_placeholder_re()
                    .replace_all(parts[0], |caps: &regex::Captures<'_>| {
                        env.get(&caps[1])
                            .cloned()
                            .unwrap_or_else(|| caps[0].to_owned())
                    })
                    .into_owned();
                let container_path = parts[1];
                let mode = parts.get(2).copied().unwrap_or("rw");
                volumes.insert(host_path, json!({ "bind": container_path, "mode": mode }));
            }
        }
    }

    // Image resolution for worker architecture (`_image_for_worker`).
    let mut effective_image = if let Some(arch) = worker.as_ref().and_then(|w| w.arch())
        && let Some(by_arch) = docker_conf.get("image_by_arch").and_then(Value::as_object)
        && let Some(img) = by_arch
            .get(arch)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        img.to_owned()
    } else {
        default_image.to_owned()
    };
    if effective_image.is_empty() {
        effective_image = default_image.to_owned();
    }

    let command = docker_conf
        .get("command")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .and_then(|cmd| merge::filled_catalog_command(cmd, &env).ok());

    let env_map: Map<String, Value> = env
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();

    let mut devices = rows(&docker_conf["devices"]).to_vec();
    if docker_conf["serial_devices"] == true
        && let Some(dev) = env.get("SERIAL_DEVICE").filter(|s| !s.is_empty())
    {
        devices.push(json!(format!("{dev}:{dev}:rw")));
    }

    let mut spec = json!({
        "image": effective_image,
        "env": Value::Object(env_map),
        "hostname": Value::Null,
        "ports": Value::Object(ports),
        "volumes": Value::Object(volumes),
        "network_mode": docker_conf.get("network_mode").filter(|v| !v.is_null() && v.as_str() != Some("")).cloned().unwrap_or(Value::Null),
        "cap_add": docker_conf.get("cap_add").cloned().unwrap_or(Value::Null),
        "devices": (!devices.is_empty()).then_some(devices),
        "privileged": docker_conf.get("privileged").and_then(Value::as_bool).unwrap_or(false),
    });
    if let Some(ref cmd) = command {
        spec["command"] = Value::String(cmd.clone());
    }
    if let Some(res) = docker_conf.get("resources")
        && !res.is_null()
    {
        spec["resources"] = res.clone();
    }

    deployment::validate_vars(&docker_conf, &env, locale).map_err(fail)?;
    let mut divergence = Vec::new();
    if docker_conf["fence_gated"] == true {
        spec = merge::apply_fence_gated(
            &spec,
            &docker_conf,
            &worker_features,
            slug,
            "",
            &mut divergence,
            locale,
        )
        .map_err(fail)?;
    }

    // Reserve pending identities before calling the worker (`_reserve_pending_identities`).
    let hold = Hold::reserve(store, slug, worker_id, 1, &spec["env"], locale).map_err(fail)?;

    // Confirmed per-worker key required to sign the restore approval (`_proxy_worker_restore`).
    let Some(worker_rec) = worker.as_ref() else {
        let _ = hold.finish(false);
        return Err(fail(ApiError::new(
            StatusCode::CONFLICT,
            tr(locale, "api.worker_has_not_finished_enrolling", Value::Null),
        )));
    };
    let Some(worker_key) = confirmed_worker_key(store, worker_rec) else {
        let _ = hold.finish(false);
        let msg_key = if worker_rec.key_confirmed && !worker_rec.client_id.is_empty() {
            if worker_rec.is_desktop() {
                "api.desktop_key_unreadable"
            } else {
                "api.worker_key_unreadable"
            }
        } else {
            "api.worker_has_not_finished_enrolling"
        };
        return Err(fail(ApiError::new(
            StatusCode::CONFLICT,
            tr(locale, msg_key, Value::Null),
        )));
    };
    let approval_target = restore_target(slug, &worker_rec.client_id, &input.sha256);

    // Waiting deploy lock (`_worker_deploy_locks`, `acquire_deploy_lock_waiting`).
    let _deploy_lock =
        match crate::deployment_forget::acquire_deploy_lock_waiting(slug, Some(worker_id)).await {
            Ok(g) => g,
            Err(_) => {
                let _ = hold.finish(false);
                return Err(fail(internal("deploy lock poisoned")));
            }
        };

    // Runtime choice picked under the deploy lock, before signing the approval.
    let runtime_choice = if spec.get("runtime").is_none() && spec.get("runtime_choice").is_none() {
        match runtime::choice(
            store,
            worker_rec,
            slug,
            data,
            false,
            text(&spec["network_mode"]),
            locale,
        ) {
            Ok(c) => c,
            Err(e) => {
                let _ = hold.finish(false);
                return Err(fail(e));
            }
        }
    } else {
        None
    };

    // Sign approval last, once the deploy lock is held (`app/main.py:_proxy_worker_restore`).
    let approval = match sign_step_up_for(&worker_key, ACTION_RESTORE, &approval_target, locale) {
        Ok(tok) => tok,
        Err(e) => {
            let _ = hold.finish(false);
            return Err(fail(e));
        }
    };

    let mut body = spec.clone();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("bundle_b64".into(), Value::String(input.bundle_b64.clone()));
        obj.insert("passphrase".into(), Value::String(input.passphrase.clone()));
        obj.insert("approval".into(), Value::String(approval));
        if let Some(ref choice) = runtime_choice {
            obj.insert("runtime_choice".into(), Value::String(choice.clone()));
        }
    }

    let timeout = deploy_timeout(slug) + Duration::from_secs(120);
    let result = proxy_to_worker_with_options(
        store,
        fleet_key,
        worker_id,
        Method::POST,
        &format!("/api/containers/{slug}/restore"),
        None,
        Some(&body),
        None,
        locale,
        timeout,
        true,
        input.allow_plain_http,
    )
    .await;
    drop(body);
    drop(input);

    let result = match result {
        Ok(v) => v,
        Err(err) => {
            if !err.outcome_unknown {
                let _ = hold.finish(false);
            }
            return Err(Box::new(RestoreWorkerError {
                err,
                answered: false,
                state_id: None,
            }));
        }
    };

    // The worker restored it: whatever fails after this, `answered` is true.
    let state_id = result
        .get("state_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if spec.get("runtime").is_none() {
        runtime::remember(store, worker_rec, slug, runtime_choice.as_deref());
    }
    let container_id = result
        .get("container_id")
        .and_then(Value::as_str)
        .unwrap_or("remote")
        .to_owned();

    let mut stored_spec = spec;
    if let Some(obj) = stored_spec.as_object_mut() {
        obj.remove("runtime_choice");
        obj.remove("wallet_seed");
        obj.remove("approval");
        obj.remove("route_approval");
        obj.remove("moved_mounts");
        obj.insert("image".into(), Value::String(default_image.to_owned()));
    }

    if let Err(err) = save_deployment_records(store, slug, worker_id, &container_id, &stored_spec)
        .and_then(|_| hold.finish(true))
    {
        return Err(Box::new(RestoreWorkerError {
            err,
            answered: true,
            state_id,
        }));
    }
    record_health_event_best_effort(
        store,
        slug,
        "start",
        &format!("deployed to worker {worker_id}"),
        worker_id,
        1,
    );

    let restored = json!({
        "files": result.get("files").cloned().unwrap_or(Value::Null),
        "targets": result.get("targets").cloned().unwrap_or(Value::Null),
        "started": result.get("started").cloned().unwrap_or(Value::Null),
    });
    Ok(RestoreWorkerOutcome { restored, state_id })
}
