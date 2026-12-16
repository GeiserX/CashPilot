//! LAN miner target parser, snapshot sanitizer, and periodic reader (**F27**).
//!
//! Matches Go `internal/miners/targets.go` and `app_miners.go`:
//! - Accepts comma-separated `axeos://host[:port]` (default port 80) and
//!   `cgminer://host[:port]` (default port 4028), up to 64 entries.
//! - Enforces private LAN ranges only (`10/8`, `172.16/12`, `192.168/16`, `fc00::/7`)
//!   and explicitly rejects the AWS IPv6 metadata address `fd00:ec2::254`.
//! - Never includes raw malformed entries in error messages (they may contain passwords).
//! - Tracks a monotonic revision counter so a slow read of an older list never overwrites
//!   a newer list (even when changed `A -> B -> A`).

use cashpilot_desktop_app::BoxFuture;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub const MAX_MINER_DEVICES: usize = 64;
const MAX_ENTRY_LEN: usize = 200;
pub const MINER_READ_INTERVAL: Duration = Duration::from_secs(60);
pub const MINER_READ_TIMEOUT: Duration = Duration::from_secs(3);
pub const MINER_READ_BUDGET: Duration = Duration::from_secs(10);
const MAX_MINER_REPLY_BYTES: usize = 262_144;

const IPV6_METADATA: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinerTarget {
    pub url: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MinerTargetErrorKind {
    TooMany,
    NotAllowed,
    Malformed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinerTargetError {
    pub kind: MinerTargetErrorKind,
    /// 1-based entry index for `Malformed`.
    pub index: usize,
    /// Only populated for `NotAllowed` (never for `Malformed`, which may hold credentials).
    pub entry: String,
}

impl std::fmt::Display for MinerTargetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            MinerTargetErrorKind::TooMany => {
                write!(
                    f,
                    "CASHPILOT_MINERS accepts up to {MAX_MINER_DEVICES} entries"
                )
            }
            MinerTargetErrorKind::NotAllowed => {
                let mut msg = format!("{}: address not allowed", self.entry);
                if msg.len() > MAX_ENTRY_LEN {
                    msg.truncate(MAX_ENTRY_LEN);
                }
                f.write_str(&msg)
            }
            MinerTargetErrorKind::Malformed => write!(
                f,
                "Miner entry {}: expected axeos://host[:port] or cgminer://host[:port]",
                self.index
            ),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MinerDevice {
    pub url: String,
    pub protocol: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default)]
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hashrate_ghs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_watts: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_c: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MinerSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<String>,
    #[serde(default)]
    pub devices: Vec<MinerDevice>,
    #[serde(default)]
    pub errors: Vec<String>,
}

/// Reports whether `ip` is in the private LAN ranges allowed for miners (`10/8`,
/// `172.16/12`, `192.168/16`, `fc00::/7`), excluding `fd00:ec2::254` and unmapping v4-mapped v6.
pub fn miner_addr_allowed(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        IpAddr::V4(v4) => IpAddr::V4(v4),
    };
    match ip {
        IpAddr::V4(v4) => is_rfc1918(v4),
        IpAddr::V6(v6) => {
            if v6 == IPV6_METADATA {
                return false;
            }
            (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

fn is_rfc1918(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
}

/// Parse `CASHPILOT_MINERS` into deduplicated valid targets and structured errors.
pub fn parse_target_list(raw: &str) -> (Vec<MinerTarget>, Vec<MinerTargetError>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let raw_entries: Vec<&str> = trimmed.split(',').collect();
    if raw_entries.len() > MAX_MINER_DEVICES {
        return (
            Vec::new(),
            vec![MinerTargetError {
                kind: MinerTargetErrorKind::TooMany,
                index: 0,
                entry: String::new(),
            }],
        );
    }
    let mut targets = Vec::new();
    let mut errors = Vec::new();
    for (idx, part) in raw_entries.iter().enumerate() {
        let entry = part.trim();
        if entry.is_empty() {
            continue;
        }
        match parse_single_target(entry) {
            Ok(target) => {
                if !targets.iter().any(|t: &MinerTarget| t.url == target.url) {
                    targets.push(target);
                }
            }
            Err(SingleTargetErr::NotAllowed) => {
                errors.push(MinerTargetError {
                    kind: MinerTargetErrorKind::NotAllowed,
                    index: idx + 1,
                    entry: entry.to_owned(),
                });
            }
            Err(SingleTargetErr::Malformed) => {
                errors.push(MinerTargetError {
                    kind: MinerTargetErrorKind::Malformed,
                    index: idx + 1,
                    entry: String::new(),
                });
            }
        }
    }
    (targets, errors)
}

enum SingleTargetErr {
    NotAllowed,
    Malformed,
}

fn parse_single_target(raw: &str) -> Result<MinerTarget, SingleTargetErr> {
    if raw.len() > MAX_ENTRY_LEN
        || !raw.is_ascii()
        || raw.bytes().any(|b| b <= 0x20 || b == 0x7f)
        || raw.contains('?')
        || raw.contains('#')
    {
        return Err(SingleTargetErr::Malformed);
    }
    let (scheme_raw, rest) = raw.split_once("://").ok_or(SingleTargetErr::Malformed)?;
    let protocol = scheme_raw.to_ascii_lowercase();
    let default_port = match protocol.as_str() {
        "axeos" => 80u16,
        "cgminer" => 4028u16,
        _ => return Err(SingleTargetErr::Malformed),
    };
    if rest.is_empty() || rest.contains('/') || rest.contains('@') {
        return Err(SingleTargetErr::Malformed);
    }
    let (host_raw, explicit_port) = if let Some(after_open) = rest.strip_prefix('[') {
        let (h, tail) = after_open
            .split_once(']')
            .ok_or(SingleTargetErr::Malformed)?;
        let port = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(parse_port(p)?)
        } else {
            return Err(SingleTargetErr::Malformed);
        };
        let v6: Ipv6Addr = h.parse().map_err(|_| SingleTargetErr::Malformed)?;
        if !miner_addr_allowed(IpAddr::V6(v6)) {
            return Err(SingleTargetErr::NotAllowed);
        }
        let norm = match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => v6.to_string(),
        };
        return Ok(build_target(
            &protocol,
            &norm,
            explicit_port_or(port),
            default_port,
        ));
    } else if let Some((h, p)) = rest.split_once(':') {
        (h, Some(parse_port(p)?))
    } else {
        (rest, None)
    };

    let host_lower = host_raw.to_ascii_lowercase();
    if host_lower.is_empty() {
        return Err(SingleTargetErr::Malformed);
    }
    if let Ok(ip) = host_lower.parse::<IpAddr>() {
        if !miner_addr_allowed(ip) {
            return Err(SingleTargetErr::NotAllowed);
        }
        let norm = match ip {
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => v4.to_string(),
                None => v6.to_string(),
            },
            IpAddr::V4(v4) => v4.to_string(),
        };
        return Ok(build_target(&protocol, &norm, explicit_port, default_port));
    }
    if !is_valid_dns_name(&host_lower) {
        return Err(SingleTargetErr::Malformed);
    }
    Ok(build_target(
        &protocol,
        &host_lower,
        explicit_port,
        default_port,
    ))
}

fn explicit_port_or(p: Option<u16>) -> Option<u16> {
    p
}

fn parse_port(raw: &str) -> Result<u16, SingleTargetErr> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(SingleTargetErr::Malformed);
    }
    let port: u16 = raw.parse().map_err(|_| SingleTargetErr::Malformed)?;
    if port == 0 {
        return Err(SingleTargetErr::Malformed);
    }
    Ok(port)
}

fn is_valid_dns_name(host: &str) -> bool {
    let name = host.strip_suffix('.').unwrap_or(host);
    if name.is_empty() || name.len() > 253 {
        return false;
    }
    name.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

fn build_target(
    protocol: &str,
    host: &str,
    explicit_port: Option<u16>,
    default_port: u16,
) -> MinerTarget {
    let formatted_host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let url = match explicit_port {
        Some(p) => format!("{protocol}://{formatted_host}:{p}"),
        None => format!("{protocol}://{formatted_host}"),
    };
    MinerTarget {
        url,
        protocol: protocol.to_owned(),
        host: host.to_owned(),
        port: explicit_port.unwrap_or(default_port),
    }
}

/// Sanitize a raw JSON miners snapshot from a worker heartbeat into the public schema.
pub fn sanitize_snapshot(raw: &Value) -> Option<MinerSnapshot> {
    let parsed: MinerSnapshot = serde_json::from_value(raw.clone()).ok()?;
    let devices = parsed
        .devices
        .into_iter()
        .take(MAX_MINER_DEVICES)
        .filter(|d| !d.url.trim().is_empty())
        .collect();
    let errors = parsed
        .errors
        .into_iter()
        .take(MAX_MINER_DEVICES)
        .map(|mut e| {
            if e.len() > MAX_ENTRY_LEN {
                e.truncate(MAX_ENTRY_LEN);
            }
            e
        })
        .collect();
    Some(MinerSnapshot {
        read_at: parsed.read_at,
        devices,
        errors,
    })
}

/// Build the initial snapshot for `list` before the first network read (matches Go `startList`).
pub fn start_list(list: &str, now: DateTime<Utc>) -> Option<MinerSnapshot> {
    let (targets, errs) = parse_target_list(list);
    if targets.is_empty() && errs.is_empty() {
        return None;
    }
    let error_strings: Vec<String> = errs.iter().map(ToString::to_string).collect();
    let read_at = if targets.is_empty() {
        Some(now.to_rfc3339())
    } else {
        None
    };
    Some(MinerSnapshot {
        read_at,
        devices: Vec::new(),
        errors: error_strings,
    })
}

/// Narrow probe seam for reading LAN miners (fakeable in tests).
pub trait MinerProbe: Send + Sync {
    fn read_all<'a>(
        &'a self,
        targets: &'a [MinerTarget],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, MinerSnapshot>;
}

/// Revision-tracked LAN miner reader job (F27).
pub struct MinerReader {
    state: Mutex<MinerReaderState>,
    wake: Arc<Notify>,
    probe: Arc<dyn MinerProbe>,
}

struct MinerReaderState {
    list: String,
    rev: u64,
    snap: Option<MinerSnapshot>,
}

impl MinerReader {
    pub fn new(probe: Arc<dyn MinerProbe>) -> Self {
        Self {
            state: Mutex::new(MinerReaderState {
                list: String::new(),
                rev: 0,
                snap: None,
            }),
            wake: Arc::new(Notify::new()),
            probe,
        }
    }

    pub fn snapshot(&self) -> Option<MinerSnapshot> {
        self.state.lock().unwrap().snap.clone()
    }

    /// Update the configured `CASHPILOT_MINERS` list immediately, advancing the revision so
    /// any in-flight read of an older list drops its result.
    pub fn sync_list(&self, list: &str, now: DateTime<Utc>) -> (u64, bool) {
        let mut st = self.state.lock().unwrap();
        if st.snap.is_some() && st.list == list {
            return (st.rev, false);
        }
        st.rev += 1;
        st.list = list.to_owned();
        st.snap = start_list(list, now);
        let rev = st.rev;
        drop(st);
        self.wake.notify_one();
        (rev, true)
    }

    /// Perform one read pass for `list`, storing the result only if `rev` is still current.
    pub async fn read_once(
        &self,
        list: &str,
        now: DateTime<Utc>,
        cancel: CancellationToken,
    ) -> Option<MinerSnapshot> {
        let (rev, _) = self.sync_list(list, now);
        let (targets, errs) = parse_target_list(list);
        if targets.is_empty() {
            return self.snapshot();
        }
        let mut snap = self.probe.read_all(&targets, cancel).await;
        snap.errors = errs.iter().map(ToString::to_string).collect();
        let mut st = self.state.lock().unwrap();
        if st.rev == rev {
            st.snap = Some(snap);
        }
        st.snap.clone()
    }

    /// Spawn the periodic background miner reader (every `interval`, or immediately on `wake`).
    pub fn spawn(
        self: &Arc<Self>,
        get_list: Arc<dyn Fn() -> String + Send + Sync>,
        interval: Duration,
        cancel: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        let reader = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let list = get_list();
                let _ = reader.read_once(&list, Utc::now(), cancel.clone()).await;
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(interval) => {}
                    _ = reader.wake.notified() => {}
                }
            }
        })
    }
}

/// Optional custom DNS resolver hook for [`NetworkMinerProbe`] (defaults to OS DNS).
pub type MinerResolver =
    Arc<dyn Fn(&str, u16) -> BoxFuture<'static, Result<Vec<IpAddr>, String>> + Send + Sync>;

/// Production LAN miner probe implementing Go `internal/miners/read.go`:
/// - Resolves every hostname (or parses IP literal) and verifies that **every** resolved IP
///   passes [`miner_addr_allowed`] (preventing DNS rebinding to public/metadata IPs).
/// - Connects directly to the checked IP (never re-resolving and never following redirects).
/// - Caps every AxeOS HTTP and CGMiner TCP response at 256 KiB with a 3 s per-exchange timeout.
pub struct NetworkMinerProbe {
    http: reqwest::Client,
    resolver: Option<MinerResolver>,
}

impl NetworkMinerProbe {
    pub fn new() -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(MINER_READ_TIMEOUT)
            .build()
            .map_err(|e| format!("failed to build miner HTTP client: {e}"))?;
        Ok(Self {
            http,
            resolver: None,
        })
    }

    pub fn with_resolver(mut self, resolver: MinerResolver) -> Self {
        self.resolver = Some(resolver);
        self
    }

    /// Resolve `host` and verify that EVERY returned IP is allowed by [`miner_addr_allowed`].
    pub async fn resolve_checked(&self, host: &str, port: u16) -> Result<Vec<IpAddr>, String> {
        let raw_ips: Vec<IpAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
            vec![ip]
        } else if let Some(ref custom) = self.resolver {
            tokio::time::timeout(MINER_READ_TIMEOUT, custom(host, port))
                .await
                .map_err(|_| "timed out".to_owned())??
        } else {
            let addrs =
                tokio::time::timeout(MINER_READ_TIMEOUT, tokio::net::lookup_host((host, port)))
                    .await
                    .map_err(|_| "timed out".to_owned())?
                    .map_err(|_| "unreachable".to_owned())?;
            addrs.map(|s| s.ip()).collect()
        };

        if raw_ips.is_empty() {
            return Err("unreachable".to_owned());
        }
        let mut out = Vec::new();
        for ip in raw_ips {
            let unmapped = match ip {
                IpAddr::V6(v6) => v6
                    .to_ipv4_mapped()
                    .map(IpAddr::V4)
                    .unwrap_or(IpAddr::V6(v6)),
                IpAddr::V4(v4) => IpAddr::V4(v4),
            };
            if !miner_addr_allowed(unmapped) {
                return Err("address not allowed".to_owned());
            }
            if !out.contains(&unmapped) {
                out.push(unmapped);
            }
        }
        Ok(out)
    }

    async fn read_axeos(&self, ip: IpAddr, port: u16) -> Result<MinerDevice, String> {
        let host = match ip {
            IpAddr::V4(v4) => format!("{v4}:{port}"),
            IpAddr::V6(v6) => format!("[{v6}]:{port}"),
        };
        let url = format!("http://{host}/api/system/info");
        let resp = self
            .http
            .get(&url)
            .header("Accept-Encoding", "identity")
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    "timed out".to_owned()
                } else {
                    "unreachable".to_owned()
                }
            })?;
        let status = resp.status().as_u16();
        if status == 401 {
            return Err("refused (401)".to_owned());
        }
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        let body = resp.bytes().await.map_err(|_| "unreachable".to_owned())?;
        if body.len() > MAX_MINER_REPLY_BYTES {
            return Err("too large".to_owned());
        }
        let val: Value = serde_json::from_slice(&body).map_err(|_| "invalid JSON".to_owned())?;
        Ok(parse_axeos_device(&val))
    }

    async fn read_cgminer(&self, ip: IpAddr, port: u16) -> Result<MinerDevice, String> {
        let summary = cgminer_exchange(ip, port, b"{\"command\":\"summary\"}").await?;
        let _pools = cgminer_exchange(ip, port, b"{\"command\":\"pools\"}")
            .await
            .ok();
        Ok(parse_cgminer_device(&summary))
    }

    async fn read_target(&self, target: &MinerTarget) -> (Option<IpAddr>, MinerDevice) {
        let mut dev = MinerDevice {
            url: target.url.clone(),
            protocol: target.protocol.clone(),
            ..MinerDevice::default()
        };
        let ips = match self.resolve_checked(&target.host, target.port).await {
            Ok(ips) => ips,
            Err(err) => {
                dev.error = err;
                return (None, dev);
            }
        };
        let mut last_err = "unreachable".to_owned();
        for ip in ips {
            let res = if target.protocol == "axeos" {
                self.read_axeos(ip, target.port).await
            } else {
                self.read_cgminer(ip, target.port).await
            };
            match res {
                Ok(mut parsed) => {
                    parsed.url = target.url.clone();
                    parsed.protocol = target.protocol.clone();
                    parsed.online = true;
                    return (Some(ip), parsed);
                }
                Err(err) => {
                    last_err = err;
                }
            }
        }
        dev.error = last_err;
        (None, dev)
    }
}

async fn cgminer_exchange(ip: IpAddr, port: u16, req: &[u8]) -> Result<Value, String> {
    let sock = SocketAddr::new(ip, port);
    let mut stream = tokio::time::timeout(MINER_READ_TIMEOUT, TcpStream::connect(sock))
        .await
        .map_err(|_| "timed out".to_owned())?
        .map_err(|_| "unreachable".to_owned())?;
    tokio::time::timeout(MINER_READ_TIMEOUT, stream.write_all(req))
        .await
        .map_err(|_| "timed out".to_owned())?
        .map_err(|_| "unreachable".to_owned())?;

    let mut body = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        let n = tokio::time::timeout(MINER_READ_TIMEOUT, stream.read(&mut chunk))
            .await
            .map_err(|_| "timed out".to_owned())?
            .map_err(|_| "unreachable".to_owned())?;
        if n == 0 {
            break;
        }
        if let Some(pos) = chunk[..n].iter().position(|&b| b == 0) {
            body.extend_from_slice(&chunk[..pos]);
            break;
        }
        body.extend_from_slice(&chunk[..n]);
        if body.len() > MAX_MINER_REPLY_BYTES {
            return Err("too large".to_owned());
        }
    }
    if body.len() > MAX_MINER_REPLY_BYTES {
        return Err("too large".to_owned());
    }
    serde_json::from_slice(&body).map_err(|_| "invalid JSON".to_owned())
}

fn parse_axeos_device(val: &Value) -> MinerDevice {
    MinerDevice {
        model: val
            .get("ASICModel")
            .or_else(|| val.get("hostname"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned(),
        hashrate_ghs: val.get("hashRate").and_then(|v| v.as_f64()),
        power_watts: val.get("power").and_then(|v| v.as_f64()),
        temp_c: val.get("temp").and_then(|v| v.as_f64()),
        ..MinerDevice::default()
    }
}

fn parse_cgminer_device(val: &Value) -> MinerDevice {
    let summary = val
        .get("SUMMARY")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first());
    let hashrate_ghs = summary.and_then(|s| {
        s.get("GHS 5s")
            .or_else(|| s.get("GHS av"))
            .and_then(|v| v.as_f64())
            .or_else(|| {
                s.get("MHS 5s")
                    .or_else(|| s.get("MHS av"))
                    .and_then(|v| v.as_f64())
                    .map(|mhs| mhs / 1000.0)
            })
    });
    MinerDevice {
        hashrate_ghs,
        ..MinerDevice::default()
    }
}

impl MinerProbe for NetworkMinerProbe {
    fn read_all<'a>(
        &'a self,
        targets: &'a [MinerTarget],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, MinerSnapshot> {
        Box::pin(async move {
            let mut seen: HashSet<(String, IpAddr, u16)> = HashSet::new();
            let mut devices = Vec::with_capacity(targets.len());
            for target in targets {
                if cancel.is_cancelled() {
                    break;
                }
                let (ip_opt, dev) = tokio::select! {
                    _ = cancel.cancelled() => break,
                    res = tokio::time::timeout(MINER_READ_BUDGET, self.read_target(target)) => {
                        match res {
                            Ok(pair) => pair,
                            Err(_) => (
                                None,
                                MinerDevice {
                                    url: target.url.clone(),
                                    protocol: target.protocol.clone(),
                                    error: "timed out".to_owned(),
                                    ..MinerDevice::default()
                                },
                            ),
                        }
                    }
                };
                if dev.online
                    && let Some(ip) = ip_opt
                {
                    let key = (target.protocol.clone(), ip, target.port);
                    if !seen.insert(key) {
                        continue;
                    }
                }
                devices.push(dev);
            }
            MinerSnapshot {
                read_at: Some(Utc::now().to_rfc3339()),
                devices,
                errors: Vec::new(),
            }
        })
    }
}
