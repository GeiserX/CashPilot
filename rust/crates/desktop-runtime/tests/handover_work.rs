//! The copy a takeover makes: where it is built, when it is published, and what a kill leaves.

mod support;

use cashpilot_backup::{MigrateLock, verify_backup_readonly};
use cashpilot_desktop_runtime::fault::set_hook;
use cashpilot_desktop_runtime::handover::Stop;
use cashpilot_desktop_runtime::handover::work::{
    CheckedCopy, check_room, needed_bytes, probe, reclaimable_bytes, remove_abandoned, stage_copy,
};
use cashpilot_desktop_runtime::takeover::required_takeover_disk_bytes;
use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::*;

const TIME: &str = "2026-12-23T10:11:12Z";

fn make_copy(app: &Path) -> Result<CheckedCopy, Stop> {
    let lock = MigrateLock::try_acquire(app).unwrap();
    stage_copy(app, &lock, Some("2.3.0"), TIME, &mut || {})?.publish(app, &mut false)
}

fn copies(app: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(app.join("backups"))
        .map(|dir| {
            dir.map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn work_folders(app: &Path) -> Vec<PathBuf> {
    fs::read_dir(app.join(".takeover.run"))
        .map(|dir| dir.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default()
}

/// The user's own data: what no failure of a copy may change.
fn data(app: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    picture(app, &|rel| {
        ["backups", ".takeover.run", ".migrate.lock"].contains(&rel)
    })
}

/// Run `act` and collect the points it passes.
fn points(act: impl FnOnce()) -> Vec<String> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&seen);
    set_hook(Some(Box::new(move |point| {
        log.borrow_mut().push(point.to_owned());
        Ok(())
    })));
    act();
    set_hook(None);
    seen.take()
}

/// Make the step at the first point that starts with `at` fail with `kind`.
fn fail_at(at: &'static str, kind: ErrorKind) {
    set_hook(Some(Box::new(move |point| {
        if point.starts_with(at) {
            return Err(Error::from(kind));
        }
        Ok(())
    })));
}

/// The copy leaves our private work folder, so its rights must not depend on what a parent
/// gives: `D:P` is a list that takes nothing from a parent. The user's own data keeps the
/// rights that it had.
#[cfg(windows)]
#[test]
fn a_published_copy_has_only_access_rights_of_its_own() {
    /// The rights of a file or folder as text.
    fn rights(path: &Path) -> String {
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(
                "$ErrorActionPreference = 'Stop'; $p = $env:RIGHTS_OF; \
                 $a = if ([IO.Directory]::Exists($p)) { [IO.Directory]::GetAccessControl($p) } \
                 else { [IO.File]::GetAccessControl($p) }; \
                 [Console]::Out.Write($a.GetSecurityDescriptorSddlForm('Access'))",
            )
            .env("RIGHTS_OF", path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
    let tmp = old_folder();
    let app = tmp.path();
    let ours =
        || ["", "data", DATABASE, "native", "config.json"].map(|name| rights(&app.join(name)));
    let before = ours();
    let copy = make_copy(app).unwrap().path;
    assert_eq!(
        ours(),
        before,
        "making the copy changed the rights of the data"
    );
    let own = rights(&copy);
    assert!(
        own.starts_with("D:P") && own.matches("(A;").count() == 1,
        "{own}"
    );
    // A folder that nobody protected reads differently.
    assert!(
        before[1].starts_with("D:") && !before[1].starts_with("D:P"),
        "{}",
        before[1]
    );
}

#[test]
fn a_copy_holds_the_whole_folder_and_leaves_nothing_else() {
    let tmp = old_folder();
    let app = tmp.path();
    let before = data(app);
    let made = make_copy(app).unwrap();
    assert!(made.is_new);
    assert_eq!(copies(app), ["handover-0001-20261223T101112Z"]);
    assert_eq!(
        made.path,
        app.join("backups/handover-0001-20261223T101112Z")
    );
    assert_eq!(work_folders(app), Vec::<PathBuf>::new());
    assert_eq!(data(app), before, "making the copy changed the data");
    for name in [
        "config.json",
        "pairing.json",
        ".credential-1",
        "native/state.json",
    ] {
        assert_eq!(
            fs::read(made.path.join(name)).unwrap(),
            before[name],
            "{name}"
        );
    }
    assert_eq!(earnings(&made.path.join(DATABASE)), ["first"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for dir in [made.path.as_path(), &app.join("backups")] {
            let mode = fs::metadata(dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{}", dir.display());
        }
    }
}

#[test]
fn twenty_tries_on_unchanged_data_keep_one_copy() {
    let tmp = old_folder();
    let app = tmp.path();
    let first = make_copy(app).unwrap();
    let published = picture(&first.path, &|_| false);
    for i in 0..20 {
        // What every failed try writes itself does not make the data different.
        fs::write(app.join("data/takeover.json"), format!("try {i}")).unwrap();
        fs::write(app.join("config.json.lock"), format!("{i}")).unwrap();
        fs::write(app.join(".config.json.7.1.tmp"), format!("{i}")).unwrap();
        let mut again = None;
        let passed = points(|| again = Some(make_copy(app).unwrap()));
        let again = again.unwrap();
        assert!(!again.is_new);
        assert_eq!(again.path, first.path);
        // The start before may have been cut off between the rename and its sync.
        assert!(passed.contains(&"sync backups".to_owned()), "{passed:?}");
        let root = app.file_name().unwrap().to_string_lossy();
        assert!(passed.contains(&format!("sync {root}")), "{passed:?}");
        assert!(!passed.iter().any(|p| p.starts_with("publish")));
    }
    assert_eq!(copies(app).len(), 1);
    assert_eq!(work_folders(app).len(), 0);
    assert_eq!(picture(&first.path, &|_| false), published);
}

/// `owner` is also the name of our proof in the work folder.
#[test]
fn a_file_with_the_name_of_our_proof_is_copied_and_the_proof_stays() {
    let tmp = old_folder();
    let app = tmp.path().to_path_buf();
    fs::write(app.join("owner"), "the user's").unwrap();
    let left = tempfile::tempdir().unwrap();
    let killed = left.path().join("app");
    let (from, to) = (app.clone(), killed.clone());
    set_hook(Some(Box::new(move |point| {
        if point.starts_with("restored ") {
            copy_tree(&from, &to);
        }
        Ok(())
    })));
    let made = make_copy(&app);
    set_hook(None);
    let made = made.unwrap();
    assert_eq!(fs::read(made.path.join("owner")).unwrap(), b"the user's");
    assert_eq!(work_folders(&app), Vec::<PathBuf>::new());
    // After a kill at the test restore, the folder still proves that it is ours.
    assert_eq!(work_folders(&killed).len(), 1);
    assert_eq!(remove_abandoned(&killed).unwrap(), Vec::<PathBuf>::new());
    assert_eq!(work_folders(&killed), Vec::<PathBuf>::new());
    assert_eq!(fs::read(killed.join("owner")).unwrap(), b"the user's");
}

/// Only the staged files that our own writes name do not count.
#[test]
fn a_changed_file_of_the_user_that_ends_in_tmp_gets_a_new_copy() {
    let tmp = old_folder();
    let app = tmp.path();
    for ours in [
        ".config.json.7.1.tmp",
        ".helper-version.7.1.tmp",
        "data/.takeover.json.7.1.tmp",
        "data/..client_id.7.1.tmp",
        ".takeover-probe.tmp",
        "data/.takeover-probe.tmp",
    ] {
        make_copy(app).unwrap();
        fs::write(app.join(ours), "staged").unwrap();
        assert!(!make_copy(app).unwrap().is_new, "{ours}");
    }
    for theirs in [
        "native/.credential.tmp",
        ".credential.tmp",
        ".notes.7.1.tmp",
        "native/.config.json.7.1.tmp",
        ".config.json.old.1.tmp",
        ".config.json.7.tmp",
    ] {
        for text in ["one", "two"] {
            fs::write(app.join(theirs), text).unwrap();
            let made = make_copy(app).unwrap();
            assert!(made.is_new, "{theirs}: {text}");
            assert_eq!(fs::read(made.path.join(theirs)).unwrap(), text.as_bytes());
        }
    }
}

#[test]
fn changed_data_gets_the_next_number_and_old_copies_stay() {
    let tmp = old_folder();
    let app = tmp.path();
    let first = make_copy(app).unwrap();
    let first_files = picture(&first.path, &|_| false);
    add_earning(&app.join(DATABASE), "second");
    let second = make_copy(app).unwrap();
    assert!(second.is_new);
    assert!(second.path.ends_with("handover-0002-20261223T101112Z"));
    assert_eq!(earnings(&second.path.join(DATABASE)), ["first", "second"]);
    assert_eq!(picture(&first.path, &|_| false), first_files);

    // A damaged copy is never used, repaired or removed.
    fs::write(second.path.join("config.json"), "damaged").unwrap();
    let third = make_copy(app).unwrap();
    assert!(third.is_new && third.path.ends_with("handover-0003-20261223T101112Z"));
    assert_eq!(
        fs::read(second.path.join("config.json")).unwrap(),
        b"damaged"
    );
}

#[test]
fn the_newest_copy_decides_not_an_older_equal_one() {
    let tmp = old_folder();
    let app = tmp.path();
    make_copy(app).unwrap();
    fs::write(app.join("native/state.json"), "{\"other\":1}").unwrap();
    make_copy(app).unwrap();
    fs::write(app.join("native/state.json"), "{}").unwrap();
    assert!(
        make_copy(app)
            .unwrap()
            .path
            .ends_with("handover-0003-20261223T101112Z")
    );
}

/// A kill at every step, then a new start on what was left.
#[test]
fn after_a_kill_at_any_point_the_next_start_makes_a_good_copy() {
    let tmp = old_folder();
    let app = tmp.path().to_path_buf();
    let left = tempfile::tempdir().unwrap();
    let kills = Rc::new(RefCell::new(Vec::<(String, PathBuf)>::new()));
    let snap = {
        let (app, left, kills) = (app.clone(), left.path().to_path_buf(), Rc::clone(&kills));
        Rc::new(move |point: &str| {
            let folder = left.join(kills.borrow().len().to_string());
            copy_tree(&app, &folder);
            kills.borrow_mut().push((point.to_owned(), folder));
        })
    };
    let at_point = Rc::clone(&snap);
    set_hook(Some(Box::new(move |point| {
        at_point(point);
        Ok(())
    })));
    probe(&app).unwrap();
    let lock = MigrateLock::try_acquire(&app).unwrap();
    let staged = stage_copy(&app, &lock, None, TIME, &mut || snap("listed")).unwrap();
    staged.publish(&app, &mut false).unwrap();
    drop(lock);
    set_hook(None);

    let expected = data(&app);
    let kills = kills.take();
    for wanted in [
        "mkdir copy-",
        "write owner",
        "listed",
        "restore ",
        "restored ",
        "publish ",
        "published ",
        "removed owner",
    ] {
        assert!(
            kills.iter().any(|(point, _)| point.starts_with(wanted)),
            "no kill at {wanted}"
        );
    }
    let survivors = AtomicUsize::new(0);
    // Each kill left its own folder, so they are repaired side by side.
    let next = AtomicUsize::new(0);
    std::thread::scope(|threads| {
        for _ in 0..8 {
            threads.spawn(|| {
                while let Some((point, folder)) = kills.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let published = copies(folder);
                    let kept = remove_abandoned(folder).unwrap();
                    assert_eq!(kept, Vec::<PathBuf>::new(), "{point}");
                    assert_eq!(work_folders(folder), Vec::<PathBuf>::new(), "{point}");
                    assert_eq!(reclaimable_bytes(folder), Ok(0), "{point}");
                    let handovers = copies(folder);
                    assert!(
                        handovers.iter().all(|n| n.starts_with("handover-")),
                        "{point}: {handovers:?}"
                    );
                    for name in published.iter().filter(|n| n.starts_with("handover-")) {
                        survivors.fetch_add(1, Ordering::Relaxed);
                        verify_backup_readonly(folder, name, true).expect(point);
                    }
                    let made = make_copy(folder).unwrap();
                    assert_eq!(copies(folder).len(), 1, "{point}");
                    assert_eq!(made.is_new, handovers.is_empty(), "{point}");
                    assert!(data(folder) == expected, "{point} changed the data");
                }
            });
        }
    });
    assert!(survivors.into_inner() > 0, "no kill came after the rename");
}

#[test]
fn only_a_folder_that_proves_it_is_ours_is_removed() {
    let tmp = old_folder();
    let app = tmp.path();
    let run = app.join(".takeover.run");
    fs::create_dir_all(app.join("backups")).unwrap();
    let make = |parent: &Path, name: &str, files: &[(&str, &str)]| {
        let dir = parent.join(name);
        fs::create_dir_all(&dir).unwrap();
        for (file, text) in files {
            fs::write(dir.join(file), text).unwrap();
        }
        dir
    };
    let ours = [
        make(&run, "copy-11", &[("owner", "11"), ("half", "xx")]),
        make(&run, "copy-22", &[]),
        make(&run, "copy-33", &[("owner", "3")]),
        make(&run, "copy-44", &[("owner", "")]),
        make(
            &app.join("backups"),
            ".probe-55",
            &[("owner", "55"), ("probe", "p")],
        ),
    ];
    let others = [
        make(&run, "copy-66", &[("half", "xx")]),
        make(&run, "copy-77", &[("owner", "11"), ("half", "xx")]),
        make(&run, "copy-88", &[("owner", "8"), ("half", "xx")]),
        make(
            &app.join("backups"),
            "handover-0001-x",
            &[("owner", "0001-x")],
        ),
        make(
            &app.join("backups"),
            "pre-3.0.0",
            &[("manifest.json", "{}")],
        ),
    ];
    assert_eq!(reclaimable_bytes(app), Ok(2 + 2 + 1 + 2 + 1));
    let mut kept = remove_abandoned(app).unwrap();
    kept.sort();
    assert_eq!(kept, others[..3]);
    for dir in &ours {
        assert!(!dir.exists(), "{} stays", dir.display());
    }
    for dir in &others {
        assert!(dir.exists(), "{} is gone", dir.display());
    }
    // The user reads which folder to look at when room is missing.
    let stop = check_room(app, &|_| Ok(1), &kept).unwrap_err();
    assert!(stop.next.contains("copy-66"), "{}", stop.next);
}

/// A kill during the test restore leaves two copies on the disk. Only what they use would be
/// enough for the next try.
#[test]
fn a_kill_during_the_test_restore_on_a_nearly_full_disk_is_repaired_by_the_next_start() {
    let tmp = old_folder();
    let app = tmp.path().to_path_buf();
    fs::write(app.join("native/large.bin"), vec![7u8; 24_000_000]).unwrap();
    let left = tempfile::tempdir().unwrap();
    let killed = left.path().join("app");
    let (from, to) = (app.clone(), killed.clone());
    set_hook(Some(Box::new(move |point| {
        if point.starts_with("restored ") {
            copy_tree(&from, &to);
        }
        Ok(())
    })));
    make_copy(&app).unwrap();
    set_hook(None);

    // What the kill left is the most one try uses, and the update needs its own room too.
    let peak = tree_bytes(&killed.join(".takeover.run"));
    assert!(peak > 48_000_000, "{peak}");
    let update = required_takeover_disk_bytes(&killed);
    assert!(
        needed_bytes(&killed).unwrap() >= peak + update,
        "room for less than one try"
    );

    // A disk that holds the data, what one try needs, and a little more.
    let data_bytes: u64 = data(&killed).values().map(|b| b.len() as u64).sum();
    let disk = data_bytes + needed_bytes(&killed).unwrap() + 1_000_000;
    let free = |_: &Path| Ok(disk.saturating_sub(tree_bytes(&killed)));
    let stop = check_room(&killed, &free, &[]).unwrap_err();
    assert_eq!(
        stop.reason, "insufficient_disk_space",
        "the disk is not nearly full"
    );
    assert!(reclaimable_bytes(&killed).unwrap() > 48_000_000);

    let kept = remove_abandoned(&killed).unwrap();
    check_room(&killed, &free, &kept).unwrap();
    assert!(make_copy(&killed).unwrap().is_new);
}

/// The second kill comes while the first one is cleaned up.
#[test]
fn a_kill_during_the_cleanup_leaves_a_folder_that_is_still_ours() {
    let tmp = old_folder();
    let app = tmp.path().to_path_buf();
    let work = app.join(".takeover.run/copy-ab");
    fs::create_dir_all(work.join("backups/half")).unwrap();
    fs::write(work.join("owner"), "ab").unwrap();
    fs::write(work.join("backups/half/data"), vec![0; 1000]).unwrap();
    fs::write(work.join("config.json"), "restored").unwrap();
    let left = tempfile::tempdir().unwrap();
    let kills = Rc::new(Cell::new(0));
    let (from, to, count) = (app.clone(), left.path().to_path_buf(), Rc::clone(&kills));
    set_hook(Some(Box::new(move |_| {
        copy_tree(&from, &to.join(count.get().to_string()));
        count.set(count.get() + 1);
        Ok(())
    })));
    remove_abandoned(&app).unwrap();
    set_hook(None);
    assert_eq!(kills.get(), 4);
    for i in 0..kills.get() {
        let folder = left.path().join(i.to_string());
        assert_eq!(remove_abandoned(&folder).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(work_folders(&folder), Vec::<PathBuf>::new(), "kill {i}");
    }
}

#[test]
fn the_probe_tries_every_step_and_leaves_nothing() {
    let tmp = old_folder();
    let app = tmp.path();
    let before = data(app);
    let passed = points(|| probe(app).unwrap());
    for step in [
        "mkdir copy-",
        "write probe",
        "publish .probe-",
        "sync backups",
        "publish copy-",
    ] {
        assert!(
            passed.iter().any(|p| p.starts_with(step)),
            "{step}: {passed:?}"
        );
    }
    assert_eq!(copies(app), Vec::<String>::new());
    assert_eq!(work_folders(app), Vec::<PathBuf>::new());

    for step in [
        "mkdir copy-",
        "write owner",
        "write probe",
        "publish .probe-",
        "sync backups",
        "publish copy-",
    ] {
        for (kind, reason) in [
            (ErrorKind::PermissionDenied, "backup_failed"),
            (ErrorKind::StorageFull, "insufficient_disk_space"),
        ] {
            fail_at(step, kind);
            let stop = probe(app).expect_err(step);
            set_hook(None);
            assert_eq!(stop.reason, reason, "{step}");
            assert!(!stop.next.is_empty());
            assert!(remove_abandoned(app).unwrap().is_empty(), "{step}");
            assert_eq!(copies(app), Vec::<String>::new(), "{step}");
            assert_eq!(work_folders(app), Vec::<PathBuf>::new(), "{step}");
        }
    }
    assert_eq!(data(app), before);
}

#[cfg(unix)]
#[test]
fn a_backups_folder_without_write_access_is_found_by_the_probe() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = old_folder();
    let app = tmp.path();
    let backups = app.join("backups");
    fs::create_dir(&backups).unwrap();
    fs::set_permissions(&backups, fs::Permissions::from_mode(0o500)).unwrap();
    let result = probe(app);
    fs::set_permissions(&backups, fs::Permissions::from_mode(0o700)).unwrap();
    let stop = result.unwrap_err();
    assert_eq!(stop.reason, "backup_failed");
    assert!(stop.cause.contains("backups"), "{}", stop.cause);
}

#[test]
fn a_copy_that_fails_changes_nothing_and_names_the_cause() {
    for (step, kind, reason) in [
        (
            "restore ",
            ErrorKind::StorageFull,
            "insufficient_disk_space",
        ),
        (
            "publish handover-",
            ErrorKind::PermissionDenied,
            "backup_failed",
        ),
        ("sync backups", ErrorKind::Other, "backup_failed"),
    ] {
        let tmp = old_folder();
        let app = tmp.path();
        let before = data(app);
        fail_at(step, kind);
        let stop = make_copy(app).expect_err(step);
        set_hook(None);
        assert_eq!(stop.reason, reason, "{step}: {}", stop.cause);
        assert_eq!(data(app), before, "{step}");
        // The next start goes on by itself.
        assert!(remove_abandoned(app).unwrap().is_empty());
        make_copy(app).unwrap();
        assert_eq!(copies(app).len(), 1, "{step}");
    }
}

/// Damage to the copy, and damage to what it restores: both are found before the copy gets
/// its name.
#[test]
fn a_copy_that_does_not_restore_is_not_published() {
    for at in ["restore ", "restored "] {
        let tmp = old_folder();
        let app = tmp.path().to_path_buf();
        let run = app.join(".takeover.run");
        set_hook(Some(Box::new(move |point| {
            if let Some(name) = point.strip_prefix(at) {
                let work = run.join(name).join("root");
                let mut target = work.clone();
                if at == "restore " {
                    let mut copies = fs::read_dir(work.join("backups")).unwrap();
                    target = copies.next().unwrap().unwrap().path();
                }
                fs::write(target.join("config.json"), "damaged").unwrap();
            }
            Ok(())
        })));
        let stop = make_copy(&app).expect_err(at);
        set_hook(None);
        assert_eq!(stop.reason, "corrupt_backup", "{at}");
        assert_eq!(copies(&app), Vec::<String>::new(), "{at}");
    }
}
