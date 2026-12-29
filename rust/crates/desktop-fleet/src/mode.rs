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
    FailureExplanation, HeartbeatPayload, HeartbeatSystemInfo, JoinTarget, TransportError,
    UpstreamTransport, explain_address, explain_error, go_arch, go_os, parse_join, server_host,
};
use crate::store_fleet::list_fleet_devices;
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{
    BoxFuture, Firewall, JoinRequest, JoinResult, Keychain, PairingEnroller, PairingError,
    shown_address, validate_server_url,
};
use cashpilot_desktop_firewall::ServerCommandsFirewall;
use cashpilot_desktop_firewall::file_lock;
use cashpilot_desktop_firewall::fs_atomic::write_private_atomic;
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, CONFIG_LOCK_FILE, DesktopConfig, Pairing, PairingCredential,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Health of the link to the upstream CashPilot server (matches Go `PairingStatus`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingStatus {
    pub server_url: String,
    /// The number of the join that wrote this pairing: another one means that a join went through.
    /// It is no secret. Go does not have it, and its window goes on with any pairing.
    pub revision: String,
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

/// Change `config.json` under its lock. The lock wait runs on the async timer, stops on
/// `cancel` and gives up after [`file_lock::LOCK_WAIT`], so another process holding the
/// lock cannot hold the caller. `mutate` may refuse the change with an error; nothing is
/// written then.
async fn update_config(
    app_dir: &Path,
    cancel: &CancellationToken,
    mutate: impl FnOnce(&mut DesktopConfig) -> Result<(), String>,
) -> Result<DesktopConfig, String> {
    fs::create_dir_all(app_dir).map_err(|e| format!("create app_dir: {e}"))?;
    let lock = file_lock::acquire(
        &app_dir.join(CONFIG_LOCK_FILE),
        file_lock::LOCK_WAIT,
        cancel,
    )
    .await
    .map_err(|e| format!("lock config: {e}"))?;
    let res = (|| {
        let mut cfg = load_config(app_dir)?;
        mutate(&mut cfg)?;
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

/// The state of the link to the server that `cfg` names (Go `pairingStatus`). `None` when this
/// computer is joined to none.
pub fn pairing_status(
    cfg: &DesktopConfig,
    app_dir: &Path,
    keychain: &dyn Keychain,
    health: &UpstreamHealthSnapshot,
) -> Option<PairingStatus> {
    if cfg.mode != MODE_FOLLOWER {
        return None;
    }
    let pairing_store = PairingStore::new(app_dir, keychain);
    let server_url = cfg.upstream_url.trim().trim_end_matches('/').to_owned();
    let mut status = PairingStatus {
        server_url: shown_address(&server_url),
        ..PairingStatus::default()
    };
    let mut suspended = false;
    if let Ok(Some(p)) = pairing_store.read_pairing() {
        if p.suspended && !pairing_store.is_superseded(&p) {
            suspended = true;
            status.error_code = "unauthorized".to_owned();
            status.last_error = say("go.app.pairing.refused", &[]);
        }
        status.revision = p.revision;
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
}

/// **F04**: `GetModeState`. The store is read before this returns, so the future does not hold
/// `conn`, and nobody else waits for the store while the firewall answers.
#[allow(clippy::too_many_arguments)]
pub fn get_mode_state<'a>(
    app_dir: &'a Path,
    conn: &Connection,
    keychain: &'a dyn Keychain,
    firewall: &'a dyn Firewall,
    program_path: &'a str,
    worker_name: &'a str,
    health: &'a UpstreamHealthSnapshot,
    cancel: CancellationToken,
) -> impl Future<Output = Result<ModeState, String>> + Send + use<'a> {
    let hub_devices = hub_device_names(conn);
    mode_state(
        app_dir,
        hub_devices,
        keychain,
        firewall,
        program_path,
        worker_name,
        health,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
async fn mode_state(
    app_dir: &Path,
    hub_devices: Vec<String>,
    keychain: &dyn Keychain,
    firewall: &dyn Firewall,
    program_path: &str,
    worker_name: &str,
    health: &UpstreamHealthSnapshot,
    cancel: CancellationToken,
) -> Result<ModeState, String> {
    let cfg = load_config(app_dir)?;
    let pairing = pairing_status(&cfg, app_dir, keychain, health);

    let fw = ServerCommandsFirewall::new(app_dir, firewall, program_path);
    let cleanup = fw.cleanup_status(cancel).await.as_message();

    Ok(ModeState {
        mode: cfg.mode,
        name: worker_name.to_owned(),
        pairing,
        hub_on: cfg.fleet_server_enabled,
        hub_devices,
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
        return Err(say("go.app.mode.firstRunOver", &[]));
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
    let _ = update_config(app_dir, &cancel, |c| {
        c.mode = MODE_LEAD.to_owned();
        Ok(())
    })
    .await?;
    Ok(())
}

/// **F06**: `JoinCashPilot` — parse block/fields, send ONE live heartbeat, publish pairing on
/// acceptance. The store is read before this returns: a server can take half a minute to answer,
/// and nobody else waits for the store meanwhile.
#[allow(clippy::too_many_arguments)]
pub fn join_cashpilot<'a>(
    app_dir: &'a Path,
    conn: Option<&Connection>,
    keychain: &'a dyn Keychain,
    transport: &'a dyn UpstreamTransport,
    req: &'a JoinRequest,
    worker_name: &'a str,
    client_id: &'a str,
    version: &'a str,
    cancel: CancellationToken,
) -> impl Future<Output = Result<JoinResult, String>> + Send + use<'a> {
    let hub_devices = conn.map(hub_device_names).unwrap_or_default();
    join_with(
        app_dir,
        hub_devices,
        keychain,
        transport,
        req,
        worker_name,
        client_id,
        version,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
async fn join_with(
    app_dir: &Path,
    hub_devices: Vec<String>,
    keychain: &dyn Keychain,
    transport: &dyn UpstreamTransport,
    req: &JoinRequest,
    worker_name: &str,
    client_id: &str,
    version: &str,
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
        return Err(say("go.app.mode.alreadyJoined", &[]));
    }

    enrol_pairing(
        app_dir,
        hub_devices,
        keychain,
        transport,
        req,
        &current,
        None,
        worker_name,
        client_id,
        version,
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
    version: &str,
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
    // An older version accepted an address with a user name and password. The window shows
    // the stored one without them, so the user cannot take them out: a new key for it goes
    // on. `parse_join` refuses every other address that has them.
    let shown = shown_address(&req.url);
    let old_address = req.block.trim().is_empty()
        && !current.server_url.is_empty()
        && req.url == current.server_url
        && req.url != shown;
    let field_url = if old_address { &shown } else { &req.url };
    let target = match parse_join(&req.block, field_url, input_key) {
        Ok(t) if old_address => JoinTarget {
            url: req.url.clone(),
            ..t
        },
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
    out.server_url = shown_address(&target.url);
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
            os: go_os(std::env::consts::OS).to_owned(),
            arch: go_arch(std::env::consts::ARCH).to_owned(),
            hostname: worker_name.to_owned(),
            device_type: "desktop".to_owned(),
            version: version.to_owned(),
            ..HeartbeatSystemInfo::default()
        },
    };

    // A carry-over presents the worker key it was given, even when the pasted block
    // also names a fleet key; an ordinary join presents the key it parsed.
    let bearer = if worker_override.is_empty() {
        target.key.as_str()
    } else {
        worker_override
    };
    let resp = match transport
        .send_heartbeat(&target.url, bearer, &payload, cancel.clone())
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

    let mut cfg = load_config(app_dir)?;
    let hub_was_on = cfg.fleet_server_enabled;
    let turn_hub_off = hub_was_on && (!current.revision.is_empty() || cfg.mode != MODE_FOLLOWER);

    // A server address without a revision is a pairing of 1.x. That one had no server commands,
    // and an update is not a choice to allow them, so they start off, unless the user already
    // used the switch (Go mode.go:256-268). Before the publication, so nothing listens between.
    if current.revision.is_empty() && !cfg.upstream_url.is_empty() {
        cfg = update_config(app_dir, &cancel, |c| {
            if !c.server_commands_chosen {
                c.server_commands_off = true;
            }
            Ok(())
        })
        .await?;
    }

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
        .map_err(|e| format!("{}: {e}", say("go.app.mode.savePairingFailed", &[])))?;

    // The publication turned the hub off in the same write that names the server. Go does it
    // before (`mode.go:247-253`), so a join that fails there leaves the devices without a hub.
    out.hub_was_on = hub_was_on;
    if turn_hub_off {
        out.hub_devices = hub_devices;
    }

    // The pairing is committed: from here nothing may discard the receipt. Go reads the
    // switch from its in-memory config (`mode.go:287`), which cannot fail; a config.json
    // that cannot be read now keeps the switch as read before the publication, which a
    // publication does not change.
    let server_commands_off = match load_config(app_dir) {
        Ok(final_cfg) => final_cfg.server_commands_off,
        Err(_) => cfg.server_commands_off,
    };
    out.ok = true;
    // The commit receipt: the revision this publication minted. The caller accepts the
    // enrolment only while pairing.json still carries exactly this revision.
    out.revision = published.revision;
    out.worker_id = resp.worker_id;
    out.server_commands_on = !server_commands_off;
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
        server_url: shown_address(&server_url),
        name: worker_name.to_owned(),
        firewall_error: String::new(),
    };
    if server_url.is_empty() {
        if !firewall.rule_needed() {
            return Err(say("go.app.mode.alreadyLead", &[]));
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
    version: String,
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
            version: String::new(),
        }
    }

    /// The release that the join names. Empty is not known.
    pub fn with_version(mut self, version: &str) -> Self {
        self.version = version.to_owned();
        self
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
                &self.version,
                cancel,
            )
            .await
            .map_err(PairingError::Failed)
        })
    }
}
