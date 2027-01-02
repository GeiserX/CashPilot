//! L20–L22: the background helper bindings, and the record of the helper that runs.
//!
//! They port CashPilot-Desktop `app.go:2788-2829` (`InstallBackgroundHelper`,
//! `RemoveBackgroundHelper`, `BackgroundHelperStatus`) onto B17c's
//! [`HelperManager`]. Two deliberate differences from Go, both from the 4.0 proposal:
//! the helper gets `--data-dir` when a custom data folder is active (§7 #25, through
//! [`helper_args`]), and every change takes the account-wide registration lock that
//! the takeover takes, so a click in Settings never races a takeover rewrite.
//!
//! An update never stops a helper of this version or a later one: it keeps running until the
//! next sign-in. `rust/PLAN.md` says what comes before the first update of 4.0.
//!
//! The record is `helper-run.json`, not Go's `helper-version`: the 4.0 takeover reads
//! `helper-version` only to detect a 2.x install and never writes it (C1B-SPEC), so a
//! 4.0 helper records itself under its own name with Go's fields.

use std::path::Path;

use cashpilot_desktop_runtime::crypto::read_regular_file_nonblocking;
use cashpilot_desktop_runtime::helper::{
    HelperManager, RegistrationLock, helper_args, is_on_a_disk_image, is_temporary_place,
    read_helper_record,
};
use cashpilot_desktop_runtime::paths::TargetOs;
use cashpilot_desktop_runtime::takeover::{HelperRegistrar, OsHelperRegistrar, same_path};
use serde::{Deserialize, Serialize};

/// The file in the data folder where a running 4.0 helper records who it is.
pub const HELPER_RUN_RECORD: &str = "helper-run.json";

const LOCK_BUSY: &str =
    "another CashPilot Club process is changing the background helper; try again in a moment";

/// The `BackgroundHelperStatus` answer, Go `bgservice.Status` with its JSON names, and
/// which version the installed helper is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundHelperStatus {
    pub installed: bool,
    pub running: bool,
    pub label: String,
    /// The version of the running helper, `""` when it is not known, and `None` when this
    /// system does not read it.
    pub version: Option<String>,
    /// Whether that is the version of this window. Never true for an unknown version.
    pub same_version: bool,
}

fn take_lock(manager: &dyn HelperManager) -> Result<RegistrationLock, String> {
    manager
        .try_lock_registration()?
        .ok_or_else(|| LOCK_BUSY.to_owned())
}

/// L20: register `exe` as the per-user login helper that runs it with `--daemon`
/// (and `--data-dir` for a custom folder). Always a user action, never at startup.
pub fn install_background_helper(
    manager: &dyn HelperManager,
    exe: &str,
    custom_data_dir: Option<&Path>,
) -> Result<(), String> {
    if exe.is_empty() {
        return Err("resolve executable path: empty".to_owned());
    }
    if is_temporary_place(TargetOs::current(), exe) || is_on_a_disk_image(exe) {
        return Err(format!(
            "CashPilot Club will not stay in {exe}. Move it to the Applications folder first"
        ));
    }
    let _lock = take_lock(manager)?;
    manager.install(exe, &helper_args(custom_data_dir))
}

/// L21: unregister the login helper and remove its backing file. Removing an absent
/// helper is not an error.
pub fn remove_background_helper(manager: &dyn HelperManager) -> Result<(), String> {
    let _lock = take_lock(manager)?;
    manager.uninstall()
}

/// L22: whether the login helper is installed and running, and which version it is next
/// to `window_version`. `registered` is [`registered_program`], or `None` where
/// that is not read. It only reads.
pub fn background_helper_status(
    manager: &dyn HelperManager,
    app_dir: &Path,
    window_version: &str,
    process_start: &dyn Fn(i64) -> Option<i64>,
    registered: Option<&dyn Fn() -> Option<String>>,
) -> Result<BackgroundHelperStatus, String> {
    let st = manager.status()?;
    let version = registered.map(|registered| {
        let running = st.installed && st.running;
        let version = running.then(|| running_version(app_dir, process_start, registered));
        version.flatten().unwrap_or_default()
    });
    Ok(BackgroundHelperStatus {
        installed: st.installed,
        running: st.running,
        label: st.label,
        same_version: version
            .as_deref()
            .is_some_and(|v| !v.is_empty() && v == window_version),
        version,
    })
}

/// The version that the running helper of this folder wrote down when it started: a 4.0 one
/// in [`HELPER_RUN_RECORD`], a 2.x one in `helper-version`. Only the record of a live process
/// counts. The takeover leaves the old record in place, so for a helper that has not started
/// yet it would name the version that was replaced.
///
/// A 4.0 helper records itself before it knows whether it may work on the folder. So the
/// record must also name the registered program, and a 2.x helper that still runs comes first.
fn running_version(
    app_dir: &Path,
    process_start: &dyn Fn(i64) -> Option<i64>,
    registered: &dyn Fn() -> Option<String>,
) -> Option<String> {
    let new = read_regular_file_nonblocking(&app_dir.join(HELPER_RUN_RECORD)).ok();
    let new = new.and_then(|data| serde_json::from_str::<HelperRunRecord>(&data).ok());
    let old = read_helper_record(app_dir).map(|r| HelperRunRecord {
        version: r.version,
        exe: r.exe,
        pid: i64::from(r.pid),
        started: r.started,
    });
    let live = |r: &HelperRunRecord| {
        r.pid > 0 && r.started != 0 && process_start(r.pid) == Some(r.started)
    };
    let mut records = [old, new].into_iter().flatten().filter(live).peekable();
    records.peek()?;
    let program = registered()?;
    records
        .find(|record| same_program(&record.exe, &program))
        .map(|record| record.version)
}

/// Whether two paths name one program, also through a link or in another letter case.
fn same_program(a: &str, b: &str) -> bool {
    let real = |path: &str| std::fs::canonicalize(path).ok();
    same_path(a, b, TargetOs::current()) || real(a).is_some_and(|a| Some(a) == real(b))
}

/// Whether [`registered_program`] is read. Not on Windows: each look at the scheduled task
/// starts a PowerShell there.
pub const READS_REGISTERED_PROGRAM: bool = !cfg!(windows);

/// The program that the login helper is registered with.
pub fn registered_program(app_dir: &Path) -> Option<String> {
    let registrar = OsHelperRegistrar::new(app_dir);
    registrar.registered_exe().ok().flatten()
}

/// Which process the running helper is and what it runs (Go `helperRecord`). The PID
/// with its start time names one process: a record left by a helper that has since
/// exited matches no live process.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperRunRecord {
    pub version: String,
    pub exe: String,
    pub pid: i64,
    /// Process start time, ms since the epoch.
    pub started: i64,
}

/// Record the running helper (Go `writeHelperRecord`). It calls it first,
/// so a later version can read which program works on the folder.
pub fn write_helper_run_record(app_dir: &Path, record: &HelperRunRecord) -> Result<(), String> {
    std::fs::create_dir_all(app_dir).map_err(|e| format!("could not record itself: {e}"))?;
    let bytes = serde_json::to_vec(record).map_err(|e| e.to_string())?;
    write_atomic(&app_dir.join(HELPER_RUN_RECORD), &bytes, 0o600)
        .map_err(|e| format!("could not record itself: {e}"))
}

/// Write a temporary file next to `path` and rename it into place, so a failed write
/// (a full disk) never leaves a truncated file (Go `agent_darwin.go` `writePlist`).
/// `mode` is the Unix permission of the new file.
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(tmp_name);
    let res = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        // A stale temporary file would keep its old, possibly wider, mode.
        let _ = std::fs::remove_file(&tmp);
        opts.create_new(true);
        let mut f = opts.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// A live process's start time in ms, or `None` when it is gone or unreadable.
pub fn live_process_start(pid: i64) -> Option<i64> {
    use cashpilot_desktop_runtime::process_probe::{LiveProcessProbe, look_at_pid};
    match look_at_pid(i32::try_from(pid).ok()?) {
        LiveProcessProbe::Alive(id) => Some(id.create_time_ms),
        LiveProcessProbe::Unreadable { create_time_ms, .. } => create_time_ms,
        LiveProcessProbe::NotFound => None,
    }
}

/// The record for this process, with `version`.
pub fn this_process_record(version: &str) -> Result<HelperRunRecord, String> {
    let exe = std::env::current_exe().map_err(|e| format!("could not record itself: {e}"))?;
    Ok(HelperRunRecord {
        version: version.to_owned(),
        exe: exe.display().to_string(),
        pid: i64::from(std::process::id()),
        // Go keeps 0 when the start time cannot be read; such a record never matches.
        started: cashpilot_desktop_runtime::process_probe::current_start_time_ms().unwrap_or(0),
    })
}
