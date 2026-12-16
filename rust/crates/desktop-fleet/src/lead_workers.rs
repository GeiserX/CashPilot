//! Lead-to-worker commands (**F11** `DeployToWorker`, **F12** `CommandWorkerCopy`).
//!
//! Matches Go `lead_workers.go`:
//! - Verifies lead mode and `fleet_server_enabled` (refuses while joined or hub off).
//! - Validates worker endpoint URL (SSRF guard, private LAN/Tailscale or valid HTTP(S)).
//! - `DeployToWorker` enforces worker identity binding (`worker_changed`), checked
//!   container replacement (`replace_existing` / `deploy_target_changed`), shared
//!   per-device identity check (`identity_in_use`), and custom-image step-up approval
//!   (`step_up_required`) signed with HMAC-SHA256 using the worker's confirmed own key.
//! - `CommandWorkerCopy` sends `stop`, `start`, `restart`, or `remove` and updates the
//!   stored `FleetReport` immediately via `mark_fleet_copy`.

use crate::store_fleet::{
    FleetDevice, FleetReport, effective_fleet_status, fleet_command_key, fleet_offline_after_secs,
    fleet_reports, has_deployment, list_fleet_devices, mark_fleet_copy,
};
use crate::worker_api::NO_CONTAINER;
use cashpilot_desktop_app::BoxFuture;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::BTreeMap;
use std::fmt;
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
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub credential_warning: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub expected_container: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub worker_identity: String,
}

/// Service metadata needed by `DeployToWorker` (F11).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeadServiceMeta {
    pub slug: String,
    pub name: String,
    pub default_image: String,
    pub keeps_identity: bool,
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

/// Payload sent to a remote worker's deploy endpoint. Custom `Debug` redacts `env` and `approval`.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct RemoteDeploySpec {
    pub image: String,
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub expected_container: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub replace_existing: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub approval: String,
}

impl fmt::Debug for RemoteDeploySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteDeploySpec")
            .field("image", &self.image)
            .field("env", &"<hidden>")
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

/// Validate a worker base URL (matches Go `workerapi.ValidBaseURL`).
pub fn valid_worker_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("worker URL is empty".to_owned());
    }
    let parsed = Url::parse(trimmed).map_err(|_| "invalid worker URL".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("worker URL must use http or https".to_owned());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "worker URL has no host".to_owned())?;
    if host.eq_ignore_ascii_case("localhost") {
        return Err("worker URL cannot point to loopback".to_owned());
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>()
        && ip.is_loopback()
    {
        return Err("worker URL cannot point to loopback".to_owned());
    }
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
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

/// Sign a custom-image step-up approval with HMAC-SHA256 using the worker's confirmed own key.
pub fn sign_step_up_approval(
    own_key: &str,
    slug: &str,
    image: &str,
    timestamp: i64,
) -> Result<String, String> {
    if own_key.trim().is_empty() {
        return Err("cannot sign step-up approval without a confirmed worker key".to_owned());
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(own_key.as_bytes())
        .map_err(|e| format!("hmac init failed: {e}"))?;
    mac.update(format!("custom_image\0{slug}\0{image}\0{timestamp}").as_bytes());
    let sig = hex::encode(mac.finalize().into_bytes());
    Ok(format!("v1:{timestamp}:{sig}"))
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
    } else if !legacy_yes && (state.exists || !state.checked) {
        result.ask = ASK_REPLACE.to_owned();
        result.message = format!(
            "Replace existing {} on {}?",
            service.name, target.device.name
        );
        return Ok(result);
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

    let final_image = if custom_image.is_empty() {
        service.default_image.clone()
    } else {
        custom_image.to_owned()
    };
    let approval = if service.keeps_identity && req.confirmed {
        sign_step_up_approval(
            &target.own_key,
            &service.slug,
            &final_image,
            now.timestamp(),
        )?
    } else {
        String::new()
    };

    let spec = RemoteDeploySpec {
        image: final_image,
        env: req.values.clone(),
        expected_container: if named {
            state.container.clone()
        } else {
            String::new()
        },
        replace_existing: !named && legacy_yes,
        approval,
    };

    match transport
        .deploy(
            &target.device.endpoint,
            &target.auth_key,
            &service.slug,
            &spec,
            state.checked,
            cancel,
        )
        .await
    {
        Ok(answer) => {
            result.container_id = answer.container_id;
            result.notes = answer.kept_mounts;
            let _ = mark_fleet_copy(conn, target.device.id, &service.slug, 1, "running");
            Ok(result)
        }
        Err(WorkerClientError::Refused {
            code,
            message,
            current_container,
        }) if code == ASK_REPLACE || code == CODE_TARGET_CHANGED => {
            result.ask = ASK_REPLACE.to_owned();
            result.expected_container = current_container;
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
