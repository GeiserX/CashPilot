//! Activity sampling on the worker (`app/activity.py` and `app/worker_api.py:1393-1493`).
//!
//! Privacy and lifecycle guarantees matching 3.x:
//! - Off by default until the UI's heartbeat reply says `{"activity": {"enabled": true}}`.
//! - When off: no probe is started, no sample is taken, nothing is sent, nothing is kept.
//! - Probes run with the exact 3.x least-privilege floor (`user: 65534:65534`, `read_only`,
//!   `cap_drop: ["ALL"]`, `no-new-privileges:true`, `privileged: false`, `pids_limit: 32`,
//!   `Memory: 48 MiB`, `Tmpfs: {"/data": "size=64k"}`, `Healthcheck: NONE`,
//!   `LogConfig: json-file 1m`, `Labels: {cashpilot.probe: activity, cashpilot.probe.worker: cid}`).
//! - Probes are removed on every path, swept at startup, on off-cycles, before each round,
//!   and at shutdown. Only containers carrying BOTH `cashpilot.probe=activity` AND the
//!   `cashpilot-activity-probe-` name prefix are ever removed.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::Write,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use cashpilot_worker_runtime::{DockerClient, DockerError};
use chrono::DateTime;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    guards::{id_of, label, name_of},
    procnet::{self, NetContext},
    state::WorkerState,
};

pub const PROBE_LABEL: &str = "cashpilot.probe";
pub const PROBE_KIND: &str = "activity";
pub const PROBE_PREFIX: &str = "cashpilot-activity-probe-";
pub const WORKER_LABEL: &str = "cashpilot.probe.worker";

pub const STOPPED_STATES: &[&str] = &["created", "exited", "dead"];
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
pub const PROBE_SNAPSHOTS: usize = 5;
pub const PROBE_GAP: usize = 2;
pub const MAX_PARALLEL: usize = 4;
pub const ROUND_BUDGET: Duration = Duration::from_secs(200);
pub const WINDOW_SECONDS: i64 = 300;
pub const MAX_SAMPLES: usize = 64;
pub const MAX_DESTINATIONS: usize = 400;
pub const MAX_BYTES: usize = 128 * 1024;
pub const MAX_DELTA_SECONDS: f64 = 2.0 * 300.0;
pub const ACTIVITY_MISSING_REPLIES_OFF: u8 = 3;

const SELF_NAMES: &[&str] = &["cashpilot-ui", "cashpilot-worker"];
const PLAIN_RUNTIMES: &[&str] = &["", "runc", "io.containerd.runc.v2", "crun"];
const PLAIN_BINARIES: &[&str] = &["runc", "crun", "nvidia-container-runtime", "youki"];
const CGROUP_REASONS: &[&str] = &[
    "cgroup_v1",
    "cgroup_missing",
    "sock_diag_refused",
    "kernel_no_cgroup_id",
];

#[derive(Default)]
pub struct ActivityState {
    pub enabled: bool,
    pub pending: Option<Value>,
    pub seq: u64,
    pub setting_seen: bool,
    pub missing_replies: u8,
    pub switches: u64,
    pub prev: HashMap<String, (String, Value, Instant)>,
}

pub struct ActivityRuntime {
    pub state: Mutex<ActivityState>,
    pub round_running: AtomicBool,
    /// Optional test override for the loop sleep interval (production uses 5-min wall-clock boundary).
    pub interval_override: Option<Duration>,
    #[cfg(feature = "fault-injection")]
    pub deadline_override: Option<Instant>,
}

impl Default for ActivityRuntime {
    fn default() -> Self {
        Self {
            state: Mutex::new(ActivityState::default()),
            round_running: AtomicBool::new(false),
            interval_override: None,
            #[cfg(feature = "fault-injection")]
            deadline_override: None,
        }
    }
}

impl ActivityRuntime {
    pub fn reset_counters(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prev
            .clear();
    }

    pub fn is_enabled(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).enabled
    }

    /// Snapshot pending payload (and its seq) to attach to an outbound heartbeat.
    pub fn pending_for_heartbeat(&self) -> (Option<u64>, Option<Value>) {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.enabled
            && let Some(ref payload) = st.pending
        {
            (Some(st.seq), Some(payload.clone()))
        } else {
            (None, None)
        }
    }
}

/// Follow the UI's activity switch and clear a round once stored (`app/worker_api.py:_apply_activity_reply`).
pub fn apply_activity_reply(state: &WorkerState, reply_json: &Value, delivered_seq: Option<u64>) {
    let mut st = state
        .activity
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let setting = reply_json.get("activity").and_then(Value::as_object);
    if setting.is_some() {
        st.setting_seen = true;
        st.missing_replies = 0;
    } else if st.setting_seen {
        st.missing_replies = st.missing_replies.saturating_add(1);
        if st.missing_replies < ACTIVITY_MISSING_REPLIES_OFF {
            return;
        }
    }
    let enabled = setting
        .and_then(|m| m.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !enabled {
        if st.enabled {
            let _ = writeln!(
                std::io::stderr(),
                "INFO: Activity sampling switched off by the UI"
            );
            st.switches = st.switches.wrapping_add(1);
        }
        st.enabled = false;
        st.pending = None;
        st.prev.clear();
        return;
    }
    if !st.enabled {
        let _ = writeln!(
            std::io::stderr(),
            "INFO: Activity sampling switched on by the UI"
        );
        st.switches = st.switches.wrapping_add(1);
        st.prev.clear();
    }
    st.enabled = true;
    let stored = setting
        .and_then(|m| m.get("stored"))
        .and_then(Value::as_bool)
        != Some(false);
    if delivered_seq.is_some() && delivered_seq == Some(st.seq) && stored {
        st.pending = None;
    }
}

pub fn seconds_to_next_window(now_secs: f64) -> Duration {
    let rem = (WINDOW_SECONDS as f64) - (now_secs.rem_euclid(WINDOW_SECONDS as f64)) + 1.0;
    Duration::from_secs_f64(rem.max(0.1))
}

pub fn window_end(now_secs: i64) -> i64 {
    (now_secs.div_euclid(WINDOW_SECONDS)) * WINDOW_SECONDS
}

pub fn worker_tag(client_id: &str) -> String {
    let digest = Sha256::digest(client_id.as_bytes());
    hex::encode(digest)[..8].to_owned()
}

pub fn probe_name(client_id: &str, owner_id: &str) -> String {
    let short: String = owner_id.chars().take(12).collect();
    format!("{PROBE_PREFIX}{}-{short}", worker_tag(client_id))
}

pub fn is_activity_probe_name(name: &str) -> bool {
    name.trim_start_matches('/').starts_with(PROBE_PREFIX)
}

/// Exact 3.x probe container create body (`app/activity.py:probe_kwargs` / `probe_kwargs_host`),
/// invoking this binary's `activity-probe` subcommand instead of Python.
pub fn probe_create_body(image: &str, owner_id: &str, client_id: &str, host_mode: bool) -> Value {
    let mut env = vec![
        format!("PROBE_SNAPSHOTS={PROBE_SNAPSHOTS}"),
        format!("PROBE_GAP={PROBE_GAP}"),
    ];
    if host_mode {
        env.push("PROBE_MODE=cgroup".to_owned());
        env.push(format!("PROBE_CONTAINER={owner_id}"));
    }
    let mut host_config = json!({
        "NetworkMode": if host_mode { "host".to_owned() } else { format!("container:{owner_id}") },
        "ReadonlyRootfs": true,
        "CapDrop": ["ALL"],
        "SecurityOpt": ["no-new-privileges:true"],
        "Privileged": false,
        "PidsLimit": 32,
        "Memory": 48_i64 * 1024 * 1024,
        "Tmpfs": { "/data": "size=64k" },
        "LogConfig": {
            "Type": "json-file",
            "Config": { "max-size": "1m" }
        },
    });
    if host_mode {
        host_config["CgroupnsMode"] = json!("host");
    }
    json!({
        "Image": image,
        "Entrypoint": ["/app/cashpilot-worker", "activity-probe"],
        "Env": env,
        "User": "65534:65534",
        "Healthcheck": { "Test": ["NONE"] },
        "Labels": {
            PROBE_LABEL: PROBE_KIND,
            WORKER_LABEL: client_id,
        },
        "HostConfig": host_config,
    })
}

fn docker_epoch(raw: Option<&Value>) -> Option<f64> {
    match raw? {
        Value::Number(n) => n.as_f64().filter(|&v| v > 946_684_800.0),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.starts_with("0001-") {
                return None;
            }
            DateTime::parse_from_rfc3339(trimmed)
                .ok()
                .map(|dt| dt.timestamp() as f64 + f64::from(dt.timestamp_subsec_nanos()) / 1e9)
        }
        _ => None,
    }
}

fn container_status_str(c: &Value) -> String {
    if let Some(s) = c.pointer("/State/Status").and_then(Value::as_str) {
        return s.to_ascii_lowercase();
    }
    if let Some(s) = c.get("State").and_then(Value::as_str) {
        return s.to_ascii_lowercase();
    }
    String::new()
}

/// Whether `c` is an activity probe this worker is allowed to remove (`app/activity.py:_ours`).
/// Requires BOTH our probe label (`cashpilot.probe=activity`) AND the `cashpilot-activity-probe-`
/// container name prefix so unrelated containers are never removed.
pub fn is_removable_probe(c: &Value, client_id: &str, now_epoch: f64) -> bool {
    if label(c, PROBE_LABEL) != Some(PROBE_KIND) {
        return false;
    }
    let name = name_of(c);
    if !is_activity_probe_name(&name) {
        return false;
    }
    let status = container_status_str(c);
    if let Some(owner_worker) = label(c, WORKER_LABEL) {
        if owner_worker == client_id {
            return true;
        }
        if !STOPPED_STATES.contains(&status.as_str()) {
            return false;
        }
        let stamp = if status == "created" {
            docker_epoch(c.get("Created"))
        } else {
            docker_epoch(c.pointer("/State/FinishedAt")).or_else(|| docker_epoch(c.get("Created")))
        };
        return stamp.is_none() || (now_epoch - stamp.unwrap()) > PROBE_TIMEOUT.as_secs_f64();
    }
    STOPPED_STATES.contains(&status.as_str())
}

async fn remove_probe_by_id(docker: &DockerClient, id: &str, display_name: &str) -> bool {
    match docker.remove_container_and_anonymous_volumes(id).await {
        Ok(()) | Err(DockerError::NotFound(_)) => true,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not remove activity probe {display_name}: {err}"
            );
            false
        }
    }
}

/// Name of the shutdown sweep in the cleanup drain.
pub const PROBE_CLEANUP: &str = "activity probes";

/// Remove this worker's (and stale / legacy 3.x) activity probes (`app/activity.py:sweep`).
pub async fn sweep(docker: &DockerClient, client_id: &str) -> Vec<String> {
    let mut left = Vec::new();
    let filters = json!({ "label": [format!("{PROBE_LABEL}={PROBE_KIND}")] });
    let found = match docker
        .list_containers_with_filters(true, Some(&filters))
        .await
    {
        Ok(list) => list,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not list activity probes: {err}"
            );
            return left;
        }
    };
    let now_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    for item in found {
        let cid = id_of(&item);
        let target = if !cid.is_empty() {
            docker.inspect_container(cid).await.unwrap_or(item)
        } else {
            item
        };
        if !is_removable_probe(&target, client_id, now_epoch) {
            continue;
        }
        let name = name_of(&target);
        let remove_key = if !id_of(&target).is_empty() {
            id_of(&target).to_owned()
        } else {
            name.clone()
        };
        if !remove_probe_by_id(docker, &remove_key, &name).await {
            left.push(name);
        }
    }
    left
}

async fn remove_stale_probe_by_name(docker: &DockerClient, name: &str, client_id: &str) -> bool {
    let Ok(inspected) = docker.inspect_container(name).await else {
        return true;
    };
    if label(&inspected, PROBE_LABEL) != Some(PROBE_KIND)
        || !is_activity_probe_name(&name_of(&inspected))
    {
        return true;
    }
    if let Some(w) = label(&inspected, WORKER_LABEL)
        && w != client_id
    {
        return true;
    }
    let cid = id_of(&inspected);
    let key = if cid.is_empty() { name } else { cid };
    remove_probe_by_id(docker, key, name).await
}

/// `run_probe` outcome when Activity was switched off, or the worker stops, before its start.
const SWITCHED_OFF: &str = "switched_off";

#[allow(clippy::too_many_arguments)]
async fn run_probe(
    docker: &DockerClient,
    image: &str,
    owner_id: &str,
    client_id: &str,
    host_mode: bool,
    leftovers: &Arc<Mutex<Vec<String>>>,
    wanted: &(dyn Fn() -> bool + Send + Sync),
) -> Result<Value, &'static str> {
    let name = probe_name(client_id, owner_id);
    let _ = remove_stale_probe_by_name(docker, &name, client_id).await;
    if !wanted() {
        return Err(SWITCHED_OFF);
    }
    let body = probe_create_body(image, owner_id, client_id, host_mode);
    let cid = match docker.create_container(&name, &body).await {
        Ok(id) => id,
        Err(_) => {
            if !remove_stale_probe_by_name(docker, &name, client_id).await {
                leftovers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(name);
            }
            return Err("run_error");
        }
    };

    let outcome: Result<Value, &'static str> = async {
        // Switched off while it was created: never started, removed below.
        if !wanted() {
            return Err(SWITCHED_OFF);
        }
        docker
            .start_container(&cid)
            .await
            .map_err(|_| "run_error")?;
        let wait = docker
            .wait_container_with_timeout(&cid, PROBE_TIMEOUT)
            .await
            .map_err(|e| {
                let msg = e.to_string().to_ascii_lowercase();
                if msg.contains("timeout") || msg.contains("timed out") {
                    "timeout"
                } else {
                    "wait_error"
                }
            })?;
        if wait.get("StatusCode").and_then(Value::as_i64) != Some(0) {
            return Err("exit_nonzero");
        }
        let stdout = docker
            .container_logs_stdout(&cid)
            .await
            .map_err(|_| "bad_output")?;
        let data: Value = serde_json::from_str(stdout.trim()).map_err(|_| "bad_output")?;
        if !data.is_object()
            || data.get("v").and_then(Value::as_i64) != Some(1)
            || !data.get("summary").is_some_and(Value::is_object)
        {
            return Err("bad_output");
        }
        Ok(data)
    }
    .await;

    if !remove_probe_by_id(docker, &cid, &name).await {
        leftovers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(name);
    }
    outcome
}

pub async fn joinable_runtimes(docker: &DockerClient) -> BTreeSet<String> {
    let mut found: BTreeSet<String> = PLAIN_RUNTIMES.iter().map(|s| (*s).to_owned()).collect();
    let Ok(info) = docker.info().await else {
        return found;
    };
    let Some(runtimes) = info.get("Runtimes").and_then(Value::as_object) else {
        return found;
    };
    for (name, spec) in runtimes {
        let path_str = spec
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(name.as_str());
        let binary = Path::new(path_str)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(path_str);
        let has_hostnet = spec
            .get("runtimeArgs")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|a| a.as_str() == Some("--network=host")));
        if PLAIN_BINARIES.contains(&binary) || (binary == "runsc" && has_hostnet) {
            found.insert(name.clone());
        }
    }
    found
}

fn sample_base(name: &str, members: &[String], mode: &str, status: &str, reason: &str) -> Value {
    json!({
        "container": name,
        "members": members,
        "network_mode": mode,
        "status": status,
        "reason": reason,
        "opens": null,
        "passive_opens": null,
        "attempt_fails": null,
        "resets": null,
        "udp_in": null,
        "udp_out": null,
        "delta_seconds": null,
        "est_max": null,
        "syn_sent_max": null,
        "udp_bound": null,
        "listen_ports": [],
        "remotes_total": null,
        "truncated": false,
        "out": [],
        "in": [],
    })
}

async fn earner_names(state: &Arc<WorkerState>) -> Vec<String> {
    let rows = crate::status::get_status_cached(state).await;
    let mut names = Vec::new();
    for entry in &rows {
        let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
        let status = entry.get("status").and_then(Value::as_str).unwrap_or("");
        if !name.is_empty()
            && status == "running"
            && !SELF_NAMES.contains(&name)
            && !names.iter().any(|n| n == name)
        {
            names.push(name.to_owned());
        }
    }
    names
}

struct PlanGroup {
    owner: Value,
    members: Vec<String>,
    mode: String,
    owner_earner: bool,
    host_mode: bool,
}

async fn plan_groups(
    state: &WorkerState,
    earners: &[String],
    self_id: Option<&str>,
    joinable: &BTreeSet<String>,
) -> (BTreeMap<String, PlanGroup>, Vec<Value>) {
    let mut groups: BTreeMap<String, PlanGroup> = BTreeMap::new();
    let mut fixed = Vec::new();

    for name in earners {
        let Ok(c) = state.docker.inspect_container(name).await else {
            continue;
        };
        if label(&c, PROBE_LABEL).is_some()
            || self_id.is_some_and(|sid| !sid.is_empty() && id_of(&c) == sid)
        {
            continue;
        }
        let mode = c
            .pointer("/HostConfig/NetworkMode")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("bridge")
            .to_owned();
        let runtime = c
            .pointer("/HostConfig/Runtime")
            .and_then(Value::as_str)
            .unwrap_or("");
        if mode == "none" {
            fixed.push(sample_base(
                name,
                std::slice::from_ref(name),
                &mode,
                "no_network",
                "",
            ));
            continue;
        }
        if !joinable.contains(runtime) {
            fixed.push(sample_base(
                name,
                std::slice::from_ref(name),
                &mode,
                "sandboxed",
                "",
            ));
            continue;
        }
        if mode == "host" {
            if state.docker_proxied {
                fixed.push(sample_base(
                    name,
                    std::slice::from_ref(name),
                    &mode,
                    "host_network",
                    "",
                ));
            } else {
                let cid = id_of(&c).to_owned();
                groups.insert(
                    cid,
                    PlanGroup {
                        owner: c,
                        members: vec![name.clone()],
                        mode,
                        owner_earner: true,
                        host_mode: true,
                    },
                );
            }
            continue;
        }
        let mut owner = c.clone();
        if let Some(first_target) = mode.strip_prefix("container:") {
            let mut cur = match state.docker.inspect_container(first_target).await {
                Ok(v) => v,
                Err(_) => {
                    fixed.push(sample_base(
                        name,
                        std::slice::from_ref(name),
                        &mode,
                        "probe_failed",
                        "owner_missing",
                    ));
                    continue;
                }
            };
            let mut chain_ok = false;
            for _ in 0..8 {
                let next_mode = cur
                    .pointer("/HostConfig/NetworkMode")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(next_target) = next_mode.strip_prefix("container:") {
                    match state.docker.inspect_container(next_target).await {
                        Ok(v) => cur = v,
                        Err(_) => {
                            chain_ok = false;
                            break;
                        }
                    }
                } else {
                    chain_ok = true;
                    break;
                }
            }
            if !chain_ok {
                fixed.push(sample_base(
                    name,
                    std::slice::from_ref(name),
                    &mode,
                    "probe_failed",
                    "owner_missing",
                ));
                continue;
            }
            owner = cur;
            let owner_mode = owner
                .pointer("/HostConfig/NetworkMode")
                .and_then(Value::as_str)
                .unwrap_or("");
            if owner_mode == "host" {
                if state.docker_proxied {
                    fixed.push(sample_base(
                        name,
                        std::slice::from_ref(name),
                        &mode,
                        "host_network",
                        "",
                    ));
                } else {
                    let cid = id_of(&c).to_owned();
                    groups.insert(
                        cid,
                        PlanGroup {
                            owner: c,
                            members: vec![name.clone()],
                            mode,
                            owner_earner: true,
                            host_mode: true,
                        },
                    );
                }
                continue;
            }
            let owner_rt = owner
                .pointer("/HostConfig/Runtime")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !joinable.contains(owner_rt) {
                fixed.push(sample_base(
                    name,
                    std::slice::from_ref(name),
                    &mode,
                    "sandboxed",
                    "",
                ));
                continue;
            }
        }
        let owner_id = id_of(&owner).to_owned();
        let owner_name = name_of(&owner);
        let owner_earner = earners.iter().any(|e| e == &owner_name);
        let entry = groups.entry(owner_id.clone()).or_insert_with(|| PlanGroup {
            owner: owner.clone(),
            members: Vec::new(),
            mode: mode.clone(),
            owner_earner,
            host_mode: false,
        });
        entry.members.push(name.clone());
        if owner_id == id_of(&c) {
            entry.mode = mode;
        }
    }
    (groups, fixed)
}

async fn network_info(
    docker: &DockerClient,
    net_id: &str,
    earners: &BTreeSet<String>,
) -> (String, Vec<String>) {
    match docker.inspect_network(net_id).await {
        Ok(attrs) => {
            let driver = attrs
                .get("Driver")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let mut ips = Vec::new();
            if let Some(containers) = attrs.get("Containers").and_then(Value::as_object) {
                for member in containers.values() {
                    let mname = member.get("Name").and_then(Value::as_str).unwrap_or("");
                    if !earners.contains(mname) {
                        continue;
                    }
                    for key in ["IPv4Address", "IPv6Address"] {
                        if let Some(raw) = member
                            .get(key)
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            ips.push(raw.split('/').next().unwrap_or(raw).to_owned());
                        }
                    }
                }
            }
            (driver, ips)
        }
        Err(DockerError::Api { status: 403, .. }) => {
            // Socket proxy refused default bridge inspect; fall back to earner inspects.
            let mut ips = Vec::new();
            for name in earners {
                if let Ok(c) = docker.inspect_container(name).await
                    && let Some(nets) = c
                        .pointer("/NetworkSettings/Networks")
                        .and_then(Value::as_object)
                {
                    for net in nets.values() {
                        if net.get("NetworkID").and_then(Value::as_str) == Some(net_id) {
                            for key in ["IPAddress", "GlobalIPv6Address"] {
                                if let Some(ip) = net
                                    .get(key)
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                {
                                    ips.push(ip.to_owned());
                                }
                            }
                        }
                    }
                }
            }
            (String::new(), ips)
        }
        Err(_) => (String::new(), Vec::new()),
    }
}

type NetCache = Arc<tokio::sync::Mutex<HashMap<String, (String, Vec<String>)>>>;

async fn network_context(
    state: &WorkerState,
    owner: &Value,
    cache: &NetCache,
    earners: &BTreeSet<String>,
) -> NetContext {
    let mut gateways = BTreeSet::new();
    let mut subnets = Vec::new();
    let mut peers = BTreeSet::new();
    if let Some(nets) = owner
        .pointer("/NetworkSettings/Networks")
        .and_then(Value::as_object)
    {
        for net in nets.values() {
            let net_id = net.get("NetworkID").and_then(Value::as_str).unwrap_or("");
            let (driver, earner_ips) = if !net_id.is_empty() {
                let mut guard = cache.lock().await;
                if let Some(existing) = guard.get(net_id) {
                    existing.clone()
                } else {
                    let fetched = network_info(&state.docker, net_id, earners).await;
                    guard.insert(net_id.to_owned(), fetched.clone());
                    fetched
                }
            } else {
                (String::new(), Vec::new())
            };
            peers.extend(earner_ips);
            for (gw_key, ip_key, len_key) in [
                ("Gateway", "IPAddress", "IPPrefixLen"),
                ("IPv6Gateway", "GlobalIPv6Address", "GlobalIPv6PrefixLen"),
            ] {
                if let Some(gw) = net
                    .get(gw_key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    gateways.insert(gw.to_owned());
                }
                if let Some(ip) = net
                    .get(ip_key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    peers.insert(ip.to_owned());
                    if let Some(plen) = net.get(len_key).and_then(Value::as_i64).filter(|&n| n > 0)
                    {
                        subnets.push((format!("{ip}/{plen}"), driver.clone()));
                    }
                }
            }
        }
    }
    let mut dns: Vec<String> = owner
        .pointer("/HostConfig/Dns")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
        .collect();
    if let Ok(Some(configured)) = &state.container_dns {
        dns.extend(configured.iter().cloned());
    }
    NetContext {
        gateways: gateways.into_iter().collect(),
        dns,
        subnets,
        peers: Some(peers.into_iter().collect()),
    }
}

fn host_context(owner: &Value) -> NetContext {
    let dns = owner
        .pointer("/HostConfig/Dns")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
        .collect();
    NetContext {
        gateways: Vec::new(),
        dns,
        subnets: Vec::new(),
        peers: Some(Vec::new()),
    }
}

fn parse_counters(snmp: &Value) -> Option<[i64; 6]> {
    let tcp = snmp.get("tcp")?.as_object()?;
    let udp = snmp.get("udp").and_then(Value::as_object);
    Some([
        tcp.get("ActiveOpens")?.as_i64()?,
        tcp.get("PassiveOpens")?.as_i64()?,
        tcp.get("AttemptFails")?.as_i64()?,
        tcp.get("EstabResets")?.as_i64()?,
        udp.and_then(|u| u.get("InDatagrams"))
            .and_then(Value::as_i64)
            .unwrap_or(-1),
        udp.and_then(|u| u.get("OutDatagrams"))
            .and_then(Value::as_i64)
            .unwrap_or(-1),
    ])
}

fn compute_deltas(
    state: &WorkerState,
    owner_id: &str,
    data: &Value,
    now: Instant,
) -> Map<String, Value> {
    let netns = data
        .get("netns")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let snmp_end = data.get("snmp_end").unwrap_or(&Value::Null);
    let cur = parse_counters(snmp_end);

    let mut out = Map::new();
    for key in [
        "opens",
        "passive_opens",
        "attempt_fails",
        "resets",
        "udp_in",
        "udp_out",
        "delta_seconds",
    ] {
        out.insert(key.to_owned(), Value::Null);
    }

    let mut st = state
        .activity
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let (Some(prev), Some(c), Some(ns)) = (st.prev.get(owner_id), cur, netns) {
        let elapsed = now.saturating_duration_since(prev.2).as_secs_f64();
        if prev.0 == ns
            && elapsed <= MAX_DELTA_SECONDS
            && let Some(old) = parse_counters(&prev.1)
            && (0..4).all(|i| c[i] >= old[i])
        {
            let tcp_keys = ["opens", "passive_opens", "attempt_fails", "resets"];
            for i in 0..4 {
                out.insert(tcp_keys[i].to_owned(), json!(c[i] - old[i]));
            }
            let udp_keys = ["udp_in", "udp_out"];
            for i in 0..2 {
                let ci = c[4 + i];
                let oi = old[4 + i];
                if ci >= 0 && oi >= 0 && ci >= oi {
                    out.insert(udp_keys[i].to_owned(), json!(ci - oi));
                }
            }
            let rounded = (elapsed * 10.0).round() / 10.0;
            out.insert("delta_seconds".to_owned(), json!(rounded));
        }
    }
    if cur.is_some()
        && let Some(ns) = netns
    {
        st.prev
            .insert(owner_id.to_owned(), (ns.to_owned(), snmp_end.clone(), now));
    } else {
        st.prev.remove(owner_id);
    }
    out
}

fn build_sample(
    state: &WorkerState,
    name: &str,
    group: &PlanGroup,
    data: &Value,
    ctx: &NetContext,
    now: Instant,
) -> Value {
    let mut members = group.members.clone();
    members.sort();
    let owner_id = id_of(&group.owner);
    if group.host_mode {
        state
            .activity
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prev
            .remove(owner_id);
        let reason = data.get("reason").and_then(Value::as_str).unwrap_or("");
        if data.get("attribution").and_then(Value::as_str) != Some("cgroup") || !reason.is_empty() {
            let why = if CGROUP_REASONS.contains(&reason) {
                reason
            } else {
                "cgroup_missing"
            };
            return sample_base(name, &members, &group.mode, "host_network", why);
        }
    }
    let mut s = sample_base(name, &members, &group.mode, "ok", "");
    if group.host_mode {
        s["reason"] = json!("host_cgroup");
    } else if let Some(obj) = s.as_object_mut() {
        obj.extend(compute_deltas(state, owner_id, data, now));
    }
    let summary = &data["summary"];
    for key in ["est_max", "syn_sent_max", "udp_bound", "remotes_total"] {
        s[key] = match summary.get(key) {
            Some(v) if v.is_i64() || v.is_u64() => v.clone(),
            _ => Value::Null,
        };
    }
    s["truncated"] = json!(
        summary
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    );
    let listen: Vec<Value> = summary
        .get("listen_ports")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(20)
        .cloned()
        .collect();
    s["listen_ports"] = Value::Array(listen);

    if !group.owner_earner {
        s["reason"] = json!("shared_namespace");
        return s;
    }

    let mut out_rows = Vec::new();
    if let Some(arr) = summary.get("out").and_then(Value::as_array) {
        for item in arr {
            if let Some(a) = item.as_array()
                && a.len() >= 5
            {
                let ip = a[1].as_str().unwrap_or("");
                let port = a[2].as_u64().and_then(|p| u16::try_from(p).ok());
                let cls = procnet::classify(ip, port, Some(ctx));
                out_rows.push(json!([a[0], a[1], a[2], cls, a[3], a[4]]));
            }
        }
    }
    let mut in_rows = Vec::new();
    if let Some(arr) = summary.get("in").and_then(Value::as_array) {
        for item in arr {
            if let Some(a) = item.as_array()
                && a.len() >= 3
            {
                let ip = a[0].as_str().unwrap_or("");
                let cls = procnet::classify(ip, None, Some(ctx));
                in_rows.push(json!([a[0], a[1], cls, a[2]]));
            }
        }
    }
    s["out"] = Value::Array(out_rows);
    s["in"] = Value::Array(in_rows);
    s
}

fn dest_count(samples: &[Value]) -> usize {
    samples
        .iter()
        .map(|s| {
            s.get("out").and_then(Value::as_array).map_or(0, Vec::len)
                + s.get("in").and_then(Value::as_array).map_or(0, Vec::len)
        })
        .sum()
}

/// Enforce payload caps: `MAX_SAMPLES` (64), `MAX_DESTINATIONS` (400), `MAX_BYTES` (128 KiB)
/// (`app/activity.py:fit`).
pub fn fit(mut window: Value) -> Value {
    if let Some(samples) = window.get_mut("samples").and_then(Value::as_array_mut)
        && samples.len() > MAX_SAMPLES
    {
        let dropped = samples.len() - MAX_SAMPLES;
        samples.truncate(MAX_SAMPLES);
        window["samples_dropped"] = json!(dropped);
    }
    let mut cap_out = 40usize;
    let mut cap_in = 20usize;
    while cap_out > 0 {
        let too_many_dests = window
            .get("samples")
            .and_then(Value::as_array)
            .is_some_and(|s| dest_count(s) > MAX_DESTINATIONS);
        let too_large = serde_json::to_string(&window)
            .map(|s| s.len() > MAX_BYTES)
            .unwrap_or(false);
        if !too_many_dests && !too_large {
            break;
        }
        cap_out /= 2;
        cap_in /= 2;
        if let Some(samples) = window.get_mut("samples").and_then(Value::as_array_mut) {
            for s in samples.iter_mut() {
                let out_len = s.get("out").and_then(Value::as_array).map_or(0, Vec::len);
                let in_len = s.get("in").and_then(Value::as_array).map_or(0, Vec::len);
                if out_len > cap_out || in_len > cap_in {
                    s["truncated"] = json!(true);
                    if let Some(arr) = s.get_mut("out").and_then(Value::as_array_mut) {
                        arr.truncate(cap_out);
                    }
                    if let Some(arr) = s.get_mut("in").and_then(Value::as_array_mut) {
                        arr.truncate(cap_in);
                    }
                }
            }
        }
    }
    window
}

async fn resolve_self_container(state: &WorkerState) -> Option<Value> {
    for candidate in [state.hostname.as_str(), "cashpilot-worker"] {
        if candidate.is_empty() {
            continue;
        }
        if let Ok(c) = state.docker.inspect_container(candidate).await {
            return Some(c);
        }
    }
    None
}

/// Run one sampling round (`app/activity.py:run_round`). Returns `None` if a round is already running.
pub async fn run_round(state: &Arc<WorkerState>, now_secs: i64) -> Option<Value> {
    if state
        .activity
        .round_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return None;
    }
    struct Reset<'a>(&'a AtomicBool);
    impl Drop for Reset<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let _guard = Reset(&state.activity.round_running);

    let leftovers = Arc::new(Mutex::new(sweep(&state.docker, &state.client_id).await));
    let mut window = json!({
        "v": 1,
        "window_end": window_end(now_secs),
        "worker_status": "ok",
        "leftover_probes": [],
        "samples": [],
    });

    let me = resolve_self_container(state).await;
    let self_id = me
        .as_ref()
        .map(id_of)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let image = me
        .as_ref()
        .and_then(|c| c.get("Image").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let image = match image {
        Some(img) => Some(img),
        None => crate::lan_fence::helper_image(state, false).await,
    };
    let Some(image) = image else {
        window["worker_status"] = json!("no_image");
        window["leftover_probes"] =
            json!(leftovers.lock().unwrap_or_else(|e| e.into_inner()).clone());
        return Some(window);
    };

    let earners = earner_names(state).await;
    let earner_set: BTreeSet<String> = earners.iter().cloned().collect();
    let joinable = joinable_runtimes(&state.docker).await;
    let (groups, mut samples) = plan_groups(state, &earners, self_id.as_deref(), &joinable).await;
    let active_owners: BTreeSet<String> = groups.keys().cloned().collect();

    let deadline = Instant::now() + ROUND_BUDGET;
    #[cfg(feature = "fault-injection")]
    let deadline = state.activity.deadline_override.unwrap_or(deadline);
    let net_cache = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
    let sem = Arc::new(tokio::sync::Semaphore::new(MAX_PARALLEL));
    let mut set = tokio::task::JoinSet::new();

    for (owner_id, group) in groups {
        let state = state.clone();
        let image = image.clone();
        let leftovers = leftovers.clone();
        let net_cache = net_cache.clone();
        let earner_set = earner_set.clone();
        let sem = sem.clone();
        set.spawn(async move {
            let _permit = sem.acquire_owned().await.ok();
            let raw_name = name_of(&group.owner);
            let name = if raw_name.is_empty() {
                owner_id.chars().take(12).collect()
            } else {
                raw_name
            };
            let mut members = group.members.clone();
            members.sort();
            let wanted = || !state.is_shutting_down() && state.activity.is_enabled();
            if Instant::now() > deadline || !wanted() {
                return sample_base(&name, &members, &group.mode, "skipped_budget", "");
            }
            match run_probe(
                &state.docker,
                &image,
                &owner_id,
                &state.client_id,
                group.host_mode,
                &leftovers,
                &wanted,
            )
            .await
            {
                Err(SWITCHED_OFF) => {
                    sample_base(&name, &members, &group.mode, "skipped_budget", "")
                }
                Err(reason) => {
                    state
                        .activity
                        .state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .prev
                        .remove(&owner_id);
                    sample_base(&name, &members, &group.mode, "probe_failed", reason)
                }
                Ok(data) => {
                    let ctx = if group.host_mode {
                        host_context(&group.owner)
                    } else {
                        network_context(&state, &group.owner, &net_cache, &earner_set).await
                    };
                    build_sample(&state, &name, &group, &data, &ctx, Instant::now())
                }
            }
        });
    }

    while let Some(res) = set.join_next().await {
        if let Ok(sample) = res {
            samples.push(sample);
        }
    }

    // Forget namespaces that are gone so counter state holds one window at most.
    {
        let mut st = state
            .activity
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        st.prev.retain(|k, _| active_owners.contains(k));
    }

    samples.sort_by(|a, b| {
        let ca = a.get("container").and_then(Value::as_str).unwrap_or("");
        let cb = b.get("container").and_then(Value::as_str).unwrap_or("");
        ca.cmp(cb)
    });
    window["samples"] = Value::Array(samples);
    window["leftover_probes"] = json!(leftovers.lock().unwrap_or_else(|e| e.into_inner()).clone());
    Some(fit(window))
}

/// One activity cycle (`app/worker_api.py:_activity_cycle`).
pub async fn activity_cycle(state: &Arc<WorkerState>) {
    if state.docker.ping().await.is_err() {
        return;
    }
    let (enabled, switches_before) = {
        let st = state
            .activity
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (st.enabled, st.switches)
    };
    if !enabled {
        let _ = sweep(&state.docker, &state.client_id).await;
        return;
    }
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let result = run_round(state, now_secs).await;
    let mut st = state
        .activity
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !st.enabled || st.switches != switches_before {
        // Switched off while the round ran (even if on again by now).
        st.prev.clear();
        return;
    }
    if let Some(window) = result {
        st.seq = st.seq.wrapping_add(1);
        st.pending = Some(window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn break_a3_pending_not_sent_when_activity_disabled() {
        let rt = ActivityRuntime::default();
        {
            let mut st = rt.state.lock().unwrap();
            st.enabled = false;
            st.seq = 7;
            st.pending = Some(json!({"v": 1, "samples": []}));
        }
        assert_eq!(
            rt.pending_for_heartbeat(),
            (None, None),
            "Break A3: waiting round must never be returned while Activity is off"
        );
    }

    #[test]
    fn break_a19_counters_cleared_on_switch_on() {
        let docker = cashpilot_worker_runtime::DockerClient::new(
            cashpilot_worker_runtime::DockerEndpoint::parse("http://127.0.0.1:9").unwrap(),
        );
        let auth = crate::WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: String::new(),
            worker_url: String::new(),
        };
        let state = crate::state::WorkerState::new(auth, docker);
        {
            let mut st = state.activity.state.lock().unwrap();
            st.enabled = false;
            st.prev.insert(
                "owner-1".into(),
                (
                    "net:[1]".into(),
                    json!({"tcp": {"ActiveOpens": 5}}),
                    Instant::now(),
                ),
            );
        }
        apply_activity_reply(&state, &json!({"activity": {"enabled": true}}), None);
        let st = state.activity.state.lock().unwrap();
        assert!(st.enabled);
        assert!(
            st.prev.is_empty(),
            "Break A19: counters must be cleared on switch-on"
        );
    }

    #[test]
    fn host_context_keeps_dns_but_no_bridge_routes_or_peers() {
        let owner = json!({"HostConfig":{"Dns":["192.168.1.1"]},"NetworkSettings":{"Networks":{"bridge":{"Gateway":"172.17.0.1"}}}});
        let context = host_context(&owner);
        assert_eq!(context.dns, ["192.168.1.1"]);
        assert_eq!(context.peers, Some(Vec::new()));
        assert!(context.gateways.is_empty() && context.subnets.is_empty());
    }

    #[test]
    fn counter_gaps_and_missing_snmp_start_a_fresh_baseline() {
        let docker = DockerClient::new(
            cashpilot_worker_runtime::DockerEndpoint::parse("http://127.0.0.1:9").unwrap(),
        );
        let auth = crate::WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: String::new(),
            worker_url: String::new(),
        };
        let state = WorkerState::new(auth, docker);
        let start = Instant::now();
        let sample = |secs, opens, fails| {
            let data = json!({"netns":"net:[1]","snmp_end":{
                "tcp":{"ActiveOpens":opens,"PassiveOpens":0,"AttemptFails":fails,"EstabResets":0},
                "udp":{"InDatagrams":2,"OutDatagrams":5}
            }});
            compute_deltas(&state, "box", &data, start + Duration::from_secs(secs))
        };
        assert!(sample(0, 100, 2)["opens"].is_null());
        let next = sample(300, 160, 5);
        assert_eq!(next["opens"], 60);
        assert_eq!(next["attempt_fails"], 3);
        assert_eq!(next["udp_in"], 0);
        assert_eq!(next["delta_seconds"], 300.0);
        let stale = sample(1200, 5000, 5);
        assert!(stale["opens"].is_null() && stale["delta_seconds"].is_null());
        assert_eq!(sample(1500, 5010, 5)["opens"], 10);
        let missing = compute_deltas(
            &state,
            "box",
            &json!({"netns":"net:[1]"}),
            start + Duration::from_secs(1800),
        );
        assert!(missing["opens"].is_null());
        assert!(sample(2100, 5020, 5)["opens"].is_null());
        assert!(sample(2400, 50, 5)["opens"].is_null());
        assert_eq!(sample(2700, 70, 5)["opens"], 20);
    }
}
