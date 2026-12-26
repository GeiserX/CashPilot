//! Windowed health checks, automatic restart cooldowns, copy checks, and `collect` (D10).
//!
//! Ported line-for-line from Go `internal/health/{collect.go, windowed.go, copies.go}`
//! and `health_producer.go:31-87`.

use crate::crash_loop::{self, LAST_ERROR_LINES, RunFacts};
use crate::producer::{
    CONTAINER_RESTARTING, CONTAINER_RUNNING, HealthSignal, Hit, Input, NATIVE_RUNTIME, Report,
    assess, declares_refusal, match_refusal, means_or_default, signal_state,
};
use cashpilot_desktop_app::{BoxFuture, ContainerInfo, ContainerRuntime, i18n};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Tail log lines read for non-windowed signals (`internal/health/collect.go:48`).
pub const LOG_LINES: usize = 200;

/// Last-run log lines read for `account_disabled` refusal signals (`internal/health/collect.go:136`).
pub const REFUSAL_LINES: usize = 20;

/// Timeout per log tail read (`internal/health/collect.go:53`).
pub const LOG_TIMEOUT: Duration = Duration::from_secs(3);

/// Cadence for windowed health checks (`internal/health/windowed.go:28`).
pub const WINDOW_EVERY: Duration = Duration::from_secs(30 * 60);

/// Timeout for one windowed health check (`internal/health/windowed.go:30`).
pub const WINDOW_TIMEOUT: Duration = Duration::from_secs(60);

/// Minimum time between automatic restarts of one copy (`internal/health/windowed.go:41`).
pub const RESTART_EVERY: Duration = Duration::from_secs(6 * 3600);

/// Timeout for one automatic restart (`internal/health/windowed.go:45`).
pub const RESTART_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Deployed service summary before judgement (`internal/health/collect.go:37-43`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Deployed {
    pub slug: String,
    pub container_state: String,
    pub runtime: String,
    /// The container that the row names.
    pub container_id: String,
    /// What Docker says now about the first copy; `None` when it could not be read. It counts only
    /// when it is about the container of the row.
    pub run: Option<RunFacts>,
}

/// Non-primary copy of a service (instance >= 2 or proxied copy) (`internal/health/copies.go:17-25`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyTarget {
    pub slug: String,
    pub instance: u32,
    pub proxy_id: i64,
    pub state: String,
}

impl CopyTarget {
    /// Cache key that never collides with a slug (`internal/health/copies.go:29-34`).
    pub fn key(&self) -> String {
        if self.proxy_id > 0 {
            format!("{}@proxy{}", self.slug, self.proxy_id)
        } else {
            format!("{}#{}", self.slug, self.instance)
        }
    }

    /// Human-readable label (`internal/health/copies.go:37-42`).
    pub fn label(&self) -> String {
        if self.proxy_id > 0 {
            format!("{} through proxy {}", self.slug, self.proxy_id)
        } else {
            format!("{} copy {}", self.slug, self.instance)
        }
    }
}

/// Proxied copy status input to [`other_copies`] (`health_producer.go:67-87`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxiedCopyStatus {
    pub slug: String,
    pub proxy_id: i64,
    pub status: String,
    pub tunnel_status: String,
    pub exit_ip: String,
}

/// Build the list of copies >= 2 and proxied copies for [`check_copies`]
/// (`health_producer.go:67-87`).
pub fn other_copies(
    copies: &BTreeMap<String, Vec<ContainerInfo>>,
    proxied: &[ProxiedCopyStatus],
) -> Vec<CopyTarget> {
    let mut out = Vec::new();
    for (slug, infos) in copies {
        for info in infos {
            if info.instance > 1 {
                out.push(CopyTarget {
                    slug: slug.clone(),
                    instance: info.instance,
                    proxy_id: 0,
                    state: info.status.clone(),
                });
            }
        }
    }
    for c in proxied {
        if c.proxy_id <= 0 {
            continue;
        }
        let state = if c.tunnel_status != "running" || c.exit_ip.is_empty() {
            format!("tunnel {}", c.tunnel_status)
        } else {
            c.status.clone()
        };
        out.push(CopyTarget {
            slug: c.slug.clone(),
            instance: 0,
            proxy_id: c.proxy_id,
            state,
        });
    }
    out
}

pub fn is_up(state: &str) -> bool {
    state == CONTAINER_RUNNING || state == CONTAINER_RESTARTING
}

pub fn may_be_refused(state: &str) -> bool {
    matches!(
        state,
        CONTAINER_RUNNING | CONTAINER_RESTARTING | "exited" | "dead"
    )
}

/// Regex combining a windowed signal's `pattern` and optional `unless`
/// (`internal/health/windowed.go:51-57`).
pub fn window_filter(s: &HealthSignal) -> String {
    if s.unless.is_empty() {
        format!("(?i)(?:{})", s.pattern)
    } else {
        format!("(?i)(?:{})|(?:{})", s.pattern, s.unless)
    }
}

/// Evaluate whether `lines` triggers windowed signal `s` (`internal/health/windowed.go:62-83`).
pub fn windowed_hit(lines: &str, s: &HealthSignal) -> bool {
    if s.pattern.is_empty() || lines.is_empty() {
        return false;
    }
    let Ok(pattern) = Regex::new(&format!("(?i){}", s.pattern)) else {
        return false;
    };
    let matched = lines
        .split('\n')
        .filter(|line| pattern.is_match(line))
        .count();
    if matched < s.min_matches.max(1) {
        return false;
    }
    if !s.unless.is_empty() {
        let Ok(unless) = Regex::new(&format!("(?i){}", s.unless)) else {
            return false;
        };
        if unless.is_match(lines) {
            return false;
        }
    }
    true
}

/// Fill `${VAR}` placeholders in a signal's text, resolving `${HOST_ADDRESS}` via `lan_fn`
/// (`internal/health/windowed.go:89-100`).
pub fn fill_vars_with<F>(text: &str, vars: &BTreeMap<String, String>, lan_fn: F) -> String
where
    F: Fn() -> String,
{
    let re = Regex::new(r"\$\{(\w+)\}").expect("valid placeholder regex");
    re.replace_all(text, |caps: &regex::Captures<'_>| {
        let key = &caps[1];
        if let Some(v) = vars.get(key)
            && !v.is_empty()
        {
            return v.clone();
        }
        if key == "HOST_ADDRESS" {
            return lan_fn();
        }
        caps[0].to_owned()
    })
    .into_owned()
}

pub fn fill_vars(text: &str, vars: &BTreeMap<String, String>, locale: &str) -> String {
    fill_vars_with(text, vars, || lan_address(locale))
}

/// Report whether `DOCKER_HOST` points to a remote endpoint (`internal/health/windowed.go:145-147`).
pub fn remote_docker(host: &str) -> bool {
    !host.is_empty() && !host.starts_with("unix://") && !host.starts_with("npipe://")
}

/// Report whether the current Docker CLI context targets a remote endpoint
/// (`internal/health/windowed.go:111`, `internal/dockerhost`).
pub fn remote_docker_context() -> bool {
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::path::PathBuf;
    let config_dir = std::env::var("DOCKER_CONFIG")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .ok()
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".docker"))
        });
    let Some(dir) = config_dir else {
        return false;
    };
    let context_name = std::env::var("DOCKER_CONTEXT")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let raw = fs::read_to_string(dir.join("config.json")).ok()?;
            let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
            v.get("currentContext")
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned)
        });
    let Some(name) = context_name.filter(|n| !n.is_empty() && n != "default") else {
        return false;
    };
    let hash = hex::encode(Sha256::digest(name.as_bytes()));
    let meta_path = dir
        .join("contexts")
        .join("meta")
        .join(hash)
        .join("meta.json");
    let Ok(raw) = fs::read_to_string(meta_path) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(host) = v
        .get("Endpoints")
        .and_then(|e| e.get("docker"))
        .and_then(|d| d.get("Host"))
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    remote_docker(host)
}

/// Report whether an interface name belongs to a VPN/tunnel (`internal/health/windowed.go:152-159`).
pub fn tunnel_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "utun",
        "tun",
        "tap",
        "ppp",
        "wg",
        "tailscale",
        "gpd",
        "ipsec",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

fn is_docker_pool_ip(ip: Ipv4Addr) -> bool {
    let oct = ip.octets();
    oct[0] == 172 && (16..=31).contains(&oct[1])
}

/// Source address of this computer's default LAN route, or generic localized text
/// (`internal/health/windowed.go:107-142`).
pub fn lan_address(locale: &str) -> String {
    let unknown = i18n::t(locale, "go.health.lanAddress.unknown", &[]);
    if remote_docker(&std::env::var("DOCKER_HOST").unwrap_or_default()) || remote_docker_context() {
        return i18n::t(locale, "go.health.lanAddress.remoteDocker", &[]);
    }
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        return unknown;
    };
    if sock.connect("192.0.2.1:9").is_err() {
        return unknown;
    }
    let Ok(local) = sock.local_addr() else {
        return unknown;
    };
    let IpAddr::V4(v4) = local.ip() else {
        return unknown;
    };
    if !v4.is_private() || is_docker_pool_ip(v4) {
        return unknown;
    }
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return unknown;
    };
    for iface in ifaces {
        if iface.addr.ip() == IpAddr::V4(v4) {
            // Match Go `windowed.go:134`: FlagUp != 0, not PointToPoint/Loopback, not tunnel.
            if iface.is_oper_up()
                && !iface.is_p2p()
                && !iface.is_loopback()
                && !tunnel_name(&iface.name)
            {
                return v4.to_string();
            }
            return unknown;
        }
    }
    unknown
}

/// Service catalog lookup narrowed to health signals (`internal/health/collect.go:27-29`).
pub trait ServiceLookup: Send + Sync {
    fn signals(&self, slug: &str) -> Option<Vec<HealthSignal>>;
}

/// Reads a service's recent log tail (`internal/health/collect.go:14-16`).
pub trait LogReader: Send + Sync {
    fn logs<'a>(
        &'a self,
        slug: &'a str,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>>;
}

/// Reads the last finished run's log for refusal checks (`internal/health/collect.go:22-24`).
pub trait RunLogReader: Send + Sync {
    fn last_run_logs<'a>(
        &'a self,
        slug: &'a str,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>>;
}

/// Reads what one container printed between two times: the log of one run, never a tail that can
/// hold the words of an earlier one (`internal/health/collect.go`).
pub trait RunWindowReader: Send + Sync {
    fn run_window_logs<'a>(
        &'a self,
        slug: &'a str,
        container_id: &'a str,
        since: SystemTime,
        until: SystemTime,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>>;
}

/// Reads hours of filtered logs and signal variables (`internal/health/windowed.go:20-23`).
pub trait WindowReader: Send + Sync {
    fn logs_matching<'a>(
        &'a self,
        slug: &'a str,
        since: Duration,
        filter: &'a Regex,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>>;

    fn signal_vars(&self, slug: &str) -> BTreeMap<String, String>;
}

/// Why a restart failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartError {
    pub why: String,
    /// Docker was sent the restart, or may have been. `false` only when it certainly was not.
    pub asked: bool,
}

/// What fails before Docker is asked.
impl From<String> for RestartError {
    fn from(why: String) -> Self {
        Self { why, asked: false }
    }
}

/// `Ok(true)`: restarted. `Ok(false)`: nothing to restart, and Docker was not asked.
pub type Restarted = Result<bool, RestartError>;

/// Restarts a primary service copy stuck in a restartable health state
/// (`internal/health/windowed.go:34-36`).
pub trait Restarter: Send + Sync {
    fn restart_stuck<'a>(
        &'a self,
        slug: &'a str,
        listed_at: SystemTime,
        reason: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Restarted>;
}

/// Reads hours of filtered logs for copies >= 2 or proxied copies (`internal/health/copies.go:45-48`).
pub trait CopyWindowReader: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    fn copy_logs_matching<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        proxy_id: i64,
        since: Duration,
        filter: &'a Regex,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>>;

    fn signal_vars(&self, slug: &str) -> BTreeMap<String, String>;
}

/// Restarts a stuck non-primary copy (`internal/health/copies.go:52-54`).
pub trait CopyRestarter: Send + Sync {
    fn restart_stuck_copy<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        proxy_id: i64,
        listed_at: SystemTime,
        reason: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Restarted>;
}

/// Adapter implementing [`LogReader`] directly over B19a's [`ContainerRuntime`].
pub struct RuntimeLogAdapter {
    runtime: Arc<dyn ContainerRuntime>,
}

impl RuntimeLogAdapter {
    pub fn new(runtime: Arc<dyn ContainerRuntime>) -> Self {
        Self { runtime }
    }
}

impl LogReader for RuntimeLogAdapter {
    fn logs<'a>(
        &'a self,
        slug: &'a str,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            self.runtime
                .logs(slug, 1, lines, cancel)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

struct WindowEntry {
    checked: Option<SystemTime>,
    running: bool,
    hits: Vec<Hit>,
}

struct CacheState {
    entries: HashMap<String, WindowEntry>,
    restarted: HashMap<String, SystemTime>,
    tasks: Vec<JoinHandle<()>>,
}

/// Cache of windowed health verdicts and per-copy 6-hour restart cooldowns
/// (`internal/health/windowed.go:168-313`, `copies.go:98-114`).
pub struct WindowCache {
    state: Arc<Mutex<CacheState>>,
    clock: Arc<dyn Fn() -> SystemTime + Send + Sync>,
    lan_fn: Arc<dyn Fn(&str) -> String + Send + Sync>,
    window_timeout: Duration,
    /// Ends the checks when the app closes.
    stop: CancellationToken,
}

impl Default for WindowCache {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowCache {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(CacheState {
                entries: HashMap::new(),
                restarted: HashMap::new(),
                tasks: Vec::new(),
            })),
            clock: Arc::new(SystemTime::now),
            lan_fn: Arc::new(lan_address),
            window_timeout: WINDOW_TIMEOUT,
            stop: CancellationToken::new(),
        }
    }

    pub fn with_clock_and_lan(
        clock: Arc<dyn Fn() -> SystemTime + Send + Sync>,
        lan_fn: Arc<dyn Fn(&str) -> String + Send + Sync>,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(CacheState {
                entries: HashMap::new(),
                restarted: HashMap::new(),
                tasks: Vec::new(),
            })),
            clock,
            lan_fn,
            window_timeout: WINDOW_TIMEOUT,
            stop: CancellationToken::new(),
        }
    }

    /// Override the total per-refresh timeout (for tests verifying m7 shared timeout).
    pub fn with_window_timeout(mut self, timeout: Duration) -> Self {
        self.window_timeout = timeout;
        self
    }

    /// `stop` ends what runs here.
    pub fn with_stop(mut self, stop: CancellationToken) -> Self {
        self.stop = stop;
        self
    }

    pub fn now(&self) -> SystemTime {
        (self.clock)()
    }

    /// Wait for all currently spawned background window checks to complete (for tests/shutdown).
    pub async fn wait_all(&self) {
        let handles = {
            let mut st = self.state.lock().unwrap();
            std::mem::take(&mut st.tasks)
        };
        for h in handles {
            let _ = h.await;
        }
    }

    /// Drop a stopped copy's verdict (`internal/health/windowed.go:235-241`).
    pub fn forget(&self, key: &str) {
        let mut st = self.state.lock().unwrap();
        if let Some(e) = st.entries.get(key)
            && !e.running
        {
            st.entries.remove(key);
        }
    }

    /// Drop verdicts for unlisted non-primary copies, and drop their restart waits once
    /// `RESTART_EVERY` has elapsed (`internal/health/copies.go:98-111`).
    pub fn forget_unlisted(&self, listed: &BTreeSet<String>) {
        let now = (self.clock)();
        let mut st = self.state.lock().unwrap();
        st.entries
            .retain(|k, e| !is_copy_key(k) || listed.contains(k) || e.running);
        st.restarted.retain(|k, at| {
            !is_copy_key(k)
                || listed.contains(k)
                || now
                    .duration_since(*at)
                    .map(|d| d < RESTART_EVERY)
                    .unwrap_or(true)
        });
    }

    /// Inspect cache membership (for tests matching `copies_test.go:209`).
    pub fn cached(&self, key: &str) -> (bool, bool) {
        let st = self.state.lock().unwrap();
        (st.entries.contains_key(key), st.restarted.contains_key(key))
    }

    /// Return last hits for primary `slug` and trigger background refresh when due.
    pub fn hits(
        &self,
        reader: Arc<dyn WindowReader>,
        restarter: Option<Arc<dyn Restarter>>,
        slug: &str,
        signals: Vec<HealthSignal>,
        listed_at: SystemTime,
        locale: &str,
    ) -> Vec<Hit> {
        let key = slug.to_owned();
        let slug_read = slug.to_owned();
        let slug_vars = slug.to_owned();
        let slug_restart = slug.to_owned();
        let reader_for_vars = reader.clone();

        let read_fn: ReadWindowFn = Arc::new(move |since, filter, lines, cancel| {
            let r = reader.clone();
            let s = slug_read.clone();
            Box::pin(async move { r.logs_matching(&s, since, &filter, lines, cancel).await })
        });
        let vars_fn: VarsFn = Arc::new(move || reader_for_vars.signal_vars(&slug_vars));
        let restart_fn: Option<RestartWindowFn> = restarter.map(|rest| {
            Arc::new(move |at, reason: String, cancel| {
                let r = rest.clone();
                let s = slug_restart.clone();
                Box::pin(async move { r.restart_stuck(&s, at, &reason, cancel).await })
                    as BoxFuture<'static, Restarted>
            }) as RestartWindowFn
        });
        self.hits_of(
            key, read_fn, vars_fn, restart_fn, signals, listed_at, locale,
        )
    }

    /// Return last hits for any copy and trigger background refresh when due.
    #[allow(clippy::too_many_arguments)]
    pub fn hits_of(
        &self,
        key: String,
        read_fn: ReadWindowFn,
        vars_fn: VarsFn,
        restart_fn: Option<RestartWindowFn>,
        signals: Vec<HealthSignal>,
        listed_at: SystemTime,
        locale: &str,
    ) -> Vec<Hit> {
        let now = (self.clock)();
        let mut st = self.state.lock().unwrap();
        let entry = st
            .entries
            .entry(key.clone())
            .or_insert_with(|| WindowEntry {
                checked: None,
                running: false,
                hits: Vec::new(),
            });
        let due = entry
            .checked
            .map(|c| {
                now.duration_since(c)
                    .map(|d| d >= WINDOW_EVERY)
                    .unwrap_or(false)
            })
            .unwrap_or(true);
        let current_hits = entry.hits.clone();
        if !entry.running && due {
            entry.running = true;
            let state = self.state.clone();
            let clock = self.clock.clone();
            let lan_fn = self.lan_fn.clone();
            let locale_owned = locale.to_owned();
            let window_timeout = self.window_timeout;
            let stop = self.stop.clone();
            let handle = tokio::spawn(async move {
                refresh_window(
                    state,
                    clock,
                    lan_fn,
                    key,
                    read_fn,
                    vars_fn,
                    restart_fn,
                    signals,
                    listed_at,
                    locale_owned,
                    window_timeout,
                    stop,
                )
                .await;
            });
            // Go counts refreshes in a WaitGroup (`internal/health/windowed.go:175,228,246`),
            // which keeps nothing once a refresh is done. Drop finished handles here so a
            // long-lived cache does not grow by one per refresh; unfinished ones stay for
            // `wait_all`.
            st.tasks.retain(|h| !h.is_finished());
            st.tasks.push(handle);
        }
        current_hits
    }
}

type ReadWindowFn = Arc<
    dyn Fn(Duration, Regex, usize, CancellationToken) -> BoxFuture<'static, Result<String, String>>
        + Send
        + Sync,
>;
type VarsFn = Arc<dyn Fn() -> BTreeMap<String, String> + Send + Sync>;
type RestartWindowFn = Arc<
    dyn Fn(SystemTime, String, CancellationToken) -> BoxFuture<'static, Restarted> + Send + Sync,
>;

fn is_copy_key(key: &str) -> bool {
    key.contains('#') || key.contains('@')
}

#[allow(clippy::too_many_arguments)]
async fn refresh_window(
    state: Arc<Mutex<CacheState>>,
    clock: Arc<dyn Fn() -> SystemTime + Send + Sync>,
    lan_fn: Arc<dyn Fn(&str) -> String + Send + Sync>,
    key: String,
    read_fn: ReadWindowFn,
    vars_fn: VarsFn,
    restart_fn: Option<RestartWindowFn>,
    signals: Vec<HealthSignal>,
    listed_at: SystemTime,
    locale: String,
    window_timeout: Duration,
    stop: CancellationToken,
) {
    let mut hits = Vec::new();
    let mut failed = false;
    let mut restart_due = false;

    // One shared timeout across the whole refresh (Go `windowed.go:247`).
    let refresh_cancel = stop.child_token();
    let loop_fut = async {
        for s in &signals {
            let Ok(filter) = Regex::new(&window_filter(s)) else {
                continue;
            };
            let hours = s.window_hours.clamp(0.0, 24.0);
            let since = Duration::from_secs_f64(hours * 3600.0);
            let Ok(logs) = read_fn(since, filter, 1000, refresh_cancel.clone()).await else {
                failed = true;
                break;
            };
            if windowed_hit(&logs, s) {
                let vars = vars_fn();
                let raw_means = means_or_default(&s.means, &locale);
                let filled = fill_vars_with(&raw_means, &vars, || lan_fn(&locale));
                hits.push(Hit {
                    pattern: s.pattern.clone(),
                    means: filled,
                    state: signal_state(&s.state),
                });
                restart_due = restart_due || s.restart;
            }
        }
    };
    if tokio::time::timeout(window_timeout, loop_fut)
        .await
        .is_err()
    {
        refresh_cancel.cancel();
        failed = true;
    }

    if !failed
        && restart_due
        && let Some(restart) = restart_fn
    {
        let now = clock();
        let should_restart = {
            let mut st = state.lock().unwrap();
            let in_cooldown = st.restarted.get(&key).is_some_and(|last| {
                now.duration_since(*last)
                    .map(|d| d < RESTART_EVERY)
                    .unwrap_or(true)
            });
            if in_cooldown {
                false
            } else {
                st.restarted.insert(key.clone(), now);
                true
            }
        };
        if should_restart {
            let reason = hits
                .iter()
                .map(|h| h.means.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let cancel = stop.child_token();
            let mut run = restart(listed_at, reason, cancel.clone());
            // Never dropped: one that Docker was already asked for is waited for.
            let done = match tokio::time::timeout(RESTART_TIMEOUT, &mut run).await {
                Ok(done) => done,
                Err(_) => {
                    cancel.cancel();
                    run.await
                }
            };
            // Go keeps the wait here too. A restart that Docker never got would then wait six
            // hours for nothing, so its wait ends. One that failed or may have been sent keeps it.
            let asked = done.map_or_else(|e| e.asked, |restarted| restarted);
            let mut st = state.lock().unwrap();
            if !asked && st.restarted.get(&key) == Some(&now) {
                st.restarted.remove(&key);
            }
        }
    }

    let mut st = state.lock().unwrap();
    let entry = st.entries.entry(key).or_insert_with(|| WindowEntry {
        checked: None,
        running: false,
        hits: Vec::new(),
    });
    entry.running = false;
    entry.checked = Some(clock());
    if !failed {
        entry.hits = hits;
    }
}

/// D10: Collect producer verdicts for all deployed services (`internal/health/collect.go:69-132`).
#[allow(clippy::too_many_arguments)]
pub async fn collect(
    cache: &WindowCache,
    logs: Option<Arc<dyn LogReader>>,
    run_logs: Option<Arc<dyn RunLogReader>>,
    run_windows: Option<Arc<dyn RunWindowReader>>,
    window_reader: Option<Arc<dyn WindowReader>>,
    restarter: Option<Arc<dyn Restarter>>,
    services: Option<&dyn ServiceLookup>,
    deployed: &[Deployed],
    locale: &str,
    cancel: CancellationToken,
) -> BTreeMap<String, Report> {
    if deployed.is_empty() {
        return BTreeMap::new();
    }
    let listed_at = cache.now();
    let mut inputs: Vec<Input> = Vec::with_capacity(deployed.len());
    let mut runs: Vec<Option<&RunFacts>> = Vec::with_capacity(deployed.len());
    for dep in deployed {
        if dep.slug.is_empty() {
            continue;
        }
        let native = dep.runtime == NATIVE_RUNTIME;
        let signals = if !native {
            services
                .and_then(|s| s.signals(&dep.slug))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        // What Docker says now beats the word of the row, which an earlier refresh wrote.
        let run = dep.current();
        let state = run.map_or(&dep.container_state, |run| &run.status);
        let mut input = Input {
            slug: dep.slug.clone(),
            container_state: state.clone(),
            run_known: run.is_some(),
            looping: crash_loop::looping(dep, listed_at),
            native,
            signals,
            ..Input::default()
        };
        let windowed: Vec<HealthSignal> = input
            .signals
            .iter()
            .filter(|s| s.is_windowed())
            .cloned()
            .collect();
        if !windowed.is_empty() {
            let up = is_up(&input.container_state);
            // Unknown is not "stopped": what the last check found stays.
            if !up && !input.container_state.is_empty() {
                cache.forget(&input.slug);
            } else if up && let Some(ref wr) = window_reader {
                input.window_hits = cache.hits(
                    wr.clone(),
                    restarter.clone(),
                    &input.slug,
                    windowed,
                    listed_at,
                    locale,
                );
            }
        }
        inputs.push(input);
        runs.push(run);
    }

    // Run tail log reads and last-run refusal log reads in parallel, each bounded by LOG_TIMEOUT.
    let mut tail_tasks: Vec<(usize, JoinHandle<Option<String>>)> = Vec::new();
    let mut refusal_tasks: Vec<(usize, JoinHandle<Option<String>>)> = Vec::new();
    let mut window_tasks: Vec<(usize, bool, JoinHandle<Option<String>>)> = Vec::new();

    for (idx, input) in inputs.iter().enumerate() {
        if let Some(ref rl) = run_logs
            && !input.native
            && declares_refusal(&input.signals)
            && may_be_refused(&input.container_state)
        {
            let rl = rl.clone();
            let slug = input.slug.clone();
            let c = cancel.child_token();
            refusal_tasks.push((
                idx,
                tokio::spawn(async move {
                    tokio::time::timeout(LOG_TIMEOUT, rl.last_run_logs(&slug, REFUSAL_LINES, c))
                        .await
                        .ok()
                        .and_then(Result::ok)
                }),
            ));
        }
        if let Some(ref rw) = run_windows
            && !input.native
            && input.looping
            && let Some(run) = runs[idx]
            && let Some((since, until)) = crash_loop::run_window(run, listed_at)
        {
            let rw = rw.clone();
            let slug = input.slug.clone();
            let id = run.container_id.clone();
            let ended = run.status == CONTAINER_RESTARTING;
            let c = cancel.child_token();
            window_tasks.push((
                idx,
                ended,
                tokio::spawn(async move {
                    let read = rw.run_window_logs(&slug, &id, since, until, LAST_ERROR_LINES, c);
                    let read = tokio::time::timeout(LOG_TIMEOUT, read).await;
                    read.ok().and_then(Result::ok)
                }),
            ));
        }
        if let Some(ref lr) = logs
            && !input.signals.is_empty()
            && is_up(&input.container_state)
        {
            let lr = lr.clone();
            let slug = input.slug.clone();
            let c = cancel.child_token();
            tail_tasks.push((
                idx,
                tokio::spawn(async move {
                    tokio::time::timeout(LOG_TIMEOUT, lr.logs(&slug, LOG_LINES, c))
                        .await
                        .ok()
                        .and_then(Result::ok)
                }),
            ));
        }
    }

    for (idx, h) in refusal_tasks {
        if let Ok(Some(out)) = h.await {
            inputs[idx].refusal = match_refusal(&out, &inputs[idx].signals, locale);
        }
    }
    for (idx, ended, h) in window_tasks {
        if let Ok(Some(out)) = h.await {
            inputs[idx].last_exit = crash_loop::classify_exit(&out);
            inputs[idx].last_run_ended = ended;
        }
    }
    for (idx, h) in tail_tasks {
        if let Ok(Some(out)) = h.await {
            inputs[idx].logs = out;
            inputs[idx].logs_read = true;
        }
    }

    let mut out = BTreeMap::new();
    for input in &inputs {
        out.insert(input.slug.clone(), assess(input, locale));
    }
    out
}

/// D10: Run windowed restart checks on copies >= 2 and proxied copies
/// (`internal/health/copies.go:62-91`).
pub fn check_copies(
    cache: &WindowCache,
    reader: Option<Arc<dyn CopyWindowReader>>,
    restarter: Option<Arc<dyn CopyRestarter>>,
    services: Option<&dyn ServiceLookup>,
    copies: &[CopyTarget],
    locale: &str,
) {
    let (Some(reader), Some(services)) = (reader, services) else {
        return;
    };
    let listed: BTreeSet<String> = copies.iter().map(CopyTarget::key).collect();
    cache.forget_unlisted(&listed);
    let listed_at = cache.now();

    for cp in copies {
        if cp.slug.is_empty() || (cp.proxy_id <= 0 && cp.instance < 2) {
            continue;
        }
        if !is_up(&cp.state) {
            cache.forget(&cp.key());
            continue;
        }
        let Some(all_signals) = services.signals(&cp.slug) else {
            continue;
        };
        let restart_signals: Vec<HealthSignal> = all_signals
            .into_iter()
            .filter(|s| s.is_windowed() && s.restart)
            .collect();
        if restart_signals.is_empty() {
            continue;
        }
        let r = reader.clone();
        let slug = cp.slug.clone();
        let instance = cp.instance;
        let proxy_id = cp.proxy_id;
        let read_fn: ReadWindowFn = Arc::new(move |since, filter, lines, cancel| {
            let r = r.clone();
            let s = slug.clone();
            Box::pin(async move {
                r.copy_logs_matching(&s, instance, proxy_id, since, &filter, lines, cancel)
                    .await
            })
        });
        let r_vars = reader.clone();
        let slug_vars = cp.slug.clone();
        let vars_fn: VarsFn = Arc::new(move || r_vars.signal_vars(&slug_vars));
        let restart_fn: Option<RestartWindowFn> = restarter.as_ref().map(|rest| {
            let rest = rest.clone();
            let slug = cp.slug.clone();
            let instance = cp.instance;
            let proxy_id = cp.proxy_id;
            Arc::new(move |at, reason: String, cancel| {
                let rest = rest.clone();
                let s = slug.clone();
                Box::pin(async move {
                    rest.restart_stuck_copy(&s, instance, proxy_id, at, &reason, cancel)
                        .await
                }) as BoxFuture<'static, Restarted>
            }) as RestartWindowFn
        });
        cache.hits_of(
            cp.key(),
            read_fn,
            vars_fn,
            restart_fn,
            restart_signals,
            listed_at,
            locale,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[tokio::test]
    async fn finished_refresh_handles_are_reaped_on_next_schedule() {
        let clock = Arc::new(Mutex::new(UNIX_EPOCH + Duration::from_secs(1_790_000_000)));
        let clock_fn = clock.clone();
        let cache = WindowCache::with_clock_and_lan(
            Arc::new(move || *clock_fn.lock().unwrap()),
            Arc::new(|_| "192.168.1.20".to_owned()),
        );
        let read_fn: ReadWindowFn = Arc::new(|_, _, _, _| Box::pin(async { Ok(String::new()) }));
        let vars_fn: VarsFn = Arc::new(BTreeMap::new);

        for round in 0..3 {
            let before = cache
                .state
                .lock()
                .unwrap()
                .entries
                .get("svc")
                .and_then(|e| e.checked);
            cache.hits_of(
                "svc".into(),
                read_fn.clone(),
                vars_fn.clone(),
                None,
                vec![],
                UNIX_EPOCH,
                "en",
            );
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                {
                    let st = cache.state.lock().unwrap();
                    let e = &st.entries["svc"];
                    if !e.running && st.tasks.iter().all(|h| h.is_finished()) {
                        assert_ne!(e.checked, before, "round {round} scheduled no refresh");
                        break;
                    }
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "refresh never finished"
                );
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            let mut now = clock.lock().unwrap();
            *now += WINDOW_EVERY + Duration::from_secs(1);
        }

        let left = cache.state.lock().unwrap().tasks.len();
        assert!(left <= 1, "finished refresh handles kept: {left}");
        cache.wait_all().await;
        assert!(cache.state.lock().unwrap().tasks.is_empty());
    }
}
