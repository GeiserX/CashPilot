//! Live Docker and Catalog adapters for D10 producer health checks and automatic restarts.
//!
//! Ported line-for-line from Go:
//! - `internal/runtime/lastrun.go:16-86` (`LastRunLogs`)
//! - `internal/runtime/runtime.go:1166-1230` (`LogsMatching`, `filterLines`)
//! - `internal/runtime/copies.go:229`, `internal/runtime/proxied.go:349-351,2026-2028`
//! - `internal/services/manager.go:1216-1256` (`SignalVars`)
//! - `internal/services/auto_restart.go:80-265` (`RestartStuck`, `RestartStuckCopy`)

use crate::events::{EVENT_RESTART_ERROR, record_runtime_event};
use crate::producer::HealthSignal;
use crate::windowed::{
    CopyRestarter, CopyWindowReader, LogReader, Restarter, RunLogReader, ServiceLookup,
    WindowReader,
};
use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::{BoxFuture, ContainerRuntime, DesktopApp, SlugLocker};
use cashpilot_docker_engine::{
    DockerEngine, EngineSession, container_name, demux_docker_logs, is_desktop_container,
};
use chrono::{DateTime, Datelike};
use http::Method;
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

/// How long a running container must stay up before a previous run's refusal is forgotten
/// (`internal/runtime/lastrun.go:16`).
pub const REFUSED_RUN_PROVEN_AFTER: Duration = Duration::from_secs(2 * 60);

/// Maximum bytes of a single log line inspected by `filter_lines` (`internal/runtime/runtime.go:1201`).
pub const MAX_FILTER_LINE: usize = 64 << 10;

/// Maximum bytes read for a last-run refusal check (`internal/runtime/lastrun.go:71`).
const MAX_LAST_RUN_LOG_BYTES: usize = 256 << 10;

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
    #[serde(rename = "Config", default)]
    config: Option<InspectConfig>,
    #[serde(rename = "State", default)]
    state: Option<InspectState>,
}

#[derive(Debug, Deserialize)]
struct InspectConfig {
    #[serde(rename = "Labels", default)]
    labels: Option<BTreeMap<String, String>>,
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
    if lines == 0 {
        return String::new();
    }
    let mut kept: Vec<String> = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let capped = if line.len() > MAX_FILTER_LINE {
            let mut end = MAX_FILTER_LINE;
            while end > 0 && !line.is_char_boundary(end) {
                end -= 1;
            }
            &line[..end]
        } else {
            line
        };
        if filter.is_match(capped) {
            kept.push(capped.to_owned());
            if kept.len() > lines {
                kept.remove(0);
            }
        }
    }
    kept.join("\n")
}

/// Live Docker adapter implementing [`LogReader`], [`RunLogReader`], [`WindowReader`],
/// [`Restarter`], [`CopyWindowReader`], and [`CopyRestarter`] (`health_producer.go:13-16`).
pub struct DockerHealthAdapter {
    engine: Arc<DockerEngine>,
    locker: Arc<SlugLocker>,
    catalog: Option<Arc<Catalog>>,
    app: Option<Arc<DesktopApp>>,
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
            stops: Mutex::new(HashMap::new()),
            clock: Arc::new(SystemTime::now),
            stop_timeout_secs: DEFAULT_STOP_TIMEOUT_SECS,
        }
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
        let session = self
            .engine
            .open_engine_session()
            .await
            .map_err(|e| e.to_string())?;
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

    async fn restart_named_if_running(
        &self,
        name: &str,
        cancel: &CancellationToken,
    ) -> Result<bool, String> {
        let session = self
            .engine
            .open_engine_session()
            .await
            .map_err(|e| e.to_string())?;
        let inspected = match Self::inspect_owned(&session, name, cancel).await {
            Ok(i) => i,
            Err(_) => {
                session.close().await;
                return Ok(false);
            }
        };
        let status = inspected
            .state
            .as_ref()
            .map(|s| s.status.to_ascii_lowercase())
            .unwrap_or_default();
        if status != "running" && status != "restarting" {
            session.close().await;
            return Ok(false);
        }
        let path = format!(
            "/containers/{}/restart?t={}",
            percent_encode(name),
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
            return Err(format!("docker restart {name} returned {}", resp.status));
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
            let capped = &logs_resp.body[..logs_resp.body.len().min(MAX_LAST_RUN_LOG_BYTES)];
            Ok(demux_docker_logs(capped))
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
                let name = proxied_container_name(slug, proxy_id);
                match self.restart_named_if_running(&name, &cancel).await {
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
