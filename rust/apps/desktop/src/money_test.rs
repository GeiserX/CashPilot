//! The end of the app while a command or the save dialog is open.

use super::*;
use crate::gui::secrets_test::lead_with;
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
    let dir = tempfile::tempdir().unwrap();
    let money = lead_with(dir.path(), Default::default());
    let app = Arc::clone(money.earnings.app());
    let apply = |e: &EarningsApp, live: &Live| {
        importers::apply_import(&**e.app(), live, &import()).map_err(|(_, why)| why)
    };
    let (imported, ended) = std::thread::scope(|scope| {
        let other = app.lock_explicit_credential_saves().unwrap();
        let import = scope.spawn(|| block_on(change(&money, apply)));
        std::thread::sleep(A_MOMENT);
        assert!(!import.is_finished());
        let end = scope.spawn(|| app.shutdown());
        std::thread::sleep(A_MOMENT);
        let too_early = end.is_finished();
        drop(other);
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

/// Needs a display: `xvfb-run -a cargo test ... -- --ignored`, as CI runs it.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs a display"]
fn the_save_dialog_answers_once_and_ends_with_its_window() {
    use cashpilot_desktop_backup::host::FileFilter;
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
    let (dialog, mut chosen) = open(&parent);
    answers(&dialog, ResponseType::Accept);
    let file = folder.path().join("income.csv");
    assert_eq!(block_on(chosen.recv()), Some(Some(file)));
    answers(&dialog, ResponseType::Accept);
    assert_eq!(block_on(chosen.recv()), None, "it answered twice");

    let (dialog, mut chosen) = open(&parent);
    answers(&dialog, ResponseType::Cancel);
    assert_eq!(block_on(chosen.recv()), Some(None));

    let (dialog, mut chosen) = open(&parent);
    // SAFETY: nothing here uses the window after it.
    unsafe { parent.destroy() };
    assert_eq!(block_on(chosen.recv()), None);
    assert!(!dialog.is_visible());
}
