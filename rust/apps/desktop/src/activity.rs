//! The commands for what the services do on the network.

use cashpilot_desktop_start::activity::{ActivityDetail, ActivityView};
use tauri::State;
use tauri::async_runtime::block_on;

use crate::services::{Here, change, off_worker};

#[tauri::command]
pub async fn get_activity(here: State<'_, Here>, days: i32) -> Result<ActivityView, String> {
    off_worker(&here, move |d| d.activity()?.get_activity(days)).await
}

#[tauri::command]
pub async fn get_activity_detail(
    here: State<'_, Here>,
    container: String,
    days: i32,
) -> Result<ActivityDetail, String> {
    off_worker(&here, move |d| {
        d.activity()?.get_activity_detail(&container, days)
    })
    .await
}

#[tauri::command]
pub async fn set_activity_enabled(here: State<'_, Here>, on: bool) -> Result<ActivityView, String> {
    change(&here, move |d| {
        block_on(d.activity()?.set_activity_enabled(on))
    })
    .await
}

#[tauri::command]
pub async fn delete_activity_data(here: State<'_, Here>) -> Result<ActivityView, String> {
    change(&here, |d| d.activity()?.delete_activity_data()).await
}

/// A download, which can take minutes. Closing the app ends it.
#[tauri::command]
pub async fn refresh_activity_networks(here: State<'_, Here>) -> Result<ActivityView, String> {
    off_worker(&here, |d| {
        block_on(d.activity()?.refresh_activity_networks())
    })
    .await
}
