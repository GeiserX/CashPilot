//! B19j window wiring: the background helper bindings (L20–L22), keeping the helper
//! on the copy that was opened (L23) and the daily release check with its note
//! (L24–L25). The rules live in `cashpilot-desktop-shell`; this module only hands
//! them the window's data folder, version and events.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use cashpilot_desktop_runtime::helper::OsHelperManager;
use cashpilot_desktop_shell::{helper, release};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::gui::DesktopAppState;

/// The folder the started window serves, and the custom one it was given (if any).
#[derive(Default)]
pub struct ShellState {
    dirs: OnceLock<(PathBuf, Option<PathBuf>)>,
}

impl ShellState {
    fn dirs(&self) -> Result<&(PathBuf, Option<PathBuf>), String> {
        self.dirs
            .get()
            .ok_or_else(|| cashpilot_desktop_app::ERR_STILL_STARTING.to_owned())
    }

    /// `GetAppState.releaseNotice` (Go `releaseNotice(a.cfg.Config())`).
    pub fn release_notice(&self) -> Option<serde_json::Value> {
        let (dir, _) = self.dirs().ok()?;
        let notice = release::release_notice_at(dir, crate::app_version())?;
        serde_json::to_value(notice).ok()
    }
}

/// Run blocking service-manager work off the async runtime.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| format!("background helper task failed: {e}"))?
}

/// L20 `InstallBackgroundHelper`.
#[tauri::command]
pub async fn install_background_helper(
    app: State<'_, DesktopAppState>,
    shell: State<'_, ShellState>,
) -> Result<(), String> {
    app.0.ready()?;
    let (dir, custom) = shell.dirs()?.clone();
    blocking(move || {
        let exe = std::env::current_exe()
            .map_err(|e| format!("resolve executable path: {e}"))?
            .display()
            .to_string();
        helper::install_background_helper(&OsHelperManager::new(&dir), &exe, custom.as_deref())
    })
    .await
}

/// L21 `RemoveBackgroundHelper`.
#[tauri::command]
pub async fn remove_background_helper(
    app: State<'_, DesktopAppState>,
    shell: State<'_, ShellState>,
) -> Result<(), String> {
    app.0.ready()?;
    let (dir, _) = shell.dirs()?.clone();
    blocking(move || helper::remove_background_helper(&OsHelperManager::new(&dir))).await
}

/// L22 `BackgroundHelperStatus`.
#[tauri::command]
pub async fn background_helper_status(
    app: State<'_, DesktopAppState>,
    shell: State<'_, ShellState>,
) -> Result<helper::BackgroundHelperStatus, String> {
    app.0.ready()?;
    let (dir, _) = shell.dirs()?.clone();
    blocking(move || helper::background_helper_status(&OsHelperManager::new(&dir))).await
}

/// L25 `DismissReleaseNotice`.
#[tauri::command]
pub async fn dismiss_release_notice(
    version: String,
    app: State<'_, DesktopAppState>,
    shell: State<'_, ShellState>,
) -> Result<(), String> {
    app.0.ready()?;
    let (dir, _) = shell.dirs()?.clone();
    blocking(move || release::dismiss_release_notice(&dir, &version)).await
}

/// Once the window's startup succeeded: remember its folder, move an older helper to
/// this copy (Go `DomReady` → `keepHelperOnThisCopy`), and start the release check
/// (Go `startReleaseCheck`; only the window asks, never the helper).
pub fn after_startup(handle: &AppHandle, cli_data_dir: Option<&std::path::Path>) {
    let Ok((dir, custom)) =
        cashpilot_desktop_runtime::paths::resolve_app_dir_and_override(cli_data_dir)
    else {
        return;
    };
    let Some(shell) = handle.try_state::<ShellState>() else {
        return;
    };
    if shell.dirs.set((dir.clone(), custom.clone())).is_err() {
        return;
    }

    let follow_dir = dir.clone();
    std::thread::spawn(move || {
        let manager = OsHelperManager::new(&follow_dir);
        if let Some(line) = helper::keep_helper_on_this_copy(
            &manager,
            &follow_dir,
            custom.as_deref(),
            crate::app_version(),
        ) {
            eprintln!("{line}");
        }
    });

    let fetcher = match release::GithubFetcher::new(release::LATEST_URL) {
        Ok(f) => f,
        Err(err) => {
            eprintln!("release check: {err}");
            return;
        }
    };
    let cancel = handle
        .try_state::<DesktopAppState>()
        .map(|s| s.0.cancellation_token());
    let events = handle.clone();
    let checker = Arc::new(release::ReleaseChecker::new(dir));
    std::thread::spawn(move || {
        let announce = move || {
            let _ = events.emit_to("main", release::EVENT_RELEASE_CHANGED, ());
        };
        loop {
            if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                return;
            }
            // Quitting stops the request in flight too (Go `app_release_check.go:91`).
            let cancelled = async {
                match &cancel {
                    Some(c) => c.cancelled().await,
                    None => std::future::pending().await,
                }
            };
            tauri::async_runtime::block_on(checker.run_now_until(&fetcher, &announce, cancelled));
            // Sleep one tick in short steps so quitting never waits on it.
            let mut left = release::CHECK_TICK;
            while !left.is_zero() {
                if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                    return;
                }
                let step = left.min(Duration::from_secs(1));
                std::thread::sleep(step);
                left -= step;
            }
        }
    });
}
