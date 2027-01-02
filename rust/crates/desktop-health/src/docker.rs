//! Live Docker and Catalog adapters for D10 producer health checks and automatic restarts.
//!
//! Ported line-for-line from Go:
//! - `internal/runtime/lastrun.go:16-86` (`LastRunLogs`, 8 MiB cap from `runtime.go:1107`)
//! - `internal/runtime/runtime.go:1166-1230` (`LogsMatching`, streaming `filterLines`)
//! - `internal/runtime/copies.go:229`, `internal/runtime/proxied.go:316-351,1544-1565,2026-2028`
//! - `internal/services/manager.go:816-841,1216-1256` (`startAllowed`, `SignalVars`)
//! - `internal/services/auto_restart.go:80-301` (`RestartStuck`, `RestartStuckCopy`, `restartStuckProxied`)

use crate::crash_loop::RunFacts;
use crate::events::{EVENT_RESTART_ERROR, record_runtime_event};
use crate::producer::HealthSignal;
use crate::windowed::{
    CopyRestarter, CopyWindowReader, LogReader, RESTART_EVERY, RESTART_TIMEOUT, RestartError,
    Restarted, Restarter, RunLogReader, RunWindowReader, ServiceLookup, WindowReader, is_up,
};
use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::{
    BoxFuture, ContainerError, DesktopApp, DirectStart, FilteredNetwork, HeldSlug, RouteError,
    Settled, SlugLocker, SlugReleaseGuard, Work, listed_name, set_aside_base,
};
use cashpilot_docker_engine::{
    DESKTOP_RUNTIME_LABEL, DockerEngine, EndpointTarget, EngineSession, LABEL_INSTANCE,
    LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, LABEL_RUNTIME, LABEL_SERVICE, ROLE_TUNNEL,
    container_name, demux_docker_logs, is_desktop_container, is_proxied, log_tail,
    normalize_instance,
};
use chrono::{DateTime, Datelike};
use http::Method;
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

/// How many containers are asked about their run at the same time (Go `runFactsConcurrency`).
const RUNS_AT_ONCE: usize = 4;

/// How long a running container must stay up before a previous run's refusal is forgotten
/// (`internal/runtime/lastrun.go:16`).
pub const REFUSED_RUN_PROVEN_AFTER: Duration = Duration::from_secs(2 * 60);

/// Maximum bytes of a single log line inspected by `filter_lines` (`internal/runtime/runtime.go:1201`).
pub const MAX_FILTER_LINE: usize = 64 << 10;

/// How much of the log of one run is kept. Go keeps the first 8 MiB (`runtime.go:1107`); the last
/// error is at the end, so this is the last 8 MiB.
pub const MAX_LAST_RUN_LOG_BYTES: usize = 8 << 20;

const INSPECT_TIMEOUT: Duration = Duration::from_secs(5);
const LOGS_TIMEOUT: Duration = Duration::from_secs(30);
/// What a restart may take beyond the grace period the earner gets to shut down.
const RESTART_MARGIN: Duration = Duration::from_secs(30);
const DEFAULT_STOP_TIMEOUT_SECS: u32 = 30;

/// Event written to `runtime_events` when a stuck copy is auto-restarted (`auto_restart.go:125`).
pub const EVENT_AUTO_RESTARTED: &str = "auto_restarted";

/// Container name for a proxied earner copy (`internal/runtime/proxied.go:349-351`).
pub fn proxied_container_name(slug: &str, proxy_id: i64) -> String {
    format!("{}-p{proxy_id}", container_name(slug, 1))
}

/// Container name for a proxied copy's tunnel (`internal/runtime/proxied.go:316-318`).
pub fn tunnel_container_name(slug: &str, proxy_id: i64) -> String {
    format!("cashpilot-tunnel-{slug}-p{proxy_id}")
}

/// A direct copy as Docker described it right before its restart.
#[derive(Debug, Clone, Copy)]
pub struct DirectCopy<'a> {
    pub slug: &'a str,
    /// Name and ID of each network it is on. The ID is empty when Docker gave none: two
    /// networks can have one name, so such a network is not known to be the filtered one.
    pub networks: &'a BTreeMap<String, String>,
}

/// Policy gate checked under the slug lock before an automatic health restart
/// (`internal/services/auto_restart.go:254-301`, `manager.go:816-841`, `routes.go:105-111`).
///
/// Whether a direct copy may run from this computer's own IP is the decision of
/// [`DirectStart`], the one that every start takes.
pub trait RestartPolicy: DirectStart {
    /// The filtered network that the direct copy `name` of `slug` with these labels has to be on,
    /// `None` when it does not need the filter. The fence is asked anew each time, so this can
    /// wait. The service is held until the restart is over.
    fn network_for_start<'a>(
        &'a self,
        slug: &'a str,
        name: &'a str,
        labels: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, Result<Option<FilteredNetwork>, String>>;

    /// Right before the restart: `copy` is on `net` and on no other network, and the filter is
    /// still on it. Answers without a wait.
    fn still_behind(&self, copy: &DirectCopy<'_>, net: &FilteredNetwork) -> Result<(), String>;

    /// Whether a proxied copy `(slug, proxy_id)` is allowed to restart: verifies the proxy
    /// is not over its stored traffic cap and has a proven exit IP.
    fn proxied_restart_allowed(&self, slug: &str, proxy_id: i64) -> Result<(), String>;
}

/// Default fail-closed [`RestartPolicy`] refusing automatic restarts until the live
/// service/proxy policy is wired.
#[derive(Debug, Default, Clone, Copy)]
pub struct FailClosedRestartPolicy;

impl DirectStart for FailClosedRestartPolicy {
    fn direct_start_allowed(&self, slug: &str, _: Option<i64>) -> Result<(), RouteError> {
        Err(RouteError {
            code: "setting_unknown",
            message: format!(
                "direct restart policy not configured for {slug}; refusing automatic restart"
            ),
        })
    }
}

impl RestartPolicy for FailClosedRestartPolicy {
    fn network_for_start<'a>(
        &'a self,
        slug: &'a str,
        _: &'a str,
        _: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, Result<Option<FilteredNetwork>, String>> {
        Box::pin(async move {
            Err(format!(
                "network filter not known for {slug}; refusing automatic restart"
            ))
        })
    }

    fn still_behind(&self, copy: &DirectCopy<'_>, _: &FilteredNetwork) -> Result<(), String> {
        Err(format!(
            "network filter not known for {}; refusing automatic restart",
            copy.slug
        ))
    }

    fn proxied_restart_allowed(&self, slug: &str, proxy_id: i64) -> Result<(), String> {
        Err(format!(
            "proxied restart policy not configured for {slug} proxy {proxy_id}; refusing automatic restart"
        ))
    }
}

fn copy_stop_key(slug: &str, instance: u32, proxy_id: i64) -> String {
    if proxy_id > 0 {
        format!("{slug}@proxy{proxy_id}")
    } else if instance > 1 {
        format!("{slug}#{instance}")
    } else {
        slug.to_owned()
    }
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Live [`ServiceLookup`] backed by `cashpilot_catalog::Catalog`.
#[derive(Clone)]
pub struct CatalogServiceLookup {
    catalog: Arc<Catalog>,
}

impl CatalogServiceLookup {
    pub fn new(catalog: Arc<Catalog>) -> Self {
        Self { catalog }
    }

    pub fn catalog(&self) -> &Arc<Catalog> {
        &self.catalog
    }
}

impl ServiceLookup for CatalogServiceLookup {
    fn signals(&self, slug: &str) -> Option<Vec<HealthSignal>> {
        let svc = self.catalog.get(slug)?;
        let docker = svc.data().get("docker")?;
        Some(HealthSignal::list_from_catalog_docker(docker))
    }
}

#[derive(Debug, Deserialize)]
struct InspectContainerResp {
    #[serde(rename = "Id", default)]
    id: String,
    #[serde(rename = "Config", default)]
    config: Option<InspectConfig>,
    #[serde(rename = "HostConfig", default)]
    host_config: Option<InspectHostConfig>,
    #[serde(rename = "State", default)]
    state: Option<InspectState>,
    #[serde(rename = "NetworkSettings", default)]
    network_settings: Option<InspectNetworkSettings>,
    #[serde(rename = "RestartCount", default)]
    restart_count: i64,
}

#[derive(Debug, Deserialize)]
struct InspectNetworkSettings {
    #[serde(rename = "Networks", default)]
    networks: Option<BTreeMap<String, Option<InspectNetwork>>>,
}

#[derive(Debug, Deserialize)]
struct InspectNetwork {
    #[serde(rename = "NetworkID", default)]
    network_id: String,
}

#[derive(Debug, Deserialize)]
struct InspectConfig {
    #[serde(rename = "Labels", default)]
    labels: Option<BTreeMap<String, String>>,
    #[serde(rename = "StopTimeout", default)]
    stop_timeout: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct InspectHostConfig {
    #[serde(rename = "NetworkMode", default)]
    network_mode: String,
}

#[derive(Debug, Deserialize)]
struct InspectState {
    #[serde(rename = "Status", default)]
    status: String,
    #[serde(rename = "StartedAt", default)]
    started_at: String,
    #[serde(rename = "FinishedAt", default)]
    finished_at: String,
}

/// The look at a service that asked for its restart.
#[derive(Clone, Copy)]
struct Seen {
    listed_at: SystemTime,
    /// Something else had the service since, as a deploy or a start.
    waited: bool,
}

impl Seen {
    /// Whether the run of `c` began after the look, so that nobody saw a fault in it. Without a
    /// wait that is Docker's own new try of a container that fails, and the restart is for that.
    fn before(self, c: &InspectContainerResp) -> bool {
        let began = c.state.as_ref();
        let began = began.and_then(|s| parse_docker_time(&s.started_at));
        self.waited && began.is_some_and(|at| at > self.listed_at)
    }
}

impl InspectContainerResp {
    fn status(&self) -> &str {
        self.state.as_ref().map_or("", |s| s.status.as_str())
    }

    fn runs(&self) -> bool {
        self.status().eq_ignore_ascii_case("running")
    }

    /// Name and ID of each network the container is on.
    fn networks(&self) -> BTreeMap<String, String> {
        let networks = self.network_settings.as_ref();
        let networks = networks.and_then(|n| n.networks.as_ref());
        networks
            .into_iter()
            .flatten()
            .map(|(name, n)| {
                let id = n.as_ref().map(|n| n.network_id.clone());
                (name.clone(), id.unwrap_or_default())
            })
            .collect()
    }

    fn runs_or_restarts(&self) -> bool {
        self.runs() || self.status().eq_ignore_ascii_case("restarting")
    }
}

/// Which container of a service is meant, as its labels say.
#[derive(Clone, Copy)]
enum Wanted<'a> {
    /// The service (instance 1) or a numbered copy, on this machine's own connection.
    Direct { slug: &'a str, instance: u32 },
    /// The earner of the copy that runs through a proxy.
    Proxied { slug: &'a str, proxy_id: i64 },
    /// The tunnel of that copy.
    Tunnel { slug: &'a str, proxy_id: i64 },
}

impl Wanted<'_> {
    fn is(self, c: &InspectContainerResp) -> bool {
        let Some(labels) = c.config.as_ref().and_then(|c| c.labels.as_ref()) else {
            return false;
        };
        let label = |key: &str| labels.get(key).map_or("", String::as_str);
        let through = |id: i64| label(LABEL_PROXY) == id.to_string();
        let (slug, rest) = match self {
            Wanted::Direct { slug, instance } => {
                let own = label(LABEL_INSTANCE).parse().unwrap_or(1);
                let same = normalize_instance(own) == normalize_instance(instance);
                (slug, same && !is_proxied(labels))
            }
            Wanted::Proxied { slug, proxy_id } => {
                (slug, through(proxy_id) && label(LABEL_ROLE) != ROLE_TUNNEL)
            }
            Wanted::Tunnel { slug, proxy_id } => {
                (slug, through(proxy_id) && label(LABEL_ROLE) == ROLE_TUNNEL)
            }
        };
        !c.id.is_empty() && is_desktop_container(labels) && label(LABEL_SERVICE) == slug && rest
    }
}

fn parse_docker_time(raw: &str) -> Option<SystemTime> {
    let dt = DateTime::parse_from_rfc3339(raw).ok()?;
    if dt.year() <= 1 {
        return None;
    }
    let secs = dt.timestamp();
    if secs < 0 {
        return None;
    }
    Some(
        UNIX_EPOCH
            + Duration::from_secs(secs as u64)
            + Duration::from_nanos(u64::from(dt.timestamp_subsec_nanos())),
    )
}

/// A time as the logs endpoint reads it: seconds and nanoseconds since 1970. Docker refuses any
/// other form there; Go's client library changed it before it asked.
fn log_time(at: SystemTime) -> String {
    let at = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    format!("{}.{:09}", at.as_secs(), at.subsec_nanos())
}

/// The last `lines` lines of `text`.
fn last_lines(text: &str, lines: usize) -> &str {
    let body = text.strip_suffix('\n').unwrap_or(text);
    match body.rmatch_indices('\n').nth(lines.saturating_sub(1)) {
        Some((at, _)) => &text[at + 1..],
        None => text,
    }
}

/// Keep the newest `lines` lines of `text` matching `filter`, truncating each line to
/// [`MAX_FILTER_LINE`] bytes before matching (`internal/runtime/runtime.go:1203-1230`).
pub fn filter_lines(text: &str, filter: &Regex, lines: usize) -> String {
    let mut state = StreamingLineFilter::new(filter, lines);
    state.push_bytes(text.as_bytes());
    state.finish()
}

/// Incremental bounded line filter keeping at most `lines` matching lines, each capped at
/// [`MAX_FILTER_LINE`] bytes, so a busy log window never exhausts memory.
struct StreamingLineFilter<'a> {
    filter: &'a Regex,
    limit: usize,
    kept: VecDeque<String>,
    current: Vec<u8>,
}

impl<'a> StreamingLineFilter<'a> {
    fn new(filter: &'a Regex, limit: usize) -> Self {
        Self {
            filter,
            limit,
            kept: VecDeque::new(),
            current: Vec::new(),
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        if self.limit == 0 {
            return;
        }
        for &b in bytes {
            if b == b'\n' {
                self.flush_line();
            } else if self.current.len() < MAX_FILTER_LINE {
                self.current.push(b);
            }
        }
    }

    fn flush_line(&mut self) {
        if self.current.ends_with(b"\r") {
            self.current.pop();
        }
        let line = String::from_utf8_lossy(&self.current);
        if self.filter.is_match(&line) {
            if self.kept.len() == self.limit {
                self.kept.pop_front();
            }
            self.kept.push_back(line.into_owned());
        }
        self.current.clear();
    }

    fn finish(mut self) -> String {
        if !self.current.is_empty() {
            self.flush_line();
        }
        let mut out = String::new();
        for (i, line) in self.kept.into_iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&line);
        }
        out
    }
}

/// Incremental Docker multiplexed stream demuxer (`stdcopy`) feeding stdout+stderr payload
/// bytes into a sink as HTTP frames arrive.
struct StreamingDockerDemux {
    header: [u8; 8],
    header_len: usize,
    remaining_frame: usize,
    raw_mode: bool,
    started: bool,
    malformed: bool,
}

impl StreamingDockerDemux {
    fn new() -> Self {
        Self {
            header: [0u8; 8],
            header_len: 0,
            remaining_frame: 0,
            raw_mode: false,
            started: false,
            malformed: false,
        }
    }

    fn push(&mut self, mut chunk: &[u8], mut sink: impl FnMut(&[u8])) {
        while !chunk.is_empty() && !self.malformed {
            if self.raw_mode {
                sink(chunk);
                return;
            }
            if self.remaining_frame > 0 {
                let take = chunk.len().min(self.remaining_frame);
                sink(&chunk[..take]);
                self.remaining_frame -= take;
                chunk = &chunk[take..];
                continue;
            }
            let need = 8 - self.header_len;
            let take = chunk.len().min(need);
            self.header[self.header_len..self.header_len + take].copy_from_slice(&chunk[..take]);
            self.header_len += take;
            chunk = &chunk[take..];
            if self.header_len == 8 {
                let valid = matches!(self.header[0], 0..=2)
                    && self.header[1] == 0
                    && self.header[2] == 0
                    && self.header[3] == 0;
                if valid {
                    self.started = true;
                    self.remaining_frame = u32::from_be_bytes([
                        self.header[4],
                        self.header[5],
                        self.header[6],
                        self.header[7],
                    ]) as usize;
                    self.header_len = 0;
                } else if !self.started && self.header[..4] != [3, 0, 0, 0] {
                    // Non-multiplexed TTY stream fallback.
                    self.raw_mode = true;
                    sink(&self.header);
                    self.header_len = 0;
                } else {
                    // The daemon's own error frame, or no frame starts here:
                    // Go's StdCopy fails on both.
                    self.malformed = true;
                }
            }
        }
    }
}

/// The end of a log that is read to its end: its last [`MAX_LAST_RUN_LOG_BYTES`] of text, without
/// any frame header.
struct LogEnd {
    demux: StreamingDockerDemux,
    text: Vec<u8>,
    cut: bool,
}

impl LogEnd {
    fn new() -> Self {
        Self {
            demux: StreamingDockerDemux::new(),
            text: Vec::new(),
            cut: false,
        }
    }

    /// `false` when the rest cannot be read.
    fn push(&mut self, chunk: &[u8]) -> bool {
        let text = &mut self.text;
        self.demux.push(chunk, |part| text.extend_from_slice(part));
        // Twice the size, so that the text is not moved for each chunk.
        if self.text.len() > 2 * MAX_LAST_RUN_LOG_BYTES {
            self.cut_front();
        }
        !self.demux.malformed
    }

    fn cut_front(&mut self) {
        let over = self.text.len().saturating_sub(MAX_LAST_RUN_LOG_BYTES);
        self.text.drain(..over);
        self.cut |= over > 0;
    }

    fn finish(mut self, name: &str) -> Result<String, String> {
        if self.demux.malformed {
            return Err(format!("unreadable docker log stream of {name}"));
        }
        if !self.demux.started && !self.demux.raw_mode {
            // Shorter than one header, so it is plain text.
            let short = &self.demux.header[..self.demux.header_len];
            self.text.extend_from_slice(short);
        }
        self.cut_front();
        // What is left of a line that was cut is not read as a line.
        if self.cut
            && let Some(at) = self.text.iter().position(|b| *b == b'\n')
            && at + 1 < self.text.len()
        {
            self.text.drain(..=at);
        }
        Ok(String::from_utf8_lossy(&self.text).into_owned())
    }
}

/// Live Docker adapter implementing [`LogReader`], [`RunLogReader`], [`WindowReader`],
/// [`Restarter`], [`CopyWindowReader`], and [`CopyRestarter`] (`health_producer.go:13-16`).
pub struct DockerHealthAdapter {
    engine: Arc<DockerEngine>,
    locker: Arc<SlugLocker>,
    catalog: Option<Arc<Catalog>>,
    app: Option<Arc<DesktopApp>>,
    policy: Arc<dyn RestartPolicy>,
    stops: Mutex<HashMap<String, SystemTime>>,
    /// By copy, the last refusal that was told, and when.
    refusals: Mutex<HashMap<String, (SystemTime, String)>>,
    clock: Arc<dyn Fn() -> SystemTime + Send + Sync>,
}

impl DockerHealthAdapter {
    pub fn new(
        engine: Arc<DockerEngine>,
        locker: Arc<SlugLocker>,
        catalog: Option<Arc<Catalog>>,
        app: Option<Arc<DesktopApp>>,
    ) -> Self {
        Self {
            engine,
            locker,
            catalog,
            app,
            policy: Arc::new(FailClosedRestartPolicy),
            stops: Mutex::new(HashMap::new()),
            refusals: Mutex::new(HashMap::new()),
            clock: Arc::new(SystemTime::now),
        }
    }

    /// Wire the service/proxy restart policy (required for automatic restarts; default is
    /// fail-closed [`FailClosedRestartPolicy`]).
    pub fn with_policy(mut self, policy: Arc<dyn RestartPolicy>) -> Self {
        self.policy = policy;
        self
    }

    /// The logs are not read over SSH. An address that cannot be used fails later, with its reason.
    fn is_ssh(&self) -> bool {
        let at = self.engine.endpoint();
        at.is_ok_and(|at| matches!(at.target, EndpointTarget::Ssh { .. }))
    }

    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> SystemTime + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    /// How long `slug` gets to shut down before Docker kills it (Go `Manager.stopTimeout`,
    /// `stopTimeoutForContainer`): the catalog's `stop_timeout`, or its default. For a
    /// service the catalog no longer has, what the container was made with.
    fn stop_timeout(&self, slug: &str, container: &InspectContainerResp) -> u32 {
        let known = self.catalog.as_ref().and_then(|c| c.get(slug));
        let secs = match known {
            Some(svc) => svc
                .data()
                .get("docker")
                .and_then(|d| d.get("stop_timeout"))
                .and_then(serde_json::Value::as_i64),
            None => container.config.as_ref().and_then(|c| c.stop_timeout),
        };
        secs.and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_STOP_TIMEOUT_SECS)
    }

    /// Record an owner-initiated stop so an in-flight windowed health check will not
    /// undo the stop (`internal/services/auto_restart.go:80-83`).
    pub fn note_owner_stop(&self, slug: &str, instance: u32, proxy_id: i64, at: SystemTime) {
        let key = copy_stop_key(slug, instance, proxy_id);
        if let Ok(mut stops) = self.stops.lock() {
            stops.insert(key, at);
        }
    }

    /// Why a restart was cancelled: the app closes, or it took all of its time.
    fn stopped(&self) -> String {
        let app = self.app.as_ref();
        if app.is_some_and(|app| app.cancellation_token().is_cancelled()) {
            return ContainerError::Cancelled.to_string();
        }
        let minutes = RESTART_TIMEOUT.as_secs() / 60;
        format!("the restart took longer than {minutes} minutes")
    }

    /// Closing the app waits for a restart that began.
    fn begin(&self) -> Result<Option<Work>, String> {
        let app = self.app.as_ref();
        app.map(|app| app.running().begin()).transpose()
    }

    /// Take the service for a restart that a look from `listed_at` asked for.
    async fn lock_after(
        &self,
        slug: &str,
        listed_at: SystemTime,
        cancel: &CancellationToken,
    ) -> Result<(HeldSlug, SlugReleaseGuard, Seen), String> {
        if let Ok((held, guard)) = self.locker.try_lock(slug) {
            let waited = false;
            return Ok((held, guard, Seen { listed_at, waited }));
        }
        let lock = self.locker.lock(slug, RESTART_TIMEOUT, cancel).await;
        let (held, guard) = lock.map_err(|e| match e {
            ContainerError::Cancelled => self.stopped(),
            e => e.to_string(),
        })?;
        let waited = true;
        Ok((held, guard, Seen { listed_at, waited }))
    }

    fn stopped_since(&self, key: &str, listed_at: SystemTime) -> bool {
        self.stops
            .lock()
            .ok()
            .and_then(|s| s.get(key).copied())
            .is_some_and(|at| at >= listed_at)
    }

    /// False: it is not in the history.
    fn record_event(&self, slug: &str, event: &str, detail: &str) -> bool {
        let Some(ref app) = self.app else {
            return false;
        };
        let detail = app.without_hidden(detail);
        let written = app.with_store_mut(|store| record_runtime_event(store, slug, event, &detail));
        matches!(written, Ok(Ok(_)))
    }

    /// Tell how a restart of `copy` ended. One that Docker was not asked for is tried at each look,
    /// and the same refusal is told again after [`RESTART_EVERY`] only. When only the app closes,
    /// nothing is wrong with the service.
    fn record_restart(&self, slug: &str, copy: &str, which: &str, reason: &str, done: &Restarted) {
        let (event, detail) = match done {
            Ok(false) => return,
            Ok(true) => (EVENT_AUTO_RESTARTED, reason),
            Err(e) => {
                let app = self.app.as_ref();
                if app.is_some_and(|app| app.only_closing(&e.why)) {
                    return;
                }
                (EVENT_RESTART_ERROR, e.why.as_str())
            }
        };
        let mut told = self.refusals.lock().unwrap_or_else(PoisonError::into_inner);
        let now = (self.clock)();
        let refused = done.as_ref().is_err_and(|e| !e.asked);
        if refused
            && told.get(copy).is_some_and(|(at, why)| {
                why == detail && now.duration_since(*at).map_or(true, |d| d < RESTART_EVERY)
            })
        {
            return;
        }
        // One that is not in the history was told to nobody, so the next look tries again.
        let written = self.record_event(slug, event, &format!("{which}{detail}"));
        if refused && written {
            told.insert(copy.to_owned(), (now, detail.to_owned()));
        } else {
            told.remove(copy);
        }
    }

    fn build_signal_vars(&self, slug: &str) -> BTreeMap<String, String> {
        let mut vars = BTreeMap::new();
        if let Some(ref catalog) = self.catalog
            && let Some(svc) = catalog.get(slug)
            && let Some(env_arr) = svc
                .data()
                .get("docker")
                .and_then(|d| d.get("env"))
                .and_then(serde_json::Value::as_array)
        {
            for item in env_arr {
                if let Some(key) = item.get("key").and_then(serde_json::Value::as_str) {
                    let default_val = item
                        .get("default")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    vars.insert(key.to_owned(), default_val.to_owned());
                }
            }
        }
        if let Some(ref app) = self.app
            && let Ok(saved) = app.get_credentials(slug)
        {
            for (k, v) in saved {
                if !v.is_empty() {
                    vars.insert(k, v);
                }
            }
        }
        vars
    }

    /// Inspect a container by name or ID on the caller's checked session.
    async fn inspect(
        session: &EngineSession,
        name_or_id: &str,
        cancel: &CancellationToken,
    ) -> Result<InspectContainerResp, String> {
        let path = format!("/containers/{}/json", percent_encode(name_or_id));
        let resp = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("cancelled".to_owned()),
            r = session.request(Method::GET, &path, None, None, INSPECT_TIMEOUT) => {
                r.map_err(|e| e.to_string())?
            }
        };
        if !resp.status.is_success() {
            return Err(format!(
                "docker inspect {name_or_id} returned {}",
                resp.status
            ));
        }
        serde_json::from_slice(&resp.body).map_err(|e| format!("decode inspect: {e}"))
    }

    /// Inspect the container named `name` and make sure its labels say it is `copy`, made by
    /// CashPilot Desktop. A name can be reused, so what follows acts on the ID in the answer,
    /// on the same session.
    async fn inspect_copy(
        session: &EngineSession,
        name: &str,
        copy: Wanted<'_>,
        cancel: &CancellationToken,
    ) -> Result<InspectContainerResp, String> {
        let got = Self::inspect(session, name, cancel).await?;
        if !copy.is(&got) {
            return Err(format!(
                "container {name} is not the CashPilot Club Desktop container it should be"
            ));
        }
        Ok(got)
    }

    /// [`DockerEngine::settled`], until it is cancelled: the service is held meanwhile.
    async fn settled<'h>(
        &self,
        session: &EngineSession,
        held: &'h HeldSlug,
        id: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<Settled<'h>>, String> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(self.stopped()),
            r = self.engine.settled(session, held, id) => r.map_err(|e| e.to_string()),
        }
    }

    /// Restart the container of `settled`, never a name: the one whose labels were checked. `allowed`
    /// decides last, once the connection can take the request
    /// (`PinnedConnection::request_if` says what it may do).
    async fn restart_id(
        &self,
        session: &EngineSession,
        settled: Settled<'_>,
        name: &str,
        grace: u32,
        cancel: &CancellationToken,
        allowed: &(dyn Fn() -> Result<(), String> + Send + Sync),
    ) -> Result<(), RestartError> {
        let id = settled.spend().map_err(|e| e.to_string())?;
        let path = format!("/containers/{}/restart?t={grace}", percent_encode(&id));
        let limit = Duration::from_secs(u64::from(grace)) + RESTART_MARGIN;
        let mut refusal = None;
        let mut asked = false;
        let mut ask = || {
            refusal = allowed().err();
            asked = refusal.is_none();
            asked
        };
        if cancel.is_cancelled() {
            return Err(self.stopped().into());
        }
        // Docker goes on with what it was sent, so from here on its answer is waited for: the
        // service stays held as long, and the limit is short.
        let sent = session
            .request_here(Method::POST, &path, limit, &mut ask)
            .await;
        if let Some(why) = refusal {
            return Err(why.into());
        }
        // Once it was allowed, it may have reached Docker, whatever came back.
        let failed = |why| RestartError { why, asked };
        let resp = sent.map_err(|e| failed(e.to_string()))?;
        if !resp.status.is_success() {
            let why = format!("docker restart {name} returned {}", resp.status);
            return Err(failed(why));
        }
        Ok(())
    }

    /// Restart copy `instance` of `slug`; `false` when there is nothing to restart. The policy
    /// decides last, on the container as it was just read. What it allows is for that container
    /// on that connection only: when the connection closes, the restart is not sent, and
    /// a later one is decided anew.
    async fn restart_direct(
        &self,
        held: &HeldSlug,
        instance: u32,
        seen: Seen,
        cancel: &CancellationToken,
    ) -> Restarted {
        // No restart on a guess: a Docker that cannot be read has nothing to restart.
        let Ok(session) = self.engine.open_engine_session().await else {
            return Ok(false);
        };
        let session = session.without_reconnect();
        let res = match self.engine.may_start(&session) {
            Ok(()) => {
                self.restart_direct_on(&session, held, instance, seen, cancel)
                    .await
            }
            Err(e) => Err(e.to_string().into()),
        };
        session.close().await;
        res
    }

    async fn restart_direct_on(
        &self,
        session: &EngineSession,
        held: &HeldSlug,
        instance: u32,
        seen: Seen,
        cancel: &CancellationToken,
    ) -> Restarted {
        let slug = held.slug();
        let name = container_name(slug, instance);
        let copy = Wanted::Direct { slug, instance };
        let up = |c: &InspectContainerResp| copy.is(c) && c.runs_or_restarts();
        let Ok(found) = Self::inspect(session, &name, cancel).await else {
            return Ok(false);
        };
        if !up(&found) {
            return Ok(false);
        }
        // This can take minutes, so the container is read again after it.
        let labels = found.config.as_ref().and_then(|c| c.labels.clone());
        let labels = labels.unwrap_or_default();
        let net = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(self.stopped().into()),
            net = self.policy.network_for_start(slug, &name, &labels) => net?,
        };
        let now = Self::inspect(session, &found.id, cancel).await;
        if cancel.is_cancelled() {
            return Err(self.stopped().into());
        }
        let Ok(now) = now else {
            return Ok(false);
        };
        if now.id != found.id || !up(&now) {
            return Ok(false);
        }
        // One whose last deploy is not over is left to whoever settles that.
        let Some(settled) = self.settled(session, held, &now.id, cancel).await? else {
            return Ok(false);
        };
        let grace = self.stop_timeout(slug, &now);
        let networks = now.networks();
        if self.stopped_since(&copy_stop_key(slug, instance, 0), seen.listed_at)
            || seen.before(&now)
        {
            return Ok(false);
        }
        let allowed = || {
            // The filter last: it is known without a wait, and this one can wait.
            self.policy
                .direct_start_allowed(slug, None)
                .map_err(|e| e.to_string())?;
            let copy = DirectCopy {
                slug,
                networks: &networks,
            };
            net.as_ref()
                .map_or(Ok(()), |net| self.policy.still_behind(&copy, net))
        };
        self.restart_id(session, settled, &name, grace, cancel, &allowed)
            .await?;
        Ok(true)
    }

    /// Stream a Docker logs endpoint frame-by-frame on TCP or Unix sockets, applying
    /// `on_chunk` as bytes arrive (never buffering an unbounded response in memory).
    async fn stream_logs(
        &self,
        session: &EngineSession,
        path_and_query: &str,
        cancel: &CancellationToken,
        mut on_chunk: impl FnMut(&[u8]) -> bool + Send,
    ) -> Result<(), String> {
        if cancel.is_cancelled() {
            return Err("cancelled".to_owned());
        }
        if self.is_ssh() {
            return Err("LogsMatching refuses SSH Docker contexts".to_owned());
        }
        let stream = session.stream(Method::GET, path_and_query, LOGS_TIMEOUT, &mut on_chunk);
        let status = tokio::select! {
            _ = cancel.cancelled() => return Err("cancelled".to_owned()),
            result = tokio::time::timeout(LOGS_TIMEOUT, stream) => result
                .map_err(|_| "docker logs stream timeout".to_owned())?
                .map_err(|e| e.to_string())?,
        };
        if !status.is_success() {
            return Err(format!("docker logs returned {status}"));
        }
        Ok(())
    }

    /// The last `lines` lines of the service's own container, by the ID its labels were
    /// read with.
    async fn tail_logs(
        session: &EngineSession,
        slug: &str,
        lines: usize,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        let name = container_name(slug, 1);
        let copy = Wanted::Direct { slug, instance: 1 };
        let own = Self::inspect_copy(session, &name, copy, cancel).await?;
        let path = format!(
            "/containers/{}/logs?stdout=1&stderr=1&tail={}",
            percent_encode(&own.id),
            log_tail(lines)
        );
        let resp = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("cancelled".to_owned()),
            r = session.request(Method::GET, &path, None, None, LOGS_TIMEOUT) => {
                r.map_err(|e| e.to_string())?
            }
        };
        if !resp.status.is_success() {
            return Err(format!("docker logs {name} returned {}", resp.status));
        }
        Ok(demux_docker_logs(&resp.body))
    }

    async fn logs_matching_named(
        &self,
        name: &str,
        copy: Wanted<'_>,
        since: Duration,
        filter: &Regex,
        lines: usize,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".to_owned());
        }
        if self.is_ssh() {
            return Err("LogsMatching refuses SSH Docker contexts".to_owned());
        }
        let session = self
            .engine
            .open_engine_session()
            .await
            .map_err(|e| e.to_string())?;
        let id = match Self::inspect_copy(&session, name, copy, &cancel).await {
            Ok(got) => got.id,
            Err(err) => {
                session.close().await;
                return Err(err);
            }
        };
        let now = (self.clock)();
        let since_unix = now
            .checked_sub(since)
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = format!(
            "/containers/{}/logs?stdout=1&stderr=1&since={since_unix}&timestamps=1",
            percent_encode(&id)
        );

        let mut demux = StreamingDockerDemux::new();
        let mut line_filter = StreamingLineFilter::new(filter, lines);
        let streamed = self
            .stream_logs(&session, &path, &cancel, |chunk| {
                if cancel.is_cancelled() {
                    return false;
                }
                demux.push(chunk, |payload| line_filter.push_bytes(payload));
                !demux.malformed
            })
            .await;

        session.close().await;
        streamed?;
        if demux.malformed {
            return Err(format!("unreadable docker log stream of {name}"));
        }
        Ok(line_filter.finish())
    }

    /// Restart a proxied copy's earner ONLY when:
    /// 1. The tunnel container is desktop-owned, matches `(slug, proxy_id)`, and is `"running"`;
    /// 2. The earner container is desktop-owned, matches `(slug, proxy_id)`, is strictly
    ///    `"running"` (NOT `"restarting"`), and shares the tunnel's network namespace
    ///    (`container:{tunnel_id}` or `container:{tunnel_name}`);
    /// 3. The owner did not stop it since it was listed, and then
    ///    `policy.proxied_restart_allowed(slug, proxy_id)` passes (not capped, exit proven).
    ///
    /// Like a direct copy, what was decided is for that container on that connection only.
    async fn restart_proxied_if_eligible(
        &self,
        held: &HeldSlug,
        proxy_id: i64,
        seen: Seen,
        cancel: &CancellationToken,
    ) -> Restarted {
        let session = self
            .engine
            .open_engine_session()
            .await
            .map_err(|e| e.to_string())?
            .without_reconnect();
        let res = match self.engine.may_start(&session) {
            Ok(()) => {
                self.restart_proxied_on(&session, held, proxy_id, seen, cancel)
                    .await
            }
            Err(e) => Err(e.to_string().into()),
        };
        session.close().await;
        res
    }

    async fn restart_proxied_on(
        &self,
        session: &EngineSession,
        held: &HeldSlug,
        proxy_id: i64,
        seen: Seen,
        cancel: &CancellationToken,
    ) -> Restarted {
        let slug = held.slug();
        let earner_name = proxied_container_name(slug, proxy_id);
        let tunnel_name = tunnel_container_name(slug, proxy_id);
        let copy = Wanted::Tunnel { slug, proxy_id };
        let Ok(tunnel) = Self::inspect_copy(session, &tunnel_name, copy, cancel).await else {
            return Ok(false);
        };
        if !tunnel.runs() {
            return Ok(false);
        }
        let copy = Wanted::Proxied { slug, proxy_id };
        let Ok(earner) = Self::inspect_copy(session, &earner_name, copy, cancel).await else {
            return Ok(false);
        };
        let paired_with_tunnel = earner
            .host_config
            .as_ref()
            .and_then(|h| h.network_mode.strip_prefix("container:"))
            .is_some_and(|target| target == tunnel.id || target == tunnel_name);
        // Go `internal/runtime/proxied.go:1544-1565`: only restart a running earner (never restarting).
        if !earner.runs() || !paired_with_tunnel {
            return Ok(false);
        }
        let Some(settled) = self.settled(session, held, &earner.id, cancel).await? else {
            return Ok(false);
        };
        let grace = self.stop_timeout(slug, &earner);
        if self.stopped_since(&copy_stop_key(slug, 0, proxy_id), seen.listed_at)
            || seen.before(&earner)
        {
            return Ok(false);
        }
        let allowed = || self.policy.proxied_restart_allowed(slug, proxy_id);
        self.restart_id(session, settled, &earner_name, grace, cancel, &allowed)
            .await?;
        Ok(true)
    }
}

impl LogReader for DockerHealthAdapter {
    fn logs<'a>(
        &'a self,
        slug: &'a str,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("cancelled".to_owned());
            }
            let session = self
                .engine
                .open_engine_session()
                .await
                .map_err(|e| e.to_string())?;
            let res = Self::tail_logs(&session, slug, lines, &cancel).await;
            session.close().await;
            res
        })
    }
}

impl RunLogReader for DockerHealthAdapter {
    fn last_run_logs<'a>(
        &'a self,
        slug: &'a str,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("cancelled".to_owned());
            }
            let name = container_name(slug, 1);
            let session = self
                .engine
                .open_engine_session()
                .await
                .map_err(|e| e.to_string())?;
            let copy = Wanted::Direct { slug, instance: 1 };
            let parsed = match Self::inspect_copy(&session, &name, copy, &cancel).await {
                Ok(got) => got,
                Err(e) => {
                    session.close().await;
                    return Err(e);
                }
            };
            let Some(state) = parsed.state else {
                session.close().await;
                return Ok(String::new());
            };
            let Some(started) = parse_docker_time(&state.started_at) else {
                session.close().await;
                return Ok(String::new());
            };
            if parse_docker_time(&state.finished_at).is_none() {
                session.close().await;
                return Ok(String::new());
            }
            let now = (self.clock)();
            let bound_param = match state.status.to_ascii_lowercase().as_str() {
                "restarting" | "exited" | "dead" => {
                    format!("since={}", log_time(started))
                }
                "running" => {
                    if now
                        .duration_since(started)
                        .is_ok_and(|d| d >= REFUSED_RUN_PROVEN_AFTER)
                    {
                        session.close().await;
                        return Ok(String::new());
                    }
                    format!("until={}", log_time(started))
                }
                _ => {
                    session.close().await;
                    return Ok(String::new());
                }
            };

            let logs_path = format!(
                "/containers/{}/logs?stdout=1&stderr=1&tail={lines}&{bound_param}",
                percent_encode(&parsed.id)
            );
            let mut end = LogEnd::new();
            let streamed = self
                .stream_logs(&session, &logs_path, &cancel, |chunk| {
                    if cancel.is_cancelled() {
                        return false;
                    }
                    end.push(chunk)
                })
                .await;

            session.close().await;
            streamed?;
            end.finish(&name)
        })
    }
}

/// One entry of Docker's list of containers.
#[derive(Debug, Deserialize)]
struct ListedContainer {
    #[serde(rename = "Id", default)]
    id: String,
    #[serde(rename = "Names", default)]
    names: Option<Vec<String>>,
    #[serde(rename = "Labels", default)]
    labels: Option<BTreeMap<String, String>>,
    #[serde(rename = "State", default)]
    state: String,
}

impl DockerHealthAdapter {
    /// What Docker says right now about the first copy of each service (Go `RunFacts`,
    /// `internal/runtime/run_facts.go`): one list, and one look at each that is up. One that could
    /// not be read is left out, so that nobody takes that for "no restarts".
    ///
    /// Go asks for four at the same time. Here they come one after the other on the one
    /// connection; the caller has a limit for the whole.
    pub async fn run_facts(&self, cancel: &CancellationToken) -> Result<Vec<RunFacts>, String> {
        let opened = self.engine.open_engine_session().await;
        let session = opened.map_err(|e| e.to_string())?;
        let facts = self.run_facts_on(&session, cancel).await;
        session.close().await;
        facts
    }

    async fn run_facts_on(
        &self,
        session: &EngineSession,
        cancel: &CancellationToken,
    ) -> Result<Vec<RunFacts>, String> {
        let labels = [
            format!("{LABEL_MANAGED}=true"),
            format!("{LABEL_RUNTIME}={DESKTOP_RUNTIME_LABEL}"),
        ];
        let filters = serde_json::json!({ "label": labels }).to_string();
        let path = format!(
            "/containers/json?all=1&filters={}",
            percent_encode(&filters)
        );
        let listed = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("cancelled".to_owned()),
            r = session.request(Method::GET, &path, None, None, INSPECT_TIMEOUT) => r,
        };
        let listed = listed.map_err(|e| e.to_string())?;
        if !listed.status.is_success() {
            return Err(format!("docker list returned {}", listed.status));
        }
        let all: Vec<ListedContainer> =
            serde_json::from_slice(&listed.body).map_err(|e| format!("decode list: {e}"))?;
        // In the order of the list; `None` until one that is up was read.
        let mut out = Vec::new();
        let mut up = Vec::new();
        for c in all {
            let labels = c.labels.unwrap_or_default();
            let label = |key: &str| labels.get(key).map_or("", String::as_str);
            let names = c.names.unwrap_or_default();
            // The first copy only, never one that a deploy set aside: a row names that one. An
            // engine can ignore the filter, so the labels are read again.
            let first = normalize_instance(label(LABEL_INSTANCE).parse().unwrap_or(1)) == 1
                && set_aside_base(listed_name(&names), &labels).is_none();
            if c.id.is_empty()
                || !is_desktop_container(&labels)
                || is_proxied(&labels)
                || label(LABEL_SERVICE).is_empty()
                || !first
            {
                continue;
            }
            let facts = RunFacts {
                slug: label(LABEL_SERVICE).to_owned(),
                container_id: c.id,
                status: c.state,
                ..RunFacts::default()
            };
            if is_up(&facts.status) {
                up.push((out.len(), facts));
                out.push(None);
            } else {
                out.push(Some(facts));
            }
        }
        for (at, facts) in self.runs_of(session, up, cancel).await {
            out[at] = Some(facts);
        }
        if cancel.is_cancelled() {
            return Err("cancelled".to_owned());
        }
        Ok(out.into_iter().flatten().collect())
    }

    /// The runs of the containers `up`, each with its place. A few are read at the same time, so
    /// that a Docker with many of them answers within the limit of the caller. A session has one
    /// connection, so each reader but the first opens one of its own.
    async fn runs_of(
        &self,
        session: &EngineSession,
        up: Vec<(usize, RunFacts)>,
        cancel: &CancellationToken,
    ) -> Vec<(usize, RunFacts)> {
        let more = up.len().min(RUNS_AT_ONCE).saturating_sub(1);
        let (up, read) = (Mutex::new(up.into_iter()), Mutex::new(Vec::new()));
        let nothing_left = CancellationToken::new();
        let first = async {
            self.read_runs(session, &up, &read, cancel).await;
            nothing_left.cancel();
        };
        let another = |n: usize| {
            let (up, read, nothing_left) = (&up, &read, &nothing_left);
            async move {
                if n > more {
                    return;
                }
                // One that cannot be opened holds up nobody: the first reader does its part.
                let opened = tokio::select! {
                    biased;
                    () = nothing_left.cancelled() => return,
                    opened = self.engine.open_engine_session() => opened,
                };
                if let Ok(session) = opened {
                    self.read_runs(&session, up, read, cancel).await;
                    session.close().await;
                }
            }
        };
        tokio::join!(first, another(1), another(2), another(3));
        read.into_inner().unwrap_or_else(PoisonError::into_inner)
    }

    /// Read one of `up` after the other until none is left.
    async fn read_runs(
        &self,
        session: &EngineSession,
        up: &Mutex<std::vec::IntoIter<(usize, RunFacts)>>,
        read: &Mutex<Vec<(usize, RunFacts)>>,
        cancel: &CancellationToken,
    ) {
        while !cancel.is_cancelled() {
            let next = up.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((at, facts)) = next else { return };
            if let Some(facts) = self.run_of(session, facts, cancel).await {
                let mut read = read.lock().unwrap_or_else(PoisonError::into_inner);
                read.push((at, facts));
            }
        }
    }

    /// `facts` with what an inspect says about the run; `None` when it cannot be read.
    async fn run_of(
        &self,
        session: &EngineSession,
        mut facts: RunFacts,
        cancel: &CancellationToken,
    ) -> Option<RunFacts> {
        // A run that began after the time taken here is another one than the one read, so it is
        // read again. When the clock of Docker is ahead this never ends, so the third counts.
        for last in [false, false, true] {
            let at = (self.clock)();
            let got = Self::inspect(session, &facts.container_id, cancel).await;
            let got = got.ok()?;
            let count = got.restart_count;
            let state = got.state?;
            let started = parse_docker_time(&state.started_at);
            if !last && started.is_some_and(|started| started > at) {
                continue;
            }
            facts.status = state.status;
            facts.restart_count = count;
            facts.started_at = started;
            facts.finished_at = parse_docker_time(&state.finished_at);
            facts.read_at = Some(at);
            break;
        }
        Some(facts)
    }
}

impl RunWindowReader for DockerHealthAdapter {
    fn run_window_logs<'a>(
        &'a self,
        _slug: &'a str,
        container_id: &'a str,
        since: SystemTime,
        until: SystemTime,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            if container_id.is_empty() || until < since {
                return Err("no run to read".to_owned());
            }
            let opened = self.engine.open_engine_session().await;
            let session = opened.map_err(|e| e.to_string())?;
            // No `tail`: Docker takes the last lines first and looks at `until` then, so lines
            // that came later could push out the error of this run.
            let path = format!(
                "/containers/{}/logs?stdout=1&stderr=1&since={}&until={}",
                percent_encode(container_id),
                log_time(since),
                log_time(until)
            );
            let mut end = LogEnd::new();
            let streamed = self
                .stream_logs(&session, &path, &cancel, |chunk| {
                    !cancel.is_cancelled() && end.push(chunk)
                })
                .await;
            session.close().await;
            streamed?;
            let text = end.finish(container_id)?;
            Ok(last_lines(&text, lines).to_owned())
        })
    }
}

impl WindowReader for DockerHealthAdapter {
    fn logs_matching<'a>(
        &'a self,
        slug: &'a str,
        since: Duration,
        filter: &'a Regex,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let name = container_name(slug, 1);
            let copy = Wanted::Direct { slug, instance: 1 };
            self.logs_matching_named(&name, copy, since, filter, lines, cancel)
                .await
        })
    }

    fn signal_vars(&self, slug: &str) -> BTreeMap<String, String> {
        self.build_signal_vars(slug)
    }
}

impl Restarter for DockerHealthAdapter {
    fn restart_stuck<'a>(
        &'a self,
        slug: &'a str,
        listed_at: SystemTime,
        reason: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Restarted> {
        Box::pin(async move {
            let _work = self.begin()?;
            let (held, _guard, seen) = self.lock_after(slug, listed_at, &cancel).await?;
            if self.stopped_since(slug, listed_at) {
                return Ok(false);
            }
            let done = self.restart_direct(&held, 1, seen, &cancel).await;
            self.record_restart(slug, slug, "", reason, &done);
            done
        })
    }
}

impl CopyWindowReader for DockerHealthAdapter {
    fn copy_logs_matching<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        proxy_id: i64,
        since: Duration,
        filter: &'a Regex,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let (name, copy) = if proxy_id > 0 {
                (
                    proxied_container_name(slug, proxy_id),
                    Wanted::Proxied { slug, proxy_id },
                )
            } else {
                (
                    container_name(slug, instance),
                    Wanted::Direct { slug, instance },
                )
            };
            self.logs_matching_named(&name, copy, since, filter, lines, cancel)
                .await
        })
    }

    fn signal_vars(&self, slug: &str) -> BTreeMap<String, String> {
        self.build_signal_vars(slug)
    }
}

impl CopyRestarter for DockerHealthAdapter {
    fn restart_stuck_copy<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        proxy_id: i64,
        listed_at: SystemTime,
        reason: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Restarted> {
        Box::pin(async move {
            let _work = self.begin()?;
            let (held, _guard, seen) = self.lock_after(slug, listed_at, &cancel).await?;
            let key = copy_stop_key(slug, instance, proxy_id);
            if self.stopped_since(&key, listed_at) {
                return Ok(false);
            }
            let (done, which) = if proxy_id > 0 {
                (
                    self.restart_proxied_if_eligible(&held, proxy_id, seen, &cancel)
                        .await,
                    format!("copy through proxy {proxy_id}: "),
                )
            } else {
                (
                    self.restart_direct(&held, instance, seen, &cancel).await,
                    format!("copy {instance}: "),
                )
            };
            self.record_restart(slug, &key, &which, reason, &done);
            done
        })
    }
}

#[cfg(test)]
mod log_end_tests {
    use super::*;

    #[test]
    fn a_log_of_any_length_keeps_its_last_whole_lines() {
        let mut end = LogEnd::new();
        let mut most = 0;
        for i in 0..40 {
            let line = format!("{i} {}\n", "x".repeat(1 << 20));
            assert!(end.push(line.as_bytes()));
            most = most.max(end.text.capacity());
        }
        assert!(most <= 5 * MAX_LAST_RUN_LOG_BYTES, "{most}");
        let text = end.finish("a").unwrap();
        assert!(text.len() <= MAX_LAST_RUN_LOG_BYTES);
        let first: Vec<_> = text.lines().map(|l| l.split(' ').next().unwrap()).collect();
        assert_eq!(first, ["33", "34", "35", "36", "37", "38", "39"]);
    }
}
