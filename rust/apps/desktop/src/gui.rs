use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use cashpilot_desktop_app::language::{build_language_state, resolve_active_locale};
use cashpilot_desktop_app::{
    AppEvent, AppState, DesktopApp, EventSink, LanguageState, SecretCopier, SettingsState,
    StartupOptions, i18n,
};
use cashpilot_desktop_runtime::handover::flow::{self, news_are_read};
use cashpilot_desktop_runtime::handover::texts::saved_language;
use cashpilot_desktop_runtime::turn::WorkTurn;
use cashpilot_desktop_services::catalog_view::shipped;
use cashpilot_desktop_start::{Desktop, Parts};
use cashpilot_desktop_winsetup::{
    EngineStatusFn, FirmwareRestart, HostCheckResult, SetupResumeView, SetupStepResult,
    WinSetupService,
};
use serde::Serialize;
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Position, RunEvent, Size, State,
    WebviewWindowBuilder, Wry,
    image::Image,
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    webview::NewWindowResponse,
};

use crate::{cli, tray};

const TITLE: &str = "CashPilotClub Desktop";
pub(crate) const WINDOW: &str = "main";
const INSTANCE_ID: &str = "com.cashpilot.desktop.window";

fn desktop_locale() -> String {
    tray::preferred_locale(sys_locale::get_locales()).to_owned()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DesktopInfo {
    name: &'static str,
    version: &'static str,
    setup_available: bool,
}

#[tauri::command]
fn desktop_info() -> DesktopInfo {
    DesktopInfo {
        name: TITLE,
        version: cashpilot_contracts::desktop_version(
            option_env!("CASHPILOT_BUILD_TAG").unwrap_or_default(),
        ),
        setup_available: false,
    }
}

// The event is a wakeup only. A second launch before the page starts
// listening must also be visible on the first poll.
#[tauri::command]
fn take_setup_resume(pending: State<'_, AtomicBool>) -> bool {
    pending.swap(false, Ordering::AcqRel)
}

struct TrayItems {
    show: MenuItem<Wry>,
    quit: MenuItem<Wry>,
}

fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(WINDOW) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[allow(deprecated)]
fn install_tray(app: &AppHandle) -> tauri::Result<()> {
    let (show, quit) =
        tray::labels(&desktop_locale()).expect("every supported locale has tray labels");
    let show = MenuItem::with_id(app, "show", show, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", quit, true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;
    TrayIconBuilder::new()
        .icon(Image::from_bytes(include_bytes!(
            "../icons/solarized-sun.png"
        ))?)
        .icon_as_template(true)
        .tooltip(TITLE)
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show_window(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    app.manage(TrayItems { show, quit });
    Ok(())
}

fn is_local_navigation(url: &tauri::Url) -> bool {
    #[cfg(target_os = "windows")]
    let origin = ("http", Some("tauri.localhost"));
    #[cfg(not(target_os = "windows"))]
    let origin = ("tauri", Some("localhost"));

    (url.scheme(), url.host_str()) == origin
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TakeoverUiStatus {
    state: String,
    reason: String,
    detail: String,
}

impl Default for TakeoverUiStatus {
    fn default() -> Self {
        Self {
            state: "pending".to_owned(),
            reason: "starting".to_owned(),
            detail: "Checking CashPilotClub Desktop upgrade state...".to_owned(),
        }
    }
}

struct TakeoverStateStore(Mutex<TakeoverUiStatus>);

struct StartupThreadHandle(Mutex<Option<std::thread::JoinHandle<()>>>);

pub(crate) struct DesktopAppState(pub(crate) Arc<DesktopApp>);

/// The addresses of the setup guides, as `get_app_state` sends them to the screens.
pub(crate) fn guide_links(app: &AppHandle) -> Vec<String> {
    let guides = app
        .try_state::<WinSetupState>()
        .map(|setup| setup.0.get_runtime_guides());
    let urls = guides.into_iter().flatten().map(|guide| guide.url);
    urls.filter(|url| !url.is_empty()).collect()
}

/// R22-R34 and CARRIED F: the Windows host setup bindings. The service keeps its setup
/// journal in `<app_dir>/config.json` (`setupJournal`).
struct WinSetupState(Arc<WinSetupService>);

/// Run one Windows setup binding off the UI thread, in the app's active language.
async fn win_setup<T: Send + 'static>(
    setup: &State<'_, WinSetupState>,
    app_state: &State<'_, DesktopAppState>,
    f: impl FnOnce(&WinSetupService) -> T + Send + 'static,
) -> Result<T, String> {
    let svc = Arc::clone(&setup.0);
    if let Some(locale) = app_state.0.active_locale() {
        svc.set_locale(locale);
    }
    tauri::async_runtime::spawn_blocking(move || f(&svc))
        .await
        .map_err(|e| format!("windows setup task failed: {e}"))
}

/// [`win_setup`] for a binding that can fail: one `Result` for both the task and the
/// binding's own error.
async fn win_setup_try<T: Send + 'static>(
    setup: &State<'_, WinSetupState>,
    app_state: &State<'_, DesktopAppState>,
    f: impl FnOnce(&WinSetupService) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    win_setup(setup, app_state, f)
        .await
        .and_then(|result| result)
}

/// The state of Docker for the check of this computer: the one that the window has. Called only
/// from `win_setup`'s spawn_blocking threads, so that blocking here is safe.
fn engine_status(app: Arc<DesktopApp>) -> EngineStatusFn {
    Arc::new(move || tauri::async_runtime::block_on(app.runtime_status()))
}

#[tauri::command]
async fn host_check(
    setup: State<'_, WinSetupState>,
    app_state: State<'_, DesktopAppState>,
) -> Result<HostCheckResult, String> {
    win_setup(&setup, &app_state, |s| s.host_check()).await
}

#[tauri::command]
async fn run_setup_step(
    op: String,
    web_download: bool,
    setup: State<'_, WinSetupState>,
    app_state: State<'_, DesktopAppState>,
) -> Result<SetupStepResult, String> {
    win_setup_try(&setup, &app_state, move |s| {
        s.run_setup_step(&op, web_download)
    })
    .await
}

#[tauri::command]
async fn restart_now(
    setup: State<'_, WinSetupState>,
    app_state: State<'_, DesktopAppState>,
) -> Result<(), String> {
    win_setup_try(&setup, &app_state, |s| s.restart_now()).await
}

#[tauri::command]
async fn sign_out_now(
    setup: State<'_, WinSetupState>,
    app_state: State<'_, DesktopAppState>,
) -> Result<(), String> {
    win_setup_try(&setup, &app_state, |s| s.sign_out_now()).await
}

#[tauri::command]
async fn start_docker_desktop(
    setup: State<'_, WinSetupState>,
    app_state: State<'_, DesktopAppState>,
) -> Result<(), String> {
    win_setup_try(&setup, &app_state, |s| s.start_docker_desktop()).await
}

#[tauri::command]
async fn docker_desktop_engine_ready(
    setup: State<'_, WinSetupState>,
    app_state: State<'_, DesktopAppState>,
) -> Result<bool, String> {
    win_setup(&setup, &app_state, |s| s.docker_desktop_engine_ready()).await
}

#[tauri::command]
async fn open_windows_update(
    setup: State<'_, WinSetupState>,
    app_state: State<'_, DesktopAppState>,
) -> Result<(), String> {
    win_setup_try(&setup, &app_state, |s| s.open_windows_update()).await
}

#[tauri::command]
async fn restart_to_firmware(
    step: String,
    setup: State<'_, WinSetupState>,
    app_state: State<'_, DesktopAppState>,
) -> Result<FirmwareRestart, String> {
    win_setup_try(&setup, &app_state, move |s| s.restart_to_firmware(&step)).await
}

#[tauri::command]
async fn setup_resume(
    setup: State<'_, WinSetupState>,
    app_state: State<'_, DesktopAppState>,
) -> Result<SetupResumeView, String> {
    win_setup(&setup, &app_state, |s| s.setup_resume()).await
}

#[tauri::command]
async fn cancel_setup(
    setup: State<'_, WinSetupState>,
    app_state: State<'_, DesktopAppState>,
) -> Result<(), String> {
    win_setup_try(&setup, &app_state, |s| s.cancel_setup()).await
}

/// The variables startup carries into config.json, read one by one the way Go's
/// `os.Getenv` reads its own keys: no other variable is looked at, and a value that is
/// not valid Unicode is taken lossily (as Go's JSON encoder stores it), never an error.
pub(crate) fn startup_env(
    read: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> BTreeMap<String, String> {
    cashpilot_desktop_runtime::config::CARRIED_OVER_ENV
        .iter()
        .filter_map(|key| {
            read(key).map(|value| ((*key).to_owned(), value.to_string_lossy().into_owned()))
        })
        .collect()
}

struct TauriEventSink(AppHandle);

impl cashpilot_desktop_earnings::EarningsEvents for TauriEventSink {
    fn emit(&self, name: &str, payload: serde_json::Value) {
        let _ = self.0.emit_to(WINDOW, name, payload);
    }
}

impl EventSink for TauriEventSink {
    fn emit(&self, event: AppEvent) {
        match event {
            AppEvent::Error { scope, error } => {
                let payload = serde_json::json!({ "scope": scope, "error": error });
                let _ = self.0.emit_to(WINDOW, "app:error", payload);
            }
            AppEvent::Notice { scope, message } => {
                let payload = serde_json::json!({ "scope": scope, "message": message });
                let _ = self.0.emit_to(WINDOW, "app:notice", payload);
            }
            AppEvent::Changed => {
                let _ = self.0.emit_to(WINDOW, event.name(), ());
            }
        }
    }
}

#[tauri::command]
fn takeover_status(store: State<'_, TakeoverStateStore>) -> TakeoverUiStatus {
    store.0.lock().map(|g| g.clone()).unwrap_or_default()
}

/// The note of the start is on the screen. Only now it does not come again: a window that closes
/// before it leaves the news of an update for the next one.
#[tauri::command]
async fn start_note_shown(
    app: State<'_, DesktopAppState>,
    shell: State<'_, crate::shell::ShellState>,
) -> Result<(), String> {
    app.0.ready()?;
    let (dir, _) = shell.dirs()?.clone();
    tauri::async_runtime::spawn_blocking(move || news_are_read(&dir))
        .await
        .map_err(|e| format!("start note task failed: {e}"))?
}

#[tauri::command]
async fn get_app_state(
    app_state: State<'_, DesktopAppState>,
    here: State<'_, crate::services::Here>,
    shell: State<'_, crate::shell::ShellState>,
    setup: State<'_, WinSetupState>,
) -> Result<AppState, String> {
    let locale = app_state.0.active_locale().unwrap_or_else(i18n::current);
    // On the heap: a release build puts the whole future of a command on the stack of the main
    // thread, several times. Windows gives that thread 1 MB.
    let mut state = Box::pin(state_of(&here.0, locale)).await?;
    let guides = win_setup(&setup, &app_state, |s| s.get_runtime_guides()).await?;
    let guides = guides.iter().map(serde_json::to_value);
    state.guides = guides
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    state.release_notice = shell.release_notice();
    Ok(state)
}

/// The state for the window, without the guides and the news of a release.
async fn state_of(desktop: &Desktop, locale: String) -> Result<AppState, String> {
    desktop.app.ready()?;
    // First: the bell, the outdated services and the scaling of this answer come from them.
    let services = Arc::clone(&desktop.services);
    let own = tauri::async_runtime::spawn_blocking(move || services.own_services());
    let own = own.await.map_err(|e| e.to_string())?;
    let mut state = desktop.earnings.get_app_state().await?;
    desktop.fill_dashboard(&mut state).await?;
    let desktop = desktop.clone();
    // The fleet reads the store, and the first call in a language reads its texts.
    let read = tauri::async_runtime::spawn_blocking(move || {
        desktop.fleet.fill(&mut state)?;
        desktop.fill_stalls(&mut state)?;
        let mut state = with_catalog(state, &locale);
        state.services.extend(own);
        Ok(state)
    });
    read.await.map_err(|e| e.to_string())?
}

/// What the state says about the services of the catalog.
fn with_catalog(mut state: AppState, locale: &str) -> AppState {
    state.services = shipped().services(locale).to_vec();
    let deployed = state.deployments.iter().map(|d| d.slug.as_str());
    let earned = state.earnings.iter().map(|e| e.platform.as_str());
    state.not_offered = shipped().not_offered(deployed.chain(earned));
    state
}

#[tauri::command]
async fn get_language_state(
    webview: Vec<String>,
    app_state: State<'_, DesktopAppState>,
    folder: State<'_, DataFolder>,
) -> Result<LanguageState, String> {
    let app = Arc::clone(&app_state.0);
    let folder = folder.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let system: Vec<String> = sys_locale::get_locales().collect();
        language_now(&app, folder.as_deref(), &system, &webview)
    })
    .await
    .map_err(|e| format!("language state task failed: {e}"))
}

/// The folder this window was opened for, `None` when there is no such folder.
struct DataFolder(Option<PathBuf>);

/// What the app says. Before it has started, and when it cannot start, the page needs a language
/// too: the saved one, else that of the system. This waits for no lock and changes nothing.
fn language_now(
    app: &DesktopApp,
    folder: Option<&Path>,
    system: &[String],
    webview: &[String],
) -> LanguageState {
    app.get_language_state(webview).unwrap_or_else(|_| {
        let saved = folder.map(saved_language).unwrap_or_default();
        let (system, active) = resolve_active_locale(&saved, system, webview);
        build_language_state(&saved, &system, &active, None)
    })
}

/// Relabel the tray in the app's active language. The labels are applied on the UI
/// thread from the locale active when that task runs, not from a caller's result, so
/// two language changes that finish out of order still leave the newest labels.
fn relabel_tray(handle: &AppHandle, app: Arc<DesktopApp>) {
    let ui = handle.clone();
    let _ = handle.run_on_main_thread(move || {
        if let Some(active) = app.active_locale()
            && let Some((show, quit)) = tray::labels(&active)
            && let Some(items) = ui.try_state::<TrayItems>()
        {
            let _ = items.show.set_text(show);
            let _ = items.quit.set_text(quit);
        }
    });
}

#[tauri::command]
async fn set_language(
    code: String,
    webview: Vec<String>,
    app_state: State<'_, DesktopAppState>,
    handle: AppHandle,
) -> Result<LanguageState, String> {
    let app = Arc::clone(&app_state.0);
    let worker = Arc::clone(&app);
    match tauri::async_runtime::spawn_blocking(move || {
        worker.set_language_report_published(&code, &webview)
    })
    .await
    .map_err(|e| format!("set language task failed: {e}"))?
    {
        Ok(state) => {
            relabel_tray(&handle, app);
            Ok(state)
        }
        Err((true, err)) => {
            relabel_tray(&handle, app);
            Err(err)
        }
        Err((false, err)) => Err(err),
    }
}

#[tauri::command]
async fn get_settings_state(
    app_state: State<'_, DesktopAppState>,
) -> Result<SettingsState, String> {
    let app = Arc::clone(&app_state.0);
    tauri::async_runtime::spawn_blocking(move || app.get_settings_state())
        .await
        .map_err(|e| format!("settings state task failed: {e}"))?
}

#[tauri::command]
async fn save_settings(
    values: BTreeMap<String, String>,
    app_state: State<'_, DesktopAppState>,
) -> Result<SettingsState, String> {
    app_state.0.save_settings(&values).await
}

#[tauri::command]
async fn complete_onboarding(app_state: State<'_, DesktopAppState>) -> Result<(), String> {
    let app = Arc::clone(&app_state.0);
    tauri::async_runtime::spawn_blocking(move || app.complete_onboarding())
        .await
        .map_err(|e| format!("complete onboarding task failed: {e}"))?
}

/// What a second launch does to the running window.
#[derive(Debug, PartialEq, Eq)]
enum SecondLaunch {
    Activate {
        resume_setup: bool,
    },
    /// The launch named a data folder this window may not serve: report it, skip
    /// `setup:resume`, and only bring the window forward.
    Conflict {
        requested: PathBuf,
    },
}

/// Only the first instance runs takeover for its folder, so a second launch whose
/// `--data-dir` is not provably the active folder must not act as if it were. The
/// callback has no working directory or environment of the second process, so a
/// relative path, or an active folder that failed to resolve, is a conflict.
fn second_launch_action(active: Option<&Path>, launch: &cli::Launch) -> SecondLaunch {
    let Some(requested) = launch.data_dir.as_deref() else {
        return SecondLaunch::Activate {
            resume_setup: launch.resume_setup,
        };
    };
    let same = requested.is_absolute()
        && active.is_some_and(|active| {
            active == requested
                || matches!(
                    (std::fs::canonicalize(active), std::fs::canonicalize(requested)),
                    (Ok(a), Ok(b)) if a == b
                )
        });
    if same {
        SecondLaunch::Activate {
            resume_setup: launch.resume_setup,
        }
    } else {
        SecondLaunch::Conflict {
            requested: requested.to_path_buf(),
        }
    }
}

/// Tells the user in the window why the folder they asked for did not open: a Windows build
/// has no console to say it on.
fn say_other_folder(app: &DesktopApp, requested: &Path) {
    let folder = requested.display().to_string();
    let text = i18n::say("go.runtime.start.otherFolder", &[("folder", &folder)]);
    app.emit_notice("", &text);
}

/// The parts of the app, for the window and for the helper. A heartbeat names this version.
pub(crate) fn product_parts() -> Parts {
    let mut parts = Parts::product();
    parts.fleet.version = crate::app_version();
    parts
}

pub fn run(launch: cli::Launch) -> tauri::Result<()> {
    let cli_data_dir = launch.data_dir.clone();
    let resume_setup_flag = launch.resume_setup;
    let active_dir =
        cashpilot_desktop_runtime::paths::resolve_app_dir_and_override(cli_data_dir.as_deref())
            .ok()
            .map(|(dir, _)| dir);
    let app = tauri::Builder::default()
        .manage(AtomicBool::new(launch.resume_setup))
        .manage(TakeoverStateStore(Mutex::new(TakeoverUiStatus::default())))
        .manage(StartupThreadHandle(Mutex::new(None)))
        .manage(crate::shell::ShellState::default())
        .manage(DataFolder(active_dir.clone()))
        .plugin(
            tauri_plugin_single_instance::Builder::new()
                .dbus_id(INSTANCE_ID)
                .callback(move |app, argv, _| {
                    // Ignore the working directory, executable and all payloads.
                    // Never dispatch service modes from an instance notification.
                    let Ok(launch) = cli::route(argv.into_iter().skip(1)) else {
                        return;
                    };
                    match second_launch_action(active_dir.as_deref(), &launch) {
                        SecondLaunch::Activate { resume_setup } => {
                            if resume_setup {
                                app.state::<AtomicBool>().store(true, Ordering::Release);
                                if let Some(setup) = app.try_state::<WinSetupState>() {
                                    setup.0.set_resume_flag(true);
                                }
                                let _ = app.emit_to(WINDOW, "setup:resume", ());
                            }
                        }
                        SecondLaunch::Conflict { requested } => {
                            eprintln!(
                                "CashPilotClub Desktop: a second launch asked for data folder {}, but this window serves {}. Quit it to open that folder.",
                                requested.display(),
                                active_dir
                                    .as_deref()
                                    .map_or_else(|| "another folder".into(), |d| d.display().to_string())
                            );
                            if let Some(desktop) = app.try_state::<DesktopAppState>() {
                                say_other_folder(&desktop.0, &requested);
                            }
                        }
                    }
                    show_window(app);
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            desktop_info,
            take_setup_resume,
            takeover_status,
            start_note_shown,
            get_app_state,
            crate::money::get_credentials,
            crate::money::save_credentials,
            crate::money::test_service_credentials,
            crate::money::collect_service,
            crate::money::get_earnings_summary,
            crate::money::list_payouts,
            crate::money::record_payout,
            crate::money::remove_payout,
            crate::money::export_income_csv,
            crate::money::reminder_action,
            crate::money::preview_import,
            crate::money::apply_import,
            crate::deploy::preflight_service,
            crate::deploy::deploy_admin_step,
            crate::deploy::deploy_service,
            crate::deploy::deploy_service_leaving_route,
            crate::deploy::deploy_service_with_admin_approval,
            crate::deploy::deploy_service_wallet,
            crate::deploy::reveal_wallet_seed,
            crate::deploy::wallet_words_written,
            crate::deploy::accept_session_risk,
            crate::deploy::revoke_session_risk,
            crate::deploy::list_custom_services,
            crate::deploy::save_custom_service,
            crate::deploy::delete_custom_service,
            crate::deploy::export_compose,
            crate::fleet::get_fleet_state,
            crate::fleet::add_fleet_device,
            crate::fleet::remove_fleet_device,
            crate::fleet::get_mode_state,
            crate::fleet::start_as_lead,
            crate::fleet::switch_to_lead,
            crate::fleet::retry_server_commands_firewall_removal,
            crate::fleet::join_cash_pilot,
            crate::fleet::deploy_to_worker,
            crate::fleet::command_worker_copy,
            crate::services::start_service,
            crate::services::stop_service,
            crate::services::start_service_copy,
            crate::services::stop_service_copy,
            crate::services::get_logs,
            crate::services::get_copy_logs,
            crate::services::container_cli,
            crate::services::refresh_deployments,
            crate::services::enable_isolation,
            crate::services::plan_service_removal,
            crate::services::remove_service_report,
            crate::services::get_image_updates,
            crate::services::save_image_updates,
            crate::services::run_image_updates,
            crate::services::ignore_drift,
            crate::activity::get_activity,
            crate::activity::get_activity_detail,
            crate::activity::set_activity_enabled,
            crate::activity::delete_activity_data,
            crate::activity::refresh_activity_networks,
            crate::usage::get_usage,
            crate::secure_vm::secure_vm_status,
            crate::secure_vm::secure_vm_install,
            crate::secure_vm::secure_vm_verify,
            crate::secure_vm::secure_vm_undo_plan,
            crate::secure_vm::secure_vm_undo,
            crate::secure_vm::secure_vm_place,
            crate::secure_vm::secure_vm_start,
            crate::secure_vm::secure_vm_stop,
            get_language_state,
            set_language,
            get_settings_state,
            save_settings,
            complete_onboarding,
            crate::shell::install_background_helper,
            crate::shell::remove_background_helper,
            crate::shell::background_helper_status,
            crate::shell::dismiss_release_notice,
            host_check,
            run_setup_step,
            restart_now,
            sign_out_now,
            start_docker_desktop,
            docker_desktop_engine_ready,
            open_windows_update,
            restart_to_firmware,
            setup_resume,
            cancel_setup,
            crate::system::copy_secret,
            crate::system::open_my_server,
            crate::system::open_link
        ])
        .setup(move |app| {
            install_tray(app.handle())?;
            let events = Arc::new(TauriEventSink(app.handle().clone()));
            let desktop = Desktop::new(product_parts(), Arc::clone(&events) as _);
            desktop.earnings.set_events(events);
            app.manage(crate::money::Money::new(
                Arc::clone(&desktop.earnings),
                Arc::clone(&desktop.earnings_catalog),
            ));
            app.manage(crate::deploy::Local {
                app: Arc::clone(&desktop.app),
                deploys: Arc::clone(&desktop.deploys),
            });
            app.manage(crate::fleet::Link {
                app: Arc::clone(&desktop.app),
                fleet: Arc::clone(&desktop.fleet),
            });
            app.manage(crate::services::Here(desktop.clone()));
            let desktop_app = Arc::clone(&desktop.app);
            app.manage(DesktopAppState(Arc::clone(&desktop_app)));
            app.manage(crate::secure_vm::SecureVm::new(&desktop));
            app.manage(crate::system::copier(app.handle(), Arc::clone(&desktop_app)));
            // M6: the setup journal lives in this folder's config.json, never in memory.
            if let Ok((app_dir, chosen_dir)) =
                cashpilot_desktop_runtime::paths::resolve_app_dir_and_override(
                    cli_data_dir.as_deref(),
                )
            {
                let engine_status = engine_status(Arc::clone(&desktop_app));
                let window = app.handle().clone();
                let read = Arc::new(move || {
                    let _ = window.emit_to(WINDOW, "runtime:host-checked", ());
                });
                let setup = WinSetupService::for_app_dir(app_dir, desktop_locale(), engine_status)
                    .on_host_read(read)
                    .with_data_dir(chosen_dir)
                    .with_resume_flag(resume_setup_flag);
                desktop_app.set_this_pc(setup.this_pc());
                app.manage(WinSetupState(Arc::new(setup)));
            }

            let config = &app.config().app.windows[0];
            let window = WebviewWindowBuilder::from_config(app, config)?
                .prevent_overflow()
                .on_navigation(is_local_navigation)
                .on_new_window(|_, _| NewWindowResponse::Deny)
                .on_download(|_, _| false)
                .build()?;

            // L02: fit the window to the primary monitor work area (excluding taskbar)
            // and center it on the primary monitor.
            let primary_work = window.primary_monitor().ok().flatten().map(|m| {
                let wa = m.work_area();
                let scale = m.scale_factor();
                let x = wa.position.x as f64 / scale;
                let y = wa.position.y as f64 / scale;
                let w = (wa.size.width as f64 / scale) as i32;
                let h = (wa.size.height as f64 / scale) as i32;
                (x, y, w, h)
            });
            // The fit sizes the client area, so the title bar and frame must fit in the
            // work area too: subtract their logical extents before fitting.
            let (deco_w, deco_h) = match (
                window.outer_size(),
                window.inner_size(),
                window.scale_factor(),
            ) {
                (Ok(outer), Ok(inner), Ok(scale)) if scale > 0.0 => (
                    (f64::from(outer.width.saturating_sub(inner.width)) / scale) as i32,
                    (f64::from(outer.height.saturating_sub(inner.height)) / scale) as i32,
                ),
                _ => (0, 0),
            };
            let plan = desktop_app.dom_ready(
                primary_work.map(|(_, _, w, h)| ((w - deco_w).max(0), (h - deco_h).max(0))),
            );
            if plan.resize_needed {
                let _ = window.set_min_size(Some(Size::Logical(LogicalSize::new(
                    f64::from(plan.fit.min_w),
                    f64::from(plan.fit.min_h),
                ))));
                let _ = window.set_size(Size::Logical(LogicalSize::new(
                    f64::from(plan.fit.w),
                    f64::from(plan.fit.h),
                )));
            }
            if plan.position_primary {
                if let Some((wx, wy, ww, wh)) = primary_work {
                    // Center the outer window: client size plus decorations.
                    let pos_x = wx + f64::from((ww - plan.fit.w - deco_w).max(0)) / 2.0;
                    let pos_y = wy + f64::from((wh - plan.fit.h - deco_h).max(0)) / 2.0;
                    let _ =
                        window.set_position(Position::Logical(LogicalPosition::new(pos_x, pos_y)));
                } else {
                    let _ = window.center();
                }
            }
            if plan.show {
                let _ = window.show();
            }

            // C1B-SPEC + Finding 14: run takeover::run AFTER the single-instance check,
            // OFF the main UI thread so the window stays responsive while waiting up to 120s,
            // emitting progress and final result (including refused / lock_timeout).
            let handle = app.handle().clone();
            let startup_join = std::thread::spawn(move || {
                let progress = TakeoverUiStatus {
                    state: "pending".to_owned(),
                    reason: "in_progress".to_owned(),
                    detail: "Checking and migrating CashPilotClub Desktop data...".to_owned(),
                };
                if let Ok(mut guard) = handle.state::<TakeoverStateStore>().0.lock() {
                    *guard = progress.clone();
                }
                let _ = handle.emit_to(WINDOW, "takeover:progress", &progress);

                let closing = desktop_app.cancellation_token();
                let wait_for_turn = || {
                    window_turn(
                        cli_data_dir.as_deref(),
                        &|| closing.is_cancelled(),
                        |detail| {
                            let waits = TakeoverUiStatus {
                                state: "pending".to_owned(),
                                reason: "waits".to_owned(),
                                detail,
                            };
                            if let Ok(mut guard) = handle.state::<TakeoverStateStore>().0.lock() {
                                *guard = waits.clone();
                            }
                            let _ = handle.emit_to(WINDOW, "takeover:progress", &waits);
                        },
                    )
                };
                let taken_over = takeover_in_turn(wait_for_turn, || {
                    run_window_takeover(cli_data_dir.as_deref())
                });
                let mut turn_to_keep = None;
                let mut final_status;
                match taken_over {
                    Err(status) => {
                        final_status = status;
                        eprintln!(
                            "CashPilotClub Desktop takeover {}: {} ({})",
                            final_status.state, final_status.reason, final_status.detail
                        );
                        desktop_app.fail_start(&final_status.reason, &final_status.detail);
                    }
                    Ok((status, note, turn)) => {
                        final_status = status;
                        if let Some(note) = &note {
                            eprintln!("CashPilotClub Desktop: {note}");
                        }
                        match cashpilot_desktop_runtime::paths::resolve_app_dir(cli_data_dir.as_deref())
                        {
                            Ok(app_dir) => {
                                let mut opts = StartupOptions::new(app_dir.clone());
                                opts.env = startup_env(|key| std::env::var_os(key));
                                opts.note = note;
                                opts.discontinued = shipped().discontinued();
                                opts.os_locales = sys_locale::get_locales().collect();
                                let tasks = tauri::async_runtime::handle();
                                match desktop.start(opts, tasks.inner(), &turn) {
                                    Ok(()) => {
                                        // P1 #11: relabel tray in the active language after startup.
                                        relabel_tray(&handle, Arc::clone(&desktop_app));
                                        crate::shell::after_startup(&handle, cli_data_dir.as_deref());
                                        // What the helper kept for the user, and the effects of a
                                        // pairing change that startup completed (a Leave's firewall
                                        // removal included).
                                        let desktop = desktop.clone();
                                        tauri::async_runtime::spawn(async move {
                                            desktop.start_for_the_user(&app_dir).await;
                                        });
                                    }
                                    Err(err) => {
                                        // P2-1: publish startup failure as refused/startup_failed so
                                        // the web client treats it as terminal and never leaves a spinner.
                                        final_status = startup_failure_takeover_status(err);
                                    }
                                }
                            }
                            Err(err) => {
                                let formatted = desktop_app.fail_start("config", &err);
                                final_status = startup_failure_takeover_status(formatted);
                            }
                        }
                        turn_to_keep = Some(turn);
                    }
                }
                if let Ok(mut guard) = handle.state::<TakeoverStateStore>().0.lock() {
                    *guard = final_status.clone();
                }
                let _ = handle.emit_to(WINDOW, "takeover:result", &final_status);
                // The work is this window's until the process ends. A window that did not start
                // leaves it to the helper.
                if final_status.state == "done" {
                    std::mem::forget(turn_to_keep);
                }
            });
            if let Ok(mut guard) = app.state::<StartupThreadHandle>().0.lock() {
                *guard = Some(startup_join);
            }
            Ok(())
        })
        .build(tauri::generate_context!())?;

    app.run(|app_handle, event| {
        // First, because the shutdown below can take a while: a key in the clipboard goes.
        if let RunEvent::Exit = event
            && let Some(copier) = app_handle.try_state::<Arc<SecretCopier>>()
        {
            copier.empty_now();
        }
        if let RunEvent::Exit = event
            && let Some(state) = app_handle.try_state::<DesktopAppState>()
        {
            // P1 #5, P3-7 & P3-D: cancel in-flight startup, wait up to 2 s so a takeover
            // lock wait never hangs quit for 120 s, then shut down, which waits for the steps
            // that change Docker, with a limit of its own. Note that cancellation
            // does not reach `takeover::run`; if takeover is still blocked after the 2 s
            // exit wait, the startup thread is abandoned and exits with the process.
            state.0.cancel();
            if let Some(handle_store) = app_handle.try_state::<StartupThreadHandle>()
                && let Ok(mut guard) = handle_store.0.lock()
                && let Some(join) = guard.take()
            {
                let _ = join_with_timeout(join, std::time::Duration::from_secs(2));
            }
            let _ = state.0.shutdown();
        }
    });
    Ok(())
}

/// Wait up to `timeout` for `join` to finish; if the deadline expires, the thread is
/// abandoned (detached) so process exit is not blocked. `DesktopApp::cancel` does not
/// propagate into `takeover::run`, so an in-flight takeover wait relies on this bound.
fn join_with_timeout(join: std::thread::JoinHandle<()>, timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while !join.is_finished() {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = join.join();
    true
}

fn startup_failure_takeover_status(detail: String) -> TakeoverUiStatus {
    TakeoverUiStatus {
        state: "refused".to_owned(),
        reason: "startup_failed".to_owned(),
        detail,
    }
}

/// The turn to work on the folder, before anything is done there. `None`: this version may not
/// write in the folder, and the takeover, which comes next, says why.
fn window_turn(
    data_dir: Option<&std::path::Path>,
    cancelled: &dyn Fn() -> bool,
    say: impl FnOnce(String),
) -> Result<Option<WorkTurn>, TakeoverUiStatus> {
    let Ok(app_dir) = cashpilot_desktop_runtime::paths::resolve_app_dir(data_dir) else {
        return Ok(None);
    };
    if crate::stays_as_it_is(&app_dir) {
        return Ok(None);
    }
    let system: Vec<String> = sys_locale::get_locales().collect();
    cashpilot_desktop_runtime::handover::texts::use_language_of(&app_dir, &system);
    crate::helper::turn_of_window(&app_dir, cancelled, say)
        .map(Some)
        .map_err(|(reason, detail)| TakeoverUiStatus {
            state: "refused".to_owned(),
            reason: reason.to_owned(),
            detail,
        })
}

/// The takeover of the window, as the one process that works on the folder. `Ok` only when it is
/// done and the window has its turn.
///
/// A folder that was refused gets no lock, and it can be repaired before the takeover looks. That
/// one is done without a turn, so the helper can work there too. Then both are done again.
fn takeover_in_turn(
    turn: impl Fn() -> Result<Option<WorkTurn>, TakeoverUiStatus>,
    takeover: impl Fn() -> (TakeoverUiStatus, Option<String>),
) -> Result<(TakeoverUiStatus, Option<String>, WorkTurn), TakeoverUiStatus> {
    for _ in 0..2 {
        let turn = turn()?;
        let (status, note) = takeover();
        if status.state != "done" {
            return Err(status);
        }
        if let Some(turn) = turn {
            return Ok((status, note, turn));
        }
    }
    Err(startup_failure_takeover_status(
        cashpilot_desktop_runtime::handover::texts::open_again(crate::REPAIRED_MEANWHILE),
    ))
}

/// The result, and what the user should know about background earning.
fn run_window_takeover(data_dir: Option<&std::path::Path>) -> (TakeoverUiStatus, Option<String>) {
    use cashpilot_desktop_runtime::{
        keychain::OsKeychain,
        paths::{TargetOs, resolve_app_dir_and_override},
        takeover::{
            self, CallerRole, OsHelperRegistrar, OsProcessTable, SystemClock, TakeoverContext,
            TakeoverState,
        },
    };
    let (app_dir, custom_data_dir) = match resolve_app_dir_and_override(data_dir) {
        Ok(v) => v,
        Err(err) => {
            return (
                TakeoverUiStatus {
                    state: "refused".to_owned(),
                    reason: "invalid_data_dir".to_owned(),
                    detail: err,
                },
                None,
            );
        }
    };
    // From here on the user reads the texts of this window, not a log.
    let system: Vec<String> = sys_locale::get_locales().collect();
    cashpilot_desktop_runtime::handover::texts::use_language_of(&app_dir, &system);
    let env = match cashpilot_desktop_runtime::config::current_env_map_for_cli(data_dir) {
        Ok(env) => env,
        Err(err) => {
            return (
                TakeoverUiStatus {
                    state: "refused".to_owned(),
                    reason: "invalid_environment".to_owned(),
                    detail: err,
                },
                None,
            );
        }
    };
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let procs = OsProcessTable::new();
    let own_start_time_ms = match procs.current_start_time_ms() {
        Ok(ms) => ms,
        Err(err) => {
            return (
                TakeoverUiStatus {
                    state: "refused".to_owned(),
                    reason: "old_helper_alive".to_owned(),
                    detail: err,
                },
                None,
            );
        }
    };
    let registrar = OsHelperRegistrar::new(&app_dir);
    let clock = SystemClock;
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::current(),
        &app_dir,
        custom_data_dir.as_deref(),
        &env,
        std::process::id(),
        OsProcessTable::current_parent_pid(),
        &exe,
        own_start_time_ms,
        &procs,
        &registrar,
        &OsKeychain,
        &clock,
    );
    let mut status = match takeover::run(&ctx) {
        Ok(out) if out.state == TakeoverState::Done => TakeoverUiStatus {
            state: "done".to_owned(),
            reason: out.reason,
            detail: out.detail,
        },
        Ok(out) => TakeoverUiStatus {
            state: "refused".to_owned(),
            reason: out.reason,
            detail: out.detail,
        },
        Err(err) => TakeoverUiStatus {
            state: "refused".to_owned(),
            reason: "takeover_error".to_owned(),
            detail: err,
        },
    };
    if status.state != "done" {
        return (status, None);
    }
    let mut notes = String::new();
    let said = [flow::news(&app_dir), flow::earning_note(&ctx)];
    for note in said.iter().flatten() {
        add_note(&mut notes, note);
    }
    if notes.is_empty() {
        return (status, None);
    }
    add_note(&mut status.detail, &notes);
    (status, Some(notes))
}

/// The page shows the detail of a finished takeover above the normal screens.
fn add_note(detail: &mut String, note: &str) {
    if !detail.is_empty() {
        detail.push_str(if detail.ends_with('.') { " " } else { ". " });
    }
    detail.push_str(note);
}

#[cfg(test)]
mod command_size_test;
#[cfg(test)]
mod first_run_test;
#[cfg(test)]
pub(crate) mod secrets_test;

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_desktop_app::RecordingEventSink;
    use cashpilot_desktop_runtime::turn::HelperLock;
    use std::cell::Cell;

    fn status(state: &str) -> TakeoverUiStatus {
        TakeoverUiStatus {
            state: state.to_owned(),
            reason: "of the test".to_owned(),
            detail: String::new(),
        }
    }

    /// #1459: on Windows the window is the only place where the user can read it.
    #[test]
    fn a_launch_for_another_folder_is_told_in_the_window() {
        let events = Arc::new(RecordingEventSink::new());
        let app = secrets_test::app_that_tells(Arc::clone(&events));
        say_other_folder(&app, Path::new("/srv/other"));
        let told = events.events();
        assert!(
            matches!(&told[..], [AppEvent::Notice { message, .. }] if message.contains("/srv/other")),
            "{told:?}"
        );
        for (code, _) in cashpilot_i18n::LANGUAGES {
            let text = i18n::t(code, "go.runtime.start.otherFolder", &[("folder", "/x")]);
            assert!(text.contains("/x"), "{code}: {text}");
        }
    }

    /// The page that waits needs its language before the app has started, and the page of a
    /// failed start too. A user's choice counts from the moment the app is ready.
    #[test]
    fn the_language_is_known_before_the_start_and_comes_from_the_app_after_it() {
        let _language = secrets_test::in_language("en");
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path();
        let save = |text: &str| std::fs::write(dir.join("config.json"), text).unwrap();
        let app = secrets_test::app_that_waits();
        let tags = |code: &str| vec![code.to_owned()];
        let known = |folder: Option<&Path>| {
            let said = language_now(&app, folder, &tags("fr-FR"), &tags("de-DE"));
            // The words come with it, so the page can be drawn.
            let title = said
                .messages
                .as_ref()
                .map(|all| &all["boot.starting.title"]);
            let all = i18n::messages_for(&said.active);
            assert_eq!(title, all.as_ref().map(|all| &all["boot.starting.title"]));
            (said.preference, said.active)
        };
        let is = |saved: &str, active: &str| (saved.to_owned(), active.to_owned());

        assert_eq!(known(Some(dir)), is("", "fr"), "no settings yet");
        assert_eq!(known(None), is("", "fr"), "no folder");
        let of_webview = language_now(&app, None, &[], &tags("de-DE")).active;
        assert_eq!(of_webview, "de", "the system does not say");
        assert_eq!(language_now(&app, None, &[], &[]).active, "en");
        save(r#"{"language":"ar"}"#);
        assert_eq!(known(Some(dir)), is("ar", "ar"));
        // The takeover writes the file at this moment.
        save(r#"{"language":"a"#);
        assert_eq!(known(Some(dir)), is("", "fr"), "half a file");
        std::fs::remove_file(dir.join("config.json")).unwrap();
        assert_eq!(known(Some(dir)), is("", "fr"), "no file for a moment");
        save(r#"{"language":"es"}"#);
        assert_eq!(known(Some(dir)), is("es", "es"), "the next answer");
        assert!(app.ready().is_err(), "a question starts nothing");
        // The takeover refuses such a folder, so it is not opened for its language either.
        std::fs::write(dir.join("data"), "").unwrap();
        assert_eq!(known(Some(dir)), is("", "fr"), "a refused folder");
        std::fs::remove_file(dir.join("data")).unwrap();

        app.fail_start("test", "the store is locked");
        assert_eq!(known(Some(dir)), is("es", "es"), "after a failed start");

        let tmp = tempfile::TempDir::new().unwrap();
        let app = secrets_test::app_that_waits();
        app.startup(StartupOptions::new(tmp.path())).unwrap();
        app.set_language("ja", &[]).unwrap();
        std::fs::write(tmp.path().join("config.json"), r#"{"language":"es"}"#).unwrap();
        let said = language_now(&app, Some(tmp.path()), &tags("fr-FR"), &[]);
        assert_eq!(said.active, "ja", "the app is ready: the file is not asked");
        let _ = app.shutdown();
    }

    /// The window finds a folder that it may not write in, and the user repairs it before the
    /// takeover looks. The window has the folder to itself all the same, or it does not start.
    #[test]
    fn a_window_never_works_without_its_turn() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path();
        let damaged = || std::fs::write(dir.join("config.json"), "{").unwrap();
        // Without them it is a new folder, which is free also on a computer with a Secure VM.
        let repair = || {
            let _ = std::fs::remove_file(dir.join("config.json"));
        };
        let turn = || window_turn(Some(dir), &|| false, |_| {});
        let helper = HelperLock::try_take(dir).unwrap().unwrap();
        let helper_can_work = || WorkTurn::for_helper(dir, &helper).unwrap().is_some();

        damaged();
        let looks = Cell::new(0);
        let repaired = takeover_in_turn(turn, || {
            looks.set(looks.get() + 1);
            assert_eq!(helper_can_work(), looks.get() == 1, "look {}", looks.get());
            repair();
            (status("done"), Some("a note".to_owned()))
        });
        let (done, note, turn_of_window) = repaired.ok().unwrap();
        assert_eq!((done.state.as_str(), looks.get()), ("done", 2));
        assert_eq!(note.as_deref(), Some("a note"));
        assert!(!helper_can_work(), "the helper works beside the window");
        drop(turn_of_window);
        assert!(helper_can_work());

        // It is refused at each look of the window, and the takeover says that it is done.
        damaged();
        let never = takeover_in_turn(turn, || (status("done"), None));
        let refused = never.err().expect("the window works without its turn");
        assert_eq!(
            (&*refused.state, &*refused.reason),
            ("refused", "startup_failed")
        );
        assert!(refused.detail.contains(crate::REPAIRED_MEANWHILE));

        // A takeover that is refused is not done again.
        let looks = Cell::new(0);
        let refused = takeover_in_turn(turn, || {
            looks.set(looks.get() + 1);
            (status("refused"), None)
        });
        assert_eq!(refused.err().unwrap().reason, "of the test");
        assert_eq!(looks.get(), 1);
    }

    /// Like Go's os.Getenv on its own keys, startup reads only the carried-over
    /// variables and never aborts on a variable that is not valid Unicode.
    #[cfg(unix)]
    #[test]
    fn startup_env_never_aborts_on_non_unicode_variables() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let bad = || OsString::from_vec(vec![0x66, 0x6f, 0xff]);
        let env = startup_env(|key| match key {
            "CASHPILOT_PROXIED_ONLY" => Some(OsString::from("true")),
            "CASHPILOT_TUNNEL_IMAGE" => Some(bad()),
            _ => None,
        });
        assert_eq!(env.len(), 2, "{env:?}");
        assert_eq!(env["CASHPILOT_PROXIED_ONLY"], "true");
        assert_eq!(env["CASHPILOT_TUNNEL_IMAGE"], "fo\u{FFFD}");
        // Only the carried-over keys are read.
        let read = std::cell::RefCell::new(Vec::new());
        startup_env(|key| {
            read.borrow_mut().push(key.to_owned());
            None
        });
        let mut keys = read.into_inner();
        keys.sort();
        let mut carried = cashpilot_desktop_runtime::config::CARRIED_OVER_ENV.to_vec();
        carried.sort();
        assert_eq!(keys, carried);
    }

    #[test]
    fn r15_second_launch_for_another_folder_is_a_conflict() {
        let tmp = tempfile::TempDir::new().unwrap();
        let active = tmp.path().join("A");
        let other = tmp.path().join("B");
        std::fs::create_dir_all(&active).unwrap();
        let launch = |dir: Option<PathBuf>| cli::Launch {
            data_dir: dir,
            resume_setup: true,
        };
        let activate = SecondLaunch::Activate { resume_setup: true };
        assert_eq!(second_launch_action(Some(&active), &launch(None)), activate);
        assert_eq!(
            second_launch_action(Some(&active), &launch(Some(active.clone()))),
            activate
        );
        assert_eq!(
            second_launch_action(Some(&active), &launch(Some(active.join(".")))),
            activate
        );
        for requested in [other, PathBuf::from("A")] {
            assert_eq!(
                second_launch_action(Some(&active), &launch(Some(requested.clone()))),
                SecondLaunch::Conflict { requested }
            );
        }
        assert_eq!(
            second_launch_action(None, &launch(Some(active.clone()))),
            SecondLaunch::Conflict { requested: active }
        );
    }

    #[test]
    fn only_the_bundled_origin_can_navigate() {
        let origin = if cfg!(target_os = "windows") {
            "http://tauri.localhost"
        } else {
            "tauri://localhost"
        };
        let allowed = |url: &str| is_local_navigation(&tauri::Url::parse(url).unwrap());
        assert!(allowed(&format!("{origin}/index.html")));
        assert!(!allowed(&format!("{origin}:8080/")));
        assert!(!allowed(&format!("{origin}.example.org/")));
        assert!(!allowed("https://example.org/"));
        assert!(!allowed("about:blank"));
    }

    #[test]
    fn system_locale_is_a_supported_picker_code() {
        let locale = desktop_locale();
        assert_eq!(cashpilot_i18n::supported(&locale), Some(locale.as_str()));
        assert!(tray::labels(&locale).is_some());
    }

    #[test]
    fn a_note_on_background_earning_is_shown_beside_the_detail() {
        for (detail, shown) in [
            ("", "Note."),
            ("One value was kept", "One value was kept. Note."),
            ("One value was kept.", "One value was kept. Note."),
        ] {
            let mut text = detail.to_owned();
            add_note(&mut text, "Note.");
            assert_eq!(text, shown);
        }
    }

    #[test]
    fn startup_failure_publishes_refused_with_startup_failed_reason() {
        let status = startup_failure_takeover_status("config corrupt".to_owned());
        assert_eq!(status.state, "refused");
        assert_eq!(status.reason, "startup_failed");
        assert_eq!(status.detail, "config corrupt");
    }

    /// The window gets the last balance of a service that its provider ended, and the notice
    /// about it, although nothing of it is deployed.
    #[test]
    fn the_window_gets_the_last_balance_of_an_ended_service() {
        let ended = shipped().discontinued();
        let slug = ended.first().expect("the catalog has an ended service");
        let dir = tempfile::TempDir::new().unwrap();
        let earnings = secrets_test::lead_with(dir.path(), Default::default()).earnings;
        let app = earnings.app();
        app.with_store_mut(|store| {
            store.write(|tx| {
                for (balance, error) in [(4.5, ""), (0.0, "HTTP 403")] {
                    tx.execute(
                        "INSERT INTO earnings(platform, balance, currency, error, created_at)
                         VALUES (?1, ?2, 'USD', ?3, '2026-11-24T10:00:00Z')",
                        (slug, balance, error),
                    )?;
                }
                Ok(())
            })
        })
        .unwrap()
        .unwrap();
        let state = tauri::async_runtime::block_on(earnings.get_app_state()).unwrap();
        let state = with_catalog(state, "en");
        let sent: Vec<_> = state
            .earnings
            .iter()
            .map(|e| (&e.platform, e.balance))
            .collect();
        assert_eq!(sent, [(slug, 4.5)]);
        let notices: Vec<_> = state
            .not_offered
            .iter()
            .map(|n| (&n.slug, n.discontinued))
            .collect();
        assert_eq!(notices, [(slug, true)]);
    }

    #[test]
    fn exit_join_bound_returns_promptly_for_stuck_thread() {
        let fast = std::thread::spawn(|| {});
        assert!(join_with_timeout(fast, std::time::Duration::from_secs(1)));

        let slow = std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_secs(5)));
        let start = std::time::Instant::now();
        assert!(!join_with_timeout(
            slow,
            std::time::Duration::from_millis(80)
        ));
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }
}
