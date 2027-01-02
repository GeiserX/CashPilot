//! Outbound worker heartbeat, enrolment, key persistence, egress IP detection,
//! and URL/secret redaction (`app/worker_api.py:200-415, 420-1210`).
//!
//! Deliberately self-contained in `cashpilot-worker`: never imports `cashpilot-fleet`
//! or `desktop-fleet`.

use std::{
    fmt,
    fs::{self, OpenOptions},
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use cashpilot_config::secrets::Secret;
use cashpilot_enrollment_api::cleartext;
use cashpilot_fleet_tls::pinned::{LinkFailure, link_failure};
use cashpilot_health::HeartbeatError;
use chrono::Utc;
use regex::Regex;
use reqwest::StatusCode;
use serde_json::{Map, Value, json};

use crate::{guards, read_routes, state::WorkerState, status};

pub mod link;

use link::Route;

/// Interval between heartbeat cycles (`worker_api.py:HEARTBEAT_INTERVAL`).
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);
/// Per-heartbeat HTTP timeout (`worker_api.py:1040`).
pub const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum reply body accepted from `/api/workers/heartbeat` (1 MiB).
pub const MAX_HEARTBEAT_REPLY_BYTES: usize = 1024 * 1024;
/// Consecutive 401s before logging the targeted operator alarm (`_AUTH_FAILURE_ALARM_AFTER`).
pub const AUTH_FAILURE_ALARM_AFTER: u64 = 3;
/// Consecutive 401s while holding our own key before discarding `.worker_key` (`_AUTH_FAILURE_DISCARD_AFTER`).
pub const AUTH_FAILURE_DISCARD_AFTER: u64 = 10;
/// Consecutive missed heartbeats before `/api/health` degrades (`_HEARTBEAT_FAILURES_UNHEALTHY_AFTER`).
pub const HEARTBEAT_FAILURES_UNHEALTHY_AFTER: u64 = 12;
/// Wall-clock staleness backstop (`_HEARTBEAT_STALE_AFTER`).
pub const HEARTBEAT_STALE_AFTER: Duration =
    Duration::from_secs((HEARTBEAT_FAILURES_UNHEALTHY_AFTER + 4) * 60);

const EGRESS_ENDPOINTS: &[&str] = &[
    "https://api.ipify.org",
    "https://ifconfig.me/ip",
    "https://icanhazip.com",
];
const EGRESS_TTL: Duration = Duration::from_secs(3600);
const EGRESS_FAILURE_TTL: Duration = Duration::from_secs(300);
const EGRESS_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);
const EGRESS_PER_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const EGRESS_MAX_BYTES: usize = 128;

const DMI_PATHS: &[&str] = &[
    "/sys/class/dmi/id/sys_vendor",
    "/sys/class/dmi/id/product_name",
    "/sys/class/dmi/id/chassis_vendor",
    "/sys/class/dmi/id/chassis_asset_tag",
];

const HOSTING_VENDOR_HINTS: &[&str] = &[
    "amazon ec2",
    "digitalocean",
    "google compute engine",
    "hetzner",
    "linode",
    "openstack",
    "oraclecloud.com",
    "ovh",
    "scaleway",
    "vultr",
];

const SYSTEM_CA_BUNDLES: [&str; 4] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/cert.pem",
    "/etc/ssl/ca-bundle.pem",
];

const PRIVATE_HOSTS_TEXT: &str = concat!(
    "localhost, a LAN, link-local or Tailscale IP (10.x.x.x, 172.16-31.x.x, 192.168.x.x, ",
    "169.254.x.x, 100.64-127.x.x, or IPv6 fc00::/7 or fe80::/10), a single-label name such as ",
    "cashpilot-ui, or a name under .local, .lan, .home.arpa, .internal or .ts.net"
);

/// Mutable per-worker heartbeat bookkeeping state.
/// Custom `Debug` ensures no address, token or key ever appears in debug output.
#[derive(Default)]
pub struct HeartbeatRuntimeState {
    pub consecutive_auth_failures: u64,
    pub link_hint_logged: bool,
    pub ui_url_refusal_logged: bool,
    pub egress_cache: Option<(Option<String>, Instant)>,
    pub secure_vm_fence_file: Option<PathBuf>,
    pub secure_vm_selftest_file: Option<PathBuf>,
    pub link: Option<Arc<link::FleetLink>>,
}

impl fmt::Debug for HeartbeatRuntimeState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeartbeatRuntimeState")
            .field("consecutive_auth_failures", &self.consecutive_auth_failures)
            .field("link_hint_logged", &self.link_hint_logged)
            .field("ui_url_refusal_logged", &self.ui_url_refusal_logged)
            .field(
                "egress_cached",
                &self.egress_cache.as_ref().map(|(ip, _)| ip.is_some()),
            )
            .finish()
    }
}

/// Outcome of a single heartbeat round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeartbeatOutcome {
    /// Delivered and accepted; no new enrolment occurred.
    Ok,
    /// Delivered, accepted, and a brand-new per-worker key was persisted and adopted.
    /// The caller should immediately send a second heartbeat to confirm it.
    Enrolled,
    /// Refused before sending because `CASHPILOT_UI_URL` is plain HTTP to a public host.
    Refused,
    /// HTTP non-2xx or transport error.
    Failed,
}

// ---------------------------------------------------------------------------
// Production TLS HTTP client (explicit ring provider + webpki-roots + system CAs)
// ---------------------------------------------------------------------------

fn roots_from(
    ssl_cert_file: Option<&str>,
    ssl_cert_dir: Option<&str>,
    system_bundles: &[&str],
) -> rustls::RootCertStore {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let mut roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let mut candidates = Vec::new();
    if let Some(file) = ssl_cert_file
        && !file.trim().is_empty()
    {
        candidates.push(file.to_owned());
    }
    for path in system_bundles {
        candidates.push((*path).to_owned());
    }
    for path in candidates {
        if Path::new(&path).is_file()
            && let Ok(certs) = CertificateDer::pem_file_iter(&path)
        {
            for cert in certs.flatten() {
                let _ = roots.add(cert);
            }
            break;
        }
    }
    if let Some(dir) = ssl_cert_dir.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(entries) = fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && let Ok(certs) = CertificateDer::pem_file_iter(&path)
            {
                for cert in certs.flatten() {
                    let _ = roots.add(cert);
                }
            }
        }
    }
    roots
}

/// Embedded Mozilla root store plus `SSL_CERT_FILE`, `SSL_CERT_DIR`, and system CA bundle.
pub fn default_roots() -> rustls::RootCertStore {
    let env_file = std::env::var("SSL_CERT_FILE").ok();
    let env_dir = std::env::var("SSL_CERT_DIR").ok();
    roots_from(env_file.as_deref(), env_dir.as_deref(), &SYSTEM_CA_BUNDLES)
}

/// Build the production `reqwest::Client` with an explicit `ring` rustls
/// `ClientConfig` (never relying on an unset process-global crypto provider)
/// and the provided root store. Redirects are disabled so bearer credentials
/// cannot be forwarded to another host.
#[allow(deprecated)]
pub fn build_http_client_with_roots(
    roots: rustls::RootCertStore,
    timeout: Duration,
) -> Result<reqwest::Client, String> {
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| format!("failed to configure TLS protocol versions: {e}"))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .connect_timeout(Duration::from_secs(10).min(timeout))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("failed to build worker HTTP client: {e}"))
}

/// Build the production heartbeat HTTP client with the default root store and timeout.
pub fn build_http_client() -> Result<reqwest::Client, String> {
    build_http_client_with_roots(default_roots(), HEARTBEAT_TIMEOUT)
}

// ---------------------------------------------------------------------------
// Atomic 0600 file persistence & client_id bootstrap
// ---------------------------------------------------------------------------

/// Write a secret or identity file atomically with mode `0600` on Unix.
/// Creates the parent directory if needed, writes to a sibling temp file born
/// with mode `0600`, `sync_all()`s it, and renames it into place.
pub fn write_secret_file_atomic(path: &Path, content: &str) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("secret");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tmp_path = parent.join(format!(".{file_name}.tmp.{suffix}"));

    let write_res = (|| -> io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// True when `name` is a 12-char lowercase hex Docker container ID and we are inside a container
/// (`app/worker_api.py:_name_is_ephemeral`).
pub fn name_is_ephemeral(name: &str, in_docker: bool) -> bool {
    in_docker && name.len() == 12 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Load `<data_dir>/.worker_id` or create and persist one atomically (`0600`),
/// matching `app/worker_api.py:_load_or_create_client_id`.
pub fn load_or_create_client_id(
    data_dir: &Path,
    worker_name: &str,
    has_worker_key: bool,
    in_docker: bool,
) -> String {
    let id_file = data_dir.join(".worker_id");
    if let Ok(existing) = fs::read_to_string(&id_file) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    let cid = if has_worker_key && !name_is_ephemeral(worker_name, in_docker) {
        worker_name.to_owned()
    } else {
        let generated = uuid::Uuid::new_v4().simple().to_string();
        if has_worker_key {
            let _ = writeln!(
                io::stderr(),
                "ERROR: This worker holds a per-worker key but no persisted client_id, and its \
                 name ({worker_name}) is a container ID that changes on every recreate. Heartbeats \
                 will be REJECTED (401) under the generated id {generated}, because we authenticate \
                 with our existing key and the UI does not know that id. To recover: stop \
                 this container, write the client_id the UI lists for this worker into {}, \
                 start it again, and set CASHPILOT_WORKER_NAME so this cannot recur.",
                id_file.display()
            );
        }
        generated
    };
    if let Err(err) = write_secret_file_atomic(&id_file, &cid) {
        let _ = writeln!(
            io::stderr(),
            "WARNING: Could not persist worker client_id — using in-memory id: {err}"
        );
    }
    cid
}

// ---------------------------------------------------------------------------
// Redaction & cleartext policy
// ---------------------------------------------------------------------------

/// Strip URL credentials (`user:pass@` / `token@`) from a URL or error message
/// (`app/worker_api.py:_redact_userinfo`). Greedy up to the last `@` before `/`,
/// whitespace or quote so passwords containing `@` do not half-survive.
pub fn redact_userinfo(text: &str) -> String {
    static SCHEME_USERINFO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"([a-zA-Z][a-zA-Z0-9+.-]*://)[^/\s'"]*@"#).unwrap());
    static LEADING_USERINFO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^/\s]*@").unwrap());
    let first = SCHEME_USERINFO.replace_all(text, "$1");
    LEADING_USERINFO.replace(&first, "").into_owned()
}

/// Safe hostname of `ui_url` for logs (never userinfo, port, or path).
pub fn ui_host(ui_url: &str) -> String {
    let trimmed = ui_url.trim();
    if trimmed.is_empty() {
        return "<unparseable CASHPILOT_UI_URL>".to_owned();
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    };
    let host = cleartext::host_of(&candidate);
    if host == "(unparseable)" || host.is_empty() {
        "<unparseable CASHPILOT_UI_URL>".to_owned()
    } else {
        host
    }
}

/// Why this worker must not send its key to `ui_url`, or `None` when allowed
/// (`app/worker_api.py:_ui_url_refusal`).
pub fn ui_url_refusal(ui_url: &str, name_host: bool) -> Option<String> {
    if ui_url.trim().is_empty() || cleartext::bearer_allowed(ui_url) {
        return None;
    }
    let target = if name_host {
        format!("to {}", cleartext::host_of(ui_url))
    } else {
        "to a host".to_owned()
    };
    Some(format!(
        "CASHPILOT_UI_URL is plain http:// {target}, which is not a private address, \
         so this worker sends the UI nothing: its key would cross the internet unencrypted. \
         Set CASHPILOT_UI_URL to an https:// address, or to an http:// address on your own network: \
         {PRIVATE_HOSTS_TEXT}. Then recreate this container."
    ))
}

// ---------------------------------------------------------------------------
// Egress IP, network type, disk, GPU, Secure VM helpers
// ---------------------------------------------------------------------------

/// Return `value` only if it is a usable public egress address (`app/egress.py:public_ip`).
pub fn public_ip(value: &str) -> Option<String> {
    let text = value.trim();
    if text.is_empty() {
        return None;
    }
    let addr: IpAddr = text.parse().ok()?;
    let unwrapped = unwrap_v4(addr);
    if is_non_public(unwrapped) {
        return None;
    }
    Some(unwrapped.to_string())
}

fn unwrap_v4(addr: IpAddr) -> IpAddr {
    match addr {
        IpAddr::V4(_) => addr,
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return IpAddr::V4(v4);
            }
            let bits = u128::from(v6);
            if (bits >> 32) == 0 && bits > 1 {
                return IpAddr::V4(Ipv4Addr::from((bits & 0xFFFF_FFFF) as u32));
            }
            IpAddr::V6(v6)
        }
    }
}

fn is_non_public(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.is_documentation()
                || o[0] == 0
                || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT / Tailscale 100.64.0.0/10
                || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // 198.18.0.0/15 benchmarking
                || o[0] >= 240 // 240.0.0.0/4 reserved
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00 // fc00::/7 ULA
                || (s[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (s[0] & 0xffc0) == 0xfec0 // fec0::/10 deprecated site-local
                || (s[0] == 0x2001 && s[1] == 0x0db8) // 2001:db8::/32 documentation
                || s[0] == 0x2002 // 2002::/16 6to4
                || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0) // 64:ff9b::/96 NAT64
                || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001) // 64:ff9b:1::/48 local NAT64
                || is_v6_reserved_prefix(v6)
        }
    }
}

fn is_v6_reserved_prefix(v6: Ipv6Addr) -> bool {
    let s = v6.segments();
    // 0100::/64 discard-only
    s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0
}

pub fn normalise_network_type(raw: Option<&str>) -> &'static str {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("residential") => "residential",
        Some("hosting") => "hosting",
        _ => "unknown",
    }
}

pub fn classify_vendor(vendor: &str) -> &'static str {
    let lower = vendor.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return "unknown";
    }
    if HOSTING_VENDOR_HINTS.iter().any(|hint| lower.contains(hint)) {
        "hosting"
    } else {
        "unknown"
    }
}

pub fn detect_network_type(declared_env: Option<&str>) -> &'static str {
    network_type_from(declared_env, DMI_PATHS)
}

fn network_type_from(declared_env: Option<&str>, dmi_paths: &[impl AsRef<Path>]) -> &'static str {
    let declared = normalise_network_type(declared_env);
    if declared != "unknown" {
        return declared;
    }
    for path in dmi_paths {
        if let Ok(vendor) = fs::read_to_string(path) {
            let detected = classify_vendor(&vendor);
            if detected != "unknown" {
                return detected;
            }
        }
    }
    "unknown"
}

async fn read_capped_body(resp: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut resp = resp;
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("response stream error: {}", redact_userinfo(&e.to_string())))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("response body exceeded {max_bytes} bytes"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn fetch_egress_ip(client: &reqwest::Client, url: &str) -> Option<String> {
    let resp = client
        .get(url)
        .timeout(EGRESS_PER_REQUEST_TIMEOUT)
        .send()
        .await
        .ok()?;
    if resp.status() != StatusCode::OK {
        return None;
    }
    let mut resp = resp;
    let mut buf = Vec::with_capacity(EGRESS_MAX_BYTES);
    while let Some(chunk) = resp.chunk().await.ok()? {
        let take = (EGRESS_MAX_BYTES - buf.len()).min(chunk.len());
        buf.extend_from_slice(&chunk[..take]);
        if buf.len() >= EGRESS_MAX_BYTES {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    public_ip(text.trim())
}

/// Detect this worker's public egress IP, cached for 1 hour (5 min on failure),
/// matching `app/worker_api.py:_detect_egress_ip`.
pub async fn detect_egress_ip(state: &WorkerState) -> Option<String> {
    if state.egress_detect_off {
        return None;
    }
    let now = Instant::now();
    {
        let rt = state
            .heartbeat_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((ref cached, fetched_at)) = rt.egress_cache {
            let age = now.duration_since(fetched_at);
            if cached.is_some() && age < EGRESS_TTL {
                return cached.clone();
            }
            if cached.is_none() && age < EGRESS_FAILURE_TTL {
                return None;
            }
        }
    }

    let found = lookup_egress_ip(state).await;
    let mut rt = state
        .heartbeat_state
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // A failure does not replace an address that a later lookup found in the meantime.
    if found.is_none()
        && let Some((Some(newer), fetched_at)) = &rt.egress_cache
        && *fetched_at > now
    {
        return Some(newer.clone());
    }
    rt.egress_cache = Some((found.clone(), now));
    found
}

/// Find this worker's public address now, however recent the remembered answer is.
/// An address found this way replaces the remembered one. A failed lookup returns `None`
/// and leaves the remembered address as it was.
pub async fn refresh_egress_ip(state: &WorkerState) -> Option<String> {
    if state.egress_detect_off {
        return None;
    }
    let now = Instant::now();
    let found = lookup_egress_ip(state).await?;
    state
        .heartbeat_state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .egress_cache = Some((Some(found.clone()), now));
    Some(found)
}

/// The fixed address (`CASHPILOT_EGRESS_IP`), or the first answer of the lookup services.
async fn lookup_egress_ip(state: &WorkerState) -> Option<String> {
    if let Some(ref override_ip) = state.egress_ip_override
        && !override_ip.trim().is_empty()
    {
        if let Some(confirmed) = public_ip(override_ip) {
            return Some(confirmed);
        }
        let _ = writeln!(
            io::stderr(),
            "WARNING: CASHPILOT_EGRESS_IP is not a public address, ignoring it and looking up instead"
        );
    }

    let endpoints: Vec<String> = match state.egress_ip_url.as_deref().map(str::trim) {
        Some(custom) if !custom.is_empty() => vec![custom.to_owned()],
        _ => EGRESS_ENDPOINTS.iter().map(|s| (*s).to_owned()).collect(),
    };

    let deadline = Instant::now() + EGRESS_TOTAL_TIMEOUT;
    for url in endpoints {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        if let Ok(Some(found)) =
            tokio::time::timeout(remaining, fetch_egress_ip(&state.http_client, &url)).await
        {
            return Some(found);
        }
    }
    None
}

async fn disk_usage(data_dir: &Path) -> Value {
    let path = data_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let free = fs2::available_space(&path);
        let total = fs2::total_space(&path);
        match (free, total) {
            (Ok(free_bytes), Ok(total_bytes)) => json!({
                "path": path.display().to_string(),
                "free_bytes": free_bytes,
                "total_bytes": total_bytes,
            }),
            _ => Value::Null,
        }
    })
    .await
    .unwrap_or(Value::Null)
}

async fn gpu_info(state: &WorkerState, docker_ok: bool) -> Value {
    let sysfs = state.gpu_sysfs_root.clone();
    let docker_host = state.docker_host.clone();
    let osrelease = state.gpu_osrelease_path.clone();
    let system_os = state
        .gpu_os_override
        .clone()
        .unwrap_or_else(|| crate::gpu::current_system_os().to_owned());
    let dri_dir = state.gpu_dri_dir.clone();
    let dockerenv = state.gpu_dockerenv_path.clone();
    let mut info = tokio::task::spawn_blocking(move || {
        crate::gpu::gpu_presence(
            &sysfs,
            &docker_host,
            &osrelease,
            &system_os,
            &dri_dir,
            &dockerenv,
        )
    })
    .await
    .unwrap_or_else(|_| {
        json!({
            "available": null,
            "devices": [],
            "detected_by": null,
            "reason": null,
        })
    });
    let docker_info = if docker_ok {
        state.layers.docker_info(&state.docker, false).await
    } else {
        None
    };
    let nvidia_toolkit = docker_info.as_ref().and_then(|d| {
        let has_runtime = d
            .get("Runtimes")
            .and_then(Value::as_object)
            .is_some_and(|r| r.contains_key("nvidia"));
        let has_cdi = d
            .get("DiscoveredDevices")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter().any(|dev| {
                    dev.get("ID")
                        .and_then(Value::as_str)
                        .is_some_and(|id| id.starts_with("nvidia.com/gpu"))
                })
            });
        (has_runtime || has_cdi).then_some(true)
    });
    let default_runtime = docker_info
        .as_ref()
        .and_then(|d| d.get("DefaultRuntime"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    info["nvidia_toolkit"] = json!(nvidia_toolkit);
    info["default_runtime"] = json!(default_runtime);
    info
}

fn read_guard_file(path: &Path) -> Option<Map<String, Value>> {
    let raw = fs::read_to_string(path).ok()?;
    let truncated: String = raw.chars().take(16_384).collect();
    serde_json::from_str::<Value>(&truncated)
        .ok()?
        .as_object()
        .cloned()
}

fn secure_vm_info(state: &WorkerState) -> Option<Value> {
    let host = state
        .secure_vm_of
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let (fence_path, selftest_path) = {
        let rt = state
            .heartbeat_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (
            rt.secure_vm_fence_file
                .clone()
                .unwrap_or_else(|| PathBuf::from("/run/cashpilot-vm/fence.json")),
            rt.secure_vm_selftest_file
                .clone()
                .unwrap_or_else(|| PathBuf::from("/run/cashpilot-vm/selftest.json")),
        )
    };
    let fence = read_guard_file(&fence_path).and_then(|raw| {
        let st = raw.get("state").and_then(Value::as_str)?;
        if !matches!(st, "ok" | "failed") {
            return None;
        }
        let checked_at = raw.get("checked_at").and_then(Value::as_i64)?;
        let reason: String = raw
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(200)
            .collect();
        Some(json!({"state": st, "checked_at": checked_at, "reason": reason}))
    });
    let selftest = read_guard_file(&selftest_path).and_then(|raw| {
        let ok = raw.get("ok").and_then(Value::as_bool)?;
        let checked_at = raw.get("checked_at").and_then(Value::as_i64)?;
        let failed: Vec<String> = raw
            .get("failed")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .take(20)
                    .filter_map(|v| v.as_str().map(|s| s.chars().take(120).collect()))
                    .collect()
            })
            .unwrap_or_default();
        Some(json!({
            "ok": ok && failed.is_empty(),
            "checked_at": checked_at,
            "failed": failed,
        }))
    });
    Some(json!({
        "host": host,
        "fence": fence,
        "selftest": selftest,
    }))
}

fn os_display_name() -> &'static str {
    match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "Darwin",
        "windows" => "Windows",
        other => other,
    }
}

fn os_with_release() -> String {
    let name = os_display_name();
    if cfg!(target_os = "linux")
        && let Ok(rel) = fs::read_to_string("/proc/sys/kernel/osrelease")
    {
        let trimmed = rel.trim();
        if !trimmed.is_empty() {
            return format!("{name} {trimmed}");
        }
    }
    #[cfg(unix)]
    if let Ok(out) = std::process::Command::new("uname").arg("-r").output()
        && out.status.success()
    {
        let rel = String::from_utf8_lossy(&out.stdout);
        let trimmed = rel.trim();
        if !trimmed.is_empty() {
            return format!("{name} {trimmed}");
        }
    }
    name.to_owned()
}

/// Inspect whether any proxied copies, tunnels, route records, or move records exist on this box.
/// Collect the proxied copy inventory for the heartbeat.
/// When Docker is down or listing fails, returns `(Value::Null, false)` (or `([], false)` when
/// Docker is unavailable) so the server never mistakes unread proxied copies for removed ones.
async fn proxied_inventory_status(state: &WorkerState, docker_ok: bool) -> (Value, bool) {
    if !docker_ok {
        return (Value::Array(Vec::new()), false);
    }
    match crate::proxy_tunnel::status::status_with_inventory_ref(state, true).await {
        Ok((list, listed)) => (Value::Array(list), listed),
        Err(err) => {
            let _ = writeln!(
                io::stderr(),
                "WARNING: Could not collect proxied copy status for heartbeat: {}",
                err.message()
            );
            (Value::Null, false)
        }
    }
}

fn best_effort_local_ip(fallback_hostname: &str) -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
        && sock.connect("8.8.8.8:80").is_ok()
        && let Ok(local) = sock.local_addr()
    {
        return local.ip().to_string();
    }
    if !fallback_hostname.is_empty() {
        fallback_hostname.to_owned()
    } else {
        "127.0.0.1".to_owned()
    }
}

/// Truthful feature list advertised by this Rust worker today.
/// Advertises direct deploy, LAN fence, isolation-check, backup, restore, and proxied-copy features;
/// still-unported features (activity/miner) stay out of the list.
pub fn advertised_features(docker_ok: bool, has_secure_vm: bool) -> Vec<&'static str> {
    let mut features = vec![
        "instances",
        "deploy_deadline",
        "expected_container",
        "copy_volumes",
        crate::wallet_seed::FEATURE,
    ];
    if docker_ok {
        features.push("isolation_check");
        features.push("state_backup");
        features.push("state_restore");
        features.push("activity");
        features.push("image_updates");
        features.push("isolation_default");
        features.push("fence_gated");
        features.push("gpu_grant");
        features.push("runtime_choice");
        features.push("gvisor_check");
        features.push("proxy_tunnel");
        features.push("proxy_wireguard");
        features.push("route_at_deploy");
        features.push("proxied_if_running");
        features.push("proxied_isolation");
        features.push("earner_secrets_switch");
    }
    if has_secure_vm {
        features.push("secure_vm");
    }
    features.push("upgrade_lock");
    features
}

async fn unfinished_restores(state: &WorkerState) -> Option<Vec<String>> {
    // Unreadable marks mean "unknown", never "none left".
    let running = guards::restoring_slugs(state);
    let mut slugs: std::collections::BTreeSet<String> = guards::restore_marks_set(state)
        .ok()?
        .into_iter()
        .filter(|s| !running.contains(s))
        .collect();
    let filters = json!({ "label": ["cashpilot.restore=helper"] });
    let helpers = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await
        .ok()?;
    for c in helpers {
        let name = guards::name_of(&c);
        if let Some(rest) = name.strip_prefix("cashpilot-")
            && let Some(slug) = rest.strip_suffix(".restore")
            && !slug.is_empty()
            && !running.contains(slug)
        {
            slugs.insert(slug.to_owned());
        }
    }
    Some(slugs.into_iter().collect())
}

/// Build the 3.x-compatible heartbeat JSON payload with background tunnel upkeep (`send_heartbeat`).
pub async fn build_heartbeat_payload_arc(
    state: &Arc<WorkerState>,
    containers: Vec<Value>,
    containers_listed: bool,
    docker_ok: bool,
    docker_unreachable_for: Option<u64>,
    egress_ip: Option<String>,
) -> Value {
    let (proxied, proxied_listed) = if !docker_ok {
        (Value::Array(Vec::new()), false)
    } else {
        match crate::proxy_tunnel::status::status_with_inventory(state, true).await {
            Ok((list, listed)) => (Value::Array(list), listed),
            Err(err) => {
                let _ = writeln!(
                    io::stderr(),
                    "WARNING: Could not collect proxied copy status for heartbeat: {}",
                    err.message()
                );
                (Value::Null, false)
            }
        }
    };
    build_heartbeat_payload_with_proxied(
        state,
        containers,
        containers_listed,
        docker_ok,
        docker_unreachable_for,
        egress_ip,
        proxied,
        proxied_listed,
    )
    .await
}

/// Build the 3.x-compatible heartbeat JSON payload (`app/worker_api.py:918-1035`).
pub async fn build_heartbeat_payload(
    state: &WorkerState,
    containers: Vec<Value>,
    containers_listed: bool,
    docker_ok: bool,
    docker_unreachable_for: Option<u64>,
    egress_ip: Option<String>,
) -> Value {
    let (proxied, proxied_listed) = proxied_inventory_status(state, docker_ok).await;
    build_heartbeat_payload_with_proxied(
        state,
        containers,
        containers_listed,
        docker_ok,
        docker_unreachable_for,
        egress_ip,
        proxied,
        proxied_listed,
    )
    .await
}

/// Flag proxied entries that belong to a routed service (`app/worker_api.py:1207-1222`).
/// Returns `false` when `.routed` cannot be read so nothing is flagged.
fn mark_routed(data_dir: &Path, entries: &mut [Value]) -> bool {
    let lock = match crate::guards::routed(data_dir) {
        Ok(map) => map,
        Err(exc) => {
            let _ = writeln!(
                io::stderr(),
                "WARNING: Could not read which services are routed: {exc}"
            );
            return false;
        }
    };
    for entry in entries.iter_mut() {
        let Some(obj) = entry.as_object_mut() else {
            continue;
        };
        let slug = obj.get("slug").and_then(Value::as_str).unwrap_or("");
        let pid = obj.get("proxy_id").and_then(Value::as_i64);
        if let Some(pid) = pid
            && lock.get(slug).copied() == Some(pid)
        {
            obj.insert("routed".into(), json!(true));
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
async fn build_heartbeat_payload_with_proxied(
    state: &WorkerState,
    containers: Vec<Value>,
    containers_listed: bool,
    docker_ok: bool,
    docker_unreachable_for: Option<u64>,
    egress_ip: Option<String>,
    proxied: Value,
    proxied_listed: bool,
) -> Value {
    let secure_vm = secure_vm_info(state);
    let mut features = advertised_features(docker_ok, secure_vm.is_some());
    let has_miners = state.has_miners_configured();
    if has_miners {
        features.push("miner_read");
    }
    let hostname = if !state.hostname.is_empty() {
        state.hostname.clone()
    } else {
        gethostname::gethostname().to_string_lossy().into_owned()
    };
    let configured_url = state.worker_url();
    let worker_url = if !configured_url.trim().is_empty() {
        configured_url
    } else {
        format!(
            "http://{}:{}",
            best_effort_local_ip(&hostname),
            state.worker_port
        )
    };
    let isolation = state
        .isolation
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .to_json();
    let layers = state.layers.report(state).await;
    let gpu = gpu_info(state, docker_ok).await;
    let disk = disk_usage(&state.data_dir).await;
    let (mut proxied_val, proxied_listed_val) = (proxied, proxied_listed);
    let routes_read = match proxied_val.as_array_mut() {
        Some(entries) if !entries.is_empty() => mark_routed(&state.data_dir, entries),
        _ => true,
    };
    let docker_access = read_routes::docker_access_label(state);

    let mut sys = Map::new();
    sys.insert("os".into(), json!(os_with_release()));
    sys.insert("arch".into(), json!(std::env::consts::ARCH));
    sys.insert("hostname".into(), json!(hostname));
    sys.insert("docker_available".into(), json!(docker_ok));
    sys.insert("containers_listed".into(), json!(containers_listed));
    sys.insert("version".into(), json!(state.version));
    sys.insert("features".into(), json!(features));
    sys.insert("egress_ip".into(), json!(egress_ip));
    sys.insert(
        "egress_network_type".into(),
        json!(detect_network_type(state.worker_network_env.as_deref())),
    );
    sys.insert("disk".into(), disk);
    sys.insert("gpu".into(), gpu);
    sys.insert("isolation".into(), isolation);
    sys.insert("layers".into(), layers);
    sys.insert("proxied".into(), proxied_val);
    sys.insert("proxied_listed".into(), json!(proxied_listed_val));
    sys.insert("routes_read".into(), json!(routes_read));
    sys.insert("proxied_only".into(), json!(state.proxied_only));
    sys.insert(
        "upgrade_lock".into(),
        json!(read_routes::upgrade_locked(state)),
    );
    sys.insert("docker_access".into(), json!(docker_access));
    if let Some(vm) = secure_vm {
        sys.insert("secure_vm".into(), vm);
    }
    if has_miners {
        let miners_val = state
            .miner_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| {
                json!({
                    "read_at": null,
                    "devices": [],
                    "errors": state.miner_errors,
                })
            });
        sys.insert("miners".into(), miners_val);
    }
    if let Some(down_secs) = docker_unreachable_for {
        sys.insert("docker_unreachable_for".into(), json!(down_secs));
    }
    if docker_ok {
        let earner_secrets = if crate::secret_env::shim_available(&state.shim_binary) {
            crate::secret_env::effective_mode(state)
        } else {
            "unavailable"
        };
        sys.insert("earner_secrets".into(), json!(earner_secrets));
        sys.insert(
            "earner_secrets_source".into(),
            json!(crate::secret_env::source(state)),
        );
        sys.insert(
            "gpu_grants".into(),
            Value::Object(crate::gpu::catalog_grants(state)),
        );
        if let Some(unfinished) = unfinished_restores(state).await {
            sys.insert("restore_unfinished".into(), json!(unfinished));
        }
    }

    json!({
        "name": state.worker_name(),
        "client_id": state.client_id,
        "url": worker_url,
        "containers": containers,
        "system_info": Value::Object(sys),
    })
}

fn is_dns_resolution_error(err: &reqwest::Error) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(err);
    let mut depth = 0;
    while let Some(cur) = source
        && depth < 16
    {
        let text = cur.to_string().to_ascii_lowercase();
        if text.contains("dns error")
            || text.contains("failed to lookup address information")
            || text.contains("nodename nor servname")
            || text.contains("temporary failure in name resolution")
            || text.contains("no such host")
        {
            return true;
        }
        source = cur.source();
        depth += 1;
    }
    false
}

fn transport_error_cause(err: &reqwest::Error) -> String {
    let mut parts = Vec::new();
    if err.is_timeout() {
        parts.push("timed out".to_owned());
    } else if err.is_connect() {
        parts.push("connect error".to_owned());
    } else if err.is_redirect() {
        parts.push("redirect refused".to_owned());
    }
    let mut source: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(err);
    let mut depth = 0;
    while let Some(cur) = source
        && depth < 8
    {
        let text = redact_userinfo(&cur.to_string());
        if !text.is_empty() && !parts.contains(&text) {
            parts.push(text);
        }
        source = cur.source();
        depth += 1;
    }
    if parts.is_empty() {
        "connection failed".to_owned()
    } else {
        parts.join(": ")
    }
}

async fn post_heartbeat(
    client: &reqwest::Client,
    ui_url: &str,
    key: Option<&str>,
    payload: &Value,
) -> reqwest::Result<reqwest::Response> {
    let raw_endpoint = format!("{}/api/workers/heartbeat", ui_url.trim_end_matches('/'));
    // Strip URL userinfo whenever we attach a Bearer key so reqwest sends a single Bearer
    // Authorization header rather than emitting both Basic (from the URL) and Bearer.
    let endpoint = if key.is_some()
        && let Ok(mut parsed) = url::Url::parse(&raw_endpoint)
        && (!parsed.username().is_empty() || parsed.password().is_some())
    {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.to_string()
    } else {
        raw_endpoint
    };
    let mut req = client.post(&endpoint).json(payload);
    if let Some(key) = key {
        req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {key}"));
    }
    req.send().await
}

/// Send a single heartbeat to `CASHPILOT_UI_URL/api/workers/heartbeat`, or to the fleet port (`app/worker_api.py:_send_heartbeat`).
pub async fn send_heartbeat(state: &Arc<WorkerState>) -> HeartbeatOutcome {
    // Asked before the look at Docker: a start that ends after that look sends another report.
    let starting = state.startup.note_report();
    let ping = state.docker.ping().await;
    state.record_ping_result(&ping);
    let (containers, containers_listed) = if ping.is_ok() {
        status::collect_heartbeat_containers(state).await
    } else {
        (Vec::new(), false)
    };
    let docker_down_secs = state
        .health
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .docker_unreachable_since
        .map(|since| since.elapsed().as_secs());
    let docker_ok = ping.is_ok() && docker_down_secs.is_none();

    let egress_ip = detect_egress_ip(state).await;
    if crate::lan_fence::set_egress_ip(state, egress_ip.as_deref()) && docker_ok {
        crate::loops::run_fence_reconcile_isolated(state.clone()).await;
    }

    let link = link::of(state);
    let sent_key = state.heartbeat_key();
    let route = link.route(state.own_worker_key().is_some());
    let refusal = match &route {
        Route::Refused(why) => Some(why.clone()),
        Route::Plain { url, .. } => ui_url_refusal(url, true),
        Route::Fleet { .. } => None,
    };
    // A refusal blocks only the outbound POST, never local upkeep above.
    if let Some(refusal) = refusal {
        {
            let mut h = state.health.lock().unwrap_or_else(|e| e.into_inner());
            h.ui_connected = false;
            h.last_error = None;
            h.last_error_text = refusal.clone();
            h.consecutive_heartbeat_failures += 1;
        }
        let should_log = {
            let mut rt = state
                .heartbeat_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !rt.ui_url_refusal_logged {
                rt.ui_url_refusal_logged = true;
                true
            } else {
                false
            }
        };
        if should_log {
            let _ = writeln!(io::stderr(), "ERROR: {refusal}");
        }
        return HeartbeatOutcome::Refused;
    }

    let (sent_activity_seq, pending_activity) = state.activity.pending_for_heartbeat();
    let mut payload = build_heartbeat_payload_arc(
        state,
        containers,
        containers_listed,
        docker_ok,
        docker_down_secs,
        egress_ip,
    )
    .await;
    if starting {
        payload["system_info"]["starting"] = json!(true);
    }
    if let Some(activity_window) = pending_activity
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("activity".into(), activity_window);
    }

    let key = sent_key.as_ref().map(Secret::expose);
    let (ui_url, pinned, sent) = match route {
        Route::Refused(_) => return HeartbeatOutcome::Refused,
        Route::Plain { url, because } => {
            if let Some(because) = because {
                payload["system_info"]["fleet_link"] = json!(because);
            }
            let sent = post_heartbeat(&state.http_client, &url, key, &payload).await;
            (url, false, sent)
        }
        Route::Fleet {
            url,
            client,
            fallback,
        } => {
            if link.is_paired() {
                payload["system_info"]["fleet_link"] = json!("paired");
            }
            payload["run_id"] = json!(link.run_id());
            let sent = post_heartbeat(&client, &url, key, &payload).await;
            match (sent, fallback) {
                (Err(err), Some(plain))
                    if err.is_connect() && link_failure(&err) == LinkFailure::Unreachable =>
                {
                    let _ = writeln!(
                        io::stderr(),
                        "WARNING: The server's fleet port at {} cannot be reached: {}. This \
                         worker reports unpaired, as before.",
                        ui_host(&url),
                        transport_error_cause(&err)
                    );
                    if let Some(obj) = payload.as_object_mut() {
                        obj.remove("run_id");
                    }
                    payload["system_info"]["fleet_link"] = json!(link::CLOSED);
                    let sent = post_heartbeat(&state.http_client, &plain, key, &payload).await;
                    (plain, false, sent)
                }
                (sent, _) => (url, true, sent),
            }
        }
    };

    let response = match sent {
        Ok(resp) => resp,
        Err(err) => {
            {
                let mut h = state.health.lock().unwrap_or_else(|e| e.into_inner());
                h.ui_connected = false;
                h.last_error = Some(HeartbeatError::Connection);
                h.last_error_text = link
                    .failed(&err)
                    .filter(|_| pinned)
                    .unwrap_or_else(|| "connection failed".to_owned());
                h.consecutive_heartbeat_failures += 1;
            }
            let should_hint = {
                let mut rt = state
                    .heartbeat_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                rt.consecutive_auth_failures = 0;
                if is_dns_resolution_error(&err) && !rt.link_hint_logged {
                    rt.link_hint_logged = true;
                    true
                } else {
                    false
                }
            };
            let host = ui_host(&ui_url);
            let cause = link
                .failed(&err)
                .filter(|_| pinned)
                .unwrap_or_else(|| transport_error_cause(&err));
            let _ = writeln!(io::stderr(), "WARNING: Heartbeat to {host} failed: {cause}");
            if should_hint {
                let _ = writeln!(
                    io::stderr(),
                    "ERROR: Cannot resolve '{host}' from inside this container, so no heartbeat can \
                     reach the UI. If that is a Compose service name, this worker and the UI must \
                     share a Docker network — check `docker inspect {} --format \
                     '{{{{json .NetworkSettings.Networks}}}}'`: an empty result means this container \
                     is attached to NO network. Logging this once; the per-cycle warning continues.",
                    state.worker_name()
                );
            }
            return HeartbeatOutcome::Failed;
        }
    };

    let status = response.status();
    if !status.is_success() {
        let code = status.as_u16();
        let why = match code {
            409 | 426 => read_capped_body(response, MAX_HEARTBEAT_REPLY_BYTES)
                .await
                .ok()
                .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
                .and_then(|reply| link.refused(link::word(&reply))),
            _ => None,
        };
        let (hb_err, err_text) = match code {
            401 => (
                HeartbeatError::Unauthorized,
                "authentication rejected (401)".to_owned(),
            ),
            403 => (
                HeartbeatError::Forbidden,
                "authentication rejected (403)".to_owned(),
            ),
            _ => (
                HeartbeatError::Connection,
                why.clone()
                    .unwrap_or_else(|| "connection failed".to_owned()),
            ),
        };
        {
            let mut h = state.health.lock().unwrap_or_else(|e| e.into_inner());
            h.ui_connected = false;
            h.last_error = Some(hb_err);
            h.last_error_text = err_text;
            h.consecutive_heartbeat_failures += 1;
        }
        let host = ui_host(&ui_url);
        let why = why.map(|why| format!(". {why}")).unwrap_or_default();
        let _ = writeln!(
            io::stderr(),
            "WARNING: Heartbeat to {host} failed: HTTP {code}{why}"
        );

        let mut rt = state
            .heartbeat_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Any HTTP reply proves DNS resolves, so re-arm the resolution hint.
        rt.link_hint_logged = false;

        if code == 401 {
            rt.consecutive_auth_failures += 1;
            let count = rt.consecutive_auth_failures;
            let has_own_key = state.own_worker_key().is_some();
            let has_enroll_token = state.enroll_token.is_some();
            if count == AUTH_FAILURE_ALARM_AFTER {
                let key_path = state.data_dir.join(".worker_key");
                if has_own_key {
                    let _ = writeln!(
                        io::stderr(),
                        "ERROR: Rejected {count} times with this worker's own key. Either it was \
                         removed in the fleet dashboard, or the UI's credential-encryption key \
                         changed so it can no longer read the copy it stored. This worker will \
                         discard the key and re-enrol after about {} more rejections. To fix it \
                         now, delete {} on this host and restart the container.",
                        AUTH_FAILURE_DISCARD_AFTER - count,
                        key_path.display()
                    );
                } else if has_enroll_token {
                    let _ = writeln!(
                        io::stderr(),
                        "ERROR: Rejected {count} times using the enrollment token in \
                         CASHPILOT_ENROLL_TOKEN. A token enrols one new server, once, within an \
                         hour of being made, and this one has expired, was revoked, or has already \
                         enrolled a server. Remove the old row on the fleet dashboard first, then \
                         create a new token and recreate this worker with the new value."
                    );
                } else if sent_key.is_none() {
                    let _ = writeln!(
                        io::stderr(),
                        "ERROR: Rejected {count} times because this worker has no key yet. It \
                         still waits for the server's key{}. If the server runs on another \
                         machine, set CASHPILOT_ENROLL_TOKEN or CASHPILOT_API_KEY and recreate \
                         this worker.",
                        state
                            .awaited_key_file()
                            .map(|path| format!(" in {}", path.display()))
                            .unwrap_or_default()
                    );
                } else {
                    let _ = writeln!(
                        io::stderr(),
                        "ERROR: Rejected {count} times using the shared CASHPILOT_API_KEY. The UI \
                         already has a confirmed enrolment for client_id '{}', so it refuses the \
                         shared key for it — this worker has lost the per-worker key it was issued \
                         ({} is missing). Restore that file, or remove this worker in the fleet \
                         dashboard and it will enrol again on its next heartbeat.",
                        state.client_id,
                        key_path.display()
                    );
                }
            } else if has_own_key && count >= AUTH_FAILURE_DISCARD_AFTER {
                drop(rt);
                let reason = format!("rejected {count} times; the UI no longer has this enrolment");
                if state.discard_worker_key(&reason) {
                    state
                        .heartbeat_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .consecutive_auth_failures = 0;
                }
            }
        } else {
            rt.consecutive_auth_failures = 0;
        }
        return HeartbeatOutcome::Failed;
    }

    // 2xx: the heartbeat LANDED. Confirm key cutover and record success BEFORE
    // reading/parsing the reply body so bookkeeping failures never degrade health.
    if let Some(ref key) = sent_key {
        state.confirm_worker_key(key.expose());
    }
    {
        let mut h = state.health.lock().unwrap_or_else(|e| e.into_inner());
        h.ui_connected = true;
        h.last_heartbeat = Utc::now().format("%H:%M:%S UTC").to_string();
        h.last_heartbeat_ok = Instant::now();
        h.last_error = None;
        h.last_error_text.clear();
        h.consecutive_heartbeat_failures = 0;
    }
    {
        let mut rt = state
            .heartbeat_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        rt.consecutive_auth_failures = 0;
        rt.link_hint_logged = false;
    }

    // Read reply body with a strict memory cap; errors here do not undo the landed heartbeat.
    let body_bytes = match read_capped_body(response, MAX_HEARTBEAT_REPLY_BYTES).await {
        Ok(bytes) => bytes,
        Err(err) => {
            let _ = writeln!(
                io::stderr(),
                "WARNING: Heartbeat reply read failed (heartbeat itself landed): {err}"
            );
            crate::activity::apply_activity_reply(state, &Value::Null, None);
            return HeartbeatOutcome::Ok;
        }
    };

    let Ok(reply_json) = serde_json::from_slice::<Value>(&body_bytes) else {
        crate::activity::apply_activity_reply(state, &Value::Null, None);
        return HeartbeatOutcome::Ok;
    };

    crate::activity::apply_activity_reply(state, &reply_json, sent_activity_seq);

    if pinned {
        link.accepted(link::word(&reply_json));
    }

    if crate::lan_fence::apply_fleet_exits_reply(state, &reply_json) && docker_ok {
        crate::loops::run_fence_reconcile_isolated(state.clone()).await;
    }

    // Enrolment: adopt `worker_key` ONLY when we hold no per-worker key yet.
    // A worker that already has a key NEVER adopts a second key from a reply.
    if let Some(issued) = reply_json
        .get("worker_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && state.own_worker_key().is_none()
    {
        match state.adopt_worker_key(issued) {
            Ok(true) => {
                let _ = writeln!(
                    io::stderr(),
                    "INFO: Enrolled: received and persisted this worker's own fleet key"
                );
                return HeartbeatOutcome::Enrolled;
            }
            Ok(false) => {}
            Err(err) => {
                let _ = writeln!(
                    io::stderr(),
                    "ERROR: Received per-worker key but could not persist it — staying on shared key: {err}"
                );
            }
        }
    }

    HeartbeatOutcome::Ok
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wrong "hosting" makes the dashboard warn a home user about a residential-only service,
    /// so only a vendor known to rent servers counts, and the owner's own word wins over both.
    #[test]
    fn a_rented_server_is_known_by_its_vendor_unless_the_owner_says_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [dir.path().join("missing"), dir.path().join("sys_vendor")];
        let with_vendor = |vendor: &str, declared: Option<&str>| {
            fs::write(&paths[1], format!("{vendor}\n")).unwrap();
            network_type_from(declared, &paths)
        };
        for vendor in [
            "DigitalOcean",
            "Amazon EC2",
            "Hetzner",
            "vultr",
            "Google Compute Engine",
            "OVH SAS",
            "OracleCloud.com",
        ] {
            assert_eq!(with_vendor(vendor, None), "hosting", "{vendor}");
            assert_eq!(with_vendor(vendor, Some(" Residential ")), "residential");
            assert_eq!(with_vendor(vendor, Some("datacenter")), "hosting");
        }
        for vendor in [
            "ASUSTeK COMPUTER INC.",
            "QEMU",
            "VMware, Inc.",
            "innotek GmbH",
            "Oracle Corporation",
            "",
        ] {
            assert_eq!(with_vendor(vendor, None), "unknown", "{vendor}");
            assert_eq!(with_vendor(vendor, Some("hosting")), "hosting", "{vendor}");
        }
        // Oracle Cloud names itself only in the asset tag.
        assert!(DMI_PATHS.contains(&"/sys/class/dmi/id/sys_vendor"));
        assert!(DMI_PATHS.contains(&"/sys/class/dmi/id/chassis_asset_tag"));
    }

    #[test]
    fn redact_userinfo_strips_credentials_and_preserves_plain_urls() {
        assert_eq!(
            redact_userinfo("https://user:pass@host:8080/x"),
            "https://host:8080/x"
        );
        assert_eq!(
            redact_userinfo("http://token@cashpilot-ui:8080"),
            "http://cashpilot-ui:8080"
        );
        assert_eq!(
            redact_userinfo("http://cashpilot-ui:8080"),
            "http://cashpilot-ui:8080"
        );
        assert_eq!(
            redact_userinfo("HTTPS://user:hunter2@ui.internal:8080"),
            "HTTPS://ui.internal:8080"
        );
        assert_eq!(
            redact_userinfo("https://user:p@ss@host/x"),
            "https://host/x"
        );
        assert_eq!(redact_userinfo("user:p@ss@host:8080"), "host:8080");
        let msg = "Client error '401 Unauthorized' for url 'https://user:hunter2@ui.internal/api/workers/heartbeat'";
        let cleaned = redact_userinfo(msg);
        assert!(!cleaned.contains("hunter2"));
        assert!(cleaned.contains("https://ui.internal/api/workers/heartbeat"));
    }

    #[test]
    fn public_ip_rejects_private_cgnat_and_translation_ranges() {
        assert_eq!(public_ip("81.61.1.9").as_deref(), Some("81.61.1.9"));
        assert_eq!(public_ip("::ffff:81.61.1.9").as_deref(), Some("81.61.1.9"));
        assert_eq!(public_ip("::81.61.1.9").as_deref(), Some("81.61.1.9"));
        assert!(public_ip("192.168.1.5").is_none());
        assert!(public_ip("100.64.0.1").is_none());
        assert!(public_ip("10.0.0.1").is_none());
        assert!(public_ip("127.0.0.1").is_none());
        assert!(public_ip("::192.168.1.5").is_none());
        assert!(public_ip("64:ff9b::192.168.1.5").is_none());
        assert!(public_ip("2002:c0a8:0105::1").is_none());
        assert!(public_ip("fec0::1").is_none());
    }

    #[test]
    fn threshold_contract_matches_3x() {
        const {
            assert!(HEARTBEAT_FAILURES_UNHEALTHY_AFTER > AUTH_FAILURE_DISCARD_AFTER);
            assert!(AUTH_FAILURE_DISCARD_AFTER > AUTH_FAILURE_ALARM_AFTER);
        }
        assert!(HEARTBEAT_FAILURES_UNHEALTHY_AFTER * HEARTBEAT_INTERVAL.as_secs() <= 900);
        assert!(HEARTBEAT_STALE_AFTER.as_secs() <= 1200);
        let ladder_wall = AUTH_FAILURE_DISCARD_AFTER * (HEARTBEAT_INTERVAL.as_secs() + 30);
        assert!(ladder_wall < HEARTBEAT_STALE_AFTER.as_secs());
    }

    #[test]
    fn build_production_tls_client_succeeds_without_global_provider() {
        // Must never panic when rustls has no process-global CryptoProvider installed.
        let client = build_http_client().expect("production TLS client must build cleanly");
        drop(client);
    }

    #[test]
    fn atomic_secret_file_write_sets_0600_mode() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join(".worker_key");
        write_secret_file_atomic(&target, "secret-value").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "secret-value");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
