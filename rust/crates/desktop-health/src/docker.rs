//! Live Docker and Catalog adapters for D10 producer health checks and automatic restarts.
//!
//! Ported line-for-line from Go:
//! - `internal/runtime/lastrun.go:16-86` (`LastRunLogs`, 8 MiB cap from `runtime.go:1107`)
//! - `internal/runtime/runtime.go:1166-1230` (`LogsMatching`, streaming `filterLines`)
//! - `internal/runtime/copies.go:229`, `internal/runtime/proxied.go:316-351,1544-1565,2026-2028`
//! - `internal/services/manager.go:816-841,1216-1256` (`startAllowed`, `SignalVars`)
//! - `internal/services/auto_restart.go:80-301` (`RestartStuck`, `RestartStuckCopy`, `restartStuckProxied`)

use crate::events::{EVENT_RESTART_ERROR, record_runtime_event};
use crate::producer::HealthSignal;
use crate::windowed::{
    CopyRestarter, CopyWindowReader, LogReader, Restarter, RunLogReader, ServiceLookup,
    WindowReader,
};
use bytes::Bytes;
use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::{BoxFuture, ContainerRuntime, DesktopApp, SlugLocker};
use cashpilot_docker_engine::{
    DockerEngine, EndpointTarget, EngineSession, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE,
    ROLE_TUNNEL, container_name, demux_docker_logs, is_desktop_container,
};
use chrono::{DateTime, Datelike};
use http::Method;
use http_body_util::{BodyExt, Empty};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

/// How long a running container must stay up before a previous run's refusal is forgotten
/// (`internal/runtime/lastrun.go:16`).
pub const REFUSED_RUN_PROVEN_AFTER: Duration = Duration::from_secs(2 * 60);

/// Maximum bytes of a single log line inspected by `filter_lines` (`internal/runtime/runtime.go:1201`).
pub const MAX_FILTER_LINE: usize = 64 << 10;

/// Maximum bytes read for a last-run refusal check (`internal/runtime/runtime.go:1107`, 8 MiB).
pub const MAX_LAST_RUN_LOG_BYTES: usize = 8 << 20;

const INSPECT_TIMEOUT: Duration = Duration::from_secs(5);
const LOGS_TIMEOUT: Duration = Duration::from_secs(30);
const RESTART_HTTP_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_STOP_TIMEOUT_SECS: u32 = 10;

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

/// Policy gate checked under the slug lock before an automatic health restart
/// (`internal/services/auto_restart.go:254-301`, `manager.go:816-841`, `routes.go:105-111`).
pub trait RestartPolicy: Send + Sync {
    /// Whether a direct (primary or numbered copy) restart of `slug` is allowed
    /// (not routed through a proxy, not held by `CASHPILOT_PROXIED_ONLY`, direct start allowed).
    fn direct_start_allowed(&self, slug: &str) -> Result<(), String>;

    /// Whether a proxied copy `(slug, proxy_id)` is allowed to restart: verifies the proxy
    /// is not over its stored traffic cap and has a proven exit IP.
    fn proxied_restart_allowed(&self, slug: &str, proxy_id: i64) -> Result<(), String>;
}

/// Default fail-closed [`RestartPolicy`] refusing automatic restarts until the live
/// service/proxy policy is wired.
#[derive(Debug, Default, Clone, Copy)]
pub struct FailClosedRestartPolicy;

impl RestartPolicy for FailClosedRestartPolicy {
    fn direct_start_allowed(&self, slug: &str) -> Result<(), String> {
        Err(format!(
            "direct restart policy not configured for {slug}; refusing automatic restart"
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
}

#[derive(Debug, Deserialize)]
struct InspectConfig {
    #[serde(rename = "Labels", default)]
    labels: Option<BTreeMap<String, String>>,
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
}

impl StreamingDockerDemux {
    fn new() -> Self {
        Self {
            header: [0u8; 8],
            header_len: 0,
            remaining_frame: 0,
            raw_mode: false,
            started: false,
        }
    }

    fn push(&mut self, mut chunk: &[u8], mut sink: impl FnMut(&[u8])) {
        while !chunk.is_empty() {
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
                } else if !self.started {
                    // Non-multiplexed TTY stream fallback.
                    self.raw_mode = true;
                    sink(&self.header);
                    self.header_len = 0;
                } else {
                    // Malformed trailing bytes after valid header: stop decoding.
                    self.header_len = 0;
                    return;
                }
            }
        }
    }
}

async fn send_streaming_get<S>(
    stream: S,
    host_header: &str,
    full_path: &str,
    cancel: &CancellationToken,
    mut on_chunk: impl FnMut(&[u8]) -> bool,
) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let io = TokioIo::new(stream);
    let (mut sender, conn) = http1::handshake(io)
        .await
        .map_err(|e| format!("http1 handshake: {e}"))?;
    let conn_task = tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = hyper::Request::builder()
        .method(Method::GET)
        .uri(full_path)
        .header("Host", host_header)
        .header("Connection", "close")
        .body(Empty::<Bytes>::new())
        .map_err(|e| format!("build request: {e}"))?;

    let mut resp = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            conn_task.abort();
            return Err("cancelled".to_owned());
        }
        r = sender.send_request(req) => r.map_err(|e| format!("send request: {e}"))?,
    };
    if !resp.status().is_success() {
        conn_task.abort();
        return Err(format!("docker logs returned {}", resp.status()));
    }
    while let Some(frame_res) = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            conn_task.abort();
            return Err("cancelled".to_owned());
        }
        f = resp.body_mut().frame() => f,
    } {
        let frame = frame_res.map_err(|e| format!("read log frame: {e}"))?;
        if let Some(data) = frame.data_ref()
            && !on_chunk(data)
        {
            break;
        }
    }
    conn_task.abort();
    Ok(())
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
    clock: Arc<dyn Fn() -> SystemTime + Send + Sync>,
    stop_timeout_secs: u32,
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
            clock: Arc::new(SystemTime::now),
            stop_timeout_secs: DEFAULT_STOP_TIMEOUT_SECS,
        }
    }

    /// Wire the service/proxy restart policy (required for automatic restarts; default is
    /// fail-closed [`FailClosedRestartPolicy`]).
    pub fn with_policy(mut self, policy: Arc<dyn RestartPolicy>) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> SystemTime + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_stop_timeout_secs(mut self, secs: u32) -> Self {
        self.stop_timeout_secs = secs;
        self
    }

    /// Record an owner-initiated stop so an in-flight windowed health check will not
    /// undo the stop (`internal/services/auto_restart.go:80-83`).
    pub fn note_owner_stop(&self, slug: &str, instance: u32, proxy_id: i64, at: SystemTime) {
        let key = copy_stop_key(slug, instance, proxy_id);
        if let Ok(mut stops) = self.stops.lock() {
            stops.insert(key, at);
        }
    }

    fn stopped_since(&self, key: &str, listed_at: SystemTime) -> bool {
        self.stops
            .lock()
            .ok()
            .and_then(|s| s.get(key).copied())
            .is_some_and(|at| at >= listed_at)
    }

    fn record_event(&self, slug: &str, event: &str, detail: &str) {
        if let Some(ref app) = self.app {
            let _ = app.with_store_mut(|store| record_runtime_event(store, slug, event, detail));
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

    async fn inspect_owned(
        session: &EngineSession,
        name: &str,
        cancel: &CancellationToken,
    ) -> Result<InspectContainerResp, String> {
        let path = format!("/containers/{}/json", percent_encode(name));
        let resp = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("cancelled".to_owned()),
            r = session.request(Method::GET, &path, None, None, INSPECT_TIMEOUT) => {
                r.map_err(|e| e.to_string())?
            }
        };
        if !resp.status.is_success() {
            return Err(format!("docker inspect {name} returned {}", resp.status));
        }
        let parsed: InspectContainerResp =
            serde_json::from_slice(&resp.body).map_err(|e| format!("decode inspect: {e}"))?;
        let labels = parsed
            .config
            .as_ref()
            .and_then(|c| c.labels.as_ref())
            .cloned()
            .unwrap_or_default();
        if !is_desktop_container(&labels) {
            return Err(format!(
                "container {name} is not managed by CashPilot Desktop"
            ));
        }
        Ok(parsed)
    }

    /// Stream a Docker logs endpoint frame-by-frame on TCP or Unix sockets, applying
    /// `on_chunk` as bytes arrive (never buffering an unbounded response in memory).
    /// Returns `Ok(true)` if handled by streaming, `Ok(false)` if the endpoint needs the
    /// session fallback (TLS/npipe), or `Err` on transport/HTTP failure.
    async fn stream_logs_if_supported(
        &self,
        api_version: &str,
        path_and_query: &str,
        cancel: &CancellationToken,
        on_chunk: impl FnMut(&[u8]) -> bool,
    ) -> Result<bool, String> {
        let ver = api_version.trim_start_matches('v');
        let versioned = if ver.is_empty() {
            path_and_query.to_owned()
        } else {
            format!("/v{ver}{path_and_query}")
        };
        match &self.engine.endpoint().target {
            EndpointTarget::Tcp {
                host,
                port,
                base_path,
                tls: None,
            } => {
                let full_path = format!("{}{}", base_path.trim_end_matches('/'), versioned);
                let host_header = format!("{host}:{port}");
                let stream = tokio::time::timeout(
                    LOGS_TIMEOUT,
                    tokio::net::TcpStream::connect((host.as_str(), *port)),
                )
                .await
                .map_err(|_| "connect timeout".to_owned())?
                .map_err(|e| format!("connect {host_header}: {e}"))?;
                tokio::time::timeout(
                    LOGS_TIMEOUT,
                    send_streaming_get(stream, &host_header, &full_path, cancel, on_chunk),
                )
                .await
                .map_err(|_| "docker logs stream timeout".to_owned())??;
                Ok(true)
            }
            #[cfg(unix)]
            EndpointTarget::Unix { path } => {
                let stream =
                    tokio::time::timeout(LOGS_TIMEOUT, tokio::net::UnixStream::connect(path))
                        .await
                        .map_err(|_| "connect timeout".to_owned())?
                        .map_err(|e| format!("connect unix {}: {e}", path.display()))?;
                tokio::time::timeout(
                    LOGS_TIMEOUT,
                    send_streaming_get(stream, "localhost", &versioned, cancel, on_chunk),
                )
                .await
                .map_err(|_| "docker logs stream timeout".to_owned())??;
                Ok(true)
            }
            EndpointTarget::Ssh { .. } => {
                Err("windowed and last-run log streaming refuses SSH Docker contexts".to_owned())
            }
            _ => Ok(false),
        }
    }

    async fn logs_matching_named(
        &self,
        name: &str,
        since: Duration,
        filter: &Regex,
        lines: usize,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".to_owned());
        }
        if matches!(self.engine.endpoint().target, EndpointTarget::Ssh { .. }) {
            return Err("LogsMatching refuses SSH Docker contexts".to_owned());
        }
        let session = self
            .engine
            .open_engine_session()
            .await
            .map_err(|e| e.to_string())?;
        let api_version = session.engine_ref().api_version.clone();
        let owned = Self::inspect_owned(&session, name, &cancel).await;
        if let Err(err) = owned {
            session.close().await;
            return Err(err);
        }
        let now = (self.clock)();
        let since_unix = now
            .checked_sub(since)
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = format!(
            "/containers/{}/logs?stdout=1&stderr=1&since={since_unix}&timestamps=1",
            percent_encode(name)
        );

        let mut demux = StreamingDockerDemux::new();
        let mut line_filter = StreamingLineFilter::new(filter, lines);
        let streamed = self
            .stream_logs_if_supported(&api_version, &path, &cancel, |chunk| {
                demux.push(chunk, |payload| line_filter.push_bytes(payload));
                true
            })
            .await;

        match streamed {
            Ok(true) => {
                session.close().await;
                Ok(line_filter.finish())
            }
            Err(e) => {
                session.close().await;
                Err(e)
            }
            Ok(false) => {
                let resp = tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        session.close().await;
                        return Err("cancelled".to_owned());
                    }
                    r = session.request(Method::GET, &path, None, None, LOGS_TIMEOUT) => {
                        match r {
                            Ok(resp) => resp,
                            Err(e) => {
                                session.close().await;
                                return Err(e.to_string());
                            }
                        }
                    }
                };
                session.close().await;
                if !resp.status.is_success() {
                    return Err(format!("docker logs {name} returned {}", resp.status));
                }
                let text = demux_docker_logs(&resp.body);
                Ok(filter_lines(&text, filter, lines))
            }
        }
    }

    /// Restart a proxied copy's earner ONLY when:
    /// 1. `policy.proxied_restart_allowed(slug, proxy_id)` passes (not capped, exit proven);
    /// 2. The tunnel container is desktop-owned, matches `(slug, proxy_id)`, and is `"running"`;
    /// 3. The earner container is desktop-owned, matches `(slug, proxy_id)`, is strictly
    ///    `"running"` (NOT `"restarting"`), and shares the tunnel's network namespace
    ///    (`container:{tunnel_id}` or `container:{tunnel_name}`).
    async fn restart_proxied_if_eligible(
        &self,
        slug: &str,
        proxy_id: i64,
        cancel: &CancellationToken,
    ) -> Result<bool, String> {
        // Policy gate first: capped or unready proxy never touches Docker restart.
        self.policy.proxied_restart_allowed(slug, proxy_id)?;

        let earner_name = proxied_container_name(slug, proxy_id);
        let tunnel_name = tunnel_container_name(slug, proxy_id);
        let proxy_str = proxy_id.to_string();

        let session = self
            .engine
            .open_engine_session()
            .await
            .map_err(|e| e.to_string())?;

        let tunnel = match Self::inspect_owned(&session, &tunnel_name, cancel).await {
            Ok(t) => t,
            Err(_) => {
                session.close().await;
                return Ok(false);
            }
        };
        let tunnel_labels = tunnel
            .config
            .as_ref()
            .and_then(|c| c.labels.as_ref())
            .cloned()
            .unwrap_or_default();
        let tunnel_running = tunnel
            .state
            .as_ref()
            .is_some_and(|s| s.status.eq_ignore_ascii_case("running"));
        let tunnel_matches = tunnel_labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL)
            && tunnel_labels.get(LABEL_SERVICE).map(String::as_str) == Some(slug)
            && tunnel_labels.get(LABEL_PROXY).map(String::as_str) == Some(proxy_str.as_str());
        if !tunnel_running || !tunnel_matches {
            session.close().await;
            return Ok(false);
        }

        let earner = match Self::inspect_owned(&session, &earner_name, cancel).await {
            Ok(e) => e,
            Err(_) => {
                session.close().await;
                return Ok(false);
            }
        };
        let earner_labels = earner
            .config
            .as_ref()
            .and_then(|c| c.labels.as_ref())
            .cloned()
            .unwrap_or_default();
        // Go `internal/runtime/proxied.go:1544-1565`: only restart a running earner (never restarting).
        let earner_running = earner
            .state
            .as_ref()
            .is_some_and(|s| s.status.eq_ignore_ascii_case("running"));
        let earner_matches = earner_labels.get(LABEL_SERVICE).map(String::as_str) == Some(slug)
            && earner_labels.get(LABEL_PROXY).map(String::as_str) == Some(proxy_str.as_str())
            && earner_labels.get(LABEL_ROLE).map(String::as_str) != Some(ROLE_TUNNEL);
        let net_mode = earner
            .host_config
            .as_ref()
            .map(|h| h.network_mode.as_str())
            .unwrap_or("");
        let paired_with_tunnel = net_mode.strip_prefix("container:").is_some_and(|target| {
            (!tunnel.id.is_empty() && target == tunnel.id) || target == tunnel_name
        });

        if !earner_running || !earner_matches || !paired_with_tunnel {
            session.close().await;
            return Ok(false);
        }

        let path = format!(
            "/containers/{}/restart?t={}",
            percent_encode(&earner_name),
            self.stop_timeout_secs
        );
        let resp = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                session.close().await;
                return Err("cancelled".to_owned());
            }
            r = session.request(Method::POST, &path, None, None, RESTART_HTTP_TIMEOUT) => {
                match r {
                    Ok(resp) => resp,
                    Err(e) => {
                        session.close().await;
                        return Err(e.to_string());
                    }
                }
            }
        };
        session.close().await;
        if !resp.status.is_success() {
            return Err(format!(
                "docker restart {earner_name} returned {}",
                resp.status
            ));
        }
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
            self.engine
                .logs(slug, 1, lines, cancel)
                .await
                .map_err(|e| e.to_string())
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
            let api_version = session.engine_ref().api_version.clone();
            let inspect_path = format!("/containers/{}/json", percent_encode(&name));
            let inspect_resp = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    session.close().await;
                    return Err("cancelled".to_owned());
                }
                r = session.request(Method::GET, &inspect_path, None, None, INSPECT_TIMEOUT) => {
                    match r {
                        Ok(resp) => resp,
                        Err(e) => {
                            session.close().await;
                            return Err(e.to_string());
                        }
                    }
                }
            };
            if !inspect_resp.status.is_success() {
                session.close().await;
                return Err(format!(
                    "docker inspect {name} returned {}",
                    inspect_resp.status
                ));
            }
            let parsed: InspectContainerResp = match serde_json::from_slice(&inspect_resp.body) {
                Ok(v) => v,
                Err(e) => {
                    session.close().await;
                    return Err(format!("decode inspect: {e}"));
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
                    format!("since={}", percent_encode(&state.started_at))
                }
                "running" => {
                    if now
                        .duration_since(started)
                        .is_ok_and(|d| d >= REFUSED_RUN_PROVEN_AFTER)
                    {
                        session.close().await;
                        return Ok(String::new());
                    }
                    format!("until={}", percent_encode(&state.started_at))
                }
                _ => {
                    session.close().await;
                    return Ok(String::new());
                }
            };

            let logs_path = format!(
                "/containers/{}/logs?stdout=1&stderr=1&tail={lines}&{bound_param}",
                percent_encode(&name)
            );
            let mut raw_buf: Vec<u8> = Vec::new();
            let streamed = self
                .stream_logs_if_supported(&api_version, &logs_path, &cancel, |chunk| {
                    let room = MAX_LAST_RUN_LOG_BYTES.saturating_sub(raw_buf.len());
                    if room == 0 {
                        return false;
                    }
                    raw_buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
                    raw_buf.len() < MAX_LAST_RUN_LOG_BYTES
                })
                .await;

            match streamed {
                Ok(true) => {
                    session.close().await;
                    Ok(demux_docker_logs(&raw_buf))
                }
                Err(e) => {
                    session.close().await;
                    Err(e)
                }
                Ok(false) => {
                    let logs_resp = tokio::select! {
                        biased;
                        () = cancel.cancelled() => {
                            session.close().await;
                            return Err("cancelled".to_owned());
                        }
                        r = session.request(Method::GET, &logs_path, None, None, LOGS_TIMEOUT) => {
                            match r {
                                Ok(resp) => resp,
                                Err(e) => {
                                    session.close().await;
                                    return Err(e.to_string());
                                }
                            }
                        }
                    };
                    session.close().await;
                    if !logs_resp.status.is_success() {
                        return Err(format!("docker logs {name} returned {}", logs_resp.status));
                    }
                    let capped =
                        &logs_resp.body[..logs_resp.body.len().min(MAX_LAST_RUN_LOG_BYTES)];
                    Ok(demux_docker_logs(capped))
                }
            }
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
            self.logs_matching_named(&name, since, filter, lines, cancel)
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
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let (held, _guard) = self.locker.try_lock(slug).map_err(|e| e.to_string())?;
            if self.stopped_since(slug, listed_at) {
                return Ok(());
            }
            if let Err(err) = self.policy.direct_start_allowed(slug) {
                self.record_event(slug, EVENT_RESTART_ERROR, &err);
                return Err(err);
            }
            let name = container_name(slug, 1);
            let session = self
                .engine
                .open_engine_session()
                .await
                .map_err(|e| e.to_string())?;
            let inspected = Self::inspect_owned(&session, &name, &cancel).await;
            session.close().await;
            let Ok(inspected) = inspected else {
                return Ok(());
            };
            let status = inspected
                .state
                .as_ref()
                .map(|s| s.status.to_ascii_lowercase())
                .unwrap_or_default();
            if status != "running" && status != "restarting" {
                return Ok(());
            }
            self.engine
                .restart(&held, slug, 1, self.stop_timeout_secs, cancel)
                .await
                .map_err(|e| e.to_string())?;
            self.record_event(slug, EVENT_AUTO_RESTARTED, reason);
            Ok(())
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
            let name = if proxy_id > 0 {
                proxied_container_name(slug, proxy_id)
            } else {
                container_name(slug, instance)
            };
            self.logs_matching_named(&name, since, filter, lines, cancel)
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
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let (held, _guard) = self.locker.try_lock(slug).map_err(|e| e.to_string())?;
            let key = copy_stop_key(slug, instance, proxy_id);
            if self.stopped_since(&key, listed_at) {
                return Ok(());
            }
            if proxy_id > 0 {
                match self
                    .restart_proxied_if_eligible(slug, proxy_id, &cancel)
                    .await
                {
                    Ok(true) => {
                        self.record_event(
                            slug,
                            EVENT_AUTO_RESTARTED,
                            &format!("proxy {proxy_id}: {reason}"),
                        );
                        Ok(())
                    }
                    Ok(false) => Ok(()),
                    Err(err) => {
                        self.record_event(
                            slug,
                            EVENT_RESTART_ERROR,
                            &format!("proxy {proxy_id}: {err}"),
                        );
                        Err(err)
                    }
                }
            } else {
                if let Err(err) = self.policy.direct_start_allowed(slug) {
                    self.record_event(
                        slug,
                        EVENT_RESTART_ERROR,
                        &format!("copy {instance}: {err}"),
                    );
                    return Err(err);
                }
                let name = container_name(slug, instance);
                let session = self
                    .engine
                    .open_engine_session()
                    .await
                    .map_err(|e| e.to_string())?;
                let inspected = Self::inspect_owned(&session, &name, &cancel).await;
                session.close().await;
                let Ok(inspected) = inspected else {
                    return Ok(());
                };
                let status = inspected
                    .state
                    .as_ref()
                    .map(|s| s.status.to_ascii_lowercase())
                    .unwrap_or_default();
                if status != "running" && status != "restarting" {
                    return Ok(());
                }
                if let Err(err) = self
                    .engine
                    .restart(&held, slug, instance, self.stop_timeout_secs, cancel)
                    .await
                {
                    let msg = err.to_string();
                    self.record_event(
                        slug,
                        EVENT_RESTART_ERROR,
                        &format!("copy {instance}: {msg}"),
                    );
                    return Err(msg);
                }
                self.record_event(
                    slug,
                    EVENT_AUTO_RESTARTED,
                    &format!("copy {instance}: {reason}"),
                );
                Ok(())
            }
        })
    }
}
