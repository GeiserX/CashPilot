//! The direct container routes that act on a service's own container, ported with the checks
//! 3.x runs around each Docker call:
//!
//! - `POST /api/containers/{slug}/start|stop|restart`: `orchestrator.start_service`,
//!   `stop_service`, `restart_service` (`app/orchestrator.py:5569`, `:3221`, `:3264`);
//! - `DELETE /api/containers/{slug}`: `worker_api.api_remove_container` (`app/worker_api.py:3513`)
//!   and `orchestrator.remove_service` (`app/orchestrator.py:5154`), the critical-volume guard
//!   and the restore rules included;
//! - `DELETE /api/containers/{slug}/instances/{instance}`: `orchestrator.remove_instance`
//!   (`app/orchestrator.py:5065`);
//! - `POST /api/containers/{slug}/deploy[-checked]`: `_validate_deploy_spec`
//!   (`app/worker_api.py:2297`). `deploy_raw` itself is not ported, so a deploy that passes the
//!   checks refuses before any Docker side effect (CARRIED in `rust/PLAN.md`).
//!
//! Every route finds its container with `guards::find_container`, so the worker, the UI, the
//! socket proxy, an unlabelled `cashpilot-*` container and a proxied copy are never acted on.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

use axum::{
    body::Bytes,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use cashpilot_worker_runtime::{DockerError, MANAGED_LABEL};
use serde_json::{Map, Value, json};

use crate::{
    guards::{
        self, LABEL_SERVICE, Lookup, PROXY_VOLUMES, RESTORE_HELPER_SUFFIX, SECRET_DIR,
        SECRET_VOLUME_PREFIX, Work, claim_removal, claim_slug, detail, docker_failure,
        find_container, gated_container, lookup_failure, name_of, network_mode, py_repr,
        refuse_mid_restore, route_check, route_lock, stop_timeout, stop_wait,
    },
    i18n::t,
    lenient,
    read_routes::{container_name, parse_query_i64, validate_instance},
    restore,
    state::{MAX_INSTANCES, WorkerState},
    step_up,
};

fn container_id(c: &Value) -> &str {
    c.get("Id").and_then(Value::as_str).unwrap_or("")
}

/// `ContainerRuntimeError(..., 409)` for an `OSError` Python formats as
/// `[Errno N] strerror: 'path'`.
fn py_oserror(err: &std::io::Error, path: &std::path::Path) -> String {
    let text = err.to_string();
    let strerror = text
        .rsplit_once(" (os error ")
        .map_or(text.as_str(), |(head, _)| head);
    match err.raw_os_error() {
        Some(n) => format!(
            "[Errno {n}] {strerror}: {}",
            py_repr(&path.display().to_string())
        ),
        None => strerror.to_owned(),
    }
}

/// Record an owner's Stop of a fence-gated container, strictly (`_mark_stopped(strict=True)`).
fn mark_stopped_strict(state: &WorkerState, name: &str) -> Result<(), Response> {
    guards::mark_stopped(&state.data_dir, name, true).map_err(|err| {
        let path = state.data_dir.join(".fence_gated_stopped");
        detail(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.not_stopped_stop_could_not",
                json!({"name": name, "exc": py_oserror(&err, &path)}),
            ),
        )
    })
}

fn instance_param(params: &HashMap<String, String>) -> Result<i64, Response> {
    let instance = parse_query_i64(params, "instance", 1).map_err(IntoResponse::into_response)?;
    validate_instance(instance).map_err(IntoResponse::into_response)?;
    Ok(instance)
}

// ---------------------------------------------------------------------------
// Start, stop, restart
// ---------------------------------------------------------------------------

/// `orchestrator.start_service` under `_holds_slug("start")`.
pub async fn start(
    state: Arc<WorkerState>,
    slug: String,
    params: HashMap<String, String>,
) -> Response {
    // Run detached so a disconnected caller cannot abort fence helper cleanup mid-check.
    let locale = crate::i18n::current_locale();
    let task = tokio::spawn(crate::i18n::with_locale(locale, async move {
        start_inner(state, slug, params).await
    }));
    match task.await {
        Ok(resp) => resp,
        Err(_) => crate::guards::internal_server_error(),
    }
}

fn start_wait_timeout_response(slug: &str) -> Response {
    detail(
        StatusCode::CONFLICT,
        t(
            "err.orchestrator.restart_waits_for_deploy",
            json!({"slug": slug}),
        ),
    )
}

fn gated_wait_timeout_response(slug: &str) -> Response {
    let problem = t("reason.fence.unread", json!({"error": "timed out"}));
    detail(
        StatusCode::CONFLICT,
        t(
            "err.orchestrator.not_started",
            json!({"slug": slug, "problem": problem}),
        ),
    )
}

async fn start_inner(
    state: Arc<WorkerState>,
    slug: String,
    params: HashMap<String, String>,
) -> Response {
    let instance = match instance_param(&params) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let deadline = tokio::time::Instant::now() + state.start_wait;
    let route = route_lock(&state, &slug);
    let Ok(route_guard) = tokio::time::timeout_at(deadline, route.lock()).await else {
        return start_wait_timeout_response(&slug);
    };
    start_under_route_lock(&state, &slug, instance, None, Some(deadline), &route_guard).await
}

/// Inner start body executed while the caller already holds `route_lock(state, slug)`.
/// Lock order: `route_lock` -> `claim_slug` -> `gated_lock` -> `fence.helper_lock`.
pub(crate) async fn start_under_route_lock(
    state: &Arc<WorkerState>,
    slug: &str,
    instance: i64,
    expected_id: Option<&str>,
    deadline: Option<tokio::time::Instant>,
    _route: &tokio::sync::MutexGuard<'_, ()>,
) -> Response {
    let _claim = match claim_slug(state, slug, Work::Operating, "start") {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if let Err(resp) = refuse_mid_restore(state, slug, "start").await {
        return resp;
    }
    let _gated = if guards::fence_gated(state, slug) {
        match deadline {
            Some(dl) => match tokio::time::timeout_at(dl, state.gated_lock.lock()).await {
                Ok(g) => Some(g),
                Err(_) => return gated_wait_timeout_response(slug),
            },
            None => Some(state.gated_lock.lock().await),
        }
    } else {
        None
    };
    let container = match find_container(state, slug, instance).await {
        Ok(c) => c,
        Err(err) => return lookup_failure(state, err),
    };
    if let Some(exp) = expected_id
        && container_id(&container) != exp
    {
        return detail(
            StatusCode::CONFLICT,
            json!({
                "error": "container_changed",
                "message": "Container was replaced before start",
            }),
        );
    }
    if let Err(resp) = route_check(state, slug, network_mode(&container), false).await {
        return resp;
    }
    if gated_container(state, slug, &container) {
        match crate::lan_fence::require_startable_with_deadline(state, &container, slug, deadline)
            .await
        {
            Ok(()) => {}
            Err(crate::lan_fence::StartableError::TimedOut) => {
                return gated_wait_timeout_response(slug);
            }
            Err(crate::lan_fence::StartableError::Refused(msg)) => {
                return detail(StatusCode::SERVICE_UNAVAILABLE, msg);
            }
        }
        if let Err(err) = crate::guards::mark_stopped(&state.data_dir, &name_of(&container), false)
        {
            eprintln!(
                "WARNING: Could not clear stopped mark for {}: {err}",
                name_of(&container)
            );
        }
    }
    let res = state.docker.start_container(container_id(&container)).await;
    state.record_docker_result(&res);
    match res {
        Ok(()) => axum::Json(json!({"status": "started"})).into_response(),
        Err(err) => docker_failure(state, err),
    }
}

/// `orchestrator.stop_service`: waits for a deploy holding the route lock, then stops with the
/// catalog's stop timeout. A fence-gated container's Stop is recorded first, strictly.
pub async fn stop(
    state: Arc<WorkerState>,
    slug: String,
    params: HashMap<String, String>,
) -> Response {
    let instance = match instance_param(&params) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let route = route_lock(&state, &slug);
    let Ok(_route) = tokio::time::timeout(stop_wait(&state, &slug), route.lock()).await else {
        return detail(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.stop_waits_for_deploy",
                json!({"slug": slug}),
            ),
        );
    };
    let _gated = if guards::fence_gated(&state, &slug) {
        Some(state.gated_lock.lock().await)
    } else {
        None
    };
    let container = match find_container(&state, &slug, instance).await {
        Ok(c) => c,
        Err(err) => return lookup_failure(&state, err),
    };
    if gated_container(&state, &slug, &container)
        && let Err(resp) = mark_stopped_strict(&state, &name_of(&container))
    {
        return resp;
    }
    let res = state
        .docker
        .stop_container(container_id(&container), Some(stop_timeout(&state, &slug)))
        .await;
    state.record_docker_result(&res);
    match res {
        Ok(()) => axum::Json(json!({"status": "stopped"})).into_response(),
        Err(err) => docker_failure(&state, err),
    }
}

/// `orchestrator.restart_service`: the route lock, then `_restart_service` under
/// `_holds_slug("start")`.
pub async fn restart(
    state: Arc<WorkerState>,
    slug: String,
    params: HashMap<String, String>,
) -> Response {
    // Run detached so a disconnected caller cannot abort fence helper cleanup mid-check.
    let locale = crate::i18n::current_locale();
    let task = tokio::spawn(crate::i18n::with_locale(locale, async move {
        restart_inner(state, slug, params).await
    }));
    match task.await {
        Ok(resp) => resp,
        Err(_) => crate::guards::internal_server_error(),
    }
}

async fn restart_inner(
    state: Arc<WorkerState>,
    slug: String,
    params: HashMap<String, String>,
) -> Response {
    let instance = match instance_param(&params) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let route = route_lock(&state, &slug);
    let Ok(_route) = tokio::time::timeout(stop_wait(&state, &slug), route.lock()).await else {
        return detail(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.restart_waits_for_deploy",
                json!({"slug": slug}),
            ),
        );
    };
    let _claim = match claim_slug(&state, &slug, Work::Operating, "start") {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if let Err(resp) = refuse_mid_restore(&state, &slug, "start").await {
        return resp;
    }
    let _gated = if guards::fence_gated(&state, &slug) {
        Some(state.gated_lock.lock().await)
    } else {
        None
    };
    let container = match find_container(&state, &slug, instance).await {
        Ok(c) => c,
        Err(err) => return lookup_failure(&state, err),
    };
    let only_if_running = params
        .get("only_if_running")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    if only_if_running
        && container
            .pointer("/State/Status")
            .and_then(Value::as_str)
            .is_none_or(|st| !st.eq_ignore_ascii_case("running"))
    {
        return detail(
            StatusCode::CONFLICT,
            json!({
                "error": "container_not_running",
                "message": format!("Container {} is not running", name_of(&container)),
            }),
        );
    }
    if let Err(resp) = route_check(&state, &slug, network_mode(&container), false).await {
        return resp;
    }
    if gated_container(&state, &slug, &container) {
        if let Err(msg) = crate::lan_fence::require_startable(&state, &container, &slug).await {
            return detail(StatusCode::SERVICE_UNAVAILABLE, msg);
        }
        if let Err(err) = crate::guards::mark_stopped(&state.data_dir, &name_of(&container), false)
        {
            eprintln!(
                "WARNING: Could not clear stopped mark for {}: {err}",
                name_of(&container)
            );
        }
    }
    let res = state
        .docker
        .restart_container(container_id(&container), Some(stop_timeout(&state, &slug)))
        .await;
    state.record_docker_result(&res);
    match res {
        Ok(()) => axum::Json(json!({"status": "restarted"})).into_response(),
        Err(err) => docker_failure(&state, err),
    }
}

// ---------------------------------------------------------------------------
// Removal
// ---------------------------------------------------------------------------

/// `orchestrator.service_instances`: every managed container of `slug`, proxied copies and
/// tunnels excluded, first copy first.
pub async fn service_instances(state: &WorkerState, slug: &str) -> Result<Vec<Value>, DockerError> {
    let filters = json!({
        "label": [format!("{LABEL_SERVICE}={slug}"), format!("{MANAGED_LABEL}=true")]
    });
    let res = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    state.record_docker_result(&res);
    let mut found: Vec<Value> = res?
        .into_iter()
        .filter(|c| guards::service_copy(c, slug))
        .collect();
    found.sort_by_key(guards::instance_of);
    Ok(found)
}

/// `secret_env.volume_of`: the container's credentials volume, if any.
fn secret_volume_of(c: &Value) -> Option<String> {
    c.get("Mounts")
        .and_then(Value::as_array)?
        .iter()
        .find(|m| {
            m.get("Destination").and_then(Value::as_str) == Some(SECRET_DIR)
                && m.get("Name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.starts_with(SECRET_VOLUME_PREFIX))
        })
        .and_then(|m| m.get("Name").and_then(Value::as_str))
        .map(ToOwned::to_owned)
}

/// `secret_env.remove_volume`: a failure only leaves it behind.
async fn remove_secret_volume(state: &WorkerState, name: Option<String>) {
    if let Some(name) = name {
        let _ = state.docker.remove_volume_strict(&name).await;
    }
}

fn volume_mounts(c: &Value) -> Vec<(String, String)> {
    c.get("Mounts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|m| m.get("Type").and_then(Value::as_str) == Some("volume"))
        .filter_map(|m| {
            let name = m
                .get("Name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())?;
            let dest = m.get("Destination").and_then(Value::as_str).unwrap_or("");
            Some((name.to_owned(), dest.to_owned()))
        })
        .collect()
}

/// `orchestrator._own_copy_volumes`: the named volumes of copy `instance` that are its alone.
fn own_copy_volumes(state: &WorkerState, slug: &str, c: &Value, instance: i64) -> Vec<String> {
    if instance <= 1 || !guards::volume_per_copy(state, slug) {
        return Vec::new();
    }
    let own: BTreeSet<String> = guards::catalog_volumes(state, slug)
        .into_iter()
        .map(|(source, _)| guards::copy_volume_name(&source, instance))
        .collect();
    volume_mounts(c)
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| own.contains(name))
        .collect()
}

/// `orchestrator._remove_copy_volume`: a volume already gone counts as deleted.
async fn remove_copy_volume(
    state: &WorkerState,
    name: &str,
    deleted: &mut Vec<String>,
    failed: &mut Vec<String>,
) {
    match state.docker.remove_volume_strict(name).await {
        Ok(()) | Err(DockerError::NotFound(_)) => deleted.push(name.to_owned()),
        Err(_) => failed.push(name.to_owned()),
    }
}

/// `orchestrator._norm_mount`: a trailing slash never decides a match.
fn norm_mount(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() && path.starts_with('/') {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Nanoseconds since the epoch of an RFC 3339 time with an offset, preserving fractional
/// seconds (`datetime.fromisoformat`), or None when it has no offset.
fn rfc3339_epoch_nanos(value: &str) -> Option<Result<i128, ()>> {
    let bytes = value.as_bytes();
    if bytes.len() < 19
        || bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T' | b' '))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return Some(Err(()));
    }
    let num = |a: usize, b: usize| value.get(a..b).and_then(|s| s.parse::<i64>().ok());
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(s)) = (
        num(0, 4),
        num(5, 7),
        num(8, 10),
        num(11, 13),
        num(14, 16),
        num(17, 19),
    ) else {
        return Some(Err(()));
    };
    let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    let max_day = match mo {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return Some(Err(())),
    };
    if !(1..=max_day).contains(&d)
        || !(0..=23).contains(&h)
        || !(0..=59).contains(&mi)
        || !(0..=59).contains(&s)
    {
        return Some(Err(()));
    }
    let mut rest = value.get(19..)?;
    let mut nanos: i128 = 0;
    if let Some(frac) = rest.strip_prefix('.') {
        let digits = frac.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return Some(Err(()));
        }
        let mut scale: i128 = 100_000_000;
        for b in frac.bytes().take(digits.min(9)) {
            nanos += i128::from(b - b'0') * scale;
            scale /= 10;
        }
        rest = frac.get(digits..)?;
    }
    let offset = match rest {
        "" => return None,
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes().first() {
                Some(b'+') => 1,
                Some(b'-') => -1,
                _ => return Some(Err(())),
            };
            let hm = rest.get(1..)?;
            let (oh, om, os) = match hm.len() {
                2 => (
                    hm.get(0..2).and_then(|v| v.parse::<i64>().ok()),
                    Some(0),
                    Some(0),
                ),
                5 if hm.as_bytes().get(2) == Some(&b':') => (
                    hm.get(0..2).and_then(|v| v.parse::<i64>().ok()),
                    hm.get(3..5).and_then(|v| v.parse::<i64>().ok()),
                    Some(0),
                ),
                4 => (
                    hm.get(0..2).and_then(|v| v.parse::<i64>().ok()),
                    hm.get(2..4).and_then(|v| v.parse::<i64>().ok()),
                    Some(0),
                ),
                8 if hm.as_bytes().get(2) == Some(&b':') && hm.as_bytes().get(5) == Some(&b':') => {
                    (
                        hm.get(0..2).and_then(|v| v.parse::<i64>().ok()),
                        hm.get(3..5).and_then(|v| v.parse::<i64>().ok()),
                        hm.get(6..8).and_then(|v| v.parse::<i64>().ok()),
                    )
                }
                6 => (
                    hm.get(0..2).and_then(|v| v.parse::<i64>().ok()),
                    hm.get(2..4).and_then(|v| v.parse::<i64>().ok()),
                    hm.get(4..6).and_then(|v| v.parse::<i64>().ok()),
                ),
                _ => return Some(Err(())),
            };
            let (Some(oh), Some(om), Some(os)) = (oh, om, os) else {
                return Some(Err(()));
            };
            if !(0..=23).contains(&oh) || !(0..=59).contains(&om) || !(0..=59).contains(&os) {
                return Some(Err(()));
            }
            sign * (oh * 3600 + om * 60 + os)
        }
    };
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = i128::from(days * 86_400 + h * 3600 + mi * 60 + s - offset);
    Some(Ok(secs * 1_000_000_000 + nanos))
}

/// `orchestrator._volume_created`: when Docker made the volume, `""` when it is gone, None when
/// not known (an error, no time, or a time under 2 s old).
async fn volume_created(state: &WorkerState, name: &str) -> Option<String> {
    let res = state.docker.inspect_volume(name).await;
    state.record_docker_result(&res);
    let found = match res {
        Ok(v) => v,
        Err(DockerError::NotFound(_)) => return Some(String::new()),
        Err(_) => return None,
    };
    let value = found
        .get("CreatedAt")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_owned();
    if let Some(Ok(made_ns)) = rfc3339_epoch_nanos(&value) {
        let now_ns = state.now_epoch_nanos();
        if now_ns - made_ns < 2_000_000_000 {
            return None;
        }
    }
    Some(value)
}

/// `orchestrator._critical_entries`.
async fn critical_entries(
    state: &WorkerState,
    blocked: &[Value],
) -> BTreeMap<String, Option<String>> {
    let mut out = BTreeMap::new();
    for entry in blocked {
        let volume = entry["volume"].as_str().unwrap_or("").to_owned();
        let created = volume_created(state, &volume).await;
        out.insert(volume, created);
    }
    out
}

/// `orchestrator._entries_set`.
fn entries_set(entries: &BTreeMap<String, Option<String>>) -> String {
    let mut parts: Vec<String> = entries
        .iter()
        .map(|(name, created)| format!("{name}@{}", created.as_deref().unwrap_or("?")))
        .collect();
    parts.sort();
    parts.join(",")
}

enum CriticalKind {
    Refused,
    Changed,
    Unreadable,
}

/// `CriticalVolumeError` as `api_remove_container` answers it: 409 with the blocked mounts.
fn critical_volume_error(
    slug: &str,
    blocked: &[Value],
    critical_set: String,
    kind: CriticalKind,
) -> Response {
    let targets: Vec<&str> = blocked
        .iter()
        .map(|b| b["target"].as_str().unwrap_or(""))
        .collect();
    let targets = if targets.is_empty() {
        "none now".to_owned()
    } else {
        targets.join(", ")
    };
    let message = match kind {
        CriticalKind::Unreadable => format!(
            "Docker did not say when it made the critical volume(s) of {slug} ({targets}), or made one in \
             the last 2 seconds, so the worker cannot tell they are the ones you confirmed. Nothing was \
             removed. Try again."
        ),
        CriticalKind::Changed => format!(
            "The critical data of {slug} changed since you confirmed its delete (critical volume(s) now: \
             {targets}). Nothing was removed. Review it and confirm again."
        ),
        CriticalKind::Refused => {
            format!("Refusing to delete critical volume(s) for {slug}: {targets}")
        }
    };
    detail(
        StatusCode::CONFLICT,
        json!({
            "error": "critical_volume",
            "message": message,
            "blocked": blocked,
            "critical_set": critical_set,
            "hint": t("worker.nothing_removed_back_up_listed", json!({})),
        }),
    )
}

/// What `remove_service` did to the service's own container.
struct Removed {
    result: Map<String, Value>,
}

/// `orchestrator._restore_owned`: classify recorded restore volumes into (still owned, replaced).
async fn restore_owned(
    state: &WorkerState,
    slug: &str,
    recorded: &BTreeMap<String, Option<String>>,
) -> Result<(Vec<String>, Vec<String>), Response> {
    let mut owned = Vec::new();
    let mut replaced = Vec::new();
    for (volume, nonce_opt) in recorded {
        let Some(nonce) = nonce_opt.as_deref() else {
            continue;
        };
        let res = state.docker.inspect_volume(volume).await;
        state.record_docker_result(&res);
        match res {
            Ok(found) => {
                if restore::volume_restore_nonce(&found) == Some(nonce) {
                    owned.push(volume.clone());
                } else {
                    replaced.push(volume.clone());
                    eprintln!(
                        "WARN: Volume {volume} is not the one the restore of {slug} made: another client replaced it"
                    );
                }
            }
            Err(DockerError::NotFound(_)) => continue,
            Err(exc) => {
                eprintln!(
                    "WARN: Could not read the volume {volume} a restore of {slug} made: {exc}"
                );
                return Err(detail(
                    StatusCode::SERVICE_UNAVAILABLE,
                    t(
                        "err.orchestrator.worker_could_not_read_volume",
                        json!({"volume": volume, "slug": slug}),
                    ),
                ));
            }
        }
    }
    Ok((owned, replaced))
}

/// `orchestrator._remove_service` handling both normal services and unfinished restores.
#[allow(clippy::too_many_arguments)]
async fn remove_primary_full(
    state: &Arc<WorkerState>,
    slug: &str,
    container: Option<&Value>,
    helper: Option<&Value>,
    recorded: Option<&BTreeMap<String, Option<String>>>,
    held: &[String],
    owned: &BTreeSet<String>,
    swapped: &[String],
    delete_volumes: bool,
    allow_delete_critical: bool,
    only_if_restore_unfinished: bool,
    approved_critical: Option<&str>,
) -> Result<Removed, Response> {
    let unfinished = helper.is_some() || recorded.is_some();
    let nonce_on_record: BTreeMap<String, Option<String>> = recorded.cloned().unwrap_or_default();
    let name = match container {
        Some(c) => name_of(c),
        None => format!("{}{RESTORE_HELPER_SUFFIX}", container_name(slug, 1)),
    };

    let mut volume_names: Vec<String> = Vec::new();
    let mut blocked: Vec<Value> = Vec::new();
    if container.is_none() {
        volume_names = held.to_vec();
        for v in held {
            blocked.push(json!({
                "volume": v,
                "target": v,
                "holds": format!("what a restore of {slug} that did not finish wrote"),
            }));
        }
        if !blocked.is_empty() && !allow_delete_critical {
            let set = entries_set(&critical_entries(state, &blocked).await);
            return Err(critical_volume_error(
                slug,
                &blocked,
                set,
                CriticalKind::Refused,
            ));
        }
    } else if let Some(c) = container
        && delete_volumes
    {
        let critical: Option<BTreeMap<String, String>> =
            guards::critical_volume_targets(state, slug)
                .map(|m| m.into_iter().map(|(k, v)| (norm_mount(&k), v)).collect());
        for (volume, dest) in volume_mounts(c) {
            volume_names.push(volume.clone());
            let destination = norm_mount(&dest);
            match &critical {
                None => blocked.push(json!({
                    "volume": volume,
                    "target": destination,
                    "holds": format!(
                        "Cannot determine whether this volume is critical: {} is not in the catalog on \
                         this worker. Refusing to delete something that might be irreplaceable.",
                        py_repr(slug)
                    ),
                })),
                Some(map) => {
                    if let Some(holds) = map.get(&destination) {
                        blocked
                            .push(json!({"volume": volume, "target": destination, "holds": holds}));
                    }
                }
            }
        }
        if only_if_restore_unfinished {
            let mut replaced_vols: Vec<String> = volume_names
                .iter()
                .filter(|v| {
                    nonce_on_record
                        .get(v.as_str())
                        .and_then(Option::as_deref)
                        .is_some()
                        && !owned.contains(v.as_str())
                })
                .cloned()
                .collect();
            replaced_vols.sort();
            replaced_vols.dedup();
            if !replaced_vols.is_empty() {
                return Err(detail(
                    StatusCode::CONFLICT,
                    json!({
                        "error": "restore_cleared",
                        "message": t(
                            "err.orchestrator.volume_s_mounts_not_ones",
                            json!({
                                "replaced": replaced_vols.join(", "),
                                "n": replaced_vols.len(),
                                "slug": slug,
                            }),
                        ),
                    }),
                ));
            }
        }
        let reviewed: BTreeSet<String> = blocked
            .iter()
            .filter_map(|b| {
                b.get("volume")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .collect();
        for volume in held {
            if !volume_names.contains(volume) {
                volume_names.push(volume.clone());
            }
            if !reviewed.contains(volume) {
                blocked.push(json!({
                    "volume": volume,
                    "target": volume,
                    "holds": format!("what a restore of {slug} that did not finish wrote"),
                }));
            }
        }
        if !blocked.is_empty() && !allow_delete_critical {
            let set = entries_set(&critical_entries(state, &blocked).await);
            return Err(critical_volume_error(
                slug,
                &blocked,
                set,
                CriticalKind::Refused,
            ));
        }
    }

    let mut approved: BTreeMap<String, Option<String>> = BTreeMap::new();
    if allow_delete_critical && (delete_volumes || container.is_none()) {
        approved = critical_entries(state, &blocked).await;
        let now = entries_set(&approved);
        if approved.values().any(Option::is_none) {
            return Err(critical_volume_error(
                slug,
                &blocked,
                now,
                CriticalKind::Unreadable,
            ));
        }
        let reviewed = approved_critical.unwrap_or("");
        if now != reviewed {
            let kind = if reviewed.is_empty() {
                CriticalKind::Refused
            } else {
                CriticalKind::Changed
            };
            return Err(critical_volume_error(slug, &blocked, now, kind));
        }
    }

    if helper.is_some() && !guards::mark_restore_unfinished(state, slug, true, held) {
        return Err(detail(
            StatusCode::SERVICE_UNAVAILABLE,
            t(
                "err.orchestrator.restore_did_not_finish_worker",
                json!({"slug": slug}),
            ),
        ));
    }

    if let Some(c) = container {
        let secrets_volume = secret_volume_of(c);
        let id = container_id(c).to_owned();
        {
            let _gated = if guards::fence_gated(state, slug) {
                match tokio::time::timeout(stop_wait(state, slug), state.gated_lock.lock()).await {
                    Ok(guard) => Some(guard),
                    Err(_) => {
                        return Err(detail(
                            StatusCode::CONFLICT,
                            t(
                                "err.orchestrator.stop_waits_for_deploy",
                                json!({"slug": slug}),
                            ),
                        ));
                    }
                }
            } else {
                None
            };
            let mark = gated_container(state, slug, c);
            if mark {
                mark_stopped_strict(state, &name)?;
            }
            let res = state
                .docker
                .stop_container(&id, Some(stop_timeout(state, slug)))
                .await;
            state.record_docker_result(&res);
            res.map_err(|err| docker_failure(state, err))?;
            let res = state.docker.remove_container(&id, false).await;
            state.record_docker_result(&res);
            res.map_err(|err| docker_failure(state, err))?;
            if mark {
                let _ = guards::mark_stopped(&state.data_dir, &name, false);
            }
        }
        remove_secret_volume(state, secrets_volume).await;
    }

    let mut helper_gone = false;
    if let Some(h) = helper {
        let hid = container_id(h);
        match state.docker.remove_container(hid, true).await {
            Ok(()) | Err(DockerError::NotFound(_)) => {
                helper_gone = true;
            }
            Err(exc) => {
                eprintln!("WARN: Could not remove the helper a restore of {slug} left: {exc}");
            }
        }
    }

    let mut deleted: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let mut not_ours: Vec<String> = Vec::new();
    let mut replaced: Vec<String> = Vec::new();
    for volume in &volume_names {
        let res = state.docker.inspect_volume(volume).await;
        state.record_docker_result(&res);
        let found = match res {
            Ok(v) => v,
            Err(DockerError::NotFound(_)) => {
                deleted.push(volume.clone());
                continue;
            }
            Err(_) => {
                failed.push(volume.clone());
                continue;
            }
        };
        let created = found
            .get("CreatedAt")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let nonce = if held.contains(volume) {
            nonce_on_record
                .get(volume.as_str())
                .and_then(Option::as_deref)
        } else {
            None
        };
        if let Some(expected_nonce) = nonce
            && restore::volume_restore_nonce(&found) != Some(expected_nonce)
        {
            not_ours.push(volume.clone());
            failed.push(volume.clone());
            replaced.push(volume.clone());
            continue;
        }
        if let Some(confirmed) = approved.get(volume)
            && created != *confirmed
        {
            failed.push(volume.clone());
            replaced.push(volume.clone());
            continue;
        }
        match state.docker.remove_volume_forced(volume).await {
            Ok(()) | Err(DockerError::NotFound(_)) => deleted.push(volume.clone()),
            Err(_) => failed.push(volume.clone()),
        }
    }

    for vol_name in swapped {
        if !volume_names.contains(vol_name) {
            failed.push(vol_name.clone());
            replaced.push(vol_name.clone());
        }
    }

    let stayed: Vec<String> = if helper_gone {
        held.iter()
            .filter(|v| failed.contains(v) && !not_ours.contains(v))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let mut marked: BTreeSet<String> = if helper.is_some() && !helper_gone {
        held.iter().cloned().collect()
    } else {
        BTreeSet::new()
    };
    if !stayed.is_empty()
        && let Some(h) = helper
    {
        let image = h.get("Image").and_then(Value::as_str).unwrap_or_default();
        let hname = name_of(h);
        if restore::create_restore_helper(state, image, &hname, &stayed)
            .await
            .is_ok()
        {
            marked = stayed.iter().cloned().collect();
        }
    }

    let mut on_record: BTreeMap<String, Option<String>> = BTreeMap::new();
    if helper.is_some() {
        for v in held {
            on_record.insert(v.clone(), None);
        }
    }
    for (k, v) in &nonce_on_record {
        on_record.insert(k.clone(), v.clone());
    }
    let mut unconfirmed: Vec<String> = Vec::new();
    let mut unverified: Vec<String> = Vec::new();
    let mut unread: Vec<String> = Vec::new();
    for (vol_name, nonce) in &on_record {
        if nonce.is_some() || deleted.contains(vol_name) {
            continue;
        }
        unconfirmed.push(vol_name.clone());
        if volume_names.contains(vol_name)
            && (marked.contains(vol_name) || replaced.contains(vol_name))
        {
            continue;
        }
        match state.docker.inspect_volume(vol_name).await {
            Err(DockerError::NotFound(_)) => {
                unconfirmed.retain(|v| v != vol_name);
            }
            Err(_) => {
                unread.push(vol_name.clone());
                if !failed.contains(vol_name) {
                    failed.push(vol_name.clone());
                }
            }
            Ok(_) => {
                unverified.push(vol_name.clone());
                if !failed.contains(vol_name) {
                    failed.push(vol_name.clone());
                }
            }
        }
    }

    let all_held_deleted = held
        .iter()
        .filter(|v| !not_ours.contains(v))
        .all(|v| deleted.contains(v));
    if unfinished
        && (!held.is_empty() || recorded.is_some_and(|r| !r.is_empty()))
        && all_held_deleted
        && unconfirmed.is_empty()
    {
        guards::mark_restore_unfinished(state, slug, false, &[]);
    }

    let mut result = Map::new();
    result.insert("container".to_owned(), json!(name));
    result.insert("deleted_volumes".to_owned(), json!(deleted));
    result.insert("failed_volumes".to_owned(), json!(failed));
    result.insert("replaced_volumes".to_owned(), json!(replaced));
    result.insert("unverified_volumes".to_owned(), json!(unverified));
    result.insert("unread_volumes".to_owned(), json!(unread));
    Ok(Removed { result })
}

/// `orchestrator.remove_extra_instances`: every copy after the first, with its own volumes when
/// the owner chose to delete the data.
async fn remove_extra_instances(
    state: &WorkerState,
    slug: &str,
    delete_volumes: bool,
    result: &mut Map<String, Value>,
) -> Result<Vec<String>, Response> {
    let copies = service_instances(state, slug)
        .await
        .map_err(|err| docker_failure(state, err))?;
    let mut removed = Vec::new();
    for extra in copies {
        let n = guards::instance_of(&extra);
        if n <= 1 {
            continue;
        }
        let id = container_id(&extra).to_owned();
        // The list answer has no mount names of its own copy volumes in every engine: read it.
        let full = match state.docker.inspect_container(&id).await {
            Ok(c) if guards::same_copy(&c, slug, n, &id) => c,
            Ok(_) | Err(DockerError::NotFound(_)) => continue,
            Err(err) => return Err(docker_failure(state, err)),
        };
        let volume = secret_volume_of(&full);
        let own = if delete_volumes {
            own_copy_volumes(state, slug, &full, n)
        } else {
            Vec::new()
        };
        let res = state.docker.remove_container(&id, true).await;
        state.record_docker_result(&res);
        res.map_err(|err| docker_failure(state, err))?;
        remove_secret_volume(state, volume).await;
        let mut deleted = Vec::new();
        let mut failed = Vec::new();
        for name in own {
            remove_copy_volume(state, &name, &mut deleted, &mut failed).await;
        }
        for (key, names) in [("deleted_volumes", deleted), ("failed_volumes", failed)] {
            if let Some(list) = result
                .entry(key.to_owned())
                .or_insert_with(|| json!([]))
                .as_array_mut()
            {
                list.extend(names.into_iter().map(Value::String));
            }
        }
        removed.push(name_of(&full));
    }
    Ok(removed)
}

pub struct RemoveFlags {
    pub delete_volumes: bool,
    pub allow_delete_critical: bool,
    pub only_if_restore_unfinished: bool,
    pub critical_set: Option<String>,
}

/// `DELETE /api/containers/{slug}`.
pub async fn remove_service(
    state: Arc<WorkerState>,
    slug: String,
    flags: RemoveFlags,
    headers: HeaderMap,
) -> Response {
    let mut deploying: std::collections::BTreeSet<i64> = state
        .copy_deploys
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|((s, _), n)| s == &slug && **n > 0)
        .map(|((_, pid), _)| *pid)
        .collect();
    let started: std::collections::HashMap<i64, usize> = state
        .copy_starts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|((s, _), _)| s == &slug)
        .map(|((_, pid), n)| (*pid, *n))
        .collect();
    let mut approved: Option<String> = None;
    if flags.delete_volumes && flags.allow_delete_critical {
        let token = headers
            .get(step_up::APPROVAL_HEADER)
            .and_then(|v| v.to_str().ok());
        let wk = state.own_worker_key();
        let wk = wk.as_ref().map(|s| s.expose());
        let target = step_up::delete_target(&slug, &state.client_id, flags.critical_set.as_deref());
        if let Err(err) = step_up::check(
            &state.step_up_nonces,
            wk,
            token,
            step_up::ACTION_DELETE_CRITICAL,
            &target,
            None,
        ) {
            return detail(
                StatusCode::FORBIDDEN,
                json!({
                    "error": "step_up_rejected",
                    "message": t("worker.nothing_removed", json!({"exc": err.to_string()})),
                }),
            );
        }
        approved = Some(flags.critical_set.clone().unwrap_or_default());
    }
    let claim = match claim_removal(&state, &slug) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let helper = match guards::restore_helper(&state, &slug).await {
        Ok(h) => h,
        Err(err) => return docker_failure(&state, err),
    };
    let recorded: Option<BTreeMap<String, Option<String>>> = match guards::restore_marks_set(&state)
    {
        Ok(marks) if marks.contains(&slug) => match guards::restore_mark_nonces(&state, &slug) {
            Ok(nonces) => Some(nonces),
            Err(_) => {
                return detail(
                    StatusCode::SERVICE_UNAVAILABLE,
                    t(
                        "err.orchestrator.worker_could_not_read_record_2",
                        json!({"slug": slug}),
                    ),
                );
            }
        },
        Ok(_) => None,
        Err(_) => {
            return detail(
                StatusCode::SERVICE_UNAVAILABLE,
                t(
                    "err.orchestrator.worker_could_not_read_record_2",
                    json!({"slug": slug}),
                ),
            );
        }
    };
    let unfinished = helper.is_some() || recorded.is_some();
    if flags.only_if_restore_unfinished && !unfinished {
        return detail(
            StatusCode::CONFLICT,
            json!({
                "error": "restore_cleared",
                "message": t("err.orchestrator.no_restore_did_not_finish", json!({"slug": slug})),
            }),
        );
    }
    if !flags.delete_volumes && unfinished {
        return detail(
            StatusCode::CONFLICT,
            json!({
                "error": "restore_unfinished",
                "message": t("err.orchestrator.restore_did_not_finish_data_2", json!({"slug": slug})),
            }),
        );
    }
    let mut held: Vec<String> = helper
        .as_ref()
        .map(|h| volume_mounts(h).into_iter().map(|(v, _)| v).collect())
        .unwrap_or_default();
    let nonce_on_record = recorded.clone().unwrap_or_default();
    let mut owned: BTreeSet<String> = BTreeSet::new();
    let mut swapped: Vec<String> = Vec::new();
    if unfinished {
        let (owned_now, swapped_now) = match restore_owned(&state, &slug, &nonce_on_record).await {
            Ok(pair) => pair,
            Err(resp) => return resp,
        };
        owned = owned_now.into_iter().collect();
        swapped = swapped_now;
        let mut merged: BTreeSet<String> = held
            .into_iter()
            .filter(|v| nonce_on_record.get(v).and_then(Option::as_deref).is_none())
            .collect();
        merged.extend(owned.iter().cloned());
        held = merged.into_iter().collect();
    }
    let identity_digests = crate::identity::copy_identity_digests(&state, &slug).await;
    let (mut result, missing_primary) = match find_container(&state, &slug, 1).await {
        Ok(container) => match remove_primary_full(
            &state,
            &slug,
            Some(&container),
            helper.as_ref(),
            recorded.as_ref(),
            &held,
            &owned,
            &swapped,
            flags.delete_volumes,
            flags.allow_delete_critical,
            flags.only_if_restore_unfinished,
            approved.as_deref(),
        )
        .await
        {
            Ok(removed) => (removed.result, None),
            Err(resp) => return resp,
        },
        Err(Lookup::Missing(text)) => {
            if unfinished {
                match remove_primary_full(
                    &state,
                    &slug,
                    None,
                    helper.as_ref(),
                    recorded.as_ref(),
                    &held,
                    &owned,
                    &swapped,
                    flags.delete_volumes,
                    flags.allow_delete_critical,
                    flags.only_if_restore_unfinished,
                    approved.as_deref(),
                )
                .await
                {
                    Ok(removed) => (removed.result, None),
                    Err(resp) => return resp,
                }
            } else if flags.delete_volumes || flags.only_if_restore_unfinished {
                return detail(StatusCode::NOT_FOUND, text);
            } else {
                // A retry can find the primary already removed while extra copies remain.
                let mut empty = Map::new();
                empty.insert("deleted_volumes".to_owned(), json!([]));
                empty.insert("failed_volumes".to_owned(), json!([]));
                (empty, Some(text))
            }
        }
        Err(Lookup::Docker(err)) => return docker_failure(&state, err),
    };
    let extras =
        match remove_extra_instances(&state, &slug, flags.delete_volumes, &mut result).await {
            Ok(e) => e,
            Err(resp) => return resp,
        };
    if !extras.is_empty() {
        result.insert("extra_instances".to_owned(), json!(extras));
    }
    drop(claim);
    let proxied = match crate::proxy_tunnel::ops::remove_all(&state, &slug).await {
        Ok(removed) => removed,
        Err(err) => {
            let reason: String = cashpilot_tunnel_spec::redact::redact(&err.message(), &[])
                .chars()
                .take(300)
                .collect();
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!(
                    "WARNING: Removed {slug}, but could not remove its proxied copies: {reason}\n"
                ),
            );
            result.insert("proxied_error".to_owned(), json!(reason));
            Vec::new()
        }
    };
    {
        let deploys = state.copy_deploys.lock().unwrap_or_else(|e| e.into_inner());
        for ((s, pid), n) in deploys.iter() {
            if s == &slug && *n > 0 {
                deploying.insert(*pid);
            }
        }
    }
    {
        let starts = state.copy_starts.lock().unwrap_or_else(|e| e.into_inner());
        for ((s, pid), n) in starts.iter() {
            if s == &slug && Some(*n) != started.get(pid).copied() {
                deploying.insert(*pid);
            }
        }
    }
    if !deploying.is_empty() && !result.contains_key("proxied_error") {
        let held_list: Vec<String> = deploying.iter().map(ToString::to_string).collect();
        result.insert(
            "proxied_error".to_owned(),
            json!(format!(
                "A deploy of {slug} through proxy {} ran during this removal on this worker",
                held_list.join(", ")
            )),
        );
    }
    if !proxied.is_empty() {
        result.insert("proxied".to_owned(), json!(proxied));
    }
    if let Some(text) = missing_primary {
        if let Some(err_text) = result.get("proxied_error").and_then(Value::as_str) {
            return detail(StatusCode::SERVICE_UNAVAILABLE, err_text);
        }
        if extras.is_empty() && proxied.is_empty() {
            return detail(StatusCode::NOT_FOUND, text);
        }
    }
    if !identity_digests.is_empty() {
        result.insert("identity_digests".to_owned(), json!(identity_digests));
    }
    state.refresh_outside_earners().await;
    let mut body = Map::new();
    body.insert("status".to_owned(), json!("removed"));
    body.extend(result);
    axum::Json(Value::Object(body)).into_response()
}

/// `DELETE /api/containers/{slug}/instances/{instance}`: `orchestrator.remove_instance`.
pub async fn remove_instance(state: Arc<WorkerState>, slug: String, instance: i64) -> Response {
    if instance <= 1 {
        return detail(
            StatusCode::NOT_FOUND,
            t(
                "err.orchestrator.first_instance_removed_service_not",
                json!({}),
            ),
        );
    }
    let container = match find_container(&state, &slug, instance).await {
        Ok(c) => c,
        Err(Lookup::Missing(text)) => {
            return detail(
                StatusCode::NOT_FOUND,
                json!({"error": "copy_not_found", "message": text}),
            );
        }
        Err(Lookup::Docker(err)) => return docker_failure(&state, err),
    };
    let id = container_id(&container).to_owned();
    let name = name_of(&container);
    let identity_digest = crate::identity::container_identity_digest(&state, &id, &slug).await;
    // A stop that fails is logged in 3.x; the removal goes on.
    let _ = state
        .docker
        .stop_container(&id, Some(stop_timeout(&state, &slug)))
        .await;
    let own = own_copy_volumes(&state, &slug, &container, instance);
    let secrets_volume = secret_volume_of(&container);
    let res = if slug.starts_with("custom-") {
        state
            .docker
            .remove_container_and_anonymous_volumes(&id)
            .await
    } else {
        state.docker.remove_container(&id, true).await
    };
    state.record_docker_result(&res);
    if let Err(err) = res {
        return docker_failure(&state, err);
    }
    remove_secret_volume(&state, secrets_volume).await;
    let mut deleted = Vec::new();
    let mut failed = Vec::new();
    for vol in own {
        remove_copy_volume(&state, &vol, &mut deleted, &mut failed).await;
    }
    let mut body = Map::new();
    body.insert("status".to_owned(), json!("removed"));
    body.insert("container".to_owned(), json!(name));
    if let Some(digest) = identity_digest {
        body.insert("identity_digest".to_owned(), json!(digest));
    }
    if !deleted.is_empty() {
        body.insert("deleted_volumes".to_owned(), json!(deleted));
    }
    if !failed.is_empty() {
        body.insert("failed_volumes".to_owned(), json!(failed));
    }
    axum::Json(Value::Object(body)).into_response()
}

// ---------------------------------------------------------------------------
// Deploy
// ---------------------------------------------------------------------------

const NVIDIA_ENV_PREFIX: &str = "NVIDIA_";
const MAX_PUBLISHED_PORTS: usize = 1024;
const ALLOWED_DEVICES: [&str; 1] = ["/dev/net/tun"];
const BLOCKED_VOLUME_ROOTS: [&str; 23] = [
    "/",
    "/etc",
    "/root",
    "/proc",
    "/sys",
    "/boot",
    "/dev",
    "/var",
    "/usr",
    "/home",
    "/lib",
    "/lib64",
    "/bin",
    "/sbin",
    "/var/run",
    "/run",
    "/var/lib/docker",
    "/mnt",
    "/media",
    "/opt",
    "/srv",
    "/data",
    "/tmp",
];
const NEVER_ALLOWLISTABLE: [&str; 13] = [
    "/etc", "/root", "/proc", "/sys", "/dev", "/boot", "/usr", "/bin", "/sbin", "/lib", "/lib64",
    "/run", "/var",
];

fn refuse(status: StatusCode, key: &str, params: Value) -> Response {
    detail(status, t(key, params))
}

/// Pydantic's `int` coercion for the fields the checks read: an int, an integral float or a
/// string of digits; anything else is the 422 Pydantic answers.
fn coerce_int(v: &Value, loc: &str) -> Result<i64, Response> {
    let parsed = match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        Value::Bool(b) => Some(i64::from(*b)),
        _ => None,
    };
    parsed.ok_or_else(|| {
        lenient::validation_error(
            json!(["body", loc]),
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
        )
        .into_response()
    })
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(guards::py_str)
        .collect()
}

/// `os.path.normpath` for an absolute POSIX path.
fn normpath(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let lead = if path.starts_with("//") && !path.starts_with("///") {
        "//"
    } else {
        "/"
    };
    format!("{lead}{}", parts.join("/"))
}

/// `os.path.realpath` in this worker's own namespace: the longest existing prefix resolved,
/// the rest normalised onto it. Bind sources are POSIX paths on the Docker host, as 3.x (which
/// runs only on Linux) reads them. Only a resolution that is itself a POSIX path counts: on a
/// host whose filesystem is not POSIX (Windows resolves `/` to `\\?\C:\`), the path stays
/// lexical, so the blocked-root checks judge it exactly as they do on Linux.
fn realpath(path: &str) -> String {
    let norm = normpath(path);
    let mut head = std::path::PathBuf::from(&norm);
    let mut tail: Vec<String> = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&head)
            && let Some(real) = real.to_str().filter(|r| r.starts_with('/'))
        {
            let mut out = real.to_owned();
            for part in tail.iter().rev() {
                if !out.ends_with('/') {
                    out.push('/');
                }
                out.push_str(part);
            }
            return out;
        }
        let Some(name) = head.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return norm;
        };
        tail.push(name);
        if !head.pop() {
            return norm;
        }
    }
}

fn under(path: &str, root: &str) -> bool {
    path == root || path.starts_with(&format!("{}/", root.trim_end_matches('/')))
}

/// One spelling per host folder for deny comparisons (`orchestrator.host_path_key`).
pub(crate) fn host_path_key(path: &str) -> String {
    let trimmed = format!("/{}", path.trim_start_matches('/'));
    normpath(&trimmed).to_lowercase()
}

/// `worker_api._parse_allowed_volume_roots`: opt-in host directories that clear both gates.
pub(crate) fn parse_allowed_volume_roots(raw: &str) -> BTreeSet<String> {
    let mut allowed = BTreeSet::new();
    for entry in raw.split(':') {
        let entry = entry.trim();
        if entry.is_empty() || !entry.starts_with('/') {
            continue;
        }
        if allowlist_refusal(entry) {
            continue;
        }
        allowed.insert(realpath(entry));
    }
    allowed
}

/// `orchestrator.proxy_bind_mounts`: exact host paths listed in `CASHPILOT_PROXY_BIND_MOUNTS`.
pub(crate) fn proxy_bind_mounts(raw: &str) -> Vec<String> {
    let mut entries = Vec::new();
    for item in raw.split(',') {
        if item.starts_with('/') && item == item.trim() {
            let plain = item.trim_end_matches('/');
            entries.push(if plain.is_empty() {
                "/".to_owned()
            } else {
                plain.to_owned()
            });
        }
    }
    entries
}

/// `orchestrator.bind_source_plain`: strip trailing slashes only.
pub(crate) fn bind_source_plain(source: &str) -> String {
    let trimmed = source.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn bind_source_untidy(source: &str) -> bool {
    let plain = bind_source_plain(source);
    plain != "/"
        && plain
            .split('/')
            .skip(1)
            .any(|p| matches!(p, "" | "." | ".."))
}

fn path_inside(path: &str, folder: &str) -> bool {
    path != folder && (folder == "/" || path.starts_with(&format!("{folder}/")))
}

/// `orchestrator.proxy_bind_refusal`: why a host path may not be bound through the socket proxy.
pub(crate) fn proxy_bind_refusal(source: &str, entries: &[String]) -> Option<String> {
    const BIND_MOUNTS_ENV: &str = "CASHPILOT_PROXY_BIND_MOUNTS";
    if bind_source_untidy(source) {
        let plain = normpath(&format!("/{}", source.trim_start_matches('/')));
        return Some(t(
            "err.orchestrator.bind_untidy_write_as",
            json!({"bind_mounts_env": BIND_MOUNTS_ENV, "plain": plain}),
        ));
    }
    let path = bind_source_plain(source);
    if entries.iter().any(|e| e == &path) {
        if let Some(nested) = entries
            .iter()
            .find(|e| path_inside(e, &path) || path_inside(&path, e))
        {
            let (outer, inner) = if path_inside(nested, &path) {
                (path.as_str(), nested.as_str())
            } else {
                (nested.as_str(), path.as_str())
            };
            return Some(t(
                "err.orchestrator.bind_both_listed_keep_one",
                json!({"outer": outer, "inner": inner, "bind_mounts_env": BIND_MOUNTS_ENV}),
            ));
        }
        return None;
    }
    let outer: Vec<&str> = entries
        .iter()
        .filter(|e| path_inside(&path, e))
        .map(String::as_str)
        .collect();
    if !outer.is_empty() {
        return Some(t(
            "err.orchestrator.bind_exact_paths_only_take_out",
            json!({
                "bind_mounts_env": BIND_MOUNTS_ENV,
                "path": path,
                "outer": outer.join(", "),
                "n": outer.len(),
            }),
        ));
    }
    Some(t(
        "err.orchestrator.bind_exact_paths_only",
        json!({"bind_mounts_env": BIND_MOUNTS_ENV, "path": path}),
    ))
}

/// `worker_api._allowlist_refusal`: whether a blocked path could ever be opted in.
fn allowlist_refusal(entry: &str) -> bool {
    let real = realpath(entry);
    let lexical = normpath(entry);
    if [&real, &lexical]
        .iter()
        .any(|c| NEVER_ALLOWLISTABLE.iter().any(|root| under(c, root)))
    {
        return true;
    }
    if real == "/" || BLOCKED_VOLUME_ROOTS.contains(&real.as_str()) {
        return true;
    }
    for blocked in BLOCKED_VOLUME_ROOTS {
        if blocked != "/" && real.starts_with(&format!("{blocked}/")) {
            return real[blocked.len() + 1..].matches('/').count() < 1;
        }
    }
    false
}

fn is_valid_serial_device(path: &str) -> bool {
    if path.contains('\0') {
        return false;
    }
    let rest = path
        .strip_prefix("/dev/ttyUSB")
        .or_else(|| path.strip_prefix("/dev/ttyACM"));
    rest.is_some_and(|r| r.len() == 1 && r.as_bytes()[0].is_ascii_digit())
}

fn serial_receiver_mismatch(
    env: Option<&Map<String, Value>>,
    devices: &[String],
) -> Option<String> {
    let raw = env
        .and_then(|m| m.get("SERIAL_DEVICE"))
        .and_then(|v| match v {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(guards::py_str(other)),
        })
        .unwrap_or_default();
    let chosen = raw.trim();
    let mapped: Vec<&str> = devices
        .iter()
        .filter_map(|d| {
            let host = d.split(':').next().unwrap_or("");
            is_valid_serial_device(host).then_some(host)
        })
        .collect();
    let expected: Vec<&str> = if chosen.is_empty() {
        Vec::new()
    } else {
        vec![chosen]
    };
    if raw == chosen && mapped == expected {
        return None;
    }
    let mapped_str = if mapped.is_empty() {
        "-".to_owned()
    } else {
        mapped.join(", ")
    };
    let raw_str = if raw.is_empty() { "-" } else { raw.as_str() };
    Some(format!("{mapped_str} (SERIAL_DEVICE={raw_str})"))
}

/// `worker_api.validate_device_spec` for fixed allowlisted devices and opt-in serial receivers.
fn device_refusal(entry: &str, allowed: &BTreeSet<String>, allow_serial: bool) -> Option<String> {
    if entry.is_empty() || entry.contains('\0') || entry.chars().any(char::is_whitespace) {
        return Some(if entry.is_empty() {
            "<empty>".to_owned()
        } else {
            entry.to_owned()
        });
    }
    let parts: Vec<&str> = entry.split(':').collect();
    if parts.len() > 3 {
        return Some(entry.to_owned());
    }
    let host = parts[0];
    let container = parts.get(1).copied();
    let perms = parts.get(2).copied();
    if host.split('/').any(|p| p == "..")
        || container.is_some_and(|c| c.split('/').any(|p| p == ".."))
    {
        return Some(host.to_owned());
    }
    if allow_serial && is_valid_serial_device(host) {
        if container != Some(host) {
            return Some(entry.to_owned());
        }
        let valid_perms =
            perms.is_some_and(|p| !p.is_empty() && p.chars().all(|c| c == 'r' || c == 'w'));
        if !valid_perms {
            return Some(entry.to_owned());
        }
        return None;
    }
    let normalized = host.trim_end_matches('/');
    if allowed.contains(normalized) {
        if let Some(c) = container
            && !allowed.contains(c.trim_end_matches('/'))
        {
            return Some(entry.to_owned());
        }
        return None;
    }
    Some(if normalized.is_empty() {
        entry.to_owned()
    } else {
        normalized.to_owned()
    })
}

/// `orchestrator.device_link_limit_reason`: explain the one-copy limit for services
/// that identify each device by an environment variable (`app/orchestrator.py:3064-3073`).
fn device_link_limit_reason(state: &WorkerState, slug: &str) -> Option<String> {
    let svc = guards::service_data(state, slug)?;
    let key = svc
        .pointer("/device_link/id_env")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let name = svc
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            svc.get("slug")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("This service");
    let label = svc
        .pointer("/docker/env")
        .and_then(Value::as_array)
        .and_then(|vars| {
            vars.iter().find_map(|v| {
                if v.get("key").and_then(Value::as_str) == Some(key) {
                    v.get("label")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                } else {
                    None
                }
            })
        })
        .unwrap_or(key);
    Some(t(
        "api.knows_each_device_which_two",
        json!({"name": name, "label": label}),
    ))
}

fn catalog_list(state: &WorkerState, slug: &str, key: &str) -> Vec<String> {
    str_list(guards::docker_conf(state, slug).and_then(|d| d.get(key)))
}

/// `_validate_deploy_spec`, in 3.x's order, for the checks that need nothing this worker lacks.
pub(crate) async fn validate_deploy_spec(
    state: &WorkerState,
    slug: &str,
    spec: &Map<String, Value>,
) -> Result<(), Response> {
    // _validate_runtime: only a runtime this daemon reports.
    if let Some(runtime) = spec
        .get("runtime")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let res = state.docker.info().await;
        state.record_docker_result(&res);
        let Ok(info) = res else {
            return Err(refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                "worker.cannot_verify_runtime_docker_daemon",
                json!({"runtime": py_repr(runtime)}),
            ));
        };
        let available: BTreeSet<String> = info
            .get("Runtimes")
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        if !available.contains(runtime) {
            let listed = if available.is_empty() {
                t("worker.none_reported", json!({}))
            } else {
                format!(
                    "[{}]",
                    available
                        .iter()
                        .map(|r| py_repr(r))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                "worker.host_s_docker_daemon_does",
                json!({"runtime": py_repr(runtime), "available": listed}),
            ));
        }
    }
    if let Some(choice) = spec.get("runtime_choice").filter(|v| !v.is_null()) {
        let choice = guards::py_str(choice);
        if choice != "runc" && choice != "gvisor" {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                "worker.runtime_choice_takes_one",
                json!({"choice": py_repr(&choice), "choices": "runc, gvisor"}),
            ));
        }
    }
    let env = spec.get("env").and_then(Value::as_object);
    let mut blocked_env: Vec<&String> = env
        .into_iter()
        .flat_map(|m| m.keys())
        .filter(|k| k.to_uppercase().starts_with(NVIDIA_ENV_PREFIX))
        .collect();
    blocked_env.sort();
    if !blocked_env.is_empty() {
        let joined = blocked_env
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "worker.cashpilot_sets_variables_itself_refused",
            json!({"env_prefix": NVIDIA_ENV_PREFIX, "blocked_env": joined}),
        ));
    }
    let instance = match spec.get("instance") {
        Some(v) => coerce_int(v, "instance")?,
        None => 1,
    };
    if !(1..=MAX_INSTANCES).contains(&instance) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "worker.instance_must_between_1",
            json!({"max_instances": MAX_INSTANCES}),
        ));
    }
    let ports = spec
        .get("ports")
        .and_then(Value::as_object)
        .map_or(0, Map::len);
    if ports > MAX_PUBLISHED_PORTS {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "worker.most_ports_can_published",
            json!({"max_published_ports": MAX_PUBLISHED_PORTS}),
        ));
    }
    let volumes = spec.get("volumes").and_then(Value::as_object);
    let has_volumes = volumes.is_some_and(|v| !v.is_empty());
    if instance > 1
        && (ports > 0 || (has_volumes && !own_copy_spec(state, slug, volumes, instance)))
    {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "worker.only_services_without_volumes_published",
            json!({}),
        ));
    }
    let replacing = spec
        .get("expected_container")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|e| !e.is_empty() && e != "none");
    if instance > 1
        && !replacing
        && let Some(reason) = device_link_limit_reason(state, slug)
    {
        return Err(detail(StatusCode::BAD_REQUEST, reason));
    }
    if spec
        .get("privileged")
        .is_some_and(|v| v == &Value::Bool(true))
    {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "worker.privileged_containers_not_allowed",
            json!({}),
        ));
    }
    let cap_add = str_list(spec.get("cap_add"));
    if !cap_add.is_empty() {
        let allowed: BTreeSet<String> = catalog_list(state, slug, "cap_add")
            .into_iter()
            .map(|c| c.to_uppercase())
            .collect();
        let blocked: BTreeSet<String> = cap_add
            .iter()
            .map(|c| c.to_uppercase())
            .filter(|c| !allowed.contains(c))
            .collect();
        if !blocked.is_empty() {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "worker.blocked_capabilities",
                json!({"blocked": blocked.into_iter().collect::<Vec<_>>().join(", ")}),
            ));
        }
    }
    let allow_serial = guards::docker_conf(state, slug)
        .and_then(|d| d.get("serial_devices"))
        .and_then(Value::as_bool)
        == Some(true);
    let devices = str_list(spec.get("devices"));
    if !devices.is_empty() {
        let allowed: BTreeSet<String> = catalog_list(state, slug, "devices")
            .into_iter()
            .map(|d| {
                d.split(':')
                    .next()
                    .unwrap_or("")
                    .trim_end_matches('/')
                    .to_owned()
            })
            .filter(|d| ALLOWED_DEVICES.contains(&d.as_str()))
            .collect();
        let blocked: BTreeSet<String> = devices
            .iter()
            .filter_map(|d| device_refusal(d, &allowed, allow_serial))
            .collect();
        if !blocked.is_empty() {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "worker.blocked_devices",
                json!({"blocked_devices": blocked.into_iter().collect::<Vec<_>>().join(", ")}),
            ));
        }
        let mut serial: Vec<&str> = devices
            .iter()
            .map(String::as_str)
            .filter(|d| is_valid_serial_device(d.split(':').next().unwrap_or("")))
            .collect();
        serial.sort();
        if serial.len() > 1 {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "worker.blocked_devices",
                json!({"blocked_devices": serial[1..].join(", ")}),
            ));
        }
        if instance > 1 && !serial.is_empty() {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                "api.reads_machine_s_receiver_which",
                json!({"name": guards::service_name(state, slug)}),
            ));
        }
    }
    if allow_serial && let Some(mismatch) = serial_receiver_mismatch(env, &devices) {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "worker.blocked_devices",
            json!({"blocked_devices": mismatch}),
        ));
    }
    let network_mode = spec.get("network_mode").and_then(Value::as_str);
    if let Some(mode) = network_mode
        && !matches!(mode, "" | "bridge" | "none" | "host")
    {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "worker.network_mode_not_allowed",
            json!({"network_mode": mode}),
        ));
    }
    if network_mode == Some("host")
        && guards::docker_conf(state, slug)
            .and_then(|d| d.get("network_mode"))
            .and_then(Value::as_str)
            != Some("host")
    {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "worker.network_mode_host_not_allowed",
            json!({"slug": slug}),
        ));
    }
    if guards::fence_gated(state, slug) {
        let conf = guards::docker_conf(state, slug)
            .cloned()
            .unwrap_or(Value::Null);
        let mut pinned: BTreeSet<String> = BTreeSet::new();
        if let Some(img) = conf.get("image").and_then(Value::as_str) {
            pinned.insert(img.to_owned());
        }
        for img in conf
            .get("image_by_arch")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|m| m.values())
            .filter_map(Value::as_str)
        {
            pinned.insert(img.to_owned());
        }
        pinned.remove("");
        let image = spec.get("image").and_then(Value::as_str).unwrap_or("");
        if !pinned.contains(image) {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "worker.runs_only_image_worker_s",
                json!({"slug": slug}),
            ));
        }
        if !matches!(
            network_mode.filter(|m| !m.is_empty()).unwrap_or("bridge"),
            "bridge" | "default"
        ) {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "worker.runs_only_fenced_bridge",
                json!({"slug": slug}),
            ));
        }
    }
    let proxy_binds = state
        .docker_proxied
        .then(|| proxy_bind_mounts(&state.proxy_bind_mounts_env));
    let compose_dir_raw = state.compose_dir_env.trim();
    let compose_dir = if compose_dir_raw.starts_with('/') {
        host_path_key(compose_dir_raw)
    } else {
        String::new()
    };
    let compose_dir_real = if compose_dir_raw.starts_with('/') {
        host_path_key(&realpath(compose_dir_raw))
    } else {
        String::new()
    };
    let allowed_volume_roots = parse_allowed_volume_roots(&format!(
        "{}:{}",
        state.allowed_volume_roots_env,
        state.proxy_bind_mounts_env.replace(',', ":")
    ));
    let paths_overlap = |a: &str, b: &str| -> bool {
        a == b
            || a.starts_with(&format!("{}/", b.trim_end_matches('/')))
            || b.starts_with(&format!("{}/", a.trim_end_matches('/')))
    };
    for source in volumes.into_iter().flat_map(|m| m.keys()) {
        if PROXY_VOLUMES.contains(&source.as_str()) {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "worker.volume_worker_s_docker_socket",
                json!({"source": source}),
            ));
        }
        if !source.starts_with('/') {
            continue;
        }
        let src_key = host_path_key(source);
        // Resolve links visible inside the worker container before allowed-root matching
        // so a symlink under an allowed root cannot alias CASHPILOT_COMPOSE_DIR.
        let real = realpath(source);
        let real_key = host_path_key(&real);
        if !compose_dir.is_empty()
            && (paths_overlap(&src_key, &compose_dir)
                || (!compose_dir_real.is_empty() && paths_overlap(&real_key, &compose_dir_real)))
        {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "worker.volume_reaches_compose_folder_no",
                json!({"source": source, "compose_dir_env": "CASHPILOT_COMPOSE_DIR"}),
            ));
        }
        if let Some(ref entries) = proxy_binds
            && let Some(why) = proxy_bind_refusal(source, entries)
        {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "worker.does_not_let_containers_bind",
                json!({"source": source, "why": why}),
            ));
        }
        if allowed_volume_roots.iter().any(|root| under(&real, root)) {
            continue;
        }
        if BLOCKED_VOLUME_ROOTS.iter().any(|root| under(&real, root)) {
            let key = if allowlist_refusal(source) {
                "worker.volume_mount_blocked"
            } else {
                "worker.volume_mount_blocked_allow"
            };
            return Err(refuse(
                StatusCode::FORBIDDEN,
                key,
                json!({"source": source}),
            ));
        }
    }
    if let Some(resources) = spec.get("resources").and_then(Value::as_object) {
        for field in ["mem_limit", "mem_reservation"] {
            if let Some(value) = resources.get(field).and_then(Value::as_str) {
                let digits = value.trim_end_matches(['b', 'k', 'm', 'g', 'B', 'K', 'M', 'G']);
                let unit_len = value.len() - digits.len();
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || unit_len > 1
                {
                    return Err(refuse(
                        StatusCode::BAD_REQUEST,
                        "worker.invalid_expected_size_like_768m",
                        json!({"field": field, "value": value}),
                    ));
                }
            }
        }
        if let Some(v) = resources.get("oom_score_adj").filter(|v| !v.is_null()) {
            let oom = coerce_int(v, "oom_score_adj")?;
            if !(-1000..=1000).contains(&oom) {
                return Err(refuse(
                    StatusCode::BAD_REQUEST,
                    "worker.invalid_oom_score_adj_must",
                    json!({"oom_score_adj": oom}),
                ));
            }
        }
        if let Some(v) = resources.get("cpu_shares").filter(|v| !v.is_null()) {
            let shares = coerce_int(v, "cpu_shares")?;
            if !(2..=262_144).contains(&shares) {
                return Err(refuse(
                    StatusCode::BAD_REQUEST,
                    "worker.invalid_cpu_shares_must_between",
                    json!({"cpu_shares": shares}),
                ));
            }
        }
    }
    Ok(())
}

/// `worker_api._own_copy_volumes`: copy N of a `volume_per_copy` service mounts exactly its own.
fn own_copy_spec(
    state: &WorkerState,
    slug: &str,
    volumes: Option<&Map<String, Value>>,
    instance: i64,
) -> bool {
    if !guards::volume_per_copy(state, slug) {
        return false;
    }
    let want: BTreeMap<String, String> = guards::catalog_volumes(state, slug)
        .into_iter()
        .map(|(source, target)| {
            (
                guards::copy_volume_name(&source, instance),
                target.trim_end_matches('/').to_owned(),
            )
        })
        .collect();
    let got: BTreeMap<String, String> = volumes
        .into_iter()
        .flatten()
        .map(|(src, bind)| {
            let target = bind
                .get("bind")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim_end_matches('/')
                .to_owned();
            (src.clone(), target)
        })
        .collect();
    got == want
}

/// `POST /api/containers/{slug}/deploy[-checked]`: delegates to `crate::deploy::handle_deploy`.
pub async fn deploy(state: Arc<WorkerState>, slug: String, body: Bytes) -> Response {
    crate::deploy::handle_deploy(state, slug, body, false).await
}

#[cfg(test)]
mod rfc3339_nit_tests {
    use super::rfc3339_epoch_nanos;

    #[test]
    fn parses_short_and_second_offsets_and_rejects_impossible_month() {
        let base = rfc3339_epoch_nanos("2026-01-01T00:00:00Z")
            .unwrap()
            .unwrap();
        assert_eq!(
            rfc3339_epoch_nanos("2026-01-01T00:00:00+00"),
            Some(Ok(base))
        );
        assert_eq!(
            rfc3339_epoch_nanos("2026-01-01T00:00:00+00:00:00"),
            Some(Ok(base))
        );
        assert!(
            matches!(rfc3339_epoch_nanos("2026-13-01T00:00:00Z"), Some(Err(()))),
            "impossible month must return Err so caller keeps raw value"
        );
    }

    #[tokio::test]
    async fn restart_only_if_running_refuses_stopped_container_and_allows_running_or_manual() {
        use axum::{
            Json, Router,
            extract::State,
            http::StatusCode,
            routing::{get, post},
        };
        use std::collections::HashMap;
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        let container_state = Arc::new(Mutex::new("exited".to_owned()));
        let restart_calls = Arc::new(AtomicUsize::new(0));
        let st_bg = container_state.clone();
        let rc_bg = restart_calls.clone();

        let fake_docker = Router::new()
            .route(
                "/containers/cashpilot-proxybase/json",
                get(
                    |State((st, _)): State<(Arc<Mutex<String>>, Arc<AtomicUsize>)>| async move {
                        let status = st.lock().unwrap().clone();
                        Json(serde_json::json!({
                            "Id": "cid-pb-1",
                            "Name": "/cashpilot-proxybase",
                            "State": { "Status": status },
                            "Config": {
                                "Labels": {
                                    "cashpilot.managed": "true",
                                    "cashpilot.service": "proxybase",
                                    "cashpilot.instance": "1"
                                }
                            },
                            "HostConfig": { "NetworkMode": "bridge" }
                        }))
                    },
                ),
            )
            .route(
                "/containers/cid-pb-1/restart",
                post(
                    |State((_, rc)): State<(Arc<Mutex<String>>, Arc<AtomicUsize>)>| async move {
                        rc.fetch_add(1, Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .with_state((st_bg, rc_bg));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, fake_docker).await.unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let endpoint =
            cashpilot_worker_runtime::DockerEndpoint::parse(&format!("http://{addr}")).unwrap();
        let docker = cashpilot_worker_runtime::DockerClient::new(endpoint);
        let mut st = crate::state::WorkerState::new(
            crate::WorkerAuthConfig {
                worker_key: None,
                fleet_key: None,
                key_pending: false,
                worker_name: "box-test".to_owned(),
                worker_url: "http://127.0.0.1:8081".to_owned(),
            },
            docker,
        );
        st.data_dir = dir.path().to_path_buf();
        let state = Arc::new(st);

        // 1. Stopped container + only_if_running=1 -> 409, no docker restart.
        let mut auto_params = HashMap::new();
        auto_params.insert("only_if_running".to_owned(), "1".to_owned());
        let resp_stopped =
            super::restart(state.clone(), "proxybase".to_owned(), auto_params.clone()).await;
        assert_eq!(resp_stopped.status(), StatusCode::CONFLICT);
        assert_eq!(restart_calls.load(Ordering::SeqCst), 0);

        // 2. Running container + only_if_running=1 -> 200, docker restarted.
        *container_state.lock().unwrap() = "running".to_owned();
        let resp_running = super::restart(state.clone(), "proxybase".to_owned(), auto_params).await;
        assert_eq!(resp_running.status(), StatusCode::OK);
        assert_eq!(restart_calls.load(Ordering::SeqCst), 1);

        // 3. Stopped container WITHOUT only_if_running (manual Restart) -> 200, docker restarted.
        *container_state.lock().unwrap() = "exited".to_owned();
        let resp_manual = super::restart(state, "proxybase".to_owned(), HashMap::new()).await;
        assert_eq!(resp_manual.status(), StatusCode::OK);
        assert_eq!(restart_calls.load(Ordering::SeqCst), 2);
    }
}
