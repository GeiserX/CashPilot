//! Live LAN fence engine and fence guard (`app/lan_fence.py` and gated helpers in
//! `app/orchestrator.py`).
//!
//! Creates and checks `cashpilot-isolated` (`cp-isolated`), runs the one-shot
//! `cashpilot-fence` helper container (`cashpilot-worker fence-helper`), enforces
//! fence-gated starts/restarts/deploys, and runs the periodic reconcile and guard
//! passes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cashpilot_lan_fence::{
    FenceEarner, FenceExits, FenceResult, HELPER_GRACE, HELPER_NAME, HELPER_POLL, HELPER_TIMEOUT,
    HelperState, Ipv4Net, MAX_EXITS, MODE_LEGACY, MODE_OFF, MODE_ON, MODE_OPERATOR,
    MODE_UNSUPPORTED, NETWORK_LABEL, NETWORK_LABEL_VALUE, NETWORK_NAME, PODMAN_UNSUPPORTED,
    PROBE_LABEL, check_managed_network, egress_target, exit_targets, fence_network_options,
    helper_busy, parse_fence_result, resolve_worker_mode, worker_helper_spec, worker_setting,
};
use cashpilot_worker_runtime::{DockerError, MANAGED_LABEL};
use chrono::DateTime;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::guards::{
    LABEL_ROLE, LABEL_SERVICE, ROLE_TUNNEL, fence_gated, gated_container, id_of, is_proxied,
    is_tunnel_sidecar, label, name_of, network_mode, predates_fence, restore_marks_set,
    route_check, service_name, status_of, stop_timeout,
};
use crate::i18n::t;
use crate::state::{HeldReason, WorkerState, classify_outside_earners};

const GUARD_STOPS_KEPT_SECS: f64 = 3600.0;
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
const UNREAD_PREFIX: &str = "it could not be read back after its start";
const REPLACED_SUFFIX: &str = "-replaced";

static HOST_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?)*\.[A-Za-z]{2,63}\.?$")
        .expect("valid hostname regex")
});

static MISMATCH_TEXT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^its identity is (?P<current>\S+), not (?P<expected>\S+) as before the redeploy, so it is not running on the data volume that holds its keystore\. It stays stopped: restore that volume, then redeploy$",
    )
    .expect("valid mismatch regex")
});

pub const RECONCILE_IDLE: u8 = 0;
pub const RECONCILE_RUNNING: u8 = 1;
pub const RECONCILE_RUNNING_AGAIN: u8 = 2;

/// Runtime state for the LAN fence and guard, attached to `WorkerState`.
pub struct FenceRuntime {
    pub helper_lock: tokio::sync::Mutex<()>,
    pub egress_ip: Mutex<Option<String>>,
    /// `None` when a UI URL is configured until the first heartbeat reply arrives;
    /// `Some(vec![])` when there is no UI URL.
    pub fleet_exits: Mutex<Option<Vec<String>>>,
    pub fence_exits_env: String,
    pub fence_backend: String,
    pub guard_stops: Mutex<HashMap<String, f64>>,
    pub failed_unwritten: Mutex<HashMap<String, bool>>,
    pub mismatch_held: Mutex<HashMap<String, HeldReason>>,
    pub helper_timeout: Duration,
    pub helper_grace: Duration,
    pub helper_poll: Duration,
    pub reconcile_state: AtomicU8,
    pub reconcile_done: tokio::sync::watch::Sender<u64>,
    pub guard_running: AtomicBool,
    pub hold_running: AtomicBool,
    pub failed_starts_running: AtomicBool,
}

impl Default for FenceRuntime {
    fn default() -> Self {
        Self {
            helper_lock: tokio::sync::Mutex::new(()),
            egress_ip: Mutex::new(None),
            fleet_exits: Mutex::new(Some(Vec::new())),
            fence_exits_env: String::new(),
            fence_backend: "auto".to_owned(),
            guard_stops: Mutex::new(HashMap::new()),
            failed_unwritten: Mutex::new(HashMap::new()),
            mismatch_held: Mutex::new(HashMap::new()),
            helper_timeout: HELPER_TIMEOUT,
            helper_grace: HELPER_GRACE,
            helper_poll: HELPER_POLL,
            reconcile_state: AtomicU8::new(RECONCILE_IDLE),
            reconcile_done: tokio::sync::watch::channel(0).0,
            guard_running: AtomicBool::new(false),
            hold_running: AtomicBool::new(false),
            failed_starts_running: AtomicBool::new(false),
        }
    }
}

/// Errors from LAN fence operations.
#[derive(Debug)]
pub enum FenceError {
    /// A network or setting conflict the owner must resolve (HTTP 409).
    Conflict(String),
    /// Fence apply/read failed (HTTP 409 on `/api/isolation`, 503 on gated start).
    Runtime(String),
    /// Docker daemon transport/availability error (HTTP 503).
    Docker(DockerError),
    /// A fence-gated start ran out of its shared start-wait budget before the helper finished.
    StartWaitTimeout,
}

impl std::fmt::Display for FenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict(m) | Self::Runtime(m) => f.write_str(m),
            Self::Docker(e) => write!(f, "{e}"),
            Self::StartWaitTimeout => f.write_str("start wait deadline elapsed"),
        }
    }
}

/// Why a fence-gated container could not be started (`require_startable_with_deadline`).
#[derive(Debug)]
pub enum StartableError {
    /// The fence, spec, or identity check refused the start (HTTP 503).
    Refused(String),
    /// The shared start-wait deadline elapsed waiting for the fence helper (HTTP 409).
    TimedOut,
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub fn set_egress_ip(state: &WorkerState, value: Option<&str>) -> bool {
    let Some(new_ip) = egress_target(value) else {
        return false;
    };
    let mut guard = state
        .fence
        .egress_ip
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.as_deref() == Some(new_ip.as_str()) {
        return false;
    }
    *guard = Some(new_ip);
    true
}

pub fn set_fleet_exits(state: &WorkerState, values: &[String]) -> bool {
    let new = exit_targets(values);
    let mut guard = state
        .fence
        .fleet_exits
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.as_ref() == Some(&new) {
        return false;
    }
    *guard = Some(new);
    true
}

/// Apply `fleet_exits` from a heartbeat reply (`app/worker_api.py:_apply_fleet_exits_reply`).
/// Returns `true` when the list changed so the caller can re-run `reconcile`.
pub fn apply_fleet_exits_reply(state: &WorkerState, reply: &Value) -> bool {
    let Some(obj) = reply.as_object() else {
        return false;
    };
    if let Some(val) = obj.get("fleet_exits") {
        let Some(arr) = val.as_array() else {
            return false;
        };
        let vals: Vec<String> = arr
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect();
        return set_fleet_exits(state, &vals);
    }
    let is_none = state
        .fence
        .fleet_exits
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_none();
    if is_none {
        return set_fleet_exits(state, &[]);
    }
    false
}

fn configured_exits(setting: &str) -> (Vec<String>, Vec<String>) {
    let mut ips = Vec::new();
    let mut names = Vec::new();
    let mut seen_names = BTreeSet::new();
    for item in setting.split(',').map(str::trim) {
        if item.is_empty() {
            continue;
        }
        if let Ok(addr) = item.parse::<IpAddr>() {
            if addr.is_ipv6() {
                continue;
            }
            if let Some(ip) = egress_target(Some(item)) {
                ips.push(ip);
            }
        } else if item.len() <= 253 && HOST_NAME_RE.is_match(item) {
            let norm = item.trim_end_matches('.').to_ascii_lowercase();
            if seen_names.insert(norm.clone()) {
                names.push(norm);
            }
        }
    }
    (ips, names)
}

async fn resolve_exit_names(names: &[String]) -> (Vec<String>, bool) {
    if names.is_empty() {
        return (Vec::new(), true);
    }
    let mut handles = Vec::with_capacity(names.len());
    for name in names {
        let host = name.clone();
        handles.push(tokio::task::spawn_blocking(move || {
            let addrs = (host.as_str(), 0).to_socket_addrs().ok()?;
            let v4s: Vec<String> = addrs
                .filter_map(|sa| match sa.ip() {
                    IpAddr::V4(v4) => Some(v4.to_string()),
                    IpAddr::V6(_) => None,
                })
                .collect();
            Some(exit_targets(&v4s))
        }));
    }
    let mut found = Vec::new();
    let mut answered = true;
    let deadline = tokio::time::Instant::now() + RESOLVE_TIMEOUT;
    for handle in handles {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, handle).await {
            Ok(Ok(Some(ips))) => found.extend(ips),
            _ => answered = false,
        }
    }
    (found, answered)
}

pub async fn exit_env(state: &WorkerState) -> FenceExits {
    let own = state
        .fence
        .egress_ip
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let (ips, names) = configured_exits(&state.fence.fence_exits_env);
    let (resolved, answered) = resolve_exit_names(&names).await;
    let fleet = state
        .fence
        .fleet_exits
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut combined = ips;
    combined.extend(resolved);
    if let Some(ref f) = fleet {
        combined.extend(f.iter().cloned());
    }
    let mut others: Vec<String> = exit_targets(&combined)
        .into_iter()
        .filter(|ip| own.as_deref() != Some(ip.as_str()))
        .collect();
    if others.len() >= MAX_EXITS {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: The fence drops {} of the owner's {} other exits, its limit",
            MAX_EXITS - 1,
            others.len()
        );
        others.truncate(MAX_EXITS - 1);
    }
    let complete = answered && fleet.is_some();
    FenceExits {
        own: own.unwrap_or_default(),
        others,
        complete,
        tunnels: Vec::new(),
    }
}

async fn read_tunnel_secret(state: &WorkerState, container_id: &str, file: &str) -> Option<String> {
    let path = format!("{}/{file}", crate::guards::SECRET_DIR);
    let archive = state
        .docker
        .get_archive(container_id, &path, 64 * 1024)
        .await
        .ok()?;
    let members = crate::tar::members(&archive, false).ok()?;
    let member = members.first()?;
    if !member.is_file() {
        return None;
    }
    let data = crate::tar::data(&archive, member).ok()?;
    let text = std::str::from_utf8(data).ok()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

async fn tunnel_env(state: &WorkerState) -> Vec<String> {
    let filters = json!({
        "label": [format!("{MANAGED_LABEL}=true"), format!("{LABEL_ROLE}={ROLE_TUNNEL}")],
        "status": ["running"],
    });
    let running = match state
        .docker
        .list_containers_with_filters(false, Some(&filters))
        .await
    {
        Ok(list) => list,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not list the proxy tunnels for the LAN fence: {err}"
            );
            return Vec::new();
        }
    };
    let mut found = Vec::new();
    for c in running {
        let src = c
            .pointer(&format!(
                "/NetworkSettings/Networks/{NETWORK_NAME}/IPAddress"
            ))
            .and_then(Value::as_str)
            .unwrap_or("");
        if src.is_empty() {
            continue;
        }
        let cid = id_of(&c);
        if cid.is_empty() {
            continue;
        }
        let Some(kind) = read_tunnel_secret(state, cid, "kind").await else {
            continue;
        };
        match kind.as_str() {
            "tailscale" => found.push(format!("{src}:udp")),
            "socks5" | "http" => {
                if let (Some(ip), Some(port)) = (
                    read_tunnel_secret(state, cid, "proxy_ip").await,
                    read_tunnel_secret(state, cid, "proxy_port").await,
                ) {
                    found.push(format!("{src}:tcp:{ip}:{port}"));
                }
            }
            "wireguard" => {
                if let (Some(ip), Some(port)) = (
                    read_tunnel_secret(state, cid, "proxy_ip").await,
                    read_tunnel_secret(state, cid, "proxy_port").await,
                ) {
                    found.push(format!("{src}:udp:{ip}:{port}"));
                }
            }
            _ => {}
        }
    }
    found.sort();
    found
}

fn on_marker_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(".isolation_on")
}

pub fn remembered_on(data_dir: &Path) -> bool {
    on_marker_path(data_dir).is_file()
}

fn remember_on(data_dir: &Path, on: bool) {
    let path = on_marker_path(data_dir);
    if on {
        if !path.is_file() {
            if let Some(parent) = path.parent()
                && let Err(err) = std::fs::create_dir_all(parent)
            {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not create directory for {}: {err}",
                    path.display()
                );
            }
            if let Err(err) = std::fs::write(&path, "on\n") {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not record isolation on in {}: {err}",
                    path.display()
                );
            }
        }
    } else if let Err(err) = std::fs::remove_file(&path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not delete {}: {err}",
            path.display()
        );
    }
}

pub async fn is_podman(state: &WorkerState) -> Result<bool, FenceError> {
    let res = state.docker.version().await;
    state.record_docker_result(&res);
    let version = res.map_err(|exc| match exc {
        DockerError::Api { .. } | DockerError::NotFound(_) => FenceError::Runtime(format!(
            "Could not read the container engine's /version ({exc}), so it cannot tell Docker from Podman and the LAN fence was not applied."
        )),
        other => FenceError::Docker(other),
    })?;
    let mut names = Vec::new();
    if let Some(p) = version.pointer("/Platform/Name").and_then(Value::as_str) {
        names.push(p.to_ascii_lowercase());
    }
    if let Some(comps) = version.get("Components").and_then(Value::as_array) {
        for c in comps {
            if let Some(n) = c.get("Name").and_then(Value::as_str) {
                names.push(n.to_ascii_lowercase());
            }
        }
    }
    Ok(names.iter().any(|n| n.contains("podman")))
}

async fn managed_containers(state: &WorkerState) -> Result<Vec<Value>, DockerError> {
    crate::read_routes::list_managed_containers_raw(state).await
}

fn to_fence_earners(containers: &[Value]) -> Vec<FenceEarner> {
    containers
        .iter()
        .map(|c| {
            let mut nets = BTreeMap::new();
            if let Some(obj) = c
                .pointer("/NetworkSettings/Networks")
                .and_then(Value::as_object)
            {
                for (k, v) in obj {
                    let nid = v
                        .get("NetworkID")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    nets.insert(k.clone(), nid);
                }
            }
            FenceEarner {
                id: id_of(c).to_owned(),
                name: name_of(c),
                slug: label(c, LABEL_SERVICE).unwrap_or("").to_owned(),
                running: status_of(c).eq_ignore_ascii_case("running"),
                tunnel: is_tunnel_sidecar(c),
                network_mode: network_mode(c).to_owned(),
                networks: nets,
            }
        })
        .collect()
}

pub async fn managed_network(state: &WorkerState) -> Result<Option<Value>, DockerError> {
    let filters = json!({ "label": [format!("{NETWORK_LABEL}={NETWORK_LABEL_VALUE}")] });
    let nets = state.docker.list_networks_with_filters(&filters).await?;
    for net in nets {
        if net.get("Name").and_then(Value::as_str) == Some(NETWORK_NAME)
            && let Some(id) = net
                .get("Id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            match state.docker.inspect_network(id).await {
                Ok(full) => return Ok(Some(full)),
                Err(DockerError::NotFound(_)) => continue,
                Err(err) => return Err(err),
            }
        }
    }
    Ok(None)
}

async fn bound_to_removed_network(
    state: &WorkerState,
    earners: &[FenceEarner],
) -> Result<bool, DockerError> {
    match state.docker.inspect_network(NETWORK_NAME).await {
        Ok(_) => Ok(false),
        Err(DockerError::NotFound(_)) => Ok(earners
            .iter()
            .any(|e| e.networks.contains_key(NETWORK_NAME))),
        Err(err) => Err(err),
    }
}

pub async fn resolve_mode(state: &WorkerState) -> Result<&'static str, String> {
    if state
        .container_network
        .as_deref()
        .is_some_and(|n| !n.trim().is_empty())
    {
        return Ok(MODE_OPERATOR);
    }
    let chosen = worker_setting(&state.isolation_env);
    if chosen == "off" {
        remember_on(&state.data_dir, false);
        return Ok(MODE_OFF);
    }
    if is_podman(state).await.map_err(|e| e.to_string())? {
        return Ok(MODE_UNSUPPORTED);
    }
    if chosen == "on" || remembered_on(&state.data_dir) {
        remember_on(&state.data_dir, true);
        return Ok(MODE_ON);
    }
    if managed_network(state)
        .await
        .map_err(|e| format!("could not read managed network: {e}"))?
        .is_some()
    {
        remember_on(&state.data_dir, true);
        return Ok(MODE_ON);
    }
    let containers = managed_containers(state)
        .await
        .map_err(|e| format!("could not list managed containers: {e}"))?;
    let earners = to_fence_earners(&containers);
    let bound = bound_to_removed_network(state, &earners)
        .await
        .map_err(|e| format!("could not inspect {NETWORK_NAME}: {e}"))?;
    let mode = resolve_worker_mode(
        state.container_network.as_deref(),
        &state.isolation_env,
        false,
        false,
        bound,
        false,
        &earners,
    );
    if mode == MODE_ON {
        remember_on(&state.data_dir, true);
    }
    Ok(mode)
}

pub async fn effective_network(state: &WorkerState) -> Result<(&'static str, String), String> {
    let mode = resolve_mode(state).await?;
    let net = match mode {
        MODE_OPERATOR => state.container_network.clone().unwrap_or_default(),
        MODE_ON => NETWORK_NAME.to_owned(),
        _ => String::new(),
    };
    Ok((mode, net))
}

fn check_managed_value(net: &Value) -> Result<(), FenceError> {
    let driver = net
        .get("Driver")
        .and_then(Value::as_str)
        .unwrap_or("bridge");
    let mut opts = BTreeMap::new();
    if let Some(map) = net.get("Options").and_then(Value::as_object) {
        for (k, v) in map {
            if let Some(s) = v.as_str() {
                opts.insert(k.clone(), s.to_owned());
            }
        }
    }
    check_managed_network(driver, &opts).map_err(FenceError::Conflict)
}

pub async fn ensure_network(state: &WorkerState) -> Result<Value, FenceError> {
    if let Some(net) = managed_network(state).await.map_err(FenceError::Docker)? {
        check_managed_value(&net)?;
        return Ok(net);
    }
    match state.docker.inspect_network(NETWORK_NAME).await {
        Ok(other) => {
            if other.get("Name").and_then(Value::as_str) == Some(NETWORK_NAME) {
                let in_use = other
                    .get("Containers")
                    .and_then(Value::as_object)
                    .is_some_and(|m| !m.is_empty());
                if in_use {
                    return Err(FenceError::Conflict(format!(
                        "A network named {NETWORK_NAME} already exists, CashPilotClub did not create it, and containers use it. Either set CASHPILOT_CONTAINER_NETWORK={NETWORK_NAME} to keep managing it and its firewall rules yourself, or remove it so CashPilotClub can create its own."
                    )));
                }
                let id = other
                    .get("Id")
                    .and_then(Value::as_str)
                    .unwrap_or(NETWORK_NAME);
                state
                    .docker
                    .remove_network(id)
                    .await
                    .map_err(FenceError::Docker)?;
            }
        }
        Err(DockerError::NotFound(_)) => {}
        Err(err) => return Err(FenceError::Docker(err)),
    }

    let opts = fence_network_options();
    let body = json!({
        "Name": NETWORK_NAME,
        "Driver": opts.driver,
        "Options": opts.options,
        "Labels": opts.labels,
        "EnableIPv6": false,
    });
    let id = state
        .docker
        .create_network(&body)
        .await
        .map_err(FenceError::Docker)?;
    state
        .docker
        .inspect_network(&id)
        .await
        .map_err(FenceError::Docker)
}

fn network_subnet(net: &Value) -> Result<String, FenceError> {
    if let Some(configs) = net.pointer("/IPAM/Config").and_then(Value::as_array) {
        for conf in configs {
            if let Some(sub) = conf.get("Subnet").and_then(Value::as_str)
                && Ipv4Net::parse_strict(sub).is_ok()
            {
                return Ok(sub.to_owned());
            }
        }
    }
    Err(FenceError::Runtime(format!(
        "The {NETWORK_NAME} network has no IPv4 subnet."
    )))
}

fn network_gateway(net: &Value) -> Option<String> {
    let configs = net.pointer("/IPAM/Config")?.as_array()?;
    for conf in configs {
        if let Some(gw) = conf.get("Gateway").and_then(Value::as_str)
            && !gw.is_empty()
            && !gw.contains(':')
        {
            return Some(gw.to_owned());
        }
    }
    None
}

pub async fn gateway(state: &WorkerState) -> Option<String> {
    let net = managed_network(state).await.ok().flatten()?;
    network_gateway(&net)
}

/// Resolve the worker's own container image for running helper/probe containers.
pub async fn helper_image(state: &WorkerState, fallback: bool) -> Option<String> {
    for candidate in [state.hostname.as_str(), "cashpilot-worker"] {
        if candidate.is_empty() {
            continue;
        }
        if let Ok(me) = state.docker.inspect_container(candidate).await
            && let Some(img) = me
                .get("Image")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            return Some(img.to_owned());
        }
    }
    if let Some(named) = state
        .helper_image
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(named.to_owned());
    }
    if !fallback {
        return None;
    }
    let ver = state.version.trim();
    if ver.is_empty() {
        return None;
    }
    Some(format!("drumsergio/cashpilot-worker:{ver}"))
}

fn parse_docker_timestamp(stamp: Option<&str>) -> Option<f64> {
    let raw = stamp?.trim();
    if raw.is_empty() {
        return None;
    }
    let dt = DateTime::parse_from_rfc3339(raw).ok()?;
    if dt.format("%Y").to_string().parse::<i32>().unwrap_or(0) < 2000 {
        return None;
    }
    Some(dt.timestamp() as f64 + f64::from(dt.timestamp_subsec_nanos()) / 1e9)
}

fn container_helper_busy(attrs: &Value, now: f64, grace: Duration) -> bool {
    let state_obj = attrs.get("State");
    let st = state_obj.map(|s| HelperState {
        running: s.get("Running").and_then(Value::as_bool).unwrap_or(false),
        restarting: s
            .get("Restarting")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        status: s
            .get("Status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        finished_at: parse_docker_timestamp(s.get("FinishedAt").and_then(Value::as_str)),
    });
    let created = parse_docker_timestamp(attrs.get("Created").and_then(Value::as_str));
    let Some(st) = st.as_ref() else {
        return false;
    };
    if st.running || st.restarting {
        return true;
    }
    if grace == HELPER_GRACE {
        return helper_busy(Some(st), created, now);
    }
    let recent = |t: Option<f64>| t.is_some_and(|t| now - t < grace.as_secs_f64());
    match st.status.as_str() {
        "created" => recent(created),
        "exited" | "dead" => recent(st.finished_at),
        _ => false,
    }
}

async fn clear_helper(state: &WorkerState) {
    let mut waiting_on: Option<String> = None;
    let mut deadline = Instant::now();
    loop {
        match state.docker.inspect_container(HELPER_NAME).await {
            Ok(found) => {
                if label(&found, PROBE_LABEL) != Some("fence") {
                    return;
                }
                let cid = id_of(&found).to_owned();
                if waiting_on.as_deref() != Some(cid.as_str()) {
                    waiting_on = Some(cid.clone());
                    deadline =
                        Instant::now() + state.fence.helper_timeout + state.fence.helper_grace;
                }
                if !container_helper_busy(&found, unix_now(), state.fence.helper_grace)
                    || Instant::now() > deadline
                {
                    let target = if cid.is_empty() { HELPER_NAME } else { &cid };
                    let _ = state
                        .docker
                        .remove_container_and_anonymous_volumes(target)
                        .await;
                    return;
                }
            }
            Err(DockerError::NotFound(_)) => return,
            Err(err) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not remove {HELPER_NAME}: {err}"
                );
                return;
            }
        }
        tokio::time::sleep(state.fence.helper_poll).await;
    }
}

fn is_image_missing(err: &DockerError, image: &str) -> bool {
    match err {
        DockerError::NotFound(msg) => {
            msg.contains("No such image")
                || msg.contains(&format!("could not resolve image \"{image}\""))
        }
        _ => false,
    }
}

fn helper_create_body(spec: &cashpilot_lan_fence::HelperSpec) -> Value {
    json!({
        "Image": spec.image,
        "Entrypoint": spec.entrypoint,
        "Cmd": spec.cmd,
        "Env": spec.env,
        "User": spec.user,
        "Labels": spec.labels,
        "Healthcheck": { "Test": spec.healthcheck },
        "HostConfig": {
            "NetworkMode": spec.network_mode,
            "ReadonlyRootfs": spec.readonly_rootfs,
            "Tmpfs": spec.tmpfs,
            "CapDrop": spec.cap_drop,
            "CapAdd": spec.cap_add,
            "SecurityOpt": spec.security_opt,
            "Privileged": spec.privileged,
            "PidsLimit": spec.pids_limit,
            "Memory": spec.memory,
        }
    })
}

async fn create_helper(
    state: &WorkerState,
    action: &str,
    subnet: &str,
    filtered: bool,
    exits: &FenceExits,
) -> Result<String, FenceError> {
    let image = helper_image(state, true)
        .await
        .ok_or_else(|| FenceError::Runtime("worker cannot identify its own image".to_owned()))?;
    let spec = worker_helper_spec(
        &image,
        action,
        subnet,
        &state.fence.fence_backend,
        exits,
        filtered,
    );
    let body = helper_create_body(&spec);
    match state.docker.create_container(HELPER_NAME, &body).await {
        Ok(id) => Ok(id),
        Err(err) if is_image_missing(&err, &image) => {
            state
                .docker
                .pull_image(&image)
                .await
                .map_err(FenceError::Docker)?;
            state
                .docker
                .create_container(HELPER_NAME, &body)
                .await
                .map_err(FenceError::Docker)
        }
        Err(err) => Err(FenceError::Docker(err)),
    }
}

/// Run the one-shot `cashpilot-fence` helper container to completion and remove it by ID
/// on every path.
pub async fn run_helper(
    state: &WorkerState,
    action: &str,
    subnet: &str,
    filtered: bool,
) -> Result<FenceResult, FenceError> {
    run_helper_with_deadline(state, action, subnet, filtered, None).await
}

async fn run_helper_with_deadline(
    state: &WorkerState,
    action: &str,
    subnet: &str,
    filtered: bool,
    deadline: Option<tokio::time::Instant>,
) -> Result<FenceResult, FenceError> {
    let mut exits = if filtered {
        exit_env(state).await
    } else {
        FenceExits {
            own: state
                .fence
                .egress_ip
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .unwrap_or_default(),
            ..Default::default()
        }
    };
    if filtered {
        exits.tunnels = tunnel_env(state).await;
    }

    let _guard = match deadline {
        Some(dl) => {
            if tokio::time::Instant::now() >= dl {
                return Err(FenceError::StartWaitTimeout);
            }
            match tokio::time::timeout_at(dl, state.fence.helper_lock.lock()).await {
                Ok(g) => g,
                Err(_) => return Err(FenceError::StartWaitTimeout),
            }
        }
        None => state.fence.helper_lock.lock().await,
    };
    let mut container_id: Option<String> = None;
    let outcome = async {
        for attempt in 0..2 {
            clear_helper(state).await;
            match create_helper(state, action, subnet, filtered, &exits).await {
                Ok(id) => {
                    container_id = Some(id);
                    break;
                }
                Err(FenceError::Docker(DockerError::Api { status: 409, .. })) if attempt == 0 => {
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
        let cid = container_id
            .as_deref()
            .ok_or_else(|| FenceError::Runtime("could not create fence helper".to_owned()))?;
        state
            .docker
            .start_container(cid)
            .await
            .map_err(FenceError::Docker)?;
        let wait_val = state
            .docker
            .wait_container_with_timeout(cid, state.fence.helper_timeout)
            .await
            .map_err(FenceError::Docker)?;
        let status_code = wait_val
            .get("StatusCode")
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        let stdout = state
            .docker
            .container_logs_stdout(cid)
            .await
            .map_err(FenceError::Docker)?;
        if status_code != 0 {
            let stderr = state
                .docker
                .container_logs_stderr(cid)
                .await
                .unwrap_or_default();
            let tail: String = stderr
                .trim()
                .chars()
                .rev()
                .take(300)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            return Err(FenceError::Runtime(format!(
                "the fence helper exited with status {status_code}: {tail}"
            )));
        }
        parse_fence_result(&stdout).map_err(FenceError::Runtime)
    }
    .await;

    if let Some(cid) = container_id.as_deref() {
        let _ = state
            .docker
            .remove_container_and_anonymous_volumes(cid)
            .await;
    }
    outcome
}

fn set_fence_state(
    state: &WorkerState,
    fence_state: &str,
    result: Option<&FenceResult>,
    error: &str,
) {
    let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
    let applied_at = if fence_state == "applied" {
        json!(unix_now())
    } else {
        iso.fence.get("applied_at").cloned().unwrap_or(Value::Null)
    };
    let backend = result
        .map(|r| r.backend.as_str())
        .filter(|b| !b.is_empty())
        .map(|b| json!(b))
        .unwrap_or(Value::Null);
    let err_text = if !error.is_empty() {
        error.to_owned()
    } else {
        result.map(|r| r.error.clone()).unwrap_or_default()
    };
    iso.fence = json!({
        "state": fence_state,
        "backend": backend,
        "error": err_text,
        "applied_at": applied_at,
    });
}

fn off_hint() -> &'static str {
    "Set CASHPILOT_ISOLATION=off on this worker to deploy on Docker's default bridge instead, without the fence (docs/isolation.md)."
}

pub async fn apply_fence(state: &WorkerState) -> Result<FenceResult, FenceError> {
    let net = match ensure_network(state).await {
        Ok(n) => n,
        Err(err) => {
            set_fence_state(state, "failed", None, &err.to_string());
            return Err(match err {
                FenceError::Conflict(m) => FenceError::Conflict(m),
                FenceError::Docker(
                    derr @ (DockerError::Api { .. }
                    | DockerError::NotFound(_)
                    | DockerError::Timeout),
                ) => FenceError::Runtime(format!(
                    "The LAN fence could not be applied on this host: {derr}"
                )),
                other => other,
            });
        }
    };
    let subnet = match network_subnet(&net) {
        Ok(s) => s,
        Err(err) => {
            set_fence_state(state, "failed", None, &err.to_string());
            return Err(match err {
                FenceError::Conflict(m) => FenceError::Conflict(m),
                other => FenceError::Runtime(format!(
                    "The LAN fence could not be applied on this host: {other}"
                )),
            });
        }
    };
    let result = match run_helper(state, "apply", &subnet, true).await {
        Ok(r) => r,
        Err(err) => {
            set_fence_state(state, "failed", None, &err.to_string());
            return Err(match err {
                FenceError::Conflict(m) => FenceError::Conflict(m),
                other => FenceError::Runtime(format!(
                    "The LAN fence could not be applied on this host: {other}"
                )),
            });
        }
    };
    if !result.ok {
        set_fence_state(state, "failed", Some(&result), "");
        return Err(FenceError::Runtime(format!(
            "The LAN fence could not be applied on this host ({}): {}",
            result.backend, result.error
        )));
    }
    if result.changed {
        let _ = writeln!(
            std::io::stderr(),
            "INFO: LAN fence applied ({} backend, {} rules)",
            result.backend,
            result.counters.len()
        );
    }
    set_fence_state(state, "applied", Some(&result), "");
    reattach(state, &net).await;
    Ok(result)
}

pub async fn read_fence(state: &WorkerState) -> Result<Option<FenceResult>, FenceError> {
    read_fence_with_deadline(state, None).await
}

async fn read_fence_with_deadline(
    state: &WorkerState,
    deadline: Option<tokio::time::Instant>,
) -> Result<Option<FenceResult>, FenceError> {
    let Some(net) = managed_network(state).await.map_err(FenceError::Docker)? else {
        return Ok(None);
    };
    check_managed_value(&net)?;
    let subnet = network_subnet(&net)?;
    run_helper_with_deadline(state, "read", &subnet, true, deadline)
        .await
        .map(Some)
}

pub async fn reduce_fence(state: &WorkerState) -> Result<Option<FenceResult>, FenceError> {
    let Some(net) = managed_network(state).await.map_err(FenceError::Docker)? else {
        return Ok(None);
    };
    let subnet = network_subnet(&net)?;
    let result = run_helper(state, "apply", &subnet, false).await?;
    set_fence_state(
        state,
        if result.ok { "reduced" } else { "failed" },
        Some(&result),
        "",
    );
    Ok(Some(result))
}

async fn reattach(state: &WorkerState, net: &Value) -> Vec<String> {
    let net_id = net.get("Id").and_then(Value::as_str).unwrap_or("");
    if net_id.is_empty() {
        return Vec::new();
    }
    let earners = match managed_containers(state).await {
        Ok(list) => list,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not list containers to reattach to {NETWORK_NAME}: {err}"
            );
            return Vec::new();
        }
    };
    let mut moved = Vec::new();
    for c in earners {
        if status_of(&c).eq_ignore_ascii_case("running") {
            continue;
        }
        let old_id = c
            .pointer(&format!(
                "/NetworkSettings/Networks/{NETWORK_NAME}/NetworkID"
            ))
            .and_then(Value::as_str)
            .unwrap_or("");
        if old_id.is_empty() || old_id == net_id {
            continue;
        }
        let cid = id_of(&c);
        let cname = name_of(&c);
        let slug = label(&c, LABEL_SERVICE).unwrap_or("");
        // List responses carry State as a string; inspect to read State.Error reliably.
        let full = match state.docker.inspect_container(cid).await {
            Ok(ins) => ins,
            Err(err) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not inspect {cname} before reattaching to {NETWORK_NAME}: {err}"
                );
                continue;
            }
        };
        let err_str = full
            .pointer("/State/Error")
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Err(err) = state.docker.disconnect_network(net_id, cid, true).await {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not disconnect {cname} from stale {NETWORK_NAME}: {err}"
            );
            continue;
        }
        if let Err(err) = state.docker.connect_network(net_id, cid, &json!({})).await {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not connect {cname} to {NETWORK_NAME}: {err}"
            );
            continue;
        }
        let route_ok = is_tunnel_sidecar(&c)
            || route_check(state, slug, network_mode(&c), false)
                .await
                .is_ok();
        if err_str.contains("network")
            && err_str.contains("not found")
            && !gated_container(state, slug, &c)
            && route_ok
            && let Err(err) = state.docker.start_container(cid).await
        {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Reattached {cname} to {NETWORK_NAME} but could not start it: {err}"
            );
        }
        moved.push(cname);
    }
    moved
}

/// The network a bridge-networked earner joins when `CASHPILOT_CONTAINER_NETWORK` is unset
/// (`app/lan_fence.py:network_for_deploy`).
pub async fn network_for_deploy(state: &WorkerState) -> Result<Option<String>, String> {
    let mode = resolve_mode(state).await.map_err(|exc| {
        format!(
            "{exc} The running container was not touched. {}",
            off_hint()
        )
    })?;
    {
        let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
        iso.mode = Some(mode.to_owned());
    }
    if mode == MODE_UNSUPPORTED && worker_setting(&state.isolation_env) == "on" {
        return Err(format!(
            "CASHPILOT_ISOLATION=on, but {PODMAN_UNSUPPORTED}. The running container was not touched. Set CASHPILOT_ISOLATION=auto or off on this worker to deploy on Podman's default network, without the fence (docs/isolation.md)."
        ));
    }
    if mode != MODE_ON {
        return Ok(None);
    }
    apply_fence(state).await.map_err(|exc| {
        format!(
            "{exc} The running container was not touched. {}",
            off_hint()
        )
    })?;
    {
        let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
        iso.network = Some(NETWORK_NAME.to_owned());
    }
    Ok(Some(NETWORK_NAME.to_owned()))
}

pub fn move_advice(mode: Option<&str>, service: &str, it: &str) -> String {
    let key = match mode {
        Some(MODE_ON) => "reason.fence.move.on",
        Some(MODE_OPERATOR) => "reason.fence.move.operator",
        Some(MODE_LEGACY) => "reason.fence.move.legacy",
        Some(MODE_OFF) => "reason.fence.move.off",
        Some(MODE_UNSUPPORTED) => "reason.fence.move.unsupported",
        _ => "reason.fence.move.no_mode",
    };
    t(key, json!({"service": service, "it": it}))
}

pub fn mode_problem_reason(mode: &str, service: &str) -> Option<HeldReason> {
    if mode == MODE_ON || mode == MODE_OPERATOR {
        return None;
    }
    let advice = move_advice(Some(mode), service, "it");
    Some(HeldReason::coded(
        "reason.fence.mode",
        json!({"mode": mode, "service": service, "advice": advice}),
    ))
}

pub fn mode_problem(mode: &str, service: &str) -> Option<String> {
    mode_problem_reason(mode, service).map(|r| r.text)
}

/// Why a fence-gated container must not start now, or `None` (`app/lan_fence.py:fence_problem`).
pub async fn fence_problem_reason(state: &WorkerState, service: &str) -> Option<HeldReason> {
    fence_problem_reason_with_deadline(state, service, None)
        .await
        .unwrap_or_default()
}

async fn fence_problem_reason_with_deadline(
    state: &WorkerState,
    service: &str,
    deadline: Option<tokio::time::Instant>,
) -> Result<Option<HeldReason>, ()> {
    let mode = match resolve_mode(state).await {
        Ok(m) => m,
        Err(exc) => {
            return Ok(Some(HeldReason::coded(
                "reason.fence.mode_unread",
                json!({"error": exc}),
            )));
        }
    };
    if mode != MODE_ON {
        return Ok(mode_problem_reason(mode, service));
    }
    let result = match read_fence_with_deadline(state, deadline).await {
        Ok(r) => r,
        Err(FenceError::StartWaitTimeout) => return Err(()),
        Err(exc) => {
            return Ok(Some(HeldReason::coded(
                "reason.fence.unread",
                json!({"error": exc.to_string()}),
            )));
        }
    };
    let Some(res) = result else {
        return Ok(Some(HeldReason::coded(
            "reason.fence.network_missing",
            json!({"network": NETWORK_NAME}),
        )));
    };
    if !res.present || !res.matches {
        return Ok(Some(HeldReason::coded(
            "reason.fence.incomplete",
            json!({}),
        )));
    }
    Ok(None)
}

/// Why a fence-gated container must not start now, or `None` (`app/lan_fence.py:fence_problem`).
pub async fn fence_problem(state: &WorkerState, service: &str) -> Option<String> {
    fence_problem_reason(state, service).await.map(|r| r.text)
}

// ---------------------------------------------------------------------------
// Fence-gated holds, spec checks, and guard
// ---------------------------------------------------------------------------

pub fn user_stopped(data_dir: &Path) -> BTreeSet<String> {
    std::fs::read_to_string(data_dir.join(".fence_gated_stopped"))
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn read_failed_disk(data_dir: &Path) -> std::io::Result<BTreeSet<String>> {
    match std::fs::read_to_string(data_dir.join(".fence_gated_failed")) {
        Ok(text) => Ok(text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToOwned::to_owned)
            .collect()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(err) => Err(err),
    }
}

pub fn deploy_failed(state: &WorkerState) -> std::io::Result<BTreeSet<String>> {
    let mut names = read_failed_disk(&state.data_dir)?;
    let mem = state
        .fence
        .failed_unwritten
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (name, failed) in mem.iter() {
        if *failed {
            names.insert(name.clone());
        } else {
            names.remove(name);
        }
    }
    Ok(names)
}

pub fn mark_failed(state: &WorkerState, name: &str, failed: bool) {
    let mut names = match read_failed_disk(&state.data_dir) {
        Ok(n) => n,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read failed-deploy marks for {name}: {err}"
            );
            state
                .fence
                .failed_unwritten
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(name.to_owned(), failed);
            return;
        }
    };
    if names.contains(name) == failed {
        state
            .fence
            .failed_unwritten
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(name);
        return;
    }
    if failed {
        names.insert(name.to_owned());
    } else {
        names.remove(name);
    }
    let body: String = names.iter().map(|n| format!("{n}\n")).collect();
    if let Err(err) = std::fs::write(state.data_dir.join(".fence_gated_failed"), body) {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not write failed-deploy marks for {name}: {err}"
        );
        state
            .fence
            .failed_unwritten
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_owned(), failed);
    } else {
        state
            .fence
            .failed_unwritten
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(name);
    }
}

fn identity_file(data_dir: &Path, name: &str) -> std::path::PathBuf {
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
    data_dir.join(".fence_gated_identity").join(safe)
}

/// Whether the catalog defines how to read this service's node identity (`collector.node_read`).
pub fn reads_identity(state: &WorkerState, slug: &str) -> bool {
    let Some(svc) = state.catalog.get(slug) else {
        return false;
    };
    let Some(spec) = svc.data().pointer("/collector/node_read") else {
        return false;
    };
    let has_cmd = spec
        .get("command")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty() && arr.iter().all(|v| v.as_str().is_some()));
    let has_node = spec.get("node").and_then(Value::as_str).is_some();
    has_cmd && has_node
}

/// Read the node's own identity from inside a running container (`collector.node_read`).
pub async fn read_node_identity(
    state: &WorkerState,
    container: &Value,
    slug: &str,
) -> Option<String> {
    let svc = state.catalog.get(slug)?;
    let spec = svc.data().pointer("/collector/node_read")?;
    let cmd: Vec<String> = spec
        .get("command")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(ToOwned::to_owned)
        .collect();
    let pattern = spec.get("node")?.as_str()?;
    if cmd.is_empty() {
        return None;
    }
    let (code, output) = state.docker.exec_run(id_of(container), &cmd).await.ok()?;
    if code != Some(0) {
        return None;
    }
    let re = Regex::new(pattern).ok()?;
    Some(re.captures(&output)?.get(1)?.as_str().to_owned())
}

fn parse_mismatch_reason(rest: &str) -> HeldReason {
    if let Some(caps) = MISMATCH_TEXT_RE.captures(rest) {
        HeldReason::coded(
            "reason.identity.mismatch",
            json!({"current": &caps["current"], "expected": &caps["expected"]}),
        )
    } else {
        HeldReason::plain(rest)
    }
}

/// Snapshot both the on-disk identity file and any in-memory mismatch hold before a redeploy.
pub fn identity_snapshot(state: &WorkerState, name: &str) -> (Option<String>, Option<HeldReason>) {
    let disk = std::fs::read_to_string(identity_file(&state.data_dir, name)).ok();
    let held = state
        .fence
        .mismatch_held
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(name)
        .cloned();
    (disk, held)
}

/// The identity a replacement still has to match, or `None` (no record or held mismatch).
pub fn pending_identity(state: &WorkerState, name: &str) -> Option<String> {
    let recorded = std::fs::read_to_string(identity_file(&state.data_dir, name)).ok()?;
    let trimmed = recorded.trim();
    if trimmed.is_empty() || trimmed.starts_with("MISMATCH ") {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

pub fn clear_mismatch_held(state: &WorkerState, name: &str) {
    state
        .fence
        .mismatch_held
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(name);
}

pub fn restore_mismatch_held_if_absent(state: &WorkerState, name: &str, held: Option<HeldReason>) {
    if let Some(h) = held {
        state
            .fence
            .mismatch_held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(name.to_owned())
            .or_insert(h);
    }
}

/// Record or clear the expected node identity on disk (and clear in-memory hold unless `MISMATCH `).
pub fn remember_identity(state: &WorkerState, name: &str, identity: Option<&str>) {
    let is_mismatch = identity.is_some_and(|s| s.starts_with("MISMATCH "));
    if !is_mismatch {
        clear_mismatch_held(state, name);
    }
    let path = identity_file(&state.data_dir, name);
    if let Some(val) = identity.filter(|s| !s.is_empty()) {
        if let Some(parent) = path.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not record the identity of {name}: {err}"
            );
            return;
        }
        if let Err(err) = std::fs::write(&path, val) {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not record the identity of {name}: {err}"
            );
        }
    } else if path.exists()
        && let Err(err) = std::fs::remove_file(&path)
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not clear the identity of {name}: {err}"
        );
    }
}

/// Restore the identity record on disk and in-memory hold to a prior snapshot.
pub fn restore_identity(
    state: &WorkerState,
    name: &str,
    snapshot: Option<&str>,
    held: Option<HeldReason>,
) {
    let path = identity_file(&state.data_dir, name);
    match snapshot {
        None => {
            if path.exists()
                && let Err(err) = std::fs::remove_file(&path)
            {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not restore the identity record of {name}: {err}"
                );
            }
        }
        Some(text) => {
            if let Some(parent) = path.parent()
                && let Err(err) = std::fs::create_dir_all(parent)
            {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not restore the identity record of {name}: {err}"
                );
            } else if let Err(err) = std::fs::write(&path, text) {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not restore the identity record of {name}: {err}"
                );
            }
        }
    }
    let mut mem = state
        .fence
        .mismatch_held
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(h) = held {
        mem.insert(name.to_owned(), h);
    } else if let Some(rest) = snapshot
        .map(str::trim)
        .and_then(|s| s.strip_prefix("MISMATCH "))
    {
        mem.insert(name.to_owned(), parse_mismatch_reason(rest));
    } else {
        mem.remove(name);
    }
}

pub async fn identity_problem_reason(state: &WorkerState, container: &Value) -> Option<HeldReason> {
    let cname = name_of(container);
    if let Some(held) = state
        .fence
        .mismatch_held
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&cname)
        .cloned()
    {
        return Some(held);
    }
    let path = identity_file(&state.data_dir, &cname);
    let expected = std::fs::read_to_string(&path).ok()?.trim().to_owned();
    if expected.is_empty() {
        return None;
    }
    if let Some(rest) = expected.strip_prefix("MISMATCH ") {
        return Some(parse_mismatch_reason(rest));
    }
    if !status_of(container).eq_ignore_ascii_case("running") {
        return None;
    }
    let slug = label(container, LABEL_SERVICE).unwrap_or("");
    let current = read_node_identity(state, container, slug).await?;
    if current.eq_ignore_ascii_case(&expected) {
        remember_identity(state, &cname, None);
        return None;
    }
    let reason = HeldReason::coded(
        "reason.identity.mismatch",
        json!({"current": current, "expected": expected}),
    );
    state
        .fence
        .mismatch_held
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(cname.clone(), reason.clone());
    remember_identity(state, &cname, Some(&format!("MISMATCH {}", reason.text)));
    Some(reason)
}

pub async fn identity_problem(state: &WorkerState, container: &Value) -> Option<String> {
    identity_problem_reason(state, container)
        .await
        .map(|r| r.text)
}

fn env_port_range(config: &Value, key: &str) -> Option<(u16, u16)> {
    if key.is_empty() {
        return None;
    }
    for entry in config.get("Env")?.as_array()? {
        let s = entry.as_str()?;
        let Some((k, v)) = s.split_once('=') else {
            continue;
        };
        if k == key {
            let (a, b) = v.trim().split_once(':')?;
            let start: u16 = a.trim().parse().ok()?;
            let end: u16 = b.trim().parse().ok()?;
            if start <= end {
                return Some((start, end));
            }
            return None;
        }
    }
    None
}

/// `orchestrator.gated_spec_problem`: verify the live container shape matches the catalog.
pub fn gated_spec_problem_reason(
    state: &WorkerState,
    container: &Value,
    mode: Option<&str>,
) -> Option<HeldReason> {
    let slug = label(container, LABEL_SERVICE).unwrap_or("");
    let docker_conf = state
        .catalog
        .get(slug)
        .and_then(|s| s.data().get("docker"))
        .cloned()
        .unwrap_or(Value::Null);
    let host = container.get("HostConfig").unwrap_or(&Value::Null);
    let config = container.get("Config").unwrap_or(&Value::Null);
    let net_mode = network_mode(container);

    if net_mode == "host" {
        return Some(HeldReason::coded("reason.spec.host_network", json!({})));
    }
    if host
        .get("Privileged")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Some(HeldReason::coded("reason.spec.privileged", json!({})));
    }
    let norm_cap = |c: &str| {
        let up = c.to_ascii_uppercase();
        up.strip_prefix("CAP_").unwrap_or(&up).to_owned()
    };
    let want_caps: BTreeSet<String> = docker_conf
        .get("cap_add")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(norm_cap)
        .collect();
    let have_caps: BTreeSet<String> = host
        .get("CapAdd")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(norm_cap)
        .collect();
    let extra_caps: Vec<String> = have_caps.difference(&want_caps).cloned().collect();
    if !extra_caps.is_empty() {
        return Some(HeldReason::coded(
            "reason.spec.extra_caps",
            json!({"caps": extra_caps.join(", ")}),
        ));
    }
    let policy = host
        .pointer("/RestartPolicy/Name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("no");
    if policy != "no" {
        return Some(HeldReason::coded(
            "reason.spec.restart_policy",
            json!({"policy": policy}),
        ));
    }
    let mut pinned = BTreeSet::new();
    if let Some(img) = docker_conf
        .get("image")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        pinned.insert(img.to_owned());
    }
    if let Some(by_arch) = docker_conf.get("image_by_arch").and_then(Value::as_object) {
        for v in by_arch.values() {
            if let Some(img) = v.as_str().filter(|s| !s.is_empty()) {
                pinned.insert(img.to_owned());
            }
        }
    }
    // An upgrade must not stop a node that an earlier release deployed: it keeps the image
    // that release pinned until the user redeploys it.
    if let Some(earlier) = docker_conf.get("earlier_images").and_then(Value::as_array) {
        let earlier = earlier.iter().filter_map(Value::as_str);
        pinned.extend(earlier.filter(|s| !s.is_empty()).map(str::to_owned));
    }
    let actual_img = config.get("Image").and_then(Value::as_str).unwrap_or("");
    if !pinned.is_empty() && !pinned.contains(actual_img) {
        if actual_img.is_empty() {
            return Some(HeldReason::coded("reason.spec.unknown_image", json!({})));
        }
        return Some(HeldReason::coded(
            "reason.spec.image",
            json!({"image": actual_img}),
        ));
    }

    if mode == Some(MODE_ON) && net_mode != NETWORK_NAME {
        return Some(HeldReason::coded(
            "reason.spec.not_on_fence",
            json!({"network": NETWORK_NAME}),
        ));
    }
    if mode == Some(MODE_OPERATOR) {
        let op_net = state.container_network.as_deref().unwrap_or("");
        if net_mode != op_net {
            return Some(HeldReason::coded(
                "reason.spec.not_on_operator",
                json!({"network": op_net}),
            ));
        }
    }
    if matches!(mode, Some(MODE_ON | MODE_OPERATOR)) {
        let attached: BTreeSet<String> = container
            .pointer("/NetworkSettings/Networks")
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        if !attached.contains(net_mode) {
            return Some(HeldReason::coded(
                "reason.spec.not_attached",
                json!({"network": net_mode}),
            ));
        }
        let extra_nets: Vec<String> = attached
            .iter()
            .filter(|n| n.as_str() != net_mode)
            .cloned()
            .collect();
        if !extra_nets.is_empty() {
            return Some(HeldReason::coded(
                "reason.spec.also_attached",
                json!({"networks": extra_nets.join(", ")}),
            ));
        }
        let bindings = host.get("PortBindings").and_then(Value::as_object);
        if let Some(ui_port) = docker_conf.pointer("/ui_port/port").and_then(Value::as_u64) {
            let key = format!("{ui_port}/tcp");
            if !bindings.is_some_and(|b| b.contains_key(&key)) {
                return Some(HeldReason::coded(
                    "reason.spec.no_ui_port",
                    json!({"port": ui_port}),
                ));
            }
        }
        if let Some(rng) = docker_conf.get("udp_port_range").and_then(Value::as_object) {
            let env_key = rng.get("env").and_then(Value::as_str).unwrap_or("");
            match env_port_range(config, env_key) {
                None => {
                    let has_udp = bindings.is_some_and(|b| b.keys().any(|k| k.ends_with("/udp")));
                    if !has_udp {
                        return Some(HeldReason::coded("reason.spec.no_udp", json!({})));
                    }
                }
                Some((start, end)) => {
                    let missing: Vec<u16> = (start..=end)
                        .filter(|p| !bindings.is_some_and(|b| b.contains_key(&format!("{p}/udp"))))
                        .collect();
                    if let Some(&first) = missing.first() {
                        return Some(HeldReason::coded(
                            "reason.spec.udp_missing",
                            json!({
                                "port": first,
                                "more": missing.len() - 1,
                                "start": start,
                                "end": end,
                            }),
                        ));
                    }
                }
            }
        }
    }
    None
}

/// `orchestrator.gated_spec_problem`: verify the live container shape matches the catalog.
pub fn gated_spec_problem(
    state: &WorkerState,
    container: &Value,
    mode: Option<&str>,
) -> Option<String> {
    gated_spec_problem_reason(state, container, mode).map(|r| r.text)
}

/// `orchestrator._require_fence`.
pub async fn require_fence(state: &WorkerState, slug: &str) -> Result<(), String> {
    match require_fence_with_deadline(state, slug, None).await {
        Ok(()) => Ok(()),
        Err(StartableError::Refused(msg)) => Err(msg),
        Err(StartableError::TimedOut) => Err(t(
            "err.orchestrator.restart_waits_for_deploy",
            json!({"slug": slug}),
        )),
    }
}

async fn require_fence_with_deadline(
    state: &WorkerState,
    slug: &str,
    deadline: Option<tokio::time::Instant>,
) -> Result<(), StartableError> {
    match fence_problem_reason_with_deadline(state, &service_name(state, slug), deadline).await {
        Ok(Some(problem)) => Err(StartableError::Refused(t(
            "err.orchestrator.not_started",
            json!({"slug": slug, "problem": problem.text}),
        ))),
        Ok(None) => Ok(()),
        Err(()) => Err(StartableError::TimedOut),
    }
}

/// `orchestrator._require_startable`: checks fence, failed marks, container spec, and identity.
pub async fn require_startable(
    state: &WorkerState,
    container: &Value,
    slug: &str,
) -> Result<(), String> {
    match require_startable_with_deadline(state, container, slug, None).await {
        Ok(()) => Ok(()),
        Err(StartableError::Refused(msg)) => Err(msg),
        Err(StartableError::TimedOut) => Err(t(
            "err.orchestrator.restart_waits_for_deploy",
            json!({"slug": slug}),
        )),
    }
}

/// Same as [`require_startable`], bounded by `deadline` across the fence helper wait.
pub async fn require_startable_with_deadline(
    state: &WorkerState,
    container: &Value,
    slug: &str,
    deadline: Option<tokio::time::Instant>,
) -> Result<(), StartableError> {
    require_fence_with_deadline(state, slug, deadline).await?;
    let mode = resolve_mode(state).await.map_err(|exc| {
        StartableError::Refused(t(
            "err.orchestrator.not_started_isolation_mode_could",
            json!({"slug": slug, "exc": exc}),
        ))
    })?;
    let cname = name_of(container);
    let failed = deploy_failed(state).map_err(|_| {
        StartableError::Refused(t("err.orchestrator.failed_marks_unreadable", json!({})))
    })?;
    let problem = if failed.contains(&cname) {
        Some(t("reason.held.failed_deploy", json!({})))
    } else if let Some(p) = gated_spec_problem(state, container, Some(mode)) {
        Some(p)
    } else {
        identity_problem(state, container).await
    };
    if let Some(problem) = problem {
        return Err(StartableError::Refused(t(
            "err.orchestrator.not_started",
            json!({"slug": slug, "problem": problem}),
        )));
    }
    Ok(())
}

/// Whether a container may be started now by a background retry loop (such as
/// `start_failed_starts`): returns `None` when allowed or the reason it is blocked.
pub async fn gated_start_block_reason(
    state: &WorkerState,
    container: &Value,
    slug: &str,
) -> Option<String> {
    if !gated_container(state, slug, container) {
        return None;
    }
    require_startable(state, container, slug).await.err()
}

/// Verify a just-started fence-gated container is running and attached to its fenced network.
pub async fn started_unattached_reason(
    state: &WorkerState,
    container_id: &str,
    mode: Option<&str>,
) -> Option<HeldReason> {
    let expected = match mode {
        Some(MODE_ON) => NETWORK_NAME.to_owned(),
        Some(MODE_OPERATOR) => state.container_network.clone().unwrap_or_default(),
        _ => return None,
    };
    let inspected = match state.docker.inspect_container(container_id).await {
        Ok(c) => c,
        Err(exc) => {
            return Some(HeldReason::coded(
                "reason.held.unread_after_start",
                json!({"error": exc.to_string()}),
            ));
        }
    };
    if let Some(running) = inspected.pointer("/State/Running").and_then(Value::as_bool)
        && !running
    {
        return Some(HeldReason::coded(
            "reason.held.exited_after_start",
            json!({}),
        ));
    }
    let ip = inspected
        .pointer(&format!("/NetworkSettings/Networks/{expected}/IPAddress"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if ip.is_empty() {
        return Some(HeldReason::coded(
            "reason.held.no_address",
            json!({"network": expected}),
        ));
    }
    None
}

/// Verify a just-started fence-gated container is running and attached to its fenced network.
pub async fn started_unattached(
    state: &WorkerState,
    container_id: &str,
    mode: Option<&str>,
) -> Option<String> {
    started_unattached_reason(state, container_id, mode)
        .await
        .map(|r| r.text)
}

async fn guard_stop(
    state: &WorkerState,
    container: &Value,
    reason: &str,
) -> Result<(), DockerError> {
    let cname = name_of(container);
    let cid = id_of(container);
    let slug = label(container, LABEL_SERVICE).unwrap_or("");
    let _ = writeln!(std::io::stderr(), "WARNING: Stopping {cname}: {reason}");
    let now = unix_now();
    {
        let mut stops = state
            .fence
            .guard_stops
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        stops.retain(|_, at| *at >= now - GUARD_STOPS_KEPT_SECS);
        if !cid.is_empty() {
            stops.insert(cid.to_owned(), now);
        }
    }
    let res = state
        .docker
        .stop_container(cid, Some(stop_timeout(state, slug)))
        .await;
    if let Err(ref err) = res
        && !matches!(err, DockerError::NotFound(_))
    {
        let _ = writeln!(std::io::stderr(), "WARNING: Could not stop {cname}: {err}");
    }
    res
}

pub fn guard_stopped_since(state: &WorkerState, container_id: &str, since: f64) -> bool {
    if container_id.is_empty() {
        return false;
    }
    let stops = state
        .fence
        .guard_stops
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    stops.get(container_id).is_some_and(|&at| at >= since)
}

/// Every `GUARD_SECONDS`: hold each fence-gated container to the fence (`app/lan_fence.py:guard`).
pub async fn guard(state: &WorkerState) -> BTreeMap<String, String> {
    let mut held = BTreeMap::new();
    let ping = state.docker.ping().await;
    state.record_ping_result(&ping);
    if ping.is_err() {
        let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
        iso.unfenced.clear();
        iso.clear_guard();
        return held;
    }

    let filters = json!({
        "label": [format!("{MANAGED_LABEL}=true")],
    });
    let list_res = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    let managed = match list_res {
        Ok(items) => items,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: LAN fence could not list managed containers: {err}"
            );
            state.record_listing_result_scoped(
                &Err::<(), DockerError>(err),
                crate::state::ListingOutageScope::Managed,
            );
            let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
            iso.unfenced.clear();
            iso.clear_guard();
            return held;
        }
    };

    // Inspect managed containers that are fence-gated so HostConfig/Config are complete.
    // If Docker cannot describe one gated container, skip only that node (keeping its
    // last held reason and opening an outage of its own for /api/health) and continue
    // checking every other inspectable node. Never judge an unread node as fenced or unfenced.
    let mut unfenced = Vec::new();
    let mut gated = Vec::new();
    let mut skipped_names = BTreeSet::new();
    let mut unread = false;
    for item in &managed {
        let slug = label(item, LABEL_SERVICE).unwrap_or("");
        if !fence_gated(state, slug) {
            continue;
        }
        let cid = id_of(item);
        let full = if cid.is_empty() {
            item.clone()
        } else {
            match state.docker.inspect_container(cid).await {
                Ok(c) => c,
                Err(DockerError::NotFound(_)) => continue,
                Err(err) => {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARNING: Fence guard could not inspect {cid}: {err}"
                    );
                    unread = true;
                    let cname = name_of(item);
                    if !cname.is_empty() {
                        skipped_names.insert(cname);
                    }
                    continue;
                }
            }
        };
        if predates_fence(&full) {
            unfenced.push(json!({
                "name": name_of(&full),
                "slug": slug,
                "service": service_name(state, slug),
            }));
        } else if !is_proxied(&full) {
            gated.push(full);
        }
    }
    state.record_listing_result_scoped(
        &Ok::<(), DockerError>(()),
        crate::state::ListingOutageScope::Managed,
    );
    {
        let mut tracker = state.health.lock().unwrap_or_else(|e| e.into_inner());
        if unread {
            tracker.guard_unread_since.get_or_insert_with(Instant::now);
        } else {
            tracker.guard_unread_since = None;
        }
    }

    let mut preserved_held: BTreeMap<String, (String, Option<Value>)> = BTreeMap::new();
    {
        let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
        iso.unfenced = unfenced;
        for cname in &skipped_names {
            if let Some(entry) = iso.held_entry(cname) {
                preserved_held.insert(cname.clone(), entry);
            }
        }
        if gated.is_empty() {
            let mut guard_map = Map::new();
            let mut wire_map = BTreeMap::new();
            for (cname, (text, wire)) in preserved_held {
                held.insert(cname.clone(), text.clone());
                guard_map.insert(cname.clone(), Value::String(text));
                if let Some(w) = wire {
                    wire_map.insert(cname, w);
                }
            }
            iso.guard = Value::Object(guard_map);
            iso.guard_reasons = wire_map;
            return held;
        }
    }

    let lock_guard = state.gated_lock.try_lock().ok();
    let deploying = lock_guard.is_none();

    let (mode, fence) = match resolve_mode(state).await {
        Ok(m) => {
            let f = fence_problem_reason(state, "this service").await;
            (Some(m), f)
        }
        Err(exc) => (
            None,
            Some(HeldReason::coded(
                "reason.fence.mode_unread",
                json!({"error": exc}),
            )),
        ),
    };

    // Stop both running and restarting containers so Docker cannot keep bringing a held
    // node back up while the fence is missing or its restart policy is wrong.
    let is_active = |c: &Value| {
        let st = status_of(c);
        st.eq_ignore_ascii_case("running") || st.eq_ignore_ascii_case("restarting")
    };

    let mut stopped_now = BTreeSet::new();
    let mut gone_now = BTreeSet::new();
    let mut stop_errors: HashMap<String, String> = HashMap::new();
    if let Some(ref f_reason) = fence
        && matches!(mode, Some(MODE_ON) | None)
    {
        for c in &gated {
            if is_active(c) {
                match guard_stop(state, c, &f_reason.text).await {
                    Ok(()) => {
                        stopped_now.insert(name_of(c));
                    }
                    Err(DockerError::NotFound(_)) => {
                        stopped_now.insert(name_of(c));
                        gone_now.insert(name_of(c));
                    }
                    Err(err) => {
                        stop_errors.insert(name_of(c), err.to_string());
                    }
                }
            }
        }
        if mode == Some(MODE_ON) {
            let _ = apply_fence(state).await;
        }
    }

    let stopped = user_stopped(&state.data_dir);
    let mut unread: Option<HeldReason> = None;
    let failed = match deploy_failed(state) {
        Ok(f) => f,
        Err(_) => {
            unread = Some(HeldReason::coded("reason.held.records_unread", json!({})));
            BTreeSet::new()
        }
    };
    let restoring: BTreeSet<String> = match restore_marks_set(state) {
        Ok(m) => m,
        Err(_) => {
            unread = Some(HeldReason::coded("reason.held.records_unread", json!({})));
            BTreeSet::new()
        }
    };

    let mut held_reasons: BTreeMap<String, HeldReason> = BTreeMap::new();
    for c in &gated {
        let cname = name_of(c);
        if gone_now.contains(&cname) {
            continue;
        }
        let slug = label(c, LABEL_SERVICE).unwrap_or("");
        let running = is_active(c) && !stopped_now.contains(&cname);
        let direct_prob = if state.proxied_only && !is_proxied(c) {
            Some(HeldReason::plain(t(
                "err.route_gate.proxied_only",
                json!({"env": "CASHPILOT_PROXIED_ONLY", "slug": slug}),
            )))
        } else {
            None
        };

        let problem = fence
            .clone()
            .or(direct_prob)
            .or_else(|| {
                failed
                    .contains(&cname)
                    .then(|| HeldReason::coded("reason.held.failed_deploy", json!({})))
            })
            .or_else(|| {
                restoring
                    .contains(slug)
                    .then(|| HeldReason::coded("reason.held.restore_unfinished", json!({})))
            })
            .or_else(|| gated_spec_problem_reason(state, c, mode))
            .or(if deploying {
                None
            } else {
                identity_problem_reason(state, c).await
            });

        if let Some(prob) = problem {
            let stop_err = if let Some(prev_err) = stop_errors.get(&cname) {
                Some(prev_err.clone())
            } else if running {
                match guard_stop(state, c, &prob.text).await {
                    Ok(()) => None,
                    Err(DockerError::NotFound(_)) => continue,
                    Err(e) => Some(e.to_string()),
                }
            } else {
                None
            };
            let final_reason = if let Some(err_str) = stop_err {
                HeldReason::stop_failed(&prob, &err_str)
            } else {
                prob
            };
            held.insert(cname.clone(), final_reason.text.clone());
            held_reasons.insert(cname, final_reason);
        } else if let Some(ref u) = unread
            && !running
        {
            held.insert(cname.clone(), u.text.clone());
            held_reasons.insert(cname, u.clone());
        } else if !deploying
            && matches!(status_of(c), "exited" | "created")
            && !stopped.contains(&cname)
            && !cname.ends_with(REPLACED_SUFFIX)
        {
            let cid = id_of(c);
            match state.docker.start_container(cid).await {
                Ok(()) => {
                    if let Some(prob) = started_unattached_reason(state, cid, mode).await {
                        let stop_err = match guard_stop(state, c, &prob.text).await {
                            Ok(()) => None,
                            Err(DockerError::NotFound(_)) => continue,
                            Err(e) => Some(e.to_string()),
                        };
                        if !prob.text.starts_with(UNREAD_PREFIX) {
                            mark_failed(state, &cname, true);
                        }
                        let final_reason = if let Some(err_str) = stop_err {
                            HeldReason::stop_failed(&prob, &err_str)
                        } else {
                            prob
                        };
                        held.insert(cname.clone(), final_reason.text.clone());
                        held_reasons.insert(cname.clone(), final_reason);
                    } else {
                        let _ = writeln!(
                            std::io::stderr(),
                            "INFO: Started {cname}: the LAN fence is confirmed and it is on its network"
                        );
                    }
                }
                Err(err) => {
                    let _ = writeln!(std::io::stderr(), "WARNING: Could not start {cname}: {err}");
                    let start_reason = HeldReason::coded(
                        "reason.held.start_failed",
                        json!({"error": err.to_string()}),
                    );
                    held.insert(cname.clone(), start_reason.text.clone());
                    held_reasons.insert(cname, start_reason);
                }
            }
        }
    }
    drop(lock_guard);

    let mut guard_map: Map<String, Value> = held_reasons
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.text.clone())))
        .collect();
    let mut wire_map: BTreeMap<String, Value> = held_reasons
        .into_iter()
        .filter_map(|(k, v)| v.wire.map(|w| (k, w)))
        .collect();
    for (cname, (text, wire)) in preserved_held {
        if !guard_map.contains_key(&cname) {
            held.insert(cname.clone(), text.clone());
            guard_map.insert(cname.clone(), Value::String(text));
            if let Some(w) = wire {
                wire_map.insert(cname, w);
            }
        }
    }
    {
        let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
        iso.guard = Value::Object(guard_map);
        iso.guard_reasons = wire_map;
    }
    held
}

async fn needs_reduced(state: &WorkerState, mode: &str) -> Result<bool, DockerError> {
    if mode != MODE_OFF && mode != MODE_OPERATOR {
        return Ok(false);
    }
    let Some(net) = managed_network(state).await? else {
        return Ok(false);
    };
    if mode == MODE_OFF {
        return Ok(true);
    }
    let op = state.container_network.as_deref().unwrap_or("");
    let has_containers = net
        .get("Containers")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    Ok(op != NETWORK_NAME && has_containers)
}

/// Startup and every `RECHECK_SECONDS`: put the fence back if it went, refresh status.
pub async fn reconcile(state: &WorkerState) -> Value {
    let ping = state.docker.ping().await;
    state.record_ping_result(&ping);
    if ping.is_err() {
        {
            let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
            iso.mode = None;
            iso.network = None;
            iso.earners_outside.clear();
            iso.earners_outside_restarting.clear();
            iso.earners_outside_stopped.clear();
        }
        set_fence_state(state, "n/a", None, "");
        return status_json(state);
    }

    match resolve_mode(state).await {
        Ok(mode) => {
            let net_name = match mode {
                MODE_ON => Some(NETWORK_NAME.to_owned()),
                MODE_OPERATOR => state.container_network.clone(),
                _ => None,
            };
            {
                let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
                iso.mode = Some(mode.to_owned());
                iso.network = net_name.clone();
            }
            if mode == MODE_ON {
                let _ = apply_fence(state).await;
            } else if mode == MODE_UNSUPPORTED {
                set_fence_state(
                    state,
                    "unsupported",
                    None,
                    &format!("{PODMAN_UNSUPPORTED}."),
                );
            } else {
                match needs_reduced(state, mode).await {
                    Ok(true) => {
                        if let Err(err) = reduce_fence(state).await {
                            set_fence_state(state, "failed", None, &err.to_string());
                        }
                    }
                    Ok(false) => {
                        set_fence_state(state, "n/a", None, "");
                    }
                    Err(err) => {
                        set_fence_state(state, "failed", None, &err.to_string());
                    }
                }
            }

            match managed_containers(state).await {
                Ok(containers) => {
                    let (running, restarting, stopped) = if mode == MODE_LEGACY {
                        let bridge_only: Vec<Value> = containers
                            .into_iter()
                            .filter(|c| {
                                let nm = network_mode(c);
                                let has_bridge =
                                    c.pointer("/NetworkSettings/Networks/bridge").is_some();
                                matches!(nm, "bridge" | "default") || has_bridge
                            })
                            .collect();
                        classify_outside_earners(&bridge_only, NETWORK_NAME)
                    } else if let Some(ref target) = net_name
                        && matches!(mode, MODE_ON | MODE_OPERATOR)
                    {
                        classify_outside_earners(&containers, target)
                    } else {
                        (Vec::new(), Vec::new(), Vec::new())
                    };
                    let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
                    iso.earners_outside = running;
                    iso.earners_outside_restarting = restarting;
                    iso.earners_outside_stopped = stopped;
                }
                Err(err) => {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARNING: LAN fence could not list managed containers: {err}"
                    );
                    set_fence_state(state, "failed", None, &err.to_string());
                }
            }
        }
        Err(exc) => {
            let _ = writeln!(std::io::stderr(), "WARNING: LAN fence check failed: {exc}");
            set_fence_state(state, "failed", None, &exc);
        }
    }
    status_json(state)
}

/// Turn LAN isolation on (`POST /api/isolation`, `app/lan_fence.py:enable`).
pub async fn enable(state: &WorkerState) -> Result<Value, FenceError> {
    if let Some(ref net) = state.container_network
        && !net.is_empty()
    {
        return Err(FenceError::Conflict(format!(
            "This worker uses CASHPILOT_CONTAINER_NETWORK={net}, so its firewall rules are yours to manage. Remove that setting to let CashPilotClub fence the earners."
        )));
    }
    if worker_setting(&state.isolation_env) == "off" {
        return Err(FenceError::Conflict(
            "This worker has CASHPILOT_ISOLATION=off. Remove that setting and recreate the worker's container: run docker compose up -d, or apply its template. A restart alone keeps the old value. On a worker-only host, name its compose file: docker compose -f docker-compose.worker.yml up -d. Then turn isolation on again."
                .to_owned(),
        ));
    }
    if is_podman(state).await? {
        return Err(FenceError::Conflict(format!("{PODMAN_UNSUPPORTED}.")));
    }
    apply_fence(state).await?;
    remember_on(&state.data_dir, true);
    let containers = managed_containers(state)
        .await
        .map_err(FenceError::Docker)?;
    let (running, restarting, stopped) = classify_outside_earners(&containers, NETWORK_NAME);
    {
        let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
        iso.mode = Some(MODE_ON.to_owned());
        iso.network = Some(NETWORK_NAME.to_owned());
        iso.earners_outside = running;
        iso.earners_outside_restarting = restarting;
        iso.earners_outside_stopped = stopped;
    }
    Ok(status_json(state))
}

pub fn status_json(state: &WorkerState) -> Value {
    state
        .isolation
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .to_json()
}

/// Refresh tunnel exceptions in the LAN fence once a tunnel container is running
/// (`app/lan_fence.py:tunnel_started`). Best-effort: only applies when isolation is on.
pub async fn tunnel_started(state: &WorkerState) {
    let is_on = state
        .isolation
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .mode
        .as_deref()
        == Some(MODE_ON);
    if !is_on {
        return;
    }
    if let Err(err) = apply_fence(state).await {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not refresh the LAN fence for a started tunnel: {err}"
        );
    }
}
