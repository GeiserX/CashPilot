//! L20–L22 against Go `app.go:2788-2829` at `9aeb83bc`, and the record of the helper.

use std::path::Path;
use std::sync::Mutex;

use cashpilot_desktop_runtime::helper::{HelperManager, HelperStatus, RegistrationLock};
use cashpilot_desktop_shell::helper::{
    BackgroundHelperStatus, HELPER_RUN_RECORD, HelperRunRecord, background_helper_status,
    install_background_helper, remove_background_helper, write_helper_run_record,
};

#[derive(Default)]
struct FakeManager {
    status: Mutex<HelperStatus>,
    calls: Mutex<Vec<String>>,
    lock_busy: bool,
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

#[cfg(target_os = "macos")]
#[test]
fn install_refuses_a_place_that_does_not_last() {
    for exe in [
        "/private/var/folders/x/T/AppTranslocation/1F/d/CashPilot.app/Contents/MacOS/cp",
        "/usr/bin/true",
    ] {
        let m = FakeManager::default();
        let why = install_background_helper(&m, exe, None).unwrap_err();
        assert!(why.contains("Applications folder"), "{why}");
        assert!(m.calls().is_empty(), "{exe}");
    }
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
    // The takeover sets up this version and leaves that record. Until the new helper has
    // started, nothing says which version ran last.
    assert_eq!(read(&stopped), of("", false));
    // A 4.0 record left behind by a process that is gone hides no running helper.
    record(dir.path(), "4.0.0", EXE, 41, 7);
    assert_eq!(read(&running), of("2.3.0", false));
    record(dir.path(), "4.0.0", EXE, 42, 7);
    assert_eq!(read(&running), of("4.0.0", true));
    assert_eq!(read(&stopped), of("", false));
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
