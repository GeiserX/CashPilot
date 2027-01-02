//! Core proxied-copy operations (`app/proxy_tunnel.py:3977-5508, 7645-7654` and
//! `app/worker_api.py:_deploy_routed`).

use super::RETIRED_SUFFIX;

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    sync::{Arc, Mutex},
    time::Instant,
};

use axum::http::StatusCode;
use cashpilot_tunnel_spec::{
    ISOLATED_SUFFIX, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE, ROLE_TUNNEL, TEST_SLUG, TUNNEL_PREFIX,
    earner_name, redact, shared_label, shared_tunnel_name, tunnel_name,
};
use cashpilot_worker_runtime::{DockerError, MANAGED_LABEL};
use serde_json::{Map, Value, json};

use crate::{
    deploy::{REPLACED_SUFFIX, ResourcesSpec},
    guards::{
        id_of, label, name_of, route_lock, route_mark, route_release_restore, routed, status_of,
        stop_timeout,
    },
    i18n::t,
    proxy_tunnel::{
        MOVING_SUFFIX, ProxyError, SIDECAR_STOP_SECONDS, STAGED_SUFFIX, gate,
        markers::{self, FAILED_MARKER, KEPT_MARKER, MOVE_MARKER, NEW_MARKER},
        resolve_tunnel_image,
        sidecar::{
            age_seconds, build_secret_files, get_container, going, is_earner, is_live, is_ours,
            is_shared, is_tunnel, is_tunnel_for, members, own_key, read_exit, ready_with_gate,
            refresh_proxy_ip, remove_anonymous_volumes, remove_quietly, start_in_ready_run,
            start_sidecar, started_at, started_or_raise, tripped, tunnel_id_of, tunnel_of,
        },
    },
    state::{LABEL_CATEGORY, WorkerState},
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
    .await
    .map_err(|err| match err {
        ProxyError::WorkerShuttingDown => ProxyError::tunnel_status(
            StatusCode::SERVICE_UNAVAILABLE,
            "Proxy test was not started: worker is shutting down.",
        ),
        other => other,
    })?;
    let ms = began.elapsed().as_millis() as u64;
    // As in 3.x, a test tunnel that Docker does not remove is an error, not a passed test.
    remove_quietly(state, &sidecar, SIDECAR_STOP_SECONDS, true, true)
        .await
        .map_err(ProxyError::Docker)?;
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

/// Read the current worker egress IP (override for tests, else cached fence egress IP,
/// falling back to a live lookup when the cache is empty).
pub async fn own_egress_ip_async(state: &WorkerState) -> Option<String> {
    if let Some(ov) = state
        .proxied
        .egress_ip_override
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return ov;
    }
    if let Some(ip) = state
        .fence
        .egress_ip
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return Some(ip);
    }
    let ip = crate::heartbeat::detect_egress_ip(state).await;
    if let Some(ref found) = ip {
        crate::lan_fence::set_egress_ip(state, Some(found));
    }
    ip
}

/// Look up this worker's public address now instead of using a remembered one.
/// `None` when it cannot be told: detection is off, or no lookup answered.
pub async fn refresh_own_egress_ip(state: &WorkerState) -> Option<String> {
    if let Some(ov) = state
        .proxied
        .egress_ip_override
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return ov;
    }
    crate::heartbeat::refresh_egress_ip(state).await
}

/// The public address the last lookup of this worker found, IPv4 or IPv6, without a new lookup.
/// The LAN fence remembers IPv4 only.
pub fn last_own_egress_ip(state: &WorkerState) -> Option<String> {
    if let Some(ov) = state
        .proxied
        .egress_ip_override
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return ov;
    }
    let rt = state
        .heartbeat_state
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    rt.egress_cache.as_ref().and_then(|(ip, _)| ip.clone())
}

/// The address a start or deploy of `name` compares its exit with. A copy the watchdog
/// stopped gets a new lookup, because this box's address may have changed since.
pub async fn own_egress_ip_for_copy(state: &WorkerState, name: &str) -> Option<String> {
    if super::watchdog::held_by_watchdog(state, name)
        && let Some(ip) = refresh_own_egress_ip(state).await
    {
        return Some(ip);
    }
    own_egress_ip_async(state).await
}

/// Record `own_ip` in a stopped tunnel, so that its next run compares its exit with it.
/// A running tunnel that no copy wants is stopped first; one that is in use is left alone.
async fn record_own_ip(
    state: &WorkerState,
    tunnel: Value,
    own_ip: &str,
) -> Result<Value, ProxyError> {
    let tid = id_of(&tunnel).to_owned();
    let recorded = super::sidecar::read_secret_file(state, &tid, "own_ip").await;
    if recorded.as_deref() == Some(own_ip) {
        return Ok(tunnel);
    }
    let mut tunnel = tunnel;
    if is_live(&tunnel) {
        stop_if_unwanted(state, &tunnel).await;
        tunnel = state
            .docker
            .inspect_container(&tid)
            .await
            .map_err(ProxyError::Docker)?;
        if is_live(&tunnel) {
            return Ok(tunnel);
        }
    }
    let patch = BTreeMap::from([("own_ip".to_owned(), own_ip.to_owned())]);
    super::sidecar::put_secret_files(state, &tid, &patch)
        .await
        .map_err(ProxyError::Docker)?;
    Ok(tunnel)
}

/// Read the cached worker egress IP (override for tests, else cached fence egress IP).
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

fn refuse_past(deadline: Instant, image: &str, state: &WorkerState) -> Result<(), ProxyError> {
    if Instant::now() >= deadline {
        let minutes = (state.deploy_deadline.as_secs() / 60).max(1);
        return Err(ProxyError::tunnel_status(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.deploy_past_deadline",
                json!({"image": image, "minutes": minutes}),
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
    state: &Arc<WorkerState>,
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
    refuse_past(deadline, image, state)?;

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
    if let Err(err) = refuse_past(deadline, image, state) {
        route_release_restore(&state.data_dir, slug, before);
        return Err(err);
    }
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
    .await
    .map_err(|err| map_deploy_shutdown(slug, err));

    match res {
        Ok(out) => Ok(out),
        Err(err) => {
            if matches!(err, ProxyError::DeployTargetChanged { .. }) {
                route_release_restore(&state.data_dir, slug, before);
                return Err(err);
            }
            let secrets = redact::proxy_secret_values(proxy);
            let left: Vec<String> = match routed_copies(state, slug, Some(proxy_id)).await {
                Ok(list) => list
                    .into_iter()
                    .filter(|(pid, _)| *pid == proxy_id)
                    .map(|(_, n)| n)
                    .collect(),
                Err(look) => {
                    let short: String = redact::redact(&look.to_string(), &secrets)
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
                let detail_msg = redact::redact(&err.message(), &secrets);
                Err(ProxyError::Tunnel {
                    status: StatusCode::CONFLICT,
                    message: json!({
                        "error": "routed_copy_may_exist",
                        "message": t(
                            "worker.stays_routed_through_proxy_worker",
                            json!({
                                "detail": detail_msg,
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

pub fn format_pull_warning(image: &str, err: &DockerError) -> String {
    format!(
        "WARNING: Failed to pull image {image}: {} (trying local)",
        crate::deploy::redact_urls(&err.to_string())
    )
}

/// Non-routed deploy entrypoint (`proxy_tunnel.deploy`).
/// Lock order: `route_lock(slug)` -> `proxied.proxy_lock(proxy_id)` -> `claim_slug(slug)` (inside `deploy_raw_proxied`).
#[allow(clippy::too_many_arguments)]
pub async fn deploy(
    state: &Arc<WorkerState>,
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
    refuse_past(deadline, image, state)?;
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
    .map_err(|err| map_deploy_shutdown(slug, err))
}

fn map_deploy_shutdown(slug: &str, err: ProxyError) -> ProxyError {
    match err {
        ProxyError::WorkerShuttingDown => ProxyError::tunnel_status(
            StatusCode::SERVICE_UNAVAILABLE,
            t(
                "err.orchestrator.not_deployed_running_container_not",
                json!({"slug": slug, "problem": "worker is shutting down."}),
            ),
        ),
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
async fn deploy_inner(
    state: &Arc<WorkerState>,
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
    let _tunnel_img = resolve_tunnel_image(state)?;

    let name = earner_name(slug, proxy_id);
    // Settle any interrupted move when expected_container is unset; refuse if half-moved.
    if expected_container.is_none() {
        let mut has_half = false;
        for suffix in [STAGED_SUFFIX, MOVING_SUFFIX] {
            let half = format!("{name}{suffix}");
            if get_container(state, &half)
                .await
                .map_err(ProxyError::Docker)?
                .is_some()
            {
                has_half = true;
                break;
            }
        }
        if has_half {
            let _swap = state.proxied.swap_lock.lock().await;
            refuse_past(deadline, slug, state)?;
            let _ = super::recovery::settle_move(state, &name, 0.0).await;
        }
    }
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
        state.pull_image_shared(&image, pull_rem).await
    };
    if state.is_shutting_down() {
        return Err(ProxyError::tunnel_status(
            StatusCode::SERVICE_UNAVAILABLE,
            t(
                "err.orchestrator.not_deployed_running_container_not",
                json!({"slug": slug, "problem": "worker is shutting down."}),
            ),
        ));
    }
    if matches!(pull_res, Err(DockerError::Timeout)) {
        refuse_past(deadline, &image, state)?;
        let minutes = (state.deploy_deadline.as_secs() / 60).max(1);
        return Err(ProxyError::tunnel_status(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.deploy_past_deadline",
                json!({"image": image, "minutes": minutes}),
            ),
        ));
    }
    if let Err(refused) = pull_res {
        let _ = writeln!(
            std::io::stderr(),
            "{}",
            format_pull_warning(&image, &refused)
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

    // Settle any `-replaced` aside from a prior failed redeploy before touching
    // tunnels or deploy_raw (which would otherwise treat `-replaced` as a leftover).
    settle_before_deploy(state, &name, slug, proxy_id, None, false).await?;

    let old = get_container(state, &name)
        .await
        .map_err(ProxyError::Docker)?;
    let old_is_ours = is_ours(old.as_ref(), slug, proxy_id);
    let old_tunnel = if old_is_ours {
        tunnel_of(state, old.as_ref(), slug, proxy_id)
            .await
            .map_err(ProxyError::Docker)?
    } else {
        None
    };
    // A route that replaces a copy, or a copy that replaces a route: the old
    // earner's live mounts belong to the other kind, so none is kept. A tunnel
    // image or settings change of the same kind keeps the live mounts.
    let switched = if let Some(ref ot) = old_tunnel {
        (own_key(Some(ot)) == Some(slug)) != own_tunnel
    } else if old_is_ours {
        let was_routed = old.as_ref().and_then(|o| routed_by_volumes(o, proxy_id));
        was_routed != Some(own_tunnel)
    } else {
        false
    };

    // Count other copies across final, staged, and retired tunnels before deciding upgrade.
    let final_tunnel_name = shared_tunnel_name(proxy_id, key);
    let mut others_in_current = 0usize;
    for candidate_name in [
        final_tunnel_name.clone(),
        format!("{final_tunnel_name}{STAGED_SUFFIX}"),
        format!("{final_tunnel_name}{RETIRED_SUFFIX}"),
    ] {
        if let Some(ref cur) = get_container(state, &candidate_name)
            .await
            .map_err(ProxyError::Docker)?
            && is_tunnel_for(Some(cur), proxy_id, key)
        {
            others_in_current += members(state, cur)
                .await
                .map_err(ProxyError::Docker)?
                .into_iter()
                .filter(|m| name_of(m) != name)
                .count();
        }
    }
    let upgrade = others_in_current == 0;
    let (tunnel, exit_info) = super::tunnel_mgr::ensure_tunnel(
        state,
        proxy_id,
        Some(proxy),
        own_ip,
        super::tunnel_mgr::EnsureTunnelOpts {
            files: Some(files),
            upgrade,
            slug: key,
            deadline: Some(deadline),
            keep: Some(&name),
            expected_container,
            move_target: None,
            isolated: Some(isolated),
            starting: None,
            cap_copy: None,
        },
    )
    .await?;

    let retired_name = format!("{final_tunnel_name}{RETIRED_SUFFIX}");
    let retired_tunnel = get_container(state, &retired_name)
        .await
        .ok()
        .flatten()
        .filter(|r| is_tunnel_for(Some(r), proxy_id, key));

    let cleanup_tunnel_if_empty = |restore_retired: bool| {
        let tid = id_of(&tunnel).to_owned();
        let tun_clone = tunnel.clone();
        let ret = retired_tunnel.clone();
        async move {
            if restore_retired && let Some(ref r) = ret {
                super::tunnel_mgr::restore_retired(state, r, &tun_clone).await;
                return;
            }
            if let Ok(Some(t)) = get_container(state, &tid).await
                && matches!(members(state, &t).await, Ok(m) if m.is_empty())
            {
                let _ = remove_quietly(state, &t, SIDECAR_STOP_SECONDS, true, true).await;
            }
        }
    };

    if let Err(err) = refuse_past(deadline, &image, state) {
        cleanup_tunnel_if_empty(true).await;
        return Err(err);
    }

    let was_held = match markers::held(&state.proxied, &state.data_dir) {
        Ok(set) => set.contains(&name),
        Err(exc) => {
            cleanup_tunnel_if_empty(true).await;
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.could_not_read_which_copies",
                json!({"exc": exc.to_string(), "name": name}),
            )));
        }
    };

    let previous = match get_container(state, &name).await {
        Ok(p) => p,
        Err(err) => {
            cleanup_tunnel_if_empty(true).await;
            return Err(ProxyError::Docker(err));
        }
    };
    if let Err(err) = require_deploy_target(expected_container, previous.as_ref()) {
        cleanup_tunnel_if_empty(true).await;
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
        cleanup_tunnel_if_empty(true).await;
        return Err(err);
    }

    let first = previous.is_none() || !is_ours(previous.as_ref(), slug, proxy_id);
    let previous_id = if first {
        "none".to_owned()
    } else {
        id_of(previous.as_ref().unwrap()).to_owned()
    };

    let stale_new = match markers::read_names(&markers::marker_path(&state.data_dir, NEW_MARKER)) {
        Ok(set) => set.contains(&name),
        Err(exc) => {
            cleanup_tunnel_if_empty(true).await;
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.could_not_read_which_deploys",
                json!({"exc": exc.to_string(), "name": name}),
            )));
        }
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
            cleanup_tunnel_if_empty(true).await;
            return Err(err);
        }
    } else {
        if stale_new
            && let Err(err) =
                markers::bind_new(&state.proxied, &state.data_dir, &name, &previous_id)
        {
            cleanup_tunnel_if_empty(true).await;
            return Err(err);
        }
        if let Err(err) = markers::set_id(
            &state.proxied,
            &state.data_dir,
            KEPT_MARKER,
            &previous_id,
            true,
            true,
        ) {
            cleanup_tunnel_if_empty(true).await;
            return Err(err);
        }
    }

    // Deploy earner inside `container:<tunnel_id>` through `deploy::deploy_raw_proxied`.
    let created_id_cell: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let mut deploy_spec = build_proxied_deploy_spec(
        earner,
        &format!("container:{}", id_of(&tunnel)),
        expected_container,
    );
    if !own_tunnel {
        deploy_spec.moved_mounts.clear();
    }
    let on_created_state = state.clone();
    let on_created_name = name.clone();
    let on_created_prev = previous_id.clone();
    let on_created_cell = created_id_cell.clone();
    let start_state = state.clone();
    let start_tunnel = tunnel.clone();
    let start_slug = slug.to_owned();
    let retire_state = state.clone();

    let opts = crate::deploy::ProxiedDeployOpts {
        name: name.clone(),
        proxy_id,
        pulled: true,
        keep_targets: if switched {
            Some(BTreeSet::new())
        } else {
            None
        },
        on_created: Box::new(move |cid: &str| {
            *on_created_cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(cid.to_owned());
            markers::record_created(
                &on_created_state.proxied,
                &on_created_state.data_dir,
                &on_created_name,
                &on_created_prev,
                cid,
            )
            .map_err(proxy_err_to_deploy_err)
        }),
        start_created: Box::new(move |container: Value| {
            Box::pin(async move {
                started_or_raise(&start_state, &container, &start_tunnel, &start_slug, false)
                    .await
                    .map_err(proxy_err_to_deploy_err)
            })
        }),
        retire_replaced: Box::new(move |original: Value, replacement: Value| {
            Box::pin(async move {
                match super::move_engine::remove_original(
                    &retire_state,
                    &original,
                    &replacement,
                    None,
                    "",
                    None,
                    false,
                )
                .await
                {
                    // `remove_original` also answers `true` when Docker refused the removal, so
                    // only a missing container counts as removed.
                    Ok(_) => Ok(matches!(
                        retire_state
                            .docker
                            .inspect_container(id_of(&original))
                            .await,
                        Err(DockerError::NotFound(_))
                    )),
                    Err(super::move_engine::FinishMoveError::Proxy(ProxyError::Docker(err))) => {
                        let _ = writeln!(
                            std::io::stderr(),
                            "WARNING: Could not remove {} after deployment: {}",
                            name_of(&original),
                            redact::redact(&err.to_string(), &[])
                        );
                        Ok(false)
                    }
                    Err(other) => Err(proxy_err_to_deploy_err(other.into_proxy_error())),
                }
            })
        }),
    };

    let deploy_and_commit = async {
        let outcome = crate::deploy::deploy_raw_proxied(state, slug, deploy_spec, deadline, opts)
            .await
            .map_err(deploy_err_to_proxy_err)?;
        commit_deploy(
            state,
            &name,
            if first { None } else { previous.as_ref() },
            first,
        )
        .await?;
        Ok::<String, ProxyError>(outcome.container_id)
    }
    .await;

    let container_id = match deploy_and_commit {
        Ok(cid) => cid,
        Err(err) => {
            let created_id = created_id_cell
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let is_target_changed = matches!(err, ProxyError::DeployTargetChanged { .. });
            match get_container(state, &name).await {
                Ok(mut left) => {
                    let prev_still_here = if first {
                        true
                    } else {
                        match get_container(state, &previous_id).await {
                            Ok(prev_cur) => !going(prev_cur.as_ref()),
                            Err(_) => false,
                        }
                    };
                    if !is_target_changed
                        && let Some(ref l) = left
                        && created_id.as_deref() == Some(id_of(l))
                        && prev_still_here
                    {
                        let lid = id_of(l).to_owned();
                        let _ = markers::set_id(
                            &state.proxied,
                            &state.data_dir,
                            FAILED_MARKER,
                            &lid,
                            true,
                            false,
                        );
                        if remove_quietly(state, l, 2, false, false).await.is_ok() {
                            let _ = markers::set_id(
                                &state.proxied,
                                &state.data_dir,
                                FAILED_MARKER,
                                &lid,
                                false,
                                false,
                            );
                            left = None;
                        }
                    }
                    if first && (left.is_none() || is_target_changed) {
                        let _ = markers::set_id(
                            &state.proxied,
                            &state.data_dir,
                            NEW_MARKER,
                            &name,
                            false,
                            false,
                        );
                    }
                    if let Some(ref cid) = created_id
                        && (left.is_none() || left.as_ref().map(id_of) != Some(cid.as_str()))
                    {
                        markers::forget_created(
                            &state.proxied,
                            &state.data_dir,
                            &name,
                            &previous_id,
                            cid,
                        );
                    }
                }
                Err(look) => {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARNING: Could not check what the failed deploy of {name} left: {}",
                        redact::redact(&look.to_string(), &[])
                    );
                }
            }
            // Put the old earner back if moved aside; clear KEPT_MARKER only when
            // `<name>-replaced` is confirmed absent.
            put_old_back(state, &name, slug, proxy_id, was_held).await;
            if !first
                && matches!(
                    get_container(state, &format!("{name}{REPLACED_SUFFIX}")).await,
                    Ok(None)
                )
            {
                let _ = markers::set_id(
                    &state.proxied,
                    &state.data_dir,
                    KEPT_MARKER,
                    &previous_id,
                    false,
                    false,
                );
            }
            cleanup_tunnel_if_empty(true).await;
            return Err(err);
        }
    };

    if first {
        markers::forget_created(
            &state.proxied,
            &state.data_dir,
            &name,
            &previous_id,
            &container_id,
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
    if !first && stale_new {
        let _ = markers::set_id(
            &state.proxied,
            &state.data_dir,
            NEW_MARKER,
            &markers::new_key(&name, &previous_id),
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
    if let Some(ref ret) = retired_tunnel {
        let _ = super::tunnel_mgr::drop_if_empty(state, Some(ret)).await;
    }

    // Remove the old/legacy tunnel once the new earner runs in the new tunnel.
    let legacy_tunnel = match get_container(state, &tunnel_name(slug, proxy_id)).await {
        Ok(c) => c,
        Err(exc) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not look for the legacy tunnel of {name}: {}",
                redact::redact(&exc.to_string(), &[])
            );
            None
        }
    };
    let mut seen_old_tunnels: BTreeSet<String> = BTreeSet::new();
    for candidate in old_tunnel.into_iter().chain(legacy_tunnel) {
        let cid = id_of(&candidate).to_owned();
        if cid.is_empty() || cid == id_of(&tunnel) || !seen_old_tunnels.insert(cid) {
            continue;
        }
        if is_tunnel(Some(&candidate), Some(proxy_id))
            && (is_shared(Some(&candidate), None) || is_ours(Some(&candidate), slug, proxy_id))
        {
            let _swap = state.proxied.swap_lock.lock().await;
            if let Err(exc) = super::move_engine::remove_original(
                state, &candidate, &tunnel, None, "", None, false,
            )
            .await
            {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not remove {}, the legacy tunnel of {name}: {}",
                    name_of(&candidate),
                    redact::redact(&exc.into_proxy_error().message(), &[])
                );
            }
        }
    }

    Ok(json!({
        "container_id": container_id,
        "tunnel_id": id_of(&tunnel),
        "exit": exit_info,
    }))
}

/// Record that the deploy of `name` went through before reporting it (`_commit`).
async fn commit_deploy(
    state: &WorkerState,
    name: &str,
    previous: Option<&Value>,
    clear_new: bool,
) -> Result<(), ProxyError> {
    if clear_new
        && !markers::set_id(
            &state.proxied,
            &state.data_dir,
            NEW_MARKER,
            name,
            false,
            false,
        )
        .unwrap_or(false)
    {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.not_deployed_worker_could_not",
            json!({"name": name}),
        )));
    }
    let Some(prev) = previous else {
        return Ok(());
    };
    let prev_id = id_of(prev);
    if markers::set_id(
        &state.proxied,
        &state.data_dir,
        KEPT_MARKER,
        prev_id,
        false,
        false,
    )
    .unwrap_or(false)
    {
        return Ok(());
    }
    let aside = match get_container(state, prev_id).await {
        Ok(c) => c,
        Err(exc) => {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.may_not_have_been_replaced",
                json!({"name": name, "exc": redact::redact(&exc.to_string(), &[])}),
            )));
        }
    };
    let Some(aside_c) = aside else {
        return Ok(());
    };
    if name_of(&aside_c) == name {
        return Ok(());
    }
    let replacement = get_container(state, name).await.ok().flatten();
    if let Some(ref rep) = replacement {
        if let Err(exc) =
            super::move_engine::remove_original(state, &aside_c, rep, None, "", None, false).await
        {
            if let Ok(cur) = get_container(state, prev_id).await
                && going(cur.as_ref())
            {
                return Ok(());
            }
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.not_replaced_worker_could_not",
                json!({"name": name, "exc": redact::redact(&exc.into_proxy_error().message(), &[])}),
            )));
        }
    } else if let Err(exc) = remove_quietly(state, &aside_c, 2, false, false).await {
        if let Ok(cur) = get_container(state, prev_id).await
            && going(cur.as_ref())
        {
            return Ok(());
        }
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.not_replaced_worker_could_not",
            json!({"name": name, "exc": redact::redact(&exc.to_string(), &[])}),
        )));
    }
    Ok(())
}

/// Restore the old earner left aside after a failed redeploy (`_put_old_back`).
async fn put_old_back(state: &WorkerState, name: &str, slug: &str, proxy_id: i64, was_held: bool) {
    if was_held {
        let _ = markers::set_held(
            &state.proxied,
            &state.data_dir,
            name,
            true,
            false,
            false,
            false,
        );
    }
    let aside_name = format!("{name}{REPLACED_SUFFIX}");
    if let Ok(Some(aside)) = get_container(state, &aside_name).await {
        let _ = super::recovery::settle_replaced(state, &aside).await;
    }
    if was_held {
        return;
    }
    if let Ok(Some(old)) = get_container(state, name).await
        && is_ours(Some(&old), slug, proxy_id)
        && is_earner(Some(&old))
        && status_of(&old) != "running"
        && let Ok(Some(sidecar)) = tunnel_of(state, Some(&old), slug, proxy_id).await
        && read_exit(state, &sidecar, true).await.is_some()
    {
        let _ = start_in_ready_run(state, &old, &sidecar, slug, false).await;
    }
}

fn held_with_committed_aside(state: &WorkerState, current: &Value, aside: &Value) -> bool {
    match markers::held(&state.proxied, &state.data_dir) {
        Ok(held_set) => {
            held_set.contains(&name_of(current))
                && super::move_engine::committed_aside(state, current, aside)
        }
        Err(_) => false,
    }
}

/// Settle an old earner a failed redeploy left aside before a deploy or start touches anything
/// (`_settle_before_deploy`). The caller holds the proxy's lock.
async fn settle_before_deploy(
    state: &WorkerState,
    name: &str,
    slug: &str,
    proxy_id: i64,
    expected: Option<&str>,
    for_start: bool,
) -> Result<(), ProxyError> {
    let aside_name = format!("{name}{REPLACED_SUFFIX}");
    let aside = get_container(state, &aside_name)
        .await
        .map_err(ProxyError::Docker)?;
    if !super::recovery::is_aside_of(aside.as_ref(), name) {
        return Ok(());
    }
    let aside_c = aside.unwrap();
    if let Err(err) =
        super::recovery::settle_replaced_with_expected(state, &aside_c, expected).await
    {
        match err {
            ProxyError::RecoveryConflict { .. } | ProxyError::DeployTargetChanged { .. } => {
                return Err(err);
            }
            other => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not settle {aside_name} before a deploy: {}",
                    redact::redact(&other.message(), &[])
                );
            }
        }
    }
    let current = get_container(state, name)
        .await
        .map_err(ProxyError::Docker)?;
    let aside_after = get_container(state, &aside_name)
        .await
        .map_err(ProxyError::Docker)?;
    if !super::recovery::is_aside_of(aside_after.as_ref(), name) {
        return Ok(());
    }
    if !(is_ours(current.as_ref(), slug, proxy_id) && is_earner(current.as_ref())) {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.left_previous_copy_could_not",
            json!({"name": name, "aside_name": aside_name}),
        )));
    }
    let current_c = current.unwrap();
    let aside_c = aside_after.unwrap();
    let failed = super::recovery::aside_is_copy(state, &current_c, &aside_c).unwrap_or(true);
    if !failed && !for_start && held_with_committed_aside(state, &current_c, &aside_c) {
        let _ = remove_quietly(state, &aside_c, 2, false, false).await;
        remove_anonymous_volumes(state, &aside_c).await;
        markers::forget_created(
            &state.proxied,
            &state.data_dir,
            name,
            id_of(&aside_c),
            id_of(&current_c),
        );
        return Ok(());
    }
    if failed || !for_start {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.left_docker_has_not_yet",
            json!({"name": name, "aside_name": aside_name}),
        )));
    }
    Ok(())
}

pub(crate) fn build_proxied_deploy_spec(
    earner: &Map<String, Value>,
    network_mode: &str,
    expected_container: Option<&str>,
) -> crate::deploy::DeploySpec {
    let image = earner
        .get("image")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let env = extract_string_map(earner.get("env"));
    let cap_add = extract_string_list(earner.get("cap_add"));
    let devices = extract_string_list(earner.get("devices"));
    let moved_mounts = extract_string_list(earner.get("moved_mounts"));
    let mut volumes: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (src, bind, mode) in extract_volumes(earner.get("volumes")) {
        let mut entry = BTreeMap::new();
        entry.insert("bind".to_owned(), bind);
        entry.insert("mode".to_owned(), mode);
        volumes.insert(src, entry);
    }
    let resources: ResourcesSpec = earner
        .get("resources")
        .and_then(Value::as_object)
        .map(parse_resources_map)
        .unwrap_or_default();
    let command = match earner.get("command") {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::Array(arr)) => {
            let parts: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|tok| {
                    if tok.contains([' ', '\t', '"', '\'']) {
                        format!("\"{}\"", tok.replace('\\', "\\\\").replace('"', "\\\""))
                    } else {
                        tok.to_owned()
                    }
                })
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(" "))
            }
        }
        _ => None,
    };
    let labels = extract_string_map(earner.get("labels"));
    let category = labels
        .get(LABEL_CATEGORY)
        .cloned()
        .unwrap_or_else(|| "bandwidth".to_owned());
    let approval = earner
        .get("approval")
        .and_then(Value::as_str)
        .map(str::to_owned);

    crate::deploy::DeploySpec {
        image,
        env,
        ports: BTreeMap::new(),
        volumes,
        network_mode: Some(network_mode.to_owned()),
        cap_add,
        devices,
        command,
        hostname: None,
        labels,
        resources,
        category,
        runtime: earner
            .get("runtime")
            .and_then(Value::as_str)
            .map(str::to_owned),
        runtime_choice: earner
            .get("runtime_choice")
            .and_then(Value::as_str)
            .map(str::to_owned),
        moved_mounts,
        instance: 1,
        expected_container: expected_container.map(str::to_owned),
        expected_container_explicit: expected_container.is_some(),
        replace_existing: true,
        approval,
        route_approval: None,
        wallet_seed: earner.get("wallet_seed").cloned(),
        settle_seconds: 0.0,
        expect_image: String::new(),
        only_if_running: false,
    }
}

fn proxy_err_to_deploy_err(err: ProxyError) -> crate::deploy::DeployError {
    match err {
        ProxyError::DeployTargetChanged { actual, .. } => {
            crate::deploy::DeployError::TargetChanged { actual }
        }
        ProxyError::Docker(e) => crate::deploy::DeployError::Docker(e),
        ProxyError::Tunnel { status, message } => {
            crate::deploy::DeployError::Runtime { status, message }
        }
        other => crate::deploy::DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: other.message(),
        },
    }
}

fn deploy_err_to_proxy_err(err: crate::deploy::DeployError) -> ProxyError {
    match err {
        crate::deploy::DeployError::TargetChanged { actual } => ProxyError::DeployTargetChanged {
            actual,
            message: t("worker.container_changed_reload_and_try_again", json!({})),
        },
        crate::deploy::DeployError::Network(msg)
        | crate::deploy::DeployError::CriticalMount(msg) => ProxyError::tunnel(msg),
        crate::deploy::DeployError::Wallet(w) => {
            ProxyError::tunnel_status(StatusCode::CONFLICT, w.message)
        }
        crate::deploy::DeployError::ImageUpdateFailed { message, .. } => {
            ProxyError::tunnel(message)
        }
        crate::deploy::DeployError::Runtime { status, message } => {
            ProxyError::tunnel_status(status, message)
        }
        crate::deploy::DeployError::Docker(e) => ProxyError::Docker(e),
        crate::deploy::DeployError::Response(_) => {
            ProxyError::tunnel_status(StatusCode::CONFLICT, "The deploy was refused.")
        }
    }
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

/// `proxy_tunnel.start`: start a stopped proxied copy, upgrading or moving its tunnel as needed.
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
    let Ok(_rguard) = tokio::time::timeout(state.start_wait, rlock.lock()).await else {
        return Err(ProxyError::tunnel(t(
            "err.orchestrator.restart_waits_for_deploy",
            json!({"slug": slug}),
        )));
    };
    let plock = state.proxied.proxy_lock(proxy_id);
    let _pguard = plock.lock().await;

    match start_unlocked(
        state,
        slug,
        proxy_id,
        proxy,
        own_ip,
        expected_container,
        expected_containers,
        unless_tripped,
    )
    .await
    {
        Err(ProxyError::TunnelPullTimeout { .. }) => Err(ProxyError::tunnel_status(
            StatusCode::SERVICE_UNAVAILABLE,
            t(
                "err.proxy_tunnel.not_started_tunnel_image_took",
                json!({
                    "slug": earner_name(slug, proxy_id),
                    "replace_pull_seconds": super::REPLACE_PULL_SECONDS,
                }),
            ),
        )),
        Err(ProxyError::WorkerShuttingDown) => Err(ProxyError::tunnel_status(
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "{} was not started: worker is shutting down.",
                earner_name(slug, proxy_id)
            ),
        )),
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
async fn start_unlocked(
    state: &WorkerState,
    slug: &str,
    proxy_id: i64,
    proxy: Option<&Map<String, Value>>,
    own_ip: Option<&str>,
    expected_container: Option<&str>,
    expected_containers: Option<&BTreeMap<String, String>>,
    unless_tripped: bool,
) -> Result<Value, ProxyError> {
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

    let earner = get_container(state, &name)
        .await
        .map_err(ProxyError::Docker)?;
    let has_staged = get_container(state, &format!("{name}{STAGED_SUFFIX}"))
        .await
        .map_err(ProxyError::Docker)?
        .is_some();
    if has_staged {
        return Err(ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_container_still_holds_2",
                json!({"name": name, "value": format!("{name}{STAGED_SUFFIX}")}),
            ),
        });
    }
    let move_aside = get_container(state, &format!("{name}{MOVING_SUFFIX}"))
        .await
        .map_err(ProxyError::Docker)?;
    let mut move_phase: Option<String> = if let Some(ref aside) = move_aside {
        let phase = super::recovery::committed_move(state, &name, earner.as_ref(), aside, false);
        if phase.is_none() || (unless_tripped && phase.as_deref() != Some("committed")) {
            return Err(ProxyError::RecoveryConflict {
                message: t(
                    "err.proxy_tunnel.recovery_skipped_container_still_holds_2",
                    json!({"name": name, "value": format!("{name}{MOVING_SUFFIX}")}),
                ),
            });
        }
        phase
    } else {
        None
    };

    require_deploy_target(effective_expected, earner.as_ref())?;
    if let Some(ref e) = earner {
        let aside = get_container(state, &format!("{name}{REPLACED_SUFFIX}"))
            .await
            .map_err(ProxyError::Docker)?;
        super::move_engine::require_resolved_deploy(state, e, aside.as_ref())?;
    }
    settle_before_deploy(state, &name, slug, proxy_id, effective_expected, true).await?;
    let earner = get_container(state, &name)
        .await
        .map_err(ProxyError::Docker)?;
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

    let chosen = if unless_tripped {
        None
    } else {
        Some(name.as_str())
    };
    let obsolete = tunnel
        .as_ref()
        .is_some_and(super::tunnel_mgr::replaced_before_use);
    let missing_destination = proxy.is_some()
        && tunnel
            .as_ref()
            .is_none_or(|t| tunnel_id_of(&earner) != id_of(t));
    if move_phase.as_deref() == Some("committed")
        && (obsolete || missing_destination)
        && let Some(ref aside) = move_aside
    {
        let retired_move = {
            let _swap = state.proxied.swap_lock.lock().await;
            super::recovery::retire_committed_move_original(state, &name, aside).await
        };
        if !retired_move {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.not_started_not_tunnel_proved",
                json!({"name": name}),
            )));
        }
        move_phase = None;
    }
    let target = match expected_containers {
        None => {
            let saved = expected_container.map(str::to_owned).unwrap_or_else(|| {
                markers::recorded_containers(&state.data_dir)
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| "none".to_owned())
            });
            let mut expected = BTreeMap::new();
            expected.insert(name.clone(), saved);
            super::move_engine::StartApproval {
                selected: name.clone(),
                expected,
                grouped: false,
                unless_tripped,
                clear_selected_hold: true,
            }
        }
        Some(map) => {
            let expected = map
                .iter()
                .map(|(copy_slug, cid)| (earner_name(copy_slug, proxy_id), cid.clone()))
                .collect();
            super::move_engine::StartApproval {
                selected: name.clone(),
                expected,
                grouped: true,
                unless_tripped,
                clear_selected_hold: true,
            }
        }
    };

    let secrets = proxy.map(redact::proxy_secret_values).unwrap_or_default();
    let (cur_tunnel, exit_info) = if let Some(p) = proxy {
        let cap_copy = if unless_tripped {
            Some(name.as_str())
        } else {
            None
        };
        if move_phase.is_some() {
            // A move already owns this copy. Apply supplied settings to its actual
            // tunnel without starting a second move while the original is aside.
            let Some(ref t_val) = tunnel else {
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.not_started_not_tunnel_proved",
                    json!({"name": name}),
                )));
            };
            let key = own_key(Some(t_val));
            let final_name = shared_tunnel_name(proxy_id, key);
            if !is_tunnel_for(Some(t_val), proxy_id, key)
                || super::tunnel_mgr::replaced_before_use(t_val)
                || name_of(t_val) != final_name
                || markers::promotion_pending(&state.data_dir, &final_name)
            {
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.not_started_not_tunnel_proved",
                    json!({"name": name}),
                )));
            }
            let (files, all_secrets) = super::tunnel_mgr::tunnel_settings(
                state,
                Some(p),
                own_ip,
                &shared_label(proxy_id, key),
                None,
            )
            .await?;
            match super::tunnel_mgr::in_place(
                state,
                t_val,
                Some(p),
                own_ip,
                files,
                all_secrets,
                Some(Instant::now() + state.proxied.replace_pull_timeout),
                chosen,
                cap_copy,
            )
            .await
            {
                Ok(pair) => pair,
                Err(super::tunnel_mgr::InPlaceError::Broken(why)) => {
                    let mut retired_move = false;
                    if move_phase.as_deref() == Some("committed")
                        && let Some(ref aside) = move_aside
                    {
                        let _swap = state.proxied.swap_lock.lock().await;
                        retired_move =
                            super::recovery::retire_committed_move_original(state, &name, aside)
                                .await;
                    }
                    if retired_move {
                        return Box::pin(start_unlocked(
                            state,
                            slug,
                            proxy_id,
                            proxy,
                            own_ip,
                            Some(id_of(&earner)),
                            expected_containers,
                            unless_tripped,
                        ))
                        .await;
                    }
                    return Err(ProxyError::tunnel(t(
                        "err.proxy_tunnel.docker_could_not_start_not",
                        json!({"name": name_of(t_val), "exc": why, "name2": name}),
                    )));
                }
                Err(super::tunnel_mgr::InPlaceError::Proxy(err)) => return Err(err),
            }
        } else {
            let isolated = gate::member_needs_isolation(&earner);
            let key_owned: Option<String> = if is_shared(tunnel.as_ref(), None) {
                own_key(tunnel.as_ref()).map(str::to_owned)
            } else if routed_here(state, slug, proxy_id)? {
                Some(slug.to_owned())
            } else if isolated {
                Some(format!("{slug}{ISOLATED_SUFFIX}"))
            } else {
                None
            };
            let key = key_owned.as_deref();
            let final_name = shared_tunnel_name(proxy_id, key);
            super::tunnel_mgr::recover_tunnel_promotion(state, proxy_id, key, &final_name).await?;
            super::tunnel_mgr::reclaim_retired(state, proxy_id, key, &final_name, None).await?;

            let retired_name = format!("{final_name}{RETIRED_SUFFIX}");
            let retired = get_container(state, &retired_name)
                .await
                .map_err(ProxyError::Docker)?;
            let held_in = get_container(state, &name)
                .await
                .map_err(ProxyError::Docker)?;
            let use_retired = retired.as_ref().is_some_and(|r| {
                is_tunnel_for(Some(r), proxy_id, key)
                    && !super::tunnel_mgr::replaced_before_use(r)
                    && held_in
                        .as_ref()
                        .is_some_and(|h| tunnel_id_of(h) == id_of(r))
            });

            if use_retired {
                let ret = retired.unwrap();
                let (files, all_secrets) = super::tunnel_mgr::tunnel_settings(
                    state,
                    Some(p),
                    own_ip,
                    &shared_label(proxy_id, key),
                    None,
                )
                .await?;
                match super::tunnel_mgr::in_place(
                    state,
                    &ret,
                    Some(p),
                    own_ip,
                    files,
                    all_secrets,
                    Some(Instant::now() + state.proxied.replace_pull_timeout),
                    chosen,
                    cap_copy,
                )
                .await
                {
                    Ok(pair) => pair,
                    Err(super::tunnel_mgr::InPlaceError::Broken(why)) => {
                        return Err(ProxyError::tunnel(t(
                            "err.proxy_tunnel.docker_could_not_start_not",
                            json!({"name": name_of(&ret), "exc": why, "name2": name}),
                        )));
                    }
                    Err(super::tunnel_mgr::InPlaceError::Proxy(err)) => return Err(err),
                }
            } else {
                let final_cur = get_container(state, &final_name)
                    .await
                    .map_err(ProxyError::Docker)?;
                if final_cur.as_ref().map(id_of) != Some(tunnel_id_of(&earner)) {
                    super::move_engine::move_expected(state, &earner, Some(&target)).await?;
                }
                super::tunnel_mgr::ensure_tunnel(
                    state,
                    proxy_id,
                    Some(p),
                    own_ip,
                    super::tunnel_mgr::EnsureTunnelOpts {
                        files: None,
                        upgrade: false,
                        slug: key,
                        deadline: Some(Instant::now() + state.proxied.replace_pull_timeout),
                        keep: None,
                        expected_container: None,
                        move_target: Some(&target),
                        isolated: Some(isolated),
                        starting: chosen,
                        cap_copy,
                    },
                )
                .await?
            }
        }
    } else {
        let Some(tunnel) = tunnel else {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.tunnel_gone_start_dashboard_current",
                json!({"name": name}),
            )));
        };
        let tid = id_of(&tunnel).to_owned();
        let mut cur_tunnel = get_container(state, &tid)
            .await
            .map_err(ProxyError::Docker)?
            .unwrap_or(tunnel);
        if let Some(own) = own_ip.filter(|ip| !ip.is_empty()) {
            cur_tunnel = record_own_ip(state, cur_tunnel, own).await?;
        }
        let final_name = shared_tunnel_name(proxy_id, own_key(Some(&cur_tunnel)));
        let needs_replace = is_shared(Some(&cur_tunnel), None)
            && (super::tunnel_mgr::replaced_before_use(&cur_tunnel)
                || name_of(&cur_tunnel)
                    == super::tunnel_mgr::replacement_backup_name(&final_name, &cur_tunnel)
                || markers::promotion_pending(&state.data_dir, &final_name));
        if needs_replace {
            let pull_deadline = Instant::now() + state.proxied.replace_pull_timeout;
            let (replaced_tunnel, info) = super::status::replace_restarting(
                state,
                &cur_tunnel,
                Some(pull_deadline),
                Some(&target),
                chosen,
            )
            .await?;
            let Some(refreshed) = get_container(state, &name)
                .await
                .map_err(ProxyError::Docker)?
            else {
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.disappeared_while_tunnel_replaced",
                    json!({"name": name}),
                )));
            };
            if unless_tripped && tunnel_id_of(&refreshed) != id_of(&replaced_tunnel) {
                let src = super::move_engine::source_tunnel(state, &refreshed, proxy_id)
                    .await
                    .map_err(ProxyError::Docker)?;
                let trip = markers::tripped_copies(&state.proxied, &state.data_dir)
                    .map(|s| s.contains(&name))
                    .unwrap_or(true)
                    || match src.as_ref() {
                        Some(s) => tripped(state, Some(s)).await.unwrap_or(true),
                        None => false,
                    };
                if trip {
                    return Err(ProxyError::TunnelTripped {
                        message: format!("{name}: {}", t("fleet.copy.tripped", json!({}))),
                    });
                }
                {
                    let _swap = state.proxied.swap_lock.lock().await;
                    super::move_engine::move_copy_checked(
                        state,
                        &refreshed,
                        src.as_ref(),
                        &replaced_tunnel,
                        Some(&target),
                        None,
                    )
                    .await?;
                    if let Some(ref s) = src {
                        let _ = super::move_engine::remove_original(
                            state,
                            s,
                            &replaced_tunnel,
                            None,
                            "",
                            None,
                            false,
                        )
                        .await;
                    }
                }
            }
            let Some(final_earner) = get_container(state, &name)
                .await
                .map_err(ProxyError::Docker)?
            else {
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.disappeared_while_tunnel_replaced",
                    json!({"name": name}),
                )));
            };
            if tunnel_id_of(&final_earner) != id_of(&replaced_tunnel) {
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.not_started_not_tunnel_proved",
                    json!({"name": name}),
                )));
            }
            (replaced_tunnel, info)
        } else {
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
                super::watchdog::hold_others_if_tripped(state, Some(&cur_tunnel), chosen).await?;
                refresh_proxy_ip(state, &cur_tunnel)
                    .await
                    .map_err(|e| e.redact_with(&secrets))?;
                if unless_tripped && move_phase.is_some() {
                    if let Err(gate_error) =
                        gate::gate_up(state, &cur_tunnel, true, None, None).await
                    {
                        if let Ok(true) = tripped(state, Some(&cur_tunnel)).await {
                            super::watchdog::restore_start_hold(state, &name, true);
                            return Err(ProxyError::TunnelTripped {
                                message: format!("{name}: {}", t("fleet.copy.tripped", json!({}))),
                            });
                        }
                        return Err(gate_error.redact_with(&secrets));
                    }
                } else {
                    gate::gate_up(state, &cur_tunnel, false, None, None)
                        .await
                        .map_err(|e| e.redact_with(&secrets))?;
                }
                if let Err(err) = state.docker.start_container(&tid).await {
                    if let Ok(Some(t)) = get_container(state, &tid).await
                        && !is_live(&t)
                    {
                        let _ = gate::stop_gate(state, &t, false).await;
                    }
                    return Err(ProxyError::Docker(err).redact_with(&secrets));
                }
                crate::lan_fence::tunnel_started(state).await;
            }
            let info = match ready_with_gate(state, &cur_tunnel).await {
                Ok(info) => info,
                Err(err) => {
                    stop_if_unwanted(state, &cur_tunnel).await;
                    return Err(err.redact_with(&secrets));
                }
            };
            (cur_tunnel, info)
        }
    };

    let tid = id_of(&cur_tunnel).to_owned();
    let cur_earner = get_container(state, &name)
        .await
        .map_err(ProxyError::Docker)?
        .unwrap_or(earner);

    // Resume an interrupted committed/clone_unverified move instead of refusing.
    if let Some(ref phase) = move_phase
        && let Some(ref aside) = move_aside
    {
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
        let holder_was_held = match markers::held(&state.proxied, &state.data_dir) {
            Ok(s) => s.contains(&name),
            Err(err) => {
                stop_if_unwanted(state, &cur_tunnel).await;
                return Err(err.into());
            }
        };
        let mut watchdog = holder_was_held
            && markers::tripped_copies(&state.proxied, &state.data_dir)
                .map(|s| s.contains(&name))
                .unwrap_or(true);
        let cap_tid = if unless_tripped {
            Some(tid.as_str())
        } else {
            None
        };
        let resume_res: Result<(), ProxyError> = async {
            let need_start = status_of(&cur_earner) != "running"
                || super::move_engine::earner_action(&cur_earner, &cur_tunnel, true)
                    == Some("restart");
            if need_start {
                started_or_raise(
                    state,
                    &cur_earner,
                    &cur_tunnel,
                    slug,
                    status_of(&cur_earner) == "running",
                )
                .await?;
            }
            let ids = (name.as_str(), id_of(aside), id_of(&cur_earner));
            super::move_engine::finish_copy_move(
                state,
                aside,
                &cur_earner,
                ids,
                "",
                Some(name.as_str()),
                phase == "committed",
                cap_tid,
            )
            .await
            .map_err(super::move_engine::FinishMoveError::into_proxy_error)?;
            Ok(())
        }
        .await;
        if let Err(err) = resume_res {
            if unless_tripped && matches!(err, ProxyError::TunnelTripped { .. }) {
                watchdog = true;
            }
            if holder_was_held || watchdog {
                super::watchdog::restore_start_hold(state, &name, watchdog);
                let _ = state
                    .docker
                    .stop_container(id_of(&cur_earner), Some(stop_timeout(state, slug)))
                    .await;
            }
            stop_if_unwanted(state, &cur_tunnel).await;
            return Err(err);
        }
        if !unless_tripped {
            state
                .proxied
                .pending_gate_stops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&tid);
        }
        return Ok(started_reply(exit_info, &name, None));
    }

    // If the earner still points at a different tunnel (e.g. legacy or retired or gone), move it in.
    if tunnel_id_of(&cur_earner) != tid {
        let src = super::move_engine::source_tunnel(state, &cur_earner, proxy_id)
            .await
            .map_err(ProxyError::Docker)?;
        let move_res = {
            let _swap = state.proxied.swap_lock.lock().await;
            super::move_engine::move_copy_checked(
                state,
                &cur_earner,
                src.as_ref(),
                &cur_tunnel,
                Some(&target),
                chosen,
            )
            .await
        };
        if let Err(err) = move_res {
            stop_if_unwanted(state, &cur_tunnel).await;
            return Err(err);
        }
        if let Some(ref s) = src {
            let _ = super::tunnel_mgr::drop_if_empty(state, Some(s)).await;
        }
        if !unless_tripped {
            state
                .proxied
                .pending_gate_stops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&tid);
        }
        return Ok(started_reply(exit_info, &name, None));
    }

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

    // Read before the hold is cleared: when Docker cannot answer, the copy stays held.
    let reread = async {
        let earner = get_container(state, id_of(&cur_earner)).await?;
        Ok((earner, get_container(state, &tid).await?))
    }
    .await;
    let (cur_earner, cur_tunnel) = match reread {
        Ok((earner, tunnel)) => (earner.unwrap_or(cur_earner), tunnel.unwrap_or(cur_tunnel)),
        Err(err) => {
            stop_if_unwanted(state, &cur_tunnel).await;
            return Err(ProxyError::Docker(err));
        }
    };

    let not_durable =
        match markers::clear_held_for_start(&state.proxied, &state.data_dir, &name, false) {
            Ok(nd) => nd,
            Err(err) => {
                stop_if_unwanted(state, &cur_tunnel).await;
                return Err(err);
            }
        };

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

/// Stop an unused tunnel (`proxy_tunnel._stop_if_unwanted`).
/// When `confirm` is true, confirm both the tunnel and its gate are stopped before
/// returning `true`. Any error (including an unreadable held list) returns `false`.
pub(crate) async fn stop_if_unwanted_with(
    state: &WorkerState,
    tunnel: &Value,
    retired_member: Option<&str>,
    confirm: bool,
) -> bool {
    let warn = |err: &dyn std::fmt::Display| {
        if confirm {
            eprintln!(
                "WARNING: Could not stop the unused tunnel {}: {}",
                name_of(tunnel),
                redact::redact(&err.to_string(), &[])
            );
        }
    };
    let stopped = match markers::held(&state.proxied, &state.data_dir) {
        Ok(s) => s,
        Err(err) => {
            warn(&err);
            return false;
        }
    };
    let mems = match members(state, tunnel).await {
        Ok(m) => m,
        Err(err) => {
            warn(&err);
            return false;
        }
    };
    let still_wanted = mems.iter().any(|m| {
        !stopped.contains(&name_of(m)) && retired_member.is_none_or(|ret| id_of(m) != ret)
    });
    if !still_wanted {
        if let Err(err) = state
            .docker
            .stop_container(id_of(tunnel), Some(SIDECAR_STOP_SECONDS))
            .await
        {
            warn(&err);
            return false;
        }
        if let Err(err) = gate::stop_gate(state, tunnel, confirm).await {
            warn(&err);
            return false;
        }
        if confirm {
            let re = match state.docker.inspect_container(id_of(tunnel)).await {
                Ok(c) => c,
                Err(err) => {
                    warn(&err);
                    return false;
                }
            };
            let tunnel_stopped =
                matches!(status_of(&re), "created" | "exited" | "dead" | "removing");
            let gate_live = match gate::gate_running(state, &re).await {
                Ok(live) => live,
                Err(err) => {
                    warn(&err);
                    return false;
                }
            };
            return tunnel_stopped && !gate_live;
        }
    }
    true
}

pub(crate) async fn stop_if_unwanted(state: &WorkerState, tunnel: &Value) {
    let _ = stop_if_unwanted_with(state, tunnel, None, false).await;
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
            let mut canonical = cname.as_str();
            loop {
                if let Some(s) = canonical.strip_suffix(REPLACED_SUFFIX) {
                    canonical = s;
                } else if let Some(s) = canonical.strip_suffix(MOVING_SUFFIX) {
                    canonical = s;
                } else if let Some(s) = canonical.strip_suffix(STAGED_SUFFIX) {
                    canonical = s;
                } else {
                    break;
                }
            }
            let canonical = canonical.to_owned();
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
                    match get_container(state, candidate).await {
                        Ok(None) => {}
                        Ok(Some(_)) | Err(_) => {
                            present = true;
                            break;
                        }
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
    Ok(removed)
}

/// Whether `earner` ran as the routed service (`Some(true)`) or as a copy (`Some(false)`),
/// inferred from its live mounts when its old tunnel is gone (`proxy_tunnel._routed_by_volumes`).
fn routed_by_volumes(earner: &Value, proxy_id: i64) -> Option<bool> {
    let mounts = earner.get("Mounts").and_then(Value::as_array)?;
    let names: Vec<&str> = mounts
        .iter()
        .filter(|m| m.get("Type").and_then(Value::as_str) == Some("volume"))
        .filter_map(|m| m.get("Name").and_then(Value::as_str))
        .filter(|n| !n.is_empty())
        .collect();
    if names.is_empty() {
        let has_bind = mounts.iter().any(|m| {
            m.get("Type").and_then(Value::as_str) == Some("bind")
                && m.get("Source")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
        });
        return if has_bind { Some(true) } else { None };
    }
    let suffix = format!("-p{proxy_id}");
    let all_copy = names.iter().all(|n| n.ends_with(&suffix));
    let any_copy = names.iter().any(|n| n.ends_with(&suffix));
    if any_copy && !all_copy {
        return None;
    }
    Some(!any_copy)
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
