//! The checks 3.x runs around every Docker call of the 8081 routes, ported from
//! `app/orchestrator.py`, `app/route_gate.py` and `app/constants.py`:
//!
//! - `_find_container`: a container is a service's copy only when it carries
//!   `cashpilot.managed=true`, is not a proxied copy or a tunnel, and is the copy asked for.
//!   The platform's own `cashpilot-worker`, `cashpilot-ui` and `cashpilot-socket-proxy`
//!   never qualify (CashPilot-o4uw).
//! - `is_proxied` / `is_tunnel_sidecar`, read from the labels 3.x writes (`cashpilot.proxy`,
//!   `cashpilot.role=tunnel`), so a box upgraded from 3.x is read as 3.x reads it.
//! - the per-slug work registry (`_claim_slug`), the route lock (`route_gate.deploying`)
//!   and the fence-gated lock (`GATED_DEPLOY_LOCK`);
//! - `_refuse_mid_restore`, `route_gate.check` and the catalog's stop timeout.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io,
    path::Path,
    sync::Arc,
    time::Duration,
};

use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use cashpilot_worker_runtime::{DockerError, MANAGED_LABEL};
use serde_json::{Map, Value, json};

use crate::{i18n::t, read_routes::container_name, state::WorkerState};

pub const LABEL_SERVICE: &str = "cashpilot.service";
pub const LABEL_INSTANCE: &str = "cashpilot.instance";
pub const LABEL_VERSION: &str = "cashpilot.version";
/// The proxy a proxied copy and its tunnel belong to (`app/constants.py:LABEL_PROXY`).
pub const LABEL_PROXY: &str = "cashpilot.proxy";
pub const LABEL_ROLE: &str = "cashpilot.role";
pub const ROLE_TUNNEL: &str = "tunnel";
pub const LABEL_RESTORE: &str = "cashpilot.restore";
pub const CONTAINER_PREFIX: &str = "cashpilot-";
pub const TUNNEL_PREFIX: &str = "cashpilot-tunnel-";
pub const RESTORE_HELPER_SUFFIX: &str = ".restore";
pub const SECRET_DIR: &str = "/run/cashpilot-secret";
pub const SECRET_VOLUME_PREFIX: &str = "cashpilot-secret-";
/// `orchestrator.PROXY_VOLUMES`: the volumes that hold the worker's own Docker socket.
pub const PROXY_VOLUMES: [&str; 2] = ["cashpilot-docker-api-owned", "cashpilot-docker-api"];
/// `constants.START_SETTLE_SECONDS`.
pub const START_SETTLE_SECONDS: u64 = 120;
/// `orchestrator._IMAGE_UPDATE_SETTLE_SECONDS`.
const IMAGE_UPDATE_SETTLE_SECONDS: u64 = 120;

/// The labels of a container, from the list API (`Labels`) or from inspect (`Config.Labels`).
pub fn labels(c: &Value) -> Option<&Map<String, Value>> {
    c.get("Labels")
        .and_then(Value::as_object)
        .or_else(|| c.pointer("/Config/Labels").and_then(Value::as_object))
}

pub fn label<'a>(c: &'a Value, key: &str) -> Option<&'a str> {
    labels(c).and_then(|m| m.get(key)).and_then(Value::as_str)
}

/// A container's name without Docker's leading slash, from inspect (`Name`) or list (`Names`).
pub fn name_of(c: &Value) -> String {
    c.get("Name")
        .and_then(Value::as_str)
        .or_else(|| {
            c.get("Names")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
        })
        .unwrap_or("")
        .trim_start_matches('/')
        .to_owned()
}

/// `orchestrator._network_mode`.
pub fn network_mode(c: &Value) -> &str {
    c.pointer("/HostConfig/NetworkMode")
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// `orchestrator._instance_of`: which copy a container is; 1 when unlabelled.
pub fn instance_of(c: &Value) -> i64 {
    label(c, LABEL_INSTANCE)
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(1)
        .max(1)
}

/// The container's Docker id.
pub fn id_of(c: &Value) -> &str {
    c.get("Id").and_then(Value::as_str).unwrap_or("")
}

/// The container's state word (`running`, `exited`, ...) from a list or an inspect record.
pub fn status_of(c: &Value) -> &str {
    match c.get("State") {
        Some(Value::String(s)) => s,
        Some(state) => state.get("Status").and_then(Value::as_str).unwrap_or(""),
        None => "",
    }
}

pub fn is_managed(c: &Value) -> bool {
    label(c, MANAGED_LABEL) == Some("true")
}

/// `orchestrator.is_tunnel_sidecar`: labelled a tunnel, named as one, never made by deploy_raw.
pub fn is_tunnel_sidecar(c: &Value) -> bool {
    let Some(map) = labels(c) else {
        return false;
    };
    if map.get(LABEL_ROLE).and_then(Value::as_str) != Some(ROLE_TUNNEL)
        || map.contains_key(LABEL_VERSION)
    {
        return false;
    }
    name_of(c).starts_with(TUNNEL_PREFIX)
}

/// `orchestrator.is_proxied`: a proxied copy (it joins another container's namespace and
/// carries `cashpilot.proxy`) or a tunnel sidecar.
pub fn is_proxied(c: &Value) -> bool {
    if labels(c).is_none() {
        return false;
    }
    if is_tunnel_sidecar(c) {
        return true;
    }
    label(c, LABEL_PROXY).is_some_and(|p| !p.is_empty())
        && network_mode(c).starts_with("container:")
}

/// Docker filters select candidates, not authority to mutate them. A list
/// uses Labels and an inspect uses Config.Labels. Reject conflicting views.
pub(crate) fn service_copy(c: &Value, slug: &str) -> bool {
    if let (Some(listed), Some(inspected)) = (c.get("Labels"), c.pointer("/Config/Labels"))
        && listed != inspected
    {
        return false;
    }
    is_managed(c) && label(c, LABEL_SERVICE) == Some(slug) && !is_proxied(c)
}

/// A fresh inspect must still describe the exact copy selected by the list.
pub(crate) fn same_copy(c: &Value, slug: &str, instance: i64, id: &str) -> bool {
    c["Id"] == id && service_copy(c, slug) && instance_of(c) == instance
}

/// The name a lookup failure reports, as `ContainerNotFoundError` words it.
pub fn not_found_text(slug: &str, instance: i64) -> String {
    if instance <= 1 {
        t(
            "err.orchestrator.container_not_found",
            json!({"slug": slug}),
        )
    } else {
        t(
            "err.orchestrator.instance_not_found",
            json!({"instance": instance, "slug": slug}),
        )
    }
}

/// Why `find_container` found nothing.
#[derive(Debug)]
pub enum Lookup {
    /// `ContainerNotFoundError`, with its 3.x text.
    Missing(String),
    Docker(DockerError),
}

/// `orchestrator._find_container`: the managed container that is copy `instance` of `slug`,
/// as inspected by Docker. A name hit without `cashpilot.managed=true`, a proxied copy, a
/// tunnel or another copy is treated exactly like no container: the label lookup decides.
pub async fn find_container(
    state: &WorkerState,
    slug: &str,
    instance: i64,
) -> Result<Value, Lookup> {
    let name = container_name(slug, instance);
    let direct = state.docker.inspect_container(&name).await;
    state.record_docker_result(&direct);
    match direct {
        Ok(c) if service_copy(&c, slug) && instance_of(&c) == instance => {
            return Ok(c);
        }
        Ok(_) | Err(DockerError::NotFound(_)) => {}
        Err(err) => return Err(Lookup::Docker(err)),
    }
    let filters = json!({
        "label": [format!("{LABEL_SERVICE}={slug}"), format!("{MANAGED_LABEL}=true")]
    });
    let listed = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    state.record_docker_result(&listed);
    let listed = listed.map_err(Lookup::Docker)?;
    for c in listed {
        if !service_copy(&c, slug) || instance_of(&c) != instance {
            continue;
        }
        let Some(id) = c.get("Id").and_then(Value::as_str) else {
            continue;
        };
        let full = state.docker.inspect_container(id).await;
        state.record_docker_result(&full);
        match full {
            Ok(found) if same_copy(&found, slug, instance, id) => return Ok(found),
            Ok(_) | Err(DockerError::NotFound(_)) => continue,
            Err(err) => return Err(Lookup::Docker(err)),
        }
    }
    Err(Lookup::Missing(not_found_text(slug, instance)))
}

/// 3.x answers a `ValueError` (`ContainerNotFoundError`) with 404 and its text.
pub fn detail(status: StatusCode, detail: impl Into<Value>) -> Response {
    (status, Json(json!({"detail": detail.into()}))).into_response()
}

/// `orchestrator._docker_unreachable_text`.
pub fn docker_unreachable_text(state: &WorkerState) -> String {
    if state.docker_proxied {
        "The Docker socket proxy is not answering. Check that the cashpilot-socket-proxy container \
         is running (docker compose ps) and read its log (docker logs cashpilot-socket-proxy). If \
         the log says the upstream Docker socket is unreachable, Docker replaced its socket (a \
         Docker update does this): docker restart cashpilot-socket-proxy."
            .to_owned()
    } else {
        "Docker socket not available. Mount /var/run/docker.sock to enable container management. \
         If it is mounted, Docker may have replaced it (a Docker update does this): restart this \
         worker."
            .to_owned()
    }
}

/// A Docker failure on a 3.x route: an unreachable daemon is `_get_client`'s RuntimeError
/// (503 with the fixed text); any error Docker itself answered is unhandled in those routes,
/// so FastAPI answers 500 "Internal Server Error".
pub fn docker_failure(state: &WorkerState, err: DockerError) -> Response {
    match err {
        DockerError::Connect(_)
        | DockerError::Timeout
        | DockerError::Protocol(_)
        | DockerError::InvalidEndpoint(_) => detail(
            StatusCode::SERVICE_UNAVAILABLE,
            docker_unreachable_text(state),
        ),
        DockerError::NotFound(_)
        | DockerError::Api { .. }
        | DockerError::ResponseTooLarge { .. } => internal_server_error(),
    }
}

pub fn internal_server_error() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "Internal Server Error",
    )
        .into_response()
}

pub fn lookup_failure(state: &WorkerState, err: Lookup) -> Response {
    match err {
        Lookup::Missing(text) => detail(StatusCode::NOT_FOUND, text),
        Lookup::Docker(err) => docker_failure(state, err),
    }
}

/// A route, or a branch of one, whose 3.x behaviour this worker cannot carry out yet.
/// It refuses before any Docker side effect, so nothing reads as done that was not done.
/// Each use has a CARRIED row in `rust/PLAN.md`.
pub fn not_ported(message: impl Into<String>) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "detail": {
                "error": "not_implemented_in_rust_yet",
                "message": message.into(),
            }
        })),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Catalog
// ---------------------------------------------------------------------------

/// The `docker:` section this worker's own catalog gives `slug`, if the slug is known.
pub fn docker_conf<'a>(state: &'a WorkerState, slug: &str) -> Option<&'a Value> {
    state
        .catalog
        .get(slug)
        .map(|svc| svc.data().get("docker").unwrap_or(&Value::Null))
}

pub fn service_data<'a>(state: &'a WorkerState, slug: &str) -> Option<&'a Value> {
    state.catalog.get(slug).map(|svc| svc.data())
}

/// `orchestrator.service_name`.
pub fn service_name(state: &WorkerState, slug: &str) -> String {
    service_data(state, slug)
        .and_then(|d| d.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(slug)
        .to_owned()
}

/// `orchestrator._get_stop_timeout`: the catalog's `stop_timeout`, or 30 s.
pub fn stop_timeout(state: &WorkerState, slug: &str) -> u64 {
    let Some(raw) = docker_conf(state, slug).and_then(|d| d.get("stop_timeout")) else {
        return 30;
    };
    let parsed = match raw {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        Value::Bool(b) => Some(i64::from(*b)),
        _ => None,
    };
    match parsed {
        Some(v) if v > 0 => v as u64,
        _ => 30,
    }
}

/// `orchestrator._stop_wait_seconds`.
pub fn stop_wait(state: &WorkerState, slug: &str) -> Duration {
    Duration::from_secs(
        60 + 2 * stop_timeout(state, slug) + START_SETTLE_SECONDS + IMAGE_UPDATE_SETTLE_SECONDS,
    )
}

/// `orchestrator.fence_gated`.
pub fn fence_gated(state: &WorkerState, slug: &str) -> bool {
    docker_conf(state, slug)
        .and_then(|d| d.get("fence_gated"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// `orchestrator.predates_fence`: a fence-gated node from 2.0.6 or earlier, on the host's network.
pub fn predates_fence(c: &Value) -> bool {
    network_mode(c) == "host"
}

/// `orchestrator._gated_container`.
pub fn gated_container(state: &WorkerState, slug: &str, c: &Value) -> bool {
    fence_gated(state, slug) && !predates_fence(c)
}

/// `catalog.critical_volume_targets`: `{target: holds}`, or None for a slug the catalog lacks.
pub fn critical_volume_targets(
    state: &WorkerState,
    slug: &str,
) -> Option<BTreeMap<String, String>> {
    let docker = docker_conf(state, slug)?;
    let mut out = BTreeMap::new();
    for entry in docker
        .get("critical_volumes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let Some(target) = obj.get("target").filter(|v| truthy(v)) else {
            continue;
        };
        let holds = obj
            .get("holds")
            .filter(|v| truthy(v))
            .map(py_str)
            .unwrap_or_else(|| "Irreplaceable service state.".to_owned());
        out.insert(py_str(target), holds);
    }
    Some(out)
}

/// `catalog.volume_per_copy` (the bundled catalog was validated when it was built).
pub fn volume_per_copy(state: &WorkerState, slug: &str) -> bool {
    docker_conf(state, slug)
        .and_then(|d| d.get("volume_per_copy"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// `catalog.copy_volume_name`.
pub fn copy_volume_name(source: &str, instance: i64) -> String {
    if instance <= 1 {
        source.to_owned()
    } else {
        format!("{source}-{instance}")
    }
}

/// The catalog's `docker.volumes` mappings as `(source, target)`.
pub fn catalog_volumes(state: &WorkerState, slug: &str) -> Vec<(String, String)> {
    docker_conf(state, slug)
        .and_then(|d| d.get("volumes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let raw = py_str(m);
            let mut parts = raw.split(':');
            let source = parts.next()?.to_owned();
            let target = parts.next().unwrap_or("").to_owned();
            Some((source, target))
        })
        .collect()
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
    }
}

/// Python's `str(value)` for the scalar shapes a catalog YAML holds.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Null => "None".to_owned(),
        other => other.to_string(),
    }
}

/// Python's `repr(str)`: single quotes unless the text holds one and no double quote.
pub fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

// ---------------------------------------------------------------------------
// Per-slug work and locks
// ---------------------------------------------------------------------------

/// `orchestrator._deploying`, `_removing`, `_operating`, and `_restoring`: how many calls
/// of each kind hold a slug.
#[derive(Default)]
pub struct SlugWork {
    pub deploying: HashMap<String, usize>,
    pub removing: HashMap<String, usize>,
    pub operating: HashMap<String, usize>,
    pub restoring: BTreeSet<String>,
}

#[derive(Clone, Copy)]
pub enum Work {
    Deploying,
    Removing,
    Operating,
}

fn registry(work: &mut SlugWork, kind: Work) -> &mut HashMap<String, usize> {
    match kind {
        Work::Deploying => &mut work.deploying,
        Work::Removing => &mut work.removing,
        Work::Operating => &mut work.operating,
    }
}

/// Releases one claim of a slug when dropped (`_release_slug`).
pub struct SlugClaim {
    state: Arc<WorkerState>,
    slug: String,
    kind: Work,
}

impl Drop for SlugClaim {
    fn drop(&mut self) {
        let mut work = self
            .state
            .slug_work
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let reg = registry(&mut work, self.kind);
        if let Some(n) = reg.get_mut(&self.slug) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                reg.remove(&self.slug);
            }
        }
    }
}

/// Releases a `_restoring` claim for a slug when dropped.
pub struct RestoreClaim {
    state: Arc<WorkerState>,
    slug: String,
}

impl Drop for RestoreClaim {
    fn drop(&mut self) {
        let mut work = self
            .state
            .slug_work
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        work.restoring.remove(&self.slug);
    }
}

/// Whether a restore of `slug` is currently running in this process.
pub fn is_restoring(state: &WorkerState, slug: &str) -> bool {
    state
        .slug_work
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .restoring
        .contains(slug)
}

/// Snapshot of slugs currently running a restore in this process.
pub fn restoring_slugs(state: &WorkerState) -> BTreeSet<String> {
    state
        .slug_work
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .restoring
        .clone()
}

/// `restore_state`'s slug claim: 409 while a deploy, removal, start, restart, or backup runs.
pub fn claim_restore(state: &Arc<WorkerState>, slug: &str) -> Result<RestoreClaim, String> {
    let mut work = state.slug_work.lock().unwrap_or_else(|e| e.into_inner());
    if work.deploying.get(slug).copied().unwrap_or(0) > 0 {
        return Err(t(
            "err.orchestrator.nothing_restored_deploy_running_box",
            json!({"slug": slug}),
        ));
    }
    if work.removing.get(slug).copied().unwrap_or(0) > 0 {
        return Err(t(
            "err.orchestrator.nothing_restored_removal_running_box",
            json!({"slug": slug}),
        ));
    }
    if work.operating.get(slug).copied().unwrap_or(0) > 0 {
        return Err(t(
            "err.orchestrator.nothing_restored_start_restart_backup",
            json!({"slug": slug}),
        ));
    }
    work.restoring.insert(slug.to_owned());
    Ok(RestoreClaim {
        state: state.clone(),
        slug: slug.to_owned(),
    })
}

/// `orchestrator._claim_slug` for a start, a restart (action "start") or a deploy
/// (action "deploy"): 409 while a restore or a removal of the slug runs.
pub fn claim_slug(
    state: &Arc<WorkerState>,
    slug: &str,
    kind: Work,
    action: &str,
) -> Result<SlugClaim, Response> {
    let mut work = state.slug_work.lock().unwrap_or_else(|e| e.into_inner());
    if work.restoring.contains(slug) {
        return Err(detail(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.restore_running_box_try_again",
                json!({"slug": slug, "action": action}),
            ),
        ));
    }
    if work.removing.get(slug).copied().unwrap_or(0) > 0 {
        return Err(detail(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.removal_running_box_try_again",
                json!({"slug": slug, "action": action}),
            ),
        ));
    }
    *registry(&mut work, kind)
        .entry(slug.to_owned())
        .or_insert(0) += 1;
    Ok(SlugClaim {
        state: state.clone(),
        slug: slug.to_owned(),
        kind,
    })
}

/// `remove_service`'s claim: 409 while a restore, deploy, start, restart or backup of the slug runs.
pub fn claim_removal(state: &Arc<WorkerState>, slug: &str) -> Result<SlugClaim, Response> {
    let mut work = state.slug_work.lock().unwrap_or_else(|e| e.into_inner());
    if work.restoring.contains(slug) {
        return Err(detail(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.restore_running_box_nothing_removed",
                json!({"slug": slug}),
            ),
        ));
    }
    if work.deploying.get(slug).copied().unwrap_or(0) > 0 {
        return Err(detail(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.deploy_running_box_nothing_removed",
                json!({"slug": slug}),
            ),
        ));
    }
    if work.operating.get(slug).copied().unwrap_or(0) > 0 {
        return Err(detail(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.start_restart_backup_running_box",
                json!({"slug": slug}),
            ),
        ));
    }
    *work.removing.entry(slug.to_owned()).or_insert(0) += 1;
    Ok(SlugClaim {
        state: state.clone(),
        slug: slug.to_owned(),
        kind: Work::Removing,
    })
}

/// `route_gate.deploying(slug)`: the one lock on the route of `slug`.
pub fn route_lock(state: &WorkerState, slug: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = state.route_locks.lock().unwrap_or_else(|e| e.into_inner());
    locks
        .entry(slug.to_owned())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

// ---------------------------------------------------------------------------
// Restores that did not finish
// ---------------------------------------------------------------------------

/// `orchestrator._restore_marks_on_disk`: slug -> the volumes its restore writes.
/// No file is no mark; any other read error is an error.
pub fn restore_marks(data_dir: &Path) -> io::Result<BTreeMap<String, Vec<String>>> {
    let text = match std::fs::read(data_dir.join(".restore_unfinished")) {
        Ok(bytes) => String::from_utf8(bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(err),
    };
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if let Some(slug) = parts.next() {
            out.insert(slug.to_owned(), parts.map(ToOwned::to_owned).collect());
        }
    }
    Ok(out)
}

/// `orchestrator._mark_entries`: `name` or `name:nonce` -> `name -> Option<nonce>`.
pub fn mark_entries(entries: &[String]) -> BTreeMap<String, Option<String>> {
    let mut found: BTreeMap<String, Option<String>> = BTreeMap::new();
    for entry in entries {
        let (name, nonce) = match entry.split_once(':') {
            Some((n, nc)) if !nc.is_empty() => (n, Some(nc.to_owned())),
            Some((n, _)) => (n, None),
            None => (entry.as_str(), None),
        };
        let existing = found.get(name).cloned().flatten();
        found.insert(name.to_owned(), nonce.or(existing));
    }
    found
}

/// `orchestrator.restore_marks()`: slugs held by an unfinished restore (disk + unwritten).
pub fn restore_marks_set(state: &WorkerState) -> io::Result<BTreeSet<String>> {
    let _guard = state
        .restore_mark_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut names: BTreeSet<String> = restore_marks(&state.data_dir)?.into_keys().collect();
    let unwritten = state
        .restore_mark_unwritten
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (slug, &held) in unwritten.iter() {
        if held {
            names.insert(slug.clone());
        } else {
            names.remove(slug);
        }
    }
    Ok(names)
}

/// `orchestrator._restore_mark_nonces(slug)`: volumes recorded for `slug` with their nonces.
pub fn restore_mark_nonces(
    state: &WorkerState,
    slug: &str,
) -> io::Result<BTreeMap<String, Option<String>>> {
    let _guard = state
        .restore_mark_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let marks = restore_marks(&state.data_dir)?;
    Ok(marks
        .get(slug)
        .map(|entries| mark_entries(entries))
        .unwrap_or_default())
}

/// `orchestrator._mark_restore_unfinished(slug, held, volumes)`.
pub fn mark_restore_unfinished(
    state: &WorkerState,
    slug: &str,
    held: bool,
    volumes: &[String],
) -> bool {
    let _guard = state
        .restore_mark_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut marks = match restore_marks(&state.data_dir) {
        Ok(m) => m,
        Err(err) => {
            eprintln!(
                "WARN: Could not read the record of restores that did not finish, so it was left as it is: {err}"
            );
            return false;
        }
    };
    if held {
        let mut combined = marks.get(slug).cloned().unwrap_or_default();
        combined.extend(volumes.iter().cloned());
        let merged = mark_entries(&combined);
        let mut wanted: Vec<String> = merged
            .into_iter()
            .map(|(n, nonce)| match nonce {
                Some(nc) => format!("{n}:{nc}"),
                None => n,
            })
            .collect();
        wanted.sort();
        if marks.get(slug) == Some(&wanted) {
            state
                .restore_mark_unwritten
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(slug);
            return true;
        }
        marks.insert(slug.to_owned(), wanted);
    } else {
        if !marks.contains_key(slug) {
            state
                .restore_mark_unwritten
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(slug);
            return true;
        }
        marks.remove(slug);
    }
    let marker = state.data_dir.join(".restore_unfinished");
    let temp = state.data_dir.join(".restore_unfinished.tmp");
    let mut content = String::new();
    for (s, vols) in &marks {
        content.push_str(s);
        for v in vols {
            content.push(' ');
            content.push_str(v);
        }
        content.push('\n');
    }
    let write_res = (|| -> io::Result<()> {
        if let Some(parent) = marker.parent() {
            std::fs::create_dir_all(parent)?;
        }
        use std::io::Write as _;
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(content.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        std::fs::rename(&temp, &marker)?;
        Ok(())
    })();
    match write_res {
        Ok(()) => {
            state
                .restore_mark_unwritten
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(slug);
            true
        }
        Err(err) => {
            let mut unwritten = state
                .restore_mark_unwritten
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if held {
                unwritten.insert(slug.to_owned(), true);
            } else {
                unwritten.remove(slug);
            }
            eprintln!(
                "WARN: Could not record that a restore of {slug} {}: {err}",
                if held { "did not finish" } else { "ended" }
            );
            false
        }
    }
}

/// `orchestrator._failed_on_disk`: container names in `.fence_gated_failed`.
pub fn failed_on_disk(data_dir: &Path) -> io::Result<BTreeSet<String>> {
    let text = match std::fs::read(data_dir.join(".fence_gated_failed")) {
        Ok(bytes) => String::from_utf8(bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(err) => return Err(err),
    };
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

/// `orchestrator._mark_failed(name, failed)` for `.fence_gated_failed`.
pub fn mark_failed(data_dir: &Path, name: &str, failed: bool) -> bool {
    let Ok(mut names) = failed_on_disk(data_dir) else {
        return false;
    };
    if failed {
        names.insert(name.to_owned());
    } else {
        names.remove(name);
    }
    let path = data_dir.join(".fence_gated_failed");
    let content: String = names.iter().map(|n| format!("{n}\n")).collect();
    if let Some(parent) = path.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return false;
    }
    std::fs::write(&path, content).is_ok()
}

/// `orchestrator._mark_stopped(name, stopped)` for `.fence_gated_stopped`.
pub fn mark_stopped(data_dir: &Path, name: &str, stopped: bool) {
    let path = data_dir.join(".fence_gated_stopped");
    let mut names: BTreeSet<String> = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if stopped {
        names.insert(name.to_owned());
    } else {
        names.remove(name);
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let content: String = names.iter().map(|n| format!("{n}\n")).collect();
    let _ = std::fs::write(&path, content);
}

/// Clear a persisted node identity hold (`.fence_gated_identity/<safe_name>`).
pub fn clear_identity_hold(data_dir: &Path, name: &str) {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = data_dir.join(".fence_gated_identity").join(safe);
    let _ = std::fs::remove_file(path);
}

/// `orchestrator._restore_helper`: the helper a restore of `slug` left, if any.
pub async fn restore_helper(state: &WorkerState, slug: &str) -> Result<Option<Value>, DockerError> {
    let name = format!("{}{RESTORE_HELPER_SUFFIX}", container_name(slug, 1));
    let res = state.docker.inspect_container(&name).await;
    state.record_docker_result(&res);
    match res {
        Ok(c) if label(&c, LABEL_RESTORE) == Some("helper") => Ok(Some(c)),
        Ok(_) | Err(DockerError::NotFound(_)) => Ok(None),
        Err(err) => Err(err),
    }
}

/// `orchestrator._refuse_mid_restore`.
pub async fn refuse_mid_restore(
    state: &WorkerState,
    slug: &str,
    action: &str,
) -> Result<(), Response> {
    if is_restoring(state, slug) {
        return Err(detail(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.restore_running_box_not_try",
                json!({"slug": slug, "action": action}),
            ),
        ));
    }
    let marked = match restore_marks_set(state) {
        Ok(marks) => marks.contains(slug),
        Err(_) => {
            return Err(detail(
                StatusCode::SERVICE_UNAVAILABLE,
                t(
                    "err.orchestrator.worker_could_not_read_record",
                    json!({"slug": slug, "action": action}),
                ),
            ));
        }
    };
    let helper = if marked {
        None
    } else {
        restore_helper(state, slug)
            .await
            .map_err(|err| docker_failure(state, err))?
    };
    if marked || helper.is_some() {
        return Err(detail(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.restore_did_not_finish_data",
                json!({"slug": slug, "action": action}),
            ),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// route_gate.check
// ---------------------------------------------------------------------------

fn route_refused(error: &str, message: String) -> Response {
    detail(
        StatusCode::FORBIDDEN,
        json!({"error": error, "message": message}),
    )
}

/// `route_gate.routed()`: slug -> proxy id of every service routed on this box.
fn routed(data_dir: &Path) -> Result<BTreeMap<String, i64>, String> {
    let raw = match std::fs::read(data_dir.join(".routed")) {
        Ok(raw) => raw,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(err.to_string()),
    };
    let data: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let Some(obj) = data.as_object() else {
        return Err(format!(
            "{} is not a JSON object",
            data_dir.join(".routed").display()
        ));
    };
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        let id = match v {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        }
        .ok_or_else(|| format!("invalid proxy id for {k}"))?;
        out.insert(k.clone(), id);
    }
    Ok(out)
}

/// `route_gate.check`: refuse an earner that would run from this box's own IP when it must not
/// (403 `{"error", "message"}`, as every 3.x route answers `RouteRefused`).
pub async fn route_check(
    state: &WorkerState,
    slug: &str,
    network_mode: &str,
    leave_route: bool,
) -> Result<(), Response> {
    if let Some(target) = network_mode.strip_prefix("container:") {
        let res = state.docker.inspect_container(target).await;
        state.record_docker_result(&res);
        let ok = res.as_ref().is_ok_and(|tunnel| {
            is_managed(tunnel)
                && label(tunnel, LABEL_ROLE) == Some(ROLE_TUNNEL)
                && labels(tunnel).is_some_and(|m| !m.contains_key(LABEL_VERSION))
        });
        if !ok {
            return Err(route_refused(
                "route_not_tunnel",
                t("err.route_gate.not_tunnel", json!({"slug": slug})),
            ));
        }
        return Ok(());
    }
    if state.proxied_only {
        return Err(route_refused(
            "proxied_only",
            t(
                "err.route_gate.proxied_only",
                json!({"env": "CASHPILOT_PROXIED_ONLY", "slug": slug}),
            ),
        ));
    }
    if leave_route {
        return Ok(());
    }
    match routed(&state.data_dir) {
        Err(exc) => Err(route_refused(
            "route_unknown",
            t("err.route_gate.unknown", json!({"exc": exc, "slug": slug})),
        )),
        Ok(lock) if lock.contains_key(slug) => Err(route_refused(
            "route_locked",
            t("err.route_gate.locked", json!({"slug": slug})),
        )),
        Ok(_) => Ok(()),
    }
}

/// `route_gate.release`: forget the route of `slug` after a confirmed direct deploy.
/// Best effort: a mark that stays only means the next switch to direct asks for the password again.
pub fn route_release(data_dir: &Path, slug: &str) {
    let Ok(mut lock) = routed(data_dir) else {
        return;
    };
    if lock.remove(slug).is_none() {
        return;
    }
    let Ok(bytes) = serde_json::to_vec(&lock) else {
        return;
    };
    let path = data_dir.join(".routed");
    let tmp = data_dir.join(".routed.tmp");
    if let Ok(mut file) = std::fs::File::create(&tmp) {
        use std::io::Write;
        if file.write_all(&bytes).is_ok() && file.sync_all().is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

// ---------------------------------------------------------------------------
// Fence-gated services
// ---------------------------------------------------------------------------

/// `orchestrator._mark_stopped`: record or clear an owner's Stop of a fence-gated container.
pub fn mark_stopped(data_dir: &Path, name: &str, stopped: bool) -> io::Result<()> {
    let path = data_dir.join(".fence_gated_stopped");
    let mut names: std::collections::BTreeSet<String> = std::fs::read_to_string(&path)
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if names.contains(name) == stopped {
        return Ok(());
    }
    if stopped {
        names.insert(name.to_owned());
    } else {
        names.remove(name);
    }
    let body: String = names.iter().map(|n| format!("{n}\n")).collect();
    std::fs::write(&path, body)
}

/// `_require_startable` for a fence-gated container. 3.x starts one only once its LAN fence
/// reads complete (`lan_fence.fence_problem`); this worker cannot read the fence table yet
/// (rust/PLAN.md, CARRIED `lan_fence`), so it never confirms it and refuses, as 3.x refuses
/// a fence it cannot read. `ContainerNetworkError` is a plain RuntimeError, so the start and
/// restart routes answer it with 503.
pub fn fence_unconfirmed(slug: &str) -> Response {
    let problem = t(
        "reason.fence.unread",
        json!({"error": "this worker cannot read its LAN fence table yet"}),
    );
    detail(
        StatusCode::SERVICE_UNAVAILABLE,
        t(
            "err.orchestrator.not_started",
            json!({"slug": slug, "problem": problem}),
        ),
    )
}
