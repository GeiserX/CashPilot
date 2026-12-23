//! Outbound proxy resolution (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`)
//! and tunnel dialing (`http://`, `https://`, `socks5://`, `socks5h://`) for `HttpClient`.
//!
//! Matches `httpx` environment semantics:
//! - `NO_PROXY` / `no_proxy` bypasses env proxies for matching hosts, domain suffixes,
//!   IPs, CIDRs, or `*`.
//! - When a proxy is selected and fails, the request fails immediately (never falls back
//!   to a direct connection).
//! - Proxy credentials are never included in error messages or logs.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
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
#[derive(Debug, Clone, Default)]
pub struct ProxyEnv {
    pub http_proxy: Option<String>,
    pub https_proxy: Option<String>,
    pub all_proxy: Option<String>,
    pub no_proxy: Option<String>,
}

impl ProxyEnv {
    /// Read standard proxy variables from the process environment (uppercase preferred,
    /// falling back to lowercase, matching httpx / urllib).
    pub fn from_process_env() -> Self {
        let get = |upper: &str, lower: &str| {
            std::env::var(upper)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| std::env::var(lower).ok().filter(|v| !v.trim().is_empty()))
        };
        Self {
            http_proxy: get("HTTP_PROXY", "http_proxy"),
            https_proxy: get("HTTPS_PROXY", "https_proxy"),
            all_proxy: get("ALL_PROXY", "all_proxy"),
            no_proxy: get("NO_PROXY", "no_proxy"),
        }
    }

    /// Resolve the proxy URL string for `target`, or `None` if direct.
    pub fn resolve_for(&self, target: &Url) -> Option<String> {
        let host = target.host_str()?;
        let port = target.port_or_known_default();
        if let Some(no_proxy) = self.no_proxy.as_deref()
            && matches_no_proxy(host, port, no_proxy)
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

#[derive(Debug, Clone)]
pub(crate) struct ParsedProxy {
    pub scheme: ProxyScheme,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl ParsedProxy {
    /// Parse a proxy URL without ever echoing credentials in errors.
    pub fn parse(raw: &str) -> Result<Self, HttpError> {
        let trimmed = raw.trim();
        let url =
            Url::parse(trimmed).map_err(|_| HttpError::InvalidUrl("invalid proxy URL".into()))?;
        let scheme = match url.scheme().to_ascii_lowercase().as_str() {
            "http" => ProxyScheme::Http,
            "https" => ProxyScheme::Https,
            "socks5" => ProxyScheme::Socks5,
            "socks5h" => ProxyScheme::Socks5h,
            other => {
                return Err(HttpError::InvalidUrl(format!(
                    "unsupported proxy scheme '{other}'"
                )));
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

/// Match `host` (and optional `port`) against a comma-separated `NO_PROXY` list.
pub fn matches_no_proxy(host: &str, port: Option<u16>, no_proxy: &str) -> bool {
    let target_host = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    let target_ip: Option<IpAddr> = target_host.parse().ok();

    for raw in no_proxy.split(',') {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        // Check CIDR entry (e.g. `10.0.0.0/8` or `fd00::/8`).
        if let Some((net_str, prefix_str)) = entry.split_once('/')
            && let (Some(ip), Ok(net_ip), Ok(prefix)) = (
                target_ip,
                net_str.trim().trim_matches(['[', ']']).parse::<IpAddr>(),
                prefix_str.trim().parse::<u8>(),
            )
            && ip_in_cidr(ip, net_ip, prefix)
        {
            return true;
        }
        // Split optional `:port` (handle IPv6 `[::1]:8080`).
        let (entry_host, entry_port) = split_host_port(entry);
        if let Some(ep) = entry_port
            && port != Some(ep)
        {
            continue;
        }
        let pattern = entry_host.trim_matches(['[', ']']).to_ascii_lowercase();
        if pattern.is_empty() {
            continue;
        }
        if let Some(suffix) = pattern.strip_prefix('.') {
            if target_host == suffix || target_host.ends_with(&format!(".{suffix}")) {
                return true;
            }
        } else if target_host == pattern || target_host.ends_with(&format!(".{pattern}")) {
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

fn ip_in_cidr(ip: IpAddr, net: IpAddr, prefix: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) if prefix <= 32 => {
            if prefix == 0 {
                return true;
            }
            let mask = u32::MAX << (32 - prefix);
            (u32::from(a) & mask) == (u32::from(b) & mask)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if prefix <= 128 => {
            if prefix == 0 {
                return true;
            }
            let mask = u128::MAX << (128 - prefix);
            (u128::from(a) & mask) == (u128::from(b) & mask)
        }
        _ => false,
    }
}

/// Dial an outbound stream to `proxy` (TCP, wrapped in TLS if `https://` proxy).
async fn dial_proxy_stream(
    proxy: &ParsedProxy,
    tls: &Arc<ClientConfig>,
) -> Result<TransportStream, HttpError> {
    let label = proxy.safe_label();
    let tcp = TcpStream::connect((proxy.host.as_str(), proxy.port))
        .await
        .map_err(|e| HttpError::Connect(format!("proxy {label}: {e}")))?;
    if proxy.scheme == ProxyScheme::Https {
        let server_name = ServerName::try_from(proxy.host.trim_matches(['[', ']']).to_owned())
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
    let mut tcp = TcpStream::connect((proxy.host.as_str(), proxy.port))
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

    // 2. CONNECT command
    let clean_host = target_host.trim_matches(['[', ']']);
    let mut cmd = vec![0x05, 0x01, 0x00];
    let resolved_ip: Option<IpAddr> = if proxy.scheme == ProxyScheme::Socks5h {
        clean_host.parse().ok()
    } else if let Ok(ip) = clean_host.parse::<IpAddr>() {
        Some(ip)
    } else {
        tokio::net::lookup_host((clean_host, target_port))
            .await
            .ok()
            .and_then(|mut it| it.next().map(|sa| sa.ip()))
    };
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
    let _ = (Ipv4Addr::UNSPECIFIED, Ipv6Addr::UNSPECIFIED);
    Ok(TransportStream::Tcp(tcp))
}
