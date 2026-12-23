//! Core proxied-copy operations (`app/proxy_tunnel.py:3977-5508, 7645-7654` and
//! `app/worker_api.py:_deploy_routed`).

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use cashpilot_tunnel_spec::{
    ISOLATED_SUFFIX, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE, ROLE_TUNNEL, SHARED_SLUG, TEST_SLUG,
    TUNNEL_PREFIX, earner_name, hostname_for, redact, shared_label, shared_tunnel_name,
    tunnel_name,
};
use cashpilot_worker_runtime::{DockerError, MANAGED_LABEL};
use serde_json::{Map, Value, json};

use crate::{
    deploy::{REPLACED_SUFFIX, ResourcesSpec, build_create_payload},
    guards::{
        self, LABEL_VERSION, id_of, is_managed, label, name_of, route_lock, route_mark,
        route_release_restore, routed, status_of, stop_timeout,
    },
    i18n::t,
    proxy_tunnel::{
        MOVING_SUFFIX, ProxyError, SIDECAR_STOP_SECONDS, STAGED_SUFFIX, gate,
        markers::{self, FAILED_MARKER, KEPT_MARKER, MOVE_MARKER, NEW_MARKER},
        resolve_tunnel_image,
        sidecar::{
            age_seconds, build_secret_files, get_container, going, image_of, is_earner, is_live,
            is_ours, is_shared, is_tunnel, is_tunnel_for, members, own_key, read_exit,
            read_secret_file, ready_with_gate, refresh_proxy_ip, remove_anonymous_volumes,
            remove_quietly, replaced_before_use, start_in_ready_run, start_sidecar, started_at,
            started_or_raise, tripped, tunnel_id_of, tunnel_of,
        },
    },
    secret_env,
    state::{LABEL_CATEGORY, LABEL_DEPLOYED_BY, WorkerState},
};

/// `proxy_tunnel.test`: start a throwaway tunnel, read its exit IP, and remove it on every path.
pub async fn test_proxy(
    state: &WorkerState,
    proxy: &Map<String, Value>,
    own_ip: Option<&str>,
) -> Result<Value, ProxyError> {
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..10];
    let name = format!("{TUNNEL_PREFIX}test-{suffix}");
    let began = Instant::now();
    let (sidecar, exit_info) = start_sidecar(
        state,
        &name,
        TEST_SLUG,
        None,
        Some(proxy),
        own_ip,
        None,
        None,
        None,
        None,
        None,
        false,
    )
    .await?;
    let ms = began.elapsed().as_millis() as u64;
    let _ = remove_quietly(state, &sidecar, SIDECAR_STOP_SECONDS, true, true).await;
    Ok(json!({
        "ip": exit_info.get("ip").cloned().unwrap_or(Value::Null),
        "country": exit_info.get("country").and_then(Value::as_str).unwrap_or(""),
        "ms": ms,
    }))
}

/// `proxy_tunnel.sweep_test_tunnels`: remove stale throwaway test tunnels and empty staged tunnels.
pub async fn sweep_test_tunnels(
    state: &WorkerState,
    min_age: f64,
) -> Result<Vec<String>, ProxyError> {
    let mut swept = Vec::new();
    let test_filters = json!({
        "label": [
            format!("{MANAGED_LABEL}=true"),
            format!("{LABEL_ROLE}={ROLE_TUNNEL}"),
            format!("{LABEL_SERVICE}={TEST_SLUG}"),
        ],
    });
    let found = state
        .docker
        .list_containers_with_filters(true, Some(&test_filters))
        .await
        .map_err(ProxyError::Docker)?;
    for c in found {
        if label(&c, LABEL_PROXY).is_some() {
            continue;
        }
        if min_age > 0.0 && age_seconds(&c) < min_age {
            continue;
        }
        let cname = name_of(&c);
        if remove_quietly(state, &c, SIDECAR_STOP_SECONDS, true, true)
            .await
            .is_ok()
        {
            swept.push(cname);
        }
    }

    let staged_filters = json!({
        "label": [
            format!("{MANAGED_LABEL}=true"),
            format!("{LABEL_ROLE}={ROLE_TUNNEL}"),
            LABEL_PROXY,
        ],
    });
    let staged = state
        .docker
        .list_containers_with_filters(true, Some(&staged_filters))
        .await
        .map_err(ProxyError::Docker)?;
    let stale_secs = state.proxied.staged_stale_seconds as f64;
    for c in staged {
        let cname = name_of(&c);
        let Some(final_name) = cname.strip_suffix(STAGED_SUFFIX) else {
            continue;
        };
        if age_seconds(&c) < stale_secs {
            continue;
        }
        if markers::promotion_pending(&state.data_dir, final_name) {
            continue;
        }
        let cid = id_of(&c);
        let Some(full) = get_container(state, cid)
            .await
            .map_err(ProxyError::Docker)?
        else {
            continue;
        };
        if !members(state, &full)
            .await
            .map_err(ProxyError::Docker)?
            .is_empty()
        {
            continue;
        }
        if remove_quietly(state, &full, SIDECAR_STOP_SECONDS, true, true)
            .await
            .is_ok()
        {
            swept.push(cname);
        }
    }
    Ok(swept)
}

pub fn routed_here(state: &WorkerState, slug: &str, proxy_id: i64) -> Result<bool, ProxyError> {
    let map = routed(&state.data_dir).map_err(|exc| {
        ProxyError::tunnel_status(
            StatusCode::SERVICE_UNAVAILABLE,
            t(
                "err.proxy_tunnel.could_not_read_which_services",
                json!({"exc": exc, "slug": slug}),
            ),
        )
    })?;
    Ok(map.get(slug).copied() == Some(proxy_id))
}

pub async fn copy_name(
    state: &WorkerState,
    slug: &str,
    proxy_id: i64,
) -> Result<Option<String>, DockerError> {
    let name = earner_name(slug, proxy_id);
    let earner = get_container(state, &name).await?;
    Ok(earner
        .filter(|e| is_ours(Some(e), slug, proxy_id))
        .map(|e| name_of(&e)))
}

/// `(proxy_id, container_name)` of every routed copy of `slug` on this worker (`proxy_tunnel.routed_copies`).
pub async fn routed_copies(
    state: &WorkerState,
    slug: &str,
    marked: Option<i64>,
) -> Result<Vec<(i64, String)>, DockerError> {
    let filters = json!({
        "label": [
            format!("{LABEL_SERVICE}={slug}"),
            format!("{MANAGED_LABEL}=true"),
            LABEL_PROXY,
        ],
    });
    let found = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await?;
    let mut copies = Vec::new();
    for item in found {
        let cid = id_of(&item);
        if cid.is_empty() {
            continue;
        }
        let Some(earner) = get_container(state, cid).await? else {
            continue;
        };
        let pid_str = label(&earner, LABEL_PROXY).unwrap_or("");
        let Ok(pid) = pid_str.parse::<i64>() else {
            continue;
        };
        if !is_earner(Some(&earner)) || label(&earner, LABEL_SERVICE) != Some(slug) {
            continue;
        }
        let tid = tunnel_id_of(&earner);
        let tunnel = if !tid.is_empty() {
            get_container(state, tid).await?
        } else {
            None
        };
        let is_routed = (tunnel.is_none() && marked == Some(pid))
            || tunnel
                .as_ref()
                .is_some_and(|t| own_key(Some(t)) == Some(slug));
        if is_routed {
            copies.push((pid, name_of(&earner)));
        }
    }
    copies.sort();
    Ok(copies)
}

/// Read the current worker egress IP (override for tests, else cached fence egress IP).
pub fn own_egress_ip(state: &WorkerState) -> Option<String> {
    if let Some(ov) = state
        .proxied
        .egress_ip_override
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return ov;
    }
    state
        .fence
        .egress_ip
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn refuse_past(deadline: Instant, image: &str) -> Result<(), ProxyError> {
    if Instant::now() >= deadline {
        return Err(ProxyError::tunnel_status(
            StatusCode::GATEWAY_TIMEOUT,
            t(
                "err.orchestrator.deploy_timed_out_pulling_image",
                json!({"image": image}),
            ),
        ));
    }
    Ok(())
}

fn require_deploy_target(expected: Option<&str>, actual: Option<&Value>) -> Result<(), ProxyError> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let actual_id = actual
        .map(id_of)
        .filter(|s| !s.is_empty())
        .unwrap_or("none");
    if actual_id != expected {
        return Err(ProxyError::DeployTargetChanged {
            actual: actual_id.to_owned(),
            message: "The container on this worker no longer matches the deploy request. Review the current container and use Redeploy to confirm a replacement.".to_owned(),
        });
    }
    Ok(())
}

async fn require_running(state: &WorkerState, slug: &str, proxy_id: i64) -> Result<(), ProxyError> {
    let name = earner_name(slug, proxy_id);
    let earner = get_container(state, &name)
        .await
        .map_err(ProxyError::Docker)?;
    let stopped = markers::held(&state.proxied, &state.data_dir)
        .map_err(|exc| {
            ProxyError::tunnel(t(
                "err.proxy_tunnel.could_not_read_which_copies",
                json!({"exc": exc.to_string(), "name": name}),
            ))
        })?
        .contains(&name);
    if !is_ours(earner.as_ref(), slug, proxy_id) || stopped || !earner.as_ref().is_some_and(is_live)
    {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.not_running_left",
            json!({"name": name}),
        )));
    }
    Ok(())
}

/// Routed deploy entrypoint (`worker_api._deploy_routed`).
#[allow(clippy::too_many_arguments)]
pub async fn deploy_routed(
    state: &WorkerState,
    slug: &str,
    proxy_id: i64,
    earner: &Map<String, Value>,
    proxy: &Map<String, Value>,
    own_ip: Option<&str>,
    only_if_running: bool,
    deadline: Instant,
    expected_container: Option<&str>,
) -> Result<Value, ProxyError> {
    let rlock = route_lock(state, slug);
    let _rguard = rlock.lock().await;
    let image = earner.get("image").and_then(Value::as_str).unwrap_or(slug);
    refuse_past(deadline, image)?;

    let marked = routed(&state.data_dir)
        .map_err(|exc| {
            ProxyError::tunnel_status(
                StatusCode::SERVICE_UNAVAILABLE,
                t(
                    "worker.could_not_list_proxied_copies",
                    json!({"slug": slug, "exc": exc}),
                ),
            )
        })?
        .get(slug)
        .copied();
    let elsewhere: Vec<String> = routed_copies(state, slug, marked)
        .await
        .map_err(|exc| {
            ProxyError::tunnel_status(
                StatusCode::SERVICE_UNAVAILABLE,
                t(
                    "worker.could_not_list_proxied_copies",
                    json!({"slug": slug, "exc": exc.to_string()}),
                ),
            )
        })?
        .into_iter()
        .filter(|(pid, _)| *pid != proxy_id)
        .map(|(_, n)| n)
        .collect();
    if !elsewhere.is_empty() {
        return Err(ProxyError::tunnel(t(
            "worker.already_runs_through_another_proxy",
            json!({"slug": slug, "elsewhere": elsewhere.join(", ")}),
        )));
    }

    let before = route_mark(&state.data_dir, slug, proxy_id).map_err(|exc| {
        ProxyError::tunnel_status(
            StatusCode::SERVICE_UNAVAILABLE,
            t(
                "worker.could_not_record_route_worker",
                json!({"slug": slug, "exc": exc}),
            ),
        )
    })?;

    let direct = match crate::lifecycle::service_instances(state, slug).await {
        Ok(list) => list.into_iter().map(|c| name_of(&c)).collect::<Vec<_>>(),
        Err(exc) => {
            route_release_restore(&state.data_dir, slug, before);
            return Err(ProxyError::tunnel_status(
                StatusCode::SERVICE_UNAVAILABLE,
                t(
                    "worker.could_not_list_containers_worker",
                    json!({"slug": slug, "exc": exc.to_string()}),
                ),
            ));
        }
    };
    if !direct.is_empty() {
        route_release_restore(&state.data_dir, slug, before);
        return Err(ProxyError::tunnel(t(
            "worker.already_runs_worker_s_own",
            json!({"slug": slug, "direct": direct.join(", ")}),
        )));
    }

    let plock = state.proxied.proxy_lock(proxy_id);
    let _pguard = plock.lock().await;
    refuse_past(deadline, image)?;
    if only_if_running && let Err(err) = require_running(state, slug, proxy_id).await {
        route_release_restore(&state.data_dir, slug, before);
        return Err(err);
    }

    let res = deploy_inner(
        state,
        slug,
        proxy_id,
        earner,
        proxy,
        own_ip,
        true,
        expected_container,
        deadline,
    )
    .await;

    match res {
        Ok(out) => Ok(out),
        Err(err) => {
            if matches!(err, ProxyError::DeployTargetChanged { .. }) {
                route_release_restore(&state.data_dir, slug, before);
                return Err(err);
            }
            let left: Vec<String> = match routed_copies(state, slug, Some(proxy_id)).await {
                Ok(list) => list
                    .into_iter()
                    .filter(|(pid, _)| *pid == proxy_id)
                    .map(|(_, n)| n)
                    .collect(),
                Err(look) => {
                    let short: String = redact::redact(&look.to_string(), &[])
                        .chars()
                        .take(120)
                        .collect();
                    vec![format!("unknown ({short})")]
                }
            };
            if left.is_empty() {
                route_release_restore(&state.data_dir, slug, before);
                Err(err)
            } else {
                Err(ProxyError::Tunnel {
                    status: StatusCode::CONFLICT,
                    message: json!({
                        "error": "routed_copy_may_exist",
                        "message": t(
                            "worker.stays_routed_through_proxy_worker",
                            json!({
                                "detail": err.message(),
                                "slug": slug,
                                "proxy_id": proxy_id,
                                "left": left.join(", "),
                            }),
                        ),
                    })
                    .to_string(),
                })
            }
        }
    }
}

/// Non-routed deploy entrypoint (`proxy_tunnel.deploy`).
#[allow(clippy::too_many_arguments)]
pub async fn deploy(
    state: &WorkerState,
    slug: &str,
    proxy_id: i64,
    earner: &Map<String, Value>,
    proxy: &Map<String, Value>,
    own_ip: Option<&str>,
    only_if_running: bool,
    expected_container: Option<&str>,
    deadline: Instant,
) -> Result<Value, ProxyError> {
    let rlock = route_lock(state, slug);
    let _rguard = rlock.lock().await;
    let plock = state.proxied.proxy_lock(proxy_id);
    let _pguard = plock.lock().await;
    let image = earner.get("image").and_then(Value::as_str).unwrap_or(slug);
    refuse_past(deadline, image)?;
    if only_if_running {
        require_running(state, slug, proxy_id).await?;
    }
    let own_tunnel = routed_here(state, slug, proxy_id)?;
    deploy_inner(
        state,
        slug,
        proxy_id,
        earner,
        proxy,
        own_ip,
        own_tunnel,
        expected_container,
        deadline,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn deploy_inner(
    state: &WorkerState,
    slug: &str,
    proxy_id: i64,
    earner: &Map<String, Value>,
    proxy: &Map<String, Value>,
    own_ip: Option<&str>,
    own_tunnel: bool,
    expected_container: Option<&str>,
    deadline: Instant,
) -> Result<Value, ProxyError> {
    let cap_add = extract_string_list(earner.get("cap_add"));
    let devices = extract_string_list(earner.get("devices"));
    let isolated = gate::needs_isolation(Some(&cap_add), Some(&devices));
    let key_owned: Option<String> = if own_tunnel {
        Some(slug.to_owned())
    } else if isolated {
        Some(format!("{slug}{ISOLATED_SUFFIX}"))
    } else {
        None
    };
    let key = key_owned.as_deref();
    let lbl = shared_label(proxy_id, key);
    let secrets = redact::proxy_secret_values(proxy);

    // Fail fast before touching Docker: validate proxy + resolve host + check tunnel image.
    let files = build_secret_files(state, proxy, own_ip, &lbl)
        .await
        .map_err(|e| e.redact_with(&secrets))?;
    let tunnel_img = resolve_tunnel_image(state)?;

    let name = earner_name(slug, proxy_id);
    // Check for unfinished moves (Part B/C recovery).
    for suffix in [STAGED_SUFFIX, MOVING_SUFFIX] {
        let half = format!("{name}{suffix}");
        if get_container(state, &half)
            .await
            .map_err(ProxyError::Docker)?
            .is_some()
        {
            return Err(ProxyError::RecoveryConflict {
                message: t(
                    "err.proxy_tunnel.recovery_skipped_container_still_holds_2",
                    json!({"name": name, "value": half}),
                ),
            });
        }
    }
    let current_target = get_container(state, &name)
        .await
        .map_err(ProxyError::Docker)?;
    require_deploy_target(expected_container, current_target.as_ref())?;

    // Pull earner image before mutating anything.
    let image = earner
        .get("image")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let pull_rem = deadline.saturating_duration_since(Instant::now());
    let pull_res = if pull_rem.is_zero() {
        Err(DockerError::Timeout)
    } else {
        state
            .docker
            .pull_image_with_deadline(&image, pull_rem)
            .await
    };
    if let Err(refused) = pull_res {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Failed to pull image {image}: {refused} (trying local)"
        );
        if state.docker.inspect_image(&image).await.is_err() {
            return Err(ProxyError::tunnel_status(
                StatusCode::CONFLICT,
                t(
                    "err.proxy_tunnel.not_available_worker_running_copy",
                    json!({"image": image, "refused": refused.to_string()}),
                ),
            ));
        }
    }

    // Check if an existing tunnel needs Part B (move/replace/in-place rewrite) before touching Docker.
    let final_tunnel_name = shared_tunnel_name(proxy_id, key);
    let existing_tunnel = get_container(state, &final_tunnel_name)
        .await
        .map_err(ProxyError::Docker)?;
    if let Some(ref cur) = existing_tunnel {
        if !is_tunnel_for(Some(cur), proxy_id, key) {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.container_named_cashpilot_did_not",
                json!({"final": final_tunnel_name}),
            )));
        }
        if tripped(state, Some(cur))
            .await
            .map_err(ProxyError::Docker)?
        {
            return Err(ProxyError::NotImplementedYet {
                message: format!(
                    "Replacing or restarting a tripped tunnel ({final_tunnel_name}) requires Part B."
                ),
            });
        }
        if replaced_before_use(cur) || gate::is_isolated(Some(cur)) != isolated {
            return Err(ProxyError::NotImplementedYet {
                message: format!(
                    "Replacing tunnel {final_tunnel_name} in place or staged requires Part B."
                ),
            });
        }
        let cid = id_of(cur);
        let cur_settings = read_secret_file(state, cid, "settings").await;
        let cur_own_ip = read_secret_file(state, cid, "own_ip").await;
        let same_settings = cur_settings.as_deref() == files.get("settings").map(String::as_str)
            && (files.get("own_ip").is_none_or(String::is_empty)
                || cur_own_ip.as_deref() == files.get("own_ip").map(String::as_str));
        let cur_running = status_of(cur) == "running";
        let others = members(state, cur)
            .await
            .map_err(ProxyError::Docker)?
            .into_iter()
            .filter(|m| name_of(m) != name)
            .count();
        let wants_upgrade = others == 0 && image_of(cur) != tunnel_img;
        if !cur_running || !same_settings || wants_upgrade {
            return Err(ProxyError::NotImplementedYet {
                message: format!(
                    "Updating or replacing existing tunnel {final_tunnel_name} requires Part B."
                ),
            });
        }
    }

    // Ensure tunnel is ready (reuse existing ready tunnel, or start a fresh one).
    let (tunnel, exit_info, created_fresh_tunnel) = if let Some(cur) = existing_tunnel {
        let info = ready_with_gate(state, &cur)
            .await
            .map_err(|e| e.redact_with(&secrets))?;
        (cur, info, false)
    } else {
        let staged_name = format!("{final_tunnel_name}{STAGED_SUFFIX}");
        if let Some(leftover) = get_container(state, &staged_name)
            .await
            .map_err(ProxyError::Docker)?
        {
            if !is_tunnel_for(Some(&leftover), proxy_id, key) {
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.container_named_cashpilot_did_not",
                    json!({"final": staged_name}),
                )));
            }
            let age = age_seconds(&leftover);
            if age < state.proxied.staged_stale_seconds as f64 {
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.another_change_proxy_s_tunnel",
                    json!({"leftover": age as i64}),
                )));
            }
            let _ = remove_quietly(state, &leftover, SIDECAR_STOP_SECONDS, true, true).await;
        }
        let (new_tunnel, info) = start_sidecar(
            state,
            &staged_name,
            SHARED_SLUG,
            Some(proxy_id),
            Some(proxy),
            own_ip,
            Some(&hostname_for(&final_tunnel_name)),
            Some(&lbl),
            Some(files),
            key,
            Some(deadline),
            isolated,
        )
        .await?;
        let _swap = state.proxied.swap_lock.lock().await;
        if let Err(err) = state
            .docker
            .rename_container(id_of(&new_tunnel), &final_tunnel_name)
            .await
        {
            let _ = remove_quietly(state, &new_tunnel, SIDECAR_STOP_SECONDS, true, true).await;
            return Err(ProxyError::Docker(err).redact_with(&secrets));
        }
        let refreshed = get_container(state, id_of(&new_tunnel))
            .await
            .ok()
            .flatten()
            .unwrap_or(new_tunnel);
        (refreshed, info, true)
    };

    let cleanup_tunnel_if_empty = |created_fresh: bool| {
        let tid = id_of(&tunnel).to_owned();
        async move {
            if created_fresh
                && let Ok(Some(t)) = get_container(state, &tid).await
                && members(state, &t).await.unwrap_or_default().is_empty()
            {
                let _ = remove_quietly(state, &t, SIDECAR_STOP_SECONDS, true, true).await;
            }
        }
    };

    if let Err(err) = refuse_past(deadline, &image) {
        cleanup_tunnel_if_empty(created_fresh_tunnel).await;
        return Err(err);
    }

    let was_held = match markers::held(&state.proxied, &state.data_dir) {
        Ok(set) => set.contains(&name),
        Err(exc) => {
            cleanup_tunnel_if_empty(created_fresh_tunnel).await;
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.could_not_read_which_copies",
                json!({"exc": exc.to_string(), "name": name}),
            )));
        }
    };

    let previous = match get_container(state, &name).await {
        Ok(p) => p,
        Err(err) => {
            cleanup_tunnel_if_empty(created_fresh_tunnel).await;
            return Err(ProxyError::Docker(err));
        }
    };
    if let Err(err) = require_deploy_target(expected_container, previous.as_ref()) {
        cleanup_tunnel_if_empty(created_fresh_tunnel).await;
        return Err(err);
    }
    if was_held
        && let Err(err) = markers::set_held(
            &state.proxied,
            &state.data_dir,
            &name,
            true,
            true,
            true,
            false,
        )
    {
        cleanup_tunnel_if_empty(created_fresh_tunnel).await;
        return Err(err);
    }

    let first = previous.is_none() || !is_ours(previous.as_ref(), slug, proxy_id);
    let previous_id = if first {
        "none".to_owned()
    } else {
        id_of(previous.as_ref().unwrap()).to_owned()
    };

    if first {
        if let Err(err) = markers::set_id(
            &state.proxied,
            &state.data_dir,
            NEW_MARKER,
            &name,
            true,
            true,
        ) {
            cleanup_tunnel_if_empty(created_fresh_tunnel).await;
            return Err(err);
        }
    } else if let Err(err) = markers::set_id(
        &state.proxied,
        &state.data_dir,
        KEPT_MARKER,
        &previous_id,
        true,
        true,
    ) {
        cleanup_tunnel_if_empty(created_fresh_tunnel).await;
        return Err(err);
    }

    // Deploy earner inside `container:<tunnel_id>` with restart_policy=no.
    let earner_res = deploy_earner_in_tunnel(
        state,
        slug,
        proxy_id,
        &name,
        earner,
        &tunnel,
        previous.as_ref(),
        &previous_id,
        first,
        deadline,
    )
    .await;

    let container_id = match earner_res {
        Ok(cid) => cid,
        Err((err, created_id)) => {
            if let Ok(Some(left)) = get_container(state, &name).await
                && created_id.as_deref() == Some(id_of(&left))
            {
                let lid = id_of(&left).to_owned();
                let _ = markers::set_id(
                    &state.proxied,
                    &state.data_dir,
                    FAILED_MARKER,
                    &lid,
                    true,
                    false,
                );
                if remove_quietly(state, &left, 2, true, true).await.is_ok() {
                    let _ = markers::set_id(
                        &state.proxied,
                        &state.data_dir,
                        FAILED_MARKER,
                        &lid,
                        false,
                        false,
                    );
                }
            }
            if first {
                let _ = markers::set_id(
                    &state.proxied,
                    &state.data_dir,
                    NEW_MARKER,
                    &name,
                    false,
                    false,
                );
            }
            if let Some(cid) = created_id {
                markers::forget_created(&state.proxied, &state.data_dir, &name, &previous_id, &cid);
            }
            // Restore previous container if moved aside.
            let aside_name = format!("{name}{REPLACED_SUFFIX}");
            if let Ok(Some(aside)) = get_container(state, &aside_name).await {
                let _ = state.docker.rename_container(id_of(&aside), &name).await;
                let _ = markers::set_id(
                    &state.proxied,
                    &state.data_dir,
                    KEPT_MARKER,
                    &previous_id,
                    false,
                    false,
                );
                if !was_held
                    && let Ok(Some(restored)) = get_container(state, &name).await
                    && let Ok(Some(sidecar)) =
                        tunnel_of(state, Some(&restored), slug, proxy_id).await
                {
                    let _ = start_in_ready_run(state, &restored, &sidecar, slug, false).await;
                }
            }
            cleanup_tunnel_if_empty(created_fresh_tunnel).await;
            return Err(err);
        }
    };

    // Commit deploy markers.
    if first {
        let _ = markers::set_id(
            &state.proxied,
            &state.data_dir,
            NEW_MARKER,
            &name,
            false,
            false,
        );
        markers::forget_created(
            &state.proxied,
            &state.data_dir,
            &name,
            &previous_id,
            &container_id,
        );
    } else {
        let _ = markers::set_id(
            &state.proxied,
            &state.data_dir,
            KEPT_MARKER,
            &previous_id,
            false,
            false,
        );
    }
    markers::record_container(&state.proxied, &state.data_dir, &name, Some(&container_id));

    if was_held {
        markers::clear_trip_record(&state.proxied, &state.data_dir, &name);
        let _ = markers::set_held(
            &state.proxied,
            &state.data_dir,
            &name,
            false,
            false,
            false,
            false,
        );
    }
    if let Some(prev) = previous.as_ref()
        && id_of(prev) != container_id
        && is_ours(Some(prev), slug, proxy_id)
    {
        remove_anonymous_volumes(state, prev).await;
    }

    Ok(json!({
        "container_id": container_id,
        "tunnel_id": id_of(&tunnel),
        "exit": exit_info,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn deploy_earner_in_tunnel(
    state: &WorkerState,
    slug: &str,
    proxy_id: i64,
    name: &str,
    earner: &Map<String, Value>,
    tunnel: &Value,
    previous: Option<&Value>,
    previous_id: &str,
    first: bool,
    deadline: Instant,
) -> Result<String, (ProxyError, Option<String>)> {
    let tunnel_id = id_of(tunnel);
    let network_mode = format!("container:{tunnel_id}");
    if let Err(_resp) = guards::route_check(state, slug, &network_mode, false).await {
        return Err((
            ProxyError::tunnel_status(
                StatusCode::FORBIDDEN,
                t("err.route_gate.not_tunnel", json!({"slug": slug})),
            ),
            None,
        ));
    }

    let image = earner
        .get("image")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let env_map = extract_string_map(earner.get("env"));
    let cap_add = extract_string_list(earner.get("cap_add"));
    let devices = extract_string_list(earner.get("devices"));
    let volumes = extract_volumes(earner.get("volumes"));
    let resources: ResourcesSpec = earner
        .get("resources")
        .and_then(Value::as_object)
        .map(parse_resources_map)
        .unwrap_or_default();
    let command: Option<Vec<String>> = match earner.get("command") {
        Some(Value::String(s)) if !s.trim().is_empty() => {
            Some(secret_env::shlex_split(s).ok_or_else(|| {
                (
                    ProxyError::tunnel_status(
                        StatusCode::BAD_REQUEST,
                        "Command has an unclosed quote or trailing escape.",
                    ),
                    None,
                )
            })?)
        }
        Some(Value::Array(arr)) => {
            let v: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect();
            if v.is_empty() { None } else { Some(v) }
        }
        _ => None,
    };

    let mut labels = extract_string_map(earner.get("labels"));
    let category = labels
        .get(LABEL_CATEGORY)
        .cloned()
        .unwrap_or_else(|| "bandwidth".to_owned());
    labels.insert(MANAGED_LABEL.to_owned(), "true".to_owned());
    labels.insert(LABEL_SERVICE.to_owned(), slug.to_owned());
    labels.insert(LABEL_VERSION.to_owned(), state.version.clone());
    labels.insert(LABEL_DEPLOYED_BY.to_owned(), "worker".to_owned());
    labels.insert(LABEL_CATEGORY.to_owned(), category);
    labels.insert(LABEL_PROXY.to_owned(), proxy_id.to_string());

    let stop_secs = stop_timeout(state, slug);

    // Move previous container aside if replacing.
    let aside_name = format!("{name}{REPLACED_SUFFIX}");
    if !first && let Some(prev) = previous {
        let prev_id = id_of(prev);
        let _ = state.docker.stop_container(prev_id, Some(stop_secs)).await;
        if let Err(err) = refuse_past(deadline, &image) {
            return Err((err, None));
        }
        if let Ok(Some(stale_aside)) = get_container(state, &aside_name).await {
            let _ = remove_quietly(state, &stale_aside, 2, false, true).await;
        }
        if let Err(err) = state.docker.rename_container(prev_id, &aside_name).await {
            return Err((ProxyError::Docker(err), None));
        }
    }

    let mut payload = build_create_payload(
        &image,
        name,
        &env_map,
        &BTreeMap::new(),
        &volumes,
        Some(&network_mode),
        None,
        None,
        &cap_add,
        &devices,
        &[],
        None,
        command.as_deref(),
        None,
        &labels,
        &resources,
        None,
        false,
        stop_secs,
        512,
        None,
    );
    // Proxied earners NEVER get Docker's restart policy: only the worker starts them
    // into a proven-ready tunnel run.
    if let Some(hc) = payload.get_mut("HostConfig").and_then(Value::as_object_mut) {
        hc.insert("RestartPolicy".to_owned(), json!({"Name": "no"}));
    }

    let cid = state
        .docker
        .create_container(name, &payload)
        .await
        .map_err(|err| (ProxyError::Docker(err), None))?;
    if let Err(err) =
        markers::record_created(&state.proxied, &state.data_dir, name, previous_id, &cid)
    {
        return Err((err, Some(cid)));
    }
    let created = get_container(state, &cid)
        .await
        .map_err(|err| (ProxyError::Docker(err), Some(cid.clone())))?
        .ok_or_else(|| {
            (
                ProxyError::tunnel("The created earner disappeared before start."),
                Some(cid.clone()),
            )
        })?;

    if let Err(err) = started_or_raise(state, &created, tunnel, slug, false).await {
        return Err((err, Some(cid)));
    }

    // Retire the moved-aside original container once the new one is running in a ready tunnel.
    if !first && let Ok(Some(aside)) = get_container(state, &aside_name).await {
        let _ = remove_quietly(state, &aside, 2, false, false).await;
    }

    Ok(cid)
}

/// `proxy_tunnel.stop`: record held marker first, stop earner + halves + unused shared tunnel.
pub async fn stop(state: &WorkerState, slug: &str, proxy_id: i64) -> Result<Value, ProxyError> {
    let plock = state.proxied.proxy_lock(proxy_id);
    let _pguard = plock.lock().await;
    let name = earner_name(slug, proxy_id);
    let earner = get_container(state, &name)
        .await
        .map_err(ProxyError::Docker)?
        .filter(|e| is_ours(Some(e), slug, proxy_id));
    let tunnel = tunnel_of(state, earner.as_ref(), slug, proxy_id)
        .await
        .map_err(ProxyError::Docker)?;

    let mut halves = Vec::new();
    for suffix in [MOVING_SUFFIX, STAGED_SUFFIX, REPLACED_SUFFIX] {
        let hname = format!("{name}{suffix}");
        if let Some(c) = get_container(state, &hname)
            .await
            .map_err(ProxyError::Docker)?
            && is_ours(Some(&c), slug, proxy_id)
            && is_earner(Some(&c))
        {
            halves.push(c);
        }
    }
    if earner.is_none() && tunnel.is_none() && halves.is_empty() {
        return Err(ProxyError::NotFound {
            message: t(
                "err.proxy_tunnel.no_proxied_copy_through_proxy",
                json!({"slug": slug, "proxy_id": proxy_id}),
            ),
        });
    }
    let was_held = markers::held(&state.proxied, &state.data_dir)
        .map_err(|exc| {
            ProxyError::tunnel(t(
                "err.proxy_tunnel.could_not_read_which_copies",
                json!({"exc": exc.to_string(), "name": name}),
            ))
        })?
        .contains(&name);
    let tunnel_live = tunnel.as_ref().is_some_and(is_live);
    let live = earner.as_ref().is_some_and(is_live) || halves.iter().any(is_live);
    let was_running = if halves.is_empty() && !is_shared(tunnel.as_ref(), None) {
        live || (tunnel_live && !was_held)
    } else {
        !was_held || live
    };

    let not_flushed = match markers::set_held(
        &state.proxied,
        &state.data_dir,
        &name,
        true,
        true,
        false,
        false,
    ) {
        Ok(()) => None,
        Err(ProxyError::RecordNotFlushed { message }) => Some(message),
        Err(other) => return Err(other),
    };

    let (ran, half_failure, gate_failure) = halt(
        state,
        slug,
        earner.as_ref(),
        tunnel.as_ref(),
        tunnel_live,
        was_running,
        &halves,
    )
    .await?;

    Ok(stopped_reply(
        &name,
        ran,
        half_failure.as_deref(),
        not_flushed.as_deref(),
        gate_failure.as_deref(),
    ))
}

fn stopped_reply(
    name: &str,
    was_running: bool,
    half_failure: Option<&str>,
    not_flushed: Option<&str>,
    gate_failure: Option<&str>,
) -> Value {
    let mut out = json!({"was_running": was_running});
    let mut notes = Vec::new();
    let mut single_reason_wire: Option<Value> = None;
    if let Some(err) = not_flushed {
        let msg = t(
            "reason.tunnel.stop_not_durable",
            json!({"name": name, "error": err}),
        );
        notes.push(msg);
        single_reason_wire = Some(json!({
            "key": "reason.tunnel.stop_not_durable",
            "params": {"name": name, "error": err},
        }));
        out["durable"] = json!(false);
    }
    if let Some(hf) = half_failure {
        notes.push(format!(
            "{name} was stopped, but what an interrupted move or redeploy left of it could not be stopped ({hf}). Stop it again."
        ));
    }
    if let Some(gf) = gate_failure {
        notes.push(format!(
            "{name} was stopped, but the gate of its tunnel could not be stopped ({}). Stop it again.",
            redact::redact(gf, &[])
        ));
    }
    if !notes.is_empty() {
        out["warning"] = json!(notes.join(" "));
        if notes.len() == 1
            && let Some(wire) = single_reason_wire
        {
            out["warning_wire"] = wire;
        }
    }
    out
}

async fn halt(
    state: &WorkerState,
    slug: &str,
    earner: Option<&Value>,
    tunnel: Option<&Value>,
    tunnel_live: bool,
    was_running: bool,
    halves: &[Value],
) -> Result<(bool, Option<String>, Option<String>), ProxyError> {
    let stime = stop_timeout(state, slug);
    let mut half_failure: Option<String> = None;
    let mut gate_failure: Option<String> = None;
    let mut live_failure: Option<ProxyError> = None;

    for half in halves {
        let was_live = is_live(half);
        match state.docker.stop_container(id_of(half), Some(stime)).await {
            Ok(()) | Err(DockerError::NotFound(_)) => {}
            Err(err) => {
                if was_live {
                    if live_failure.is_none() {
                        live_failure = Some(ProxyError::Docker(err));
                    }
                } else if half_failure.is_none() {
                    half_failure = Some(err.to_string());
                }
            }
        }
    }

    if let Some(t) = tunnel
        && !is_shared(Some(t), None)
    {
        state
            .docker
            .stop_container(id_of(t), Some(SIDECAR_STOP_SECONDS))
            .await
            .map_err(ProxyError::Docker)?;
        if let Err(err) = gate::stop_gate(state, t, true).await {
            gate_failure = Some(err.message());
        }
        if let Some(e) = earner {
            state
                .docker
                .stop_container(id_of(e), Some(stime))
                .await
                .map_err(ProxyError::Docker)?;
        }
        if let Some(lf) = live_failure {
            return Err(lf);
        }
        return Ok((was_running, half_failure, gate_failure));
    }

    let mut failure = live_failure;
    if let Some(e) = earner
        && let Err(err) = state.docker.stop_container(id_of(e), Some(stime)).await
        && failure.is_none()
    {
        failure = Some(ProxyError::Docker(err));
    }

    if let Some(t) = tunnel
        && let Ok(stopped) = markers::held(&state.proxied, &state.data_dir)
    {
        let any_unheld = members(state, t)
            .await
            .map_err(ProxyError::Docker)?
            .into_iter()
            .any(|m| !stopped.contains(&name_of(&m)));
        if !any_unheld {
            if tunnel_live {
                state
                    .docker
                    .stop_container(id_of(t), Some(SIDECAR_STOP_SECONDS))
                    .await
                    .map_err(ProxyError::Docker)?;
            }
            if let Err(err) = gate::stop_gate(state, t, true).await {
                gate_failure = Some(err.message());
            }
        }
    }

    if let Some(err) = failure {
        return Err(err);
    }
    Ok((was_running, half_failure, gate_failure))
}

/// `proxy_tunnel.start`: start a stopped proxied copy (core Part A; refuses Part B move/replace).
#[allow(clippy::too_many_arguments)]
pub async fn start(
    state: &WorkerState,
    slug: &str,
    proxy_id: i64,
    proxy: Option<&Map<String, Value>>,
    own_ip: Option<&str>,
    expected_container: Option<&str>,
    expected_containers: Option<&BTreeMap<String, String>>,
    unless_tripped: bool,
) -> Result<Value, ProxyError> {
    let rlock = route_lock(state, slug);
    let _rguard = rlock.lock().await;
    let plock = state.proxied.proxy_lock(proxy_id);
    let _pguard = plock.lock().await;

    let name = earner_name(slug, proxy_id);
    let effective_expected: Option<&str> = if let Some(map) = expected_containers {
        let valid = map.contains_key(slug)
            && map.iter().all(|(k, v)| {
                !k.is_empty()
                    && k.bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                    && k.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
                    })
                    && v.len() == 64
                    && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            });
        if !valid {
            return Err(ProxyError::tunnel_status(
                StatusCode::UNPROCESSABLE_ENTITY,
                t("err.proxy_tunnel.expected_full_docker_ids_all", json!({})),
            ));
        }
        Some(map[slug].as_str())
    } else if expected_container == Some("none") {
        None
    } else {
        expected_container
    };

    for suffix in [STAGED_SUFFIX, MOVING_SUFFIX] {
        let half = format!("{name}{suffix}");
        if get_container(state, &half)
            .await
            .map_err(ProxyError::Docker)?
            .is_some()
        {
            return Err(ProxyError::RecoveryConflict {
                message: t(
                    "err.proxy_tunnel.recovery_skipped_container_still_holds_2",
                    json!({"name": name, "value": half}),
                ),
            });
        }
    }

    let earner = get_container(state, &name)
        .await
        .map_err(ProxyError::Docker)?;
    require_deploy_target(effective_expected, earner.as_ref())?;
    let Some(earner) = earner.filter(|e| is_ours(Some(e), slug, proxy_id)) else {
        return Err(ProxyError::NotFound {
            message: t(
                "err.proxy_tunnel.no_proxied_copy_through_proxy",
                json!({"slug": slug, "proxy_id": proxy_id}),
            ),
        });
    };

    let unfinished =
        markers::recorded_failed(&state.data_dir, &name, id_of(&earner)).map_err(|exc| {
            ProxyError::tunnel(t(
                "err.proxy_tunnel.could_not_read_which_deploys",
                json!({"exc": exc.to_string(), "name": name}),
            ))
        })?;
    if unfinished {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.not_started_deploy_did_not",
            json!({"name": name}),
        )));
    }

    let tunnel = tunnel_of(state, Some(&earner), slug, proxy_id)
        .await
        .map_err(ProxyError::Docker)?;

    if unless_tripped {
        let trip = tripped(state, tunnel.as_ref()).await.unwrap_or(true)
            || markers::tripped_copies(&state.proxied, &state.data_dir)
                .map(|s| s.contains(&name))
                .unwrap_or(true);
        if trip {
            return Err(ProxyError::TunnelTripped {
                message: format!("{name}: {}", t("fleet.copy.tripped", json!({}))),
            });
        }
    }

    let Some(tunnel) = tunnel else {
        return if proxy.is_some() {
            Err(ProxyError::NotImplementedYet {
                message: format!(
                    "Rebuilding a copy ({name}) whose tunnel is gone requires Part B."
                ),
            })
        } else {
            Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.tunnel_gone_start_dashboard_current",
                json!({"name": name}),
            )))
        };
    };

    if !is_shared(Some(&tunnel), None)
        || replaced_before_use(&tunnel)
        || tunnel_id_of(&earner) != id_of(&tunnel)
    {
        return Err(ProxyError::NotImplementedYet {
            message: format!("Moving or replacing the tunnel of {name} requires Part B."),
        });
    }

    let tid = id_of(&tunnel).to_owned();
    let secrets = proxy.map(redact::proxy_secret_values).unwrap_or_default();

    // If proxy settings were passed, verify whether settings match (Part A handles same-settings
    // start; settings rewrite in-place is Part B).
    if let Some(p) = proxy {
        let key = own_key(Some(&tunnel));
        let files = build_secret_files(state, p, own_ip, &shared_label(proxy_id, key))
            .await
            .map_err(|e| e.redact_with(&secrets))?;
        let cur_settings = read_secret_file(state, &tid, "settings").await;
        let cur_own_ip = read_secret_file(state, &tid, "own_ip").await;
        let same_settings = cur_settings.as_deref() == files.get("settings").map(String::as_str)
            && (files.get("own_ip").is_none_or(String::is_empty)
                || cur_own_ip.as_deref() == files.get("own_ip").map(String::as_str));
        if !same_settings {
            return Err(ProxyError::NotImplementedYet {
                message: format!("Rewriting tunnel settings in place for {name} requires Part B."),
            });
        }
    }

    // Bring tunnel up if stopped or isolated with gate down.
    let mut cur_tunnel = get_container(state, &tid)
        .await
        .map_err(ProxyError::Docker)?
        .unwrap_or(tunnel);
    if status_of(&cur_tunnel) == "running"
        && gate::is_isolated(Some(&cur_tunnel))
        && !gate::gate_running(state, &cur_tunnel)
            .await
            .map_err(ProxyError::Docker)?
    {
        let _ = state
            .docker
            .stop_container(&tid, Some(SIDECAR_STOP_SECONDS))
            .await;
        cur_tunnel = get_container(state, &tid)
            .await
            .map_err(ProxyError::Docker)?
            .unwrap_or(cur_tunnel);
        if status_of(&cur_tunnel) == "running" {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.docker_did_not_stop_gate_down",
                json!({"name": name_of(&cur_tunnel)}),
            )));
        }
    }

    if status_of(&cur_tunnel) != "running" {
        refresh_proxy_ip(state, &cur_tunnel)
            .await
            .map_err(|e| e.redact_with(&secrets))?;
        gate::gate_up(state, &cur_tunnel, false, None, None)
            .await
            .map_err(|e| e.redact_with(&secrets))?;
        if let Err(err) = state.docker.start_container(&tid).await {
            if let Ok(Some(t)) = get_container(state, &tid).await
                && !is_live(&t)
            {
                let _ = gate::stop_gate(state, &t, false).await;
            }
            return Err(ProxyError::Docker(err).redact_with(&secrets));
        }
    }

    let exit_info = match ready_with_gate(state, &cur_tunnel).await {
        Ok(info) => info,
        Err(err) => {
            stop_if_unwanted(state, &cur_tunnel).await;
            return Err(err.redact_with(&secrets));
        }
    };

    if unless_tripped {
        let trip = tripped(state, Some(&cur_tunnel)).await.unwrap_or(true)
            || markers::tripped_copies(&state.proxied, &state.data_dir)
                .map(|s| s.contains(&name))
                .unwrap_or(true);
        if trip {
            stop_if_unwanted(state, &cur_tunnel).await;
            return Err(ProxyError::TunnelTripped {
                message: format!("{name}: {}", t("fleet.copy.tripped", json!({}))),
            });
        }
    }

    let not_durable =
        match markers::clear_held_for_start(&state.proxied, &state.data_dir, &name, false) {
            Ok(nd) => nd,
            Err(err) => {
                stop_if_unwanted(state, &cur_tunnel).await;
                return Err(err);
            }
        };

    let cur_earner = get_container(state, id_of(&earner))
        .await
        .map_err(ProxyError::Docker)?
        .unwrap_or(earner);
    cur_tunnel = get_container(state, &tid)
        .await
        .map_err(ProxyError::Docker)?
        .unwrap_or(cur_tunnel);

    if status_of(&cur_earner) == "running" {
        if started_at(&cur_tunnel) > started_at(&cur_earner) {
            started_or_raise(state, &cur_earner, &cur_tunnel, slug, true).await?;
        }
    } else {
        started_or_raise(state, &cur_earner, &cur_tunnel, slug, false).await?;
    }

    if !unless_tripped {
        state
            .proxied
            .pending_gate_stops
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&tid);
    }

    Ok(started_reply(exit_info, &name, not_durable.as_deref()))
}

fn started_reply(exit_info: Value, name: &str, not_durable: Option<&str>) -> Value {
    match not_durable {
        None => json!({"exit": exit_info}),
        Some(err) => {
            let msg = t(
                "reason.tunnel.start_not_durable",
                json!({"name": name, "error": err}),
            );
            json!({
                "exit": exit_info,
                "durable": false,
                "warning": msg,
                "warning_wire": {
                    "key": "reason.tunnel.start_not_durable",
                    "params": {"name": name, "error": err},
                },
            })
        }
    }
}

async fn stop_if_unwanted(state: &WorkerState, tunnel: &Value) {
    let Ok(stopped) = markers::held(&state.proxied, &state.data_dir) else {
        return;
    };
    let Ok(mems) = members(state, tunnel).await else {
        return;
    };
    if !mems.iter().any(|m| !stopped.contains(&name_of(m))) {
        let _ = state
            .docker
            .stop_container(id_of(tunnel), Some(SIDECAR_STOP_SECONDS))
            .await;
        let _ = gate::stop_gate(state, tunnel, false).await;
    }
}

/// `proxy_tunnel.restart`: restart a running, unheld copy in place inside its ready tunnel.
pub async fn restart(state: &WorkerState, slug: &str, proxy_id: i64) -> Result<Value, ProxyError> {
    let plock = state.proxied.proxy_lock(proxy_id);
    let _pguard = plock.lock().await;
    let name = earner_name(slug, proxy_id);
    let earner = get_container(state, &name)
        .await
        .map_err(ProxyError::Docker)?;
    let Some(earner) = earner.filter(|e| is_ours(Some(e), slug, proxy_id) && is_earner(Some(e)))
    else {
        return Err(ProxyError::NotFound {
            message: t(
                "err.proxy_tunnel.no_proxied_copy_through_proxy",
                json!({"slug": slug, "proxy_id": proxy_id}),
            ),
        });
    };

    let stopped = markers::held(&state.proxied, &state.data_dir)
        .map_err(|exc| {
            ProxyError::tunnel(t(
                "err.proxy_tunnel.could_not_read_which_copies",
                json!({"exc": exc.to_string(), "name": name}),
            ))
        })?
        .contains(&name);
    let unfinished =
        markers::recorded_failed(&state.data_dir, &name, id_of(&earner)).map_err(|exc| {
            ProxyError::tunnel(t(
                "err.proxy_tunnel.could_not_read_which_copies",
                json!({"exc": exc.to_string(), "name": name}),
            ))
        })?;

    if unfinished {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.left_deploy_did_not_finish",
            json!({"name": name}),
        )));
    }
    if stopped {
        return Err(ProxyError::CopyNotRunning {
            message: t(
                "err.proxy_tunnel.stopped_owner_traffic_cap_left",
                json!({"name": name}),
            ),
        });
    }
    let st = status_of(&earner);
    if st != "running" {
        let msg = t("err.proxy_tunnel.not_running_left", json!({"name": name}));
        return if matches!(st, "created" | "exited") {
            Err(ProxyError::CopyNotRunning { message: msg })
        } else {
            Err(ProxyError::tunnel(msg))
        };
    }

    let tunnel = tunnel_of(state, Some(&earner), slug, proxy_id)
        .await
        .map_err(ProxyError::Docker)?;
    let ok = match tunnel.as_ref() {
        Some(t) => start_in_ready_run(state, &earner, t, slug, true).await?,
        None => false,
    };
    if !ok {
        return Err(ProxyError::tunnel_status(
            StatusCode::SERVICE_UNAVAILABLE,
            t(
                "err.proxy_tunnel.not_restarted_tunnel_gone_not",
                json!({"name": name}),
            ),
        ));
    }
    Ok(json!({"restarted": name}))
}

/// `proxy_tunnel.remove`: remove one copy, its asides, markers, and its tunnel if empty.
pub async fn remove(
    state: &WorkerState,
    slug: &str,
    proxy_id: i64,
) -> Result<Vec<String>, ProxyError> {
    let plock = state.proxied.proxy_lock(proxy_id);
    let _pguard = plock.lock().await;
    remove_inner(state, slug, proxy_id, true).await
}

async fn remove_inner(
    state: &WorkerState,
    slug: &str,
    proxy_id: i64,
    drop_shared: bool,
) -> Result<Vec<String>, ProxyError> {
    let mut removed = Vec::new();
    let name = earner_name(slug, proxy_id);
    let earner = get_container(state, &name)
        .await
        .map_err(ProxyError::Docker)?
        .filter(|e| is_ours(Some(e), slug, proxy_id));

    let mut asides = Vec::new();
    for suffix in [REPLACED_SUFFIX, MOVING_SUFFIX, STAGED_SUFFIX] {
        let aname = format!("{name}{suffix}");
        if let Some(c) = get_container(state, &aname)
            .await
            .map_err(ProxyError::Docker)?
            && is_ours(Some(&c), slug, proxy_id)
            && is_earner(Some(&c))
        {
            asides.push(c);
        }
    }

    let mut tunnels = Vec::new();
    if let Some(t) = tunnel_of(state, earner.as_ref(), slug, proxy_id)
        .await
        .map_err(ProxyError::Docker)?
    {
        tunnels.push(t);
    }
    for aside in &asides {
        if let Some(t) = tunnel_of(state, Some(aside), slug, proxy_id)
            .await
            .map_err(ProxyError::Docker)?
        {
            tunnels.push(t);
        }
    }

    let stime = stop_timeout(state, slug);
    for c in earner.iter().chain(asides.iter()) {
        remove_quietly(state, c, stime, true, true)
            .await
            .map_err(ProxyError::Docker)?;
        removed.push(name_of(c));
    }
    markers::forget_removed_copy(&state.proxied, &state.data_dir, &name);

    if let Some(legacy) = get_container(state, &tunnel_name(slug, proxy_id))
        .await
        .map_err(ProxyError::Docker)?
    {
        tunnels.push(legacy);
    }

    let mut seen_ids = BTreeSet::new();
    for candidate in tunnels {
        let cid = id_of(&candidate).to_owned();
        if !seen_ids.insert(cid) {
            continue;
        }
        if is_tunnel(Some(&candidate), Some(proxy_id))
            && !is_shared(Some(&candidate), None)
            && is_ours(Some(&candidate), slug, proxy_id)
        {
            remove_quietly(state, &candidate, SIDECAR_STOP_SECONDS, true, true)
                .await
                .map_err(ProxyError::Docker)?;
            removed.push(name_of(&candidate));
        } else if drop_shared && is_shared(Some(&candidate), Some(proxy_id)) {
            removed.extend(drop_if_empty(state, &candidate).await?);
        }
    }
    Ok(removed)
}

pub async fn drop_if_empty(state: &WorkerState, tunnel: &Value) -> Result<Vec<String>, ProxyError> {
    if !is_shared(Some(tunnel), None) {
        return Ok(Vec::new());
    }
    if !members(state, tunnel)
        .await
        .map_err(ProxyError::Docker)?
        .is_empty()
    {
        return Ok(Vec::new());
    }
    remove_quietly(state, tunnel, SIDECAR_STOP_SECONDS, true, true)
        .await
        .map_err(ProxyError::Docker)?;
    Ok(vec![name_of(tunnel)])
}

/// `proxy_tunnel.remove_all`: remove every proxied copy of `slug` across all proxies.
pub async fn remove_all(state: &WorkerState, slug: &str) -> Result<Vec<String>, ProxyError> {
    let filters = json!({
        "label": [
            format!("{LABEL_SERVICE}={slug}"),
            format!("{MANAGED_LABEL}=true"),
            LABEL_PROXY,
        ],
    });
    let initial = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await
        .map_err(ProxyError::Docker)?;

    let pids: BTreeSet<String> = initial
        .iter()
        .map(|c| label(c, LABEL_PROXY).unwrap_or("").to_owned())
        .collect();

    let mut removed = Vec::new();
    let mut left = Vec::new();

    for pid_str in pids {
        let _pguard = if let Ok(pid) = pid_str.parse::<i64>() {
            let lock = state.proxied.proxy_lock(pid);
            Some(lock.lock_owned().await)
        } else {
            None
        };

        let listed = state
            .docker
            .list_containers_with_filters(true, Some(&filters))
            .await
            .map_err(ProxyError::Docker)?;
        let mut found = Vec::new();
        for item in listed {
            if label(&item, LABEL_PROXY).unwrap_or("") != pid_str {
                continue;
            }
            if let Some(full) = get_container(state, id_of(&item))
                .await
                .map_err(ProxyError::Docker)?
            {
                found.push(full);
            }
        }

        let shared_ids: BTreeSet<String> = found
            .iter()
            .filter(|c| is_earner(Some(c)))
            .map(|c| tunnel_id_of(c).to_owned())
            .filter(|s| !s.is_empty())
            .collect();

        // Earners first, then tunnels.
        found.sort_by_key(|c| label(c, LABEL_ROLE) == Some(ROLE_TUNNEL));

        let mut gone = BTreeSet::new();
        let mut kept = BTreeSet::new();

        for c in &found {
            let cname = name_of(c);
            let canonical = cname
                .strip_suffix(REPLACED_SUFFIX)
                .unwrap_or(&cname)
                .strip_suffix(MOVING_SUFFIX)
                .unwrap_or(&cname)
                .strip_suffix(STAGED_SUFFIX)
                .unwrap_or(&cname)
                .to_owned();
            let _ = remove_quietly(state, c, SIDECAR_STOP_SECONDS, true, true).await;
            match get_container(state, id_of(c)).await {
                Ok(None) => {
                    removed.push(cname);
                    if is_earner(Some(c)) {
                        gone.insert(canonical);
                    }
                }
                Ok(Some(_)) | Err(_) => {
                    left.push(cname);
                    if is_earner(Some(c)) {
                        kept.insert(canonical);
                    }
                }
            }
        }

        for name in gone.difference(&kept) {
            markers::forget_removed_copy(&state.proxied, &state.data_dir, name);
        }

        if let Ok(pid) = pid_str.parse::<i64>() {
            for tid in shared_ids {
                if let Some(tunnel) = get_container(state, &tid)
                    .await
                    .map_err(ProxyError::Docker)?
                    && is_shared(Some(&tunnel), Some(pid))
                    && let Ok(dropped) = drop_if_empty(state, &tunnel).await
                {
                    removed.extend(dropped);
                }
            }
        }
    }

    // Clean up stale move markers whose containers are already absent.
    if let Ok(records) = markers::read_names(&markers::marker_path(&state.data_dir, MOVE_MARKER)) {
        let prefix = format!("cashpilot-{slug}-p");
        for entry in records {
            let name = entry.split('@').next().unwrap_or("");
            if let Some(rest) = name.strip_prefix(&prefix)
                && let Ok(pid) = rest.parse::<i64>()
            {
                let plock = state.proxied.proxy_lock(pid);
                let _pguard = plock.lock().await;
                let any_exists = [
                    name.to_owned(),
                    format!("{name}{MOVING_SUFFIX}"),
                    format!("{name}{STAGED_SUFFIX}"),
                    format!("{name}{REPLACED_SUFFIX}"),
                ];
                let mut present = false;
                for candidate in &any_exists {
                    if get_container(state, candidate)
                        .await
                        .ok()
                        .flatten()
                        .is_some()
                    {
                        present = true;
                        break;
                    }
                }
                if !present {
                    markers::forget_removed_copy(&state.proxied, &state.data_dir, name);
                }
            }
        }
    }

    if !left.is_empty() {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.docker_did_not_remove",
            json!({"left": left.join(", ")}),
        )));
    }
    let _ = (is_managed, going, read_exit, Duration::from_secs(0));
    Ok(removed)
}

fn extract_string_list(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn extract_string_map(val: Option<&Value>) -> BTreeMap<String, String> {
    val.and_then(Value::as_object)
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_resources_map(obj: &Map<String, Value>) -> ResourcesSpec {
    ResourcesSpec {
        mem_limit: obj
            .get("mem_limit")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        mem_reservation: obj
            .get("mem_reservation")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        oom_score_adj: obj.get("oom_score_adj").and_then(Value::as_i64),
        cpu_shares: obj.get("cpu_shares").and_then(Value::as_i64),
    }
}

fn extract_volumes(val: Option<&Value>) -> Vec<(String, String, String)> {
    let Some(obj) = val.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (src, spec) in obj {
        if let Some(m) = spec.as_object() {
            let bind = m.get("bind").and_then(Value::as_str).unwrap_or("");
            let mode = m.get("mode").and_then(Value::as_str).unwrap_or("rw");
            if !bind.is_empty() {
                out.push((src.clone(), bind.to_owned(), mode.to_owned()));
            }
        }
    }
    out
}
