//! Activity probe planning, payload validation, delta accounting, alerts, spikes, and runner.
//!
//! Ported line-for-line from Go `internal/activity/{activity.go, payload.go, round.go, docker.go}`.

use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_app::i18n;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// Byte-for-byte copy of CashPilot's `app/procnet.py` (`internal/activity/docker.go:24-25`).
pub const PROCNET_SCRIPT: &str = include_str!("../../../../app/procnet.py");

/// Helper container image pinned by multi-arch digest. The same tag as Go
/// (`internal/activity/docker.go:29`), aligned to the repo-wide pin that
/// `tests/test_image_pins.py` keeps consistent across the Dockerfiles.
pub const HELPER_IMAGE: &str =
    "python:3.15-alpine@sha256:13776e2caf0d34b5e76aedb7cec8682d4912b694e2cfda15ec7391124c1d211b";

pub const WINDOW_SECONDS: i64 = 300;
pub const PROBE_SNAPSHOTS: i32 = 5;
pub const PROBE_GAP: i32 = 2;
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_PARALLEL: usize = 4;
pub const ROUND_BUDGET: Duration = Duration::from_secs(200);
pub const ROUND_TIMEOUT: Duration = Duration::from_secs(270);
pub const MAX_DELTA_SECONDS: f64 = 2.0 * 300.0;

pub const PROBE_LABEL: &str = "cashpilot.probe";
pub const PROBE_KIND: &str = "activity";
pub const WORKER_LABEL: &str = "cashpilot.probe.worker";
pub const PROBE_PREFIX: &str = "cashpilot-activity-probe-";

pub const MAX_OUT: usize = 40;
pub const MAX_IN: usize = 20;
pub const MAX_DESTINATIONS: usize = 400;
pub const MAX_SAMPLES: usize = 64;

pub const MAIL_COOLDOWN_HOURS: i64 = 24;
pub const LAN_COOLDOWN_HOURS: i64 = 6;
pub const SPIKE_COOLDOWN_HOURS: i64 = 12;
pub const SPIKE_MIN_HOURS: usize = 72;
pub const SPIKE_RATIO: f64 = 10.0;
pub const SPIKE_BYTES_FLOOR: f64 = (1u64 << 30) as f64;
pub const SPIKE_OPENS_FLOOR: f64 = 2000.0;

pub const PLAIN_RUNTIMES: &[&str] = &["", "runc", "io.containerd.runc.v2", "crun"];
pub const PLAIN_BINARIES: &[&str] = &["runc", "crun", "nvidia-container-runtime", "youki"];

pub const CLASSES: &[&str] = &[
    "infra",
    "metadata",
    "docker_host",
    "peer",
    "docker_peer",
    "lan",
    "tailnet",
    "link_local",
    "multicast",
    "public",
];

pub const LAN_ALERT_CLASSES: &[&str] = &[
    "lan",
    "tailnet",
    "docker_host",
    "docker_peer",
    "metadata",
    "link_local",
];

pub const MAIL_PORTS: &[i32] = &[25, 465, 587, 2525];

const VALID_STATES: &[&str] = &["est", "syn_sent", "syn_recv", "closed", "other"];

pub fn is_known_cgroup_reason(reason: &str) -> bool {
    matches!(
        reason,
        "cgroup_v1" | "cgroup_missing" | "sock_diag_refused" | "kernel_no_cgroup_id"
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkAttachment {
    pub id: String,
    pub gateway: String,
    pub ip_address: String,
    pub ip_prefix_len: i32,
    pub ipv6_gateway: String,
    pub global_ipv6: String,
    pub ipv6_prefix_len: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InspectedContainer {
    pub id: String,
    pub name: String,
    pub labels: BTreeMap<String, String>,
    pub network_mode: String,
    pub runtime: String,
    pub dns: Vec<String>,
    pub networks: Vec<NetworkAttachment>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkInfo {
    pub driver: String,
    pub earner_ips: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeSpec {
    pub path: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Group {
    pub owner: InspectedContainer,
    pub members: Vec<String>,
    pub mode: String,
    pub kind: String,
    pub owner_earner: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dest {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proto: String,
    pub ip: String,
    pub port: i32,
    pub class: String,
    pub seen: i32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub states: BTreeMap<String, i32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub container: String,
    pub members: Vec<String>,
    pub network_mode: String,
    pub status: String,
    pub reason: String,
    pub opens: Option<i64>,
    pub passive_opens: Option<i64>,
    pub attempt_fails: Option<i64>,
    pub resets: Option<i64>,
    pub udp_in: Option<i64>,
    pub udp_out: Option<i64>,
    pub delta_seconds: Option<f64>,
    pub est_max: Option<i64>,
    pub syn_sent_max: Option<i64>,
    pub udp_bound: Option<i64>,
    pub listen_ports: Vec<i32>,
    pub remotes_total: Option<i64>,
    pub truncated: bool,
    pub out: Vec<Dest>,
    #[serde(rename = "in")]
    pub inbound: Vec<Dest>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub window_end: i64,
    pub worker_status: String,
    pub leftover_probes: Vec<String>,
    pub samples: Vec<Sample>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkContext {
    pub gateways: Vec<String>,
    pub dns: Vec<String>,
    pub subnets: Vec<[String; 2]>,
    pub peers: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbeSpec {
    pub name: String,
    pub owner_id: String,
    pub kind: String,
    pub worker: String,
    pub context: NetworkContext,
}

/// Hardened container spec for an activity probe helper (`internal/activity/docker.go:57-95`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeContainerConfig {
    pub image: String,
    pub entrypoint: Vec<String>,
    pub env: Vec<String>,
    pub user: String,
    pub labels: BTreeMap<String, String>,
    pub healthcheck_none: bool,
    pub network_mode: String,
    pub cgroupns_mode: String,
    pub cap_drop: Vec<String>,
    pub security_opt: Vec<String>,
    pub privileged: bool,
    pub readonly_rootfs: bool,
    pub tmpfs: BTreeMap<String, String>,
    pub pids_limit: i64,
    pub memory_bytes: i64,
    pub log_driver: String,
    pub log_max_size: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbeRef {
    pub id: String,
    pub name: String,
    pub labels: BTreeMap<String, String>,
    pub state: String,
    pub since: Option<SystemTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeError {
    pub reason: String,
}

impl ProbeError {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbeResult {
    pub netns: String,
    pub counters: Option<[i64; 6]>,
    pub est_max: Option<i64>,
    pub syn_sent_max: Option<i64>,
    pub udp_bound: Option<i64>,
    pub remotes: Option<i64>,
    pub truncated: bool,
    pub listen_ports: Vec<i32>,
    pub out: Vec<Dest>,
    pub inbound: Vec<Dest>,
    pub attribution: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Finding {
    pub kind: String,
    pub container: String,
    pub detail: String,
    pub message: String,
}

impl Finding {
    pub fn subject(&self) -> String {
        format!("{}:{}", self.container, self.detail)
    }
}

pub fn base_sample(
    name: &str,
    members: &[String],
    mode: &str,
    status: &str,
    reason: &str,
) -> Sample {
    let mut m = members.to_vec();
    m.sort();
    Sample {
        container: name.to_owned(),
        members: m,
        network_mode: mode.to_owned(),
        status: status.to_owned(),
        reason: reason.to_owned(),
        ..Sample::default()
    }
}

/// Start of the 5-minute window containing `now_unix` (`internal/activity/activity.go:145-147`).
pub fn window_end(now_unix: i64) -> i64 {
    now_unix / WINDOW_SECONDS * WINDOW_SECONDS
}

/// Runtimes whose containers keep their sockets in the kernel's network namespace
/// (`internal/activity/activity.go:152-179`).
pub fn joinable_runtimes(runtimes: &BTreeMap<String, RuntimeSpec>) -> BTreeSet<String> {
    let mut found: BTreeSet<String> = PLAIN_RUNTIMES.iter().map(|s| (*s).to_owned()).collect();
    for (name, spec) in runtimes {
        let path = if spec.path.is_empty() {
            name.as_str()
        } else {
            spec.path.as_str()
        };
        let binary = path.rsplit('/').next().unwrap_or(path);
        let hostnet = spec.args.iter().any(|a| a == "--network=host");
        if PLAIN_BINARIES.contains(&binary) || (binary == "runsc" && hostnet) {
            found.insert(name.clone());
        }
    }
    found
}

/// Group running earners by the network namespace they live in, returning groups to probe
/// and fixed samples for earners that cannot be probed (`internal/activity/activity.go:192-257`).
pub fn plan<F>(
    earners: &[InspectedContainer],
    mut lookup: F,
    joinable: &BTreeSet<String>,
) -> (BTreeMap<String, Group>, Vec<Sample>)
where
    F: FnMut(&str) -> Option<InspectedContainer>,
{
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    let mut fixed: Vec<Sample> = Vec::new();
    let names: BTreeSet<&str> = earners.iter().map(|c| c.name.as_str()).collect();

    for c in earners {
        if c.labels.contains_key(PROBE_LABEL) {
            continue;
        }
        let mode = if c.network_mode.is_empty() || c.network_mode == "default" {
            "bridge"
        } else {
            c.network_mode.as_str()
        };
        if mode == "none" {
            fixed.push(base_sample(
                &c.name,
                std::slice::from_ref(&c.name),
                mode,
                "no_network",
                "",
            ));
            continue;
        }
        if !joinable.contains(&c.runtime) {
            fixed.push(base_sample(
                &c.name,
                std::slice::from_ref(&c.name),
                mode,
                "sandboxed",
                "",
            ));
            continue;
        }
        if mode == "host" {
            groups.insert(
                c.id.clone(),
                Group {
                    owner: c.clone(),
                    members: vec![c.name.clone()],
                    mode: mode.to_owned(),
                    kind: "cgroup".to_owned(),
                    owner_earner: true,
                },
            );
            continue;
        }
        let mut owner = c.clone();
        if let Some(target) = mode.strip_prefix("container:") {
            let mut found = lookup(target);
            let mut hops = 0;
            while let Some(ref cur) = found {
                let Some(next) = cur.network_mode.strip_prefix("container:") else {
                    break;
                };
                if hops >= 8 {
                    found = None;
                    break;
                }
                hops += 1;
                found = lookup(next);
            }
            let Some(resolved) = found else {
                fixed.push(base_sample(
                    &c.name,
                    std::slice::from_ref(&c.name),
                    mode,
                    "probe_failed",
                    "owner_missing",
                ));
                continue;
            };
            owner = resolved;
            if owner.network_mode == "host" {
                groups.insert(
                    c.id.clone(),
                    Group {
                        owner: c.clone(),
                        members: vec![c.name.clone()],
                        mode: mode.to_owned(),
                        kind: "cgroup".to_owned(),
                        owner_earner: true,
                    },
                );
                continue;
            }
            if !joinable.contains(&owner.runtime) {
                fixed.push(base_sample(
                    &c.name,
                    std::slice::from_ref(&c.name),
                    mode,
                    "sandboxed",
                    "",
                ));
                continue;
            }
        }
        let owner_is_earner = names.contains(owner.name.as_str());
        let g = groups.entry(owner.id.clone()).or_insert_with(|| Group {
            owner: owner.clone(),
            members: Vec::new(),
            mode: mode.to_owned(),
            kind: "netns".to_owned(),
            owner_earner: owner_is_earner,
        });
        g.members.push(c.name.clone());
        if owner.id == c.id {
            g.mode = mode.to_owned();
        }
    }

    (groups, fixed)
}

/// Build the network context for a namespace owner (`internal/activity/activity.go:271-304`).
pub fn build_context<F>(
    owner: &InspectedContainer,
    kind: &str,
    networks: &mut HashMap<String, NetworkInfo>,
    mut inspect: F,
) -> NetworkContext
where
    F: FnMut(&str) -> NetworkInfo,
{
    let mut ctx = NetworkContext {
        gateways: Vec::new(),
        dns: owner.dns.clone(),
        subnets: Vec::new(),
        peers: Vec::new(),
    };
    if kind == "cgroup" {
        return ctx;
    }
    let mut gateways: BTreeSet<String> = BTreeSet::new();
    let mut peers: BTreeSet<String> = BTreeSet::new();
    for n in &owner.networks {
        let info = if !n.id.is_empty() {
            networks
                .entry(n.id.clone())
                .or_insert_with(|| inspect(&n.id))
                .clone()
        } else {
            NetworkInfo::default()
        };
        for ip in &info.earner_ips {
            peers.insert(ip.clone());
        }
        for (gw, ip, plen) in [
            (&n.gateway, &n.ip_address, n.ip_prefix_len),
            (&n.ipv6_gateway, &n.global_ipv6, n.ipv6_prefix_len),
        ] {
            if !gw.is_empty() {
                gateways.insert(gw.clone());
            }
            if !ip.is_empty() {
                peers.insert(ip.clone());
            }
            if !ip.is_empty() && plen > 0 {
                ctx.subnets
                    .push([format!("{ip}/{plen}"), info.driver.clone()]);
            }
        }
    }
    ctx.gateways = gateways.into_iter().collect();
    ctx.peers = peers.into_iter().collect();
    ctx
}

/// Helper container name per app and earner (`internal/activity/docker.go:42-49`).
pub fn probe_name(worker: &str, owner_id: &str) -> String {
    let sum = Sha256::digest(worker.as_bytes());
    let o = &owner_id[..owner_id.len().min(12)];
    format!("{PROBE_PREFIX}{}-{o}", hex::encode(&sum[..4]))
}

/// Build the hardened helper container config (`internal/activity/docker.go:57-95`).
pub fn probe_config(spec: &ProbeSpec) -> Result<ProbeContainerConfig, String> {
    let ctx_json = serde_json::to_string(&spec.context).map_err(|e| e.to_string())?;
    let mut env = vec![
        format!("PROBE_SNAPSHOTS={PROBE_SNAPSHOTS}"),
        format!("PROBE_GAP={PROBE_GAP}"),
        format!("PROBE_CTX={ctx_json}"),
    ];
    let mut network_mode = format!("container:{}", spec.owner_id);
    let mut cgroupns_mode = String::new();
    if spec.kind == "cgroup" {
        env.push("PROBE_MODE=cgroup".to_owned());
        env.push(format!("PROBE_CONTAINER={}", spec.owner_id));
        network_mode = "host".to_owned();
        cgroupns_mode = "host".to_owned();
    }
    let mut labels = BTreeMap::new();
    labels.insert(PROBE_LABEL.to_owned(), PROBE_KIND.to_owned());
    labels.insert(WORKER_LABEL.to_owned(), spec.worker.clone());
    // Only the two probe labels, as Go sets them: with the managed labels every pass that
    // lists CashPilot's own containers would take a running helper for an earner.
    let mut tmpfs = BTreeMap::new();
    tmpfs.insert("/data".to_owned(), "size=64k".to_owned());

    Ok(ProbeContainerConfig {
        image: HELPER_IMAGE.to_owned(),
        entrypoint: vec![
            "python".to_owned(),
            "-c".to_owned(),
            PROCNET_SCRIPT.to_owned(),
        ],
        env,
        user: "65534:65534".to_owned(),
        labels,
        healthcheck_none: true,
        network_mode,
        cgroupns_mode,
        cap_drop: vec!["ALL".to_owned()],
        security_opt: vec!["no-new-privileges:true".to_owned()],
        privileged: false,
        readonly_rootfs: true,
        tmpfs,
        pids_limit: 32,
        memory_bytes: 48 << 20,
        log_driver: "json-file".to_owned(),
        log_max_size: "1m".to_owned(),
    })
}

/// Whether a sweep should remove this probe helper (`internal/activity/docker.go:116-132`).
pub fn should_sweep(p: &ProbeRef, worker: &str, now: SystemTime) -> bool {
    if p.labels.get(PROBE_LABEL).map(String::as_str) != Some(PROBE_KIND) {
        return false;
    }
    if let Some(owner) = p.labels.get(WORKER_LABEL) {
        if owner == worker {
            return true;
        }
        if !matches!(p.state.as_str(), "exited" | "dead" | "created") {
            return false;
        }
        // Without an age its owner can still be about to read the log.
        let age = p.since.and_then(|since| now.duration_since(since).ok());
        return age.is_some_and(|age| age > PROBE_TIMEOUT);
    }
    !matches!(p.state.as_str(), "running" | "restarting")
}

/// Normalize an IP address, folding IPv4-mapped IPv6 to IPv4, or `""`
/// (`internal/activity/payload.go:177-183`).
pub fn normal_ip(s: &str) -> String {
    let Ok(addr) = s.parse::<IpAddr>() else {
        return String::new();
    };
    match addr {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                v4.to_string()
            } else {
                v6.to_string()
            }
        }
    }
}

#[derive(Deserialize)]
struct ProbeJson {
    v: i64,
    #[serde(default)]
    netns: Option<String>,
    #[serde(default)]
    snmp_end: Option<Value>,
    summary: Option<SummaryJson>,
    #[serde(default)]
    classified: bool,
    #[serde(default)]
    attribution: String,
    #[serde(default)]
    reason: String,
}

#[derive(Deserialize)]
struct SummaryJson {
    #[serde(default)]
    est_max: Option<i64>,
    #[serde(default)]
    syn_sent_max: Option<i64>,
    #[serde(default)]
    udp_bound: Option<i64>,
    #[serde(default)]
    listen_ports: Vec<Value>,
    #[serde(default)]
    remotes_total: Option<i64>,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    out: Vec<Value>,
    #[serde(default, rename = "in")]
    inbound: Vec<Value>,
}

#[derive(Deserialize)]
struct SnmpEndJson {
    #[serde(default)]
    tcp: Option<HashMap<String, Option<i64>>>,
    #[serde(default)]
    udp: Option<HashMap<String, Option<i64>>>,
}

/// Validate and parse helper JSON output (`internal/activity/payload.go:83-134`).
pub fn parse_probe(raw: &[u8]) -> Result<ProbeResult, &'static str> {
    let p: ProbeJson = serde_json::from_slice(raw).map_err(|_| "bad_output")?;
    let summary = p.summary.ok_or("bad_output")?;
    if p.v != 1 || !p.classified {
        return Err("bad_output");
    }

    let mut r = ProbeResult {
        attribution: clip(&p.attribution, 16),
        reason: clip(&p.reason, 32),
        truncated: summary.truncated,
        ..ProbeResult::default()
    };
    if let Some(netns) = p.netns {
        r.netns = clip(&netns, 64);
    }
    r.counters = parse_counters(p.snmp_end);
    r.est_max = bounded(summary.est_max);
    r.syn_sent_max = bounded(summary.syn_sent_max);
    r.udp_bound = bounded(summary.udp_bound);
    r.remotes = bounded(summary.remotes_total);

    let mut seen = BTreeSet::new();
    for x in summary.listen_ports.iter().take(20) {
        if let Some(n) = x.as_i64()
            && (0..=65535).contains(&n)
        {
            seen.insert(n as i32);
        }
    }
    r.listen_ports = seen.into_iter().collect();

    for (i, row) in summary.out.iter().enumerate() {
        if i >= MAX_OUT {
            r.truncated = true;
            break;
        }
        if let Some(d) = parse_out_row(row) {
            r.out.push(d);
        }
    }
    for (i, row) in summary.inbound.iter().enumerate() {
        if i >= MAX_IN {
            r.truncated = true;
            break;
        }
        if let Some(d) = parse_in_row(row) {
            r.inbound.push(d);
        }
    }
    Ok(r)
}

fn clip(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn bounded(v: Option<i64>) -> Option<i64> {
    v.filter(|&n| (0..=(1i64 << 62)).contains(&n))
}

fn parse_counters(raw: Option<Value>) -> Option<[i64; 6]> {
    let snmp: SnmpEndJson = serde_json::from_value(raw?).ok()?;
    let tcp = snmp.tcp?;
    let mut out = [0i64; 6];
    for (i, k) in ["ActiveOpens", "PassiveOpens", "AttemptFails", "EstabResets"]
        .iter()
        .enumerate()
    {
        out[i] = tcp.get(*k).copied().flatten()?;
    }
    for (i, k) in ["InDatagrams", "OutDatagrams"].iter().enumerate() {
        out[4 + i] = snmp
            .udp
            .as_ref()
            .and_then(|u| u.get(*k).copied().flatten())
            .unwrap_or(-1);
    }
    Some(out)
}

fn parse_out_row(raw: &Value) -> Option<Dest> {
    let row = raw.as_array()?;
    if row.len() != 6 {
        return None;
    }
    let proto = row[0].as_str()?;
    let ip = normal_ip(row[1].as_str()?);
    let port = row[2].as_i64()?;
    let class = row[3].as_str()?;
    let seen = row[4].as_i64()?;
    if (proto != "tcp" && proto != "udp")
        || ip.is_empty()
        || !(0..=65535).contains(&port)
        || !CLASSES.contains(&class)
        || !(1..=10).contains(&seen)
    {
        return None;
    }
    let mut states = BTreeMap::new();
    if let Some(st) = row[5].as_object() {
        for (k, v) in st {
            if VALID_STATES.contains(&k.as_str())
                && let Some(n) = v.as_i64()
                && (0..=10_000).contains(&n)
            {
                states.insert(k.clone(), n as i32);
            }
        }
    }
    Some(Dest {
        proto: proto.to_owned(),
        ip,
        port: port as i32,
        class: class.to_owned(),
        seen: seen as i32,
        states,
    })
}

fn parse_in_row(raw: &Value) -> Option<Dest> {
    let row = raw.as_array()?;
    if row.len() != 4 {
        return None;
    }
    let ip = normal_ip(row[0].as_str()?);
    let port = row[1].as_i64()?;
    let class = row[2].as_str()?;
    let seen = row[3].as_i64()?;
    if ip.is_empty()
        || !(0..=65535).contains(&port)
        || !CLASSES.contains(&class)
        || !(1..=10).contains(&seen)
    {
        return None;
    }
    Some(Dest {
        proto: String::new(),
        ip,
        port: port as i32,
        class: class.to_owned(),
        seen: seen as i32,
        states: BTreeMap::new(),
    })
}

#[derive(Debug, Clone)]
struct CounterState {
    netns: String,
    snmp: [i64; 6],
    at: f64,
}

/// Counter state between rounds, one entry per namespace (`internal/activity/activity.go:323-391`).
#[derive(Debug, Default)]
pub struct Deltas {
    prev: Mutex<HashMap<String, CounterState>>,
}

impl Deltas {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&self) {
        if let Ok(mut g) = self.prev.lock() {
            g.clear();
        }
    }

    pub fn forget(&self, owner: &str) {
        if let Ok(mut g) = self.prev.lock() {
            g.remove(owner);
        }
    }

    pub fn keep(&self, live: &BTreeSet<String>) {
        if let Ok(mut g) = self.prev.lock() {
            g.retain(|k, _| live.contains(k));
        }
    }

    pub fn apply(
        &self,
        owner: &str,
        netns: &str,
        counters: Option<[i64; 6]>,
        now: f64,
        sample: &mut Sample,
    ) {
        let Ok(mut g) = self.prev.lock() else {
            return;
        };
        if let (Some(prev), Some(cur)) = (g.get(owner), counters)
            && !netns.is_empty()
            && prev.netns == netns
            && now - prev.at >= 0.0
            && now - prev.at <= MAX_DELTA_SECONDS
        {
            let back = (0..4).any(|i| cur[i] < prev.snmp[i]);
            if !back {
                sample.opens = Some(cur[0] - prev.snmp[0]);
                sample.passive_opens = Some(cur[1] - prev.snmp[1]);
                sample.attempt_fails = Some(cur[2] - prev.snmp[2]);
                sample.resets = Some(cur[3] - prev.snmp[3]);
                if cur[4] >= 0 && prev.snmp[4] >= 0 && cur[4] >= prev.snmp[4] {
                    sample.udp_in = Some(cur[4] - prev.snmp[4]);
                }
                if cur[5] >= 0 && prev.snmp[5] >= 0 && cur[5] >= prev.snmp[5] {
                    sample.udp_out = Some(cur[5] - prev.snmp[5]);
                }
                sample.delta_seconds = Some((((now - prev.at) * 10.0 + 0.5) as i64) as f64 / 10.0);
            }
        }
        if let Some(cur) = counters
            && !netns.is_empty()
        {
            g.insert(
                owner.to_owned(),
                CounterState {
                    netns: netns.to_owned(),
                    snmp: cur,
                    at: now,
                },
            );
        } else {
            g.remove(owner);
        }
    }
}

/// Turn one group's helper reading into its sample (`internal/activity/payload.go:240-271`).
pub fn build_sample(name: &str, g: &Group, r: ProbeResult, deltas: &Deltas, now: f64) -> Sample {
    if g.kind == "cgroup" && (r.attribution != "cgroup" || !r.reason.is_empty()) {
        deltas.forget(&g.owner.id);
        let why = if is_known_cgroup_reason(&r.reason) {
            r.reason.as_str()
        } else {
            "cgroup_missing"
        };
        return base_sample(name, &g.members, &g.mode, "host_network", why);
    }
    let mut s = base_sample(name, &g.members, &g.mode, "ok", "");
    if g.kind == "cgroup" {
        s.reason = "host_cgroup".to_owned();
        deltas.forget(&g.owner.id);
    } else {
        deltas.apply(&g.owner.id, &r.netns, r.counters, now, &mut s);
    }
    s.est_max = r.est_max;
    s.syn_sent_max = r.syn_sent_max;
    s.udp_bound = r.udp_bound;
    s.remotes_total = r.remotes;
    s.truncated = r.truncated;
    s.listen_ports = r.listen_ports;
    if !g.owner_earner {
        s.reason = "shared_namespace".to_owned();
        return s;
    }
    s.out = r.out;
    s.inbound = r.inbound;
    s
}

/// Enforce the samples and destinations caps across a window (`internal/activity/payload.go:275-291`).
pub fn fit(w: &mut Window) {
    if w.samples.len() > MAX_SAMPLES {
        w.samples.truncate(MAX_SAMPLES);
    }
    let mut budget = MAX_DESTINATIONS;
    for s in &mut w.samples {
        if s.out.len() + s.inbound.len() > budget {
            if s.out.len() > budget {
                s.out.truncate(budget);
            }
            let rem = budget.saturating_sub(s.out.len());
            if s.inbound.len() > rem {
                s.inbound.truncate(rem);
            }
            s.truncated = true;
        }
        budget = budget.saturating_sub(s.out.len() + s.inbound.len());
    }
}

fn class_label(locale: &str, class: &str) -> String {
    let key = match class {
        "lan" => "go.activity.class.lan",
        "tailnet" => "go.activity.class.tailnet",
        "docker_host" => "go.activity.class.dockerHost",
        "docker_peer" => "go.activity.class.dockerPeer",
        "metadata" => "go.activity.class.metadata",
        "link_local" => "go.activity.class.linkLocal",
        _ => return String::new(),
    };
    i18n::t(locale, key, &[])
}

fn join_ints(ports: &[i32]) -> String {
    ports
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Mail and LAN alerts of one window (`internal/activity/payload.go:360-415`).
pub fn alert_findings(w: &Window, locale: &str) -> Vec<Finding> {
    let mut found = Vec::new();
    for s in &w.samples {
        let mut mail_count = 0usize;
        let mut mail_ports = BTreeSet::new();
        for d in &s.out {
            if d.proto == "tcp" && d.class == "public" && MAIL_PORTS.contains(&d.port) {
                mail_count += 1;
                mail_ports.insert(d.port);
            }
        }
        if mail_count > 0 {
            let ports_vec: Vec<i32> = mail_ports.into_iter().collect();
            let count_str = mail_count.to_string();
            let ports_str = join_ints(&ports_vec);
            let msg = i18n::t(
                locale,
                "go.activity.alert.mail",
                &[
                    ("container", &s.container),
                    ("count", &count_str),
                    ("ports", &ports_str),
                ],
            );
            found.push(Finding {
                kind: "activity_mail".to_owned(),
                container: s.container.clone(),
                detail: String::new(),
                message: msg,
            });
        }

        let mut by_class: BTreeMap<&str, Vec<&Dest>> = BTreeMap::new();
        for d in &s.out {
            if let Some(&cls) = LAN_ALERT_CLASSES.iter().find(|&&c| c == d.class) {
                by_class.entry(cls).or_default().push(d);
            }
        }
        for (cls, rows) in by_class {
            let mut pending = false;
            let mut ports_set = BTreeSet::new();
            for d in &rows {
                if d.states.get("syn_sent").copied().unwrap_or(0) > 0 {
                    pending = true;
                }
                ports_set.insert(d.port);
            }
            let mut ports: Vec<i32> = ports_set.into_iter().collect();
            ports.truncate(5);
            let ports_str = join_ints(&ports);
            let count_str = rows.len().to_string();
            let mut msg = if cls == "metadata" {
                i18n::t(
                    locale,
                    "go.activity.alert.metadata",
                    &[("container", &s.container), ("ports", &ports_str)],
                )
            } else {
                let label = class_label(locale, cls);
                i18n::t(
                    locale,
                    "go.activity.alert.lan",
                    &[
                        ("container", &s.container),
                        ("class", &label),
                        ("count", &count_str),
                        ("ports", &ports_str),
                    ],
                )
            };
            if pending {
                msg = i18n::t(locale, "go.activity.alert.pending", &[("message", &msg)]);
            }
            found.push(Finding {
                kind: "activity_lan".to_owned(),
                container: s.container.clone(),
                detail: cls.to_owned(),
                message: msg,
            });
        }
    }
    found
}

/// Spike detector (`internal/activity/payload.go:429-446`).
pub fn spike(history: &[Option<f64>], latest: Option<f64>, floor: f64) -> bool {
    let mut usable: Vec<f64> = history.iter().copied().flatten().collect();
    let Some(latest_val) = latest else {
        return false;
    };
    if usable.len() < SPIKE_MIN_HOURS {
        return false;
    }
    usable.sort_by(|a, b| a.total_cmp(b));
    let n = usable.len();
    let median = if n.is_multiple_of(2) {
        (usable[n / 2 - 1] + usable[n / 2]) / 2.0
    } else {
        usable[n / 2]
    };
    latest_val > floor && latest_val > SPIKE_RATIO * median
}

/// Engine trait for the container side of an activity round (`internal/activity/docker.go:135-146`).
pub trait ActivityEngine: Send + Sync {
    fn earners(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<InspectedContainer>, String>>;
    fn inspect<'a>(
        &'a self,
        id_or_name: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Option<InspectedContainer>>;
    fn runtimes(&self, cancel: CancellationToken) -> BoxFuture<'_, BTreeMap<String, RuntimeSpec>>;
    fn network<'a>(
        &'a self,
        id: &'a str,
        earners: &'a BTreeSet<String>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, NetworkInfo>;
    fn probes(&self, cancel: CancellationToken) -> BoxFuture<'_, Result<Vec<ProbeRef>, String>>;
    fn remove<'a>(
        &'a self,
        id: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>>;
    fn ensure_image<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>>;
    fn run_probe<'a>(
        &'a self,
        spec: &'a ProbeSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, (Vec<u8>, bool, Option<ProbeError>)>;
}

/// Honest unavailable stub when no Docker engine is wired (`activity_sampler.go:200-203`).
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableActivityEngine;

impl ActivityEngine for UnavailableActivityEngine {
    fn earners(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<InspectedContainer>, String>> {
        Box::pin(async { Err("no_runtime".to_owned()) })
    }
    fn inspect<'a>(
        &'a self,
        _id_or_name: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Option<InspectedContainer>> {
        Box::pin(async { None })
    }
    fn runtimes(&self, _cancel: CancellationToken) -> BoxFuture<'_, BTreeMap<String, RuntimeSpec>> {
        Box::pin(async { BTreeMap::new() })
    }
    fn network<'a>(
        &'a self,
        _id: &'a str,
        _earners: &'a BTreeSet<String>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, NetworkInfo> {
        Box::pin(async { NetworkInfo::default() })
    }
    fn probes(&self, _cancel: CancellationToken) -> BoxFuture<'_, Result<Vec<ProbeRef>, String>> {
        Box::pin(async { Err("no_runtime".to_owned()) })
    }
    fn remove<'a>(
        &'a self,
        _id: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("no_runtime".to_owned()) })
    }
    fn ensure_image<'a>(
        &'a self,
        _image: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("no_runtime".to_owned()) })
    }
    fn run_probe<'a>(
        &'a self,
        _spec: &'a ProbeSpec,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, (Vec<u8>, bool, Option<ProbeError>)> {
        Box::pin(async { (Vec::new(), false, Some(ProbeError::new("run_error"))) })
    }
}

/// Runs one activity sampling round at a time (`internal/activity/round.go:16-163`).
pub struct ActivityRunner {
    pub engine: Arc<dyn ActivityEngine>,
    pub worker: String,
    pub deltas: Arc<Deltas>,
    pub round_timeout: Duration,
    pub sweep_timeout: Duration,
    busy: tokio::sync::Mutex<()>,
    /// A sweep left no helper of anybody, and no round began after it.
    swept: AtomicBool,
}

impl ActivityRunner {
    pub fn new(engine: Arc<dyn ActivityEngine>, worker: String, deltas: Arc<Deltas>) -> Self {
        Self {
            engine,
            worker,
            deltas,
            round_timeout: ROUND_TIMEOUT,
            sweep_timeout: PROBE_TIMEOUT,
            busy: tokio::sync::Mutex::new(()),
            swept: AtomicBool::new(false),
        }
    }

    /// Override round and sweep timeouts (for tests matching Go `round.go:29,35`).
    pub fn with_timeouts(mut self, round_timeout: Duration, sweep_timeout: Duration) -> Self {
        self.round_timeout = round_timeout;
        self.sweep_timeout = sweep_timeout;
        self
    }

    /// Remove leftover probe helpers, bounded by `sweep_timeout` (`internal/activity/round.go:39-58`).
    pub async fn sweep(&self, cancel: CancellationToken, now: SystemTime) -> Vec<String> {
        let sweep_cancel = cancel.child_token();
        // Kept outside the timed future, so a sweep that times out still reports what
        // it knows. Go's sweep runs on under an expired context (`round.go:39-58`):
        // every remove it has not finished fails and its helper lands in `left`, so
        // a timeout returns the failed removals plus every helper not yet removed.
        let mut left: Vec<String> = Vec::new();
        let mut targets: Vec<(String, String)> = Vec::new();
        let mut done: usize = 0;
        let mut listed = false;
        // Another data folder's helper that may not go yet. Its app can have crashed.
        let mut waits = false;
        let fut = async {
            let Ok(probes) = self.engine.probes(sweep_cancel.clone()).await else {
                return;
            };
            listed = true;
            targets = probes
                .into_iter()
                .filter(|p| {
                    let goes = should_sweep(p, &self.worker, now);
                    waits |= !goes;
                    goes
                })
                .map(|p| (p.id, p.name))
                .collect();
            while done < targets.len() {
                let (id, name) = targets[done].clone();
                if self.engine.remove(&id, sweep_cancel.clone()).await.is_err() {
                    left.push(name);
                }
                done += 1;
            }
        };
        if tokio::time::timeout(self.sweep_timeout, fut).await.is_err() {
            sweep_cancel.cancel();
            left.extend(targets.drain(done..).map(|(_, name)| name));
        }
        self.swept
            .store(listed && !waits && left.is_empty(), SeqCst);
        left
    }

    /// While Activity is off: sweep until no helper is left, also none of another data folder. A
    /// helper that stays keeps a log with remote addresses.
    pub async fn sweep_once(&self, cancel: CancellationToken) {
        if !self.swept.load(SeqCst) {
            self.sweep(cancel, SystemTime::now()).await;
        }
    }

    /// Run one sampling round, bounded by `round_timeout` (`internal/activity/round.go:62-163`).
    pub async fn round(
        &self,
        cancel: CancellationToken,
        now_unix: i64,
    ) -> Result<Window, &'static str> {
        let Ok(_guard) = self.busy.try_lock() else {
            return Err("a round is already running");
        };
        let round_cancel = cancel.child_token();
        // The probe tasks live in a set owned here, not by `round_inner`, so no task of an old
        // round can use the engine or write `Deltas` once the next round may start.
        let mut tasks: tokio::task::JoinSet<Sample> = tokio::task::JoinSet::new();
        {
            let round = self.round_inner(round_cancel.clone(), now_unix, &mut tasks);
            tokio::pin!(round);
            if let Ok(done) = tokio::time::timeout(self.round_timeout, &mut round).await {
                return done;
            }
            // Go goes on under its expired context: each call that is left fails, each probe
            // removes its helper, and what was measured counts.
            round_cancel.cancel();
            if let Ok(done) = tokio::time::timeout(self.sweep_timeout, &mut round).await {
                return done;
            }
        }
        tasks.shutdown().await;
        Err("timeout")
    }

    async fn round_inner(
        &self,
        cancel: CancellationToken,
        now_unix: i64,
        tasks: &mut tokio::task::JoinSet<Sample>,
    ) -> Result<Window, &'static str> {
        let now_sys = UNIX_EPOCH + Duration::from_secs(now_unix.max(0) as u64);
        let mut w = Window {
            window_end: window_end(now_unix),
            worker_status: "ok".to_owned(),
            leftover_probes: self.sweep(cancel.clone(), now_sys).await,
            samples: Vec::new(),
        };
        // Each helper of this round can be left behind.
        self.swept.store(false, SeqCst);

        let Ok(earners) = self.engine.earners(cancel.clone()).await else {
            w.worker_status = "no_runtime".to_owned();
            return Ok(w);
        };
        if earners.is_empty() {
            return Ok(w);
        }
        if self
            .engine
            .ensure_image(HELPER_IMAGE, cancel.clone())
            .await
            .is_err()
        {
            w.worker_status = "no_image".to_owned();
            return Ok(w);
        }

        let names: BTreeSet<String> = earners.iter().map(|c| c.name.clone()).collect();
        let runtimes = self.engine.runtimes(cancel.clone()).await;
        let joinable = joinable_runtimes(&runtimes);

        // Pre-resolve container:<id> chains sequentially before calling pure `plan`.
        let mut inspected: HashMap<String, InspectedContainer> = HashMap::new();
        for c in &earners {
            inspected.insert(c.id.clone(), c.clone());
            inspected.insert(c.name.clone(), c.clone());
            let mut cur_mode = c.network_mode.clone();
            let mut hops = 0;
            while let Some(target) = cur_mode.strip_prefix("container:").map(ToOwned::to_owned) {
                if hops >= 8 || inspected.contains_key(&target) {
                    break;
                }
                hops += 1;
                if let Some(found) = self.engine.inspect(&target, cancel.clone()).await {
                    cur_mode = found.network_mode.clone();
                    inspected.insert(target, found.clone());
                    inspected.insert(found.id.clone(), found);
                } else {
                    break;
                }
            }
        }

        let (groups, fixed) = plan(&earners, |id| inspected.get(id).cloned(), &joinable);
        w.samples.extend(fixed);

        let deadline = tokio::time::Instant::now() + ROUND_BUDGET;
        let networks = Arc::new(tokio::sync::Mutex::new(
            HashMap::<String, NetworkInfo>::new(),
        ));
        let leftovers = Arc::new(Mutex::new(Vec::<String>::new()));
        let sem = Arc::new(Semaphore::new(MAX_PARALLEL));

        let ids: Vec<String> = groups.keys().cloned().collect();

        for id in &ids {
            let permit = sem.clone().acquire_owned().await.map_err(|_| "cancelled")?;
            let g = groups[id].clone();
            let id_owned = id.clone();
            let engine = self.engine.clone();
            let worker = self.worker.clone();
            let deltas = self.deltas.clone();
            let networks = networks.clone();
            let leftovers = leftovers.clone();
            let names = names.clone();
            let cancel_c = cancel.clone();

            tasks.spawn(async move {
                let _permit = permit;
                let name = if !g.owner.name.is_empty() {
                    g.owner.name.clone()
                } else {
                    id_owned[..id_owned.len().min(12)].to_owned()
                };
                if tokio::time::Instant::now() > deadline {
                    return base_sample(&name, &g.members, &g.mode, "skipped_budget", "");
                }

                // Populate any missing network info before calling pure `build_context`.
                if g.kind != "cgroup" {
                    let mut net_guard = networks.lock().await;
                    for n in &g.owner.networks {
                        if !n.id.is_empty() && !net_guard.contains_key(&n.id) {
                            let info = engine.network(&n.id, &names, cancel_c.clone()).await;
                            net_guard.insert(n.id.clone(), info);
                        }
                    }
                }
                let nctx = {
                    let mut net_guard = networks.lock().await;
                    build_context(&g.owner, &g.kind, &mut net_guard, |_| {
                        NetworkInfo::default()
                    })
                };
                let pname = probe_name(&worker, &id_owned);
                let spec = ProbeSpec {
                    name: pname.clone(),
                    owner_id: id_owned.clone(),
                    kind: g.kind.clone(),
                    worker,
                    context: nctx,
                };
                let (out, leftover, err) = engine.run_probe(&spec, cancel_c).await;
                if leftover && let Ok(mut l) = leftovers.lock() {
                    l.push(pname);
                }
                if let Some(pe) = err {
                    deltas.forget(&id_owned);
                    return base_sample(&name, &g.members, &g.mode, "probe_failed", &pe.reason);
                }
                match parse_probe(&out) {
                    Ok(res) => {
                        let now_f = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs_f64())
                            .unwrap_or(now_unix as f64);
                        build_sample(&name, &g, res, &deltas, now_f)
                    }
                    Err(_) => {
                        deltas.forget(&id_owned);
                        base_sample(&name, &g.members, &g.mode, "probe_failed", "bad_output")
                    }
                }
            });
        }

        while let Some(res) = tasks.join_next().await {
            if let Ok(sample) = res {
                w.samples.push(sample);
            }
        }
        if let Ok(mut l) = leftovers.lock() {
            w.leftover_probes.append(&mut l);
        }
        let live: BTreeSet<String> = ids.into_iter().collect();
        self.deltas.keep(&live);
        w.samples.sort_by(|a, b| a.container.cmp(&b.container));
        fit(&mut w);
        Ok(w)
    }
}

#[cfg(any(test, feature = "fakes"))]
mod fake {
    use super::*;

    #[derive(Default)]
    struct FakeState {
        earners: Vec<InspectedContainer>,
        extra_inspect: HashMap<String, InspectedContainer>,
        runtimes: BTreeMap<String, RuntimeSpec>,
        networks: HashMap<String, NetworkInfo>,
        probes: Vec<ProbeRef>,
        removed: Vec<String>,
        fail_earners: bool,
        fail_image: bool,
        hang_ensure_image: bool,
        hang_probes: bool,
        fail_remove: BTreeSet<String>,
        hang_remove: BTreeSet<String>,
        hang_run_probe: bool,
        probes_finished: usize,
        probe_outputs: HashMap<String, (Vec<u8>, bool, Option<ProbeError>)>,
        specs_seen: Vec<ProbeSpec>,
    }

    #[derive(Default)]
    pub struct FakeActivityEngine {
        state: Mutex<FakeState>,
    }

    impl FakeActivityEngine {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn set_earners(&self, earners: Vec<InspectedContainer>) {
            self.state.lock().unwrap().earners = earners;
        }

        pub fn set_probes(&self, probes: Vec<ProbeRef>) {
            self.state.lock().unwrap().probes = probes;
        }

        pub fn set_probe_output(
            &self,
            owner_id: impl Into<String>,
            out: Vec<u8>,
            leftover: bool,
            err: Option<ProbeError>,
        ) {
            self.state
                .lock()
                .unwrap()
                .probe_outputs
                .insert(owner_id.into(), (out, leftover, err));
        }

        pub fn set_fail_earners(&self, fail: bool) {
            self.state.lock().unwrap().fail_earners = fail;
        }

        pub fn set_fail_image(&self, fail: bool) {
            self.state.lock().unwrap().fail_image = fail;
        }

        pub fn set_hang_ensure_image(&self, hang: bool) {
            self.state.lock().unwrap().hang_ensure_image = hang;
        }

        pub fn set_hang_probes(&self, hang: bool) {
            self.state.lock().unwrap().hang_probes = hang;
        }

        /// `remove` of this probe id fails.
        pub fn set_fail_remove(&self, id: &str) {
            self.state.lock().unwrap().fail_remove.insert(id.to_owned());
        }

        /// `remove` of this probe id stalls until cancelled.
        pub fn set_hang_remove(&self, id: &str) {
            self.state.lock().unwrap().hang_remove.insert(id.to_owned());
        }

        /// `run_probe` stalls until cancelled, then takes a short cleanup step.
        pub fn set_hang_run_probe(&self, hang: bool) {
            self.state.lock().unwrap().hang_run_probe = hang;
        }

        /// How many stalled `run_probe` calls finished their cleanup.
        pub fn probes_finished(&self) -> usize {
            self.state.lock().unwrap().probes_finished
        }

        pub fn removed_ids(&self) -> Vec<String> {
            self.state.lock().unwrap().removed.clone()
        }

        pub fn specs_seen(&self) -> Vec<ProbeSpec> {
            self.state.lock().unwrap().specs_seen.clone()
        }
    }

    impl ActivityEngine for FakeActivityEngine {
        fn earners(
            &self,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Vec<InspectedContainer>, String>> {
            Box::pin(async move {
                let st = self.state.lock().unwrap();
                if st.fail_earners {
                    return Err("no_runtime".to_owned());
                }
                Ok(st.earners.clone())
            })
        }

        fn inspect<'a>(
            &'a self,
            id_or_name: &'a str,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Option<InspectedContainer>> {
            Box::pin(async move {
                let st = self.state.lock().unwrap();
                st.extra_inspect.get(id_or_name).cloned().or_else(|| {
                    st.earners
                        .iter()
                        .find(|c| c.id == id_or_name || c.name == id_or_name)
                        .cloned()
                })
            })
        }

        fn runtimes(
            &self,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, BTreeMap<String, RuntimeSpec>> {
            Box::pin(async move { self.state.lock().unwrap().runtimes.clone() })
        }

        fn network<'a>(
            &'a self,
            id: &'a str,
            _earners: &'a BTreeSet<String>,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, NetworkInfo> {
            Box::pin(async move {
                self.state
                    .lock()
                    .unwrap()
                    .networks
                    .get(id)
                    .cloned()
                    .unwrap_or_default()
            })
        }

        fn probes(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Vec<ProbeRef>, String>> {
            Box::pin(async move {
                if self.state.lock().unwrap().hang_probes {
                    cancel.cancelled().await;
                    return Err("cancelled".to_owned());
                }
                Ok(self.state.lock().unwrap().probes.clone())
            })
        }

        fn remove<'a>(
            &'a self,
            id: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let (fail, hang) = {
                    let st = self.state.lock().unwrap();
                    (st.fail_remove.contains(id), st.hang_remove.contains(id))
                };
                if hang {
                    cancel.cancelled().await;
                    return Err("cancelled".to_owned());
                }
                if fail {
                    return Err("remove failed".to_owned());
                }
                self.state.lock().unwrap().removed.push(id.to_owned());
                Ok(())
            })
        }

        fn ensure_image<'a>(
            &'a self,
            _image: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                if self.state.lock().unwrap().hang_ensure_image {
                    cancel.cancelled().await;
                    return Err("cancelled".to_owned());
                }
                if self.state.lock().unwrap().fail_image {
                    return Err("image_unavailable".to_owned());
                }
                Ok(())
            })
        }

        fn run_probe<'a>(
            &'a self,
            spec: &'a ProbeSpec,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, (Vec<u8>, bool, Option<ProbeError>)> {
            Box::pin(async move {
                let hang = self.state.lock().unwrap().hang_run_probe;
                if hang {
                    cancel.cancelled().await;
                    // The helper's removal after a cancel takes a moment.
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    self.state.lock().unwrap().probes_finished += 1;
                    return (Vec::new(), false, Some(ProbeError::new("cancelled")));
                }
                let mut st = self.state.lock().unwrap();
                st.specs_seen.push(spec.clone());
                st.probe_outputs
                    .get(&spec.owner_id)
                    .cloned()
                    .unwrap_or_else(|| (Vec::new(), false, Some(ProbeError::new("run_error"))))
            })
        }
    }
}

#[cfg(any(test, feature = "fakes"))]
pub use fake::FakeActivityEngine;
