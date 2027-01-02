//! Lead-to-worker commands (**F11** `DeployToWorker`, **F12** `CommandWorkerCopy`).
//!
//! Ported from Go CashPilot-Desktop `25918aa`:
//! - `lead_workers.go:241-262` `workerFor`, `:276-495` `DeployToWorker`,
//!   `:508-539` `boxesRunning`/`envLabel`, `:544-571` `CommandWorkerCopy`.
//! - `app_credentials.go:192-217` `saveWorkerCredentials`.
//! - `internal/workerapi/client.go` (`Client.Deploy`, `DeployState`,
//!   `LegacyDeployTargetExists`, `DeployChecked`, `Command`, `do`, `refusal`, `clean`,
//!   `transportError`, `unknownDeployReply`).
//! - `internal/workerapi/client_stepup.go` (`Sign`, `DeployTarget`).
//!
//! The spec itself is built by [`crate::catalog_spec::build_deploy_spec`] (Go
//! `BuildDeploySpec`) from the real catalog entry, the credentials this Desktop stores,
//! this computer's hostname and the configured hostname prefix.

use crate::catalog_spec::{
    LeadServiceMeta, MountSpec, RemoteDeploySpec, SpecInput, build_deploy_spec, command_timeout,
    deploy_timeout, device_name, go_quote, validate_image,
};
use crate::db::{self, FleetDb};
use crate::plain_http::{Clients, Refused, refused, worker_address};
use crate::store_fleet::{
    CommandKey, FleetDevice, FleetReport, clear_removed, copies_left, drop_fleet_service,
    effective_fleet_status, fleet_command_key, fleet_offline_after_secs, fleet_reports,
    has_deployment, list_fleet_devices, mark_fleet_copy, mark_removed, record_runtime_event,
};
use crate::worker_api::NO_CONTAINER;
use base64::Engine;
use cashpilot_desktop_app::{
    BoxFuture, bare_host, cleartext_allowed, i18n, is_metadata_ip, shown_address,
};
use cashpilot_desktop_runtime::keychain::Secret;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;
use url::Url;

pub const ASK_STEP_UP: &str = "step_up_required";
pub const ASK_IDENTITY: &str = "identity_in_use";
pub const ASK_REPLACE: &str = "replace_existing";
pub const ASK_WORKER_CHANGED: &str = "worker_changed";
pub const CODE_TARGET_CHANGED: &str = "deploy_target_changed";

pub const CMD_STOP: &str = "stop";
pub const CMD_START: &str = "start";
pub const CMD_RESTART: &str = "restart";
pub const CMD_REMOVE: &str = "remove";

/// Step-up action string matching Go `workerapi.ActionCustomImage` and web `step_up.ACTION_CUSTOM_IMAGE`.
pub const ACTION_CUSTOM_IMAGE: &str = "deploy-custom-image";

/// Step-up approval TTL in seconds matching Go `approvalTTL` and web `step_up.APPROVAL_TTL_SECONDS`.
pub const APPROVAL_TTL_SECS: i64 = 300;

const STEP_UP_LABEL: &[u8] = b"cashpilot-step-up-v1";
/// Go `do`: `const maxReplyBytes = 1 << 20` (`client.go:298`).
const MAX_REPLY_BYTES: usize = 1 << 20;
const WORKER_TEXT_MAX: usize = 400;
const MASK_MIN_LEN: usize = 8;
/// Go `do`: a call with no timeout gets 30 s (`client.go:281-283`).
const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Global deploy serialization lock matching Go `workerDeployMu`.
static WORKER_DEPLOY_MU: AsyncMutex<()> = AsyncMutex::const_new(());

/// One Docker worker target offered by the deploy form (matches Go `WorkerTarget`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerTarget {
    pub id: i64,
    pub name: String,
    pub online: bool,
    pub reason: String,
    pub services: Vec<String>,
}

/// Request for `DeployToWorker` (F11, matches Go `WorkerDeployRequest`).
/// Custom `Debug` redacts `values` (may hold credentials).
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerDeployRequest {
    #[serde(default)]
    pub worker_id: i64,
    #[serde(default)]
    pub values: BTreeMap<String, String>,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub allow_shared_identity: bool,
    #[serde(default)]
    pub replace_existing: bool,
    #[serde(default)]
    pub expected_container: String,
    #[serde(default)]
    pub worker_identity: String,
}

impl fmt::Debug for WorkerDeployRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerDeployRequest")
            .field("worker_id", &self.worker_id)
            .field("values", &"<hidden>")
            .field("image", &self.image)
            .field("confirmed", &self.confirmed)
            .field("allow_shared_identity", &self.allow_shared_identity)
            .field("replace_existing", &self.replace_existing)
            .field("expected_container", &self.expected_container)
            .field("worker_identity", &self.worker_identity)
            .finish()
    }
}

/// Outcome of `DeployToWorker` (F11, matches Go `WorkerDeployResult`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerDeployResult {
    pub ask: String,
    pub message: String,
    pub worker: String,
    pub container_id: String,
    /// `None` serializes as JSON `null` matching Go `[]string(nil)` when there are no kept-mount notes.
    pub notes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub credential_warning: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub expected_container: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub worker_identity: String,
}

/// Go `workerapi.DeployTargetState`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteDeployState {
    pub checked: bool,
    pub exists: bool,
    /// Full Docker ID, `"none"`, or `""` for workers that name no container.
    pub container: String,
}

/// Go `workerapi.KeptMount`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct KeptMount {
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub kept: String,
    #[serde(default)]
    pub requested: String,
}

/// Go `workerapi.DeployResult` (what the lead keeps of it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteDeployAnswer {
    pub container_id: String,
    pub kept_mounts: Vec<KeptMount>,
}

/// Go `workerapi.Error`: a request the worker refused or never answered, in words safe to show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerClientError {
    pub status: u16,
    /// The worker's structured refusal code, `""` otherwise.
    pub code: String,
    pub message: String,
    /// The request may have reached the worker but no answer came back.
    pub unknown: bool,
    /// On `deploy_target_changed`: `"none"` or a full Docker ID.
    pub current_container: String,
    /// Go `missingEndpoint`: a 404 whose detail is FastAPI's own "Not Found".
    pub missing_endpoint: bool,
}

impl WorkerClientError {
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..Self::default()
        }
    }

    pub fn refused(code: &str, message: &str, current_container: &str) -> Self {
        Self {
            status: 409,
            code: code.to_owned(),
            message: message.to_owned(),
            current_container: current_container.to_owned(),
            ..Self::default()
        }
    }
}

impl fmt::Display for WorkerClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Narrow transport seam for lead-to-worker HTTP commands (F11, F12): Go `workerapi.Client`.
pub trait WorkerCommandTransport: Send + Sync {
    fn deploy_state<'a>(
        &'a self,
        base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployState, WorkerClientError>>;

    fn legacy_deploy_target_exists<'a>(
        &'a self,
        base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<bool, WorkerClientError>>;

    /// `checked` posts to `/deploy-checked` (Go `DeployChecked`), else `/deploy`.
    /// `timeout` is Go `DeployTimeout(stop_timeout)`.
    #[allow(clippy::too_many_arguments)]
    fn deploy<'a>(
        &'a self,
        base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        spec: &'a RemoteDeploySpec,
        checked: bool,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployAnswer, WorkerClientError>>;

    /// `timeout` is Go `CommandTimeout(command, stop_timeout, fence_gated)`.
    #[allow(clippy::too_many_arguments)]
    fn command<'a>(
        &'a self,
        base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        command: &'a str,
        instance: i32,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), WorkerClientError>>;
}

/// What `DeployToWorker` reads from and writes to the Desktop outside the fleet tables:
/// the stored credentials (Go `a.store.GetCredentials`/`saveCredentials`), this
/// computer's hostname (Go `runtime.DeviceHostname`) and the configured hostname
/// prefix (Go `a.cfg.Config().HostnamePrefix`).
pub trait LeadDeployHost: Send + Sync {
    fn stored_credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, String>;
    fn save_credentials(&self, slug: &str, values: &BTreeMap<String, String>)
    -> Result<(), String>;
    /// Go `saveWorkerCredentials` (`app_credentials.go:192-218`) after the blank filter:
    /// merge `typed` over the stored values and save. A host with an explicit-save
    /// counter does this under its credentials lock and counts the save, so a local
    /// deploy already running keeps it (Go `saveLocalDeployCredentials` :161).
    fn save_worker_credentials(
        &self,
        slug: &str,
        typed: BTreeMap<String, String>,
    ) -> Result<(), String> {
        let mut merged = self.stored_credentials(slug)?;
        merged.extend(typed);
        self.save_credentials(slug, &merged)
    }
    fn local_hostname(&self) -> String;
    fn hostname_prefix(&self) -> String;
}

/// Production [`LeadDeployHost`] over B19a's [`cashpilot_desktop_app::DesktopApp`]
/// (K06 credential decryption) and `config.json` under `app_dir`.
///
pub struct DesktopAppDeployHost<'a> {
    pub app: &'a cashpilot_desktop_app::DesktopApp,
    pub app_dir: PathBuf,
}

impl LeadDeployHost for DesktopAppDeployHost<'_> {
    fn stored_credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, String> {
        self.app.get_credentials(slug).map_err(|e| e.to_string())
    }

    fn save_credentials(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        self.app
            .save_credentials(slug, values)
            .map_err(|e| e.to_string())
    }

    /// Go `saveWorkerCredentials` (`app_credentials.go:202-215`): under `credentialsMu`
    /// (B19a's explicit-save lock), read, merge, save, then `lock.explicitSaves++`. The
    /// caller clears the removal mark (Go :216 and :466-478).
    fn save_worker_credentials(
        &self,
        slug: &str,
        typed: BTreeMap<String, String>,
    ) -> Result<(), String> {
        let mut saves = self.app.lock_explicit_credential_saves()?;
        let mut merged = self.app.get_credentials(slug).map_err(|e| e.to_string())?;
        merged.extend(typed);
        self.app
            .save_credentials(slug, &merged)
            .map_err(|e| e.to_string())?;
        *saves.entry(slug.to_owned()).or_insert(0) += 1;
        Ok(())
    }

    fn local_hostname(&self) -> String {
        cashpilot_desktop_app::device_hostname()
    }

    fn hostname_prefix(&self) -> String {
        cashpilot_desktop_runtime::config::load_config(&self.app_dir)
            .map(|(cfg, _)| cfg.hostname_prefix)
            .unwrap_or_else(|_| "cashpilot".to_owned())
    }
}

/// Go `saveWorkerCredentials` (`app_credentials.go:192-217`): the non-blank typed values
/// merged over what is stored; nothing typed writes nothing.
pub fn save_worker_credentials(
    host: &dyn LeadDeployHost,
    slug: &str,
    values: &BTreeMap<String, String>,
) -> Result<(), String> {
    let typed: BTreeMap<String, String> = values
        .iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if typed.is_empty() {
        return Ok(());
    }
    host.save_worker_credentials(slug, typed)
}

/// Says what to use instead of plain http to a public address, in whole sentences.
const PLAIN_HTTP: &str = "go.upstream.fail.plainHTTP";

const LOOPBACK: &str = "worker URL cannot point to loopback";
const METADATA: &str = "worker URL cannot point to a cloud metadata address";

/// Validate a worker base URL before sending any worker key to it:
/// - must be `http://` or `https://` with a non-empty host;
/// - rejects user-info, query strings, and fragments (matching Go `workerapi.ValidBaseURL`);
/// - rejects loopback targets (`localhost`, `127.0.0.0/8`, `[::1]`, `[::ffff:127.0.0.1]`);
/// - rejects plain `http://` to a host that could be on the public internet: every command has the
///   worker's key, and a deploy the settings of the service. Go sends it there;
/// - rejects the metadata address of a cloud.
///
/// What a name leads to is checked with the request ([`crate::plain_http`]).
pub fn valid_worker_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("worker URL is empty".to_owned());
    }
    let parsed = Url::parse(trimmed).map_err(|_| "invalid worker URL".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("worker URL must use http or https".to_owned());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("worker URL must not include credentials".to_owned());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("worker URL must not include a query or fragment".to_owned());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "worker URL has no host".to_owned())?;
    let host = bare_host(host);
    if host == "localhost" {
        return Err(LOOPBACK.to_owned());
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        let canonical = ip.to_canonical();
        // The unspecified address leads to this computer too.
        if canonical.is_loopback() || canonical.is_unspecified() {
            return Err(LOOPBACK.to_owned());
        }
        if is_metadata_ip(canonical) {
            return Err(METADATA.to_owned());
        }
    }
    if parsed.scheme() == "http" && !cleartext_allowed(&host) {
        return Err(text(PLAIN_HTTP, &[]));
    }
    Ok(trimmed.to_owned())
}

/// A message in the language of the window.
fn text(key: &str, args: &[(&str, &str)]) -> String {
    i18n::t(&i18n::current(), key, args)
}

/// Go `leadOnlyError`: why this computer sends no commands to workers.
pub(crate) fn not_lead(joined: bool, fleet_server_enabled: bool) -> Option<String> {
    if joined {
        return Some(text("go.app.lead.joined", &[]));
    }
    if !fleet_server_enabled {
        let setting = text("go.app.settings.fleetServer.short", &[]);
        return Some(text("go.app.lead.notHub", &[("setting", &setting)]));
    }
    None
}

/// Plain-language reason why `device` cannot take commands right now, or `""` when it can.
/// `None`: its key could not be looked up.
pub fn worker_reason(device: &FleetDevice, online: bool, key: Option<&CommandKey>) -> String {
    let name = ("name", device.name.as_str());
    if !online {
        return text("go.app.lead.reason.offline", &[name]);
    }
    if device.endpoint.trim().is_empty() {
        let var = ("var", "CASHPILOT_WORKER_URL");
        return text("go.app.lead.reason.noURL", &[name, var]);
    }
    let minutes = ("minutes", "10");
    match key {
        Some(CommandKey::Own(_)) => {}
        Some(CommandKey::Joining) => return text("go.app.lead.reason.joining", &[name]),
        Some(CommandKey::Missing) => return text("go.app.lead.reason.oldKey", &[name, minutes]),
        Some(CommandKey::Unreadable) | None => {
            return text("go.app.lead.reason.unreadableKey", &[name, minutes]);
        }
    }
    if let Err(err) = valid_worker_base_url(&device.endpoint) {
        let stop = if err == text(PLAIN_HTTP, &[]) {
            ""
        } else {
            "."
        };
        return format!("{}: {err}{stop}", device.name);
    }
    String::new()
}

/// Go `workerTargets`: the Docker workers a deploy can go to, and why one of them takes no
/// commands now. Empty when this computer sends no commands.
pub fn worker_targets(
    conn: &Connection,
    master_key: &[u8; 32],
    joined: bool,
    fleet_server_enabled: bool,
    now: DateTime<Utc>,
) -> Result<Vec<WorkerTarget>, String> {
    if not_lead(joined, fleet_server_enabled).is_some() {
        return Ok(Vec::new());
    }
    let workers = list_fleet_devices(conn)?;
    let workers = workers.into_iter().filter(|d| d.kind == "worker");
    Ok(workers
        .map(|d| {
            let limit = fleet_offline_after_secs(&d.kind);
            let online = effective_fleet_status(&d.status, &d.last_seen, limit, now) == "online";
            WorkerTarget {
                id: d.id,
                reason: worker_reason(
                    &d,
                    online,
                    fleet_command_key(conn, master_key, d.id).ok().as_ref(),
                ),
                online,
                name: d.name,
                services: d.services,
            }
        })
        .collect())
}

/// The worker identity that a deploy confirmation is bound to: `client_id@` and the SHA-256 of the
/// whole address. Go has the address itself there. The window keeps this text, and the address can
/// hold a login, but another port or path is another worker and needs a new yes.
pub fn worker_identity(report: &FleetReport, device: &FleetDevice) -> String {
    let endpoint = device.endpoint.trim().trim_end_matches('/');
    let digest = hex::encode(Sha256::digest(endpoint));
    format!("{}@{digest}", report.client_id.trim())
}

/// Format a JSON string exactly as Python's `json.dumps(..., ensure_ascii=True)` does:
/// escapes `\"`, `\\`, `\b`, `\f`, `\n`, `\r`, `\t`, keeps ASCII `' '..='~'` verbatim
/// (including `<`, `>`, `&`), and encodes every other rune as `\uXXXX` (or a UTF-16
/// surrogate pair above U+FFFF). Matches Go `workerapi.pyString`.
pub fn py_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' '..='~' => out.push(ch),
            other => {
                let mut units = [0u16; 2];
                for u in other.encode_utf16(&mut units) {
                    use std::fmt::Write;
                    let _ = write!(out, "\\u{u:04x}");
                }
            }
        }
    }
    out.push('"');
    out
}

fn write_py_string_map(out: &mut String, map: &BTreeMap<String, String>) {
    out.push('{');
    for (idx, (k, v)) in map.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&py_string(k));
        out.push(':');
        out.push_str(&py_string(v));
    }
    out.push('}');
}

/// Compute `step_up.deploy_target`: `"slug|image|sha256"` of the Python-canonical JSON
/// of `{"command": ..., "env": ..., "volumes": ...}` (matches Go `workerapi.DeployTarget`).
pub fn step_up_deploy_target(
    slug: &str,
    image: &str,
    command: Option<&str>,
    env: &BTreeMap<String, String>,
    volumes: &BTreeMap<String, MountSpec>,
) -> String {
    let mut doc = String::new();
    doc.push_str("{\"command\":");
    match command {
        Some(cmd) if !cmd.is_empty() => doc.push_str(&py_string(cmd)),
        _ => doc.push_str("null"),
    }
    doc.push_str(",\"env\":");
    write_py_string_map(&mut doc, env);
    doc.push_str(",\"volumes\":{");
    for (idx, (source, mount)) in volumes.iter().enumerate() {
        if idx > 0 {
            doc.push(',');
        }
        doc.push_str(&py_string(source));
        doc.push(':');
        let mut inner = BTreeMap::new();
        inner.insert("bind".to_owned(), mount.bind.clone());
        inner.insert("mode".to_owned(), mount.mode.clone());
        write_py_string_map(&mut doc, &inner);
    }
    doc.push_str("}}");
    let digest = hex::encode(Sha256::digest(doc.as_bytes()));
    format!("{slug}|{image}|{digest}")
}

/// Deterministic signer matching Go `workerapi.signWith` and web `step_up.sign`:
/// `base64url(payload) + "." + hex(HMAC-SHA256(HMAC-SHA256(workerKey, "cashpilot-step-up-v1"), body))`.
pub fn sign_step_up_with_nonce(
    own_key: &str,
    action: &str,
    target: &str,
    now_unix: i64,
    nonce_hex: &str,
) -> Result<String, String> {
    if own_key.trim().is_empty() {
        return Err("cannot sign step-up approval without a confirmed worker key".to_owned());
    }
    let exp = now_unix + APPROVAL_TTL_SECS;
    let payload = format!(
        "{{\"a\":{},\"exp\":{exp},\"n\":{},\"t\":{}}}",
        py_string(action),
        py_string(nonce_hex),
        py_string(target),
    );
    let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.as_bytes());
    let mut derive = Hmac::<Sha256>::new_from_slice(own_key.as_bytes())
        .map_err(|e| format!("hmac init failed: {e}"))?;
    derive.update(STEP_UP_LABEL);
    let derived_key = derive.finalize().into_bytes();
    let mut mac = Hmac::<Sha256>::new_from_slice(&derived_key)
        .map_err(|e| format!("hmac init failed: {e}"))?;
    mac.update(body.as_bytes());
    let sig = hex::encode(mac.finalize().into_bytes());
    Ok(format!("{body}.{sig}"))
}

/// Sign a step-up approval with a fresh 16-byte OS-random nonce (matches Go `workerapi.Sign`).
pub fn sign_step_up_approval(
    own_key: &str,
    action: &str,
    target: &str,
    now_unix: i64,
) -> Result<String, String> {
    if own_key.trim().is_empty() {
        return Err("cannot sign step-up approval without a confirmed worker key".to_owned());
    }
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|e| format!("failed to generate step-up nonce: {e}"))?;
    sign_step_up_with_nonce(own_key, action, target, now_unix, &hex::encode(nonce))
}

fn pick_worker(requested_id: i64, online_ids: &[i64]) -> Result<i64, String> {
    if requested_id > 0 {
        return Ok(requested_id);
    }
    match online_ids.len() {
        0 => Err("no worker is online that can take commands".to_owned()),
        1 => Ok(online_ids[0]),
        _ => Err("several workers are online: choose the one to deploy to".to_owned()),
    }
}

struct ResolvedWorker {
    device: FleetDevice,
    report: FleetReport,
    /// Its own confirmed key.
    key: Secret,
}

/// Go `workerFor` (`lead_workers.go:204-262`).
#[allow(clippy::too_many_arguments)]
fn resolve_worker(
    conn: &Connection,
    master_key: &[u8; 32],
    joined: bool,
    fleet_server_enabled: bool,
    requested_id: i64,
    now: DateTime<Utc>,
) -> Result<ResolvedWorker, String> {
    if let Some(why) = not_lead(joined, fleet_server_enabled) {
        return Err(why);
    }
    let devices = list_fleet_devices(conn)?;
    let online_ids: Vec<i64> = devices
        .iter()
        .filter(|d| {
            d.kind == "worker"
                && !d.endpoint.trim().is_empty()
                && effective_fleet_status(
                    &d.status,
                    &d.last_seen,
                    fleet_offline_after_secs(&d.kind),
                    now,
                ) == "online"
        })
        .map(|d| d.id)
        .collect();
    let id = pick_worker(requested_id, &online_ids)?;
    let device = devices
        .into_iter()
        .find(|d| d.id == id && d.kind == "worker")
        .ok_or_else(|| text("go.app.lead.noWorker", &[("id", &id.to_string())]))?;
    let key = fleet_command_key(conn, master_key, id)?;
    let online = effective_fleet_status(
        &device.status,
        &device.last_seen,
        fleet_offline_after_secs(&device.kind),
        now,
    ) == "online";
    let reason = worker_reason(&device, online, Some(&key));
    let CommandKey::Own(key) = key else {
        return Err(reason);
    };
    if !reason.is_empty() {
        return Err(reason);
    }
    let reports = fleet_reports(conn)
        .map_err(|e| format!("{}: {e}", text("go.app.lead.readReportFailed", &[])))?;
    let report = reports.get(&id).cloned().unwrap_or_default();
    Ok(ResolvedWorker {
        device,
        report,
        key,
    })
}

/// Go `boxesRunning` (`lead_workers.go:508-530`). A read that fails is an error and never "no
/// other computer": two computers on one device id can cost the account.
fn boxes_running(conn: &Connection, slug: &str, except_id: i64) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    if has_deployment(conn, slug)? {
        names.push(text("go.app.lead.thisComputer", &[]));
    }
    let reports = fleet_reports(conn)?;
    for d in list_fleet_devices(conn)? {
        if d.id == except_id || d.kind != "worker" {
            continue;
        }
        if let Some(r) = reports.get(&d.id)
            && r.containers.iter().any(|c| c.slug == slug && c.managed)
        {
            names.push(d.name);
        }
    }
    Ok(names)
}

/// Go `namedReplaceQuestion` (`lead_workers.go:503-505`).
fn named_replace_question(service: &str, worker: &str, id: &str) -> String {
    text(
        "go.app.lead.ask.replaceNamed",
        &[
            ("name", service),
            ("worker", worker),
            ("container", &id[..id.len().min(12)]),
        ],
    )
}

fn update_hint(worker: &str) -> String {
    text("go.app.lead.ask.update", &[("worker", worker)])
}

/// **F11**: `DeployToWorker` (Go `lead_workers.go:276-495`).
///
/// `service` is the catalog entry for the slug (Go `a.catalog.Get(slug)`), read with
/// [`LeadServiceMeta::from_catalog`].
#[allow(clippy::too_many_arguments)]
pub async fn deploy_to_worker(
    db: &(impl FleetDb + ?Sized),
    copies: &FleetCopies,
    master_key: &[u8; 32],
    joined: bool,
    fleet_server_enabled: bool,
    service: &LeadServiceMeta,
    req: &WorkerDeployRequest,
    host: &dyn LeadDeployHost,
    transport: &dyn WorkerCommandTransport,
    now: DateTime<Utc>,
    cancel: CancellationToken,
) -> Result<WorkerDeployResult, String> {
    let _deploy_guard = WORKER_DEPLOY_MU.lock().await;
    let target = db::read(db, |c| {
        resolve_worker(
            c,
            master_key,
            joined,
            fleet_server_enabled,
            req.worker_id,
            now,
        )
    })?;
    let slug = service.slug.as_str();
    let svc_name = service.name.as_str();
    let worker_name = target.device.name.as_str();
    let identity = worker_identity(&target.report, &target.device);
    let mut result = WorkerDeployResult {
        worker: target.device.name.clone(),
        worker_identity: identity.clone(),
        ..WorkerDeployResult::default()
    };

    // :297-306: every yes was given about one worker.
    if (req.replace_existing
        || req.allow_shared_identity
        || req.confirmed
        || !req.worker_identity.is_empty())
        && req.worker_identity != identity
    {
        result.ask = ASK_WORKER_CHANGED.to_owned();
        let client_id = target.report.client_id.trim();
        let same_worker =
            !client_id.is_empty() && req.worker_identity.starts_with(&format!("{client_id}@"));
        result.message = text(
            if same_worker {
                "go.app.lead.ask.newAddress"
            } else {
                "go.app.lead.ask.otherWorker"
            },
            &[
                ("name", svc_name),
                ("worker", worker_name),
                ("address", &shown_address(&target.device.endpoint)),
            ],
        );
        return Ok(result);
    }

    // :307-327: image, stored credentials, then the whole spec before the worker is asked.
    let image = req.image.trim();
    validate_image(image)?;
    let stored = host.stored_credentials(slug)?;
    let local_hostname = host.local_hostname();
    let dev_name = device_name(
        &host.hostname_prefix(),
        &target.report.client_id,
        target.device.id,
    );
    let grants = if target.report.gpu_grants.is_empty() {
        None
    } else {
        Some(&target.report.gpu_grants)
    };
    let mut spec = build_deploy_spec(
        service,
        &SpecInput {
            typed: &req.values,
            stored: &stored,
            local_hostname: &local_hostname,
            device_name: &dev_name,
            worker_arch: &target.device.arch,
            worker_features: &target.report.features,
            worker_gpu_grants: grants,
            custom_image: image,
        },
    )?;

    let check_failed = |e: WorkerClientError| {
        let args = [("name", svc_name), ("worker", worker_name)];
        format!("{}: {e}", text("go.app.lead.checkFailed", &args))
    };
    let state = transport
        .deploy_state(
            &target.device.endpoint,
            target.key.expose(),
            slug,
            cancel.clone(),
        )
        .await
        .map_err(check_failed)?;
    let checked = state.checked;
    let mut exists = state.exists;
    let named = !state.container.is_empty();
    let legacy_yes = req.replace_existing && req.expected_container.is_empty();
    let ask = |key: &str| text(key, &[("name", svc_name), ("worker", worker_name)]);
    let replace_question = ask("go.app.lead.ask.replace");
    if named {
        if state.container != NO_CONTAINER
            && (!req.replace_existing || req.expected_container != state.container)
        {
            result.ask = ASK_REPLACE.to_owned();
            result.expected_container = state.container.clone();
            result.message = named_replace_question(svc_name, worker_name, &state.container);
            if req.replace_existing && !req.expected_container.is_empty() {
                let changed = ask("go.app.lead.ask.changed");
                result.message = format!("{changed}\n\n{}", result.message);
            }
            return Ok(result);
        }
    } else if !legacy_yes {
        if !checked {
            // :357-360: a failed inventory read is an error, never a guess.
            exists = transport
                .legacy_deploy_target_exists(
                    &target.device.endpoint,
                    target.key.expose(),
                    slug,
                    cancel.clone(),
                )
                .await
                .map_err(check_failed)?;
        }
        if exists || !checked {
            result.ask = ASK_REPLACE.to_owned();
            result.message = replace_question.clone();
            if !exists {
                result.message = ask("go.app.lead.ask.unconfirmed");
            }
            result.message = format!("{} {}", result.message, update_hint(worker_name));
            if req.replace_existing {
                let unnamed = ask("go.app.lead.ask.noLongerNames");
                result.message = format!("{unnamed}\n\n{}", result.message);
            }
            return Ok(result);
        }
    }

    // :375-389: the device id is read from the spec as sent (stored and default values too).
    let mut carries_id = false;
    for key in service.per_device_keys() {
        if spec.env.get(&key).is_none_or(|v| v.trim().is_empty()) {
            continue;
        }
        carries_id = true;
        if req.allow_shared_identity {
            continue;
        }
        let others = db::read(db, |c| boxes_running(c, slug, target.device.id))?;
        if !others.is_empty() {
            result.ask = ASK_IDENTITY.to_owned();
            let (field, boxes) = (service.env_label(&key), others.join(", "));
            result.message = text(
                "go.app.lead.ask.sharedIdentity",
                &[("field", &field), ("name", svc_name), ("boxes", &boxes)],
            );
            return Ok(result);
        }
    }
    let critical = service.keeps_identity();
    if !image.is_empty() && (critical || carries_id) && !req.confirmed {
        result.ask = ASK_STEP_UP.to_owned();
        result.message = ask(if critical {
            "go.app.lead.ask.stepUpIdentity"
        } else {
            "go.app.lead.ask.stepUpDeviceID"
        });
        return Ok(result);
    }
    if critical && req.confirmed {
        // :398-406: signed after the image is final, over the spec as sent.
        let target_str = step_up_deploy_target(
            slug,
            &spec.image,
            spec.command.as_deref(),
            &spec.env,
            &spec.volumes,
        );
        spec.approval = sign_step_up_approval(
            target.key.expose(),
            ACTION_CUSTOM_IMAGE,
            &target_str,
            now.timestamp(),
        )?;
    }
    if named {
        spec.expected_container = state.container.clone();
    } else {
        spec.replace_existing = legacy_yes;
    }
    let timeout = deploy_timeout(service.stop_timeout);
    let answer = match transport
        .deploy(
            &target.device.endpoint,
            target.key.expose(),
            slug,
            &spec,
            checked,
            timeout,
            cancel.clone(),
        )
        .await
    {
        Ok(answer) => answer,
        Err(refused) if refused.code == ASK_REPLACE || refused.code == CODE_TARGET_CHANGED => {
            // :421-451
            let mut current = refused.current_container.clone();
            let fresh = transport
                .deploy_state(&target.device.endpoint, target.key.expose(), slug, cancel)
                .await;
            let fresh_named = matches!(&fresh, Ok(f) if !f.container.is_empty());
            if let Ok(f) = &fresh
                && fresh_named
            {
                current = f.container.clone();
            }
            if (named || fresh_named) && !current.is_empty() {
                let question = if current == NO_CONTAINER {
                    ask("go.app.lead.ask.noContainer")
                } else {
                    named_replace_question(svc_name, worker_name, &current)
                };
                result.ask = ASK_REPLACE.to_owned();
                result.expected_container = current;
                result.message = if named {
                    let said = text(
                        "go.app.lead.ask.refused",
                        &[
                            ("worker", worker_name),
                            ("code", &refused.code),
                            ("message", &refused.message),
                        ],
                    );
                    format!("{said}\n\n{question}")
                } else {
                    format!("{}\n\n{question}", ask("go.app.lead.ask.updatedDuring"))
                };
                return Ok(result);
            }
            if refused.code == ASK_REPLACE && !legacy_yes {
                result.ask = ASK_REPLACE.to_owned();
                result.message = format!("{replace_question} {}", update_hint(worker_name));
                return Ok(result);
            }
            return Err(format!(
                "{worker_name}: {} ({})",
                refused.message, refused.code
            ));
        }
        Err(refused) if refused.code == ASK_STEP_UP && !req.confirmed && critical => {
            result.ask = ASK_STEP_UP.to_owned();
            result.message = refused.message;
            return Ok(result);
        }
        Err(err) => return Err(format!("{worker_name}: {err}")),
    };

    // :465-495: the deploy happened.
    result.container_id = answer.container_id;
    if !answer.kept_mounts.is_empty() {
        result.notes = Some(
            answer
                .kept_mounts
                .iter()
                .map(|k| {
                    text(
                        "go.app.lead.keptMount",
                        &[
                            ("target", &k.target),
                            ("kept", &k.kept),
                            ("requested", &k.requested),
                        ],
                    )
                })
                .collect(),
        );
    }
    // Go :466-478: under fleetMu, a deploy forgets a removal the worker's next heartbeat
    // was to confirm, marks the copy running and clears the removal mark (Go
    // Manager.ClearRemovedMark, services/manager.go:1185-1191).
    let (mark_err, clear_err) = {
        let mut pending = copies.lock();
        pending.remove(&(target.device.id, slug.to_owned()));
        let marked = db::write(db, |c| {
            mark_fleet_copy(c, target.device.id, slug, 1, "running")
        });
        let cleared = db::write(db, |c| clear_removed(c, slug));
        if let Err(err) = &cleared {
            let _ = db::write(db, |c| {
                record_runtime_event(c, slug, "remove_mark_error", err)
            });
        }
        (marked.err(), cleared.err())
    };
    if let Some(err) = mark_err {
        copies.emit_error("worker-deploy", &err);
    }
    if let Err(err) = save_worker_credentials(host, slug, &req.values) {
        result.credential_warning = text("go.app.lead.credentialsNotSaved", &[]);
        copies.emit_error("credentials", &err);
    }
    if let Some(err) = clear_err {
        copies.emit_error("worker-deploy", &err);
        let warning = format!("Could not clear the removal mark for {svc_name}: {err}");
        if result.credential_warning.is_empty() {
            result.credential_warning = warning;
        } else {
            result.credential_warning = format!("{}\n\n{warning}", result.credential_warning);
        }
    }
    Ok(result)
}

/// Called with no argument when what runs where changed outside a local deploy (Go
/// `announceDeployments`, lead_workers.go:571-573): the window reads the state again.
pub type AnnounceDeploymentsFn = dyn Fn() + Send + Sync;
/// Called with Go's error source (`"worker-command"`, `"worker-deploy"`) and the error
/// text (Go `a.emitError`).
pub type EmitErrorFn = dyn Fn(&str, &str) + Send + Sync;

/// The lead's in-memory state around a worker's copies, shared by the lead commands and
/// the hub (Go `App.fleetRemovedCopy` under `fleetMu`, app.go:140-153). One per app: with
/// two of them, a removed copy comes back.
///
/// It holds the (device, slug) pairs whose removal a worker just acknowledged, so a
/// heartbeat the worker sent before the removal cannot bring the copy back and cancel
/// the removal mark. The hub drops those slugs from the next heartbeat of that device,
/// once; a deploy to the device forgets the pair.
///
/// Its lock stands in for Go's `fleetMu`: a heartbeat, a remote removal, an added or removed
/// device and the sweep hold it from their first read to their last write. Take it before the
/// database, never inside a database step.
pub struct FleetCopies {
    removed: Mutex<HashSet<(i64, String)>>,
    announce: Arc<AnnounceDeploymentsFn>,
    emit_error: Arc<EmitErrorFn>,
}

impl Default for FleetCopies {
    fn default() -> Self {
        Self::new()
    }
}

impl FleetCopies {
    pub fn new() -> Self {
        Self {
            removed: Mutex::new(HashSet::new()),
            announce: Arc::new(|| {}),
            emit_error: Arc::new(|_, _| {}),
        }
    }

    /// Tell the window when what runs where changed (Go `announceDeployments`).
    pub fn with_announce(mut self, announce: Arc<AnnounceDeploymentsFn>) -> Self {
        self.announce = announce;
        self
    }

    /// Report the errors Go sends to the window with `emitError`.
    pub fn with_emit_error(mut self, emit_error: Arc<EmitErrorFn>) -> Self {
        self.emit_error = emit_error;
        self
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, HashSet<(i64, String)>> {
        self.removed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the removal of `slug` from device `device_id` waits for its next heartbeat.
    pub fn is_removed(&self, device_id: i64, slug: &str) -> bool {
        self.lock().contains(&(device_id, slug.to_owned()))
    }

    /// The slugs whose removal from `device_id` waits for its next heartbeat. The hub forgets
    /// them once that heartbeat is saved.
    pub(crate) fn removed_from(
        pending: &HashSet<(i64, String)>,
        device_id: i64,
    ) -> BTreeSet<String> {
        let of_device = pending.iter().filter(|(id, _)| *id == device_id);
        of_device.map(|(_, slug)| slug.clone()).collect()
    }

    pub(crate) fn emit_error(&self, source: &str, err: &str) {
        (self.emit_error)(source, err);
    }

    pub(crate) fn announce(&self) {
        (self.announce)();
    }
}

/// Go `afterRemoteRemove` (lead_workers.go:580-611): a remove took every copy of `slug`
/// off worker `device_id`.
///
/// - The worker's services drop `slug` at once (Go `DropFleetService`).
/// - The pair waits in `copies` for the worker's next heartbeat, so a heartbeat sent
///   before the removal cannot list `slug` again.
/// - When no copy is left here or on a confirmed worker or phone ([`copies_left`]), the
///   removal is marked (Go `MarkRemoved`), so a balance left on the account no longer
///   brings its account links back. A read that fails marks nothing: an unknown copy may
///   still run.
/// - The window is told, unless the first write failed. Every error goes to Go's
///   `"worker-command"` error source.
pub fn after_remote_remove(
    db: &(impl FleetDb + ?Sized),
    copies: &FleetCopies,
    device_id: i64,
    slug: &str,
) {
    let mut pending = copies.lock();
    if let Err(err) = db::write(db, |c| drop_fleet_service(c, device_id, slug)) {
        drop(pending);
        copies.emit_error("worker-command", &err);
        return;
    }
    pending.insert((device_id, slug.to_owned()));
    let marked = db::write(db, |c| {
        if copies_left(c, slug)? {
            return Ok(());
        }
        mark_removed(c, slug)
    });
    drop(pending);
    copies.announce();
    if let Err(err) = marked {
        copies.emit_error("worker-command", &err);
    }
}

/// Whether the user was asked about every copy that a removal of `slug` takes away: `named` are
/// those of the question. The removal of copy 1 takes the others with it, and the worker can have
/// reported one more while the question was open.
pub fn removal_was_asked(
    db: &(impl FleetDb + ?Sized),
    worker_id: i64,
    slug: &str,
    named: &[i32],
) -> Result<(), String> {
    let reports = db::read(db, fleet_reports)?;
    let copies = reports.get(&worker_id).into_iter();
    let mut copies = copies.flat_map(|r| &r.containers);
    if copies.any(|c| c.slug == slug && c.managed && !named.contains(&c.instance.max(1))) {
        return Err(text("go.services.removalChanged", &[]));
    }
    Ok(())
}

/// **F12**: `CommandWorkerCopy` (Go `lead_workers.go:544-571`).
///
/// `service` is the catalog entry for `slug` when there is one (Go `a.catalog.Get(slug)`;
/// a missing entry times out as stop_timeout 0, not fence-gated).
///
/// After `remove` of copy 1 it runs [`after_remote_remove`] (Go `:564-566`). A failed
/// write of the copy's new status goes to `copies`' error source, as Go's `emitError`.
#[allow(clippy::too_many_arguments)]
pub async fn command_worker_copy(
    db: &(impl FleetDb + ?Sized),
    copies: &FleetCopies,
    master_key: &[u8; 32],
    joined: bool,
    fleet_server_enabled: bool,
    worker_id: i64,
    slug: &str,
    command: &str,
    instance: i32,
    service: Option<&LeadServiceMeta>,
    transport: &dyn WorkerCommandTransport,
    now: DateTime<Utc>,
    cancel: CancellationToken,
) -> Result<String, String> {
    if !matches!(command, CMD_STOP | CMD_START | CMD_RESTART | CMD_REMOVE) {
        let command = go_quote(command);
        return Err(text("go.app.lead.unknownCommand", &[("command", &command)]));
    }
    let target = db::read(db, |c| {
        resolve_worker(c, master_key, joined, fleet_server_enabled, worker_id, now)
    })?;
    let instance = instance.max(1);
    let (stop, fence) = service.map_or((0, false), |s| (s.stop_timeout, s.fence_gated));
    let timeout = command_timeout(command, stop, fence);
    transport
        .command(
            &target.device.endpoint,
            target.key.expose(),
            slug,
            command,
            instance,
            timeout,
            cancel,
        )
        .await
        .map_err(|e| format!("{}: {e}", target.device.name))?;

    let new_status = match command {
        CMD_STOP => "exited",
        CMD_START | CMD_RESTART => "running",
        _ => "",
    };
    if let Err(err) = db::write(db, |c| {
        mark_fleet_copy(c, target.device.id, slug, instance, new_status)
    }) {
        copies.emit_error("worker-command", &err);
    }
    if command == CMD_REMOVE && instance == 1 {
        after_remote_remove(db, copies, target.device.id, slug);
    }
    Ok(i18n::t_params(
        &i18n::current(),
        "go.app.lead.commandDone",
        &serde_json::json!({
            "instance": instance,
            "slug": slug,
            "worker": target.device.name,
            "command": command,
        }),
    ))
}

// ---------------------------------------------------------------------------
// HTTP client (Go internal/workerapi/client.go).

/// Production HTTP client for lead→worker commands (Go `workerapi.Client`).
///
/// Never follows a redirect (the worker's key goes only to the address it reported),
/// gives each call its own timeout (Go `DeployTimeout`/`CommandTimeout`, 30 s for a
/// lookup), reads at most 1 MiB + 1 byte of any reply, and masks env values of 8 or
/// more characters in the worker's text.
pub struct HttpWorkerCommandTransport {
    clients: Clients,
}

fn worker_client() -> reqwest::ClientBuilder {
    crate::protocol::http_client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
}

impl HttpWorkerCommandTransport {
    pub fn new() -> Result<Self, String> {
        let clients = Clients::new(worker_client, worker_address)
            .map_err(|e| format!("failed to build worker HTTP client: {e}"))?;
        Ok(Self { clients })
    }
}

/// Go `workerapi.ContainerRef`.
fn is_valid_container_ref(s: &str) -> bool {
    s == NO_CONTAINER
        || (s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// Go `forwardableCodes` (`client.go:374-395`).
fn is_forwardable_code(code: &str) -> bool {
    matches!(
        code,
        "self_update_unavailable"
            | "isolation_check_busy"
            | "isolation_check_unavailable"
            | "critical_volume_mount"
            | "step_up_required"
            | "replace_existing"
            | "deploy_target_changed"
            | "step_up_rejected"
            | "restore_unfinished"
            | "restore_cleared"
            | "route_locked"
            | "proxied_only"
            | "route_not_tunnel"
            | "route_unknown"
            | "routed_copy_may_exist"
            | "critical_volume"
            | "copy_not_found"
    )
}

/// Go `clean` (`client.go:450-472`).
fn clean_worker_text(text: &str, env: &BTreeMap<String, String>) -> String {
    let mut values: Vec<&str> = env
        .values()
        .map(String::as_str)
        .filter(|v| v.len() >= MASK_MIN_LEN)
        .collect();
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    let mut out = text.to_owned();
    for v in values {
        out = out.replace(v, "***");
    }
    let collapsed: String = out
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if collapsed.chars().count() > WORKER_TEXT_MAX {
        let prefix: String = collapsed.chars().take(WORKER_TEXT_MAX - 1).collect();
        format!("{}…", prefix.trim_end())
    } else {
        collapsed
    }
}

/// Go `failureText` (`client.go:475-480`).
fn failure_text(status: u16) -> String {
    if status == 404 {
        "The worker does not have this route; update CashPilot Club on the worker".to_owned()
    } else {
        format!("Worker request failed (HTTP {status}); the worker's log has the reason")
    }
}

/// Go `refusal` (`client.go:409-445`).
fn parse_worker_refusal(
    status: u16,
    body: &[u8],
    sent_env: &BTreeMap<String, String>,
) -> WorkerClientError {
    let unknown = matches!(status, 502 | 504 | 520 | 524);
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(body)
        && let Some(detail) = val.get("detail").filter(|d| !d.is_null())
    {
        if let Some(obj) = detail.as_object()
            && let Some(code) = obj.get("error").and_then(|v| v.as_str())
            && is_forwardable_code(code)
        {
            let mut message = clean_worker_text(
                obj.get("message").and_then(|v| v.as_str()).unwrap_or(""),
                sent_env,
            );
            if message.is_empty() {
                message = failure_text(status);
            }
            let current = obj
                .get("current_container")
                .and_then(|v| v.as_str())
                .filter(|s| is_valid_container_ref(s))
                .unwrap_or("")
                .to_owned();
            return WorkerClientError {
                status,
                code: code.to_owned(),
                message,
                unknown,
                current_container: current,
                missing_endpoint: false,
            };
        }
        if matches!(status, 400 | 401 | 403 | 404 | 409 | 503)
            && let Some(text) = detail.as_str()
        {
            if text == "Not Found" {
                return WorkerClientError {
                    status,
                    message: failure_text(status),
                    missing_endpoint: status == 404,
                    ..WorkerClientError::default()
                };
            }
            let cleaned = clean_worker_text(text, sent_env);
            if !cleaned.is_empty() {
                return WorkerClientError {
                    status,
                    message: cleaned,
                    ..WorkerClientError::default()
                };
            }
        }
    }
    WorkerClientError {
        status,
        message: failure_text(status),
        unknown,
        ..WorkerClientError::default()
    }
}

/// Go `unknownDeployReply` (`client.go:335-340`).
fn unknown_deploy_reply(status: u16) -> WorkerClientError {
    WorkerClientError {
        status,
        unknown: true,
        message: "The worker deploy outcome is unknown. CashPilot Club did not get a complete success reply. Check the worker before trying again.".to_owned(),
        ..WorkerClientError::default()
    }
}

/// Go `%g` of a whole or fractional number of seconds.
fn go_seconds(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs.fract() == 0.0 {
        format!("{secs:.0}")
    } else {
        format!("{secs}")
    }
}

const UNREACHABLE: &str = "Could not reach the worker: it did not take the connection. Check that it runs and that this computer can reach its address.";
const DROPPED: &str = "The connection to the worker dropped before it answered. It may still be working on it; check the worker.";

/// Go `transportError` (`client.go:352-367`).
fn transport_error(err: &reqwest::Error, timeout: Duration) -> WorkerClientError {
    if let Some(why) = refused(err) {
        return WorkerClientError::failed(match why {
            Refused::Public => text(PLAIN_HTTP, &[]),
            Refused::Loopback => LOOPBACK.to_owned(),
            Refused::Metadata => METADATA.to_owned(),
        });
    }
    if err.is_timeout() {
        if err.is_connect() {
            return WorkerClientError {
                status: 503,
                message: UNREACHABLE.to_owned(),
                ..WorkerClientError::default()
            };
        }
        return timeout_error(timeout);
    }
    if err.is_connect() {
        return WorkerClientError {
            status: 503,
            message: UNREACHABLE.to_owned(),
            ..WorkerClientError::default()
        };
    }
    WorkerClientError {
        status: 504,
        unknown: true,
        message: DROPPED.to_owned(),
        ..WorkerClientError::default()
    }
}

fn timeout_error(timeout: Duration) -> WorkerClientError {
    WorkerClientError {
        status: 504,
        unknown: true,
        message: format!(
            "The worker did not answer within {} s. It may still be working on it; check the worker.",
            go_seconds(timeout)
        ),
        ..WorkerClientError::default()
    }
}

fn encode_path_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for b in seg.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Read at most `limit + 1` bytes of a reply body (Go `io.LimitReader(body, max+1)`),
/// stopping as soon as the cap is passed so a hostile peer cannot make us buffer more.
async fn read_capped(
    resp: &mut reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, reqwest::Error> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        let room = (limit + 1).saturating_sub(out.len());
        out.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if out.len() > limit {
            break;
        }
    }
    Ok(out)
}

struct Call<'a> {
    method: reqwest::Method,
    base_url: &'a str,
    auth_key: &'a str,
    path: String,
    body: Option<Vec<u8>>,
    sent_env: Option<&'a BTreeMap<String, String>>,
    timeout: Duration,
    is_deploy: bool,
}

impl HttpWorkerCommandTransport {
    /// Go `Client.do` (`client.go:264-333`): the reply body of a 2xx answer.
    async fn call(
        &self,
        call: Call<'_>,
        cancel: CancellationToken,
    ) -> Result<Vec<u8>, WorkerClientError> {
        let base = valid_worker_base_url(call.base_url).map_err(WorkerClientError::failed)?;
        let timeout = if call.timeout.is_zero() {
            DEFAULT_CALL_TIMEOUT
        } else {
            call.timeout
        };
        let mut req = self
            .clients
            .of(&base)
            .request(call.method, format!("{base}{}", call.path))
            .timeout(timeout);
        if let Some(body) = call.body {
            req = req.header("Content-Type", "application/json").body(body);
        }
        if !call.auth_key.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", call.auth_key));
        }
        let deploy_unknown = |mut e: WorkerClientError| {
            if call.is_deploy && e.unknown {
                e.message = format!("The worker deploy outcome is unknown. {}", e.message);
            }
            e
        };
        let exchange = async {
            let mut resp = req
                .send()
                .await
                .map_err(|e| deploy_unknown(transport_error(&e, timeout)))?;
            let status = resp.status().as_u16();
            let raw = read_capped(&mut resp, MAX_REPLY_BYTES).await;
            Ok::<_, WorkerClientError>((status, raw))
        };
        let (status, raw) = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(deploy_unknown(WorkerClientError {
                    status: 504,
                    unknown: true,
                    message: DROPPED.to_owned(),
                    ..WorkerClientError::default()
                }));
            }
            res = exchange => res?,
        };
        if call.is_deploy && raw.as_ref().is_ok_and(|r| r.len() > MAX_REPLY_BYTES) {
            return Err(unknown_deploy_reply(status));
        }
        let raw = match raw {
            Ok(r) => r,
            Err(_) if call.is_deploy => return Err(unknown_deploy_reply(status)),
            // Go ignores a read error outside a deploy: what arrived is parsed.
            Err(_) => Vec::new(),
        };
        if status >= 400 {
            let mut sent = call.sent_env.cloned().unwrap_or_default();
            // Go masks only the values of the deploy: a worker that repeats the request in its
            // refusal would show the user the key as well.
            sent.insert(String::new(), call.auth_key.to_owned());
            let failure = parse_worker_refusal(status, &raw, &sent);
            if call.is_deploy && failure.unknown {
                return Err(unknown_deploy_reply(status));
            }
            return Err(failure);
        }
        if !(200..300).contains(&status) {
            if call.is_deploy {
                return Err(unknown_deploy_reply(status));
            }
            // Redirects are not followed, so a 3xx means the worker did not run the
            // request here. Go returns success for it (`client.go:319-333`), which
            // records a stop or remove that never happened.
            return Err(WorkerClientError {
                status,
                message: failure_text(status),
                ..WorkerClientError::default()
            });
        }
        Ok(raw)
    }
}

const NOT_READABLE: &str =
    "The worker answered, but not in a form this app reads; update the worker";

impl WorkerCommandTransport for HttpWorkerCommandTransport {
    fn deploy_state<'a>(
        &'a self,
        base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployState, WorkerClientError>> {
        Box::pin(async move {
            let raw = match self
                .call(
                    Call {
                        method: reqwest::Method::GET,
                        base_url,
                        auth_key,
                        path: format!(
                            "/api/containers/{}/deploy-checked",
                            encode_path_segment(slug)
                        ),
                        body: None,
                        sent_env: None,
                        timeout: Duration::ZERO,
                        is_deploy: false,
                    },
                    cancel,
                )
                .await
            {
                Ok(raw) => raw,
                Err(e) if e.missing_endpoint => return Ok(RemoteDeployState::default()),
                Err(e) => return Err(e),
            };
            if raw.iter().all(u8::is_ascii_whitespace) {
                return Err(WorkerClientError::failed(
                    "the worker did not answer the container lookup",
                ));
            }
            let obj: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&raw)
                .map_err(|_| WorkerClientError::failed(NOT_READABLE))?;
            let exists = obj.get("exists").and_then(|v| v.as_bool()).ok_or_else(|| {
                WorkerClientError::failed("the worker did not answer the container lookup")
            })?;
            let mut state = RemoteDeployState {
                checked: true,
                exists,
                container: String::new(),
            };
            if let Some(raw_id) = obj.get("expected_container") {
                let id = raw_id
                    .as_str()
                    .filter(|s| is_valid_container_ref(s) && (*s != NO_CONTAINER) == exists)
                    .ok_or_else(|| {
                        WorkerClientError::failed(
                            "the worker answered the container lookup with an ID this app cannot use; update the worker",
                        )
                    })?;
                state.container = id.to_owned();
            }
            Ok(state)
        })
    }

    fn legacy_deploy_target_exists<'a>(
        &'a self,
        base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<bool, WorkerClientError>> {
        Box::pin(async move {
            let raw = self
                .call(
                    Call {
                        method: reqwest::Method::GET,
                        base_url,
                        auth_key,
                        path: "/api/containers".to_owned(),
                        body: None,
                        sent_env: None,
                        timeout: Duration::ZERO,
                        is_deploy: false,
                    },
                    cancel,
                )
                .await?;
            if raw.iter().all(u8::is_ascii_whitespace) {
                return Ok(false);
            }
            #[derive(Deserialize)]
            struct Row {
                #[serde(default)]
                name: String,
            }
            let rows: Vec<Row> = serde_json::from_slice(&raw)
                .map_err(|_| WorkerClientError::failed(NOT_READABLE))?;
            let want = format!("cashpilot-{slug}");
            Ok(rows.iter().any(|r| r.name == want))
        })
    }

    fn deploy<'a>(
        &'a self,
        base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        spec: &'a RemoteDeploySpec,
        checked: bool,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployAnswer, WorkerClientError>> {
        Box::pin(async move {
            let suffix = if checked {
                "/deploy-checked"
            } else {
                "/deploy"
            };
            let body = serde_json::to_vec(spec)
                .map_err(|e| WorkerClientError::failed(format!("encode deploy spec: {e}")))?;
            let raw = self
                .call(
                    Call {
                        method: reqwest::Method::POST,
                        base_url,
                        auth_key,
                        path: format!("/api/containers/{}{suffix}", encode_path_segment(slug)),
                        body: Some(body),
                        sent_env: Some(&spec.env),
                        timeout,
                        is_deploy: true,
                    },
                    cancel,
                )
                .await?;
            #[derive(Deserialize)]
            struct DeployWire {
                #[serde(default)]
                status: String,
                #[serde(default)]
                container_id: String,
                #[serde(default)]
                kept_mounts: Option<Vec<KeptMount>>,
            }
            let parsed: DeployWire =
                serde_json::from_slice(&raw).map_err(|_| unknown_deploy_reply(200))?;
            if parsed.status != "deployed" || parsed.container_id.trim().is_empty() {
                return Err(unknown_deploy_reply(200));
            }
            Ok(RemoteDeployAnswer {
                container_id: parsed.container_id,
                kept_mounts: parsed.kept_mounts.unwrap_or_default(),
            })
        })
    }

    fn command<'a>(
        &'a self,
        base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        command: &'a str,
        instance: i32,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), WorkerClientError>> {
        Box::pin(async move {
            let escaped = encode_path_segment(slug);
            let (method, path) = match command {
                CMD_STOP | CMD_START | CMD_RESTART => (
                    reqwest::Method::POST,
                    if instance > 1 {
                        format!("/api/containers/{escaped}/{command}?instance={instance}")
                    } else {
                        format!("/api/containers/{escaped}/{command}")
                    },
                ),
                CMD_REMOVE => (
                    reqwest::Method::DELETE,
                    if instance > 1 {
                        format!("/api/containers/{escaped}/instances/{instance}")
                    } else {
                        format!("/api/containers/{escaped}")
                    },
                ),
                other => {
                    return Err(WorkerClientError::failed(format!(
                        "unknown command {}: use stop, start, restart or remove",
                        go_quote(other)
                    )));
                }
            };
            self.call(
                Call {
                    method,
                    base_url,
                    auth_key,
                    path,
                    body: None,
                    sent_env: None,
                    timeout,
                    is_deploy: false,
                },
                cancel,
            )
            .await
            .map(|_| ())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plain_http::testing::{PUBLIC, all_public, clients, count, one_at_home, with_https};
    use std::net::SocketAddr;
    use std::sync::atomic::Ordering;
    use tokio::net::TcpListener;

    fn rule(ip: IpAddr) -> Result<(), Refused> {
        worker_address(one_at_home(ip))
    }

    fn sender(answers: &[&[&str]]) -> HttpWorkerCommandTransport {
        let clients = clients(worker_client, rule, answers);
        HttpWorkerCommandTransport { clients }
    }

    /// What each of the four commands said.
    async fn all_four(sender: &HttpWorkerCommandTransport, base: &str) -> Vec<WorkerClientError> {
        let (key, slug, wait) = ("k", "earner", Duration::from_secs(20));
        let stop = CancellationToken::new;
        let spec = RemoteDeploySpec::default();
        let state = sender.deploy_state(base, key, slug, stop()).await.err();
        let legacy = sender.legacy_deploy_target_exists(base, key, slug, stop());
        let legacy = legacy.await.err();
        let deploy = sender.deploy(base, key, slug, &spec, false, wait, stop());
        let deploy = deploy.await.err();
        let command = sender.command(base, key, slug, CMD_STOP, 1, wait, stop());
        let command = command.await.err();
        let said = [state, legacy, deploy, command];
        said.into_iter().map(Option::unwrap).collect()
    }

    /// The same address is a public computer first and one at home after that, so only the check
    /// can keep a request back.
    #[tokio::test]
    async fn no_request_leaves_for_a_public_address_on_plain_http() {
        let plain = text(PLAIN_HTTP, &[]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let reached = count(listener);
        let to_public = HttpWorkerCommandTransport {
            clients: clients(
                worker_client,
                |ip| worker_address(all_public(ip)),
                &[&["127.0.0.1"]],
            ),
        };
        for host in ["worker.lan", "nas", "worker.example.com"] {
            let base = format!("http://{host}:{port}");
            let said = all_four(&to_public, &base).await;
            assert_eq!(reached.load(Ordering::SeqCst), 0, "{host}");
            for e in said {
                assert_eq!((e.message.as_str(), e.unknown), (plain.as_str(), false));
            }
        }

        let base = format!("http://worker.lan:{port}");
        for e in all_four(&sender(&[&["127.0.0.1"]]), &base).await {
            assert_ne!(e.message, plain);
        }
        assert_eq!(reached.load(Ordering::SeqCst), 4);
    }

    /// A name with a public and a private address works over the private one. The second address
    /// of this computer is `127.0.0.2`, or `::1` where the system has no such one. A computer with
    /// neither still shows that the private one is used.
    #[tokio::test]
    async fn a_mixed_answer_goes_to_the_private_address_only() {
        let mut found = None;
        'search: for _ in 0..20 {
            let home = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = home.local_addr().unwrap().port();
            for second in ["127.0.0.2", "::1"] {
                let ip: IpAddr = second.parse().unwrap();
                if let Ok(public) = TcpListener::bind((ip, port)).await {
                    found = Some((home, port, second, Some(public)));
                    break 'search;
                }
            }
            found = Some((home, port, PUBLIC, None));
        }
        let (home, port, second, public) = found.unwrap();
        let (home, public) = (count(home), public.map(count));
        let sender = sender(&[&[second, "127.0.0.1"]]);
        all_four(&sender, &format!("http://worker.lan:{port}")).await;
        assert_eq!(home.load(Ordering::SeqCst), 4);
        assert_eq!(public.map_or(0, |n| n.load(Ordering::SeqCst)), 0);
    }

    /// Each new connection asks again and is checked again.
    #[tokio::test]
    async fn an_answer_that_changes_is_checked_again() {
        let home = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://worker.lan:{}", home.local_addr().unwrap().port());
        let reached = count(home);
        let sender = sender(&[
            &["127.0.0.1"],
            &[PUBLIC],
            &["127.0.0.3"],
            &["169.254.169.254"],
        ]);
        let said = all_four(&sender, &base).await;
        let said: Vec<&str> = said.iter().map(|e| e.message.as_str()).collect();
        let plain = text(PLAIN_HTTP, &[]);
        assert_eq!(said[1..], [plain.as_str(), LOOPBACK, METADATA]);
        assert_eq!(reached.load(Ordering::SeqCst), 1);
    }

    /// Over https a public address is right.
    #[tokio::test]
    async fn https_goes_to_a_public_address() {
        let public = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = public.local_addr().unwrap();
        let reached = count(public);
        // Only the client for https knows the way to the listener.
        let https = worker_client().resolve("worker.example.com", addr);
        let clients = with_https(
            clients(worker_client, rule, &[&[PUBLIC]]),
            https.build().unwrap(),
        );
        let sender = HttpWorkerCommandTransport { clients };
        let base = format!("https://worker.example.com:{}", addr.port());
        for e in all_four(&sender, &base).await {
            assert_ne!(e.message, text(PLAIN_HTTP, &[]));
        }
        assert!(reached.load(Ordering::SeqCst) >= 4);
    }

    /// A lookup without an answer says nothing about plain http.
    #[tokio::test]
    async fn a_lookup_that_fails_is_a_worker_that_is_not_reached() {
        for e in all_four(&sender(&[&[]]), "http://worker.lan:8081").await {
            assert_eq!((e.status, e.message.as_str()), (503, UNREACHABLE));
        }
    }

    /// A lookup that does not end stays inside the time of the call, and a cancel ends it.
    #[tokio::test]
    async fn a_slow_lookup_ends_with_the_call() {
        let (sender, base) = (sender(&[]), "http://worker.lan:8081");
        let (short, long) = (Duration::from_millis(50), Duration::from_secs(300));
        let stop = CancellationToken::new();
        let late = sender.command(base, "k", "earner", CMD_STOP, 1, short, stop.clone());
        assert_eq!(
            late.await.unwrap_err().message,
            timeout_error(short).message
        );
        let cancelled = sender.command(base, "k", "earner", CMD_STOP, 1, long, stop.clone());
        stop.cancel();
        assert_eq!(cancelled.await.unwrap_err().message, DROPPED);
    }
}
