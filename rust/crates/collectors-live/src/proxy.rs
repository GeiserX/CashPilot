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
        let get = |lower: &str, upper: &str| match lookup(lower) {
            Some(v) => {
                let t = v.trim().to_owned();
                (!t.is_empty()).then_some(t)
            }
            None => lookup(upper)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty()),
        };
        Self {
            http_proxy: get("http_proxy", "HTTP_PROXY"),
            https_proxy: get("https_proxy", "HTTPS_PROXY"),
            all_proxy: get("all_proxy", "ALL_PROXY"),
            no_proxy: get("no_proxy", "NO_PROXY"),
        }
    }

    /// Read standard proxy variables from the process environment (`httpx` rules).
    pub fn from_process_env() -> Self {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Resolve the proxy URL string for `target`, or `None` if direct.
    pub fn resolve_for(&self, target: &Url) -> Option<String> {
        let host = target.host_str()?;
        let explicit_port = target.port();
        if let Some(no_proxy) = self.no_proxy.as_deref()
            && matches_no_proxy_with_scheme(target.scheme(), host, explicit_port, no_proxy)
        {
            return None;
        }
        match target.scheme() {
            "https" => self.https_proxy.clone().or_else(|| self.all_proxy.clone()),
            "http" => self.http_proxy.clone().or_else(|| self.all_proxy.clone()),
            _ => None,
        }
    }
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
        let normalized = if trimmed.contains("://") {
            trimmed.to_owned()
        } else if trimmed.parse::<Ipv6Addr>().is_ok() {
            format!("http://[{trimmed}]")
        } else {
            format!("http://{trimmed}")
        };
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
/// using `httpx` semantics (exact host, optional `:port`, `.domain` subdomains only,
/// optional `scheme://`, or `*`; CIDR ranges and bracketed IPv6 literals are not matched).
pub fn matches_no_proxy(host: &str, port: Option<u16>, no_proxy: &str) -> bool {
    matches_no_proxy_with_scheme("", host, port, no_proxy)
}

/// Match `(scheme, host, explicit_port)` against `NO_PROXY` using exact `httpx` semantics.
pub fn matches_no_proxy_with_scheme(
    scheme: &str,
    host: &str,
    explicit_port: Option<u16>,
    no_proxy: &str,
) -> bool {
    let target_host = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();

    for raw in no_proxy.split(',') {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        let rest = if let Some((entry_scheme, after)) = entry.split_once("://") {
            if scheme.is_empty() || !entry_scheme.eq_ignore_ascii_case(scheme) {
                continue;
            }
            after
        } else {
            entry
        };
        // CIDR ranges or path components do not match in httpx.
        if rest.contains('/') {
            continue;
        }
        // Bracketed IPv6 like `[::1]` is rejected as InvalidURL by httpx and never matches.
        if rest.starts_with('[') {
            continue;
        }
        let (entry_host, entry_port) = split_host_port(rest);
        if let Some(ep) = entry_port
            && explicit_port != Some(ep)
        {
            continue;
        }
        let pattern = entry_host.to_ascii_lowercase();
        if pattern.is_empty() {
            continue;
        }
        if let Some(suffix) = pattern.strip_prefix('.') {
            if !suffix.is_empty() && target_host.ends_with(&format!(".{suffix}")) {
                return true;
            }
        } else if pattern.contains('.') {
            if target_host == pattern || target_host.ends_with(&format!(".{pattern}")) {
                return true;
            }
        } else if target_host == pattern {
            return true;
        }
    }
    false
}

fn split_host_port(entry: &str) -> (&str, Option<u16>) {
    if let Some(rest) = entry.strip_prefix('[') {
        if let Some((host, tail)) = rest.split_once(']') {
            let port = tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
            return (host, port);
        }
        return (entry, None);
    }
    // Only split on `:` when there is a single colon (otherwise it's bare IPv6).
    if let Some((host, port_s)) = entry.rsplit_once(':')
        && !host.contains(':')
        && let Ok(p) = port_s.parse::<u16>()
    {
        return (host, Some(p));
    }
    (entry, None)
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
    let authority = if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };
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
