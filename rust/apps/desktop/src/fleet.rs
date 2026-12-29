//! The commands for the server that this computer is joined to, and for the devices that report
//! here.

use std::collections::BTreeMap;
use std::sync::Arc;

use cashpilot_desktop_app::{DesktopApp, JoinRequest, JoinResult};
use cashpilot_desktop_start::fleet::{
    Fleet, FleetState, LeaveResult, ModeState, WorkerDeployRequest, WorkerDeployResult,
};
use tauri::State;
use tauri::async_runtime::block_on;

use crate::money::counted;

pub struct Link {
    pub app: Arc<DesktopApp>,
    pub fleet: Arc<Fleet>,
}

/// The store, the keychain and the locks can take a while, so nothing of them runs on an async
/// worker.
async fn off_worker<T: Send + 'static>(
    link: &Link,
    work: impl FnOnce(&Fleet) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let fleet = Arc::clone(&link.fleet);
    tauri::async_runtime::spawn_blocking(move || work(&fleet))
        .await
        .map_err(|e| e.to_string())?
}

/// The same for a command that changes something here or on a worker: see [`counted`].
/// `tests/shell.rs` lists for every command here which of the two it takes.
pub(crate) async fn change<T: Send + 'static>(
    link: &Link,
    work: impl FnOnce(&Fleet) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let fleet = Arc::clone(&link.fleet);
    counted(&link.app, move || work(&fleet)).await
}

#[tauri::command]
pub async fn get_fleet_state(link: State<'_, Link>) -> Result<FleetState, String> {
    off_worker(&link, Fleet::get_fleet_state).await
}

#[tauri::command]
pub async fn add_fleet_device(
    link: State<'_, Link>,
    values: BTreeMap<String, String>,
) -> Result<FleetState, String> {
    change(&link, move |f| f.add_fleet_device(&values)).await
}

#[tauri::command]
pub async fn remove_fleet_device(link: State<'_, Link>, id: i64) -> Result<FleetState, String> {
    change(&link, move |f| f.remove_fleet_device(id)).await
}

#[tauri::command]
pub async fn get_mode_state(link: State<'_, Link>) -> Result<ModeState, String> {
    off_worker(&link, |f| block_on(f.get_mode_state())).await
}

#[tauri::command]
pub async fn start_as_lead(link: State<'_, Link>) -> Result<(), String> {
    change(&link, |f| block_on(f.start_as_lead())).await
}

#[tauri::command]
pub async fn switch_to_lead(link: State<'_, Link>) -> Result<LeaveResult, String> {
    change(&link, |f| block_on(f.switch_to_lead())).await
}

/// Windows asks the user first.
#[tauri::command]
pub async fn retry_server_commands_firewall_removal(link: State<'_, Link>) -> Result<(), String> {
    change(&link, |f| block_on(f.retry_firewall_removal())).await
}

#[tauri::command]
pub async fn join_cash_pilot(
    link: State<'_, Link>,
    req: JoinRequest,
) -> Result<JoinResult, String> {
    change(&link, move |f| block_on(f.join_cashpilot(&req))).await
}

#[tauri::command]
pub async fn deploy_to_worker(
    link: State<'_, Link>,
    slug: String,
    req: WorkerDeployRequest,
) -> Result<WorkerDeployResult, String> {
    change(&link, move |f| block_on(f.deploy_to_worker(&slug, &req))).await
}

#[tauri::command]
pub async fn command_worker_copy(
    link: State<'_, Link>,
    worker_id: i64,
    slug: String,
    command: String,
    instance: i32,
    named: Vec<i32>,
) -> Result<String, String> {
    change(&link, move |f| {
        block_on(f.command_worker_copy(worker_id, &slug, &command, instance, &named))
    })
    .await
}
