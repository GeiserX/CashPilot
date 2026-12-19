use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use tauri::{
    AppHandle, Emitter, Manager, State, WebviewWindowBuilder, Wry,
    image::Image,
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    webview::NewWindowResponse,
};

use crate::{accounts::Accounts, cli, dashboard, tray};

const TITLE: &str = "CashPilotClub Desktop";
const WINDOW: &str = "main";
const INSTANCE_ID: &str = "com.cashpilot.desktop.window";

#[tauri::command]
async fn demo_accounts(
    action: Option<cashpilot_account_ui::Response>,
    accounts: State<'_, Accounts>,
) -> Result<cashpilot_account_ui::ReviewResult, &'static str> {
    accounts.dispatch(action).await
}

#[tauri::command]
async fn demo_dashboard() -> Result<cashpilot_dashboard::Dashboard, &'static str> {
    dashboard::load(false).await
}

#[tauri::command]
async fn refresh_dashboard() -> Result<cashpilot_dashboard::Dashboard, &'static str> {
    dashboard::load(true).await
}

#[tauri::command]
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

#[tauri::command]
fn set_tray_locale(locale: String, items: State<'_, TrayItems>) -> Result<(), &'static str> {
    let (show, quit) = tray::labels(&locale).ok_or("unsupported-locale")?;
    items.show.set_text(show).map_err(|_| "tray-unavailable")?;
    items.quit.set_text(quit).map_err(|_| "tray-unavailable")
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
            detail: "Checking CashPilot Desktop upgrade state...".to_owned(),
        }
    }
}

struct TakeoverStateStore(Mutex<TakeoverUiStatus>);

#[tauri::command]
fn takeover_status(store: State<'_, TakeoverStateStore>) -> TakeoverUiStatus {
    store.0.lock().map(|g| g.clone()).unwrap_or_default()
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

pub fn run(launch: cli::Launch) -> tauri::Result<()> {
    let cli_data_dir = launch.data_dir.clone();
    let active_dir =
        cashpilot_desktop_runtime::paths::resolve_app_dir_and_override(cli_data_dir.as_deref())
            .ok()
            .map(|(dir, _)| dir);
    tauri::Builder::default()
        .manage(AtomicBool::new(launch.resume_setup))
        .manage(Accounts::default())
        .manage(TakeoverStateStore(Mutex::new(TakeoverUiStatus::default())))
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
                                let _ = app.emit_to(WINDOW, "setup:resume", ());
                            }
                        }
                        SecondLaunch::Conflict { requested } => eprintln!(
                            "CashPilotClub Desktop: a second launch asked for data folder {}, but this window serves {}. Quit it to open that folder.",
                            requested.display(),
                            active_dir
                                .as_deref()
                                .map_or_else(|| "another folder".into(), |d| d.display().to_string())
                        ),
                    }
                    show_window(app);
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            demo_accounts,
            demo_dashboard,
            refresh_dashboard,
            desktop_locale,
            desktop_info,
            take_setup_resume,
            set_tray_locale,
            takeover_status
        ])
        .setup(move |app| {
            install_tray(app.handle())?;
            let config = &app.config().app.windows[0];
            WebviewWindowBuilder::from_config(app, config)?
                .prevent_overflow()
                .on_navigation(is_local_navigation)
                .on_new_window(|_, _| NewWindowResponse::Deny)
                .on_download(|_, _| false)
                .build()?;

            // C1B-SPEC + Finding 14: run takeover::run AFTER the single-instance check,
            // OFF the main UI thread so the window stays responsive while waiting up to 120s,
            // emitting progress and final result (including refused / lock_timeout).
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let progress = TakeoverUiStatus {
                    state: "pending".to_owned(),
                    reason: "in_progress".to_owned(),
                    detail: "Checking and migrating CashPilot Desktop data...".to_owned(),
                };
                if let Ok(mut guard) = handle.state::<TakeoverStateStore>().0.lock() {
                    *guard = progress.clone();
                }
                let _ = handle.emit_to(WINDOW, "takeover:progress", &progress);

                let final_status = run_window_takeover(cli_data_dir.as_deref());
                if final_status.state != "done" {
                    eprintln!(
                        "CashPilotClub Desktop takeover {}: {} ({})",
                        final_status.state, final_status.reason, final_status.detail
                    );
                }
                if let Ok(mut guard) = handle.state::<TakeoverStateStore>().0.lock() {
                    *guard = final_status.clone();
                }
                let _ = handle.emit_to(WINDOW, "takeover:result", &final_status);
            });
            Ok(())
        })
        .run(tauri::generate_context!())
}

fn run_window_takeover(data_dir: Option<&std::path::Path>) -> TakeoverUiStatus {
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
            return TakeoverUiStatus {
                state: "refused".to_owned(),
                reason: "invalid_data_dir".to_owned(),
                detail: err,
            };
        }
    };
    let env = match cashpilot_desktop_runtime::config::current_env_map_for_cli(data_dir) {
        Ok(env) => env,
        Err(err) => {
            return TakeoverUiStatus {
                state: "refused".to_owned(),
                reason: "invalid_environment".to_owned(),
                detail: err,
            };
        }
    };
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let procs = OsProcessTable::new();
    let own_start_time_ms = match procs.current_start_time_ms() {
        Ok(ms) => ms,
        Err(err) => {
            return TakeoverUiStatus {
                state: "refused".to_owned(),
                reason: "old_helper_alive".to_owned(),
                detail: err,
            };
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
    match takeover::run(&ctx) {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn initial_read_and_refresh_replay_the_same_offline_fixtures() {
        let snapshot = tauri::async_runtime::block_on(demo_dashboard()).unwrap();
        assert!(!snapshot.services.is_empty());
        assert_eq!(
            tauri::async_runtime::block_on(refresh_dashboard()),
            Ok(snapshot.clone())
        );
        assert_eq!(
            tauri::async_runtime::block_on(demo_dashboard()),
            Ok(snapshot)
        );
    }
}
