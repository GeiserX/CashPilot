//! Docker Engine HTTP REST API helpers and response decoders (R35).
//!
//! Ownership labels, hardening, device allowlist, pull-stream checking, set-aside rollback,
//! and copy-volume checks mirror Go `internal/runtime/` (`9aeb83bc`).

use crate::drift::{ContainerShape, LABEL_DEPLOYED_BY, cap_names};
use crate::gpu::{
    DaemonFacts, KFD_DEVICE, is_allowed_device, is_allowed_render_node, is_serial_device,
    stamp_gpu_env, with_gpu_hint,
};
use crate::session::{EngineSession, SessionError};
use crate::settle::{
    HoldMarks, IMAGE_UPDATE_UNDONE_PREFIX, LABEL_HEALTH_SIGNALS_HINT, SettleSignal, SettleTiming,
    SettlingMarks, Unfinished, remove_old_image, settle,
};
use crate::transport::{DEFAULT_REQUEST_TIMEOUT, HttpResponse, TransportError};
use crate::wallet::{
    ENV_WALLET_PHRASE, ENV_WALLET_STORED, LABEL_SEED_FILE_HINT, LABEL_WALLET_MODE_HINT,
    SeedFileHint, check_wallet_request, prepare_wallet, undo_wallet,
};
use bytes::Bytes;
use cashpilot_desktop_app::{
    ContainerDetails, ContainerError, ContainerEvent, ContainerInfo, ContainerStats, DataMount,
    DeploySpec, DirectHold, DirectServices, DirectSettled, HoldStep, MarkStopped, MountSpec,
    NOT_ON_NETWORK, RemovalPlan, RemoveOptions, RouteError, StartGate, StopNote, stopped_by_user,
    unproven_replacement,
};
use http::{Method, StatusCode};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Docker container labels matching Go `internal/runtime/runtime.go:38-42`, `desktop_containers.go:21`,
/// `copies.go:29`, `proxied.go:74-78`, and `runtime.go:1590`.
pub const LABEL_MANAGED: &str = "cashpilot.managed";
pub const LABEL_SERVICE: &str = "cashpilot.service";
pub const LABEL_VERSION: &str = "cashpilot.version";
pub const LABEL_INSTANCE: &str = "cashpilot.instance";
pub const LABEL_RUNTIME: &str = "cashpilot.runtime";
pub const LABEL_CUSTOM: &str = "cashpilot.custom";
pub const LABEL_FENCE_GATED: &str = "cashpilot.fence-gated";
pub const LABEL_PROXY: &str = "cashpilot.proxy";
pub const LABEL_ROLE: &str = "cashpilot.role";
pub const ROLE_TUNNEL: &str = "tunnel";
pub const LABEL_GATE: &str = "cashpilot.gate";
pub const LABEL_GATE_OF: &str = "cashpilot.gate-of";

/// Exact `cashpilot.runtime` value Go Desktop writes (`internal/runtime/desktop_containers.go:21`).
pub const DESKTOP_RUNTIME_LABEL: &str = "existing-docker";

/// Suffix for containers set aside during replacement (`internal/runtime/setaside.go:25`).
pub const SET_ASIDE_SUFFIX: &str = "-replaced";

/// Internal label hints used by `desktop-services` to pass Docker-only catalog fields through `DeploySpec`
/// without mutating B19a's `DeploySpec` trait struct. All `cashpilot.internal.*` keys are stripped before
/// container creation.
pub const LABEL_MEM_LIMIT_HINT: &str = "cashpilot.internal.mem_limit";
pub const LABEL_MEM_RESERVATION_HINT: &str = "cashpilot.internal.mem_reservation";
pub const LABEL_OOM_SCORE_ADJ_HINT: &str = "cashpilot.internal.oom_score_adj";
pub const LABEL_CPU_SHARES_HINT: &str = "cashpilot.internal.cpu_shares";
pub const LABEL_ENTRYPOINT_HINT: &str = "cashpilot.internal.entrypoint";
pub const LABEL_RUNTIME_HINT: &str = "cashpilot.internal.runtime";
pub const LABEL_DISABLE_INIT_HINT: &str = "cashpilot.internal.disable_init";

/// Default PID ceiling matching Go `internal/runtime/hardening.go:38`.
pub const DEFAULT_PIDS_LIMIT: i64 = 512;

/// Environment variable overriding `DEFAULT_PIDS_LIMIT` (`internal/runtime/hardening.go:41`).
pub const PIDS_LIMIT_ENV: &str = "CASHPILOT_PIDS_LIMIT";

const PULL_TIMEOUT: Duration = Duration::from_secs(300);

/// Report whether `labels` mark a container CashPilot Desktop created
/// (`internal/runtime/desktop_containers.go:25-27`).
pub fn is_desktop_container(labels: &BTreeMap<String, String>) -> bool {
    labels.get(LABEL_MANAGED).map(String::as_str) == Some("true")
        && labels.get(LABEL_RUNTIME).map(String::as_str) == Some(DESKTOP_RUNTIME_LABEL)
}

/// Report whether `labels` mark a proxied copy or its tunnel sidecar
/// (`internal/runtime/proxied.go:261-263`).
pub fn is_proxied(labels: &BTreeMap<String, String>) -> bool {
    labels.get(LABEL_PROXY).is_some_and(|v| !v.is_empty())
        || labels.get(LABEL_ROLE).is_some_and(|v| !v.is_empty())
}

/// Report whether `labels` mark a container created by another CashPilot tool (worker or compose)
/// (`internal/runtime/desktop_containers.go:33-35`).
pub fn is_other_cashpilot_container(labels: &BTreeMap<String, String>) -> bool {
    labels.get(LABEL_MANAGED).map(String::as_str) == Some("true") && !is_desktop_container(labels)
}

fn summary_name(names: &[String]) -> String {
    names
        .first()
        .map(|n| n.trim_start_matches('/').to_owned())
        .unwrap_or_default()
}

/// The name of the copy a container set aside by a deploy had, when it is one: a
/// Desktop container, not proxied, with a service, named that copy's name plus
/// `-replaced` (Go `internal/runtime/setaside.go:30-36`).
pub fn set_aside_base(name: &str, labels: &BTreeMap<String, String>) -> Option<String> {
    let base = name
        .trim_start_matches('/')
        .strip_suffix(SET_ASIDE_SUFFIX)?;
    let slug = labels.get(LABEL_SERVICE).map(String::as_str).unwrap_or("");
    if slug.is_empty() || !is_desktop_container(labels) || is_proxied(labels) {
        return None;
    }
    let instance = labels
        .get(LABEL_INSTANCE)
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| *n >= 1)
        .map_or(1, |n| u32::try_from(n).unwrap_or(u32::MAX));
    (base == container_name(slug, instance)).then(|| base.to_owned())
}

/// Normalize container instance index (`0` -> `1`).
pub fn normalize_instance(instance: u32) -> u32 {
    if instance == 0 { 1 } else { instance }
}

/// Canonical container name for `(slug, instance)`.
pub fn container_name(slug: &str, instance: u32) -> String {
    let inst = normalize_instance(instance);
    if inst <= 1 {
        format!("cashpilot-{slug}")
    } else {
        format!("cashpilot-{slug}-{inst}")
    }
}

/// Read `CASHPILOT_PIDS_LIMIT` falling back to `512` on missing/invalid/non-positive values
/// (`internal/runtime/hardening.go:47-57`).
pub fn effective_pids_limit() -> i64 {
    std::env::var(PIDS_LIMIT_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_PIDS_LIMIT)
}

/// Parse a Docker memory string like `"512m"`, `"768mb"`, `"1.5g"`, `"2t"`, or `"1048576"` into bytes
/// (mirrors Go `internal/runtime/runtime.go:2058-2097`).
pub fn parse_memory_bytes(raw: &str) -> Result<i64, String> {
    let mut s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err("empty memory value".to_owned());
    }
    if let Some(stripped) = s.strip_suffix('b') {
        s = stripped.to_owned();
    }
    if s.is_empty() {
        return Err(format!("{raw:?} has no numeric value"));
    }
    let multiplier: f64 = match s.as_bytes().last().copied() {
        Some(b'k') => {
            s.pop();
            1024.0
        }
        Some(b'm') => {
            s.pop();
            (1u64 << 20) as f64
        }
        Some(b'g') => {
            s.pop();
            (1u64 << 30) as f64
        }
        Some(b't') => {
            s.pop();
            (1u64 << 40) as f64
        }
        _ => 1.0,
    };
    let val: f64 = s
        .trim()
        .parse()
        .map_err(|e| format!("{raw:?} is not a valid size: {e}"))?;
    if !val.is_finite() || val <= 0.0 {
        return Err(format!("{raw:?} must be a positive size"));
    }
    let bytes = val * multiplier;
    if !bytes.is_finite() || bytes > i64::MAX as f64 {
        return Err(format!("{raw:?} overflows a 64-bit byte count"));
    }
    Ok(bytes as i64)
}

/// First executable word of what a container runs as PID 1 (`internal/runtime/runtime.go:2169-2181`).
fn main_program<'a>(
    image_entrypoint: &'a [String],
    image_cmd: &'a [String],
    entrypoint: &'a [String],
    cmd: &'a [String],
) -> &'a str {
    if let Some(first) = entrypoint.first() {
        return first.as_str();
    }
    if let Some(first) = image_entrypoint.first() {
        return first.as_str();
    }
    if let Some(first) = cmd.first() {
        return first.as_str();
    }
    if let Some(first) = image_cmd.first() {
        return first.as_str();
    }
    ""
}

/// Report whether the container would boot an OS init system as PID 1 (`internal/runtime/runtime.go:2150-2164`).
pub fn boots_init_system(
    image_entrypoint: &[String],
    image_cmd: &[String],
    entrypoint: &[String],
    cmd: &[String],
) -> bool {
    matches!(
        main_program(image_entrypoint, image_cmd, entrypoint, cmd),
        "/sbin/init"
            | "/usr/sbin/init"
            | "/lib/systemd/systemd"
            | "/usr/lib/systemd/systemd"
            | "systemd"
    )
}

/// Report whether the container brings its own lightweight init (`internal/runtime/runtime.go:2188-2200`).
pub fn brings_own_init(
    image_entrypoint: &[String],
    image_cmd: &[String],
    entrypoint: &[String],
    cmd: &[String],
) -> bool {
    let first = main_program(image_entrypoint, image_cmd, entrypoint, cmd);
    if first == "/init" {
        return true;
    }
    let base = first.rsplit('/').next().unwrap_or(first);
    matches!(base, "tini" | "tini-static" | "dumb-init" | "s6-svscan")
}

/// Report whose container already holds a deploy's name when it is not `(slug, instance)`
/// (`internal/runtime/runtime.go:1611-1620`). Returns `None` for unlabelled containers or our own copy.
pub fn other_owner(labels: &BTreeMap<String, String>, slug: &str, instance: u32) -> Option<String> {
    let owner = labels.get(LABEL_SERVICE).map(String::as_str).unwrap_or("");
    if owner.is_empty() {
        return None;
    }
    let inst = labels
        .get(LABEL_INSTANCE)
        .and_then(|s| s.parse::<u32>().ok())
        .map(normalize_instance)
        .unwrap_or(1);
    if owner != slug || inst != normalize_instance(instance) {
        return Some(format!("{owner} (copy {inst})"));
    }
    None
}

/// Verify that `name` is owned by CashPilot Desktop (`internal/runtime/desktop_containers.go:73-82`).
pub fn check_desktop_owned(
    name: &str,
    labels: &BTreeMap<String, String>,
) -> Result<(), ContainerError> {
    if is_desktop_container(labels) {
        return Ok(());
    }
    if is_other_cashpilot_container(labels) {
        let maker = labels
            .get(LABEL_DEPLOYED_BY)
            .map(String::as_str)
            .unwrap_or("another CashPilot program");
        return Err(ContainerError::Conflict(format!(
            "container {name} is managed by {maker} and was left as is"
        )));
    }
    Err(ContainerError::Conflict(format!(
        "container {name} was not created by CashPilot Desktop"
    )))
}

/// Map `TransportError` into `ContainerError`.
pub fn map_transport_err(err: TransportError) -> ContainerError {
    match err {
        TransportError::Timeout(msg) => ContainerError::Timeout(msg),
        TransportError::Io(e) => ContainerError::Unavailable(e.to_string()),
        TransportError::UnsupportedPlatform(msg) => ContainerError::Unavailable(msg),
        other => ContainerError::Failed(other.to_string()),
    }
}

/// Map `SessionError` into `ContainerError`.
pub fn map_session_err(err: SessionError) -> ContainerError {
    match err {
        SessionError::Transport(t) => map_transport_err(t),
        SessionError::EngineChanged(msg) => ContainerError::Conflict(msg),
        SessionError::PingFailed(msg) | SessionError::InfoFailed(msg) => {
            ContainerError::Unavailable(msg)
        }
    }
}

pub(crate) fn check_status(resp: &HttpResponse, op: &str) -> Result<(), ContainerError> {
    if resp.status.is_success() || resp.status == StatusCode::NOT_MODIFIED {
        return Ok(());
    }
    let detail = extract_docker_error(&resp.body);
    match resp.status {
        StatusCode::NOT_FOUND => Err(ContainerError::NotFound(format!("{op}: {detail}"))),
        StatusCode::CONFLICT => Err(ContainerError::Conflict(format!("{op}: {detail}"))),
        _ => Err(ContainerError::Failed(format!(
            "{op} failed ({}): {detail}",
            resp.status
        ))),
    }
}

fn extract_docker_error(body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct DockerErr {
        #[serde(default)]
        message: String,
    }
    if let Ok(parsed) = serde_json::from_slice::<DockerErr>(body)
        && !parsed.message.trim().is_empty()
    {
        return parsed.message.trim().to_owned();
    }
    String::from_utf8_lossy(body).trim().to_owned()
}

const PATH_SEG_ENCODE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b':')
    .add(b'@')
    .add(b'&')
    .add(b'=')
    .add(b'+');

pub(crate) fn encode_seg(s: &str) -> String {
    utf8_percent_encode(s, PATH_SEG_ENCODE).to_string()
}

/// Decode Docker's multiplexed stdout/stderr log stream (8-byte header per frame).
/// Falls back to plain UTF-8 when the payload is not multiplexed (TTY containers).
pub fn demux_docker_logs(raw: &[u8]) -> String {
    if raw.len() < 8 {
        return String::from_utf8_lossy(raw).into_owned();
    }
    let mut pos = 0usize;
    let mut out = Vec::new();
    let mut demuxed = false;
    while pos + 8 <= raw.len() {
        let stream_type = raw[pos];
        let zero_pad = raw[pos + 1] == 0 && raw[pos + 2] == 0 && raw[pos + 3] == 0;
        let len =
            u32::from_be_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]) as usize;
        if matches!(stream_type, 0..=3) && zero_pad && pos + 8 + len <= raw.len() {
            out.extend_from_slice(&raw[pos + 8..pos + 8 + len]);
            pos += 8 + len;
            demuxed = true;
        } else {
            break;
        }
    }
    if demuxed && pos == raw.len() {
        String::from_utf8_lossy(&out).into_owned()
    } else {
        String::from_utf8_lossy(raw).into_owned()
    }
}

#[derive(Debug, Deserialize)]
pub struct DockerVersion {
    #[serde(default, rename = "Version")]
    pub version: String,
    #[serde(default, rename = "ApiVersion")]
    pub api_version: String,
}

#[derive(Debug, Deserialize)]
pub struct DockerInfo {
    #[serde(default, rename = "ID")]
    pub id: String,
    #[serde(default, rename = "Name")]
    pub name: String,
    #[serde(default, rename = "KernelVersion")]
    pub kernel_version: String,
    #[serde(default, rename = "Architecture")]
    pub architecture: String,
    #[serde(default, rename = "OSType")]
    pub os_type: String,
    #[serde(default, rename = "ServerVersion")]
    pub server_version: String,
    #[serde(default, rename = "Runtimes")]
    pub runtimes: BTreeMap<String, Value>,
}

pub async fn get_version(session: &EngineSession) -> Result<DockerVersion, ContainerError> {
    let resp = session
        .request(Method::GET, "/version", None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, "version")?;
    serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid /version JSON: {e}")))
}

pub async fn get_info(session: &EngineSession) -> Result<DockerInfo, ContainerError> {
    let resp = session
        .request(Method::GET, "/info", None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, "info")?;
    serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid /info JSON: {e}")))
}

pub async fn get_daemon_facts(session: &EngineSession, daemon_host: &str) -> DaemonFacts {
    match get_info(session).await {
        Ok(info) => DaemonFacts {
            daemon_host: daemon_host.to_owned(),
            hostname: info.name,
            kernel_version: info.kernel_version,
            architecture: info.architecture,
            os_type: info.os_type.to_ascii_lowercase(),
        },
        Err(_) => DaemonFacts {
            daemon_host: daemon_host.to_owned(),
            ..DaemonFacts::default()
        },
    }
}

#[derive(Debug, Deserialize)]
struct ApiContainerSummary {
    #[serde(default, rename = "Id")]
    id: String,
    #[serde(default, rename = "Names")]
    names: Vec<String>,
    #[serde(default, rename = "Image")]
    image: String,
    #[serde(default, rename = "State")]
    state: String,
    #[serde(default, rename = "Labels")]
    labels: BTreeMap<String, String>,
}

/// List non-proxied Desktop-owned containers (`cashpilot.managed=true`,
/// `cashpilot.runtime=existing-docker`, `!is_proxied`).
/// Mirrors Go `internal/runtime/runtime.go:1241-1255`.
pub async fn list_managed_containers(
    session: &EngineSession,
) -> Result<Vec<ContainerInfo>, ContainerError> {
    let items = list_direct(session).await?;
    // A copy a deploy set aside (`<name>-replaced`) is not listed while its own copy
    // exists: it keeps the copy's labels, and would read as a second, stopped copy
    // (Go runtime.go:1257, setaside.go:249-262). Left alone it is the service.
    let live: BTreeSet<String> = items.iter().map(|i| summary_name(&i.names)).collect();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if set_aside_base(&summary_name(&item.names), &item.labels)
            .is_some_and(|base| live.contains(&base))
        {
            continue;
        }
        let slug = item.labels.get(LABEL_SERVICE).cloned().unwrap_or_default();
        if slug.is_empty() {
            continue;
        }
        let instance = item
            .labels
            .get(LABEL_INSTANCE)
            .and_then(|s| s.parse::<u32>().ok())
            .map(normalize_instance)
            .unwrap_or(1);
        let name = item
            .names
            .first()
            .map(|n| n.trim_start_matches('/').to_owned())
            .unwrap_or_else(|| container_name(&slug, instance));
        out.push(ContainerInfo {
            slug,
            container_id: item.id,
            name,
            image: item.image,
            status: item.state.to_ascii_lowercase(),
            instance,
            ..ContainerInfo::default()
        });
    }
    out.sort_by(|a, b| {
        a.slug
            .cmp(&b.slug)
            .then_with(|| a.instance.cmp(&b.instance))
    });
    Ok(out)
}

/// Every direct container of this app, stopped and set-aside ones included.
async fn list_direct(session: &EngineSession) -> Result<Vec<ApiContainerSummary>, ContainerError> {
    Ok(list_direct_checked(session).await?.0)
}

/// [`list_direct`], and the ones of its answer that Docker did not describe, each with what is
/// missing. The filter is by label, so each one has labels, and a direct one has an ID, a name
/// and a service.
async fn list_direct_checked(
    session: &EngineSession,
) -> Result<(Vec<ApiContainerSummary>, Vec<String>), ContainerError> {
    let filters = json!({
        "label": [
            format!("{LABEL_MANAGED}=true"),
            format!("{LABEL_RUNTIME}={DESKTOP_RUNTIME_LABEL}")
        ]
    })
    .to_string();
    let path = format!("/containers/json?all=1&filters={}", encode_seg(&filters));
    let resp = session
        .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, "list containers")?;
    let items: Vec<ApiContainerSummary> = serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid container list JSON: {e}")))?;

    let direct =
        |c: &ApiContainerSummary| is_desktop_container(&c.labels) && !is_proxied(&c.labels);
    let unclear = items
        .iter()
        .filter(|item| item.labels.is_empty() || direct(item))
        .filter_map(not_described)
        .collect();
    Ok((items.into_iter().filter(direct).collect(), unclear))
}

/// What Docker's list leaves out about a container, after the best name there is for it.
fn not_described(item: &ApiContainerSummary) -> Option<String> {
    let name = summary_name(&item.names);
    let service = item.labels.get(LABEL_SERVICE).map_or("", String::as_str);
    let missing = if item.id.is_empty() {
        "its ID"
    } else if name.is_empty() {
        "its name"
    } else if item.labels.is_empty() {
        "its labels"
    } else if service.is_empty() {
        "its service"
    } else {
        return None;
    };
    let known = [name.as_str(), service, item.id.as_str()];
    let known = known.into_iter().find(|s| !s.is_empty());
    let known = known.unwrap_or("a container");
    Some(format!("{known} (Docker did not say {missing})"))
}

#[derive(Debug, Deserialize)]
pub(crate) struct ApiInspectResponse {
    #[serde(default, rename = "Id")]
    id: String,
    #[serde(default, rename = "Name")]
    name: String,
    #[serde(default, rename = "Image")]
    image_id: String,
    #[serde(default, rename = "State")]
    pub(crate) state: ApiInspectState,
    #[serde(default, rename = "RestartCount")]
    pub(crate) restart_count: i64,
    #[serde(default, rename = "Config")]
    config: ApiInspectConfig,
    #[serde(default, rename = "HostConfig")]
    host_config: ApiInspectHostConfig,
    #[serde(default, rename = "NetworkSettings")]
    network_settings: ApiInspectNetworks,
    #[serde(default, rename = "Mounts")]
    mounts: Vec<ApiInspectMount>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ApiInspectState {
    #[serde(default, rename = "Status")]
    pub(crate) status: String,
    /// `None` when Docker did not send it.
    #[serde(default, rename = "Running")]
    pub(crate) running: Option<bool>,
    #[serde(default, rename = "Restarting")]
    pub(crate) restarting: bool,
    #[serde(default, rename = "StartedAt")]
    started_at: String,
    /// Why its last start failed.
    #[serde(default, rename = "Error")]
    error: String,
    #[serde(default, rename = "Health")]
    pub(crate) health: Option<ApiInspectHealth>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ApiInspectHealth {
    #[serde(default, rename = "Status")]
    pub(crate) status: String,
}

impl ApiInspectState {
    /// Whether it has a process, or gets one back without the app: a paused one can go on.
    /// `None` when Docker did not say. Every step that needs a container to be down goes by
    /// this: down is only what a state that has no process and `Running: false` both say.
    fn up(&self) -> Option<bool> {
        if self.runs_or_restarts() || self.status.eq_ignore_ascii_case("paused") {
            return Some(true);
        }
        let down = self.running == Some(false)
            && (self.never_started()
                || ["exited", "stopped", "dead"]
                    .iter()
                    .any(|s| self.status.eq_ignore_ascii_case(s)));
        down.then_some(false)
    }

    /// Docker made it and never started it. Podman can say `configured`.
    fn never_started(&self) -> bool {
        self.status.eq_ignore_ascii_case("created")
            || self.status.eq_ignore_ascii_case("configured")
    }

    /// Docker says it runs or is restarting (Go `runsOrRestarts`). A daemon that sends only
    /// `Status` is read from it.
    fn runs_or_restarts(&self) -> bool {
        self.running == Some(true)
            || self.restarting
            || self.status.eq_ignore_ascii_case("running")
            || self.status.eq_ignore_ascii_case("restarting")
    }
}

#[derive(Debug, Default, Deserialize)]
struct ApiInspectConfig {
    #[serde(default, rename = "Image")]
    image: String,
    #[serde(default, rename = "Env")]
    env: Vec<String>,
    #[serde(default, rename = "Labels")]
    labels: BTreeMap<String, String>,
    #[serde(default, rename = "Entrypoint")]
    entrypoint: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
struct ApiInspectHostConfig {
    #[serde(default, rename = "CapAdd")]
    cap_add: Option<Vec<String>>,
    #[serde(default, rename = "CapDrop")]
    cap_drop: Option<Vec<String>>,
    #[serde(default, rename = "Privileged")]
    privileged: bool,
    #[serde(default, rename = "NetworkMode")]
    network_mode: String,
    #[serde(default, rename = "Runtime")]
    runtime: String,
    #[serde(default, rename = "RestartPolicy")]
    restart_policy: Option<ApiRestartPolicy>,
    #[serde(default, rename = "Devices")]
    devices: Option<Vec<ApiDeviceMapping>>,
    #[serde(default, rename = "DeviceRequests")]
    device_requests: Option<Vec<ApiDeviceRequest>>,
    #[serde(default, rename = "PortBindings")]
    port_bindings: Option<BTreeMap<String, Value>>,
}

#[derive(Debug, Default, Deserialize)]
struct ApiRestartPolicy {
    #[serde(default, rename = "Name")]
    name: Option<String>,
}

impl ApiInspectHostConfig {
    /// The restart policy, with `no` for Docker's empty name. An error when Docker did not say.
    fn policy(&self) -> Result<&str, ContainerError> {
        let policy = self.restart_policy.as_ref();
        match policy.and_then(|p| p.name.as_deref()) {
            Some("") => Ok("no"),
            Some(name) => Ok(name),
            None => Err(ContainerError::Failed(
                "Docker did not say its restart policy".to_owned(),
            )),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct ApiDeviceMapping {
    #[serde(default, rename = "PathInContainer")]
    path_in_container: String,
}

#[derive(Debug, Default, Deserialize)]
struct ApiDeviceRequest {
    #[serde(default, rename = "Driver")]
    driver: String,
}

#[derive(Debug, Default, Deserialize)]
struct ApiInspectNetworks {
    #[serde(default, rename = "Networks")]
    networks: BTreeMap<String, Option<ApiEndpoint>>,
}

#[derive(Debug, Default, Deserialize)]
struct ApiEndpoint {
    #[serde(default, rename = "NetworkID")]
    network_id: String,
}

#[derive(Debug, Default, Deserialize)]
struct ApiInspectMount {
    #[serde(default, rename = "Type")]
    kind: String,
    #[serde(default, rename = "Name")]
    name: String,
    #[serde(default, rename = "Source")]
    source: String,
    #[serde(default, rename = "Destination")]
    destination: String,
    #[serde(default, rename = "RW")]
    rw: bool,
}

pub(crate) async fn inspect_raw(
    session: &EngineSession,
    id_or_name: &str,
) -> Result<ApiInspectResponse, ContainerError> {
    let path = format!("/containers/{}/json", encode_seg(id_or_name));
    let resp = session
        .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, &format!("inspect {id_or_name}"))?;
    serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid inspect JSON: {e}")))
}

pub async fn inspect_container(
    session: &EngineSession,
    slug: &str,
    instance: u32,
) -> Result<ContainerDetails, ContainerError> {
    let name = container_name(slug, instance);
    let raw = inspect_raw(session, &name).await?;
    let mut env_keys: Vec<String> = raw
        .config
        .env
        .iter()
        .map(|entry| entry.split_once('=').map(|(k, _)| k).unwrap_or(entry))
        .map(str::to_owned)
        .collect();
    env_keys.sort();
    env_keys.dedup();

    let mounts = raw
        .mounts
        .into_iter()
        .map(|m| {
            let source = if m.kind == "volume" && !m.name.is_empty() {
                m.name
            } else {
                m.source
            };
            MountSpec {
                source,
                target: m.destination,
                read_only: !m.rw,
                kind: m.kind,
            }
        })
        .collect();

    Ok(ContainerDetails {
        container_id: raw.id,
        slug: raw
            .config
            .labels
            .get(LABEL_SERVICE)
            .cloned()
            .unwrap_or_else(|| slug.to_owned()),
        name: raw.name.trim_start_matches('/').to_owned(),
        image: raw.config.image,
        image_digest: raw.image_id,
        status: raw.state.status.to_ascii_lowercase(),
        env_keys,
        labels: {
            // The network mode, for Go's onlyOnFence (runtime.go:921-940): ContainerDetails
            // has no field for it.
            let mut labels = raw.config.labels;
            labels.insert(
                LABEL_NETWORK_MODE_HINT.to_owned(),
                raw.host_config.network_mode.clone(),
            );
            labels
        },
        networks: raw.network_settings.networks.into_keys().collect(),
        mounts,
        started_at: raw.state.started_at,
    })
}

/// Inspect all Desktop-managed containers into `ContainerShape` records for R41 drift detection.
/// Mirrors Go `internal/runtime/container_drift.go:88-124`.
pub async fn container_shapes(
    session: &EngineSession,
) -> Result<Vec<ContainerShape>, ContainerError> {
    let filters = json!({
        "label": [
            format!("{LABEL_MANAGED}=true"),
            format!("{LABEL_RUNTIME}={DESKTOP_RUNTIME_LABEL}")
        ]
    })
    .to_string();
    let path = format!("/containers/json?all=1&filters={}", encode_seg(&filters));
    let resp = session
        .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, "list container shapes")?;
    let items: Vec<ApiContainerSummary> = serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid container list JSON: {e}")))?;
    let arch = get_info(session)
        .await
        .map(|i| i.architecture)
        .unwrap_or_default();

    let mut out = Vec::new();
    for item in items {
        if !is_desktop_container(&item.labels) || is_proxied(&item.labels) {
            continue;
        }
        let slug = item.labels.get(LABEL_SERVICE).cloned().unwrap_or_default();
        if slug.is_empty()
            || item
                .labels
                .get(LABEL_DEPLOYED_BY)
                .is_some_and(|v| !v.is_empty())
        {
            continue;
        }
        let Ok(raw) = inspect_raw(session, &item.id).await else {
            continue;
        };
        let instance = item
            .labels
            .get(LABEL_INSTANCE)
            .and_then(|s| s.parse::<u32>().ok())
            .map(normalize_instance)
            .unwrap_or(1);
        let mut shape = shape_from_inspect(raw);
        shape.id = item.id;
        shape.slug = slug;
        shape.instance = instance;
        shape.arch = arch.clone();
        out.push(shape);
    }
    out.sort_by(|a, b| {
        a.slug
            .cmp(&b.slug)
            .then_with(|| a.instance.cmp(&b.instance))
    });
    Ok(out)
}

fn shape_from_inspect(raw: ApiInspectResponse) -> ContainerShape {
    let mut env_keys: BTreeSet<String> = BTreeSet::new();
    for item in &raw.config.env {
        let key = item.split_once('=').map(|(k, _)| k).unwrap_or(item);
        if !key.is_empty() {
            env_keys.insert(key.to_owned());
        }
    }
    let devices: BTreeSet<String> = raw
        .host_config
        .devices
        .unwrap_or_default()
        .into_iter()
        .map(|d| d.path_in_container.trim_end_matches('/').to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    let gpu: BTreeSet<String> = raw
        .host_config
        .device_requests
        .unwrap_or_default()
        .into_iter()
        .map(|r| r.driver)
        .filter(|d| !d.is_empty())
        .collect();
    let ports: BTreeSet<String> = raw
        .host_config
        .port_bindings
        .unwrap_or_default()
        .into_keys()
        .collect();
    let mounts: BTreeSet<String> = raw
        .mounts
        .into_iter()
        .map(|m| m.destination.trim_end_matches('/').to_owned())
        .filter(|d| !d.is_empty())
        .collect();

    ContainerShape {
        id: raw.id,
        slug: String::new(),
        instance: 1,
        arch: String::new(),
        image: raw.config.image,
        cap_add: cap_names(&raw.host_config.cap_add.unwrap_or_default()),
        cap_drop: cap_names(&raw.host_config.cap_drop.unwrap_or_default()),
        privileged: raw.host_config.privileged,
        network_mode: raw.host_config.network_mode,
        runtime: raw.host_config.runtime,
        devices: devices.into_iter().collect(),
        ports: ports.into_iter().collect(),
        mounts: mounts.into_iter().collect(),
        env_keys: env_keys.into_iter().collect(),
        entrypoint: raw.config.entrypoint.unwrap_or_default(),
        gpu: gpu.into_iter().collect(),
    }
}

/// The most kept of one progress record of a pull.
const MAX_PULL_RECORD: usize = 1 << 20;
/// The most kept of the answer to a refused pull.
const MAX_REFUSAL: usize = 64 << 10;

/// Reads a pull's progress one record (a line) at a time and keeps no more than the record it
/// is in, so a long pull costs no more memory than a short one.
struct PullRecords<'a> {
    image: &'a str,
    record: Vec<u8>,
    /// The first record that says the pull failed, or that is too long to be one.
    failed: Result<(), ContainerError>,
}

impl<'a> PullRecords<'a> {
    fn new(image: &'a str) -> Self {
        Self {
            image,
            record: Vec::new(),
            failed: Ok(()),
        }
    }

    /// Take the next piece of the answer; `false` once the pull is known to have failed.
    fn push(&mut self, chunk: &[u8]) -> bool {
        for part in chunk.split_inclusive(|&b| b == b'\n') {
            if self.record.len() + part.len() > MAX_PULL_RECORD {
                self.failed = Err(ContainerError::Failed(format!(
                    "pull {} failed: Docker sent a progress record that is too long",
                    self.image
                )));
                return false;
            }
            self.record.extend_from_slice(part);
            if part.ends_with(b"\n") && !self.end_record() {
                return false;
            }
        }
        true
    }

    fn end_record(&mut self) -> bool {
        self.failed = check_pull_stream_errors(&self.record, self.image);
        self.record.clear();
        self.failed.is_ok()
    }

    /// The last record may have no line end.
    fn finish(mut self) -> Result<(), ContainerError> {
        if self.failed.is_ok() {
            self.end_record();
        }
        self.failed
    }
}

/// Pull an image, reading its progress record by record for embedded errors (M4). A failed
/// pull ends at the record that says so: the connection under the rest of the answer is given
/// up, and the session's next request follows the rules of [`EngineSession::stream`].
pub async fn pull_image(session: &EngineSession, image: &str) -> Result<String, ContainerError> {
    let path = format!("/images/create?fromImage={}", encode_seg(image));
    let mut records = PullRecords::new(image);
    // A refused pull says why at the start of its answer.
    let mut head = Vec::new();
    let status = session
        .stream(Method::POST, &path, PULL_TIMEOUT, &mut |chunk| {
            let room = MAX_REFUSAL - head.len();
            head.extend_from_slice(&chunk[..chunk.len().min(room)]);
            records.push(chunk)
        })
        .await
        .map_err(map_transport_err)?;
    let answer = HttpResponse {
        status,
        headers: Default::default(),
        body: head.into(),
    };
    check_status(&answer, &format!("pull {image}"))?;
    records.finish()?;
    let digest = local_image_digest(session, image)
        .await?
        .unwrap_or_default();
    Ok(digest)
}

/// Inspect a Docker NDJSON pull response body for `{"error": ...}` or `{"errorDetail": {"message": ...}}`.
pub fn check_pull_stream_errors(body: &[u8], image: &str) -> Result<(), ContainerError> {
    for line in body.split(|&b| b == b'\n') {
        let trimmed = line.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_slice::<Value>(trimmed) else {
            continue;
        };
        if let Some(err_msg) = val
            .get("error")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                val.get("errorDetail")
                    .and_then(|d| d.get("message"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
            })
        {
            return Err(ContainerError::Failed(format!(
                "pull {image} failed: {}",
                err_msg.trim()
            )));
        }
    }
    Ok(())
}

pub async fn local_image_digest(
    session: &EngineSession,
    image: &str,
) -> Result<Option<String>, ContainerError> {
    let path = format!("/images/{}/json", encode_seg(image));
    let resp = session
        .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    if resp.status == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    check_status(&resp, &format!("inspect image {image}"))?;
    #[derive(Deserialize)]
    struct ImageInspect {
        #[serde(default, rename = "Id")]
        id: String,
        #[serde(default, rename = "RepoDigests")]
        repo_digests: Vec<String>,
    }
    let parsed: ImageInspect = serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid image inspect JSON: {e}")))?;
    if let Some(rd) = parsed.repo_digests.first()
        && let Some((_, digest)) = rd.split_once('@')
        && !digest.is_empty()
    {
        return Ok(Some(digest.to_owned()));
    }
    if parsed.id.is_empty() {
        Ok(None)
    } else {
        Ok(Some(parsed.id))
    }
}

pub async fn remote_image_digest(
    session: &EngineSession,
    image: &str,
) -> Result<Option<String>, ContainerError> {
    let path = format!("/distribution/{}/json", encode_seg(image));
    let resp = session
        .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    if resp.status == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    check_status(&resp, &format!("distribution {image}"))?;
    #[derive(Deserialize)]
    struct DistInspect {
        #[serde(default, rename = "Descriptor")]
        descriptor: DistDescriptor,
    }
    #[derive(Default, Deserialize)]
    struct DistDescriptor {
        #[serde(default)]
        digest: String,
    }
    let parsed: DistInspect = serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid distribution JSON: {e}")))?;
    if parsed.descriptor.digest.is_empty() {
        Ok(None)
    } else {
        Ok(Some(parsed.descriptor.digest))
    }
}

async fn rename_container(
    session: &EngineSession,
    id_or_name: &str,
    new_name: &str,
) -> Result<(), ContainerError> {
    let path = format!(
        "/containers/{}/rename?name={}",
        encode_seg(id_or_name),
        encode_seg(new_name)
    );
    let resp = session
        .request(Method::POST, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, &format!("rename {id_or_name} -> {new_name}"))
}

#[derive(Debug, Default, Deserialize)]
struct ImageInspectResp {
    #[serde(default, rename = "Id")]
    id: String,
    #[serde(default, rename = "RepoDigests")]
    repo_digests: Vec<String>,
    #[serde(default, rename = "Config")]
    config: Option<ImageConfig>,
}

/// Whether `expect`, the build an update's check found, is this pulled image. Go keeps the
/// image ID through the check (imageupdate.go:120-134 `LatestID`, app_image_updates.go:281
/// `ExpectImage: newImage`) and compares IDs (runtime.go:438). The Desktop check only has
/// what `pull` returns (`local_image_digest`: the registry digest of `RepoDigests`, or the
/// ID when the image has none), so either names the same build.
fn is_expected_build(expect: &str, id: &str, repo_digests: &[String]) -> bool {
    expect == id
        || repo_digests
            .iter()
            .filter_map(|rd| rd.split_once('@'))
            .any(|(_, digest)| !digest.is_empty() && digest == expect)
}

#[derive(Debug, Default, Deserialize)]
struct ImageConfig {
    #[serde(default, rename = "Entrypoint")]
    entrypoint: Option<Vec<String>>,
    #[serde(default, rename = "Cmd")]
    cmd: Option<Vec<String>>,
}

/// What a pulled image runs, and its ID. A daemon that cannot describe the image it just
/// pulled stops the deploy (Go `runtime.go:417-427`).
async fn inspect_image_config(
    session: &EngineSession,
    image: &str,
) -> Result<(ImageInspectResp, Vec<String>, Vec<String>), ContainerError> {
    let path = format!("/images/{}/json", encode_seg(image));
    let resp = session
        .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, &format!("could not inspect image {image}"))?;
    let mut parsed: ImageInspectResp = serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid image inspect JSON: {e}")))?;
    let Some(cfg) = parsed.config.take() else {
        return Err(ContainerError::Failed(format!(
            "the container runtime did not describe image {image}"
        )));
    };
    Ok((
        parsed,
        cfg.entrypoint.unwrap_or_default(),
        cfg.cmd.unwrap_or_default(),
    ))
}

/// [`check_status`] for a request by ID, told by the name that the user knows. `gated`: see
/// [`needs_a_deploy`].
fn check_by_name(
    resp: &HttpResponse,
    what: &str,
    id: &str,
    name: &str,
    gated: bool,
) -> Result<(), ContainerError> {
    let done = check_status(resp, &format!("{what} {name}")).map_err(|e| by_name(e, id, name));
    match done {
        Err(ContainerError::NotFound(why)) if gated && why.contains("No such container") => Err(
            ContainerError::NotFound(format!("{what} {name}: it was replaced, try again")),
        ),
        Err(e) if gated => Err(needs_a_deploy(e)),
        done => done,
    }
}

fn by_name(err: ContainerError, id: &str, name: &str) -> ContainerError {
    if id.is_empty() {
        return err;
    }
    let named = |why: String| why.replace(id, name);
    match err {
        ContainerError::NotFound(why) => ContainerError::NotFound(named(why)),
        ContainerError::Conflict(why) => ContainerError::Conflict(named(why)),
        ContainerError::Failed(why) => ContainerError::Failed(named(why)),
        err => err,
    }
}

/// A container that runs only behind the LAN fence is for one network, by its ID. When that
/// one is gone, only a new deploy puts it on the network that is filtered now.
fn needs_a_deploy(err: ContainerError) -> ContainerError {
    match err {
        ContainerError::NotFound(why) | ContainerError::Failed(why)
            if why.contains("network ") && why.contains(" not found") =>
        {
            not_on_network(format!("{why}. Deploy it again"))
        }
        err => err,
    }
}

fn not_on_network(message: String) -> ContainerError {
    ContainerError::Refused(RouteError {
        code: NOT_ON_NETWORK,
        message,
    })
}

/// Docker network the LAN fence hands out (Go `FenceNetwork`, `lanfence.go:78`).
pub const FENCE_NETWORK: &str = "cashpilot-isolated";

/// DNS servers of a fenced container (Go `fenceDNS`, `lanfence.go:114`, set by `isolate`).
pub const FENCE_DNS: [&str; 2] = ["1.1.1.1", "9.9.9.9"];

/// Internal label the engine's `inspect` adds with the container's `HostConfig.NetworkMode`,
/// so a caller can apply Go's `onlyOnFence`. `desktop-services` also sets it on a spec, so a
/// runtime that echoes spec labels reports the mode the container was created with.
pub const LABEL_NETWORK_MODE_HINT: &str = "cashpilot.internal.network_mode";

/// Why a container is not on the fenced network alone, or `None` (Go `onlyOnFence`,
/// `runtime.go:921-940`). `network_mode` is `None` when the runtime did not say.
pub fn only_on_fence(network_mode: Option<&str>, networks: &[String]) -> Option<String> {
    let mode = network_mode.unwrap_or("");
    if mode != FENCE_NETWORK {
        return Some(format!("its network mode is {mode:?}"));
    }
    if let Some(other) = networks.iter().find(|n| n.as_str() != FENCE_NETWORK) {
        return Some(format!("it is also attached to {other}"));
    }
    if !networks.iter().any(|n| n == FENCE_NETWORK) {
        return Some(format!("it is not attached to {FENCE_NETWORK}"));
    }
    None
}

/// Whether a container runs only behind the LAN fence: its own label says so, or its service
/// is one that does.
fn runs_behind_fence(labels: &BTreeMap<String, String>, gate: StartGate<'_>) -> bool {
    gate.fence_network.is_some() || labelled_gated(labels)
}

fn labelled_gated(labels: &BTreeMap<String, String>) -> bool {
    labels.get(LABEL_FENCE_GATED).map(String::as_str) == Some("true")
}

/// A container that runs only behind the LAN fence starts only while Docker shows it on the
/// network that is filtered now, by its ID, and on no other.
fn check_filtered(gate: StartGate<'_>, c: &ApiInspectResponse) -> Result<(), ContainerError> {
    if !runs_behind_fence(&c.config.labels, gate) {
        return Ok(());
    }
    let on = &c.network_settings.networks;
    let names: Vec<String> = on.keys().cloned().collect();
    let problem = match only_on_fence(Some(c.host_config.network_mode.as_str()), &names) {
        Some(problem) => problem,
        None => match (
            gate.fence_network,
            on.get(FENCE_NETWORK).and_then(Option::as_ref),
        ) {
            (Some(net), Some(at)) if !net.id.is_empty() && at.network_id == net.id => {
                return Ok(());
            }
            _ => format!(
                "Docker does not show it on the {FENCE_NETWORK} network that is filtered now"
            ),
        },
    };
    Err(not_on_network(format!(
        "it runs only behind the LAN fence, but {problem}. Deploy it again"
    )))
}

fn instance_of(labels: &BTreeMap<String, String>) -> u32 {
    labels
        .get(LABEL_INSTANCE)
        .and_then(|s| s.parse::<u32>().ok())
        .map(normalize_instance)
        .unwrap_or(1)
}

/// Settle `name`'s set-aside container, if a deploy that did not finish left one of this
/// copy of this service (Go `recoverSetAside`, `setaside.go:121-196`):
/// - nothing holds `name`: the old container gets its name back, stopped;
/// - a deploy did not see its replacement through (`mark`): the replacement goes, made,
///   running or gone, and the old one comes back and runs again if it ran before (a
///   fence-gated one is left stopped for the fence guard). The replacement is the container
///   whose ID the mark has. Any other holder of `name`: an error, and nothing is changed;
/// - a recorded undo, a mark that cannot be read, or an old container that Docker does not
///   describe: an error, and nothing is changed;
/// - a replacement that never started holds it: that one goes, the old one comes back;
/// - a replacement that started holds it: the old container goes, its volumes stay.
///
/// Anything not ours is left alone. `gate` decides whether the old container may run again:
/// refused, it stays stopped under its name, with its volumes. Returns what was done, `""`
/// for nothing, and whether the old container is back but may not run now.
pub async fn recover_set_aside(
    session: &EngineSession,
    name: &str,
    mark: Unfinished,
    gate: StartGate<'_>,
) -> Result<(String, bool), ContainerError> {
    let nothing = Ok((String::new(), false));
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    let left = match inspect_raw(session, &aside).await {
        Ok(c) => c,
        Err(ContainerError::NotFound(_)) => return nothing,
        Err(err) => return Err(err),
    };
    let left_labels = &left.config.labels;
    let slug = left_labels.get(LABEL_SERVICE).filter(|s| !s.is_empty());
    let Some(slug) = slug else {
        // With a mark this can be the old container, so the mark has to stay.
        if mark != Unfinished::No && (left_labels.is_empty() || is_desktop_container(left_labels)) {
            return Err(ContainerError::Failed(format!(
                "Docker did not say what {aside} is, and an earlier deploy of {name} did not finish, so nothing was changed. Try again"
            )));
        }
        return nothing;
    };
    if !is_desktop_container(left_labels)
        || is_proxied(left_labels)
        || container_name(slug, instance_of(left_labels)) != name
    {
        return nothing;
    }
    if mark == Unfinished::Other {
        return Err(ContainerError::Conflict(format!(
            "An earlier deploy of {name} is still being undone, so nothing was changed: {name} and {aside} are kept as they are. Start CashPilot Desktop again to let it finish, then deploy again. If it cannot finish, choose Remove for this service, keep its data, and deploy it again"
        )));
    }
    let held = match inspect_raw(session, name).await {
        Ok(held) => {
            if is_other_cashpilot_container(&held.config.labels) {
                return Err(ContainerError::Conflict(format!(
                    "container {name} is managed by another CashPilot instance"
                )));
            }
            check_desktop_owned(name, &held.config.labels)?;
            let hl = &held.config.labels;
            if is_proxied(hl)
                || hl.get(LABEL_SERVICE) != left_labels.get(LABEL_SERVICE)
                || instance_of(hl) != instance_of(left_labels)
            {
                if mark != Unfinished::No {
                    return Err(ContainerError::Conflict(unproven_replacement(name, &aside)));
                }
                return nothing;
            }
            Some(held)
        }
        Err(ContainerError::NotFound(_)) => None,
        Err(err) => return Err(err),
    };
    if let Unfinished::Deploy { ran, made } = mark {
        if let Some(held) = &held {
            if made.as_deref() != Some(held.id.as_str()) {
                return Err(ContainerError::Conflict(unproven_replacement(name, &aside)));
            }
            remove_container_by_name(session, &held.id, true, false)
                .await
                .map_err(|e| {
                    ContainerError::Failed(format!(
                        "could not remove {name}, which a deploy made and did not see through: {e}"
                    ))
                })?;
        }
        rename_container(session, &left.id, name)
            .await
            .map_err(|e| {
                ContainerError::Failed(format!("could not put {aside} back as {name}: {e}"))
            })?;
        let mut note = format!(
            "Undid the update of {name}, which did not finish, so the previous container is back."
        );
        let mut kept_stopped = false;
        if !ran {
            note.push_str(" It is stopped, as it was.");
        } else if !runs_behind_fence(left_labels, gate) {
            let gate = gate.for_the_old_one();
            match start_direct(session, gate, slug, name, &left.id, None).await {
                Ok(()) => {}
                // The undo is complete: the old container is where it belongs, stopped.
                Err(ContainerError::Refused(why)) => {
                    note.push_str(&format!(" It is kept stopped: {why}"));
                    kept_stopped = true;
                }
                Err(e) => {
                    return Err(ContainerError::Failed(format!(
                        "The previous container was put back but could not be started again ({e})"
                    )));
                }
            }
        }
        return Ok((note, kept_stopped));
    }
    if let Some(held) = &held {
        if held.state.up().is_none() {
            return Err(ContainerError::Failed(format!(
                "Docker did not say the state of {name}, so nothing was changed: {name} and {aside} are kept as they are"
            )));
        }
        if !held.state.never_started() {
            // Not forced: one that runs is not a leftover.
            remove_container_by_name(session, &left.id, false, false)
                .await
                .map_err(|e| {
                    ContainerError::Failed(format!(
                        "could not remove {aside}, left by a deploy that did not finish: {e}"
                    ))
                })?;
            let note = format!(
                "Removed {aside}, the container a deploy that did not finish had replaced. Its volumes were kept."
            );
            return Ok((note, false));
        }
        remove_container_by_name(session, &held.id, false, false)
            .await
            .map_err(|e| {
                ContainerError::Failed(format!(
                    "could not remove {name}, which a deploy that did not finish made and never started: {e}"
                ))
            })?;
    }
    rename_container(session, &left.id, name)
        .await
        .map_err(|e| {
            ContainerError::Failed(format!("could not put {aside} back as {name}: {e}"))
        })?;
    let note = format!(
        "Put back {name}, which a deploy that did not finish had set aside as {aside}. It is stopped."
    );
    Ok((note, false))
}

/// Remove `name`'s set-aside container, if a deploy that did not finish left one of this
/// copy of this service (Go `removeSetAside`, `setaside.go:201-220`). A removal of the
/// service calls it, or the next deploy would put it back.
pub async fn remove_set_aside(
    session: &EngineSession,
    name: &str,
    volumes: bool,
) -> Result<(), ContainerError> {
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    let left = match inspect_raw(session, &aside).await {
        Ok(c) => c,
        Err(ContainerError::NotFound(_)) => return Ok(()),
        Err(err) => return Err(err),
    };
    let labels = &left.config.labels;
    let Some(slug) = labels.get(LABEL_SERVICE) else {
        return Ok(());
    };
    if !is_desktop_container(labels)
        || is_proxied(labels)
        || container_name(slug, instance_of(labels)) != name
    {
        return Ok(());
    }
    remove_container_by_name(session, &left.id, true, volumes)
        .await
        .map_err(|e| {
            ContainerError::Failed(format!(
                "could not remove {aside}, the container a deploy that did not finish had set aside: {e}"
            ))
        })
}

/// What a deploy needs from its engine beyond the spec: the settling marks and the timing of
/// a check period.
#[derive(Clone, Copy)]
pub struct DeployContext<'a> {
    pub settling: &'a SettlingMarks,
    pub timing: &'a SettleTiming,
    /// Asked after the pull and again right before each start of this deploy.
    pub gate: StartGate<'a>,
    /// The caller's cancellation. Checked between steps: before the wallet write and the
    /// set-aside, after the stop, before the create, after the create, before and after the
    /// start, and between check-period looks. A request already sent always gets its
    /// answer, so an undo runs on a live connection. Go cuts the request and cleans up on a
    /// new pooled connection instead (runtime.go:585-616, :626-646); the result is the same.
    pub cancel: &'a tokio_util::sync::CancellationToken,
}

impl DeployContext<'_> {
    fn check_cancel(&self) -> Result<(), ContainerError> {
        if self.cancel.is_cancelled() {
            Err(ContainerError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// The container a deploy set aside, and how to put it back.
struct SetAside<'a> {
    old: ApiInspectResponse,
    was_running: bool,
    /// The service of the deploy, and what decides whether the old one may run again.
    slug: &'a str,
    gate: StartGate<'a>,
}

/// Put the set-aside container back under `name` and start it if it ran (Go `putBack`,
/// `setaside.go:267-296`). Returns what became of it. Its mark goes once it has its name.
async fn put_back(
    session: &EngineSession,
    settling: &SettlingMarks,
    aside: &SetAside<'_>,
    name: &str,
) -> String {
    let set_aside_name = format!("{name}{SET_ASIDE_SUFFIX}");
    let now = match inspect_raw(session, &aside.old.id).await {
        Ok(now) => now,
        Err(err) => {
            return format!(
                "The previous container could not be checked ({err}): it is kept, stopped, as {set_aside_name} or {name}, with its data. Deploy again"
            );
        }
    };
    let renamed = now.name.trim_start_matches('/') != name;
    if renamed && let Err(err) = rename_container(session, &aside.old.id, name).await {
        return format!(
            "The previous container could not be put back ({err}): it is kept, stopped, as {set_aside_name}, with its data. Rename it back to {name}, or deploy again"
        );
    }
    if let Err(err) = settling.clear(name) {
        // It has its name, so a mark that stays has nothing to undo. The next deploy tries again.
        return format!(
            "{}. {err}",
            start_old(session, aside, name, now, renamed).await
        );
    }
    start_old(session, aside, name, now, renamed).await
}

/// Start the old container again, which has its name, if it ran before.
async fn start_old(
    session: &EngineSession,
    aside: &SetAside<'_>,
    name: &str,
    mut now: ApiInspectResponse,
    renamed: bool,
) -> String {
    if !aside.was_running {
        return "The previous container was put back and is stopped, as it was".to_owned();
    }
    // What it was attached to before the rename is no proof of what it is attached to now.
    if renamed && runs_behind_fence(&now.config.labels, aside.gate) {
        now = match inspect_raw(session, &aside.old.id).await {
            Ok(now) => now,
            Err(err) => {
                return format!(
                    "The previous container was put back and is kept stopped: it could not be checked ({err})"
                );
            }
        };
    }
    match start_direct(
        session,
        aside.gate,
        aside.slug,
        name,
        &aside.old.id,
        Some(&now),
    )
    .await
    {
        Ok(()) => "The previous container was put back and is running again".to_owned(),
        Err(ContainerError::Refused(why)) => {
            format!("The previous container was put back and is kept stopped: {why}")
        }
        Err(err) => {
            format!("The previous container was put back but could not be started again ({err})")
        }
    }
}

/// Docker's refusal of a replacement, with what became of the container it was to replace
/// (Go `refusedReplacement`, `setaside.go:300-307`).
/// The reason an error carries, without the variant's `Display` lead ("container operation
/// failed: "). Go wraps the reason itself (`fmt.Errorf("%w. %s", ...)`, runtime.go:629-646,
/// and `ImageUpdateUndone.Error`, imageupdate.go:171-176), so the user reads it once.
pub(crate) fn reason_of(err: &ContainerError) -> String {
    match err {
        ContainerError::NotFound(msg)
        | ContainerError::Unavailable(msg)
        | ContainerError::Conflict(msg)
        | ContainerError::Busy(msg)
        | ContainerError::NotHeld(msg)
        | ContainerError::Timeout(msg)
        | ContainerError::Failed(msg) => msg.clone(),
        ContainerError::VolumesLeft(volumes) => volumes.join("; "),
        other => other.to_string(),
    }
}

fn refused(err: ContainerError, restored: &str) -> ContainerError {
    let text = format!("{}. {restored}.", reason_of(&err).trim_end_matches('.'));
    match err {
        ContainerError::Conflict(_) => ContainerError::Conflict(text),
        ContainerError::NotFound(_) => ContainerError::NotFound(text),
        ContainerError::Timeout(_) => ContainerError::Timeout(text),
        ContainerError::VolumesLeft(_) => ContainerError::VolumesLeft(vec![text]),
        _ => ContainerError::Failed(text),
    }
}

/// Undo a replacement Docker refused or that failed its check: the new container (when
/// made) goes and the old one comes back (Go `rollBack`, `runtime.go:629-646`).
async fn roll_back(
    session: &EngineSession,
    settling: &SettlingMarks,
    err: ContainerError,
    created_id: Option<&str>,
    aside: Option<&SetAside<'_>>,
    name: &str,
) -> ContainerError {
    if let Some(id) = created_id
        && let Err(rm_err) = remove_container_by_name(session, id, true, false).await
        && aside.is_some()
    {
        return refused(
            err,
            &format!(
                "The previous container is kept, stopped, as {name}{SET_ASIDE_SUFFIX}, because the new one could not be removed ({rm_err})"
            ),
        );
    }
    match aside {
        None => err,
        Some(aside) => {
            let restored = put_back(session, settling, aside, name).await;
            refused(err, &restored)
        }
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub async fn deploy_container(
    session: &EngineSession,
    spec: &DeploySpec,
    progress: &(dyn Fn(&str) + Send + Sync),
    ctx: DeployContext<'_>,
) -> Result<ContainerInfo, ContainerError> {
    let mut kept_stopped = String::new();
    let deployed = deploy_over(session, spec, progress, ctx, &mut kept_stopped).await;
    match deployed {
        Err(err) if !kept_stopped.is_empty() => {
            Err(refused(err, kept_stopped.trim_end_matches('.')))
        }
        done => done,
    }
}

/// `kept_stopped` gets the reason when an earlier container came back but may not run now: a
/// deploy that then fails leaves the user with that one, and says so.
async fn deploy_over(
    session: &EngineSession,
    spec: &DeploySpec,
    progress: &(dyn Fn(&str) + Send + Sync),
    ctx: DeployContext<'_>,
    kept_stopped: &mut String,
) -> Result<ContainerInfo, ContainerError> {
    let inst = normalize_instance(spec.instance);
    let name = container_name(&spec.slug, inst);
    let is_custom = spec.slug.starts_with("custom-");

    // 1. Validate devices against allowlist BEFORE touching any running container (M6, N3).
    let mut devices = Vec::with_capacity(spec.devices.len());
    for raw in &spec.devices {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        let parts: Vec<&str> = entry.split(':').collect();
        let host_path = parts[0].trim().trim_end_matches('/');
        if host_path.is_empty() {
            return Err(ContainerError::Failed(format!(
                "device {entry:?} declares no host path"
            )));
        }
        let allowed = is_allowed_device(host_path)
            || (!is_custom
                && inst == 1
                && (is_allowed_render_node(host_path)
                    || host_path == KFD_DEVICE
                    || is_serial_device(host_path)));
        if !allowed {
            return Err(ContainerError::Failed(format!(
                "device {host_path:?} is not in the runtime device allowlist"
            )));
        }
        let container_path = parts
            .get(1)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(host_path);
        let default_perms = if is_serial_device(host_path) {
            "rw"
        } else {
            "rwm"
        };
        let perms = parts
            .get(2)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(default_perms);
        devices.push(json!({
            "PathOnHost": host_path,
            "PathInContainer": container_path,
            "CgroupPermissions": perms
        }));
    }

    // 2. Validate GPU requests and env (M7).
    let has_nvidia = spec
        .gpus
        .iter()
        .any(|g| g.to_ascii_lowercase().starts_with("nvidia"));
    if (has_nvidia || !spec.gpus.is_empty()) && (is_custom || inst > 1) {
        return Err(ContainerError::Failed(
            "GPU grants are not permitted for custom services or secondary copies".to_owned(),
        ));
    }
    let mut env_map = spec.env.clone();
    // The wallet's phrases reach the engine in reserved keys and never a container
    // (Go buildEnv drops a seed_file item, runtime.go:1641-1645).
    let pasted_phrase = env_map.remove(ENV_WALLET_PHRASE).unwrap_or_default();
    let stored_phrase = env_map.remove(ENV_WALLET_STORED).unwrap_or_default();
    stamp_gpu_env(&mut env_map, has_nvidia).map_err(ContainerError::Failed)?;

    // 3. Extract and validate internal hints (resources, entrypoint, runtime, disable_init)
    //    BEFORE touching any running container (Go runtime.go:340-347, 1787-1804, 2012-2041).
    let mut labels = spec.labels.clone();
    let mem_limit_bytes = match labels.remove(LABEL_MEM_LIMIT_HINT) {
        Some(v) if !v.trim().is_empty() => Some(
            parse_memory_bytes(&v)
                .map_err(|e| ContainerError::Failed(format!("invalid mem_limit {v:?}: {e}")))?,
        ),
        _ => None,
    };
    let mem_reservation_bytes =
        match labels.remove(LABEL_MEM_RESERVATION_HINT) {
            Some(v) if !v.trim().is_empty() => Some(parse_memory_bytes(&v).map_err(|e| {
                ContainerError::Failed(format!("invalid mem_reservation {v:?}: {e}"))
            })?),
            _ => None,
        };
    let oom_score_adj: Option<i64> =
        match labels.remove(LABEL_OOM_SCORE_ADJ_HINT) {
            Some(v) if !v.trim().is_empty() => Some(v.trim().parse::<i64>().map_err(|e| {
                ContainerError::Failed(format!("invalid oom_score_adj {v:?}: {e}"))
            })?),
            _ => None,
        };
    let cpu_shares: Option<i64> = match labels.remove(LABEL_CPU_SHARES_HINT) {
        Some(v) if !v.trim().is_empty() => {
            let shares = v
                .trim()
                .parse::<i64>()
                .map_err(|e| ContainerError::Failed(format!("invalid cpu_shares {v:?}: {e}")))?;
            if !(2..=262_144).contains(&shares) {
                return Err(ContainerError::Failed(format!(
                    "invalid cpu_shares {shares}: must be between 2 and 262144"
                )));
            }
            Some(shares)
        }
        _ => None,
    };
    let entrypoint: Vec<String> = match labels.remove(LABEL_ENTRYPOINT_HINT) {
        Some(v) if !v.trim().is_empty() => serde_json::from_str(&v)
            .map_err(|e| ContainerError::Failed(format!("invalid entrypoint hint: {e}")))?,
        _ => Vec::new(),
    };
    let want_runtime = labels
        .remove(LABEL_RUNTIME_HINT)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let disable_init = labels
        .remove(LABEL_DISABLE_INIT_HINT)
        .is_some_and(|v| v == "true");
    let signals: Vec<SettleSignal> = match labels.remove(LABEL_HEALTH_SIGNALS_HINT) {
        Some(v) if !v.trim().is_empty() => serde_json::from_str(&v)
            .map_err(|e| ContainerError::Failed(format!("invalid health signals hint: {e}")))?,
        _ => Vec::new(),
    };
    let seed_hint: Option<SeedFileHint> = match labels.remove(LABEL_SEED_FILE_HINT) {
        Some(v) if !v.trim().is_empty() => Some(
            serde_json::from_str(&v)
                .map_err(|e| ContainerError::Failed(format!("invalid seed_file hint: {e}")))?,
        ),
        _ => None,
    };
    let wallet_mode = labels.remove(LABEL_WALLET_MODE_HINT).unwrap_or_default();
    if let Some(hint) = &seed_hint {
        env_map.remove(&hint.env_key);
        if inst == 1 {
            check_wallet_request(hint, &wallet_mode, &pasted_phrase)?;
        }
    }
    let fence_id = if runs_behind_fence(&labels, ctx.gate) {
        let net = ctx.gate.fence_network;
        let id = net.map(|net| net.id).filter(|id| !id.is_empty());
        if id.is_none() || spec.network.as_deref() != Some(FENCE_NETWORK) {
            return Err(not_on_network(format!(
                "{name} runs only behind the LAN fence, but the network that is filtered now is not known. The running container was not touched"
            )));
        }
        id
    } else {
        None
    };
    // Strip any other internal hints so they never leak onto container labels.
    labels.retain(|k, _| !k.starts_with("cashpilot.internal."));

    // 4. Check daemon OSType and runtimes (M6, M7, N3 checkRuntime).
    let info = get_info(session).await.ok();
    let os_type = info
        .as_ref()
        .map(|i| i.os_type.to_ascii_lowercase())
        .unwrap_or_default();
    if has_nvidia && !os_type.is_empty() && os_type != "linux" {
        return Err(ContainerError::Failed(format!(
            "GPU grants require a Linux Docker daemon (found {os_type})"
        )));
    }
    if !want_runtime.is_empty() {
        // Go checkRuntime (runtime.go:1787-1804): a daemon that does not say which runtimes
        // it has is refused too, since the create would fail after the removal.
        let Some(di) = info.as_ref().filter(|di| !di.runtimes.is_empty()) else {
            return Err(ContainerError::Failed(format!(
                "{} runs only under the {want_runtime} runtime, and the container runtime did not say which runtimes it has. The running container was not touched",
                spec.slug
            )));
        };
        if !di.runtimes.contains_key(&want_runtime) {
            let have: Vec<&str> = di.runtimes.keys().map(String::as_str).collect();
            return Err(ContainerError::Failed(format!(
                "service {} requires runtime {want_runtime:?}, but daemon only provides [{}]",
                spec.slug,
                have.join(", ")
            )));
        }
    }
    let linux_daemon = os_type.is_empty() || os_type == "linux";

    // 5. Pull image, propagate NDJSON errors (M4), and inspect image PID 1 (N4).
    progress(&format!("Pulling {}", spec.image));
    // Go pulls with the deploy's ctx (runtime.go:423, 1530-1531): a cancel aborts the pull,
    // before anything is changed.
    tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => return Err(ContainerError::Cancelled),
        pulled = pull_image(session, &spec.image) => pulled?,
    };
    let (pulled, img_ep, img_cmd) = inspect_image_config(session, &spec.image).await?;
    let pulled_id = pulled.id;
    if let Some(expect) = spec.expect_image.as_deref().filter(|e| !e.is_empty())
        && !is_expected_build(expect, &pulled_id, &pulled.repo_digests)
    {
        // Go go.runtime.update.moved (runtime.go:435-437).
        return Err(ContainerError::Conflict(format!(
            "The tag {} moved to another build after the check. Nothing changed; the next check tries it",
            spec.image
        )));
    }
    if boots_init_system(&img_ep, &img_cmd, &entrypoint, &spec.command) {
        return Err(ContainerError::Failed(format!(
            "image {} boots an OS init system as PID 1 and cannot run under Desktop hardening",
            spec.image
        )));
    }
    let own_init = disable_init || brings_own_init(&img_ep, &img_cmd, &entrypoint, &spec.command);

    ctx.check_cancel()?;
    // The pull can take minutes: a deploy that may not start any more changes nothing.
    ctx.gate.check(&spec.slug)?;
    // 6. Settle a leftover `<name>-replaced` from a deploy that did not finish, an image
    //    update cut off in its check period included (N7; Go runtime.go:497-506, setaside.go).
    let (note, stays_stopped) =
        recover_set_aside(session, &name, ctx.settling.unfinished(&name), ctx.gate).await?;
    if stays_stopped {
        kept_stopped.clone_from(&note);
    }
    ctx.settling.clear(&name).map_err(ContainerError::Failed)?;
    if !note.is_empty() {
        progress(&note);
    }

    // 7. Inspect existing container and check ownership (M5, N7).
    let existing = match inspect_raw(session, &name).await {
        Ok(c) => Some(c),
        Err(ContainerError::NotFound(_)) => None,
        Err(err) => return Err(err),
    };
    if let Some(expected) = &spec.expected_container {
        let actual = existing.as_ref().map(|e| e.id.as_str());
        if actual != Some(expected.as_str()) {
            return Err(ContainerError::Conflict(format!(
                "expected container {expected}, found {actual:?}"
            )));
        }
    }
    // Go runtime.go:529-533: an update replaces only a copy that runs.
    if spec.settle_seconds > 0
        && let Some(ex) = &existing
        && ex.state.running != Some(true)
        && !ex.state.status.eq_ignore_ascii_case("running")
    {
        return Err(ContainerError::Conflict(format!(
            "{name} is not running, and an update would start it. Nothing changed"
        )));
    }
    if spec.create_only && existing.is_some() {
        return Err(ContainerError::Conflict(format!(
            "container {name} already exists"
        )));
    }
    if let Some(ref ex) = existing {
        if is_other_cashpilot_container(&ex.config.labels) {
            return Err(ContainerError::Conflict(format!(
                "container {name} is managed by another CashPilot instance and was left running"
            )));
        }
        // Go runtime.go:1611-1620: refuse another service/copy's container, allow replacing unlabelled hand-made containers.
        if let Some(owner) = other_owner(&ex.config.labels, &spec.slug, inst) {
            return Err(ContainerError::Conflict(format!(
                "container name {name} is already owned by {owner}"
            )));
        }
    }

    // Check that `<name>-replaced` is not held by a foreign container (Go runtime.go:550-558).
    let aside_name = format!("{name}{SET_ASIDE_SUFFIX}");
    if existing.is_some() {
        match inspect_raw(session, &aside_name).await {
            Ok(_) => {
                return Err(ContainerError::Conflict(format!(
                    "cannot set aside {name}: backup name {aside_name} is already in use"
                )));
            }
            Err(ContainerError::NotFound(_)) => {}
            Err(err) => return Err(err),
        }
    }

    // Whether the old container runs decides if it is stopped first and started again later.
    let was_running = match &existing {
        None => false,
        Some(ex) if ex.state.up().is_some() => ex.state.runs_or_restarts(),
        Some(_) => {
            return Err(ContainerError::Failed(format!(
                "Docker did not say whether {name} runs, so it was not replaced and nothing was changed. Try again"
            )));
        }
    };

    ctx.check_cancel()?;
    // 8. The wallet goes into the volume the replacement will mount, before the running node
    //    is stopped: a wallet that cannot be settled costs nothing (Go runtime.go:568-575,
    //    647-652, 776-790).
    let wallet = match &seed_hint {
        Some(hint) if inst == 1 => {
            if spec.create_only {
                return Err(ContainerError::Failed(format!(
                    "{} keeps its wallet in a file, and a restore cannot write it. Nothing was deployed",
                    spec.slug
                )));
            }
            let live_seed = existing
                .as_ref()
                .and_then(|ex| {
                    ex.config.env.iter().find_map(|e| {
                        e.split_once('=')
                            .filter(|(k, _)| *k == hint.env_key)
                            .map(|(_, v)| v.to_owned())
                    })
                })
                .unwrap_or_default();
            Some(
                prepare_wallet(
                    session,
                    hint,
                    &wallet_mode,
                    &pasted_phrase,
                    &stored_phrase,
                    &live_seed,
                    &spec.image,
                    &name,
                    &spec.slug,
                    &spec.mounts,
                    progress,
                )
                .await?,
            )
        }
        _ => None,
    };

    let result = replace_container(
        session,
        spec,
        progress,
        ctx,
        ReplaceInput {
            name: &name,
            inst,
            is_custom,
            fence_id,
            linux_daemon,
            own_init,
            env_map,
            labels,
            devices,
            entrypoint,
            want_runtime,
            mem_limit_bytes,
            mem_reservation_bytes,
            oom_score_adj,
            cpu_shares,
            signals,
            pulled_id,
            existing,
            was_running,
        },
    )
    .await;
    match (result, &wallet) {
        (Err(err), Some(outcome)) => Err(undo_wallet(session, outcome, err).await),
        (res, _) => res,
    }
}

struct ReplaceInput<'a> {
    name: &'a str,
    inst: u32,
    is_custom: bool,
    /// The filtered network, for a container that runs only behind the LAN fence.
    fence_id: Option<&'a str>,
    linux_daemon: bool,
    own_init: bool,
    env_map: BTreeMap<String, String>,
    labels: BTreeMap<String, String>,
    devices: Vec<Value>,
    entrypoint: Vec<String>,
    want_runtime: String,
    mem_limit_bytes: Option<i64>,
    mem_reservation_bytes: Option<i64>,
    oom_score_adj: Option<i64>,
    cpu_shares: Option<i64>,
    signals: Vec<SettleSignal>,
    pulled_id: String,
    existing: Option<ApiInspectResponse>,
    /// `existing` runs.
    was_running: bool,
}

/// Build the create payload, set the running container aside, create and start the
/// replacement, watch it when the spec asks for a check period, and roll back on any
/// failure (Go `runtime.go:576-775`).
async fn replace_container(
    session: &EngineSession,
    spec: &DeploySpec,
    progress: &(dyn Fn(&str) + Send + Sync),
    ctx: DeployContext<'_>,
    input: ReplaceInput<'_>,
) -> Result<ContainerInfo, ContainerError> {
    let ReplaceInput {
        name,
        inst,
        is_custom,
        fence_id,
        linux_daemon,
        own_init,
        env_map,
        mut labels,
        devices,
        entrypoint,
        want_runtime,
        mem_limit_bytes,
        mem_reservation_bytes,
        oom_score_adj,
        cpu_shares,
        signals,
        pulled_id,
        existing,
        was_running,
    } = input;

    // 9. Build create payload (labels C3, hardening M6, init N4, GPU Count: 1 M7, resources/runtime/entrypoint N3).
    let env_vec: Vec<String> = env_map.iter().map(|(k, v)| format!("{k}={v}")).collect();
    labels.insert(LABEL_MANAGED.to_owned(), "true".to_owned());
    labels.insert(LABEL_SERVICE.to_owned(), spec.slug.clone());
    labels.insert(LABEL_VERSION.to_owned(), "1".to_owned());
    labels.insert(LABEL_RUNTIME.to_owned(), DESKTOP_RUNTIME_LABEL.to_owned());
    if inst > 1 {
        labels.insert(LABEL_INSTANCE.to_owned(), inst.to_string());
    }
    if is_custom {
        labels.insert(LABEL_CUSTOM.to_owned(), "true".to_owned());
    }

    let mut binds = Vec::new();
    for m in &spec.mounts {
        let mode = if m.read_only { ":ro" } else { "" };
        binds.push(format!("{}:{}{mode}", m.source, m.target));
    }

    // m-h: append multiple bindings to the same container port (Go runtime.go:1720).
    let mut port_bindings: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut exposed_ports = serde_json::Map::new();
    for p in &spec.ports {
        let proto = if p.protocol.is_empty() {
            "tcp"
        } else {
            &p.protocol
        };
        let key = format!("{}/{proto}", p.container_port);
        exposed_ports.insert(key.clone(), json!({}));
        port_bindings.entry(key).or_default().push(json!({
            "HostIp": p.host_ip,
            "HostPort": p.host_port.to_string()
        }));
    }
    let port_bindings_obj: serde_json::Map<String, Value> = port_bindings
        .into_iter()
        .map(|(k, v)| (k, Value::Array(v)))
        .collect();

    let device_requests: Vec<Value> = spec
        .gpus
        .iter()
        .map(|entry| {
            let (driver, count) = match entry.split_once(':') {
                Some((d, "all")) => (d, -1i64),
                Some((d, n)) => (d, n.parse::<i64>().unwrap_or(1).max(1)),
                None => (entry.as_str(), 1i64),
            };
            json!({
                "Driver": driver,
                "Count": count,
                "Capabilities": [["gpu"]]
            })
        })
        .collect();

    let mut host_config = json!({
        "Binds": binds,
    });
    if linux_daemon {
        host_config["CapDrop"] = json!(["ALL"]);
        host_config["SecurityOpt"] = json!(["no-new-privileges:true"]);
        host_config["PidsLimit"] = json!(effective_pids_limit());
        if !own_init {
            host_config["Init"] = json!(true);
        }
        if !spec.cap_add.is_empty() {
            host_config["CapAdd"] = json!(spec.cap_add);
        }
    }
    if let Some(mem) = mem_limit_bytes {
        host_config["Memory"] = json!(mem);
    }
    if let Some(res) = mem_reservation_bytes {
        host_config["MemoryReservation"] = json!(res);
    }
    if let Some(oom) = oom_score_adj {
        host_config["OomScoreAdj"] = json!(oom);
    }
    if let Some(shares) = cpu_shares {
        host_config["CpuShares"] = json!(shares);
    }
    if !want_runtime.is_empty() {
        host_config["Runtime"] = json!(want_runtime);
    }
    if !port_bindings_obj.is_empty() {
        host_config["PortBindings"] = Value::Object(port_bindings_obj);
    }
    if !devices.is_empty() {
        host_config["Devices"] = Value::Array(devices);
    }
    if !device_requests.is_empty() {
        host_config["DeviceRequests"] = Value::Array(device_requests);
    }
    if let Some(net) = &spec.network {
        host_config["NetworkMode"] = json!(net);
        if net == FENCE_NETWORK {
            // Go isolate (lanfence.go:1283-1289): a fenced earner resolves through public DNS.
            host_config["Dns"] = json!(FENCE_DNS);
        }
    }
    if let Some(policy) = &spec.restart_policy {
        host_config["RestartPolicy"] = json!({"Name": policy});
    }

    let stop_secs = spec
        .stop_timeout_secs
        .unwrap_or(crate::drift::DEFAULT_STOP_TIMEOUT_SECS);
    let mut body = json!({
        "Image": spec.image,
        "Env": env_vec,
        "Labels": labels,
        "HostConfig": host_config,
        "StopTimeout": stop_secs,
    });
    if !entrypoint.is_empty() {
        body["Entrypoint"] = json!(entrypoint);
    }
    if !spec.command.is_empty() {
        body["Cmd"] = json!(spec.command);
    }
    if let Some(hostname) = &spec.hostname {
        body["Hostname"] = json!(hostname);
    }
    if let Some(user) = &spec.user {
        body["User"] = json!(user);
    }
    if !exposed_ports.is_empty() {
        body["ExposedPorts"] = Value::Object(exposed_ports);
    }

    if let Some(id) = fence_id {
        // Docker keeps this ID and starts the container on that network or not at all.
        body["NetworkingConfig"] = json!({
            "EndpointsConfig": { FENCE_NETWORK: { "NetworkID": id } }
        });
    }

    let payload = serde_json::to_vec(&body)
        .map_err(|e| ContainerError::Failed(format!("serialize create payload: {e}")))?;

    ctx.check_cancel()?;
    // 10. Set the existing container aside as `<name>-replaced` (M5, N7; Go runtime.go:576-627).
    let aside_name = format!("{name}{SET_ASIDE_SUFFIX}");
    let set_aside = if let Some(ex) = existing {
        // The mark goes down before the old container is touched, with whether it ran, and
        // goes when the deploy is over or undone. An app that stops in between leaves it, and
        // recovery undoes the replacement instead of deleting the old container (Go
        // runtime.go:689-708, settling.go; Go marks only a checked update, right before its
        // start). A mark that cannot be written fails the deploy, and nothing is changed.
        ctx.settling
            .mark_deploy(name, was_running)
            .map_err(ContainerError::Failed)?;
        progress(&format!(
            "Stopping {name} (up to {stop_secs} s for it to finish cleanly)"
        ));
        let aside = SetAside {
            old: ex,
            was_running,
            slug: &spec.slug,
            gate: ctx.gate.for_the_old_one(),
        };
        if was_running
            && let Err(stop_err) = stop_container_by_name(session, &aside.old.id, stop_secs).await
        {
            // The look rides a new checked connection if the cut-off stop closed this one
            // (`EngineSession::request`), as Go's does on its pooled client (runtime.go:587).
            match inspect_raw(session, &aside.old.id).await {
                Err(_) => {
                    let restored = put_back(session, ctx.settling, &aside, name).await;
                    return Err(refused(
                        ContainerError::Failed(format!("could not stop {name}: {stop_err}")),
                        &restored,
                    ));
                }
                // A look with no State is not taken as stopped (Go runtime.go:602).
                Ok(still) if still.state.up() != Some(false) => {
                    let now = match still.state.up() {
                        Some(_) => "it still runs",
                        None => "Docker did not say whether it still runs",
                    };
                    let unmarked = ctx.settling.clear(name).err();
                    let unmarked = unmarked.map(|e| format!(". {e}")).unwrap_or_default();
                    return Err(ContainerError::Failed(format!(
                        "could not stop {name}, and {now}, so it was not replaced: {stop_err}{unmarked}"
                    )));
                }
                // It stopped after all: the replacement goes ahead.
                Ok(_) => {}
            }
        }
        // A deploy cancelled while the old container stopped does not replace it: the
        // old one goes back under its name and, if it ran, starts again (Go
        // runtime.go:603-608; its rename on the cancelled ctx fails the same way, :615-620).
        if ctx.cancel.is_cancelled() {
            return Err(undo_cancelled(session, ctx.settling, None, Some(&aside), name).await);
        }
        progress(&format!("Setting {name} aside as {aside_name}"));
        if let Err(rename_err) = rename_container(session, &aside.old.id, &aside_name).await {
            // The put-back rides a new checked connection if the cut-off rename closed this
            // one (`EngineSession::request`; Go putBack, setaside.go:267-296).
            let restored = put_back(session, ctx.settling, &aside, name).await;
            return Err(refused(rename_err, &restored));
        }
        Some(aside)
    } else {
        None
    };

    // Go creates on the deploy's ctx (runtime.go:652): a cancel that lands during the
    // set-aside rename fails the create, and rollBack puts the old one back (:626-646).
    if ctx.cancel.is_cancelled() {
        return Err(undo_cancelled(session, ctx.settling, None, set_aside.as_ref(), name).await);
    }

    // 11. Create the replacement.
    progress(&format!("Creating {name}"));
    let create_path = format!("/containers/create?name={}", encode_seg(name));
    // Whether Docker may have made the container without saying so.
    let mut answer_lost = false;
    let made = async {
        let create_resp = session
            .request(
                Method::POST,
                &create_path,
                Some(Bytes::from(payload)),
                Some("application/json"),
                DEFAULT_REQUEST_TIMEOUT,
            )
            .await
            .map_err(map_transport_err)
            .inspect_err(|_| answer_lost = true)?;
        check_status(&create_resp, &format!("create {name}")).map_err(|e| {
            if fence_id.is_some() {
                needs_a_deploy(e)
            } else {
                e
            }
        })?;
        #[derive(Deserialize)]
        struct CreateResp {
            #[serde(rename = "Id")]
            id: String,
        }
        match serde_json::from_slice::<CreateResp>(&create_resp.body) {
            Ok(created) if !created.id.is_empty() => Ok(created.id),
            answer => {
                answer_lost = true;
                let why = answer.err().map_or("no ID".to_owned(), |e| e.to_string());
                Err(ContainerError::Failed(format!(
                    "Docker did not say which container it created as {name}: {why}"
                )))
            }
        }
    }
    .await;
    let created_id = match made {
        Ok(id) => id,
        Err(err) => {
            // Go runtime.go:673: a GPU error at create says what to do.
            let err = with_gpu_hint(err, std::env::consts::OS);
            // Go runtime.go:656-671: a create can fail after Docker made the container (a
            // reply that never arrived). One of ours under the name that never started is
            // that one, so the roll-back removes it before it puts the old one back. When
            // Docker answered that it did not make one, the holder is another container.
            // The look rides a new checked connection if the create's answer closed this
            // one (`EngineSession::request`; Go runtime.go:662). The create is never sent
            // again.
            // Only positive evidence makes the holder that one: a State that says it was
            // never started (Go :666 needs a non-nil State), a usable ID that is not the old one,
            // the Desktop's own labels (stricter than Go, which reads only the next two), and
            // this copy's service and instance.
            let mut made_id = None;
            if answer_lost
                && let Some(aside) = set_aside.as_ref()
                && let Ok(made) = inspect_raw(session, name).await
                && !made.id.is_empty()
                && made.id != aside.old.id
                && made.state.never_started()
                && made.state.up() == Some(false)
                && is_desktop_container(&made.config.labels)
                && made.config.labels.get(LABEL_SERVICE) == labels.get(LABEL_SERVICE)
                && instance_of(&made.config.labels) == instance_of(&labels)
            {
                made_id = Some(made.id);
            }
            return Err(roll_back(
                session,
                ctx.settling,
                err,
                made_id.as_deref(),
                set_aside.as_ref(),
                name,
            )
            .await);
        }
    };

    // From here on the mark says which container this deploy made: recovery removes that one
    // and no other. When that cannot be written, a deploy cut off later could not be undone, so
    // it ends here.
    if let Some(aside) = &set_aside
        && let Err(err) = ctx.settling.mark_made(name, aside.was_running, &created_id)
    {
        return Err(roll_back(
            session,
            ctx.settling,
            ContainerError::Failed(err),
            Some(&created_id),
            set_aside.as_ref(),
            name,
        )
        .await);
    }

    // Go creates on the deploy's ctx (runtime.go:652) and never looks at the made container
    // on a cancelled one (:685): a cancel that came while Docker made it removes it and
    // puts the old one back (rollBack, :626-646).
    if ctx.cancel.is_cancelled() {
        return Err(undo_cancelled(
            session,
            ctx.settling,
            Some(&created_id),
            set_aside.as_ref(),
            name,
        )
        .await);
    }

    // 12. The new container must hold the checked build (Go runtime.go:681-692). The
    // check above proved `pulled_id` is that build, so compare image IDs, like Go.
    if spec.expect_image.as_deref().is_some_and(|e| !e.is_empty()) {
        let made = match inspect_raw(session, &created_id).await {
            Ok(made) => made,
            Err(err) => {
                return Err(roll_back(
                    session,
                    ctx.settling,
                    err,
                    Some(&created_id),
                    set_aside.as_ref(),
                    name,
                )
                .await);
            }
        };
        // This look can come on a new connection, and what an earlier one showed of the network
        // does not hold there.
        let fits = if made.image_id == pulled_id {
            check_filtered(ctx.gate, &made)
        } else {
            Err(ContainerError::Conflict(format!(
                "The tag {} moved to another build while the update created its container; the next check tries the new build",
                spec.image
            )))
        };
        if let Err(err) = fits {
            return Err(roll_back(
                session,
                ctx.settling,
                err,
                Some(&created_id),
                set_aside.as_ref(),
                name,
            )
            .await);
        }
    }

    if spec.create_only {
        // Nothing was set aside (the name was free), so there is nothing to put back.
        return Ok(ContainerInfo {
            slug: spec.slug.clone(),
            container_id: created_id,
            name: name.to_owned(),
            image: spec.image.clone(),
            status: "created".to_owned(),
            instance: inst,
            ..ContainerInfo::default()
        });
    }

    // 13. A check period runs only for an update that set a running container aside.
    let checked = spec.settle_seconds > 0 && set_aside.is_some();
    // Go looks at the made container on the deploy's ctx and rolls back before any start
    // (runtime.go:684-687): a cancel that came during that look never
    // starts the replacement.
    if ctx.cancel.is_cancelled() {
        return Err(undo_cancelled(
            session,
            ctx.settling,
            Some(&created_id),
            set_aside.as_ref(),
            name,
        )
        .await);
    }
    progress(&format!("Starting {name}"));
    let since = unix_now() - 1;
    if let Err(err) = start_direct(session, ctx.gate, &spec.slug, name, &created_id, None).await {
        // Go runtime.go:724: a GPU error at start says what to do.
        let err = roll_back(
            session,
            ctx.settling,
            with_gpu_hint(err, std::env::consts::OS),
            Some(&created_id),
            set_aside.as_ref(),
            name,
        )
        .await;
        clear_mark_unless_aside_remains(session, ctx.settling, name, set_aside.as_ref()).await;
        return Err(err);
    }
    // Go starts on the deploy's ctx (runtime.go:723-725): a cancel that came while Docker
    // started it removes the new container and puts the old one back.
    if ctx.cancel.is_cancelled() {
        return Err(undo_cancelled(
            session,
            ctx.settling,
            Some(&created_id),
            set_aside.as_ref(),
            name,
        )
        .await);
    }
    if checked {
        progress(&format!(
            "Watching {name} for {} s before the previous container is removed",
            spec.settle_seconds
        ));
        // Go settles on the deploy's ctx and rolls back when it is cancelled
        // (imageupdate.go:215-216, runtime.go:731-732).
        let checked_out = settle(
            session,
            &created_id,
            name,
            &signals,
            spec.settle_seconds,
            since,
            ctx,
        )
        .await;
        if matches!(checked_out, Err(ContainerError::Cancelled)) {
            return Err(undo_cancelled(
                session,
                ctx.settling,
                Some(&created_id),
                set_aside.as_ref(),
                name,
            )
            .await);
        }
        if let Err(why) = checked_out {
            let err = roll_back(
                session,
                ctx.settling,
                why,
                Some(&created_id),
                set_aside.as_ref(),
                name,
            )
            .await;
            clear_mark_unless_aside_remains(session, ctx.settling, name, set_aside.as_ref()).await;
            return Err(ContainerError::Failed(format!(
                "{IMAGE_UPDATE_UNDONE_PREFIX}{}",
                reason_of(&err)
            )));
        }
    }
    // Started, and passed its check if it had one: from here the replacement is the one to
    // keep, so the mark goes before the old container does.
    let unmarked = ctx.settling.clear(name);

    // 14. The replacement runs, so the old container goes. Its named volumes stay; a custom
    //     service's anonymous ones go (Go runtime.go:727-743).
    if let Some(aside) = &set_aside {
        let removed = remove_container_by_name(session, &aside.old.id, true, is_custom).await;
        if let (Err(err), Err(mark)) = (&removed, &unmarked) {
            // Both would tell the next recovery that this deploy did not finish.
            return Err(ContainerError::Failed(format!(
                "{name} was replaced and runs, but {aside_name} could not be removed ({err}), and neither could the note that the deploy is not finished ({mark}), so the next deploy or app start would undo it. Choose Remove for this service, keep its data, and deploy it again"
            )));
        }
        if let Err(mark) = &unmarked {
            progress(&format!("{mark}; the next deploy tries again"));
        }
        if let Err(err) = removed {
            progress(&format!(
                "Could not remove {aside_name} ({err}); the next deploy or app start removes it"
            ));
        }
        // After an update that passed its check, the old build goes too, unless another
        // container still uses it.
        if checked && !aside.old.image_id.is_empty() && aside.old.image_id != pulled_id {
            let kept = remove_old_image(session, &aside.old.image_id).await;
            if !kept.is_empty() {
                progress(&format!("The previous image stays: {kept}"));
            }
        }
    }

    Ok(ContainerInfo {
        slug: spec.slug.clone(),
        container_id: created_id,
        name: name.to_owned(),
        image: spec.image.clone(),
        status: "running".to_owned(),
        instance: inst,
        ..ContainerInfo::default()
    })
}

/// Undo a cancelled deploy: remove the new container when one was made, put the old one
/// back and take the mark away (Go rollBack, runtime.go:626-646, :699-707). `Cancelled`
/// comes back only when the old container holds its name again, and runs again if it ran;
/// otherwise the roll-back's own failure, which says what became of the old container, so
/// an undo that did not finish is shown, never dropped.
async fn undo_cancelled(
    session: &EngineSession,
    settling: &SettlingMarks,
    created_id: Option<&str>,
    aside: Option<&SetAside<'_>>,
    name: &str,
) -> ContainerError {
    let undone = roll_back(
        session,
        settling,
        ContainerError::Cancelled,
        created_id,
        aside,
        name,
    )
    .await;
    if clear_mark_unless_aside_remains(session, settling, name, aside).await {
        // The old container is still set aside, or may be, and so its mark is still there:
        // the next recovery must undo the replacement, not take it for a finished deploy and
        // delete the old one. Go keeps the mark of an update it could not undo
        // (runtime.go:707-718) and recovery reads it (setaside.go:156).
        return undone;
    }
    let Some(aside) = aside else {
        return ContainerError::Cancelled;
    };
    match inspect_raw(session, name).await {
        Ok(now)
            if now.id == aside.old.id && (!aside.was_running || now.state.runs_or_restarts()) =>
        {
            ContainerError::Cancelled
        }
        _ => undone,
    }
}

/// Take the check-period mark away once the update is undone, unless the old container is
/// still set aside (an undo that could not put it back): then the next deploy undoes the
/// update (Go `runtime.go:699-707`). Reports whether it is still set aside, or may be.
async fn clear_mark_unless_aside_remains(
    session: &EngineSession,
    settling: &SettlingMarks,
    name: &str,
    aside: Option<&SetAside<'_>>,
) -> bool {
    let Some(aside) = aside else {
        let _ = settling.clear(name);
        return false;
    };
    match inspect_raw(session, &format!("{name}{SET_ASIDE_SUFFIX}")).await {
        Ok(left) if left.id == aside.old.id => true,
        Err(err) if !matches!(err, ContainerError::NotFound(_)) => true,
        _ => {
            let _ = settling.clear(name);
            false
        }
    }
}

/// Start the direct container `id` of `slug`, called `name`, if `gate` allows it now. `seen` is
/// how Docker just described it; a container this app made a moment ago needs none, because
/// it was created for the network the gate names.
async fn start_direct(
    session: &EngineSession,
    gate: StartGate<'_>,
    slug: &str,
    name: &str,
    id: &str,
    seen: Option<&ApiInspectResponse>,
) -> Result<(), ContainerError> {
    let action = format!("/containers/{}/start", encode_seg(id));
    let resp = send_decided(
        session,
        gate,
        slug,
        id,
        seen,
        &action,
        DEFAULT_REQUEST_TIMEOUT,
    )
    .await?;
    check_by_name(&resp, "start", id, name, gate.fence_network.is_some())
}

/// Send the start or restart `action` of the container `id` if `gate` allows it. The decision
/// comes last, once the connection can take the request, and it holds for that connection:
/// when the engine closed it, nothing was sent, and the decision is made again on the new
/// one, with a new look at a container that runs only behind the LAN fence.
async fn send_decided(
    session: &EngineSession,
    gate: StartGate<'_>,
    slug: &str,
    id: &str,
    seen: Option<&ApiInspectResponse>,
    action: &str,
    timeout: Duration,
) -> Result<HttpResponse, ContainerError> {
    let gated = match seen {
        Some(c) => {
            check_filtered(gate, c)?;
            runs_behind_fence(&c.config.labels, gate)
        }
        None => gate.fence_network.is_some(),
    };
    let mut reopened = false;
    loop {
        let mut refusal = None;
        let mut allowed = || {
            refusal = gate.check(slug).err();
            refusal.is_none()
        };
        let sent = session
            .request_here(Method::POST, action, timeout, &mut allowed)
            .await;
        if let Some(why) = refusal {
            return Err(why);
        }
        match sent {
            Err(TransportError::Closed(msg)) if !reopened => {
                reopened = true;
                session.reopen(msg).await.map_err(map_transport_err)?;
                if gated {
                    check_filtered(gate, &inspect_raw(session, id).await?)?;
                }
            }
            sent => return sent.map_err(map_transport_err),
        }
    }
}

pub async fn stop_container_by_name(
    session: &EngineSession,
    id_or_name: &str,
    timeout_secs: u32,
) -> Result<(), ContainerError> {
    let path = if timeout_secs > 0 {
        format!(
            "/containers/{}/stop?t={timeout_secs}",
            encode_seg(id_or_name)
        )
    } else {
        format!("/containers/{}/stop", encode_seg(id_or_name))
    };
    let req_timeout = DEFAULT_REQUEST_TIMEOUT + Duration::from_secs(u64::from(timeout_secs));
    let resp = session
        .request(Method::POST, &path, None, None, req_timeout)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, &format!("stop {id_or_name}"))
}

pub async fn remove_container_by_name(
    session: &EngineSession,
    id_or_name: &str,
    force: bool,
    remove_volumes: bool,
) -> Result<(), ContainerError> {
    let path = format!(
        "/containers/{}?force={}&v={}",
        encode_seg(id_or_name),
        if force { "1" } else { "0" },
        if remove_volumes { "1" } else { "0" },
    );
    let resp = session
        .request(Method::DELETE, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    if resp.status == StatusCode::NOT_FOUND {
        return Ok(());
    }
    check_status(&resp, &format!("remove {id_or_name}"))
}

/// The direct container of copy `instance` of `slug` that holds its name now. Its labels must
/// say that it is this copy, made by CashPilot Desktop (N6, Go `desktop_containers.go:73-82`):
/// a name can be reused, so what follows acts on the ID in the answer. `want`: the ID it must
/// have.
async fn managed_direct(
    session: &EngineSession,
    slug: &str,
    instance: u32,
    want: Option<&str>,
) -> Result<(String, ApiInspectResponse), ContainerError> {
    let name = container_name(slug, instance);
    let raw = inspect_raw(session, &name).await?;
    if want.is_some_and(|id| id != raw.id) {
        return Err(ContainerError::NotFound(format!(
            "container {name}: it was replaced, try again"
        )));
    }
    let labels = &raw.config.labels;
    check_desktop_owned(&name, labels)?;
    if labels.get(LABEL_SERVICE).map(String::as_str) != Some(slug)
        || instance_of(labels) != normalize_instance(instance)
        || is_proxied(labels)
    {
        return Err(ContainerError::Conflict(format!(
            "container {name} is not the CashPilot Desktop container it should be"
        )));
    }
    Ok((name, raw))
}

pub async fn start_managed_container(
    session: &EngineSession,
    slug: &str,
    instance: u32,
    gate: StartGate<'_>,
    marks: &HoldMarks,
) -> Result<(), ContainerError> {
    let (name, raw) = managed_direct(session, slug, instance, gate.container).await?;
    start_direct(session, gate, slug, &name, &raw.id, Some(&raw)).await?;
    // The user wants it up: an earlier stop of it has nobody to be told any more.
    // A note that stays keeps a gated one down after a crash, and the next pass reports it.
    let _ = marks.told(&raw.id);
    Ok(())
}

pub async fn stop_managed_container(
    session: &EngineSession,
    slug: &str,
    instance: u32,
    timeout_secs: u32,
    note: StopNote<'_>,
) -> Result<(), ContainerError> {
    let (name, raw) = managed_direct(session, slug, instance, note.container).await?;
    if !note.gated && !labelled_gated(&raw.config.labels) {
        let done = stop_container_by_name(session, &raw.id, timeout_secs).await;
        return done.map_err(|e| by_name(e, &raw.id, &name));
    }
    let noted = (note.mark_stopped)(&name, true).map_err(|e| {
        // It runs on, so nothing about this stop may count either.
        let _ = (note.mark_stopped)(&name, false);
        // Go go.runtime.deploy.stopNotRecorded.
        ContainerError::Failed(format!("could not record the stop of {name}: {e}"))
    })?;
    stop_noted(
        session,
        &name,
        &raw.id,
        timeout_secs,
        note.mark_stopped,
        noted,
    )
    .await
}

/// Stop the container `id`, which the guard counts as stopped on purpose; `noted`: that is new.
/// When the stop failed and the container still runs, the guard is told so.
async fn stop_noted(
    session: &EngineSession,
    name: &str,
    id: &str,
    timeout_secs: u32,
    mark_stopped: &MarkStopped<'_>,
    noted: bool,
) -> Result<(), ContainerError> {
    let failed = match stop_container_by_name(session, id, timeout_secs).await {
        Ok(()) | Err(ContainerError::NotFound(_)) => return Ok(()),
        Err(e) => e,
    };
    let now = inspect_raw(session, id).await;
    match now.ok().and_then(|c| c.state.up()) {
        Some(false) => Ok(()),
        up => {
            if noted && up == Some(true) {
                let _ = mark_stopped(name, false);
            }
            Err(by_name(failed, id, name))
        }
    }
}

pub async fn restart_managed_container(
    session: &EngineSession,
    slug: &str,
    instance: u32,
    gate: StartGate<'_>,
    timeout_secs: u32,
    marks: &HoldMarks,
) -> Result<(), ContainerError> {
    let (name, raw) = managed_direct(session, slug, instance, gate.container).await?;
    let grace = if timeout_secs > 0 {
        format!("?t={timeout_secs}")
    } else {
        String::new()
    };
    let action = format!("/containers/{}/restart{grace}", encode_seg(&raw.id));
    let req_timeout = DEFAULT_REQUEST_TIMEOUT + Duration::from_secs(u64::from(timeout_secs));
    let resp = send_decided(
        session,
        gate,
        slug,
        &raw.id,
        Some(&raw),
        &action,
        req_timeout,
    )
    .await?;
    let gated = gate.fence_network.is_some();
    check_by_name(&resp, "restart", &raw.id, &name, gated)?;
    // A note that stays keeps a gated one down after a crash, and the next pass reports it.
    let _ = marks.told(&raw.id);
    Ok(())
}

/// [`cashpilot_desktop_app::ContainerRuntime::direct_slugs`] on a session. The marks of
/// containers that Docker does not have any more go: a complete list is without them, and
/// Docker does not know their ID. When the marks cannot be read, every container counts as
/// marked.
pub async fn direct_slugs(
    session: &EngineSession,
    marks: &HoldMarks,
) -> Result<DirectServices, ContainerError> {
    let (items, mut left) = list_direct_checked(session).await?;
    let complete = left.is_empty();
    let marked = marks.all().ok();
    for id in marked.iter().flatten() {
        if !complete || items.iter().any(|item| item.id == *id) {
            continue;
        }
        let gone = match inspect_raw(session, id).await {
            Err(ContainerError::NotFound(_)) => marks.forget(id),
            Err(e) => Err(reason_of(&e)),
            Ok(_) => Err("Docker does not list it".to_owned()),
        };
        if let Err(why) = gone {
            left.push(format!("{id} ({why})"));
        }
    }
    let mut slugs = BTreeMap::new();
    for item in items {
        if let Some(slug) = item.labels.get(LABEL_SERVICE).filter(|s| !s.is_empty()) {
            *slugs.entry(slug.clone()).or_default() |=
                marked.as_ref().is_none_or(|ids| ids.contains(&item.id));
        }
    }
    Ok(DirectServices { slugs, left })
}

/// [`cashpilot_desktop_app::ContainerRuntime::settle_direct`] on a session. One container
/// that cannot be settled does not keep the others from it.
pub async fn settle_direct(
    session: &EngineSession,
    slug: &str,
    hold: DirectHold<'_>,
    marks: &HoldMarks,
) -> Result<DirectSettled, ContainerError> {
    let (items, left) = list_direct_checked(session).await?;
    let mut done = DirectSettled {
        left,
        ..DirectSettled::default()
    };
    for item in items {
        // One without an ID is named above, and there is nothing to ask Docker with.
        if item.labels.get(LABEL_SERVICE).map(String::as_str) != Some(slug) || item.id.is_empty() {
            continue;
        }
        let c = match inspect_raw(session, &item.id).await {
            Err(ContainerError::NotFound(_)) => continue,
            c => c,
        };
        let mut name = summary_name(&item.names);
        if let Ok(c) = &c
            && name.is_empty()
        {
            name = c.name.trim_start_matches('/').to_owned();
        }
        let mut stopped = None;
        let settled = match c {
            Err(e) => {
                done.up = true;
                Err(e)
            }
            Ok(_) if name.is_empty() => Err(ContainerError::Failed(
                "Docker did not say its name".to_owned(),
            )),
            Ok(c) => {
                let one = HeldOne {
                    slug,
                    name: &name,
                    id: &item.id,
                    up: up_now(&c, &item),
                    gated: hold.gated || labelled_gated(&c.config.labels),
                    c: &c,
                    hold,
                    marks,
                };
                match hold.step {
                    HoldStep::Policy => hold_policy(session, &one, &mut done.up).await,
                    HoldStep::Stop => stop_refused(session, &one, &mut stopped).await,
                }
            }
        };
        if let Err(e) = settled {
            let known = if name.is_empty() { &item.id } else { &name };
            done.left.push(format!("{known} ({})", reason_of(&e)));
        }
        if let Some(why) = stopped {
            done.stopped.push((instance_of(&item.labels), why));
        }
    }
    Ok(done)
}

/// One direct container that a hold looks at.
struct HeldOne<'a> {
    slug: &'a str,
    name: &'a str,
    id: &'a str,
    /// See [`up_now`].
    up: Option<bool>,
    /// It runs only behind the fence.
    gated: bool,
    c: &'a ApiInspectResponse,
    hold: DirectHold<'a>,
    marks: &'a HoldMarks,
}

/// Whether the container is up, `None` when that is not known. A list that says it runs is
/// enough to stop it. That it is down only a look at it says.
fn up_now(c: &ApiInspectResponse, listed: &ApiContainerSummary) -> Option<bool> {
    let listed = ApiInspectState {
        status: listed.state.clone(),
        ..ApiInspectState::default()
    };
    c.state.up().or_else(|| listed.up())
}

fn unknown_if_up() -> ContainerError {
    ContainerError::Failed("Docker did not say whether it runs".to_owned())
}

/// The first step for one direct container: its restart policy, and what the guard has to know.
/// `to_stop` is set when it has to be stopped, or may have to be. What Docker does not say is an
/// error, never taken for "down" or for "no": the rest is done, and the next pass tries again.
async fn hold_policy(
    session: &EngineSession,
    one: &HeldOne<'_>,
    to_stop: &mut bool,
) -> Result<(), ContainerError> {
    let HeldOne {
        slug,
        name,
        id,
        up,
        gated,
        c,
        hold,
        marks,
    } = *one;
    // A stop that the guard could not be told about is told now, unless it was started since.
    let told = match up {
        Some(false) if gated && marks.is_untold(id) => (hold.mark_stopped)(name, true).map(|_| ()),
        Some(_) => Ok(()),
        None => Err(reason_of(&unknown_if_up())),
    };
    let told = told
        .and_then(|()| marks.told(id))
        .map_err(ContainerError::Failed);

    match hold.direct.direct_start_allowed(slug, None) {
        Ok(()) => {
            let marked = marks.policy.all().map_err(ContainerError::Failed)?;
            if marked.contains(id) {
                // The guard starts a gated one, never Docker by itself.
                if !gated && c.host_config.policy()? == "no" {
                    set_restart_policy(session, id, "unless-stopped").await?;
                }
                marks.policy.clear(id).map_err(ContainerError::Failed)?;
            }
            return told;
        }
        Err(e) if e.is_unknown() => return Err(ContainerError::Refused(e)),
        Err(_) => {}
    }
    *to_stop |= up != Some(false);
    if c.host_config.policy()? != "no" {
        // With the policy goes the only sign that the user stopped it.
        if gated && stopped_by_user(up, &c.state.error) {
            (hold.mark_stopped)(name, true).map_err(ContainerError::Failed)?;
        }
        // The mark first: a change that nobody noted could not be given back.
        marks.policy.mark(id).map_err(ContainerError::Failed)?;
        let now = set_restart_policy(session, id, "no").await?;
        // It can have been started since the first look.
        *to_stop |= now.state.up() != Some(false);
    }
    told
}

/// The second step for one direct container: stop it if it is up and still refused. `stopped`
/// gets the reason, also when the guard could not be told.
async fn stop_refused(
    session: &EngineSession,
    one: &HeldOne<'_>,
    stopped: &mut Option<String>,
) -> Result<(), ContainerError> {
    match one.up {
        Some(false) => return Ok(()),
        None => return Err(unknown_if_up()),
        Some(true) => {}
    }
    match one.hold.direct.direct_start_allowed(one.slug, None) {
        Ok(()) => Ok(()),
        Err(e) if e.is_unknown() => Err(ContainerError::Refused(e)),
        Err(why) => {
            let told = stop_held(session, one.name, one.id, one.gated, one.hold, one.marks).await?;
            *stopped = Some(why.to_string());
            told
        }
    }
}

/// Stop the container `id`. The guard is told before that one it starts by itself stops; when
/// it cannot be, that is noted, for a later pass to tell it. The inner result is what the
/// guard answered.
async fn stop_held(
    session: &EngineSession,
    name: &str,
    id: &str,
    gated: bool,
    hold: DirectHold<'_>,
    marks: &HoldMarks,
) -> Result<Result<(), ContainerError>, ContainerError> {
    let told = if gated {
        (hold.mark_stopped)(name, true)
    } else {
        Ok(false)
    };
    if told.is_err() {
        marks.note_untold(id);
    }
    stop_noted(
        session,
        name,
        id,
        hold.stop_timeout_secs,
        hold.mark_stopped,
        told != Ok(false),
    )
    .await?;
    Ok(told.map(|_| ()).map_err(ContainerError::Failed))
}

/// Change the restart policy, and read it back: the change counts only when Docker shows it.
/// Returns that look.
async fn set_restart_policy(
    session: &EngineSession,
    id: &str,
    policy: &str,
) -> Result<ApiInspectResponse, ContainerError> {
    let payload = serde_json::to_vec(&json!({ "RestartPolicy": { "Name": policy } }))
        .map_err(|e| ContainerError::Failed(format!("serialize update payload: {e}")))?;
    let resp = session
        .request(
            Method::POST,
            &format!("/containers/{}/update", encode_seg(id)),
            Some(Bytes::from(payload)),
            Some("application/json"),
            DEFAULT_REQUEST_TIMEOUT,
        )
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, "change the restart policy")?;
    let now = inspect_raw(session, id).await?;
    if now.host_config.policy()? != policy {
        return Err(ContainerError::Failed(
            "Docker did not change its restart policy".to_owned(),
        ));
    }
    Ok(now)
}

pub async fn remove_volume(
    session: &EngineSession,
    volume_name: &str,
) -> Result<(), ContainerError> {
    let path = format!("/volumes/{}", encode_seg(volume_name));
    let resp = session
        .request(Method::DELETE, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    if resp.status == StatusCode::NOT_FOUND {
        return Ok(());
    }
    check_status(&resp, &format!("remove volume {volume_name}"))
}

/// Verify that copy `copy_index` (`>= 2`) is a Desktop-owned non-proxied copy of `slug`
/// and return the named volumes it actually mounts (`internal/runtime/copies.go:95-109`).
pub async fn managed_copy_mounted_volumes(
    session: &EngineSession,
    slug: &str,
    copy_index: u32,
) -> Result<(String, BTreeSet<String>), ContainerError> {
    if copy_index <= 1 {
        return Err(ContainerError::Failed(format!(
            "copy index for {slug} must be >= 2"
        )));
    }
    let name = container_name(slug, copy_index);
    let raw = inspect_raw(session, &name).await?;
    let inst = raw
        .config
        .labels
        .get(LABEL_INSTANCE)
        .and_then(|s| s.parse::<u32>().ok())
        .map(normalize_instance)
        .unwrap_or(1);
    if !is_desktop_container(&raw.config.labels)
        || raw.config.labels.get(LABEL_SERVICE).map(String::as_str) != Some(slug)
        || inst != copy_index
        || is_proxied(&raw.config.labels)
    {
        return Err(ContainerError::Conflict(format!(
            "container {name} is not managed copy {copy_index} of {slug}"
        )));
    }
    let mounted: BTreeSet<String> = raw
        .mounts
        .into_iter()
        .filter(|m| m.kind == "volume" && !m.name.is_empty())
        .map(|m| m.name)
        .collect();
    Ok((name, mounted))
}

/// Inspect a copy's set-aside name when rollback left that copy there and the
/// real name is absent (Go `onlySetAside`, copies.go:259-271).
async fn only_set_aside_mounted_volumes(
    session: &EngineSession,
    name: &str,
    slug: &str,
    copy_index: u32,
) -> Result<Option<BTreeSet<String>>, ContainerError> {
    match inspect_raw(session, name).await {
        Ok(_) => return Ok(None),
        Err(ContainerError::NotFound(_)) => {}
        Err(err) => return Err(err),
    }
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    let raw = match inspect_raw(session, &aside).await {
        Ok(raw) => raw,
        Err(ContainerError::NotFound(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let labels = &raw.config.labels;
    if set_aside_base(&aside, labels).as_deref() != Some(name)
        || labels.get(LABEL_SERVICE).map(String::as_str) != Some(slug)
        || instance_of(labels) != copy_index
    {
        return Ok(None);
    }
    Ok(Some(
        raw.mounts
            .into_iter()
            .filter(|m| m.kind == "volume" && !m.name.is_empty())
            .map(|m| m.name)
            .collect(),
    ))
}

pub async fn plan_container_removal(
    session: &EngineSession,
    slug: &str,
    instance: u32,
    critical: Option<&BTreeMap<String, String>>,
) -> Result<RemovalPlan, ContainerError> {
    let name = container_name(slug, instance);
    // N6: verify Desktop ownership before planning removal (Go runtime.go:2103-2113).
    match inspect_raw(session, &name).await {
        Ok(raw) => check_desktop_owned(&name, &raw.config.labels)?,
        Err(ContainerError::NotFound(_)) => {}
        Err(err) => return Err(err),
    }
    let details = match inspect_container(session, slug, instance).await {
        Ok(d) => Some(d),
        Err(ContainerError::NotFound(_)) => None,
        Err(err) => return Err(err),
    };
    let catalog_known = critical.is_some();
    let mut volumes = Vec::new();
    let mut binds = Vec::new();
    let container_id = details
        .as_ref()
        .map(|d| d.container_id.clone())
        .unwrap_or_default();

    if let Some(det) = details {
        for m in det.mounts {
            if m.kind == "volume" {
                let (is_crit, holds) = match critical {
                    None => (
                        true,
                        "Catalog entry unavailable; volume treated as critical.".to_owned(),
                    ),
                    Some(map) => match map.get(&m.target) {
                        Some(desc) => (true, desc.clone()),
                        None => (false, String::new()),
                    },
                };
                volumes.push(DataMount {
                    target: m.target,
                    source: m.source,
                    volume: true,
                    critical: is_crit,
                    holds,
                });
            } else {
                binds.push(DataMount {
                    target: m.target,
                    source: m.source,
                    volume: false,
                    critical: false,
                    holds: String::new(),
                });
            }
        }
    }

    Ok(RemovalPlan {
        slug: slug.to_owned(),
        name,
        container_id,
        volumes,
        binds,
        catalog_known,
    })
}

/// Run one engine step under the caller's cancellation: checked before it starts and
/// raced while it runs, as Go passes ctx into every engine call (runtime.go:1037-1089,
/// copies.go:254-310, proxied.go:1593-1617). A cancelled step is
/// [`ContainerError::Cancelled`] and the sequence goes no further.
pub async fn cancellable<T>(
    cancel: &CancellationToken,
    step: impl std::future::Future<Output = Result<T, ContainerError>>,
) -> Result<T, ContainerError> {
    if cancel.is_cancelled() {
        return Err(ContainerError::Cancelled);
    }
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(ContainerError::Cancelled),
        res = step => res,
    }
}

pub async fn remove_container_with_plan(
    session: &EngineSession,
    plan: &RemovalPlan,
    instance: u32,
    opts: RemoveOptions,
    cancel: &CancellationToken,
) -> Result<(), ContainerError> {
    if opts.delete_data && plan.has_critical() && !opts.allow_critical {
        return Err(ContainerError::Conflict(format!(
            "refusing to delete critical volumes for {} without allow_critical",
            plan.slug
        )));
    }
    let name = container_name(&plan.slug, instance);
    let expected_id = opts
        .container_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .or_else(|| (!plan.container_id.is_empty()).then_some(plan.container_id.as_str()));

    // N6: verify Desktop ownership before removing (Go desktop_containers.go:73-82, runtime.go:2103-2113).
    match cancellable(cancel, inspect_raw(session, &name)).await {
        Ok(raw) => check_desktop_owned(&name, &raw.config.labels)?,
        Err(ContainerError::NotFound(_)) => {}
        Err(err) => return Err(err),
    }

    if let Some(want_id) = expected_id {
        let live = cancellable(cancel, inspect_container(session, &plan.slug, instance)).await?;
        if live.container_id != want_id {
            return Err(ContainerError::Conflict(format!(
                "stale removal plan for {}: expected container {want_id}, found {}",
                plan.slug, live.container_id
            )));
        }
    }
    // The stop and the delete take the container checked above, by ID, so a rename by
    // another client cannot point them at another one (Go runtime.go:1026-1029, :1057,
    // :1074 address the ID it was given).
    let target: &str = expected_id.unwrap_or(name.as_str());

    if let Some(stop_secs) = opts.stop_timeout_secs
        && stop_secs > 0
    {
        // Go ignores the stop's error (runtime.go:1056-1059); a cancel stops the sequence
        // at the next step.
        let _ = cancellable(cancel, stop_container_by_name(session, target, stop_secs)).await;
    }
    // The container a deploy that did not finish set aside goes first, so a removal that
    // fails here can be retried. A removal by ID takes its one container only
    // (Go runtime.go:1061-1070).
    if opts.container_id.as_deref().unwrap_or("").is_empty() {
        cancellable(cancel, remove_set_aside(session, &name, opts.delete_data)).await?;
    }
    // m8: pass v=1 when delete_data is true so anonymous volumes are also removed (Go runtime.go:1075-1079).
    cancellable(
        cancel,
        remove_container_by_name(session, target, true, opts.delete_data),
    )
    .await?;

    if opts.delete_data {
        // The first volume Docker refuses ends the removal, as Go's Remove does
        // (runtime.go:1081-1089).
        for v in &plan.volumes {
            if v.volume && !v.source.is_empty() {
                cancellable(cancel, remove_volume(session, &v.source)).await?;
            }
        }
    }
    Ok(())
}

/// Report whether `err` says only that a removed copy's own volumes stayed on disk (Go
/// `errors.As(err, &*runtime.VolumesLeftError)`, services/manager.go:703, :1061).
pub fn is_volumes_left(err: &ContainerError) -> bool {
    matches!(err, ContainerError::VolumesLeft(_))
}

/// Remove copy `copy_index` of `slug` and the requested volumes it really mounts (Go
/// `removeCopyWith`, copies.go:254-288): stop it with its grace period, remove its
/// set-aside leftover, remove it, then its own volumes. Each step runs under `cancel`.
pub async fn remove_copy(
    session: &EngineSession,
    slug: &str,
    copy_index: u32,
    stop_timeout_secs: u32,
    volumes: &[String],
    cancel: &CancellationToken,
) -> Result<(), ContainerError> {
    let name = container_name(slug, copy_index);
    let mounted = match cancellable(
        cancel,
        managed_copy_mounted_volumes(session, slug, copy_index),
    )
    .await
    {
        Ok((_, mounted)) => mounted,
        Err(ContainerError::NotFound(_)) => {
            let Some(mounted) = cancellable(
                cancel,
                only_set_aside_mounted_volumes(session, &name, slug, copy_index),
            )
            .await?
            else {
                return Err(ContainerError::NotFound(name));
            };
            // The set-aside container is the only copy left, so remove it first
            // and then try its own volumes (Go copies.go:262-271).
            cancellable(cancel, remove_set_aside(session, &name, false)).await?;
            let own: Vec<String> = volumes
                .iter()
                .filter(|v| !v.is_empty() && mounted.contains(*v))
                .cloned()
                .collect();
            return remove_copy_volumes(session, &own, cancel).await;
        }
        Err(err) => return Err(err),
    };
    // Only requested volumes this copy actually mounts (M8, Go ownCopyVolumes, copies.go:333-347).
    let own: Vec<String> = volumes
        .iter()
        .filter(|v| !v.is_empty() && mounted.contains(*v))
        .cloned()
        .collect();
    if stop_timeout_secs > 0 {
        // Go ignores the stop's error (copies.go:277-278).
        let _ = cancellable(
            cancel,
            stop_container_by_name(session, &name, stop_timeout_secs),
        )
        .await;
    }
    // Its set-aside leftover first, as a removal does (Go copies.go:279-282).
    cancellable(cancel, remove_set_aside(session, &name, false)).await?;
    cancellable(
        cancel,
        remove_container_by_name(session, &name, true, false),
    )
    .await?;
    remove_copy_volumes(session, &own, cancel).await
}

/// Delete the volumes `own` of a copy that is already gone (Go `removeCopyVolumes`,
/// copies.go:290-310). Every volume is tried; one already gone is no failure. The ones
/// Docker refuses are reported together as a volumes-left error ([`is_volumes_left`]).
pub async fn remove_copy_volumes(
    session: &EngineSession,
    own: &[String],
    cancel: &CancellationToken,
) -> Result<(), ContainerError> {
    let mut left = Vec::new();
    for volume in own {
        match cancellable(cancel, remove_volume(session, volume)).await {
            Ok(()) => {}
            Err(err) => left.push(format!("could not delete volume {volume}: {err}")),
        }
    }
    if left.is_empty() {
        Ok(())
    } else {
        Err(ContainerError::VolumesLeft(left))
    }
}

/// Docker's `tail` for the last `lines` lines of a log; 0 is all of it.
pub fn log_tail(lines: usize) -> String {
    if lines == 0 {
        "all".to_owned()
    } else {
        lines.to_string()
    }
}

pub async fn fetch_container_logs(
    session: &EngineSession,
    slug: &str,
    instance: u32,
    lines: usize,
) -> Result<String, ContainerError> {
    let name = container_name(slug, instance);
    // N6: verify Desktop ownership before reading logs (Go desktop_containers.go:73-82).
    let raw = inspect_raw(session, &name).await?;
    check_desktop_owned(&name, &raw.config.labels)?;
    let tail = log_tail(lines);
    // By the ID that was checked: the name can go to another container meanwhile.
    let path = format!(
        "/containers/{}/logs?stdout=1&stderr=1&tail={tail}",
        encode_seg(&raw.id)
    );
    let resp = session
        .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, &format!("logs {name}"))?;
    Ok(demux_docker_logs(&resp.body))
}

pub async fn fetch_container_stats(
    session: &EngineSession,
) -> Result<Vec<ContainerStats>, ContainerError> {
    let containers = list_managed_containers(session).await?;
    let mut out = Vec::with_capacity(containers.len());
    for c in containers {
        if c.status != "running" {
            out.push(ContainerStats {
                slug: c.slug,
                container_id: c.container_id,
                instance: c.instance,
                ..ContainerStats::default()
            });
            continue;
        }
        let path = format!(
            "/containers/{}/stats?stream=false",
            encode_seg(&c.container_id)
        );
        let Ok(resp) = session
            .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
            .await
        else {
            continue;
        };
        if !resp.status.is_success() {
            continue;
        }
        let parsed: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
        let mem_usage = parsed["memory_stats"]["usage"].as_f64();
        // Match Go cgroup v2 memory calculation: subtract inactive_file (falling back to cache).
        let mem_reclaimable = parsed["memory_stats"]["stats"]["inactive_file"]
            .as_f64()
            .or_else(|| parsed["memory_stats"]["stats"]["cache"].as_f64())
            .unwrap_or(0.0);
        let (memory_mb, memory_known) = match mem_usage {
            Some(u) => (((u - mem_reclaimable).max(0.0)) / (1024.0 * 1024.0), true),
            None => (0.0, false),
        };
        let cpu_total = parsed["cpu_stats"]["cpu_usage"]["total_usage"].as_f64();
        let precpu_total = parsed["precpu_stats"]["cpu_usage"]["total_usage"].as_f64();
        let sys_cpu = parsed["cpu_stats"]["system_cpu_usage"].as_f64();
        let presys_cpu = parsed["precpu_stats"]["system_cpu_usage"].as_f64();
        let online_cpus = parsed["cpu_stats"]["online_cpus"].as_f64().unwrap_or(1.0);
        let (cpu_percent, cpu_known) = match (cpu_total, precpu_total, sys_cpu, presys_cpu) {
            (Some(ct), Some(pt), Some(sc), Some(ps)) if sc > ps && ct >= pt => {
                (((ct - pt) / (sc - ps)) * online_cpus * 100.0, true)
            }
            _ => (0.0, false),
        };
        let (net_rx_bytes, net_tx_bytes) = match parsed["networks"].as_object() {
            Some(nets) => {
                let mut rx = 0u64;
                let mut tx = 0u64;
                for net in nets.values() {
                    rx = rx.saturating_add(net["rx_bytes"].as_u64().unwrap_or(0));
                    tx = tx.saturating_add(net["tx_bytes"].as_u64().unwrap_or(0));
                }
                (Some(rx), Some(tx))
            }
            None => (None, None),
        };
        out.push(ContainerStats {
            slug: c.slug,
            container_id: c.container_id,
            instance: c.instance,
            cpu_percent,
            cpu_known,
            memory_mb,
            memory_known,
            net_rx_bytes,
            net_tx_bytes,
        });
    }
    Ok(out)
}

pub async fn create_network(
    session: &EngineSession,
    name: &str,
    labels: &BTreeMap<String, String>,
) -> Result<(), ContainerError> {
    let payload = serde_json::to_vec(&json!({
        "Name": name,
        "CheckDuplicate": true,
        "Labels": labels,
    }))
    .map_err(|e| ContainerError::Failed(format!("serialize network payload: {e}")))?;
    let resp = session
        .request(
            Method::POST,
            "/networks/create",
            Some(Bytes::from(payload)),
            Some("application/json"),
            DEFAULT_REQUEST_TIMEOUT,
        )
        .await
        .map_err(map_transport_err)?;
    if resp.status == StatusCode::CONFLICT {
        return Ok(());
    }
    check_status(&resp, &format!("create network {name}"))
}

/// Attach `container_id` to the network with this ID. The endpoint carries the ID too: Docker
/// keeps it for a stopped container, which then starts on that network or not at all.
pub async fn connect_network(
    session: &EngineSession,
    network_id: &str,
    container_id: &str,
) -> Result<(), ContainerError> {
    let payload = serde_json::to_vec(&json!({
        "Container": container_id,
        "EndpointConfig": { "NetworkID": network_id },
    }))
    .map_err(|e| ContainerError::Failed(format!("serialize connect payload: {e}")))?;
    let path = format!("/networks/{}/connect", encode_seg(network_id));
    let resp = session
        .request(
            Method::POST,
            &path,
            Some(Bytes::from(payload)),
            Some("application/json"),
            DEFAULT_REQUEST_TIMEOUT,
        )
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, &format!("connect {container_id} to {network_id}"))
}

/// Remove a proxy gate network after inspecting its name and gate label. Missing
/// networks and unrelated networks are harmless, matching Go `removeNetwork`.
pub async fn remove_network(
    session: &EngineSession,
    network: &str,
    tag: &str,
) -> Result<(), ContainerError> {
    #[derive(Deserialize)]
    struct NetworkInspect {
        #[serde(default, rename = "Id")]
        id: String,
        #[serde(default, rename = "Name")]
        name: String,
        #[serde(default, rename = "Labels")]
        labels: BTreeMap<String, String>,
    }
    let inspect_path = format!("/networks/{}", encode_seg(network));
    let inspected = session
        .request(
            Method::GET,
            &inspect_path,
            None,
            None,
            DEFAULT_REQUEST_TIMEOUT,
        )
        .await
        .map_err(map_transport_err)?;
    if inspected.status == StatusCode::NOT_FOUND {
        return Ok(());
    }
    check_status(&inspected, &format!("inspect network {network}"))?;
    let got: NetworkInspect = serde_json::from_slice(&inspected.body)
        .map_err(|e| ContainerError::Failed(format!("invalid network inspect JSON: {e}")))?;
    if got.name != network || got.labels.get(LABEL_GATE_OF).map(String::as_str) != Some(tag) {
        return Ok(());
    }
    let id = if got.id.is_empty() { network } else { &got.id };
    let path = format!("/networks/{}", encode_seg(id));
    let resp = session
        .request(Method::DELETE, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    if resp.status == StatusCode::NOT_FOUND {
        return Ok(());
    }
    check_status(&resp, &format!("remove network {network}"))
}

/// Remove a gate container only when its ownership label matches the tunnel tag
/// (Go `dropGate`, proxied.go:1231-1241).
async fn remove_gate(session: &EngineSession, tag: &str) {
    let name = format!("cashpilot-tunnel-gate-{tag}");
    let Ok(gate) = inspect_raw(session, &name).await else {
        return;
    };
    if gate.config.labels.get(LABEL_GATE_OF).map(String::as_str) != Some(tag) {
        return;
    }
    let _ = stop_container_by_name(session, &gate.id, 2).await;
    let _ = remove_container_by_name(session, &gate.id, true, true).await;
}

pub async fn list_copy_indices(
    session: &EngineSession,
    slug: &str,
) -> Result<Vec<u32>, ContainerError> {
    let all = list_managed_containers(session).await?;
    let mut copies: Vec<u32> = all
        .into_iter()
        .filter(|c| c.slug == slug && c.instance > 1)
        .map(|c| c.instance)
        .collect();
    copies.sort_unstable();
    copies.dedup();
    Ok(copies)
}

/// Remove all proxied copies and tunnel sidecars for `slug` matching Go's `cashpilot.proxy` label
/// (`internal/runtime/proxied.go:1594`).
pub async fn remove_all_proxied_for_slug(
    session: &EngineSession,
    slug: &str,
    cancel: &CancellationToken,
) -> Result<Vec<String>, ContainerError> {
    let filters = json!({
        "label": [
            format!("{LABEL_MANAGED}=true"),
            format!("{LABEL_RUNTIME}={DESKTOP_RUNTIME_LABEL}"),
            format!("{LABEL_SERVICE}={slug}"),
            LABEL_PROXY
        ]
    })
    .to_string();
    let path = format!("/containers/json?all=1&filters={}", encode_seg(&filters));
    let resp = cancellable(cancel, async {
        session
            .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
            .await
            .map_err(map_transport_err)
    })
    .await?;
    check_status(&resp, &format!("list proxied {slug}"))?;
    let items: Vec<ApiContainerSummary> = serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid proxied list JSON: {e}")))?;
    let mut mine: Vec<ApiContainerSummary> = items
        .into_iter()
        .filter(|item| {
            is_desktop_container(&item.labels)
                && is_proxied(&item.labels)
                && item.labels.get(LABEL_SERVICE).map(String::as_str) == Some(slug)
        })
        .collect();
    // Earners go before their tunnel sidecars, so no tunnel is removed under a
    // running earner (Go proxied.go:1603-1605).
    mine.sort_by_key(|item| item.labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL));

    let mut removed = Vec::new();
    for item in mine {
        // Go stops first and deliberately ignores a stop error, then removes
        // the container under the caller's cancellation context.
        let _ = cancellable(cancel, stop_container_by_name(session, &item.id, 10)).await;
        cancellable(
            cancel,
            remove_container_by_name(session, &item.id, true, false),
        )
        .await
        .map_err(|err| match err {
            ContainerError::Cancelled => err,
            // Its earner went before it, so nothing that earns was left stopped.
            err if item.labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL) => err,
            err => refused(
                err,
                &format!("{} may be stopped now", summary_name(&item.names)),
            ),
        })?;
        removed.push(item.id);
        if let Some(tag) = item.labels.get(LABEL_GATE).filter(|tag| !tag.is_empty()) {
            // Gate cleanup is best effort, as Go's dropGate uses its detached
            // cleanup context after the tunnel has been removed.
            let gate = format!("cashpilot-tunnel-gate-{tag}");
            remove_gate(session, tag).await;
            let _ = remove_network(session, &gate, tag).await;
        }
    }
    Ok(removed)
}

pub async fn poll_recent_events(
    session: &EngineSession,
) -> Result<Vec<ContainerEvent>, ContainerError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let since = now.saturating_sub(60);
    let filters = json!({
        "type": ["container"],
        "label": [
            format!("{LABEL_MANAGED}=true"),
            format!("{LABEL_RUNTIME}={DESKTOP_RUNTIME_LABEL}")
        ]
    })
    .to_string();
    let path = format!(
        "/events?since={since}&until={now}&filters={}",
        encode_seg(&filters)
    );
    let resp = session
        .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, "events")?;
    let mut events = Vec::new();
    for line in resp.body.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let slug = val["Actor"]["Attributes"][LABEL_SERVICE]
            .as_str()
            .unwrap_or("")
            .to_owned();
        if slug.is_empty() {
            continue;
        }
        events.push(ContainerEvent {
            slug,
            container_id: val["id"].as_str().unwrap_or("").to_owned(),
            action: val["Action"].as_str().unwrap_or("").to_owned(),
            detail: val["status"].as_str().unwrap_or("").to_owned(),
            timestamp_secs: val["time"].as_i64().unwrap_or(0),
        });
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demuxes_multiplexed_docker_log_frames_and_falls_back_on_plain_text() {
        let mut frame = Vec::new();
        frame.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 6]);
        frame.extend_from_slice(b"hello\n");
        frame.extend_from_slice(&[2, 0, 0, 0, 0, 0, 0, 4]);
        frame.extend_from_slice(b"err\n");
        assert_eq!(demux_docker_logs(&frame), "hello\nerr\n");
        assert_eq!(demux_docker_logs(b"plain tty line\n"), "plain tty line\n");
    }

    #[test]
    fn pull_stream_detects_embedded_json_errors() {
        let ok_stream =
            b"{\"status\":\"Pulling from library/alpine\"}\n{\"status\":\"Digest: sha256:abc\"}\n";
        assert!(check_pull_stream_errors(ok_stream, "alpine:3.20").is_ok());

        let err_stream = b"{\"status\":\"Pulling\"}\n{\"errorDetail\":{\"message\":\"toomanyrequests\"},\"error\":\"toomanyrequests\"}\n";
        let err = check_pull_stream_errors(err_stream, "alpine:3.20").unwrap_err();
        assert!(err.to_string().contains("toomanyrequests"));
    }

    /// Hours of progress cost no more memory than the record being read.
    #[test]
    fn pull_progress_keeps_only_the_record_it_is_in() {
        let mut records = PullRecords::new("alpine:3.20");
        let chunk = b"{\"status\":\"Downloading\",\"id\":\"0a1b2c\"}\r\n".repeat(1024);
        for piece in chunk.chunks(1000).cycle().take(64 * 1024) {
            assert!(records.push(piece));
            assert!(records.record.capacity() <= 64 << 10);
        }
        assert!(records.finish().is_ok());

        let mut records = PullRecords::new("alpine:3.20");
        let endless = vec![b'x'; 64 << 10];
        let taken = (0..64).take_while(|_| records.push(&endless)).count();
        assert_eq!(taken, MAX_PULL_RECORD / endless.len());
        assert!(records.record.capacity() <= 2 * MAX_PULL_RECORD);
        let err = records.finish().unwrap_err().to_string();
        assert!(err.contains("too long"), "{err}");

        // Split anywhere, and with no line end after the last record.
        let failed = b"{\"status\":\"Pulling\"}\n{\"error\":\"toomanyrequests\"}";
        for cut in 0..failed.len() {
            let mut records = PullRecords::new("alpine:3.20");
            assert!(records.push(&failed[..cut]) && records.push(&failed[cut..]));
            let err = records.finish().unwrap_err().to_string();
            assert!(err.contains("toomanyrequests"), "{err}");
        }
    }

    /// A pull that fails while Docker goes on sending ends at the record that says so. The
    /// connection under the rest is given up: the next request goes on over one new checked
    /// connection, and a bound session sends nothing more.
    #[tokio::test]
    async fn a_failed_pull_ends_at_its_error_and_gives_the_connection_up() {
        use crate::host::{EndpointTarget, ResolveEnv};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let chunk = |record: &str| format!("{:x}\r\n{record}\n\r\n", record.len() + 1);
        let more = chunk(r#"{"status":"Downloading"}"#);
        let failing = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_owned()
            + &more
            + &chunk(r#"{"error":"disk full"}"#);
        let conns = Arc::new(AtomicUsize::new(0));
        let dialled = Arc::clone(&conns);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let mut open = tokio::task::JoinSet::new();
            while let Ok((mut stream, _)) = listener.accept().await {
                dialled.fetch_add(1, Ordering::SeqCst);
                let (more, failing) = (more.clone(), failing.clone());
                open.spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 1024];
                    loop {
                        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                            match stream.read(&mut buf).await {
                                Ok(n) if n > 0 => req.extend_from_slice(&buf[..n]),
                                _ => return,
                            }
                        }
                        let line = String::from_utf8_lossy(&req).into_owned();
                        req.clear();
                        let answer = |status: &str, body: &str| {
                            format!(
                                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            )
                        };
                        let whole = if line.contains("/info") {
                            answer("200 OK", r#"{"ID":"ENGINE-AAA"}"#)
                        } else if line.contains("fromImage=refused") {
                            answer("404 Not Found", r#"{"message":"no such image"}"#)
                        } else if line.contains("fromImage=") {
                            let _ = stream.write_all(failing.as_bytes()).await;
                            // Until the client hangs up.
                            while stream.write_all(more.as_bytes()).await.is_ok() {
                                tokio::time::sleep(Duration::from_millis(1)).await;
                            }
                            return;
                        } else {
                            answer("200 OK", r#"{"Id":"sha256:local"}"#)
                        };
                        if stream.write_all(whole.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port,
            base_path: String::new(),
            tls: None,
        };
        for bound in [false, true] {
            let mut session = EngineSession::open(&target, "1.45", &ResolveEnv::default())
                .await
                .unwrap();
            if bound {
                session = session.without_reconnect();
            }
            let err = pull_image(&session, "refused").await.unwrap_err();
            assert!(matches!(err, ContainerError::NotFound(_)), "{err}");
            let before = conns.load(Ordering::SeqCst);
            let pull = tokio::time::timeout(Duration::from_secs(30), pull_image(&session, "big"));
            let err = pull.await.expect("ends at the error record").unwrap_err();
            assert!(err.to_string().contains("disk full"), "{err}");
            let next = local_image_digest(&session, "big").await;
            let redialled = conns.load(Ordering::SeqCst) - before;
            if bound {
                assert!(next.is_err(), "{next:?}");
                assert_eq!(redialled, 0);
            } else {
                assert_eq!(next.unwrap().as_deref(), Some("sha256:local"));
                assert_eq!(redialled, 1);
            }
            session.close().await;
        }
        server.abort();
    }

    #[test]
    fn go_ownership_and_proxied_labels_match_desktop_9aeb83bc() {
        let mut go_labels = BTreeMap::new();
        go_labels.insert(LABEL_MANAGED.to_owned(), "true".to_owned());
        go_labels.insert(LABEL_RUNTIME.to_owned(), "existing-docker".to_owned());
        go_labels.insert(LABEL_SERVICE.to_owned(), "pawns".to_owned());
        go_labels.insert(LABEL_VERSION.to_owned(), "1".to_owned());
        assert!(is_desktop_container(&go_labels));
        assert!(!is_proxied(&go_labels));
        assert!(!is_other_cashpilot_container(&go_labels));

        // Proxied copy uses cashpilot.proxy=<id>
        let mut proxied = go_labels.clone();
        proxied.insert(LABEL_PROXY.to_owned(), "7".to_owned());
        assert!(is_desktop_container(&proxied));
        assert!(is_proxied(&proxied));

        // Worker container has cashpilot.managed=true without existing-docker
        let mut worker = BTreeMap::new();
        worker.insert(LABEL_MANAGED.to_owned(), "true".to_owned());
        worker.insert(LABEL_SERVICE.to_owned(), "pawns".to_owned());
        assert!(!is_desktop_container(&worker));
        assert!(is_other_cashpilot_container(&worker));
    }
}
