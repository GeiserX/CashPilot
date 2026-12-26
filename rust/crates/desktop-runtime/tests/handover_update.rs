//! From the first look at the data to the finished update: what decides, what is checked
//! before anything stops, and what a kill or a changing input leaves.

mod support;

use cashpilot_backup::{MigrateLock, copy_database, restore_backup, same_database_copy};
use cashpilot_desktop_runtime::client_id::ClientIdentity;
use cashpilot_desktop_runtime::crypto::MasterKey;
use cashpilot_desktop_runtime::fault::set_hook;
use cashpilot_desktop_runtime::handover::Stop;
use cashpilot_desktop_runtime::handover::preflight::{self, Preflight};
use cashpilot_desktop_runtime::handover::start::{DataState, data_state};
use cashpilot_desktop_runtime::handover::update::{NotUpdated, Update, Updated, copy_and_update};
use cashpilot_desktop_runtime::handover::work::needed_bytes;
use cashpilot_desktop_runtime::lock_wait::LockDeadline;
use cashpilot_desktop_runtime::takeover::SystemClock;
use cashpilot_store_desktop::Store;
use rusqlite::Connection;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};
use support::*;

type Env = BTreeMap<String, String>;

fn plenty(_: &Path) -> Result<u64, String> {
    Ok(u64::MAX)
}

fn update_as(
    app: &Path,
    keychain: &TestKeychain,
    env: &Env,
    recorded_id: Option<&str>,
    free: &dyn Fn(&Path) -> Result<u64, String>,
) -> Result<Updated, Box<NotUpdated>> {
    let clock = SystemClock;
    let deadline = LockDeadline::new(&clock, Duration::from_secs(5), Duration::from_millis(5));
    let lock = MigrateLock::try_acquire(app).unwrap();
    copy_and_update(&Update {
        app_dir: app,
        env,
        lock: &lock,
        keychain,
        deadline: &deadline,
        free,
        legacy_hostname: "old-host".to_owned(),
        recorded_id: recorded_id.map(str::to_owned),
        source_version: Some("2.3.0".to_owned()),
        time: "2026-12-23T10:11:12Z".to_owned(),
        before_change: &|| Ok(()),
    })
}

fn update(app: &Path) -> Result<Updated, Box<NotUpdated>> {
    update_as(app, &TestKeychain::default(), &Env::new(), None, &plenty)
}

fn state(app: &Path) -> Result<DataState, Stop> {
    data_state(app, &Env::new(), None)
}

fn check(app: &Path, keychain: &TestKeychain, read_only: bool) -> Result<(), Stop> {
    preflight::check(&Preflight {
        app_dir: app,
        keychain: Some(keychain),
        free: &plenty,
        read_only,
    })
}

/// Do `act` at the first point that starts with `at`.
fn at_point(at: &'static str, act: impl FnMut() + 'static) {
    let mut act = Some(act);
    set_hook(Some(Box::new(move |point| {
        if point.starts_with(at)
            && let Some(mut act) = act.take()
        {
            act();
        }
        Ok(())
    })));
}

fn data(app: &Path) -> BTreeMap<String, Vec<u8>> {
    picture(app, &|rel| {
        [
            "backups",
            ".takeover.run",
            ".migrate.lock",
            "config.json.lock",
        ]
        .contains(&rel)
    })
}

fn copy_count(app: &Path) -> usize {
    fs::read_dir(app.join("backups")).map_or(0, Iterator::count)
}

fn assert_finished(app: &Path, wanted: &[&str], context: &str) {
    assert_eq!(state(app), Ok(DataState::Current), "{context}");
    let db = app.join(DATABASE);
    Store::open_current_accounts(db.parent().unwrap())
        .unwrap()
        .close()
        .unwrap();
    assert_eq!(earnings(&db), wanted, "{context}");
    let work: Vec<_> = fs::read_dir(app.join(".takeover.run")).unwrap().collect();
    assert!(work.is_empty(), "{context}: {work:?}");
}

#[test]
fn an_update_copies_first_and_then_leaves_a_current_folder() {
    let tmp = old_folder();
    let app = tmp.path();
    let before = data(app);
    assert!(matches!(state(app), Ok(DataState::NeedsUpdate(_))));
    let env = Env::from([("CASHPILOT_PIDS_LIMIT".to_owned(), "77".to_owned())]);
    let keychain = TestKeychain::default();
    let done = update_as(app, &keychain, &env, None, &plenty).unwrap();
    assert_finished(app, &["first"], "");
    assert_eq!(
        data_state(app, &env, Some(&done.identity.id)),
        Ok(DataState::Current)
    );
    let config = fs::read_to_string(app.join("config.json")).unwrap();
    assert!(
        config.contains("77") && !config.contains("\"timezone\""),
        "{config}"
    );
    assert_eq!(done.identity.legacy_hostname.as_deref(), Some("old-host"));
    assert!(
        keychain.writes.lock().unwrap().is_empty(),
        "a key was created"
    );
    // The copy holds the folder from before.
    for name in [
        "config.json",
        "pairing.json",
        ".credential-1",
        "native/state.json",
    ] {
        assert_eq!(
            fs::read(done.copy.path.join(name)).unwrap(),
            before[name],
            "{name}"
        );
    }
    assert!(!done.copy.path.join("data/.client_id").exists());
    assert_eq!(earnings(&done.copy.path.join(DATABASE)), ["first"]);
}

#[test]
fn the_data_says_whether_a_takeover_is_needed() {
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(state(empty.path()), Ok(DataState::Fresh));
    let env = Env::from([("CASHPILOT_PIDS_LIMIT".to_owned(), "77".to_owned())]);
    // A setting from the environment changes no old data when there is none.
    assert_eq!(data_state(empty.path(), &env, None), Ok(DataState::Fresh));

    let why = |app: &Path, env: &Env, id: Option<&str>| match data_state(app, env, id) {
        Ok(DataState::NeedsUpdate(why)) => why.join("; "),
        other => panic!("{other:?}"),
    };
    // Each of these alone is enough to show that an earlier version worked here.
    for only in ["native/state.json", "helper-version", "config.json"] {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(only);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "{}").unwrap();
        assert!(
            why(tmp.path(), &Env::new(), None).contains("no identity"),
            "{only}"
        );
    }
    let tmp = old_folder();
    let app = tmp.path();
    let all = why(app, &Env::new(), None);
    for part in ["config.json", "database", "identity"] {
        assert!(all.contains(part), "{part}: {all}");
    }
    let id = update(app).unwrap().identity.id;
    let before = data(app);
    assert_eq!(
        data_state(app, &Env::new(), Some(&id)),
        Ok(DataState::Current)
    );

    // One reason at a time.
    assert!(why(app, &env, Some(&id)).contains("environment"));
    assert!(why(app, &Env::new(), Some("another")).contains("not the recorded one"));
    let client_id = ClientIdentity::file_path(app);
    let kept = fs::read(&client_id).unwrap();
    fs::remove_file(&client_id).unwrap();
    assert!(why(app, &Env::new(), Some(&id)).contains("no identity"));
    fs::write(&client_id, kept).unwrap();
    let db = Connection::open(app.join(DATABASE)).unwrap();
    db.execute_batch("DROP TABLE removed_services").unwrap();
    db.close().unwrap();
    assert!(why(app, &Env::new(), Some(&id)).contains("database"));
    update(app).unwrap();
    assert_eq!(state(app), Ok(DataState::Current));
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        data(app).keys().collect::<Vec<_>>()
    );
}

#[test]
fn data_nobody_can_update_is_refused_with_what_to_do() {
    let broken: [(&str, &str, &str); 6] = [
        ("config.json", "{", "invalid_config"),
        ("data/.client_id", "{", "invalid_client_id"),
        ("desktop.db", "", "desktop_1x"),
        ("data/desktop.db", "", "desktop_1x"),
        (
            DATABASE,
            "this is not a database, and it is long enough to have a header, which SQLite reads as one hundred bytes of text",
            "database_incompatible",
        ),
        ("config.json", r#"{"firstRunComplete":true}"#, "desktop_1x"),
    ];
    for (name, content, reason) in broken {
        let tmp = old_folder();
        let app = tmp.path();
        fs::write(app.join(name), content).unwrap();
        let before = data(app);
        let stop = state(app).expect_err(name);
        assert_eq!(stop.reason, reason, "{name}: {}", stop.cause);
        assert!(!stop.next.is_empty());
        assert_eq!(data(app), before, "{name}");
    }
    // SQLite would drop the rows that only the WAL still holds.
    let tmp = old_folder();
    let app = tmp.path();
    fs::write(app.join(DATABASE), "").unwrap();
    fs::write(app.join(format!("{DATABASE}-wal")), "rows").unwrap();
    assert_eq!(state(app).unwrap_err().reason, "database_unreadable");
}

/// Every state a stopped or crashed old version leaves its database in.
#[test]
fn every_state_of_the_database_is_copied_and_updated_whole() {
    type Shape = (&'static str, fn(&Path) -> Option<Connection>);
    let shapes: [Shape; 6] = [
        ("closed", |_| None),
        ("a row only in the WAL, with a reader that stays", |db| {
            let reader = Connection::open(db).unwrap();
            let mode: String = reader
                .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
            reader
                .execute_batch("BEGIN; SELECT count(*) FROM earnings;")
                .unwrap();
            add_earning(db, "second");
            let wal = fs::metadata(db.with_file_name("cashpilot-desktop.db-wal")).unwrap();
            assert!(wal.len() > 0);
            Some(reader)
        }),
        ("a shm alone", |db| {
            fs::write(
                db.with_file_name("cashpilot-desktop.db-shm"),
                vec![0; 32768],
            )
            .unwrap();
            None
        }),
        ("a write cut off in the middle", |db| {
            interrupt_a_write(db);
            None
        }),
        ("empty", |db| {
            fs::write(db, "").unwrap();
            None
        }),
        ("absent", |db| {
            fs::remove_file(db).unwrap();
            None
        }),
    ];
    for (name, shape) in shapes {
        let tmp = old_folder();
        let app = tmp.path();
        let db = app.join(DATABASE);
        let held = shape(&db);
        let mut wanted = vec!["first"];
        match name {
            "a row only in the WAL, with a reader that stays" => wanted.push("second"),
            "a write cut off in the middle" => wanted.extend(["saved"; 400]),
            "empty" | "absent" => wanted.clear(),
            _ => {}
        }
        assert!(
            matches!(state(app), Ok(DataState::NeedsUpdate(_))),
            "{name}"
        );
        check(app, &TestKeychain::default(), false).expect(name);
        let done = update(app).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        drop(held);
        if name == "absent" {
            assert!(!done.copy.path.join(DATABASE).exists());
        } else if name != "empty" {
            assert_eq!(earnings(&done.copy.path.join(DATABASE)), wanted, "{name}");
        }
        assert_finished(app, &wanted, name);
        assert_eq!(copy_count(app), 1, "{name}");
    }
}

/// The pairing and its credential are two files. A save that starts after the listing must
/// not leave one half of each in the copy.
#[test]
fn a_pairing_saved_after_the_listing_is_whole_in_the_copy() {
    let tmp = old_folder();
    let app = tmp.path().to_path_buf();
    let saver = Rc::new(Cell::new(None));
    let (at, slot) = (app.clone(), Rc::clone(&saver));
    at_point("listed", move || {
        let folder = at.clone();
        let thread = std::thread::spawn(move || {
            let clock = SystemClock;
            let deadline =
                LockDeadline::new(&clock, Duration::from_secs(20), Duration::from_millis(5));
            let _lock = deadline
                .lock_path(&folder.join("config.json.lock"))
                .unwrap();
            fs::write(folder.join(".credential-2"), "for revision-2").unwrap();
            fs::write(folder.join("pairing.json"), "revision-2").unwrap();
            fs::remove_file(folder.join(".credential-1")).unwrap();
        });
        // Without the lock the save is over long before this.
        let end = Instant::now() + Duration::from_millis(500);
        while !thread.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        slot.set(Some(thread));
    });
    let done = update(&app).unwrap();
    set_hook(None);
    saver.take().expect("no save was tried").join().unwrap();

    let restored = tempfile::tempdir().unwrap();
    let name = done.copy.path.file_name().unwrap().to_str().unwrap();
    copy_tree(&done.copy.path, &restored.path().join("backups").join(name));
    restore_backup(restored.path(), name).unwrap();
    let pairing = fs::read_to_string(restored.path().join("pairing.json")).unwrap();
    let number = pairing.strip_prefix("revision-").unwrap();
    let credential = restored.path().join(format!(".credential-{number}"));
    assert_eq!(
        fs::read_to_string(credential).expect("the pairing has no credential"),
        format!("for {pairing}")
    );
    // The save itself came through after the update.
    assert_eq!(
        fs::read_to_string(app.join("pairing.json")).unwrap(),
        "revision-2"
    );
}

/// Another program puts its own database there: a sync tool, or a restored backup. Windows
/// refuses that while the update holds the database open.
fn replace_database(app: &Path) {
    let folder = tempfile::tempdir_in(app.parent().unwrap()).unwrap();
    let other = folder.path().join("cashpilot-desktop.db");
    old_database(&other);
    add_earning(&other, "restored");
    let replaced = fs::rename(&other, app.join(DATABASE));
    if cfg!(windows) {
        // ERROR_ACCESS_DENIED or ERROR_SHARING_VIOLATION
        let code = replaced.expect_err("an open database was replaced");
        assert!(matches!(code.raw_os_error(), Some(5 | 32)), "{code}");
    } else {
        replaced.unwrap();
    }
}

/// What another program changes after the copy gets into a second copy, once.
#[test]
fn an_input_that_changes_after_the_copy_is_copied_again() {
    type Change = (&'static str, &'static str, fn(&Path));
    let changes: [Change; 6] = [
        ("config.json", "published handover-", |app| {
            fs::write(app.join("config.json"), r#"{"timezone":"Europe/Paris"}"#).unwrap();
        }),
        ("data/.client_id", "published handover-", |app| {
            ClientIdentity::load_or_init(app, Some("a-host")).unwrap();
        }),
        ("a row", "published handover-", |app| {
            add_earning(&app.join(DATABASE), "late");
        }),
        ("the database is replaced", "compared", |app| {
            replace_database(app);
        }),
        ("the database appears", "published handover-", |app| {
            old_database(&app.join(DATABASE));
        }),
        ("the database appears empty", "published handover-", |app| {
            fs::write(app.join(DATABASE), "").unwrap();
        }),
    ];
    for (name, at, change) in changes {
        let tmp = old_folder();
        let app = tmp.path().to_path_buf();
        let mut wanted = vec!["first"];
        if name.contains("appears") {
            fs::remove_file(app.join(DATABASE)).unwrap();
        }
        if name.ends_with("empty") {
            wanted.clear();
        }
        if name == "a row" {
            wanted.push("late");
        }
        let refused = cfg!(windows) && name.contains("replaced");
        if name.contains("replaced") && !refused {
            wanted.push("restored");
        }
        let folder = app.clone();
        let tried = Rc::new(Cell::new(false));
        let done_trying = Rc::clone(&tried);
        at_point(at, move || {
            change(&folder);
            done_trying.set(true);
        });
        let done = update(&app).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        set_hook(None);
        assert!(tried.get(), "{name}: nothing was changed");
        assert_finished(&app, &wanted, name);
        let copies = if refused { 1 } else { 2 };
        assert_eq!(copy_count(&app), copies, "{name}");
        let copied = done.copy.path.join(DATABASE);
        if !name.ends_with("empty") {
            assert_eq!(earnings(&copied), wanted, "{name}");
        }
        if name == "config.json" {
            let config = fs::read_to_string(done.copy.path.join(name)).unwrap();
            assert!(config.contains("Paris"));
        }
    }
}

/// The database is updated and the settings are not saved yet. What another program puts there
/// now is in no copy, so it is never replaced; the next start copies and updates it.
#[test]
fn settings_that_change_after_the_comparison_are_never_replaced() {
    let tmp = old_folder();
    let app = tmp.path().to_path_buf();
    let restored = r#"{"timezone":"Asia/Tokyo"}"#;
    let config = app.join("config.json");
    let late = config.clone();
    at_point("committed ", move || fs::write(&late, restored).unwrap());
    let failed = update(&app).map(drop);
    set_hook(None);
    assert_eq!(fs::read_to_string(&config).unwrap(), restored);
    let failed = failed.unwrap_err();
    assert_eq!(failed.stop.reason, "data_changing");
    assert!(
        failed.stop.cause.contains("config.json") && failed.data_changed,
        "{}",
        failed.stop.cause
    );
    let done = update(&app).unwrap();
    assert_eq!(
        fs::read_to_string(done.copy.path.join("config.json")).unwrap(),
        restored
    );
    assert_finished(&app, &["first"], "");
}

/// The comparison passed, and a step after it fails. A program that ignores our locks wrote
/// in between, so the copy lacks something: it is not offered as the data.
#[test]
fn a_change_after_the_comparison_leaves_no_copy_of_the_data_as_it_is() {
    type Change = (&'static str, &'static str, fn(&Path));
    let settings: fn(&Path) =
        |app| fs::write(app.join("config.json"), r#"{"timezone":"Asia/Tokyo"}"#).unwrap();
    let identity: fn(&Path) = |app| {
        let other = tempfile::tempdir().unwrap();
        ClientIdentity::load_or_init(other.path(), Some("other")).unwrap();
        fs::copy(
            ClientIdentity::file_path(other.path()),
            ClientIdentity::file_path(app),
        )
        .unwrap();
    };
    let row: fn(&Path) = |app| add_earning(&app.join(DATABASE), "late");
    let nothing: fn(&Path) = |_| {};
    let changes: [Change; 12] = [
        ("commit ", "commit ", nothing),
        ("commit ", "commit ", settings),
        ("commit ", "commit ", identity),
        ("commit ", "compare again ", row),
        ("committed", "committed", nothing),
        ("committed", "committed", settings),
        ("committed", "committed", identity),
        ("rename config.json", "rename config.json", nothing),
        ("renamed config.json", "renamed config.json", nothing),
        ("renamed config.json", "renamed config.json", settings),
        ("write .client_id", "write .client_id", nothing),
        ("write .client_id", "write .client_id", settings),
    ];
    for (fails, when, change) in changes {
        let changed = change as usize != nothing as usize;
        let name = format!("{when}, changed: {changed}");
        let tmp = old_folder();
        let app = tmp.path().to_path_buf();
        set_hook(Some(Box::new(move |point| {
            if point.starts_with(when) {
                change(&app);
            }
            match point.starts_with(fails) {
                true => Err(Error::other("no")),
                false => Ok(()),
            }
        })));
        let failed = update(tmp.path()).map(drop);
        set_hook(None);
        let failed = failed.expect_err(&name);
        assert!(failed.published, "{name}");
        assert_eq!(failed.copy.is_none(), changed, "{name}: {failed:?}");
    }
}

/// Another program writes the very settings that the update was about to save. They are not
/// what the copy holds, and nothing of the update was saved.
#[test]
fn settings_that_somebody_else_saved_are_not_taken_for_ours() {
    let twin = old_folder();
    update(twin.path()).unwrap();
    let text = fs::read(twin.path().join("config.json")).unwrap();
    let tmp = old_folder();
    let settings = tmp.path().join("config.json");
    assert_ne!(fs::read(&settings).unwrap(), text);
    let theirs = text.clone();
    let path = settings.clone();
    at_point("committed", move || fs::write(&path, &theirs).unwrap());
    let failed = update(tmp.path()).map(drop);
    set_hook(None);
    let failed = failed.unwrap_err();
    assert_eq!(failed.stop.reason, "data_changing", "{failed:?}");
    assert!(failed.data_changed && failed.copy.is_none(), "{failed:?}");
    assert_eq!(fs::read(&settings).unwrap(), text);
}

/// The copy holds no database. When nobody can say whether there is one now, the copy is not
/// the data as it is.
#[cfg(unix)]
#[test]
fn a_database_that_cannot_be_looked_at_is_not_an_empty_one() {
    for hidden in [false, true] {
        let tmp = old_folder();
        let app = tmp.path();
        let database = app.join(DATABASE);
        fs::remove_file(&database).unwrap();
        set_hook(Some(Box::new(move |point| {
            if hidden && point.starts_with("compare again ") {
                // A link to itself: the answer is an error other than "not found".
                std::os::unix::fs::symlink(&database, &database).unwrap();
            }
            match point.starts_with("commit ") {
                true => Err(Error::other("no")),
                false => Ok(()),
            }
        })));
        let failed = update(app).map(drop);
        set_hook(None);
        let failed = failed.unwrap_err();
        assert!(failed.published && !failed.data_changed, "{failed:?}");
        assert_eq!(failed.copy.is_none(), hidden, "{failed:?}");
    }
}

/// After the update, only what the update itself left counts.
#[test]
fn a_finished_update_sees_that_its_files_were_changed_later() {
    for name in ["config.json", "data/.client_id"] {
        let tmp = old_folder();
        let app = tmp.path();
        let done = update(app).unwrap();
        assert!(done.copy_is_current(app));
        let kept = fs::read(app.join(name)).unwrap();
        fs::remove_file(app.join(name)).unwrap();
        assert!(!done.copy_is_current(app), "{name}");
        fs::write(app.join(name), kept).unwrap();
        assert!(done.copy_is_current(app), "{name}");
    }
    // Nothing to write into the settings: they stay as they were compared.
    let tmp = old_folder();
    let app = tmp.path();
    update(app).unwrap();
    add_earning(&app.join(DATABASE), "second");
    let again = update(app).unwrap();
    assert!(again.copy_is_current(app));
}

/// `config.json.lock` is held during these waits, so the end time of the start counts.
#[test]
fn an_update_waits_for_a_busy_database_only_until_the_deadline() {
    let tmp = old_folder();
    let app = tmp.path();
    let peer = Connection::open(app.join(DATABASE)).unwrap();
    peer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = Instant::now();
    let clock = SystemClock;
    let deadline = LockDeadline::new(&clock, Duration::from_millis(300), Duration::from_millis(5));
    let lock = MigrateLock::try_acquire(app).unwrap();
    let failed = copy_and_update(&Update {
        app_dir: app,
        env: &Env::new(),
        lock: &lock,
        keychain: &TestKeychain::default(),
        deadline: &deadline,
        free: &plenty,
        legacy_hostname: "old-host".to_owned(),
        recorded_id: None,
        source_version: None,
        time: "2026-12-23T10:11:12Z".to_owned(),
        before_change: &|| panic!("the database is busy"),
    })
    .unwrap_err();
    let waited = start.elapsed();
    assert!(waited < Duration::from_secs(20), "{waited:?}");
    assert!(!failed.data_changed && failed.copy.is_none(), "{failed:?}");
}

/// Another program changes the tables between the two questions to the database. Both answers
/// are about the state before that.
#[test]
fn the_two_questions_to_the_database_see_one_state() {
    let tmp = old_folder();
    let app = tmp.path();
    update(app).unwrap();
    // An open connection with a WAL: the database is read in place.
    let peer = Connection::open(app.join(DATABASE)).unwrap();
    peer.execute_batch("CREATE TABLE IF NOT EXISTS removed_services(slug TEXT)")
        .unwrap();
    peer.execute("DELETE FROM earnings", []).unwrap();
    let database = app.join(DATABASE);
    at_point("validated ", move || {
        let other = Connection::open(&database).unwrap();
        other.execute_batch("DROP TABLE removed_services").unwrap();
    });
    let first = state(app);
    set_hook(None);
    assert_eq!(first, Ok(DataState::Current));
    assert!(matches!(state(app), Ok(DataState::NeedsUpdate(_))));
}

/// A database without a WAL is read without a lock. A program that starts to write right then
/// makes that answer an old one, although the read itself succeeds.
#[test]
fn a_writer_that_comes_during_the_read_is_seen() {
    // One stays, and its WAL is there. One comes and goes between the two questions.
    for (point, stays_open) in [("in place ", true), ("validated ", false)] {
        let tmp = old_folder();
        let app = tmp.path();
        update(app).unwrap();
        assert_eq!(state(app), Ok(DataState::Current));
        let database = app.join(DATABASE);
        let peer = Rc::new(RefCell::new(None));
        let keep = peer.clone();
        at_point(point, move || {
            let other = Connection::open(&database).unwrap();
            other.execute_batch("DROP TABLE earnings").unwrap();
            // A connection that closes moves its WAL into the main file.
            *keep.borrow_mut() = stays_open.then_some(other);
        });
        let seen = state(app);
        set_hook(None);
        assert_ne!(seen, Ok(DataState::Current), "{point}");
    }
}

/// A database may be created before the comparison. When that refuses, every page is as it
/// was, and a file we created is gone.
#[test]
fn an_update_refused_at_the_comparison_leaves_every_row_as_it_was() {
    for with_database in [true, false] {
        let tmp = old_folder();
        let app = tmp.path();
        let aside = tempfile::tempdir().unwrap();
        let (live, before, after) = (
            app.join(DATABASE),
            aside.path().join("before.db"),
            aside.path().join("after.db"),
        );
        if with_database {
            copy_database(&live, &before).unwrap();
        } else {
            fs::remove_file(&live).unwrap();
        }
        set_hook(Some(Box::new(|point| {
            match point.starts_with("compared ") {
                true => Err(Error::other("no")),
                false => Ok(()),
            }
        })));
        let failed = update(app).map(drop);
        set_hook(None);
        assert!(!failed.unwrap_err().data_changed);
        if with_database {
            copy_database(&live, &after).unwrap();
            assert!(same_database_copy(&before, &after).unwrap());
        } else if live.exists() {
            let tables: i64 = Connection::open(&live)
                .unwrap()
                .query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))
                .unwrap();
            assert_eq!(tables, 0);
        }
        update(app).unwrap();
        assert_eq!(state(app), Ok(DataState::Current));
    }
}

#[test]
fn an_input_that_never_stops_changing_ends_in_a_refusal_that_names_it() {
    let tmp = old_folder();
    let app = tmp.path().to_path_buf();
    let (folder, count) = (app.clone(), Rc::new(Cell::new(0)));
    let counted = Rc::clone(&count);
    set_hook(Some(Box::new(move |point| {
        if point.starts_with("published handover-") {
            counted.set(counted.get() + 1);
            assert!(counted.get() <= 2, "it copies without end");
            let text = format!(r#"{{"timezone":"zone {}"}}"#, counted.get());
            fs::write(folder.join("config.json"), text).unwrap();
        }
        Ok(())
    })));
    let failed = update(&app).unwrap_err();
    set_hook(None);
    assert_eq!(count.get(), 2, "one more copy, and no third one");
    assert_eq!(failed.stop.reason, "data_changing");
    assert!(
        failed.stop.cause.contains("(config.json)"),
        "{}",
        failed.stop.cause
    );
    // Neither copy holds the data as it is now.
    assert!(!failed.data_changed && failed.copy.is_none() && failed.published);
    let stop = state(&app).unwrap();
    let DataState::NeedsUpdate(why) = stop else {
        panic!("{stop:?}")
    };
    assert!(
        why.iter().any(|w| w.contains("database")),
        "the database was updated"
    );
}

/// A kill at every point, then a new start on what it left.
#[test]
fn after_a_kill_at_any_point_the_next_start_finishes_the_update() {
    let tmp = old_folder();
    let app = tmp.path().to_path_buf();
    let left = tempfile::tempdir().unwrap();
    let kills = Rc::new(RefCell::new(Vec::<(String, PathBuf)>::new()));
    let (from, to, log) = (app.clone(), left.path().to_path_buf(), Rc::clone(&kills));
    set_hook(Some(Box::new(move |point| {
        let folder = to.join(log.borrow().len().to_string());
        copy_tree(&from, &folder);
        log.borrow_mut().push((point.to_owned(), folder));
        Ok(())
    })));
    update(&app).unwrap();
    set_hook(None);
    let kills = kills.take();
    for wanted in [
        "listed",
        "restored ",
        "published handover-",
        "compared",
        "commit ",
        "committed",
        "rename config.json",
        "written config.json",
        "rename .client_id",
        "written .client_id",
    ] {
        assert!(
            kills.iter().any(|(p, _)| p.starts_with(wanted)),
            "no kill at {wanted}"
        );
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|threads| {
        for _ in 0..8 {
            threads.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((point, folder)) = kills.get(i) else {
                        break;
                    };
                    fs::create_dir_all(folder.join("backups")).unwrap();
                    let before = picture(&folder.join("backups"), &|_| false);
                    if state(folder).expect(point) != DataState::Current {
                        check(folder, &TestKeychain::default(), false).expect(point);
                        update(folder).unwrap_or_else(|e| panic!("{point}: {e:?}"));
                    }
                    assert_finished(folder, &["first"], point);
                    // No published copy changed, and the first one is the old data.
                    let after = picture(&folder.join("backups"), &|_| false);
                    for (name, bytes) in &before {
                        assert_eq!(after.get(name), Some(bytes), "{point}: {name}");
                    }
                    let first = fs::read_dir(folder.join("backups"))
                        .unwrap()
                        .map(|e| e.unwrap().path())
                        .min()
                        .unwrap();
                    let config = fs::read_to_string(first.join("config.json")).unwrap();
                    assert!(config.contains("Europe/Madrid"), "{point}: {config}");
                    assert!(copy_count(folder) <= 2, "{point}");
                }
            });
        }
    });
}

/// Every step can fail. What the caller is told about the data must be true.
#[test]
fn a_step_that_fails_says_whether_the_data_changed() {
    for (at, kind, reason, changed) in [
        (
            "restore ",
            ErrorKind::StorageFull,
            "insufficient_disk_space",
            false,
        ),
        (
            "publish handover-",
            ErrorKind::PermissionDenied,
            "backup_failed",
            false,
        ),
        ("compared", ErrorKind::Other, "migration_failed", false),
        ("commit ", ErrorKind::StorageFull, "migration_failed", false),
        ("committed", ErrorKind::Other, "migration_failed", true),
        (
            "rename config.json",
            ErrorKind::StorageFull,
            "migration_failed",
            true,
        ),
        (
            "write .client_id",
            ErrorKind::StorageFull,
            "backup_failed",
            true,
        ),
    ] {
        let tmp = old_folder();
        let app = tmp.path();
        let before = data(app);
        set_hook(Some(Box::new(move |point| {
            if point.starts_with(at) {
                return Err(Error::from(kind));
            }
            Ok(())
        })));
        let failed = update(app).expect_err(at);
        set_hook(None);
        assert_eq!(failed.stop.reason, reason, "{at}: {}", failed.stop.cause);
        assert_eq!(failed.data_changed, changed, "{at}");
        assert_eq!(
            failed.copy.is_some(),
            !matches!(reason, "insufficient_disk_space") && at != "publish handover-",
            "{at}"
        );
        if !changed {
            let mut now = data(app);
            // Opening a database that uses a WAL makes these; no row or table moved.
            for name in [
                DATABASE,
                "data/cashpilot-desktop.db-wal",
                "data/cashpilot-desktop.db-shm",
            ] {
                now.remove(name);
            }
            let mut old = before.clone();
            old.remove(DATABASE);
            assert_eq!(now, old, "{at}");
            let DataState::NeedsUpdate(why) = state(app).unwrap() else {
                panic!("{at}")
            };
            assert!(why.iter().any(|w| w.contains("database")), "{at}: {why:?}");
        }
        assert_eq!(earnings(&app.join(DATABASE)), ["first"], "{at}");
        // The next start needs nobody's help.
        check(app, &TestKeychain::default(), false).expect(at);
        update(app).unwrap_or_else(|e| panic!("{at}: {e:?}"));
        assert_finished(app, &["first"], at);
    }
}

#[test]
fn a_lost_identity_comes_back_from_the_record() {
    let tmp = old_folder();
    let app = tmp.path();
    let first = update(app).unwrap().identity;
    fs::remove_file(ClientIdentity::file_path(app)).unwrap();
    let keychain = TestKeychain::default();
    let again = update_as(app, &keychain, &Env::new(), Some(&first.id), &plenty).unwrap();
    assert_eq!(again.identity.id, first.id);
    // Whether Fleet merged the old name is not known any more: it is asked again.
    assert!(!again.identity.merged);
    assert_eq!(again.identity.legacy_hostname.as_deref(), Some("old-host"));
}

/// A large database is read whole here, so once is enough, also when the folder has a second
/// path through a link.
#[test]
fn the_main_database_is_read_once_before_the_stop() {
    let tmp = old_folder();
    let folders = vec![
        tmp.path().to_owned(),
        fs::canonicalize(tmp.path()).unwrap(),
        #[cfg(unix)]
        {
            let alias = tmp.path().with_extension("alias");
            std::os::unix::fs::symlink(tmp.path(), &alias).unwrap();
            alias
        },
    ];
    for app in &folders {
        let read = Rc::new(Cell::new(0));
        let count = Rc::clone(&read);
        set_hook(Some(Box::new(move |point| {
            count.set(count.get() + usize::from(point == "stage cashpilot-desktop.db"));
            Ok(())
        })));
        check(app, &TestKeychain::default(), true).unwrap();
        set_hook(None);
        assert_eq!(read.get(), 1, "{}", app.display());
    }
    #[cfg(unix)]
    fs::remove_file(folders.last().unwrap()).unwrap();
}

fn store_secret(app: &Path, key: &MasterKey) {
    let db = Connection::open(app.join(DATABASE)).unwrap();
    db.execute(
        "INSERT INTO credentials(slug,value,updated_at) VALUES ('svc',?1,'then')",
        [key.encrypt(b"value").unwrap()],
    )
    .unwrap();
}

/// What lasts is found while the old version still runs, and the check itself leaves no
/// trace: no file, no key.
#[test]
fn the_check_before_the_stop_finds_what_lasts_and_changes_nothing() {
    let ours = MasterKey::generate().unwrap();
    let other = MasterKey::generate().unwrap();
    let tmp = old_folder();
    let app = tmp.path();
    let before = data(app);
    for read_only in [true, false] {
        let keychain = TestKeychain::default();
        check(app, &keychain, read_only).unwrap();
        assert!(
            keychain.writes.lock().unwrap().is_empty(),
            "a key was created"
        );
        assert_eq!(data(app), before);
        assert_eq!(copy_count(app), 0);
    }

    store_secret(app, &ours);
    let before = data(app);
    for read_only in [true, false] {
        check(app, &TestKeychain::with_key(&ours), read_only).unwrap();
        for wrong in [TestKeychain::default(), TestKeychain::with_key(&other)] {
            let stop = check(app, &wrong, read_only).unwrap_err();
            assert_eq!(stop.reason, "key_unreadable");
            assert!(wrong.writes.lock().unwrap().is_empty());
        }
    }
    let keychain = TestKeychain::with_key(&ours);
    let stop = preflight::check(&Preflight {
        app_dir: app,
        keychain: Some(&keychain),
        free: &|_| Ok(1_000),
        read_only: false,
    })
    .unwrap_err();
    assert_eq!(stop.reason, "insufficient_disk_space");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        let state = app.join("native/state.json");
        mode(&state, 0o000);
        let unreadable = check(app, &keychain, true);
        mode(&state, 0o600);
        let stop = unreadable.unwrap_err();
        assert_eq!(stop.reason, "source_unreadable");
        assert!(stop.cause.contains("state.json"), "{}", stop.cause);
        for (path, closed, open) in [
            (app.to_path_buf(), 0o500, 0o700),
            (app.join("data"), 0o500, 0o700),
            (app.join(DATABASE), 0o400, 0o600),
        ] {
            mode(&path, closed);
            let no_write = check(app, &keychain, false);
            mode(&path, open);
            let stop = no_write.expect_err(&path.display().to_string());
            assert_eq!(stop.reason, "backup_failed", "{}", stop.cause);
        }
    }
    assert_eq!(data(app), before);
}

#[test]
fn a_damaged_page_is_found_before_the_stop() {
    let tmp = old_folder();
    let app = tmp.path();
    let path = app.join(DATABASE);
    let db = Connection::open(&path).unwrap();
    let root: i64 = db
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE name='earnings'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let size: i64 = db.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap();
    db.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(()))
        .unwrap();
    db.close().unwrap();
    let mut bytes = fs::read(&path).unwrap();
    let at = usize::try_from((root - 1) * size).unwrap();
    bytes[at..at + 64].fill(0xAA);
    fs::write(&path, &bytes).unwrap();
    let stop = check(app, &TestKeychain::default(), true).unwrap_err();
    assert_eq!(stop.reason, "database_unreadable", "{}", stop.cause);
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

/// The whole way after a kill during the test restore, on a disk that has room for one try
/// and not for what the kill left.
#[test]
fn a_nearly_full_disk_after_a_kill_does_not_stop_the_next_start() {
    let tmp = old_folder();
    let app = tmp.path().to_path_buf();
    fs::write(app.join("native/large.bin"), vec![7u8; 9_000_000]).unwrap();
    let left = tempfile::tempdir().unwrap();
    let killed = left.path().join("app");
    let (from, to) = (app.clone(), killed.clone());
    at_point("restored ", move || copy_tree(&from, &to));
    update(&app).unwrap();
    set_hook(None);

    let data_bytes: u64 = data(&killed).values().map(|b| b.len() as u64).sum();
    let disk = data_bytes + needed_bytes(&killed).unwrap() + 1_000_000;
    let free = |_: &Path| Ok(disk.saturating_sub(tree_bytes(&killed)));
    assert!(
        free(&killed).unwrap() < needed_bytes(&killed).unwrap(),
        "the disk is not full"
    );
    let keychain = TestKeychain::default();
    let preflight = |read_only| {
        preflight::check(&Preflight {
            app_dir: &killed,
            keychain: Some(&keychain),
            free: &free,
            read_only,
        })
    };
    // `--check` counts what the next start will free, and removes nothing itself.
    let before = tree_bytes(&killed);
    preflight(true).unwrap();
    assert_eq!(tree_bytes(&killed), before);
    preflight(false).unwrap();
    update_as(&killed, &keychain, &Env::new(), None, &free).unwrap();
    assert_finished(&killed, &["first"], "");
}

/// An earlier try has saved the settings and was cut off before they were safe on the disk.
/// The next one syncs the folder although nothing is left to write.
#[cfg(unix)]
#[test]
fn a_retry_syncs_settings_that_are_already_in_place() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = old_folder();
    let app = tmp.path();
    update(app).unwrap();
    // The settings are current. Only the database still needs work.
    fs::remove_file(app.join(DATABASE)).unwrap();
    old_database(&app.join(DATABASE));
    let folder = app.to_path_buf();
    at_point("committed", move || {
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o300)).unwrap();
    });
    let result = update(app);
    let hidden = fs::File::open(app).is_err();
    fs::set_permissions(app, fs::Permissions::from_mode(0o700)).unwrap();
    set_hook(None);
    if !hidden {
        // Running as root: the folder still opens, so the failure cannot be made.
        return;
    }
    let failed = result.expect_err("the folder was not synced");
    assert!(
        failed.data_changed && failed.stop.cause.contains("sync"),
        "{}",
        failed.stop.cause
    );
    update(app).unwrap();
}
