//! Docker Engine HTTP REST API helpers and response decoders (R35).
//!
//! Ownership labels, hardening, device allowlist, pull-stream checking, set-aside rollback,
//! and copy-volume checks mirror Go `internal/runtime/` (`9aeb83bc`).

pub mod mystnodes;

use crate::drift::normalize_arch_family;
use crate::drift::{ContainerShape, LABEL_DEPLOYED_BY, cap_names};
use crate::gpu::{
    DaemonFacts, KFD_DEVICE, is_allowed_device, is_allowed_render_node, is_serial_device,
    stamp_gpu_env, with_gpu_hint,
};
use crate::host::EndpointTarget;
use crate::session::{EngineSession, SessionError, versioned_path};
use crate::settle::{
    HoldMarks, IMAGE_UPDATE_UNDONE_PREFIX, LABEL_HEALTH_SIGNALS_HINT, SettleSignal, SettleTiming,
    Warnings, remove_old_image, settle,
};
use crate::transport::{DEFAULT_REQUEST_TIMEOUT, HttpResponse, PinnedConnection, TransportError};
use crate::wallet::{
    ENV_WALLET_PHRASE, ENV_WALLET_STORED, LABEL_SEED_FILE_HINT, LABEL_WALLET_MODE_HINT,
    SeedFileHint, WalletOutcome, check_wallet_request, prepare_wallet, undo_wallet, wallet_stays,
};
use bytes::Bytes;
use cashpilot_desktop_app::i18n::{self, join, say};
use cashpilot_desktop_app::settings::secret_files_not_built;
use cashpilot_desktop_app::traits::StartPrograms;
use cashpilot_desktop_app::{
    AllDeploys, Back, ContainerDetails, ContainerError, ContainerEvent, ContainerInfo,
    ContainerStats, DeploySpec, DirectHold, DirectServices, DirectSettled, HeldSlug, HoldStep,
    LABEL_ATTEMPT, Listed, LocalImage, MountSpec, NOT_ON_NETWORK, OpenDeploy, OpenDeploys,
    Recovery, RemovalPlan, RemoveOptions, RouteError, Settled, StartGate, StartedBy, StopNote,
    TakenContainer, TakenMount, TakenRole, Unfinished, listed_name, own_name, stopped_by_user,
};
pub use cashpilot_desktop_app::{SET_ASIDE_SUFFIX, set_aside_base};
use cashpilot_desktop_native::secretenv::{
    ImageRun, NoPlan, PlanInput, SecretConfig, SecretPlan, plan_secrets, secret_logical_view,
    secret_shaped,
};
use http::{Method, StatusCode};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::pin::Pin;
use std::sync::Arc;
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
    cashpilot_desktop_app::listed_name(names).to_owned()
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

/// Another CashPilotClub program made the container `name`.
fn made_elsewhere(name: &str) -> String {
    let who = say("go.runtime.other.program.who", &[("name", name)]);
    let manage = say("go.runtime.other.program.manage", &[]);
    let args = [("who", who.as_str()), ("manage", manage.as_str())];
    say("go.runtime.other.leftAsIs", &args)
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
        return Err(ContainerError::Conflict(made_elsewhere(name)));
    }
    Err(ContainerError::Conflict(say(
        "go.runtime.other.notDesktops",
        &[("name", name)],
    )))
}

/// Whether `labels` say that the container is the direct copy `instance` of `slug`, made by this
/// app. Nothing but such a one is started, stopped, removed or renamed as that copy.
fn is_copy_of(labels: &BTreeMap<String, String>, slug: &str, instance: u32) -> bool {
    is_desktop_container(labels)
        && !is_proxied(labels)
        && labels.get(LABEL_SERVICE).map(String::as_str) == Some(slug)
        && instance_of(labels) == normalize_instance(instance)
}

/// [`is_copy_of`] for the container `name`, and why not.
fn check_copy_of(
    name: &str,
    labels: &BTreeMap<String, String>,
    slug: &str,
    instance: u32,
) -> Result<(), ContainerError> {
    check_desktop_owned(name, labels)?;
    if is_copy_of(labels, slug, instance) {
        return Ok(());
    }
    Err(ContainerError::Conflict(say(
        "go.runtime.recover.replaced",
        &[("name", name)],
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
    #[serde(default, rename = "Names", deserialize_with = "null_is_empty")]
    names: Vec<String>,
    #[serde(default, rename = "Image")]
    image: String,
    #[serde(default, rename = "State")]
    state: String,
    #[serde(default, rename = "Labels", deserialize_with = "null_is_empty")]
    labels: BTreeMap<String, String>,
}

/// In a full list, a container of somebody else can have `null` for no labels or names.
fn null_is_empty<'de, D, T>(from: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::deserialize(from)?.unwrap_or_default())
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
        let name = match summary_name(&item.names) {
            none if none.is_empty() => container_name(&slug, instance),
            name => name,
        };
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

/// Every container that has all of `labels`, each `key=value`, stopped ones included. Without
/// `labels` it is every container.
async fn list_labelled(
    session: &EngineSession,
    labels: &[String],
) -> Result<Vec<ApiContainerSummary>, ContainerError> {
    let mut path = "/containers/json?all=1".to_owned();
    if !labels.is_empty() {
        let filters = json!({ "label": labels }).to_string();
        path.push_str(&format!("&filters={}", encode_seg(&filters)));
    }
    let resp = session
        .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, "list containers")?;
    serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid container list JSON: {e}")))
}

/// The proof that the container `id` of the service that `held` has the lock of may be started by
/// the app itself. An error: why it may not (see [`Settled`]).
pub async fn settled<'h>(
    session: &EngineSession,
    held: &'h HeldSlug,
    id: &str,
    notes: &OpenDeploys,
) -> Result<Settled<'h>, ContainerError> {
    let all = list_labelled(session, &[]).await?;
    settled_in(&all, held, id, notes, StartedBy::App)
}

/// [`settled`], from the list `all` of every container.
fn settled_in<'h>(
    all: &[ApiContainerSummary],
    held: &'h HeldSlug,
    id: &str,
    notes: &OpenDeploys,
    by: StartedBy,
) -> Result<Settled<'h>, ContainerError> {
    Settled::of(held, id, listed(all), notes, by).map_err(ContainerError::Conflict)
}

fn listed(all: &[ApiContainerSummary]) -> impl Iterator<Item = Listed<'_>> + Clone {
    all.iter()
        .map(|c| (c.id.as_str(), listed_name(&c.names), &c.labels))
}

/// The notes in `notes` for the engine of `session`, whose folder is `engine`. Docker is asked for
/// its containers only when there are notes of another engine. Without an answer nobody knows
/// whether one of those is about a container here, so that is an error.
pub async fn notes_on(
    session: &EngineSession,
    engine: &str,
    notes: &OpenDeploys,
    cancel: &CancellationToken,
) -> Result<OpenDeploys, ContainerError> {
    let mut own = notes.on(engine);
    let all = if own.others() {
        cancellable(cancel, list_labelled(session, &[])).await?
    } else {
        Vec::new()
    };
    own.find(listed(&all));
    Ok(own)
}

/// [`notes_on`] for a stop of the user, which is sent whatever the notes are. When nobody knows
/// whether one of another engine is about a container here, the stop says so.
pub async fn notes_for_stop(
    session: &EngineSession,
    engine: &str,
    notes: &OpenDeploys,
    cancel: &CancellationToken,
) -> Result<OpenDeploys, ContainerError> {
    match notes_on(session, engine, notes, cancel).await {
        Err(e) if e != ContainerError::Cancelled => {
            let mut own = notes.on(engine);
            own.not_found(&reason_of(&e));
            Ok(own)
        }
        found => found,
    }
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
    let of_desktop = [
        format!("{LABEL_MANAGED}=true"),
        format!("{LABEL_RUNTIME}={DESKTOP_RUNTIME_LABEL}"),
    ];
    let items = list_labelled(session, &of_desktop).await?;

    let direct =
        |c: &ApiContainerSummary| is_desktop_container(&c.labels) && !is_proxied(&c.labels);
    let unclear = items
        .iter()
        .filter(|item| {
            let left_out = |key: &str| !item.labels.contains_key(key);
            direct(item)
                || item.labels.is_empty()
                || item.labels.contains_key(LABEL_SERVICE)
                    && (left_out(LABEL_MANAGED) || left_out(LABEL_RUNTIME))
        })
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
    } else if !is_desktop_container(&item.labels) {
        "who made it"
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
    pub(crate) id: String,
    #[serde(default, rename = "Name")]
    pub(crate) name: String,
    #[serde(default, rename = "Image")]
    image_id: String,
    #[serde(default, rename = "State")]
    pub(crate) state: ApiInspectState,
    #[serde(default, rename = "RestartCount")]
    pub(crate) restart_count: i64,
    #[serde(rename = "Config")]
    pub(crate) config: ApiInspectConfig,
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
    pub(crate) fn up(&self) -> Option<bool> {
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
pub(crate) struct ApiInspectConfig {
    #[serde(default, rename = "Image")]
    image: String,
    #[serde(default, rename = "Env")]
    env: Vec<String>,
    /// Docker always sends them. Without them nobody knows whose the container is.
    #[serde(rename = "Labels")]
    pub(crate) labels: BTreeMap<String, String>,
    #[serde(default, rename = "Entrypoint")]
    entrypoint: Option<Vec<String>>,
    #[serde(default, rename = "Cmd")]
    cmd: Option<Vec<String>>,
    #[serde(default, rename = "StopTimeout")]
    stop_timeout: Option<i64>,
}

impl ApiInspectConfig {
    /// The entrypoint and the names of the variables that the service itself has. One that gets
    /// its logins from a file is started by our program, and Docker lists neither.
    fn of_service(&self) -> (Vec<String>, BTreeSet<String>) {
        let name = |e: &String| e.split_once('=').map_or(e.clone(), |(k, _)| k.to_owned());
        let mut names: BTreeSet<String> = self.env.iter().map(name).collect();
        let made = SecretConfig {
            env: Vec::new(),
            entrypoint: self.entrypoint.clone(),
            cmd: self.cmd.clone(),
            labels: self.labels.clone(),
        };
        if !secret_shaped(Some(&made)) {
            return (made.entrypoint.unwrap_or_default(), names);
        }
        let (entrypoint, in_file) = secret_logical_view(&made);
        names.extend(in_file);
        (entrypoint, names)
    }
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
    let got: ApiInspectResponse = serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid inspect JSON: {e}")))?;
    // Each step goes by the ID, so without one there is nothing to act on.
    if got.id.is_empty() {
        return Err(ContainerError::Failed(format!(
            "Docker did not say the ID of {id_or_name}"
        )));
    }
    Ok(got)
}

pub async fn inspect_container(
    session: &EngineSession,
    slug: &str,
    instance: u32,
) -> Result<ContainerDetails, ContainerError> {
    let name = container_name(slug, instance);
    Ok(details_of(inspect_raw(session, &name).await?, slug))
}

fn details_of(raw: ApiInspectResponse, slug: &str) -> ContainerDetails {
    let env_keys = raw.config.of_service().1.into_iter().collect();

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

    ContainerDetails {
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
    }
}

/// Inspect all Desktop-managed containers into `ContainerShape` records for R41 drift detection.
/// Mirrors Go `internal/runtime/container_drift.go:88-124`.
/// The service and the environment of each container that a deploy which is not finished is about:
/// those that `known` names, and each pair with one that was set aside. One that cannot be read is
/// left out.
pub(crate) async fn environments_of_unfinished(
    session: &EngineSession,
    known: &AllDeploys,
) -> Result<Vec<(String, BTreeMap<String, String>)>, ContainerError> {
    let filters = json!({"label": [format!("{LABEL_MANAGED}=true")]}).to_string();
    let path = format!("/containers/json?all=1&filters={}", encode_seg(&filters));
    let resp = session
        .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, "list containers")?;
    let items: Vec<ApiContainerSummary> = serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid container list JSON: {e}")))?;
    let base = |name: &str| {
        let name = name.trim_start_matches('/');
        name.strip_suffix(SET_ASIDE_SUFFIX)
            .unwrap_or(name)
            .to_owned()
    };
    let names = || items.iter().flat_map(|c| &c.names);
    let mut open: BTreeSet<String> = names()
        .filter(|name| name.ends_with(SET_ASIDE_SUFFIX))
        .map(|name| base(name))
        .collect();
    open.extend(known.notes.iter().map(|n| n.name.clone()));
    let mut out = Vec::new();
    for item in &items {
        // A note can name a container that has another name now.
        let noted = known.notes.iter().any(|n| match &n.note {
            Unfinished::Open(note) | Unfinished::Done(note) => {
                note.old == item.id
                    || (!note.attempt.is_empty()
                        && item.labels.get(LABEL_ATTEMPT) == Some(&note.attempt))
            }
            _ => false,
        });
        if !noted && !item.names.iter().any(|name| open.contains(&base(name))) {
            continue;
        }
        let Ok(raw) = inspect_raw(session, &item.id).await else {
            continue;
        };
        let env = raw.config.env.iter().filter_map(|e| e.split_once('='));
        let env = env.map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
        let slug = item.labels.get(LABEL_SERVICE).cloned();
        out.push((slug.unwrap_or_default(), env));
    }
    Ok(out)
}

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
    let (entrypoint, mut env_keys) = raw.config.of_service();
    env_keys.remove("");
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
        entrypoint,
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

/// The build that `image` names on this computer. `None`: there is none.
pub async fn local_image(
    session: &EngineSession,
    image: &str,
) -> Result<Option<LocalImage>, ContainerError> {
    let path = format!("/images/{}/json", encode_seg(image));
    let resp = session
        .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    if resp.status == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    check_status(&resp, &format!("inspect image {image}"))?;
    image_of(&resp.body)
}

fn image_of(body: &[u8]) -> Result<Option<LocalImage>, ContainerError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct ImageInspect {
        id: Option<String>,
        repo_digests: Option<Vec<String>>,
        created: Option<String>,
    }
    let read: ImageInspect = serde_json::from_slice(body)
        .map_err(|e| ContainerError::Failed(format!("invalid image inspect JSON: {e}")))?;
    let id = read.id.filter(|id| !id.is_empty());
    Ok(id.map(|id| LocalImage {
        id,
        repo_digests: read.repo_digests.unwrap_or_default(),
        created: read.created.unwrap_or_default(),
    }))
}

/// For what is shown only: it can be the digest of any repository, or the ID when there is none.
/// Two builds are compared by their [`LocalImage::id`].
pub async fn local_image_digest(
    session: &EngineSession,
    image: &str,
) -> Result<Option<String>, ContainerError> {
    let read = local_image(session, image).await?;
    Ok(read.map(|image| {
        let mut digests = image.repo_digests.iter().filter_map(|d| d.split_once('@'));
        let digest = digests.next().map(|(_, digest)| digest.to_owned());
        digest.filter(|d| !d.is_empty()).unwrap_or(image.id)
    }))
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
    #[serde(default, rename = "Config")]
    config: Option<ImageConfig>,
    /// Whom the image runs as.
    #[serde(skip)]
    user: String,
}

#[derive(Debug, Default, Deserialize)]
struct ImageConfig {
    #[serde(default, rename = "Entrypoint")]
    entrypoint: Option<Vec<String>>,
    #[serde(default, rename = "Cmd")]
    cmd: Option<Vec<String>>,
    #[serde(default, rename = "Labels")]
    labels: Option<BTreeMap<String, String>>,
    #[serde(default, rename = "User")]
    user: Option<Value>,
}

/// Whether a wallet may have to go into a file that the user of the image reads.
fn wallet_needs_image_user(spec: &DeploySpec) -> bool {
    normalize_instance(spec.instance) == 1
        && spec.user.as_deref().unwrap_or_default().is_empty()
        && spec
            .labels
            .get(LABEL_SEED_FILE_HINT)
            .is_some_and(|hint| !hint.trim().is_empty())
}

/// What a pulled image runs, and its ID. A daemon that cannot describe the image it just
/// pulled stops the deploy (Go `runtime.go:417-427`).
async fn inspect_image_config(
    session: &EngineSession,
    spec: &DeploySpec,
) -> Result<(ImageInspectResp, Vec<String>, Vec<String>), ContainerError> {
    let image = &spec.image;
    let no_user = |why: String| {
        ContainerError::Failed(if wallet_needs_image_user(spec) {
            cashpilot_wallet_seed::NOT_ROOT.to_owned()
        } else {
            why
        })
    };
    let path = format!("/images/{}/json", encode_seg(image));
    let resp = session
        .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, &format!("could not inspect image {image}"))?;
    let mut parsed: ImageInspectResp = serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("invalid image inspect JSON: {e}")))?;
    let Some(cfg) = parsed.config.take() else {
        return Err(no_user(format!(
            "the container runtime did not describe image {image}"
        )));
    };
    // A container has the labels of its image too, and with one of these it would not be known
    // as the copy that it is.
    let labels = cfg.labels.unwrap_or_default();
    if let Some(label) = [LABEL_ROLE, LABEL_PROXY, LABEL_INSTANCE]
        .into_iter()
        .find(|key| labels.get(*key).is_some_and(|v| !v.is_empty()))
    {
        return Err(ContainerError::Failed(format!(
            "image {image} has the label {label}, which only CashPilotClub Desktop may set on a container. Nothing was changed"
        )));
    }
    // Docker leaves the name out when it is empty.
    parsed.user = match cfg.user {
        None => String::new(),
        Some(Value::String(user)) => user,
        Some(_) => {
            return Err(no_user(format!(
                "invalid image inspect JSON: the user of image {image} is not a text"
            )));
        }
    };
    Ok((
        parsed,
        cfg.entrypoint.unwrap_or_default(),
        cfg.cmd.unwrap_or_default(),
    ))
}

/// Pull the image of `spec` and check that a deploy takes it, before anything is taken down for
/// that deploy.
pub async fn prepare_image(
    session: &EngineSession,
    spec: &DeploySpec,
    programs: StartPrograms,
) -> Result<(), ContainerError> {
    pull_image(session, &spec.image).await?;
    let (pulled, entrypoint, cmd) = inspect_image_config(session, spec).await?;
    let image = ImageRun {
        entrypoint,
        cmd,
        user: pulled.user,
    };
    let own = entrypoint_hint(spec.labels.get(LABEL_ENTRYPOINT_HINT))?;
    if spec.keys_in_file.is_empty() {
        return Ok(());
    }
    // The program runs on Docker's processor, also when the image is for another one: what
    // translates the image's programs starts only after it.
    let machine = get_info(session).await?.architecture;
    let mut env = spec.env.clone();
    env.retain(|key, _| key != ENV_WALLET_PHRASE && key != ENV_WALLET_STORED);
    plan_for(spec, &env, &own, &image, &machine, programs).map(drop)
}

fn entrypoint_hint(hint: Option<&String>) -> Result<Vec<String>, ContainerError> {
    match hint {
        Some(v) if !v.trim().is_empty() => serde_json::from_str(v)
            .map_err(|e| ContainerError::Failed(format!("invalid entrypoint hint: {e}"))),
        _ => Ok(Vec::new()),
    }
}

/// How the container gets its logins as a file, or `None` when `spec` wants none in one. An error
/// when that cannot be done: the logins never become plain variables instead.
fn plan_for(
    spec: &DeploySpec,
    env: &BTreeMap<String, String>,
    entrypoint: &[String],
    image: &ImageRun,
    machine: &str,
    programs: StartPrograms,
) -> Result<Option<SecretPlan>, ContainerError> {
    if spec.keys_in_file.is_empty() {
        return Ok(None);
    }
    // The program and the owner of the file are of this container, so its own user counts.
    let image = ImageRun {
        user: spec.user.clone().unwrap_or_else(|| image.user.clone()),
        ..image.clone()
    };
    let input = PlanInput {
        slug: &spec.slug,
        keys: &spec.keys_in_file,
        env,
        cmd: &spec.command,
        entrypoint: (!entrypoint.is_empty()).then_some(entrypoint),
        image: &image,
        shim: programs.of(normalize_arch_family(machine)),
    };
    plan_secrets(&input).map_err(|no| {
        ContainerError::Failed(match no {
            NoPlan::NoProgram => secret_files_not_built(&i18n::current()),
            NoPlan::Because(why) => why,
        })
    })
}

/// Copy the login file and the start program into a container that was made and never started.
async fn hand_secrets(
    session: &EngineSession,
    id: &str,
    name: &str,
    plan: &SecretPlan,
) -> Result<(), ContainerError> {
    let path = format!(
        "/containers/{}/archive?path={}",
        encode_seg(id),
        encode_seg("/")
    );
    let tar = Bytes::from(plan.archive(unix_now().unsigned_abs()));
    let mime = Some("application/x-tar");
    let resp = session
        .request(Method::PUT, &path, Some(tar), mime, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)?;
    check_status(&resp, &format!("copy logins to {name}")).map_err(|e| by_name(e, id, name))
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
            ContainerError::NotFound(say("go.runtime.recover.replaced", &[("name", name)])),
        ),
        Err(e) if gated => Err(needs_a_deploy(e, name)),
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
fn needs_a_deploy(err: ContainerError, name: &str) -> ContainerError {
    match err {
        ContainerError::NotFound(why) | ContainerError::Failed(why)
            if why.contains("network ") && why.contains(" not found") =>
        {
            not_on_network(join(
                &why,
                &say("go.runtime.recover.hintDeploy", &[("name", name)]),
            ))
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
    if mode.is_empty() {
        return Some(say("go.runtime.fence.networksUnknown", &[]));
    }
    if mode != FENCE_NETWORK {
        return Some(say("go.runtime.fence.networkMode", &[("mode", mode)]));
    }
    if let Some(other) = networks.iter().find(|n| n.as_str() != FENCE_NETWORK) {
        return Some(say("go.runtime.fence.alsoAttached", &[("network", other)]));
    }
    if !networks.iter().any(|n| n == FENCE_NETWORK) {
        return Some(say(
            "go.runtime.fence.notAttached",
            &[("network", FENCE_NETWORK)],
        ));
    }
    None
}

/// Whether a container runs only behind the LAN fence: its own label says so, or its service
/// is one that does.
fn runs_behind_fence(labels: &BTreeMap<String, String>, gate: StartGate<'_>) -> bool {
    gate.fence_network.is_some() || labelled_gated(labels)
}

pub(crate) fn labelled_gated(labels: &BTreeMap<String, String>) -> bool {
    labels.get(LABEL_FENCE_GATED).map(String::as_str) == Some("true")
}

/// The filter holds no network now.
pub(crate) fn not_filtered() -> ContainerError {
    not_on_network(say(
        "go.runtime.fence.notFiltered",
        &[("network", FENCE_NETWORK)],
    ))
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
            (Some(net), Some(at)) if !net.id().is_empty() && at.network_id == net.id() => {
                return Ok(());
            }
            _ => say(
                "go.runtime.fence.notFiltered",
                &[("network", FENCE_NETWORK)],
            ),
        },
    };
    Err(not_on_network(say(
        "go.runtime.fence.gatedOffFence",
        &[("name", called(c)), ("problem", &problem)],
    )))
}

fn instance_of(labels: &BTreeMap<String, String>) -> u32 {
    labels
        .get(LABEL_INSTANCE)
        .and_then(|s| s.parse::<u32>().ok())
        .map(normalize_instance)
        .unwrap_or(1)
}

/// The container that a deploy replaces, as the one look finds it.
enum Old {
    /// The deploy replaces nothing.
    None,
    /// It is not there any more, and nothing has taken its place.
    Gone,
    Here(Box<ApiInspectResponse>),
    /// Somebody made it again from itself, so it has another ID.
    Successor(Box<ApiInspectResponse>),
    /// It is not there, and something that is not proven to be ours has the set-aside name.
    Unproven,
}

/// Which containers a note is about, from one full list. The old one is then looked at by its ID.
struct Look {
    /// What the deploy made: the ID and the name of each container with its label.
    new: Vec<(String, String)>,
    old: Old,
    /// The ID of the container that has the name of the service.
    holder: Option<String>,
    /// The names of the other containers of this copy of the service.
    others: Vec<String>,
}

/// The name of an inspected container.
fn called(c: &ApiInspectResponse) -> &str {
    c.name.trim_start_matches('/')
}

/// Docker did not say enough about the containers of `name` to go on.
fn unclear(name: &str) -> ContainerError {
    ContainerError::Failed(say("go.runtime.recover.unclear", &[("name", name)]))
}

/// The one look at the containers of the deploy `note` of `name`. A failed or unclear answer is
/// an error, and then nothing may be changed.
async fn look(
    session: &EngineSession,
    name: &str,
    note: &OpenDeploy,
) -> Result<Look, ContainerError> {
    let all = list_labelled(session, &[]).await?;
    if all.iter().any(|c| c.id.is_empty()) {
        return Err(unclear(name));
    }
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    let made_in = |c: &ApiContainerSummary, attempt: &str| {
        !attempt.is_empty() && c.labels.get(LABEL_ATTEMPT).map(String::as_str) == Some(attempt)
    };
    let ours = |c: &ApiContainerSummary| {
        is_copy_of(&c.labels, &note.service, instance_of(&c.labels))
            && container_name(&note.service, instance_of(&c.labels)) == name
    };
    let is_new = |c: &ApiContainerSummary| c.id != note.old && made_in(c, &note.attempt);
    let again: Vec<&ApiContainerSummary> = all
        .iter()
        .filter(|c| !is_new(c))
        .filter(|c| made_in(c, &note.old_attempt) || ours(c) && summary_name(&c.names) == aside)
        .collect();
    let (here, id) = if note.old.is_empty() {
        (false, None)
    } else if all.iter().any(|c| c.id == note.old) {
        (true, Some(note.old.as_str()))
    } else {
        match again[..] {
            [] => (false, None),
            [one] => (false, Some(one.id.as_str())),
            _ => {
                return Err(ContainerError::Conflict(say(
                    "go.runtime.recover.manyPrevious",
                    &[("name", name)],
                )));
            }
        }
    };
    let old = match id {
        Some(id) => {
            let c = match inspect_raw(session, id).await {
                Err(ContainerError::NotFound(_)) => {
                    return Err(unclear(name));
                }
                c => Box::new(c?),
            };
            if called(&c).is_empty() {
                return Err(unclear(name));
            }
            if here {
                Old::Here(c)
            } else {
                Old::Successor(c)
            }
        }
        None if note.old.is_empty() => Old::None,
        None if all.iter().any(|c| summary_name(&c.names) == aside) => Old::Unproven,
        None => Old::Gone,
    };
    let named = |c: &ApiContainerSummary| (c.id.clone(), summary_name(&c.names));
    Ok(Look {
        new: all.iter().filter(|c| is_new(c)).map(named).collect(),
        old,
        holder: all
            .iter()
            .find(|c| summary_name(&c.names) == name)
            .map(|c| c.id.clone()),
        others: all
            .iter()
            .filter(|c| ours(c) && !is_new(c) && Some(c.id.as_str()) != id)
            .map(|c| summary_name(&c.names))
            .collect(),
    })
}

/// Stop the container `c`, with its own stop time, and look at it again. An error when it is not
/// down then.
async fn stop_and_look(
    session: &EngineSession,
    c: &ApiInspectResponse,
) -> Result<ApiInspectResponse, ContainerError> {
    let secs = c.config.stop_timeout.and_then(|s| u32::try_from(s).ok());
    let stopped = stop_container_by_name(session, &c.id, secs.unwrap_or(0)).await;
    let now = inspect_raw(session, &c.id).await?;
    if now.state.up() == Some(false) {
        return Ok(now);
    }
    let why = stopped.err().map_or_else(
        || say("go.runtime.recover.stillRuns", &[]),
        |e| reason_of(&e),
    );
    let id = &c.id;
    Err(ContainerError::Failed(say(
        "go.runtime.recover.stopFailed",
        &[("name", called(c)), ("error", &why.replace(id, called(c)))],
    )))
}

/// Give the container `id` the name `name`, and look at it again: what it was attached to before
/// is no proof of what it is attached to now, and the answer to the rename can be lost.
async fn rename_and_look(
    session: &EngineSession,
    id: &str,
    from: &str,
    name: &str,
) -> Result<ApiInspectResponse, ContainerError> {
    let renamed = rename_container(session, id, name).await;
    let now = inspect_raw(session, id).await?;
    if called(&now) == name {
        return Ok(now);
    }
    let why = renamed.err().map_or_else(
        || say("go.runtime.recover.keptName", &[]),
        |e| reason_of(&e),
    );
    Err(ContainerError::Failed(format!(
        "{}: {why}",
        say(
            "go.runtime.aside.putBackFailed",
            &[("aside", from), ("name", name)]
        )
    )))
}

/// What a deploy asked Docker to create.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Create {
    /// Nobody knows: its answer did not come, or this is a later pass. It can still happen.
    #[default]
    Unknown,
    NotSent,
    Refused,
    Answered,
}

/// What only the deploy itself knows for its own undo.
#[derive(Default)]
struct Tried<'a> {
    /// Docker answered the stop of the old one with an error, so none is under way.
    stop_refused: bool,
    create: Create,
    /// A start of the new one was sent.
    started: bool,
    /// The wallet file that the deploy wrote. `None` once its earlier content is back.
    wallet: Option<&'a WalletOutcome>,
}

/// Undo the deploy `note` of `name`, which reported no success: what it made goes, by its ID, and
/// what it replaced gets its name back, and runs again if the deploy is what stopped it. A failed
/// deploy, a cancelled one and every recovery come here. Each step goes by what Docker says at
/// that moment, so a pass that was cut is simply done again. An error: the note stays, and what
/// is not proven is not touched.
async fn undo(
    session: &EngineSession,
    name: &str,
    note: &OpenDeploy,
    known: Known<'_>,
    gate: StartGate<'_>,
    gated: bool,
    tried: &mut Tried<'_>,
) -> Result<Recovery, ContainerError> {
    let stays = |why| {
        let each_time = false;
        Ok(Recovery::Stays { why, each_time })
    };
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    let first = look(session, name, note).await?;
    let nothing_new = first.new.is_empty();
    match &first.old {
        Old::None | Old::Here(_) => {}
        Old::Successor(c) if called(c) == name || called(c) == aside => {}
        Old::Gone if nothing_new => {
            known.over(name, note);
            return Ok(Recovery::Nothing);
        }
        _ => return stays(gone_replaced(name, &first)),
    }
    // Without its label nothing says which container the deploy made, so none is removed.
    if note.attempt.is_empty() && !first.others.is_empty() {
        return stays(unproven_replacement(name, &aside));
    }
    let seen = if nothing_new {
        first
    } else {
        let mut failed = None;
        for (id, _) in &first.new {
            if let Err(e) = remove_container_by_name(session, id, true, false).await {
                failed = Some(reason_of(&e));
            }
        }
        // Only a list without them proves that they are gone.
        let seen = look(session, name, note).await?;
        if let Some((_, left)) = seen.new.first() {
            let why = failed.unwrap_or_else(|| say("go.runtime.recover.thereAgain", &[]));
            return Err(ContainerError::Failed(format!(
                "{}: {why}",
                say("go.runtime.aside.removeLeftFailed", &[("name", left)])
            )));
        }
        seen
    };
    let (old, successor) = match seen.old {
        Old::None => (None, false),
        Old::Here(c) => (Some(c), false),
        // Its name was looked at before the removal, and it can have another one since.
        Old::Successor(c) if called(&c) == name || called(&c) == aside => (Some(c), true),
        Old::Successor(_) | Old::Gone | Old::Unproven => {
            return Err(unclear(name));
        }
    };
    let had_name = old.as_ref().is_some_and(|c| called(c) == name);
    let now = match old {
        Some(c) if !had_name => {
            if seen.holder.is_some() {
                return stays(say(
                    "go.runtime.recover.nameTaken",
                    &[("name", name), ("aside", called(&c))],
                ));
            }
            // From here on Docker refuses a create that is still under way.
            Some(rename_and_look(session, &c.id, called(&c), name).await?)
        }
        old => old.map(|c| *c),
    };
    let left_to_guard = |c: &ApiInspectResponse| gated || runs_behind_fence(&c.config.labels, gate);
    // A stop from before can still be under way, and would end after this.
    let now = match now {
        Some(c)
            if c.state.up() == Some(true)
                && !note.started_at.is_empty()
                && c.state.started_at == note.started_at
                && !note.attempt.is_empty()
                && !successor
                && !tried.stop_refused
                && !left_to_guard(&c) =>
        {
            Some(stop_and_look(session, &c).await?)
        }
        now => now,
    };
    let not_said = |_: &str| unclear(name);
    let up = match &now {
        Some(c) => Some(c.state.up().ok_or_else(|| not_said("state"))?),
        None => None,
    };
    // The file never changes under a container that runs, or that Docker may still make.
    let free = match up {
        Some(up) => !up,
        None => tried.create != Create::Unknown && !tried.started,
    };
    if free
        && let Some(wallet) = tried.wallet
        && undo_wallet(session, wallet).await
    {
        tried.wallet = None;
    }
    let back = match &now {
        None => Back::None,
        Some(_) if up == Some(true) => Back::Runs,
        Some(_) if note.started_at.is_empty() => Back::Stopped,
        Some(_) if successor => Back::Down,
        Some(c) => {
            if !note.starts_old(up, &c.state.started_at).map_err(not_said)? {
                Back::Stopped
            } else if left_to_guard(c) {
                Back::Guard
            } else {
                let gate = gate.for_the_old_one();
                let key = Key::Note { note, id: &c.id };
                match start_direct(session, gate, name, key, None).await {
                    Ok(()) => Back::Started,
                    // Only a rule that is known ends it. The app closes, or a setting cannot be
                    // read now: the note stays, and the next pass or the next start asks again.
                    Err(ContainerError::Refused(why)) if !why.is_unknown() => {
                        Back::Refused(why.to_string())
                    }
                    Err(e) => Back::NotStarted(reason_of(&e)),
                }
            }
        }
    };
    // Nothing keeps the name from a create that is still under way.
    let late = back == Back::None && nothing_new && tried.create == Create::Unknown;
    if !late && !matches!(back, Back::NotStarted(_)) {
        known.over(name, note);
    }
    if nothing_new && (back == Back::None || had_name && back == Back::Runs) {
        return Ok(Recovery::Nothing);
    }
    Ok(Recovery::Undone(back))
}

/// Finish the deploy `note` of `name`, which succeeded: only the old container still has to go,
/// and only beside exactly one new one. A failed step leaves the note, and the next pass begins
/// again. Nothing is started, and what somebody renamed is not touched.
async fn finish(
    session: &EngineSession,
    name: &str,
    note: &OpenDeploy,
    known: Known<'_>,
) -> Result<Recovery, ContainerError> {
    let stays = |why, each_time| Ok(Recovery::Stays { why, each_time });
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    let seen = look(session, name, note).await?;
    one_new_at_most(name, &seen)?;
    let (c, here) = match seen.old {
        Old::None | Old::Gone => {
            known.over(name, note);
            return Ok(Recovery::Nothing);
        }
        Old::Unproven => {
            return stays(
                say(
                    "go.runtime.recover.asideUnknown",
                    &[("name", name), ("aside", &aside)],
                ),
                false,
            );
        }
        Old::Here(c) => (c, true),
        Old::Successor(c) => (c, false),
    };
    let its_name = called(&c).to_owned();
    if seen.new.is_empty() {
        if its_name == name {
            known.over(name, note);
            return Ok(Recovery::Nothing);
        }
        let end = if its_name == aside {
            say("go.runtime.recover.hintEither", &[("name", name)])
        } else {
            say(
                "go.runtime.recover.hintRemoveOther",
                &[("other", &its_name), ("name", name)],
            )
        };
        return stays(
            join(
                &say(
                    "go.runtime.recover.newGone",
                    &[("name", name), ("other", &its_name)],
                ),
                &end,
            ),
            false,
        );
    }
    if its_name == aside {
        let failed = match remove_old(session, name, note, &c, here).await? {
            None => {
                known.over(name, note);
                return Ok(Recovery::Nothing);
            }
            Some(why) => why,
        };
        // Docker does not start it by itself any more. When that fails too, a later pass stops it.
        let _ = set_restart_policy(session, &c.id, "no").await;
        return Err(ContainerError::Failed(say(
            "go.runtime.recover.oldNotRemoved",
            &[("name", name), ("aside", &aside), ("error", &failed)],
        )));
    }
    if is_cashpilot_name(&its_name, &c.id, &note.service) {
        return stays(
            say(
                "go.runtime.recover.oldOtherName",
                &[("name", name), ("other", &its_name)],
            ),
            false,
        );
    }
    match c.state.up() {
        Some(true) => stays(
            say(
                "go.runtime.recover.bothRun",
                &[("name", name), ("other", &its_name)],
            ),
            true,
        ),
        Some(false) => {
            known.over(name, note);
            Ok(Recovery::Told(say(
                "go.runtime.recover.oldRenamed",
                &[("name", name), ("other", &its_name)],
            )))
        }
        None => Err(unclear(name)),
    }
}

/// Outside an undo, nobody knows which one of several to keep.
fn one_new_at_most(name: &str, seen: &Look) -> Result<(), ContainerError> {
    if seen.new.len() < 2 {
        return Ok(());
    }
    let names: Vec<&str> = seen.new.iter().map(|(_, n)| n.as_str()).collect();
    Err(ContainerError::Conflict(say(
        "go.runtime.recover.manyNew",
        &[("name", name), ("names", &names.join(", "))],
    )))
}

/// Stop and remove the old container `c` of a deploy that succeeded. Not forced: one that
/// somebody started meanwhile is not killed. The reason when it could not be done; an error when
/// it may not be.
async fn remove_old(
    session: &EngineSession,
    name: &str,
    note: &OpenDeploy,
    c: &ApiInspectResponse,
    here: bool,
) -> Result<Option<String>, ContainerError> {
    if let Err(e) = stop_and_look(session, c).await {
        return Ok(Some(reason_of(&e)));
    }
    // The stop can take minutes, and the last copy never goes.
    let seen = look(session, name, note).await?;
    one_new_at_most(name, &seen)?;
    let same = |old: &Old| matches!(old, Old::Here(now) | Old::Successor(now) if now.id == c.id && called(now) == called(c));
    if seen.new.is_empty() || !same(&seen.old) {
        return Err(unclear(name));
    }
    let anonymous = here && note.service.starts_with("custom-");
    let removed = remove_container_by_name(session, &c.id, false, anonymous).await;
    Ok(match look(session, name, note).await?.old {
        Old::Gone => None,
        _ => Some(removed.err().map_or_else(
            || say("go.runtime.recover.thereAgain", &[]),
            |e| reason_of(&e),
        )),
    })
}

/// Whether `found` is the name of a direct copy of `service`.
fn is_copy_name(found: &str, service: &str) -> bool {
    let first = container_name(service, 1);
    found.strip_prefix(&first).is_some_and(|rest| {
        rest.is_empty()
            || rest
                .strip_prefix('-')
                .is_some_and(|n| n.parse::<u32>().is_ok())
    })
}

/// Whether `found` is a name that this app gives to a container of `service`, or the one that
/// Docker Compose gives it while it makes it again.
fn is_cashpilot_name(found: &str, id: &str, service: &str) -> bool {
    let short = format!("{}_", id.get(..12).unwrap_or(id));
    let found = found.strip_prefix(&short).unwrap_or(found);
    let found = found.strip_suffix(SET_ASIDE_SUFFIX).unwrap_or(found);
    is_copy_name(found, service)
}

/// Why nothing is undone: the container that a deploy of `name` replaced is not there any more,
/// or nobody knows whether what is there is that one.
fn gone_replaced(name: &str, seen: &Look) -> String {
    let made: Vec<&str> = seen.new.iter().map(|(_, n)| n.as_str()).collect();

    let old = match &seen.old {
        Old::Successor(c) => say(
            "go.runtime.recover.unknownRenamed",
            &[("name", name), ("other", called(c))],
        ),
        _ => say("go.runtime.recover.unknownGone", &[("name", name)]),
    };
    and_made(old, &made)
}

/// `why`, and what the last deploy made, when that is there.
fn and_made(why: String, made: &[&str]) -> String {
    if made.is_empty() {
        return why;
    }
    join(
        &why,
        &say("go.runtime.recover.made", &[("names", &made.join(", "))]),
    )
}

/// Why the containers `name` and `aside` both stay: the one that has the name may not be the one
/// that an unfinished deploy made. A removal of the service takes both and keeps the volumes, and
/// then nothing stops the next deploy.
fn unproven_replacement(name: &str, aside: &str) -> String {
    join(
        &say(
            "go.runtime.recover.unprovenNew",
            &[("name", name), ("aside", aside)],
        ),
        &say("go.runtime.recover.hintRemove", &[("name", name)]),
    )
}

/// The notes, and where to say what went wrong with them.
#[derive(Clone, Copy)]
pub struct Known<'a> {
    pub settling: &'a OpenDeploys,
    pub warnings: &'a Warnings,
}

impl Known<'_> {
    /// Take the note away. When that fails, the next pass finds that nothing is left to do.
    fn over(&self, name: &str, note: &OpenDeploy) {
        if let Err(e) = self.settling.over(name, note.shared) {
            self.warnings.say(e);
        }
    }
}

/// Settle the last deploy of `name`, a container of the service `slug`, which `held` has the lock
/// of: undo it, or finish it, as its note says. `gated`: the catalog says that the service runs
/// only behind the LAN fence. `gate` decides whether the old container may run again.
///
/// Without a note there can be a set-aside container of ours, as earlier versions leave it. A
/// container that has run holds `name`: then it is a leftover and goes, its volumes stay. Nothing
/// holds `name`: it gets its name back and is not started. One that never started is no proof of
/// anything, and both are kept. What Docker does not say is an error, and nothing is changed.
#[allow(clippy::too_many_arguments)]
pub async fn recover_set_aside(
    session: &EngineSession,
    held: &HeldSlug,
    slug: &str,
    name: &str,
    known: Known<'_>,
    gate: StartGate<'_>,
    gated: bool,
) -> Result<Recovery, ContainerError> {
    held.verify(slug)?;
    let stays = |why| {
        let each_time = false;
        Ok(Recovery::Stays { why, each_time })
    };
    let undo = async |open: &OpenDeploy| {
        let mut tried = Tried::default();
        undo(session, name, open, known, gate, gated, &mut tried).await
    };
    let unreadable = |why: &str| {
        // A removal cannot take away what is in a folder that cannot be read.
        if let Some(e) = known.settling.all().unread.first() {
            return say("go.runtime.recover.notesUnread", &[("why", e)]);
        }
        join(
            &say(
                "go.runtime.recover.noteUnread",
                &[("name", name), ("why", why)],
            ),
            &say("go.runtime.recover.hintRemove", &[("name", name)]),
        )
    };
    let empty = match known.settling.unfinished(name) {
        Unfinished::Open(note) | Unfinished::Done(note) if note.service != slug => {
            return Err(ContainerError::Conflict(say(
                "go.runtime.recover.noteOther",
                &[("name", name)],
            )));
        }
        Unfinished::Open(open) => return undo(&open).await,
        Unfinished::Done(done) => return finish(session, name, &done, known).await,
        Unfinished::Unreadable { why, shared: false } => return stays(unreadable(&why)),
        Unfinished::Unreadable { why, .. } => Some(Err(unreadable(&why))),
        Unfinished::Empty { shared } => Some(Ok(shared)),
        Unfinished::No => None,
    };
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    let left = match inspect_raw(session, &aside).await {
        Ok(c) => c,
        Err(ContainerError::NotFound(_)) => {
            // There is nothing that a note of this endpoint could be about.
            if empty == Some(Ok(false)) {
                known.over(name, &OpenDeploy::default());
            }
            return Ok(Recovery::Nothing);
        }
        Err(err) => return Err(err),
    };
    let labels = &left.config.labels;
    if labels.get(LABEL_SERVICE).is_none_or(String::is_empty) {
        // This can be the old container, so nothing may be deployed over it.
        if empty.is_some() && (labels.is_empty() || is_desktop_container(labels)) {
            return Err(unclear(name));
        }
        return Ok(Recovery::Nothing);
    }
    let instance = instance_of(labels);
    if !is_copy_of(labels, slug, instance) || container_name(slug, instance) != name {
        return Ok(Recovery::Nothing);
    }
    match empty {
        Some(Err(why)) => return stays(why),
        Some(Ok(shared)) => {
            if left.state.started_at.is_empty() {
                return Err(unclear(name));
            }
            let open = OpenDeploy {
                shared,
                ..replaced_by_2x(slug, left)
            };
            known
                .settling
                .write(name, &open)
                .map_err(ContainerError::Failed)?;
            return undo(&open).await;
        }
        None => {}
    }
    let held = match inspect_raw(session, name).await {
        Ok(held) => held,
        Err(ContainerError::NotFound(_)) => {
            // One of this copy under another name can run, and this one would start beside it.
            if let Some(other) = renamed_copy(session, slug, name, &left.id).await? {
                return stays(say(
                    "go.runtime.recover.copyRenamed",
                    &[("name", name), ("other", &other), ("aside", &aside)],
                ));
            }
            rename_and_look(session, &left.id, &aside, name).await?;
            return Ok(Recovery::PutBack);
        }
        Err(err) => return Err(err),
    };
    let hl = &held.config.labels;
    if is_other_cashpilot_container(hl) {
        return Err(ContainerError::Conflict(made_elsewhere(name)));
    }
    check_desktop_owned(name, hl)?;
    if !is_copy_of(hl, slug, instance) {
        return Ok(Recovery::Nothing);
    }
    if held.state.up().is_none() {
        return Err(unclear(name));
    }
    if held.state.never_started() {
        return stays(unproven_replacement(name, &aside));
    }
    // Not forced: one that somebody starts meanwhile is not a leftover.
    let removed = async {
        stop_and_look(session, &left).await?;
        remove_container_by_name(session, &left.id, false, false).await
    };
    removed.await.map_err(|e| {
        ContainerError::Failed(format!(
            "{}: {}",
            say("go.runtime.aside.removeLeftFailed", &[("name", &aside)]),
            reason_of(&e)
        ))
    })?;
    Ok(Recovery::RemovedLeft)
}

/// The name that a container made as `name` has now, when that is another one. Not the one with
/// the ID `aside`.
async fn renamed_copy(
    session: &EngineSession,
    slug: &str,
    name: &str,
    aside: &str,
) -> Result<Option<String>, ContainerError> {
    let all = list_labelled(session, &[format!("{LABEL_SERVICE}={slug}")]).await?;
    let found = all
        .iter()
        .filter(|c| c.id != aside)
        .find(|c| own_name(&c.labels).as_deref() == Some(name) && summary_name(&c.names) != name);
    Ok(found.map(|c| summary_name(&c.names)))
}

/// The user deploys `name` although its last deploy is not settled, for the reason `why`. Go on
/// only where the new deploy then replaces the one container that may be left; otherwise an
/// error, and nothing is changed.
async fn replace_unsettled(
    session: &EngineSession,
    name: &str,
    known: Known<'_>,
    why: String,
) -> Result<(), ContainerError> {
    let note = match known.settling.unfinished(name) {
        Unfinished::Open(note) | Unfinished::Done(note) => note,
        _ => return Err(ContainerError::Conflict(why)),
    };
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    let seen = look(session, name, &note).await?;
    let old = match &seen.old {
        Old::Here(c) | Old::Successor(c) => Some(c),
        _ => None,
    };
    match (&seen.new[..], old) {
        ([(_, new)], old) if new == name => {
            // Its own names are not somebody's choice: that one is still in the way.
            let taken = |c: &ApiInspectResponse| is_cashpilot_name(called(c), &c.id, &note.service);
            if note.done && old.is_none_or(|c| taken(c)) {
                return Err(ContainerError::Conflict(why));
            }
            if note.done {
                known.warnings.say(why);
            }
            Ok(())
        }
        ([], Some(old)) if note.done && called(old) == aside && seen.holder.is_none() => {
            stop_and_look(session, old).await?;
            rename_and_look(session, &old.id, &aside, name).await?;
            Ok(())
        }
        (new, _) => {
            let names: Vec<&str> = new.iter().map(|(_, n)| n.as_str()).collect();
            Err(ContainerError::Conflict(and_made(why, &names)))
        }
    }
}

/// The containers that the note about the last deploy of `name` gives to a removal, by ID and
/// name, and what to tell about the replaced one when that stays.
async fn noted(
    session: &EngineSession,
    name: &str,
    notes: Notes<'_>,
) -> Result<(Vec<(String, String)>, Option<String>), ContainerError> {
    let (Unfinished::Open(note) | Unfinished::Done(note)) = notes.settling.unfinished(name) else {
        return Ok((Vec::new(), None));
    };
    let seen = look(session, name, &note).await?;
    let (mut goes, mut kept) = (seen.new, None);
    if let Old::Here(c) | Old::Successor(c) = seen.old {
        let its_name = called(&c).to_owned();
        if [name, &format!("{name}{SET_ASIDE_SUFFIX}")].contains(&its_name.as_str()) {
            goes.push((c.id, its_name));
        } else {
            let key = match c.state.up() {
                Some(false) => "go.runtime.recover.oldKeptDown",
                _ => "go.runtime.recover.oldKept",
            };
            kept = Some(say(key, &[("name", name), ("other", &its_name)]));
        }
    }
    Ok((goes, kept))
}

/// Remove the containers `ids` that only the note about a deploy names (see [`noted`]). The volumes
/// stay: nobody asked.
async fn remove_noted(session: &EngineSession, ids: &[String]) -> Result<(), ContainerError> {
    for id in ids {
        let c = match inspect_raw(session, id).await {
            Err(ContainerError::NotFound(_)) => continue,
            c => c?,
        };
        // As for the one that has the name, a stop that fails does not keep it from going.
        let _ = stop_and_look(session, &c).await;
        remove_container_by_name(session, id, true, false).await?;
    }
    Ok(())
}

/// The containers of `name` are removed, so its note is over, whatever it says. What is not
/// proven to be ours and has the set-aside name stays, and the user has to know.
async fn removed_noted(session: &EngineSession, name: &str, notes: Notes<'_>) {
    if !notes.settling.pending(name) {
        return;
    }
    let note = match notes.settling.unfinished(name) {
        Unfinished::Open(note) | Unfinished::Done(note) => note,
        _ => OpenDeploy::default(),
    };
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    if !matches!(
        inspect_raw(session, &aside).await,
        Err(ContainerError::NotFound(_))
    ) {
        notes.warnings.say(say(
            "go.runtime.recover.removedAsideStays",
            &[("name", name), ("aside", &aside)],
        ));
    }
    notes.known().over(name, &note);
}

/// The container that a deploy of `name`, a copy of `slug`, set aside.
async fn set_aside_of(
    session: &EngineSession,
    slug: &str,
    name: &str,
) -> Result<Option<ApiInspectResponse>, ContainerError> {
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    match inspect_raw(session, &aside).await {
        Ok(c) => {
            let instance = instance_of(&c.config.labels);
            let its = is_copy_of(&c.config.labels, slug, instance);
            Ok((its && container_name(slug, instance) == name).then_some(c))
        }
        Err(ContainerError::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The deploy that replaced `old`, from an empty note of the app of 2.x.
fn replaced_by_2x(slug: &str, old: ApiInspectResponse) -> OpenDeploy {
    let made_by = old.config.labels.get(LABEL_ATTEMPT).cloned();
    OpenDeploy {
        service: slug.to_owned(),
        old: old.id,
        old_attempt: made_by.unwrap_or_default(),
        started_at: old.state.started_at,
        shared: true,
        ..OpenDeploy::default()
    }
}

/// The set-aside container of copy `instance` of `slug`, for a removal that finds nothing under
/// the copy's own name. It is all that is left of the copy, so the same holds for it as for one
/// that has its name: another service or copy is an error, and its ID and its volumes come from
/// this one look. `None` when there is none.
async fn only_set_aside(
    session: &EngineSession,
    slug: &str,
    instance: u32,
) -> Result<Option<ApiInspectResponse>, ContainerError> {
    let aside = format!("{}{SET_ASIDE_SUFFIX}", container_name(slug, instance));
    let left = match inspect_raw(session, &aside).await {
        Ok(left) => left,
        Err(ContainerError::NotFound(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    // The own name of another service can end the same way.
    if set_aside_base(&aside, &left.config.labels).is_none() {
        return Ok(None);
    }
    check_copy_of(&aside, &left.config.labels, slug, instance)?;
    Ok(Some(left))
}

/// What a deploy needs from its engine beyond the spec: the settling marks and the timing of
/// a check period.
#[derive(Clone, Copy)]
pub struct DeployContext<'a> {
    pub settling: &'a OpenDeploys,
    pub warnings: &'a Warnings,
    pub timing: &'a SettleTiming,
    /// The lock of the service.
    pub held: &'a HeldSlug,
    /// What starts a service with its logins from a file.
    pub programs: StartPrograms,
    /// Asked after the pull and again right before each start of this deploy.
    pub gate: StartGate<'a>,
    /// The caller's cancellation. Checked between steps: before the wallet write and the
    /// set-aside, after the stop, before the create, after the create, before and after the
    /// start, and between check-period looks. A request already sent always gets its
    /// answer, so an undo runs on a live connection. Go cuts the request and cleans up on a
    /// new pooled connection instead (runtime.go:585-616, :626-646); the result is the same.
    pub cancel: &'a tokio_util::sync::CancellationToken,
}

impl<'a> DeployContext<'a> {
    fn known(&self) -> Known<'a> {
        Known {
            settling: self.settling,
            warnings: self.warnings,
        }
    }

    fn check_cancel(&self) -> Result<(), ContainerError> {
        if self.cancel.is_cancelled() {
            Err(ContainerError::Cancelled)
        } else {
            Ok(())
        }
    }
}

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

/// Docker's refusal of a replacement, with what became of the container it was to replace
/// (Go `refusedReplacement`, `setaside.go:300-307`).
fn refused(err: ContainerError, restored: &str) -> ContainerError {
    let text = join(&reason_of(&err), restored);
    match err {
        ContainerError::Conflict(_) => ContainerError::Conflict(text),
        ContainerError::NotFound(_) => ContainerError::NotFound(text),
        ContainerError::Timeout(_) => ContainerError::Timeout(text),
        ContainerError::VolumesLeft(_) => ContainerError::VolumesLeft(vec![text]),
        _ => ContainerError::Failed(text),
    }
}

/// A value that no other deploy has. It only has to be unique, not secret.
fn new_attempt(old: &str, name: &str) -> String {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.map_or(0, |d| d.as_nanos());
    let seed = format!("{old} {name} {now} {} {count}", std::process::id());
    hex::encode(Sha256::digest(seed.as_bytes()))
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Makes a large future on the heap. The future of a deploy lives on a thread with 2 MiB of stack,
/// and without this every level of it holds the whole of the next one.
pub fn on_heap<F: Future>(make: impl FnOnce() -> F) -> Pin<Box<F>> {
    Box::pin(make())
}

pub async fn deploy_container(
    session: &EngineSession,
    spec: &DeploySpec,
    progress: &(dyn Fn(&str) + Send + Sync),
    ctx: DeployContext<'_>,
) -> Result<ContainerInfo, ContainerError> {
    let mut kept_stopped = String::new();
    let deployed = on_heap(|| deploy_over(session, spec, progress, ctx, &mut kept_stopped)).await;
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
    if is_proxied(&labels) {
        return Err(ContainerError::Failed(format!(
            "{name} cannot be deployed as a part of a proxied copy. Nothing was changed"
        )));
    }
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
    let entrypoint = entrypoint_hint(labels.remove(LABEL_ENTRYPOINT_HINT).as_ref())?;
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
    let gated = runs_behind_fence(&labels, ctx.gate);
    if spec.restored_volume.is_some()
        && (!gated
            || spec.slug != "mysterium"
            || !matches!(spec.mounts.as_slice(), [m] if m.source == mystnodes::VOLUME
            && m.target == mystnodes::TARGET && !m.read_only))
    {
        return Err(mystnodes::conflict());
    }
    let fence_id = if gated {
        let net = ctx.gate.fence_network;
        let id = net.map(|net| net.id()).filter(|id| !id.is_empty());
        if id.is_none() || spec.network.as_deref() != Some(FENCE_NETWORK) {
            return Err(not_on_network(say(
                "go.runtime.fence.unknownNetwork",
                &[("name", &name)],
            )));
        }
        id
    } else {
        None
    };
    // Strip any other internal hints so they never leak onto container labels.
    labels.retain(|k, _| !k.starts_with("cashpilot.internal."));

    // 4. Check daemon OSType and runtimes (M6, M7, N3 checkRuntime).
    let info = get_info(session).await;
    // Without the answer nobody knows which start program the logins need.
    let info = match info {
        Err(e) if !spec.keys_in_file.is_empty() => return Err(e),
        info => info.ok(),
    };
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
            return Err(ContainerError::Failed(say(
                "go.runtime.deploy.runtimeUnknown",
                &[("name", &name), ("runtime", &want_runtime)],
            )));
        };
        if !di.runtimes.contains_key(&want_runtime) {
            let have: Vec<&str> = di.runtimes.keys().map(String::as_str).collect();
            return Err(ContainerError::Failed(say(
                "go.runtime.deploy.runtimeMissing",
                &[
                    ("name", &name),
                    ("runtime", &want_runtime),
                    ("have", &have.join(", ")),
                ],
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
    let (pulled, img_ep, img_cmd) = inspect_image_config(session, spec).await?;
    let pulled_id = pulled.id;
    if let Some(expect) = spec.expect_image.as_deref().filter(|e| !e.is_empty())
        && expect != pulled_id
    {
        // Go go.runtime.update.moved (runtime.go:435-437).
        return Err(ContainerError::Conflict(say(
            "go.runtime.update.moved",
            &[("image", &spec.image)],
        )));
    }
    if boots_init_system(&img_ep, &img_cmd, &entrypoint, &spec.command) {
        return Err(ContainerError::Failed(format!(
            "image {} boots an OS init system as PID 1 and cannot run under Desktop hardening",
            spec.image
        )));
    }
    let own_init = disable_init || brings_own_init(&img_ep, &img_cmd, &entrypoint, &spec.command);
    let image = ImageRun {
        entrypoint: img_ep,
        cmd: img_cmd,
        user: pulled.user,
    };
    let machine = info.as_ref().map_or("", |i| i.architecture.as_str());
    let secrets = plan_for(spec, &env_map, &entrypoint, &image, machine, ctx.programs)?;

    ctx.check_cancel()?;
    // The pull can take minutes: a deploy that may not start any more changes nothing.
    ctx.gate.check(&spec.slug)?;
    // 6. Settle the last deploy, an image update cut off in its check period included (N7; Go
    //    runtime.go:497-506, setaside.go).
    let known = ctx.known();
    let settled =
        recover_set_aside(session, ctx.held, &spec.slug, &name, known, ctx.gate, gated).await?;
    let note = settled.text(&name);
    match settled {
        Recovery::Stays { why, .. } => {
            replace_unsettled(session, &name, known, why).await?;
            kept_stopped.clone_from(&note);
        }
        Recovery::Undone(back) if back.stays_down() => kept_stopped.clone_from(&note),
        _ => {}
    }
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
            return Err(ContainerError::Conflict(say(
                "go.runtime.recover.replaced",
                &[("name", &name)],
            )));
        }
    }
    // Go runtime.go:529-533: an update replaces only a copy that runs.
    if spec.settle_seconds > 0
        && let Some(ex) = &existing
        && ex.state.running != Some(true)
        && !ex.state.status.eq_ignore_ascii_case("running")
    {
        return Err(ContainerError::Conflict(say(
            "go.runtime.update.notRunning",
            &[("name", &name)],
        )));
    }
    if (spec.create_only || spec.restored_volume.is_some()) && existing.is_some() {
        return Err(ContainerError::Conflict(say(
            "go.runtime.deploy.restoreExists",
            &[("name", &name)],
        )));
    }
    if let Some(ref ex) = existing {
        if is_other_cashpilot_container(&ex.config.labels) {
            return Err(ContainerError::Conflict(made_elsewhere(&name)));
        }
        if is_proxied(&ex.config.labels) {
            return Err(ContainerError::Conflict(say(
                "go.runtime.deploy.proxied",
                &[("name", &name)],
            )));
        }
        // Go runtime.go:1611-1620: refuse another service/copy's container, allow replacing unlabelled hand-made containers.
        if let Some(owner) = other_owner(&ex.config.labels, &spec.slug, inst) {
            return Err(ContainerError::Conflict(say(
                "go.runtime.deploy.nameTaken",
                &[
                    ("name", &name),
                    ("owner", &owner),
                    ("n", &inst.to_string()),
                    ("slug", &spec.slug),
                ],
            )));
        }
    }

    // Nothing may have `<name>-replaced`, also when there is nothing to set aside: it can run with
    // the same data (Go runtime.go:550-558).
    let aside_name = format!("{name}{SET_ASIDE_SUFFIX}");
    match inspect_raw(session, &aside_name).await {
        Ok(_) => {
            return Err(ContainerError::Conflict(say(
                "go.runtime.deploy.asideInUse",
                &[("name", &name), ("aside", &aside_name)],
            )));
        }
        Err(ContainerError::NotFound(_)) => {}
        Err(err) => return Err(err),
    }

    // Whether the old container runs decides if it is stopped first and started again later.
    let was_running = match &existing {
        None => false,
        // Without its last start, an undo could not tell whether it ran again since.
        Some(ex) if ex.state.up() == Some(true) && !ex.state.started_at.is_empty() => true,
        Some(ex) if ex.state.up() == Some(false) => false,
        Some(_) => {
            return Err(unclear(&name));
        }
    };

    ctx.check_cancel()?;
    // 8. The wallet goes into the volume the replacement will mount, before the running node
    //    is stopped: a wallet that cannot be settled costs nothing (Go runtime.go:568-575,
    //    647-652, 776-790).
    let wallet = match &seed_hint {
        Some(hint) if inst == 1 => {
            if spec.create_only {
                return Err(ContainerError::Failed(say(
                    "go.runtime.deploy.seedRestore",
                    &[("name", &name)],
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
                    existing.as_ref().map(|ex| ex.id.as_str()),
                    &spec.image,
                    cashpilot_wallet_seed::runs_as_root(spec.user.as_deref(), Some(&image.user)),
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

    on_heap(|| {
        replace_container(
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
                secrets,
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
                gated,
                wallet: wallet.as_ref(),
            },
        )
    })
    .await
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
    /// How it gets its logins as a file.
    secrets: Option<SecretPlan>,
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
    /// It runs only behind the LAN fence.
    gated: bool,
    wallet: Option<&'a WalletOutcome>,
}

/// A deploy that has its note, and what it did so far.
struct Attempt<'a> {
    session: &'a EngineSession,
    name: &'a str,
    note: OpenDeploy,
    ctx: DeployContext<'a>,
    gated: bool,
    tried: Tried<'a>,
}

impl Attempt<'_> {
    /// Undo this deploy, which failed for the reason `err`. Returns the error with what became
    /// of the containers and of the wallet, and whether it is undone. A cancelled deploy that
    /// is undone is only [`ContainerError::Cancelled`].
    async fn undo(&mut self, err: ContainerError) -> (ContainerError, bool) {
        let undone = undo(
            self.session,
            self.name,
            &self.note,
            self.ctx.known(),
            self.ctx.gate,
            self.gated,
            &mut self.tried,
        )
        .await;
        let done = matches!(undone, Ok(Recovery::Undone(_) | Recovery::Nothing));
        let down = matches!(&undone, Ok(Recovery::Undone(back)) if back.stays_down());
        let left = match undone {
            Ok(Recovery::Undone(back)) => back.text(),
            Ok(Recovery::Stays { why, .. } | Recovery::Told(why)) => why,
            Ok(_) => String::new(),
            Err(why) => {
                let (name, why) = (self.name, reason_of(&why));
                let mut left = say(
                    "go.runtime.recover.notUndone",
                    &[("name", name), ("error", why.trim_end_matches('.'))],
                );
                if matches!(self.tried.create, Create::Unknown | Create::Answered) {
                    left = join(&left, &say("go.runtime.recover.newMayRun", &[]));
                }
                if !self.note.old.is_empty() {
                    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
                    left = join(
                        &left,
                        &say(
                            "go.runtime.recover.previousIs",
                            &[("name", name), ("aside", &aside)],
                        ),
                    );
                }
                left
            }
        };
        let wallet = self.tried.wallet.and_then(wallet_stays);
        if done && !down && wallet.is_none() && matches!(err, ContainerError::Cancelled) {
            return (err, true);
        }
        (with_wallet(told(err, &left), wallet), done)
    }
}

/// `err`, and then `what`, when there is something to say.
fn told(err: ContainerError, what: &str) -> ContainerError {
    if what.is_empty() {
        err
    } else {
        refused(err, what.trim_end_matches('.'))
    }
}

fn with_wallet(err: ContainerError, stays: Option<String>) -> ContainerError {
    told(err, &stays.unwrap_or_default())
}

/// A deploy failed for the reason `err` before it had a note. No container is changed, and the
/// wallet file that it wrote goes back only while the old container is down.
async fn before_the_note(
    session: &EngineSession,
    old: Option<&ApiInspectResponse>,
    wallet: Option<&WalletOutcome>,
    err: ContainerError,
) -> ContainerError {
    let Some(wallet) = wallet else {
        return err;
    };
    let down = match old {
        None => true,
        Some(old) => {
            matches!(inspect_raw(session, &old.id).await, Ok(now) if now.state.up() == Some(false))
        }
    };
    let back = down && undo_wallet(session, wallet).await;
    with_wallet(err, wallet_stays(wallet).filter(|_| !back))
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
        secrets,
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
        gated,
        wallet,
    } = input;

    let attempt = new_attempt(existing.as_ref().map_or("", |ex| ex.id.as_str()), name);

    // 9. Build create payload (labels C3, hardening M6, init N4, GPU Count: 1 M7, resources/runtime/entrypoint N3).
    let env_vec: Vec<String> = env_map.iter().map(|(k, v)| format!("{k}={v}")).collect();
    labels.insert(LABEL_MANAGED.to_owned(), "true".to_owned());
    labels.insert(LABEL_SERVICE.to_owned(), spec.slug.clone());
    labels.insert(LABEL_VERSION.to_owned(), "1".to_owned());
    labels.insert(LABEL_RUNTIME.to_owned(), DESKTOP_RUNTIME_LABEL.to_owned());
    labels.insert(LABEL_ATTEMPT.to_owned(), attempt.clone());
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

    let mut host_config = if spec.restored_volume.is_some() {
        // A normal bind can copy defaults from the image into an empty volume.
        json!({"Mounts": [{"Type": "volume", "Source": mystnodes::VOLUME,
            "Target": mystnodes::TARGET, "VolumeOptions": {"NoCopy": true}}]})
    } else {
        json!({"Binds": binds})
    };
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
    if let Some(plan) = &secrets {
        let mut made = SecretConfig {
            labels: std::mem::take(&mut labels),
            ..SecretConfig::default()
        };
        plan.apply(&mut made);
        body["Env"] = json!(made.env);
        body["Entrypoint"] = json!(made.entrypoint);
        body["Cmd"] = json!(made.cmd);
        body["Labels"] = json!(made.labels);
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

    if ctx.cancel.is_cancelled() {
        let err = ContainerError::Cancelled;
        return Err(before_the_note(session, existing.as_ref(), wallet, err).await);
    }
    // 10. The note goes down before a container is touched, with the containers that it is about
    //     (Go runtime.go:689-708, settling.go; Go marks only a checked update, right before its
    //     start). When it cannot be written, nothing is changed.
    let mut note = OpenDeploy {
        service: spec.slug.clone(),
        attempt,
        ..OpenDeploy::default()
    };
    if let Some(ex) = &existing {
        note.old.clone_from(&ex.id);
        note.old_attempt = ex
            .config
            .labels
            .get(LABEL_ATTEMPT)
            .cloned()
            .unwrap_or_default();
        if was_running {
            note.started_at.clone_from(&ex.state.started_at);
        }
    }
    if let Unfinished::Open(last) | Unfinished::Done(last) = ctx.settling.unfinished(name) {
        note.shared = last.shared;
        // It is down only because its start failed in the undo of the last deploy.
        if let Some(ex) = &existing
            && !last.done
            && last.old == ex.id
            && last.starts_old(ex.state.up(), &ex.state.started_at) == Ok(true)
        {
            note.started_at = last.started_at;
        }
    }
    if let Err(why) = ctx.settling.write(name, &note) {
        // It can be on the disk all the same, and an undo would then stop and start a container
        // that nothing was done to.
        if matches!(ctx.settling.unfinished(name), Unfinished::Open(now) if now.attempt == note.attempt)
            && let Err(e) = ctx.settling.over(name, note.shared)
            && ctx.settling.pending(name)
        {
            ctx.warnings.say(e);
        }
        let err = ContainerError::Failed(why);
        return Err(before_the_note(session, existing.as_ref(), wallet, err).await);
    }
    let mut this = Attempt {
        session,
        name,
        note,
        ctx,
        gated,
        tried: Tried {
            create: Create::NotSent,
            wallet,
            ..Tried::default()
        },
    };

    // Set the existing container aside as `<name>-replaced` (M5, N7; Go runtime.go:576-627).
    let aside_name = format!("{name}{SET_ASIDE_SUFFIX}");
    if let Some(ex) = &existing {
        progress(&say(
            "go.runtime.deploy.stopping",
            &[("name", name), ("seconds", &stop_secs.to_string())],
        ));
        // Always: somebody else can have started one that was down when it was looked at.
        let stopped = match send_stop(session, &ex.id, stop_secs).await {
            Ok(answer) => {
                this.tried.stop_refused = answer.is_err();
                answer
            }
            Err(e) => Err(e),
        };
        // The look rides a new checked connection if the cut-off stop closed this one
        // (`EngineSession::request`), as Go's does on its pooled client (runtime.go:587).
        let now = inspect_raw(session, &ex.id).await;
        let why = match &now {
            Ok(now) if now.state.up() == Some(false) => None,
            // A look with no State is not taken as stopped (Go runtime.go:602).
            Ok(now) if now.state.up().is_some() => Some(say("go.runtime.recover.stillRuns", &[])),
            Ok(_) => Some(say("go.runtime.recover.unknownRuns", &[])),
            Err(e) => Some(reason_of(e)),
        };
        if let Some(why) = why {
            let why = stopped.err().map_or(why, |e| reason_of(&e));
            let err = ContainerError::Failed(say(
                "go.runtime.deploy.stopFailed",
                &[("name", name), ("error", &why)],
            ));
            return Err(this.undo(err).await.0);
        }
        // It can have started again by itself between the first look and the stop.
        if let Ok(now) = now
            && !this.note.started_at.is_empty()
            && !now.state.started_at.is_empty()
            && this.note.started_at != now.state.started_at
        {
            this.note.started_at = now.state.started_at;
            if let Err(why) = ctx.settling.write(name, &this.note) {
                return Err(this.undo(ContainerError::Failed(why)).await.0);
            }
        }
        // A deploy cancelled while the old container stopped does not replace it (Go
        // runtime.go:603-608; its rename on the cancelled ctx fails the same way, :615-620).
        if ctx.cancel.is_cancelled() {
            return Err(this.undo(ContainerError::Cancelled).await.0);
        }
        progress(&say(
            "go.runtime.deploy.settingAside",
            &[("name", name), ("aside", &aside_name)],
        ));
        if let Err(err) = rename_container(session, &ex.id, &aside_name).await {
            return Err(this.undo(err).await.0);
        }
        // Go creates on the deploy's ctx (runtime.go:652): a cancel that lands during the
        // rename fails the create.
        if ctx.cancel.is_cancelled() {
            return Err(this.undo(ContainerError::Cancelled).await.0);
        }
    }

    if let Some(expected) = &spec.restored_volume
        && let Err(err) = mystnodes::check(session, spec, expected, None).await
    {
        return Err(this.undo(err).await.0);
    }

    // 11. Create the replacement.
    progress(&format!("Creating {name}"));
    let create_path = format!("/containers/create?name={}", encode_seg(name));
    // Until Docker answers, it may make the container without saying so, or make it later.
    this.tried.create = Create::Unknown;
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
            .map_err(map_transport_err)?;
        check_status(&create_resp, &format!("create {name}")).map_err(|e| {
            this.tried.create = Create::Refused;
            if fence_id.is_some() {
                needs_a_deploy(e, name)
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
                let why = answer.err().map_or("no ID".to_owned(), |e| e.to_string());
                Err(ContainerError::Failed(say(
                    "go.runtime.deploy.unknownCreated",
                    &[("name", name), ("error", &why)],
                )))
            }
        }
    }
    .await;
    let created_id = match made {
        Ok(id) => id,
        // Go runtime.go:673: a GPU error at create says what to do.
        Err(err) => {
            let err = with_gpu_hint(err, std::env::consts::OS);
            return Err(this.undo(err).await.0);
        }
    };
    this.tried.create = Create::Answered;

    // Go creates on the deploy's ctx (runtime.go:652) and never looks at the made container
    // on a cancelled one (:685).
    if ctx.cancel.is_cancelled() {
        return Err(this.undo(ContainerError::Cancelled).await.0);
    }

    // Before any start: without the program Docker cannot start it, and without the file the
    // program refuses to.
    if let Some(plan) = &secrets
        && let Err(err) = hand_secrets(session, &created_id, name, plan).await
    {
        return Err(this.undo(err).await.0);
    }

    // 12. The new container must hold the build that was inspected (Go runtime.go:681-692, for an
    // update only): Docker reads the tag again when it creates one. `pulled_id` is that build,
    // and the one that an update expects, so compare image IDs, like Go.
    let updates = spec.expect_image.as_deref().is_some_and(|e| !e.is_empty());
    {
        let made = match inspect_raw(session, &created_id).await {
            Ok(made) => made,
            Err(err) => return Err(this.undo(err).await.0),
        };
        // This look can come on a new connection, and what an earlier one showed of the network
        // does not hold there.
        let fits = if made.image_id != pulled_id {
            let key = if updates {
                "go.runtime.update.movedAtCreate"
            } else {
                "go.runtime.deploy.movedAtCreate"
            };
            Err(ContainerError::Conflict(say(
                key,
                &[("image", &spec.image)],
            )))
        } else {
            check_filtered(ctx.gate, &made)
        };
        if let Err(err) = fits {
            return Err(this.undo(err).await.0);
        }
        if let Some(expected) = &spec.restored_volume
            && let Err(err) = mystnodes::check(session, spec, expected, Some(&made)).await
        {
            return Err(this.undo(err).await.0);
        }
    }

    // 13. A check period runs only for an update that set a running container aside.
    let checked = spec.settle_seconds > 0 && existing.is_some() && !spec.create_only;
    if !spec.create_only {
        // Go looks at the made container on the deploy's ctx and rolls back before any start
        // (runtime.go:684-687): a cancel that came during that look never starts the
        // replacement.
        if ctx.cancel.is_cancelled() {
            return Err(this.undo(ContainerError::Cancelled).await.0);
        }
        progress(&format!("Starting {name}"));
        let since = unix_now() - 1;
        let key = Key::Note {
            note: &this.note,
            id: &created_id,
        };
        let started = start_direct(session, ctx.gate, name, key, None).await;
        // One that the gate refused was not sent.
        this.tried.started = !matches!(started, Err(ContainerError::Refused(_)));
        if let Err(err) = started {
            // Go runtime.go:724: a GPU error at start says what to do.
            let err = with_gpu_hint(err, std::env::consts::OS);
            return Err(this.undo(err).await.0);
        }
        // Go starts on the deploy's ctx (runtime.go:723-725).
        if ctx.cancel.is_cancelled() {
            return Err(this.undo(ContainerError::Cancelled).await.0);
        }
        if checked {
            progress(&say(
                "go.runtime.update.watching",
                &[
                    ("name", name),
                    ("seconds", &spec.settle_seconds.to_string()),
                ],
            ));
            // Go settles on the deploy's ctx and rolls back when it is cancelled
            // (imageupdate.go:215-216, runtime.go:731-732).
            let secs = spec.settle_seconds;
            match settle(session, &created_id, name, &signals, secs, since, ctx).await {
                Ok(()) => {}
                Err(ContainerError::Cancelled) => {
                    return Err(this.undo(ContainerError::Cancelled).await.0);
                }
                Err(why) => {
                    let (err, undone) = this.undo(why).await;
                    // Not undone while the new one may still run.
                    return Err(if undone {
                        ContainerError::Failed(format!(
                            "{IMAGE_UPDATE_UNDONE_PREFIX}{}",
                            reason_of(&err)
                        ))
                    } else {
                        err
                    });
                }
            }
        }
    }
    // The new container is the one to keep, and from this note on nothing undoes the deploy.
    let done = OpenDeploy {
        done: true,
        ..this.note.clone()
    };
    if let Err(why) = ctx.settling.write(name, &done) {
        // It can be on the disk all the same, so what is there counts.
        match ctx.settling.unfinished(name) {
            Unfinished::Done(now) if now.attempt == done.attempt => {}
            Unfinished::Open(now) if now.attempt == done.attempt => {
                return Err(this.undo(ContainerError::Failed(why)).await.0);
            }
            _ => {
                return Err(ContainerError::Failed(join(
                    &say(
                        "go.runtime.recover.replacedNotNoted",
                        &[("name", name), ("error", &why)],
                    ),
                    &say("go.runtime.recover.hintRemove", &[("name", name)]),
                )));
            }
        }
    }

    // 14. The old container goes. Its named volumes stay; a custom service's anonymous ones go
    //     (Go runtime.go:727-743).
    let gone = match finish(session, name, &done, ctx.known()).await {
        Ok(Recovery::Nothing) => true,
        left => {
            let why = match left {
                Ok(left) => left.text(name),
                Err(e) => reason_of(&e),
            };
            ctx.warnings.say(join(
                &say("go.runtime.recover.deployed", &[("name", name)]),
                &why,
            ));
            false
        }
    };
    if let Some(ex) = &existing
        && gone
    {
        // After an update that passed its check, the old build goes too, unless another
        // container still uses it.
        if checked && !ex.image_id.is_empty() && ex.image_id != pulled_id {
            let kept = remove_old_image(session, &ex.image_id).await;
            if !kept.is_empty() {
                progress(&say("go.imageupdates.oldKept", &[("why", &kept)]));
            }
        }
    }

    Ok(ContainerInfo {
        slug: spec.slug.clone(),
        container_id: created_id,
        name: name.to_owned(),
        image: spec.image.clone(),
        status: if spec.create_only {
            "created"
        } else {
            "running"
        }
        .to_owned(),
        instance: inst,
        wallet: wallet.map(|w| w.report.clone()),
        ..ContainerInfo::default()
    })
}

/// What a start or restart of a container needs.
pub(crate) enum Key<'a> {
    Settled(Settled<'a>),
    /// The container `id` belongs to the deploy `note`, and this is that deploy or its undo.
    Note {
        note: &'a OpenDeploy,
        id: &'a str,
    },
}

/// Start the direct container of `key`, called `name`, if `gate` allows it now. `seen` is
/// how Docker just described it; a container this app made a moment ago needs none, because
/// the deploy looked at it.
pub(crate) async fn start_direct(
    session: &EngineSession,
    gate: StartGate<'_>,
    name: &str,
    key: Key<'_>,
    seen: Option<&ApiInspectResponse>,
) -> Result<(), ContainerError> {
    let timeout = DEFAULT_REQUEST_TIMEOUT;
    send_decided(session, gate, name, key, seen, "start", timeout).await
}

/// Send the start or restart `action` of the container of `key` if `gate` allows it. The decision
/// comes last, once the connection can take the request, and it holds for that connection:
/// when the engine closed it, nothing was sent, and the decision is made again on the new
/// one, with a new look at a container that runs only behind the LAN fence.
async fn send_decided(
    session: &EngineSession,
    gate: StartGate<'_>,
    name: &str,
    key: Key<'_>,
    seen: Option<&ApiInspectResponse>,
    action: &str,
    timeout: Duration,
) -> Result<(), ContainerError> {
    let gated = match seen {
        Some(c) => {
            check_filtered(gate, c)?;
            runs_behind_fence(&c.config.labels, gate)
        }
        None => gate.fence_network.is_some(),
    };
    let (slug, id) = match key {
        Key::Settled(settled) => (settled.slug().to_owned(), settled.spend()?),
        Key::Note { note, id } => (note.service.clone(), id.to_owned()),
    };
    let path = format!("/containers/{}/{action}", encode_seg(&id));
    let mut reopened = false;
    let resp = loop {
        let mut refusal = None;
        let mut allowed = || {
            refusal = gate.check(&slug).err();
            refusal.is_none()
        };
        let sent = session
            .request_here(Method::POST, &path, timeout, &mut allowed)
            .await;
        if let Some(why) = refusal {
            return Err(why);
        }
        match sent {
            Err(TransportError::Closed(msg)) if !reopened => {
                reopened = true;
                session.reopen(msg).await.map_err(map_transport_err)?;
                if gated {
                    check_filtered(gate, &inspect_raw(session, &id).await?)?;
                }
            }
            sent => break sent.map_err(map_transport_err)?,
        }
    };
    let what = action.split('?').next().unwrap_or(action);
    check_by_name(&resp, what, &id, name, gate.fence_network.is_some())
}

pub async fn stop_container_by_name(
    session: &EngineSession,
    id_or_name: &str,
    timeout_secs: u32,
) -> Result<(), ContainerError> {
    send_stop(session, id_or_name, timeout_secs).await?
}

/// Stop a container. The outer error: Docker did not answer, so the stop can still be under way.
async fn send_stop(
    session: &EngineSession,
    id_or_name: &str,
    timeout_secs: u32,
) -> Result<Result<(), ContainerError>, ContainerError> {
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
    Ok(check_status(&resp, &format!("stop {id_or_name}")))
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
    check_direct(&name, &raw, slug, instance, want)?;
    Ok((name, raw))
}

fn check_direct(
    name: &str,
    raw: &ApiInspectResponse,
    slug: &str,
    instance: u32,
    want: Option<&str>,
) -> Result<(), ContainerError> {
    if want.is_some_and(|id| id != raw.id) {
        return Err(ContainerError::NotFound(say(
            "go.runtime.recover.replaced",
            &[("name", name)],
        )));
    }
    check_copy_of(name, &raw.config.labels, slug, instance)
}

/// [`cashpilot_desktop_app::ContainerRuntime::settle_before_start`] on a session.
pub async fn settle_before_start(
    session: &EngineSession,
    held: &HeldSlug,
    slug: &str,
    instance: u32,
    gate: StartGate<'_>,
    gated: bool,
    notes: Notes<'_>,
) -> Result<Option<Back>, ContainerError> {
    let name = container_name(slug, instance);
    let not_started = |why: &str| {
        ContainerError::Conflict(say(
            "go.runtime.recover.notStarted",
            &[("name", &name), ("why", why)],
        ))
    };
    let mut first = false;
    if let Unfinished::Open(open) = notes.settling.unfinished(&name) {
        first = open.old.is_empty();
        notes.wanted_back(session, &name, open).await;
    }
    let known = notes.known();
    let done = match recover_set_aside(session, held, slug, &name, known, gate, gated).await {
        Ok(done) => done,
        Err(ContainerError::Cancelled) => return Err(ContainerError::Cancelled),
        Err(e) => {
            let why = reason_of(&e);
            return Err(not_started(&say(
                "go.runtime.recover.unfinished",
                &[("why", &why)],
            )));
        }
    };
    let text = done.text(&name);
    match done {
        // It replaced nothing, so there is nothing that ever passed a check.
        Recovery::Nothing if first => Err(not_started(&join(
            &say("go.runtime.recover.open", &[("name", &name)]),
            &say("go.runtime.recover.hintDeploy", &[("name", &name)]),
        ))),
        Recovery::Undone(Back::None | Back::Refused(_) | Back::NotStarted(_))
        | Recovery::Stays { .. } => Err(not_started(&text)),
        Recovery::Undone(back) => {
            if back == Back::Guard {
                // The guard leaves one alone that was stopped before.
                let back = inspect_raw(session, &name).await?;
                notes.told(&name, &back.id);
            }
            Ok(Some(back))
        }
        Recovery::PutBack => Ok(Some(Back::Stopped)),
        Recovery::RemovedLeft | Recovery::Told(_) => {
            notes.warnings.say(text);
            Ok(None)
        }
        Recovery::Nothing => Ok(None),
    }
}

/// The direct container of copy `instance` of `slug` that has its name now, and the proof that it
/// may be started for the user.
async fn settled_direct<'h>(
    session: &EngineSession,
    held: &'h HeldSlug,
    instance: u32,
    gate: StartGate<'_>,
    notes: Notes<'_>,
) -> Result<(String, ApiInspectResponse, Key<'h>), ContainerError> {
    // The look at the container comes last. What it shows holds for the connection that the start
    // then takes, and a list in between could be on a new one.
    let all = list_labelled(session, &[]).await?;
    let (name, raw) = managed_direct(session, held.slug(), instance, gate.container).await?;
    match settled_in(&all, held, &raw.id, notes.settling, StartedBy::User) {
        Ok(settled) => Ok((name, raw, Key::Settled(settled))),
        Err(ContainerError::Conflict(why)) => Err(ContainerError::Conflict(say(
            "go.runtime.recover.notStarted",
            &[("name", &name), ("why", &why)],
        ))),
        Err(e) => Err(e),
    }
}

pub async fn start_managed_container(
    session: &EngineSession,
    held: &HeldSlug,
    instance: u32,
    gate: StartGate<'_>,
    notes: Notes<'_>,
) -> Result<(), ContainerError> {
    let (name, raw, key) = settled_direct(session, held, instance, gate, notes).await?;
    start_direct(session, gate, &name, key, Some(&raw)).await?;
    notes.told(&name, &raw.id);
    Ok(())
}

pub async fn stop_managed_container(
    session: &EngineSession,
    slug: &str,
    instance: u32,
    timeout_secs: u32,
    note: StopNote<'_>,
    notes: Notes<'_>,
) -> Result<(), ContainerError> {
    let name = container_name(slug, instance);
    // A stop of one container says nothing about another one that has its name by now.
    if note.container.is_some() {
        let raw = inspect_raw(session, &name).await?;
        check_direct(&name, &raw, slug, instance, note.container)?;
    }
    // Before the stop: an app that ends right after it has said so, and an undo can bring back
    // what is not there now.
    let noted = not_wanted_by_user(session, slug, &name, note, notes).await;
    let found = inspect_raw(session, &name).await.and_then(|raw| {
        check_direct(&name, &raw, slug, instance, note.container)?;
        Ok(raw)
    });
    let stopped = match found {
        Ok(raw) => {
            let runs_on = || {
                if noted.changed
                    && let Err(still) = (note.mark_stopped)(&name, false)
                {
                    notes.warnings.say(stop_still_noted(&name, &still));
                }
            };
            let stop =
                async |id: &str| stop_noted(session, &name, id, timeout_secs, &runs_on).await;
            match stop(&raw.id).await {
                // Somebody can have made it again meanwhile. The user means the service, so what
                // has the name now is stopped too, once.
                Ok(Stopped::Gone) if note.container.is_none() => {
                    match inspect_raw(session, &name).await {
                        Ok(now) if check_direct(&name, &now, slug, instance, None).is_err() => {
                            Ok(())
                        }
                        Ok(now) => stop(&now.id).await.map(drop),
                        Err(ContainerError::NotFound(_)) => Ok(()),
                        Err(e) => Err(e),
                    }
                }
                done => done.map(drop),
            }
        }
        Err(e) => Err(e),
    };
    let stopped = stop_replaced(session, &name, stopped, notes).await;
    match (stopped, noted.problem) {
        (stopped, None) => stopped,
        (Ok(()), Some(why)) => Err(ContainerError::Failed(why)),
        (Err(e), Some(why)) => Err(told(e, &why)),
    }
}

/// After a stop of `name` that ended as `stopped`: the container that its last deploy replaced
/// can run as well, whatever became of the stop, so that deploy is finished.
async fn stop_replaced(
    session: &EngineSession,
    name: &str,
    stopped: Result<(), ContainerError>,
    notes: Notes<'_>,
) -> Result<(), ContainerError> {
    let Unfinished::Done(done) = notes.settling.unfinished(name) else {
        return stopped;
    };
    let left = match finish(session, name, &done, notes.known()).await {
        Ok(left) => left.text(name),
        Err(e) => reason_of(&e),
    };
    if left.is_empty() {
        return stopped;
    }
    let runs = match look(session, name, &done).await.map(|seen| seen.old) {
        Ok(Old::Here(c) | Old::Successor(c)) => c.state.up() != Some(false),
        Ok(_) => false,
        Err(_) => true,
    };
    match stopped {
        Ok(()) if runs => Err(ContainerError::Failed(join(
            &say("go.runtime.recover.stoppedOldRuns", &[("name", name)]),
            &left,
        ))),
        Err(e) if runs => Err(told(e, &left)),
        stopped => {
            notes.warnings.say(left);
            stopped
        }
    }
}

/// What became of the notes that the user does not want a container to run.
pub struct NotWanted {
    /// Whether they are new, so that they go again when the container still runs.
    changed: bool,
    /// The container may start again by itself, and why. The stop or the removal is carried out
    /// all the same, and then the user is told.
    pub problem: Option<String>,
}

/// The user stops or removes `name`, a container of `slug`. Neither an undo of its last deploy
/// nor the guard of the LAN fence may start it again, also when it comes back later or Docker
/// still makes it. The guard is told whatever the service is: nobody else reads that note, and
/// the next start or deploy takes it away.
pub async fn not_wanted_by_user(
    session: &EngineSession,
    slug: &str,
    name: &str,
    note: StopNote<'_>,
    notes: Notes<'_>,
) -> NotWanted {
    let told = (note.mark_stopped)(name, true);
    notes.not_wanted(session, slug, name).await;
    let why = match told {
        Ok(changed) => {
            let problem = None;
            return NotWanted { changed, problem };
        }
        Err(why) => why,
    };
    let of_service = [format!("{LABEL_SERVICE}={slug}")];
    let gated = note.gated
        || match list_labelled(session, &of_service).await {
            // A proxied copy says nothing about the direct one.
            Ok(mut found) => {
                found.retain(|c| is_desktop_container(&c.labels) && !is_proxied(&c.labels));
                found.is_empty() || found.iter().any(|c| labelled_gated(&c.labels))
            }
            Err(_) => true,
        };
    let problem = gated.then(|| {
        say(
            "go.runtime.recover.stopNotNoted",
            &[("name", name), ("error", &why)],
        )
    });
    if !gated {
        notes.warnings.say(say(
            "go.runtime.recover.stopNotNotedDown",
            &[("name", name), ("error", &why)],
        ));
    }
    NotWanted {
        changed: true,
        problem,
    }
}

fn stop_still_noted(name: &str, why: &str) -> String {
    say(
        "go.runtime.recover.stopNoteStays",
        &[("name", name), ("error", why)],
    )
}

/// What the user's own starts and stops leave behind.
#[derive(Clone, Copy)]
pub struct Notes<'a> {
    pub settling: &'a OpenDeploys,
    pub holds: &'a HoldMarks,
    pub warnings: &'a Warnings,
}

impl<'a> Notes<'a> {
    pub(crate) fn known(&self) -> Known<'a> {
        Known {
            settling: self.settling,
            warnings: self.warnings,
        }
    }

    /// The user stops the service, so an undo of an unfinished deploy must not start the old
    /// container. Before the stop: an app that ends right after it has said so.
    async fn not_wanted(&self, session: &EngineSession, slug: &str, name: &str) {
        let noted = match self.settling.unfinished(name) {
            Unfinished::Open(open) if open.started_at.is_empty() => return,
            Unfinished::Open(open) => self.settling.stop_wanted(name, open),
            Unfinished::Empty { shared: false } | Unfinished::Unreadable { shared: false, .. } => {
                Err(say("go.runtime.recover.recordUnread", &[]))
            }
            // One in the folder of another engine can name a container that still has its own name,
            // and an undo finds that one by its ID.
            Unfinished::Unreadable { why, .. } if self.settling.elsewhere(name).is_some() => {
                Err(why)
            }
            // One of 2.x names no container. It can be about another Docker. What has the set-aside
            // name here says whether it is about this one, and which container an undo would start.
            note @ (Unfinished::Empty { shared: true }
            | Unfinished::Unreadable { shared: true, .. }) => {
                match (set_aside_of(session, slug, name).await, note) {
                    (Ok(None), _) => return,
                    (Ok(Some(old)), Unfinished::Empty { .. }) => {
                        self.settling.stop_wanted(name, replaced_by_2x(slug, old))
                    }
                    (Ok(Some(_)), Unfinished::Unreadable { why, .. }) => Err(why),
                    (Ok(Some(_)), _) => return,
                    (Err(e), _) => Err(reason_of(&e)),
                }
            }
            _ => return,
        };
        if let Err(e) = noted {
            self.warnings.say(say(
                "go.runtime.recover.stopNotInDeploy",
                &[("name", name), ("error", &e)],
            ));
        }
    }

    /// The user starts the service, whose last deploy `open` has to be undone, so the old
    /// container has to run after the undo, also when that comes only later. When that cannot be
    /// noted, the start that follows the undo is all the same.
    async fn wanted_back(&self, session: &EngineSession, name: &str, mut open: OpenDeploy) {
        if !open.started_at.is_empty() || open.old.is_empty() {
            return;
        }
        if let Ok(old) = inspect_raw(session, &open.old).await
            && old.state.up() == Some(false)
        {
            open.started_at = old.state.started_at;
            let _ = self.settling.write(name, &open);
        }
    }

    /// The user wants the container `id` to run, so an earlier stop of it has nobody to be told
    /// any more.
    fn told(&self, name: &str, id: &str) {
        if let Err(e) = self.holds.told(id) {
            self.warnings.say(say(
                "go.runtime.recover.startNoteStays",
                &[("name", name), ("error", &e)],
            ));
        }
    }
}

/// What a stop found.
enum Stopped {
    Down,
    /// Docker does not have the container any more.
    Gone,
}

/// Stop the container `id`, which was noted as stopped on purpose. `runs_on` is called when the
/// stop failed and the container still runs.
async fn stop_noted(
    session: &EngineSession,
    name: &str,
    id: &str,
    timeout_secs: u32,
    runs_on: &(dyn Fn() + Send + Sync),
) -> Result<Stopped, ContainerError> {
    let failed = match stop_container_by_name(session, id, timeout_secs).await {
        Ok(()) => return Ok(Stopped::Down),
        Err(ContainerError::NotFound(_)) => return Ok(Stopped::Gone),
        Err(e) => e,
    };
    let now = inspect_raw(session, id).await;
    match now.ok().and_then(|c| c.state.up()) {
        Some(false) => Ok(Stopped::Down),
        up => {
            if up == Some(true) {
                runs_on();
            }
            Err(by_name(failed, id, name))
        }
    }
}

pub async fn restart_managed_container(
    session: &EngineSession,
    held: &HeldSlug,
    instance: u32,
    gate: StartGate<'_>,
    timeout_secs: u32,
    notes: Notes<'_>,
) -> Result<(), ContainerError> {
    let (name, raw, key) = settled_direct(session, held, instance, gate, notes).await?;
    let action = if timeout_secs > 0 {
        format!("restart?t={timeout_secs}")
    } else {
        "restart".to_owned()
    };
    let timeout = DEFAULT_REQUEST_TIMEOUT + Duration::from_secs(u64::from(timeout_secs));
    send_decided(session, gate, &name, key, Some(&raw), &action, timeout).await?;
    notes.told(&name, &raw.id);
    Ok(())
}

/// [`cashpilot_desktop_app::ContainerRuntime::direct_slugs`] on a session. The marks of
/// containers that Docker does not have any more go: a complete list is without them, and
/// Docker does not know their ID. When the marks cannot be read, that is one entry of what is
/// left, and no container counts as marked.
pub async fn direct_slugs(
    session: &EngineSession,
    marks: &HoldMarks,
) -> Result<DirectServices, ContainerError> {
    let (items, mut left) = list_direct_checked(session).await?;
    let complete = left.is_empty();
    let (marked, unread) = marks.all();
    if let Some(why) = unread.first() {
        left.push(say("go.runtime.guard.notesUnread", &[("why", why)]));
    }
    for id in &marks.of_this_engine() {
        if !complete || items.iter().any(|item| item.id == *id) {
            continue;
        }
        let gone = match inspect_raw(session, id).await {
            Err(ContainerError::NotFound(_)) => marks.forget(id),
            Err(e) => Err(reason_of(&e)),
            Ok(_) => Err(say("go.runtime.recover.notListed", &[])),
        };
        if let Err(why) = gone {
            left.push(format!("{id} ({why})"));
        }
    }
    let mut slugs = BTreeMap::new();
    for item in items {
        if let Some(slug) = item.labels.get(LABEL_SERVICE).filter(|s| !s.is_empty()) {
            *slugs.entry(slug.clone()).or_default() |= marked.contains(&item.id);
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
    known: Known<'_>,
) -> Result<DirectSettled, ContainerError> {
    let warnings = known.warnings;
    let (items, left) = list_direct_checked(session).await?;
    // The old containers of deploys that succeeded have to stay down. `unread`: why not all of
    // them are known.
    let all = known.settling.all();
    let cannot = |why: &str| say("go.runtime.recover.notesUnread", &[("why", why)]);
    let mut unread = all.unread.first().map(|why| cannot(why));
    let mut old = BTreeSet::new();
    for n in all.notes {
        match n.note {
            Unfinished::Done(done) => {
                old.insert(done.old);
            }
            Unfinished::Unreadable { why, .. } if is_copy_name(&n.name, slug) => {
                unread.get_or_insert_with(|| {
                    if !n.own {
                        return cannot(&why);
                    }
                    let args = [("name", n.name.as_str()), ("why", &why)];
                    let hint = say("go.runtime.recover.hintRemove", &args[..1]);
                    join(&say("go.runtime.recover.noteUnread", &args), &hint)
                });
            }
            _ => {}
        }
    }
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
            Ok(_) if name.is_empty() => Err(ContainerError::Failed(say(
                "go.runtime.recover.noName",
                &[],
            ))),
            Ok(c) => {
                let aside = set_aside_base(&name, &item.labels).is_some();
                let one = HeldOne {
                    replaced: match &unread {
                        _ if aside || old.contains(&item.id) => Replaced::Yes,
                        Some(why) => Replaced::Unknown(why),
                        None => Replaced::No,
                    },
                    slug,
                    name: &name,
                    id: &item.id,
                    up: up_now(&c, &item),
                    gated: hold.gated || labelled_gated(&c.config.labels),
                    c: &c,
                    hold,
                    marks,
                    warnings,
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

/// Whether a deploy replaced a container. Docker must not start one by itself again.
#[derive(Clone, Copy)]
enum Replaced<'a> {
    No,
    Yes,
    /// Not known, and why.
    Unknown(&'a str),
}

/// One direct container that a hold looks at.
struct HeldOne<'a> {
    replaced: Replaced<'a>,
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
    warnings: &'a Warnings,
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
    ContainerError::Failed(say("go.runtime.recover.unknownRuns", &[]))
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
        replaced,
        slug,
        name,
        id,
        up,
        gated,
        c,
        hold,
        marks,
        ..
    } = *one;
    // A stop that the guard could not be told about is told now, unless it was started since.
    // Notes that cannot be read say nothing about it, and `direct_slugs` names them.
    let untold = marks.is_untold(id);
    let told = match up {
        Some(false) if gated && untold == Some(true) => (hold.mark_stopped)(name, true).map(|_| ()),
        Some(_) => Ok(()),
        None => Err(reason_of(&unknown_if_up())),
    };
    let told = told
        .and_then(|()| untold.map_or(Ok(()), |_| marks.told(id)))
        .map_err(ContainerError::Failed);

    match hold.direct.direct_start_allowed(slug, None) {
        Ok(()) => {
            if !marks.policy.all().0.contains(id) {
                return told;
            }
            match replaced {
                Replaced::Yes => {}
                // It keeps the policy "no", and the user has to know why.
                Replaced::Unknown(why) => {
                    return told.and_then(|()| Err(ContainerError::Failed(why.to_owned())));
                }
                Replaced::No => {
                    // The guard starts a gated one, never Docker by itself.
                    if !gated && c.host_config.policy()? == "no" {
                        set_restart_policy(session, id, "unless-stopped").await?;
                    }
                    marks.policy.clear(id).map_err(ContainerError::Failed)?;
                }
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
        // Whatever fails here, it can have been started since the first look.
        let now = set_restart_policy(session, id, "no")
            .await
            .inspect_err(|_| *to_stop = true)?;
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
            let told = stop_held(
                session,
                one.name,
                one.id,
                one.gated,
                one.hold,
                one.marks,
                one.warnings,
            )
            .await?;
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
    warnings: &Warnings,
) -> Result<Result<(), ContainerError>, ContainerError> {
    let told = if gated {
        (hold.mark_stopped)(name, true)
    } else {
        Ok(false)
    };
    if told.is_err() {
        marks.note_untold(id);
    }
    stop_noted(session, name, id, hold.stop_timeout_secs, &|| {
        // Nothing about this stop may count, or it stays down after a crash.
        let guard = match told {
            Ok(false) => Ok(false),
            Ok(true) => (hold.mark_stopped)(name, false),
            // It did not take the note of the stop either.
            Err(_) => Ok((hold.mark_stopped)(name, false).unwrap_or(false)),
        };
        if let Err(still) = guard.and_then(|_| marks.told(id)) {
            warnings.say(stop_still_noted(name, &still));
        }
    })
    .await?;
    Ok(told.map(|_| ()).map_err(ContainerError::Failed))
}

/// Change the restart policy, and read it back: the change counts only when Docker shows it.
/// Returns that look.
pub(crate) async fn set_restart_policy(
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
    if volume_gone(&resp) {
        return Ok(());
    }
    check_status(&resp, &format!("remove volume {volume_name}"))
}

/// Whether the answer says that there is no such volume. Docker answers 404 for a missing volume
/// driver too, and then the data is still there (Go `volumeGone`).
fn volume_gone(resp: &HttpResponse) -> bool {
    let says = || extract_docker_error(&resp.body).to_ascii_lowercase();
    resp.status == StatusCode::NOT_FOUND && says().contains("no such volume")
}

/// Which of `names` are volumes now, each once.
pub async fn volumes_present(
    session: &EngineSession,
    names: &[String],
) -> Result<Vec<String>, ContainerError> {
    let mut present: Vec<String> = Vec::new();
    for name in names {
        if present.contains(name) {
            continue;
        }
        let path = format!("/volumes/{}", encode_seg(name));
        let resp = session
            .request(Method::GET, &path, None, None, DEFAULT_REQUEST_TIMEOUT)
            .await
            .map_err(map_transport_err)?;
        if !volume_gone(&resp) {
            check_status(&resp, &format!("look for volume {name}"))?;
            present.push(name.clone());
        }
    }
    Ok(present)
}

/// The command line that this engine is used with: `podman`, `docker`, or empty when it did not
/// say what it is (Go `containerCLIWith`).
pub async fn command_line(session: &EngineSession) -> &'static str {
    let asked = session.request(Method::GET, "/version", None, None, DEFAULT_REQUEST_TIMEOUT);
    let said = match asked.await {
        Ok(resp) if resp.status.is_success() => serde_json::from_slice::<Value>(&resp.body).ok(),
        _ => None,
    };
    match said {
        Some(version) if crate::fence::names_podman(&version) => "podman",
        Some(_) => "docker",
        None => "",
    }
}

/// Verify that copy `copy_index` (`>= 2`) is a Desktop-owned non-proxied copy of `slug`
/// and return its ID and the named volumes it actually mounts (`internal/runtime/copies.go:95-109`).
/// When nothing has its name, that is the one a deploy set aside, and the last answer is `true`.
pub async fn managed_copy_mounted_volumes(
    session: &EngineSession,
    slug: &str,
    copy_index: u32,
) -> Result<(String, BTreeSet<String>, bool), ContainerError> {
    if copy_index <= 1 {
        return Err(ContainerError::Failed(format!(
            "copy index for {slug} must be >= 2"
        )));
    }
    let name = container_name(slug, copy_index);
    let (raw, only_aside) = match inspect_raw(session, &name).await {
        Err(ContainerError::NotFound(why)) => {
            let left = only_set_aside(session, slug, copy_index).await?;
            (left.ok_or(ContainerError::NotFound(why))?, true)
        }
        raw => (raw?, false),
    };
    if !is_copy_of(&raw.config.labels, slug, copy_index) {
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
    Ok((raw.id, mounted, only_aside))
}

/// What a removal of `slug` takes: its container, its copies, what a deploy set aside beside them,
/// what only a note names, and the copies through a proxy (Go `planRemovalWith`, `removalTaken`).
/// An answer that is missing or not clear is an error, so nothing is removed on a guess.
pub async fn plan_service_removal(
    session: &EngineSession,
    slug: &str,
    critical: Option<&BTreeMap<String, String>>,
    notes: Notes<'_>,
    cancel: &CancellationToken,
) -> Result<RemovalPlan, ContainerError> {
    let mut name = container_name(slug, 1);
    let mut taken = Vec::new();
    let copies = cancellable(cancel, list_copy_indices(session, slug, notes.settling)).await?;
    for instance in std::iter::once(1).chain(copies) {
        let (own, aside) = match instance {
            1 => (TakenRole::Service, TakenRole::SetAside),
            _ => (TakenRole::Copy, TakenRole::CopySetAside),
        };
        let its_name = container_name(slug, instance);
        match cancellable(cancel, inspect_raw(session, &its_name)).await {
            Ok(raw) => {
                check_copy_of(&its_name, &raw.config.labels, slug, instance)?;
                taken.push(taken_from(raw, own, instance));
                let beside = set_aside_of(session, slug, &its_name);
                if let Some(raw) = cancellable(cancel, beside).await? {
                    taken.push(taken_from(raw, aside, instance));
                }
            }
            Err(ContainerError::NotFound(_)) => {
                let left = only_set_aside(session, slug, instance);
                if let Some(raw) = cancellable(cancel, left).await? {
                    if instance == 1 {
                        name = format!("{its_name}{SET_ASIDE_SUFFIX}");
                    }
                    taken.push(taken_from(raw, own, instance));
                }
            }
            Err(e) => return Err(e),
        }
        for (id, _) in cancellable(cancel, noted(session, &its_name, notes))
            .await?
            .0
        {
            if taken.iter().any(|c| c.id == id) {
                continue;
            }
            match cancellable(cancel, inspect_raw(session, &id)).await {
                Ok(raw) => taken.push(taken_from(raw, TakenRole::Noted, instance)),
                Err(ContainerError::NotFound(_)) => {}
                Err(e) => return Err(e),
            }
        }
    }
    for item in list_proxied(session, slug, cancel).await? {
        let role = match item.labels.get(LABEL_ROLE).map(String::as_str) {
            Some(ROLE_TUNNEL) => TakenRole::Tunnel,
            _ => TakenRole::ProxiedEarner,
        };
        match cancellable(cancel, inspect_raw(session, &item.id)).await {
            Ok(raw) => taken.push(taken_from(raw, role, 1)),
            Err(ContainerError::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        if let Some(gate) = cancellable(cancel, gate_of(session, &item.labels)).await? {
            taken.push(taken_from(gate, TakenRole::Gate, 1));
        }
    }
    Ok(RemovalPlan::of(slug, &name, critical, taken))
}

fn taken_from(raw: ApiInspectResponse, role: TakenRole, instance: u32) -> TakenContainer {
    let mounts = raw.mounts.into_iter().map(|m| TakenMount {
        kind: m.kind,
        name: m.name,
        source: m.source,
        target: m.destination,
    });
    TakenContainer {
        role,
        instance,
        id: raw.id,
        mounts: mounts.collect(),
    }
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
    notes: Notes<'_>,
    cancel: &CancellationToken,
) -> Result<(), ContainerError> {
    if opts.delete_data && plan.has_critical() && !opts.allow_critical {
        return Err(ContainerError::Conflict(plan.critical_refusal()));
    }
    let name = container_name(&plan.slug, instance);
    let expected_id = opts
        .container_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .or_else(|| (!plan.container_id.is_empty()).then_some(plan.container_id.as_str()));

    // N6: verify Desktop ownership before removing (Go desktop_containers.go:73-82, runtime.go:2103-2113).
    // The stop and the delete take the container checked here, by ID, so a rename by
    // another client cannot point them at another one (Go runtime.go:1026-1029, :1057,
    // :1074 address the ID it was given).
    // A removal by ID takes its one container only (Go runtime.go:1061-1070).
    let whole = opts.container_id.as_deref().unwrap_or("").is_empty();
    let mut only_aside = false;
    let mut gone_meanwhile = None;
    let target = match cancellable(cancel, inspect_raw(session, &name)).await {
        Ok(raw) => {
            check_copy_of(&name, &raw.config.labels, &plan.slug, instance)?;
            // Also when the plan found none: nobody was asked about this one.
            if expected_id != Some(raw.id.as_str()) {
                return Err(removal_changed());
            }
            Some(raw.id)
        }
        Err(ContainerError::NotFound(gone)) => {
            let left = cancellable(cancel, only_set_aside(session, &plan.slug, instance)).await?;
            only_aside = left.is_some();
            match (left, expected_id) {
                (Some(left), Some(want)) if left.id == want => Some(left.id),
                (Some(_), _) => return Err(removal_changed()),
                (None, None) => None,
                (None, Some(_)) => {
                    gone_meanwhile = Some(gone);
                    None
                }
            }
        }
        Err(err) => return Err(err),
    };

    let removal = Removal {
        slug: &plan.slug,
        instance,
        target: target.as_deref(),
        whole,
        only_aside,
        stop_secs: opts.stop_timeout_secs.unwrap_or(0),
        // m8: pass v=1 when delete_data is true so anonymous volumes are also removed (Go runtime.go:1075-1079).
        volumes: opts.delete_data,
        confirmed: Some(plan),
    };
    remove_containers(session, removal, notes, cancel).await?;
    // Somebody else removed it. What only its note knows went all the same, and the note with it.
    if let Some(gone) = gone_meanwhile {
        return Err(ContainerError::NotFound(gone));
    }
    if opts.delete_data {
        // The container is gone, so each volume is tried. Go ends at the first that Docker
        // refuses (runtime.go:1081-1089) and never names the others.
        remove_volumes(session, &plan.service_volumes(), cancel).await?;
    }
    Ok(())
}

/// Which containers of a copy a removal takes.
struct Removal<'a> {
    slug: &'a str,
    instance: u32,
    /// The ID of the one that was found, if there is one.
    target: Option<&'a str>,
    /// Everything of this copy, not only `target`.
    whole: bool,
    /// `target` has the set-aside name, and nothing has the copy's own.
    only_aside: bool,
    stop_secs: u32,
    /// The unnamed volumes go with `target`, and with the set-aside one when the plan says so.
    volumes: bool,
    /// What the user confirmed: no other container goes. `None`: a deploy removes the copy, and
    /// nobody was asked.
    confirmed: Option<&'a RemovalPlan>,
}

/// Something is there that the user did not confirm.
pub(crate) fn removal_changed() -> ContainerError {
    ContainerError::Conflict(say("go.services.removalChanged", &[]))
}

/// Remove the containers of a copy, and then the note about its last deploy: what only that note
/// names, also when nothing has the copy's name, then the set-aside one, then the copy itself.
/// Each is found before the first one is touched, and from then on only its ID counts. So one that
/// the user did not confirm is an error that changed nothing.
async fn remove_containers(
    session: &EngineSession,
    of: Removal<'_>,
    notes: Notes<'_>,
    cancel: &CancellationToken,
) -> Result<(), ContainerError> {
    let name = container_name(of.slug, of.instance);
    let (mut only_noted, mut aside) = (Vec::new(), None);
    if of.whole {
        let (ids, kept) = cancellable(cancel, noted(session, &name, notes)).await?;
        let ids = ids.into_iter().map(|(id, _)| id);
        only_noted.extend(ids.filter(|id| Some(id.as_str()) != of.target));
        if of.target.is_some() && !of.only_aside {
            let beside = cancellable(cancel, set_aside_of(session, of.slug, &name)).await?;
            aside = beside.map(|c| c.id).filter(|id| !only_noted.contains(id));
        }
        let mut others = only_noted.iter().chain(&aside);
        if of
            .confirmed
            .is_some_and(|plan| others.any(|id| !plan.names(id)))
        {
            return Err(removal_changed());
        }
        if let Some(told) = kept {
            notes.warnings.say(told);
        }
        cancellable(cancel, remove_noted(session, &only_noted)).await?;
    }
    if let Some(target) = of.target {
        if of.stop_secs > 0 {
            // Go ignores the stop's error (runtime.go:1056-1059, copies.go:277-278); a cancel
            // stops the sequence at the next step.
            let stop = stop_container_by_name(session, target, of.stop_secs);
            let _ = cancellable(cancel, stop).await;
        }
        // The container a deploy that did not finish set aside goes first, so a removal that
        // fails here can be retried.
        if let Some(id) = aside {
            let told = of.confirmed.is_some_and(|plan| plan.names_set_aside(&id));
            let leftover = remove_container_by_name(session, &id, true, of.volumes && told);
            cancellable(cancel, leftover).await.map_err(|e| match e {
                ContainerError::Cancelled => e,
                e => {
                    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
                    let why = say("go.runtime.aside.removeAsideFailed", &[("name", &aside)]);
                    ContainerError::Failed(format!("{why}: {e}"))
                }
            })?;
        }
        let remove = remove_container_by_name(session, target, true, of.volumes);
        cancellable(cancel, remove).await?;
    }
    if of.whole {
        removed_noted(session, &name, notes).await;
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
/// `confirmed`: as in [`Removal`].
#[allow(clippy::too_many_arguments)]
pub async fn remove_copy(
    session: &EngineSession,
    slug: &str,
    copy_index: u32,
    stop_timeout_secs: u32,
    volumes: &[String],
    confirmed: Option<&RemovalPlan>,
    notes: Notes<'_>,
    cancel: &CancellationToken,
) -> Result<(), ContainerError> {
    let name = container_name(slug, copy_index);
    // The set-aside one, when it is the only one left (Go copies.go:262-271).
    let copy = managed_copy_mounted_volumes(session, slug, copy_index);
    let (target, mounted, only_aside) = match cancellable(cancel, copy).await {
        // What is left of it is only what its note names.
        Err(ContainerError::NotFound(_)) if notes.settling.pending(&name) => {
            (None, BTreeSet::new(), false)
        }
        Err(ContainerError::NotFound(_)) => return Err(ContainerError::NotFound(name)),
        copy => copy.map(|(id, mounted, aside)| (Some(id), mounted, aside))?,
    };
    if let (Some(plan), Some(id)) = (confirmed, &target)
        && !plan.names(id)
    {
        return Err(removal_changed());
    }
    // Only requested volumes this copy actually mounts (M8, Go ownCopyVolumes, copies.go:333-347).
    let own: Vec<String> = volumes
        .iter()
        .filter(|v| !v.is_empty() && mounted.contains(*v))
        .cloned()
        .collect();
    let removal = Removal {
        slug,
        instance: copy_index,
        target: target.as_deref(),
        whole: true,
        only_aside,
        stop_secs: stop_timeout_secs,
        volumes: false,
        confirmed,
    };
    remove_containers(session, removal, notes, cancel).await?;
    remove_volumes(session, &own, cancel).await
}

/// Delete the volumes `own` of a container that is already gone (Go `removeCopyVolumes`,
/// copies.go:290-310). Every volume is tried; one already gone is no failure. The ones
/// Docker refuses are reported together as a volumes-left error ([`is_volumes_left`]).
async fn remove_volumes(
    session: &EngineSession,
    own: &[String],
    cancel: &CancellationToken,
) -> Result<(), ContainerError> {
    let mut left = Vec::new();
    for volume in own {
        match cancellable(cancel, remove_volume(session, volume)).await {
            Ok(()) => {}
            Err(err) => left.push(format!("{volume} ({})", reason_of(&err))),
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

/// How many containers are asked for their figures at the same time.
const STATS_AT_ONCE: usize = 8;
/// How long one container may take for its figures. Docker needs one to two seconds, because it
/// compares two readings.
const ONE_STATS_LIMIT: Duration = Duration::from_secs(6);
/// How long all of them may take. Well below the minute between two heartbeats.
const ALL_STATS_LIMIT: Duration = Duration::from_secs(15);

/// The figures of every copy that [`list_managed_containers`] lists. One that runs and did not
/// answer in time is left out: its figures are not known.
///
/// A session has one connection, and Docker holds it until a container has answered. So each
/// reader has a connection of its own, to the same place. They ask by container ID, which another
/// engine there would not know.
///
/// `first` is the container that the next call begins with: the first one, in the order of this
/// call, that [`ALL_STATS_LIMIT`] left without its turn. So each gets one after a few calls.
pub async fn fetch_container_stats(
    session: &EngineSession,
    first: &std::sync::Mutex<Option<String>>,
) -> Result<Vec<ContainerStats>, ContainerError> {
    let containers = list_managed_containers(session).await?;
    let mut out: Vec<Option<ContainerStats>> = Vec::with_capacity(containers.len());
    let mut running = VecDeque::new();
    for c in containers {
        let known = ContainerStats {
            slug: c.slug,
            container_id: c.container_id,
            instance: c.instance,
            ..ContainerStats::default()
        };
        if c.status == "running" {
            running.push_back((out.len(), known));
            out.push(None);
        } else {
            out.push(Some(known));
        }
    }
    begin_with(&mut running, first.lock().unwrap().as_deref());
    let mut waiting: Vec<_> = (running.iter())
        .map(|(at, c)| (*at, c.container_id.clone()))
        .collect();
    let readers = running.len().min(STATS_AT_ONCE);
    let running = Arc::new(std::sync::Mutex::new(running));
    let (tell, mut answers) = tokio::sync::mpsc::unbounded_channel();
    // They end with this call, also when it is dropped.
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..readers {
        let (running, tell) = (Arc::clone(&running), tell.clone());
        let target = session.target().clone();
        let version = session.engine_ref().api_version.clone();
        tasks.spawn(async move {
            let mut conn = None;
            loop {
                let next = running.lock().unwrap().pop_front();
                let Some((at, c)) = next else { return };
                let path = format!(
                    "/containers/{}/stats?stream=false",
                    encode_seg(&c.container_id)
                );
                let path = versioned_path(&version, &path);
                let read = read_stats(&mut conn, &target, &path);
                let read = tokio::time::timeout(ONE_STATS_LIMIT, read).await;
                let stats = read.ok().flatten().map(|parsed| stats_of(c, &parsed));
                if stats.is_none() {
                    // What is left of the answer must not be taken for the next one.
                    conn = None;
                }
                let _ = tell.send((at, stats));
            }
        });
    }
    drop(tell);
    let _ = tokio::time::timeout(ALL_STATS_LIMIT, async {
        while let Some((at, stats)) = answers.recv().await {
            out[at] = stats;
            // At once, so that it also counts when the caller gives up. One that did not answer
            // in its own time had its turn.
            waiting.retain(|(n, _)| *n != at);
            *first.lock().unwrap() = waiting.first().map(|(_, id)| id.clone());
        }
    })
    .await;
    Ok(out.into_iter().flatten().collect())
}

/// Put the container `first` at the front and what was before it at the end. One that is gone
/// changes nothing.
fn begin_with(running: &mut VecDeque<(usize, ContainerStats)>, first: Option<&str>) {
    let at = (running.iter()).position(|(_, c)| Some(c.container_id.as_str()) == first);
    running.rotate_left(at.unwrap_or(0));
}

/// One answer over `conn`, which is made when there is none or the engine has closed it.
async fn read_stats(
    conn: &mut Option<PinnedConnection>,
    target: &EndpointTarget,
    path: &str,
) -> Option<Value> {
    loop {
        let old = conn.is_some();
        if !old {
            *conn = Some(PinnedConnection::connect(target).await.ok()?);
        }
        let get = conn
            .as_ref()?
            .request(Method::GET, path, None, None, &[], ONE_STATS_LIMIT);
        match get.await {
            Ok(resp) if resp.status.is_success() => {
                return Some(serde_json::from_slice(&resp.body).unwrap_or(Value::Null));
            }
            // The engine closed it after the answer before this one. Nothing was sent.
            Err(TransportError::Closed(_)) if old => *conn = None,
            _ => return None,
        }
    }
}

fn stats_of(c: ContainerStats, parsed: &Value) -> ContainerStats {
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
    // An old Docker does not say how many there are, or says 0, but lists each one's use.
    let cpus = &parsed["cpu_stats"];
    let listed = cpus["cpu_usage"]["percpu_usage"].as_array();
    let cpus = (cpus["online_cpus"].as_f64().filter(|n| *n > 0.0))
        .or_else(|| listed.map(|all| all.len() as f64).filter(|n| *n > 0.0));
    let (cpu_percent, cpu_known) = match (cpu_total, precpu_total, sys_cpu, presys_cpu, cpus) {
        (Some(ct), Some(pt), Some(sc), Some(ps), Some(cpus)) if sc > ps && ct >= pt => {
            (((ct - pt) / (sc - ps)) * cpus * 100.0, true)
        }
        _ => (0.0, false),
    };
    // Without a network (the host's own, for one) there are no counters. An interface that does
    // not say its count makes the sum unknown, not smaller.
    let nets = parsed["networks"].as_object().filter(|n| !n.is_empty());
    let sum = |key: &str| {
        let mut all = nets?.values().map(|net| net[key].as_u64());
        all.try_fold(0u64, |sum, n| Some(sum.saturating_add(n?)))
    };
    ContainerStats {
        cpu_percent,
        cpu_known,
        memory_mb,
        memory_known,
        net_rx_bytes: sum("rx_bytes"),
        net_tx_bytes: sum("tx_bytes"),
        ..c
    }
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

/// The gate of the tunnel with the labels `tunnel`, by its name and its label.
async fn gate_of(
    session: &EngineSession,
    tunnel: &BTreeMap<String, String>,
) -> Result<Option<ApiInspectResponse>, ContainerError> {
    let Some(tag) = tunnel.get(LABEL_GATE).filter(|tag| !tag.is_empty()) else {
        return Ok(None);
    };
    match inspect_raw(session, &format!("cashpilot-tunnel-gate-{tag}")).await {
        Ok(gate) => Ok((gate.config.labels.get(LABEL_GATE_OF) == Some(tag)).then_some(gate)),
        Err(ContainerError::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Remove the gate of the tunnel with the labels `tunnel` (Go `dropGate`, proxied.go:1231-1241).
/// One that the user did not confirm stays.
async fn remove_gate(
    session: &EngineSession,
    tunnel: &BTreeMap<String, String>,
    confirmed: Option<&RemovalPlan>,
) {
    let Ok(Some(gate)) = gate_of(session, tunnel).await else {
        return;
    };
    if confirmed.is_some_and(|plan| !plan.names(&gate.id)) {
        return;
    }
    // Time for a tunnel's logout from the tailnet, as `TUNNEL_STOP` in desktop-proxies.
    let _ = stop_container_by_name(session, &gate.id, 10).await;
    let _ = remove_container_by_name(session, &gate.id, true, true).await;
}

/// The numbered copies of `slug`, also one that only the note about its last deploy names.
pub async fn list_copy_indices(
    session: &EngineSession,
    slug: &str,
    notes: &OpenDeploys,
) -> Result<Vec<u32>, ContainerError> {
    let all = list_managed_containers(session).await?;
    let first = container_name(slug, 1);
    // The first container of the service `a-2` has the name of the second copy of `a`.
    let of_another = |name: &str| all.iter().any(|c| c.name == name && c.slug != slug);
    let noted = notes.here().into_iter().filter_map(|noted| {
        let (name, note) = (noted.name, noted.note);
        let n = name.strip_prefix(&first)?.strip_prefix('-')?;
        let n = n.parse::<u32>().ok().filter(|n| *n > 1)?;
        let ours = match &note {
            Unfinished::Open(note) | Unfinished::Done(note) => note.service == slug,
            _ => !of_another(&name),
        };
        (ours && container_name(slug, n) == name).then_some(n)
    });
    let mut copies: Vec<u32> = all
        .iter()
        .filter(|c| c.slug == slug && c.instance > 1)
        .map(|c| c.instance)
        .chain(noted)
        .collect();
    copies.sort_unstable();
    copies.dedup();
    Ok(copies)
}

/// The containers of the copies of `slug` through a proxy (Go `proxiedOf`), earners before their
/// tunnels, so no tunnel is removed under a running earner (Go proxied.go:1603-1605).
async fn list_proxied(
    session: &EngineSession,
    slug: &str,
    cancel: &CancellationToken,
) -> Result<Vec<ApiContainerSummary>, ContainerError> {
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
    mine.sort_by_key(|item| item.labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL));
    Ok(mine)
}

/// Remove all proxied copies and tunnel sidecars for `slug` matching Go's `cashpilot.proxy` label
/// (`internal/runtime/proxied.go:1594`). `confirmed`: as in [`Removal`]. One that it does not name
/// is an error, and then nothing is changed.
pub async fn remove_all_proxied_for_slug(
    session: &EngineSession,
    slug: &str,
    confirmed: Option<&RemovalPlan>,
    cancel: &CancellationToken,
) -> Result<Vec<String>, ContainerError> {
    let mine = list_proxied(session, slug, cancel).await?;
    if let Some(plan) = confirmed {
        for item in &mine {
            let gate = cancellable(cancel, gate_of(session, &item.labels)).await?;
            if !plan.names(&item.id) || gate.is_some_and(|gate| !plan.names(&gate.id)) {
                return Err(removal_changed());
            }
        }
    }
    let mut removed = Vec::new();
    for item in mine {
        // Go stops first and deliberately ignores a stop error, then removes
        // the container under the caller's cancellation context.
        let _ = cancellable(cancel, stop_container_by_name(session, &item.id, 10)).await;
        // The login of the proxy is in an unnamed volume of the tunnel and goes with it. The data
        // of the earner stays (Go proxied.go:1611).
        let tunnel = item.labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL);
        cancellable(
            cancel,
            remove_container_by_name(session, &item.id, true, tunnel),
        )
        .await
        .map_err(|err| match err {
            ContainerError::Cancelled => err,
            // Its earner went before it, so nothing that earns was left stopped.
            err if tunnel => err,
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
            remove_gate(session, &item.labels, confirmed).await;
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

    fn engine_at(target: EndpointTarget) -> crate::DockerEngine {
        let endpoint = crate::host::ResolvedEndpoint {
            given: target.display_uri(),
            target,
            context: String::new(),
            api_version: "1.45".to_owned(),
            named: true,
        };
        crate::DockerEngine::with_endpoint(endpoint, crate::host::ResolveEnv::default())
    }

    /// A Docker with one running container for each of `answers`, by ID. `None`: it says nothing
    /// when that one is asked for its figures. The rest answer after two seconds, as Docker does.
    /// Gives back what was read, how long it took, and how many were asked at the same time.
    async fn read_figures(
        answers: Vec<(String, Option<Value>)>,
        close: bool,
    ) -> (Vec<ContainerStats>, Duration, usize) {
        let (mut read, most) = read_often(answers, close, 1).await;
        let (read, took) = read.remove(0);
        (read, took, most)
    }

    /// The same `times` times in a row, by one engine object.
    async fn read_often(
        answers: Vec<(String, Option<Value>)>,
        close: bool,
        times: usize,
    ) -> (Vec<(Vec<ContainerStats>, Duration)>, usize) {
        use crate::ContainerRuntime as _;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut listener = crate::memory_net::MemoryListener::bind();
        let target = EndpointTarget::Tcp {
            host: listener.host().to_owned(),
            port: 1,
            base_path: String::new(),
            tls: None,
        };
        let list = answers.iter().map(|(id, _)| {
            json!({
                "Id": id, "Names": [format!("/cashpilot-{id}")], "Image": "i", "State": "running",
                "Labels": {
                    LABEL_MANAGED: "true", LABEL_RUNTIME: DESKTOP_RUNTIME_LABEL, LABEL_SERVICE: id,
                },
            })
        });
        let list = json!(list.collect::<Vec<_>>());
        let answers = Arc::new(answers.into_iter().collect::<BTreeMap<_, _>>());
        let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let seen = Arc::clone(&most);
        let server = tokio::spawn(async move {
            let mut open = tokio::task::JoinSet::new();
            loop {
                let mut stream = listener.accept().await;
                let (list, answers) = (list.clone(), Arc::clone(&answers));
                let (now, most) = (Arc::clone(&now), Arc::clone(&most));
                open.spawn(async move {
                    let mut buf = [0u8; 1024];
                    loop {
                        let mut req = Vec::new();
                        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                            match stream.read(&mut buf).await {
                                Ok(n) if n > 0 => req.extend_from_slice(&buf[..n]),
                                _ => return,
                            }
                        }
                        let line = String::from_utf8_lossy(&req).into_owned();
                        let line = line.lines().next().unwrap();
                        let stats = line.contains("/stats?");
                        let body = if stats {
                            let id = line.split('/').nth(3).unwrap();
                            most.fetch_max(
                                now.fetch_add(1, Ordering::SeqCst) + 1,
                                Ordering::SeqCst,
                            );
                            let answer = &answers[id];
                            if answer.is_none() {
                                // Until the other side hangs up.
                                let _ = stream.read(&mut buf).await;
                            }
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            now.fetch_sub(1, Ordering::SeqCst);
                            let Some(answer) = answer else { return };
                            answer.clone()
                        } else if line.contains("/containers/json") {
                            list.clone()
                        } else {
                            json!({ "ID": "ENGINE-AAA" })
                        };
                        let body = body.to_string();
                        let (len, close) = (body.len(), close && stats);
                        let last = if close { "Connection: close\r\n" } else { "" };
                        let answer =
                            format!("HTTP/1.1 200 OK\r\n{last}Content-Length: {len}\r\n\r\n{body}");
                        if stream.write_all(answer.as_bytes()).await.is_err() || close {
                            return;
                        }
                    }
                });
            }
        });
        let engine = engine_at(target);
        let mut all = Vec::new();
        for _ in 0..times {
            let start = tokio::time::Instant::now();
            let read = engine.stats(CancellationToken::new()).await.unwrap();
            all.push((read, start.elapsed()));
        }
        server.abort();
        (all, seen.load(Ordering::SeqCst))
    }

    fn sent(bytes: u64) -> Option<Value> {
        Some(json!({ "networks": { "eth0": { "rx_bytes": bytes, "tx_bytes": bytes } } }))
    }

    /// Also when the engine closes the connection after each answer.
    #[tokio::test(start_paused = true)]
    async fn eight_containers_at_a_time_say_their_figures() {
        for close in [false, true] {
            let all = (0..20).map(|n| (format!("c{n:02}"), sent(n)));
            let (read, took, most) = read_figures(all.collect(), close).await;
            let got = read.iter().map(|c| (c.slug.clone(), c.net_rx_bytes));
            let want = (0..20).map(|n| (format!("c{n:02}"), Some(n)));
            assert_eq!(got.collect::<Vec<_>>(), want.collect::<Vec<_>>());
            assert_eq!(most, 8);
            assert!(took < Duration::from_secs(7), "{took:?}");
        }
    }

    #[test]
    fn what_an_engine_leaves_out_about_an_image_is_not_made_up() {
        let read = |text: &str| image_of(text.as_bytes()).unwrap();
        let bare = LocalImage {
            id: "sha256:a".to_owned(),
            ..LocalImage::default()
        };
        assert_eq!(read(r#"{"Id":"sha256:a"}"#), Some(bare.clone()));
        let nothing = r#"{"Id":"sha256:a","RepoDigests":null,"Created":null}"#;
        assert_eq!(read(nothing), Some(bare));
        assert_eq!(read(r#"{"RepoDigests":["repo@sha256:d"]}"#), None);
        assert!(image_of(b"no JSON").is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_container_that_does_not_answer_holds_up_no_other_one() {
        let mut all = vec![("a-silent".to_owned(), None)];
        all.extend((0..10).map(|n| (format!("c{n}"), sent(1))));
        let (read, took, _) = read_figures(all, false).await;
        assert_eq!(read.len(), 10);
        assert!(read.iter().all(|c| c.slug != "a-silent"), "{read:?}");
        assert!(took <= ONE_STATS_LIMIT + Duration::from_secs(1), "{took:?}");
    }

    /// What was read until then counts.
    #[tokio::test(start_paused = true)]
    async fn all_the_figures_together_have_one_limit() {
        let mut all: Vec<_> = (0..6).map(|n| (format!("a{n}"), sent(1))).collect();
        all.extend((0..60).map(|n| (format!("b{n}"), None)));
        let (read, took, _) = read_figures(all, false).await;
        assert_eq!(read.len(), 6);
        assert!(took <= ALL_STATS_LIMIT + Duration::from_secs(1), "{took:?}");
    }

    /// Neither the ones at the end of the list nor the ones after many that never answer.
    #[tokio::test(start_paused = true)]
    async fn each_container_has_its_turn_after_a_few_reads() {
        let mut all: Vec<_> = (0..30).map(|n| (format!("a{n:02}"), None)).collect();
        all.extend((0..60).map(|n| (format!("b{n:02}"), sent(n))));
        let (reads, _) = read_often(all, false, 4).await;
        let seen: BTreeSet<_> = (reads.iter())
            .flat_map(|(read, _)| read.iter().map(|c| c.slug.clone()))
            .collect();
        let want: BTreeSet<_> = (0..60).map(|n| format!("b{n:02}")).collect();
        assert_eq!(seen, want);
    }

    #[test]
    fn a_read_begins_with_the_container_that_was_left_out() {
        let order = |ids: &[&str], first: Option<&str>| {
            let one = |id: &&str| ContainerStats {
                container_id: (*id).to_owned(),
                ..ContainerStats::default()
            };
            let mut all = ids.iter().map(one).enumerate().collect();
            begin_with(&mut all, first);
            let ids = all.into_iter().map(|(_, c)| c.container_id);
            ids.collect::<Vec<_>>().concat()
        };
        assert_eq!(order(&["a", "b", "c", "d"], Some("c")), "cdab");
        // Another place in the list since then.
        assert_eq!(order(&["b", "c", "d"], Some("c")), "cdb");
        // Gone, or none was left out.
        assert_eq!(order(&["a", "b"], Some("c")), "ab");
        assert_eq!(order(&["a", "b"], None), "ab");
        assert_eq!(order(&[], Some("c")), "");
    }

    /// The engine takes the connection and says nothing.
    #[tokio::test(start_paused = true)]
    async fn a_cancel_ends_the_read_while_it_connects() {
        use crate::ContainerRuntime as _;
        let listener = crate::memory_net::MemoryListener::bind();
        let engine = engine_at(EndpointTarget::Tcp {
            host: listener.host().to_owned(),
            port: 1,
            base_path: String::new(),
            tls: None,
        });
        let cancel = CancellationToken::new();
        let start = tokio::time::Instant::now();
        let stop = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            cancel.cancel();
        };
        let (read, ()) = tokio::join!(engine.stats(cancel.clone()), stop);
        assert!(matches!(read, Err(ContainerError::Cancelled)), "{read:?}");
        assert_eq!(start.elapsed().as_secs(), 1);
    }

    #[test]
    fn the_number_of_cpus_is_said_or_counted_or_unknown() {
        let read = |online: Value, each: Value| {
            let c = stats_of(
                ContainerStats::default(),
                &json!({
                    "cpu_stats": {
                        "cpu_usage": { "total_usage": 30, "percpu_usage": each },
                        "system_cpu_usage": 200, "online_cpus": online,
                    },
                    "precpu_stats": {
                        "cpu_usage": { "total_usage": 10 }, "system_cpu_usage": 100,
                    },
                }),
            );
            c.cpu_known.then_some(c.cpu_percent.round())
        };
        let four = json!([1, 2, 3, 4]);
        assert_eq!(read(json!(2), four.clone()), Some(40.0));
        assert_eq!(read(json!(0), four.clone()), Some(80.0));
        assert_eq!(read(Value::Null, four), Some(80.0));
        for none in [Value::Null, json!([])] {
            assert_eq!(read(json!(0), none.clone()), None);
            assert_eq!(read(Value::Null, none), None);
        }
    }

    #[test]
    fn a_counter_that_docker_does_not_say_is_not_zero() {
        let read = |networks: Value| {
            let c = stats_of(ContainerStats::default(), &json!({ "networks": networks }));
            (c.net_rx_bytes, c.net_tx_bytes)
        };
        let both = json!({ "rx_bytes": 1, "tx_bytes": 2 });
        assert_eq!(read(json!({ "a": both, "b": both })), (Some(2), Some(4)));
        assert_eq!(
            read(json!({ "a": both, "b": { "tx_bytes": 3 } })),
            (None, Some(5))
        );
        assert_eq!(
            read(json!({ "a": both, "b": { "rx_bytes": 3 } })),
            (Some(4), None)
        );
        assert_eq!(read(json!({})), (None, None));
        assert_eq!(read(Value::Null), (None, None));
    }
}
