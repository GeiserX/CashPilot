//! Sidecar container lifecycle, secret volume I/O, DNS resolution, readiness wait,
//! and container inspection helpers (`app/proxy_tunnel.py:958-1321, 1780-1986`).

use std::{
    collections::BTreeMap,
    io::Write,
    net::{IpAddr, Ipv4Addr, ToSocketAddrs},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use cashpilot_tunnel_spec::{
    INNER_DNS, LABEL_GATE, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE, LABEL_TUNNEL_FOR, ROLE_TUNNEL,
    SECRET_DIR, SHARED_SLUG, SidecarSpec, host_to_resolve, hostname_for, is_ip, redact,
    secret_files_with_ip, sidecar_create_body, tar::secret_tar,
};
use cashpilot_worker_runtime::{DockerError, MANAGED_LABEL};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use crate::{
    deploy::proxy_refusal,
    guards::{
        LABEL_VERSION, id_of, is_managed, label, labels, name_of, network_mode, py_repr, status_of,
        stop_timeout,
    },
    i18n::t,
    lan_fence,
    proxy_tunnel::{
        ProxyError, SIDECAR_STOP_SECONDS, TRIP_EXIT, gate, resolve_tunnel_image, translate_spec_err,
    },
    state::WorkerState,
};

pub const LIVE_STATES: [&str; 2] = ["running", "restarting"];

/// Inspect a container by name or ID, returning `Ok(None)` on 404 and propagating any other error.
pub async fn get_container(
    state: &WorkerState,
    name_or_id: &str,
) -> Result<Option<Value>, DockerError> {
    let res = state.docker.inspect_container(name_or_id).await;
    state.record_docker_result(&res);
    match res {
        Ok(c) => Ok(Some(c)),
        Err(DockerError::NotFound(_)) => Ok(None),
        Err(err) => Err(err),
    }
}

pub fn is_live(c: &Value) -> bool {
    LIVE_STATES.contains(&status_of(c))
}

pub fn going(c: Option<&Value>) -> bool {
    match c {
        None => true,
        Some(v) => matches!(status_of(v), "removing" | "dead"),
    }
}

pub fn is_ours(c: Option<&Value>, slug: &str, proxy_id: i64) -> bool {
    let Some(c) = c else {
        return false;
    };
    let pid = proxy_id.to_string();
    is_managed(c)
        && label(c, LABEL_SERVICE) == Some(slug)
        && label(c, LABEL_PROXY) == Some(pid.as_str())
}

pub fn is_tunnel(c: Option<&Value>, proxy_id: Option<i64>) -> bool {
    let Some(c) = c else {
        return false;
    };
    let Some(lbls) = labels(c) else {
        return false;
    };
    if !is_managed(c)
        || label(c, LABEL_ROLE) != Some(ROLE_TUNNEL)
        || lbls.contains_key(LABEL_VERSION)
    {
        return false;
    }
    let Some(pid_str) = label(c, LABEL_PROXY) else {
        return false;
    };
    match proxy_id {
        None => true,
        Some(pid) => pid_str == pid.to_string(),
    }
}

pub fn is_shared(c: Option<&Value>, proxy_id: Option<i64>) -> bool {
    is_tunnel(c, proxy_id) && c.and_then(|v| label(v, LABEL_SERVICE)) == Some(SHARED_SLUG)
}

pub fn is_tunnel_for(c: Option<&Value>, proxy_id: i64, slug: Option<&str>) -> bool {
    is_shared(c, Some(proxy_id)) && own_key(c) == slug
}

pub fn own_key(c: Option<&Value>) -> Option<&str> {
    c.and_then(|v| label(v, LABEL_TUNNEL_FOR))
        .filter(|s| !s.is_empty())
}

pub fn is_earner(c: Option<&Value>) -> bool {
    let Some(c) = c else {
        return false;
    };
    is_managed(c) && label(c, LABEL_PROXY).is_some() && label(c, LABEL_ROLE) != Some(ROLE_TUNNEL)
}

pub fn tunnel_id_of(earner: &Value) -> &str {
    network_mode(earner)
        .strip_prefix("container:")
        .unwrap_or("")
}

pub fn image_of(c: &Value) -> &str {
    c.pointer("/Config/Image")
        .and_then(Value::as_str)
        .or_else(|| c.get("Image").and_then(Value::as_str))
        .unwrap_or("")
}

pub fn started_at(c: &Value) -> &str {
    c.pointer("/State/StartedAt")
        .and_then(Value::as_str)
        .unwrap_or("")
}

pub fn exit_code_of(c: &Value) -> Option<i64> {
    c.pointer("/State/ExitCode").and_then(Value::as_i64)
}

pub fn ever_started(c: &Value) -> bool {
    let s = started_at(c);
    !s.is_empty() && !s.starts_with("0001-")
}

pub fn seconds_since(raw: &str) -> f64 {
    if raw.is_empty() {
        return 0.0;
    }
    match DateTime::parse_from_rfc3339(raw) {
        Ok(ts) => {
            let delta = Utc::now().signed_duration_since(ts.with_timezone(&Utc));
            delta.num_milliseconds() as f64 / 1000.0
        }
        Err(_) => 0.0,
    }
}

pub fn age_seconds(c: &Value) -> f64 {
    if let Some(s) = c.get("Created").and_then(Value::as_str) {
        return seconds_since(s);
    }
    if let Some(epoch) = c.get("Created").and_then(Value::as_i64) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        return (now - epoch) as f64;
    }
    0.0
}

pub fn restarts_by_itself(c: &Value) -> bool {
    let policy = c
        .pointer("/HostConfig/RestartPolicy/Name")
        .and_then(Value::as_str)
        .unwrap_or("no");
    policy != "no" && !policy.is_empty()
}

pub fn lacks_inner_dns(c: &Value) -> bool {
    if !gate::is_isolated(Some(c)) {
        return false;
    }
    let dns: Vec<&str> = c
        .pointer("/HostConfig/Dns")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    dns != [INNER_DNS]
}

pub fn replaced_before_use(c: &Value) -> bool {
    restarts_by_itself(c) || lacks_inner_dns(c)
}

pub fn why_replaced(c: &Value) -> &'static str {
    if restarts_by_itself(c) {
        "which an older worker made to restart by itself"
    } else {
        "which an older worker made without a resolver of its own"
    }
}

pub fn exited_tripped(c: Option<&Value>) -> bool {
    let Some(c) = c else {
        return false;
    };
    matches!(status_of(c), "exited" | "dead") && exit_code_of(c) == Some(TRIP_EXIT)
}

pub fn exited_killed(c: Option<&Value>) -> bool {
    let Some(c) = c else {
        return false;
    };
    let code = exit_code_of(c);
    matches!(status_of(c), "exited" | "dead")
        && !matches!(code, None | Some(0) | Some(1) | Some(TRIP_EXIT))
}

/// Whether `cp-watch` stopped this tunnel or its gate (`proxy_tunnel.tripped`).
pub async fn tripped(state: &WorkerState, tunnel: Option<&Value>) -> Result<bool, DockerError> {
    let Some(tunnel) = tunnel else {
        return Ok(false);
    };
    if exited_tripped(Some(tunnel)) {
        return Ok(true);
    }
    if gate::is_isolated(Some(tunnel)) {
        let g = gate::gate_of(state, tunnel).await?;
        return Ok(exited_tripped(g.as_ref()));
    }
    Ok(false)
}

/// List every earner (inspected so `HostConfig.NetworkMode` is authoritative) living in `tunnel`'s namespace.
pub async fn members(state: &WorkerState, tunnel: &Value) -> Result<Vec<Value>, DockerError> {
    let pid = label(tunnel, LABEL_PROXY).unwrap_or("");
    let tid = id_of(tunnel);
    let filters = json!({
        "label": [format!("{MANAGED_LABEL}=true"), format!("{LABEL_PROXY}={pid}")],
    });
    let listed = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    state.record_docker_result(&listed);
    let listed = listed?;
    let mut out = Vec::new();
    for item in listed {
        if !is_earner(Some(&item)) {
            continue;
        }
        let cid = id_of(&item);
        if cid.is_empty() {
            continue;
        }
        if let Some(full) = get_container(state, cid).await?
            && is_earner(Some(&full))
            && tunnel_id_of(&full) == tid
        {
            out.push(full);
        }
    }
    Ok(out)
}

/// Find the tunnel of an earner: the container its `NetworkMode` names, else its legacy tunnel.
pub async fn tunnel_of(
    state: &WorkerState,
    earner: Option<&Value>,
    slug: &str,
    proxy_id: i64,
) -> Result<Option<Value>, DockerError> {
    if let Some(e) = earner {
        let tid = tunnel_id_of(e);
        if !tid.is_empty()
            && let Some(found) = get_container(state, tid).await?
            && is_tunnel(Some(&found), Some(proxy_id))
        {
            return Ok(Some(found));
        }
    }
    let legacy_name = cashpilot_tunnel_spec::tunnel_name(slug, proxy_id);
    if let Some(legacy) = get_container(state, &legacy_name).await?
        && is_ours(Some(&legacy), slug, proxy_id)
        && is_tunnel(Some(&legacy), Some(proxy_id))
    {
        return Ok(Some(legacy));
    }
    Ok(None)
}

/// Resolve a proxy host to an IPv4 address on the worker (`proxy_tunnel.resolve_proxy_ip`).
pub async fn resolve_proxy_ip(state: &WorkerState, host: &str) -> Result<String, ProxyError> {
    if let Ok(v4) = host.parse::<Ipv4Addr>() {
        return Ok(v4.to_string());
    }
    if let Some(override_map) = state
        .proxied
        .resolver_override
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        && let Some(res) = override_map.get(host)
    {
        return match res {
            Ok(ip) => Ok(ip.clone()),
            Err(exc) => Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.cannot_resolve_proxy_host_worker",
                json!({"host": py_repr(host), "exc": exc}),
            ))),
        };
    }
    let host_owned = host.to_owned();
    let res = tokio::task::spawn_blocking(move || {
        let addrs = (host_owned.as_str(), 0u16).to_socket_addrs()?;
        for addr in addrs {
            if let IpAddr::V4(v4) = addr.ip() {
                return Ok(Some(v4.to_string()));
            }
        }
        Ok::<_, std::io::Error>(None)
    })
    .await
    .map_err(|e| ProxyError::tunnel(e.to_string()))?;

    match res {
        Ok(Some(ip)) => Ok(ip),
        Ok(None) => Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.proxy_host_has_no_ipv4",
            json!({"host": py_repr(host)}),
        ))),
        Err(exc) => Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.cannot_resolve_proxy_host_worker",
            json!({"host": py_repr(host), "exc": exc.to_string()}),
        ))),
    }
}

/// Build the full secret files map for `proxy`, resolving its host to IPv4 first.
pub async fn build_secret_files(
    state: &WorkerState,
    proxy: &Map<String, Value>,
    own_ip: Option<&str>,
    label: &str,
) -> Result<BTreeMap<String, String>, ProxyError> {
    let host = host_to_resolve(proxy).map_err(translate_spec_err)?;
    let resolved = match host {
        Some(h) => Some(resolve_proxy_ip(state, &h).await?),
        None => None,
    };
    secret_files_with_ip(proxy, own_ip, label, resolved.as_deref()).map_err(translate_spec_err)
}

/// Read one file from a sidecar's secret volume. `Ok(None)` only when the file does not exist.
pub async fn read_secret_file_or_raise(
    state: &WorkerState,
    container_id: &str,
    name: &str,
) -> Result<Option<String>, DockerError> {
    let path = format!("{SECRET_DIR}/{name}");
    let res = state
        .docker
        .get_archive(container_id, &path, 64 * 1024)
        .await;
    state.record_docker_result(&res);
    let archive = match res {
        Ok(bytes) => bytes,
        Err(DockerError::NotFound(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let members = crate::tar::members(&archive, false)
        .map_err(|e| DockerError::Protocol(format!("invalid tar from Docker: {}", e.0)))?;
    let Some(member) = members.first() else {
        return Ok(None);
    };
    if !member.is_file() {
        return Ok(None);
    }
    let data = crate::tar::data(&archive, member)
        .map_err(|e| DockerError::Protocol(format!("invalid tar member: {}", e.0)))?;
    let text = std::str::from_utf8(data)
        .map_err(|e| DockerError::Protocol(format!("non-UTF-8 secret file: {e}")))?;
    Ok(Some(text.trim().to_owned()))
}

pub async fn read_secret_file(
    state: &WorkerState,
    container_id: &str,
    name: &str,
) -> Option<String> {
    read_secret_file_or_raise(state, container_id, name)
        .await
        .ok()
        .flatten()
}

pub async fn put_secret_files(
    state: &WorkerState,
    container_id: &str,
    files: &BTreeMap<String, String>,
) -> Result<(), DockerError> {
    let mtime = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let tar_bytes = secret_tar(files, mtime);
    let res = state
        .docker
        .put_archive(container_id, SECRET_DIR, tar_bytes.into())
        .await;
    state.record_docker_result(&res);
    res
}

/// Re-resolve the proxy host before starting a stopped tunnel (`proxy_tunnel.refresh_proxy_ip`).
pub async fn refresh_proxy_ip(state: &WorkerState, container: &Value) -> Result<(), ProxyError> {
    let cid = id_of(container);
    let host = read_secret_file_or_raise(state, cid, "proxy_host")
        .await
        .map_err(ProxyError::Docker)?;
    let Some(host) = host.filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let fresh = resolve_proxy_ip(state, &host).await?;
    let current = read_secret_file(state, cid, "proxy_ip").await;
    if current.as_deref() != Some(fresh.as_str()) {
        let mut patch = BTreeMap::new();
        patch.insert("proxy_ip".to_owned(), fresh);
        put_secret_files(state, cid, &patch)
            .await
            .map_err(ProxyError::Docker)?;
        let _ = writeln!(
            std::io::stderr(),
            "INFO: The proxy of {} moved to a new address; the tunnel will use it",
            name_of(container)
        );
    }
    Ok(())
}

/// Network a bridge-networked tunnel/gate joins (`orchestrator.container_network("bridge")`).
pub async fn container_network_bridge(state: &WorkerState) -> Result<Option<String>, ProxyError> {
    if let Ok(explicit) = std::env::var("CASHPILOT_CONTAINER_NETWORK") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.to_owned()));
        }
    }
    lan_fence::network_for_deploy(state)
        .await
        .map_err(ProxyError::tunnel)
}

/// The owner's resolvers for a tunnel or gate on `network`, or a refusal when the list is bad.
pub(super) fn container_dns(
    state: &WorkerState,
    network: Option<&str>,
) -> Result<Option<Vec<String>>, ProxyError> {
    crate::deploy::resolve_container_dns(state, network).map_err(|err| match err {
        crate::deploy::DeployError::Network(message) => ProxyError::tunnel(message),
        other => ProxyError::tunnel(format!("{other:?}")),
    })
}

fn secret_volume_of(container: &Value) -> Option<String> {
    let mounts = container.get("Mounts")?.as_array()?;
    for m in mounts {
        if m.get("Type").and_then(Value::as_str) == Some("volume")
            && let Some(name) = m.get("Name").and_then(Value::as_str)
            && name.starts_with(crate::guards::SECRET_VOLUME_PREFIX)
        {
            return Some(name.to_owned());
        }
    }
    None
}

/// Remove a container quietly, cleaning up its secret-env volume and any isolated gate/network.
pub async fn remove_quietly(
    state: &WorkerState,
    container: &Value,
    stop_secs: u64,
    volumes: bool,
    stop: bool,
) -> Result<(), DockerError> {
    let cid = id_of(container);
    if stop {
        let _ = state.docker.stop_container(cid, Some(stop_secs)).await;
    }
    let secrets_vol = secret_volume_of(container);
    let rm_res = if volumes {
        state
            .docker
            .remove_container_and_anonymous_volumes(cid)
            .await
    } else {
        state.docker.remove_container(cid, true).await
    };
    match rm_res {
        Ok(()) | Err(DockerError::NotFound(_)) => {}
        Err(err) => return Err(err),
    }
    if let Some(vol) = secrets_vol {
        let _ = state.docker.remove_volume(&vol).await;
    }
    if let Some(tag) = label(container, LABEL_GATE) {
        gate::drop_gate(state, tag).await;
    }
    Ok(())
}

/// Remove anonymous 64-hex volumes that belonged to `container`.
pub async fn remove_anonymous_volumes(state: &WorkerState, container: &Value) {
    let Some(mounts) = container.get("Mounts").and_then(Value::as_array) else {
        return;
    };
    for m in mounts {
        if m.get("Type").and_then(Value::as_str) != Some("volume") {
            continue;
        }
        let Some(name) = m.get("Name").and_then(Value::as_str) else {
            continue;
        };
        if name.len() == 64 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            let _ = state.docker.remove_volume(name).await;
        }
    }
}

/// Read `/run/ready` from a running tunnel, optionally verifying its isolated gate is running.
pub async fn read_exit(state: &WorkerState, sidecar: &Value, check_gate: bool) -> Option<Value> {
    if status_of(sidecar) != "running" {
        return None;
    }
    if check_gate
        && gate::is_isolated(Some(sidecar))
        && !gate::gate_running(state, sidecar).await.unwrap_or(false)
    {
        return None;
    }
    let cid = id_of(sidecar);
    let cmd = ["cat".to_owned(), "/run/ready".to_owned()];
    let (code, out) = state.docker.exec_run(cid, &cmd).await.ok()?;
    if code != Some(0) || out.trim().is_empty() {
        return None;
    }
    let last_line = out.trim().lines().last()?;
    let parsed: Value = serde_json::from_str(last_line).ok()?;
    let obj = parsed.as_object()?;
    let ip = obj.get("ip").and_then(Value::as_str)?;
    if !is_ip(Some(ip)) {
        return None;
    }
    Some(parsed)
}

/// Whether a running tunnel explicitly answered that `/run/ready` is missing (`_ready_missing`).
///
/// A Docker error returns `false` (unknown, not confirmed missing), so an earner is only
/// stopped when the tunnel's current run confirms it has no `/run/ready`.
pub async fn ready_missing(state: &WorkerState, sidecar: &Value) -> bool {
    if status_of(sidecar) != "running" {
        return false;
    }
    let cid = id_of(sidecar);
    let cmd = ["cat".to_owned(), "/run/ready".to_owned()];
    match state.docker.exec_run(cid, &cmd).await {
        Ok((Some(code), _)) => code != 0,
        _ => false,
    }
}

/// Wait for `/run/ready` on `container_id` up to `timeout` (`proxy_tunnel._wait_ready`).
pub async fn wait_ready(
    state: &WorkerState,
    container_id: &str,
    timeout: Duration,
) -> Result<Value, ProxyError> {
    let deadline = Instant::now() + timeout;
    let poll = state.proxied.ready_poll_interval;
    let mut fenced = false;

    loop {
        if Instant::now() >= deadline {
            break;
        }
        let Some(c) = get_container(state, container_id)
            .await
            .map_err(ProxyError::Docker)?
        else {
            break;
        };
        let st = status_of(&c);
        if !matches!(st, "running" | "created" | "restarting") {
            break;
        }
        if st == "running" {
            if !fenced {
                fenced = true;
                lan_fence::tunnel_started(state).await;
            }
            let cmd = ["cat".to_owned(), "/run/ready".to_owned()];
            let exec_res = state.docker.exec_run(container_id, &cmd).await;
            if let Ok((Some(0), out)) = exec_res
                && let Some(last) = out.trim().lines().last()
                && let Ok(parsed) = serde_json::from_str::<Value>(last)
                && let Some(obj) = parsed.as_object()
                && let Some(ip) = obj.get("ip").and_then(Value::as_str)
                && is_ip(Some(ip))
            {
                let country = obj.get("country").and_then(Value::as_str).unwrap_or("");
                return Ok(json!({"ip": ip, "country": country}));
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        tokio::time::sleep(poll.min(remaining)).await;
    }

    let mut reason = String::new();
    if let Ok(raw) = state
        .docker
        .container_logs_text(container_id, Some(5), None, false)
        .await
    {
        let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        let chars: Vec<char> = collapsed.chars().collect();
        let start = chars.len().saturating_sub(300);
        reason = chars[start..].iter().collect();
    }
    let mut msg = t(
        "err.proxy_tunnel.tunnel_did_not_reach_internet",
        json!({"timeout": timeout.as_secs()}),
    );
    if !reason.is_empty() {
        msg.push_str(&format!(" Tunnel log: {reason}"));
    }
    Err(ProxyError::tunnel(msg))
}

/// `wait_ready`, and for an isolated tunnel verify its gate is still running after readiness.
pub async fn ready_with_gate(state: &WorkerState, container: &Value) -> Result<Value, ProxyError> {
    let cid = id_of(container);
    let timeout = state.proxied.ready_timeout;
    match wait_ready(state, cid, timeout).await {
        Ok(exit_info) => {
            if gate::is_isolated(Some(container)) {
                match gate::gate_running(state, container).await {
                    Ok(true) => Ok(exit_info),
                    Ok(false) => Err(ProxyError::tunnel(t(
                        "err.proxy_tunnel.tunnel_did_not_reach_internet",
                        json!({"timeout": timeout.as_secs()}),
                    ))),
                    Err(err) => {
                        let _ = writeln!(
                            std::io::stderr(),
                            "WARNING: Could not read the tunnel or gate of {}: {}",
                            name_of(container),
                            redact::redact(&err.to_string(), &[])
                        );
                        Err(ProxyError::tunnel(t(
                            "err.proxy_tunnel.tunnel_did_not_reach_internet",
                            json!({"timeout": timeout.as_secs()}),
                        )))
                    }
                }
            } else {
                Ok(exit_info)
            }
        }
        Err(ProxyError::Docker(err)) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read the tunnel or gate of {}: {}",
                name_of(container),
                redact::redact(&err.to_string(), &[])
            );
            Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.tunnel_did_not_reach_internet",
                json!({"timeout": timeout.as_secs()}),
            )))
        }
        Err(other) => Err(other),
    }
}

pub fn format_pull_warning(image: &str, err: &DockerError) -> String {
    format!(
        "WARNING: Could not pull {image}: {} (trying the local copy)",
        crate::deploy::redact_urls(&err.to_string())
    )
}

/// Pull an image up to `deadline` (best-effort for tunnel image; local copy used on failure).
/// Returns `true` when the caller's deadline elapsed while the shared background pull continues.
pub async fn pull_tunnel_image_best_effort(
    state: &WorkerState,
    image: &str,
    deadline: Option<Instant>,
) -> bool {
    let res = match deadline {
        Some(dl) => {
            let rem = dl.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                Err(DockerError::Timeout)
            } else {
                state.pull_image_shared(image, rem).await
            }
        }
        None => {
            let mut sd = state.shutdown_rx();
            tokio::select! {
                res = state.docker.pull_image_stream(image) => res,
                _ = sd.wait_for(|&v| v) => {
                    Err(DockerError::Connect("worker is shutting down".to_owned()))
                }
            }
        }
    };
    let timed_out = deadline.is_some() && matches!(res, Err(DockerError::Timeout));
    if let Err(err) = res {
        let _ = writeln!(std::io::stderr(), "{}", format_pull_warning(image, &err));
    }
    timed_out
}

/// Create, provision, and start a tunnel sidecar, then wait for its exit (`proxy_tunnel.start_sidecar`).
/// Cleans up on any failure and redacts all secrets from errors.
#[allow(clippy::too_many_arguments)]
pub async fn start_sidecar(
    state: &WorkerState,
    name: &str,
    slug: &str,
    proxy_id: Option<i64>,
    proxy: Option<&Map<String, Value>>,
    own_ip: Option<&str>,
    hostname: Option<&str>,
    label_override: Option<&str>,
    files_override: Option<BTreeMap<String, String>>,
    tunnel_for: Option<&str>,
    deadline: Option<Instant>,
    isolated: bool,
) -> Result<(Value, Value), ProxyError> {
    let network = container_network_bridge(state).await?;
    let mut files = match files_override {
        Some(f) => f,
        None => {
            let derived_label = match label_override {
                Some(l) => l.to_owned(),
                None => match proxy_id {
                    Some(pid) => format!("{slug}-p{pid}"),
                    None => slug.to_owned(),
                },
            };
            let empty = Map::new();
            build_secret_files(state, proxy.unwrap_or(&empty), own_ip, &derived_label).await?
        }
    };

    let mut secrets = proxy.map(redact::proxy_secret_values).unwrap_or_default();
    secrets.extend(redact::file_secrets(&files));

    let image = resolve_tunnel_image(state)?;
    let pull_timed_out = pull_tunnel_image_best_effort(state, &image, deadline).await;
    if state.is_shutting_down() {
        return Err(ProxyError::WorkerShuttingDown);
    }
    if pull_timed_out {
        let minutes = (state.deploy_deadline.as_secs() / 60).max(1);
        return Err(ProxyError::TunnelPullTimeout { image, minutes });
    }

    let host = hostname
        .map(str::to_owned)
        .unwrap_or_else(|| hostname_for(name));

    let (eff_net, eff_dns, gate_tag) = if isolated {
        let tag = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
        let net_name = gate::gate_network(state, &tag)
            .await
            .map_err(|e| e.redact_with(&secrets))?;
        files.insert("role".to_owned(), "inner".to_owned());
        (Some(net_name), Some(vec![INNER_DNS.to_owned()]), Some(tag))
    } else {
        let dns = container_dns(state, network.as_deref())?;
        (network, dns, None)
    };

    let body = sidecar_create_body(&SidecarSpec {
        image: &image,
        slug,
        proxy_id,
        network: eff_net.as_deref(),
        dns: eff_dns.as_deref(),
        hostname: &host,
        tunnel_for,
        gate_tag: gate_tag.as_deref(),
        gate_of: None,
        isolated_inner: isolated,
    });

    let cid = match state.docker.create_container(name, &body).await {
        Ok(id) => id,
        Err(err) => {
            state.record_docker_result(&Err::<(), _>(err.clone()));
            if let Some(ref tag) = gate_tag {
                gate::drop_gate(state, tag).await;
            }
            return Err(ProxyError::Docker(err).redact_with(&secrets));
        }
    };

    let container = match get_container(state, &cid).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            if let Some(ref tag) = gate_tag {
                gate::drop_gate(state, tag).await;
            }
            return Err(ProxyError::tunnel(
                "The tunnel container disappeared after creation.",
            ));
        }
        Err(err) => {
            let _ = state
                .docker
                .remove_container_and_anonymous_volumes(&cid)
                .await;
            if let Some(ref tag) = gate_tag {
                gate::drop_gate(state, tag).await;
            }
            return Err(ProxyError::Docker(err).redact_with(&secrets));
        }
    };

    let setup_res: Result<Value, ProxyError> = async {
        put_secret_files(state, &cid, &files).await.map_err(|_| {
            ProxyError::tunnel(t(
                "err.proxy_tunnel.could_not_hand_proxy_settings",
                json!({}),
            ))
        })?;
        gate::gate_up(state, &container, false, None, None).await?;
        state.docker.start_container(&cid).await.map_err(|err| {
            let d = proxy_refusal(&err).unwrap_or_else(|| err.to_string());
            ProxyError::tunnel(redact::redact(
                &format!("The tunnel could not start: {d}"),
                &secrets,
            ))
        })?;
        ready_with_gate(state, &container).await
    }
    .await;

    match setup_res {
        Ok(exit_info) => {
            let refreshed = get_container(state, &cid)
                .await
                .ok()
                .flatten()
                .unwrap_or(container);
            Ok((refreshed, exit_info))
        }
        Err(err) => {
            let _ = remove_quietly(state, &container, SIDECAR_STOP_SECONDS, true, true).await;
            Err(err.redact_with(&secrets))
        }
    }
}

/// Check if `tunnel` is in a ready run (`proxy_tunnel._ready_run`).
pub async fn ready_run(state: &WorkerState, tunnel_id: &str, check_gate: bool) -> Option<String> {
    let tunnel = get_container(state, tunnel_id).await.ok()??;
    if replaced_before_use(&tunnel) {
        return None;
    }
    if read_exit(state, &tunnel, check_gate).await.is_some() {
        Some(started_at(&tunnel).to_owned())
    } else {
        None
    }
}

pub async fn same_run(state: &WorkerState, tunnel_id: &str, run: &str) -> bool {
    match get_container(state, tunnel_id).await {
        Ok(Some(t)) => status_of(&t) == "running" && started_at(&t) == run,
        _ => false,
    }
}

/// Deferred settlement for an unanswered earner start when `wait == false`
/// (`proxy_tunnel._StartUnanswered`).
pub struct StartSettlement {
    earner_id: String,
    earner_name: String,
    tunnel_id: String,
    refreshed_tunnel: Value,
    run: String,
    isolated: bool,
    timeout: u64,
    began: Instant,
    orig_err: DockerError,
}

impl StartSettlement {
    /// Wait for the unanswered start using `deploy::await_start` (`state.start_settle_timeout`),
    /// then verify the tunnel is still on the same ready run (stopping the earner if not).
    pub async fn settle(self, state: &WorkerState) -> Result<bool, ProxyError> {
        let wait_res = crate::deploy::await_start(
            state,
            &self.earner_name,
            Some(&self.earner_id),
            self.began,
            &self.orig_err,
        )
        .await;
        let same = verify_same_run(
            state,
            &self.earner_id,
            &self.earner_name,
            &self.tunnel_id,
            &self.refreshed_tunnel,
            &self.run,
            self.isolated,
            self.timeout,
        )
        .await;
        match wait_res {
            Ok(_) => Ok(same),
            Err(crate::deploy::DeployError::Runtime { status, message }) => {
                Err(ProxyError::Tunnel { status, message })
            }
            Err(crate::deploy::DeployError::Docker(err)) => Err(ProxyError::Docker(err)),
            Err(other) => Err(ProxyError::tunnel(format!("{other:?}"))),
        }
    }
}

/// Result of `start_in_ready_run_with_wait`.
pub enum StartOutcome {
    Done(bool),
    Unanswered(Box<StartSettlement>),
}

#[allow(clippy::too_many_arguments)]
async fn verify_same_run(
    state: &WorkerState,
    earner_id: &str,
    earner_nm: &str,
    tunnel_id: &str,
    refreshed_tunnel: &Value,
    run: &str,
    isolated: bool,
    timeout: u64,
) -> bool {
    let mut ok = same_run(state, tunnel_id, run).await;
    if ok && isolated {
        ok = gate::gate_serves(state, refreshed_tunnel, true).await
            && same_run(state, tunnel_id, run).await;
    }
    if !ok {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: The tunnel of {earner_nm} restarted while it started, or its gate stopped, or could not be read; stopping it"
        );
        let _ = state.docker.stop_container(earner_id, Some(timeout)).await;
    }
    ok
}

/// Start or restart `earner` inside `tunnel`'s current ready run (`proxy_tunnel._start_in_ready_run`).
///
/// When `wait` is `false` (heartbeat recovery holding `swap_lock`), an unanswered start
/// returns `StartOutcome::Unanswered` so the caller can settle it in the background
/// while holding only `proxy_lock`.
pub async fn start_in_ready_run_with_wait(
    state: &WorkerState,
    earner: &Value,
    tunnel: &Value,
    slug: &str,
    restart: bool,
    wait: bool,
) -> Result<StartOutcome, ProxyError> {
    let timeout = stop_timeout(state, slug);
    let earner_id = id_of(earner);
    let earner_nm = name_of(earner);
    let tunnel_id = id_of(tunnel);
    let isolated = gate::is_isolated(Some(tunnel));

    let Some(refreshed_tunnel) = get_container(state, tunnel_id)
        .await
        .map_err(ProxyError::Docker)?
    else {
        return Ok(StartOutcome::Done(false));
    };
    if replaced_before_use(&refreshed_tunnel) {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: The tunnel of {earner_nm} is one {}; not starting it",
            why_replaced(&refreshed_tunnel)
        );
        return Ok(StartOutcome::Done(false));
    }
    let run = ready_run(state, tunnel_id, false).await;
    let gate_ok = !isolated || gate::gate_serves(state, &refreshed_tunnel, true).await;
    let Some(run) = run else {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: The tunnel of {earner_nm} is not ready; not starting it"
        );
        return Ok(StartOutcome::Done(false));
    };
    if !gate_ok || (isolated && !same_run(state, tunnel_id, &run).await) {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: The tunnel of {earner_nm} is not ready; not starting it"
        );
        return Ok(StartOutcome::Done(false));
    }

    let began = Instant::now();
    let op_res = if restart {
        state
            .docker
            .restart_container(earner_id, Some(timeout))
            .await
    } else {
        state.docker.start_container(earner_id).await
    };
    state.record_docker_result(&op_res);

    match op_res {
        Ok(()) => Ok(StartOutcome::Done(
            verify_same_run(
                state,
                earner_id,
                &earner_nm,
                tunnel_id,
                &refreshed_tunnel,
                &run,
                isolated,
                timeout,
            )
            .await,
        )),
        Err(err) => {
            if restart || !crate::deploy::outcome_unknown(&err) {
                let _ = verify_same_run(
                    state,
                    earner_id,
                    &earner_nm,
                    tunnel_id,
                    &refreshed_tunnel,
                    &run,
                    isolated,
                    timeout,
                )
                .await;
                return Err(ProxyError::Docker(err));
            }
            let settlement = StartSettlement {
                earner_id: earner_id.to_owned(),
                earner_name: earner_nm,
                tunnel_id: tunnel_id.to_owned(),
                refreshed_tunnel,
                run,
                isolated,
                timeout,
                began,
                orig_err: err,
            };
            if !wait {
                return Ok(StartOutcome::Unanswered(Box::new(settlement)));
            }
            Ok(StartOutcome::Done(settlement.settle(state).await?))
        }
    }
}

/// Start or restart `earner` inside `tunnel`'s current ready run (`proxy_tunnel._start_in_ready_run`).
/// Verifies the tunnel run and gate both before and after starting, stopping the earner if either changed.
pub async fn start_in_ready_run(
    state: &WorkerState,
    earner: &Value,
    tunnel: &Value,
    slug: &str,
    restart: bool,
) -> Result<bool, ProxyError> {
    match start_in_ready_run_with_wait(state, earner, tunnel, slug, restart, true).await? {
        StartOutcome::Done(ok) => Ok(ok),
        StartOutcome::Unanswered(s) => s.settle(state).await,
    }
}

pub async fn started_or_raise(
    state: &WorkerState,
    earner: &Value,
    tunnel: &Value,
    slug: &str,
    restart: bool,
) -> Result<(), ProxyError> {
    if !start_in_ready_run(state, earner, tunnel, slug, restart).await? {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.not_started_tunnel_not_ready",
            json!({"name": name_of(earner)}),
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnels_and_gates_use_the_owners_resolvers_and_refuse_a_bad_list() {
        let auth = crate::WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: "box".to_owned(),
            worker_url: String::new(),
        };
        let docker = crate::DockerClient::from_host("tcp://127.0.0.1:1").unwrap();
        let mut state = WorkerState::new(auth, docker);
        let net = Some(cashpilot_lan_fence::NETWORK_NAME);

        let own = vec!["192.0.2.53".to_owned()];
        state.container_dns = Ok(Some(own.clone()));
        assert_eq!(container_dns(&state, net).unwrap(), Some(own));
        assert_eq!(container_dns(&state, None).unwrap(), None);

        state.container_dns = Ok(None);
        assert_eq!(container_dns(&state, net).unwrap(), None);

        state.container_dns = Err(());
        assert!(container_dns(&state, net).is_err());
    }
}
