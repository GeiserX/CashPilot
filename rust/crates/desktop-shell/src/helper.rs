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
//! helper with it. It never registers a helper that is not there.
//!
//! The record is `helper-run.json`, not Go's `helper-version`: the 4.0 takeover reads
//! `helper-version` only to detect a 2.x install and never writes it (C1B-SPEC), so a
//! 4.0 helper records itself under its own name with Go's fields.

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use cashpilot_desktop_runtime::helper::{
    HelperManager, RegistrationBinding, RegistrationLock, helper_args, read_helper_record,
};
use cashpilot_desktop_runtime::paths::TargetOs;
use serde::{Deserialize, Serialize};

/// The file in the data folder where a running 4.0 helper records who it is.
pub const HELPER_RUN_RECORD: &str = "helper-run.json";

/// How long a Windows replace waits for the old task to stop (Go `agent_windows.go:113`).
pub const WINDOWS_STOP_WAIT: Duration = Duration::from_secs(15);
/// How often it looks (Go `agent_windows.go:113`).
pub const WINDOWS_STOP_POLL: Duration = Duration::from_millis(500);

/// The mode of the LaunchAgent plist the follow writes. A preserved
/// `EnvironmentVariables` block can hold credentials, and launchd loads a LaunchAgent
/// the user owns at 0600. Go wrote 0644 (`agent_darwin.go:63`).
pub const LAUNCH_AGENT_MODE: u32 = 0o600;

/// Replaces the running helper with `exe` and its arguments (see [`replace_with`]).
pub type ReplaceFn<'a> = &'a dyn Fn(&str, &[String]) -> Result<(), String>;

const LOCK_BUSY: &str =
    "another CashPilot process is changing the background helper; try again in a moment";

/// The `BackgroundHelperStatus` answer, Go `bgservice.Status` with its JSON names, and
/// which version the installed helper is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundHelperStatus {
    pub installed: bool,
    pub running: bool,
    pub label: String,
    /// The version of the installed helper, or `""` when it is not known.
    pub version: String,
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
/// to `window_version`. It only reads.
pub fn background_helper_status(
    manager: &dyn HelperManager,
    app_dir: &Path,
    window_version: &str,
    process_start: &dyn Fn(i64) -> Option<i64>,
) -> Result<BackgroundHelperStatus, String> {
    let st = manager.status()?;
    let version = if st.installed {
        helper_version(app_dir, st.running, process_start).unwrap_or_default()
    } else {
        String::new()
    };
    Ok(BackgroundHelperStatus {
        installed: st.installed,
        running: st.running,
        label: st.label,
        same_version: !version.is_empty() && version == window_version,
        version,
    })
}

/// The version that a helper of this folder wrote down when it started: a 4.0 one in
/// [`HELPER_RUN_RECORD`], a 2.x one in `helper-version`. A running helper is described
/// only by the record of its own live process, because an old record can be left behind.
fn helper_version(
    app_dir: &Path,
    running: bool,
    process_start: &dyn Fn(i64) -> Option<i64>,
) -> Option<String> {
    let new = std::fs::read(app_dir.join(HELPER_RUN_RECORD)).ok();
    let new = new.and_then(|data| serde_json::from_slice::<HelperRunRecord>(&data).ok());
    let old = read_helper_record(app_dir).map(|r| HelperRunRecord {
        version: r.version,
        exe: r.exe,
        pid: i64::from(r.pid),
        started: r.started,
    });
    let live = |r: &HelperRunRecord| {
        r.pid > 0 && r.started != 0 && process_start(r.pid) == Some(r.started)
    };
    let mut records = [new, old].into_iter().flatten();
    let record = records.find(|r| !running || live(r))?;
    Some(record.version)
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

/// The service-manager steps a replace takes. Each OS runs them in Go's order.
pub trait ReplaceOps {
    /// macOS: write the LaunchAgent plist for `exe` (a temporary file renamed in).
    fn write_registration(&self, exe: &str, args: &[String]) -> Result<(), String>;
    /// macOS: `launchctl bootout`; failing because the job is not loaded is fine.
    fn unload(&self) -> Result<(), String>;
    /// macOS: `launchctl bootstrap`, falling back to `load -w`.
    fn load(&self) -> Result<(), String>;
    /// macOS: put back the plist [`ReplaceOps::write_registration`] replaced (or remove
    /// the new one when there was none), after the new job failed to load.
    /// Returns `Ok(true)` when a previous registration was restored and should be loaded
    /// again, or `Ok(false)` when there was no predecessor to load.
    fn restore_registration(&self) -> Result<bool, String>;
    /// Linux and Windows: register `exe` (unit plus enable, or the task XML).
    fn install(&self, exe: &str, args: &[String]) -> Result<(), String>;
    /// Linux: `systemctl --user restart`.
    fn restart(&self) -> Result<(), String>;
    /// Windows: `schtasks /end`.
    fn stop(&self) -> Result<(), String>;
    /// Windows: whether the task's state is running.
    fn running(&self) -> Result<bool, String>;
    /// Windows: `schtasks /run`.
    fn run(&self) -> Result<(), String>;
}

/// Register `exe` and make the running helper be that file: Go's per-OS `Replace`.
///
/// - macOS (`agent_darwin.go` `Replace`): write the plist first, so a failed write
///   leaves the running helper loaded; unload, which stops the old process (launchd
///   keeps the program of a loaded job); load again, and RunAtLoad starts the new file.
///   When that load fails, the old plist goes back and is loaded again, so the
///   previous helper keeps running. Go returned the load error with no helper loaded.
/// - Linux (`agent_linux.go` `Replace`): install, then restart the unit.
/// - Windows (`agent_windows.go` `Replace`): stop the task and wait up to 15 s for it
///   to stop; install; run it again even when the install failed, so the helper is
///   never left stopped.
pub fn replace_with(
    os: TargetOs,
    ops: &dyn ReplaceOps,
    exe: &str,
    args: &[String],
    sleep: &dyn Fn(Duration),
    now: &dyn Fn() -> Instant,
) -> Result<(), String> {
    match os {
        TargetOs::MacOs => {
            ops.write_registration(exe, args)?;
            let _ = ops.unload();
            let Err(load_err) = ops.load() else {
                return Ok(());
            };
            match ops.restore_registration() {
                Ok(true) => match ops.load() {
                    Ok(()) => Err(format!("{load_err}; the previous helper was loaded again")),
                    Err(back) => Err(format!(
                        "{load_err}; could not load the previous helper again: {back}"
                    )),
                },
                Ok(false) => Err(load_err),
                Err(back) => Err(format!(
                    "{load_err}; could not load the previous helper again: {back}"
                )),
            }
        }
        TargetOs::Linux => {
            ops.install(exe, args)?;
            ops.restart()
                .map_err(|e| format!("systemctl --user restart: {e}"))
        }
        TargetOs::Windows => {
            let _ = ops.stop();
            let mut query_err = None;
            let deadline = now() + WINDOWS_STOP_WAIT;
            loop {
                match ops.running() {
                    Err(e) => {
                        query_err = Some(format!("could not read the helper task state: {e}"));
                        break;
                    }
                    Ok(false) => break,
                    Ok(true) => {}
                }
                if now() > deadline {
                    return Err("the helper task CashPilot\\Helper did not stop".to_owned());
                }
                sleep(WINDOWS_STOP_POLL);
            }
            let joined = |parts: Vec<String>| -> Result<(), String> {
                if parts.is_empty() {
                    Ok(())
                } else {
                    Err(parts.join("\n"))
                }
            };
            if let Err(install_err) = ops.install(exe, args) {
                let mut parts: Vec<String> = query_err.into_iter().collect();
                parts.push(install_err);
                if let Err(run_err) = ops.run() {
                    parts.push(format!("schtasks /run: {run_err}"));
                }
                return joined(parts);
            }
            let mut parts: Vec<String> = query_err.into_iter().collect();
            if let Err(run_err) = ops.run() {
                parts.push(format!("schtasks /run: {run_err}"));
            }
            joined(parts)
        }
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
    if helper_is_current(app_dir, exe, version, os, process_start)? {
        return Ok(false);
    }
    replace(exe, &helper_args(custom_data_dir))?;
    Ok(true)
}

/// Windows `CREATE_NO_WINDOW` (Go sets it on the window's Task Scheduler calls,
/// `agent_windows.go:149,167`): the GUI process starts a console program without
/// flashing an empty console window.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A command that opens no console window on Windows; unchanged elsewhere.
pub fn no_console(mut cmd: std::process::Command) -> std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = &mut cmd;
    cmd
}

/// The live [`ReplaceOps`] for this OS, on B17c's [`HelperManager`] and the same
/// commands and files Go uses.
pub struct OsReplaceOps<'a> {
    pub manager: &'a dyn HelperManager,
    pub app_dir: PathBuf,
    /// The plist the last write replaced: `Some(None)` when there was none.
    previous: std::cell::RefCell<Option<Option<String>>>,
}

impl<'a> OsReplaceOps<'a> {
    pub fn new(manager: &'a dyn HelperManager, app_dir: PathBuf) -> Self {
        Self {
            manager,
            app_dir,
            previous: std::cell::RefCell::new(None),
        }
    }
}

#[cfg(target_os = "macos")]
impl OsReplaceOps<'_> {
    fn plist_path() -> Result<PathBuf, String> {
        let home = std::env::var("HOME").map_err(|_| "HOME not set".to_owned())?;
        Ok(Path::new(&home)
            .join("Library")
            .join("LaunchAgents")
            .join(format!(
                "{}.plist",
                cashpilot_desktop_runtime::helper::DEFAULT_LABEL
            )))
    }

    #[allow(unsafe_code)]
    fn uid() -> String {
        // SAFETY: getuid has no preconditions and cannot fail.
        unsafe { libc::getuid() }.to_string()
    }

    fn launchctl(args: &[&str]) -> Result<(), String> {
        let out = std::process::Command::new("launchctl")
            .args(args)
            .output()
            .map_err(|e| format!("launchctl: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
        }
    }
}

impl ReplaceOps for OsReplaceOps<'_> {
    fn write_registration(&self, exe: &str, args: &[String]) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            use cashpilot_desktop_runtime::helper::{
                DEFAULT_LABEL, try_render_launch_agent_plist_preserving_env,
            };
            let plist = Self::plist_path()?;
            let logs = self.app_dir.join("logs");
            std::fs::create_dir_all(&logs).map_err(|e| format!("create log dir: {e}"))?;
            if let Some(parent) = plist.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create LaunchAgents dir: {e}"))?;
            }
            let existing = match std::fs::read_to_string(&plist) {
                Ok(s) => Some(s),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(format!("read plist: {e}")),
            };
            let content = try_render_launch_agent_plist_preserving_env(
                DEFAULT_LABEL,
                exe,
                args,
                &logs.join("helper.out.log").to_string_lossy(),
                &logs.join("helper.err.log").to_string_lossy(),
                existing.as_deref(),
            )?;
            *self.previous.borrow_mut() = Some(existing);
            write_atomic(&plist, content.as_bytes(), LAUNCH_AGENT_MODE)
                .map_err(|e| format!("write plist: {e}"))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (exe, args, &self.app_dir);
            Err("a LaunchAgent exists only on macOS".to_owned())
        }
    }

    fn unload(&self) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let target = format!(
                "gui/{}/{}",
                Self::uid(),
                cashpilot_desktop_runtime::helper::DEFAULT_LABEL
            );
            Self::launchctl(&["bootout", &target])
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err("launchctl exists only on macOS".to_owned())
        }
    }

    fn load(&self) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let plist = Self::plist_path()?;
            let plist = plist.to_string_lossy();
            let domain = format!("gui/{}", Self::uid());
            match Self::launchctl(&["bootstrap", &domain, &plist]) {
                Ok(()) => Ok(()),
                Err(first) => Self::launchctl(&["load", "-w", &plist]).map_err(|second| {
                    format!(
                        "launchctl bootstrap failed ({first}) and load -w fallback failed ({second})"
                    )
                }),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err("launchctl exists only on macOS".to_owned())
        }
    }

    fn restore_registration(&self) -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        {
            let plist = Self::plist_path()?;
            match self.previous.borrow().as_ref() {
                None => Ok(false),
                Some(Some(old)) => write_atomic(&plist, old.as_bytes(), LAUNCH_AGENT_MODE)
                    .map(|()| true)
                    .map_err(|e| format!("put back the plist: {e}")),
                Some(None) => match std::fs::remove_file(&plist) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        Err(format!("remove the new plist: {e}"))
                    }
                    _ => Ok(false),
                },
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = &self.previous;
            Err("a LaunchAgent exists only on macOS".to_owned())
        }
    }

    fn install(&self, exe: &str, args: &[String]) -> Result<(), String> {
        self.manager.install(exe, args)
    }

    fn restart(&self) -> Result<(), String> {
        let out = std::process::Command::new("systemctl")
            .args([
                "--user",
                "restart",
                cashpilot_desktop_runtime::helper::LINUX_UNIT_NAME,
            ])
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
        }
    }

    fn stop(&self) -> Result<(), String> {
        self.manager.stop()
    }

    fn running(&self) -> Result<bool, String> {
        self.manager.status().map(|st| st.running)
    }

    fn run(&self) -> Result<(), String> {
        let out = no_console(std::process::Command::new("schtasks"))
            .args([
                "/run",
                "/tn",
                cashpilot_desktop_runtime::helper::WINDOWS_TASK_NAME,
            ])
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout).trim(),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
}

/// L23 for the window (Go `keepHelperOnThisCopy`): replace an older helper with this
/// copy. Returns what to log; a failure leaves the helper running as it did before.
pub fn keep_helper_on_this_copy(
    manager: &dyn HelperManager,
    app_dir: &Path,
    custom_data_dir: Option<&Path>,
    version: &str,
) -> Option<String> {
    let exe = std::env::current_exe().ok()?.display().to_string();
    let os = TargetOs::current();
    let ops = OsReplaceOps::new(manager, app_dir.to_path_buf());
    let replace = |exe: &str, args: &[String]| {
        replace_with(os, &ops, exe, args, &std::thread::sleep, &Instant::now)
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
