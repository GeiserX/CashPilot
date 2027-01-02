//! Narrow B17e fleet protocol seam, join parser (F06), failure explanations, and
//! Fleet API key management (**F31**).
//!
//! ## B17e seam
//! B17e (`fleet-tls`, `enrollment-api`, `heartbeat-api` updates) is not merged yet.
//! Rather than vendoring B17e crates, all outbound protocol calls go through
//! [`UpstreamTransport`], with [`HttpUpstreamTransport`] for live HTTP/HTTPS and
//! `FakeUpstreamTransport` for tests (`feature = "fakes"`). Wiring B17e's mTLS / pinned-cert client later
//! replaces only the transport implementation.

use crate::plain_http::{Clients, refused, server_address};
use base64::Engine;
use cashpilot_desktop_app::{
    BoxFuture, Keychain, KeychainBackendAdapter, address_without_login, shown_address,
    validate_server_url,
};
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_FLEET_KEY, FALLBACK_FLEET_KEY, KEYRING_SERVICE, KeychainBackend, KeychainError, Secret,
    read_secret, write_secret,
};
use cashpilot_fleet::refusal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::fs;
use std::path::Path;
use tokio_util::sync::CancellationToken;
use url::Url;

/// Feature flag the server includes in `HeartbeatResponse.features` when it supports
/// checked desktop commands (matches `cashpilot_fleet::COMMAND_FEATURE`).
pub const COMMAND_FEATURE: &str = cashpilot_fleet::COMMAND_FEATURE;

const BLOCK_URL_KEY: &str = "CASHPILOT_UI_URL";
const BLOCK_KEY_KEY: &str = "CASHPILOT_API_KEY";

/// Parsed join target (`url` + `key`). Custom `Debug` redacts `key`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct JoinTarget {
    pub url: String,
    pub key: String,
}

impl fmt::Debug for JoinTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinTarget")
            .field("url", &self.url)
            .field("key", &"<hidden>")
            .finish()
    }
}

/// Plain-language failure returned by join / heartbeat error classification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureExplanation {
    pub code: String,
    pub message: String,
}

/// Outbound heartbeat payload sent to `POST /api/workers/heartbeat`, in Go
/// `upstream.Payload`'s shape (`internal/upstream/upstream.go:50-153`): the same keys, the
/// same `null`s and the same order (go_heartbeat.json).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatPayload {
    pub name: String,
    #[serde(default)]
    pub url: String,
    pub client_id: String,
    /// The web server's phone re-key field; a Desktop never sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_client_id: Option<String>,
    #[serde(default)]
    pub containers: Vec<HeartbeatContainer>,
    #[serde(default)]
    pub apps: Vec<Value>,
    #[serde(default)]
    pub system_info: HeartbeatSystemInfo,
}

/// Go `upstream.Container`: an unread counter is `null`, never left out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatContainer {
    pub slug: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub container_id: String,
    #[serde(default = "default_instance", skip_serializing_if = "is_zero")]
    pub instance: i32,
    #[serde(default)]
    pub cpu_percent: Option<f64>,
    #[serde(default)]
    pub memory_mb: Option<f64>,
    #[serde(default)]
    pub net_rx_bytes: Option<u64>,
    #[serde(default)]
    pub net_tx_bytes: Option<u64>,
}

fn default_instance() -> i32 {
    1
}

fn is_zero(n: &i32) -> bool {
    *n == 0
}

/// Go `upstream.Proxied`: every field but the exit is always sent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatProxied {
    pub slug: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub container_id: String,
    #[serde(default)]
    pub tunnel_status: String,
    #[serde(default)]
    pub tunnel_container_id: String,
    #[serde(default)]
    pub tunnel_started_at: String,
    #[serde(default)]
    pub net_rx_bytes: Option<u64>,
    #[serde(default)]
    pub net_tx_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub exit_ip: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub exit_country: String,
}

/// Go `upstream.SystemInfo`. `proxied` is `null` when it could not be read and
/// `gpu_grants` is `null` when there are none, as Go sends them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatSystemInfo {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub os: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub arch: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hostname: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub device_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub egress_ip: String,
    #[serde(default)]
    pub proxied: Option<Vec<HeartbeatProxied>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub containers_listed: Option<bool>,
    #[serde(default)]
    pub gpu_grants: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earner_secrets: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub miners: Option<Value>,
}

/// Go `runtime.GOOS` for a Rust `std::env::consts::OS` (the heartbeat's `os`, Go
/// `upstream_client.go:664`).
pub fn go_os(rust_os: &str) -> &str {
    match rust_os {
        "macos" => "darwin",
        other => other,
    }
}

/// Go `runtime.GOARCH` for a Rust `std::env::consts::ARCH` (the heartbeat's `arch`,
/// Go `upstream_client.go:665`).
pub fn go_arch(rust_arch: &str) -> &str {
    match rust_arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        "powerpc64" => "ppc64",
        "loongarch64" => "loong64",
        other => other,
    }
}

/// Server reply to `POST /api/workers/heartbeat`. Custom `Debug` redacts `worker_key`.
#[derive(Clone, Default, PartialEq, Deserialize)]
pub struct HeartbeatResponse {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub worker_id: i64,
    #[serde(default)]
    pub worker_key: String,
    #[serde(default)]
    pub features: Vec<String>,
    /// Go `json.RawMessage` (upstream.go:168): `None` only when the key is absent. An
    /// explicit `null` is `Some(Value::Null)`, which [`parse_fleet_exits`] reads as a
    /// key that was sent.
    #[serde(default, deserialize_with = "present_value")]
    pub fleet_exits: Option<Value>,
    #[serde(default)]
    pub earnings: Option<Value>,
    #[serde(default)]
    pub earnings_account_ids: bool,
    #[serde(default)]
    pub client_id_merged: bool,
}

/// A field that is present decodes to `Some`, `null` included; `#[serde(default)]`
/// leaves an absent one `None`.
fn present_value<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

impl fmt::Debug for HeartbeatResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeartbeatResponse")
            .field("status", &self.status)
            .field("worker_id", &self.worker_id)
            .field(
                "worker_key",
                &if self.worker_key.is_empty() {
                    ""
                } else {
                    "<hidden>"
                },
            )
            .field("features", &self.features)
            .field("client_id_merged", &self.client_id_merged)
            .finish_non_exhaustive()
    }
}

/// Errors returned by [`UpstreamTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    Status {
        code: u16,
        body: String,
        is_json: bool,
    },
    NotCashPilot,
    Dns(String),
    Certificate(String),
    Redirect(String),
    InvalidAddress(String),
    Unreachable(String),
    Cancelled,
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status { code, .. } => write!(f, "server returned HTTP {code}"),
            Self::NotCashPilot => f.write_str("response is not from a CashPilotClub server"),
            Self::Dns(m) => write!(f, "DNS lookup failed: {m}"),
            Self::Certificate(m) => write!(f, "TLS certificate error: {m}"),
            Self::Redirect(m) => write!(f, "refusing a redirect: {m}"),
            Self::InvalidAddress(m) => write!(f, "refusing to contact address: {m}"),
            Self::Unreachable(m) => write!(f, "server unreachable: {m}"),
            Self::Cancelled => f.write_str("request cancelled"),
        }
    }
}

impl std::error::Error for TransportError {}

/// Narrow B17e seam for outbound upstream heartbeats.
pub trait UpstreamTransport: Send + Sync {
    fn send_heartbeat<'a>(
        &'a self,
        server_url: &'a str,
        token: &'a str,
        payload: &'a HeartbeatPayload,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>>;

    /// Hand the server a part of the earnings that this computer recorded. Without an own
    /// version it is as with a server that is too old for them.
    fn send_history<'a>(
        &'a self,
        _server_url: &'a str,
        _token: &'a str,
        _payload: &'a Value,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Value, TransportError>> {
        Box::pin(async {
            Err(TransportError::Status {
                code: 404,
                body: String::new(),
                is_json: false,
            })
        })
    }
}

/// Live HTTP/HTTPS implementation of [`UpstreamTransport`] with redirect refusal (SSRF guard).
/// Go `Client.Send` reads at most this much of a heartbeat reply
/// (`io.LimitReader(resp.Body, 1<<20)`, internal/upstream/upstream.go:385).
pub const HEARTBEAT_MAX_REPLY: usize = 1 << 20;

pub struct HttpUpstreamTransport {
    clients: Clients,
}

fn server_client() -> reqwest::ClientBuilder {
    http_client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(30))
}

impl Default for HttpUpstreamTransport {
    fn default() -> Self {
        Self::new()
    }
}

/// A `reqwest` client builder with TLS from rustls on the `ring` provider, the one
/// crypto provider this workspace builds, and the platform's own root store (Go
/// `net/http` trusts the system roots too). Every HTTP client of this crate starts
/// here: a heartbeat or a join to an `https://` server must be able to connect.
pub fn http_client_builder() -> reqwest::ClientBuilder {
    static PROVIDER: std::sync::Once = std::sync::Once::new();
    PROVIDER.call_once(|| {
        // Err means another provider is already the process default; keep it. rustls
        // marks `ring` deprecated for lacking post-quantum key exchange; it stays the
        // one provider here, as in `fleet-tls`.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let _ = provider.install_default();
    });
    reqwest::Client::builder()
}

impl HttpUpstreamTransport {
    pub fn new() -> Self {
        let clients = Clients::new(server_client, server_address).expect("reqwest client builder");
        Self { clients }
    }
}

impl HttpUpstreamTransport {
    /// Post `sent` to `path` of the server, and give the body of its 200.
    async fn post<T: Serialize + Sync>(
        &self,
        server_url: &str,
        path: &str,
        token: &str,
        sent: &T,
        cancel: CancellationToken,
    ) -> Result<Vec<u8>, TransportError> {
        if cancel.is_cancelled() {
            return Err(TransportError::Cancelled);
        }
        if let Err(reason) = validate_server_url(server_url) {
            return Err(TransportError::InvalidAddress(reason));
        }
        // An older version accepted an address with a user name and password. Go never
        // sends them, because the request has its own key. `reqwest` would send both, and
        // a server could then read the wrong one.
        let server = address_without_login(server_url.trim());
        let endpoint = format!("{}{path}", server.trim_end_matches('/'));
        let req = self
            .clients
            .of(&endpoint)
            .post(&endpoint)
            .bearer_auth(token)
            // `explain_status` knows the English texts of a server.
            .header(reqwest::header::ACCEPT_LANGUAGE, "en")
            .json(sent)
            .send();

        // Go `http.NewRequestWithContext` (upstream.go:366): the context covers the
        // reply body too, so a server that sends its headers and then stalls cannot
        // keep a cancelled heartbeat (and `stop_upstream`) waiting.
        let exchange = async {
            let resp = req.await.map_err(classify_reqwest_error)?;
            let status = resp.status().as_u16();
            if (300..400).contains(&status) {
                return Err(TransportError::Redirect(format!("HTTP {status}")));
            }
            let is_json = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));
            // Go reads at most 1 MiB of the reply and drops the rest (upstream.go:383-385).
            let mut resp = resp;
            let raw = match read_at_most(&mut resp, HEARTBEAT_MAX_REPLY).await {
                Ok(raw) => raw,
                // The status already came: a refusal whose body breaks off loses
                // only its text, and a 401 still suspends the key. A 200 whose
                // body cannot be read is a failure.
                Err(_) if status != 200 => Vec::new(),
                Err(e) => return Err(TransportError::Unreachable(e.to_string())),
            };
            Ok((status, is_json, raw))
        };
        let (status, is_json, raw) = tokio::select! {
            _ = cancel.cancelled() => return Err(TransportError::Cancelled),
            res = exchange => res?,
        };
        let body = String::from_utf8_lossy(&raw).into_owned();

        // Go accepts only 200 OK (upstream.go:392); any other status is an error.
        if status != 200 {
            return Err(TransportError::Status {
                code: status,
                body,
                is_json,
            });
        }
        Ok(raw)
    }
}

impl UpstreamTransport for HttpUpstreamTransport {
    fn send_heartbeat<'a>(
        &'a self,
        server_url: &'a str,
        token: &'a str,
        payload: &'a HeartbeatPayload,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>> {
        Box::pin(async move {
            let path = "/api/workers/heartbeat";
            let raw = self.post(server_url, path, token, payload, cancel).await?;
            serde_json::from_slice(&raw).map_err(|_| TransportError::NotCashPilot)
        })
    }

    fn send_history<'a>(
        &'a self,
        server_url: &'a str,
        token: &'a str,
        payload: &'a Value,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Value, TransportError>> {
        Box::pin(async move {
            let path = "/api/workers/earnings-import";
            let raw = self.post(server_url, path, token, payload, cancel).await?;
            serde_json::from_slice(&raw).map_err(|_| TransportError::NotCashPilot)
        })
    }
}

/// Read at most `max` bytes of a reply body and drop the rest, as Go
/// `io.ReadAll(io.LimitReader(body, max))` does. It stops reading once `max` bytes
/// came, so a peer cannot make this side buffer more.
pub(crate) async fn read_at_most(
    resp: &mut reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, reqwest::Error> {
    let mut out = Vec::new();
    while out.len() < max {
        let Some(chunk) = resp.chunk().await? else {
            break;
        };
        let room = max - out.len();
        out.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    Ok(out)
}

/// Go `Explain` tells the kinds apart by the error's type (`*net.DNSError`, the x509
/// and TLS certificate errors; `internal/upstream/join.go:148-172`). Here the kind is
/// read from the error's causes, never from its own text, which carries the request
/// URL: a word in the address must not change the kind.
pub(crate) fn classify_reqwest_error(err: reqwest::Error) -> TransportError {
    // `explain_address` tells the first by "plain http", as for a written address.
    if let Some(why) = refused(&err) {
        return TransportError::InvalidAddress(why.to_string());
    }
    let msg = err.to_string();
    let mut dns = false;
    let mut certificate = false;
    let mut cause = std::error::Error::source(&err);
    while let Some(c) = cause {
        if let Some(tls) = c.downcast_ref::<rustls::Error>() {
            certificate |= matches!(
                tls,
                rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented
            );
        }
        let text = c.to_string().to_ascii_lowercase();
        dns |= text.starts_with("dns error") || text.contains("failed to lookup address");
        certificate |= text.contains("invalid peer certificate");
        cause = c.source();
    }
    if dns {
        TransportError::Dns(msg)
    } else if certificate {
        TransportError::Certificate(msg)
    } else {
        TransportError::Unreachable(msg)
    }
}

/// In-memory fake [`UpstreamTransport`] for tests.
#[cfg(any(test, feature = "fakes"))]
pub struct FakeUpstreamTransport {
    inner: std::sync::Mutex<FakeUpstreamState>,
}

#[cfg(any(test, feature = "fakes"))]
struct FakeUpstreamState {
    replies: std::collections::VecDeque<Result<HeartbeatResponse, TransportError>>,
    default_reply: Result<HeartbeatResponse, TransportError>,
    sent: Vec<(String, HeartbeatPayload, bool)>, // (server_url, payload, had_token)
}

#[cfg(any(test, feature = "fakes"))]
impl Default for FakeUpstreamTransport {
    fn default() -> Self {
        Self::ok(HeartbeatResponse {
            status: "ok".to_owned(),
            worker_id: 1,
            worker_key: "issued-worker-key-1".to_owned(),
            features: vec![COMMAND_FEATURE.to_owned()],
            ..HeartbeatResponse::default()
        })
    }
}

#[cfg(any(test, feature = "fakes"))]
impl FakeUpstreamTransport {
    pub fn ok(resp: HeartbeatResponse) -> Self {
        Self {
            inner: std::sync::Mutex::new(FakeUpstreamState {
                replies: std::collections::VecDeque::new(),
                default_reply: Ok(resp),
                sent: Vec::new(),
            }),
        }
    }

    pub fn failing(err: TransportError) -> Self {
        Self {
            inner: std::sync::Mutex::new(FakeUpstreamState {
                replies: std::collections::VecDeque::new(),
                default_reply: Err(err),
                sent: Vec::new(),
            }),
        }
    }

    pub fn push_reply(&self, reply: Result<HeartbeatResponse, TransportError>) {
        self.inner.lock().unwrap().replies.push_back(reply);
    }

    pub fn set_default(&self, reply: Result<HeartbeatResponse, TransportError>) {
        self.inner.lock().unwrap().default_reply = reply;
    }

    pub fn sent_payloads(&self) -> Vec<(String, HeartbeatPayload)> {
        self.inner
            .lock()
            .unwrap()
            .sent
            .iter()
            .map(|(u, p, _)| (u.clone(), p.clone()))
            .collect()
    }
}

#[cfg(any(test, feature = "fakes"))]
impl UpstreamTransport for FakeUpstreamTransport {
    fn send_heartbeat<'a>(
        &'a self,
        server_url: &'a str,
        token: &'a str,
        payload: &'a HeartbeatPayload,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(TransportError::Cancelled);
            }
            let mut st = self.inner.lock().unwrap();
            st.sent
                .push((server_url.to_owned(), payload.clone(), !token.is_empty()));
            if let Some(next) = st.replies.pop_front() {
                next
            } else {
                st.default_reply.clone()
            }
        })
    }
}

/// Parse the "Add a box" block or separate URL/key fields (matches Go `upstream.ParseJoin`).
pub fn parse_join(block: &str, field_url: &str, field_key: &str) -> Result<JoinTarget, String> {
    let mut url = clean_value(field_url);
    let mut key = clean_value(field_key);

    if !block.trim().is_empty() {
        let (u, k, found) = parse_block(block);
        if !found {
            return Err(
                "Paste the lines containing CASHPILOT_UI_URL and CASHPILOT_API_KEY.".to_owned(),
            );
        }
        if !u.is_empty() {
            url = u;
        }
        if !k.is_empty() {
            key = k;
        }
    }
    if url.is_empty() {
        return Err(
            "Enter the CashPilotClub server address (CASHPILOT_UI_URL, for example http://192.168.1.10:8080)."
                .to_owned(),
        );
    }
    if key.is_empty() {
        return Err("Enter the fleet key (CASHPILOT_API_KEY).".to_owned());
    }
    if is_hidden_key(&key) {
        return Err(
            "Reveal and copy the actual fleet key instead of the hidden placeholder.".to_owned(),
        );
    }
    if key.chars().any(|c| matches!(c, ' ' | '\t' | '\r' | '\n')) {
        return Err("The fleet key must not contain spaces or line breaks.".to_owned());
    }
    let normalized = normalize_url(&url)?;
    Ok(JoinTarget {
        url: normalized,
        key,
    })
}

fn parse_block(block: &str) -> (String, String, bool) {
    let mut server_url = String::new();
    let mut key = String::new();
    let mut found = false;
    for raw_line in block.split(['\n', '\r']) {
        let mut line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("- ") {
            line = rest;
        }
        if let Some(rest) = line.strip_prefix("export ") {
            line = rest;
        }
        line = line.trim();
        // The name ends at the first `=` or `:`, so a value may hold the other one
        // (`CASHPILOT_API_KEY: "a=b"`). Go takes `=` anywhere first
        // (`internal/upstream/join.go:82-89`) and then finds no name in that line.
        let pair = match line.find(['=', ':']) {
            Some(at) if line.as_bytes()[at] == b'=' => Some((&line[..at], &line[at + 1..])),
            // "CASHPILOT_UI_URL: http://x" is a name; "http://x" alone is not.
            Some(at) if !line[..at].contains('/') => Some((&line[..at], &line[at + 1..])),
            _ => None,
        };
        if let Some((name, value)) = pair {
            match clean_value(name).to_ascii_uppercase().as_str() {
                BLOCK_URL_KEY => {
                    server_url = clean_value(value);
                    found = true;
                }
                BLOCK_KEY_KEY => {
                    key = clean_value(value);
                    found = true;
                }
                _ => {}
            }
        }
    }
    (server_url, key, found)
}

fn clean_value(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
    {
        v[1..v.len() - 1].trim().to_owned()
    } else {
        v.to_owned()
    }
}

fn is_hidden_key(k: &str) -> bool {
    k.contains('•') || k.starts_with('(')
}

fn normalize_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let candidate = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    };
    let bad = || {
        "Enter a valid web address such as http://192.168.1.10:8080 or https://cashpilot.example.com."
            .to_owned()
    };
    let parsed = Url::parse(&candidate).map_err(|_| bad())?;
    let host = parsed.host_str().ok_or_else(bad)?;
    if host.is_empty() || host.contains(' ') || host.contains('\t') {
        return Err(bad());
    }
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(bad());
    }
    if parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(bad());
    }
    // Go keeps `u.String()`: the scheme lowercased, the host's case and an explicit
    // default port as typed (join.go:119-136). The `url` crate would lowercase the host
    // and drop `:80`, and the desktop app's check of the published address would then
    // not match the address it asked for.
    let (scheme, rest) = candidate.split_once("://").ok_or_else(bad)?;
    Ok(format!("{}://{rest}", scheme.to_ascii_lowercase())
        .trim_end_matches('/')
        .to_owned())
}

/// Extract host (with port if present) from a server URL (matches Go `upstream.Host`).
pub fn server_host(server_url: &str) -> String {
    if let Ok(parsed) = Url::parse(server_url)
        && let Some(host) = parsed.host_str()
    {
        return match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
    }
    // The window and the messages show this text.
    shown_address(server_url)
}

/// Choose the bearer token to present on a heartbeat (matches Go `upstream.AuthToken`).
pub fn auth_token<'a>(worker_key: &'a str, enrolment_key: &'a str) -> &'a str {
    let w = worker_key.trim();
    if !w.is_empty() {
        w
    } else {
        enrolment_key.trim()
    }
}

/// Reports whether `features` includes `desktop_commands` (matches Go `upstream.TakesCommands`).
pub fn takes_commands(features: &[String]) -> bool {
    features.iter().any(|f| f == COMMAND_FEATURE)
}

/// Reports whether this worker is confirmed (has its own key and server did not reissue one).
pub fn is_confirmed(worker_key: &str, reply_worker_key: &str) -> bool {
    !worker_key.trim().is_empty() && reply_worker_key.trim().is_empty()
}

/// Explain a [`TransportError`] into a plain-language [`FailureExplanation`] (matches Go `upstream.Explain`).
pub fn explain_error(err: &TransportError, host: &str, name: &str) -> FailureExplanation {
    match err {
        TransportError::Status {
            code,
            body,
            is_json,
        } => explain_status(*code, body, *is_json, name),
        TransportError::NotCashPilot => FailureExplanation {
            code: "not-cashpilot".to_owned(),
            message: "That address did not answer like a CashPilotClub server.".to_owned(),
        },
        TransportError::Dns(_) => FailureExplanation {
            code: "dns".to_owned(),
            message: format!("Could not resolve {host}."),
        },
        TransportError::Certificate(_) => FailureExplanation {
            code: "certificate".to_owned(),
            message: format!("Could not verify the TLS certificate of {host}."),
        },
        TransportError::Redirect(_) => FailureExplanation {
            code: "address".to_owned(),
            message: format!("{host} redirected the request; enter its final address."),
        },
        TransportError::InvalidAddress(reason) => explain_address(reason),
        TransportError::Unreachable(_) | TransportError::Cancelled => FailureExplanation {
            code: "unreachable".to_owned(),
            message: format!("Could not reach {host}."),
        },
    }
}

pub fn explain_address(reason: &str) -> FailureExplanation {
    if reason.contains("plain http") {
        FailureExplanation {
            code: "address".to_owned(),
            message: "Use https:// for addresses outside your private LAN or Tailscale.".to_owned(),
        }
    } else {
        FailureExplanation {
            code: "address".to_owned(),
            message: "That server address is not allowed.".to_owned(),
        }
    }
}

fn explain_status(code: u16, body: &str, is_json: bool, name: &str) -> FailureExplanation {
    let lower = body.to_ascii_lowercase();
    if lower.contains("cashpilot desktop") || lower.contains("cashpilotclub desktop") {
        return FailureExplanation {
            code: "desktop".to_owned(),
            message: "That address is another CashPilotClub Desktop, not a CashPilotClub server."
                .to_owned(),
        };
    }
    let says = |sentence: &str| lower.contains(&sentence.to_ascii_lowercase());
    // The constants are the words of a 4.0 server, the last two those of a 3.x or 4.1 server.
    if code == 401
        && (says(refusal::WORKER_KEY)
            || says(refusal::ENROLLMENT)
            || says("per-worker key")
            || says("enrollment was never completed"))
    {
        return FailureExplanation {
            code: "already-joined".to_owned(),
            message: format!(
                "{name} is already enrolled on that server; remove it there before joining again."
            ),
        };
    }
    if code == 401 || code == 403 {
        return FailureExplanation {
            code: "key-refused".to_owned(),
            message: "The server refused the fleet key.".to_owned(),
        };
    }
    if code == 503 && says(refusal::NO_FLEET_KEY) {
        return FailureExplanation {
            code: "no-fleet-key".to_owned(),
            message: "The server has no CASHPILOT_API_KEY configured.".to_owned(),
        };
    }
    if matches!(code, 404 | 405 | 422) && is_json {
        return FailureExplanation {
            code: "too-old".to_owned(),
            message: "That CashPilotClub server version is too old for this Desktop.".to_owned(),
        };
    }
    if code >= 500 {
        return FailureExplanation {
            code: "server-error".to_owned(),
            message: format!("The server returned an error (HTTP {code})."),
        };
    }
    FailureExplanation {
        code: "not-cashpilot".to_owned(),
        message: "That address did not answer like a CashPilotClub server.".to_owned(),
    }
}

/// **F31**: Ensure a fleet API key exists for this Desktop's hub, delegating to
/// `cashpilot_desktop_runtime::keychain::{read_secret, write_secret}` via B19a's
/// [`KeychainBackendAdapter`] (matching `desktop-app/src/app.rs::ensure_fleet_api_key`).
///
/// Refuses with an error when the OS keychain is locked or unavailable (`LockedOrDenied` /
/// `NoLogonSession` 1312) — NEVER mints a replacement key when the keychain cannot be read,
/// never mutates existing fallback files on read, and never touches legacy 1.x `fleetApiKey`
/// markers (handled by `detect_desktop_1x`).
///
/// The fleet key's keychain entry is shared by every data folder of the OS account, so
/// the read, the mint and the write run under the account-wide keychain lock
/// ([`Keychain::account_lock_path`], the lock the desktop app takes for the same entry).
/// Two first callers then return the same key. When the lock cannot be located
/// (`Err`), no key is minted. A keychain that reports `Ok(None)` is private to this
/// process (an in-memory fake, per the trait), so its key is minted without a lock;
/// the OS keychain always reports `Some`.
pub fn ensure_fleet_api_key(app_dir: &Path, keychain: &dyn Keychain) -> Result<Secret, String> {
    fs::create_dir_all(app_dir).map_err(|e| format!("create app_dir: {e}"))?;
    let account_lock = match keychain.account_lock_path() {
        Ok(Some(path)) => Some(
            cashpilot_desktop_firewall::file_lock::acquire_blocking(
                &path,
                cashpilot_desktop_firewall::file_lock::LOCK_WAIT,
            )
            .map_err(|e| format!("could not lock the shared keychain entries: {e}"))?,
        ),
        Ok(None) => None,
        Err(e) => {
            return Err(format!(
                "cannot lock the keychain entries shared by every data folder: {e}"
            ));
        }
    };
    let res = ensure_fleet_api_key_locked(app_dir, keychain);
    if let Some(lock) = account_lock {
        let _ = lock.unlock();
    }
    res
}

/// Go `FleetKey` (`internal/config/config.go:684-702`): the shared entry first, then
/// this folder's fallback file, whatever the shared read said; only then may a key be
/// minted. The mint follows the desktop app's policy (`desktop-app/src/app.rs`,
/// `ensure_fleet_api_key`): only a confirmed missing shared entry may receive the new
/// key. A read error on an optional keychain may hide another folder's key, so the new
/// key then goes to this folder's fallback file only; any other read error refuses.
fn ensure_fleet_api_key_locked(app_dir: &Path, keychain: &dyn Keychain) -> Result<Secret, String> {
    let adapter = KeychainBackendAdapter(keychain);
    let read_err = match adapter.get(KEYRING_SERVICE, ACCOUNT_FLEET_KEY) {
        Ok(secret) if !secret.expose().trim().is_empty() => {
            return Ok(Secret::new(secret.expose().trim().to_owned()));
        }
        Ok(_) | Err(KeychainError::NotFound) => None,
        Err(err) => Some(err),
    };
    if let Some(secret) = read_secret(
        &FallbackOnly,
        app_dir,
        ACCOUNT_FLEET_KEY,
        FALLBACK_FLEET_KEY,
    )
    .map_err(|e| e.to_string())?
    {
        let val = secret.expose().trim().to_owned();
        if !val.is_empty() {
            return Ok(Secret::new(val));
        }
    }
    let shared_absent = match read_err {
        None => true,
        Some(KeychainError::Unavailable(_)) if !adapter.is_always_present() => false,
        Some(err) => return Err(err.to_string()),
    };
    let key = mint_fleet_key()?;
    let secret = Secret::new(key);
    let target: &dyn KeychainBackend = if shared_absent {
        &adapter
    } else {
        &FallbackOnly
    };
    write_secret(
        target,
        app_dir,
        ACCOUNT_FLEET_KEY,
        FALLBACK_FLEET_KEY,
        &secret,
    )?;
    Ok(secret)
}

/// A keychain with no shared entry: [`read_secret`] and [`write_secret`] then use this
/// folder's fallback file only (the desktop app's `FallbackOnly`).
struct FallbackOnly;

impl KeychainBackend for FallbackOnly {
    fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
        Err(KeychainError::Unavailable(
            "the shared keychain entry is not used".to_owned(),
        ))
    }
    fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
        Err(KeychainError::Unavailable(
            "the shared keychain entry is not used".to_owned(),
        ))
    }
    fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
        Err(KeychainError::Unavailable(
            "the shared keychain entry is not used".to_owned(),
        ))
    }
    fn is_always_present(&self) -> bool {
        false
    }
}

/// Generate a fresh 32-byte URL-safe base64 fleet key (matches Go `newFleetKey`).
pub fn mint_fleet_key() -> Result<String, String> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| format!("generate fleet key: {e}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
}

/// Parse `fleet_exits` from a heartbeat response (matches Go `upstream.ParseFleetExits`).
///
/// Returns `(exits, known, stalls_judged)`: `stalls_judged` is true when the server
/// included the `fleet_exits` field at all (non-None), even if its value is `null` or `[]`.
pub fn parse_fleet_exits(raw: &Option<Value>) -> (Vec<String>, bool, bool) {
    let Some(val) = raw else {
        return (Vec::new(), false, false);
    };
    let Some(arr) = val.as_array() else {
        return (Vec::new(), false, true);
    };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in arr {
        if let Some(ip) = item.as_str()
            && is_public_ipv4(ip)
            && seen.insert(ip)
        {
            out.push(ip.to_owned());
        }
    }
    (out, true, true)
}

/// Reports whether `s` is a globally routable public IPv4 address (matches Go `runtime.ExitTargets`).
pub fn is_public_ipv4(s: &str) -> bool {
    let Ok(ip) = s.trim().parse::<std::net::Ipv4Addr>() else {
        return false;
    };
    let o = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (o[0] == 100 && (64..=127).contains(&o[1]))
        || o[0] >= 240)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plain_http::testing::{all_public, clients, count, one_at_home, with_https};
    use std::sync::atomic::Ordering;
    use tokio::net::TcpListener;

    fn to(answers: &[&[&str]]) -> Clients {
        clients(server_client, |ip| server_address(one_at_home(ip)), answers)
    }

    async fn beat(clients: Clients, url: &str) -> TransportError {
        let sender = HttpUpstreamTransport { clients };
        let payload = HeartbeatPayload::default();
        let sent = sender.send_heartbeat(url, "k", &payload, CancellationToken::new());
        sent.await.err().unwrap()
    }

    /// What the app says about an answer of the server with this status and `detail`.
    fn said(code: u16, detail: &str) -> FailureExplanation {
        let body = serde_json::json!({ "detail": detail }).to_string();
        let answer = TransportError::Status {
            code,
            body,
            is_json: true,
        };
        explain_error(&answer, "nas:8080", "office")
    }

    /// A computer that left a server keeps its row there. The server then refuses the right fleet
    /// key, and only the removal of the row helps.
    #[test]
    fn a_computer_whose_row_is_still_there_hears_to_remove_it() {
        for detail in [
            refusal::WORKER_KEY,
            refusal::ENROLLMENT,
            // 4.0
            "Invalid or missing per-worker API key",
            "Enrollment never completed; worker shared key is no longer accepted",
            // 3.x and 4.1
            "Invalid or missing per-worker key",
            "Enrollment was never completed for this worker and the shared key is no longer \
             accepted for it.",
        ] {
            let said = said(401, detail);
            assert_eq!(said.code, "already-joined", "{detail}");
            assert_eq!(
                said.message,
                "office is already enrolled on that server; remove it there before joining again."
            );
        }
    }

    #[test]
    fn the_other_refusals_keep_their_own_reason() {
        let wrong_key = said(401, "Invalid API key");
        assert_eq!(wrong_key.code, "key-refused");
        assert_eq!(wrong_key.message, "The server refused the fleet key.");
        for detail in [refusal::NO_FLEET_KEY, "Fleet key not configured"] {
            assert_eq!(said(503, detail).code, "no-fleet-key");
        }
    }

    /// The same address is a public computer first and one at home after that.
    #[tokio::test]
    async fn no_heartbeat_leaves_for_a_public_address_on_plain_http() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://nas:{}", listener.local_addr().unwrap().port());
        let reached = count(listener);
        let to_public = clients(
            server_client,
            |ip| server_address(all_public(ip)),
            &[&["127.0.0.1"]],
        );
        let told = explain_error(&beat(to_public, &url).await, "nas", "me");
        assert_eq!(reached.load(Ordering::SeqCst), 0);
        assert_eq!(told, explain_address("plain http"));

        let said = beat(to(&[&["127.0.0.1"]]), &url).await;
        assert!(matches!(said, TransportError::Status { code: 500, .. }));
        assert_eq!(reached.load(Ordering::SeqCst), 1);

        let metadata = beat(to(&[&["169.254.169.254"]]), &url).await;
        let told = explain_error(&metadata, "nas", "me");
        assert_eq!(told, explain_address("not allowed"));
        let unknown = beat(to(&[&[]]), &url).await;
        assert!(matches!(unknown, TransportError::Dns(_)), "{unknown:?}");
    }

    /// The texts of 3.x and 4.1, then those of 4.0. A key that is wrong stays another answer.
    #[test]
    fn a_server_that_knows_this_desktop_is_not_taken_for_a_wrong_key() {
        for (detail, code) in [
            ("Invalid or missing per-worker key", "already-joined"),
            (
                "Enrollment was never completed for this worker and the shared key is no longer \
                 accepted for it.",
                "already-joined",
            ),
            ("Invalid or missing per-worker API key", "already-joined"),
            (
                "Enrollment never completed; worker shared key is no longer accepted",
                "already-joined",
            ),
            ("Invalid API key", "key-refused"),
        ] {
            let refused = TransportError::Status {
                code: 401,
                body: serde_json::json!({ "detail": detail }).to_string(),
                is_json: true,
            };
            let told = explain_error(&refused, "nas", "me");
            assert_eq!(told.code, code, "{detail}");
            assert_eq!(
                told.message
                    .contains("me is already enrolled on that server"),
                code == "already-joined",
                "{detail}"
            );
        }
    }

    /// A server answers in the language that it is asked for, and Desktop knows the English text.
    #[tokio::test]
    async fn a_server_is_asked_for_english_texts() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (mut asked, mut chunk) = (String::new(), [0; 4096]);
            loop {
                let n = stream.read(&mut chunk).unwrap();
                assert!(n > 0, "{asked}");
                asked.push_str(&String::from_utf8_lossy(&chunk[..n]).to_ascii_lowercase());
                let Some((head, body)) = asked.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .unwrap();
                if body.len() >= length.parse().unwrap() {
                    break;
                }
            }
            let detail = if asked.contains("\r\naccept-language: en\r\n") {
                "Invalid or missing per-worker key"
            } else {
                "Ungültiger oder fehlender Worker-Schlüssel"
            };
            let body = serde_json::json!({ "detail": detail }).to_string();
            let head = format!(
                "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all((head + &body).as_bytes()).unwrap();
        });
        let payload = HeartbeatPayload::default();
        let sent = HttpUpstreamTransport::new()
            .send_heartbeat(&url, "k", &payload, CancellationToken::new())
            .await;
        server.join().unwrap();
        let told = explain_error(&sent.err().unwrap(), "nas", "me");
        assert_eq!(told.code, "already-joined");
    }

    /// The history goes out with the key too. The client for `https://` knows a way to the
    /// listener here, so a history that took it would arrive.
    #[tokio::test]
    async fn no_history_leaves_for_a_public_address_on_plain_http() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://nas:{}", addr.port());
        let reached = count(listener);
        let send = async |rule| {
            let other = server_client().no_proxy().resolve("nas", addr).build();
            let clients = clients(server_client, rule, &[&["127.0.0.1"]]);
            let clients = with_https(clients, other.unwrap());
            let sender = HttpUpstreamTransport { clients };
            let days = serde_json::json!({"client_id": "desk", "readings": [1]});
            let sent = sender.send_history(&url, "k", &days, CancellationToken::new());
            sent.await.unwrap_err()
        };
        let refused = send(|ip| server_address(all_public(ip))).await;
        assert_eq!(reached.load(Ordering::SeqCst), 0, "{refused:?}");
        let told = explain_error(&refused, "nas", "me");
        assert_eq!(told, explain_address("plain http"));

        let said = send(|ip| server_address(one_at_home(ip))).await;
        assert!(matches!(said, TransportError::Status { code: 500, .. }));
        assert_eq!(reached.load(Ordering::SeqCst), 1);
    }
}
