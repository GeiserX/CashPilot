//! L20–L23: the background helper bindings and keeping the helper on the copy that
//! was opened.
//!
//! L20–L22 port CashPilot-Desktop `app.go:2788-2829` (`InstallBackgroundHelper`,
//! `RemoveBackgroundHelper`, `BackgroundHelperStatus`) onto B17c's
//! [`HelperManager`]. Two deliberate differences from Go, both from the 4.0 proposal:
//! the helper gets `--data-dir` when a custom data folder is active (§7 #25, through
//! [`helper_args`]), and every change takes the account-wide registration lock that
//! the takeover takes, so a click in Settings never races a takeover rewrite.
//!
//! L23 ports `helper_follow.go`. An update replaces the file under a running helper
//! on macOS and Linux, and the old process keeps running until the next sign-in; a
//! user who moves from the portable exe to the installed app leaves the task on the
//! old copy. So each time the window opens it reads the record the running helper
//! wrote when it started, and unless a live process matches that record and runs this
//! executable at this version, it registers this copy again and replaces the running
//! helper with it. It never registers a helper that is not there, and it never moves the
//! registration of an earlier version: only a takeover does, after it has stopped that
//! version and copied the data. The helper that runs is proven and stopped the way the takeover
//! does it, and one that the user has turned off in the system stays off.
//!
//! The record is `helper-run.json`, not Go's `helper-version`: the 4.0 takeover reads
//! `helper-version` only to detect a 2.x install and never writes it (C1B-SPEC), so a
//! 4.0 helper records itself under its own name with Go's fields.

use std::path::{Component, Path, PathBuf};

use cashpilot_desktop_runtime::config::current_env_map_for_cli;
use cashpilot_desktop_runtime::handover::replace::replace_own_helper;
use cashpilot_desktop_runtime::helper::{
    HelperManager, RegistrationBinding, RegistrationLock, helper_args,
};
use cashpilot_desktop_runtime::keychain::OsKeychain;
use cashpilot_desktop_runtime::paths::TargetOs;
use cashpilot_desktop_runtime::takeover::{
    CallerRole, OsHelperRegistrar, OsProcessTable, SystemClock, TakeoverContext, is_program_of_ours,
};
use serde::{Deserialize, Serialize};

/// The file in the data folder where a running 4.0 helper records who it is.
pub const HELPER_RUN_RECORD: &str = "helper-run.json";

/// Replaces the running helper with `exe` and its arguments (see [`replace_own_helper`]).
/// `false`: the user has turned the helper off in the system, and nothing was done.
pub type ReplaceFn<'a> = &'a dyn Fn(&str, &[String]) -> Result<bool, String>;

const LOCK_BUSY: &str =
    "another CashPilot process is changing the background helper; try again in a moment";

/// The `BackgroundHelperStatus` answer, Go `bgservice.Status` with its JSON names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundHelperStatus {
    pub installed: bool,
    pub running: bool,
    pub label: String,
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
    let _lock = take_lock(manager)?;
    manager.install(exe, &helper_args(custom_data_dir))
}

/// L21: unregister the login helper and remove its backing file. Removing an absent
/// helper is not an error.
pub fn remove_background_helper(manager: &dyn HelperManager) -> Result<(), String> {
    let _lock = take_lock(manager)?;
    manager.uninstall()
}

/// L22: whether the login helper is installed and running.
pub fn background_helper_status(
    manager: &dyn HelperManager,
) -> Result<BackgroundHelperStatus, String> {
    let st = manager.status()?;
    Ok(BackgroundHelperStatus {
        installed: st.installed,
        running: st.running,
        label: st.label,
    })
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

/// Record the running helper (Go `writeHelperRecord`). The daemon calls it first, so
/// a window that opens during the start does not take a starting helper for an old one.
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

/// A live process's start time in ms, or `None` when it is gone or unreadable.
pub fn live_process_start(pid: i64) -> Option<i64> {
    use cashpilot_desktop_runtime::process_probe::{LiveProcessProbe, probe_pid};
    let pid = i32::try_from(pid).ok()?;
    match probe_pid(pid) {
        LiveProcessProbe::Alive(id) => Some(id.create_time_ms),
        LiveProcessProbe::Unreadable { create_time_ms, .. } => create_time_ms,
        LiveProcessProbe::NotFound => None,
    }
}

/// Whether a live helper process runs `exe` at `version`, according to the record in
/// `app_dir` (Go `helperIsCurrent`). `process_start` reads a live process's start time.
pub fn helper_is_current(
    app_dir: &Path,
    exe: &str,
    version: &str,
    os: TargetOs,
    process_start: &dyn Fn(i64) -> Option<i64>,
) -> Result<bool, String> {
    let data = match std::fs::read(app_dir.join(HELPER_RUN_RECORD)) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.to_string()),
    };
    let Ok(rec) = serde_json::from_slice::<HelperRunRecord>(&data) else {
        return Ok(false);
    };
    if rec.pid <= 0 || rec.started == 0 {
        return Ok(false);
    }
    if rec.version != version || !same_path(&rec.exe, exe, os) {
        return Ok(false);
    }
    Ok(process_start(rec.pid) == Some(rec.started))
}

/// Lexical `filepath.Clean`: drop `.` parts and fold `..` into its parent.
fn clean(p: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in Path::new(p).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Compare two executable paths the way the OS does: Windows paths are not
/// case-sensitive (Go `samePath`).
pub fn same_path(a: &str, b: &str, os: TargetOs) -> bool {
    let (a, b) = (clean(a), clean(b));
    if os == TargetOs::Windows {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// Register `exe` as the helper and replace the running one, unless the helper
/// already runs `exe` at `version`. Reports whether it replaced it. It never registers
/// a helper that is not there: that stays the user's choice in Settings (Go
/// `replaceOlderHelper`). A registration lock held by another process skips this
/// open; the next one tries again.
#[allow(clippy::too_many_arguments)]
pub fn replace_older_helper(
    manager: &dyn HelperManager,
    replace: ReplaceFn<'_>,
    exe: &str,
    app_dir: &Path,
    custom_data_dir: Option<&Path>,
    version: &str,
    os: TargetOs,
    process_start: &dyn Fn(i64) -> Option<i64>,
) -> Result<bool, String> {
    if exe.is_empty() {
        return Ok(false);
    }
    // The lock comes first: a removal that finished while this open was looking must
    // be seen, or the follow would register the removed helper again.
    let Some(_lock) = manager.try_lock_registration()? else {
        return Ok(false);
    };
    let st = manager.status()?;
    if !st.installed {
        return Ok(false);
    }
    // One registration serves the whole OS account. A window for another data folder
    // never moves it: that stays an explicit choice (takeover or Settings).
    match manager.registration_binding(app_dir)? {
        Some(RegistrationBinding::AnotherFolder(_) | RegistrationBinding::NotRegistered) => {
            return Ok(false);
        }
        Some(RegistrationBinding::Unknown(why)) => {
            return Err(format!(
                "could not tell which data folder the helper serves: {why}"
            ));
        }
        Some(RegistrationBinding::ThisFolder) | None => {}
    }
    if let Some(registered) = manager.registered_exe()?
        && !is_program_of_ours(app_dir, &registered, exe, os)?
    {
        return Err(format!(
            "it starts {registered}, a program of an earlier version; the next start of CashPilot takes it over"
        ));
    }
    if helper_is_current(app_dir, exe, version, os, process_start)? {
        return Ok(false);
    }
    replace(exe, &helper_args(custom_data_dir))
}

/// L23 for the window (Go `keepHelperOnThisCopy`): replace an older helper with this
/// copy. Returns what to log.
pub fn keep_helper_on_this_copy(
    manager: &dyn HelperManager,
    app_dir: &Path,
    custom_data_dir: Option<&Path>,
    version: &str,
) -> Option<String> {
    let exe = std::env::current_exe().ok()?.display().to_string();
    let os = TargetOs::current();
    let replace = |exe: &str, args: &[String]| {
        let env = current_env_map_for_cli(custom_data_dir)?;
        let processes = OsProcessTable::new();
        let registrar = OsHelperRegistrar::new(app_dir);
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            os,
            app_dir,
            custom_data_dir,
            &env,
            std::process::id(),
            OsProcessTable::current_parent_pid(),
            exe,
            processes.current_start_time_ms()?,
            &processes,
            &registrar,
            &OsKeychain,
            &SystemClock,
        );
        replace_own_helper(&ctx, &registrar, &registrar, args)
    };
    match replace_older_helper(
        manager,
        &replace,
        &exe,
        app_dir,
        custom_data_dir,
        version,
        os,
        &live_process_start,
    ) {
        Err(err) => Some(format!(
            "background helper: could not move it to this copy: {err}"
        )),
        Ok(true) => Some(format!(
            "background helper: now runs this copy, version {version:?}"
        )),
        Ok(false) => None,
    }
}
