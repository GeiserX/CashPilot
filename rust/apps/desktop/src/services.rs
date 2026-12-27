//! The commands for the services that run on this computer.

use cashpilot_desktop_app::{DeploymentRecord, RemovalPlan, RemovalResult};
use cashpilot_desktop_runtime::config::ImageUpdates;
use cashpilot_desktop_services::ImageUpdatesView;
use cashpilot_desktop_services::lifecycle::{IsolationResult, RemovalRequest};
use cashpilot_desktop_start::Desktop;
use std::collections::BTreeMap;
use tauri::State;
use tauri::async_runtime::block_on;

use crate::money::counted;

pub struct Here(pub Desktop);

/// The store, the locks and Docker can take a while, so nothing of them runs on an async worker.
pub(crate) async fn off_worker<T: Send + 'static>(
    here: &Here,
    work: impl FnOnce(&Desktop) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let desktop = here.0.clone();
    tauri::async_runtime::spawn_blocking(move || work(&desktop))
        .await
        .map_err(|e| e.to_string())?
}

/// The same for a command that changes a container or what is saved about one: see [`counted`].
/// `tests/shell.rs` lists for every command here which of the two it takes.
pub(crate) async fn change<T: Send + 'static>(
    here: &Here,
    work: impl FnOnce(&Desktop) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let desktop = here.0.clone();
    counted(&here.0.app, move || work(&desktop)).await
}

#[tauri::command]
pub async fn start_service(here: State<'_, Here>, slug: String) -> Result<(), String> {
    change(&here, move |d| block_on(d.start_service(&slug))).await
}

#[tauri::command]
pub async fn stop_service(here: State<'_, Here>, slug: String) -> Result<(), String> {
    change(&here, move |d| block_on(d.stop_service(&slug))).await
}

#[tauri::command]
pub async fn start_service_copy(here: State<'_, Here>, slug: String, n: u32) -> Result<(), String> {
    change(&here, move |d| block_on(d.start_service_copy(&slug, n))).await
}

#[tauri::command]
pub async fn stop_service_copy(here: State<'_, Here>, slug: String, n: u32) -> Result<(), String> {
    change(&here, move |d| block_on(d.stop_service_copy(&slug, n))).await
}

#[tauri::command]
pub async fn get_logs(here: State<'_, Here>, slug: String, lines: usize) -> Result<String, String> {
    off_worker(&here, move |d| block_on(d.services.get_logs(&slug, lines))).await
}

#[tauri::command]
pub async fn get_copy_logs(
    here: State<'_, Here>,
    slug: String,
    n: u32,
    lines: usize,
) -> Result<String, String> {
    off_worker(&here, move |d| {
        block_on(d.services.get_copy_logs(&slug, n, lines))
    })
    .await
}

/// `docker` or `podman`, and nothing when Docker does not answer: the page then names both. The
/// page says which service it is about. All of them run on the same engine here.
#[tauri::command]
pub async fn container_cli(here: State<'_, Here>, slug: String) -> Result<String, String> {
    drop(slug);
    off_worker(&here, |d| Ok(block_on(d.services.container_cli()))).await
}

/// It writes what it saw into the rows.
#[tauri::command]
pub async fn refresh_deployments(here: State<'_, Here>) -> Result<Vec<DeploymentRecord>, String> {
    change(&here, |d| block_on(d.refresh_deployments())).await
}

#[tauri::command]
pub async fn enable_isolation(here: State<'_, Here>) -> Result<IsolationResult, String> {
    change(&here, |d| block_on(d.enable_isolation())).await
}

#[tauri::command]
pub async fn plan_service_removal(
    here: State<'_, Here>,
    slug: String,
) -> Result<RemovalPlan, String> {
    off_worker(&here, move |d| block_on(d.plan_service_removal(&slug))).await
}

/// `confirmed`: the fingerprint of the plan that the user answered. Without a plan nothing of the
/// data is removed, whatever the page asks for.
#[tauri::command]
pub async fn remove_service_report(
    here: State<'_, Here>,
    slug: String,
    delete_data: bool,
    allow_critical: bool,
    confirmed: String,
    check_volumes: Vec<String>,
    has_plan: bool,
) -> Result<RemovalResult, String> {
    let request = RemovalRequest {
        delete_data,
        allow_critical,
        confirmed,
        check_volumes: has_plan.then_some(check_volumes),
    };
    change(&here, move |d| {
        block_on(d.remove_service_report(&slug, &request))
    })
    .await
}

#[tauri::command]
pub async fn get_image_updates(here: State<'_, Here>) -> Result<ImageUpdatesView, String> {
    off_worker(&here, |d| d.services.get_image_updates()).await
}

#[tauri::command]
pub async fn save_image_updates(
    here: State<'_, Here>,
    mode: String,
    hour: i32,
    apps: BTreeMap<String, String>,
) -> Result<ImageUpdates, String> {
    change(&here, move |d| {
        d.services.save_image_updates(&mode, hour, &apps)
    })
    .await
}

/// It answers when the look began. An event says when it is over.
#[tauri::command]
pub async fn run_image_updates(here: State<'_, Here>) -> Result<(), String> {
    change(&here, |d| {
        tauri::async_runtime::spawn(d.check_images()?);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn ignore_drift(here: State<'_, Here>, slug: String) -> Result<(), String> {
    change(&here, move |d| d.services.ignore_drift(&slug)).await
}
