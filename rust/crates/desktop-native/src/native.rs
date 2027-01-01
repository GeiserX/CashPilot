//! Port of Go `internal/runtime/native.go` (R36): catalog services run as supervised
//! native child processes, with no container runtime.
//!
//! Each service's SHA-256-pinned binary is downloaded over HTTPS, verified (fail-closed
//! on a mismatch or a missing checksum), extracted under `<appDir>/native/<slug>/` and
//! launched with an argv built by the same tokenize-then-substitute rule Docker uses.
//! stdout and stderr go to a bounded rotating log; a supervisor task restarts a crashed
//! process with bounded backoff. `<appDir>/native/state.json` records each process in
//! Go's shape (`entries.{slug}.env ["K=V"]`, plaintext, CARRIED).
//!
//! Every function that changes a service, its files, its process or its entry takes the
//! service's [`ServiceLock`], the private ones too. So a change without the lock does not
//! compile, and no other Desktop process changes the same service meanwhile.

use crate::firewall::{self, AdminStep, FirewallError, NativeFirewall};
use crate::i18n::ts;
use cashpilot_desktop_app::{DirectStart, RouteError};
use cashpilot_desktop_runtime::crypto::{NativeRegistry, NativeRegistryEntry};
use cashpilot_desktop_runtime::fault::reached;
use cashpilot_desktop_runtime::handover::native_node;
use cashpilot_desktop_runtime::handover::texts::folder_not_checked;
use cashpilot_desktop_runtime::native_registry::{self, LIST_WAIT, RegistryError};
use cashpilot_desktop_runtime::process_probe::{
    LiveProcessProbe, NativeJob, PidLiveness, configure_detached_process_group, is_pid_alive,
    is_running_as_root, linux_same_boot_ticks, look_at_pid, parent_exe_path, signal_process_group,
    signal_verified_pid, signal_verified_pid_with_boot, signal_verified_process_group,
    stdin_is_pipe,
};
use cashpilot_desktop_runtime::process_usage::{Usage, UsageMeter};
use cashpilot_desktop_runtime::service_lock::{
    LockError, POLL_INTERVAL, ServiceLock, ServiceLocks, USER_WAIT,
};
use cashpilot_desktop_runtime::uninstall::{EntryOwnership, ProcessProbe, entry_ownership};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io::{self, BufRead, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio_util::sync::{CancellationToken, DropGuard};

/// Go: native.go:37.
pub const NATIVE_RUNTIME_KIND: &str = "native";
/// Go: native.go:45, one log generation.
pub const NATIVE_LOG_CAP: u64 = 1 << 20;
/// Go: native.go:50.
pub const MAX_DOWNLOAD_BYTES: u64 = 512 << 20;
/// Go: native.go:55.
pub const MAX_EXTRACTED_BYTES: u64 = 1 << 30;
/// Go: native.go:59.
pub const DEFAULT_NATIVE_STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// Go runtime.go:1107, the most of one log file read back.
pub const MAX_LOG_BYTES: u64 = 8 << 20;
/// Go mounts.go:21.
pub const DEFAULT_STOP_TIMEOUT: i64 = 30;
/// Go fence_gated_start.go:373-381.
pub const MAX_STOP_GRACE: Duration = Duration::from_secs(10 * 60);
/// How long the restart after a crash waits for another change of its service.
pub const HELD_CHANGE_BOUND: Duration = Duration::from_secs(2 * 60 + 10 * 60);
/// What a change may take beyond the stop of the old process.
const CHANGE_MARGIN: Duration = Duration::from_secs(180);
/// How often a change tries again while another one writes the list.
const LIST_POLL: Duration = Duration::from_millis(10);
/// How long a process that cannot be identified is looked at again, and how often one that
/// does not end is killed again.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
/// How often to look whether a child that was just killed has ended.
const KILL_POLL: Duration = Duration::from_millis(2);
/// How long a killed process may take to end.
const KILL_WAIT: Duration = Duration::from_secs(5);
/// Why nothing starts beside a killed process that no entry names.
const STILL_ENDS: &str = "an earlier start has not ended yet";
/// Why nobody can say yet whether a program runs.
const STILL_STARTS: &str = "an earlier start has not come to its end yet";
/// Go deploy_target.go:16.
pub const NO_CONTAINER: &str = "none";
/// Names the checksum of the artifact whose files are installed (Go native.go:1096).
const VERIFIED_MARK: &str = ".verified-sha256";
/// Where an update waits, inside the service folder so that a rename publishes it.
const STAGING_DIR: &str = ".cashpilot-staging";
/// How many publishes that stopped halfway may keep their previous files.
const MAX_KEPT: usize = 8;
/// The registry field for the resource policy. Go has no such field and ignores it.
const RESOURCES_FIELD: &str = "resources";
/// Linux kernel boot UUID stored in `entry.extra` so wall-clock jumps do not break ownership.
const BOOT_ID_FIELD: &str = "bootId";
/// Linux monotonic process start ticks stored in `entry.extra`.
const START_TICKS_FIELD: &str = "startTicks";
/// Registry marker set while `--native-gate` is launching a service (before `exec` completes).
const STARTING_FIELD: &str = "starting";
/// Registry marker indicating the service was launched in its own dedicated process group.
const OWN_GROUP_FIELD: &str = "ownGroup";
/// The start of a `starting` entry was ordered, so the service is wanted once it is confirmed.
/// Until then `desired` is the wish of before: when nobody confirms it, nothing starts later.
const WANTED_FIELD: &str = "wantedWhenStarted";
/// On Windows: the gate of a `starting` entry, by its number and its start time. While it is there,
/// the program of the entry may not have run yet.
const GATE_FIELD: &str = "gate";
/// How long a program must still run after its gate, before that says that the gate let it run.
const GATE_ENDS_BOTH: Duration = Duration::from_millis(250);
/// CLI flag used by the pre-record launch gate (`NATIVE-RECORD-RULE.md`).
pub const NATIVE_GATE_FLAG: &str = "--native-gate";
/// How often the supervisor checks whether the direct log file needs copy-truncate rotation.
const DEFAULT_LOG_CHECK_INTERVAL: Duration = Duration::from_secs(5);
/// How often an adopted supervisor polls the external PID for exit.
const DEFAULT_ADOPT_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Maximum size of a `--native-gate` launch message over stdin pipe.
const MAX_GATE_MSG_BYTES: usize = 1 << 20;
/// Gate wire protocol version.
const GATE_PROTOCOL_VERSION: u32 = 1;
/// How long this app waits for the gate, and the gate for the app.
const GATE_ANSWER: Duration = Duration::from_secs(10);
/// How long a start waits for the identity of its node to become free.
const ALONE_WAIT: Duration = Duration::from_secs(1);
const GATE_WAIT: Duration = Duration::from_secs(30);
/// On Windows: what the gate says before the process that it made, and the yes of the app.
const GATE_MADE: &str = "OK:";
const GATE_GO: &[u8] = b"go\n";

/// Go `catalog.NativeBinary` (catalog.go:565-574).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeBinary {
    pub os: String,
    pub arch: String,
    pub url: String,
    pub sha256: String,
    pub archive: String,
    pub bin: String,
    pub args: String,
    pub firewall_block: Vec<String>,
}

/// Go `catalog.ResourceLimits`, the parts native processes read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceLimits {
    pub mem_limit: String,
    pub oom_score_adj: Option<i64>,
}

impl ResourceLimits {
    /// Records the policy in a registry entry, and nothing when there is none.
    fn store(&self, entry: &mut NativeRegistryEntry) {
        entry.extra.remove(RESOURCES_FIELD);
        let mut policy = serde_json::Map::new();
        if !self.mem_limit.is_empty() {
            policy.insert("memLimit".into(), self.mem_limit.clone().into());
        }
        if let Some(adj) = self.oom_score_adj {
            policy.insert("oomScoreAdj".into(), adj.into());
        }
        if !policy.is_empty() {
            entry.extra.insert(RESOURCES_FIELD.into(), policy.into());
        }
    }

    /// The recorded policy. An entry from Go or an older build has none.
    fn load(entry: &NativeRegistryEntry) -> Self {
        let Some(policy) = entry.extra.get(RESOURCES_FIELD) else {
            return Self::default();
        };
        Self {
            mem_limit: policy["memLimit"].as_str().unwrap_or_default().to_owned(),
            oom_score_adj: policy["oomScoreAdj"].as_i64(),
        }
    }
}

/// The parts of a catalog service the native runtime reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeService {
    pub name: String,
    pub binaries: Vec<NativeBinary>,
    pub command: String,
    /// `native.env` (key, default).
    pub env: Vec<(String, String)>,
    /// Keys of `docker.env` entries kept in a seed file (StripSeedVars).
    pub seed_keys: Vec<String>,
    pub resources: ResourceLimits,
    pub stop_timeout: i64,
}

impl NativeService {
    /// Reads the catalog document.
    pub fn from_catalog(data: &serde_json::Value) -> Self {
        let s = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
        let native = &data["native"];
        let docker = &data["docker"];
        Self {
            name: s(&data["name"]),
            binaries: native["binaries"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|b| NativeBinary {
                            os: s(&b["os"]),
                            arch: s(&b["arch"]),
                            url: s(&b["url"]),
                            sha256: s(&b["sha256"]),
                            archive: s(&b["archive"]),
                            bin: s(&b["bin"]),
                            args: s(&b["args"]),
                            firewall_block: b["firewall_block"]
                                .as_array()
                                .map(|n| {
                                    n.iter()
                                        .filter_map(|x| x.as_str().map(str::to_owned))
                                        .collect()
                                })
                                .unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            command: s(&native["command"]),
            env: native["env"]
                .as_array()
                .map(|a| a.iter().map(|e| (s(&e["key"]), s(&e["default"]))).collect())
                .unwrap_or_default(),
            seed_keys: docker["env"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter(|e| {
                            e.get("seed_file").is_some_and(|f| !f.is_null())
                                && !s(&e["key"]).is_empty()
                        })
                        .map(|e| s(&e["key"]))
                        .take(1)
                        .collect()
                })
                .unwrap_or_default(),
            resources: ResourceLimits {
                mem_limit: s(&docker["resources"]["mem_limit"]),
                oom_score_adj: docker["resources"]["oom_score_adj"].as_i64(),
            },
            stop_timeout: docker["stop_timeout"].as_i64().unwrap_or(0),
        }
    }

    /// Go `NativeBinaryFor` (catalog.go:975-982).
    pub fn native_binary_for(&self, goos: &str, goarch: &str) -> Option<&NativeBinary> {
        self.binaries
            .iter()
            .find(|b| b.os == goos && b.arch == goarch)
    }
}

/// Go `StopTimeoutSeconds` (mounts.go:23-28).
pub fn stop_timeout_seconds(svc: &NativeService) -> i64 {
    if svc.stop_timeout > 0 {
        svc.stop_timeout
    } else {
        DEFAULT_STOP_TIMEOUT
    }
}

static SUBSTITUTE_VAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}").unwrap());

/// Go `substitute` (runtime.go:2132-2140): one pass, each placeholder once.
pub fn substitute(value: &str, env: &BTreeMap<String, String>) -> String {
    SUBSTITUTE_VAR
        .replace_all(value, |c: &regex::Captures<'_>| {
            env.get(&c[1]).cloned().unwrap_or_else(|| c[0].to_owned())
        })
        .into_owned()
}

/// Go `tokenizeCommand` (runtime.go:2259-2300).
pub fn tokenize_command(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let (mut started, mut in_single, mut in_double) = (false, false, false);
    for r in s.chars() {
        if in_single {
            if r == '\'' {
                in_single = false
            } else {
                cur.push(r)
            }
        } else if in_double {
            if r == '"' {
                in_double = false
            } else {
                cur.push(r)
            }
        } else if r == '\'' {
            in_single = true;
            started = true;
        } else if r == '"' {
            in_double = true;
            started = true;
        } else if matches!(r, ' ' | '\t' | '\n' | '\r') {
            if started {
                tokens.push(std::mem::take(&mut cur));
                started = false;
            }
        } else {
            cur.push(r);
            started = true;
        }
    }
    if started {
        tokens.push(cur);
    }
    tokens
}

/// Go `buildCommandArgs` (runtime.go:2236-2246).
pub fn build_command_args(template: &str, env: &BTreeMap<String, String>) -> Vec<String> {
    tokenize_command(template)
        .iter()
        .map(|t| substitute(t, env))
        .collect()
}

/// What a deploy starts the program with. The binary's own args go first (native.go:354-356).
pub fn launch_args(
    bin: &NativeBinary,
    svc: &NativeService,
    env: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut args = build_command_args(&bin.args, env);
    args.extend(build_command_args(&svc.command, env));
    args
}

/// The service types that a program with these arguments runs, when they choose some. Their order
/// means nothing.
fn service_types(args: &[String]) -> Option<BTreeSet<&str>> {
    let chosen = |arg: &'_ String| arg.starts_with("--active-services=");
    let (_, types) = args.iter().find(|arg| chosen(arg))?.split_once('=')?;
    Some(types.split(',').collect())
}

/// Go `envSlice` (runtime.go:2302-2308). Go walks the map in random order; this
/// walks it sorted, so state.json is stable.
pub fn env_slice(env: &BTreeMap<String, String>) -> Vec<String> {
    env.iter().map(|(k, v)| format!("{k}={v}")).collect()
}

/// Go `DeviceHostname` (runtime.go:1629-1634).
pub use cashpilot_desktop_app::device_hostname;

/// Go `buildNativeEnv` (native.go:994-1012).
pub fn build_native_env(
    svc: &NativeService,
    overrides: &BTreeMap<String, String>,
    hostname: &str,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for (key, default) in &svc.env {
        if !default.is_empty() {
            env.insert(key.clone(), default.clone());
        }
    }
    // A wallet seed never reaches a process's environment either (seedfile.go).
    for (key, value) in overrides {
        if svc.seed_keys.first() == Some(key) {
            continue;
        }
        env.insert(key.clone(), value.clone());
    }
    // Go ranges the map and substitutes against the map as it changes, in random
    // order; sorted order is one of Go's orders.
    let keys: Vec<String> = env.keys().cloned().collect();
    for key in keys {
        let value = env[&key].replace("{hostname}", hostname);
        let value = substitute(&value, &env);
        env.insert(key, value);
    }
    env
}

/// Go `parseMemoryBytes` (runtime.go:2058-2098).
pub fn parse_memory_bytes(s: &str) -> Result<i64, String> {
    let raw = s.trim().to_lowercase();
    if raw.is_empty() {
        return Err("empty memory value".into());
    }
    let mut raw = raw.strip_suffix('b').unwrap_or(&raw).to_owned();
    if raw.is_empty() {
        return Err(format!("{s:?} has no numeric value"));
    }
    let multiplier: i64 = match raw.as_bytes()[raw.len() - 1] {
        b'k' => 1 << 10,
        b'm' => 1 << 20,
        b'g' => 1 << 30,
        b't' => 1 << 40,
        _ => 1,
    };
    if multiplier != 1 {
        raw.pop();
    }
    let value: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("{s:?} is not a valid size: invalid syntax"))?;
    if value <= 0.0 || value.is_nan() {
        return Err(format!("{s:?} must be a positive size"));
    }
    let bytes = value * multiplier as f64;
    if bytes > i64::MAX as f64 {
        return Err(format!("{s:?} overflows a 64-bit byte count"));
    }
    Ok(bytes as i64)
}

/// A native-runtime error, with Go's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeError {
    Text(String),
    Firewall(FirewallError),
    /// The service may not run from this computer's own IP now.
    NotDirect(RouteError),
    /// Nothing may start in this data folder now. See [`NativeProvider::set_may_start`].
    NotNow(String),
    /// Go `*DeployTargetChanged`.
    DeployTargetChanged {
        actual: String,
    },
    /// Go `ErrNoDeployTarget` wrapped with the service's line.
    NoDeployTarget(String),
    /// Go `errStopRequested`.
    StopRequested,
}

impl fmt::Display for NativeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(t) => f.write_str(t),
            Self::Firewall(e) => e.fmt(f),
            Self::NotDirect(e) => e.fmt(f),
            Self::NotNow(why) => f.write_str(why),
            Self::DeployTargetChanged { .. } => f.write_str(
                "The container on this worker no longer matches the deploy request. Review the current container and use Redeploy to confirm a replacement.",
            ),
            Self::NoDeployTarget(line) => write!(f, "{line}: this runtime cannot name the container a deploy would replace"),
            Self::StopRequested => f.write_str("native process stop requested"),
        }
    }
}

impl std::error::Error for NativeError {}

impl From<FirewallError> for NativeError {
    fn from(e: FirewallError) -> Self {
        Self::Firewall(e)
    }
}

/// The refusal for a lock that does not work. Nothing was changed.
fn lock_broken(name: &str, e: &LockError) -> NativeError {
    let error = match e {
        LockError::Failed { path, reason, .. } => format!("{}: {reason}", path.display()),
        other => other.to_string(),
    };
    NativeError::Text(ts(
        "go.runtime.native.lockBroken",
        &[("name", name), ("error", &error)],
    ))
}

fn io_text(e: &io::Error) -> NativeError {
    NativeError::Text(e.to_string())
}

/// Go `ContainerInfo` as the native runtime fills it: ContainerID is the pid, Image
/// the source URL.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NativeInfo {
    pub slug: String,
    pub container_id: String,
    pub name: String,
    pub image: String,
    pub status: String,
    /// Only in [`NativeProvider::measured`]. What was not measured is `None`, never 0.
    pub usage: Usage,
}

/// What a native deploy needs (Go `DeploySpec`, the fields Deploy reads).
#[derive(Debug, Clone, Default)]
pub struct NativeDeploySpec {
    pub slug: String,
    pub service: NativeService,
    pub env: BTreeMap<String, String>,
    pub expected_container: Option<String>,
    pub admin_approval: Option<AdminStep>,
    /// The proxy whose route the user agreed to leave with this deploy.
    pub leaving: Option<i64>,
    /// Ends the deploy with [`NativeError::StopRequested`] until the new program is told to start.
    /// Before the old program is stopped, nothing has changed then.
    pub cancel: CancellationToken,
    /// The user stopped or removed the service. Whoever sets it does that before `cancel`. From then
    /// on this deploy writes no other wish than "stopped". The end of the app is no such stop.
    pub stopped_by_user: Arc<AtomicBool>,
}

/// What can end a start. Nothing does, when no deploy makes it.
#[derive(Default)]
struct StartEnds {
    cancel: CancellationToken,
    stopped_by_user: Arc<AtomicBool>,
}

impl StartEnds {
    fn of(spec: &NativeDeploySpec) -> Self {
        Self {
            cancel: spec.cancel.clone(),
            stopped_by_user: Arc::clone(&spec.stopped_by_user),
        }
    }

    /// `entry` as it goes into the list. Asked under the lock of the list, so a stop that comes
    /// later finds what was written, and one that came before is not written over.
    fn with_the_stop(&self, entry: &NativeRegistryEntry) -> NativeRegistryEntry {
        let mut entry = entry.clone();
        if self.stopped_by_user.load(Ordering::SeqCst) {
            want_no_more(&mut entry);
        }
        entry
    }
}

/// Downloads one artifact (the HTTP part of Go `download`). Answers the status and up
/// to `max + 1` body bytes; the HTTPS and checksum rules stay in [`NativeProvider`].
pub trait Downloader: Send + Sync {
    fn get<'a>(
        &'a self,
        url: &'a str,
        max: u64,
    ) -> cashpilot_desktop_app::BoxFuture<'a, Result<(u16, Vec<u8>), String>>;
}

/// No downloader wired: every download fails closed.
pub struct NoDownloader;

impl Downloader for NoDownloader {
    fn get<'a>(
        &'a self,
        _url: &'a str,
        _max: u64,
    ) -> cashpilot_desktop_app::BoxFuture<'a, Result<(u16, Vec<u8>), String>> {
        Box::pin(async { Err("no downloader is wired in this build".to_owned()) })
    }
}

type AliveFn = Arc<dyn Fn(i32) -> bool + Send + Sync>;
type IdentityFn = Arc<dyn Fn(i32) -> Option<(String, i64)> + Send + Sync>;
type SignalFn = Arc<dyn Fn(u32, bool) -> Result<(), String> + Send + Sync>;
type ProbeFn = Arc<dyn Fn(i32) -> ProcessProbe + Send + Sync>;
type VerifiedSignalFn = Arc<dyn Fn(u32, &str, i64, bool) -> Result<(), String> + Send + Sync>;
type MayStartFn = Box<dyn Fn() -> Result<(), String> + Send + Sync>;
type CatalogFn = Box<dyn Fn(&str) -> Option<NativeService> + Send + Sync>;
type EventFn = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;
#[cfg(test)]
type RespawnedFn = Box<dyn Fn(&Managed) + Send + Sync>;

/// Go `procIdentity` (native.go:249-252).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ProcIdentity {
    pid: i32,
    created: i64,
}

fn is_certain(found: &EntryOwnership) -> bool {
    !matches!(found, EntryOwnership::Unknown(_))
}

/// Without a start time only `started_at` tells an entry from the next one, and it has whole
/// seconds. The caller holds the service until that second is over.
async fn outlast_the_second_of(entry: &NativeRegistryEntry) {
    while entry.create_time == 0 && rfc3339_now() == entry.started_at {
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Ask who has an identity until nobody does, for [`ALONE_WAIT`]. One answer can take longer than
/// that on a busy computer, and then it is an old one. So the last question begins after the wait.
async fn ask_again<T, E>(ask: impl Fn() -> Result<T, E>) -> Result<T, E> {
    let deadline = Instant::now() + ALONE_WAIT;
    loop {
        let is_last = Instant::now() >= deadline;
        match ask() {
            Err(_) if !is_last => tokio::time::sleep(POLL_INTERVAL).await,
            answer => return answer,
        }
    }
}

fn not_confirmed(name: &str, why: &str) -> NativeError {
    NativeError::Text(ts(
        "go.runtime.native.stopNotConfirmed",
        &[("name", name), ("error", why)],
    ))
}

fn identity_of(e: Option<&NativeRegistryEntry>) -> ProcIdentity {
    e.map_or_else(ProcIdentity::default, |e| ProcIdentity {
        pid: e.pid,
        created: e.create_time,
    })
}

struct ManagedInner {
    pid: Option<u32>,
    child: Option<tokio::process::Child>,
    /// True when this process was adopted from `native/state.json` without a `Child` handle.
    adopted: bool,
    /// True when letting go of supervision without stopping the OS process.
    detaching: bool,
    /// Windows explicit Job Object (without `KILL_ON_JOB_CLOSE`) for terminating the process tree.
    job: Option<NativeJob>,
    stopping: bool,
    /// How long a stop leaves the child to end by itself.
    grace: Duration,
    /// The entry as this process last wrote it.
    recorded: Option<NativeRegistryEntry>,
    /// The lock of the service while a killed child that no entry names has not ended. Only this
    /// process knows such a child, so no other one may get the service before its end.
    kept: Option<Arc<ServiceLock>>,
}

impl ManagedInner {
    /// See [`Managed::kill_child`]. What the system does not tell is not an end: the child, its job
    /// and the lock then stay for the next try.
    fn kill_child(&mut self, signal: &SignalFn) -> bool {
        if let Some(job) = &self.job {
            let _ = job.terminate();
        }
        let ended = self.child.as_mut().is_none_or(|child| {
            // Nobody has waited for it yet, so the pid is still its own.
            if let Some(pid) = child.id() {
                let _ = signal(pid, true);
            }
            has_ended(&child.try_wait())
        }) && self.job.as_ref().is_none_or(NativeJob::is_empty);
        if ended {
            // Its pid goes with it: it can soon be another process.
            self.pid = None;
            self.child = None;
            self.job = None;
            self.kept = None;
        }
        ended
    }
}

/// An answer that failed is no end.
fn has_ended(answer: &io::Result<Option<std::process::ExitStatus>>) -> bool {
    matches!(answer, Ok(Some(_)))
}

/// Go `managedProcess` (native.go:225-245).
struct Managed {
    slug: String,
    bin_path: String,
    args: Vec<String>,
    env: Vec<String>,
    res: ResourceLimits,
    log: Arc<RotatingLog>,
    inner: Mutex<ManagedInner>,
    stop: CancellationToken,
    done: CancellationToken,
    /// Says `done` once the last supervisor has ended. After a panic of the first one there
    /// can be a second one for a child that still ends.
    supervised: Mutex<Weak<DropGuard>>,
    /// Whether the event for a lock that does not work was sent. It says so once.
    lock_failure_sent: AtomicBool,
    /// The same for a log that cannot be cut.
    log_failure_sent: AtomicBool,
}

/// The child while its supervisor waits for it. When that ends early, by a panic or with its
/// runtime, a child that keeps the lock goes back, so that the next change can end the wait.
struct Waited<'a>(&'a Managed, Option<tokio::process::Child>);

impl Drop for Waited<'_> {
    fn drop(&mut self) {
        // One that was waited for has no number any more.
        if let Some(child) = self.1.take().filter(|child| child.id().is_some()) {
            let mut g = self.0.inner.lock().unwrap();
            if g.kept.is_some() {
                g.child = Some(child);
            }
        }
    }
}

impl Managed {
    fn is_stopping(&self) -> bool {
        self.stop.is_cancelled()
    }
    fn pid(&self) -> Option<u32> {
        self.inner.lock().unwrap().pid
    }
    /// Whether nobody could tell yet that the gate let the program run ([`GATE_FIELD`]).
    fn still_starts(&self) -> bool {
        let g = self.inner.lock().unwrap();
        g.recorded
            .as_ref()
            .is_some_and(|entry| entry.extra.contains_key(GATE_FIELD))
    }
    /// Kill the child of a start that failed. `true` once it has ended.
    fn kill_child(&self, signal: &SignalFn) -> bool {
        self.inner.lock().unwrap().kill_child(signal)
    }
    /// The killed child has not ended in time. It has the lock of its service until it has.
    fn keep(&self, held: &Arc<ServiceLock>) {
        self.inner.lock().unwrap().kept = Some(Arc::clone(held));
    }
    /// Go `beginStop`: asks the supervisor to end the child. Only the supervisor signals it.
    fn begin_stop(&self, grace: Duration) {
        let mut g = self.inner.lock().unwrap();
        g.stopping = true;
        g.grace = grace;
        drop(g);
        self.stop.cancel();
    }
}

/// A new child that the registry does not name yet. When its start is dropped before that, it
/// ends here, because nobody would find it again. A drop cannot wait in the async way, so this
/// holds up its thread, for milliseconds as a rule. The start borrows the lock of the service,
/// so that lock is let go only after this, and a child that has not ended by then keeps it: no
/// other change meets a child that still ends.
struct Unrecorded<'a>(
    Option<(
        &'a Arc<NativeProvider>,
        &'a Arc<Managed>,
        &'a Arc<ServiceLock>,
    )>,
);

impl Drop for Unrecorded<'_> {
    fn drop(&mut self) {
        let Some((native, mp, held)) = self.0.take() else {
            return;
        };
        let deadline = Instant::now() + KILL_WAIT;
        while !mp.kill_child(&native.signal_fn) {
            if Instant::now() >= deadline {
                mp.keep(held);
                native.keep_ending(mp);
                break;
            }
            std::thread::sleep(KILL_POLL);
        }
        // A last line of the child would make the folder again after a removal.
        mp.log.close();
    }
}

/// How a program is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// By this app, with the flag [`NATIVE_GATE_FLAG`], so that the list has a program before it
    /// runs. The product knows no other way.
    Through(PathBuf),
    /// This app does not find its own program, so it starts none. This is the reason.
    Missing(String),
    /// At once, for a test whose program does not know the flag.
    Without,
}

impl Gate {
    /// The one of the product.
    pub fn of_this_app() -> Self {
        Self::of(std::env::current_exe())
    }

    fn of(found: io::Result<PathBuf>) -> Self {
        found.map_or_else(|e| Self::Missing(e.to_string()), Self::Through)
    }
}

/// Go `NativeProcessProvider` (native.go:86-160).
///
/// Every change needs the lock of its service, which this provider hands out:
/// ```
/// # use cashpilot_desktop_native::native::{NativeError, NativeProvider};
/// async fn stop(native: &NativeProvider) -> Result<(), NativeError> {
///     let held = native.lock_for_change("demo", "Demo", 30).await?;
///     native.stop(&held, "demo", 30).await
/// }
/// ```
/// The name of the service does not do:
/// ```compile_fail
/// # use cashpilot_desktop_native::native::{NativeError, NativeProvider};
/// async fn stop(native: &NativeProvider) -> Result<(), NativeError> {
///     let held = "demo";
///     native.stop(&held, "demo", 30).await
/// }
/// ```
pub struct NativeProvider {
    base_dir: PathBuf,
    state_path: PathBuf,
    goos: String,
    goarch: String,
    hostname: String,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    pub max_restarts: u32,
    pub stop_timeout: Duration,
    /// How long a new child may still show this program as its own.
    identity_wait: Duration,
    pub log_cap: u64,
    pub max_download: u64,
    pub max_extract: u64,
    /// How often the supervisor checks the direct log file for copy-truncate rotation.
    pub log_check_interval: Duration,
    /// How often an adopted supervisor polls the external PID for exit.
    pub adopt_poll_interval: Duration,
    gate: Gate,
    alive_fn: AliveFn,
    meter: UsageMeter,
    identity_fn: IdentityFn,
    /// Only for our own child, and only from the task that owns it: see `run_child`.
    signal_fn: SignalFn,
    probe_fn: ProbeFn,
    /// For every other process: it checks path and start time right before the signal.
    verified_signal_fn: VerifiedSignalFn,
    /// True while `verified_signal_fn` is the default OS implementation (supports boot_id).
    default_verified_signal: bool,
    on_event: Mutex<Option<EventFn>>,
    /// Asked right before each process starts, and before a running one is stopped for it.
    direct: Arc<dyn DirectStart>,
    /// Asked with [`Self::direct`]. See [`Self::set_may_start`].
    may_start: Option<MayStartFn>,
    /// See [`Self::set_catalog`].
    catalog: Option<CatalogFn>,
    firewall: Arc<dyn NativeFirewall>,
    downloader: Arc<dyn Downloader>,
    locks: ServiceLocks,
    /// How long a change tries to write its entry.
    pub list_wait: Duration,
    procs: Mutex<HashMap<String, Arc<Managed>>>,
    /// Called when a restart has given the service back, and before its result is looked at.
    #[cfg(test)]
    on_respawned: Option<RespawnedFn>,
}

/// Go `GOOS` / `GOARCH` of this build.
pub fn go_os_arch() -> (&'static str, &'static str) {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    (os, arch)
}

/// The production pid identity (Go `gopsutilIdentity`, native.go:1041-1055).
/// Uses single-look [`look_at_pid`] so async callers never block a thread for 1 s.
pub fn os_identity(pid: i32) -> Option<(String, i64)> {
    match look_at_pid(pid) {
        LiveProcessProbe::Alive(id) => Some((id.exe_path, id.create_time_ms)),
        _ => None,
    }
}

/// Go `sendSIGTERM` / `Process.Kill` by pid (and its process group on Unix).
pub fn os_signal(pid: u32, kill: bool) -> Result<(), String> {
    signal_process_group(pid, kill)
}

impl NativeProvider {
    /// Go `NewNativeProcessProvider` (native.go:164-192).
    pub fn new(
        app_dir: &Path,
        direct: Arc<dyn DirectStart>,
        firewall: Arc<dyn NativeFirewall>,
        downloader: Arc<dyn Downloader>,
    ) -> Self {
        let base = app_dir.join("native");
        let (os, arch) = go_os_arch();
        Self {
            state_path: base.join("state.json"),
            base_dir: base,
            goos: os.into(),
            goarch: arch.into(),
            hostname: device_hostname(),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
            max_restarts: 0,
            stop_timeout: DEFAULT_NATIVE_STOP_TIMEOUT,
            identity_wait: Duration::from_secs(1),
            log_cap: NATIVE_LOG_CAP,
            max_download: MAX_DOWNLOAD_BYTES,
            max_extract: MAX_EXTRACTED_BYTES,
            log_check_interval: DEFAULT_LOG_CHECK_INTERVAL,
            adopt_poll_interval: DEFAULT_ADOPT_POLL_INTERVAL,
            gate: Gate::Without,
            alive_fn: Arc::new(is_pid_alive),
            meter: UsageMeter::default(),
            identity_fn: Arc::new(os_identity),
            signal_fn: Arc::new(os_signal),
            probe_fn: Arc::new(|pid| look_at_pid(pid).into()),
            verified_signal_fn: Arc::new(signal_verified_pid),
            default_verified_signal: true,
            on_event: Mutex::new(None),
            direct,
            may_start: None,
            catalog: None,
            firewall,
            downloader,
            locks: ServiceLocks::new(app_dir),
            list_wait: LIST_WAIT,
            procs: Mutex::new(HashMap::new()),
            #[cfg(test)]
            on_respawned: None,
        }
    }

    /// Set the question whether something may start in this data folder now, with the reason of a
    /// no. It is asked again for each start, also when an ended service runs again.
    pub fn set_may_start(&mut self, ask: impl Fn() -> Result<(), String> + Send + Sync + 'static) {
        self.may_start = Some(Box::new(ask));
    }

    /// Set where the catalog is asked for a service. Without it a program keeps the arguments that
    /// the list has.
    pub fn set_catalog(
        &mut self,
        ask: impl Fn(&str) -> Option<NativeService> + Send + Sync + 'static,
    ) {
        self.catalog = Some(Box::new(ask));
    }

    fn in_the_catalog(&self, slug: &str) -> Option<NativeService> {
        self.catalog.as_ref()?(slug)
    }

    /// The arguments of the catalog for the program of `e`, when that one runs other service types
    /// than the catalog chooses. Any other difference waits for the next deploy, and so does
    /// another version of the program: it may not know these arguments. The program can be the one
    /// for another processor, from before this app was changed for the one of this computer. The
    /// settings of the user are in the variables of the entry, and stay. An earlier version also
    /// saved an empty field there, which is the default, as in a deploy.
    fn arguments_with_other_types(&self, e: &NativeRegistryEntry) -> Option<Vec<String>> {
        let svc = self.in_the_catalog(&e.slug)?;
        let is_installed = |b: &&NativeBinary| {
            b.os == self.goos && b.sha256 == e.sha256 && b.firewall_block == e.firewall_block
        };
        let bin = svc.binaries.iter().find(is_installed)?;
        if native_node::has_the_usual_folder(e).is_err() {
            return None;
        }
        let saved = e.env.iter().filter_map(|var| var.split_once('='));
        let saved = saved.filter(|(_, value)| !value.trim().is_empty());
        let saved = saved.map(|(key, value)| (key.to_owned(), value.to_owned()));
        let env = build_native_env(&svc, &saved.collect(), &self.hostname);
        let args = launch_args(bin, &svc, &env);
        let chosen = service_types(&args)?;
        (service_types(&e.args) != Some(chosen)).then_some(args)
    }

    /// Whether this process looks after `slug`: it starts the service again when that ends.
    pub fn is_supervised(&self, slug: &str) -> bool {
        let procs = self.procs.lock().unwrap();
        procs.get(slug).is_some_and(|mp| !mp.done.is_cancelled())
    }

    fn check_direct(&self, slug: &str, leaving: Option<i64>) -> Result<(), NativeError> {
        if let Gate::Missing(why) = &self.gate {
            return Err(NativeError::Text(format!(
                "CashPilotClub does not find its own program, so it cannot start this service: {why}"
            )));
        }
        if let Some(ask) = &self.may_start {
            ask().map_err(NativeError::NotNow)?;
        }
        self.direct
            .direct_start_allowed(slug, leaving)
            .map_err(NativeError::NotDirect)
    }

    /// Whether no other node on this computer has the identity that this one would use. Whoever
    /// starts it keeps the answer until it runs. `own` is the process that ends for this start.
    fn alone(
        &self,
        slug: &str,
        bin_path: &str,
        args: &[String],
        env: &[String],
        own: Option<u32>,
    ) -> Result<Option<native_node::Alone>, NativeError> {
        native_node::alone(slug, Path::new(bin_path), args, env, own).map_err(NativeError::NotNow)
    }

    /// [`Self::alone`], asked again for a moment. A program that just ended with its node can still
    /// have the lock, and so can one that this app starts right now, until it is that program.
    async fn alone_soon(
        &self,
        slug: &str,
        bin_path: &str,
        args: &[String],
        env: &[String],
        own: Option<u32>,
    ) -> Result<Option<native_node::Alone>, NativeError> {
        ask_again(|| self.alone(slug, bin_path, args, env, own)).await
    }

    pub fn set_platform(&mut self, goos: &str, goarch: &str) {
        self.goos = goos.into();
        self.goarch = goarch.into();
    }
    pub fn set_hostname(&mut self, h: &str) {
        self.hostname = h.into();
    }
    pub fn set_alive_fn(&mut self, f: impl Fn(i32) -> bool + Send + Sync + 'static) {
        self.alive_fn = Arc::new(f);
    }
    pub fn set_identity_fn(
        &mut self,
        f: impl Fn(i32) -> Option<(String, i64)> + Send + Sync + 'static,
    ) {
        self.identity_fn = Arc::new(f);
    }
    pub fn set_signal_fn(
        &mut self,
        f: impl Fn(u32, bool) -> Result<(), String> + Send + Sync + 'static,
    ) {
        self.signal_fn = Arc::new(f);
    }
    pub fn set_probe_fn(&mut self, f: impl Fn(i32) -> ProcessProbe + Send + Sync + 'static) {
        self.probe_fn = Arc::new(f);
    }
    pub fn set_verified_signal_fn(
        &mut self,
        f: impl Fn(u32, &str, i64, bool) -> Result<(), String> + Send + Sync + 'static,
    ) {
        self.verified_signal_fn = Arc::new(f);
        self.default_verified_signal = false;
    }
    pub fn set_gate(&mut self, gate: Gate) {
        self.gate = gate;
    }
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }
    pub fn state_path(&self) -> &Path {
        &self.state_path
    }

    /// Go `SetEventRecorder` (native.go:198-200).
    pub fn set_event_recorder(&self, f: impl Fn(&str, &str, &str) + Send + Sync + 'static) {
        *self.on_event.lock().unwrap() = Some(Arc::new(f));
    }

    /// The locks of the services in this data folder. A round of the app itself only
    /// tries ([`ServiceLocks::try_lock`]) and leaves out a service that is being changed.
    pub fn locks(&self) -> &ServiceLocks {
        &self.locks
    }

    /// The lock for a change a person asked for. `name` is what they know the service as.
    /// While another change runs, this waits, and it answers with a text for that person
    /// when the wait is over. What was read before this call may be out of date after it.
    ///
    /// The lock is shared: a process that a failed start could not end keeps it until it has
    /// ended. The wait for such a process of this app is short, because it may never end.
    pub async fn lock_for_change(
        &self,
        slug: &str,
        name: &str,
        stop_timeout_seconds: i64,
    ) -> Result<Arc<ServiceLock>, NativeError> {
        let limit = USER_WAIT.max(self.grace_for(stop_timeout_seconds) + CHANGE_MARGIN);
        let deadline = tokio::time::Instant::now() + limit;
        let mut waiter = self.locks.waiter(slug);
        let mut kept_since = None;
        loop {
            match waiter.poll() {
                Ok(Some(held)) => return Ok(Arc::new(held)),
                Ok(None) => {}
                Err(e) => return Err(lock_broken(name, &e)),
            }
            let now = tokio::time::Instant::now();
            if self.child_keeps_lock(slug) {
                let since = *kept_since.get_or_insert(now);
                if now >= deadline.min(since + KILL_WAIT) {
                    return Err(not_confirmed(name, STILL_ENDS));
                }
            } else {
                kept_since = None;
                if now >= deadline {
                    return Err(NativeError::Text(ts(
                        "go.runtime.native.changeRunning",
                        &[("name", name)],
                    )));
                }
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Whether the lock of `slug` waits for the end of a child that no entry names. When no
    /// supervisor waits for that child, this ends it, and lets go of the lock once it has ended.
    fn child_keeps_lock(&self, slug: &str) -> bool {
        let Some(mp) = self.procs.lock().unwrap().get(slug).cloned() else {
            return false;
        };
        let mut g = mp.inner.lock().unwrap();
        if g.child.is_some() && g.kept.is_some() && g.kill_child(&self.signal_fn) {
            drop(g);
            // Else its supervisor says so, now that it finds no child.
            if mp.supervised.lock().unwrap().strong_count() == 0 {
                mp.done.cancel();
            }
            return false;
        }
        g.kept.is_some()
    }

    fn check_held(&self, held: &ServiceLock, slug: &str) -> Result<(), NativeError> {
        self.locks.check(held, slug).map_err(NativeError::Text)
    }

    fn emit(&self, slug: &str, event: &str, detail: &str) {
        let f = self.on_event.lock().unwrap().clone();
        if let Some(f) = f {
            f(slug, event, detail);
        }
    }

    /// Go `Status` message (native.go:310-317).
    pub fn status_message(&self) -> String {
        ts("go.runtime.native.ready", &[])
    }

    /// Go `AdminStep` (firewall_consent.go:64-80): S07's answer for a native service.
    pub fn admin_step(&self, svc: &NativeService, slug: &str) -> Result<AdminStep, NativeError> {
        let Some(bin) = svc.native_binary_for(&self.goos, &self.goarch) else {
            return Ok(AdminStep::default());
        };
        if bin.bin.is_empty() || !is_local(&bin.bin) {
            return Err(NativeError::Text(format!(
                "refusing native binary path {:?}: it must stay within the service directory",
                bin.bin
            )));
        }
        let program = self
            .base_dir
            .join(slug)
            .join(from_slash(&bin.bin))
            .to_string_lossy()
            .into_owned();
        let reg = self.read_registry()?;
        let prev = reg.entries.get(slug);
        let old = firewall::obsolete_firewall_program(
            prev.map(|e| (e.firewall_block.as_slice(), e.bin_path.as_str())),
            &program,
            &bin.firewall_block,
        );
        Ok(firewall::firewall_admin_step(
            self.firewall.as_ref(),
            slug,
            &program,
            &bin.firewall_block,
            &old,
        )?)
    }

    /// Go `hasProgram` (deploy_target.go:77-89).
    fn has_program(&self, slug: &str) -> Result<bool, NativeError> {
        if self.procs.lock().unwrap().contains_key(slug) {
            return Ok(true);
        }
        let reg = self.read_registry().map_err(|e| {
            NativeError::Text(format!(
                "{}: {e}",
                ts("go.runtime.target.registryUnread", &[])
            ))
        })?;
        Ok(reg.entries.contains_key(slug))
    }

    /// Go `Deploy` (native.go:323-404). An update waits in a staging folder until the
    /// approval is checked and the old process has stopped.
    pub async fn deploy(
        self: &Arc<Self>,
        held: &Arc<ServiceLock>,
        spec: &NativeDeploySpec,
        progress: Option<&(dyn Fn(String) + Send + Sync)>,
    ) -> Result<NativeInfo, NativeError> {
        self.check_held(held, &spec.slug)?;
        let svc = &spec.service;
        let Some(bin) = svc.native_binary_for(&self.goos, &self.goarch).cloned() else {
            return Err(NativeError::Text(ts(
                "go.runtime.native.noBinary",
                &[
                    ("name", &svc.name),
                    ("os", &self.goos),
                    ("arch", &self.goarch),
                ],
            )));
        };
        if let Some(expected) = &spec.expected_container {
            if self.has_program(&spec.slug)? {
                return Err(NativeError::NoDeployTarget(ts(
                    "go.runtime.native.noContainer",
                    &[("name", &svc.name)],
                )));
            }
            if expected != NO_CONTAINER {
                return Err(NativeError::DeployTargetChanged {
                    actual: NO_CONTAINER.into(),
                });
            }
        }
        let ends = StartEnds::of(spec);
        let slug_dir = self.base_dir.join(&spec.slug);
        let (bin_path, mut update) = self
            .ensure_binary(held, &bin, progress, &spec.cancel)
            .await?;
        let env = build_native_env(svc, &spec.env, &self.hostname);
        let args = launch_args(&bin, svc, &env);

        // Check the approval before stopping a running instance (native.go:358-372).
        let reg = self.read_registry()?;
        let prev = reg.entries.get(&spec.slug);
        let old = firewall::obsolete_firewall_program(
            prev.map(|e| (e.firewall_block.as_slice(), e.bin_path.as_str())),
            &bin_path,
            &bin.firewall_block,
        );
        let step = firewall::firewall_admin_step(
            self.firewall.as_ref(),
            &spec.slug,
            &bin_path,
            &bin.firewall_block,
            &old,
        )?;
        let may_elevate = step.approved_by(spec.admin_approval.as_ref());
        if step.needed && !may_elevate {
            return Err(FirewallError::AdminApprovalNeeded {
                slug: spec.slug.clone(),
                name: svc.name.clone(),
            }
            .into());
        }

        let was_running = if self
            .procs
            .lock()
            .unwrap()
            .get(&spec.slug)
            .is_some_and(|mp| !mp.done.is_cancelled())
        {
            true
        } else if let Some(e) = prev
            && e.desired != "stopped"
        {
            self.look(e, LOOK_AGAIN, is_certain).await != EntryOwnership::NotOurs
        } else {
            false
        };
        // The download can take minutes: a deploy that may not start any more stops nothing.
        self.check_direct(&spec.slug, spec.leaving)?;
        let vars = env_slice(&env);
        let own = was_running.then(|| self.pid_of(&spec.slug, prev)).flatten();
        self.alone_soon(&spec.slug, &bin_path, &args, &vars, own)
            .await?;
        if spec.cancel.is_cancelled() {
            return Err(NativeError::StopRequested);
        }
        let grace = self.grace_for(stop_timeout_seconds(svc));
        self.stop_internal(held, &svc.name, false, grace, &ends)
            .await?;
        if let Some(update) = &mut update
            && let Err(failed) = update.publish(held)
        {
            let mut text = failed.error.to_string();
            if !failed.restored {
                let kept = slug_dir.join(STAGING_DIR).join("old");
                text.push_str(&format!("; previous files are kept in {kept:?}"));
            }
            // The previous files are back, so the process stopped for them runs again.
            if failed.restored
                && was_running
                && !spec.cancel.is_cancelled()
                && let Err(e) = self.start_until(held, &spec.slug, &ends).await
                && e != NativeError::StopRequested
            {
                text.push_str(&format!("; the previous version did not start again: {e}"));
            }
            return Err(NativeError::Text(text));
        }
        if let Some(p) = progress {
            p(ts("go.runtime.native.starting", &[]));
        }
        let desc = RegistryDesc {
            url: bin.url.clone(),
            sha256: bin.sha256.clone(),
            archive: bin.archive.clone(),
            firewall_block: bin.firewall_block.clone(),
        };
        let mut stopped = NativeRegistryEntry {
            slug: spec.slug.clone(),
            bin_path: bin_path.clone(),
            args: args.clone(),
            env: vars.clone(),
            url: bin.url.clone(),
            sha256: bin.sha256.clone(),
            archive: bin.archive.clone(),
            firewall_block: bin.firewall_block.clone(),
            started_at: rfc3339_now(),
            desired: "stopped".into(),
            ..Default::default()
        };
        svc.resources.store(&mut stopped);
        let own = serde_json::Value::Bool(true);
        stopped.extra.insert(OWN_GROUP_FIELD.into(), own);
        let launched = async {
            if !old.is_empty() {
                let may_remove = may_elevate && !step.remove_rule_name.is_empty();
                self.firewall.remove(&spec.slug, &old, may_remove)?;
            }
            self.launch_process(
                held,
                &bin_path,
                args,
                vars,
                svc.resources.clone(),
                may_elevate && !step.rule_name.is_empty(),
                desc,
                spec.leaving,
                &ends,
            )
            .await
        };
        let mp = match launched.await {
            Ok(mp) => {
                if let Some(update) = &mut update {
                    update.keep();
                }
                mp
            }
            Err(e) => {
                // A removal takes the rule of the firewall away by the entry, so a rule never stays
                // without one.
                if !bin.firewall_block.is_empty()
                    && self.firewall.exists(&spec.slug, &bin_path).unwrap_or(true)
                    && let Err(e) = self
                        .update_entry(held, |entry| {
                            entry.get_or_insert_with(|| stopped.clone());
                        })
                        .await
                {
                    self.emit(&spec.slug, "start_error", &e.to_string());
                }
                if update.as_mut().is_some_and(|update| !update.settle()) {
                    let kept = slug_dir.join(STAGING_DIR).join("old");
                    let detail = format!("previous files are kept in {kept:?}");
                    self.emit(&spec.slug, "start_error", &detail);
                }
                // The service that was stopped for this deploy goes on as it was. After a stop by
                // the user or the end of the app this deploy starts nothing any more.
                if was_running
                    && !spec.cancel.is_cancelled()
                    && let Err(e) = self.start_until(held, &spec.slug, &ends).await
                    && e != NativeError::StopRequested
                {
                    let detail = format!("the previous version did not start again: {e}");
                    self.emit(&spec.slug, "start_error", &detail);
                }
                return Err(match e {
                    NativeError::Firewall(f) => {
                        NativeError::Firewall(firewall::name_admin_approval(f, &svc.name))
                    }
                    other => other,
                });
            }
        };
        Ok(NativeInfo {
            slug: spec.slug.clone(),
            container_id: mp.pid().unwrap_or(0).to_string(),
            name: container_name(&spec.slug),
            image: bin.url,
            status: "running".into(),
            ..Default::default()
        })
    }

    /// Go `Start` (native.go:408-437). Go starts it without its resource limits; here
    /// they come back from the registry.
    pub async fn start(
        self: &Arc<Self>,
        held: &Arc<ServiceLock>,
        slug: &str,
    ) -> Result<(), NativeError> {
        self.start_until(held, slug, &StartEnds::default()).await
    }

    async fn start_until(
        self: &Arc<Self>,
        held: &Arc<ServiceLock>,
        slug: &str,
        ends: &StartEnds,
    ) -> Result<(), NativeError> {
        self.check_held(held, slug)?;
        let mp = self.procs.lock().unwrap().get(slug).cloned();
        if let Some(mp) = &mp
            && mp.is_stopping()
            && tokio::time::timeout(KILL_WAIT, mp.done.cancelled())
                .await
                .is_err()
        {
            return Err(not_confirmed(slug, STILL_ENDS));
        }
        if let Some(mp) = mp
            && !mp.done.is_cancelled()
            && self.proc_alive(&mp)
        {
            // Another process may have saved a stop that it could not confirm.
            return match self.read_registry()?.entries.get(slug) {
                Some(e) => self.keep_running(held, e, ends).await,
                None => Ok(()),
            };
        }
        let reg = self.read_registry()?;
        let Some(e) = reg.entries.get(slug) else {
            return Err(NativeError::Text(ts(
                "go.runtime.native.notDeployed",
                &[("slug", &format!("{slug:?}"))],
            )));
        };
        if e.bin_path.is_empty() || !file_exists(Path::new(&e.bin_path)) {
            return Err(NativeError::Text(ts(
                "go.runtime.native.binaryMissing",
                &[("slug", &format!("{slug:?}"))],
            )));
        }
        if !self.is_own_child(slug, e) {
            match self.look(e, LOOK_AGAIN, is_certain).await {
                EntryOwnership::Ours => {
                    if is_starting_entry(e) {
                        if !self.gate_let_it_run(e).await {
                            return Err(not_confirmed(slug, STILL_STARTS));
                        }
                        self.complete_starting_entry(held, e, ends).await?;
                    }
                    return self.keep_running(held, e, ends).await;
                }
                EntryOwnership::Unknown(why) => return Err(not_confirmed(slug, &why)),
                EntryOwnership::NotOurs => {}
            }
        }
        self.check_installed(slug, e)?;
        let desc = RegistryDesc {
            url: e.url.clone(),
            sha256: e.sha256.clone(),
            archive: e.archive.clone(),
            firewall_block: e.firewall_block.clone(),
        };
        let args = self.arguments_with_other_types(e);
        self.launch_process(
            held,
            &e.bin_path.clone(),
            args.unwrap_or_else(|| e.args.clone()),
            e.env.clone(),
            ResourceLimits::load(e),
            false,
            desc,
            None,
            ends,
        )
        .await
        .map(|_| ())
    }

    /// The process of `slug`: the child of this app, or the one in the list.
    fn pid_of(&self, slug: &str, e: Option<&NativeRegistryEntry>) -> Option<u32> {
        let child = self.procs.lock().unwrap().get(slug).and_then(|mp| mp.pid());
        child.or_else(|| u32::try_from(e?.pid).ok())
    }

    /// The process of an entry runs and shall go on. A stop that could not be confirmed may
    /// have left the wish "stopped".
    async fn keep_running(
        &self,
        held: &ServiceLock,
        e: &NativeRegistryEntry,
        ends: &StartEnds,
    ) -> Result<(), NativeError> {
        if e.desired != "stopped" {
            return Ok(());
        }
        self.update_entry(held, |e| {
            if let Some(e) = e {
                e.desired = "running".into();
                *e = ends.with_the_stop(e);
            }
        })
        .await
    }

    /// The installed files must be the ones this entry was recorded for: a deploy can
    /// stop between its publish and its new entry, and the old arguments and firewall
    /// policy do not fit the new files. Every deploy, Go's too, has a checksum and leaves the
    /// mark. An entry without a checksum cannot be compared, so nothing starts by it. Go does not
    /// check.
    fn check_installed(&self, slug: &str, e: &NativeRegistryEntry) -> Result<(), NativeError> {
        let recorded = e.sha256.trim();
        let mark = self.base_dir.join(slug).join(VERIFIED_MARK);
        if is_hex_sha256(recorded)
            && std::fs::read_to_string(mark).is_ok_and(|m| m.trim().eq_ignore_ascii_case(recorded))
        {
            return Ok(());
        }
        Err(NativeError::Text(format!(
            "the installed files of {slug:?} are not the ones it was deployed with; deploy it again"
        )))
    }

    /// Go `Stop` (native.go:442-464).
    pub async fn stop(
        &self,
        held: &ServiceLock,
        slug: &str,
        stop_timeout_seconds: i64,
    ) -> Result<(), NativeError> {
        self.check_held(held, slug)?;
        let grace = self.grace_for(stop_timeout_seconds);
        let mut unconfirmed = None;
        let ended = match self.stop_managed(held, grace).await {
            Ok(ended) => ended,
            Err(why) => {
                unconfirmed = Some(why);
                None
            }
        };
        let ours = ended.is_some() || unconfirmed.is_some();
        // Another Desktop process may have started the service since our own child ended,
        // so what the list names is stopped too.
        if unconfirmed.is_none() {
            match self.read_registry() {
                Ok(reg) => match reg.entries.get(slug).cloned() {
                    Some(e) if ended != Some(identity_of(Some(&e))) => {
                        let resolved = match self
                            .resolve_starting_entry(held, e, &StartEnds::default())
                            .await
                        {
                            Ok(entry) => entry,
                            Err(err) => {
                                unconfirmed = Some(err.to_string());
                                NativeRegistryEntry::default()
                            }
                        };
                        if unconfirmed.is_none() {
                            unconfirmed = self.end_other(&resolved, false, grace).await.err();
                        }
                    }
                    None if !ours => {
                        return Err(NativeError::Text(ts(
                            "go.runtime.native.notRunning",
                            &[("slug", &format!("{slug:?}"))],
                        )));
                    }
                    _ => {}
                },
                Err(e) if !ours => return Err(e),
                // The write below reads it again, and says what is wrong if it still is.
                Err(_) => {}
            }
        }
        let Some(why) = unconfirmed else {
            if let Ok(list) = self.read_registry() {
                self.note_what_stays(list.entries.get(slug)).await;
            }
            return self.update_entry(held, mark_stopped).await.map_err(|e| {
                NativeError::Text(ts(
                    "go.runtime.native.stopNotSaved",
                    &[("name", slug), ("error", &e.to_string())],
                ))
            });
        };
        // Its pid stays, so that the next change looks again.
        Err(match self.want_stopped(held).await {
            Ok(()) => not_confirmed(slug, &why),
            Err(e) => not_confirmed(slug, &format!("{why}; {e}")),
        })
    }

    /// Save that the held service shall not run, and end nothing. Nobody starts it again, also when
    /// this app ends before its program did.
    pub async fn want_stopped(&self, held: &ServiceLock) -> Result<(), NativeError> {
        self.update_entry(held, |e| {
            if let Some(e) = e {
                want_no_more(e);
            }
        })
        .await
    }

    /// Go `Restart` (native.go:467-475). When `start` would refuse to bring it back, or the
    /// stop could not be confirmed, nothing is changed.
    pub async fn restart(
        self: &Arc<Self>,
        held: &Arc<ServiceLock>,
        slug: &str,
        stop_timeout_seconds: i64,
    ) -> Result<(), NativeError> {
        self.check_held(held, slug)?;
        self.check_direct(slug, None)?;
        if let Ok(reg) = self.read_registry()
            && let Some(e) = reg.entries.get(slug)
        {
            self.check_installed(slug, e)?;
            let runs = match self.is_own_child(slug, e) {
                true => true,
                false => match self.look(e, LOOK_AGAIN, is_certain).await {
                    EntryOwnership::Unknown(why) => return Err(not_confirmed(slug, &why)),
                    found => found == EntryOwnership::Ours,
                },
            };
            let own = runs.then(|| self.pid_of(slug, Some(e))).flatten();
            self.alone_soon(slug, &e.bin_path, &e.args, &e.env, own)
                .await?;
        }
        self.stop(held, slug, stop_timeout_seconds).await?;
        self.start(held, slug).await
    }

    /// Go `Remove` (native.go:489-512). Go deletes the files first. Here the rule of the firewall
    /// goes before them, so that a user who refuses that change keeps everything: the program, its
    /// entry, and a service that runs.
    pub async fn remove(
        self: &Arc<Self>,
        held: &Arc<ServiceLock>,
        slug: &str,
        stop_timeout_seconds: i64,
    ) -> Result<(), NativeError> {
        self.check_held(held, slug)?;
        let reg = self.read_registry()?;
        let e = reg.entries.get(slug).cloned();
        let ran = match &e {
            Some(e) if e.desired != "stopped" => self.ownership(e) != EntryOwnership::NotOurs,
            _ => false,
        };
        let grace = self.grace_for(stop_timeout_seconds);
        self.stop_internal(held, slug, true, grace, &StartEnds::default())
            .await?;
        if let Some(e) = &e
            && !e.firewall_block.is_empty()
            && let Err(refused) = self.firewall.remove(slug, &e.bin_path, true)
        {
            if ran && let Err(e) = self.start(held, slug).await {
                self.emit(slug, "start_error", &e.to_string());
            }
            return Err(refused.into());
        }
        match std::fs::remove_dir_all(self.base_dir.join(slug)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_text(&e)),
        }
        self.update_entry(held, |e| *e = None).await.map_err(|e| {
            NativeError::Text(ts(
                "go.runtime.native.removeNotSaved",
                &[("name", slug), ("error", &e.to_string())],
            ))
        })
    }

    /// Go `Logs` (native.go:517-519).
    pub fn logs(&self, slug: &str, lines: usize) -> String {
        read_log_tail(&self.base_dir.join(slug).join("log"), lines)
    }

    /// Go `List` (native.go:537-588), sorted by slug. It measures nothing: see [`Self::measured`].
    pub fn list(&self) -> Result<Vec<NativeInfo>, NativeError> {
        self.list_with(false)
    }

    /// The list, with the processor and the memory of each program that runs. The processor is
    /// the mean since the look before, so the first look at a program has none.
    pub fn measured(&self) -> Result<Vec<NativeInfo>, NativeError> {
        let list = self.list_with(true)?;
        let running = list.iter().filter(|p| p.status == "running");
        let pids: Vec<u32> = running
            .filter_map(|p| p.container_id.parse().ok())
            .collect();
        self.meter.keep_only(&pids);
        Ok(list)
    }

    fn list_with(&self, measure: bool) -> Result<Vec<NativeInfo>, NativeError> {
        let reg = self.read_registry()?;
        let mut out = Vec::with_capacity(reg.entries.len());
        for (slug, e) in &reg.entries {
            let _ = slug;
            // What cannot be identified may still run, so it is not called stopped.
            let owner = self.ownership(e);
            let alive = owner != EntryOwnership::NotOurs;
            let mut info = NativeInfo {
                slug: e.slug.clone(),
                container_id: e.pid.to_string(),
                name: container_name(&e.slug),
                image: e.url.clone(),
                status: if alive { "running" } else { "stopped" }.into(),
                ..Default::default()
            };
            // Until its start is confirmed, the process is not the program yet, or does not run.
            if measure
                && owner == EntryOwnership::Ours
                && !e.extra.contains_key(WANTED_FIELD)
                && let Ok(pid) = u32::try_from(e.pid)
            {
                let usage = self.meter.measure(pid);
                // The number can be somebody else's since the look at the owner.
                if self.ownership(e) == EntryOwnership::Ours {
                    info.usage = usage;
                }
            }
            out.push(info);
        }
        Ok(out)
    }

    /// Go `launchProcess` (native.go:602-648).
    #[allow(clippy::too_many_arguments)]
    async fn launch_process(
        self: &Arc<Self>,
        held: &Arc<ServiceLock>,
        bin_path: &str,
        args: Vec<String>,
        env: Vec<String>,
        res: ResourceLimits,
        may_elevate: bool,
        desc: RegistryDesc,
        leaving: Option<i64>,
        ends: &StartEnds,
    ) -> Result<Arc<Managed>, NativeError> {
        let slug = held.slug();
        // Fail closed: a binary that declares firewall_block never runs without its rule.
        if !desc.firewall_block.is_empty() {
            self.firewall
                .ensure(slug, bin_path, &desc.firewall_block, may_elevate)?;
        }
        let mp = Arc::new(Managed {
            slug: slug.to_owned(),
            bin_path: bin_path.to_owned(),
            args,
            env,
            res,
            log: Arc::new(RotatingLog::new(
                self.base_dir.join(slug).join("log"),
                self.log_cap,
            )),
            inner: Mutex::new(ManagedInner {
                pid: None,
                child: None,
                adopted: false,
                detaching: false,
                job: None,
                stopping: false,
                grace: Duration::ZERO,
                recorded: None,
                kept: None,
            }),
            stop: CancellationToken::new(),
            done: CancellationToken::new(),
            supervised: Mutex::default(),
            lock_failure_sent: AtomicBool::new(false),
            log_failure_sent: AtomicBool::new(false),
        });
        if let Gate::Through(gate) = &self.gate {
            if let Err(e) = self
                .start_and_record_via_gate(gate, held, &mp, &desc, leaving, ends)
                .await
            {
                if mp.pid().is_some() {
                    self.keep_ending(&mp);
                }
                mp.log.close();
                return Err(e);
            }
        } else {
            let ended = ends
                .cancel
                .is_cancelled()
                .then_some(NativeError::StopRequested);
            if let Err(e) = ended.map_or_else(|| self.start_once(held, &mp, leaving), Err) {
                mp.log.close();
                return Err(e);
            }
            let record = self.persist_running(held, &mp, &desc, ends);
            if let Err(e) = self.recorded(held, &mp, record).await {
                if mp.pid().is_some() {
                    self.keep_ending(&mp);
                }
                mp.log.close();
                return Err(e);
            }
        }
        // Whoever looks after the services settles the start first, and then takes the program over.
        if mp.still_starts() {
            mp.log.close();
            return Ok(mp);
        }
        self.procs
            .lock()
            .unwrap()
            .insert(slug.to_owned(), Arc::clone(&mp));
        self.spawn_supervisor(&mp);
        Ok(mp)
    }

    /// The guard is made here and not in the task: a runtime that ends can drop the task before
    /// it ran for the first time, and then too no stop may wait for ever.
    fn spawn_supervisor(self: &Arc<Self>, mp: &Arc<Managed>) {
        let done = {
            let mut supervised = mp.supervised.lock().unwrap();
            supervised.upgrade().unwrap_or_else(|| {
                let done = Arc::new(mp.done.clone().drop_guard());
                *supervised = Arc::downgrade(&done);
                done
            })
        };
        tokio::spawn(Arc::clone(self).supervise(Arc::clone(mp), done));
    }

    /// A new child that no entry names was killed and has not ended in time. Its supervisor
    /// waits for it from now on, so this app still knows it and starts nothing beside it.
    fn keep_ending(self: &Arc<Self>, mp: &Arc<Managed>) {
        mp.begin_stop(Duration::ZERO);
        self.procs
            .lock()
            .unwrap()
            .insert(mp.slug.clone(), Arc::clone(mp));
        // Without a runtime the app is about to end; never leave `done` open.
        if tokio::runtime::Handle::try_current().is_ok() {
            self.spawn_supervisor(mp);
        } else {
            mp.done.cancel();
        }
    }

    /// Run `record`, which writes the new child of `mp` into the registry. A child that the
    /// registry does not name would outlive the app untracked, so when that fails it is
    /// killed, also when this is dropped. It has ended before this returns, or `mp` still has
    /// it after [`KILL_WAIT`], and the lock of the service with it.
    async fn recorded(
        self: &Arc<Self>,
        held: &Arc<ServiceLock>,
        mp: &Arc<Managed>,
        record: impl Future<Output = Result<(), NativeError>>,
    ) -> Result<(), NativeError> {
        let mut unrecorded = Unrecorded(Some((self, mp, held)));
        let done = record.await;
        if done.is_err() {
            let deadline = Instant::now() + KILL_WAIT;
            while !mp.kill_child(&self.signal_fn) {
                if Instant::now() >= deadline {
                    mp.keep(held);
                    break;
                }
                tokio::time::sleep(KILL_POLL).await;
            }
        }
        unrecorded.0 = None;
        done
    }

    /// Go `startOnce` (native.go:652-673): execs the process, refusing after a Stop. The only
    /// place that starts one, so also where the service must be allowed to run from this
    /// computer's own IP.
    fn start_once(
        &self,
        held: &ServiceLock,
        mp: &Managed,
        leaving: Option<i64>,
    ) -> Result<(), NativeError> {
        self.check_direct(held.slug(), leaving)?;
        let alone = self.alone(held.slug(), &mp.bin_path, &mp.args, &mp.env, None)?;
        let args = arguments(alone.as_ref(), &mp.args);
        let mut g = mp.inner.lock().unwrap();
        if g.stopping {
            return Err(NativeError::StopRequested);
        }
        // Direct append-mode log file (0600) so the child survives when this CashPilot
        // process exits or detaches (no broken pipe).
        if let Some(parent) = mp.log.path.parent() {
            create_dir_all_mode(parent).map_err(|e| io_text(&e))?;
        }
        self.note_cut(mp, rotate_log_if_needed(&mp.log.path, self.log_cap));
        let out_file = open_append(&mp.log.path).map_err(|e| io_text(&e))?;
        let err_file = out_file.try_clone().map_err(|e| io_text(&e))?;

        let mut cmd = tokio::process::Command::new(&mp.bin_path);
        cmd.args(args)
            .envs(mp.env.iter().filter_map(|kv| kv.split_once('=')))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(out_file))
            .stderr(std::process::Stdio::from(err_file))
            .kill_on_drop(false);
        configure_detached_process_group(cmd.as_std_mut());
        let child = cmd.spawn().map_err(|e| {
            NativeError::Text(format!("fork/exec {}: {}", mp.bin_path, errno_text(&e)))
        })?;
        let pid = child.id();
        #[cfg(windows)]
        let job = child
            .raw_handle()
            .and_then(|child| NativeJob::of_handle(child).ok());
        #[cfg(not(windows))]
        let job = None;
        if let Some(pid) = pid {
            apply_native_resource_limits(pid, &mp.res);
        }
        g.pid = pid;
        g.child = Some(child);
        g.job = job;
        g.adopted = false;
        Ok(())
    }

    /// Go `supervise` (native.go:680-744).
    /// `_done` says that it has ended, also when it is dropped.
    async fn supervise(self: Arc<Self>, mp: Arc<Managed>, _done: Arc<DropGuard>) {
        let mut backoff = self.backoff_min;
        let mut restarts: u32 = 0;
        let mut last_err: Option<NativeError> = None;
        let mut told = String::new();
        loop {
            let (child, adopted_entry) = {
                let mut g = mp.inner.lock().unwrap();
                let child = g.child.take();
                let adopted = if child.is_none() && g.adopted {
                    g.recorded.clone()
                } else {
                    None
                };
                (child, adopted)
            };
            let run_start = Instant::now();
            let had = child.is_some() || adopted_entry.is_some();
            let mut wait_detail = String::new();
            if let Some(c) = child {
                let detached = match self.run_child(&mp, c).await {
                    ChildOutcome::Exited(Ok(st)) => {
                        wait_detail = exit_detail(&st);
                        false
                    }
                    ChildOutcome::Exited(Err(e)) => {
                        wait_detail = format!("exited: {e}");
                        false
                    }
                    ChildOutcome::Detached => true,
                };
                if detached {
                    return;
                }
                let mut g = mp.inner.lock().unwrap();
                g.pid = None;
                g.child = None;
                g.job = None;
                // The service is free again, also for the restart below.
                g.kept = None;
            } else if let Some(entry) = adopted_entry {
                match self.watch_adopted(&mp, &entry).await {
                    AdoptedOutcome::Detached => return,
                    AdoptedOutcome::Stopped => {
                        let mut g = mp.inner.lock().unwrap();
                        g.pid = None;
                        g.adopted = false;
                        return;
                    }
                    AdoptedOutcome::StopFailed => {
                        // Still running; keep pid so stop_managed knows exit wasn't confirmed.
                        return;
                    }
                    AdoptedOutcome::Exited => {
                        wait_detail = "exited (adopted process)".to_owned();
                        let mut g = mp.inner.lock().unwrap();
                        g.pid = None;
                        g.adopted = false;
                    }
                }
            }
            if mp.is_stopping() {
                return;
            }
            if had {
                self.emit(&mp.slug, "process_error", &wait_detail);
            }
            restarts += 1;
            if self.max_restarts > 0 && restarts > self.max_restarts {
                let mut detail = format!("gave up after {} restarts", self.max_restarts);
                if let Some(e) = &last_err {
                    detail.push_str(&format!(": {e}"));
                }
                self.emit(&mp.slug, "restart_error", &detail);
                return;
            }
            if had && run_start.elapsed() >= self.backoff_max {
                backoff = self.backoff_min;
            }
            tokio::select! {
                _ = mp.stop.cancelled() => return,
                _ = tokio::time::sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(self.backoff_max);
            let respawned = self.respawn(&mp).await;
            #[cfg(test)]
            if let Some(f) = &self.on_respawned {
                f(&mp);
            }
            match respawned {
                // The next round first waits for a child that could not be recorded and has
                // not ended yet.
                Err(e) => {
                    if let NativeError::NotDirect(why) = &e
                        && told != why.message
                    {
                        self.emit(&mp.slug, "restart_error", &why.message);
                        told.clone_from(&why.message);
                    }
                    last_err = Some(e);
                    continue;
                }
                Ok(false) => {
                    self.retire(&mp);
                    return;
                }
                Ok(true) => {
                    told.clear();
                    self.emit(&mp.slug, "restarted", "native supervisor respawn");
                }
            }
        }
    }

    /// Go `gracefulKill` (native.go:976-989): waits until the child has ended, and ends it
    /// when a stop asks for that. The pid of a child belongs to it until its parent has
    /// waited for it. That happens only here, so no signal can reach another process.
    /// Periodically rotates the direct log file while the child runs.
    ///
    /// On Unix, waits for the leader via `waitid(WNOWAIT)` before reaping so its PID/PGID stay
    /// pinned while we SIGKILL any surviving helper children in its process group (both on stop
    /// and after a crash before restart). On Windows, terminates the explicit Job Object first.
    async fn run_child(&self, mp: &Managed, child: tokio::process::Child) -> ChildOutcome {
        let mut waited = Waited(mp, Some(child));
        let child = waited.1.as_mut().expect("just put there");
        // Nobody else can end this one: a stop does not get the service before its end.
        while mp.inner.lock().unwrap().kept.is_some() {
            if let Some(job) = &mp.inner.lock().unwrap().job {
                let _ = job.terminate();
            }
            if let Some(pid) = child.id() {
                let _ = (self.signal_fn)(pid, true);
            }
            let ended = tokio::time::timeout(LOOK_AGAIN, child.wait()).await;
            let is_empty = |job: &NativeJob| job.is_empty();
            if let Ok(Ok(ended)) = ended
                && mp.inner.lock().unwrap().job.as_ref().is_none_or(is_empty)
            {
                return ChildOutcome::Exited(Ok(ended));
            }
            tokio::time::sleep(LIST_POLL).await;
        }
        let log_interval = self.log_check_interval.max(Duration::from_millis(10));
        let mut last_log_check = Instant::now();
        let leader_exited_on_own = loop {
            if last_log_check.elapsed() >= log_interval {
                self.cut_log(mp).await;
                last_log_check = Instant::now();
            }
            #[cfg(unix)]
            {
                if let Some(pid) = child.id()
                    && cashpilot_desktop_runtime::process_probe::wait_child_no_reap(pid)
                        .unwrap_or(false)
                {
                    break true;
                }
                let poll = Duration::from_millis(10).min(log_interval);
                tokio::select! {
                    biased;
                    _ = mp.stop.cancelled() => break false,
                    _ = tokio::time::sleep(poll) => {}
                }
            }
            #[cfg(not(unix))]
            {
                tokio::select! {
                    biased;
                    ended = child.wait() => {
                        if let Some(job) = &mp.inner.lock().unwrap().job {
                            let _ = job.terminate();
                        }
                        return ChildOutcome::Exited(ended);
                    }
                    _ = mp.stop.cancelled() => break false,
                    _ = tokio::time::sleep(log_interval) => {}
                }
            }
        };
        if leader_exited_on_own {
            // Leader crashed/exited on its own; sweep any remaining helpers in its group/job
            // while the leader's PID/PGID is still pinned (unreaped zombie on Unix).
            if let Some(job) = &mp.inner.lock().unwrap().job {
                let _ = job.terminate();
            }
            #[cfg(unix)]
            if let Some(pid) = child.id() {
                let _ = cashpilot_desktop_runtime::process_probe::kill_group_of_ended_child(pid);
            }
            return ChildOutcome::Exited(child.wait().await);
        }
        if mp.inner.lock().unwrap().detaching {
            // Drop the Child handle (kill_on_drop(false)) and NativeJob (no KILL_ON_JOB_CLOSE)
            // without signalling the process so it continues running after handover/exit.
            let _ = waited.1.take();
            return ChildOutcome::Detached;
        }
        let grace = mp.inner.lock().unwrap().grace;
        // On Windows, terminate the explicit Job Object FIRST so child helpers are terminated
        // together with the leader (before TerminateProcess hits only the leader).
        if let Some(job) = &mp.inner.lock().unwrap().job {
            let _ = job.terminate();
        }
        if let Some(pid) = child.id() {
            #[cfg(unix)]
            {
                let mut leader_exited_on_term = false;
                if (self.signal_fn)(pid, false).is_ok() {
                    let deadline = Instant::now() + grace;
                    while Instant::now() < deadline {
                        if cashpilot_desktop_runtime::process_probe::wait_child_no_reap(pid)
                            .unwrap_or(false)
                        {
                            leader_exited_on_term = true;
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
                if leader_exited_on_term {
                    // Leader exited cleanly on SIGTERM; sweep any surviving helper children in its
                    // process group while the unreaped zombie still pins PID/PGID.
                    let _ =
                        cashpilot_desktop_runtime::process_probe::kill_group_of_ended_child(pid);
                } else {
                    // Leader did not exit within grace; escalate to SIGKILL on leader + group.
                    let _ = (self.signal_fn)(pid, true);
                }
            }
            #[cfg(not(unix))]
            {
                if (self.signal_fn)(pid, false).is_ok() {
                    tokio::select! {
                        biased;
                        ended = child.wait() => return ChildOutcome::Exited(ended),
                        _ = tokio::time::sleep(grace) => {}
                    }
                }
                let _ = (self.signal_fn)(pid, true);
            }
        }
        ChildOutcome::Exited(child.wait().await)
    }

    /// Say it when a program has ended and others that it started still run. They get no signal:
    /// nobody can say for sure that they are its own. Its number can belong to somebody else by
    /// now, and with it the group, and any program can have the lock of its identity open.
    async fn note_what_stays(&self, entry: Option<&NativeRegistryEntry>) {
        let Some(entry) = entry else {
            return;
        };
        // One that just got its signal with the group can still have the lock for a moment.
        let who = || native_node::who_has_the_lock(&entry.slug, &entry.args, &entry.env);
        let nobody = ask_again(|| match who() {
            named if named.is_empty() => Ok(named),
            named => Err(named),
        });
        let (Ok(named) | Err(named)) = nobody.await;
        if !named.is_empty() {
            let detail = format!("still running with its identity: {}", named.join(", "));
            self.emit(&entry.slug, "left_running", &detail);
        }
        #[cfg(unix)]
        {
            let group = u32::try_from(entry.pid).unwrap_or_default();
            if named.is_empty()
                && is_own_group_entry(entry)
                && matches!((self.probe_fn)(entry.pid), ProcessProbe::NotFound)
                && cashpilot_desktop_runtime::process_probe::group_has_somebody(group)
            {
                let detail =
                    format!("programs that it started may still run (process group {group})");
                self.emit(&entry.slug, "left_running", &detail);
            }
        }
    }

    /// Keep the log small. It says once when that does not work.
    async fn cut_log(&self, mp: &Managed) {
        let (path, cap) = (mp.log.path.clone(), self.log_cap);
        let cut = tokio::task::spawn_blocking(move || rotate_log_if_needed(&path, cap)).await;
        self.note_cut(mp, cut.unwrap_or_else(|e| Err(io::Error::other(e))));
    }

    fn note_cut(&self, mp: &Managed, cut: io::Result<bool>) {
        let failed = cut.err();
        let known = mp
            .log_failure_sent
            .swap(failed.is_some(), Ordering::Relaxed);
        if let Some(e) = failed.filter(|_| !known) {
            let detail = format!("its log cannot be cut, so it grows: {}", io_text(&e));
            self.emit(&mp.slug, "log_error", &detail);
        }
    }

    /// Supervise an already-running process adopted from `native/state.json`.
    async fn watch_adopted(&self, mp: &Managed, entry: &NativeRegistryEntry) -> AdoptedOutcome {
        let poll = self.adopt_poll_interval.max(Duration::from_millis(10));
        let log_interval = self.log_check_interval.max(Duration::from_millis(10));
        let mut last_log_check = Instant::now();
        loop {
            if last_log_check.elapsed() >= log_interval {
                self.cut_log(mp).await;
                last_log_check = Instant::now();
            }
            match self.ownership(entry) {
                EntryOwnership::NotOurs => {
                    if let Some(job) = &mp.inner.lock().unwrap().job {
                        let _ = job.terminate();
                    }
                    self.note_what_stays(Some(entry)).await;
                    return AdoptedOutcome::Exited;
                }
                EntryOwnership::Ours | EntryOwnership::Unknown(_) => {}
            }
            tokio::select! {
                biased;
                _ = mp.stop.cancelled() => break,
                _ = tokio::time::sleep(poll) => {}
            }
        }
        if mp.inner.lock().unwrap().detaching {
            return AdoptedOutcome::Detached;
        }
        let grace = mp.inner.lock().unwrap().grace;
        // On Windows terminate any attached explicit Job Object first (no KILL_ON_JOB_CLOSE).
        if let Some(job) = &mp.inner.lock().unwrap().job {
            let _ = job.terminate();
        }
        match self.end_other(entry, false, grace).await {
            // The stop that asked for it says what still runs.
            Ok(()) => AdoptedOutcome::Stopped,
            Err(_) => AdoptedOutcome::StopFailed,
        }
    }

    /// Go `respawn` (native.go:753-771): under the service's lock, waiting at most
    /// [`HELD_CHANGE_BOUND`] and no longer than this process's own stop. The wish to run
    /// is read after the wait, not before it.
    async fn respawn(self: &Arc<Self>, mp: &Arc<Managed>) -> Result<bool, NativeError> {
        let deadline = Instant::now() + HELD_CHANGE_BOUND;
        let mut waiter = self.locks.waiter(&mp.slug);
        let held = loop {
            match waiter.poll() {
                Ok(Some(held)) => break Arc::new(held),
                Ok(None) if Instant::now() < deadline => {}
                Ok(None) => {
                    return Err(NativeError::Text(
                        LockError::TimeOver {
                            slug: mp.slug.clone(),
                        }
                        .to_string(),
                    ));
                }
                // Waiting does not cure it, and without the lock nothing may start.
                Err(e) => {
                    let e = lock_broken(&mp.slug, &e);
                    if !mp.lock_failure_sent.swap(true, Ordering::Relaxed) {
                        self.emit(&mp.slug, "restart_error", &e.to_string());
                    }
                    return Err(e);
                }
            }
            tokio::select! {
                _ = mp.stop.cancelled() => return Err(NativeError::Text("context canceled".into())),
                _ = tokio::time::sleep(POLL_INTERVAL) => {}
            }
        };
        mp.lock_failure_sent.store(false, Ordering::Relaxed);
        self.respawn_held(&held, mp).await
    }

    /// Go `respawnHeld` (native.go:779-820). `false` means that the service was stopped,
    /// removed or started anew since the exit, so this process has nothing left to run.
    async fn respawn_held(
        self: &Arc<Self>,
        held: &Arc<ServiceLock>,
        mp: &Arc<Managed>,
    ) -> Result<bool, NativeError> {
        self.check_held(held, &mp.slug)?;
        let current = self
            .procs
            .lock()
            .unwrap()
            .get(&mp.slug)
            .is_some_and(|m| Arc::ptr_eq(m, mp));
        if !current {
            return Ok(false);
        }
        let reg = self.read_registry()?;
        let e = reg.entries.get(&mp.slug);
        let Some(e) = e.filter(|e| e.desired != "stopped") else {
            return Ok(false);
        };
        // Not the pid and start time alone: a child that ended before it was identified has
        // neither, and the entry of a newer start can look the same.
        if mp.inner.lock().unwrap().recorded.as_ref() != Some(e) {
            return Ok(false);
        }
        if e.create_time == 0 && e.pid > 0 && (self.alive_fn)(e.pid) {
            return Ok(false);
        }
        // It runs, or nobody can tell: a second one never starts. Whoever looks after the services
        // finds it again by the list.
        if self.ownership(e) != EntryOwnership::NotOurs {
            return Ok(false);
        }
        // An update that failed after its new files were in place left the old entry.
        self.check_installed(&mp.slug, e)?;
        // The rule can have been deleted since the last start. As in each start, the program does not
        // run without it. Who looks after the services tries again, until the rule is back.
        if !e.firewall_block.is_empty()
            && let Err(why) = self
                .firewall
                .ensure(&mp.slug, &e.bin_path, &e.firewall_block, false)
        {
            return Ok(self.waits_for_a_yes(mp, &why.to_string()));
        }
        if let Gate::Through(gate) = &self.gate {
            let desc = RegistryDesc {
                url: e.url.clone(),
                sha256: e.sha256.clone(),
                archive: e.archive.clone(),
                firewall_block: e.firewall_block.clone(),
            };
            match self
                .start_and_record_via_gate(gate, held, mp, &desc, None, &StartEnds::default())
                .await
            {
                Err(NativeError::NotDirect(why)) if !why.is_unknown() => {
                    self.emit(&mp.slug, "restart_error", &format!("kept stopped: {why}"));
                    if let Err(e) = self.update_entry(held, mark_stopped).await {
                        let detail = format!("it is stopped, but that could not be recorded: {e}");
                        self.emit(&mp.slug, "restart_error", &detail);
                    }
                    return Ok(false);
                }
                Err(NativeError::NotNow(why)) => return Ok(self.waits_for_a_yes(mp, &why)),
                res => res?,
            }
            // Who looks after the services settles it first.
            return Ok(!mp.still_starts());
        }
        match self.start_once(held, mp, None) {
            // Not a crash that another try can mend: it stays stopped until the user starts it. What
            // could only not be read says nothing about that, and is asked again.
            Err(NativeError::NotDirect(why)) if !why.is_unknown() => {
                self.emit(&mp.slug, "restart_error", &format!("kept stopped: {why}"));
                if let Err(e) = self.update_entry(held, mark_stopped).await {
                    let detail = format!("it is stopped, but that could not be recorded: {e}");
                    self.emit(&mp.slug, "restart_error", &detail);
                }
                return Ok(false);
            }
            Err(NativeError::NotNow(why)) => return Ok(self.waits_for_a_yes(mp, &why)),
            started => started?,
        }
        // A child that has not ended when this fails is still the one of this supervisor.
        self.recorded(held, mp, self.update_pid(held, mp, e.clone()))
            .await?;
        Ok(true)
    }

    /// It may not start now, and that is no crash: the wish stays "running", and whoever looks
    /// after the services asks again later. Answers that this supervisor has nothing left to do.
    fn waits_for_a_yes(&self, mp: &Managed, why: &str) -> bool {
        self.emit(&mp.slug, "restart_error", why);
        false
    }

    /// Go `retire` (native.go:825-832).
    fn retire(&self, mp: &Arc<Managed>) {
        let mut procs = self.procs.lock().unwrap();
        if procs.get(&mp.slug).is_some_and(|m| Arc::ptr_eq(m, mp)) {
            procs.remove(&mp.slug);
        }
        drop(procs);
        mp.log.close();
    }

    /// Go `graceFor` (native.go:843-848).
    pub fn grace_for(&self, seconds: i64) -> Duration {
        if seconds > 0 {
            Duration::from_secs(seconds as u64)
        } else {
            self.stop_timeout
        }
    }

    /// Go `stopManaged` (native.go:853-868). Answers how the registry knew the child that
    /// has ended now, or an empty identity when its supervisor went away before that.
    ///
    /// Bounds the wait to `grace + KILL_WAIT` and keeps the entry in `self.procs` until
    /// termination is confirmed, so a cancelled or timed-out stop never forgets an ending child.
    async fn stop_managed(
        &self,
        held: &ServiceLock,
        grace: Duration,
    ) -> Result<Option<ProcIdentity>, String> {
        let Some(mp) = self.procs.lock().unwrap().get(held.slug()).cloned() else {
            return Ok(None);
        };
        mp.begin_stop(grace);
        let limit = grace.saturating_add(KILL_WAIT);
        if tokio::time::timeout(limit, mp.done.cancelled())
            .await
            .is_err()
        {
            return Err(STILL_ENDS.to_owned());
        }
        {
            let mut procs = self.procs.lock().unwrap();
            if procs.get(held.slug()).is_some_and(|m| Arc::ptr_eq(m, &mp)) {
                procs.remove(held.slug());
            }
        }
        mp.log.close();
        let g = mp.inner.lock().unwrap();
        Ok(Some(if g.pid.is_none() {
            identity_of(g.recorded.as_ref())
        } else {
            ProcIdentity::default()
        }))
    }

    /// Go `stopInternal` (native.go:874-888). When it fails, our own child was
    /// not touched unless its supervisor is gone, and the caller changes nothing.
    async fn stop_internal(
        &self,
        held: &ServiceLock,
        name: &str,
        force: bool,
        grace: Duration,
        ends: &StartEnds,
    ) -> Result<(), NativeError> {
        // Not only without a child of our own: see `stop`.
        let reg = self.read_registry()?;
        let e = reg.entries.get(held.slug());
        let own = e.is_some_and(|e| self.is_own_child(held.slug(), e));
        let mut ended = None;
        if own {
            ended = self
                .stop_managed(held, grace)
                .await
                .map_err(|why| not_confirmed(name, &why))?;
        }
        if let Some(e) = e.cloned()
            && ended != Some(identity_of(Some(&e)))
        {
            let resolved = self
                .resolve_starting_entry(held, e, ends)
                .await
                .map_err(|err| not_confirmed(name, &err.to_string()))?;
            let done = self.end_other(&resolved, force, grace).await;
            done.map_err(|why| not_confirmed(name, &why))?;
        }
        self.stop_managed(held, grace)
            .await
            .map_err(|why| not_confirmed(name, &why))?;
        self.note_what_stays(e).await;
        Ok(())
    }

    /// Go `procAlive` (native.go:891-898).
    fn proc_alive(&self, mp: &Managed) -> bool {
        // Without its supervisor nobody waits for the child, so its pid can be given away.
        !mp.done.is_cancelled() && mp.pid().is_some_and(|pid| (self.alive_fn)(pid as i32))
    }

    /// Whether the registry names the child that this process supervises, or one that it saw
    /// end. A child whose supervisor is gone is looked at like that of any other process.
    fn is_own_child(&self, slug: &str, e: &NativeRegistryEntry) -> bool {
        let procs = self.procs.lock().unwrap();
        procs.get(slug).is_some_and(|mp| {
            let g = mp.inner.lock().unwrap();
            identity_of(g.recorded.as_ref()) == identity_of(Some(e))
                && (g.pid.is_none() || !mp.done.is_cancelled())
        })
    }

    /// Whether the process of an entry is the one the entry was written for.
    ///
    /// Supports:
    /// - `starting: true` entries from `--native-gate`: `(pid, create_time)` (or Linux
    ///   `bootId` + `startTicks`) proves ownership even while `exe_path` transitions from
    ///   the gate to the service program. On Windows the entry names the service program from
    ///   the start. Nothing is looked for by its path.
    /// - Linux `bootId` + `startTicks`: survives wall-clock changes (`btime` shifts).
    fn ownership(&self, e: &NativeRegistryEntry) -> EntryOwnership {
        let starting = is_starting_entry(e);
        let boot_ticks = load_boot_ticks(e);
        if starting {
            if e.pid <= 0 {
                return EntryOwnership::NotOurs;
            }
            return match (self.probe_fn)(e.pid) {
                ProcessProbe::NotFound => EntryOwnership::NotOurs,
                ProcessProbe::Alive(live) => {
                    if let Some((rec_boot, rec_ticks)) = boot_ticks
                        && let LiveProcessProbe::Alive(raw) = look_at_pid(e.pid)
                        && let Some(same) = linux_same_boot_ticks(
                            rec_boot,
                            rec_ticks,
                            raw.boot_id.as_deref(),
                            raw.start_ticks,
                        )
                    {
                        return if same {
                            EntryOwnership::Ours
                        } else {
                            EntryOwnership::NotOurs
                        };
                    }
                    if e.create_time != 0 && live.create_time_ms == e.create_time {
                        EntryOwnership::Ours
                    } else if e.create_time != 0 {
                        // Another process has its number.
                        EntryOwnership::NotOurs
                    } else {
                        EntryOwnership::Unknown(format!(
                            "starting entry for pid {} has no createTime",
                            e.pid
                        ))
                    }
                }
                ProcessProbe::Unreadable {
                    create_time_ms: Some(live_ct),
                    ..
                } if e.create_time != 0 && live_ct != e.create_time => EntryOwnership::NotOurs,
                ProcessProbe::Unreadable { reason, .. } => EntryOwnership::Unknown(reason),
            };
        }

        if let Some((rec_boot, rec_ticks)) = boot_ticks
            && e.pid > 0
            && let LiveProcessProbe::Alive(raw) = look_at_pid(e.pid)
            && let Some(same) =
                linux_same_boot_ticks(rec_boot, rec_ticks, raw.boot_id.as_deref(), raw.start_ticks)
        {
            if !same {
                return EntryOwnership::NotOurs;
            }
            // Monotonic (boot_id, start_ticks) matched even if wall-clock create_time_ms shifted.
            let adjusted_probe = |pid: i32| match (self.probe_fn)(pid) {
                ProcessProbe::Alive(mut live) if pid == e.pid => {
                    live.create_time_ms = e.create_time;
                    ProcessProbe::Alive(live)
                }
                other => other,
            };
            return entry_ownership(e, &adjusted_probe, &|pid| match adjusted_probe(pid) {
                ProcessProbe::Alive(_) => PidLiveness::Alive,
                ProcessProbe::NotFound => PidLiveness::NotFound,
                ProcessProbe::Unreadable { reason, .. } => PidLiveness::Unknown(reason),
            });
        }

        entry_ownership(e, &*self.probe_fn, &|pid| match (self.probe_fn)(pid) {
            ProcessProbe::Alive(_) => PidLiveness::Alive,
            ProcessProbe::NotFound => PidLiveness::NotFound,
            ProcessProbe::Unreadable { reason, .. } => PidLiveness::Unknown(reason),
        })
    }

    /// [`Self::ownership`], again and again until `enough` or until `limit` is over.
    async fn look(
        &self,
        e: &NativeRegistryEntry,
        limit: Duration,
        enough: fn(&EntryOwnership) -> bool,
    ) -> EntryOwnership {
        let deadline = Instant::now() + limit;
        loop {
            let found = self.ownership(e);
            if enough(&found) || Instant::now() >= deadline {
                return found;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Go `processIdentity` (native.go:924-933).
    fn process_identity(&self, pid: i32) -> (String, i64) {
        if pid <= 0 {
            return (String::new(), 0);
        }
        (self.identity_fn)(pid).unwrap_or_default()
    }

    /// The identity of the child that was just started. On Linux a start can return a moment
    /// before the child shows its own program, and until then it shows this one. That path is
    /// never recorded: the entry would not be ours at the next app start. When it stays, that is
    /// an error, and the caller ends its child, so no process is left without a record.
    async fn child_identity(&self, pid: i32, bin_path: &str) -> Result<(String, i64), NativeError> {
        let own = self.process_identity(std::process::id() as i32).0;
        let file = |path: &str| std::fs::canonicalize(path).ok();
        let runs_this = !own.is_empty() && file(&own).is_some_and(|f| file(bin_path) == Some(f));
        let deadline = Instant::now() + self.identity_wait;
        loop {
            let found = self.process_identity(pid);
            if !found.0.is_empty() {
                if found.0 != own || runs_this {
                    return Ok(found);
                }
            } else if !matches!((self.probe_fn)(pid), ProcessProbe::Unreadable { .. }) {
                return Ok(found);
            }
            if Instant::now() >= deadline {
                if !found.0.is_empty() && found.0 == own && !runs_this {
                    return Err(NativeError::Text(format!(
                        "the new process of {bin_path} did not show its own program, so it was stopped; try again"
                    )));
                }
                return Ok(found);
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// A child that has ended before it could be identified leaves no pid in the list. It
    /// would name another process soon. Retries asynchronously when single-look `probe_fn`
    /// reports `Unreadable` on a process that is mid-exit.
    async fn pid_to_record_async(&self, pid: i32, create_time: i64) -> i32 {
        if create_time != 0 {
            return pid;
        }
        let deadline = Instant::now() + LOOK_AGAIN;
        loop {
            match (self.probe_fn)(pid) {
                ProcessProbe::NotFound => return 0,
                ProcessProbe::Alive(_) => return pid,
                ProcessProbe::Unreadable { .. } => {
                    if Instant::now() >= deadline {
                        return pid;
                    }
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
            }
        }
    }

    /// End the process of an entry that is not our own child, and wait until it has ended.
    /// It gets no signal unless its path and start time are the recorded ones at that
    /// moment. The error says why it may still run.
    async fn end_other(
        &self,
        e: &NativeRegistryEntry,
        force: bool,
        grace: Duration,
    ) -> Result<(), String> {
        match self.look(e, LOOK_AGAIN, is_certain).await {
            EntryOwnership::Ours => {}
            EntryOwnership::NotOurs => return Ok(()),
            EntryOwnership::Unknown(why) => return Err(why),
        }
        if !force && self.signal_other(e, false, grace).await? {
            return Ok(());
        }
        if self.signal_other(e, true, KILL_WAIT).await? {
            return Ok(());
        }
        Err(format!("pid {} did not end", e.pid))
    }

    /// Signal the process of an entry once it is verified. `true` means that it has ended
    /// within `limit`.
    async fn signal_other(
        &self,
        e: &NativeRegistryEntry,
        kill: bool,
        limit: Duration,
    ) -> Result<bool, String> {
        let ended = |found: &EntryOwnership| *found == EntryOwnership::NotOurs;
        let deadline = Instant::now() + LOOK_AGAIN;
        let boot_ticks = load_boot_ticks(e);
        // When `starting: true`, the live exe_path may already be the service program while
        // `e.exe_path` still holds the gate's path; use the live path once verified by pid+create_time.
        let expected_exe = if is_starting_entry(e) {
            match (self.probe_fn)(e.pid) {
                ProcessProbe::Alive(live) => live.exe_path,
                _ => e.exe_path.clone(),
            }
        } else {
            e.exe_path.clone()
        };
        loop {
            let res = if self.default_verified_signal {
                let (boot, ticks) = boot_ticks
                    .map(|(b, t)| (Some(b), Some(t)))
                    .unwrap_or((None, None));
                if is_own_group_entry(e) {
                    signal_verified_process_group(
                        e.pid as u32,
                        &expected_exe,
                        e.create_time,
                        boot,
                        ticks,
                        kill,
                    )
                } else {
                    signal_verified_pid_with_boot(
                        e.pid as u32,
                        &expected_exe,
                        e.create_time,
                        boot,
                        ticks,
                        kill,
                    )
                }
            } else {
                (self.verified_signal_fn)(e.pid as u32, &expected_exe, e.create_time, kill)
            };
            match res {
                Ok(()) => break,
                Err(why) => {
                    if self.ownership(e) == EntryOwnership::NotOurs {
                        return Ok(true);
                    }
                    if Instant::now() >= deadline {
                        return Err(why);
                    }
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
            }
        }
        Ok(ended(&self.look(e, limit, ended).await))
    }

    /// Go `ensureBinary` (native.go:1071-1121): the executable's path, and the update to
    /// publish there when the installed files are not the pinned artifact's.
    async fn ensure_binary(
        &self,
        held: &ServiceLock,
        bin: &NativeBinary,
        progress: Option<&(dyn Fn(String) + Send + Sync)>,
        cancel: &CancellationToken,
    ) -> Result<(String, Option<StagedUpdate>), NativeError> {
        let slug_dir = self.base_dir.join(held.slug());
        let slug_dir = slug_dir.as_path();
        create_dir_all_mode(slug_dir).map_err(|e| io_text(&e))?;
        if bin.bin.is_empty() || !is_local(&bin.bin) {
            return Err(NativeError::Text(format!(
                "refusing native binary path {:?}: it must stay within the service directory",
                bin.bin
            )));
        }
        let target = slug_dir.join(from_slash(&bin.bin));
        if target != slug_dir && !target.starts_with(slug_dir) {
            return Err(NativeError::Text(format!(
                "refusing native binary path {:?}: it escapes the service directory",
                bin.bin
            )));
        }
        let staging = slug_dir.join(STAGING_DIR);
        let marker = slug_dir.join(VERIFIED_MARK);
        if is_hex_sha256(&bin.sha256)
            && file_exists(&target)
            && let Ok(recorded) = std::fs::read_to_string(&marker)
            && recorded.trim().eq_ignore_ascii_case(bin.sha256.trim())
            && !keeps_previous_files(&staging)
        {
            let _ = remove_tree(&staging);
            return Ok((target.to_string_lossy().into_owned(), None));
        }
        clear_staging(&staging).map_err(|e| io_text(&e))?;
        if let Some(p) = progress {
            p(format!("Downloading {}", bin.url));
        }
        let data = self.download(&bin.url, &bin.sha256);
        let data = cancel.run_until_cancelled(data).await;
        let data = data.ok_or(NativeError::StopRequested)??;
        if let Some(p) = progress {
            p("Verified SHA-256; extracting".into());
        }
        let update = StagedUpdate::extract(slug_dir, bin, &data, self.max_extract)?;
        Ok((target.to_string_lossy().into_owned(), Some(update)))
    }

    /// Go `download` (native.go:1126-1158).
    async fn download(&self, url: &str, expected: &str) -> Result<Vec<u8>, NativeError> {
        if !is_https(url) {
            return Err(NativeError::Text(format!(
                "refusing non-HTTPS native binary URL {url:?}"
            )));
        }
        if !is_hex_sha256(expected) {
            return Err(NativeError::Text(format!(
                "native binary {url:?} has no valid SHA-256 checksum (got {expected:?}); refusing to download an unverified binary"
            )));
        }
        let (status, data) = self
            .downloader
            .get(url, self.max_download)
            .await
            .map_err(NativeError::Text)?;
        if status != 200 {
            return Err(NativeError::Text(format!(
                "downloading {url:?}: HTTP {status}"
            )));
        }
        if data.len() as u64 > self.max_download {
            return Err(NativeError::Text(format!(
                "native binary {url:?} exceeds the {}-byte download cap",
                self.max_download
            )));
        }
        let got = hex::encode(Sha256::digest(&data));
        if !got.eq_ignore_ascii_case(expected.trim()) {
            return Err(NativeError::Text(format!(
                "native binary {url:?} failed SHA-256 verification: got {got}, want {expected}"
            )));
        }
        Ok(data)
    }

    /// Go `readRegistry` (native.go:1492-1519).
    pub fn read_registry(&self) -> Result<NativeRegistry, NativeError> {
        native_registry::read(self.locks.app_dir()).map_err(|e| self.registry_unreadable(&e))
    }

    /// Go `registryUnreadable` (native.go:1523-1525).
    fn registry_unreadable(&self, err: &str) -> NativeError {
        NativeError::Text(ts(
            "go.runtime.native.registryUnreadable",
            &[("path", &self.state_path.to_string_lossy()), ("error", err)],
        ))
    }

    /// Go `mutateRegistry` (native.go:1529-1550), for the entry of the held service only.
    /// Another writer, a full disk or a scanner on the file can be over in a moment, so a
    /// failed write is tried again until [`Self::list_wait`] is over.
    async fn update_entry(
        &self,
        held: &ServiceLock,
        change: impl Fn(&mut Option<NativeRegistryEntry>),
    ) -> Result<(), NativeError> {
        self.publish_entry(held, change).await.map_err(|(_, e)| e)
    }

    /// [`Self::update_entry`], and with an error whether the changed entry is in the list all the
    /// same. No later try takes it out again.
    async fn publish_entry(
        &self,
        held: &ServiceLock,
        change: impl Fn(&mut Option<NativeRegistryEntry>),
    ) -> Result<(), (bool, NativeError)> {
        let deadline = Instant::now() + self.list_wait;
        let mut published = false;
        loop {
            let e = match native_registry::update_entry(held, &change) {
                Ok(()) => return Ok(()),
                Err(e) => e,
            };
            published |= matches!(
                e,
                RegistryError::Unwritten {
                    published: true,
                    ..
                }
            );
            if Instant::now() >= deadline {
                let e = match e {
                    RegistryError::Unreadable(e) => self.registry_unreadable(&e),
                    other => NativeError::Text(other.to_string()),
                };
                return Err((published, e));
            }
            let busy = matches!(e, RegistryError::Lock(LockError::Busy { .. }));
            tokio::time::sleep(if busy { LIST_POLL } else { POLL_INTERVAL }).await;
        }
    }

    /// Go `persistRunning` (native.go:1552-1580).
    async fn persist_running(
        &self,
        held: &ServiceLock,
        mp: &Managed,
        desc: &RegistryDesc,
        ends: &StartEnds,
    ) -> Result<(), NativeError> {
        let pid = mp.pid().map_or(0, |p| p as i32);
        let (exe_path, create_time) = self.child_identity(pid, &mp.bin_path).await?;
        let pid = self.pid_to_record_async(pid, create_time).await;
        let mut entry = NativeRegistryEntry {
            slug: mp.slug.clone(),
            pid,
            bin_path: mp.bin_path.clone(),
            args: mp.args.clone(),
            env: mp.env.clone(),
            url: desc.url.clone(),
            sha256: desc.sha256.clone(),
            archive: desc.archive.clone(),
            firewall_block: desc.firewall_block.clone(),
            exe_path,
            create_time,
            started_at: rfc3339_now(),
            desired: "running".into(),
            ..Default::default()
        };
        if pid > 0 {
            store_boot_ticks(&mut entry, pid);
            entry
                .extra
                .insert(OWN_GROUP_FIELD.into(), serde_json::Value::Bool(true));
        }
        mp.res.store(&mut entry);
        self.note(held, mp, &entry, ends).await?;
        outlast_the_second_of(&entry).await;
        Ok(())
    }

    /// Go `updatePID` (native.go:1586-1605). `entry` is the one in the list, which nobody else
    /// changes while the service is held.
    async fn update_pid(
        &self,
        held: &ServiceLock,
        mp: &Managed,
        mut entry: NativeRegistryEntry,
    ) -> Result<(), NativeError> {
        let pid = mp.pid().map_or(0, |p| p as i32);
        let (exe_path, create_time) = self.child_identity(pid, &mp.bin_path).await?;
        let pid = self.pid_to_record_async(pid, create_time).await;
        entry.pid = pid;
        entry.exe_path = exe_path;
        entry.create_time = create_time;
        entry.started_at = rfc3339_now();
        entry.extra.remove(BOOT_ID_FIELD);
        entry.extra.remove(START_TICKS_FIELD);
        entry.extra.remove(STARTING_FIELD);
        if pid > 0 {
            store_boot_ticks(&mut entry, pid);
            entry
                .extra
                .insert(OWN_GROUP_FIELD.into(), serde_json::Value::Bool(true));
        }
        self.update_entry(held, |current| {
            if let Some(e) = current {
                *e = entry.clone();
            }
        })
        .await?;
        mp.inner.lock().unwrap().recorded = Some(entry.clone());
        outlast_the_second_of(&entry).await;
        Ok(())
    }

    /// Take over supervision of every running `desired == "running"` service in `native/state.json`,
    /// each as [`Self::take_over_slug`] does it. Rotates each adopted service's log once if over
    /// cap, and returns the slugs that were adopted. One locked/failing service does not abort
    /// adopting the rest.
    pub async fn take_over(self: &Arc<Self>) -> Result<Vec<String>, NativeError> {
        let reg = self.read_registry()?;
        let slugs: Vec<String> = reg
            .entries
            .iter()
            .filter(|(_, e)| e.desired == "running" || is_starting_entry(e))
            .map(|(s, _)| s.clone())
            .collect();
        let mut adopted = Vec::new();
        for slug in slugs {
            match self.take_over_slug(&slug).await {
                Ok(true) => adopted.push(slug),
                Ok(false) => {}
                Err(e) => {
                    self.emit(&slug, "takeover_error", &e.to_string());
                }
            }
        }
        Ok(adopted)
    }

    /// Take over supervision of one running service from `native/state.json`. It goes on without a
    /// restart, unless it runs other service types than the catalog chooses.
    /// Acquires the service's [`ServiceLock`], re-reads `native/state.json`, completes any
    /// `starting` entry, rotates the log once if over cap, and starts supervising it.
    /// Returns `true` if the service was running and is now supervised by this provider.
    pub async fn take_over_slug(self: &Arc<Self>, slug: &str) -> Result<bool, NativeError> {
        let held = self.lock_for_change(slug, slug, 0).await?;
        {
            let procs = self.procs.lock().unwrap();
            if procs.get(slug).is_some_and(|mp| !mp.done.is_cancelled()) {
                return Ok(false);
            }
        }
        self.settle_start(&held, slug).await?;
        let reg = self.read_registry()?;
        let Some(e) = reg.entries.get(slug).cloned() else {
            return Ok(false);
        };
        // One that still starts is looked at again later.
        if e.desired != "running" || e.extra.contains_key(GATE_FIELD) {
            return Ok(false);
        }
        if self.look(&e, LOOK_AGAIN, is_certain).await != EntryOwnership::Ours {
            return Ok(false);
        }
        // An earlier version started this one, or wrote the list last, and it can be at work
        // itself. The first look of a start leaves none of these, so only a new start helps.
        if !is_own_group_entry(&e) {
            if let Some(ask) = &self.may_start {
                ask().map_err(NativeError::NotNow)?;
            }
            return Err(NativeError::NotNow(folder_not_checked()));
        }
        let log_path = self.base_dir.join(&e.slug).join("log");
        if self.arguments_with_other_types(&e).is_some() {
            // The change can wait long for the rule of the firewall, and nobody else cuts the log of
            // this program meanwhile. An error is told by the start that comes after the wait.
            let (path, cap) = (log_path, self.log_cap);
            let _ = tokio::task::spawn_blocking(move || rotate_log_if_needed(&path, cap)).await;
            self.change_the_types(&held, &e).await?;
            return Ok(true);
        }
        let adopted_pid = u32::try_from(e.pid).ok();
        // On Windows the job has only the leader and the children that it starts from now on.
        let job = NativeJob::of_process(e.pid as u32, &e.exe_path, e.create_time);
        if matches!(job, Ok(None)) {
            // It has ended since the look above.
            return Ok(false);
        }
        let mp = Arc::new(Managed {
            slug: e.slug.clone(),
            bin_path: e.bin_path.clone(),
            args: e.args.clone(),
            env: e.env.clone(),
            res: ResourceLimits::load(&e),
            log: Arc::new(RotatingLog::new(log_path, self.log_cap)),
            inner: Mutex::new(ManagedInner {
                pid: adopted_pid,
                child: None,
                adopted: true,
                detaching: false,
                job: job.ok().flatten(),
                stopping: false,
                grace: Duration::ZERO,
                recorded: Some(e.clone()),
                kept: None,
            }),
            stop: CancellationToken::new(),
            done: CancellationToken::new(),
            supervised: Mutex::default(),
            lock_failure_sent: AtomicBool::new(false),
            log_failure_sent: AtomicBool::new(false),
        });
        self.cut_log(&mp).await;
        self.procs
            .lock()
            .unwrap()
            .insert(e.slug.clone(), Arc::clone(&mp));
        self.spawn_supervisor(&mp);
        Ok(true)
    }

    /// End the program of `e`, which runs and which nobody looks after, and start it with the
    /// arguments of the catalog. Until the new start is in the list, the list keeps the wish to run
    /// and the old arguments. So whoever is cut off here leaves a service that the next look starts.
    async fn change_the_types(
        self: &Arc<Self>,
        held: &Arc<ServiceLock>,
        e: &NativeRegistryEntry,
    ) -> Result<(), NativeError> {
        let slug = held.slug();
        // What would refuse the start ends nothing.
        self.check_direct(slug, None)?;
        self.check_installed(slug, e)?;
        if !e.firewall_block.is_empty() {
            let nets = &e.firewall_block;
            self.firewall.ensure(slug, &e.bin_path, nets, false)?;
        }
        let own = u32::try_from(e.pid).ok();
        self.alone_soon(slug, &e.bin_path, &e.args, &e.env, own)
            .await?;
        let secs = self.in_the_catalog(slug);
        let secs = secs.map_or(0, |svc| stop_timeout_seconds(&svc));
        let grace = self.grace_for(secs);
        self.stop_internal(held, slug, false, grace, &StartEnds::default())
            .await?;
        self.start(held, slug).await?;
        self.emit(slug, "restarted", "");
        Ok(())
    }

    /// The app was trashed. Use the supervisor's ordinary stop, and leave adopted
    /// processes and the registry alone. No new work may start during this call.
    #[cfg(target_os = "macos")]
    pub async fn stop_children(&self, seconds: impl Fn(&str) -> i64) -> bool {
        let children: Vec<_> = self.procs.lock().unwrap().values().cloned().collect();
        let mut pending = Vec::new();
        for child in children {
            if child.inner.lock().unwrap().adopted {
                continue;
            }
            let grace = self.grace_for(seconds(&child.slug));
            child.begin_stop(grace);
            pending.push((child, grace));
        }
        for (child, grace) in pending {
            if tokio::time::timeout(grace.saturating_add(KILL_WAIT), child.done.cancelled())
                .await
                .is_err()
                || child.pid().is_some()
            {
                return false;
            }
        }
        true
    }

    /// Stop supervising one service without signalling its OS process or modifying `state.json`.
    pub async fn detach(&self, slug: &str) {
        let mp = self.procs.lock().unwrap().remove(slug);
        if let Some(mp) = mp {
            mp.inner.lock().unwrap().detaching = true;
            mp.stop.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), mp.done.cancelled()).await;
        }
    }

    /// Stop supervising all services without signalling their OS processes or modifying `state.json`.
    pub async fn detach_all(&self) {
        let slugs: Vec<String> = self.procs.lock().unwrap().keys().cloned().collect();
        for slug in slugs {
            self.detach(&slug).await;
        }
    }

    /// Settle a start that nobody confirmed, because its app ended meanwhile. When the program
    /// runs, the start was a good one. When it does not, the wish in the entry counts: the one of
    /// before, or the one of the start once the gate had let the program go. Nothing changes while
    /// nobody can tell, or while this app looks after the service itself.
    pub async fn settle_start(&self, held: &ServiceLock, slug: &str) -> Result<(), NativeError> {
        self.check_held(held, slug)?;
        let e = self.read_registry()?.entries.remove(slug);
        let Some(e) = e.filter(|e| is_starting_entry(e) && !self.is_supervised(slug)) else {
            return Ok(());
        };
        match self.look(&e, LOOK_AGAIN, is_certain).await {
            EntryOwnership::Ours if !self.gate_let_it_run(&e).await => Ok(()),
            EntryOwnership::Ours => {
                self.complete_starting_entry(held, &e, &StartEnds::default())
                    .await
            }
            EntryOwnership::Unknown(_) => Ok(()),
            EntryOwnership::NotOurs => {
                self.update_entry(held, |current| {
                    if let Some(e) = current {
                        e.pid = 0;
                        is_not_starting(e);
                    }
                })
                .await
            }
        }
    }

    /// If `e` is a `starting: true` entry whose process is ours, complete it and return the updated
    /// entry so `stop`, `remove`, and `deploy` target the real running node.
    async fn resolve_starting_entry(
        &self,
        held: &ServiceLock,
        e: NativeRegistryEntry,
        ends: &StartEnds,
    ) -> Result<NativeRegistryEntry, NativeError> {
        if !is_starting_entry(&e) {
            return Ok(e);
        }
        if self.look(&e, LOOK_AGAIN, is_certain).await != EntryOwnership::Ours
            || !self.gate_let_it_run(&e).await
        {
            return Ok(e);
        }
        self.complete_starting_entry(held, &e, ends).await?;
        Ok(self
            .read_registry()?
            .entries
            .get(&e.slug)
            .cloned()
            .unwrap_or(e))
    }

    /// Whether the gate of this entry let its program run. On Windows the program is there before
    /// that and does not run, so that it is there says nothing. The gate has one of two ends: it lets
    /// the program run, or Windows ends both. So once the gate is gone, a program that stays runs.
    /// `false` also while nobody can tell. Without a noted gate the gate itself became the program.
    async fn gate_let_it_run(&self, e: &NativeRegistryEntry) -> bool {
        let Some(gate) = e.extra.get(GATE_FIELD) else {
            return true;
        };
        let Ok(gate) = serde_json::from_value::<GateNoted>(gate.clone()) else {
            return false;
        };
        let is_gone = || match (self.probe_fn)(gate.pid) {
            ProcessProbe::NotFound => true,
            ProcessProbe::Alive(now) => now.create_time_ms != gate.create_time,
            ProcessProbe::Unreadable { create_time_ms, .. } => {
                create_time_ms.is_some_and(|start| start != gate.create_time)
            }
        };
        let deadline = Instant::now() + LOOK_AGAIN;
        while !is_gone() {
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        // Windows ends the program with its gate, and that takes a moment.
        tokio::time::sleep(GATE_ENDS_BOTH).await;
        self.ownership(e) == EntryOwnership::Ours
    }

    /// Complete a `starting: true` entry whose process runs: the app that started it ended before
    /// it could note the program, or could not read which one it is.
    async fn complete_starting_entry(
        &self,
        held: &ServiceLock,
        e: &NativeRegistryEntry,
        ends: &StartEnds,
    ) -> Result<(), NativeError> {
        let (exe_path, ct) = self.child_identity(e.pid, &e.bin_path).await?;
        // On Linux the start time moves with the clock of the computer, and this mark does not.
        let same = match (load_boot_ticks(e), look_at_pid(e.pid)) {
            (Some((boot, ticks)), LiveProcessProbe::Alive(now)) => {
                linux_same_boot_ticks(boot, ticks, now.boot_id.as_deref(), now.start_ticks)
            }
            _ => None,
        };
        let same = same.unwrap_or(e.create_time == 0 || ct == 0 || ct == e.create_time);
        if exe_path.is_empty() || !same {
            return Err(NativeError::Text(format!(
                "starting process pid={} exited before its identity could be confirmed",
                e.pid
            )));
        }
        self.update_entry(held, |current| {
            if let Some(entry) = current {
                entry.exe_path = exe_path.clone();
                confirm(entry);
                *entry = ends.with_the_stop(entry);
            }
        })
        .await
    }

    /// 5-step `--native-gate` launch (`NATIVE-RECORD-RULE.md`): the list has the process before the
    /// program of the service runs, so the program never runs untracked if CashPilot is killed
    /// mid-start.
    ///
    /// Stores the gate `Child` in `mp.inner` immediately after spawn and routes every
    /// post-spawn step through [`Self::recorded`] so any failure, timeout, or drop kills
    /// and confirms termination. A start that fails then leaves the wish of before.
    async fn start_and_record_via_gate(
        self: &Arc<Self>,
        gate: &Path,
        held: &Arc<ServiceLock>,
        mp: &Arc<Managed>,
        desc: &RegistryDesc,
        leaving: Option<i64>,
        ends: &StartEnds,
    ) -> Result<(), NativeError> {
        self.check_direct(held.slug(), leaving)?;
        let before = self.read_registry()?.entries.remove(held.slug());
        let alone = self
            .alone_soon(held.slug(), &mp.bin_path, &mp.args, &mp.env, None)
            .await?;
        if mp.inner.lock().unwrap().stopping {
            return Err(NativeError::StopRequested);
        }
        if let Some(parent) = mp.log.path.parent() {
            create_dir_all_mode(parent).map_err(|e| io_text(&e))?;
        }
        self.cut_log(mp).await;

        // Step 1: Start the gate in its own detached process group; it waits on stdin pipe.
        let mut cmd = tokio::process::Command::new(gate);
        cmd.arg(NATIVE_GATE_FLAG)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(false);
        configure_detached_process_group(cmd.as_std_mut());
        if let Some(alone) = &alone {
            alone.hand_on(cmd.as_std_mut());
        }
        let mut child = cmd.spawn().map_err(|e| {
            NativeError::Text(format!(
                "fork/exec gate {}: {}",
                gate.display(),
                errno_text(&e)
            ))
        })?;
        let Some(pid) = child.id() else {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(NativeError::Text("gate exited before reporting pid".into()));
        };
        let pipes = GatePipes {
            to: child.stdin.take().expect("stdin was piped"),
            from: tokio::io::BufReader::new(child.stderr.take().expect("stderr was piped")),
            args: arguments(alone.as_ref(), &mp.args),
        };
        // Store the child immediately so `recorded()` / `Unrecorded` owns kill-and-confirm
        // on EVERY failure, timeout, or future cancellation from Step 2 through Step 5.
        {
            let mut g = mp.inner.lock().unwrap();
            g.pid = Some(pid);
            g.child = Some(child);
            g.adopted = false;
        }

        let mut entry = NativeRegistryEntry {
            slug: mp.slug.clone(),
            bin_path: mp.bin_path.clone(),
            args: mp.args.clone(),
            env: mp.env.clone(),
            url: desc.url.clone(),
            sha256: desc.sha256.clone(),
            archive: desc.archive.clone(),
            firewall_block: desc.firewall_block.clone(),
            started_at: rfc3339_now(),
            desired: wish_of(before.as_ref()),
            ..Default::default()
        };
        mp.res.store(&mut entry);
        for mark in [OWN_GROUP_FIELD, STARTING_FIELD, WANTED_FIELD] {
            entry
                .extra
                .insert(mark.into(), serde_json::Value::Bool(true));
        }
        let steps = async {
            match cfg!(windows) {
                true => {
                    self.start_beside_the_gate(held, mp, entry, pid as i32, pipes, ends)
                        .await
                }
                false => {
                    self.start_in_the_gate(held, mp, entry, pid as i32, pipes, ends)
                        .await
                }
            }
        };
        let started = self.recorded(held, mp, steps).await;
        if started.is_err() {
            self.take_back(held, mp, before, ends).await;
        }
        started
    }

    /// A start that failed changes no wish: the entry of before comes back, and without one there
    /// is none. A killed process that has not ended keeps its entry, with the wish of before.
    ///
    /// The list itself says what is to be taken back: a write can fail after the new list is in
    /// its place. When this write fails too, the entry of the start stays, and
    /// [`Self::settle_start`] ends it. It has the wish of before as well, or on Windows the one of
    /// the start once the gate had let the program go: then the program starts again.
    async fn take_back(
        &self,
        held: &ServiceLock,
        mp: &Managed,
        before: Option<NativeRegistryEntry>,
        ends: &StartEnds,
    ) {
        let current = || Ok(self.read_registry()?.entries.remove(held.slug()));
        let written: Result<_, NativeError> = current();
        let back = match (mp.pid().is_none(), &written) {
            (true, _) => before,
            (false, Ok(written)) => written.clone().map(|mut entry| {
                entry.extra.remove(WANTED_FIELD);
                entry.desired = wish_of(before.as_ref());
                entry
            }),
            (false, Err(_)) => return,
        };
        let back = || back.as_ref().map(|entry| ends.with_the_stop(entry));
        let is_back = |now: Result<_, NativeError>| now.is_ok_and(|now| now == back());
        if !is_back(written) {
            let changed = self.update_entry(held, |current| *current = back());
            if let Err(e) = changed.await
                && !is_back(current())
            {
                self.emit(&mp.slug, "start_error", &e.to_string());
                return;
            }
        }
        mp.inner.lock().unwrap().recorded = back();
    }

    /// Write `entry`, and remember it as the one of `mp`.
    async fn note(
        &self,
        held: &ServiceLock,
        mp: &Managed,
        entry: &NativeRegistryEntry,
        ends: &StartEnds,
    ) -> Result<(), NativeError> {
        self.update_entry(held, |current| *current = Some(ends.with_the_stop(entry)))
            .await?;
        mp.inner.lock().unwrap().recorded = Some(ends.with_the_stop(entry));
        Ok(())
    }

    /// The last step of a start: the program runs, and the list says so. When that is in the list
    /// and only not sure to last through a power loss, the start is a good one all the same: the
    /// program would not last through that either.
    async fn note_that_it_runs(
        &self,
        held: &ServiceLock,
        mp: &Managed,
        entry: &NativeRegistryEntry,
        ends: &StartEnds,
    ) -> Result<(), NativeError> {
        let noted = self.publish_entry(held, |current| *current = Some(ends.with_the_stop(entry)));
        if let Err((false, e)) = noted.await {
            return Err(e);
        }
        mp.inner.lock().unwrap().recorded = Some(ends.with_the_stop(entry));
        Ok(())
    }

    /// What the gate has to start.
    fn message_for_the_gate(
        &self,
        entry: &NativeRegistryEntry,
        args: &[String],
    ) -> Result<Vec<u8>, NativeError> {
        serde_json::to_vec(&GateLaunchMsg {
            version: GATE_PROTOCOL_VERSION,
            app_dir: self.locks.app_dir().to_string_lossy().into_owned(),
            slug: entry.slug.clone(),
            bin_path: entry.bin_path.clone(),
            args: args.to_vec(),
            env: entry.env.clone(),
            expected_sha256: entry.sha256.clone(),
        })
        .map_err(|e| NativeError::Text(e.to_string()))
    }

    async fn identity_of_the_gate(&self, pid: i32) -> Result<(String, i64), NativeError> {
        let deadline = Instant::now() + self.identity_wait;
        loop {
            let (exe, ct) = self.process_identity(pid);
            if !exe.is_empty() && ct > 0 {
                return Ok((exe, ct));
            }
            if Instant::now() >= deadline {
                return Err(NativeError::Text(format!(
                    "could not read identity of gate process pid={pid}; nothing was started"
                )));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Steps 2 to 5 on Linux and macOS, where the gate itself becomes the program, with the same
    /// number and the same start time.
    async fn start_in_the_gate(
        &self,
        held: &ServiceLock,
        mp: &Managed,
        mut entry: NativeRegistryEntry,
        pid: i32,
        mut gate: GatePipes,
        ends: &StartEnds,
    ) -> Result<(), NativeError> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Step 2: Read the gate's pid, start time and path.
        (entry.exe_path, entry.create_time) = self.identity_of_the_gate(pid).await?;

        // Step 3: Write the entry with gate's pid, create_time and path. It is `starting`.
        entry.pid = pid;
        store_boot_ticks(&mut entry, pid);
        self.note(held, mp, &entry, ends).await?;
        reached("noted", Path::new(&mp.slug)).map_err(|e| io_text(&e))?;

        // Step 4: Send "go" (the launch payload) over the pipe and close stdin.
        let message = self.message_for_the_gate(&entry, &gate.args)?;
        // The user can have taken long to approve the change of the firewall.
        if ends.cancel.is_cancelled() {
            return Err(NativeError::StopRequested);
        }
        gate.to
            .write_all(&message)
            .await
            .map_err(|e| NativeError::Text(format!("gate pipe write failed: {e}")))?;
        drop(gate.to);
        // A good start closes the other pipe and says nothing on it.
        let mut said = Vec::new();
        let said = match tokio::time::timeout(GATE_ANSWER, gate.from.read_to_end(&mut said)).await {
            Err(_) => "gate timed out before starting service".to_owned(),
            Ok(Err(e)) => format!("gate stderr read failed: {e}"),
            Ok(Ok(_)) => String::from_utf8_lossy(&said).trim().to_owned(),
        };
        if !said.is_empty() {
            return Err(NativeError::Text(said));
        }

        // Step 5: Wait until the process shows the program of the service, and note that.
        apply_native_resource_limits(pid as u32, &mp.res);
        let (exe_path, create_time) = self.child_identity(pid, &mp.bin_path).await?;
        // The gate says nothing either when it ends before it became the program.
        if self.pid_to_record_async(pid, create_time).await <= 0 {
            return Err(NativeError::Text(
                "the program ended before its start could be confirmed".to_owned(),
            ));
        }
        confirm(&mut entry);
        if exe_path.is_empty() {
            // It runs, and which program it is could not be read. The entry keeps `starting`: by
            // its number and its start time the process is still known, and the next one who looks
            // after it reads the program again.
            entry
                .extra
                .insert(STARTING_FIELD.into(), serde_json::Value::Bool(true));
        } else {
            entry.exe_path = exe_path;
        }
        if create_time > 0 {
            entry.create_time = create_time;
        }
        self.note_that_it_runs(held, mp, &entry, ends).await?;
        outlast_the_second_of(&entry).await;
        Ok(())
    }

    /// The same steps on Windows, where the program is another process than the gate. The gate
    /// makes it, and it does not run yet. It runs once the list has it. When this app or the gate
    /// ends before that, Windows ends the process too, so a program that runs is always in the
    /// list, with its own number and start time. The entry is `starting` until the gate has said
    /// that it runs, and names the gate, for who finds it without an answer
    /// ([`Self::gate_let_it_run`]).
    async fn start_beside_the_gate(
        &self,
        held: &ServiceLock,
        mp: &Managed,
        mut entry: NativeRegistryEntry,
        gate_pid: i32,
        mut gate: GatePipes,
        ends: &StartEnds,
    ) -> Result<(), NativeError> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

        // First the gate makes the process.
        let noted = GateNoted {
            pid: gate_pid,
            create_time: self.identity_of_the_gate(gate_pid).await?.1,
        };
        let noted = serde_json::to_value(noted).map_err(|e| NativeError::Text(e.to_string()))?;
        entry.extra.insert(GATE_FIELD.into(), noted);
        let no_pipe = |e: io::Error| NativeError::Text(format!("gate pipe write failed: {e}"));
        let mut message = self.message_for_the_gate(&entry, &gate.args)?;
        message.push(b'\n');
        gate.to.write_all(&message).await.map_err(no_pipe)?;
        let mut line = String::new();
        let made = match tokio::time::timeout(GATE_ANSWER, gate.from.read_line(&mut line)).await {
            Err(_) => Err("gate timed out before starting service".to_owned()),
            Ok(Err(e)) => Err(format!("gate stderr read failed: {e}")),
            Ok(Ok(0)) => Err("gate exited without confirming service start".to_owned()),
            Ok(Ok(_)) => match line.trim().strip_prefix(GATE_MADE) {
                Some(made) => serde_json::from_str::<GateMade>(made)
                    .map_err(|e| format!("invalid gate start payload: {e}")),
                None => Err(line.trim().to_owned()),
            },
        };
        let made = made.map_err(NativeError::Text)?;
        reached("made", Path::new(&mp.slug)).map_err(|e| io_text(&e))?;
        let job = NativeJob::of_process(made.pid, &made.exe_path, made.create_time)
            .map_err(NativeError::Text)?
            .ok_or_else(|| {
                NativeError::Text("the new process ended before it could run".to_owned())
            })?;
        mp.inner.lock().unwrap().job = Some(job);
        apply_native_resource_limits(made.pid, &mp.res);
        entry.pid = made.pid as i32;
        entry.exe_path = made.exe_path;
        entry.create_time = made.create_time;
        self.note(held, mp, &entry, ends).await?;
        reached("noted", Path::new(&mp.slug)).map_err(|e| io_text(&e))?;

        // The user can have taken long to approve the change of the firewall.
        if ends.cancel.is_cancelled() {
            return Err(NativeError::StopRequested);
        }
        // Now it may run. The gate says by its end whether it does.
        gate.to.write_all(GATE_GO).await.map_err(no_pipe)?;
        gate.to.flush().await.map_err(no_pipe)?;
        let deadline = Instant::now() + GATE_ANSWER;
        let ended = loop {
            let ended = match &mut mp.inner.lock().unwrap().child {
                Some(child) => child.try_wait().map_err(|e| io_text(&e))?,
                None => None,
            };
            if ended.is_some() || Instant::now() >= deadline {
                break ended;
            }
            tokio::time::sleep(LIST_POLL).await;
        };
        if !ended.is_some_and(|status| status.success()) {
            let mut said = String::new();
            let read = gate.from.read_to_string(&mut said);
            let _ = tokio::time::timeout(LIST_POLL, read).await;
            return Err(NativeError::Text(format!(
                "the gate did not start the service: {}",
                said.trim()
            )));
        }
        // It was let go, so from here on it is wanted, whatever becomes of it.
        want(&mut entry);
        self.note_that_it_runs(held, mp, &entry, ends).await?;
        // Then the program itself is looked at: it can have ended at once. While nobody can tell,
        // the start is not confirmed. The entry stays `starting`, and is looked at again.
        match self.look(&entry, LOOK_AGAIN, is_certain).await {
            EntryOwnership::Ours => {
                confirm(&mut entry);
                self.note_that_it_runs(held, mp, &entry, ends).await?;
            }
            EntryOwnership::Unknown(_) => {}
            EntryOwnership::NotOurs => {
                return Err(NativeError::Text(
                    "the program ended before its start could be confirmed".to_owned(),
                ));
            }
        }
        let mut g = mp.inner.lock().unwrap();
        g.pid = Some(made.pid);
        g.child = None;
        g.adopted = true;
        Ok(())
    }
}

enum ChildOutcome {
    Exited(io::Result<std::process::ExitStatus>),
    Detached,
}

enum AdoptedOutcome {
    Exited,
    Stopped,
    StopFailed,
    Detached,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct GateLaunchMsg {
    version: u32,
    app_dir: String,
    slug: String,
    bin_path: String,
    args: Vec<String>,
    env: Vec<String>,
    expected_sha256: String,
}

/// What this app says to a gate and hears from it.
struct GatePipes {
    to: tokio::process::ChildStdin,
    from: tokio::io::BufReader<tokio::process::ChildStderr>,
    /// What the program gets. For a node that is more than its entry has: see [`arguments`].
    args: Vec<String>,
}

/// The arguments of this start, which can name the identity folder that it has.
fn arguments(alone: Option<&native_node::Alone>, saved: &[String]) -> Vec<String> {
    alone.map_or_else(|| saved.to_vec(), |alone| alone.arguments(saved))
}

/// The process that a gate made on Windows. It does not run yet.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct GateMade {
    pid: u32,
    exe_path: String,
    create_time: i64,
}

/// The gate itself, in an entry that it starts ([`GATE_FIELD`]).
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GateNoted {
    pid: i32,
    create_time: i64,
}

fn is_starting_entry(e: &NativeRegistryEntry) -> bool {
    e.extra
        .get(STARTING_FIELD)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// What the user wanted before a start. Without an entry nobody wanted anything.
fn wish_of(before: Option<&NativeRegistryEntry>) -> String {
    before.map_or_else(|| "stopped".into(), |e| e.desired.clone())
}

fn is_own_group_entry(e: &NativeRegistryEntry) -> bool {
    e.extra
        .get(OWN_GROUP_FIELD)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn is_plain_slug(slug: &str) -> bool {
    !slug.is_empty() && slug != "." && slug != ".." && !slug.contains(['/', '\\', ':', '\0'])
}

fn store_boot_ticks(entry: &mut NativeRegistryEntry, pid: i32) {
    if let LiveProcessProbe::Alive(id) = look_at_pid(pid)
        && let (Some(boot_id), Some(start_ticks)) = (id.boot_id, id.start_ticks)
    {
        entry
            .extra
            .insert(BOOT_ID_FIELD.into(), serde_json::Value::String(boot_id));
        entry.extra.insert(
            START_TICKS_FIELD.into(),
            serde_json::Value::Number(start_ticks.into()),
        );
    }
}

fn load_boot_ticks(entry: &NativeRegistryEntry) -> Option<(&str, u64)> {
    let boot = entry.extra.get(BOOT_ID_FIELD)?.as_str()?;
    let ticks = entry.extra.get(START_TICKS_FIELD)?.as_u64()?;
    if boot.is_empty() || ticks == 0 {
        return None;
    }
    Some((boot, ticks))
}

/// Entry point for `--native-gate` (`NATIVE-RECORD-RULE.md`).
///
/// Must be called from `main()` before window/tray/single-instance initialization when
/// `std::env::args().nth(1).as_deref() == Some(NATIVE_GATE_FLAG)`.
/// Returns the process exit code (on Unix `exec` replaces the process and never returns on success).
pub fn run_native_gate() -> i32 {
    match run_native_gate_inner() {
        Ok(code) => code,
        Err(reason) => {
            let _ = writeln!(io::stderr(), "{reason}");
            let _ = io::stderr().flush();
            2
        }
    }
}

fn run_native_gate_inner() -> Result<i32, String> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 || args[1] != NATIVE_GATE_FLAG {
        return Err("refusing --native-gate with unexpected arguments".into());
    }
    if is_running_as_root() {
        return Err("refusing --native-gate as root".into());
    }
    if !stdin_is_pipe() {
        return Err("refusing --native-gate: stdin is not a pipe".into());
    }
    let self_exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| format!("cannot resolve own executable: {e}"))?;
    let parent_exe = parent_exe_path()
        .and_then(|p| std::fs::canonicalize(p).ok())
        .ok_or_else(|| "cannot verify parent executable".to_owned())?;
    if parent_exe != self_exe {
        return Err("refusing --native-gate: parent process is not the same executable".into());
    }

    // One line is the message, up to the end of the pipe or, on Windows, up to the yes that comes
    // later. Both have a limit, so a leaked pipe never keeps this process.
    let (tx, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut stdin = io::BufReader::new(io::stdin());
        loop {
            let mut line = Vec::new();
            let read = (&mut stdin)
                .take((MAX_GATE_MSG_BYTES + 1) as u64)
                .read_until(b'\n', &mut line);
            let is_over = !matches!(read, Ok(n) if n > 0);
            if tx.send(read.map(|_| line)).is_err() || is_over {
                return;
            }
        }
    });
    let raw = match lines.recv_timeout(GATE_WAIT) {
        Ok(Ok(b)) => b,
        Ok(Err(e)) => return Err(format!("gate stdin read failed: {e}")),
        Err(_) => return Err("gate timed out waiting for go signal".into()),
    };
    if raw.is_empty() || raw.len() > MAX_GATE_MSG_BYTES {
        return Err("gate message empty or oversized".into());
    }
    let msg: GateLaunchMsg =
        serde_json::from_slice(&raw).map_err(|e| format!("invalid gate message: {e}"))?;
    if msg.version != GATE_PROTOCOL_VERSION {
        return Err(format!("unsupported gate protocol version {}", msg.version));
    }
    if !is_plain_slug(&msg.slug) {
        return Err(format!("refusing invalid service slug {:?}", msg.slug));
    }

    // Validate bin_path is strictly inside <app_dir>/native/<slug>/ with no symlink on the way.
    let slug_dir = PathBuf::from(&msg.app_dir).join("native").join(&msg.slug);
    let canon_slug_dir =
        std::fs::canonicalize(&slug_dir).map_err(|e| format!("service directory missing: {e}"))?;
    let bin_path = PathBuf::from(&msg.bin_path);
    validate_no_symlink_escape(&slug_dir, &canon_slug_dir, &bin_path)?;

    // Validate installed files match VERIFIED_MARK. Every program has a checksum.
    let expected = msg.expected_sha256.trim();
    if !is_hex_sha256(expected) {
        return Err("refusing a program without a checksum".into());
    }
    let mark = std::fs::read_to_string(canon_slug_dir.join(VERIFIED_MARK))
        .map_err(|_| "installed files checksum mark missing".to_owned())?;
    if !mark.trim().eq_ignore_ascii_case(expected) {
        return Err("installed files checksum does not match recorded sha256".into());
    }

    // Derive log_path inside the gate from the validated service directory (never trust caller).
    let log_path = canon_slug_dir.join("log");
    let out_file = open_append(&log_path).map_err(|e| format!("open log: {e}"))?;
    let err_file = out_file
        .try_clone()
        .map_err(|e| format!("clone log fd: {e}"))?;

    let env_pairs: Vec<(String, String)> = msg
        .env
        .iter()
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();

    #[cfg(unix)]
    {
        reached("becomes", Path::new(&msg.slug)).map_err(|e| e.to_string())?;
        cashpilot_desktop_runtime::process_probe::exec_with_error_pipe(
            &bin_path, &msg.args, &env_pairs, out_file, err_file,
        )?;
        unreachable!("exec_with_error_pipe only returns on error")
    }
    #[cfg(windows)]
    {
        cashpilot_desktop_runtime::process_probe::windows_gate(
            &bin_path,
            &msg.args,
            &env_pairs,
            out_file,
            err_file,
            |pid, exe_path, create_time| {
                let made = serde_json::to_string(&GateMade {
                    pid,
                    exe_path: exe_path.to_owned(),
                    create_time,
                })
                .map_err(|e| e.to_string())?;
                let mut err = io::stderr();
                writeln!(err, "{GATE_MADE}{made}").map_err(|e| e.to_string())?;
                err.flush().map_err(|e| e.to_string())?;
                // The end of the pipe is the end of the app, and no yes.
                match lines.recv_timeout(GATE_WAIT) {
                    Ok(Ok(yes)) if yes == GATE_GO => Ok(()),
                    _ => Err("the app gave no yes, so the service does not run".to_owned()),
                }
            },
        )?;
        Ok(0)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (env_pairs, out_file, err_file);
        Err("unsupported OS for --native-gate".into())
    }
}

/// Ensure `target` lies inside `slug_dir` / `canon_root` and walk the RAW (un-canonicalized)
/// relative components inside the service directory to reject any symlink on the way.
fn validate_no_symlink_escape(
    raw_root: &Path,
    canon_root: &Path,
    target: &Path,
) -> Result<(), String> {
    let raw_rel = target
        .strip_prefix(raw_root)
        .or_else(|_| target.strip_prefix(canon_root))
        .map_err(|_| {
            format!(
                "refusing binary outside service directory: {}",
                target.display()
            )
        })?;
    if raw_rel.as_os_str().is_empty() {
        return Err("refusing service directory itself as binary".into());
    }
    let mut cur = canon_root.to_path_buf();
    for comp in raw_rel.components() {
        match comp {
            std::path::Component::Normal(part) => {
                cur.push(part);
                let meta = std::fs::symlink_metadata(&cur)
                    .map_err(|e| format!("cannot stat {}: {e}", cur.display()))?;
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "refusing symlink in binary path: {}",
                        cur.display()
                    ));
                }
            }
            std::path::Component::CurDir => {}
            _ => {
                return Err(format!(
                    "refusing traversal component in binary path: {}",
                    target.display()
                ));
            }
        }
    }
    let canon_target =
        std::fs::canonicalize(target).map_err(|e| format!("cannot resolve binary path: {e}"))?;
    if !canon_target.starts_with(canon_root) || canon_target == canon_root {
        return Err(format!(
            "refusing binary outside service directory: {}",
            target.display()
        ));
    }
    Ok(())
}

/// Go `registryDesc` (native.go:592-597).
#[derive(Debug, Clone, Default)]
struct RegistryDesc {
    url: String,
    sha256: String,
    archive: String,
    firewall_block: Vec<String>,
}

/// Go `markStopped` (native.go:1482-1487).
fn mark_stopped(entry: &mut Option<NativeRegistryEntry>) {
    if let Some(e) = entry {
        e.pid = 0;
        e.desired = "stopped".into();
        is_not_starting(e);
    }
}

fn is_not_starting(entry: &mut NativeRegistryEntry) {
    for mark in [STARTING_FIELD, WANTED_FIELD, GATE_FIELD] {
        entry.extra.remove(mark);
    }
}

/// The service shall not run, whatever a start of it was for.
fn want_no_more(entry: &mut NativeRegistryEntry) {
    entry.desired = "stopped".into();
    entry.extra.remove(WANTED_FIELD);
}

/// The start of this entry is confirmed: the service runs, and it shall go on.
fn confirm(entry: &mut NativeRegistryEntry) {
    want(entry);
    is_not_starting(entry);
}

/// What the start was for counts from now on, unless a stop came in between.
fn want(entry: &mut NativeRegistryEntry) {
    if entry.extra.remove(WANTED_FIELD).is_some() {
        entry.desired = "running".into();
    }
}

/// Go `containerName`.
pub fn container_name(slug: &str) -> String {
    format!("cashpilot-{slug}")
}

fn rfc3339_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    rfc3339_utc(secs)
}

/// `time.Time.UTC().Format(time.RFC3339)` for whole seconds.
pub fn rfc3339_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Go `exitDetail` (native.go:212-221) with `ProcessState.String()`.
pub fn exit_detail(st: &std::process::ExitStatus) -> String {
    if st.success() {
        return "exited cleanly (status 0)".into();
    }
    if let Some(code) = st.code() {
        return format!("exited: exit status {code}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = st.signal() {
            return format!("exited: signal: {}", go_signal_name(sig));
        }
    }
    "exited: exit status -1".into()
}

/// Go `syscall.Signal.String()` for the signals a stopped earner gets.
#[cfg(unix)]
fn go_signal_name(sig: i32) -> String {
    match sig {
        1 => "hangup".into(),
        2 => "interrupt".into(),
        3 => "quit".into(),
        6 => "aborted".into(),
        9 => "killed".into(),
        11 => "segmentation fault".into(),
        13 => "broken pipe".into(),
        15 => "terminated".into(),
        other => format!("signal {other}"),
    }
}

fn errno_text(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => "no such file or directory".into(),
        io::ErrorKind::PermissionDenied => "permission denied".into(),
        _ => e.to_string(),
    }
}

/// Copy-truncate rotation for a direct-append log file: if `path` exceeds `cap`, copies the last
/// `cap` bytes of it into `<path>.1` (mode 0600) and truncates the open `path` in place so any
/// running child writing with `O_APPEND` keeps writing at offset 0 with no broken pipe. Without
/// this app nobody cuts it, so it can be far larger than `cap` by then.
pub fn rotate_log_if_needed(path: &Path, cap: u64) -> io::Result<bool> {
    if cap == 0 {
        return Ok(false);
    }
    let len = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if len <= cap {
        return Ok(false);
    }
    let mut src = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let backup = PathBuf::from(format!("{}.1", path.to_string_lossy()));
    let mut dst = open_truncate(&backup)?;
    src.seek(io::SeekFrom::Start(len - cap))?;
    io::copy(&mut (&src).take(cap), &mut dst)?;
    dst.flush()?;
    src.set_len(0)?;
    Ok(true)
}

/// Go `applyNativeResourceLimits` (resource_limits_linux.go). Best effort; macOS has
/// none, and Windows' job object is not applied in this build.
pub fn apply_native_resource_limits(pid: u32, res: &ResourceLimits) {
    #[cfg(target_os = "linux")]
    {
        if let Some(adj) = res.oom_score_adj {
            let _ = std::fs::write(
                format!("/proc/{pid}/oom_score_adj"),
                adj.clamp(-1000, 1000).to_string(),
            );
        }
        if let Ok(max) = parse_memory_bytes(&res.mem_limit)
            && max > 0
        {
            let _ = apply_cgroup_memory_max(pid, max);
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (pid, res);
    }
}

#[cfg(target_os = "linux")]
fn apply_cgroup_memory_max(pid: u32, max: i64) -> io::Result<()> {
    let data = std::fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
    let rel = parse_cgroup_v2_path(&data)
        .ok_or_else(|| io::Error::other("no cgroup v2 (unified) hierarchy for process"))?;
    cgroup_memory_max_at(
        &Path::new("/sys/fs/cgroup").join(rel.trim_start_matches('/')),
        pid,
        max,
    )
}

/// Go `cgroupMemoryMaxAt` (resource_limits_linux.go).
pub fn cgroup_memory_max_at(parent: &Path, pid: u32, max: i64) -> io::Result<()> {
    let _ = std::fs::write(parent.join("cgroup.subtree_control"), b"+memory");
    let child = parent.join(format!("cashpilot-{pid}"));
    match std::fs::create_dir(&child) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    std::fs::write(child.join("memory.max"), max.to_string())?;
    std::fs::write(child.join("cgroup.procs"), pid.to_string())
}

/// Go `parseCgroupV2Path` (resource_limits_linux.go).
pub fn parse_cgroup_v2_path(content: &str) -> Option<String> {
    content
        .split('\n')
        .find_map(|l| l.strip_prefix("0::").map(|r| r.trim().to_owned()))
}

fn file_exists(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| !m.is_dir())
}

fn is_https(url: &str) -> bool {
    url.trim().to_lowercase().starts_with("https://")
}

/// Go `isHexSHA256` (native.go:1183-1190).
pub fn is_hex_sha256(s: &str) -> bool {
    let s = s.trim();
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Go `filepath.IsLocal` for a catalog path (slash or OS separators).
pub fn is_local(p: &str) -> bool {
    let p = from_slash(p);
    let s = p.to_string_lossy();
    if s.is_empty() || p.is_absolute() || s.starts_with('/') || s.starts_with('\\') {
        return false;
    }
    if cfg!(windows) && (s.contains(':') || is_reserved_windows_name(&s)) {
        return false;
    }
    let mut depth: i64 = 0;
    for part in s.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => depth += 1,
        }
    }
    true
}

fn is_reserved_windows_name(s: &str) -> bool {
    s.split(['/', '\\']).any(|part| {
        let base = part
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (base.len() == 4
                && (base.starts_with("COM") || base.starts_with("LPT"))
                && base.as_bytes()[3].is_ascii_digit())
    })
}

fn from_slash(p: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(p.replace('/', "\\"))
    } else {
        PathBuf::from(p)
    }
}

/// Go `os.MkdirAll(p, 0o700)`: new folders get 0700, existing ones keep their mode.
fn create_dir_all_mode(p: &Path) -> io::Result<()> {
    build_dir(p, true)
}

/// One new folder with 0700; it fails when the name is taken.
fn create_dir_mode(p: &Path) -> io::Result<()> {
    build_dir(p, false)
}

fn build_dir(p: &Path, recursive: bool) -> io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(recursive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(p)
}

fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (p, mode);
        Ok(())
    }
}

fn write_mode(p: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    std::fs::write(p, data)?;
    set_mode(p, mode)
}

/// A verified artifact extracted beside the installed files. The previous files stay in the
/// staging folder until its program runs. Dropping it settles which files stay, and clears the
/// staging folder, except previous files that are not back in their place.
struct StagedUpdate {
    slug_dir: PathBuf,
    staging: PathBuf,
    /// Where this publish keeps the previous files: `old/<n>`, its own.
    old: PathBuf,
    /// Folders of the artifact, relative, parents first.
    dirs: Vec<PathBuf>,
    /// Files of the artifact, relative, the executable last.
    files: Vec<PathBuf>,
    sha256: String,
    /// It is in place, and whether it stays is not settled.
    published: Option<Published>,
}

/// What a publish changed so far, so that it can be taken back.
#[derive(Default)]
struct Published {
    /// (installed path, where its previous file waits), the mark first.
    moved: Vec<(PathBuf, PathBuf)>,
    dirs: Vec<PathBuf>,
    files: Vec<PathBuf>,
    /// The mark of the update is in its place.
    marked: bool,
}

#[derive(Debug)]
struct PublishFailed {
    error: NativeError,
    /// The previous files and their mark are back.
    restored: bool,
}

impl StagedUpdate {
    fn extract(
        slug_dir: &Path,
        bin: &NativeBinary,
        data: &[u8],
        max_extract: u64,
    ) -> Result<Self, NativeError> {
        let staging = slug_dir.join(STAGING_DIR);
        let old = new_kept_dir(&staging)?;
        let mut update = Self {
            slug_dir: slug_dir.to_owned(),
            staging,
            old,
            dirs: Vec::new(),
            files: Vec::new(),
            sha256: bin.sha256.trim().to_lowercase(),
            published: None,
        };
        let new = update.new_dir();
        create_dir_mode(&new).map_err(|e| io_text(&e))?;
        let target = new.join(from_slash(&bin.bin));
        extract_artifact(&bin.archive, data, &new, &target, max_extract)?;
        let missing = || {
            NativeError::Text(format!(
                "native binary {:?} not found after extracting {}",
                bin.bin, bin.url
            ))
        };
        if !file_exists(&target) {
            return Err(missing());
        }
        set_mode(&target, 0o700).map_err(|e| io_text(&e))?;
        update.list(Path::new("")).map_err(|e| io_text(&e))?;
        // The catalog may spell the path another way than the folder does ("a/../earner",
        // or another case on macOS and Windows).
        let real = |p: &Path| std::fs::canonicalize(p).map_err(|e| io_text(&e));
        let (root, main) = (real(&new)?, real(&target)?);
        let at = update
            .files
            .iter()
            .position(|f| root.join(f) == main)
            .ok_or_else(missing)?;
        let main = update.files.remove(at);
        update.files.push(main);
        update.check_targets()?;
        Ok(update)
    }

    fn new_dir(&self) -> PathBuf {
        self.staging.join("new")
    }

    /// Lists the staged tree and flushes its files, so that the mark never outlives
    /// their bytes in a power cut.
    fn list(&mut self, rel: &Path) -> io::Result<()> {
        for entry in std::fs::read_dir(self.new_dir().join(rel))? {
            let entry = entry?;
            let name = entry.file_name();
            if rel.as_os_str().is_empty() {
                // An artifact does not vouch for itself: the mark is written here.
                if name.eq_ignore_ascii_case(VERIFIED_MARK) {
                    continue;
                }
                if name.eq_ignore_ascii_case(STAGING_DIR) {
                    return Err(io::Error::other(format!(
                        "the archive holds the reserved name {STAGING_DIR:?}"
                    )));
                }
            }
            let rel = rel.join(&name);
            if entry.file_type()?.is_dir() {
                self.dirs.push(rel.clone());
                self.list(&rel)?;
            } else {
                // Windows flushes only a handle that may write.
                let f = std::fs::OpenOptions::new()
                    .read(true)
                    .write(cfg!(windows))
                    .open(entry.path())?;
                reached("flush", &rel).and_then(|()| f.sync_all())?;
                self.files.push(rel);
            }
        }
        Ok(())
    }

    /// Finds a folder in the way of a file, or the reverse, while the old process still
    /// runs. A folder is never replaced: it can hold the earner's own files. A link to a
    /// folder (on Windows a junction too) is refused, because the files behind it are
    /// not the service's. `dirs` names every folder above a file, so no parent is missed.
    fn check_targets(&self) -> Result<(), NativeError> {
        for rel in &self.dirs {
            let target = self.slug_dir.join(rel);
            // A broken link has the name too, though it leads nowhere.
            if std::fs::symlink_metadata(&target).is_ok() && !is_real_dir(&target) {
                return Err(in_the_way("folder", &target));
            }
        }
        for rel in &self.files {
            let target = self.slug_dir.join(rel);
            if std::fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir()) {
                return Err(in_the_way("file", &target));
            }
        }
        Ok(())
    }

    /// Puts the update in place of the installed files. On an error the previous files
    /// and their mark are put back.
    fn publish(&mut self, _held: &ServiceLock) -> Result<(), PublishFailed> {
        let mut done = Published::default();
        match self.swap(&mut done) {
            Ok(()) => {
                self.published = Some(done);
                Ok(())
            }
            Err(error) => Err(PublishFailed {
                error,
                restored: self.undo(&done),
            }),
        }
    }

    /// The new program runs, so the previous files are no longer needed.
    fn keep(&mut self) {
        if self.published.take().is_some() {
            let _ = remove_tree(&self.staging);
        }
    }

    /// The new program does not run. The files that stay are the ones that the list names: a
    /// start that failed brings the entry of before back, and one that was only cut off leaves
    /// its own. Without previous files the new ones stay for the next try. While the list cannot be
    /// read, nothing is settled: the new files stay in place and the previous ones where they wait,
    /// also when this is dropped. Answers whether everything is in its place.
    fn settle(&mut self) -> bool {
        let stays = match &self.published {
            None => return true,
            Some(done) if done.moved.is_empty() => Ok(true),
            Some(_) => self.is_in_the_list(),
        };
        match stays {
            Ok(true) => {
                self.keep();
                return true;
            }
            Ok(false) => {}
            Err(_) => return false,
        }
        let done = self.published.take().unwrap_or_default();
        self.undo(&done)
    }

    /// `Err`: nobody can say it now.
    fn is_in_the_list(&self) -> Result<bool, String> {
        let (Some(slug), Some(app_dir)) = (
            self.slug_dir.file_name().and_then(|name| name.to_str()),
            self.slug_dir.parent().and_then(Path::parent),
        ) else {
            return Ok(false);
        };
        let list = native_registry::read(app_dir)?;
        let entry = list.entries.get(slug);
        Ok(entry.is_some_and(|e| e.sha256.trim().eq_ignore_ascii_case(&self.sha256)))
    }

    /// The mark goes first and comes back last, so it never stands beside a mix of old
    /// and new files. The executable goes next and comes back just before the mark, so
    /// `start` cannot run a mix that a crash left.
    fn swap(&self, done: &mut Published) -> Result<(), NativeError> {
        // The old process ran until now, and may have put something in the way.
        self.check_targets()?;
        let retry = Retries::new();
        let mark = self.slug_dir.join(VERIFIED_MARK);
        let installed = self.files.iter().rev().map(|rel| self.slug_dir.join(rel));
        for (i, target) in std::iter::once(mark.clone()).chain(installed).enumerate() {
            match std::fs::symlink_metadata(&target) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io_text(&e)),
                Ok(m) if m.is_dir() => return Err(in_the_way("file", &target)),
                Ok(_) => {}
            }
            let backup = self.old.join(i.to_string());
            retry
                .run(|| std::fs::rename(&target, &backup))
                .map_err(|e| io_text(&e))?;
            done.moved.push((target, backup));
        }
        for rel in &self.dirs {
            let target = self.slug_dir.join(rel);
            match create_dir_mode(&target) {
                Ok(()) => done.dirs.push(target),
                Err(_) if is_real_dir(&target) => {}
                Err(e) => return Err(io_text(&e)),
            }
        }
        for rel in &self.files {
            let target = self.slug_dir.join(rel);
            let staged = self.new_dir().join(rel);
            retry
                .run(|| std::fs::rename(&staged, &target))
                .map_err(|e| io_text(&e))?;
            done.files.push(target);
        }
        let staged_mark = self.staging.join("mark");
        write_mode(&staged_mark, self.sha256.as_bytes(), 0o600).map_err(|e| io_text(&e))?;
        retry
            .run(|| std::fs::rename(&staged_mark, &mark))
            .map_err(|e| io_text(&e))?;
        done.marked = true;
        Ok(())
    }

    /// Answers whether everything is back. The mark returns only when every file did, and the one
    /// of the update goes before its files. When it cannot go, nothing else does: a mark never
    /// stands beside files that are not its own.
    fn undo(&self, done: &Published) -> bool {
        let retry = Retries::new();
        let mark = self.slug_dir.join(VERIFIED_MARK);
        let unmark = || reached("unmark", &mark).and_then(|()| std::fs::remove_file(&mark));
        if done.marked && retry.run(unmark).is_err() {
            return false;
        }
        let mut restored = true;
        for target in &done.files {
            restored &= retry.run(|| std::fs::remove_file(target)).is_ok();
        }
        for dir in done.dirs.iter().rev() {
            let _ = std::fs::remove_dir(dir);
        }
        for (target, backup) in done.moved.iter().rev() {
            if *target == mark && !restored {
                continue;
            }
            restored &= retry.run(|| std::fs::rename(backup, target)).is_ok();
        }
        restored
    }
}

impl Drop for StagedUpdate {
    fn drop(&mut self) {
        self.settle();
        // What stays is cleared by the next deploy.
        let _ = clear_staging(&self.staging);
    }
}

/// Retries a file step that Windows refuses for a moment, while a process ends or a
/// scanner reads a new file. One step waits at most 175 ms. All steps of a publish
/// share one second, and so do all steps of its undo, so the thread waits 2 s at most.
struct Retries {
    left: std::cell::Cell<u32>,
    refused: fn(&io::Error) -> bool,
}

impl Retries {
    const PAUSE: Duration = Duration::from_millis(25);
    const PER_STEP: u32 = 7;
    const SHARED: u32 = 40;

    fn new() -> Self {
        Self {
            left: std::cell::Cell::new(Self::SHARED),
            // Access denied, sharing violation, lock violation.
            refused: |e| cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33)),
        }
    }

    fn run(&self, mut step: impl FnMut() -> io::Result<()>) -> io::Result<()> {
        let mut waits = 0;
        loop {
            match step() {
                Err(e) if waits < Self::PER_STEP && self.left.get() > 0 && (self.refused)(&e) => {
                    waits += 1;
                    self.left.set(self.left.get() - 1);
                    std::thread::sleep(Self::PAUSE);
                }
                done => return done,
            }
        }
    }
}

/// A new `old/<n>` in the staging folder. Folders kept by earlier publishes stay as
/// they are; at [`MAX_KEPT`] the update is refused, because each may hold an only copy.
fn new_kept_dir(staging: &Path) -> Result<PathBuf, NativeError> {
    let old = staging.join("old");
    for dir in [staging, &old] {
        match create_dir_mode(dir) {
            Err(e) if !is_real_dir(dir) => return Err(io_text(&e)),
            _ => {}
        }
    }
    for n in 0..MAX_KEPT {
        let dir = old.join(n.to_string());
        match create_dir_mode(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_text(&e)),
        }
    }
    Err(NativeError::Text(format!(
        "{MAX_KEPT} updates stopped halfway and their previous files are still in {old:?}; move that folder away to update again"
    )))
}

/// Whether an update kept previous files and did not settle which ones stay. The next deploy then
/// installs everything again. When nobody can say, it counts as a yes.
fn keeps_previous_files(staging: &Path) -> bool {
    let entries = |dir: &Path| match std::fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        dir => dir.and_then(|dir| dir.collect::<io::Result<Vec<_>>>()),
    };
    let is_used = |dir: std::fs::DirEntry| entries(&dir.path()).map_or(true, |f| !f.is_empty());
    entries(&staging.join("old")).map_or(true, |dirs| dirs.into_iter().any(is_used))
}

/// Clears what an unfinished deploy left, but not the previous files it moved away:
/// they may be the only copies until a later publish succeeds.
fn clear_staging(staging: &Path) -> io::Result<()> {
    if !is_real_dir(staging) {
        return remove_tree(staging);
    }
    let old = staging.join("old");
    for entry in std::fs::read_dir(staging)? {
        let path = entry?.path();
        if path != old || !is_real_dir(&old) {
            remove_tree(&path)?;
        }
    }
    // `remove_dir` takes only empty folders.
    if let Ok(kept) = std::fs::read_dir(&old) {
        for dir in kept.flatten() {
            let _ = std::fs::remove_dir(dir.path());
        }
    }
    let _ = std::fs::remove_dir(&old);
    let _ = std::fs::remove_dir(staging);
    Ok(())
}

/// A folder itself, not a link to one. A Windows junction reads as a link here.
fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

fn in_the_way(want: &str, target: &Path) -> NativeError {
    NativeError::Text(format!(
        "cannot install the {want} {target:?}: something else has that name"
    ))
}

/// Removes a folder and what it holds. A link is removed, never followed.
fn remove_tree(p: &Path) -> io::Result<()> {
    let is_dir = match std::fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(m) => m.is_dir(),
    };
    if is_dir {
        std::fs::remove_dir_all(p)
    } else {
        // On Windows a link to a folder is removed as a folder.
        std::fs::remove_file(p).or_else(|e| std::fs::remove_dir(p).map_err(|_| e))
    }
}

/// Go `extractArtifact` (native.go:1196-1210).
pub fn extract_artifact(
    archive: &str,
    data: &[u8],
    dest: &Path,
    target: &Path,
    max_extract: u64,
) -> Result<(), NativeError> {
    match archive.trim().to_lowercase().as_str() {
        "" | "none" | "raw" | "binary" => {
            // Go checks archives only. With the default caps the download limit is lower.
            if data.len() as u64 > max_extract {
                return Err(over_cap(max_extract));
            }
            if let Some(parent) = target.parent() {
                create_dir_all_mode(parent).map_err(|e| io_text(&e))?;
            }
            write_mode(target, data, 0o700).map_err(|e| io_text(&e))
        }
        "tar.gz" | "tgz" | "targz" => extract_tar_gz(data, dest, max_extract),
        "zip" => extract_zip(data, dest, max_extract),
        _ => Err(NativeError::Text(format!(
            "unsupported native archive format {archive:?}"
        ))),
    }
}

fn over_cap(max_extract: u64) -> NativeError {
    NativeError::Text(format!(
        "archive exceeds the {max_extract}-byte extraction cap"
    ))
}

/// Go `extractTarGz` (native.go:1212-1250): gzip (every member, as Go's reader reads
/// a multistream) into a tar reader, each file copied to disk as it is read.
fn extract_tar_gz(data: &[u8], dest: &Path, max_extract: u64) -> Result<(), NativeError> {
    extract_tar_stream(flate2::read::MultiGzDecoder::new(data), dest, max_extract)
}

/// The loop of Go `extractTarGz` over a tar stream. Nothing is held whole: a header
/// block and one copy buffer at a time, and no file reads past the shared cap, so
/// memory stays flat whatever the archive expands to. Bytes that are only skipped
/// count too: they are decompressed all the same. Go does not count those.
fn extract_tar_stream(r: impl Read, dest: &Path, max_extract: u64) -> Result<(), NativeError> {
    let mut remaining = max_extract as i64;
    let mut tr = crate::tar::StreamReader::new(r);
    loop {
        let next = tr.next_within(&mut remaining);
        if remaining < 0 {
            return Err(over_cap(max_extract));
        }
        let Some(hdr) = next.map_err(NativeError::Text)? else {
            break;
        };
        let Some(target) = sanitize_extract_path(dest, &hdr.name) else {
            continue;
        };
        match hdr.typeflag {
            crate::tar::TYPE_DIR => create_dir_all_mode(&target).map_err(|e| io_text(&e))?,
            crate::tar::TYPE_REG => {
                let mode = if hdr.mode & 0o111 != 0 { 0o700 } else { 0o600 };
                write_extracted_file(&target, &mut tr, mode, &mut remaining, max_extract)?;
            }
            // Symlinks, hard links and devices are skipped (no link escapes).
            _ => {}
        }
    }
    Ok(())
}

/// Go `extractZip` (native.go:1252-1287), on a reader of the zip central directory.
fn extract_zip(data: &[u8], dest: &Path, max_extract: u64) -> Result<(), NativeError> {
    let mut remaining = max_extract as i64;
    for f in crate::zip::entries(data).map_err(NativeError::Text)? {
        let Some(target) = sanitize_extract_path(dest, &f.name) else {
            continue;
        };
        if f.is_dir {
            create_dir_all_mode(&target).map_err(|e| io_text(&e))?;
            continue;
        }
        if f.is_symlink {
            continue;
        }
        let mut body = crate::zip::open(data, &f).map_err(NativeError::Text)?;
        let mode = if f.mode & 0o111 != 0 { 0o700 } else { 0o600 };
        write_extracted_file(&target, &mut body, mode, &mut remaining, max_extract)?;
    }
    Ok(())
}

/// Go `writeExtractedFile` (native.go:1291-1312): the entry is copied from `src`
/// through a limit of the budget left plus one byte, so a file past the cap is
/// refused after one byte too many, never read whole.
fn write_extracted_file(
    target: &Path,
    src: &mut dyn Read,
    mode: u32,
    remaining: &mut i64,
    max_extract: u64,
) -> Result<(), NativeError> {
    if *remaining <= 0 {
        return Err(over_cap(max_extract));
    }
    if let Some(parent) = target.parent() {
        create_dir_all_mode(parent).map_err(|e| io_text(&e))?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    let mut f = opts.open(target).map_err(|e| io_text(&e))?;
    let limit = u64::try_from(*remaining).unwrap_or(0).saturating_add(1);
    let n = io::copy(&mut src.take(limit), &mut f).map_err(|e| NativeError::Text(e.to_string()))?;
    *remaining -= i64::try_from(n).unwrap_or(i64::MAX);
    drop(f);
    set_mode(target, mode).map_err(|e| io_text(&e))?;
    if *remaining < 0 {
        return Err(over_cap(max_extract));
    }
    Ok(())
}

/// Go `sanitizeExtractPath` (native.go:1317-1328).
pub fn sanitize_extract_path(dest: &Path, name: &str) -> Option<PathBuf> {
    // Go filepath.FromSlash: only Windows reads a backslash as a separator.
    let name = if cfg!(windows) {
        name.replace('\\', "/")
    } else {
        name.to_owned()
    };
    let cleaned = crate::seedfile::path_clean(&format!("/{name}"));
    let clean = cleaned.trim_start_matches('/');
    if clean.is_empty() || clean == "." {
        return None;
    }
    let target = dest.join(from_slash(clean));
    (target == dest || target.starts_with(dest)).then_some(target)
}

/// Go `rotatingLogWriter` (native.go:1338-1397).
pub struct RotatingLog {
    path: PathBuf,
    cap: u64,
    state: Mutex<LogState>,
}

struct LogState {
    f: Option<std::fs::File>,
    size: u64,
    closed: bool,
}

impl RotatingLog {
    pub fn new(path: PathBuf, cap: u64) -> Self {
        Self {
            path,
            cap,
            state: Mutex::new(LogState {
                f: None,
                size: 0,
                closed: false,
            }),
        }
    }

    pub fn write(&self, p: &[u8]) -> io::Result<usize> {
        let mut st = self.state.lock().unwrap();
        if st.closed {
            return Err(io::Error::other("file already closed"));
        }
        if st.f.is_none() {
            if let Some(parent) = self.path.parent() {
                create_dir_all_mode(parent)?;
            }
            let f = open_append(&self.path)?;
            st.size = f.metadata().map(|m| m.len()).unwrap_or(0);
            st.f = Some(f);
        }
        if self.cap > 0 && st.size + p.len() as u64 > self.cap {
            st.f = None;
            let _ = std::fs::rename(&self.path, format!("{}.1", self.path.to_string_lossy()));
            st.f = Some(open_truncate(&self.path)?);
            st.size = 0;
        }
        let n = st.f.as_mut().expect("opened above").write(p)?;
        st.size += n as u64;
        Ok(n)
    }

    pub fn close(&self) {
        let mut st = self.state.lock().unwrap();
        st.closed = true;
        st.f = None;
    }
}

fn open_append(p: &Path) -> io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(p)
}

fn open_truncate(p: &Path) -> io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(p)
}

/// Go `readLogTail` (native.go:1402-1415).
pub fn read_log_tail(base: &Path, lines: usize) -> String {
    let lines = if lines == 0 { 200 } else { lines };
    let mut buf = Vec::new();
    for p in [
        PathBuf::from(format!("{}.1", base.to_string_lossy())),
        base.to_path_buf(),
    ] {
        if let Ok(raw) = read_file_tail(&p, MAX_LOG_BYTES) {
            buf.extend(raw);
        }
    }
    last_lines(&String::from_utf8_lossy(&buf), lines)
}

fn read_file_tail(p: &Path, max: u64) -> io::Result<Vec<u8>> {
    use std::io::Seek;
    let mut f = std::fs::File::open(p)?;
    let size = f.metadata()?.len();
    if size > max {
        f.seek(io::SeekFrom::Start(size - max))?;
    }
    let mut out = Vec::new();
    f.read_to_end(&mut out)?;
    Ok(out)
}

/// Go `lastLines` (native.go:1435-1445).
pub fn last_lines(s: &str, n: usize) -> String {
    if s.is_empty() || n == 0 {
        return String::new();
    }
    let parts: Vec<&str> = s.trim_end_matches('\n').split('\n').collect();
    if parts.len() <= n {
        return parts.join("\n");
    }
    parts[parts.len() - n..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::firewall::fake::FakeFirewallHost;
    use crate::firewall::{HostFirewall, NoWindowsFirewall};
    use cashpilot_desktop_app::FakeDirectStart;

    struct MapDownloader(Mutex<BTreeMap<String, Vec<u8>>>, Mutex<Vec<String>>);

    impl Downloader for MapDownloader {
        fn get<'a>(
            &'a self,
            url: &'a str,
            _max: u64,
        ) -> cashpilot_desktop_app::BoxFuture<'a, Result<(u16, Vec<u8>), String>> {
            self.1.lock().unwrap().push(url.to_owned());
            let got = self.0.lock().unwrap().get(url).cloned();
            Box::pin(async move { Ok(got.map_or((404, Vec::new()), |b| (200, b))) })
        }
    }

    /// A test earner. On macOS `/bin/sh` is a shim that re-execs the selected shell, so
    /// the earner's exe path would change after its identity is recorded and the entry
    /// would read as not ours; `/bin/bash` runs as itself.
    fn script(body: &str) -> Vec<u8> {
        let shell = if cfg!(target_os = "macos") {
            "/bin/bash"
        } else {
            "/bin/sh"
        };
        format!("#!{shell}\n{body}\n").into_bytes()
    }

    fn provider(
        dir: &Path,
        files: &[(&str, Vec<u8>)],
    ) -> (Arc<NativeProvider>, Arc<MapDownloader>) {
        provider_asking(dir, files, Arc::new(FakeDirectStart::default()))
    }

    fn provider_asking(
        dir: &Path,
        files: &[(&str, Vec<u8>)],
        direct: Arc<FakeDirectStart>,
    ) -> (Arc<NativeProvider>, Arc<MapDownloader>) {
        let dl = Arc::new(MapDownloader(
            Mutex::new(
                files
                    .iter()
                    .map(|(u, b)| ((*u).to_owned(), b.clone()))
                    .collect(),
            ),
            Mutex::new(Vec::new()),
        ));
        let mut p = NativeProvider::new(
            dir,
            direct,
            Arc::new(HostFirewall(NoWindowsFirewall)),
            dl.clone(),
        );
        let (os, arch) = go_os_arch();
        p.set_platform(os, arch);
        p.set_hostname("box");
        p.backoff_min = Duration::from_millis(20);
        p.backoff_max = Duration::from_millis(40);
        p.stop_timeout = Duration::from_secs(2);
        (Arc::new(p), dl)
    }

    /// The lock of a service. Its supervisor may have it for a moment.
    async fn hold(p: &NativeProvider, slug: &str) -> Arc<ServiceLock> {
        p.lock_for_change(slug, slug, 0).await.unwrap()
    }

    fn svc(url: &str, sha: &str, command: &str) -> NativeService {
        let (os, arch) = go_os_arch();
        NativeService {
            name: "Demo".into(),
            binaries: vec![NativeBinary {
                os: os.into(),
                arch: arch.into(),
                url: url.into(),
                sha256: sha.into(),
                archive: "none".into(),
                bin: "earner".into(),
                args: "--global".into(),
                firewall_block: vec![],
            }],
            command: command.into(),
            env: vec![
                ("NAME".into(), "{hostname}-${ID}".into()),
                ("EMPTY".into(), String::new()),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn tokenize_and_substitute_are_gos() {
        assert_eq!(
            tokenize_command(r#"run -x 'a b' foo"c d" "" "#),
            ["run", "-x", "a b", "fooc d", ""]
        );
        let env: BTreeMap<String, String> = [("PW".to_owned(), "a b;$(x)".to_owned())].into();
        assert_eq!(
            build_command_args("-p ${PW} ${NOPE}", &env),
            ["-p", "a b;$(x)", "${NOPE}"]
        );
        assert!(build_command_args("   ", &env).is_empty());
        let svc = NativeService {
            env: vec![("NAME".into(), "{hostname}-${ID}".into())],
            seed_keys: vec!["SEED".into()],
            ..Default::default()
        };
        let over: BTreeMap<String, String> = [
            ("ID".to_owned(), "7".to_owned()),
            ("SEED".to_owned(), "x".to_owned()),
        ]
        .into();
        assert_eq!(
            env_slice(&build_native_env(&svc, &over, "box")),
            ["ID=7", "NAME=box-7"]
        );
        assert_eq!(parse_memory_bytes("768mb").unwrap(), 768 << 20);
        assert_eq!(parse_memory_bytes("1.5g").unwrap(), 3 << 29);
        assert!(parse_memory_bytes("0").is_err());
        assert_eq!(
            parse_cgroup_v2_path("1:name=x:/a\n0::/user.slice/x\n").unwrap(),
            "/user.slice/x"
        );
    }

    #[test]
    fn paths_stay_in_the_service_dir() {
        assert!(is_local("bin/earner"));
        assert!(!is_local("../earner"));
        assert!(!is_local("/abs"));
        assert!(!is_local(""));
        let d = Path::new("/base");
        assert_eq!(
            sanitize_extract_path(d, "../../etc/passwd").unwrap(),
            Path::new("/base/etc/passwd")
        );
        assert!(sanitize_extract_path(d, "./").is_none());
        assert_eq!(last_lines("a\nb\nc\n", 2), "b\nc");
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(1_766_188_800), "2025-12-20T00:00:00Z");
    }

    // Go native.go:1126-1158: HTTPS only, a real checksum, a matching digest.
    #[tokio::test]
    async fn download_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let body = script("exit 0");
        let sha = hex::encode(Sha256::digest(&body));
        let (p, dl) = provider(dir.path(), &[("https://x/earner", body.clone())]);
        assert_eq!(
            p.download("http://x/earner", &sha)
                .await
                .unwrap_err()
                .to_string(),
            "refusing non-HTTPS native binary URL \"http://x/earner\""
        );
        assert_eq!(
            p.download("https://x/earner", "TODO-verify")
                .await
                .unwrap_err()
                .to_string(),
            "native binary \"https://x/earner\" has no valid SHA-256 checksum (got \"TODO-verify\"); refusing to download an unverified binary"
        );
        assert!(
            dl.1.lock().unwrap().is_empty(),
            "no request before the checks"
        );
        let wrong = "0".repeat(64);
        assert_eq!(
            p.download("https://x/earner", &wrong)
                .await
                .unwrap_err()
                .to_string(),
            format!(
                "native binary \"https://x/earner\" failed SHA-256 verification: got {sha}, want {wrong}"
            )
        );
        assert_eq!(
            p.download("https://x/missing", &sha)
                .await
                .unwrap_err()
                .to_string(),
            "downloading \"https://x/missing\": HTTP 404"
        );
        assert_eq!(
            p.download("https://x/earner", &sha.to_uppercase())
                .await
                .unwrap(),
            body
        );
    }

    #[tokio::test]
    async fn registry_errors_are_gos() {
        let dir = tempfile::tempdir().unwrap();
        let (mut p, _) = provider(dir.path(), &[]);
        Arc::get_mut(&mut p).unwrap().list_wait = Duration::ZERO;
        assert!(p.read_registry().unwrap().entries.is_empty());
        std::fs::create_dir_all(p.base_dir()).unwrap();
        std::fs::write(p.state_path(), "null").unwrap();
        let Err(err) = p.read_registry() else {
            panic!("a null registry is refused");
        };
        let err = err.to_string();
        assert!(err.contains("(the file holds null)"), "{err}");
        let held = hold(&p, "demo").await;
        assert_eq!(
            p.update_entry(&held, |e| *e = None).await,
            Err(NativeError::Text(err)),
            "a registry it cannot read is never written over"
        );
        assert_eq!(std::fs::read(p.state_path()).unwrap(), b"null");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn deploy_writes_gos_state_and_the_supervisor_restarts() {
        let dir = tempfile::tempdir().unwrap();
        // The earner prints its argv and env, then exits 3: a crash every time.
        let body = script("echo \"args=$*\"; echo \"name=$NAME\"; exit 3");
        let sha = hex::encode(Sha256::digest(&body));
        let (p, _) = provider(dir.path(), &[("https://x/earner", body)]);
        let events = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let ev = events.clone();
        p.set_event_recorder(move |_, e, d| ev.lock().unwrap().push((e.to_owned(), d.to_owned())));
        let held = hold(&p, "demo").await;
        let spec = NativeDeploySpec {
            slug: "demo".into(),
            service: svc("https://x/earner", &sha, "run --id ${ID}"),
            env: [("ID".to_owned(), "42".to_owned())].into(),
            ..Default::default()
        };
        let progress = Mutex::new(Vec::new());
        let push = |l: String| progress.lock().unwrap().push(l);
        let info = p.deploy(&held, &spec, Some(&push)).await.unwrap();
        assert_eq!(info.status, "running");
        assert_eq!(info.name, "cashpilot-demo");
        assert_eq!(
            *progress.lock().unwrap(),
            [
                "Downloading https://x/earner",
                "Verified SHA-256; extracting",
                "Starting native process"
            ]
        );
        // state.json in Go's shape: plaintext env records.
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(p.state_path()).unwrap()).unwrap();
        let e = &raw["entries"]["demo"];
        assert_eq!(e["env"], serde_json::json!(["ID=42", "NAME=box-42"]));
        assert_eq!(
            e["args"],
            serde_json::json!(["--global", "run", "--id", "42"])
        );
        assert_eq!(e["desired"], "running");
        assert_eq!(e["url"], "https://x/earner");
        assert_eq!(e["archive"], "none");
        let bin = Path::new(e["binPath"].as_str().unwrap());
        assert_eq!(bin, p.base_dir().join("demo").join("earner"));
        assert_eq!(
            std::fs::read_to_string(p.base_dir().join("demo/.verified-sha256")).unwrap(),
            sha
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(p.state_path())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(p.base_dir())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        // The supervisor records each crash and each respawn, once it gets the lock.
        drop(held);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let got = events.lock().unwrap().clone();
            if got.iter().filter(|(e, _)| e == "restarted").count() >= 2 {
                assert_eq!(
                    got[0],
                    (
                        "process_error".to_owned(),
                        "exited: exit status 3".to_owned()
                    )
                );
                assert_eq!(
                    got[1],
                    (
                        "restarted".to_owned(),
                        "native supervisor respawn".to_owned()
                    )
                );
                break;
            }
            assert!(Instant::now() < deadline, "no restarts: {got:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let log = p.logs("demo", 2);
        assert!(
            log.contains("args=--global run --id 42") || log.contains("name=box-42"),
            "{log}"
        );
        let held = hold(&p, "demo").await;
        p.stop(&held, "demo", 1).await.unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(p.state_path()).unwrap()).unwrap();
        assert_eq!(raw["entries"]["demo"]["desired"], "stopped");
        assert_eq!(raw["entries"]["demo"]["pid"], 0);
        assert_eq!(p.list().unwrap()[0].status, "stopped");
        p.remove(&held, "demo", 1).await.unwrap();
        assert!(!p.base_dir().join("demo").exists());
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(p.state_path()).unwrap()).unwrap();
        assert_eq!(raw, serde_json::json!({"entries": {}}));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_long_running_earner_stops_on_sigterm() {
        let dir = tempfile::tempdir().unwrap();
        let body = script(&format!("trap 'exit 0' TERM; {WAIT}"));
        let sha = hex::encode(Sha256::digest(&body));
        let (p, _) = provider(dir.path(), &[("https://x/earner", body)]);
        let held = hold(&p, "demo").await;
        let spec = NativeDeploySpec {
            slug: "demo".into(),
            service: svc("https://x/earner", &sha, ""),
            ..Default::default()
        };
        p.deploy(&held, &spec, None).await.unwrap();
        assert_eq!(p.list().unwrap()[0].status, "running");
        p.stop(&held, "demo", 5).await.unwrap();
        assert_eq!(p.list().unwrap()[0].status, "stopped");
        // Start brings it back from the registry; a second Start is a no-op.
        p.start(&held, "demo").await.unwrap();
        p.start(&held, "demo").await.unwrap();
        assert_eq!(p.list().unwrap()[0].status, "running");
        p.remove(&held, "demo", 1).await.unwrap();
        let wrong = hold(&p, "other").await;
        assert!(p.start(&wrong, "demo").await.is_err());
    }

    // S07/S08: a binary with firewall_block needs the admin step, the deploy refuses
    // without the card's approval, and goes ahead with it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_firewall_block_needs_the_approved_admin_step() {
        let dir = tempfile::tempdir().unwrap();
        let body = script(&format!("trap 'exit 0' TERM; {WAIT}"));
        let sha = hex::encode(Sha256::digest(&body));
        let dl = Arc::new(MapDownloader(
            Mutex::new([("https://x/earner".to_owned(), body)].into()),
            Mutex::new(Vec::new()),
        ));
        let fw = Arc::new(HostFirewall(FakeFirewallHost::default()));
        let mut p = NativeProvider::new(
            dir.path(),
            Arc::new(FakeDirectStart::default()),
            fw.clone(),
            dl,
        );
        let (os, arch) = go_os_arch();
        p.set_platform(os, arch);
        let p = Arc::new(p);
        let mut service = svc("https://x/earner", &sha, "");
        service.binaries[0].firewall_block = vec!["10.0.0.0/8".into()];
        let step = p.admin_step(&service, "demo").unwrap();
        let program = p
            .base_dir()
            .join("demo")
            .join("earner")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            serde_json::to_value(&step).unwrap(),
            serde_json::json!({"needed": true, "kind": "firewall-rule", "ruleName": firewall::firewall_rule_name("demo", &program), "program": program, "networks": ["10.0.0.0/8"]})
        );
        let held = hold(&p, "demo").await;
        let mut spec = NativeDeploySpec {
            slug: "demo".into(),
            service: service.clone(),
            ..Default::default()
        };
        let err = p.deploy(&held, &spec, None).await.unwrap_err();
        assert_eq!(
            err,
            NativeError::Firewall(FirewallError::AdminApprovalNeeded {
                slug: "demo".into(),
                name: "Demo".into()
            })
        );
        assert!(
            fw.0.scripts.lock().unwrap().is_empty(),
            "no prompt without the approval"
        );
        spec.admin_approval = Some(step.clone());
        p.deploy(&held, &spec, None).await.unwrap();
        assert_eq!(
            *fw.0.scripts.lock().unwrap(),
            [firewall::firewall_create_script(
                &firewall::firewall_rule_name("demo", &program),
                &program,
                &["10.0.0.0/8".to_owned()]
            )]
        );
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(p.state_path()).unwrap()).unwrap();
        assert_eq!(
            raw["entries"]["demo"]["firewallBlock"],
            serde_json::json!(["10.0.0.0/8"])
        );
        assert_eq!(
            serde_json::to_value(p.admin_step(&service, "demo").unwrap()).unwrap(),
            serde_json::json!({"needed": false})
        );
        p.remove(&held, "demo", 1).await.unwrap();
        assert_eq!(
            fw.0.scripts.lock().unwrap().len(),
            2,
            "Remove deletes the rule"
        );
        assert!(fw.0.scripts.lock().unwrap()[1].contains("Remove-NetFirewallRule"));
    }

    /// The user says no to the change of the firewall: nothing is removed, and it runs again.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_removal_that_is_refused_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let body = script(&format!("trap 'exit 0' TERM; {WAIT}"));
        let fw = Arc::new(HostFirewall(FakeFirewallHost::default()));
        let mut spec = deploy_spec("https://x/earner", &body, "none");
        let dl = MapDownloader(
            Mutex::new([("https://x/earner".to_owned(), body)].into()),
            Mutex::default(),
        );
        let direct = Arc::new(FakeDirectStart::default());
        let mut p = NativeProvider::new(dir.path(), direct, fw.clone(), Arc::new(dl));
        let (os, arch) = go_os_arch();
        p.set_platform(os, arch);
        let p = Arc::new(p);
        spec.service.binaries[0].firewall_block = vec!["10.0.0.0/8".into()];
        spec.admin_approval = Some(p.admin_step(&spec.service, "demo").unwrap());
        let held = hold(&p, "demo").await;
        p.deploy(&held, &spec, None).await.unwrap();
        *fw.0.elevate_error.lock().unwrap() = Some(firewall::ElevatedError {
            exit_code: Some(firewall::EXIT_CANCELLED),
            message: "no".into(),
        });
        for wish in ["running", "stopped"] {
            if wish == "stopped" {
                p.stop(&held, "demo", 1).await.unwrap();
            }
            p.remove(&held, "demo", 1).await.unwrap_err();
            assert!(p.base_dir().join("demo").join("earner").exists(), "{wish}");
            assert_eq!(p.list().unwrap()[0].status, wish);
            assert_eq!(p.read_registry().unwrap().entries["demo"].desired, wish);
        }
        *fw.0.elevate_error.lock().unwrap() = None;
        p.remove(&held, "demo", 1).await.unwrap();
        assert!(!p.base_dir().join("demo").exists());
        assert!(fw.0.rules.lock().unwrap().is_empty());
    }

    /// The mark says that the files are whole, so it must not come when the disk did not take them.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_that_the_disk_did_not_take_is_not_installed() {
        use cashpilot_desktop_runtime::fault::set_hook;
        let dir = tempfile::tempdir().unwrap();
        let body = script("exit 0");
        let spec = deploy_spec("https://x/earner", &body, "none");
        let (p, _) = provider(dir.path(), &[("https://x/earner", body)]);
        let held = hold(&p, "demo").await;
        set_hook(Some(Box::new(|point| match point {
            "flush earner" => Err(io::Error::other("no space left")),
            _ => Ok(()),
        })));
        let deployed = p.deploy(&held, &spec, None).await;
        set_hook(None);
        let why = deployed.map(|i| i.status).unwrap_err().to_string();
        assert!(why.contains("no space left"), "{why}");
        assert!(!p.base_dir().join("demo").join(VERIFIED_MARK).exists());
    }

    /// Without its own program the app cannot note a service before it runs, so it starts none.
    #[cfg(unix)]
    #[tokio::test]
    async fn without_its_own_program_the_app_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let body = script(WAIT);
        let spec = deploy_spec("https://x/earner", &body, "none");
        let (mut p, _) = provider(dir.path(), &[("https://x/earner", body)]);
        let gate = Gate::of(Err(io::Error::other("it is gone")));
        Arc::get_mut(&mut p).unwrap().set_gate(gate);
        let held = hold(&p, "demo").await;
        let deployed = p.deploy(&held, &spec, None).await;
        let _ = p.stop(&held, "demo", 1).await;
        let why = deployed.map(|i| i.status).unwrap_err().to_string();
        assert!(why.contains("it is gone"), "{why}");
        assert!(p.read_registry().unwrap().entries.is_empty());
    }

    /// Without the app nobody cuts the log, so it can be far too long when one comes back.
    #[test]
    fn a_long_log_leaves_its_end_and_no_more() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        std::fs::write(&log, [vec![b'a'; 5_000], vec![b'b'; 100]].concat()).unwrap();
        assert!(rotate_log_if_needed(&log, 100).unwrap());
        assert_eq!(
            std::fs::read(dir.path().join("log.1")).unwrap(),
            [b'b'; 100]
        );
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 0);
    }

    /// Something is in the way of the copy. That is said once, and the service runs.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_log_that_cannot_be_cut_is_told_once() {
        let dir = tempfile::tempdir().unwrap();
        let body = script(&format!("trap 'exit 0' TERM; echo 0123456789; {WAIT}"));
        let spec = deploy_spec("https://x/earner", &body, "none");
        let (mut p, _) = provider(dir.path(), &[("https://x/earner", body)]);
        let own = Arc::get_mut(&mut p).unwrap();
        own.log_cap = 4;
        own.log_check_interval = Duration::from_millis(10);
        std::fs::create_dir_all(p.base_dir().join("demo/log.1")).unwrap();
        let said = Arc::new(Mutex::new(Vec::new()));
        let events = Arc::clone(&said);
        p.set_event_recorder(move |_, event, _| events.lock().unwrap().push(event.to_owned()));
        let held = hold(&p, "demo").await;
        p.deploy(&held, &spec, None).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        p.stop(&held, "demo", 1).await.unwrap();
        assert_eq!(*said.lock().unwrap(), ["log_error"]);
    }

    /// Waits about a minute at most, so that a failed test leaves no process behind.
    #[cfg(unix)]
    const WAIT: &str = "i=0; while [ $i -lt 1200 ]; do sleep 0.05; i=$((i+1)); done";

    /// Waits for TERM. `on_term` runs first, with `$d` as the service folder.
    #[cfg(unix)]
    fn earner(version: &str, on_term: &str) -> Vec<u8> {
        script(&format!(
            "# {version}\nd=\"${{0%/*}}\"\ntrap '{on_term} exit 0' TERM\n: > \"$d/ready\"\n{WAIT}"
        ))
    }

    #[cfg(unix)]
    fn sha_of(b: &[u8]) -> String {
        hex::encode(Sha256::digest(b))
    }

    #[cfg(unix)]
    fn deploy_spec(url: &str, artifact: &[u8], archive: &str) -> NativeDeploySpec {
        let mut service = svc(url, &sha_of(artifact), "");
        service.binaries[0].archive = archive.into();
        NativeDeploySpec {
            slug: "demo".into(),
            service,
            ..Default::default()
        }
    }

    /// Deploys and waits until the earner's TERM trap is set.
    #[cfg(unix)]
    async fn deploy_ready(
        p: &Arc<NativeProvider>,
        held: &Arc<ServiceLock>,
        spec: &NativeDeploySpec,
    ) {
        let ready = p.base_dir().join("demo/ready");
        let _ = std::fs::remove_file(&ready);
        p.deploy(held, spec, None).await.unwrap();
        wait_for(&ready).await;
    }

    #[cfg(unix)]
    async fn wait_for(path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !path.exists() {
            assert!(Instant::now() < deadline, "{path:?} never appeared");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(unix)]
    fn recorded_pid(p: &NativeProvider) -> i32 {
        p.read_registry().unwrap().entries["demo"].pid
    }

    /// The names in the service folder that belong to an update.
    #[cfg(unix)]
    fn staging_left(p: &NativeProvider) -> bool {
        std::fs::symlink_metadata(p.base_dir().join("demo/.cashpilot-staging")).is_ok()
    }

    // An update waits until the old process has stopped: its executable is still the old
    // one when it gets TERM. The earner's own files stay.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_update_waits_for_the_old_process_to_stop() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner("v1", "cat \"$0\" > \"$d/seen\";");
        let v2 = earner("v2", "");
        let (p, _) = provider(
            dir.path(),
            &[("https://x/1", v1.clone()), ("https://x/2", v2.clone())],
        );
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &v1, "none")).await;
        let demo = p.base_dir().join("demo");
        std::fs::write(demo.join("wallet.dat"), "mine").unwrap();
        deploy_ready(&p, &held, &deploy_spec("https://x/2", &v2, "none")).await;
        let seen = std::fs::read(demo.join("seen")).unwrap();
        let installed = std::fs::read(demo.join("earner")).unwrap();
        let mark = std::fs::read_to_string(demo.join(".verified-sha256")).unwrap();
        let mine = std::fs::read(demo.join("wallet.dat")).unwrap();
        let left = staging_left(&p);
        p.stop(&held, "demo", 5).await.unwrap();
        assert!(seen == v1, "the running executable was written over");
        assert!(installed == v2);
        assert_eq!(mark, sha_of(&v2));
        assert_eq!(mine, b"mine");
        assert!(!left);
    }

    // A failed extraction changes nothing: the old process runs on, and its artifact is
    // still a true cache hit.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_extraction_leaves_the_installed_version() {
        use crate::zip::build::{Entry, zip};
        let one = |body: &[u8]| {
            zip(&[Entry {
                name: "earner",
                data: body,
                unix_mode: 0o100_755,
                deflate: false,
            }])
        };
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner("v1", "");
        let good = one(&v1);
        // One byte of the stored body changes, so its CRC no longer matches.
        let mut bad = one(&earner("v2", ""));
        let at = bad.windows(4).position(|w| w == b"# v2").unwrap();
        bad[at + 3] = b'9';
        let (p, dl) = provider(
            dir.path(),
            &[("https://x/1", good.clone()), ("https://x/2", bad.clone())],
        );
        let held = hold(&p, "demo").await;
        let spec = deploy_spec("https://x/1", &good, "zip");
        deploy_ready(&p, &held, &spec).await;
        let pid = recorded_pid(&p);
        let failed = p
            .deploy(&held, &deploy_spec("https://x/2", &bad, "zip"), None)
            .await;
        let alive = is_pid_alive(pid);
        let demo = p.base_dir().join("demo");
        let installed = std::fs::read(demo.join("earner")).unwrap();
        let left = staging_left(&p);
        let same_pid = recorded_pid(&p) == pid;
        deploy_ready(&p, &held, &spec).await;
        let fetched = dl.1.lock().unwrap().len();
        p.stop(&held, "demo", 5).await.unwrap();
        assert!(failed.is_err());
        assert!(installed == v1, "the installed file was damaged");
        assert!(alive && same_pid, "the old process was touched");
        assert!(!left);
        assert_eq!(fetched, 2, "v1 is still installed, so it is not fetched");
    }

    // Nothing installed changes until the admin step is approved.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_update_without_its_approval_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (v1, v2) = (earner("v1", ""), earner("v2", ""));
        let dl = Arc::new(MapDownloader(
            Mutex::new(
                [
                    ("https://x/1".to_owned(), v1.clone()),
                    ("https://x/2".to_owned(), v2.clone()),
                ]
                .into(),
            ),
            Mutex::new(Vec::new()),
        ));
        let fw = Arc::new(HostFirewall(FakeFirewallHost::default()));
        let mut p = NativeProvider::new(dir.path(), Arc::new(FakeDirectStart::default()), fw, dl);
        p.stop_timeout = Duration::from_secs(2);
        let p = Arc::new(p);
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &v1, "none")).await;
        let pid = recorded_pid(&p);
        let mut spec = deploy_spec("https://x/2", &v2, "none");
        spec.service.binaries[0].firewall_block = vec!["10.0.0.0/8".into()];
        let err = p.deploy(&held, &spec, None).await.unwrap_err();
        let demo = p.base_dir().join("demo");
        let installed = std::fs::read(demo.join("earner")).unwrap();
        let mark = std::fs::read_to_string(demo.join(".verified-sha256")).unwrap();
        let alive = is_pid_alive(pid);
        let left = staging_left(&p);
        p.stop(&held, "demo", 5).await.unwrap();
        assert!(matches!(
            err,
            NativeError::Firewall(FirewallError::AdminApprovalNeeded { .. })
        ));
        assert!(installed == v1, "installed before the approval");
        assert_eq!(mark, sha_of(&v1));
        assert!(alive && !left);
    }

    // The old earner puts a folder in the way as it stops, so publishing fails after the
    // stop: its files and their mark come back, and it runs again.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_publish_puts_the_previous_version_back() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner("v1", "mkdir \"$d/lib\"; : > \"$d/lib/mine\";");
        let v2 = targz(&[("earner", &earner("v2", ""), 0o755), ("lib", b"x", 0o644)]);
        let (p, dl) = provider(
            dir.path(),
            &[("https://x/1", v1.clone()), ("https://x/2", v2.clone())],
        );
        let held = hold(&p, "demo").await;
        let spec = deploy_spec("https://x/1", &v1, "none");
        deploy_ready(&p, &held, &spec).await;
        let pid = recorded_pid(&p);
        let demo = p.base_dir().join("demo");
        let failed = p
            .deploy(&held, &deploy_spec("https://x/2", &v2, "tar.gz"), None)
            .await;
        let installed = std::fs::read(demo.join("earner")).unwrap();
        let mark = std::fs::read_to_string(demo.join(".verified-sha256")).unwrap();
        let now = recorded_pid(&p);
        let alive = is_pid_alive(now);
        let left = staging_left(&p);
        let own = demo.join("lib/mine").exists();
        p.stop(&held, "demo", 5).await.unwrap();
        let err = failed.expect_err("a folder is never replaced").to_string();
        assert!(err.contains("something else has that name"), "{err}");
        assert!(installed == v1);
        assert_eq!(mark, sha_of(&v1));
        assert!(alive && now != pid, "the previous version runs again");
        assert!(own && !left);
        assert_eq!(dl.1.lock().unwrap().len(), 2);
    }

    /// The user ends an update while the old program ends for it, and then the new files cannot take
    /// their place. The old ones are back, and nothing starts any more.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_publish_of_an_ended_update_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner(
            "v1",
            ": > \"$d/ends\"; while [ ! -e \"$d/go\" ]; do sleep 0.05; done; mkdir \"$d/lib\";",
        );
        let v2 = targz(&[("earner", &earner("v2", ""), 0o755), ("lib", b"x", 0o644)]);
        let files = [("https://x/1", v1.clone()), ("https://x/2", v2.clone())];
        let (mut p, _) = provider(dir.path(), &files);
        Arc::get_mut(&mut p).unwrap().stop_timeout = Duration::from_secs(20);
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &v1, "none")).await;
        let demo = p.base_dir().join("demo");
        std::fs::remove_file(demo.join("ready")).unwrap();
        let old = recorded_pid(&p);
        let spec = deploy_spec("https://x/2", &v2, "tar.gz");
        let end = async {
            wait_for(&demo.join("ends")).await;
            spec.cancel.cancel();
            std::fs::write(demo.join("go"), "").unwrap();
        };
        let (failed, ()) = tokio::join!(p.deploy(&held, &spec, None), end);
        let now = recorded_pid(&p);
        let runs = is_pid_alive(now);
        p.stop(&held, "demo", 5).await.unwrap();
        let why = failed.expect_err("a folder is never replaced").to_string();
        assert!(why.contains("something else has that name"), "{why}");
        assert!(!runs && now == old, "it started a program after its end");
        assert!(!demo.join("ready").exists());
        assert_eq!(std::fs::read(demo.join("earner")).unwrap(), v1);
    }

    /// Without a gate too, a deploy that the user ends before the start of its program starts none.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_ended_deploy_without_a_gate_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner("v1", "");
        let (p, _) = provider(dir.path(), &[("https://x/1", v1.clone())]);
        let held = hold(&p, "demo").await;
        let spec = deploy_spec("https://x/1", &v1, "none");
        let late = |text: String| {
            if text == ts("go.runtime.native.starting", &[]) {
                spec.cancel.cancel();
            }
        };
        let done = p.deploy(&held, &spec, Some(&late)).await;
        assert!(spec.cancel.is_cancelled(), "nobody ended it");
        let entry = p.read_registry().unwrap().entries.remove("demo");
        let _ = p.stop(&held, "demo", 5).await;
        assert!(matches!(done, Err(NativeError::StopRequested)), "{done:?}");
        assert!(entry.is_none(), "it started a program after its end");
    }

    /// A service folder with v1 installed and v2 staged: `a`, `earner` and `new/z`.
    #[cfg(unix)]
    fn staged(slug_dir: &Path) -> StagedUpdate {
        std::fs::create_dir_all(slug_dir).unwrap();
        for (name, body) in [("a", "a1"), ("earner", "v1"), (".verified-sha256", "one")] {
            std::fs::write(slug_dir.join(name), body).unwrap();
        }
        let data = targz(&[
            ("a", b"a2", 0o644),
            ("earner", b"v2", 0o755),
            ("new/z", b"z2", 0o644),
        ]);
        let mut bin = svc("https://x/2", &sha_of(&data), "").binaries.remove(0);
        bin.archive = "tar.gz".into();
        StagedUpdate::extract(slug_dir, &bin, &data, 1 << 20).unwrap()
    }

    // An error halfway through the new files takes back those already in place.
    #[cfg(unix)]
    #[test]
    fn a_publish_that_fails_halfway_is_undone() {
        let dir = tempfile::tempdir().unwrap();
        let demo = dir.path().join("demo");
        let held = Arc::new(ServiceLocks::new(dir.path()).try_lock("demo").unwrap());
        let mut update = staged(&demo);
        // The executable is published last; without it every other file is in place.
        std::fs::remove_file(update.new_dir().join("earner")).unwrap();
        let failed = update.publish(&held).expect_err("a staged file is gone");
        assert!(failed.restored, "{}", failed.error);
        drop(update);
        let mut names: Vec<_> = std::fs::read_dir(&demo)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, [".verified-sha256", "a", "earner"]);
        let read = |n: &str| std::fs::read_to_string(demo.join(n)).unwrap();
        assert_eq!(
            (read("a"), read("earner"), read(".verified-sha256")),
            ("a1".into(), "v1".into(), "one".into())
        );
    }

    // The app dies in the middle of publishing: no mark vouches for the mix, `start` has
    // no executable to run, and the next deploy fetches again.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_crash_while_publishing_is_never_a_cache_hit() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner("v1", "");
        let (p, dl) = provider(dir.path(), &[("https://x/1", v1.clone())]);
        let held = hold(&p, "demo").await;
        let spec = deploy_spec("https://x/1", &v1, "none");
        deploy_ready(&p, &held, &spec).await;
        p.stop(&held, "demo", 5).await.unwrap();
        let demo = p.base_dir().join("demo");
        let update = staged(&demo);
        std::fs::write(demo.join(".verified-sha256"), sha_of(&v1)).unwrap();
        // Stops where a dead app would: before the executable, with nothing undone.
        std::fs::remove_file(update.new_dir().join("earner")).unwrap();
        update.swap(&mut Published::default()).unwrap_err();
        std::mem::forget(update);
        assert_eq!(std::fs::read(demo.join("a")).unwrap(), b"a2");
        assert!(!demo.join(".verified-sha256").exists());
        let err = p.start(&held, "demo").await.unwrap_err();
        assert!(!demo.join("earner").exists(), "{err}");
        deploy_ready(&p, &held, &spec).await;
        let installed = std::fs::read(demo.join("earner")).unwrap();
        p.stop(&held, "demo", 5).await.unwrap();
        assert!(installed == v1);
        assert_eq!(dl.1.lock().unwrap().len(), 2, "fetched again");
        assert!(!staging_left(&p));
    }

    /// The previous files still kept in the staging folder, sorted.
    #[cfg(unix)]
    fn kept(demo: &Path) -> Vec<String> {
        let mut found = Vec::new();
        for dir in std::fs::read_dir(demo.join(".cashpilot-staging/old"))
            .into_iter()
            .flatten()
        {
            for f in std::fs::read_dir(dir.unwrap().path()).unwrap() {
                found.push(std::fs::read_to_string(f.unwrap().path()).unwrap());
            }
        }
        found.sort();
        found
    }

    // Previous files that are not back in place may be the only copies. A deploy that
    // fails at any step leaves them; one that works clears them.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn kept_files_stay_until_a_publish_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let v3 = earner("v3", "");
        let broken = targz(&[("other", b"x", 0o644)]);
        let blocked = targz(&[("earner", b"v4", 0o755), ("lib", b"x", 0o644)]);
        let dl = Arc::new(MapDownloader(
            Mutex::new(
                [
                    ("https://x/3".to_owned(), v3.clone()),
                    ("https://x/broken".to_owned(), broken.clone()),
                    ("https://x/blocked".to_owned(), blocked.clone()),
                ]
                .into(),
            ),
            Mutex::new(Vec::new()),
        ));
        let fw = Arc::new(HostFirewall(FakeFirewallHost::default()));
        let p = Arc::new(NativeProvider::new(
            dir.path(),
            Arc::new(FakeDirectStart::default()),
            fw,
            dl,
        ));
        let held = hold(&p, "demo").await;
        let demo = p.base_dir().join("demo");

        // The undo cannot put `a` back, because a folder took its name.
        let update = staged(&demo);
        let mut done = Published::default();
        update.swap(&mut done).unwrap();
        std::fs::remove_file(demo.join("a")).unwrap();
        std::fs::create_dir(demo.join("a")).unwrap();
        assert!(!update.undo(&done));
        drop(update);
        let only = vec!["a1".to_owned(), "one".to_owned()];
        assert_eq!(kept(&demo), only, "the failed undo keeps its copies");

        let good = deploy_spec("https://x/3", &v3, "none");
        let mut unapproved = good.clone();
        unapproved.service.binaries[0].firewall_block = vec!["10.0.0.0/8".into()];
        std::fs::create_dir(demo.join("lib")).unwrap();
        for (step, spec) in [
            ("download", deploy_spec("https://x/404", &v3, "none")),
            ("checksum", deploy_spec("https://x/3", b"else", "none")),
            (
                "extraction",
                deploy_spec("https://x/broken", &broken, "zip"),
            ),
            (
                "executable",
                deploy_spec("https://x/broken", &broken, "tgz"),
            ),
            ("name", deploy_spec("https://x/blocked", &blocked, "tgz")),
            ("approval", unapproved),
        ] {
            assert!(p.deploy(&held, &spec, None).await.is_err(), "{step}");
            assert_eq!(kept(&demo), only, "lost at the {step} step");
        }

        // A publish that fails and is undone leaves them too, and adds none.
        let bin = &deploy_spec("https://x/3", &v3, "none").service.binaries[0];
        let mut update = StagedUpdate::extract(&demo, bin, &v3, 1 << 20).unwrap();
        std::fs::remove_file(update.new_dir().join("earner")).unwrap();
        assert!(update.publish(&held).unwrap_err().restored);
        assert_eq!(kept(&demo), only);

        deploy_ready(&p, &held, &good).await;
        let left = staging_left(&p);
        p.stop(&held, "demo", 5).await.unwrap();
        assert!(!left, "a publish that works clears them");
    }

    // Each publish that dies keeps its own copies, up to a limit; then an update is
    // refused before anything installed changes.
    #[cfg(unix)]
    #[test]
    fn kept_files_do_not_pile_up_without_limit() {
        let dir = tempfile::tempdir().unwrap();
        let demo = dir.path().join("demo");
        for n in 1..=MAX_KEPT {
            let update = staged(&demo);
            update.swap(&mut Published::default()).unwrap();
            std::mem::forget(update);
            clear_staging(&demo.join(STAGING_DIR)).unwrap();
            // `new/z` is first installed by round one, so that round keeps one less.
            assert_eq!(kept(&demo).len(), 4 * n - 1, "each keeps its own");
        }
        let bin = svc("https://x/1", &"a".repeat(64), "").binaries.remove(0);
        let err = StagedUpdate::extract(&demo, &bin, b"v3", 1 << 20)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("move that folder away"), "{err}");
        assert_eq!(kept(&demo).len(), 4 * MAX_KEPT - 1);
        assert_eq!(std::fs::read(demo.join("earner")).unwrap(), b"v2");
    }

    // A deploy and a restart that may not start from this computer's own IP leave the running
    // process and its files alone. A start is refused too. Only the deploy has the consent
    // to leave a route.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_deploy_or_restart_leaves_the_process_running() {
        let dir = tempfile::tempdir().unwrap();
        let (v1, v2) = (earner("v1", ""), earner("v2", ""));
        let direct = Arc::new(FakeDirectStart::default());
        let (p, _) = provider_asking(
            dir.path(),
            &[("https://x/1", v1.clone()), ("https://x/2", v2.clone())],
            direct.clone(),
        );
        let held = hold(&p, "demo").await;
        let mut spec = deploy_spec("https://x/1", &v1, "none");
        spec.leaving = Some(7);
        deploy_ready(&p, &held, &spec).await;
        let asked = direct.asked();
        let pid = recorded_pid(&p);
        direct.refuse("proxied_only");
        let deployed = p
            .deploy(&held, &deploy_spec("https://x/2", &v2, "none"), None)
            .await
            .map(|_| ());
        let restarted = p.restart(&held, "demo", 5).await;
        let same = recorded_pid(&p) == pid && is_pid_alive(pid);
        let installed = std::fs::read(p.base_dir().join("demo/earner")).unwrap();
        p.stop(&held, "demo", 5).await.unwrap();
        let started = p.start(&held, "demo").await;
        let now = recorded_pid(&p);
        if now != 0 {
            p.stop(&held, "demo", 5).await.unwrap();
        }
        let demo = || "demo".to_owned();
        assert_eq!(asked, [(demo(), Some(7)), (demo(), Some(7))]);
        for refused in [deployed, restarted, started] {
            assert!(
                matches!(refused, Err(NativeError::NotDirect(_))),
                "{refused:?}"
            );
        }
        assert!(same, "the old process was stopped for nothing");
        assert!(installed == v1);
        assert_eq!(now, 0);
        assert!(direct.asked()[2..].iter().all(|(_, l)| l.is_none()));
    }

    #[test]
    fn only_an_answer_says_that_a_child_has_ended() {
        let ended = Some(std::process::ExitStatus::default());
        assert!(has_ended(&Ok(ended)));
        assert!(!has_ended(&Ok(None)));
        assert!(!has_ended(&Err(io::Error::other("no answer"))));
    }

    // A crashed process that may not start again stays stopped, once and for good.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_respawn_ends_the_supervisor() {
        let dir = tempfile::tempdir().unwrap();
        let body = script(
            "d=\"${0%/*}\"; i=0; while [ ! -e \"$d/go\" ] && [ $i -lt 1200 ]; do sleep 0.05; i=$((i+1)); done; exit 3",
        );
        let direct = Arc::new(FakeDirectStart::default());
        let (p, _) = provider_asking(dir.path(), &[("https://x/1", body.clone())], direct.clone());
        let events = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let ev = events.clone();
        p.set_event_recorder(move |_, e, d| ev.lock().unwrap().push((e.to_owned(), d.to_owned())));
        let held = hold(&p, "demo").await;
        p.deploy(&held, &deploy_spec("https://x/1", &body, "none"), None)
            .await
            .unwrap();
        let mp = p.procs.lock().unwrap()["demo"].clone();
        direct.refuse("route_locked");
        drop(held);
        std::fs::write(p.base_dir().join("demo/go"), "").unwrap();
        tokio::time::timeout(Duration::from_secs(20), mp.done.cancelled())
            .await
            .expect("the supervisor ends");
        let events = events.lock().unwrap().clone();
        let refusals = events.iter().filter(|(e, _)| e == "restart_error");
        assert_eq!(refusals.count(), 1, "{events:?}");
        assert!(!events.iter().any(|(e, _)| e == "restarted"), "{events:?}");
        assert!(
            events
                .iter()
                .any(|(_, d)| d.contains("kept stopped: not from this IP")),
            "{events:?}"
        );
        assert_eq!(
            p.read_registry().unwrap().entries["demo"].desired,
            "stopped"
        );
        assert!(p.procs.lock().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn what_was_not_measured_is_not_known() {
        let dir = tempfile::tempdir().unwrap();
        let body = earner("v1", "");
        let (p, _) = provider(dir.path(), &[("https://x/1", body.clone())]);
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &body, "none")).await;
        let measured = || p.measured().unwrap().remove(0);
        let now = measured();
        assert_eq!(
            (now.status.as_str(), now.usage.cpu_percent),
            ("running", None)
        );
        assert!(now.usage.memory_mb.unwrap() > 0.0);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert!(measured().usage.cpu_percent.is_some());
        assert_eq!(p.list().unwrap()[0].usage, Usage::default());

        // The number of the program is somebody else's now.
        let list = std::fs::read(&p.state_path).unwrap();
        let started = p.read_registry().unwrap().entries["demo"].create_time;
        let mut other: serde_json::Value = serde_json::from_slice(&list).unwrap();
        let entry = &mut other["entries"]["demo"];
        entry["createTime"] = (started - 60_000).into();
        for by_boot in ["bootId", "startTicks"] {
            entry.as_object_mut().unwrap().remove(by_boot);
        }
        std::fs::write(&p.state_path, other.to_string()).unwrap();
        let strange = measured();

        // The start is open: nobody has confirmed the program. Then it is, but which program it is
        // could not be read.
        let mut open: serde_json::Value = serde_json::from_slice(&list).unwrap();
        for mark in [STARTING_FIELD, WANTED_FIELD] {
            open["entries"]["demo"][mark] = true.into();
        }
        std::fs::write(&p.state_path, open.to_string()).unwrap();
        let starting = measured();
        let entry = open["entries"]["demo"].as_object_mut().unwrap();
        entry.remove(WANTED_FIELD);
        std::fs::write(&p.state_path, open.to_string()).unwrap();
        let confirmed = measured();
        std::fs::write(&p.state_path, list).unwrap();
        assert_eq!(
            (starting.status.as_str(), starting.usage),
            ("running", Usage::default())
        );
        assert_eq!(confirmed.status, "running");
        assert!(confirmed.usage.memory_mb.unwrap() > 0.0);
        assert_eq!(
            (strange.status.as_str(), strange.usage),
            ("stopped", Usage::default())
        );

        p.stop(&held, "demo", 0).await.unwrap();
        let ended = measured();
        assert_eq!(
            (ended.status.as_str(), ended.usage),
            ("stopped", Usage::default())
        );
    }

    // The number of an ended service can go to a program of somebody else, which has a group of its
    // own then. Neither the look at the service nor its stop may end that one.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_process_group_of_a_stranger_lives_on() {
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let body = earner("v1", "");
        let (mut p, _) = provider(dir.path(), &[("https://x/1", body.clone())]);
        // Until this stop, the number is still that of the service.
        let given_away = Arc::new(std::sync::OnceLock::<(CancellationToken, _)>::new());
        let until = Arc::clone(&given_away);
        let real = Arc::clone(&p.probe_fn);
        let stranger = std::process::Command::new("/bin/sleep")
            .arg("60")
            .process_group(0)
            .spawn();
        let mut stranger = stranger.unwrap();
        let number = stranger.id() as i32;
        Arc::get_mut(&mut p).unwrap().probe_fn = Arc::new(move |pid| match until.get() {
            Some((stop, is)) if pid == number && !stop.is_cancelled() => ProcessProbe::Alive(
                cashpilot_desktop_runtime::uninstall::ProcessIdentity::clone(is),
            ),
            _ => real(pid),
        });
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &body, "none")).await;
        let mp = p.procs.lock().unwrap()["demo"].clone();
        let mut entry = p.read_registry().unwrap().entries["demo"].clone();
        entry.pid = number;
        entry.create_time -= 60_000;
        // Those of Linux say it too, but they are those of the service.
        entry.extra.clear();
        entry
            .extra
            .insert(OWN_GROUP_FIELD.into(), serde_json::Value::Bool(true));
        let watched = p.watch_adopted(&mp, &entry).await;
        let after_the_look = stranger.try_wait().unwrap();

        let is = cashpilot_desktop_runtime::uninstall::ProcessIdentity {
            exe_path: entry.exe_path.clone(),
            create_time_ms: entry.create_time,
        };
        given_away.set((mp.stop.clone(), is)).unwrap();
        let stop = async {
            tokio::time::sleep(p.adopt_poll_interval * 2).await;
            mp.stop.cancel();
        };
        let (stopped, ()) = tokio::join!(p.watch_adopted(&mp, &entry), stop);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let after_the_stop = stranger.try_wait().unwrap();
        let _ = stranger.kill();
        let _ = stranger.wait();
        p.stop(&held, "demo", 5).await.unwrap();
        assert!(matches!(watched, AdoptedOutcome::Exited));
        assert!(matches!(stopped, AdoptedOutcome::Stopped));
        assert_eq!((after_the_look, after_the_stop), (None, None));
    }

    // A supervisor that lost its child, but whose service still runs by the list, starts no second.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_second_one_starts_beside_one_that_runs() {
        let dir = tempfile::tempdir().unwrap();
        let body = earner("v1", "");
        let (p, _) = provider(dir.path(), &[("https://x/1", body.clone())]);
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &body, "none")).await;
        let mp = p.procs.lock().unwrap()["demo"].clone();
        let first = recorded_pid(&p);
        let again = p.respawn_held(&held, &mp).await;
        let now = recorded_pid(&p);
        if now != first {
            let _ = os_signal(first as u32, true);
        }
        p.stop(&held, "demo", 5).await.unwrap();
        assert!(matches!(again, Ok(false)), "{again:?}");
        assert_eq!(now, first);
    }

    /// The rule of the firewall is deleted while the program runs. A restart by the app then needs it
    /// as a normal start does, and nobody is asked for it. The wish to run stays.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_restart_by_the_app_needs_the_rule_of_the_firewall() {
        let dir = tempfile::tempdir().unwrap();
        let body = earner("v1", "");
        let fw = Arc::new(HostFirewall(FakeFirewallHost::default()));
        let (mut p, _) = provider(dir.path(), &[("https://x/1", body.clone())]);
        Arc::get_mut(&mut p).unwrap().firewall = fw.clone();
        let said = Arc::new(Mutex::new(Vec::new()));
        let events = Arc::clone(&said);
        p.set_event_recorder(move |_, event, why| {
            let event = (event.to_owned(), why.to_owned());
            events.lock().unwrap().push(event);
        });
        let restarts = |event: &str| {
            let said = said.lock().unwrap();
            said.iter().filter(|(is, _)| is == event).count()
        };
        let mut spec = deploy_spec("https://x/1", &body, "none");
        spec.service.binaries[0].firewall_block = vec!["10.0.0.0/8".into()];
        spec.admin_approval = Some(p.admin_step(&spec.service, "demo").unwrap());
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &spec).await;
        drop(held);

        // With the rule it is started again.
        let first = recorded_pid(&p);
        os_signal(first as u32, true).unwrap();
        let late = Instant::now() + Duration::from_secs(20);
        while restarts("restarted") == 0 {
            assert!(Instant::now() < late, "{:?}", said.lock().unwrap());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let second = recorded_pid(&p);

        let rules = std::mem::take(&mut *fw.0.rules.lock().unwrap());
        os_signal(second as u32, true).unwrap();
        while restarts("restarted") + restarts("restart_error") < 2 {
            assert!(Instant::now() < late, "{:?}", said.lock().unwrap());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let without = recorded_pid(&p);
        let entry = p.read_registry().unwrap().entries["demo"].clone();
        let held = hold(&p, "demo").await;
        let refused = p.start(&held, "demo").await;
        *fw.0.rules.lock().unwrap() = rules;
        let again = p.start(&held, "demo").await;
        p.stop(&held, "demo", 5).await.unwrap();
        assert_ne!(first, second);
        assert_eq!(without, second, "it was started without the rule");
        let said = said.lock().unwrap();
        let why = &said.iter().find(|(event, _)| event == "restart_error");
        assert!(why.unwrap().1.contains("Firewall"), "{said:?}");
        assert_eq!(entry.desired, "running");
        assert!(matches!(refused, Err(NativeError::Firewall(_))));
        again.unwrap();
        assert_eq!(fw.0.scripts.lock().unwrap().len(), 1, "it asked again");
    }

    // An entry without the mark of this engine is that of an earlier version. It can be
    // at work, so its process is left alone. One of this engine is looked after in any case.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn what_an_earlier_version_started_is_not_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let body = earner("v1", "");
        let (mut p, _) = provider(dir.path(), &[("https://x/1", body.clone())]);
        let yes = Arc::new(AtomicBool::new(true));
        let says = Arc::clone(&yes);
        Arc::get_mut(&mut p)
            .unwrap()
            .set_may_start(move || match says.load(Ordering::SeqCst) {
                true => Ok(()),
                false => Err("an upgrade is open".to_owned()),
            });
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &body, "none")).await;
        let first = recorded_pid(&p);
        drop(held);
        p.detach_all().await;
        yes.store(false, Ordering::SeqCst);
        let of_ours = p.take_over_slug("demo").await;
        p.detach_all().await;
        let held = hold(&p, "demo").await;
        let forget = |e: &mut Option<NativeRegistryEntry>| {
            e.as_mut().unwrap().extra.remove(OWN_GROUP_FIELD);
        };
        p.update_entry(&held, forget).await.unwrap();
        drop(held);
        let of_the_earlier = p.take_over_slug("demo").await;
        let nobody = !p.is_supervised("demo");
        yes.store(true, Ordering::SeqCst);
        let after_a_yes = p.take_over_slug("demo").await;
        let same = recorded_pid(&p) == first && is_pid_alive(first);
        let held = hold(&p, "demo").await;
        p.stop(&held, "demo", 5).await.unwrap();
        assert!(matches!(of_ours, Ok(true)), "{of_ours:?}");
        assert!(
            matches!(&of_the_earlier, Err(NativeError::NotNow(_))),
            "{of_the_earlier:?}"
        );
        assert!(nobody);
        assert!(
            matches!(&after_a_yes, Err(NativeError::NotNow(_))) && same,
            "{after_a_yes:?}"
        );
    }

    // While nothing may start in the data folder, an ended service waits. That is no crash: it is
    // said once and not tried again and again, and the wish stays, for who asks again later.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_ended_service_waits_while_nothing_may_start() {
        let dir = tempfile::tempdir().unwrap();
        let body = earner("v1", "");
        let (mut p, _) = provider(dir.path(), &[("https://x/1", body.clone())]);
        let no = Arc::new(Mutex::new(false));
        let (asked, says_no) = (
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            Arc::clone(&no),
        );
        let count = Arc::clone(&asked);
        Arc::get_mut(&mut p).unwrap().set_may_start(move || {
            count.fetch_add(1, Ordering::SeqCst);
            match *says_no.lock().unwrap() {
                true => Err("an upgrade is open".to_owned()),
                false => Ok(()),
            }
        });
        let events = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let ev = events.clone();
        p.set_event_recorder(move |_, e, d| ev.lock().unwrap().push((e.to_owned(), d.to_owned())));
        let held = hold(&p, "demo").await;
        let spec = deploy_spec("https://x/1", &body, "none");
        deploy_ready(&p, &held, &spec).await;
        let first = recorded_pid(&p);
        *no.lock().unwrap() = true;
        for refused in [
            p.restart(&held, "demo", 5).await,
            p.deploy(&held, &spec, None).await.map(|_| ()),
        ] {
            assert!(
                matches!(&refused, Err(NativeError::NotNow(why)) if why == "an upgrade is open"),
                "{refused:?}"
            );
        }
        assert!(is_pid_alive(first), "it was ended for nothing");
        assert!(p.is_supervised("demo"));
        let mp = p.procs.lock().unwrap()["demo"].clone();
        drop(held);
        asked.store(0, Ordering::SeqCst);
        cashpilot_desktop_runtime::process_probe::signal_pid(first as u32, true).unwrap();
        tokio::time::timeout(Duration::from_secs(20), mp.done.cancelled())
            .await
            .expect("the supervisor ends");
        // Longer than the time until each next try.
        tokio::time::sleep(p.backoff_max * 5).await;
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        let said = events.lock().unwrap().clone();
        let said = said.iter().filter(|(e, _)| e.starts_with("restart"));
        let said: Vec<_> = said.map(|(e, d)| (e.as_str(), d.as_str())).collect();
        assert_eq!(said, [("restart_error", "an upgrade is open")]);
        assert_eq!(
            p.read_registry().unwrap().entries["demo"].desired,
            "running"
        );
        assert!(!p.is_supervised("demo"));

        let held = hold(&p, "demo").await;
        p.start(&held, "demo").await.unwrap_err();
        *no.lock().unwrap() = false;
        p.start(&held, "demo").await.unwrap();
        assert!(p.is_supervised("demo") && recorded_pid(&p) != first);
        p.stop(&held, "demo", 5).await.unwrap();
    }

    // The same when that cannot be recorded: the list still says that it runs, so it is said.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_respawn_says_that_its_stop_is_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let body = waits_for_go();
        let direct = Arc::new(FakeDirectStart::default());
        let (p, _) = provider_asking(dir.path(), &[("https://x/1", body.clone())], direct.clone());
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let ev = events.clone();
        p.set_event_recorder(move |_, _, d| ev.lock().unwrap().push(d.to_owned()));
        let held = hold(&p, "demo").await;
        p.deploy(&held, &deploy_spec("https://x/1", &body, "none"), None)
            .await
            .unwrap();
        let mp = p.procs.lock().unwrap()["demo"].clone();
        direct.refuse("route_locked");
        drop(held);
        // Another writer keeps the list.
        let list = p
            .locks
            .path("_native-list")
            .with_file_name("_native-list.lock");
        let list = std::fs::File::options()
            .read(true)
            .write(true)
            .open(list)
            .unwrap();
        list.lock().unwrap();
        std::fs::write(p.base_dir().join("demo/go"), "").unwrap();
        tokio::time::timeout(Duration::from_secs(20), mp.done.cancelled())
            .await
            .expect("the supervisor ends");
        let events = events.lock().unwrap().clone();
        let said = |what: &str| events.iter().filter(|d| d.contains(what)).count();
        assert_eq!(said("kept stopped"), 1, "{events:?}");
        assert_eq!(said("could not be recorded"), 1, "{events:?}");
    }

    // A new child can show this program for a moment. That is not recorded, neither at the first
    // start nor at a restart after a crash. When it stays so, the child ends and the start fails.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_new_child_is_recorded_with_its_own_program() {
        for shows_it in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let body = waits_for_go();
            let (mut p, _) = provider(dir.path(), &[("https://x/1", body.clone())]);
            let own = os_identity(std::process::id() as i32).unwrap().0;
            let looks = Arc::new(Mutex::new(BTreeMap::<i32, usize>::new()));
            let seen = looks.clone();
            let provider = Arc::get_mut(&mut p).unwrap();
            if !shows_it {
                provider.identity_wait = Duration::ZERO;
            }
            let this = own.clone();
            provider.set_identity_fn(move |pid| {
                let (exe, created) = os_identity(pid)?;
                let mut seen = seen.lock().unwrap();
                let n = seen.entry(pid).or_default();
                *n += 1;
                let early = *n <= 3 || !shows_it;
                Some((if early { this.clone() } else { exe }, created))
            });
            let held = hold(&p, "demo").await;
            let done = p
                .deploy(&held, &deploy_spec("https://x/1", &body, "none"), None)
                .await;
            if !shows_it {
                let err = done.unwrap_err().to_string();
                assert!(err.contains("did not show its own program"), "{err}");
                assert!(p.read_registry().unwrap().entries.is_empty());
                assert!(p.procs.lock().unwrap().is_empty());
                let looked: Vec<i32> = looks.lock().unwrap().keys().copied().collect();
                let left = looked
                    .into_iter()
                    .filter(|pid| *pid != std::process::id() as i32 && is_pid_alive(*pid));
                assert_eq!(left.count(), 0, "the child runs on");
                continue;
            }
            done.unwrap();
            let first = p.read_registry().unwrap().entries["demo"].clone();
            drop(held);
            std::fs::write(p.base_dir().join("demo/go"), "").unwrap();
            let again = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let now = p.read_registry().unwrap().entries["demo"].clone();
                    if now.pid != first.pid {
                        return now;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("it starts again");
            let ours = p.ownership(&again) == EntryOwnership::Ours;
            let held = hold(&p, "demo").await;
            p.stop(&held, "demo", 5).await.unwrap();
            assert_ne!(first.exe_path, own);
            assert_ne!(again.exe_path, own);
            assert!(ours);
        }
    }

    /// Ends when the file `go` is beside it, and after about a minute without one, so that a
    /// failed test leaves no process behind.
    #[cfg(unix)]
    fn waits_for_go() -> Vec<u8> {
        script(
            "d=\"${0%/*}\"; i=0; while [ ! -e \"$d/go\" ] && [ $i -lt 1200 ]; do sleep 0.05; i=$((i+1)); done; rm \"$d/go\"",
        )
    }

    /// The gate has said that the program runs, and then nobody can read the program. That is no
    /// yes, and no end either: the program runs on, nothing starts beside it, and its start is
    /// settled at a later look. The user wanted it, so when it ended meanwhile it starts again,
    /// unless a stop came in between.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_that_nobody_can_read_is_not_confirmed() {
        for (ends, stop) in [(false, false), (true, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let body = waits_for_go();
            let (mut p, _) = provider(dir.path(), &[("https://x/1", body.clone())]);
            let hidden = Arc::new(AtomicBool::new(false));
            let hides = hidden.clone();
            Arc::get_mut(&mut p).unwrap().set_probe_fn(move |pid| {
                match hides.load(Ordering::SeqCst) {
                    true => ProcessProbe::Unreadable {
                        create_time_ms: None,
                        reason: "no".into(),
                    },
                    false => look_at_pid(pid).into(),
                }
            });
            let now = || p.read_registry().unwrap().entries["demo"].clone();
            let held = hold(&p, "demo").await;
            let spec = deploy_spec("https://x/1", &body, "none");
            p.deploy(&held, &spec, None).await.unwrap();
            p.stop(&held, "demo", 5).await.unwrap();
            let mut entry = now();
            assert_eq!(entry.desired, "stopped");
            // On Linux it has more marks of the process before.
            entry.extra.clear();
            for mark in [OWN_GROUP_FIELD, STARTING_FIELD, WANTED_FIELD] {
                entry.extra.insert(mark.into(), true.into());
            }

            hidden.store(true, Ordering::SeqCst);
            let mut program = tokio::process::Command::new("/bin/sleep")
                .arg("60")
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let pid = program.id().unwrap();
            let (exe_path, create_time) = os_identity(pid as i32).unwrap();
            let made = serde_json::to_string(&GateMade {
                pid,
                exe_path,
                create_time,
            });
            // Stands for the gate on Windows, which makes the program beside itself.
            let mut gate = tokio::process::Command::new("/bin/sh")
                .args(["-c", "read -r a; echo \"$MADE\" >&2; read -r b"])
                .env("MADE", format!("{GATE_MADE}{}", made.unwrap()))
                .stdin(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let pipes = GatePipes {
                to: gate.stdin.take().unwrap(),
                from: tokio::io::BufReader::new(gate.stderr.take().unwrap()),
                args: Vec::new(),
            };
            let gate_pid = gate.id().unwrap() as i32;
            let mp = idle("demo");
            mp.inner.lock().unwrap().child = Some(gate);
            let no_end = StartEnds::default();
            let started = p.start_beside_the_gate(&held, &mp, entry, gate_pid, pipes, &no_end);
            started.await.unwrap();
            let open = now();
            assert!(is_starting_entry(&open) && mp.still_starts(), "{open:?}");
            assert_eq!(open.pid, pid as i32);
            assert!(program.try_wait().unwrap().is_none(), "it was ended");
            p.settle_start(&held, "demo").await.unwrap();
            assert_eq!(now(), open, "nobody could tell");
            let second = p.start(&held, "demo").await.unwrap_err().to_string();
            assert!(second.contains("no"), "{second}");
            assert_eq!(now(), open, "a second one was started");
            if stop {
                p.stop(&held, "demo", 0).await.unwrap_err();
                assert_eq!((now().pid, now().desired.as_str()), (open.pid, "stopped"));
            }
            if ends {
                program.kill().await.unwrap();
            }

            hidden.store(false, Ordering::SeqCst);
            p.settle_start(&held, "demo").await.unwrap();
            let settled = now();
            assert!(!is_starting_entry(&settled) && !settled.extra.contains_key(GATE_FIELD));
            let expected = (
                if ends { 0 } else { open.pid },
                if stop { "stopped" } else { "running" },
            );
            assert_eq!((settled.pid, settled.desired.as_str()), expected);
            if ends && !stop {
                // What the round of the app does with a service that is wanted and does not run.
                assert_eq!(p.list().unwrap()[0].status, "stopped");
                p.start(&held, "demo").await.unwrap();
                let again = now();
                let runs = p.ownership(&again) == EntryOwnership::Ours;
                p.stop(&held, "demo", 5).await.unwrap();
                assert!(runs && again.pid != open.pid, "{again:?}");
            }
        }
    }

    /// An update that failed starts the version of before again, and that one can be a start that
    /// nobody confirmed. The confirmation is a write of the update like the others.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_is_in_the_confirmation_of_an_older_start() {
        for (stop, expected) in [(false, "running"), (true, "stopped")] {
            let dir = tempfile::tempdir().unwrap();
            let body = waits_for_go();
            let (p, _) = provider(dir.path(), &[("https://x/1", body.clone())]);
            let held = hold(&p, "demo").await;
            let spec = deploy_spec("https://x/1", &body, "none");
            p.deploy(&held, &spec, None).await.unwrap();
            p.detach("demo").await;
            let starts = |entry: &mut Option<NativeRegistryEntry>| {
                for mark in [STARTING_FIELD, WANTED_FIELD] {
                    entry
                        .as_mut()
                        .unwrap()
                        .extra
                        .insert(mark.into(), true.into());
                }
            };
            p.update_entry(&held, starts).await.unwrap();

            let ends = StartEnds::default();
            ends.stopped_by_user.store(stop, Ordering::SeqCst);
            p.start_until(&held, "demo", &ends).await.unwrap();
            let entry = p.read_registry().unwrap().entries["demo"].clone();
            p.stop(&held, "demo", 5).await.unwrap();
            assert!(!is_starting_entry(&entry), "{entry:?}");
            assert_eq!(entry.desired, expected);
        }
    }

    /// The list right after a start that failed, before anybody could save the stop again. The
    /// killed program has ended, or it has not and its entry stays.
    #[tokio::test]
    async fn a_stop_is_in_both_ways_back_of_a_failed_start() {
        for (has_ended, stop) in [(true, false), (true, true), (false, false), (false, true)] {
            let dir = tempfile::tempdir().unwrap();
            let (p, _) = provider(dir.path(), &[]);
            let held = hold(&p, "demo").await;
            let before = NativeRegistryEntry {
                slug: "demo".into(),
                pid: 11,
                desired: "running".into(),
                ..Default::default()
            };
            let mut starts = NativeRegistryEntry {
                pid: 12,
                ..before.clone()
            };
            for mark in [STARTING_FIELD, WANTED_FIELD] {
                starts.extra.insert(mark.into(), true.into());
            }
            let write = |entry: &mut Option<_>| *entry = Some(starts.clone());
            p.update_entry(&held, write).await.unwrap();
            let mp = idle("demo");
            mp.inner.lock().unwrap().pid = (!has_ended).then_some(12);

            let ends = StartEnds::default();
            ends.stopped_by_user.store(stop, Ordering::SeqCst);
            p.take_back(&held, &mp, Some(before), &ends).await;
            let now = p.read_registry().unwrap().entries["demo"].clone();
            let wish = if stop { "stopped" } else { "running" };
            let pid = if has_ended { 11 } else { 12 };
            assert_eq!((now.pid, now.desired.as_str()), (pid, wish));
            assert_eq!(is_starting_entry(&now), !has_ended);
            assert!(!now.extra.contains_key(WANTED_FIELD), "{now:?}");
            assert_eq!(mp.inner.lock().unwrap().recorded.as_ref(), Some(&now));
        }
    }

    /// The first answer is slow, and it is old when it comes.
    #[tokio::test]
    async fn a_slow_answer_about_an_identity_is_not_the_last_one() {
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let answer = ask_again(|| match asked.fetch_add(1, Ordering::SeqCst) {
            0 => {
                std::thread::sleep(ALONE_WAIT + Duration::from_millis(50));
                Err("taken")
            }
            _ => Ok("free"),
        });
        assert_eq!(answer.await, Ok("free"));
        // It ends, although nobody gives it up.
        assert_eq!(ask_again(|| Err::<(), _>("taken")).await, Err("taken"));
    }

    // The wait for a new child's own program lets the other tasks run, also on one thread.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_wait_for_a_new_child_lets_others_run() {
        let dir = tempfile::tempdir().unwrap();
        let body = waits_for_go();
        let (mut p, _) = provider(dir.path(), &[("https://x/1", body.clone())]);
        let own = os_identity(std::process::id() as i32).unwrap().0;
        let (looked, ran) = (
            Arc::new(tokio::sync::Notify::new()),
            CancellationToken::new(),
        );
        let (look, seen) = (looked.clone(), ran.clone());
        let provider = Arc::get_mut(&mut p).unwrap();
        provider.identity_wait = Duration::from_secs(10);
        provider.set_identity_fn(move |pid| {
            let (exe, created) = os_identity(pid)?;
            look.notify_one();
            Some((
                if seen.is_cancelled() {
                    exe
                } else {
                    own.clone()
                },
                created,
            ))
        });
        tokio::spawn(async move {
            looked.notified().await;
            ran.cancel();
        });
        let held = hold(&p, "demo").await;
        p.deploy(&held, &deploy_spec("https://x/1", &body, "none"), None)
            .await
            .unwrap();
        p.stop(&held, "demo", 5).await.unwrap();
    }

    // A start that is dropped while it waits for the child leaves no process behind, and nothing
    // that a later stop or deploy could wait for.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dropped_start_ends_its_child() {
        let dir = tempfile::tempdir().unwrap();
        let body = waits_for_go();
        let (mut p, _) = provider(dir.path(), &[("https://x/1", body.clone())]);
        let me = std::process::id() as i32;
        let own = os_identity(me).unwrap().0;
        let (child, mut looks) = tokio::sync::watch::channel(0);
        let provider = Arc::get_mut(&mut p).unwrap();
        provider.identity_wait = Duration::from_secs(60);
        provider.set_identity_fn(move |pid| {
            let (_, created) = os_identity(pid)?;
            if pid != me {
                child.send_replace(pid);
            }
            Some((own.clone(), created))
        });
        let held = hold(&p, "demo").await;
        let spec = deploy_spec("https://x/1", &body, "none");
        let pid = {
            let deploy = p.deploy(&held, &spec, None);
            tokio::select! {
                done = deploy => panic!("it ended by itself: {:?}", done.map(|_| ())),
                pid = looks.wait_for(|pid| *pid != 0) => *pid.unwrap(),
            }
        };
        let gone = tokio::time::timeout(Duration::from_secs(20), async {
            while is_pid_alive(pid) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let gone = gone.await.is_ok();
        let _ = os_signal(pid as u32, true);
        assert!(gone, "the child runs on");
        assert!(p.procs.lock().unwrap().is_empty());
        assert!(p.read_registry().unwrap().entries.is_empty());
    }

    // A restart after a crash that cannot be recorded has ended its child when it returns, and
    // its pid is not kept.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_restart_that_is_not_recorded_keeps_no_pid() {
        let dir = tempfile::tempdir().unwrap();
        let body = waits_for_go();
        let (mut p, _) = provider(dir.path(), &[("https://x/1", body.clone())]);
        let me = std::process::id() as i32;
        let own = os_identity(me).unwrap().0;
        let pids = Arc::new(Mutex::new(Vec::new()));
        let seen = pids.clone();
        let provider = Arc::get_mut(&mut p).unwrap();
        provider.identity_wait = Duration::ZERO;
        provider.max_restarts = 1;
        provider.set_identity_fn(move |pid| {
            let (exe, created) = os_identity(pid)?;
            let mut seen = seen.lock().unwrap();
            if pid != me && !seen.contains(&pid) {
                seen.push(pid);
            }
            let hides = pid == me || seen.first() != Some(&pid);
            Some((if hides { own.clone() } else { exe }, created))
        });
        let held = hold(&p, "demo").await;
        p.deploy(&held, &deploy_spec("https://x/1", &body, "none"), None)
            .await
            .unwrap();
        let mp = p.procs.lock().unwrap()["demo"].clone();
        drop(held);
        std::fs::write(p.base_dir().join("demo/go"), "").unwrap();
        tokio::time::timeout(Duration::from_secs(20), mp.done.cancelled())
            .await
            .expect("the supervisor gives up");
        let pids = pids.lock().unwrap().clone();
        assert_eq!(pids.len(), 2, "{pids:?}");
        assert_eq!(mp.pid(), None);
        assert!(!is_pid_alive(pids[1]), "the child runs on");
    }

    // A broken link where a folder must go is refused while the old process runs.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_broken_link_in_the_way_is_refused_before_the_stop() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner("v1", "");
        let v2 = targz(&[("earner", &earner("v2", ""), 0o755), ("sub/f", b"x", 0o644)]);
        let (p, _) = provider(
            dir.path(),
            &[("https://x/1", v1.clone()), ("https://x/2", v2.clone())],
        );
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &v1, "none")).await;
        let pid = recorded_pid(&p);
        let sub = p.base_dir().join("demo/sub");
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &sub).unwrap();
        let failed = p
            .deploy(&held, &deploy_spec("https://x/2", &v2, "tgz"), None)
            .await;
        let same = recorded_pid(&p) == pid && is_pid_alive(pid);
        p.stop(&held, "demo", 5).await.unwrap();
        assert!(same, "the old process was stopped for nothing");
        let err = failed.unwrap_err().to_string();
        assert!(err.contains("something else has that name"), "{err}");
    }

    // A folder of the artifact that is a link in the service folder, at the top, below a
    // real folder or above a raw executable: refused while the old process runs, and
    // the file behind it stays. A link made as the old process stops is refused too, and
    // the previous version runs again.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_update_never_writes_through_a_linked_folder() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        for name in ["f", "earner"] {
            std::fs::write(outside.join(name), "mine").unwrap();
        }
        let late = format!("ln -s \"{}\" \"$d/late\";", outside.display());
        let v1 = earner("v1", &late);
        let v2 = earner("v2", "");
        let top = targz(&[("earner", &v2, 0o755), ("sub/f", b"x", 0o644)]);
        let nested = targz(&[("earner", &v2, 0o755), ("lib/in/f", b"x", 0o644)]);
        let stopping = targz(&[("earner", &v2, 0o755), ("late/f", b"x", 0o644)]);
        let (p, _) = provider(
            dir.path(),
            &[
                ("https://x/1", v1.clone()),
                ("https://x/top", top.clone()),
                ("https://x/nested", nested.clone()),
                ("https://x/raw", v2.clone()),
                ("https://x/late", stopping.clone()),
            ],
        );
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &v1, "none")).await;
        let pid = recorded_pid(&p);
        let demo = p.base_dir().join("demo");
        std::fs::create_dir(demo.join("lib")).unwrap();
        for link in ["sub", "lib/in"] {
            std::os::unix::fs::symlink(&outside, demo.join(link)).unwrap();
        }
        let mut raw = deploy_spec("https://x/raw", &v2, "none");
        raw.service.binaries[0].bin = "sub/earner".into();
        let mut early = Vec::new();
        for spec in [
            deploy_spec("https://x/top", &top, "tgz"),
            deploy_spec("https://x/nested", &nested, "tgz"),
            raw,
        ] {
            let failed = p.deploy(&held, &spec, None).await.map(|_| ());
            early.push((failed, recorded_pid(&p) == pid && is_pid_alive(pid)));
        }
        let spec = deploy_spec("https://x/late", &stopping, "tgz");
        let last = p.deploy(&held, &spec, None).await.map(|_| ());
        let now = recorded_pid(&p);
        let again = now != pid && is_pid_alive(now);
        let installed = std::fs::read(demo.join("earner")).unwrap();
        let _ = std::fs::remove_file(demo.join("late"));
        p.stop(&held, "demo", 5).await.unwrap();
        for name in ["f", "earner"] {
            let kept = std::fs::read(outside.join(name)).unwrap();
            assert_eq!(kept, b"mine", "outside/{name} was replaced");
        }
        for (failed, same) in early {
            let err = failed.unwrap_err().to_string();
            assert!(err.contains("something else has that name"), "{err}");
            assert!(same, "the old process was stopped for nothing");
        }
        let err = last.unwrap_err().to_string();
        assert!(err.contains("something else has that name"), "{err}");
        assert!(again && installed == v1, "the previous version runs again");
    }

    // A junction needs no rights to make, unlike a Windows symlink.
    #[cfg(windows)]
    #[test]
    fn a_junction_is_not_a_real_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (real, link) = (dir.path().join("real"), dir.path().join("link"));
        std::fs::create_dir(&real).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&link, &real])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(link.is_dir() && is_real_dir(&real));
        assert!(!is_real_dir(&link));
    }

    // An update whose files are in place but whose firewall rule fails leaves the old
    // entry. Start and Restart refuse to run the new files under it; the same deploy,
    // now a cache hit, brings the service back.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_redeploy_that_does_not_start_keeps_the_old_version() {
        let dir = tempfile::tempdir().unwrap();
        let (v1, v2) = (earner("v1", ""), earner("v2", ""));
        let dl = Arc::new(MapDownloader(
            Mutex::new(
                [
                    ("https://x/1".to_owned(), v1.clone()),
                    ("https://x/2".to_owned(), v2.clone()),
                ]
                .into(),
            ),
            Mutex::new(Vec::new()),
        ));
        let fw = Arc::new(HostFirewall(FakeFirewallHost::default()));
        let mut p = NativeProvider::new(
            dir.path(),
            Arc::new(FakeDirectStart::default()),
            fw.clone(),
            dl.clone(),
        );
        p.stop_timeout = Duration::from_secs(2);
        let p = Arc::new(p);
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &v1, "none")).await;
        let mut spec = deploy_spec("https://x/2", &v2, "none");
        spec.service.binaries[0].firewall_block = vec!["10.0.0.0/8".into()];
        spec.admin_approval = Some(p.admin_step(&spec.service, "demo").unwrap());
        *fw.0.elevate_error.lock().unwrap() = Some(crate::firewall::ElevatedError {
            exit_code: None,
            message: "refused".into(),
        });
        let failed = p.deploy(&held, &spec, None).await.map(|_| ());
        let installed = std::fs::read(p.base_dir().join("demo/earner")).unwrap();
        let entry = p.read_registry().unwrap().entries["demo"].clone();
        let running = is_pid_alive(recorded_pid(&p));
        let restarted = p.restart(&held, "demo", 5).await;
        *fw.0.elevate_error.lock().unwrap() = None;
        deploy_ready(&p, &held, &spec).await;
        let again = p.restart(&held, "demo", 5).await;
        p.stop(&held, "demo", 5).await.unwrap();
        assert!(failed.is_err());
        assert!(installed == v1, "the new files stay");
        assert_eq!(entry.sha256, sha_of(&v1));
        assert!(entry.firewall_block.is_empty());
        assert!(running, "the old version does not run again");
        restarted.unwrap();
        again.unwrap();
    }

    // The app was killed after the new files were in place and before the list had them.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_refuses_files_its_entry_does_not_describe() {
        let dir = tempfile::tempdir().unwrap();
        let (v1, v2) = (earner("v1", ""), earner("v2", ""));
        let (p, _) = provider(dir.path(), &[("https://x/1", v1.clone())]);
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &v1, "none")).await;
        p.stop(&held, "demo", 5).await.unwrap();
        let bin = &deploy_spec("https://x/2", &v2, "none").service.binaries[0];
        let demo = p.base_dir().join("demo");
        let mut update = StagedUpdate::extract(&demo, bin, &v2, 1 << 20).unwrap();
        assert!(update.publish(&held).is_ok());
        std::mem::forget(update);
        for got in [
            p.start(&held, "demo").await,
            p.restart(&held, "demo", 5).await,
        ] {
            let err = got
                .expect_err("it ran files of another version")
                .to_string();
            assert!(err.contains("deploy it again"), "{err}");
        }
        assert!(!p.is_supervised("demo"));
    }

    // Nobody said whether an update that is in place stays. The list does.
    #[cfg(unix)]
    #[test]
    fn an_update_that_was_cut_off_leaves_the_files_of_the_list() {
        for (listed, stays) in [("", false), ("one", false), ("new", true)] {
            let dir = tempfile::tempdir().unwrap();
            let demo = dir.path().join("native/demo");
            let held = Arc::new(ServiceLocks::new(dir.path()).try_lock("demo").unwrap());
            let mut update = staged(&demo);
            let sha256 = match listed {
                "new" => update.sha256.clone(),
                other => other.to_owned(),
            };
            native_registry::update_entry(&held, |e| {
                *e = Some(NativeRegistryEntry {
                    slug: "demo".into(),
                    sha256: sha256.clone(),
                    ..Default::default()
                });
            })
            .unwrap();
            assert!(update.publish(&held).is_ok());
            assert_eq!(std::fs::read(demo.join("earner")).unwrap(), b"v2");
            drop(update);
            let now = ["earner", "a", VERIFIED_MARK]
                .map(|name| std::fs::read_to_string(demo.join(name)).unwrap());
            assert_eq!(now[0], if stays { "v2" } else { "v1" }, "{listed}");
            assert_eq!(now[1], if stays { "a2" } else { "a1" }, "{listed}");
            assert_eq!(now[2].trim() == "one", !stays, "{listed}");
            assert_eq!(demo.join("new/z").exists(), stays, "{listed}");
            assert!(!demo.join(STAGING_DIR).exists());
        }

        // Nothing was installed before, so the new files stay for the next try.
        let dir = tempfile::tempdir().unwrap();
        let demo = dir.path().join("native/demo");
        let held = Arc::new(ServiceLocks::new(dir.path()).try_lock("demo").unwrap());
        std::fs::create_dir_all(&demo).unwrap();
        let bin = &deploy_spec("https://x/1", b"v1", "none").service.binaries[0];
        let mut update = StagedUpdate::extract(&demo, bin, b"v1", 1 << 20).unwrap();
        assert!(update.publish(&held).is_ok());
        drop(update);
        assert_eq!(std::fs::read(demo.join("earner")).unwrap(), b"v1");
        assert!(demo.join(VERIFIED_MARK).exists());
        assert!(!demo.join(STAGING_DIR).exists());
    }

    /// While the list cannot be read, nobody knows which files it names. So both stay, and the next
    /// look at the list settles it.
    #[cfg(unix)]
    #[test]
    fn a_list_that_cannot_be_read_settles_no_update() {
        for (listed, then) in [("one", "v1"), ("new", "v2"), ("one", ""), ("new", "")] {
            let dir = tempfile::tempdir().unwrap();
            let demo = dir.path().join("native/demo");
            let held = Arc::new(ServiceLocks::new(dir.path()).try_lock("demo").unwrap());
            let mut update = staged(&demo);
            let sha256 = match listed {
                "new" => update.sha256.clone(),
                other => other.to_owned(),
            };
            native_registry::update_entry(&held, |e| {
                *e = Some(NativeRegistryEntry {
                    slug: "demo".into(),
                    sha256: sha256.clone(),
                    ..Default::default()
                });
            })
            .unwrap();
            let list = dir.path().join("native/state.json");
            let good = std::fs::read(&list).unwrap();
            assert!(update.publish(&held).is_ok());
            std::fs::write(&list, "{").unwrap();
            assert!(native_registry::read(dir.path()).is_err());
            let settled = update.settle();
            let installed = || std::fs::read_to_string(demo.join("earner")).unwrap();
            assert_eq!(installed(), "v2", "{listed}: the previous files came back");
            assert!(!settled, "{listed}");
            assert!(keeps_previous_files(&demo.join(STAGING_DIR)), "{listed}");
            if then.is_empty() {
                // Nobody can read it until the end: both stay, and the next deploy installs again.
                drop(update);
                assert_eq!(installed(), "v2", "{listed}");
                assert!(keeps_previous_files(&demo.join(STAGING_DIR)), "{listed}");
                continue;
            }
            std::fs::write(&list, good).unwrap();
            drop(update);
            assert_eq!(installed(), then, "{listed}");
            assert!(!demo.join(STAGING_DIR).exists(), "{listed}");
        }
    }

    // The entries that may start: Go's (its catalog's spelling of the checksum, and no
    // field of this build). One with no checksum may not, mark or not. A running process is
    // left alone, though a restart could not bring it back.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_start_needs_the_checksum_of_what_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner("v1", "");
        let sha = sha_of(&v1);
        let (p, _) = provider(dir.path(), &[("https://x/1", v1.clone())]);
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &v1, "none")).await;
        let mark = p.base_dir().join("demo").join(VERIFIED_MARK);
        std::fs::remove_file(&mark).unwrap();
        let pid = recorded_pid(&p);
        let noop = p.start(&held, "demo").await;
        let refused = p.restart(&held, "demo", 5).await;
        let kept = recorded_pid(&p) == pid && is_pid_alive(pid);
        p.stop(&held, "demo", 5).await.unwrap();
        let mut got = Vec::new();
        for (recorded, marked) in [
            (format!(" {} ", sha.to_uppercase()), Some(sha.clone())),
            (sha.clone(), Some(format!("{sha}\n"))),
            (String::new(), None),
            (String::new(), Some("b".repeat(64))),
            (sha.clone(), None),
            (sha.clone(), Some("b".repeat(64))),
        ] {
            let _ = std::fs::remove_file(&mark);
            if let Some(m) = marked {
                std::fs::write(&mark, m).unwrap();
            }
            p.update_entry(&held, |e| {
                let e = e.as_mut().unwrap();
                e.sha256.clone_from(&recorded);
                e.extra.clear();
            })
            .await
            .unwrap();
            let started = p.start(&held, "demo").await.is_ok();
            if started {
                p.stop(&held, "demo", 5).await.unwrap();
            }
            got.push(started);
        }
        noop.unwrap();
        assert!(refused.is_err() && kept, "stopped with no way back");
        assert_eq!(got, [true, true, false, false, false, false]);
    }

    // One step waits 7 times at most, and all steps share 40 waits.
    #[test]
    fn a_refused_step_is_retried_within_bounds() {
        let retry = Retries {
            refused: |e| e.kind() == io::ErrorKind::PermissionDenied,
            ..Retries::new()
        };
        let calls = std::cell::Cell::new(0);
        let step = |fails: u32, kind: io::ErrorKind| {
            calls.set(0);
            let out = retry.run(|| {
                calls.set(calls.get() + 1);
                if calls.get() <= fails {
                    return Err(kind.into());
                }
                Ok(())
            });
            (out.is_ok(), calls.get())
        };
        let refused = io::ErrorKind::PermissionDenied;
        assert_eq!(step(3, refused), (true, 4));
        assert_eq!(
            step(9, io::ErrorKind::NotFound),
            (false, 1),
            "not transient"
        );
        assert_eq!(step(99, refused), (false, 8));
        retry.left.set(2);
        assert_eq!(step(99, refused), (false, 3), "the shared budget is spent");
    }

    // What a dead deploy left is cleared on the next one, a cache hit too, and a link in
    // its place or inside it is removed without touching what it points at.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn leftover_staging_is_cleared_without_following_links() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("keep"), "x").unwrap();
        let (v1, v2) = (earner("v1", ""), earner("v2", ""));
        let (p, _) = provider(
            dir.path(),
            &[("https://x/1", v1.clone()), ("https://x/2", v2.clone())],
        );
        let held = hold(&p, "demo").await;
        let demo = p.base_dir().join("demo");
        let staging = demo.join(".cashpilot-staging");
        std::fs::create_dir_all(&demo).unwrap();
        symlink(&outside, &staging).unwrap();
        let first = deploy_spec("https://x/1", &v1, "none");
        deploy_ready(&p, &held, &first).await;
        let after_link = staging_left(&p);
        let _ = std::fs::remove_file(&staging);
        let mut left = Vec::new();
        for spec in [first, deploy_spec("https://x/2", &v2, "none")] {
            std::fs::create_dir_all(staging.join("new")).unwrap();
            std::fs::write(staging.join("new/stale"), "old").unwrap();
            symlink(&outside, staging.join("new/link")).unwrap();
            deploy_ready(&p, &held, &spec).await;
            left.push(staging_left(&p));
            let _ = std::fs::remove_dir_all(&staging);
        }
        p.stop(&held, "demo", 5).await.unwrap();
        assert!(outside.join("keep").exists());
        assert!(!after_link, "the link is still there");
        assert_eq!(
            left,
            [false, false],
            "after a cache hit and after an update"
        );
        assert!(!demo.join("stale").exists() && !demo.join("link").exists());
    }

    // The names this runtime keeps in the service folder never come from an artifact.
    #[cfg(unix)]
    #[test]
    fn an_artifact_cannot_bring_its_own_mark_or_staging() {
        let dir = tempfile::tempdir().unwrap();
        let mut bin = svc("https://x/1", &"a".repeat(64), "").binaries.remove(0);
        bin.archive = "tar.gz".into();
        let extract = |slug: &str, bin: &NativeBinary, extra: &str| {
            let demo = dir.path().join(slug);
            std::fs::create_dir_all(&demo).unwrap();
            let data = targz(&[("earner", b"v1", 0o755), (extra, b"x", 0o644)]);
            StagedUpdate::extract(&demo, bin, &data, 1 << 20)
        };
        let update = extract("mark", &bin, ".Verified-SHA256").unwrap();
        assert_eq!(update.files, [Path::new("earner")]);
        assert!(extract("staging", &bin, ".cashpilot-staging/x").is_err());
        assert!(!dir.path().join("staging/.cashpilot-staging").exists());
        // An artifact without the executable never passes on the strength of an old one.
        std::fs::create_dir_all(dir.path().join("none")).unwrap();
        std::fs::write(dir.path().join("none/other"), "old").unwrap();
        bin.bin = "other".into();
        let err = extract("none", &bin, "z").err().unwrap().to_string();
        assert!(err.contains("not found after extracting"), "{err}");
    }

    #[cfg(unix)]
    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done() {
            assert!(Instant::now() < deadline, "never: {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Crashes the running earner. The next one hangs in the kernel: no signal ends it. Answers
    /// it as soon as it runs, while the restart still holds the service.
    #[cfg(unix)]
    async fn crash_into_one_that_hangs(p: &NativeProvider) -> (Arc<Managed>, u32) {
        let mp = Arc::clone(&p.procs.lock().unwrap()["demo"]);
        let first = mp.pid().unwrap();
        os_signal(first, true).unwrap();
        let next = || mp.pid().filter(|pid| *pid != first);
        until("a restart", || next().is_some()).await;
        let pid = next().unwrap();
        (mp, pid)
    }

    // A restart could not be recorded, and its killed child has not ended yet. The service stays
    // locked from then on, also before the supervisor looks at that child again.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn a_failed_restart_keeps_the_service_until_its_child_has_ended() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner("v1", "");
        let (mut p, _) = provider(dir.path(), &[("https://x/1", v1.clone())]);
        let set = Arc::get_mut(&mut p).unwrap();
        set.list_wait = Duration::ZERO;
        let hangs = Arc::new(AtomicBool::new(true));
        let signals = Arc::clone(&hangs);
        set.set_signal_fn(move |pid, kill| {
            if signals.load(Ordering::SeqCst) {
                return Ok(());
            }
            os_signal(pid, kill)
        });
        // Another Desktop process on the same folder would see the same.
        let other = ServiceLocks::new(dir.path());
        let failed = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&failed);
        set.on_respawned = Some(Box::new(move |mp| {
            let mut first = seen.lock().unwrap();
            if first.is_none() {
                *first = Some((mp.pid().is_some(), other.try_lock("demo").is_err()));
            }
        }));
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &v1, "none")).await;
        // The list cannot be written, so the restart is not recorded.
        let list = std::fs::File::create(dir.path().join("data/locks/_native-list.lock")).unwrap();
        list.lock().unwrap();
        drop(held);
        let (_, pid) = crash_into_one_that_hangs(&p).await;
        until("a failed restart", || failed.lock().unwrap().is_some()).await;
        list.unlock().unwrap();
        let refused = p.lock_for_change("demo", "demo", 0).await.map(drop);
        // From now on a signal works, and the supervisor tries again by itself.
        hangs.store(false, Ordering::SeqCst);
        let held = hold(&p, "demo").await;
        let alive = is_pid_alive(pid as i32);
        p.stop(&held, "demo", 1).await.unwrap();
        let (hung, locked) = failed.lock().unwrap().unwrap();
        assert!(hung, "the child was meant to hang");
        assert!(locked, "another process could get the service");
        let refused = refused.unwrap_err().to_string();
        assert!(refused.contains(STILL_ENDS), "{refused}");
        assert!(!alive, "the service was free before the child had ended");
        assert_eq!(recorded_pid(&p), 0);
    }

    /// A process that does not run, as the provider knows it.
    fn idle(slug: &str) -> Arc<Managed> {
        Arc::new(Managed {
            slug: slug.into(),
            bin_path: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            res: ResourceLimits::default(),
            log: Arc::new(RotatingLog::new(PathBuf::new(), 0)),
            inner: Mutex::new(ManagedInner {
                pid: None,
                child: None,
                adopted: false,
                detaching: false,
                job: None,
                stopping: false,
                grace: Duration::ZERO,
                recorded: None,
                kept: None,
            }),
            stop: CancellationToken::new(),
            done: CancellationToken::new(),
            supervised: Mutex::default(),
            lock_failure_sent: AtomicBool::new(false),
            log_failure_sent: AtomicBool::new(false),
        })
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn trash_stop_only_asks_our_own_supervisors() {
        let dir = tempfile::tempdir().unwrap();
        let (provider, _) = provider(dir.path(), &[]);
        let own = idle("own");
        let adopted = idle("adopted");
        adopted.inner.lock().unwrap().adopted = true;
        adopted.done.cancel();
        for child in [&own, &adopted] {
            provider
                .procs
                .lock()
                .unwrap()
                .insert(child.slug.clone(), child.clone());
        }
        let finish = async {
            own.stop.cancelled().await;
            own.done.cancel();
        };
        let (stopped, ()) = tokio::join!(provider.stop_children(|_| 17), finish);
        assert!(stopped);
        assert_eq!(own.inner.lock().unwrap().grace, Duration::from_secs(17));
        assert!(!adopted.is_stopping());
    }

    // Each child that keeps the lock gets the same time, and no wait goes over its limit.
    #[tokio::test(start_paused = true)]
    async fn a_wait_for_a_kept_lock_starts_anew_and_keeps_its_limit() {
        // From when to when a child keeps the lock, and when the wait ends, in seconds.
        for (kept, end) in [
            (vec![(0, 3), (60, 300)], 65),
            (vec![(238, 300)], 240),
            (vec![(10, 14)], 240),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (p, _) = provider(dir.path(), &[]);
            let mp = idle("demo");
            p.procs.lock().unwrap().insert("demo".into(), mp.clone());
            let held = hold(&p, "demo").await;
            let started = tokio::time::Instant::now();
            let at = |second| tokio::time::sleep_until(started + Duration::from_secs(second));
            let children = async {
                for (from, to) in &kept {
                    at(*from).await;
                    mp.keep(&held);
                    at(*to).await;
                    mp.inner.lock().unwrap().kept = None;
                }
                std::future::pending::<()>().await;
            };
            let refused = tokio::select! {
                done = p.lock_for_change("demo", "demo", 0) => done.map(drop).unwrap_err(),
                () = children => unreachable!(),
            };
            let waited = started.elapsed().as_secs();
            assert_eq!(waited, end, "{kept:?}: {refused}");
        }
    }

    // The supervisor panics while it waits for a child that keeps the lock. The service stays
    // locked while that child runs, and the next change after its end gets it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn a_panic_of_the_supervisor_does_not_lock_the_service_for_ever() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner("v1", "");
        let (mut p, _) = provider(dir.path(), &[("https://x/1", v1.clone())]);
        let set = Arc::get_mut(&mut p).unwrap();
        set.list_wait = Duration::ZERO;
        let hangs = Arc::new(AtomicBool::new(true));
        let armed = Arc::new(AtomicBool::new(false));
        let (signals, panics) = (Arc::clone(&hangs), Arc::clone(&armed));
        set.set_signal_fn(move |pid, kill| {
            assert!(!panics.swap(false, Ordering::SeqCst), "the test ends it");
            if signals.load(Ordering::SeqCst) {
                return Ok(());
            }
            os_signal(pid, kill)
        });
        // The next signal is the one of the supervisor.
        set.on_respawned = Some(Box::new(move |_| armed.store(true, Ordering::SeqCst)));
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &v1, "none")).await;
        let list = std::fs::File::create(dir.path().join("data/locks/_native-list.lock")).unwrap();
        list.lock().unwrap();
        drop(held);
        let (mp, pid) = crash_into_one_that_hangs(&p).await;
        until("the panic", || mp.done.is_cancelled()).await;
        list.unlock().unwrap();
        let early = p.lock_for_change("demo", "demo", 0).await.map(drop);
        let alive = is_pid_alive(pid as i32);
        hangs.store(false, Ordering::SeqCst);
        let late = p.lock_for_change("demo", "demo", 0).await;
        let ended = !is_pid_alive(pid as i32);
        let _ = os_signal(pid, true);
        assert!(alive, "the child was meant to hang");
        let early = early.unwrap_err().to_string();
        assert!(early.contains(STILL_ENDS), "{early}");
        let held = late.expect("locked although nobody waits for the child");
        assert!(ended, "the service was free before the child had ended");
        p.start(&held, "demo").await.unwrap();
        p.stop(&held, "demo", 1).await.unwrap();
    }

    // A start is dropped outside of any runtime, so nobody waits for its child.
    #[cfg(unix)]
    #[test]
    fn a_child_without_a_supervisor_does_not_lock_the_service_for_ever() {
        let runtime = || tokio::runtime::Runtime::new().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner("v1", "");
        let (mut p, _) = provider(dir.path(), &[("https://x/1", v1.clone())]);
        let set = Arc::get_mut(&mut p).unwrap();
        let hangs = Arc::new(AtomicBool::new(false));
        let signals = Arc::clone(&hangs);
        set.set_signal_fn(move |pid, kill| {
            if signals.load(Ordering::SeqCst) {
                return Ok(());
            }
            os_signal(pid, kill)
        });
        let child = Arc::new(Mutex::new(0));
        let seen = Arc::clone(&child);
        set.set_identity_fn(move |pid| {
            *seen.lock().unwrap() = pid;
            os_identity(pid)
        });
        let first = runtime();
        let held = first.block_on(async {
            let held = hold(&p, "demo").await;
            deploy_ready(&p, &held, &deploy_spec("https://x/1", &v1, "none")).await;
            p.stop(&held, "demo", 1).await.unwrap();
            held
        });
        let list = std::fs::File::create(dir.path().join("data/locks/_native-list.lock")).unwrap();
        list.lock().unwrap();
        *child.lock().unwrap() = 0;
        hangs.store(true, Ordering::SeqCst);
        let mut start = Box::pin(p.start(&held, "demo"));
        first.block_on(async {
            tokio::select! {
                done = &mut start => panic!("the list was locked: {done:?}"),
                () = until("a child", || *child.lock().unwrap() != 0) => {}
            }
        });
        drop(start);
        list.unlock().unwrap();
        drop((held, first));
        let pid = *child.lock().unwrap();
        let alive = is_pid_alive(pid);
        hangs.store(false, Ordering::SeqCst);
        runtime().block_on(async {
            let late = p.lock_for_change("demo", "demo", 0).await;
            let ended = !is_pid_alive(pid);
            let _ = os_signal(pid as u32, true);
            assert!(alive, "the child was meant to hang");
            let held = late.expect("locked although nobody waits for the child");
            assert!(ended, "the service was free before the child had ended");
            p.start(&held, "demo").await.unwrap();
            p.stop(&held, "demo", 1).await.unwrap();
        });
    }

    // The supervisor panics while it records a restart, and the child does not end. The second
    // supervisor waits for that child, and until then nobody is told that it has ended.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn a_panic_during_a_restart_does_not_tell_that_its_child_has_ended() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner("v1", "");
        let (mut p, _) = provider(dir.path(), &[("https://x/1", v1.clone())]);
        let set = Arc::get_mut(&mut p).unwrap();
        set.set_signal_fn(|_, _| Ok(()));
        let armed = Arc::new(AtomicBool::new(false));
        let panics = Arc::clone(&armed);
        set.set_identity_fn(move |pid| {
            assert!(!panics.swap(false, Ordering::SeqCst), "the test ends it");
            os_identity(pid)
        });
        let held = hold(&p, "demo").await;
        deploy_ready(&p, &held, &deploy_spec("https://x/1", &v1, "none")).await;
        armed.store(true, Ordering::SeqCst);
        drop(held);
        let (mp, pid) = crash_into_one_that_hangs(&p).await;
        // Each supervisor has the provider. Only the second one has it now, and the child.
        let second = || mp.inner.lock().unwrap().child.is_none() && Arc::strong_count(&p) == 2;
        until("a second supervisor", || mp.done.is_cancelled() || second()).await;
        let told = mp.done.is_cancelled();
        os_signal(pid, true).unwrap();
        until("the end", || mp.done.is_cancelled()).await;
        assert!(!told, "it was called ended");
        assert!(mp.pid().is_none() && !is_pid_alive(pid as i32));
    }

    // Start and Restart run the earner under the limits it was deployed with.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_restart_keeps_the_resource_limits() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = earner("v1", "");
        let (p, _) = provider(dir.path(), &[("https://x/1", v1.clone())]);
        let held = hold(&p, "demo").await;
        let limits = ResourceLimits {
            mem_limit: "768m".into(),
            oom_score_adj: Some(500),
        };
        let mut spec = deploy_spec("https://x/1", &v1, "none");
        spec.service.resources = limits.clone();
        let applied = || p.procs.lock().unwrap()["demo"].res.clone();
        deploy_ready(&p, &held, &spec).await;
        let deployed = applied();
        let mut restarted = Vec::new();
        for _ in 0..2 {
            p.restart(&held, "demo", 5).await.unwrap();
            restarted.push(applied());
        }
        p.stop(&held, "demo", 5).await.unwrap();
        // The file as Go or an older build writes it: the same entry without the field.
        let mut raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(p.state_path()).unwrap()).unwrap();
        let stored = raw["entries"]["demo"]
            .as_object_mut()
            .unwrap()
            .remove("resources");
        std::fs::write(p.state_path(), raw.to_string()).unwrap();
        p.start(&held, "demo").await.unwrap();
        let older = applied();
        p.stop(&held, "demo", 5).await.unwrap();
        assert_eq!(deployed, limits);
        assert_eq!(restarted, [limits.clone(), limits], "a restart lost them");
        assert_eq!(
            stored,
            Some(serde_json::json!({"memLimit": "768m", "oomScoreAdj": 500}))
        );
        assert_eq!(older, ResourceLimits::default());
        let mut entry = NativeRegistryEntry::default();
        deployed.store(&mut entry);
        ResourceLimits::default().store(&mut entry);
        assert!(entry.extra.is_empty(), "no policy leaves no field");
    }

    #[tokio::test]
    async fn a_checked_deploy_only_creates() {
        let dir = tempfile::tempdir().unwrap();
        let (p, _) = provider(dir.path(), &[]);
        let held = hold(&p, "demo").await;
        p.update_entry(&held, |e| {
            *e = Some(NativeRegistryEntry {
                slug: "demo".into(),
                ..Default::default()
            });
        })
        .await
        .unwrap();
        let spec = NativeDeploySpec {
            slug: "demo".into(),
            service: svc("https://x/e", &"a".repeat(64), ""),
            expected_container: Some("abc".into()),
            ..Default::default()
        };
        assert_eq!(
            p.deploy(&held, &spec, None).await.unwrap_err().to_string(),
            "Demo runs as a program on this computer, not in a container: this runtime cannot name the container a deploy would replace"
        );
        let other = NativeService {
            name: "X".into(),
            ..Default::default()
        };
        let spec = NativeDeploySpec {
            slug: "demo".into(),
            service: other,
            ..Default::default()
        };
        let (os, arch) = go_os_arch();
        assert_eq!(
            p.deploy(&held, &spec, None).await.unwrap_err().to_string(),
            format!("X has no native binary for {os}/{arch}")
        );
    }

    fn targz(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let mut w = crate::tar::Writer::new();
        w.dir("bin/", 0o755, 0);
        for (name, data, mode) in files {
            w.file(name, data, *mode, 0, 0);
        }
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&w.finish()).unwrap();
        gz.finish().unwrap()
    }

    const CAP_TEXT: &str = "archive exceeds the 1048576-byte extraction cap";

    // Go extractTarGz, extractZip and writeExtractedFile (native.go:1212-1312): files
    // land in the service folder at 0700 or 0600, and an archive that expands past
    // the cap is refused after one byte too many, with that much on disk.
    #[test]
    fn archives_extract_within_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let cap = 1u64 << 20;
        let dest = dir.path().join("svc");
        let ok = targz(&[
            ("bin/earner", b"#!/bin/sh\n", 0o755),
            ("README", b"hi", 0o644),
        ]);
        extract_artifact("tar.gz", &ok, &dest, &dest.join("bin/earner"), cap).unwrap();
        assert_eq!(
            std::fs::read(dest.join("bin/earner")).unwrap(),
            b"#!/bin/sh\n"
        );
        assert_eq!(std::fs::read(dest.join("README")).unwrap(), b"hi");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &str| {
                std::fs::metadata(dest.join(p))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777
            };
            assert_eq!((mode("bin/earner"), mode("README")), (0o700, 0o600));
        }

        // A bomb: 4 MiB of zeros, a few KiB compressed, against a 1 MiB cap.
        let zeros = vec![0u8; 4 << 20];
        let bomb = targz(&[("bin/earner", &zeros, 0o755)]);
        assert!(bomb.len() < 64 << 10, "{}", bomb.len());
        let bomb_dest = dir.path().join("bomb");
        assert_eq!(
            extract_artifact("tar.gz", &bomb, &bomb_dest, &bomb_dest.join("x"), cap)
                .unwrap_err()
                .to_string(),
            CAP_TEXT
        );
        assert_eq!(
            std::fs::metadata(bomb_dest.join("bin/earner"))
                .unwrap()
                .len(),
            cap + 1
        );

        use crate::zip::build::{Entry, zip};
        let zbomb = zip(&[Entry {
            name: "bin/earner",
            data: &zeros,
            unix_mode: 0o100_755,
            deflate: true,
        }]);
        assert!(zbomb.len() < 64 << 10, "{}", zbomb.len());
        let zip_dest = dir.path().join("zbomb");
        assert_eq!(
            extract_artifact("zip", &zbomb, &zip_dest, &zip_dest.join("x"), cap)
                .unwrap_err()
                .to_string(),
            CAP_TEXT
        );
        assert_eq!(
            std::fs::metadata(zip_dest.join("bin/earner"))
                .unwrap()
                .len(),
            cap + 1
        );
        // Two files that fit alone share one budget.
        let half = vec![7u8; (cap / 2 + 1) as usize];
        let two = zip(&[
            Entry {
                name: "a",
                data: &half,
                unix_mode: 0o100_644,
                deflate: false,
            },
            Entry {
                name: "b",
                data: &half,
                unix_mode: 0o100_644,
                deflate: true,
            },
        ]);
        let two_dest = dir.path().join("two");
        assert_eq!(
            extract_artifact("zip", &two, &two_dest, &two_dest.join("x"), cap)
                .unwrap_err()
                .to_string(),
            CAP_TEXT
        );
        let small = zip(&[Entry {
            name: "bin/earner",
            data: b"ok",
            unix_mode: 0o100_755,
            deflate: true,
        }]);
        let small_dest = dir.path().join("small");
        extract_artifact("zip", &small, &small_dest, &small_dest.join("x"), cap).unwrap();
        assert_eq!(std::fs::read(small_dest.join("bin/earner")).unwrap(), b"ok");
    }

    // A raw file obeys the cap an archive does, and is refused before it is written.
    #[test]
    fn a_raw_artifact_obeys_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let cap = 1u64 << 20;
        let mut data = vec![7u8; cap as usize];
        for (kind, name) in [("", "a"), ("none", "b"), ("RAW", "c"), ("binary", "d")] {
            let target = dir.path().join(name).join("earner");
            extract_artifact(kind, &data, dir.path(), &target, cap).unwrap();
            assert_eq!(std::fs::metadata(&target).unwrap().len(), cap);
        }
        data.push(7);
        let target = dir.path().join("over/earner");
        let err = extract_artifact("none", &data, dir.path(), &target, cap).unwrap_err();
        assert_eq!(err.to_string(), CAP_TEXT);
        assert!(!dir.path().join("over").exists());
    }

    // What extraction only skips is decompressed too, so it counts: an entry with no
    // name to install, a type that is not installed, and the records between entries.
    // Nothing past the cap is read.
    #[test]
    fn skipped_tar_bytes_count_against_the_cap() {
        let cap = 1u64 << 20;
        let entry = |name: &str, typeflag: u8, size: usize| {
            let mut w = crate::tar::Writer::new();
            w.file(name, &vec![0u8; size], 0o755, 0, 0);
            let mut out = w.finish();
            out.truncate(out.len() - 1024);
            out[156] = typeflag;
            crate::tar::seal(&mut out[..512]);
            out
        };
        let (big, half) = (cap as usize + 1, cap as usize / 2 + 1);
        for (what, skipped) in [
            ("no name", entry(".", b'0', big)),
            ("another type", entry("odd", b'7', big)),
            (
                "names",
                [entry("l", b'L', half), entry("l", b'L', half)].concat(),
            ),
            (
                "link names",
                [entry("k", b'K', half), entry("k", b'K', half)].concat(),
            ),
            (
                "a skip and a file",
                [entry(".", b'0', half), entry("a", b'0', half)].concat(),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let last = entry("last", b'0', 2);
            let all = [skipped, last.clone(), vec![0; 1024]].concat();
            let mut src = all.as_slice();
            let err = extract_tar_stream(&mut src, dir.path(), cap).expect_err(what);
            assert_eq!(err.to_string(), CAP_TEXT, "{what}");
            assert!(src.len() >= last.len() + 1024, "{what}: read on");
            assert!(!dir.path().join("last").exists(), "{what}");
        }
        // Within the cap a skipped entry changes nothing.
        let dir = tempfile::tempdir().unwrap();
        let fits = [
            entry(".", b'0', cap as usize - 2),
            entry("last", b'0', 2),
            vec![0; 1024],
        ]
        .concat();
        extract_tar_stream(fits.as_slice(), dir.path(), cap).unwrap();
        assert_eq!(std::fs::read(dir.path().join("last")).unwrap(), [0, 0]);
    }

    /// A tar stream of one entry that claims 1 GiB, made up as it is read and
    /// counting what the extraction pulls from it.
    struct Endless {
        header: Vec<u8>,
        sent: u64,
    }

    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let at = usize::try_from(self.sent).unwrap();
            let n = if at < self.header.len() {
                let n = buf.len().min(self.header.len() - at);
                buf[..n].copy_from_slice(&self.header[at..at + n]);
                n
            } else {
                buf.fill(0);
                buf.len()
            };
            self.sent += n as u64;
            Ok(n)
        }
    }

    // Go streams the gzip reader into tar.Reader and copies each file through a limit
    // of the budget left plus one: nothing past the cap is read, so memory stays one
    // copy buffer however far the archive would expand.
    #[test]
    fn a_huge_entry_is_read_only_up_to_the_cap() {
        let mut w = crate::tar::Writer::new();
        w.file("bin/earner", b"", 0o755, 0, 0);
        let mut header = w.finish()[..512].to_vec();
        header[124..136].copy_from_slice(b"10000000000\0");
        crate::tar::seal(&mut header);
        let mut src = Endless { header, sent: 0 };
        let dir = tempfile::tempdir().unwrap();
        let cap = 1u64 << 20;
        assert_eq!(
            extract_tar_stream(&mut src, dir.path(), cap)
                .unwrap_err()
                .to_string(),
            CAP_TEXT
        );
        assert_eq!(src.sent, 512 + cap + 1, "nothing past the cap is read");
    }

    #[test]
    fn the_log_rotates_at_its_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let log = RotatingLog::new(path.clone(), 10);
        log.write(b"0123456\n").unwrap();
        log.write(b"abcdef\n").unwrap();
        assert_eq!(
            std::fs::read(format!("{}.1", path.display())).unwrap(),
            b"0123456\n"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"abcdef\n");
        assert_eq!(read_log_tail(&path, 0), "0123456\nabcdef");
        log.close();
        assert!(log.write(b"x").is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn n1_gap6_start_ignores_cancelled_supervisor_with_live_reused_pid() {
        let dir = tempfile::tempdir().unwrap();
        let body = script("while :; do sleep 1; done");
        let sha = hex::encode(Sha256::digest(&body));
        let (mut p, _) = provider(dir.path(), &[("https://x/earner", body.clone())]);
        let fake_reused_pid = 999_999u32;
        Arc::get_mut(&mut p)
            .unwrap()
            .set_alive_fn(move |pid| pid == fake_reused_pid as i32 || is_pid_alive(pid));
        let held = hold(&p, "demo").await;
        p.deploy(
            &held,
            &NativeDeploySpec {
                slug: "demo".into(),
                service: svc("https://x/earner", &sha, ""),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        p.stop(&held, "demo", 0).await.unwrap();

        // Inject a Managed whose supervisor panicked (done cancelled) with a live reused PID.
        let dead = idle("demo");
        dead.inner.lock().unwrap().pid = Some(fake_reused_pid);
        dead.done.cancel();
        p.procs.lock().unwrap().insert("demo".into(), dead);

        // start() must NOT trust the cancelled Managed; it must launch a fresh service process.
        p.start(&held, "demo").await.unwrap();
        let live_pid = p.read_registry().unwrap().entries.get("demo").unwrap().pid;
        assert!(live_pid > 0 && live_pid != fake_reused_pid as i32);
        p.stop(&held, "demo", 0).await.unwrap();
    }
}
