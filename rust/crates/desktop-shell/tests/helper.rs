//! L20–L23 against Go `app.go:2788-2829`, `helper_follow.go`, `helper_follow_test.go`
//! and the per-OS `Replace` of `internal/bgservice` at `9aeb83bc`.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use cashpilot_desktop_runtime::helper::{
    HelperManager, HelperStatus, RegistrationBinding, RegistrationLock,
};
use cashpilot_desktop_runtime::paths::TargetOs;
use cashpilot_desktop_shell::helper::{
    BackgroundHelperStatus, HELPER_RUN_RECORD, HelperRunRecord, LAUNCH_AGENT_MODE, ReplaceOps,
    background_helper_status, helper_is_current, install_background_helper,
    remove_background_helper, replace_older_helper, replace_with, same_path,
    write_helper_run_record,
};

#[derive(Default)]
struct FakeManager {
    status: Mutex<HelperStatus>,
    calls: Mutex<Vec<String>>,
    lock_busy: bool,
    binding: Option<RegistrationBinding>,
}

impl FakeManager {
    fn installed(running: bool) -> Self {
        let m = Self::default();
        *m.status.lock().unwrap() = HelperStatus {
            installed: true,
            running,
            label: "cloud.cashpilot.desktop.helper".into(),
        };
        m
    }
    /// The registration changes, without the lock and status reads.
    fn calls(&self) -> Vec<String> {
        self.trace()
            .into_iter()
            .filter(|c| c != "lock" && c != "status")
            .collect()
    }
    /// Every call in order, the lock and status reads included.
    fn trace(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl HelperManager for FakeManager {
    fn status(&self) -> Result<HelperStatus, String> {
        self.calls.lock().unwrap().push("status".into());
        Ok(self.status.lock().unwrap().clone())
    }
    fn stop(&self) -> Result<(), String> {
        self.calls.lock().unwrap().push("stop".into());
        Ok(())
    }
    fn uninstall(&self) -> Result<(), String> {
        self.calls.lock().unwrap().push("uninstall".into());
        *self.status.lock().unwrap() = HelperStatus {
            label: "cloud.cashpilot.desktop.helper".into(),
            ..Default::default()
        };
        Ok(())
    }
    fn install(&self, exec_path: &str, args: &[String]) -> Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("install {exec_path} {}", args.join(" ")));
        let mut st = self.status.lock().unwrap();
        st.installed = true;
        st.running = true;
        Ok(())
    }
    fn registration_binding(&self, _: &Path) -> Result<Option<RegistrationBinding>, String> {
        Ok(self.binding.clone())
    }
    fn try_lock_registration(&self) -> Result<Option<RegistrationLock>, String> {
        self.calls.lock().unwrap().push("lock".into());
        if self.lock_busy {
            Ok(None)
        } else {
            let dir = tempfile::tempdir().unwrap();
            let lock = cashpilot_desktop_runtime::helper::try_lock_registration_at(
                &dir.path().join("lock"),
            )?;
            // Leak the folder for the guard's life; the test process ends soon.
            std::mem::forget(dir);
            Ok(lock)
        }
    }
}

#[test]
fn install_registers_this_exe_with_daemon_and_the_custom_folder() {
    let m = FakeManager::default();
    install_background_helper(&m, "/Applications/CashPilot Desktop", None).unwrap();
    // Go: agent.Install(exe, []string{"--daemon"}).
    assert_eq!(
        m.calls(),
        ["install /Applications/CashPilot Desktop --daemon"]
    );
    let m = FakeManager::default();
    install_background_helper(&m, "/opt/cp", Some(Path::new("/data/cp"))).unwrap();
    // 4.0 §7 #25: the helper serves the same custom folder as the window.
    assert_eq!(m.calls(), ["install /opt/cp --daemon --data-dir /data/cp"]);
}

#[test]
fn install_and_remove_wait_for_nobody_else_holding_the_registration() {
    let m = FakeManager {
        lock_busy: true,
        ..Default::default()
    };
    assert!(install_background_helper(&m, "/opt/cp", None).is_err());
    assert!(remove_background_helper(&m).is_err());
    assert!(
        m.calls().is_empty(),
        "nothing ran while another process held the lock"
    );
}

#[test]
fn remove_unregisters_and_status_has_go_json() {
    let dir = tempfile::tempdir().unwrap();
    let status = |m: &FakeManager| background_helper_status(m, dir.path(), "4.0.0", &|_| None);
    let m = FakeManager::installed(true);
    let st = status(&m).unwrap();
    // Go bgservice.Status JSON: {"installed","running","label"}, and the version.
    assert_eq!(
        serde_json::to_value(&st).unwrap(),
        serde_json::json!({
            "installed": true,
            "running": true,
            "label": "cloud.cashpilot.desktop.helper",
            "version": "",
            "sameVersion": false,
        })
    );
    remove_background_helper(&m).unwrap();
    assert_eq!(m.calls(), ["uninstall"]);
    assert_eq!(
        status(&m).unwrap(),
        BackgroundHelperStatus {
            label: "cloud.cashpilot.desktop.helper".into(),
            ..Default::default()
        }
    );
}

/// An installed helper of another version is told apart from a matching one, and a
/// version that nobody can prove never counts as a match.
#[test]
fn the_status_tells_which_version_the_installed_helper_is() {
    let dir = tempfile::tempdir().unwrap();
    let live = |pid: i64| (pid == 42).then_some(7);
    let read = |m: &FakeManager| {
        let st = background_helper_status(m, dir.path(), "4.0.0", &live).unwrap();
        (st.version, st.same_version)
    };
    let running = FakeManager::installed(true);
    let stopped = FakeManager::installed(false);
    let of = |version: &str, same: bool| (version.to_owned(), same);

    assert_eq!(read(&running), of("", false), "no record");
    // A 2.x helper wrote `helper-version`.
    let old = r#"{"version":"2.3.0","exe":"/opt/cp","pid":42,"started":7}"#;
    std::fs::write(dir.path().join("helper-version"), old).unwrap();
    assert_eq!(read(&running), of("2.3.0", false));
    assert_eq!(read(&stopped), of("2.3.0", false));
    // A 4.0 record left behind by a process that is gone hides no running helper.
    record(dir.path(), "4.0.0", EXE, 41, 7);
    assert_eq!(read(&running), of("2.3.0", false));
    record(dir.path(), "4.0.0", EXE, 42, 7);
    assert_eq!(read(&running), of("4.0.0", true));
    record(dir.path(), "4.0.0", EXE, 42, 8);
    std::fs::remove_file(dir.path().join("helper-version")).unwrap();
    assert_eq!(
        read(&running),
        of("", false),
        "another process has that number"
    );
    // Nothing is installed: an old record says nothing.
    assert_eq!(read(&FakeManager::default()), of("", false));

    assert!(running.trace().iter().all(|call| call == "status"));
    remove_background_helper(&running).unwrap();
    assert_eq!(running.calls(), ["uninstall"]);
}

const EXE: &str = "/Applications/cashpilot-desktop.app/Contents/MacOS/CashPilot Desktop";

fn record(dir: &Path, version: &str, exe: &str, pid: i64, started: i64) {
    write_helper_run_record(
        dir,
        &HelperRunRecord {
            version: version.into(),
            exe: exe.into(),
            pid,
            started,
        },
    )
    .unwrap();
}

#[test]
fn the_record_has_go_field_names() {
    let dir = tempfile::tempdir().unwrap();
    record(dir.path(), "4.0.0", EXE, 42, 1_700_000_000_000);
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join(HELPER_RUN_RECORD)).unwrap())
            .unwrap();
    assert_eq!(
        raw,
        serde_json::json!({"version":"4.0.0","exe":EXE,"pid":42,"started":1_700_000_000_000_i64})
    );
    assert!(
        !dir.path().join("helper-version").exists(),
        "the 2.x signal is never written"
    );
}

#[test]
fn helper_is_current_only_for_a_live_process_running_this_exe_at_this_version() {
    let dir = tempfile::tempdir().unwrap();
    let alive = |pid: i64| (pid == 42).then_some(1000);
    let mac = TargetOs::MacOs;
    // No record: a 1.x or 2.x helper, or a helper that never recorded itself.
    assert!(!helper_is_current(dir.path(), EXE, "4.0.0", mac, &alive).unwrap());
    record(dir.path(), "4.0.0", EXE, 42, 1000);
    assert!(helper_is_current(dir.path(), EXE, "4.0.0", mac, &alive).unwrap());
    // An update replaced the file under the running helper.
    assert!(!helper_is_current(dir.path(), EXE, "4.0.1", mac, &alive).unwrap());
    // The user opened another copy.
    assert!(
        !helper_is_current(
            dir.path(),
            "/Users/x/Downloads/CashPilot Desktop",
            "4.0.0",
            mac,
            &alive
        )
        .unwrap()
    );
    // The recorded helper exited and its PID was reused.
    record(dir.path(), "4.0.0", EXE, 42, 999);
    assert!(!helper_is_current(dir.path(), EXE, "4.0.0", mac, &alive).unwrap());
    // Gone.
    record(dir.path(), "4.0.0", EXE, 43, 1000);
    assert!(!helper_is_current(dir.path(), EXE, "4.0.0", mac, &alive).unwrap());
    // A record without a start time or PID never matches.
    record(dir.path(), "4.0.0", EXE, 42, 0);
    assert!(!helper_is_current(dir.path(), EXE, "4.0.0", mac, &alive).unwrap());
    record(dir.path(), "4.0.0", EXE, 0, 1000);
    assert!(!helper_is_current(dir.path(), EXE, "4.0.0", mac, &|_| Some(1000)).unwrap());
    // A torn record is no match, not an error.
    std::fs::write(dir.path().join(HELPER_RUN_RECORD), b"{not json").unwrap();
    assert!(!helper_is_current(dir.path(), EXE, "4.0.0", mac, &alive).unwrap());
}

#[test]
fn same_path_cleans_and_folds_case_only_on_windows() {
    assert!(same_path("/a/./b/../c", "/a/c", TargetOs::Linux));
    assert!(!same_path("/A/c", "/a/c", TargetOs::MacOs));
    assert!(same_path(
        r"C:\Users\X\AppData\Local\Programs\CashPilot Desktop\CashPilot Desktop.exe",
        r"c:\users\x\appdata\local\programs\cashpilot desktop\CASHPILOT DESKTOP.EXE",
        TargetOs::Windows
    ));
}

#[test]
fn replace_older_helper_follows_go() {
    let dir = tempfile::tempdir().unwrap();
    let alive = |pid: i64| (pid == 42).then_some(1000);
    let replaced = RefCell::new(Vec::new());
    let replace = |exe: &str, args: &[String]| {
        replaced
            .borrow_mut()
            .push(format!("{exe} {}", args.join(" ")));
        Ok(())
    };
    let run = |m: &FakeManager, version: &str| {
        replace_older_helper(
            m,
            &replace,
            EXE,
            dir.path(),
            None,
            version,
            TargetOs::MacOs,
            &alive,
        )
    };
    // Never registers a helper that is not there.
    assert!(!run(&FakeManager::default(), "4.0.0").unwrap());
    assert!(replaced.borrow().is_empty());
    // Installed with no record: replace.
    assert!(run(&FakeManager::installed(true), "4.0.0").unwrap());
    assert_eq!(replaced.borrow().as_slice(), [format!("{EXE} --daemon")]);
    // Current: leave it.
    record(dir.path(), "4.0.0", EXE, 42, 1000);
    assert!(!run(&FakeManager::installed(true), "4.0.0").unwrap());
    assert_eq!(replaced.borrow().len(), 1);
    // An older version under the same path: replace.
    assert!(run(&FakeManager::installed(true), "4.0.1").unwrap());
    assert_eq!(replaced.borrow().len(), 2);
    // Another process is changing the registration: skip this open.
    let busy = FakeManager {
        lock_busy: true,
        ..FakeManager::installed(true)
    };
    assert!(!run(&busy, "4.0.2").unwrap());
    assert_eq!(replaced.borrow().len(), 2);
    // An empty exe never replaces (Go `exe == ""`).
    assert!(
        !replace_older_helper(
            &FakeManager::installed(true),
            &replace,
            "",
            dir.path(),
            None,
            "4.0.3",
            TargetOs::MacOs,
            &alive
        )
        .unwrap()
    );
}

#[derive(Default)]
struct Ops {
    log: RefCell<Vec<&'static str>>,
    fail: RefCell<Vec<&'static str>>,
    running_answers: RefCell<Vec<Result<bool, String>>>,
    no_previous: Cell<bool>,
}

impl Ops {
    fn step(&self, name: &'static str) -> Result<(), String> {
        self.log.borrow_mut().push(name);
        if self.fail.borrow().contains(&name) {
            Err(format!("{name} failed"))
        } else {
            Ok(())
        }
    }
}

impl ReplaceOps for Ops {
    fn write_registration(&self, _: &str, _: &[String]) -> Result<(), String> {
        self.step("write")
    }
    fn unload(&self) -> Result<(), String> {
        self.step("unload")
    }
    fn load(&self) -> Result<(), String> {
        self.step("load")
    }
    fn restore_registration(&self) -> Result<bool, String> {
        self.step("restore").map(|()| !self.no_previous.get())
    }
    fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
        self.step("install")
    }
    fn restart(&self) -> Result<(), String> {
        self.step("restart")
    }
    fn stop(&self) -> Result<(), String> {
        self.step("stop")
    }
    fn running(&self) -> Result<bool, String> {
        self.log.borrow_mut().push("running?");
        let mut answers = self.running_answers.borrow_mut();
        if answers.is_empty() {
            Ok(false)
        } else {
            answers.remove(0)
        }
    }
    fn run(&self) -> Result<(), String> {
        self.step("run")
    }
}

fn replace(os: TargetOs, ops: &Ops) -> Result<(), String> {
    let clock = Cell::new(Instant::now());
    let sleep = |d: Duration| clock.set(clock.get() + d);
    let now = || clock.get();
    replace_with(os, ops, EXE, &["--daemon".to_owned()], &sleep, &now)
}

#[test]
fn macos_replace_writes_first_then_unloads_and_loads() {
    let ops = Ops::default();
    replace(TargetOs::MacOs, &ops).unwrap();
    assert_eq!(*ops.log.borrow(), ["write", "unload", "load"]);
    // bootout fails when the job is not loaded, which is fine.
    let ops = Ops::default();
    ops.fail.borrow_mut().push("unload");
    replace(TargetOs::MacOs, &ops).unwrap();
    // A failed load puts the old plist back and loads the previous helper again.
    let ops = Ops::default();
    ops.fail.borrow_mut().push("load");
    let err = replace(TargetOs::MacOs, &ops).unwrap_err();
    assert_eq!(
        *ops.log.borrow(),
        ["write", "unload", "load", "restore", "load"]
    );
    assert!(err.starts_with("load failed"), "{err}");
    let ops = Ops::default();
    ops.fail.borrow_mut().push("restore");
    ops.fail.borrow_mut().push("load");
    let err = replace(TargetOs::MacOs, &ops).unwrap_err();
    assert!(
        err.contains("could not load the previous helper again: restore failed"),
        "{err}"
    );
    // A failed write leaves the running helper loaded.
    let ops = Ops::default();
    ops.fail.borrow_mut().push("write");
    assert!(replace(TargetOs::MacOs, &ops).is_err());
    assert_eq!(*ops.log.borrow(), ["write"]);
}

#[test]
fn macos_replace_skips_reload_when_no_previous_plist_was_restored() {
    let ops = Ops::default();
    ops.no_previous.set(true);
    ops.fail.borrow_mut().push("load");
    let err = replace(TargetOs::MacOs, &ops).unwrap_err();
    assert_eq!(*ops.log.borrow(), ["write", "unload", "load", "restore"]);
    assert_eq!(err, "load failed");
}

#[test]
fn linux_replace_installs_then_restarts() {
    let ops = Ops::default();
    replace(TargetOs::Linux, &ops).unwrap();
    assert_eq!(*ops.log.borrow(), ["install", "restart"]);
    let ops = Ops::default();
    ops.fail.borrow_mut().push("install");
    assert!(replace(TargetOs::Linux, &ops).is_err());
    assert_eq!(*ops.log.borrow(), ["install"]);
}

#[test]
fn windows_replace_stops_waits_installs_and_always_runs() {
    let ops = Ops::default();
    *ops.running_answers.borrow_mut() = vec![Ok(true), Ok(true), Ok(false)];
    replace(TargetOs::Windows, &ops).unwrap();
    assert_eq!(
        *ops.log.borrow(),
        ["stop", "running?", "running?", "running?", "install", "run"]
    );
    // A failed install still starts the task again, and both errors are returned.
    let ops = Ops::default();
    ops.fail.borrow_mut().push("install");
    let err = replace(TargetOs::Windows, &ops).unwrap_err();
    assert!(err.contains("install failed"), "{err}");
    assert_eq!(*ops.log.borrow(), ["stop", "running?", "install", "run"]);
    // An unreadable state goes on, and says so.
    let ops = Ops::default();
    *ops.running_answers.borrow_mut() = vec![Err("COM".into())];
    let err = replace(TargetOs::Windows, &ops).unwrap_err();
    assert!(
        err.contains("could not read the helper task state"),
        "{err}"
    );
    assert_eq!(*ops.log.borrow(), ["stop", "running?", "install", "run"]);
    // A task that never stops is an error after 15 s, and nothing is installed.
    let ops = Ops::default();
    *ops.running_answers.borrow_mut() = (0..100).map(|_| Ok(true)).collect();
    let err = replace(TargetOs::Windows, &ops).unwrap_err();
    assert!(err.contains("did not stop"), "{err}");
    assert!(!ops.log.borrow().contains(&"install"));
}

#[test]
fn the_follow_takes_the_lock_before_it_reads_whether_a_helper_is_installed() {
    let dir = tempfile::tempdir().unwrap();
    let m = FakeManager::installed(true);
    let replace = |_: &str, _: &[String]| Ok(());
    let alive = |_: i64| None;
    assert!(
        replace_older_helper(
            &m,
            &replace,
            EXE,
            dir.path(),
            None,
            "4.0.0",
            TargetOs::MacOs,
            &alive
        )
        .unwrap()
    );
    // A removal that finished before the lock is seen: the lock comes first.
    assert_eq!(m.trace()[..2], ["lock".to_owned(), "status".to_owned()]);
    let busy = FakeManager {
        lock_busy: true,
        ..FakeManager::installed(true)
    };
    assert!(
        !replace_older_helper(
            &busy,
            &replace,
            EXE,
            dir.path(),
            None,
            "4.0.0",
            TargetOs::MacOs,
            &alive
        )
        .unwrap()
    );
    assert_eq!(busy.trace(), ["lock"]);
}

#[test]
fn the_follow_never_moves_a_helper_that_serves_another_data_folder() {
    let dir = tempfile::tempdir().unwrap();
    let replaced = Cell::new(0);
    let replace = |_: &str, _: &[String]| {
        replaced.set(replaced.get() + 1);
        Ok(())
    };
    let alive = |_: i64| None;
    let with = |binding| FakeManager {
        binding: Some(binding),
        ..FakeManager::installed(true)
    };
    let run = |m: &FakeManager| {
        replace_older_helper(
            m,
            &replace,
            EXE,
            dir.path(),
            None,
            "4.0.0",
            TargetOs::MacOs,
            &alive,
        )
    };
    assert!(!run(&with(RegistrationBinding::AnotherFolder("/a".into()))).unwrap());
    assert!(!run(&with(RegistrationBinding::NotRegistered)).unwrap());
    let err = run(&with(RegistrationBinding::Unknown("unreadable".into()))).unwrap_err();
    assert!(err.contains("unreadable"), "{err}");
    assert_eq!(replaced.get(), 0);
    assert!(run(&with(RegistrationBinding::ThisFolder)).unwrap());
    assert_eq!(replaced.get(), 1);
}

#[test]
fn the_launch_agent_plist_is_written_private() {
    assert_eq!(LAUNCH_AGENT_MODE, 0o600);
}

#[cfg(unix)]
#[test]
fn write_atomic_never_keeps_the_mode_of_a_stale_temporary_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.plist");
    let tmp = dir
        .path()
        .join(format!("agent.plist.{}.tmp", std::process::id()));
    std::fs::write(&tmp, "stale").unwrap();
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
    cashpilot_desktop_shell::helper::write_atomic(&path, b"new", 0o600).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
    assert!(!tmp.exists());
}
