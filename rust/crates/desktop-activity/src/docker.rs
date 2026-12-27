//! Live Docker adapter implementing [`ActivityEngine`] over [`DockerEngine`] (D09).
//!
//! Ported line-for-line from Go `internal/activity/docker.go:153-373`.

use crate::probe::{
    ActivityEngine, InspectedContainer, NetworkAttachment, NetworkInfo, PROBE_KIND, PROBE_LABEL,
    PROBE_TIMEOUT, ProbeError, ProbeRef, ProbeSpec, RuntimeSpec, WORKER_LABEL, probe_config,
};
use bytes::Bytes;
use cashpilot_desktop_app::BoxFuture;
use cashpilot_docker_engine::{
    DESKTOP_RUNTIME_LABEL, DockerEngine, EngineSession, LABEL_MANAGED, LABEL_RUNTIME,
    api::pull_image,
};
use chrono::{DateTime, Datelike};
use http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

const LIST_TIMEOUT: Duration = Duration::from_secs(15);
const INSPECT_TIMEOUT: Duration = Duration::from_secs(5);
const REMOVE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the removal of a helper goes on when the round is cancelled, because the app closes or
/// gives way. The next start removes what a Docker that hangs keeps.
const REMOVE_AFTER_CANCEL: Duration = Duration::from_secs(2);
const PULL_TIMEOUT: Duration = Duration::from_secs(180);
const LOGS_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_PROBE_STDOUT: usize = 1 << 20;

/// Live [`ActivityEngine`] backed by [`DockerEngine`] (`internal/activity/docker.go:154-156`).
#[derive(Debug, Clone)]
pub struct DockerActivityEngine {
    engine: Arc<DockerEngine>,
}

impl DockerActivityEngine {
    pub fn new(engine: Arc<DockerEngine>) -> Self {
        Self { engine }
    }

    pub fn engine(&self) -> &Arc<DockerEngine> {
        &self.engine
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

#[derive(Debug, Deserialize)]
struct ContainerListSummary {
    #[serde(rename = "Id", default)]
    id: String,
    #[serde(rename = "Names", default)]
    names: Vec<String>,
    #[serde(rename = "State", default)]
    state: String,
    #[serde(rename = "Created", default)]
    created: i64,
    #[serde(rename = "Labels", default)]
    labels: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Deserialize)]
struct DockerInspectPayload {
    #[serde(rename = "Id", default)]
    id: String,
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "Config", default)]
    config: Option<DockerInspectConfig>,
    #[serde(rename = "HostConfig", default)]
    host_config: Option<DockerInspectHostConfig>,
    #[serde(rename = "NetworkSettings", default)]
    network_settings: Option<DockerInspectNetSettings>,
    #[serde(rename = "State", default)]
    state: Option<DockerInspectState>,
}

#[derive(Debug, Deserialize)]
struct DockerInspectConfig {
    #[serde(rename = "Labels", default)]
    labels: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Deserialize)]
struct DockerInspectHostConfig {
    #[serde(rename = "NetworkMode", default)]
    network_mode: String,
    #[serde(rename = "Runtime", default)]
    runtime: String,
    #[serde(rename = "Dns", default)]
    dns: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct DockerInspectNetSettings {
    #[serde(rename = "Networks", default)]
    networks: Option<BTreeMap<String, Option<DockerInspectEndpoint>>>,
}

#[derive(Debug, Deserialize)]
struct DockerInspectEndpoint {
    #[serde(rename = "NetworkID", default)]
    network_id: String,
    #[serde(rename = "Gateway", default)]
    gateway: String,
    #[serde(rename = "IPAddress", default)]
    ip_address: String,
    #[serde(rename = "IPPrefixLen", default)]
    ip_prefix_len: i32,
    #[serde(rename = "IPv6Gateway", default)]
    ipv6_gateway: String,
    #[serde(rename = "GlobalIPv6Address", default)]
    global_ipv6_address: String,
    #[serde(rename = "GlobalIPv6PrefixLen", default)]
    global_ipv6_prefix_len: i32,
}

#[derive(Debug, Deserialize)]
struct DockerInspectState {
    #[serde(rename = "FinishedAt", default)]
    finished_at: String,
}

#[derive(Debug, Deserialize)]
struct DockerInfoRuntimes {
    #[serde(rename = "Runtimes", default)]
    runtimes: Option<BTreeMap<String, DockerRuntimeEntry>>,
}

#[derive(Debug, Deserialize)]
struct DockerRuntimeEntry {
    #[serde(default)]
    path: String,
    #[serde(rename = "runtimeArgs", default)]
    runtime_args: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct DockerNetworkInspect {
    #[serde(rename = "Driver", default)]
    driver: String,
    #[serde(rename = "Containers", default)]
    containers: Option<BTreeMap<String, DockerNetworkMember>>,
}

#[derive(Debug, Deserialize)]
struct DockerNetworkMember {
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "IPv4Address", default)]
    ipv4_address: String,
    #[serde(rename = "IPv6Address", default)]
    ipv6_address: String,
}

#[derive(Debug, Deserialize)]
struct CreateContainerResp {
    #[serde(rename = "Id", default)]
    id: String,
}

#[derive(Debug, Deserialize)]
struct WaitContainerResp {
    #[serde(rename = "StatusCode", default)]
    status_code: i64,
}

fn to_inspected_container(r: DockerInspectPayload) -> InspectedContainer {
    let mut c = InspectedContainer {
        id: r.id,
        name: r.name.trim_start_matches('/').to_owned(),
        labels: BTreeMap::new(),
        network_mode: String::new(),
        runtime: String::new(),
        dns: Vec::new(),
        networks: Vec::new(),
    };
    if let Some(cfg) = r.config
        && let Some(labels) = cfg.labels
    {
        c.labels = labels;
    }
    if let Some(hc) = r.host_config {
        c.network_mode = hc.network_mode;
        c.runtime = hc.runtime;
        if let Some(dns) = hc.dns {
            c.dns = dns;
        }
    }
    if let Some(ns) = r.network_settings
        && let Some(nets) = ns.networks
    {
        for (_, maybe_net) in nets {
            let Some(n) = maybe_net else { continue };
            c.networks.push(NetworkAttachment {
                id: n.network_id,
                gateway: n.gateway,
                ip_address: n.ip_address,
                ip_prefix_len: n.ip_prefix_len,
                ipv6_gateway: n.ipv6_gateway,
                global_ipv6: n.global_ipv6_address,
                ipv6_prefix_len: n.global_ipv6_prefix_len,
            });
        }
    }
    c
}

fn parse_cidr_ip(raw: &str) -> Option<String> {
    let ip_part = raw.trim().split('/').next().unwrap_or("").trim();
    if ip_part.is_empty() {
        return None;
    }
    let ip: IpAddr = ip_part.parse().ok()?;
    let unmapped = match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    };
    Some(unmapped.to_string())
}

fn parse_finished_at(raw: &str) -> Option<SystemTime> {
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

/// Extract ONLY stdout (stream type 1) from Docker's multiplexed log stream, capped at `limit`
/// bytes (`internal/activity/docker.go:369`, `stdcopy.StdCopy(&stdout, io.Discard, ...)`).
fn demux_stdout_only(raw: &[u8], limit: usize) -> Result<Vec<u8>, ()> {
    let raw = &raw[..raw.len().min(limit)];
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= raw.len() {
        let stream_type = raw[pos];
        if !matches!(stream_type, 0..=2)
            || raw[pos + 1] != 0
            || raw[pos + 2] != 0
            || raw[pos + 3] != 0
        {
            if pos == 0 {
                // Plain (non-multiplexed / TTY) stream fallback.
                return Ok(raw.to_vec());
            }
            return Err(());
        }
        let frame_len =
            u32::from_be_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]) as usize;
        pos += 8;
        let end = pos.saturating_add(frame_len).min(raw.len());
        if stream_type == 1 {
            out.extend_from_slice(&raw[pos..end]);
        }
        pos = end;
    }
    Ok(out)
}

fn append_bounded(raw: &mut Vec<u8>, chunk: &[u8], limit: usize) -> bool {
    let room = limit.saturating_sub(raw.len());
    if room == 0 {
        return false;
    }
    raw.extend_from_slice(&chunk[..chunk.len().min(room)]);
    raw.len() < limit
}

/// `Ok(None)`: Docker has no such container. Any other failure is an error.
async fn inspect_raw_on_session(
    session: &EngineSession,
    id_or_name: &str,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<Option<DockerInspectPayload>, String> {
    let path = format!("/containers/{}/json", percent_encode(id_or_name));
    let resp = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err("cancelled".to_owned()),
        r = session.request(Method::GET, &path, None, None, timeout) => {
            r.map_err(|e| e.to_string())?
        }
    };
    if resp.status == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status.is_success() {
        return Err(format!("docker inspect returned {}", resp.status));
    }
    serde_json::from_slice(&resp.body)
        .map(Some)
        .map_err(|e| format!("decode inspect: {e}"))
}

async fn remove_on_session(
    session: &EngineSession,
    id: &str,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<(), String> {
    let path = format!("/containers/{}?force=1&v=1", percent_encode(id));
    let resp = match cancel {
        Some(c) => {
            tokio::select! {
                biased;
                () = c.cancelled() => return Err("cancelled".to_owned()),
                r = session.request(Method::DELETE, &path, None, None, timeout) => {
                    r.map_err(|e| e.to_string())?
                }
            }
        }
        None => session
            .request(Method::DELETE, &path, None, None, timeout)
            .await
            .map_err(|e| e.to_string())?,
    };
    if resp.status.is_success() || resp.status == StatusCode::NOT_FOUND {
        return Ok(());
    }
    let body = String::from_utf8_lossy(&resp.body);
    if body.to_ascii_lowercase().contains("no such container") {
        return Ok(());
    }
    Err(format!(
        "docker remove {} returned {}: {}",
        id,
        resp.status,
        body.trim()
    ))
}

/// The ID of this worker's own helper called `name`: `Ok(None)` when Docker says there is
/// none or that it belongs to someone else, `Err` when Docker did not say.
async fn owned_probe_id_on_session(
    session: &EngineSession,
    name: &str,
    worker: &str,
) -> Result<Option<String>, String> {
    let path = format!("/containers/{}/json", percent_encode(name));
    let resp = session
        .request(Method::GET, &path, None, None, INSPECT_TIMEOUT)
        .await
        .map_err(|e| e.to_string())?;
    if resp.status == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status.is_success() {
        return Err(format!("docker inspect {name} returned {}", resp.status));
    }
    let inspected: DockerInspectPayload =
        serde_json::from_slice(&resp.body).map_err(|e| format!("decode inspect: {e}"))?;
    let Some(labels) = inspected
        .config
        .as_ref()
        .and_then(|config| config.labels.as_ref())
    else {
        return Ok(None);
    };
    if labels.get(PROBE_LABEL).map(String::as_str) != Some(PROBE_KIND)
        || labels.get(WORKER_LABEL).map(String::as_str) != Some(worker)
    {
        return Ok(None);
    }
    if inspected.id.is_empty() {
        return Err(format!("docker inspect {name} returned no ID"));
    }
    Ok(Some(inspected.id))
}

impl ActivityEngine for DockerActivityEngine {
    fn earners(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<InspectedContainer>, String>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("cancelled".to_owned());
            }
            let session = self
                .engine
                .session_until(&cancel)
                .await
                .map_err(|e| e.to_string())?;
            let filters = json!({
                "label": [
                    format!("{LABEL_MANAGED}=true"),
                    format!("{LABEL_RUNTIME}={DESKTOP_RUNTIME_LABEL}"),
                ],
                "status": ["running"],
            })
            .to_string();
            let path = format!("/containers/json?filters={}", percent_encode(&filters));
            let resp = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    session.close().await;
                    return Err("cancelled".to_owned());
                }
                r = session.request(Method::GET, &path, None, None, LIST_TIMEOUT) => {
                    match r {
                        Ok(resp) => resp,
                        Err(e) => {
                            session.close().await;
                            return Err(e.to_string());
                        }
                    }
                }
            };
            if !resp.status.is_success() {
                session.close().await;
                return Err(format!("docker list earners returned {}", resp.status));
            }
            let summaries: Vec<ContainerListSummary> = match serde_json::from_slice(&resp.body) {
                Ok(v) => v,
                Err(e) => {
                    session.close().await;
                    return Err(format!("decode earners: {e}"));
                }
            };
            let mut out = Vec::with_capacity(summaries.len());
            let mut failed = None;
            for s in summaries {
                match inspect_raw_on_session(&session, &s.id, INSPECT_TIMEOUT, &cancel).await {
                    Ok(Some(raw)) => out.push(to_inspected_container(raw)),
                    // Gone since the list.
                    Ok(None) => {}
                    Err(e) => failed = Some(e),
                }
            }
            session.close().await;
            match failed {
                // Running earners that could not be read are not "no earners".
                Some(e) if out.is_empty() || cancel.is_cancelled() => Err(e),
                _ => Ok(out),
            }
        })
    }

    fn inspect<'a>(
        &'a self,
        id_or_name: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Option<InspectedContainer>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return None;
            }
            let session = self.engine.session_until(&cancel).await.ok()?;
            let raw = inspect_raw_on_session(&session, id_or_name, INSPECT_TIMEOUT, &cancel).await;
            session.close().await;
            raw.ok().flatten().map(to_inspected_container)
        })
    }

    fn runtimes(&self, cancel: CancellationToken) -> BoxFuture<'_, BTreeMap<String, RuntimeSpec>> {
        Box::pin(async move {
            let mut out = BTreeMap::new();
            if cancel.is_cancelled() {
                return out;
            }
            let Ok(session) = self.engine.session_until(&cancel).await else {
                return out;
            };
            let resp = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    session.close().await;
                    return out;
                }
                r = session.request(Method::GET, "/info", None, None, INSPECT_TIMEOUT) => r,
            };
            session.close().await;
            let Ok(resp) = resp else {
                return out;
            };
            if !resp.status.is_success() {
                return out;
            }
            if let Ok(info) = serde_json::from_slice::<DockerInfoRuntimes>(&resp.body)
                && let Some(rts) = info.runtimes
            {
                for (name, spec) in rts {
                    out.insert(
                        name,
                        RuntimeSpec {
                            path: spec.path,
                            args: spec.runtime_args.unwrap_or_default(),
                        },
                    );
                }
            }
            out
        })
    }

    fn network<'a>(
        &'a self,
        id: &'a str,
        earners: &'a BTreeSet<String>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, NetworkInfo> {
        Box::pin(async move {
            if cancel.is_cancelled() || id.is_empty() {
                return NetworkInfo::default();
            }
            let Ok(session) = self.engine.session_until(&cancel).await else {
                return NetworkInfo::default();
            };
            let path = format!("/networks/{}", percent_encode(id));
            let resp = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    session.close().await;
                    return NetworkInfo::default();
                }
                r = session.request(Method::GET, &path, None, None, INSPECT_TIMEOUT) => r,
            };
            session.close().await;
            let Ok(resp) = resp else {
                return NetworkInfo::default();
            };
            if !resp.status.is_success() {
                return NetworkInfo::default();
            }
            let Ok(net) = serde_json::from_slice::<DockerNetworkInspect>(&resp.body) else {
                return NetworkInfo::default();
            };
            let mut info = NetworkInfo {
                driver: net.driver,
                earner_ips: Vec::new(),
            };
            if let Some(containers) = net.containers {
                for (_, m) in containers {
                    if !earners.contains(&m.name) {
                        continue;
                    }
                    if let Some(ip) = parse_cidr_ip(&m.ipv4_address) {
                        info.earner_ips.push(ip);
                    }
                    if let Some(ip) = parse_cidr_ip(&m.ipv6_address) {
                        info.earner_ips.push(ip);
                    }
                }
            }
            info
        })
    }

    fn probes(&self, cancel: CancellationToken) -> BoxFuture<'_, Result<Vec<ProbeRef>, String>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("cancelled".to_owned());
            }
            let session = self
                .engine
                .session_until(&cancel)
                .await
                .map_err(|e| e.to_string())?;
            let filters = json!({
                "label": [format!("{PROBE_LABEL}={PROBE_KIND}")],
            })
            .to_string();
            let path = format!(
                "/containers/json?all=1&filters={}",
                percent_encode(&filters)
            );
            let resp = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    session.close().await;
                    return Err("cancelled".to_owned());
                }
                r = session.request(Method::GET, &path, None, None, LIST_TIMEOUT) => {
                    match r {
                        Ok(resp) => resp,
                        Err(e) => {
                            session.close().await;
                            return Err(e.to_string());
                        }
                    }
                }
            };
            if !resp.status.is_success() {
                session.close().await;
                return Err(format!("docker list probes returned {}", resp.status));
            }
            let summaries: Vec<ContainerListSummary> = match serde_json::from_slice(&resp.body) {
                Ok(v) => v,
                Err(e) => {
                    session.close().await;
                    return Err(format!("decode probes: {e}"));
                }
            };
            let mut out = Vec::with_capacity(summaries.len());
            for s in summaries {
                let name = s
                    .names
                    .first()
                    .map(|n| n.trim_start_matches('/').to_owned())
                    .unwrap_or_default();
                let state = s.state.to_ascii_lowercase();
                let mut pref = ProbeRef {
                    id: s.id.clone(),
                    name,
                    labels: s.labels.unwrap_or_default(),
                    state: state.clone(),
                    since: None,
                };
                match state.as_str() {
                    "created" => {
                        if s.created > 0 {
                            pref.since = Some(UNIX_EPOCH + Duration::from_secs(s.created as u64));
                        }
                    }
                    "exited" | "dead" => {
                        match inspect_raw_on_session(&session, &s.id, INSPECT_TIMEOUT, &cancel)
                            .await
                        {
                            Ok(Some(raw)) => {
                                pref.since =
                                    raw.state.and_then(|st| parse_finished_at(&st.finished_at));
                            }
                            // Gone since the list.
                            Ok(None) => continue,
                            // It may have ended just now, with its owner about to
                            // read its log: a later sweep looks again.
                            Err(_) => pref.since = Some(SystemTime::now()),
                        }
                    }
                    _ => {}
                }
                out.push(pref);
            }
            session.close().await;
            Ok(out)
        })
    }

    fn remove<'a>(
        &'a self,
        id: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("cancelled".to_owned());
            }
            let session = self
                .engine
                .session_until(&cancel)
                .await
                .map_err(|e| e.to_string())?;
            let res = remove_on_session(&session, id, REMOVE_TIMEOUT, Some(&cancel)).await;
            session.close().await;
            res
        })
    }

    fn ensure_image<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("cancelled".to_owned());
            }
            let session = self
                .engine
                .session_until(&cancel)
                .await
                .map_err(|e| e.to_string())?;
            let inspect_path = format!("/images/{}/json", percent_encode(image));
            let check = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    session.close().await;
                    return Err("cancelled".to_owned());
                }
                r = session.request(Method::GET, &inspect_path, None, None, INSPECT_TIMEOUT) => r,
            };
            if let Ok(resp) = check
                && resp.status.is_success()
            {
                session.close().await;
                return Ok(());
            }

            let pulled = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    session.close().await;
                    return Err("cancelled".to_owned());
                }
                r = tokio::time::timeout(PULL_TIMEOUT, pull_image(&session, image)) => r,
            };
            if !matches!(pulled, Ok(Ok(_))) {
                session.close().await;
                return Err("image_unavailable".to_owned());
            }

            let verify = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    session.close().await;
                    return Err("cancelled".to_owned());
                }
                r = session.request(Method::GET, &inspect_path, None, None, INSPECT_TIMEOUT) => r,
            };
            session.close().await;
            match verify {
                Ok(resp) if resp.status.is_success() => Ok(()),
                _ => Err("image_unavailable".to_owned()),
            }
        })
    }

    fn run_probe<'a>(
        &'a self,
        spec: &'a ProbeSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, (Vec<u8>, bool, Option<ProbeError>)> {
        Box::pin(async move {
            let Ok(cfg) = probe_config(spec) else {
                return (Vec::new(), false, Some(ProbeError::new("run_error")));
            };
            let Ok(session) = self.engine.session_until(&cancel).await else {
                return (Vec::new(), false, Some(ProbeError::new("run_error")));
            };

            // A helper of ours left from a crashed round would hold the name. Inspect
            // labels first and remove by the inspected ID, so a same-name unrelated
            // container is never touched during cancellation cleanup.
            let leftover = owned_probe_id_on_session(&session, &spec.name, &spec.worker);
            if let Some(Ok(Some(leftover_id))) = cancel.run_until_cancelled(leftover).await {
                let _ =
                    remove_on_session(&session, &leftover_id, REMOVE_TIMEOUT, Some(&cancel)).await;
            }

            let mut host_config = json!({
                "NetworkMode": cfg.network_mode,
                "CapDrop": cfg.cap_drop,
                "SecurityOpt": cfg.security_opt,
                "Privileged": cfg.privileged,
                "ReadonlyRootfs": cfg.readonly_rootfs,
                "Tmpfs": cfg.tmpfs,
                "PidsLimit": cfg.pids_limit,
                "Memory": cfg.memory_bytes,
                "LogConfig": {
                    "Type": cfg.log_driver,
                    "Config": { "max-size": cfg.log_max_size }
                }
            });
            if !cfg.cgroupns_mode.is_empty() {
                host_config["CgroupnsMode"] = json!(cfg.cgroupns_mode);
            }
            let body = json!({
                "Image": cfg.image,
                "Entrypoint": cfg.entrypoint,
                "Env": cfg.env,
                "User": cfg.user,
                "Labels": cfg.labels,
                "Healthcheck": { "Test": ["NONE"] },
                "HostConfig": host_config,
            });
            let Ok(body_bytes) = serde_json::to_vec(&body) else {
                session.close().await;
                return (Vec::new(), false, Some(ProbeError::new("run_error")));
            };

            let create_path = format!("/containers/create?name={}", percent_encode(&spec.name));
            // Always route through cleanup once create is attempted, even if cancellation
            // wins while Docker is processing the create request (Finding 7, Go `docker.go:330-345`).
            let create_attempted = !cancel.is_cancelled();
            let mut create_cancelled = false;
            // Docker answered the create with an error, so it made no container.
            let mut create_refused = false;
            let container_id = if cancel.is_cancelled() {
                create_cancelled = true;
                String::new()
            } else {
                let create_resp = tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        create_cancelled = true;
                        None
                    }
                    r = session.request(
                        Method::POST,
                        &create_path,
                        Some(Bytes::from(body_bytes)),
                        Some("application/json"),
                        LIST_TIMEOUT,
                    ) => Some(r),
                };
                match create_resp {
                    Some(Ok(resp)) if resp.status.is_success() => {
                        serde_json::from_slice::<CreateContainerResp>(&resp.body)
                            .ok()
                            .map(|c| c.id)
                            .unwrap_or_default()
                    }
                    Some(Ok(_)) => {
                        create_refused = true;
                        String::new()
                    }
                    _ => String::new(),
                }
            };

            let outcome = if create_cancelled || container_id.is_empty() {
                Err(ProbeError::new("run_error"))
            } else {
                run_created_probe(&session, &container_id, &cancel).await
            };

            // Guaranteed cleanup on every path (Go `docker.go:332-342`), bounded by a single
            // shared 15s deadline so total cleanup (including optional reconnect) never
            // exceeds `REMOVE_TIMEOUT` and fits cleanly inside `ActivityRunner`'s 30s drain.
            // After a cancel it has `REMOVE_AFTER_CANCEL`.
            let cleanup_ok = if !create_attempted {
                true
            } else {
                let removal = async {
                    let target = if container_id.is_empty() && !create_cancelled {
                        match owned_probe_id_on_session(&session, &spec.name, &spec.worker).await {
                            // Nothing was made and nothing of ours holds the name.
                            Ok(None) if create_refused => return true,
                            found => found.ok().flatten(),
                        }
                    } else if !container_id.is_empty() {
                        Some(container_id.clone())
                    } else {
                        None
                    };
                    if let Some(target) = target.as_deref()
                        && !create_cancelled
                        && remove_on_session(&session, target, REMOVE_TIMEOUT, None)
                            .await
                            .is_ok()
                    {
                        return true;
                    }
                    match self.engine.open_engine_session().await {
                        Ok(s2) => {
                            if !s2.engine_ref().same_as(session.engine_ref()) {
                                s2.close().await;
                                return false;
                            }
                            let retry_target = if container_id.is_empty() {
                                let mut found = None;
                                for attempt in 0..3 {
                                    found =
                                        owned_probe_id_on_session(&s2, &spec.name, &spec.worker)
                                            .await
                                            .ok()
                                            .flatten();
                                    if found.is_some() || attempt == 2 {
                                        break;
                                    }
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                }
                                found
                            } else {
                                Some(container_id.clone())
                            };
                            let ok = match retry_target {
                                Some(id) => remove_on_session(&s2, &id, REMOVE_TIMEOUT, None)
                                    .await
                                    .is_ok(),
                                None => false,
                            };
                            s2.close().await;
                            ok
                        }
                        Err(_) => false,
                    }
                };
                let late = async {
                    cancel.cancelled().await;
                    tokio::time::sleep(REMOVE_AFTER_CANCEL).await;
                };
                tokio::select! {
                    removed = removal => removed,
                    () = late => false,
                    () = tokio::time::sleep(REMOVE_TIMEOUT) => false,
                }
            };
            session.close().await;
            let leftover = create_attempted && !cleanup_ok;

            match outcome {
                Ok(out) => (out, leftover, None),
                Err(pe) => (Vec::new(), leftover, Some(pe)),
            }
        })
    }
}

async fn fetch_probe_logs_bounded(
    session: &EngineSession,
    id: &str,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, ProbeError> {
    let logs_path = format!("/containers/{}/logs?stdout=1&stderr=0", percent_encode(id));
    let mut raw = Vec::new();
    let mut cancelled = false;
    let mut sink = |chunk: &[u8]| {
        if cancel.is_cancelled() {
            cancelled = true;
            return false;
        }
        append_bounded(&mut raw, chunk, MAX_PROBE_STDOUT)
    };
    let stream = session.stream(Method::GET, &logs_path, LOGS_TIMEOUT, &mut sink);
    let status = tokio::select! {
        _ = cancel.cancelled() => return Err(ProbeError::new("bad_output")),
        result = tokio::time::timeout(LOGS_TIMEOUT, stream) => result
            .map_err(|_| ProbeError::new("bad_output"))?
            .map_err(|_| ProbeError::new("bad_output"))?,
    };
    if cancelled || cancel.is_cancelled() || !status.is_success() {
        return Err(ProbeError::new("bad_output"));
    }
    demux_stdout_only(&raw, MAX_PROBE_STDOUT).map_err(|()| ProbeError::new("bad_output"))
}

async fn run_created_probe(
    session: &EngineSession,
    id: &str,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, ProbeError> {
    let start_path = format!("/containers/{}/start", percent_encode(id));
    let start_resp = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(ProbeError::new("run_error")),
        r = session.request(Method::POST, &start_path, None, None, LIST_TIMEOUT) => {
            r.map_err(|_| ProbeError::new("run_error"))?
        }
    };
    if !start_resp.status.is_success() && start_resp.status != StatusCode::NOT_MODIFIED {
        return Err(ProbeError::new("run_error"));
    }

    let wait_path = format!(
        "/containers/{}/wait?condition=not-running",
        percent_encode(id)
    );
    let wait_res = tokio::time::timeout(PROBE_TIMEOUT, async {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(ProbeError::new("timeout")),
            r = session.request(Method::POST, &wait_path, None, None, PROBE_TIMEOUT) => {
                match r {
                    Ok(resp) if resp.status.is_success() => {
                        let w: WaitContainerResp = serde_json::from_slice(&resp.body)
                            .map_err(|_| ProbeError::new("wait_error"))?;
                        if w.status_code != 0 {
                            Err(ProbeError::new("exit_nonzero"))
                        } else {
                            Ok(())
                        }
                    }
                    _ => Err(ProbeError::new("wait_error")),
                }
            }
        }
    })
    .await;
    match wait_res {
        Ok(Ok(())) => {}
        Ok(Err(pe)) => return Err(pe),
        Err(_) => return Err(ProbeError::new("timeout")),
    }

    fetch_probe_logs_bounded(session, id, cancel).await
}

#[cfg(test)]
mod bounded_log_tests {
    use super::*;

    #[test]
    fn probe_log_buffer_is_capped_at_one_mib() {
        let mut raw = Vec::new();
        let chunk = vec![b'x'; MAX_PROBE_STDOUT + 1];
        assert!(!append_bounded(&mut raw, &chunk, MAX_PROBE_STDOUT));
        assert_eq!(raw.len(), MAX_PROBE_STDOUT);
    }
}
