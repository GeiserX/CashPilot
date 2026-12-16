//! Narrow B17e fleet protocol seam, join parser (F06), failure explanations, and
//! Fleet API key management (**F31**).
//!
//! ## B17e seam
//! B17e (`fleet-tls`, `enrollment-api`, `heartbeat-api` updates) is not merged yet.
//! Rather than vendoring B17e crates, all outbound protocol calls go through
//! [`UpstreamTransport`], with [`HttpUpstreamTransport`] for live HTTP/HTTPS and
//! [`FakeUpstreamTransport`] for tests. Wiring B17e's mTLS / pinned-cert client later
//! replaces only the transport implementation.

use crate::pairing::write_private_atomic;
use base64::Engine;
use cashpilot_desktop_app::{BoxFuture, Keychain, validate_server_url};
use cashpilot_desktop_runtime::config::{CONFIG_FILE, CONFIG_LOCK_FILE, DesktopConfig};
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_FLEET_KEY, FALLBACK_FLEET_KEY, KEYRING_SERVICE, Secret,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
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

/// Outbound heartbeat payload sent to `POST /api/workers/heartbeat`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatPayload {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_client_id: Option<String>,
    #[serde(default)]
    pub containers: Vec<HeartbeatContainer>,
    #[serde(default)]
    pub system_info: HeartbeatSystemInfo,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatContainer {
    pub slug: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub container_id: String,
    #[serde(default = "default_instance")]
    pub instance: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_rx_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_tx_bytes: Option<u64>,
}

fn default_instance() -> i32 {
    1
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatProxied {
    pub slug: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub container_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tunnel_status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tunnel_container_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tunnel_started_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub exit_ip: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub exit_country: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_rx_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_tx_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatSystemInfo {
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub device_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub egress_ip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub containers_listed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxied: Option<Vec<HeartbeatProxied>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub miners: Option<Value>,
}

/// Server reply to `POST /api/workers/heartbeat`. Custom `Debug` redacts `worker_key`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatResponse {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub worker_id: i64,
    #[serde(default)]
    pub worker_key: String,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub fleet_exits: Option<Value>,
    #[serde(default)]
    pub earnings: Option<Value>,
    #[serde(default)]
    pub earnings_account_ids: bool,
    #[serde(default)]
    pub client_id_merged: bool,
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
}

/// Live HTTP/HTTPS implementation of [`UpstreamTransport`] with redirect refusal (SSRF guard).
pub struct HttpUpstreamTransport {
    client: reqwest::Client,
}

impl Default for HttpUpstreamTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpUpstreamTransport {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("reqwest client builder");
        Self { client }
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
            if cancel.is_cancelled() {
                return Err(TransportError::Cancelled);
            }
            if let Err(reason) = validate_server_url(server_url) {
                return Err(TransportError::InvalidAddress(reason));
            }
            let endpoint = format!("{}/api/workers/heartbeat", server_url.trim_end_matches('/'));
            let req = self
                .client
                .post(&endpoint)
                .bearer_auth(token)
                .json(payload)
                .send();

            let resp = tokio::select! {
                _ = cancel.cancelled() => return Err(TransportError::Cancelled),
                res = req => res.map_err(classify_reqwest_error)?,
            };

            let status = resp.status().as_u16();
            if (300..400).contains(&status) {
                return Err(TransportError::Redirect(format!("HTTP {status}")));
            }
            let is_json = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));
            let body = resp
                .text()
                .await
                .map_err(|e| TransportError::Unreachable(e.to_string()))?;

            if !(200..300).contains(&status) {
                return Err(TransportError::Status {
                    code: status,
                    body,
                    is_json,
                });
            }
            let parsed: HeartbeatResponse =
                serde_json::from_str(&body).map_err(|_| TransportError::NotCashPilot)?;
            Ok(parsed)
        })
    }
}

fn classify_reqwest_error(err: reqwest::Error) -> TransportError {
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.contains("dns") || lower.contains("failed to lookup address") {
        TransportError::Dns(msg)
    } else if lower.contains("certificate") || lower.contains("tls") || lower.contains("rustls") {
        TransportError::Certificate(msg)
    } else {
        TransportError::Unreachable(msg)
    }
}

/// In-memory fake [`UpstreamTransport`] for tests.
pub struct FakeUpstreamTransport {
    inner: std::sync::Mutex<FakeUpstreamState>,
}

struct FakeUpstreamState {
    replies: std::collections::VecDeque<Result<HeartbeatResponse, TransportError>>,
    default_reply: Result<HeartbeatResponse, TransportError>,
    sent: Vec<(String, HeartbeatPayload, bool)>, // (server_url, payload, had_token)
}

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
        let pair = if let Some((n, v)) = line.split_once('=') {
            Some((n, v))
        } else if let Some((n, v)) = line.split_once(':') {
            if n.contains('/') { None } else { Some((n, v)) }
        } else {
            None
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
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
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
    server_url.to_owned()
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
    if code == 401
        && (lower.contains("per-worker key") || lower.contains("enrollment was never completed"))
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
    if code == 503 && lower.contains("fleet key not configured") {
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

/// **F31**: Ensure a fleet API key exists for this Desktop's hub, reusing an existing
/// keychain/fallback key or migrating a legacy `config.json` `fleetApiKey`, or minting a
/// fresh 32-byte `base64url` token. Strips any legacy plaintext key from `config.json`.
pub fn ensure_fleet_api_key(app_dir: &Path, keychain: &dyn Keychain) -> Result<Secret, String> {
    fs::create_dir_all(app_dir).map_err(|e| format!("create app_dir: {e}"))?;
    let fallback = app_dir.join(FALLBACK_FLEET_KEY);

    // 1. Try keychain, then fallback file.
    if let Ok(secret) = keychain.get(KEYRING_SERVICE, ACCOUNT_FLEET_KEY)
        && !secret.expose().trim().is_empty()
    {
        strip_legacy_fleet_key_from_config(app_dir)?;
        return Ok(Secret::new(secret.expose().trim().to_owned()));
    }
    if let Ok(raw) = fs::read_to_string(&fallback)
        && !raw.trim().is_empty()
    {
        let secret = Secret::new(raw.trim().to_owned());
        if keychain
            .set(KEYRING_SERVICE, ACCOUNT_FLEET_KEY, &secret)
            .is_ok()
        {
            let _ = fs::remove_file(&fallback);
        }
        strip_legacy_fleet_key_from_config(app_dir)?;
        return Ok(secret);
    }

    // 2. Check legacy plaintext `fleetApiKey` in config.json, else mint a fresh 32-byte key.
    let legacy = read_legacy_fleet_key(app_dir);
    let key = match legacy {
        Some(k) if !k.is_empty() => k,
        _ => mint_fleet_key()?,
    };
    let secret = Secret::new(key);

    // 3. Persist to keychain, falling back to private file.
    if keychain
        .set(KEYRING_SERVICE, ACCOUNT_FLEET_KEY, &secret)
        .is_ok()
    {
        let _ = fs::remove_file(&fallback);
    } else {
        write_private_atomic(&fallback, secret.expose().as_bytes())
            .map_err(|e| format!("write fleet key fallback: {e}"))?;
    }

    // 4. Strip legacy plaintext key from config.json.
    strip_legacy_fleet_key_from_config(app_dir)?;
    Ok(secret)
}

/// Generate a fresh 32-byte URL-safe base64 fleet key (matches Go `newFleetKey`).
pub fn mint_fleet_key() -> Result<String, String> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| format!("generate fleet key: {e}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
}

fn read_legacy_fleet_key(app_dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(app_dir.join(CONFIG_FILE)).ok()?;
    let cfg: DesktopConfig = serde_json::from_str(&raw).ok()?;
    let k = cfg.raw_fleet_api_key.trim();
    if k.is_empty() {
        None
    } else {
        Some(k.to_owned())
    }
}

fn strip_legacy_fleet_key_from_config(app_dir: &Path) -> Result<(), String> {
    let cfg_path = app_dir.join(CONFIG_FILE);
    if !cfg_path.exists() {
        return Ok(());
    }
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(app_dir.join(CONFIG_LOCK_FILE))
        .map_err(|e| format!("open config lock: {e}"))?;
    lock.lock().map_err(|e| format!("lock config: {e}"))?;
    let res = (|| {
        let raw = fs::read_to_string(&cfg_path).map_err(|e| format!("read config.json: {e}"))?;
        let mut obj: BTreeMap<String, Value> =
            serde_json::from_str(&raw).map_err(|e| format!("parse config.json: {e}"))?;
        if obj.remove("fleetApiKey").is_some() {
            let updated =
                serde_json::to_vec_pretty(&obj).map_err(|e| format!("encode config.json: {e}"))?;
            write_private_atomic(&cfg_path, &updated)
                .map_err(|e| format!("write config.json: {e}"))?;
        }
        Ok(())
    })();
    let _ = lock.unlock();
    res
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
    for item in arr {
        if let Some(ip) = item.as_str()
            && is_public_ipv4(ip)
            && !out.iter().any(|existing| existing == ip)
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
