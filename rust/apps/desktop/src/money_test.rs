//! The end of the app while a command or the save dialog is open.

use super::*;
use crate::gui::secrets_test::{in_language, lead_with};
use cashpilot_desktop_backup::importers::ImportFile;
use std::time::Duration;

const A_MOMENT: Duration = Duration::from_millis(200);
const CLOSING: &str = "CashPilotClub Desktop is closing, so this was not done";

fn import() -> ImportApplyRequest {
    let login = "HONEYGAIN_EMAIL=me@example.test\nHONEYGAIN_PASSWORD=invented\n";
    ImportApplyRequest {
        source: "money4band".to_owned(),
        files: vec![ImportFile {
            name: ".env".to_owned(),
            content: login.to_owned(),
        }],
        slugs: vec!["honeygain".to_owned()],
        ..ImportApplyRequest::default()
    }
}

/// The import waits for another save here, and the user quits. The store closes after it.
#[test]
fn closing_waits_for_an_import_and_refuses_the_next_change() {
    let _language = in_language("en");
    let dir = tempfile::tempdir().unwrap();
    let money = lead_with(dir.path(), Default::default());
    let app = Arc::clone(money.earnings.app());
    let (begun, has_begun) = std::sync::mpsc::channel();
    let apply = move |e: &EarningsApp, live: &Live| {
        begun.send(()).unwrap();
        importers::apply_import(&**e.app(), live, &import()).map_err(|(_, why)| why)
    };
    let (imported, ended) = std::thread::scope(|scope| {
        let other = app.lock_explicit_credential_saves().unwrap();
        let import = scope.spawn(|| block_on(change(&money, apply)));
        let begins = has_begun.recv_timeout(Duration::from_secs(20));
        let end = scope.spawn(|| app.shutdown());
        // From here on nothing new begins, so the shutdown waits for what runs.
        let limit = std::time::Instant::now() + Duration::from_secs(5);
        while app.running().begin().is_ok() && std::time::Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(5));
        }
        let closes = app.running().begin().is_err();
        std::thread::sleep(A_MOMENT);
        let too_early = import.is_finished() || end.is_finished();
        drop(other);
        // Not before the lock is free: a panic here would wait for the import for ever.
        assert!(
            begins.is_ok() && closes,
            "the import or the shutdown did not begin"
        );
        assert!(!too_early, "the store closed under the import");
        (import.join().unwrap(), end.join().unwrap())
    });
    assert_eq!(imported.unwrap().saved.len(), 1);
    ended.unwrap();

    let next = change(&money, |_, _| -> Result<(), String> { panic!("it ran") });
    assert_eq!(block_on(next), Err(CLOSING.to_owned()));
}

/// Nobody answers the dialog, and the user quits. A dialog that is gone gives no file either.
#[test]
fn closing_ends_the_wait_for_the_dialog() {
    let dir = tempfile::tempdir().unwrap();
    let money = lead_with(dir.path(), Default::default());
    let app = Arc::clone(money.earnings.app());
    let file = PathBuf::from("income.csv");
    let answered = until_closing(&app, std::future::ready(Some(file.clone())));
    assert_eq!(answered, Some(file));
    assert_eq!(until_closing(&app, std::future::ready(None)), None);
    let (done, is_done) = std::sync::mpsc::channel();
    let waits = Arc::clone(&app);
    // Not a scoped thread: a wait that never ends must fail here, not hang.
    std::thread::spawn(move || done.send(until_closing(&waits, std::future::pending())));
    assert!(is_done.recv_timeout(A_MOMENT).is_err(), "nobody answered");
    app.cancel();
    assert_eq!(is_done.recv_timeout(Duration::from_secs(20)), Ok(None));
}

/// A filter with two endings shows files of both.
#[test]
fn a_filter_can_have_two_patterns() {
    let filter = |pattern: &str| FileFilter {
        display_name: String::new(),
        pattern: pattern.to_owned(),
    };
    assert_eq!(patterns(&filter("*.yml;*.yaml")), ["*.yml", "*.yaml"]);
    assert_eq!(patterns(&filter("*.csv")), ["*.csv"]);
}

/// Needs a display: `xvfb-run -a cargo test ... -- --ignored`, as CI runs it.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs a display"]
fn the_save_dialog_answers_once_and_ends_with_its_window() {
    use gtk::ResponseType;
    use gtk::glib::translate::IntoGlib;
    use gtk::prelude::*;

    gtk::init().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let asked = SaveDialog {
        title: "Save".to_owned(),
        default_filename: "income.csv".to_owned(),
        can_create_directories: true,
        filters: vec![FileFilter {
            display_name: "CSV".to_owned(),
            pattern: "*.csv".to_owned(),
        }],
    };
    let events = || {
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < end {
            while gtk::events_pending() {
                gtk::main_iteration();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let open = |parent: &gtk::Window| {
        let (answer, chosen) = channel(1);
        let dialog = dialog::open(parent, &asked, answer);
        assert!(dialog.does_overwrite_confirmation());
        assert_eq!(dialog.current_name().as_deref(), Some("income.csv"));
        assert_eq!(dialog.transient_for().as_ref(), Some(parent));
        dialog.set_current_folder(folder.path());
        dialog.show();
        events();
        (dialog, chosen)
    };
    let answers = |dialog: &gtk::FileChooserNative, response: ResponseType| {
        dialog.emit_by_name::<()>("response", &[&response.into_glib()]);
    };

    let parent = gtk::Window::new(gtk::WindowType::Toplevel);
    parent.show();
    let before = destroy_handlers(&parent);
    let (dialog, mut chosen) = open(&parent);
    answers(&dialog, ResponseType::Accept);
    let file = folder.path().join("income.csv");
    assert_eq!(block_on(chosen.recv()), Some(Some(file)));
    answers(&dialog, ResponseType::Accept);
    assert_eq!(block_on(chosen.recv()), None, "it answered twice");
    drop(dialog);

    let (dialog, mut chosen) = open(&parent);
    answers(&dialog, ResponseType::Cancel);
    assert_eq!(block_on(chosen.recv()), Some(None));

    // GTK has handlers of its own for as long as there is a dialog.
    drop(dialog);
    for response in [ResponseType::Accept, ResponseType::Cancel] {
        let (dialog, mut chosen) = open(&parent);
        assert!(destroy_handlers(&parent) > before);
        answers(&dialog, response);
        assert!(block_on(chosen.recv()).is_some());
    }
    assert_eq!(destroy_handlers(&parent), before, "an export left one");

    let (dialog, mut chosen) = open(&parent);
    // SAFETY: nothing here uses the window after it.
    unsafe { parent.destroy() };
    assert_eq!(block_on(chosen.recv()), None);
    assert!(!dialog.is_visible());
}

/// How many handlers wait for the end of this window. GLib only finds one at a time, so each
/// is blocked until all are counted.
#[cfg(target_os = "linux")]
fn destroy_handlers(window: &gtk::Window) -> usize {
    use gtk::glib::gobject_ffi::*;
    use gtk::glib::translate::IntoGlib;
    use gtk::prelude::*;
    use std::ptr::null_mut;

    let object = window.as_ptr().cast::<GObject>();
    let mask = G_SIGNAL_MATCH_ID | G_SIGNAL_MATCH_UNBLOCKED;
    let mut found = Vec::new();
    // SAFETY: `window` lives through this call, and every ID comes from GLib for this window.
    unsafe {
        let signal = g_signal_lookup(c"destroy".as_ptr(), window.type_().into_glib());
        assert_ne!(signal, 0);
        loop {
            let none = null_mut();
            let id = g_signal_handler_find(object, mask, signal, 0, null_mut(), none, none);
            if id == 0 {
                break;
            }
            g_signal_handler_block(object, id);
            found.push(id);
        }
        for id in &found {
            g_signal_handler_unblock(object, *id);
        }
    }
    found.len()
}
