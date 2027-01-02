//! CashPilotClub Desktop fleet, pairing, hub, worker API, upstream, miners, and device-link
//! retry crate (`cashpilot-desktop-fleet`).
//!
//! Owns B19e rows:
//! - **F01–F03**: `GetFleetState`, `AddFleetDevice`, `RemoveFleetDevice` ([`fleet_state`])
//! - **F04–F07**: `GetModeState`, `StartAsLead`, `JoinCashPilot`, `SwitchToLead` ([`mode`])
//! - **F08**: `SetServerCommands` ([`set_server_commands`])
//! - **F11–F12**: `DeployToWorker`, `CommandWorkerCopy` ([`lead_workers`])
//! - **F13–F14, D14**: Hub `/api/health` and `/api/workers/heartbeat` with Android object-shaped `apps` ([`hub`])
//! - **F15–F23**: All 9 worker API routes ([`worker_api`])
//! - **F24–F25**: Upstream heartbeat loop & window/helper config sync ([`upstream`])
//! - **F27**: LAN miner reader job ([`miners`])
//! - **F28**: Device-link retry job ([`device_links`])
//! - **F29**: Heartbeat traffic counters per copy ([`traffic`])
//! - **F30**: Fleet reach check ([`reach`])
//! - **F31**: Fleet API key creation & reuse ([`protocol::ensure_fleet_api_key`])
//! - **K07**: Pairing credential in keychain with revisions & superseded marker ([`pairing`])
//!
//! (F09, F10, F33 live in sibling crate `cashpilot-desktop-firewall`.)

#![forbid(unsafe_code)]

pub mod catalog_spec;
pub mod db;
pub mod device_links;
pub mod fleet_state;
pub mod fleet_view;
pub mod go_http;
pub mod hub;
pub mod lead_workers;
pub mod metrics;
pub mod miners;
pub mod mode;
pub mod pairing;
mod plain_http;
pub mod protocol;
pub mod reach;
pub mod store_fleet;
pub mod traffic;
pub mod upstream;
pub mod worker_api;
pub mod worker_net;

use cashpilot_desktop_app::Firewall;
use cashpilot_desktop_firewall::file_lock::{self, LOCK_WAIT};
use cashpilot_desktop_firewall::fs_atomic::write_private_atomic;
use cashpilot_desktop_firewall::{PRIVATE_SUBNETS, ServerCommandsFirewall, WORKER_API_PORT};
use cashpilot_desktop_runtime::config::{CONFIG_FILE, CONFIG_LOCK_FILE, DesktopConfig};
use std::fs;
use std::path::Path;
use tokio_util::sync::CancellationToken;

pub use catalog_spec::{
    EnvVarMeta, GpuMeta, LeadServiceMeta, MountSpec, RemoteDeploySpec, SpecInput, SpecResources,
    arch_family, build_deploy_spec, check_remote_wallet_deploy, command_timeout, deploy_timeout,
    device_name, gpu_grants, validate_image,
};
pub use db::FleetDb;
pub use device_links::{
    DEVICE_LINK_CALL_TIMEOUT, DEVICE_LINK_FIRST_RETRY, DEVICE_LINK_GIVE_UP, DEVICE_LINK_MAX_RETRY,
    DEVICE_LINK_TICK, DeviceLinkCredentialsFn, DeviceLinkPassFn, DeviceLinkRegistrar,
    DeviceLinkRetry, DeviceLinkSpec, DeviceStateUpdateFn, LiveDeviceLinkRegistrar, RegisterOutcome,
    UnlinkedDevicesFn, drop_other_device_links, gave_up_notifications, new_pending_device_link,
    next_retry_wait, retry_device_links_once,
};
pub use fleet_state::{
    FleetState, FleetStateInputs, WorkerCommandsView, add_fleet_device, get_fleet_state,
    remove_fleet_device, sweep_fleet,
};
pub use fleet_view::{FleetView, FleetViewPlatform};
pub use go_http::{FLEET_API_TIMEOUTS, GoServerTimeouts, WORKER_API_TIMEOUTS, serve_go_style};
pub use hub::{
    FleetAuthAction, FleetRateLimiter, HubState, LEGACY_DESKTOP_MARKER, WorkerApp,
    WorkerContainerEntry, WorkerHeartbeatBody, WorkerSystemInfoBody, classify_fleet_auth,
    heartbeat_kind, heartbeat_report, heartbeat_services, hub_router, reject_desktop_spoke,
    serve_hub,
};
pub use lead_workers::{
    ACTION_CUSTOM_IMAGE, APPROVAL_TTL_SECS, ASK_IDENTITY, ASK_REPLACE, ASK_STEP_UP,
    ASK_WORKER_CHANGED, AnnounceDeploymentsFn, CMD_REMOVE, CMD_RESTART, CMD_START, CMD_STOP,
    CODE_TARGET_CHANGED, DesktopAppDeployHost, EmitErrorFn, FleetCopies,
    HttpWorkerCommandTransport, KeptMount, LeadDeployHost, RemoteDeployAnswer, RemoteDeployState,
    WorkerClientError, WorkerCommandTransport, WorkerDeployRequest, WorkerDeployResult,
    WorkerTarget, after_remote_remove, command_worker_copy, deploy_to_worker, py_string,
    removal_was_asked, save_worker_credentials, sign_step_up_approval, sign_step_up_with_nonce,
    step_up_deploy_target, valid_worker_base_url, worker_identity, worker_reason, worker_targets,
};
pub use metrics::{MetricsBalance, MetricsHealth, MetricsInputs, render_metrics};
pub use miners::{
    MAX_MINER_DEVICES, MINER_READ_BUDGET, MINER_READ_INTERVAL, MINER_READ_TIMEOUT, MinerDevice,
    MinerProbe, MinerReader, MinerResolver, MinerSnapshot, MinerTarget, MinerTargetError,
    MinerTargetErrorKind, NetworkMinerProbe, decode_object, miner_addr_allowed, parse_axeos,
    parse_cgminer, parse_target_list, parse_targets, py_iso, sanitize_row, sanitize_snapshot,
    sanitize_snapshot_bytes, start_list,
};
pub use mode::{
    DesktopPairingEnroller, LeaveResult, ModeState, PairingStatus, UpstreamHealthSnapshot,
    enrol_pairing, get_mode_state, join_cashpilot, pairing_status, start_as_lead, switch_to_lead,
};
pub use pairing::{MODE_FOLLOWER, MODE_LEAD, PairingStore, PairingStoreError, PublicationRepair};
#[cfg(any(test, feature = "fakes"))]
pub use protocol::FakeUpstreamTransport;
pub use protocol::{
    COMMAND_FEATURE, FailureExplanation, HEARTBEAT_MAX_REPLY, HeartbeatContainer, HeartbeatPayload,
    HeartbeatProxied, HeartbeatResponse, HeartbeatSystemInfo, HttpUpstreamTransport, JoinTarget,
    TransportError, UpstreamTransport, auth_token, ensure_fleet_api_key, explain_address,
    explain_error, go_arch, go_os, is_confirmed, is_public_ipv4, mint_fleet_key, parse_fleet_exits,
    parse_join, server_host, takes_commands,
};
pub use reach::{FleetReach, fleet_reach, fleet_url_for, is_loopback_host, is_wildcard_host};
pub use store_fleet::{
    CommandKey, FLEET_OFFLINE_AFTER_MOBILE_SECS, FLEET_OFFLINE_AFTER_SECS, FLEET_REAP_AFTER_SECS,
    FleetContainer, FleetDevice, FleetReport, PendingDeviceLinkRow, clear_removed,
    confirm_fleet_device_key, copies_left, delete_fleet_device, drop_fleet_service,
    effective_fleet_status, fleet_command_key, fleet_device_key_state, fleet_offline_after_secs,
    fleet_reports, hash_fleet_key, list_fleet_devices, list_pending_device_links, long_silent,
    mark_fleet_copy, mark_removed, record_runtime_event, set_fleet_device_issued_key,
    set_fleet_report, sweep_stale_fleet_devices, upsert_fleet_device, upsert_fleet_heartbeat,
    upsert_pending_device_link,
};
pub use traffic::{
    HeartbeatSendTurn, LiveReading, ProxiedCopyInfo, acquire_heartbeat_turn,
    acquire_heartbeat_turn_async, apply_live_units, apply_live_units_async, heartbeat_containers,
    heartbeat_proxied, short_container_id, stored_containers,
};
pub use upstream::{
    ConfirmedLink, DEFAULT_CONFIG_SYNC_INTERVAL, DEFAULT_UPSTREAM_INTERVAL_MINUTES,
    DesktopUpstreamManager, HeartbeatExtras, HistoryFn, MAX_HEARTBEAT_FOLLOW_UPS,
    UpstreamSharedState, heartbeat_client_id,
};
pub use worker_api::{
    DeployTargetError, HEALTH_PROBE_MAX_BODY, MAX_INSTANCES, NO_CONTAINER, RemovalVolumeInfo,
    ServerCommand, ServerCommandsState, WorkerActionError, WorkerApiBackend, WorkerApiBindFn,
    WorkerApiContainer, WorkerApiListener, WorkerApiState, WorkerApiSyncContext,
    WorkerCatalogEntry, WorkerDeployError, WorkerRemovalPlan, catalog_image_matches,
    catalog_image_matches_on, format_worker_api_url, go_listen_error, health_body_matches,
    image_repository, key_matches, other_process_serves, read_last_command, record_last_command,
    worker_api_identity, worker_api_router, worker_catalog_image,
};
pub use worker_net::{
    IfaceAddr, is_private_addr, listen_addrs, machine_addrs, pick_url_addr, route_addr,
    skipped_interface, source_allowed, unmap,
};

fn read_config(app_dir: &Path) -> Result<DesktopConfig, String> {
    let raw = fs::read_to_string(app_dir.join(CONFIG_FILE))
        .map_err(|e| format!("read config.json: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("parse config.json: {e}"))
}

/// **F08**: `SetServerCommands(on)` — toggle server commands while joined, persist
/// `serverCommandsOff` and `serverCommandsChosen`, and return the updated [`ServerCommandsState`].
#[allow(clippy::too_many_arguments)]
pub async fn set_server_commands(
    app_dir: &Path,
    data_dir: &Path,
    firewall: &dyn Firewall,
    program_path: &str,
    on: bool,
    has_worker_key: bool,
    listening_url: &str,
    server_too_old: bool,
    cancel: CancellationToken,
) -> Result<ServerCommandsState, String> {
    // Wait for the config lock on the async timer, as Go `filelock.Acquire` does, so a
    // holder that awaits on this thread can still finish.
    let lock = file_lock::acquire(&app_dir.join(CONFIG_LOCK_FILE), LOCK_WAIT, &cancel)
        .await
        .map_err(|e| format!("lock config: {e}"))?;

    let cfg_res = (|| -> Result<DesktopConfig, String> {
        let cfg_path = app_dir.join(CONFIG_FILE);
        let mut cfg = read_config(app_dir)?;
        if cfg.mode != MODE_FOLLOWER {
            return Err("this computer is not joined to a CashPilot Club server".to_owned());
        }
        cfg.server_commands_off = !on;
        cfg.server_commands_chosen = true;
        let encoded =
            serde_json::to_vec_pretty(&cfg).map_err(|e| format!("encode config.json: {e}"))?;
        write_private_atomic(&cfg_path, &encoded).map_err(|e| format!("write config.json: {e}"))?;
        Ok(cfg)
    })();
    let _ = lock.unlock();
    let cfg = cfg_res?;

    let fw = ServerCommandsFirewall::new(app_dir, firewall, program_path);
    let read_pairing = || -> cashpilot_desktop_runtime::config::Pairing {
        fs::read_to_string(app_dir.join("pairing.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    };
    let pairing = read_pairing();
    let fw_status = fw.status_for(&pairing, cancel).await;
    // Go serverCommandsState reads the config again: another change may have landed
    // while the firewall was read.
    let cfg = read_config(app_dir).unwrap_or(cfg);
    // The worker key and listener the caller passed belong to the pairing read before
    // the firewall read. After a Leave or a new pairing in between, they are not this
    // pairing's, so no listener is reported until the next read of the state.
    let same_pairing = cfg.mode == MODE_FOLLOWER && read_pairing().revision == pairing.revision;
    let on = !cfg.server_commands_off;
    let server_url = cfg.upstream_url.trim().trim_end_matches('/');
    let fw_needed = firewall.rule_needed();
    let fw_ready = fw_status.as_str() == "ready";
    let listening = same_pairing
        && on
        && has_worker_key
        && (!fw_needed || fw_ready)
        && !listening_url.is_empty();

    Ok(ServerCommandsState {
        server: server_host(server_url),
        on,
        listening,
        url: if listening {
            listening_url.to_owned()
        } else {
            String::new()
        },
        problem: String::new(),
        firewall_needed: fw_needed,
        firewall_rule: fw_ready,
        firewall_status: fw_status.as_str().to_owned(),
        opens: format!(
            "TCP {} from {}",
            WORKER_API_PORT,
            PRIVATE_SUBNETS.join(", ")
        ),
        last: read_last_command(data_dir),
        server_too_old,
    })
}
