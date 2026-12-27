//! The command for the usage of the services on this computer.

use cashpilot_desktop_start::Desktop;
use cashpilot_desktop_usage::UsageView;
use tauri::State;

use crate::services::Here;

/// The rows of a month are read from the disk, so nothing of them runs on an async worker.
async fn off_worker<T: Send + 'static>(
    here: &Here,
    work: impl FnOnce(&Desktop) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let desktop = here.0.clone();
    tauri::async_runtime::spawn_blocking(move || work(&desktop))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_usage(
    here: State<'_, Here>,
    days: i32,
    container: String,
) -> Result<UsageView, String> {
    let read = move |d: &Desktop| cashpilot_desktop_usage::get_usage(&d.app, days, &container);
    off_worker(&here, read).await
}
