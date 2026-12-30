//! `POST /api/update/self`: scoped Docker Compose self-update helper
//! (`app/orchestrator.py:5753-6658`, `app/worker_api.py:4132-4154`).
//!
//! Deliberately parameterless: the compose project location and service names come
//! from the worker's own container labels (and co-located `cashpilot-ui` when in
//! the same Compose project), the helper image is pinned by tag and digest, and the
//! command is fixed. Before anything is pulled or recreated, a socketless
//! `docker compose config` preflight resolves the compose file and checks socket
//! proxy compatibility, published port drift, and in-flight proxied changes.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write as _,
    sync::Arc,
    time::Duration,
};

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cashpilot_socket_policy::{ALLOWED_CAPABILITIES, ALLOWED_RUNTIMES, default_allowed_devices};
use cashpilot_worker_runtime::{DockerError, PROXY_SOCKET_DIR};
use serde_json::{Map, Value, json};

use crate::{
    deploy::{outcome_unknown, proxy_refusal, redact_urls},
    guards::{self, DOWNGRADE_LABEL, UPDATER_NAME, detail},
    i18n::t,
    proxy_tunnel::{
        markers::{MOVE_MARKER, PROMOTION_MARKER},
        tunnel_mgr::{downgrade_started, hold_changes_for_downgrade},
    },
    read_routes::upgrade_locked,
    state::WorkerState,
};

/// Pinned helper image (ships the compose plugin, verified v2.33.0). Never `:latest`.
pub const UPDATER_IMAGE: &str =
    "docker:27.5.1-cli@sha256:851f91d241214e7c6db86513b270d58776379aacc5eb9c4a87e5b47115e3065c";

/// Where the socketless preflight writes the resolved compose JSON inside its container.
pub const PREFLIGHT_OUT: &str = "/tmp/cashpilot-compose-config.json";

/// Label on preflight containers so interrupted checks can be found and removed.
const PREFLIGHT_LABEL_KEY: &str = "cashpilot.updater";
const PREFLIGHT_LABEL_VALUE: &str = "check";
const PREFLIGHT_LABEL_FILTER: &str = "cashpilot.updater=check";

/// Default seconds the socketless `docker compose config` preflight may take.
pub const DEFAULT_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(60);

const MANUAL_UPDATE: &str = "docker compose pull && docker compose up -d";
const UPGRADE_MODE_ENV: &str = "CASHPILOT_UPGRADE_MODE";
const COMPOSE_DIR_ENV: &str = "CASHPILOT_COMPOSE_DIR";
const BIND_MOUNTS_ENV: &str = "CASHPILOT_PROXY_BIND_MOUNTS";
const PROXY_VOLUME: &str = "cashpilot-docker-api-owned";

/// The newest release whose worker cannot read the records of a half-done copy
/// move or tunnel promotion (`orchestrator.LAST_RELEASE_WITHOUT_CHANGE_RECORDS`).
const LAST_RELEASE_WITHOUT_CHANGE_RECORDS: &[u32] = &[3, 4, 0];

/// Upper bound when copying `/tmp/cashpilot-compose-config.json` out of the preflight container.
const MAX_PREFLIGHT_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;

/// Where the helper's `docker` command looks for the socket.
const DOCKER_SOCKET: &str = "/var/run/docker.sock";

#[derive(Debug, PartialEq, Eq)]
pub struct SelfUpdateResult {
    pub updater_id: String,
    pub working_dir: String,
    pub services: Vec<String>,
}

#[derive(Debug)]
pub enum SelfUpdateError {
    /// Structured 409 refusal (`SelfUpdateUnavailable`).
    Unavailable(String),
    /// 503 daemon/helper outage (`RuntimeError`).
    Outage(String),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Binding {
    pub host_ip: String,
    pub published: String,
    pub target: u64,
    pub protocol: String,
}

#[derive(Debug, Default)]
struct ComposeProject {
    working_dir: String,
    config_files: String,
    project: String,
    env_files: String,
}

fn log_warn(msg: &str) {
    let _ = writeln!(std::io::stderr(), "WARNING: {}", redact_urls(msg));
}

fn log_info(msg: &str) {
    let _ = writeln!(std::io::stderr(), "INFO: {}", redact_urls(msg));
}

/// POSIX shell quoting matching Python's `shlex.quote`.
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_owned();
    }
    let safe = s.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-'
            )
    });
    if safe {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

/// The helper's fixed script, scoped to the named compose services (`_updater_script`).
pub fn updater_script(services: &[String]) -> String {
    let scoped = services
        .iter()
        .map(|s| shlex_quote(s))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "if ! w=$(docker compose config 2>&1 >/dev/null); then \
         echo \"refusing to update: docker compose rejected the configuration:\"; echo \"$w\"; exit 1; fi; \
         if [ -n \"$w\" ] && echo \"$w\" | grep -qi \"is not set\"; then \
         echo \"refusing to update: the compose file references variables that are not set here:\"; echo \"$w\"; exit 1; fi; \
         docker compose pull {scoped} && docker compose up -d --no-deps {scoped}"
    )
}

fn refuse_if_upgrade_locked(state: &WorkerState) -> Result<(), SelfUpdateError> {
    if upgrade_locked(state) {
        let value = state.upgrade_mode.as_deref().unwrap_or("").trim();
        if !value.eq_ignore_ascii_case("announce") {
            log_warn(&format!(
                "{UPGRADE_MODE_ENV}={value:?} is not announce or managed: refusing updates from the dashboard"
            ));
        }
        return Err(SelfUpdateError::Unavailable(t(
            "err.orchestrator.upgrade_locked",
            json!({"env": UPGRADE_MODE_ENV}),
        )));
    }
    Ok(())
}

fn norm_host_ip(ip: Option<&Value>) -> String {
    let raw = match ip {
        Some(Value::String(s)) => s.trim().trim_matches(['[', ']']),
        _ => "",
    };
    if raw.is_empty() {
        "0.0.0.0".to_owned()
    } else {
        raw.to_owned()
    }
}

fn norm_published(port: Option<&Value>) -> String {
    let raw = match port {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    if raw == "0" { String::new() } else { raw }
}

/// The bindings `docker compose config --format json` gives a service, or `None` when
/// the service is absent from the resolved file (`_published_from_config`).
pub fn published_from_config(cfg: &Value, service: &str) -> Option<BTreeSet<Binding>> {
    let svc = cfg
        .get("services")?
        .as_object()?
        .get(service)?
        .as_object()?;
    let mut out = BTreeSet::new();
    if let Some(ports) = svc.get("ports").and_then(Value::as_array) {
        for p in ports {
            let Some(obj) = p.as_object() else {
                continue;
            };
            let target = obj
                .get("target")
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
                })
                .unwrap_or(0);
            let protocol = obj
                .get("protocol")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("tcp")
                .to_ascii_lowercase();
            out.insert(Binding {
                host_ip: norm_host_ip(obj.get("host_ip")),
                published: norm_published(obj.get("published")),
                target,
                protocol,
            });
        }
    }
    Some(out)
}

/// The bindings a live container was created with (`_published_from_container`).
/// Reads `HostConfig.PortBindings`, not `NetworkSettings.Ports`.
pub fn published_from_container(attrs: &Value) -> BTreeSet<Binding> {
    let mut out = BTreeSet::new();
    let Some(bindings) = attrs
        .pointer("/HostConfig/PortBindings")
        .and_then(Value::as_object)
    else {
        return out;
    };
    for (key, hosts) in bindings {
        let (port_str, proto_raw) = match key.split_once('/') {
            Some((p, pr)) => (p, pr),
            None => (key.as_str(), ""),
        };
        let Ok(target) = port_str.parse::<u64>() else {
            continue;
        };
        let protocol = if proto_raw.is_empty() {
            "tcp".to_owned()
        } else {
            proto_raw.to_ascii_lowercase()
        };
        let list = hosts
            .as_array()
            .filter(|a| !a.is_empty())
            .cloned()
            .unwrap_or_else(|| vec![Value::Object(Map::new())]);
        for h in list {
            let obj = h.as_object();
            out.insert(Binding {
                host_ip: norm_host_ip(obj.and_then(|m| m.get("HostIp"))),
                published: norm_published(obj.and_then(|m| m.get("HostPort"))),
                target,
                protocol: protocol.clone(),
            });
        }
    }
    out
}

fn describe_bindings(bindings: &BTreeSet<Binding>) -> String {
    if bindings.is_empty() {
        return t("update.no_host_port", json!({}));
    }
    bindings
        .iter()
        .map(|b| {
            let host = if b.host_ip.contains(':') {
                format!("[{}]", b.host_ip)
            } else {
                b.host_ip.clone()
            };
            let pub_port = if b.published.is_empty() {
                "(random)"
            } else {
                b.published.as_str()
            };
            format!("{host}:{pub_port}->{}/{}", b.target, b.protocol)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// One line per service whose resolved ports differ from its live ones (`_port_drift`).
pub fn port_drift(pairs: &[(String, BTreeSet<Binding>)], cfg: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    for (service, live) in pairs {
        match published_from_config(cfg, service) {
            None => lines.push(t("update.drift.missing", json!({"service": service}))),
            Some(wanted) if &wanted != live => lines.push(t(
                "update.drift.ports",
                json!({
                    "service": service,
                    "live": describe_bindings(live),
                    "wanted": describe_bindings(&wanted),
                }),
            )),
            Some(_) => {}
        }
    }
    lines
}

/// No such container for this worker: absent, or refused by the socket proxy.
/// A server error (5xx) says nothing about the container, so it is not in here.
fn not_there(err: &DockerError) -> bool {
    match err {
        DockerError::NotFound(_) => true,
        DockerError::Api { status, .. } => *status < 500,
        _ => false,
    }
}

fn lookup_failed(state: &WorkerState, err: &DockerError) -> SelfUpdateError {
    log_warn(&format!("Self-update could not look up a container: {err}"));
    SelfUpdateError::Outage(match err {
        DockerError::Api { .. } => t(
            "err.orchestrator.docker_refused_start_update_helper",
            json!({}),
        ),
        _ => guards::docker_unreachable_text(state),
    })
}

async fn self_container(state: &WorkerState) -> Result<Option<Value>, SelfUpdateError> {
    for candidate in [state.hostname.as_str(), "cashpilot-worker"] {
        if candidate.is_empty() {
            continue;
        }
        let res = state.docker.inspect_container(candidate).await;
        state.record_docker_result(&res);
        match res {
            Ok(c) => return Ok(Some(c)),
            Err(err) if not_there(&err) => continue,
            Err(err) => return Err(lookup_failed(state, &err)),
        }
    }
    Ok(None)
}

fn compose_project(container: &Value) -> ComposeProject {
    let get = |key: &str| guards::label(container, key).unwrap_or_default().to_owned();
    ComposeProject {
        working_dir: get("com.docker.compose.project.working_dir"),
        config_files: get("com.docker.compose.project.config_files"),
        project: get("com.docker.compose.project"),
        env_files: get("com.docker.compose.project.environment_file"),
    }
}

fn bind_entries<'a>(raws: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut entries = Vec::new();
    for raw in raws {
        if raw.starts_with('/') && raw == raw.trim() {
            let trimmed = raw.trim_end_matches('/');
            entries.push(if trimmed.is_empty() {
                "/".to_owned()
            } else {
                trimmed.to_owned()
            });
        }
    }
    entries
}

fn proxy_bind_roots(state: &WorkerState) -> Vec<String> {
    bind_entries(
        std::iter::once(state.compose_dir_env.as_str())
            .chain(state.proxy_bind_mounts_env.split(',')),
    )
}

fn posix_dirname(path: &str) -> String {
    let stripped = path.trim_end_matches('/');
    if stripped.is_empty() {
        return if path.starts_with("//") && !path.starts_with("///") {
            "//".to_owned()
        } else if path.starts_with('/') {
            "/".to_owned()
        } else {
            String::new()
        };
    }
    match stripped.rfind('/') {
        None => String::new(),
        Some(0) => "/".to_owned(),
        Some(idx) => {
            let head = &stripped[..idx];
            if head.bytes().all(|b| b == b'/') {
                if head.len() == 2 {
                    "//".to_owned()
                } else {
                    "/".to_owned()
                }
            } else {
                head.trim_end_matches('/').to_owned()
            }
        }
    }
}

fn env_file_source(state: &WorkerState, path: &str) -> String {
    let roots = proxy_bind_roots(state);
    if roots.iter().any(|r| r == path) {
        return path.to_owned();
    }
    let mut folder = posix_dirname(path);
    while !folder.is_empty() && folder != "/" {
        if roots.iter().any(|r| r == &folder) {
            return folder;
        }
        let parent = posix_dirname(&folder);
        if parent == folder {
            break;
        }
        folder = parent;
    }
    posix_dirname(path)
}

fn check_proxy_binds(
    state: &WorkerState,
    working_dir: &str,
    env_sources: &[(String, String)],
) -> Result<(), SelfUpdateError> {
    let compose_dir = state.compose_dir_env.trim().trim_end_matches('/');
    if compose_dir != working_dir.trim_end_matches('/') {
        return Err(SelfUpdateError::Unavailable(t(
            "err.orchestrator.update_helper_needs_your_compose",
            json!({
                "working_dir": working_dir,
                "compose_dir_env": COMPOSE_DIR_ENV,
            }),
        )));
    }
    let roots = proxy_bind_roots(state);
    // The files themselves, not the folders they are in: the message asks for their full path.
    let outside: Vec<&str> = env_sources
        .iter()
        .filter(|(_, source)| !roots.contains(source))
        .map(|(file, _)| file.as_str())
        .collect();
    if !outside.is_empty() {
        return Err(SelfUpdateError::Unavailable(t(
            "err.orchestrator.install_reads_settings_outside_your",
            json!({
                "outside": outside.join(", "),
                "bind_mounts_env": BIND_MOUNTS_ENV,
                "manual_update": MANUAL_UPDATE,
            }),
        )));
    }
    Ok(())
}

fn proxy_volume(me: &Value) -> String {
    if let Some(mounts) = me.get("Mounts").and_then(Value::as_array) {
        for mount in mounts {
            if mount.get("Type").and_then(Value::as_str) == Some("volume")
                && mount.get("Destination").and_then(Value::as_str) == Some(PROXY_SOCKET_DIR)
                && let Some(name) = mount
                    .get("Name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                return name.to_owned();
            }
        }
    }
    PROXY_VOLUME.to_owned()
}

/// The host path of the Docker socket this worker uses, read from its own mounts, so
/// that the helper talks to the same Docker (a rootless Docker has its socket
/// elsewhere). With a `tcp://` address the worker uses no mount, and the daemon that
/// creates the helper resolves the path on its own host: the usual path is right.
fn docker_socket_source(me: &Value, docker_host: &str) -> String {
    fn canonical(path: &str) -> String {
        if path == "/run" || path.starts_with("/run/") {
            format!("/var{path}")
        } else {
            path.to_owned()
        }
    }
    let docker_host = docker_host.trim();
    if docker_host.contains("://") && !docker_host.starts_with("unix://") {
        return DOCKER_SOCKET.to_owned();
    }
    let socket = canonical(
        docker_host
            .strip_prefix("unix://")
            .filter(|p| p.starts_with('/'))
            .unwrap_or(DOCKER_SOCKET),
    );
    let mut mounts: Vec<(&str, &str)> = Vec::new();
    let list = |path: &str| me.pointer(path).and_then(Value::as_array);
    for bind in list("/HostConfig/Binds").into_iter().flatten() {
        let mut parts = bind.as_str().unwrap_or_default().split(':');
        if let (Some(source), Some(target)) = (parts.next(), parts.next()) {
            mounts.push((source, target));
        }
    }
    for (path, target_key) in [("/HostConfig/Mounts", "Target"), ("/Mounts", "Destination")] {
        for mount in list(path).into_iter().flatten() {
            if mount["Type"] == "bind"
                && let (Some(source), Some(target)) =
                    (mount["Source"].as_str(), mount[target_key].as_str())
            {
                mounts.push((source, target));
            }
        }
    }
    // The socket itself, or the folder it is in. The deepest mount is the one in use.
    let mut found: Option<(usize, String)> = None;
    for (source, target) in mounts {
        let target = canonical(target);
        let target = target.trim_end_matches('/');
        let Some(rest) = socket.strip_prefix(target) else {
            continue;
        };
        if source.starts_with('/')
            && (rest.is_empty() || rest.starts_with('/'))
            && found.as_ref().is_none_or(|(len, _)| target.len() > *len)
        {
            let path = format!("{}{rest}", source.trim_end_matches('/'));
            found = Some((target.len(), path));
        }
    }
    found.map_or_else(|| DOCKER_SOCKET.to_owned(), |(_, path)| path)
}

fn is_truthy(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn compose_device_path(entry: &Value) -> String {
    if let Some(obj) = entry.as_object() {
        return obj
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
    }
    let s = match entry {
        Value::String(s) => s.as_str(),
        _ => "",
    };
    s.split(':').next().unwrap_or_default().to_owned()
}

fn proxy_compose_refusals(state: &WorkerState, cfg: &Value, services: &[String]) -> Vec<String> {
    let roots = proxy_bind_roots(state);
    let allowed_devices: BTreeSet<String> = default_allowed_devices().into_iter().collect();
    let allowed_caps: BTreeSet<&str> = ALLOWED_CAPABILITIES.iter().copied().collect();
    let allowed_runtimes: BTreeSet<&str> = ALLOWED_RUNTIMES.iter().copied().collect();
    let mut found = Vec::new();
    for name in services {
        let Some(svc) = cfg
            .get("services")
            .and_then(Value::as_object)
            .and_then(|s| s.get(name))
            .and_then(Value::as_object)
        else {
            continue;
        };
        let mut why = Vec::new();
        if let Some(vols) = svc.get("volumes").and_then(Value::as_array) {
            for vol in vols {
                if let Some(obj) = vol.as_object()
                    && obj.get("type").and_then(Value::as_str) == Some("bind")
                {
                    let source = obj
                        .get("source")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if source.starts_with('/') && !roots.iter().any(|r| r == source) {
                        why.push(t("update.asks.folder", json!({"source": source})));
                    }
                }
            }
        }
        if let Some(devs) = svc.get("devices").and_then(Value::as_array) {
            for dev in devs {
                let path = compose_device_path(dev);
                if !allowed_devices.contains(&path) {
                    why.push(t("update.asks.device", json!({"device": path})));
                }
            }
        }
        let reservations_devices = svc
            .get("deploy")
            .and_then(|d| d.get("resources"))
            .and_then(|r| r.get("reservations"))
            .and_then(|r| r.get("devices"));
        if is_truthy(svc.get("gpus")) || is_truthy(reservations_devices) {
            why.push(t("update.asks.gpu", json!({})));
        }
        if is_truthy(svc.get("privileged")) {
            why.push(t("update.asks.privileged", json!({})));
        }
        if let Some(cap_add) = svc.get("cap_add").and_then(Value::as_array) {
            let extra_caps: Vec<String> = cap_add
                .iter()
                .map(|c| {
                    let upper = guards::py_str(c).to_ascii_uppercase();
                    upper.strip_prefix("CAP_").unwrap_or(&upper).to_owned()
                })
                .filter(|c| !allowed_caps.contains(c.as_str()))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            if !extra_caps.is_empty() {
                why.push(t(
                    "update.asks.caps",
                    json!({"caps": extra_caps.join(", ")}),
                ));
            }
        }
        for key in ["pid", "ipc", "userns_mode", "cgroup"] {
            if svc
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|v| v.starts_with("host"))
            {
                why.push(t("update.asks.namespace", json!({"namespace": key})));
            }
        }
        let security_opt: Vec<String> = svc
            .get("security_opt")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|o| guards::py_str(o).replace('=', ":").replace(' ', ""))
                    .collect()
            })
            .unwrap_or_default();
        if !security_opt
            .iter()
            .any(|o| matches!(o.as_str(), "no-new-privileges" | "no-new-privileges:true"))
        {
            why.push(t("update.asks.no_new_privileges", json!({})));
        }
        for opt in &security_opt {
            if matches!(
                opt.as_str(),
                "seccomp:unconfined" | "apparmor:unconfined" | "systempaths:unconfined"
            ) {
                why.push(opt.clone());
            }
        }
        if let Some(runtime) = svc
            .get("runtime")
            .and_then(Value::as_str)
            .filter(|r| !r.is_empty())
            && !allowed_runtimes.contains(runtime)
        {
            why.push(t("update.asks.runtime", json!({"runtime": runtime})));
        }
        if !why.is_empty() {
            found.push(t(
                "update.asks",
                json!({"name": name, "why": why.join(", ")}),
            ));
        }
    }
    found
}

fn release_part(part: &str) -> Option<u32> {
    if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

fn release_tuple(value: &str) -> Option<Vec<u32>> {
    let text = value.trim();
    text.strip_prefix('v')
        .unwrap_or(text)
        .split('.')
        .map(release_part)
        .collect()
}

fn is_newer(candidate: &[u32], current: &[u32]) -> bool {
    fn padded(parts: &[u32], width: usize) -> impl Iterator<Item = u32> + '_ {
        parts
            .iter()
            .copied()
            .chain(std::iter::repeat(0))
            .take(width)
    }
    let width = candidate.len().max(current.len());
    padded(candidate, width).gt(padded(current, width))
}

fn image_tag(image: &str) -> &str {
    let without_digest = image.trim().split('@').next().unwrap_or_default();
    let after_slash = without_digest.rfind('/').map_or(0, |i| i + 1);
    without_digest[after_slash..]
        .rsplit_once(':')
        .map_or("", |(_, tag)| tag)
}

/// Whether the worker image `image` may be a release without change records
/// (`_may_predate_change_records`).
pub fn may_predate_change_records(image: &str, current_version: &str) -> bool {
    let tag = image_tag(image);
    let Some(wanted) = release_tuple(tag) else {
        return false;
    };
    let last = LAST_RELEASE_WITHOUT_CHANGE_RECORDS;
    if wanted.len() >= last.len() {
        return !is_newer(&wanted, last);
    }
    let series = &last[..wanted.len()];
    if wanted.as_slice() != series {
        return wanted.as_slice() < series;
    }
    !release_tuple(current_version)
        .is_some_and(|own| own.starts_with(&wanted) && is_newer(&own, last))
}

async fn hold_changes_for_downgrade_if_needed(
    state: &WorkerState,
    cfg: &Value,
    service: &str,
) -> Result<bool, SelfUpdateError> {
    let image = cfg
        .get("services")
        .and_then(|s| s.get(service))
        .and_then(|s| s.get("image"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !may_predate_change_records(image, &state.version) {
        return Ok(false);
    }
    let pending = match hold_changes_for_downgrade(state).await {
        Ok(list) => list,
        Err(_) => vec![MOVE_MARKER.to_owned(), PROMOTION_MARKER.to_owned()],
    };
    if !pending.is_empty() {
        return Err(SelfUpdateError::Unavailable(t(
            "err.orchestrator.not_downgrading_mid_change",
            json!({"image": image, "names": pending.join(", ")}),
        )));
    }
    Ok(true)
}

async fn remove_leftover_checks(state: &WorkerState) {
    let filters = json!({"label": [PREFLIGHT_LABEL_FILTER]});
    if let Ok(list) = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await
    {
        for old in list {
            let id = guards::id_of(&old);
            if !id.is_empty() {
                let _ = state.docker.remove_container(id, true).await;
            }
        }
    }
}

fn read_first_regular_file(archive: &[u8], path: &str) -> Result<Vec<u8>, String> {
    let members = crate::tar::members(archive, false).map_err(|e| e.0)?;
    for member in members {
        if member.is_file() {
            let bytes = crate::tar::data(archive, &member).map_err(|e| e.0)?;
            return Ok(bytes.to_vec());
        }
    }
    Err(t(
        "err.orchestrator.not_file_archive",
        json!({"path": path}),
    ))
}

pub fn format_pull_warning(image: &str, err: &DockerError) -> String {
    format!(
        "Could not pull the update helper image {image}: {}",
        crate::deploy::redact_urls(&err.to_string())
    )
}

async fn ensure_updater_image(state: &WorkerState) -> Result<(), SelfUpdateError> {
    match state.docker.inspect_image(UPDATER_IMAGE).await {
        Ok(_) => return Ok(()),
        Err(DockerError::NotFound(_)) => {}
        Err(err) => {
            if let Some(refusal) = proxy_refusal(&err) {
                return Err(SelfUpdateError::Unavailable(t(
                    "err.orchestrator.not_updating_2",
                    json!({"refusal": refusal}),
                )));
            }
            log_warn(&format!(
                "Could not check for the update helper image: {err}"
            ));
        }
    }
    match state.docker.pull_image(UPDATER_IMAGE).await {
        Ok(()) => Ok(()),
        Err(err) => {
            log_warn(&format_pull_warning(UPDATER_IMAGE, &err));
            if let Some(refusal) = proxy_refusal(&err) {
                return Err(SelfUpdateError::Unavailable(t(
                    "err.orchestrator.not_updating_2",
                    json!({"refusal": refusal}),
                )));
            }
            Err(SelfUpdateError::Outage(t(
                "err.orchestrator.docker_could_not_pull_update",
                json!({"updater_image": UPDATER_IMAGE}),
            )))
        }
    }
}

async fn resolve_compose_config(
    state: &WorkerState,
    working_dir: &str,
    environment: &BTreeMap<String, String>,
    services: &[String],
    env_mounts: &[String],
) -> Result<Value, SelfUpdateError> {
    remove_leftover_checks(state).await;

    let mut cmd: Vec<String> = vec![
        "docker".into(),
        "compose".into(),
        "config".into(),
        "--format".into(),
        "json".into(),
        "-o".into(),
        PREFLIGHT_OUT.into(),
    ];
    cmd.extend(services.iter().cloned());

    let mut binds = Vec::with_capacity(1 + env_mounts.len());
    binds.push(format!("{working_dir}:{working_dir}:ro"));
    for mount in env_mounts {
        binds.push(format!("{mount}:{mount}:ro"));
    }

    let env_list: Vec<String> = environment
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    let body = json!({
        "Image": UPDATER_IMAGE,
        "Cmd": cmd,
        "WorkingDir": working_dir,
        "Env": env_list,
        "Labels": { PREFLIGHT_LABEL_KEY: PREFLIGHT_LABEL_VALUE },
        "HostConfig": {
            "Binds": binds,
            "SecurityOpt": ["no-new-privileges:true"],
        },
    });

    let cid = match state.docker.create_container("", &body).await {
        Ok(id) => id,
        Err(err) => {
            log_warn(&format!("Self-update preflight failed to start: {err}"));
            if let Some(refusal) = proxy_refusal(&err) {
                return Err(SelfUpdateError::Unavailable(t(
                    "err.orchestrator.not_updating_2",
                    json!({"refusal": refusal}),
                )));
            }
            return Err(SelfUpdateError::Outage(t(
                "err.orchestrator.docker_refused_start_update_helper",
                json!({}),
            )));
        }
    };

    if let Err(err) = state.docker.start_container(&cid).await {
        let _ = state.docker.remove_container(&cid, true).await;
        log_warn(&format!("Self-update preflight failed to start: {err}"));
        if let Some(refusal) = proxy_refusal(&err) {
            return Err(SelfUpdateError::Unavailable(t(
                "err.orchestrator.not_updating_2",
                json!({"refusal": refusal}),
            )));
        }
        return Err(SelfUpdateError::Outage(t(
            "err.orchestrator.docker_refused_start_update_helper",
            json!({}),
        )));
    }

    let result = async {
        let status = state
            .docker
            .wait_container_with_timeout(&cid, state.self_update_preflight_timeout)
            .await
            .map_err(|err| {
                log_warn(&format!("Self-update preflight did not finish: {err}"));
                SelfUpdateError::Outage(t(
                    "err.orchestrator.update_check_did_not_finish",
                    json!({}),
                ))
            })?;
        // Read stderr only, never stdout: stdout could expose resolved secrets to logs.
        let err_text = state
            .docker
            .container_logs_stderr(&cid)
            .await
            .map_err(|err| {
                log_warn(&format!("Self-update preflight did not finish: {err}"));
                SelfUpdateError::Outage(t(
                    "err.orchestrator.update_check_did_not_finish",
                    json!({}),
                ))
            })?;
        let code = status
            .get("StatusCode")
            .and_then(Value::as_i64)
            .unwrap_or(1);
        if code != 0 {
            let trimmed = err_text.trim();
            let detail_text: String = if trimmed.is_empty() {
                format!("exit {code}")
            } else {
                let count = trimmed.chars().count();
                trimmed.chars().skip(count.saturating_sub(600)).collect()
            };
            return Err(SelfUpdateError::Unavailable(t(
                "err.orchestrator.not_updating_docker_compose_rejected",
                json!({"detail": detail_text}),
            )));
        }
        let archive = state
            .docker
            .get_archive(&cid, PREFLIGHT_OUT, MAX_PREFLIGHT_ARCHIVE_BYTES)
            .await
            .map_err(|_| {
                SelfUpdateError::Outage(t(
                    "err.orchestrator.update_check_returned_unreadable_output",
                    json!({}),
                ))
            })?;
        let raw_cfg = read_first_regular_file(&archive, PREFLIGHT_OUT).map_err(|_| {
            SelfUpdateError::Outage(t(
                "err.orchestrator.update_check_returned_unreadable_output",
                json!({}),
            ))
        })?;
        let text = String::from_utf8_lossy(&raw_cfg);
        let cfg: Value = serde_json::from_str(&text).map_err(|_| {
            SelfUpdateError::Outage(t(
                "err.orchestrator.update_check_returned_unreadable_output",
                json!({}),
            ))
        })?;
        if !cfg.is_object() {
            return Err(SelfUpdateError::Outage(t(
                "err.orchestrator.update_check_returned_unreadable_output",
                json!({}),
            )));
        }
        Ok(cfg)
    }
    .await;

    let _ = state.docker.remove_container(&cid, true).await;
    result
}

/// Core implementation of `orchestrator._spawn_self_update` (called under `self_update_busy`).
async fn spawn_self_update_locked(
    state: &WorkerState,
) -> Result<SelfUpdateResult, SelfUpdateError> {
    let ping = state.docker.ping().await;
    state.record_docker_result(&ping);
    if ping.is_err() {
        return Err(SelfUpdateError::Outage(guards::docker_unreachable_text(
            state,
        )));
    }

    let me = self_container(state).await?.ok_or_else(|| {
        SelfUpdateError::Unavailable(t(
            "err.orchestrator.worker_cannot_identify_own_container",
            json!({}),
        ))
    })?;

    let project = compose_project(&me);
    if project.working_dir.is_empty() {
        return Err(SelfUpdateError::Unavailable(t(
            "err.orchestrator.install_not_managed_docker_compose",
            json!({}),
        )));
    }

    let working_dir = project.working_dir;
    if !working_dir.starts_with('/') {
        return Err(SelfUpdateError::Unavailable(t(
            "err.orchestrator.compose_project_lives_windows_path",
            json!({
                "working_dir": working_dir,
                "manual_update": MANUAL_UPDATE,
            }),
        )));
    }

    let mut services: Vec<String> = Vec::new();
    let mut live: Vec<(String, BTreeSet<Binding>)> = Vec::new();
    let my_service = guards::label(&me, "com.docker.compose.service")
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    if let Some(ref svc) = my_service {
        services.push(svc.clone());
        live.push((svc.clone(), published_from_container(&me)));
    }
    let my_project = guards::label(&me, "com.docker.compose.project").filter(|s| !s.is_empty());
    match state.docker.inspect_container("cashpilot-ui").await {
        Ok(ui) => {
            let ui_project =
                guards::label(&ui, "com.docker.compose.project").filter(|s| !s.is_empty());
            if my_project.is_some()
                && ui_project == my_project
                && let Some(ui_service) =
                    guards::label(&ui, "com.docker.compose.service").filter(|s| !s.is_empty())
                && !services.iter().any(|s| s == ui_service)
            {
                services.push(ui_service.to_owned());
                live.push((ui_service.to_owned(), published_from_container(&ui)));
            }
        }
        Err(err) if not_there(&err) => {}
        Err(err) => return Err(lookup_failed(state, &err)),
    }
    if services.is_empty() {
        return Err(SelfUpdateError::Unavailable(t(
            "err.orchestrator.worker_container_carries_compose_project",
            json!({"manual_update": MANUAL_UPDATE}),
        )));
    }

    let mut environment = BTreeMap::new();
    if !project.config_files.is_empty() {
        environment.insert(
            "COMPOSE_FILE".to_owned(),
            project.config_files.replace(',', ":"),
        );
    }
    if !project.project.is_empty() {
        environment.insert("COMPOSE_PROJECT_NAME".to_owned(), project.project);
    }

    let mut env_mounts: Vec<String> = Vec::new();
    // Each settings file outside the Compose folder, with what is mounted to read it.
    let mut env_sources: Vec<(String, String)> = Vec::new();
    let env_files: Vec<String> = project
        .env_files
        .split(',')
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if !env_files.is_empty() {
        if !env_files.iter().all(|f| f.starts_with('/')) {
            return Err(SelfUpdateError::Unavailable(t(
                "err.orchestrator.install_reads_settings_path_update",
                json!({
                    "env_files": env_files.join(", "),
                    "manual_update": MANUAL_UPDATE,
                }),
            )));
        }
        environment.insert("COMPOSE_ENV_FILES".to_owned(), env_files.join(","));
        let root = format!("{}/", working_dir.trim_end_matches('/'));
        for f in &env_files {
            if !f.starts_with(&root) {
                let source = if state.docker_proxied {
                    env_file_source(state, f)
                } else {
                    f.clone()
                };
                if !env_mounts.contains(&source) {
                    env_mounts.push(source.clone());
                }
                let pair = (f.clone(), source);
                if !env_sources.contains(&pair) {
                    env_sources.push(pair);
                }
            }
        }
    }

    if state.docker_proxied {
        check_proxy_binds(state, &working_dir, &env_sources)?;
    }

    // Only one update at a time; checked before the preflight so a second click
    // does not even resolve the config.
    match state.docker.inspect_container(UPDATER_NAME).await {
        Ok(existing) => {
            if guards::status_of(&existing) == "running" {
                return Err(SelfUpdateError::Unavailable(t(
                    "err.orchestrator.update_already_running",
                    json!({}),
                )));
            }
            let old_id = guards::id_of(&existing);
            let target = if old_id.is_empty() {
                UPDATER_NAME
            } else {
                old_id
            };
            if let Err(err) = state.docker.remove_container(target, true).await {
                log_warn(&format!("Self-update lock check failed: {err}"));
                return Err(SelfUpdateError::Outage(t(
                    "err.orchestrator.docker_refused_start_update_helper",
                    json!({}),
                )));
            }
        }
        Err(DockerError::NotFound(_)) => {}
        Err(err) => {
            log_warn(&format!("Self-update lock check failed: {err}"));
            return Err(SelfUpdateError::Outage(t(
                "err.orchestrator.docker_refused_start_update_helper",
                json!({}),
            )));
        }
    }

    ensure_updater_image(state).await?;
    let cfg =
        resolve_compose_config(state, &working_dir, &environment, &services, &env_mounts).await?;

    if state.docker_proxied {
        let refused = proxy_compose_refusals(state, &cfg, &services);
        if !refused.is_empty() {
            return Err(SelfUpdateError::Unavailable(t(
                "err.orchestrator.not_updating_docker_socket_proxy",
                json!({
                    "refused": refused.join("; "),
                    "env": BIND_MOUNTS_ENV,
                    "manual": MANUAL_UPDATE,
                }),
            )));
        }
    }

    let drift = port_drift(&live, &cfg);
    if !drift.is_empty() {
        if !env_files.is_empty() {
            return Err(SelfUpdateError::Unavailable(t(
                "err.orchestrator.not_updating_drift_env_files",
                json!({
                    "drift": drift.join("; "),
                    "n": env_files.len(),
                    "files": env_files.join(", "),
                    "manual": MANUAL_UPDATE,
                }),
            )));
        }
        return Err(SelfUpdateError::Unavailable(t(
            "err.orchestrator.not_updating_drift",
            json!({
                "drift": drift.join("; "),
                "manual": MANUAL_UPDATE,
            }),
        )));
    }

    let mut helper_env = environment;
    let mut binds = Vec::with_capacity(2 + env_mounts.len());
    if state.docker_proxied {
        binds.push(format!("{}:{PROXY_SOCKET_DIR}:rw", proxy_volume(&me)));
        helper_env.insert(
            "DOCKER_HOST".to_owned(),
            state.docker_host.trim().to_owned(),
        );
    } else {
        let source = docker_socket_source(&me, &state.docker_host);
        binds.push(format!("{source}:{DOCKER_SOCKET}:rw"));
    }
    binds.push(format!("{working_dir}:{working_dir}:rw"));
    for mount in &env_mounts {
        binds.push(format!("{mount}:{mount}:ro"));
    }

    let downgrade = match my_service.as_deref() {
        Some(svc) => hold_changes_for_downgrade_if_needed(state, &cfg, svc).await?,
        None => false,
    };

    let mut labels = Map::new();
    labels.insert("cashpilot.updater".to_owned(), Value::String("true".into()));
    if downgrade {
        labels.insert(DOWNGRADE_LABEL.to_owned(), Value::String("true".into()));
    }
    let env_list: Vec<String> = helper_env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let body = json!({
        "Image": UPDATER_IMAGE,
        "Cmd": ["sh", "-c", updater_script(&services)],
        "WorkingDir": working_dir,
        "Env": env_list,
        "Labels": Value::Object(labels),
        "HostConfig": {
            "Binds": binds,
            "SecurityOpt": ["no-new-privileges:true"],
            "AutoRemove": true,
        },
    });

    let cid = match state.docker.create_container(UPDATER_NAME, &body).await {
        Ok(id) => id,
        Err(DockerError::Api { status: 409, .. }) => {
            // The hold stays a while: the other updater may be a downgrade too.
            return Err(SelfUpdateError::Unavailable(t(
                "err.orchestrator.update_already_running_helper_name",
                json!({}),
            )));
        }
        Err(err) => {
            if downgrade {
                downgrade_started(
                    state,
                    if outcome_unknown(&err) {
                        None
                    } else {
                        Some(false)
                    },
                );
            }
            log_warn(&format!("Self-update helper failed to start: {err}"));
            if let Some(refusal) = proxy_refusal(&err) {
                return Err(SelfUpdateError::Unavailable(t(
                    "err.orchestrator.not_updating_2",
                    json!({"refusal": refusal}),
                )));
            }
            return Err(SelfUpdateError::Outage(t(
                "err.orchestrator.docker_refused_start_update_helper",
                json!({}),
            )));
        }
    };

    if let Err(err) = state.docker.start_container(&cid).await {
        let unknown = outcome_unknown(&err);
        if !unknown {
            let _ = state.docker.remove_container(&cid, true).await;
        }
        if downgrade {
            downgrade_started(state, if unknown { None } else { Some(false) });
        }
        log_warn(&format!("Self-update helper failed to start: {err}"));
        if let Some(refusal) = proxy_refusal(&err) {
            return Err(SelfUpdateError::Unavailable(t(
                "err.orchestrator.not_updating_2",
                json!({"refusal": refusal}),
            )));
        }
        return Err(SelfUpdateError::Outage(t(
            "err.orchestrator.docker_refused_start_update_helper",
            json!({}),
        )));
    }

    if downgrade {
        downgrade_started(state, Some(true));
    }

    let updater_id: String = cid.chars().take(12).collect();
    log_info(&format!(
        "Self-update started: helper {updater_id} updating {} in {working_dir}",
        services.join(", ")
    ));
    Ok(SelfUpdateResult {
        updater_id,
        working_dir,
        services,
    })
}

/// Entry point for `POST /api/update/self` (`app/worker_api.py:4132-4154`).
pub async fn api_update_self(state: Arc<WorkerState>) -> Response {
    if let Err(SelfUpdateError::Unavailable(message)) = refuse_if_upgrade_locked(&state) {
        return detail(
            StatusCode::CONFLICT,
            json!({"error": "self_update_unavailable", "message": message}),
        );
    }
    if !state.try_acquire_self_update() {
        return detail(
            StatusCode::CONFLICT,
            json!({
                "error": "self_update_unavailable",
                "message": t("err.orchestrator.update_already_running", json!({})),
            }),
        );
    }
    // Run in a detached task so a disconnected caller cannot skip preflight cleanup
    // or leak `self_update_busy`.
    let locale = crate::i18n::current_locale();
    let task = tokio::spawn(crate::i18n::with_locale(locale, async move {
        struct Guard(Arc<WorkerState>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.release_self_update();
            }
        }
        let guard = Guard(state);
        spawn_self_update_locked(&guard.0).await
    }));
    match task.await {
        Ok(Ok(res)) => Json(json!({
            "status": "updating",
            "updater_id": res.updater_id,
            "working_dir": res.working_dir,
            "services": res.services,
        }))
        .into_response(),
        Ok(Err(SelfUpdateError::Unavailable(message))) => detail(
            StatusCode::CONFLICT,
            json!({"error": "self_update_unavailable", "message": message}),
        ),
        Ok(Err(SelfUpdateError::Outage(message))) => {
            detail(StatusCode::SERVICE_UNAVAILABLE, message)
        }
        Err(_) => detail(
            StatusCode::SERVICE_UNAVAILABLE,
            t(
                "err.orchestrator.docker_refused_start_update_helper",
                json!({}),
            ),
        ),
    }
}
