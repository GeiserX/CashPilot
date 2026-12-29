//! Docker host, context, and TLS endpoint resolution (R35).
//!
//! Mirrors Go `internal/dockerhost/dockerhost.go` and `internal/enginesession/target.go`:
//! resolves `DOCKER_HOST`, `DOCKER_CONTEXT`, `~/.docker/config.json`, named contexts
//! under `contexts/meta/<sha256>/meta.json`, `DOCKER_CERT_PATH`/`DOCKER_TLS_VERIFY`,
//! and runtime fallback sockets (Colima, Docker Desktop, rootless Docker, Podman).

use crate::session::SessionError;
use crate::transport::TransportError;
use cashpilot_desktop_app::engine_state::EndpointState;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use url::Url;

/// Default Docker Unix socket path on macOS and Linux.
pub const DEFAULT_UNIX_SOCKET: &str = "/var/run/docker.sock";

/// Default Docker named pipe on Windows.
pub const DEFAULT_WINDOWS_NPIPE: &str = r"\\.\pipe\docker_engine";

/// Default Podman system socket path.
pub const DEFAULT_PODMAN_SOCKET: &str = "/run/podman/podman.sock";

/// TLS file locations for a TCP Docker endpoint.
///
/// Custom `Debug` omits file paths and never exposes key material.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TlsPaths {
    pub ca: Option<PathBuf>,
    pub cert: Option<PathBuf>,
    pub key: Option<PathBuf>,
    pub skip_verify: bool,
}

impl fmt::Debug for TlsPaths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsPaths")
            .field("has_ca", &self.ca.is_some())
            .field("has_cert", &self.cert.is_some())
            .field("has_key", &self.key.is_some())
            .field("skip_verify", &self.skip_verify)
            .finish()
    }
}

impl TlsPaths {
    pub fn is_empty(&self) -> bool {
        self.ca.is_none() && self.cert.is_none() && self.key.is_none() && !self.skip_verify
    }
}

/// Resolved transport target for talking to a Docker-compatible engine.
#[derive(Clone, PartialEq, Eq)]
pub enum EndpointTarget {
    Unix {
        path: PathBuf,
    },
    Npipe {
        pipe_name: String,
    },
    Tcp {
        host: String,
        port: u16,
        base_path: String,
        tls: Option<TlsPaths>,
    },
    Ssh {
        user: Option<String>,
        host: String,
        port: Option<u16>,
        raw: String,
    },
}

impl EndpointTarget {
    /// What tells one Docker from another: the same for each way to write its address.
    pub fn key(&self) -> String {
        match self {
            Self::Unix { path } => {
                let path: PathBuf = path.components().collect();
                format!("unix://{}", path.display())
            }
            Self::Npipe { pipe_name } => {
                format!(
                    "npipe://{}",
                    pipe_name.replace('\\', "/").to_ascii_lowercase()
                )
            }
            Self::Tcp {
                host,
                port,
                base_path,
                tls,
            } => {
                let scheme = if tls.is_some() { "https" } else { "http" };
                format!("{scheme}://{}|{port}{base_path}", host.to_ascii_lowercase())
            }
            Self::Ssh {
                user, host, port, ..
            } => {
                let user = user.as_deref().unwrap_or("");
                // Without one, the user's ssh settings choose the port, and it need not be 22.
                let port = port.map_or(String::new(), |port| port.to_string());
                format!("ssh://{user}@{}|{port}", host.to_ascii_lowercase())
            }
        }
    }
}

/// What a failed session says about the socket or the pipe of `target` (Go `dialState`). It goes by
/// the kind of the error, never by its text, which Windows translates.
pub(crate) fn found_at(target: &EndpointTarget, why: &SessionError) -> EndpointState {
    let local = matches!(
        target,
        EndpointTarget::Unix { .. } | EndpointTarget::Npipe { .. }
    );
    let SessionError::Transport(TransportError::Io(error)) = why else {
        return EndpointState::Unknown;
    };
    match error.kind() {
        std::io::ErrorKind::NotFound if local => EndpointState::Absent,
        std::io::ErrorKind::PermissionDenied if local => EndpointState::Denied,
        std::io::ErrorKind::ConnectionRefused if local => EndpointState::Refused,
        _ => EndpointState::Unknown,
    }
}

/// Whether the program of a container runtime is on the PATH (Go `detectTools`).
pub(crate) fn has_a_tool(env: &ResolveEnv) -> bool {
    let end = if env.is_windows { ".exe" } else { "" };
    // Windows writes it `Path`.
    let dirs = env
        .vars
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"));
    dirs.is_some_and(|(_, dirs)| {
        std::env::split_paths(dirs).any(|dir| {
            ["docker", "podman", "colima", "limactl", "nerdctl"]
                .iter()
                .any(|tool| dir.join(format!("{tool}{end}")).is_file())
        })
    })
}

/// Whether the files of a container runtime are at a place that is known.
pub(crate) fn is_installed(env: &ResolveEnv) -> bool {
    env.known_places.iter().any(|place| place.exists())
}

/// Where the files of a container runtime lie on this kind of computer (Go `knownInstallPath`):
/// an app that the Finder opened has a short PATH. On Windows [`ThisPc`] knows it.
///
/// [`ThisPc`]: cashpilot_desktop_app::engine_state::ThisPc
fn known_places() -> Vec<PathBuf> {
    let places: &[&str] = if cfg!(target_os = "macos") {
        &[
            "/Applications/Docker.app",
            "/usr/local/bin/docker",
            "/opt/homebrew/bin/docker",
            "/opt/homebrew/bin/colima",
            "/opt/homebrew/bin/limactl",
            "/opt/homebrew/bin/podman",
            "/usr/local/bin/colima",
            "/usr/local/bin/podman",
            "/opt/podman/bin/podman",
        ]
    } else if cfg!(target_os = "linux") {
        &[
            "/usr/bin/docker",
            "/usr/local/bin/docker",
            "/usr/bin/podman",
            "/usr/bin/nerdctl",
            "/usr/bin/dockerd",
        ]
    } else {
        &[]
    };
    places.iter().map(PathBuf::from).collect()
}

/// The name of the folder with what is noted about one engine. Its ID is the same however it is
/// reached. One that says none (Podman, or a proxy in between) goes by its address, where links are
/// followed. A hash, because Docker's older IDs have a `:`, and a proxy can send anything.
pub fn engine_folder(daemon_id: &str, target: &EndpointTarget) -> String {
    use sha2::{Digest, Sha256};
    let hash = |text: &str| hex::encode(Sha256::digest(text.as_bytes()));
    if !daemon_id.is_empty() {
        return format!("id-{}", hash(daemon_id));
    }
    let key = match target {
        EndpointTarget::Unix { path } => {
            let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            EndpointTarget::Unix { path }.key()
        }
        target => target.key(),
    };
    format!("addr-{}", hash(&key))
}

impl fmt::Debug for EndpointTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unix { path } => f.debug_struct("Unix").field("path", path).finish(),
            Self::Npipe { pipe_name } => f
                .debug_struct("Npipe")
                .field("pipe_name", pipe_name)
                .finish(),
            Self::Tcp {
                host,
                port,
                base_path,
                tls,
            } => f
                .debug_struct("Tcp")
                .field("host", host)
                .field("port", port)
                .field("base_path", base_path)
                .field("tls", tls)
                .finish(),
            Self::Ssh {
                user,
                host,
                port,
                raw: _,
            } => f
                .debug_struct("Ssh")
                .field("user", user)
                .field("host", host)
                .field("port", port)
                .finish(),
        }
    }
}

impl EndpointTarget {
    /// Canonical URI representation of the endpoint (never includes credentials).
    pub fn display_uri(&self) -> String {
        match self {
            Self::Unix { path } => format!("unix://{}", path.display()),
            Self::Npipe { pipe_name } => {
                let normalized = pipe_name.replace('\\', "/");
                format!("npipe://{}", normalized)
            }
            Self::Tcp {
                host,
                port,
                base_path,
                ..
            } => {
                let host_fmt = if host.contains(':') && !host.starts_with('[') {
                    format!("[{host}]")
                } else {
                    host.clone()
                };
                format!("tcp://{host_fmt}:{port}{base_path}")
            }
            Self::Ssh {
                user, host, port, ..
            } => {
                let mut out = String::from("ssh://");
                if let Some(u) = user {
                    out.push_str(u);
                    out.push('@');
                }
                out.push_str(host);
                if let Some(p) = port {
                    out.push(':');
                    out.push_str(&p.to_string());
                }
                out
            }
        }
    }

    /// Report whether this endpoint is on a remote machine (not a local socket or local pipe).
    pub fn is_remote(&self) -> bool {
        match self {
            Self::Unix { .. } => false,
            Self::Npipe { pipe_name } => {
                let lower = pipe_name.replace('\\', "/").to_ascii_lowercase();
                let trimmed = lower.trim_start_matches('/');
                !trimmed.starts_with("./pipe/")
            }
            Self::Tcp { .. } | Self::Ssh { .. } => true,
        }
    }
}

/// Complete resolved Docker endpoint metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEndpoint {
    pub target: EndpointTarget,
    pub context: String,
    pub api_version: String,
    pub named: bool,
    pub given: String,
}

/// Error returned while resolving or validating a Docker host target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    Unsupported(String),
    MissingTls(String),
    InvalidTls(String),
    Proxied(String),
    NoTarget(String),
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(msg) => write!(f, "unsupported Docker endpoint: {msg}"),
            Self::MissingTls(msg) => write!(f, "TLS configuration required: {msg}"),
            Self::InvalidTls(msg) => write!(f, "invalid TLS configuration: {msg}"),
            Self::Proxied(msg) => write!(f, "Docker TCP endpoint is proxied: {msg}"),
            Self::NoTarget(msg) => write!(f, "no Docker engine target found: {msg}"),
        }
    }
}

impl std::error::Error for HostError {}

/// Environment snapshot used for deterministic endpoint resolution and testing.
#[derive(Clone, Default)]
pub struct ResolveEnv {
    pub vars: BTreeMap<String, String>,
    pub home: Option<PathBuf>,
    pub default_socket: PathBuf,
    pub is_windows: bool,
    /// Where the files of a container runtime can lie.
    pub known_places: Vec<PathBuf>,
}

impl fmt::Debug for ResolveEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&str> = self.vars.keys().map(String::as_str).collect();
        f.debug_struct("ResolveEnv")
            .field("var_keys", &keys)
            .field("home", &self.home)
            .field("default_socket", &self.default_socket)
            .field("is_windows", &self.is_windows)
            .field("known_places", &self.known_places)
            .finish()
    }
}

impl ResolveEnv {
    /// Capture the current process environment.
    pub fn from_process() -> Self {
        let vars = std::env::vars().collect();
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        Self {
            vars,
            home,
            default_socket: PathBuf::from(DEFAULT_UNIX_SOCKET),
            is_windows: cfg!(windows),
            known_places: known_places(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }
}

/// Resolve the Docker endpoint from the current process environment.
pub fn resolve_endpoint() -> Result<ResolvedEndpoint, HostError> {
    resolve_endpoint_with(&ResolveEnv::from_process())
}

/// Resolve the Docker endpoint from an explicit environment snapshot.
pub fn resolve_endpoint_with(env: &ResolveEnv) -> Result<ResolvedEndpoint, HostError> {
    let api_version = env
        .get("DOCKER_API_VERSION")
        .map(str::trim)
        .unwrap_or("")
        .to_owned();

    if let Some(raw_host) = env
        .get("DOCKER_HOST")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let tls = if is_tcp_scheme(raw_host) {
            env_tls(env)?
        } else {
            None
        };
        let target = parse_host_uri(raw_host, tls)?;
        return Ok(ResolvedEndpoint {
            target,
            context: String::new(),
            api_version,
            named: true,
            given: raw_host.to_owned(),
        });
    }

    if env.is_windows {
        let pipe = DEFAULT_WINDOWS_NPIPE.to_owned();
        return Ok(ResolvedEndpoint {
            target: EndpointTarget::Npipe {
                pipe_name: pipe.clone(),
            },
            context: String::new(),
            api_version,
            named: false,
            given: format!("npipe://{}", pipe.replace('\\', "/")),
        });
    }

    let config_dir = env
        .get("DOCKER_CONFIG")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| env.home.as_ref().map(|h| h.join(".docker")));

    let context_name = current_context(env, config_dir.as_deref());
    if !context_name.is_empty()
        && context_name != "default"
        && let Some(dir) = config_dir.as_deref()
        && let Some((raw_host, ctx_tls)) = read_context_endpoint(dir, &context_name)
    {
        let tls = if is_tcp_scheme(&raw_host) {
            match ctx_tls {
                Some(t) => Some(t),
                None => env_tls(env)?,
            }
        } else {
            None
        };
        let target = parse_host_uri(&raw_host, tls)?;
        return Ok(ResolvedEndpoint {
            target,
            context: context_name,
            api_version,
            named: true,
            given: raw_host,
        });
    }

    let socket = fallback_socket(env);
    let given = format!("unix://{}", socket.display());
    Ok(ResolvedEndpoint {
        target: EndpointTarget::Unix { path: socket },
        context: context_name,
        api_version,
        named: false,
        given,
    })
}

/// Parse a Docker host URI (`unix://`, `npipe://`, `tcp://`, `http://`, `https://`, `ssh://`).
pub fn parse_host_uri(raw: &str, tls: Option<TlsPaths>) -> Result<EndpointTarget, HostError> {
    let trimmed = raw.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(HostError::Unsupported(format!(
            "missing scheme in {trimmed:?}"
        )));
    };
    if rest.is_empty() {
        return Err(HostError::Unsupported(format!(
            "empty address in {trimmed:?}"
        )));
    }
    match scheme {
        "unix" => Ok(EndpointTarget::Unix {
            path: PathBuf::from(rest),
        }),
        "npipe" => {
            let pipe = normalize_npipe(rest)?;
            Ok(EndpointTarget::Npipe { pipe_name: pipe })
        }
        "https" if tls.is_none() => Err(HostError::MissingTls(format!(
            "{trimmed} requires TLS configuration (DOCKER_CERT_PATH or context TLS)"
        ))),
        "tcp" | "http" | "https" => {
            // `tcp://`, as Go hostTarget parses it (enginesession/target.go:212): under
            // `http://` the url crate drops an explicit `:80` as the scheme default.
            let parsed = Url::parse(&format!("tcp://{rest}"))
                .map_err(|e| HostError::Unsupported(format!("{trimmed}: {e}")))?;
            let host = parsed
                .host_str()
                .ok_or_else(|| HostError::Unsupported(format!("{trimmed}: missing host")))?
                .trim_matches(|c| c == '[' || c == ']')
                .to_owned();
            let default_port = if tls.is_some() || scheme == "https" {
                2376
            } else {
                2375
            };
            let port = parsed.port().unwrap_or(default_port);
            let base_path = parsed.path().trim_end_matches('/').to_owned();
            Ok(EndpointTarget::Tcp {
                host,
                port,
                base_path,
                tls,
            })
        }
        "ssh" => {
            let parsed = Url::parse(trimmed)
                .map_err(|e| HostError::Unsupported(format!("{trimmed}: {e}")))?;
            let host = parsed
                .host_str()
                .ok_or_else(|| HostError::Unsupported(format!("{trimmed}: missing ssh host")))?
                .to_owned();
            if host.starts_with('-') {
                return Err(HostError::Unsupported(format!(
                    "{trimmed}: ssh host must not start with '-'"
                )));
            }
            let user = if parsed.username().is_empty() {
                None
            } else {
                let u = parsed.username().to_owned();
                if u.starts_with('-') {
                    return Err(HostError::Unsupported(format!(
                        "{trimmed}: ssh user must not start with '-'"
                    )));
                }
                Some(u)
            };
            if parsed.password().is_some() {
                return Err(HostError::Unsupported(
                    "ssh:// URI must not embed a password".to_owned(),
                ));
            }
            Ok(EndpointTarget::Ssh {
                user,
                host,
                port: parsed.port(),
                raw: trimmed.to_owned(),
            })
        }
        other => Err(HostError::Unsupported(format!(
            "unknown scheme {other:?} in {trimmed:?}"
        ))),
    }
}

/// Normalize a Windows named pipe address from a `npipe://` URI.
///
/// Accepts `//./pipe/docker_engine`, `/./pipe/docker_engine`, or `\\.\pipe\docker_engine`
/// and returns `\\.\pipe\docker_engine`.
pub fn normalize_npipe(rest: &str) -> Result<String, HostError> {
    let trimmed = rest.trim().trim_start_matches(['/', '\\']);
    if trimmed.is_empty() {
        return Err(HostError::Unsupported("empty npipe path".to_owned()));
    }
    let normalized = format!(r"\\{}", trimmed.replace('/', r"\"));
    if !normalized.to_ascii_lowercase().contains(r"\pipe\") {
        return Err(HostError::Unsupported(format!(
            "invalid Windows named pipe path: {normalized}"
        )));
    }
    Ok(normalized)
}

/// Build the `ssh` argv for an `ssh://` target (always separates options with `--`).
pub fn ssh_command_args(user: Option<&str>, host: &str, port: Option<u16>) -> Vec<String> {
    let mut args = vec![
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "ConnectTimeout=10".to_owned(),
        "-T".to_owned(),
    ];
    if let Some(p) = port {
        args.push("-p".to_owned());
        args.push(p.to_string());
    }
    let destination = match user {
        Some(u) => format!("{u}@{host}"),
        None => host.to_owned(),
    };
    args.push("--".to_owned());
    args.push(destination);
    args.push("docker".to_owned());
    args.push("system".to_owned());
    args.push("dial-stdio".to_owned());
    args
}

/// Check whether `HTTP_PROXY` / `HTTPS_PROXY` (with `NO_PROXY`) would proxy a TCP Docker target.
///
/// Mirrors Go `enginesession.proxied` / `golang.org/x/net/http/httpproxy`:
/// loopback addresses (`localhost`, `127.0.0.0/8`, `::1`) are never proxied, and `NO_PROXY`
/// supports hostnames, domain suffixes, and IPv4/IPv6 CIDRs.
pub fn check_not_proxied(target: &EndpointTarget, env: &ResolveEnv) -> Result<(), HostError> {
    let EndpointTarget::Tcp {
        host, port, tls, ..
    } = target
    else {
        return Ok(());
    };
    if is_loopback_host(host) {
        return Ok(());
    }
    let proxy_var = if tls.is_some() {
        env.get("HTTPS_PROXY").or_else(|| env.get("https_proxy"))
    } else {
        env.get("HTTP_PROXY").or_else(|| env.get("http_proxy"))
    };
    let Some(proxy) = proxy_var.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let no_proxy = env
        .get("NO_PROXY")
        .or_else(|| env.get("no_proxy"))
        .unwrap_or("");
    if matches_no_proxy(host, *port, no_proxy) {
        return Ok(());
    }
    Err(HostError::Proxied(format!(
        "{}: proxy ({}) would intercept Docker requests; add {host} to NO_PROXY",
        target.display_uri(),
        redact_proxy_url(proxy)
    )))
}

fn is_loopback_host(host: &str) -> bool {
    let lower = host
        .trim()
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return true;
    }
    lower
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn redact_proxy_url(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(mut u) => {
            if !u.username().is_empty() || u.password().is_some() {
                let _ = u.set_username("redacted");
                let _ = u.set_password(None);
            }
            u.to_string()
        }
        Err(_) => "<configured>".to_owned(),
    }
}

fn matches_no_proxy(host: &str, port: u16, no_proxy: &str) -> bool {
    let host_clean = host.trim().trim_matches(|c| c == '[' || c == ']');
    let host_lower = host_clean.to_ascii_lowercase();
    let host_ip = host_clean.parse::<std::net::IpAddr>().ok();
    for entry in no_proxy.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if entry == "*" {
            return true;
        }
        if let Some(ip) = host_ip
            && let Some((net_str, prefix_str)) = entry.split_once('/')
            && let (Ok(net_ip), Ok(prefix)) = (
                net_str.trim().parse::<std::net::IpAddr>(),
                prefix_str.trim().parse::<u8>(),
            )
            && cidr_contains(net_ip, prefix, ip)
        {
            return true;
        }
        let entry_lower = entry.to_ascii_lowercase();
        // Go's httpproxy splits "[v6]:port" and keeps a bare IP whole (net.SplitHostPort
        // in config.init, x/net/http/httpproxy/proxy.go:227-250).
        let bracketed = entry_lower
            .strip_prefix('[')
            .and_then(|rest| rest.split_once("]:"))
            .and_then(|(h, p)| p.parse::<u16>().ok().map(|p| (h, Some(p))));
        let (entry_host, entry_port) = if let Some(split) = bracketed {
            split
        } else if entry_lower.parse::<std::net::IpAddr>().is_ok() {
            (entry_lower.as_str(), None)
        } else {
            match entry_lower.rsplit_once(':') {
                Some((h, p)) if p.parse::<u16>().is_ok() => (h, p.parse::<u16>().ok()),
                _ => (entry_lower.as_str(), None),
            }
        };
        if let Some(ep) = entry_port
            && ep != port
        {
            continue;
        }
        // An IP entry matches the host's IP by value only (Go ipMatch.match, proxy.go:351-355).
        if let Ok(entry_ip) = entry_host.parse::<std::net::IpAddr>() {
            if host_ip == Some(entry_ip) {
                return true;
            }
            continue;
        }
        let clean = entry_host.trim_start_matches('.');
        if host_lower == clean || host_lower.ends_with(&format!(".{clean}")) {
            return true;
        }
    }
    false
}

fn cidr_contains(net: std::net::IpAddr, prefix: u8, addr: std::net::IpAddr) -> bool {
    match (net, addr) {
        (std::net::IpAddr::V4(n), std::net::IpAddr::V4(a)) if prefix <= 32 => {
            let mask = if prefix == 0 {
                0u32
            } else {
                !0u32 << (32 - prefix)
            };
            (u32::from(n) & mask) == (u32::from(a) & mask)
        }
        (std::net::IpAddr::V6(n), std::net::IpAddr::V6(a)) if prefix <= 128 => {
            let mask = if prefix == 0 {
                0u128
            } else {
                !0u128 << (128 - prefix)
            };
            (u128::from(n) & mask) == (u128::from(a) & mask)
        }
        _ => false,
    }
}

fn is_tcp_scheme(host: &str) -> bool {
    host.starts_with("tcp://") || host.starts_with("http://") || host.starts_with("https://")
}

fn env_tls(env: &ResolveEnv) -> Result<Option<TlsPaths>, HostError> {
    let verify = env
        .get("DOCKER_TLS_VERIFY")
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let Some(cert_dir) = env
        .get("DOCKER_CERT_PATH")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        // A deliberate, safer break from Go: its envTLS (enginesession/target.go:163-167)
        // speaks plain TCP when DOCKER_CERT_PATH is unset, even with DOCKER_TLS_VERIFY.
        // Here TLS verify takes the Docker CLI's default cert folder (DOCKER_CONFIG, else
        // ~/.docker) and refuses when its files are missing; never plain TCP.
        return if verify {
            default_verify_tls(env).map(Some)
        } else {
            Ok(None)
        };
    };
    let dir = PathBuf::from(cert_dir);
    let ca = dir.join("ca.pem");
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    if verify && !ca.exists() {
        return Err(HostError::InvalidTls(format!(
            "DOCKER_TLS_VERIFY is set but {} is missing",
            ca.display()
        )));
    }
    if cert.exists() != key.exists() {
        return Err(HostError::InvalidTls(
            "DOCKER_CERT_PATH has only one of cert.pem and key.pem".to_owned(),
        ));
    }
    Ok(Some(TlsPaths {
        ca: ca.exists().then_some(ca),
        cert: cert.exists().then_some(cert),
        key: key.exists().then_some(key),
        skip_verify: !verify,
    }))
}

/// TLS for DOCKER_TLS_VERIFY with no DOCKER_CERT_PATH: ca.pem, cert.pem and key.pem in
/// the Docker CLI's config folder, each readable, with the engine's certificate checked.
fn default_verify_tls(env: &ResolveEnv) -> Result<TlsPaths, HostError> {
    let dir = env
        .get("DOCKER_CONFIG")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| env.home.as_ref().map(|h| h.join(".docker")))
        .ok_or_else(|| {
            HostError::InvalidTls(
                "DOCKER_TLS_VERIFY is set, but DOCKER_CERT_PATH is not and there is no home folder to read ~/.docker from".to_owned(),
            )
        })?;
    let file = |base: &str| -> Result<PathBuf, HostError> {
        let path = dir.join(base);
        match std::fs::metadata(&path) {
            Ok(m) if m.is_file() && std::fs::File::open(&path).is_ok() => Ok(path),
            _ => Err(HostError::InvalidTls(format!(
                "DOCKER_TLS_VERIFY is set, but DOCKER_CERT_PATH is not and {} is missing or unreadable; set DOCKER_CERT_PATH or unset DOCKER_TLS_VERIFY",
                path.display()
            ))),
        }
    };
    Ok(TlsPaths {
        ca: Some(file("ca.pem")?),
        cert: Some(file("cert.pem")?),
        key: Some(file("key.pem")?),
        skip_verify: false,
    })
}

fn current_context(env: &ResolveEnv, config_dir: Option<&Path>) -> String {
    if let Some(ctx) = env
        .get("DOCKER_CONTEXT")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return ctx.to_owned();
    }
    let Some(dir) = config_dir else {
        return String::new();
    };
    let Ok(raw) = std::fs::read(dir.join("config.json")) else {
        return String::new();
    };
    #[derive(Deserialize)]
    struct DockerCliConfig {
        #[serde(default, rename = "currentContext")]
        current_context: String,
    }
    serde_json::from_slice::<DockerCliConfig>(&raw)
        .map(|c| c.current_context.trim().to_owned())
        .unwrap_or_default()
}

fn read_context_endpoint(config_dir: &Path, name: &str) -> Option<(String, Option<TlsPaths>)> {
    let mut hasher = Sha256::new();
    hasher.update(name.as_bytes());
    let id = hex::encode(hasher.finalize());
    let meta_path = config_dir
        .join("contexts")
        .join("meta")
        .join(&id)
        .join("meta.json");
    let raw = std::fs::read(meta_path).ok()?;

    #[derive(Deserialize)]
    struct ContextMeta {
        #[serde(default, rename = "Endpoints")]
        endpoints: ContextEndpoints,
    }
    #[derive(Deserialize, Default)]
    struct ContextEndpoints {
        #[serde(default)]
        docker: ContextDocker,
    }
    #[derive(Deserialize, Default)]
    struct ContextDocker {
        #[serde(default, rename = "Host")]
        host: String,
        #[serde(default, rename = "SkipTLSVerify")]
        skip_tls_verify: bool,
    }

    let meta: ContextMeta = serde_json::from_slice(&raw).ok()?;
    let host = meta.endpoints.docker.host.trim().to_owned();
    if host.is_empty() {
        return None;
    }
    let tls = if is_tcp_scheme(&host) {
        let tls_dir = config_dir
            .join("contexts")
            .join("tls")
            .join(&id)
            .join("docker");
        let file = |base: &str| {
            let p = tls_dir.join(base);
            p.exists().then_some(p)
        };
        let t = TlsPaths {
            ca: file("ca.pem"),
            cert: file("cert.pem"),
            key: file("key.pem"),
            skip_verify: meta.endpoints.docker.skip_tls_verify,
        };
        if t.is_empty() { None } else { Some(t) }
    } else {
        None
    };
    Some((host, tls))
}

fn fallback_socket(env: &ResolveEnv) -> PathBuf {
    if is_unix_socket(&env.default_socket) {
        return env.default_socket.clone();
    }
    for candidate in fallback_candidates(env) {
        if is_unix_socket(&candidate) {
            return candidate;
        }
    }
    env.default_socket.clone()
}

/// Return the ordered list of fallback Unix sockets to probe when `/var/run/docker.sock` is absent.
pub fn fallback_candidates(env: &ResolveEnv) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let colima = env
        .get("COLIMA_HOME")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| env.home.as_ref().map(|h| h.join(".colima")));
    if let Some(colima_dir) = colima {
        candidates.push(colima_dir.join("default").join("docker.sock"));
        candidates.push(colima_dir.join("docker.sock"));
        if let Ok(entries) = std::fs::read_dir(&colima_dir) {
            let mut profiles: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|e| e.path().join("docker.sock"))
                .filter(|p| p.exists())
                .collect();
            profiles.sort();
            candidates.extend(profiles);
        }
    }
    if let Some(home) = env.home.as_ref() {
        candidates.push(home.join(".docker").join("run").join("docker.sock"));
        candidates.push(home.join(".docker").join("desktop").join("docker.sock"));
    }
    if let Some(xdg) = env
        .get("XDG_RUNTIME_DIR")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        candidates.push(PathBuf::from(xdg).join("docker.sock"));
    }
    candidates
}

/// Return Podman rootless and rootful socket candidates.
pub fn podman_candidates(env: &ResolveEnv) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(xdg) = env
        .get("XDG_RUNTIME_DIR")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push(PathBuf::from(xdg).join("podman").join("podman.sock"));
    }
    out.push(PathBuf::from(DEFAULT_PODMAN_SOCKET));
    out
}

#[cfg(unix)]
fn is_unix_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(path)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_unix_socket(_path: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One Docker has one key however its address is written, and two never have the same.
    #[test]
    fn a_key_for_each_docker() {
        let key = |raw: &str| parse_host_uri(raw, None).unwrap().key();
        let same = [
            ["tcp://Host:2375", "tcp://host:2375/"],
            ["tcp://host", "http://host:2375"],
            [
                "unix:///var/run/docker.sock",
                "unix:///var//run/docker.sock",
            ],
            ["ssh://me@host:22", "ssh://me@HOST:22/"],
        ];
        for [one, other] in same {
            assert_eq!(key(one), key(other), "{one} {other}");
        }
        let others = [
            "tcp://host:2375",
            "tcp://host:2376",
            "tcp://host2:2375",
            "tcp://host:2375/base",
            "unix:///var/run/docker.sock",
            "unix:///run/docker.sock",
            "ssh://me@host",
            "ssh://me@host:22",
            "ssh://host",
            "ssh://me@host:2222",
        ];
        let mut keys: Vec<String> = others.map(key).to_vec();
        let mut tls = parse_host_uri("tcp://host:2375", None).unwrap();
        if let EndpointTarget::Tcp { tls, .. } = &mut tls {
            *tls = Some(TlsPaths::default());
        }
        keys.push(tls.key());
        let all = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), all, "{keys:?}");
    }

    #[test]
    fn resolves_docker_host_tcp_with_env_tls() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("ca.pem"), b"dummy-ca").unwrap();
        std::fs::write(tmp.path().join("cert.pem"), b"dummy-cert").unwrap();
        std::fs::write(tmp.path().join("key.pem"), b"dummy-key").unwrap();

        let mut env = ResolveEnv {
            default_socket: tmp.path().join("missing.sock"),
            ..ResolveEnv::default()
        };
        env.vars
            .insert("DOCKER_HOST".to_owned(), "tcp://10.0.0.5:2376".to_owned());
        env.vars.insert(
            "DOCKER_CERT_PATH".to_owned(),
            tmp.path().to_string_lossy().into_owned(),
        );
        env.vars
            .insert("DOCKER_TLS_VERIFY".to_owned(), "1".to_owned());
        env.vars
            .insert("DOCKER_API_VERSION".to_owned(), "1.45".to_owned());

        let ep = resolve_endpoint_with(&env).unwrap();
        assert!(ep.named);
        assert_eq!(ep.api_version, "1.45");
        assert!(ep.target.is_remote());
        match &ep.target {
            EndpointTarget::Tcp {
                host, port, tls, ..
            } => {
                assert_eq!(host, "10.0.0.5");
                assert_eq!(*port, 2376);
                let t = tls.as_ref().expect("tls present");
                assert!(!t.skip_verify);
                assert!(t.ca.is_some());
                assert!(t.cert.is_some());
                assert!(t.key.is_some());
                // Debug must never leak file paths or secrets
                let dbg = format!("{t:?}");
                assert!(!dbg.contains("ca.pem"), "debug leaked path: {dbg}");
                assert!(!dbg.contains("key.pem"), "debug leaked path: {dbg}");
            }
            other => panic!("expected Tcp, got {other:?}"),
        }
    }

    /// Go hostTarget keeps the port as written (enginesession/target.go:212-216), port 80
    /// included; only a missing port takes the default.
    #[test]
    fn tcp_endpoint_keeps_an_explicit_port_80() {
        for raw in ["tcp://10.0.0.5:80", "http://10.0.0.5:80"] {
            match parse_host_uri(raw, None).unwrap() {
                EndpointTarget::Tcp { host, port, .. } => {
                    assert_eq!(host, "10.0.0.5", "{raw}");
                    assert_eq!(port, 80, "{raw}");
                }
                other => panic!("expected Tcp, got {other:?}"),
            }
        }
        match parse_host_uri("tcp://[::1]:80/base/", None).unwrap() {
            EndpointTarget::Tcp {
                host,
                port,
                base_path,
                ..
            } => {
                assert_eq!(host, "::1");
                assert_eq!(port, 80);
                assert_eq!(base_path, "/base");
            }
            other => panic!("expected Tcp, got {other:?}"),
        }
        match parse_host_uri("tcp://10.0.0.5", None).unwrap() {
            EndpointTarget::Tcp { port, .. } => assert_eq!(port, 2375),
            other => panic!("expected Tcp, got {other:?}"),
        }
    }

    /// DOCKER_TLS_VERIFY without DOCKER_CERT_PATH never speaks plain TCP (a deliberate break
    /// from Go envTLS, enginesession/target.go:163-167): it takes ~/.docker's files, or refuses.
    #[test]
    fn tls_verify_without_cert_path_uses_docker_dir_or_refuses() {
        let tmp = tempfile::tempdir().unwrap();
        let docker_dir = tmp.path().join(".docker");
        std::fs::create_dir_all(&docker_dir).unwrap();
        let mut env = ResolveEnv {
            default_socket: tmp.path().join("missing.sock"),
            home: Some(tmp.path().to_path_buf()),
            ..ResolveEnv::default()
        };
        env.vars
            .insert("DOCKER_HOST".to_owned(), "tcp://10.0.0.5:2376".to_owned());
        env.vars
            .insert("DOCKER_TLS_VERIFY".to_owned(), "1".to_owned());

        // Files missing: refused, not plain TCP.
        let err = resolve_endpoint_with(&env).unwrap_err();
        assert!(matches!(err, HostError::InvalidTls(_)), "{err}");
        assert!(err.to_string().contains("ca.pem"), "{err}");

        // Only some files: still refused.
        let material = |tag: &str| format!("placeholder {tag} {}", std::process::id());
        std::fs::write(docker_dir.join("ca.pem"), material("ca")).unwrap();
        std::fs::write(docker_dir.join("cert.pem"), material("cert")).unwrap();
        let err = resolve_endpoint_with(&env).unwrap_err();
        assert!(err.to_string().contains("key.pem"), "{err}");

        // All three present: TLS with verification, from ~/.docker.
        std::fs::write(docker_dir.join("key.pem"), material("key")).unwrap();
        match resolve_endpoint_with(&env).unwrap().target {
            EndpointTarget::Tcp { tls: Some(t), .. } => {
                assert!(!t.skip_verify);
                assert_eq!(t.ca.as_deref(), Some(docker_dir.join("ca.pem").as_path()));
                assert_eq!(t.key.as_deref(), Some(docker_dir.join("key.pem").as_path()));
            }
            other => panic!("expected Tcp with TLS, got {other:?}"),
        }

        // DOCKER_TLS_VERIFY unset: Go's behaviour stays, plain TCP with no TLS.
        env.vars.remove("DOCKER_TLS_VERIFY");
        match resolve_endpoint_with(&env).unwrap().target {
            EndpointTarget::Tcp { tls, port, .. } => {
                assert!(tls.is_none());
                assert_eq!(port, 2376);
            }
            other => panic!("expected Tcp, got {other:?}"),
        }
    }

    #[test]
    fn https_without_tls_is_rejected() {
        let err = parse_host_uri("https://docker.example:2376", None).unwrap_err();
        assert!(matches!(err, HostError::MissingTls(_)));
    }

    #[test]
    fn resolves_named_context_and_ssh() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_dir = tmp.path().join(".docker");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            cfg_dir.join("config.json"),
            r#"{"currentContext":"remote-box"}"#,
        )
        .unwrap();
        let mut h = Sha256::new();
        h.update(b"remote-box");
        let id = hex::encode(h.finalize());
        let meta_dir = cfg_dir.join("contexts").join("meta").join(&id);
        std::fs::create_dir_all(&meta_dir).unwrap();
        std::fs::write(
            meta_dir.join("meta.json"),
            r#"{"Endpoints":{"docker":{"Host":"ssh://ops@192.0.2.10:2222"}}}"#,
        )
        .unwrap();

        let env = ResolveEnv {
            home: Some(tmp.path().to_path_buf()),
            default_socket: tmp.path().join("missing.sock"),
            ..ResolveEnv::default()
        };
        let ep = resolve_endpoint_with(&env).unwrap();
        assert!(ep.named);
        assert_eq!(ep.context, "remote-box");
        assert!(ep.target.is_remote());
        assert_eq!(ep.target.display_uri(), "ssh://ops@192.0.2.10:2222");
    }

    #[test]
    fn rejects_ssh_option_injection_and_builds_safe_argv() {
        assert!(parse_host_uri("ssh://-oProxyCommand=evil@host", None).is_err());
        assert!(parse_host_uri("ssh://-badhost", None).is_err());
        assert!(parse_host_uri("ssh://user:pass@host", None).is_err());

        let args = ssh_command_args(Some("ops"), "192.0.2.10", Some(2222));
        let sep_idx = args.iter().position(|a| a == "--").expect("missing --");
        assert_eq!(args[sep_idx + 1], "ops@192.0.2.10");
        assert_eq!(&args[sep_idx + 2..], &["docker", "system", "dial-stdio"]);
    }

    #[test]
    fn windows_defaults_to_npipe_and_normalizes_paths() {
        let env = ResolveEnv {
            is_windows: true,
            ..ResolveEnv::default()
        };
        let ep = resolve_endpoint_with(&env).unwrap();
        assert!(!ep.named);
        assert!(!ep.target.is_remote());
        assert_eq!(
            ep.target,
            EndpointTarget::Npipe {
                pipe_name: DEFAULT_WINDOWS_NPIPE.to_owned()
            }
        );

        let parsed = parse_host_uri("npipe:////./pipe/docker_engine", None).unwrap();
        assert_eq!(
            parsed,
            EndpointTarget::Npipe {
                pipe_name: r"\\.\pipe\docker_engine".to_owned()
            }
        );
        assert!(!parsed.is_remote());

        let remote_pipe = parse_host_uri("npipe:////remote-host/pipe/docker_engine", None).unwrap();
        assert!(remote_pipe.is_remote());
    }

    #[test]
    fn proxy_check_blocks_proxied_tcp_and_honors_no_proxy() {
        let target = parse_host_uri("tcp://10.0.0.5:2375", None).unwrap();
        let mut env = ResolveEnv::default();
        env.vars.insert(
            "HTTP_PROXY".to_owned(),
            "http://proxy.local:3128".to_owned(),
        );
        assert!(matches!(
            check_not_proxied(&target, &env),
            Err(HostError::Proxied(_))
        ));

        env.vars
            .insert("NO_PROXY".to_owned(), "localhost,10.0.0.0/8".to_owned());
        assert!(check_not_proxied(&target, &env).is_ok());

        // Loopback is never proxied even without NO_PROXY
        let loopback = parse_host_uri("tcp://127.0.0.1:2375", None).unwrap();
        let mut env_lb = ResolveEnv::default();
        env_lb.vars.insert(
            "HTTP_PROXY".to_owned(),
            "http://proxy.local:3128".to_owned(),
        );
        assert!(check_not_proxied(&loopback, &env_lb).is_ok());
    }

    /// Go's httpproxy reads bare and bracketed IPv6 NO_PROXY entries as IP matchers,
    /// compared by value with an optional port (x/net/http/httpproxy/proxy.go:227-250,
    /// :351-355).
    #[test]
    fn no_proxy_matches_bare_and_bracketed_ipv6() {
        let target = parse_host_uri("tcp://[fd00::5]:2375", None).unwrap();
        let with_no_proxy = |no_proxy: &str| {
            let mut env = ResolveEnv::default();
            env.vars.insert(
                "HTTP_PROXY".to_owned(),
                "http://proxy.local:3128".to_owned(),
            );
            env.vars.insert("NO_PROXY".to_owned(), no_proxy.to_owned());
            check_not_proxied(&target, &env)
        };
        for entry in ["fd00::5", "[fd00::5]:2375", "fd00:0::5", "FD00::5"] {
            assert!(with_no_proxy(entry).is_ok(), "{entry}");
        }
        for entry in ["[fd00::5]:2376", "fd00::6"] {
            assert!(
                matches!(with_no_proxy(entry), Err(HostError::Proxied(_))),
                "{entry}"
            );
        }
        assert!(matches_no_proxy("10.0.0.5", 2375, "10.0.0.5:2375"));
        assert!(!matches_no_proxy("10.0.0.5", 2375, "10.0.0.5:2376"));
        assert!(matches_no_proxy("10.0.0.5", 2375, "10.0.0.5"));
    }

    /// An engine with an ID has one folder at every address. One without an ID has one for each,
    /// and a link leads to the same one. Every system takes the name for a folder.
    #[test]
    fn a_folder_for_each_engine() {
        let at = |raw: &str| parse_host_uri(raw, None).unwrap();
        let (one, other) = (at("tcp://host:2375"), at("unix:///no/such.sock"));
        for id in ["AB12:CD34", "../x", "a/b"] {
            let folder = engine_folder(id, &one);
            assert_eq!(folder, engine_folder(id, &other));
            let hash = folder.strip_prefix("id-").unwrap();
            assert!(hash.len() == 64 && hash.chars().all(|c| c.is_ascii_alphanumeric()));
        }
        assert_ne!(engine_folder("a", &one), engine_folder("b", &one));
        assert!(engine_folder("", &one).starts_with("addr-"));
        assert_ne!(engine_folder("", &one), engine_folder("", &other));
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let [real, link] = ["real", "link"].map(|name| dir.path().join(name));
            std::fs::write(&real, "").unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let of = |path: &Path| engine_folder("", &EndpointTarget::Unix { path: path.into() });
            assert_eq!(of(&real), of(&link));
        }
    }
}
