//! Lead-to-worker commands (**F11** `DeployToWorker`, **F12** `CommandWorkerCopy`).
//!
//! Matches Go `lead_workers.go`, `internal/workerapi/client.go`, `client_spec.go`,
//! and `client_stepup.go`:
//! - Verifies lead mode and `fleet_server_enabled` (refuses while joined or hub off).
//! - Validates worker endpoint URL (rejects non-HTTP(S), user-info, query, fragment,
//!   and loopback including `[::1]` and `[::ffff:127.0.0.1]`).
//! - `DeployToWorker` builds the full catalog `RemoteDeploySpec` (env defaults, stored
//!   credentials, `{hostname}` device name, ports, volumes, capabilities, devices,
//!   command, arch image), refuses seed-file wallet services on the lead side, serializes
//!   deploys under a mutex, enforces worker identity binding (`worker_changed`), checked
//!   container replacement (`replace_existing` / `deploy_target_changed`), legacy
//!   container detection (`GET /api/containers`), shared per-device identity check
//!   (`identity_in_use`), and custom-image step-up approval (`step_up_required`) signed
//!   byte-identically to Go `workerapi.Sign` / web `app/step_up.py`.
//! - `CommandWorkerCopy` sends `stop`, `start`, `restart`, or `remove` and updates the
//!   stored `FleetReport` immediately via `mark_fleet_copy`.
//! - `HttpWorkerCommandTransport` is the production HTTP client for lead→worker calls
//!   with no-redirect key protection, 1 MiB response cap, and credential masking.

use crate::store_fleet::{
    FleetDevice, FleetReport, effective_fleet_status, fleet_command_key, fleet_offline_after_secs,
    fleet_reports, has_deployment, list_fleet_devices, mark_fleet_copy,
};
use crate::worker_api::NO_CONTAINER;
use base64::Engine;
use cashpilot_desktop_app::BoxFuture;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;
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
const MAX_REPLY_BYTES: usize = 1 << 20;
const WORKER_TEXT_MAX: usize = 400;
const MASK_MIN_LEN: usize = 8;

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

/// One volume mount matching Go `workerapi.Mount` (`{"bind": target, "mode": "rw"}`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountSpec {
    pub bind: String,
    pub mode: String,
}

/// One declared catalog env variable for lead-side spec building.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvVarMeta {
    pub key: String,
    pub label: String,
    pub default: String,
    pub required: bool,
    pub per_device: bool,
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

/// Service metadata needed by `DeployToWorker` (F11, matches Go `catalog.Service` subset).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeadServiceMeta {
    pub slug: String,
    pub name: String,
    pub default_image: String,
    pub arch_images: BTreeMap<String, String>,
    pub keeps_identity: bool,
    pub wallet_seed_file: bool,
    pub custom: bool,
    pub manual_only: bool,
    pub fence_gated: bool,
    pub env_vars: Vec<EnvVarMeta>,
    pub ports: BTreeMap<String, serde_json::Value>,
    pub volumes: BTreeMap<String, MountSpec>,
    pub network_mode: Option<String>,
    pub cap_add: Vec<String>,
    pub devices: Vec<String>,
    pub privileged: bool,
    pub command: Option<String>,
    pub per_device_keys: Vec<String>,
}

/// Result of `GET /api/containers/{slug}/deploy-checked` on a remote worker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteDeployState {
    pub checked: bool,
    pub exists: bool,
    /// Full Docker ID, `"none"`, or `""` for legacy workers.
    pub container: String,
}

/// Payload sent to a remote worker's deploy endpoint (matches Go `workerapi.DeploySpec`).
/// Custom `Debug` redacts `env` and `approval`.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct RemoteDeploySpec {
    pub image: String,
    pub env: BTreeMap<String, String>,
    pub hostname: Option<String>,
    pub ports: BTreeMap<String, serde_json::Value>,
    pub volumes: BTreeMap<String, MountSpec>,
    pub network_mode: Option<String>,
    pub cap_add: Vec<String>,
    pub devices: Vec<String>,
    pub privileged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub moved_mounts: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub approval: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub replace_existing: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub expected_container: String,
}

impl fmt::Debug for RemoteDeploySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteDeploySpec")
            .field("image", &self.image)
            .field("env", &"<hidden>")
            .field("hostname", &self.hostname)
            .field("ports", &self.ports)
            .field("volumes", &self.volumes)
            .field("network_mode", &self.network_mode)
            .field("cap_add", &self.cap_add)
            .field("devices", &self.devices)
            .field("privileged", &self.privileged)
            .field("command", &self.command)
            .field("moved_mounts", &self.moved_mounts)
            .field("expected_container", &self.expected_container)
            .field("replace_existing", &self.replace_existing)
            .field(
                "approval",
                &if self.approval.is_empty() {
                    ""
                } else {
                    "<hidden>"
                },
            )
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteDeployAnswer {
    pub container_id: String,
    pub kept_mounts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerClientError {
    Refused {
        code: String,
        message: String,
        current_container: String,
    },
    Failed(String),
}

impl fmt::Display for WorkerClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused { code, message, .. } => write!(f, "{message} ({code})"),
            Self::Failed(m) => f.write_str(m),
        }
    }
}

/// Narrow transport seam for lead-to-worker HTTP commands (F11, F12).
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
        _base_url: &'a str,
        _auth_key: &'a str,
        _slug: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<bool, WorkerClientError>> {
        Box::pin(async { Ok(false) })
    }

    fn deploy<'a>(
        &'a self,
        base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        spec: &'a RemoteDeploySpec,
        checked: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployAnswer, WorkerClientError>>;

    fn command<'a>(
        &'a self,
        base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        command: &'a str,
        instance: i32,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), WorkerClientError>>;
}

/// Validate a worker base URL before sending any worker key to it:
/// - must be `http://` or `https://` with a non-empty host;
/// - rejects user-info, query strings, and fragments (matching Go `workerapi.ValidBaseURL`);
/// - rejects loopback targets (`localhost`, `127.0.0.0/8`, `[::1]`, `[::ffff:127.0.0.1]`).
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
    if host.eq_ignore_ascii_case("localhost") {
        return Err("worker URL cannot point to loopback".to_owned());
    }
    let bare = host.trim_matches(['[', ']']);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        let canonical = ip.to_canonical();
        if canonical.is_loopback() {
            return Err("worker URL cannot point to loopback".to_owned());
        }
    }
    Ok(trimmed.to_owned())
}

/// Plain-language reason why `device` cannot take commands right now, or `""` when it can.
pub fn worker_reason(device: &FleetDevice, online: bool, key_known: bool) -> String {
    if !online {
        return format!("{} is offline.", device.name);
    }
    if device.endpoint.trim().is_empty() {
        return format!(
            "{} has no command URL configured (CASHPILOT_WORKER_URL).",
            device.name
        );
    }
    if !key_known {
        return format!(
            "{} confirmed a key this computer does not hold; re-enrol it or wait 10 minutes.",
            device.name
        );
    }
    if let Err(err) = valid_worker_base_url(&device.endpoint) {
        return format!("{}: {err}.", device.name);
    }
    String::new()
}

/// Compute the worker identity string `client_id@endpoint` used to bind deploy confirmations.
pub fn worker_identity(report: &FleetReport, device: &FleetDevice) -> String {
    format!(
        "{}@{}",
        report.client_id.trim(),
        device.endpoint.trim().trim_end_matches('/')
    )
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

/// Refuse seed-file wallet services on remote workers (matches Go `CheckRemoteWalletDeploy`).
pub fn check_remote_wallet_deploy(service: &LeadServiceMeta) -> Result<(), String> {
    if service.wallet_seed_file {
        let name = if service.name.is_empty() {
            &service.slug
        } else {
            &service.name
        };
        return Err(format!(
            "{name} keeps its wallet seed phrase in a file on the machine that runs it, \
             so it runs only on this computer for now. Choose This computer in Where. Nothing was deployed"
        ));
    }
    Ok(())
}

/// Validate a custom Docker image reference (rejects whitespace, control chars, or leading `-`).
pub fn validate_custom_image(image: &str) -> Result<(), String> {
    let trimmed = image.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.starts_with('-') || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("invalid custom Docker image reference".to_owned());
    }
    Ok(())
}

/// Compute the deterministic worker device name for `{hostname}` substitution
/// (matches Go `workerapi.DeviceName`).
pub fn device_name(prefix: &str, client_id: &str, worker_id: i64) -> String {
    let mut clean = String::new();
    let mut prev_dash = false;
    for ch in prefix.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            clean.push(ch);
            prev_dash = false;
        } else if !prev_dash && !clean.is_empty() {
            clean.push('-');
            prev_dash = true;
        }
    }
    let clean = clean.trim_matches('-');
    let truncated = if clean.len() > 32 {
        clean[..32].trim_matches('-')
    } else {
        clean
    };
    let base = if truncated.is_empty() {
        "cashpilot"
    } else {
        truncated
    };
    let identity = if client_id.is_empty() {
        format!("worker-id:{worker_id}")
    } else {
        client_id.to_owned()
    };
    let digest = hex::encode(Sha256::digest(
        format!("cashpilot-device-name:{identity}").as_bytes(),
    ));
    format!("{base}-{}", &digest[..8])
}

fn fill_env_vars(template: &str, env: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let key = &after[..end];
            if !key.is_empty()
                && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && let Some(val) = env.get(key)
            {
                out.push_str(val);
            } else {
                out.push_str(&rest[start..start + 2 + end + 1]);
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

/// Build the full catalog [`RemoteDeploySpec`] for a remote worker (matches Go `BuildDeploySpec`).
#[allow(clippy::too_many_arguments)]
pub fn build_remote_deploy_spec(
    service: &LeadServiceMeta,
    typed: &BTreeMap<String, String>,
    stored: &BTreeMap<String, String>,
    local_hostname: &str,
    worker_device_name: &str,
    worker_arch: &str,
    custom_image: &str,
) -> Result<RemoteDeploySpec, String> {
    let name = if service.name.is_empty() {
        &service.slug
    } else {
        &service.name
    };
    if service.custom {
        return Err(format!(
            "{name} is a custom service, which runs only on this computer for now"
        ));
    }
    check_remote_wallet_deploy(service)?;
    if service.manual_only || service.default_image.trim().is_empty() {
        return Err(format!(
            "{name} has no Docker image, so a worker cannot run it"
        ));
    }
    let custom = custom_image.trim();
    validate_custom_image(custom)?;
    if !custom.is_empty() && service.fence_gated {
        return Err(format!(
            "{name} runs only the image the catalog pins, since it holds NET_ADMIN in its own namespace; clear the Image box"
        ));
    }

    // Build env from catalog defaults -> stored -> typed, substituting {hostname}.
    let mut env = BTreeMap::new();
    let mut typed_non_default = std::collections::BTreeSet::new();
    if service.env_vars.is_empty() {
        for (k, v) in stored {
            if !v.trim().is_empty() {
                env.insert(k.clone(), v.trim().to_owned());
            }
        }
        for (k, v) in typed {
            if !v.trim().is_empty() {
                env.insert(k.clone(), v.trim().to_owned());
                typed_non_default.insert(k.clone());
            }
        }
    } else {
        for var in &service.env_vars {
            let mut val = var.default.clone();
            if let Some(s) = stored.get(&var.key)
                && !s.trim().is_empty()
            {
                val = s.trim().to_owned();
            }
            if let Some(t) = typed.get(&var.key)
                && !t.trim().is_empty()
            {
                val = t.trim().to_owned();
                if val != var.default.trim() {
                    typed_non_default.insert(var.key.clone());
                }
            }
            if var.default.contains("{hostname}") {
                let prefilled = val == var.default
                    || (!local_hostname.is_empty()
                        && val == var.default.replace("{hostname}", local_hostname))
                    || val == var.default.replace("{hostname}", "desktop");
                if prefilled {
                    val = var.default.clone();
                }
            }
            env.insert(var.key.clone(), val);
        }
        let mut missing = Vec::new();
        for var in &service.env_vars {
            if var.required && env.get(&var.key).is_none_or(|v| v.trim().is_empty()) {
                missing.push(if var.label.is_empty() {
                    var.key.as_str()
                } else {
                    var.label.as_str()
                });
            }
        }
        if !missing.is_empty() {
            return Err(format!("missing required fields: {}", missing.join(", ")));
        }
    }
    for v in env.values_mut() {
        if v.contains("{hostname}") {
            *v = v.replace("{hostname}", worker_device_name);
        }
    }

    let image = if !custom.is_empty() {
        custom.to_owned()
    } else if let Some(arch_img) = service.arch_images.get(worker_arch)
        && !arch_img.trim().is_empty()
    {
        arch_img.clone()
    } else {
        service.default_image.clone()
    };

    let mut volumes = BTreeMap::new();
    let mut moved_mounts = Vec::new();
    for (src, mount) in &service.volumes {
        let filled_src = fill_env_vars(src, &env);
        for key in &typed_non_default {
            if src.contains(&format!("${{{key}}}")) {
                moved_mounts.push(mount.bind.clone());
                break;
            }
        }
        volumes.insert(filled_src, mount.clone());
    }
    moved_mounts.sort();
    moved_mounts.dedup();

    let command = service
        .command
        .as_deref()
        .filter(|c| !c.is_empty())
        .map(|c| fill_env_vars(c, &env));

    Ok(RemoteDeploySpec {
        image,
        env,
        hostname: None,
        ports: service.ports.clone(),
        volumes,
        network_mode: service.network_mode.clone(),
        cap_add: service.cap_add.clone(),
        devices: service.devices.clone(),
        privileged: service.privileged,
        command,
        moved_mounts,
        approval: String::new(),
        replace_existing: false,
        expected_container: String::new(),
    })
}

fn pick_worker(requested_id: i64, online_ids: &[i64]) -> Result<i64, String> {
    if requested_id > 0 {
        return Ok(requested_id);
    }
    match online_ids.len() {
        0 => Err("no online Docker worker is available".to_owned()),
        1 => Ok(online_ids[0]),
        _ => Err("more than one Docker worker is online; pick one".to_owned()),
    }
}

struct ResolvedWorker {
    device: FleetDevice,
    report: FleetReport,
    auth_key: String,
    own_key: String,
}

#[allow(clippy::too_many_arguments)]
fn resolve_worker(
    conn: &Connection,
    master_key: &[u8; 32],
    shared_fleet_key: &str,
    joined: bool,
    fleet_server_enabled: bool,
    requested_id: i64,
    now: DateTime<Utc>,
) -> Result<ResolvedWorker, String> {
    if joined {
        return Err("this computer is joined to a CashPilotClub server".to_owned());
    }
    if !fleet_server_enabled {
        return Err("Accept workers is turned off in Settings".to_owned());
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
        .ok_or_else(|| format!("no worker with id {id}"))?;
    let (key, confirmed) = fleet_command_key(conn, master_key, id)?;
    let online = effective_fleet_status(
        &device.status,
        &device.last_seen,
        fleet_offline_after_secs(&device.kind),
        now,
    ) == "online";
    let reason = worker_reason(&device, online, !key.is_empty() || !confirmed);
    if !reason.is_empty() {
        return Err(reason);
    }
    let (auth_key, own_key) = if confirmed {
        (key.clone(), key)
    } else {
        (shared_fleet_key.to_owned(), String::new())
    };
    let reports = fleet_reports(conn)?;
    let report = reports.get(&id).cloned().unwrap_or_default();
    Ok(ResolvedWorker {
        device,
        report,
        auth_key,
        own_key,
    })
}

fn boxes_running(conn: &Connection, slug: &str, except_id: i64) -> Vec<String> {
    let mut names = Vec::new();
    if has_deployment(conn, slug).unwrap_or(false) {
        names.push("this computer".to_owned());
    }
    let Ok(devices) = list_fleet_devices(conn) else {
        return names;
    };
    let reports = fleet_reports(conn).unwrap_or_default();
    for d in devices {
        if d.id == except_id || d.kind != "worker" {
            continue;
        }
        if let Some(r) = reports.get(&d.id)
            && r.containers.iter().any(|c| c.slug == slug && c.managed)
        {
            names.push(d.name);
        }
    }
    names
}

/// **F11**: `DeployToWorker`.
#[allow(clippy::too_many_arguments)]
pub async fn deploy_to_worker(
    conn: &Connection,
    master_key: &[u8; 32],
    shared_fleet_key: &str,
    joined: bool,
    fleet_server_enabled: bool,
    service: &LeadServiceMeta,
    req: &WorkerDeployRequest,
    transport: &dyn WorkerCommandTransport,
    now: DateTime<Utc>,
    cancel: CancellationToken,
) -> Result<WorkerDeployResult, String> {
    let _deploy_guard = WORKER_DEPLOY_MU.lock().await;

    // Enforce remote wallet-seed refusal and custom/manual checks before touching the worker.
    check_remote_wallet_deploy(service)?;

    let target = resolve_worker(
        conn,
        master_key,
        shared_fleet_key,
        joined,
        fleet_server_enabled,
        req.worker_id,
        now,
    )?;
    let identity = worker_identity(&target.report, &target.device);
    let mut result = WorkerDeployResult {
        worker: target.device.name.clone(),
        worker_identity: identity.clone(),
        ..WorkerDeployResult::default()
    };

    // Every confirmation applies only to the exact worker identity it was answered for.
    if (req.replace_existing
        || req.allow_shared_identity
        || req.confirmed
        || !req.worker_identity.is_empty())
        && req.worker_identity != identity
    {
        result.ask = ASK_WORKER_CHANGED.to_owned();
        result.message = format!(
            "Worker {} at {} changed since the confirmation prompt; confirm deploying {} to it.",
            target.device.name, target.device.endpoint, service.name
        );
        return Ok(result);
    }

    let state = transport
        .deploy_state(
            &target.device.endpoint,
            &target.auth_key,
            &service.slug,
            cancel.clone(),
        )
        .await
        .map_err(|e| {
            format!(
                "failed to check {} on {}: {e}",
                service.name, target.device.name
            )
        })?;

    let named = !state.container.is_empty();
    let legacy_yes = req.replace_existing && req.expected_container.is_empty();

    if named {
        if state.container != NO_CONTAINER
            && (!req.replace_existing || req.expected_container != state.container)
        {
            result.ask = ASK_REPLACE.to_owned();
            result.expected_container = state.container.clone();
            let short = &state.container[..state.container.len().min(12)];
            result.message = format!(
                "Replace container {short} of {} on {}?",
                service.name, target.device.name
            );
            return Ok(result);
        }
    } else if !legacy_yes {
        let legacy_exists = if state.checked {
            state.exists
        } else {
            transport
                .legacy_deploy_target_exists(
                    &target.device.endpoint,
                    &target.auth_key,
                    &service.slug,
                    cancel.clone(),
                )
                .await
                .unwrap_or(true)
        };
        if legacy_exists || !state.checked {
            result.ask = ASK_REPLACE.to_owned();
            result.message = format!(
                "Replace existing {} on {}?",
                service.name, target.device.name
            );
            return Ok(result);
        }
    }

    // Per-device identity sharing check.
    let mut carries_id = false;
    for key in &service.per_device_keys {
        if req.values.get(key).is_none_or(|v| v.trim().is_empty()) {
            continue;
        }
        carries_id = true;
        if !req.allow_shared_identity {
            let others = boxes_running(conn, &service.slug, target.device.id);
            if !others.is_empty() {
                result.ask = ASK_IDENTITY.to_owned();
                result.message = format!(
                    "{} ({key}) is already running on {}; allow sharing this device ID?",
                    service.name,
                    others.join(", ")
                );
                return Ok(result);
            }
        }
    }

    // Build full catalog spec before step-up signing so the HMAC covers command, env, and volumes.
    let worker_dev_name = device_name("cashpilot", &target.report.client_id, target.device.id);
    let mut spec = build_remote_deploy_spec(
        service,
        &req.values,
        &BTreeMap::new(),
        "",
        &worker_dev_name,
        &target.report.arch,
        &req.image,
    )?;

    // Custom-image step-up check.
    let custom_image = req.image.trim();
    if !custom_image.is_empty() && (service.keeps_identity || carries_id) && !req.confirmed {
        result.ask = ASK_STEP_UP.to_owned();
        result.message = format!(
            "Confirm deploying a custom image for {} on {}.",
            service.name, target.device.name
        );
        return Ok(result);
    }

    if service.keeps_identity && req.confirmed {
        let target_str = step_up_deploy_target(
            &service.slug,
            &spec.image,
            spec.command.as_deref(),
            &spec.env,
            &spec.volumes,
        );
        spec.approval = sign_step_up_approval(
            &target.own_key,
            ACTION_CUSTOM_IMAGE,
            &target_str,
            now.timestamp(),
        )?;
    }
    spec.expected_container = if named {
        state.container.clone()
    } else {
        String::new()
    };
    spec.replace_existing = !named && legacy_yes;

    match transport
        .deploy(
            &target.device.endpoint,
            &target.auth_key,
            &service.slug,
            &spec,
            state.checked,
            cancel.clone(),
        )
        .await
    {
        Ok(answer) => {
            result.container_id = answer.container_id;
            result.notes = if answer.kept_mounts.is_empty() {
                None
            } else {
                Some(answer.kept_mounts)
            };
            let _ = mark_fleet_copy(conn, target.device.id, &service.slug, 1, "running");
            Ok(result)
        }
        Err(WorkerClientError::Refused {
            code,
            message,
            current_container,
        }) if code == ASK_REPLACE || code == CODE_TARGET_CHANGED => {
            result.ask = ASK_REPLACE.to_owned();
            if current_container.is_empty() {
                // Re-read deploy_state after refusal so the UI gets the fresh container ID.
                if let Ok(fresh) = transport
                    .deploy_state(
                        &target.device.endpoint,
                        &target.auth_key,
                        &service.slug,
                        cancel,
                    )
                    .await
                {
                    result.expected_container = fresh.container;
                }
            } else {
                result.expected_container = current_container;
            }
            result.message = message;
            Ok(result)
        }
        Err(WorkerClientError::Refused { code, message, .. })
            if code == ASK_STEP_UP && !req.confirmed && service.keeps_identity =>
        {
            result.ask = ASK_STEP_UP.to_owned();
            result.message = message;
            Ok(result)
        }
        Err(err) => Err(format!("{}: {err}", target.device.name)),
    }
}

/// **F12**: `CommandWorkerCopy` — `stop`, `start`, `restart`, or `remove` copy `instance` on `worker_id`.
#[allow(clippy::too_many_arguments)]
pub async fn command_worker_copy(
    conn: &Connection,
    master_key: &[u8; 32],
    shared_fleet_key: &str,
    joined: bool,
    fleet_server_enabled: bool,
    worker_id: i64,
    slug: &str,
    command: &str,
    instance: i32,
    transport: &dyn WorkerCommandTransport,
    now: DateTime<Utc>,
    cancel: CancellationToken,
) -> Result<String, String> {
    if !matches!(command, CMD_STOP | CMD_START | CMD_RESTART | CMD_REMOVE) {
        return Err(format!("unknown worker command \"{command}\""));
    }
    let target = resolve_worker(
        conn,
        master_key,
        shared_fleet_key,
        joined,
        fleet_server_enabled,
        worker_id,
        now,
    )?;
    let instance = instance.max(1);
    transport
        .command(
            &target.device.endpoint,
            &target.auth_key,
            slug,
            command,
            instance,
            cancel,
        )
        .await
        .map_err(|e| format!("{}: {e}", target.device.name))?;

    let new_status = match command {
        CMD_STOP => "exited",
        CMD_START | CMD_RESTART => "running",
        CMD_REMOVE => "",
        _ => "",
    };
    let _ = mark_fleet_copy(conn, target.device.id, slug, instance, new_status);
    Ok(format!(
        "{command} sent for {slug} copy {instance} on {}",
        target.device.name
    ))
}

/// Production HTTP client for lead→worker commands (matches Go `internal/workerapi/client.go`).
///
/// Never follows redirects (so the worker's key is never sent to a redirect target),
/// caps responses at 1 MiB, parses structured worker refusals, and masks env values >= 8
/// chars in plain-text refusal messages.
pub struct HttpWorkerCommandTransport {
    client: reqwest::Client,
}

impl HttpWorkerCommandTransport {
    pub fn new() -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("failed to build worker HTTP client: {e}"))?;
        Ok(Self { client })
    }
}

fn is_valid_container_ref(s: &str) -> bool {
    s == NO_CONTAINER
        || (s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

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

fn parse_worker_refusal(
    status: u16,
    body: &[u8],
    sent_env: &BTreeMap<String, String>,
) -> (WorkerClientError, bool) {
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(body)
        && let Some(detail) = val.get("detail")
    {
        if let Some(obj) = detail.as_object()
            && let Some(code) = obj.get("error").and_then(|v| v.as_str())
            && is_forwardable_code(code)
        {
            let msg = obj
                .get("message")
                .and_then(|v| v.as_str())
                .map(|s| clean_worker_text(s, sent_env))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("worker returned HTTP {status}"));
            let current = obj
                .get("current_container")
                .and_then(|v| v.as_str())
                .filter(|s| is_valid_container_ref(s))
                .unwrap_or("")
                .to_owned();
            return (
                WorkerClientError::Refused {
                    code: code.to_owned(),
                    message: msg,
                    current_container: current,
                },
                false,
            );
        }
        if matches!(status, 400 | 401 | 403 | 404 | 409 | 503)
            && let Some(text) = detail.as_str()
        {
            if text == "Not Found" {
                return (
                    WorkerClientError::Failed(format!("worker returned HTTP {status}")),
                    status == 404,
                );
            }
            let cleaned = clean_worker_text(text, sent_env);
            if !cleaned.is_empty() {
                return (WorkerClientError::Failed(cleaned), false);
            }
        }
    }
    (
        WorkerClientError::Failed(format!("worker returned HTTP {status}")),
        false,
    )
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

impl WorkerCommandTransport for HttpWorkerCommandTransport {
    fn deploy_state<'a>(
        &'a self,
        base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployState, WorkerClientError>> {
        Box::pin(async move {
            let base = valid_worker_base_url(base_url).map_err(WorkerClientError::Failed)?;
            let url = format!(
                "{base}/api/containers/{}/deploy-checked",
                encode_path_segment(slug)
            );
            let mut req = self.client.get(&url);
            if !auth_key.is_empty() {
                req = req.header("Authorization", format!("Bearer {auth_key}"));
            }
            let resp = tokio::select! {
                _ = cancel.cancelled() => return Err(WorkerClientError::Failed("cancelled".to_owned())),
                res = req.send() => res.map_err(|e| WorkerClientError::Failed(format!("could not reach worker: {e}")))?,
            };
            let status = resp.status().as_u16();
            let raw = resp
                .bytes()
                .await
                .map_err(|e| WorkerClientError::Failed(format!("worker read failed: {e}")))?;
            if raw.len() > MAX_REPLY_BYTES {
                return Err(WorkerClientError::Failed(
                    "worker reply too large".to_owned(),
                ));
            }
            if status >= 400 {
                let (err, missing_endpoint) = parse_worker_refusal(status, &raw, &BTreeMap::new());
                if missing_endpoint {
                    return Ok(RemoteDeployState::default());
                }
                return Err(err);
            }
            let obj: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&raw)
                .map_err(|_| {
                    WorkerClientError::Failed("worker returned invalid deploy state".to_owned())
                })?;
            let exists = obj.get("exists").and_then(|v| v.as_bool()).ok_or_else(|| {
                WorkerClientError::Failed("worker deploy state missing exists".to_owned())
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
                        WorkerClientError::Failed(
                            "worker returned invalid expected_container".to_owned(),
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
            let base = valid_worker_base_url(base_url).map_err(WorkerClientError::Failed)?;
            let url = format!("{base}/api/containers");
            let mut req = self.client.get(&url);
            if !auth_key.is_empty() {
                req = req.header("Authorization", format!("Bearer {auth_key}"));
            }
            let resp = tokio::select! {
                _ = cancel.cancelled() => return Err(WorkerClientError::Failed("cancelled".to_owned())),
                res = req.send() => res.map_err(|e| WorkerClientError::Failed(format!("could not reach worker: {e}")))?,
            };
            let status = resp.status().as_u16();
            let raw = resp
                .bytes()
                .await
                .map_err(|e| WorkerClientError::Failed(format!("worker read failed: {e}")))?;
            if status >= 400 {
                let (err, _) = parse_worker_refusal(status, &raw, &BTreeMap::new());
                return Err(err);
            }
            #[derive(Deserialize)]
            struct Row {
                #[serde(default)]
                name: String,
            }
            let rows: Vec<Row> = serde_json::from_slice(&raw).map_err(|_| {
                WorkerClientError::Failed("invalid worker container list".to_owned())
            })?;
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
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployAnswer, WorkerClientError>> {
        Box::pin(async move {
            let base = valid_worker_base_url(base_url).map_err(WorkerClientError::Failed)?;
            let suffix = if checked {
                "/deploy-checked"
            } else {
                "/deploy"
            };
            let url = format!(
                "{base}/api/containers/{}{suffix}",
                encode_path_segment(slug)
            );
            let mut req = self.client.post(&url).json(spec);
            if !auth_key.is_empty() {
                req = req.header("Authorization", format!("Bearer {auth_key}"));
            }
            let resp = tokio::select! {
                _ = cancel.cancelled() => return Err(WorkerClientError::Failed("cancelled".to_owned())),
                res = req.send() => res.map_err(|e| WorkerClientError::Failed(format!("could not reach worker: {e}")))?,
            };
            let status = resp.status().as_u16();
            let raw = resp
                .bytes()
                .await
                .map_err(|e| WorkerClientError::Failed(format!("worker read failed: {e}")))?;
            if raw.len() > MAX_REPLY_BYTES {
                return Err(WorkerClientError::Failed(
                    "worker reply too large".to_owned(),
                ));
            }
            if status >= 400 {
                let (err, _) = parse_worker_refusal(status, &raw, &spec.env);
                return Err(err);
            }
            #[derive(Deserialize)]
            struct KeptMountWire {
                #[serde(default)]
                target: String,
                #[serde(default)]
                kept: String,
            }
            #[derive(Deserialize)]
            struct DeployWire {
                #[serde(default)]
                status: String,
                #[serde(default)]
                container_id: String,
                #[serde(default)]
                kept_mounts: Vec<KeptMountWire>,
            }
            let parsed: DeployWire = serde_json::from_slice(&raw).map_err(|_| {
                WorkerClientError::Failed(
                    "The worker deploy outcome is unknown. Check the worker before trying again."
                        .to_owned(),
                )
            })?;
            if parsed.status != "deployed" || parsed.container_id.trim().is_empty() {
                return Err(WorkerClientError::Failed(
                    "The worker deploy outcome is unknown. Check the worker before trying again."
                        .to_owned(),
                ));
            }
            let kept = parsed
                .kept_mounts
                .into_iter()
                .map(|m| format!("{} kept at {}", m.target, m.kept))
                .collect();
            Ok(RemoteDeployAnswer {
                container_id: parsed.container_id,
                kept_mounts: kept,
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
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), WorkerClientError>> {
        Box::pin(async move {
            let base = valid_worker_base_url(base_url).map_err(WorkerClientError::Failed)?;
            let escaped = encode_path_segment(slug);
            let mut req = match command {
                CMD_STOP | CMD_START | CMD_RESTART => {
                    let url = if instance > 1 {
                        format!("{base}/api/containers/{escaped}/{command}?instance={instance}")
                    } else {
                        format!("{base}/api/containers/{escaped}/{command}")
                    };
                    self.client.post(&url)
                }
                CMD_REMOVE => {
                    let url = if instance > 1 {
                        format!("{base}/api/containers/{escaped}/instances/{instance}")
                    } else {
                        format!("{base}/api/containers/{escaped}")
                    };
                    self.client.delete(&url)
                }
                other => {
                    return Err(WorkerClientError::Failed(format!(
                        "unknown command \"{other}\""
                    )));
                }
            };
            if !auth_key.is_empty() {
                req = req.header("Authorization", format!("Bearer {auth_key}"));
            }
            let resp = tokio::select! {
                _ = cancel.cancelled() => return Err(WorkerClientError::Failed("cancelled".to_owned())),
                res = req.send() => res.map_err(|e| WorkerClientError::Failed(format!("could not reach worker: {e}")))?,
            };
            let status = resp.status().as_u16();
            let raw = resp
                .bytes()
                .await
                .map_err(|e| WorkerClientError::Failed(format!("worker read failed: {e}")))?;
            if status >= 400 {
                let (err, _) = parse_worker_refusal(status, &raw, &BTreeMap::new());
                return Err(err);
            }
            Ok(())
        })
    }
}
