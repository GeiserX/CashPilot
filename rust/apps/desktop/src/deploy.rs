//! The commands for a deploy on this computer.

use std::collections::BTreeMap;
use std::sync::Arc;

use cashpilot_desktop_app::{DeploymentRecord, DesktopApp, WalletWords};
use cashpilot_desktop_backup::compose;
use cashpilot_desktop_services::preflight::PreflightReport;
use cashpilot_desktop_services::{CustomDefinition, CustomServiceView};
use cashpilot_desktop_start::deploy::{
    AdminStep, Choice, Consents, Deploys, WalletChoice, WalletDeploy,
};
use tauri::async_runtime::block_on;
use tauri::{State, WebviewWindow};

use crate::money::{Native, counted};

type Values = BTreeMap<String, String>;

pub struct Local {
    pub app: Arc<DesktopApp>,
    pub deploys: Arc<Deploys>,
}

/// The store, the locks and Docker can take a while, so nothing of them runs on an async worker.
async fn off_worker<T: Send + 'static>(
    local: &Local,
    work: impl FnOnce(&Deploys) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let deploys = Arc::clone(&local.deploys);
    tauri::async_runtime::spawn_blocking(move || work(&deploys))
        .await
        .map_err(|e| e.to_string())?
}

/// The same for a command that changes something: see [`counted`]. `tests/shell.rs` lists for every
/// command here which of the two it takes.
async fn change<T: Send + 'static>(
    local: &Local,
    work: impl FnOnce(&Deploys) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let deploys = Arc::clone(&local.deploys);
    counted(&local.app, move || work(&deploys)).await
}

#[tauri::command]
pub async fn preflight_service(
    local: State<'_, Local>,
    slug: String,
) -> Result<PreflightReport, String> {
    off_worker(&local, move |d| block_on(d.preflight(&slug))).await
}

#[tauri::command]
pub async fn deploy_admin_step(local: State<'_, Local>, slug: String) -> Result<AdminStep, String> {
    off_worker(&local, move |d| d.admin_step(&slug)).await
}

/// `image`: none keeps the image that runs, and an empty one goes back to that of the catalog.
/// `instances`: none keeps their number.
#[tauri::command]
pub async fn deploy_service(
    local: State<'_, Local>,
    slug: String,
    values: Values,
    image: Option<String>,
    instances: Option<u32>,
) -> Result<DeploymentRecord, String> {
    let choice = Choice {
        image,
        instances,
        ..Choice::default()
    };
    change(&local, move |d| block_on(d.deploy(&slug, &values, choice))).await
}

/// `proxy_id`: the proxy in the question that the user said yes to. A service that got another one
/// since stays behind that.
#[tauri::command]
pub async fn deploy_service_leaving_route(
    local: State<'_, Local>,
    slug: String,
    values: Values,
    image: Option<String>,
    instances: Option<u32>,
    proxy_id: i64,
) -> Result<DeploymentRecord, String> {
    let choice = Choice {
        image,
        instances,
        leave_route: Some(proxy_id),
        ..Choice::default()
    };
    change(&local, move |d| block_on(d.deploy(&slug, &values, choice))).await
}

/// `approval`: the step that the user agreed to. [`deploy_admin_step`] never asks for one, so
/// nothing is done with it.
#[tauri::command]
pub async fn deploy_service_with_admin_approval(
    local: State<'_, Local>,
    slug: String,
    values: Values,
    image: Option<String>,
    instances: Option<u32>,
    proxy_id: Option<i64>,
    approval: serde_json::Value,
) -> Result<DeploymentRecord, String> {
    let _ = approval;
    let choice = Choice {
        image,
        instances,
        leave_route: proxy_id,
        ..Choice::default()
    };
    change(&local, move |d| block_on(d.deploy(&slug, &values, choice))).await
}

/// `choice`: the wallet that the service gets. The answer says when there is a new one, and never
/// has its words: see [`reveal_wallet_seed`].
#[tauri::command]
pub async fn deploy_service_wallet(
    local: State<'_, Local>,
    slug: String,
    values: Values,
    image: Option<String>,
    instances: Option<u32>,
    choice: WalletChoice,
) -> Result<WalletDeploy, String> {
    let choice = Choice {
        image,
        instances,
        wallet: choice,
        ..Choice::default()
    };
    change(&local, move |d| {
        block_on(d.deploy_wallet(&slug, &values, choice))
    })
    .await
}

/// The one answer to the window with the words of a wallet. `typed_name`: the name of the service,
/// as its owner typed it. It is empty for a wallet that a deploy just made, until
/// [`wallet_words_written`].
#[tauri::command]
pub async fn reveal_wallet_seed(
    local: State<'_, Local>,
    slug: String,
    typed_name: String,
) -> Result<String, String> {
    change(&local, move |d| {
        let words = block_on(d.reveal_wallet(&slug, &typed_name));
        words.map(WalletWords::reveal)
    })
    .await
}

/// The owner has the words of the new wallet on paper, so [`reveal_wallet_seed`] asks for the name
/// from now on. Nothing is stored.
#[tauri::command]
pub async fn wallet_words_written(local: State<'_, Local>, slug: String) -> Result<(), String> {
    off_worker(&local, move |d| {
        d.words_written(&slug);
        Ok(())
    })
    .await
}

/// The user accepts the notice about an app that they run themselves. `text_version`: the notice
/// that was on the screen. Both answer with every notice that is accepted.
#[tauri::command]
pub async fn accept_session_risk(
    local: State<'_, Local>,
    slug: String,
    text_version: String,
) -> Result<Consents, String> {
    change(&local, move |d| d.accept_risk(&slug, &text_version)).await
}

#[tauri::command]
pub async fn revoke_session_risk(
    local: State<'_, Local>,
    slug: String,
) -> Result<Consents, String> {
    change(&local, move |d| d.revoke_risk(&slug)).await
}

/// The services that the user made. No secret of them is in it, only that there is one.
#[tauri::command]
pub async fn list_custom_services(
    local: State<'_, Local>,
) -> Result<Vec<CustomServiceView>, String> {
    off_worker(&local, |d| d.list_custom_services()).await
}

/// `slug`: empty makes a new one. An empty secret keeps the saved one.
#[tauri::command]
pub async fn save_custom_service(
    local: State<'_, Local>,
    slug: String,
    definition: CustomDefinition,
) -> Result<CustomServiceView, String> {
    change(&local, move |d| d.save_custom_service(&slug, &definition)).await
}

#[tauri::command]
pub async fn delete_custom_service(local: State<'_, Local>, slug: String) -> Result<(), String> {
    change(&local, move |d| block_on(d.delete_custom_service(&slug))).await
}

/// The path of the file, or "" when the user closed the dialog. What cannot be in a file is refused
/// before the dialog opens.
#[tauri::command]
pub async fn export_compose(
    window: WebviewWindow,
    local: State<'_, Local>,
    slugs: Vec<String>,
    arch: String,
) -> Result<String, String> {
    let app = Arc::clone(&local.app);
    off_worker(&local, move |d| {
        let body = block_on(d.compose_file(&slugs, &arch))?;
        compose::export_compose(&*app, &Native(window, Arc::clone(&app)), &body)
    })
    .await
}
