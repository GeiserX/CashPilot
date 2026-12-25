//! Outbound proxy resolution (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`)
//! and tunnel dialing (`http://`, `https://`, `socks5://`, `socks5h://`) for `HttpClient`.
//!
//! Matches `httpx` environment semantics:
//! - `NO_PROXY` / `no_proxy` bypasses env proxies for matching hosts, domain suffixes,
//!   IPs, CIDRs, or `*`.
//! - When a proxy is selected and fails, the request fails immediately (never falls back
//!   to a direct connection).
//! - Proxy credentials are never included in error messages or logs.

use std::net::{IpAddr, Ipv6Addr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use url::Url;

use crate::transport::HttpError;

/// Unified async stream over plain TCP or TLS-to-proxy.
pub(crate) enum TransportStream {
    Tcp(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for TransportStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match &mut *self {
            Self::Tcp(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for TransportStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match &mut *self {
            Self::Tcp(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            Self::Tcp(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            Self::Tcp(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// Snapshot of proxy environment variables (for deterministic testing or live process env).
#[derive(Clone, Default)]
pub struct ProxyEnv {
    pub http_proxy: Option<String>,
    pub https_proxy: Option<String>,
    pub all_proxy: Option<String>,
    pub no_proxy: Option<String>,
    #[doc(hidden)]
    pub invalid_utf8: bool,
}

fn redact_proxy_url(raw: &str) -> String {
    match ParsedProxy::parse(raw) {
        Ok(p) => p.safe_label(),
        Err(_) => "<redacted>".to_owned(),
    }
}

impl std::fmt::Debug for ProxyEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyEnv")
            .field(
                "http_proxy",
                &self.http_proxy.as_deref().map(redact_proxy_url),
            )
            .field(
                "https_proxy",
                &self.https_proxy.as_deref().map(redact_proxy_url),
            )
            .field(
                "all_proxy",
                &self.all_proxy.as_deref().map(redact_proxy_url),
            )
            .field("no_proxy", &self.no_proxy)
            .finish()
    }
}

impl ProxyEnv {
    /// Read standard proxy variables using `httpx` precedence: lower-case wins over
    /// upper-case, and an explicit empty lower-case value turns that proxy off.
    pub fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::from_os_lookup(|k| lookup(k).map(std::ffi::OsString::from))
    }

    /// Read standard proxy variables from raw OS strings, flagging any non-UTF-8
    /// value so callers fail closed instead of treating it as unset.
    pub fn from_os_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<std::ffi::OsString>,
    {
        let mut invalid_utf8 = false;
        let mut get = |lower: &str, upper: &str| match lookup(lower) {
            Some(os) => match os.into_string() {
                Ok(v) => {
                    let t = v.trim().to_owned();
                    (!t.is_empty()).then_some(t)
                }
                Err(_) => {
                    invalid_utf8 = true;
                    None
                }
            },
            None => match lookup(upper) {
                Some(os) => match os.into_string() {
                    Ok(v) => {
                        let t = v.trim().to_owned();
                        (!t.is_empty()).then_some(t)
                    }
                    Err(_) => {
                        invalid_utf8 = true;
                        None
                    }
                },
                None => None,
            },
        };
        Self {
            http_proxy: get("http_proxy", "HTTP_PROXY"),
            https_proxy: get("https_proxy", "HTTPS_PROXY"),
            all_proxy: get("all_proxy", "ALL_PROXY"),
            no_proxy: get("no_proxy", "NO_PROXY"),
            invalid_utf8,
        }
    }

    /// Read standard proxy variables from the process environment (`httpx` rules).
    pub fn from_process_env() -> Self {
        Self::from_os_lookup(|k| std::env::var_os(k))
    }

    /// Resolve the proxy URL string for `target`, or `None` if direct.
    ///
    /// Matches `httpx` 0.28.1 mount resolution: builds one list containing the
    /// proxy mounts (`http://`, `https://`, `all://`) and the `NO_PROXY` entries
    /// (an identical key replaces the earlier entry in place), sorts stably by
    /// `URLPattern.priority` (explicit port, host length, scheme length), and
    /// takes the first matching entry.
    pub fn resolve_for(&self, target: &Url) -> Option<String> {
        let host = target.host_str()?;
        let target_host = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
        let target_scheme = target.scheme();
        let explicit_port = target.port();

        let mut raw_mounts: Vec<(String, Option<String>)> = Vec::new();
        let mut insert_mount = |key: String, value: Option<String>| {
            if let Some(existing) = raw_mounts.iter_mut().find(|(k, _)| *k == key) {
                existing.1 = value;
            } else {
                raw_mounts.push((key, value));
            }
        };

        if let Some(p) = &self.http_proxy {
            insert_mount("http://".to_owned(), Some(p.clone()));
        }
        if let Some(p) = &self.https_proxy {
            insert_mount("https://".to_owned(), Some(p.clone()));
        }
        if let Some(p) = &self.all_proxy {
            insert_mount("all://".to_owned(), Some(p.clone()));
        }

        if let Some(no_proxy) = self.no_proxy.as_deref() {
            for raw in no_proxy.split(',') {
                let entry = raw.trim();
                if entry == "*" {
                    return None;
                }
                if !entry.is_empty() {
                    insert_mount(no_proxy_entry_to_pattern(entry), None);
                }
            }
        }

        let mut mounts: Vec<(UrlPattern, Option<String>)> = raw_mounts
            .into_iter()
            .filter_map(|(k, v)| UrlPattern::parse(&k).map(|p| (p, v)))
            .collect();
        mounts.sort_by_key(|(pat, _)| pat.priority());

        for (pat, proxy) in mounts {
            if pat.matches(target_scheme, &target_host, explicit_port) {
                return proxy;
            }
        }
        None
    }

    /// Validate every configured proxy URL up front so unreadable or unsupported
    /// proxy settings fail closed instead of falling back to direct connections.
    pub fn validate(&self) -> Result<(), HttpError> {
        if self.invalid_utf8 {
            return Err(HttpError::InvalidUrl("invalid proxy URL".into()));
        }
        if self
            .no_proxy
            .as_deref()
            .is_some_and(|s| s.split(',').any(|e| e.trim() == "*"))
        {
            return Ok(());
        }
        for raw in [&self.http_proxy, &self.https_proxy, &self.all_proxy]
            .into_iter()
            .flatten()
        {
            let _ = parse_reqwest_proxy_url(raw)?;
        }
        Ok(())
    }
}

fn percent_encode_raw_userinfo(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%'
            && i + 2 < bytes.len()
            && hex_val(bytes[i + 1]).is_some()
            && hex_val(bytes[i + 2]).is_some()
        {
            out.push('%');
            out.push(bytes[i + 1] as char);
            out.push(bytes[i + 2] as char);
            i += 3;
            continue;
        }
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
        i += 1;
    }
    out
}

fn percent_encode_decoded_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Normalize raw special characters (`@`, `#`, `/`, `?`, space) in proxy userinfo before `Url::parse`
/// so passwords containing them work the same way as in `httpx` / 3.x, without misreading `@`
/// in a URL path after `host:port/`.
fn normalize_proxy_userinfo(normalized: &str) -> String {
    let Some((scheme, rest)) = normalized.split_once("://") else {
        return normalized.to_owned();
    };
    let Some(at_idx) = rest.rfind('@') else {
        return normalized.to_owned();
    };
    if let Some(slash_idx) = rest.find('/')
        && slash_idx < at_idx
    {
        // As in `httpx`, a readable `host:port` before the first `/` is the proxy itself.
        let head = &rest[..slash_idx];
        if !head.contains('@')
            && Url::parse(&format!("{scheme}://{head}"))
                .is_ok_and(|u| u.username().is_empty() && u.password().is_none())
        {
            return normalized.to_owned();
        }
    }
    let userinfo = &rest[..at_idx];
    let authority_tail = &rest[at_idx + 1..];
    let encoded_userinfo = match userinfo.split_once(':') {
        Some((user, pass)) => format!(
            "{}:{}",
            percent_encode_raw_userinfo(user),
            percent_encode_raw_userinfo(pass)
        ),
        None => percent_encode_raw_userinfo(userinfo),
    };
    format!("{scheme}://{encoded_userinfo}@{authority_tail}")
}

/// Parse and validate a proxy URL for `reqwest::Proxy`, rewriting `socks5://` to `socks5h://`
/// so DNS lookups stay at the proxy for both `socks5://` and `socks5h://` (`docs/configuration.md`).
pub fn parse_reqwest_proxy_url(raw: &str) -> Result<Url, HttpError> {
    let parsed = ParsedProxy::parse(raw)?;
    let scheme = match parsed.scheme {
        ProxyScheme::Http => "http",
        ProxyScheme::Https => "https",
        ProxyScheme::Socks5 | ProxyScheme::Socks5h => "socks5h",
    };
    let host = if parsed.host.contains(':') && !parsed.host.starts_with('[') {
        format!("[{}]", parsed.host)
    } else {
        parsed.host.clone()
    };
    let auth = match (parsed.username.as_deref(), parsed.password.as_deref()) {
        (Some(u), Some(p)) => format!(
            "{}:{}@",
            percent_encode_decoded_userinfo(u),
            percent_encode_decoded_userinfo(p)
        ),
        (Some(u), None) => format!("{}@", percent_encode_decoded_userinfo(u)),
        (None, Some(p)) => format!(":{}@", percent_encode_decoded_userinfo(p)),
        (None, None) => String::new(),
    };
    Url::parse(&format!("{scheme}://{auth}{host}:{}", parsed.port))
        .map_err(|_| HttpError::InvalidUrl("invalid proxy URL".into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProxyScheme {
    Http,
    Https,
    Socks5,
    Socks5h,
}

#[derive(Clone)]
pub(crate) struct ParsedProxy {
    pub scheme: ProxyScheme,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl std::fmt::Debug for ParsedProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParsedProxy")
            .field("scheme", &self.scheme)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("has_auth", &self.username.is_some())
            .finish()
    }
}

impl ParsedProxy {
    /// Parse a proxy URL without ever echoing credentials in errors.
    /// Prepends `http://` when no `://` scheme is present, matching `httpx`.
    pub fn parse(raw: &str) -> Result<Self, HttpError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains(['\r', '\n']) {
            return Err(HttpError::InvalidUrl("invalid proxy URL".into()));
        }
        let normalized = if trimmed.contains("://") {
            trimmed.to_owned()
        } else if trimmed.parse::<Ipv6Addr>().is_ok() {
            format!("http://[{trimmed}]")
        } else {
            format!("http://{trimmed}")
        };
        let normalized = normalize_proxy_userinfo(&normalized);
        let url = Url::parse(&normalized)
            .map_err(|_| HttpError::InvalidUrl("invalid proxy URL".into()))?;
        let scheme = match url.scheme().to_ascii_lowercase().as_str() {
            "http" => ProxyScheme::Http,
            "https" => ProxyScheme::Https,
            "socks5" => ProxyScheme::Socks5,
            "socks5h" => ProxyScheme::Socks5h,
            _ => {
                return Err(HttpError::InvalidUrl("unsupported proxy scheme".into()));
            }
        };
        let host = url
            .host_str()
            .ok_or_else(|| HttpError::InvalidUrl("proxy URL missing host".into()))?
            .to_owned();
        let default_port = match scheme {
            ProxyScheme::Http => 80,
            ProxyScheme::Https => 443,
            ProxyScheme::Socks5 | ProxyScheme::Socks5h => 1080,
        };
        let port = url.port().unwrap_or(default_port);
        let username = if !url.username().is_empty() || url.password().is_some() {
            Some(percent_decode(url.username()))
        } else {
            None
        };
        let password = url.password().map(percent_decode);
        Ok(Self {
            scheme,
            host,
            port,
            username,
            password,
        })
    }

    /// Safe display string without credentials (`scheme://host:port`).
    pub fn safe_label(&self) -> String {
        let s = match self.scheme {
            ProxyScheme::Http => "http",
            ProxyScheme::Https => "https",
            ProxyScheme::Socks5 => "socks5",
            ProxyScheme::Socks5h => "socks5h",
        };
        format!("{s}://{}:{}", self.host, self.port)
    }

    pub fn basic_auth_header(&self) -> Option<String> {
        let user = self.username.as_deref()?;
        let pass = self.password.as_deref().unwrap_or("");
        let raw = format!("{user}:{pass}");
        Some(format!("Basic {}", base64_encode(raw.as_bytes())))
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Match `host` (and optional explicit `port`) against a comma-separated `NO_PROXY` list
/// using `httpx` semantics.
pub fn matches_no_proxy(host: &str, port: Option<u16>, no_proxy: &str) -> bool {
    matches_no_proxy_with_scheme("", host, port, no_proxy)
}

fn is_ipv4_hostname(hostname: &str) -> bool {
    hostname
        .split('/')
        .next()
        .unwrap_or("")
        .parse::<std::net::Ipv4Addr>()
        .is_ok()
}

fn is_ipv6_hostname(hostname: &str) -> bool {
    hostname
        .split('/')
        .next()
        .unwrap_or("")
        .parse::<std::net::Ipv6Addr>()
        .is_ok()
}

/// Step 1 of `httpx._utils.get_environment_proxies`: convert one `NO_PROXY` entry into a
/// `URLPattern` string (`scheme://host[:port]`).
fn no_proxy_entry_to_pattern(hostname: &str) -> String {
    if hostname.contains("://") {
        hostname.to_owned()
    } else if is_ipv4_hostname(hostname) {
        format!("all://{hostname}")
    } else if is_ipv6_hostname(hostname) {
        format!("all://[{hostname}]")
    } else if hostname.eq_ignore_ascii_case("localhost") {
        format!("all://{hostname}")
    } else {
        format!("all://*{hostname}")
    }
}

struct UrlPattern {
    scheme: String,
    host: String,
    port: Option<u16>,
}

impl UrlPattern {
    /// Step 2 of `httpx._utils.URLPattern`: parse a pattern string into `(scheme, host, port)`.
    ///
    /// Entries that make `httpx` raise `InvalidURL` (for example bracketed IPv6 `[::1]`,
    /// which becomes `all://*[::1]`) return `None` and therefore never match.
    fn parse(pattern: &str) -> Option<Self> {
        let (raw_scheme, after_scheme) = pattern.split_once("://")?;
        let scheme_lc = raw_scheme.to_ascii_lowercase();
        let scheme = if scheme_lc == "all" {
            String::new()
        } else {
            scheme_lc
        };
        // Strip path/query/fragment from authority, then strip optional userinfo (`user:pw@`),
        // matching `httpx.URL`.
        let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
        let host_port = authority
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(authority);
        if host_port.is_empty() {
            return Some(Self {
                scheme,
                host: String::new(),
                port: None,
            });
        }
        // Bracketed IPv6 literal (`[::1]`, `[::1]:`, or `[::1]:8080`). Note that `*[::1]` does NOT
        // start with `[` and contains `[` / `]`, so it is rejected below as invalid, matching httpx.
        let (raw_host, port) = if let Some(rest) = host_port.strip_prefix('[') {
            let (h, tail) = rest.split_once(']')?;
            if h.parse::<std::net::Ipv6Addr>().is_err() {
                return None;
            }
            let port = if tail.is_empty() {
                None
            } else {
                let p_str = tail.strip_prefix(':')?;
                if p_str.is_empty() {
                    None
                } else {
                    Some(p_str.parse::<u16>().ok()?)
                }
            };
            (h.to_ascii_lowercase(), port)
        } else {
            if host_port.contains('[') || host_port.contains(']') {
                return None;
            }
            let (h, port) = if let Some((h, p_str)) = host_port.rsplit_once(':') {
                if h.contains(':') {
                    return None;
                }
                let p = if p_str.is_empty() {
                    None
                } else {
                    Some(p_str.parse::<u16>().ok()?)
                };
                (h, p)
            } else {
                (host_port, None)
            };
            let normalized_host = if h.is_ascii() {
                h.to_ascii_lowercase()
            } else if h.contains('*') {
                return None;
            } else {
                match url::Host::parse(h) {
                    Ok(url::Host::Domain(domain)) => domain,
                    _ => return None,
                }
            };
            (normalized_host, port)
        };
        // Drop the default port only after a lower-case scheme: httpx looks it up before it
        // lower-cases the scheme, so `HTTPS://host:443` keeps its port.
        let port = match (raw_scheme, port) {
            ("http", Some(80)) | ("https", Some(443)) => None,
            _ => port,
        };
        let host = if raw_host == "*" {
            String::new()
        } else {
            raw_host
        };
        Some(Self { scheme, host, port })
    }

    /// Priority tuple matching `httpx._utils.URLPattern.priority`:
    /// explicit port first, then longer host, then longer scheme.
    fn priority(&self) -> (u8, isize, isize) {
        let port_priority = u8::from(self.port.is_none());
        let host_priority = -(self.host.len() as isize);
        let scheme_priority = -(self.scheme.len() as isize);
        (port_priority, host_priority, scheme_priority)
    }

    fn matches(&self, target_scheme: &str, target_host: &str, target_port: Option<u16>) -> bool {
        if !self.scheme.is_empty() && !self.scheme.eq_ignore_ascii_case(target_scheme) {
            return false;
        }
        if !self.host.is_empty() {
            if let Some(domain) = self.host.strip_prefix("*.") {
                // `*.example.com` matches subdomains only, not `example.com`.
                if domain.is_empty() || !target_host.ends_with(&format!(".{domain}")) {
                    return false;
                }
            } else if let Some(domain) = self.host.strip_prefix('*') {
                // `*example.com` matches `example.com` and subdomains (not `notexample.com`).
                if target_host != domain && !target_host.ends_with(&format!(".{domain}")) {
                    return false;
                }
            } else if target_host != self.host {
                return false;
            }
        }
        if let Some(p) = self.port
            && target_port != Some(p)
        {
            return false;
        }
        true
    }
}

/// Match `(scheme, host, explicit_port)` against `NO_PROXY` using exact `httpx` semantics
/// (`get_environment_proxies` entry-to-pattern conversion + `URLPattern.matches`).
pub fn matches_no_proxy_with_scheme(
    scheme: &str,
    host: &str,
    explicit_port: Option<u16>,
    no_proxy: &str,
) -> bool {
    let trimmed = host.trim().trim_matches(['[', ']']);
    let target_host = if trimmed.is_ascii() {
        trimmed.to_ascii_lowercase()
    } else {
        match url::Host::parse(trimmed) {
            Ok(url::Host::Domain(domain)) => domain,
            _ => trimmed.to_ascii_lowercase(),
        }
    };

    for raw in no_proxy.split(',') {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        let pattern_str = no_proxy_entry_to_pattern(entry);
        if let Some(pat) = UrlPattern::parse(&pattern_str)
            && pat.matches(scheme, &target_host, explicit_port)
        {
            return true;
        }
    }
    false
}

/// Dial an outbound stream to `proxy` (TCP, wrapped in TLS if `https://` proxy).
async fn dial_proxy_stream(
    proxy: &ParsedProxy,
    tls: &Arc<ClientConfig>,
) -> Result<TransportStream, HttpError> {
    let label = proxy.safe_label();
    let dial_host = proxy.host.trim_matches(['[', ']']);
    let tcp = TcpStream::connect((dial_host, proxy.port))
        .await
        .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
    if proxy.scheme == ProxyScheme::Https {
        let server_name = ServerName::try_from(dial_host.to_owned())
            .map_err(|e| HttpError::Tls(format!("proxy {label}: {e}")))?;
        let connector = TlsConnector::from(Arc::clone(tls));
        let tls_stream = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| HttpError::Tls(format!("proxy {label}: {e}")))?;
        Ok(TransportStream::Tls(Box::new(tls_stream)))
    } else {
        Ok(TransportStream::Tcp(tcp))
    }
}

/// Connect through an HTTP/HTTPS proxy using `CONNECT target_host:target_port`.
pub(crate) async fn connect_http_tunnel(
    proxy: &ParsedProxy,
    target_host: &str,
    target_port: u16,
    tls: &Arc<ClientConfig>,
) -> Result<TransportStream, HttpError> {
    let label = proxy.safe_label();
    let mut stream = dial_proxy_stream(proxy, tls).await?;
    let authority = format!("{target_host}:{target_port}");
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = proxy.basic_auth_header() {
        req.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;

    // Read response headers up to `\r\n\r\n` (bounded to 16 KiB).
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while buf.len() < 16 * 1024 {
        let n = stream
            .read(&mut byte)
            .await
            .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
        if n == 0 {
            return Err(HttpError::Connect(format!(
                "proxy {label}: closed during CONNECT"
            )));
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    if !buf.ends_with(b"\r\n\r\n") {
        return Err(HttpError::Protocol(format!(
            "proxy {label}: CONNECT response headers too large"
        )));
    }
    let header_str = std::str::from_utf8(&buf)
        .map_err(|_| HttpError::Protocol(format!("proxy {label}: invalid CONNECT response")))?;
    let status_line = header_str.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status_code) {
        return Err(HttpError::Connect(format!(
            "proxy {label}: CONNECT rejected with HTTP {status_code}"
        )));
    }
    Ok(stream)
}

/// Connect through an HTTP/HTTPS proxy for a plain-HTTP target (absolute-form request).
pub(crate) async fn dial_http_proxy(
    proxy: &ParsedProxy,
    tls: &Arc<ClientConfig>,
) -> Result<TransportStream, HttpError> {
    dial_proxy_stream(proxy, tls).await
}

/// Connect through a SOCKS5 / SOCKS5h proxy (RFC 1928 + RFC 1929 username/password auth).
pub(crate) async fn connect_socks5(
    proxy: &ParsedProxy,
    target_host: &str,
    target_port: u16,
) -> Result<TransportStream, HttpError> {
    let label = proxy.safe_label();
    let dial_host = proxy.host.trim_matches(['[', ']']);
    let mut tcp = TcpStream::connect((dial_host, proxy.port))
        .await
        .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;

    // 1. Greeting
    let has_auth = proxy.username.is_some();
    let greeting: &[u8] = if has_auth {
        &[0x05, 0x02, 0x00, 0x02]
    } else {
        &[0x05, 0x01, 0x00]
    };
    tcp.write_all(greeting)
        .await
        .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
    let mut choice = [0u8; 2];
    tcp.read_exact(&mut choice)
        .await
        .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
    if choice[0] != 0x05 {
        return Err(HttpError::Protocol(format!(
            "proxy {label}: invalid SOCKS5 version"
        )));
    }
    match choice[1] {
        0x00 => {}
        0x02 if has_auth => {
            let user = proxy.username.as_deref().unwrap_or("").as_bytes();
            let pass = proxy.password.as_deref().unwrap_or("").as_bytes();
            if user.len() > 255 || pass.len() > 255 {
                return Err(HttpError::InvalidUrl(
                    "proxy credentials exceed SOCKS5 limit".into(),
                ));
            }
            let mut auth_msg = Vec::with_capacity(3 + user.len() + pass.len());
            auth_msg.push(0x01);
            auth_msg.push(user.len() as u8);
            auth_msg.extend_from_slice(user);
            auth_msg.push(pass.len() as u8);
            auth_msg.extend_from_slice(pass);
            tcp.write_all(&auth_msg)
                .await
                .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
            let mut auth_resp = [0u8; 2];
            tcp.read_exact(&mut auth_resp)
                .await
                .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
            if auth_resp[1] != 0x00 {
                return Err(HttpError::Connect(format!(
                    "proxy {label}: SOCKS5 authentication failed"
                )));
            }
        }
        _ => {
            return Err(HttpError::Connect(format!(
                "proxy {label}: SOCKS5 authentication method rejected"
            )));
        }
    }

    // 2. CONNECT command: both `socks5://` and `socks5h://` send domain names to the proxy
    //    so target hostnames are never leaked to the owner's local DNS resolver.
    let clean_host = target_host.trim_matches(['[', ']']);
    let mut cmd = vec![0x05, 0x01, 0x00];
    let resolved_ip: Option<IpAddr> = clean_host.parse().ok();
    match resolved_ip {
        Some(IpAddr::V4(v4)) => {
            cmd.push(0x01);
            cmd.extend_from_slice(&v4.octets());
        }
        Some(IpAddr::V6(v6)) => {
            cmd.push(0x04);
            cmd.extend_from_slice(&v6.octets());
        }
        None => {
            let hb = clean_host.as_bytes();
            if hb.len() > 255 {
                return Err(HttpError::InvalidUrl(
                    "target host too long for SOCKS5".into(),
                ));
            }
            cmd.push(0x03);
            cmd.push(hb.len() as u8);
            cmd.extend_from_slice(hb);
        }
    }
    cmd.extend_from_slice(&target_port.to_be_bytes());
    tcp.write_all(&cmd)
        .await
        .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;

    // 3. Reply
    let mut head = [0u8; 4];
    tcp.read_exact(&mut head)
        .await
        .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
    if head[0] != 0x05 || head[1] != 0x00 {
        return Err(HttpError::Connect(format!(
            "proxy {label}: SOCKS5 connect failed (code {})",
            head[1]
        )));
    }
    match head[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            tcp.read_exact(&mut skip)
                .await
                .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            tcp.read_exact(&mut len)
                .await
                .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
            let mut skip = vec![0u8; len[0] as usize + 2];
            tcp.read_exact(&mut skip)
                .await
                .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            tcp.read_exact(&mut skip)
                .await
                .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
        }
        _ => {
            return Err(HttpError::Protocol(format!(
                "proxy {label}: invalid SOCKS5 address type"
            )));
        }
    }
    Ok(TransportStream::Tcp(tcp))
}
