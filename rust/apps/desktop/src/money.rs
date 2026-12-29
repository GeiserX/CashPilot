//! The commands for logins, balances, payouts, the import and the export of the income.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use cashpilot_desktop_app::{DesktopApp, EarningsRecord};
use cashpilot_desktop_backup::host::{Dialogs, FileFilter, OpenDialog, SaveDialog};
use cashpilot_desktop_backup::importers::{
    self, ImportApplyRequest, ImportPreview, ImportRequest, ImportResult,
};
use cashpilot_desktop_backup::income;
use cashpilot_desktop_backup::live::Live;
use cashpilot_desktop_earnings::{
    CheckResult, CredentialView, EarningsApp, EarningsSummary, LiveEarningsCatalog, Payout,
    RemindersView,
};
use tauri::async_runtime::{block_on, channel};
use tauri::{State, WebviewWindow};

type Values = BTreeMap<String, String>;

pub struct Money {
    pub earnings: Arc<EarningsApp>,
    pub live: Arc<Live>,
}

impl Money {
    pub fn new(earnings: Arc<EarningsApp>, catalog: Arc<LiveEarningsCatalog>) -> Self {
        let live = Arc::new(Live::new(Arc::clone(&earnings), catalog));
        Self { earnings, live }
    }
}

/// The store and the locks are on the disk, so nothing of them runs on an async worker.
async fn off_worker<T: Send + 'static>(
    money: &Money,
    work: impl FnOnce(&EarningsApp, &Live) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (earnings, live) = (Arc::clone(&money.earnings), Arc::clone(&money.live));
    tauri::async_runtime::spawn_blocking(move || work(&earnings, &live))
        .await
        .map_err(|e| e.to_string())?
}

/// The same for a command that changes something: see [`counted`]. `tests/shell.rs` lists for every
/// command here which of the two it takes.
async fn change<T: Send + 'static>(
    money: &Money,
    work: impl FnOnce(&EarningsApp, &Live) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (earnings, live) = (Arc::clone(&money.earnings), Arc::clone(&money.live));
    counted(money.earnings.app(), move || work(&earnings, &live)).await
}

/// Change something, off the async worker. Closing the app waits for it, and an app that closes does
/// not begin it: the user reads that it was not done. It counts from here, before any lock.
pub async fn counted<T: Send + 'static>(
    app: &DesktopApp,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let step = app.running().begin()?;
    tauri::async_runtime::spawn_blocking(move || {
        let _step = step;
        work()
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_credentials(
    money: State<'_, Money>,
    slug: String,
) -> Result<CredentialView, String> {
    // Never `DesktopApp::get_credentials`: that one answers with the secrets.
    off_worker(&money, move |e, _| e.get_credentials(&slug)).await
}

#[tauri::command]
pub async fn save_credentials(
    money: State<'_, Money>,
    slug: String,
    values: Values,
) -> Result<(), String> {
    change(&money, move |e, _| e.save_credentials(&slug, &values)).await
}

#[tauri::command]
pub async fn test_service_credentials(
    money: State<'_, Money>,
    slug: String,
    values: Values,
) -> Result<CheckResult, String> {
    money
        .earnings
        .test_service_credentials(&slug, &values)
        .await
}

#[tauri::command]
pub async fn get_earnings_summary(money: State<'_, Money>) -> Result<EarningsSummary, String> {
    off_worker(&money, |e, _| e.get_earnings_summary()).await
}

#[tauri::command]
pub async fn list_payouts(money: State<'_, Money>, slug: String) -> Result<Vec<Payout>, String> {
    off_worker(&money, move |e, _| e.list_payouts(&slug)).await
}

#[tauri::command]
pub async fn record_payout(
    money: State<'_, Money>,
    slug: String,
    amount: f64,
    currency: String,
    method: String,
    date: String,
) -> Result<Payout, String> {
    change(&money, move |e, _| {
        e.record_payout(&slug, amount, &currency, &method, &date)
    })
    .await
}

#[tauri::command]
pub async fn remove_payout(money: State<'_, Money>, id: i64) -> Result<(), String> {
    change(&money, move |e, _| e.remove_payout(id)).await
}

#[tauri::command]
pub async fn reminder_action(
    money: State<'_, Money>,
    slug: String,
    rule: String,
    action: String,
    occurrence: String,
    days: i64,
) -> Result<RemindersView, String> {
    change(&money, move |e, _| {
        e.reminder_action(&slug, &rule, &action, &occurrence, days)
    })
    .await
}

#[tauri::command]
pub async fn preview_import(
    money: State<'_, Money>,
    req: ImportRequest,
) -> Result<ImportPreview, String> {
    off_worker(&money, move |e, live| {
        importers::preview_import(&**e.app(), live, &req)
    })
    .await
}

#[tauri::command]
pub async fn apply_import(
    money: State<'_, Money>,
    req: ImportApplyRequest,
) -> Result<ImportResult, String> {
    change(&money, move |e, live| {
        importers::apply_import(&**e.app(), live, &req).map_err(|(_, why)| why)
    })
    .await
}

/// Read one balance now.
#[tauri::command]
pub async fn collect_service(
    money: State<'_, Money>,
    slug: String,
) -> Result<EarningsRecord, String> {
    off_worker(&money, move |e, _| {
        tauri::async_runtime::block_on(e.collect_service(&slug))
    })
    .await
}

/// The path of the file, or "" when the user closed the dialog.
#[tauri::command]
pub async fn export_income_csv(
    window: WebviewWindow,
    money: State<'_, Money>,
    start: String,
    end: String,
    currency: String,
) -> Result<String, String> {
    off_worker(&money, move |e, live| {
        income::export_income_csv(
            &**e.app(),
            live,
            &Native(window, Arc::clone(e.app())),
            &start,
            &end,
            &currency,
        )
        .map_err(|why| why.message)
    })
    .await
}

/// The dialogs of the system. Only Rust opens them: the page has no command for it, and it never
/// names a path.
pub struct Native(pub WebviewWindow, pub Arc<DesktopApp>);

impl Dialogs for Native {
    /// It waits for the user, so never on the UI thread, which has to draw the dialog.
    fn save(&self, asked: &SaveDialog) -> Result<String, String> {
        let chosen = dialog::save(&self.0, asked)?;
        let Some(path) = until_closing(&self.1, chosen) else {
            return Ok(String::new());
        };
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("{} is not a name in Unicode", path.display()))
    }

    fn open(&self, _: &OpenDialog) -> Result<String, String> {
        Err("nothing here opens a file".to_owned())
    }
}

/// The file that the user chose. Closing the app is a cancel, as is a dialog that is gone.
fn until_closing(
    app: &DesktopApp,
    chosen: impl Future<Output = Option<PathBuf>>,
) -> Option<PathBuf> {
    block_on(app.cancellation_token().run_until_cancelled(chosen)).flatten()
}

/// `*.yml;*.yaml` is two patterns.
fn patterns(filter: &FileFilter) -> Vec<&str> {
    filter.pattern.split(';').map(str::trim).collect()
}

#[cfg(not(target_os = "linux"))]
mod dialog {
    use super::*;

    pub fn save(
        window: &WebviewWindow,
        asked: &SaveDialog,
    ) -> Result<impl Future<Output = Option<PathBuf>> + use<>, String> {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_parent(window)
            .set_title(&asked.title)
            .set_file_name(&asked.default_filename)
            .set_can_create_directories(asked.can_create_directories);
        for filter in &asked.filters {
            let mut endings = patterns(filter);
            for ending in &mut endings {
                *ending = ending.trim_start_matches("*.");
            }
            dialog = dialog.add_filter(&filter.display_name, &endings);
        }
        let (opened, mut open) = channel(1);
        window
            .run_on_main_thread(move || {
                let _ = opened.try_send(dialog.save_file());
            })
            .map_err(|e| e.to_string())?;
        Ok(async move { Some(open.recv().await?.await?.path().to_owned()) })
    }
}

/// `rfd` would run GTK on a thread of its own, and Tauri runs it on the main thread already. GTK
/// is for one thread only.
#[cfg(target_os = "linux")]
mod dialog {
    use super::*;
    use gtk::prelude::*;
    use gtk::{FileChooserAction, FileChooserNative, ResponseType, Window};
    use std::cell::Cell;
    use std::rc::Rc;
    use tauri::async_runtime::Sender;

    pub fn save(
        window: &WebviewWindow,
        asked: &SaveDialog,
    ) -> Result<impl Future<Output = Option<PathBuf>> + use<>, String> {
        let (answer, mut chosen) = channel(1);
        let (parent, asked) = (window.clone(), asked.clone());
        window
            .run_on_main_thread(move || {
                if let Ok(parent) = parent.gtk_window() {
                    open(parent.upcast_ref(), &asked, answer).show();
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(async move { chosen.recv().await? })
    }

    /// On the main thread. The answer comes with the signal of the dialog, without a loop here.
    /// The sender is dropped with the dialog or with the window.
    pub fn open(
        parent: &Window,
        asked: &SaveDialog,
        answer: Sender<Option<PathBuf>>,
    ) -> FileChooserNative {
        let action = FileChooserAction::Save;
        let dialog = FileChooserNative::new(Some(&asked.title), Some(parent), action, None, None);
        dialog.set_modal(true);
        dialog.set_current_name(&asked.default_filename);
        dialog.set_create_folders(asked.can_create_directories);
        dialog.set_do_overwrite_confirmation(true);
        for asked in &asked.filters {
            let filter = gtk::FileFilter::new();
            filter.set_name(Some(&asked.display_name));
            for pattern in patterns(asked) {
                filter.add_pattern(pattern);
            }
            dialog.add_filter(filter);
        }
        // GTK does not keep a native dialog, so this does until there is an answer.
        let kept = Rc::new(Cell::new(Some((dialog.clone(), answer))));
        let gone = Rc::clone(&kept);
        let ends = Cell::new(Some(parent.connect_destroy(move |_| {
            if let Some((dialog, _)) = gone.take() {
                dialog.hide();
            }
        })));
        let parent = parent.downgrade();
        dialog.connect_response(move |dialog, response| {
            // Nothing is kept when the window ended first, and its handler ended with it.
            if let Some((_, answer)) = kept.take() {
                if let (Some(parent), Some(ends)) = (parent.upgrade(), ends.take()) {
                    parent.disconnect(ends);
                }
                let file = (response == ResponseType::Accept).then(|| dialog.filename());
                let _ = answer.try_send(file.flatten());
            }
        });
        dialog
    }
}

#[cfg(test)]
#[path = "money_test.rs"]
mod tests;
