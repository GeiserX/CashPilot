//! Desktop mode management and pairing enrolment (**F04**, **F05**, **F06**, **F07**).
//!
//! Matches Go `mode.go`:
//! - **F04**: `get_mode_state` (`ModeState`, `PairingStatus`)
//! - **F05**: `start_as_lead` (first-run "Run everything here"; refuses after onboarding)
//! - **F06**: `join_cashpilot` (parses block/fields, validates URL, sends ONE live heartbeat,
//!   publishes pairing only on acceptance, turns hub off and lists `hub_devices`)
//! - **F07**: `switch_to_lead` (leaves server, publishes empty pairing with `remove_firewall`,
//!   removes Windows firewall rule if needed)
//! - Implements B19a's [`cashpilot_desktop_app::PairingEnroller`] via [`DesktopPairingEnroller`].

use crate::pairing::{MODE_FOLLOWER, MODE_LEAD, PairingStore, PairingStoreError};
use crate::protocol::{
    FailureExplanation, HeartbeatPayload, HeartbeatSystemInfo, TransportError, UpstreamTransport,
    explain_address, explain_error, parse_join, server_host,
};
use crate::store_fleet::list_fleet_devices;
use cashpilot_desktop_app::{
    BoxFuture, Firewall, JoinRequest, JoinResult, Keychain, PairingEnroller, PairingError,
    validate_server_url,
};
use cashpilot_desktop_firewall::ServerCommandsFirewall;
use cashpilot_desktop_firewall::fs_atomic::write_private_atomic;
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, CONFIG_LOCK_FILE, DesktopConfig, Pairing, PairingCredential,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Health of the link to the upstream CashPilot server (matches Go `PairingStatus`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingStatus {
    pub server_url: String,
    pub last_heartbeat: String,
    pub last_attempt: String,
    pub last_error: String,
    pub error_code: String,
}

/// Settings card "How this computer runs" (F04, matches Go `ModeState`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeState {
    pub mode: String,
    pub name: String,
    pub pairing: Option<PairingStatus>,
    pub hub_on: bool,
    pub hub_devices: Vec<String>,
    pub firewall_cleanup: String,
}

/// Result of leaving a CashPilot server (F07, matches Go `LeaveResult`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaveResult {
    pub server_url: String,
    pub name: String,
    pub firewall_error: String,
}

/// Snapshot of the upstream runner's last heartbeat status for [`get_mode_state`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpstreamHealthSnapshot {
    pub status_url: String,
    pub last_heartbeat: String,
    pub last_attempt: String,
    pub last_failure: FailureExplanation,
}

fn load_config(app_dir: &Path) -> Result<DesktopConfig, String> {
    let path = app_dir.join(CONFIG_FILE);
    match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| format!("parse config.json: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DesktopConfig::default()),
        Err(e) => Err(format!("read config.json: {e}")),
    }
}

fn update_config(
    app_dir: &Path,
    mutate: impl FnOnce(&mut DesktopConfig),
) -> Result<DesktopConfig, String> {
    fs::create_dir_all(app_dir).map_err(|e| format!("create app_dir: {e}"))?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(app_dir.join(CONFIG_LOCK_FILE))
        .map_err(|e| format!("open config lock: {e}"))?;
    lock.lock().map_err(|e| format!("lock config: {e}"))?;
    let res = (|| {
        let mut cfg = load_config(app_dir)?;
        mutate(&mut cfg);
        let raw = serde_json::to_vec_pretty(&cfg).map_err(|e| format!("encode config: {e}"))?;
        write_private_atomic(&app_dir.join(CONFIG_FILE), &raw)
            .map_err(|e| format!("write config.json: {e}"))?;
        Ok(cfg)
    })();
    let _ = lock.unlock();
    res
}

fn hub_device_names(conn: &Connection) -> Vec<String> {
    list_fleet_devices(conn)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|d| {
            let n = d.name.trim().to_owned();
            if n.is_empty() { None } else { Some(n) }
        })
        .collect()
}

/// **F04**: `GetModeState`.
#[allow(clippy::too_many_arguments)]
pub async fn get_mode_state(
    app_dir: &Path,
    conn: &Connection,
    keychain: &dyn Keychain,
    firewall: &dyn Firewall,
    program_path: &str,
    worker_name: &str,
    health: &UpstreamHealthSnapshot,
    cancel: CancellationToken,
) -> Result<ModeState, String> {
    let cfg = load_config(app_dir)?;
    let pairing_store = PairingStore::new(app_dir, keychain);
    let joined = cfg.mode == MODE_FOLLOWER;
    let pairing = if joined {
        let server_url = cfg.upstream_url.trim().trim_end_matches('/').to_owned();
        let mut status = PairingStatus {
            server_url: server_url.clone(),
            ..PairingStatus::default()
        };
        let mut suspended = false;
        if let Ok(Some(p)) = pairing_store.read_pairing()
            && p.suspended
            && !pairing_store.is_superseded(&p)
        {
            suspended = true;
            status.error_code = "unauthorized".to_owned();
            status.last_error =
                "The server refused this computer's key. Join again to reconnect.".to_owned();
        }
        if health.status_url == server_url {
            status.last_heartbeat = health.last_heartbeat.clone();
            status.last_attempt = health.last_attempt.clone();
            if !suspended {
                status.last_error = health.last_failure.message.clone();
                status.error_code = health.last_failure.code.clone();
            }
        }
        Some(status)
    } else {
        None
    };

    let fw = ServerCommandsFirewall::new(app_dir, firewall, program_path);
    let cleanup = fw.cleanup_status(cancel).await.as_message();

    Ok(ModeState {
        mode: cfg.mode,
        name: worker_name.to_owned(),
        pairing,
        hub_on: cfg.fleet_server_enabled,
        hub_devices: hub_device_names(conn),
        firewall_cleanup: cleanup,
    })
}

/// **F05**: `StartAsLead` — first-run "Run everything here".
pub async fn start_as_lead(
    app_dir: &Path,
    keychain: &dyn Keychain,
    firewall: &dyn Firewall,
    program_path: &str,
    worker_name: &str,
    cancel: CancellationToken,
) -> Result<(), String> {
    let cfg = load_config(app_dir)?;
    if cfg.first_run_complete {
        return Err("first-run setup is already complete; switch modes in Settings".to_owned());
    }
    if cfg.mode == MODE_FOLLOWER {
        let _ = switch_to_lead(
            app_dir,
            keychain,
            firewall,
            program_path,
            worker_name,
            cancel,
        )
        .await?;
        return Ok(());
    }
    let _ = update_config(app_dir, |c| c.mode = MODE_LEAD.to_owned())?;
    Ok(())
}

/// **F06**: `JoinCashPilot` — parse block/fields, send ONE live heartbeat, publish pairing on acceptance.
#[allow(clippy::too_many_arguments)]
pub async fn join_cashpilot(
    app_dir: &Path,
    conn: Option<&Connection>,
    keychain: &dyn Keychain,
    transport: &dyn UpstreamTransport,
    req: &JoinRequest,
    worker_name: &str,
    client_id: &str,
    cancel: CancellationToken,
) -> Result<JoinResult, String> {
    let pairing_store = PairingStore::new(app_dir, keychain);
    let (current, current_cred, superseded) = match pairing_store
        .read_pairing_credential_async(false, &cancel)
        .await
    {
        Ok((p, c)) => (p, c, false),
        Err(PairingStoreError::Superseded(p)) => (
            p,
            PairingCredential {
                revision: String::new(),
                worker: String::new(),
                enrolment: String::new(),
            },
            true,
        ),
        Err(PairingStoreError::CredentialUnavailable) => {
            let p = pairing_store
                .read_pairing()
                .ok()
                .flatten()
                .unwrap_or_default();
            (
                p,
                PairingCredential {
                    revision: String::new(),
                    worker: String::new(),
                    enrolment: String::new(),
                },
                false,
            )
        }
        Err(e) => return Err(e.to_string()),
    };
    let cfg = load_config(app_dir)?;
    let active_server = if !current.revision.is_empty() && !superseded {
        current.server_url.as_str()
    } else {
        cfg.upstream_url.as_str()
    };
    if !active_server.is_empty()
        && !current.suspended
        && (current.revision.is_empty() || !current_cred.worker.is_empty())
    {
        return Err(
            "this computer is already joined to a CashPilotClub server; leave it first".to_owned(),
        );
    }

    let devices = conn.map(hub_device_names).unwrap_or_default();
    enrol_pairing(
        app_dir,
        devices,
        keychain,
        transport,
        req,
        &current,
        None,
        worker_name,
        client_id,
        cancel,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn enrol_pairing(
    app_dir: &Path,
    hub_devices: Vec<String>,
    keychain: &dyn Keychain,
    transport: &dyn UpstreamTransport,
    req: &JoinRequest,
    current: &Pairing,
    existing_worker_key: Option<&str>,
    worker_name: &str,
    client_id: &str,
    cancel: CancellationToken,
) -> Result<JoinResult, String> {
    let mut out = JoinResult::default();
    out.name = worker_name.to_owned();
    let worker_override = existing_worker_key.unwrap_or("").trim();
    let input_key = if worker_override.is_empty() {
        req.key.as_str()
    } else {
        worker_override
    };
    let target = match parse_join(&req.block, &req.url, input_key) {
        Ok(t) => t,
        Err(msg) => {
            out.code = "input".to_owned();
            out.message = msg;
            return Ok(out);
        }
    };
    let enrol_key = if worker_override.is_empty() {
        target.key.clone()
    } else {
        req.key.clone()
    };
    out.server_url = target.url.clone();
    out.server_host = server_host(&target.url);

    if let Err(reason) = validate_server_url(&target.url) {
        let f = explain_address(&reason);
        out.code = f.code;
        out.message = f.message;
        return Ok(out);
    }

    let payload = HeartbeatPayload {
        name: worker_name.to_owned(),
        url: String::new(),
        client_id: client_id.to_owned(),
        new_client_id: None,
        containers: Vec::new(),
        apps: Vec::new(),
        system_info: HeartbeatSystemInfo {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            hostname: worker_name.to_owned(),
            device_type: "desktop".to_owned(),
            ..HeartbeatSystemInfo::default()
        },
    };

    let resp = match transport
        .send_heartbeat(&target.url, &target.key, &payload, cancel.clone())
        .await
    {
        Ok(r) if r.status.trim().is_empty() && r.worker_id == 0 => {
            let f = explain_error(&TransportError::NotCashPilot, &out.server_host, worker_name);
            out.code = f.code;
            out.message = f.message;
            return Ok(out);
        }
        Ok(r) => r,
        Err(err) => {
            let f = explain_error(&err, &out.server_host, worker_name);
            out.code = f.code;
            out.message = f.message;
            return Ok(out);
        }
    };

    let cfg = load_config(app_dir)?;
    let hub_was_on = cfg.fleet_server_enabled;
    let turn_hub_off = hub_was_on && (!current.revision.is_empty() || cfg.mode != MODE_FOLLOWER);

    let mut worker_key = worker_override.to_owned();
    if !resp.worker_key.trim().is_empty() {
        worker_key = resp.worker_key.trim().to_owned();
    }
    if worker_key == enrol_key {
        worker_key.clear();
    }

    let pairing_store = PairingStore::new(app_dir, keychain);
    let published = pairing_store
        .publish_pairing_async(
            &current.revision,
            &target.url,
            false,
            PairingCredential {
                revision: String::new(),
                worker: worker_key,
                enrolment: enrol_key,
            },
            &cancel,
        )
        .await
        .map_err(|e| format!("failed to save pairing: {e}"))?;

    // Go turns the hub off before it publishes (`mode.go:247-253`). Here the hub stays
    // on until the new pairing is durable: a failed credential write or a revision
    // conflict above returns with the hub as it was, so workers and phones keep their
    // heartbeat service. Once published, the switch goes off. If that write fails, the
    // join stands and the result says so, with the hub's devices listed.
    if turn_hub_off {
        out.hub_was_on = true;
        out.hub_devices = hub_devices;
        if let Err(err) = update_config(app_dir, |c| c.fleet_server_enabled = false) {
            out.message =
                format!("Joined, but could not turn off accepting workers on this computer: {err}");
        }
    } else {
        out.hub_was_on = hub_was_on;
    }

    let final_cfg = load_config(app_dir)?;
    out.ok = true;
    // The commit receipt: the revision this publication minted. The caller accepts the
    // enrolment only while pairing.json still carries exactly this revision.
    out.revision = published.revision;
    out.worker_id = resp.worker_id;
    out.server_commands_on = !final_cfg.server_commands_off;
    Ok(out)
}

/// **F07**: `SwitchToLead` — leave the server, publish empty pairing, and remove firewall rule.
pub async fn switch_to_lead(
    app_dir: &Path,
    keychain: &dyn Keychain,
    firewall: &dyn Firewall,
    program_path: &str,
    worker_name: &str,
    cancel: CancellationToken,
) -> Result<LeaveResult, String> {
    let pairing_store = PairingStore::new(app_dir, keychain);
    let (current, superseded) = match pairing_store
        .read_pairing_credential_async(false, &cancel)
        .await
    {
        Ok((p, _)) => (p, false),
        Err(PairingStoreError::Superseded(p)) => (p, true),
        Err(PairingStoreError::CredentialUnavailable) => {
            let p = pairing_store
                .read_pairing()
                .ok()
                .flatten()
                .unwrap_or_default();
            (p, false)
        }
        Err(e) => return Err(e.to_string()),
    };
    let cfg = load_config(app_dir)?;
    let server_url = if !current.revision.is_empty() && !superseded {
        current.server_url.clone()
    } else {
        cfg.upstream_url.clone()
    };
    let mut out = LeaveResult {
        server_url: server_url.clone(),
        name: worker_name.to_owned(),
        firewall_error: String::new(),
    };
    if server_url.is_empty() {
        if !firewall.rule_needed() {
            return Err("this computer is already running in lead mode".to_owned());
        }
    } else {
        pairing_store
            .publish_pairing_async(
                &current.revision,
                "",
                firewall.rule_needed(),
                PairingCredential {
                    revision: String::new(),
                    worker: String::new(),
                    enrolment: String::new(),
                },
                &cancel,
            )
            .await
            .map_err(|e| e.to_string())?;
    }

    let fw =
        ServerCommandsFirewall::new(app_dir, firewall, program_path).with_publisher(&pairing_store);
    if let Err(err) = fw.remove_rule_for_leave(false, cancel).await {
        out.firewall_error = err;
    }
    Ok(out)
}

/// Production implementation of B19a's [`PairingEnroller`] trait backed by [`UpstreamTransport`]
/// and [`PairingStore`].
pub struct DesktopPairingEnroller {
    app_dir: PathBuf,
    keychain: Arc<dyn Keychain>,
    transport: Arc<dyn UpstreamTransport>,
    worker_name: String,
    client_id: String,
}

impl DesktopPairingEnroller {
    pub fn new(
        app_dir: impl Into<PathBuf>,
        keychain: Arc<dyn Keychain>,
        transport: Arc<dyn UpstreamTransport>,
        worker_name: impl Into<String>,
        client_id: impl Into<String>,
    ) -> Self {
        Self {
            app_dir: app_dir.into(),
            keychain,
            transport,
            worker_name: worker_name.into(),
            client_id: client_id.into(),
        }
    }
}

impl PairingEnroller for DesktopPairingEnroller {
    fn enrol<'a>(
        &'a self,
        req: &'a JoinRequest,
        current: Option<&'a Pairing>,
        worker: Option<&'a str>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<JoinResult, PairingError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(PairingError::Cancelled);
            }
            let cur = current.cloned().unwrap_or_default();
            enrol_pairing(
                &self.app_dir,
                Vec::new(),
                self.keychain.as_ref(),
                self.transport.as_ref(),
                req,
                &cur,
                worker,
                &self.worker_name,
                &self.client_id,
                cancel,
            )
            .await
            .map_err(PairingError::Failed)
        })
    }
}
