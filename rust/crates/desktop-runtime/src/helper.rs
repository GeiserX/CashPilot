//! Background helper (`--daemon`) registration, rendering, verified stop-and-wait,
//! and one-shot daemon-to-window handoff (C1, §3.7, §5.1 step 1, §7 #25, matrix rows 24 & 26).
//!
//! Frozen OS identifiers matching Go `internal/bgservice`:
//! - macOS LaunchAgent label: `cloud.cashpilot.desktop.helper`
//! - Windows Scheduled Task:  `CashPilot\Helper`
//! - Linux systemd user unit: `cashpilot-helper.service`

use crate::crypto::write_private_atomic;
use crate::lock_wait::HeldLock;
use crate::paths::TargetOs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const DEFAULT_LABEL: &str = "cloud.cashpilot.desktop.helper";
pub const WINDOWS_TASK_NAME: &str = r"CashPilot\Helper";
pub const LINUX_UNIT_NAME: &str = "cashpilot-helper.service";
pub const HELPER_RECORD_FILE: &str = "helper-version";
pub const HELPER_DESCRIPTION: &str =
    "CashPilot Club Desktop background helper (native earner supervisor)";

/// Who has the lock of the helper: its version, program, process and start time.
pub const HELPER_RUN_RECORD: &str = "helper-run.json";

pub const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_STOP_POLL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperRecord {
    pub version: String,
    pub exe: String,
    pub pid: u32,
    pub started: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HelperStatus {
    pub installed: bool,
    pub running: bool,
    pub label: String,
}

/// Abstraction over the OS service manager so tests on any OS can verify
/// stopping the 2.x helper, waiting for stop, rejecting self-stop, uninstalling,
/// and re-registering with `--data-dir`.
pub trait HelperManager {
    fn status(&self) -> Result<HelperStatus, String>;
    fn stop(&self) -> Result<(), String>;
    fn uninstall(&self) -> Result<(), String>;
    fn install(&self, exec_path: &str, args: &[String]) -> Result<(), String>;

    /// Query helper status bounded by the caller's remaining deadline.
    fn status_with_timeout(&self, _timeout: Duration) -> Result<HelperStatus, String> {
        self.status()
    }

    /// Stop the helper bounded by the caller's remaining deadline.
    fn stop_with_timeout(&self, _timeout: Duration) -> Result<(), String> {
        self.stop()
    }

    /// The helper that the service manager runs now. `None`: it runs none, or nobody can say which.
    fn running_helper(&self, _timeout: Duration) -> Result<Option<RunningHelper>, String> {
        Ok(None)
    }

    /// Try to take the account-wide registration lock ([`try_lock_registration_at`]);
    /// `Ok(None)` while another process holds it. Test doubles that do not model it
    /// get an empty guard.
    fn try_lock_registration(&self) -> Result<Option<RegistrationLock>, String> {
        Ok(Some(RegistrationLock::unmodelled()))
    }

    /// Which data folder the registered helper serves, compared with `app_dir`. The OS
    /// manager always reads the registration or fails, and corrects it by what the
    /// service manager has loaded ([`crate::takeover::effective_registration_binding`]). `Ok(None)` is for test doubles
    /// that do not model a registration.
    fn registration_binding(&self, _app_dir: &Path) -> Result<Option<RegistrationBinding>, String> {
        Ok(None)
    }

    /// The program that the registration starts, when it is another copy than this one and it is
    /// there ([`another_copy`]). Only Windows looks: there the uninstaller of the installed
    /// program runs the cleanup, and the portable one uses the same data folder.
    fn registered_to_another_copy(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
}

/// `registered`, when it is a program that is there and not `this` one. A program that is gone can
/// start nothing. An error: nobody can say, such as while its drive does not answer.
pub fn another_copy(registered: Option<String>, this: &Path) -> Result<Option<String>, String> {
    let Some(program) = registered else {
        return Ok(None);
    };
    let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let path = Path::new(program.trim_matches('"'));
    let real = match fs::canonicalize(path) {
        Ok(real) => real,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(e) => return Err(failed(path, e)),
    };
    let is_program = fs::metadata(&real).map_err(|e| failed(path, e))?.is_file();
    let own = fs::canonicalize(this).map_err(|e| failed(this, e))?;
    Ok((is_program && real != own).then_some(program))
}

/// What a service manager says about the helper that it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunningHelper {
    Process(u32),
    /// Windows does not name the process of a task, only the program that the task starts.
    Program(String),
}

/// Whether the account's helper registration (one per OS account) serves a data folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationBinding {
    /// No helper is registered.
    NotRegistered,
    /// The registration is proven to serve this folder.
    ThisFolder,
    /// The registration is proven to serve another folder (named in the text).
    AnotherFolder(String),
    /// The registration's folder cannot be established; the text says why.
    Unknown(String),
}

/// The account-wide lock that serializes every change to the helper registration (the
/// LaunchAgent, the systemd user unit, the scheduled task) across data folders. The
/// per-folder `.takeover.lock` cannot do this: all folders of one account share one
/// registration. Takers hold their folder's lock first, then this one, so two folders
/// never wait on each other in opposite order. The lock is released when this drops.
#[derive(Debug)]
pub struct RegistrationLock {
    _file: Option<HeldLock>,
}

impl RegistrationLock {
    /// A guard for test doubles that do not model the lock.
    pub fn unmodelled() -> Self {
        Self { _file: None }
    }
}

/// Try to take the registration lock at `path` (created with its folder when missing).
/// `Ok(None)` while another process holds it.
pub fn try_lock_registration_at(path: &Path) -> Result<Option<RegistrationLock>, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let file = crate::crypto::open_regular_lock_file(path, true)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(RegistrationLock {
            _file: Some(HeldLock::of(file)),
        })),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(format!("cannot lock {}: {e}", path.display())),
    }
}

/// Where this account's registration lock lives: beside the LaunchAgent plist or the
/// systemd unit (a hidden file, which launchd and systemd skip), or in the user's local
/// application data on Windows. It depends on the account only, never on a data folder.
pub fn registration_lock_path() -> Result<PathBuf, String> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME")
            .map_err(|_| "HOME not set while locating the helper registration lock".to_owned())?;
        Ok(Path::new(&home)
            .join("Library")
            .join("LaunchAgents")
            .join(format!(".{DEFAULT_LABEL}.registration.lock")))
    }
    #[cfg(target_os = "windows")]
    {
        let local = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("USERPROFILE")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .map(|p| format!("{p}\\AppData\\Local"))
            })
            .ok_or_else(|| {
                "LOCALAPPDATA and USERPROFILE are not set while locating the helper registration lock"
                    .to_owned()
            })?;
        Ok(Path::new(&local)
            .join(crate::paths::WINDOWS_APP_DIR)
            .join("helper-registration.lock"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let home = std::env::var("HOME")
            .map_err(|_| "HOME not set while locating the helper registration lock".to_owned())?;
        Ok(Path::new(&home)
            .join(".config")
            .join("systemd")
            .join("user")
            .join(format!(".{LINUX_UNIT_NAME}.registration.lock")))
    }
}

/// Build the helper's argument list: `["--daemon"]` plus `["--data-dir", "<dir>"]`
/// when a custom data folder is active (§7 #25, matrix row 26).
pub fn helper_args(custom_data_dir: Option<&Path>) -> Vec<String> {
    let mut args = vec!["--daemon".to_owned()];
    if let Some(dir) = custom_data_dir {
        let s = dir.to_string_lossy();
        if !s.trim().is_empty() {
            args.push("--data-dir".to_owned());
            args.push(s.into_owned());
        }
    }
    args
}

/// Read `<appDir>/helper-version` if present (lossy convenience wrapper).
pub fn read_helper_record(app_dir: &Path) -> Option<HelperRecord> {
    read_helper_record_strict(app_dir).ok().flatten()
}

/// Strictly read `<appDir>/helper-version`: returns `Ok(None)` ONLY when the file
/// is absent (`ErrorKind::NotFound`), and propagates I/O or JSON parse errors.
pub fn read_helper_record_strict(app_dir: &Path) -> Result<Option<HelperRecord>, String> {
    let path = app_dir.join(HELPER_RECORD_FILE);
    let raw = match crate::crypto::read_regular_file_nonblocking(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed to read {HELPER_RECORD_FILE}: {e}")),
    };
    let rec: HelperRecord = serde_json::from_str(&raw)
        .map_err(|e| format!("failed to parse {HELPER_RECORD_FILE}: {e}"))?;
    Ok(Some(rec))
}

/// Write `<appDir>/helper-version` (0600, atomic).
pub fn write_helper_record(app_dir: &Path, record: &HelperRecord) -> Result<(), String> {
    let bytes = serde_json::to_vec(record)
        .map_err(|e| format!("failed to serialize helper-version: {e}"))?;
    write_private_atomic(&app_dir.join(HELPER_RECORD_FILE), &bytes)
        .map_err(|e| format!("failed to write helper-version: {e}"))
}

/// Stop the registered helper and poll `status()` until it is no longer running
/// (matching Go `internal/bgservice/agent_windows.go:96-125`), applying a single
/// overall remaining deadline across `stop()`, `status()`, and polling sleeps.
pub fn stop_and_wait(
    manager: &dyn HelperManager,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let remaining_for_stop = deadline.saturating_duration_since(Instant::now());
    manager.stop_with_timeout(remaining_for_stop)?;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if !timeout.is_zero() && remaining.is_zero() {
            return Err(format!(
                "the helper did not stop within {}ms",
                timeout.as_millis()
            ));
        }
        let st = manager.status_with_timeout(remaining)?;
        if !st.running {
            return Ok(());
        }
        let after_status = Instant::now();
        if after_status >= deadline {
            return Err(format!(
                "the helper ({}) did not stop within {}ms",
                st.label,
                timeout.as_millis()
            ));
        }
        if !poll_interval.is_zero() {
            let sleep_for = deadline.saturating_duration_since(after_status);
            std::thread::sleep(poll_interval.min(sleep_for));
        }
    }
}

/// What [`run_command_with_timeout`] says about a command that did not end in time.
pub(crate) fn command_timed_out(desc: &str, timeout: Duration) -> String {
    format!("{desc} timed out after {}ms", timeout.as_millis())
}

/// Run a subprocess with a hard wall-clock timeout, killing and reaping the child
/// if it stalls past `timeout`.
///
/// Both pipes are drained on reader threads while the child runs, so a command that
/// writes more than one pipe buffer cannot block on a full pipe and look like a
/// timeout. The same deadline also bounds collecting the output after the child
/// exits (a grandchild may keep a pipe open). A spent budget never starts a command.
pub(crate) fn run_command_with_timeout(
    mut cmd: Command,
    timeout: Duration,
    desc: &str,
) -> Result<std::process::Output, String> {
    use std::io::Read;
    use std::process::Stdio;
    use std::sync::mpsc;

    if timeout.is_zero() {
        return Err(format!(
            "{desc} not started: the deadline has already passed"
        ));
    }
    // The window starts a console program without an empty console window beside it.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let deadline = Instant::now() + timeout;
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to run {desc}: {e}"))?;

    // `true` marks stdout, `false` marks stderr.
    let (tx, rx) = mpsc::channel::<(bool, std::io::Result<Vec<u8>>)>();
    fn drain<R: Read + Send + 'static>(
        pipe: Option<R>,
        is_stdout: bool,
        tx: mpsc::Sender<(bool, std::io::Result<Vec<u8>>)>,
    ) {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let res = match pipe {
                Some(mut p) => p.read_to_end(&mut buf).map(|_| buf),
                None => Ok(Vec::new()),
            };
            let _ = tx.send((is_stdout, res));
        });
    }
    drain(child.stdout.take(), true, tx.clone());
    drain(child.stderr.take(), false, tx);

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(command_timed_out(desc, timeout));
                }
                std::thread::sleep(Duration::from_millis(25).min(deadline - now));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed waiting on {desc}: {e}"));
            }
        }
    };

    let mut stdout: Option<Vec<u8>> = None;
    let mut stderr: Option<Vec<u8>> = None;
    while stdout.is_none() || stderr.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok((is_stdout, res)) => {
                let bytes = res.map_err(|e| format!("failed to collect output of {desc}: {e}"))?;
                if is_stdout {
                    stdout = Some(bytes);
                } else {
                    stderr = Some(bytes);
                }
            }
            Err(_) => {
                return Err(format!(
                    "{desc} exited but its output was not closed within {}ms",
                    timeout.as_millis()
                ));
            }
        }
    }
    Ok(std::process::Output {
        status,
        stdout: stdout.unwrap_or_default(),
        stderr: stderr.unwrap_or_default(),
    })
}

/// Remove the systemd user unit and report what did not happen. `disable --now` may
/// fail only when the unit file is already gone (nothing left to disable); the final
/// `daemon-reload` must succeed, and when it fails a retry repeats it, because the
/// absent unit makes the earlier steps no-ops.
pub fn systemd_uninstall_with(
    unit: &Path,
    systemctl: impl FnMut(&[&str]) -> Result<(bool, String), String>,
) -> Result<(), String> {
    systemd_uninstall_observed(unit, systemctl, &|| {})
}

/// How long a change of the systemd unit waits for another one. A holder reloads systemd
/// under this lock, and that has the same limit.
pub(crate) const UNIT_LOCK_WAIT: Duration = Duration::from_secs(30);

/// Take `lock` (opened at `path`), waiting up to `wait` while another holder has it: the
/// caller may hold the locks of a whole takeover. `on_contention`
/// runs when the first attempt finds the lock held, just before the wait, so a test can
/// see that the operation itself met the lock.
pub(crate) fn lock_waiting(
    lock: &fs::File,
    path: &Path,
    wait: Duration,
    on_contention: &dyn Fn(),
) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("failed to lock {}: {e}", path.display());
    match lock.try_lock() {
        Ok(()) => return Ok(()),
        Err(fs::TryLockError::WouldBlock) => on_contention(),
        Err(fs::TryLockError::Error(e)) => return Err(failed(e)),
    }
    let taken = crate::takeover::try_lock_until(lock, wait, &Instant::now, &std::thread::sleep);
    match taken.map_err(failed)? {
        true => Ok(()),
        false => Err(format!(
            "another program has held {} for {} seconds",
            path.display(),
            wait.as_secs()
        )),
    }
}

/// [`systemd_uninstall_with`], with `on_contention` run when the unit's lock is found
/// held, before the removal waits for it (see [`lock_waiting`]).
#[doc(hidden)]
pub fn systemd_uninstall_observed(
    unit: &Path,
    systemctl: impl FnMut(&[&str]) -> Result<(bool, String), String>,
    on_contention: &dyn Fn(),
) -> Result<(), String> {
    let marker = systemd_reload_marker(unit);
    let mut lock_name = marker.file_name().unwrap_or_default().to_os_string();
    lock_name.push(".lock");
    let lock_path = marker.with_file_name(lock_name);
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let lock = crate::crypto::open_regular_lock_file(&lock_path, true)
        .map_err(|e| format!("failed to open {}: {e}", lock_path.display()))?;
    lock_waiting(&lock, &lock_path, UNIT_LOCK_WAIT, on_contention)?;
    let res = systemd_uninstall_locked(unit, &marker, systemctl);
    let _ = lock.unlock();
    res
}

/// The reload-pending marker of a systemd user unit. The takeover rewrite and the
/// removal share it and its `.lock`, which sit next to the unit file.
pub fn systemd_reload_marker(unit: &Path) -> std::path::PathBuf {
    let mut name = unit.file_name().unwrap_or_default().to_os_string();
    name.push(".reload-pending");
    unit.with_file_name(name)
}

/// Whether a removal or rewrite of the unit still owes `systemctl --user daemon-reload`.
pub fn systemd_removal_pending(unit: &Path) -> bool {
    systemd_reload_marker(unit).exists()
}

fn systemd_uninstall_locked(
    unit: &Path,
    marker: &Path,
    mut systemctl: impl FnMut(&[&str]) -> Result<(bool, String), String>,
) -> Result<(), String> {
    let unit_present = unit
        .try_exists()
        .map_err(|e| format!("cannot inspect the systemd user unit: {e}"))?;
    let (disabled, stderr) = systemctl(&["disable", "--now", LINUX_UNIT_NAME])?;
    if !disabled && unit_present {
        return Err(format!(
            "systemctl --user disable --now {LINUX_UNIT_NAME} failed: {stderr}"
        ));
    }
    if unit_present {
        // Persist the owed reload before the unit goes, so a failed reload is retried
        // even though the unit is absent by then.
        write_private_atomic(marker, b"pending\n").map_err(|e| e.to_string())?;
        match fs::remove_file(unit) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("failed to remove systemd unit: {e}")),
        }
    }
    let (reloaded, stderr) = systemctl(&["daemon-reload"])?;
    if !reloaded {
        return Err(format!(
            "removed the systemd user unit, but systemctl --user daemon-reload failed ({stderr}); run the cleanup again to finish"
        ));
    }
    match fs::remove_file(marker) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("failed to clear {}: {e}", marker.display())),
    }
}

/// Write the systemd user unit, reload systemd, and enable the unit while holding
/// the shared per-unit `<unit>.reload-pending.lock` so standalone install cannot
/// interleave with takeover rewrite or uninstall removal.
pub fn systemd_install_with(
    unit: &Path,
    content: &str,
    systemctl: impl FnMut(&[&str]) -> Result<(bool, String), String>,
) -> Result<(), String> {
    let marker = systemd_reload_marker(unit);
    let mut lock_name = marker.file_name().unwrap_or_default().to_os_string();
    lock_name.push(".lock");
    let lock_path = marker.with_file_name(lock_name);
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let lock = crate::crypto::open_regular_lock_file(&lock_path, true)
        .map_err(|e| format!("failed to open {}: {e}", lock_path.display()))?;
    lock.lock()
        .map_err(|e| format!("failed to lock {}: {e}", lock_path.display()))?;
    let res = systemd_install_locked(unit, &marker, content, systemctl);
    let _ = lock.unlock();
    res
}

fn systemd_install_locked(
    unit: &Path,
    marker: &Path,
    content: &str,
    mut systemctl: impl FnMut(&[&str]) -> Result<(bool, String), String>,
) -> Result<(), String> {
    write_private_atomic(marker, b"pending\n").map_err(|e| e.to_string())?;
    // Replace the unit atomically, as the takeover rewrite does: a failed write leaves
    // the previous unit whole, never a truncated one.
    write_private_atomic(unit, content.as_bytes()).map_err(|e| e.to_string())?;
    let (reloaded, stderr) = systemctl(&["daemon-reload"])?;
    if !reloaded {
        return Err(format!(
            "systemctl --user daemon-reload failed: {}",
            stderr.trim()
        ));
    }
    match fs::remove_file(marker) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("failed to clear {}: {e}", marker.display())),
    }
    let (enabled, stderr) = systemctl(&["enable", "--now", LINUX_UNIT_NAME])?;
    if !enabled {
        return Err(format!(
            "systemctl --user enable --now failed: {}",
            stderr.trim()
        ));
    }
    Ok(())
}

/// The note Go logs when `loginctl enable-linger` fails (`agent_linux.go:67-69`).
pub const LINGER_FAILED_NOTE: &str =
    "bgservice: loginctl enable-linger failed (helper still starts at login, just not pre-login)";

/// Go `enableLinger` (`agent_linux.go:148-155`) after `Install`: ask logind to keep the
/// user's service manager running at boot and after logout, so the helper runs before
/// the user signs in. Best effort: some polkit setups refuse linger without admin, and
/// the helper still starts at login, so a failure is a note to log (returned here),
/// never an install failure. `loginctl` runs `loginctl <args>` and answers whether it
/// succeeded and its combined output.
pub fn enable_linger_with(
    user: Option<&str>,
    loginctl: impl FnOnce(&[&str]) -> Result<(bool, String), String>,
) -> Option<String> {
    let Some(user) = user.filter(|u| !u.is_empty()) else {
        return Some(format!(
            "{LINGER_FAILED_NOTE}: the current user name is unknown"
        ));
    };
    match loginctl(&["enable-linger", user]) {
        Ok((true, _)) => None,
        Ok((false, out)) => Some(format!("{LINGER_FAILED_NOTE}: exit status: {}", out.trim())),
        Err(e) => Some(format!("{LINGER_FAILED_NOTE}: {e}")),
    }
}

/// The Linux install in Go's order (`agent_linux.go:43-71`): write the unit, reload,
/// `enable --now` ([`systemd_install_with`]), then linger ([`enable_linger_with`]).
/// An install failure returns before linger is asked for, as in Go. `Ok` carries the
/// linger note to log, if any.
pub fn systemd_install_and_linger_with(
    unit: &Path,
    content: &str,
    systemctl: impl FnMut(&[&str]) -> Result<(bool, String), String>,
    user: Option<&str>,
    loginctl: impl FnOnce(&[&str]) -> Result<(bool, String), String>,
) -> Result<Option<String>, String> {
    systemd_install_with(unit, content, systemctl)?;
    Ok(enable_linger_with(user, loginctl))
}

/// The macOS install in Go's order (`agent_darwin.go:37-86`). `render` gets the plist
/// already on disk (so its `EnvironmentVariables` block is kept) and returns the new
/// one, which is written to `<plist>.tmp` and renamed into place: a failed write (a
/// full disk) never leaves a truncated plist that launchd cannot load at the next
/// login. Then `launchctl bootstrap gui/<uid> <plist>`, falling back to the legacy
/// `launchctl load -w <plist>` on older macOS. `launchctl` runs `launchctl <args>` and
/// answers whether it succeeded and its output.
pub fn launch_agent_install_with(
    plist: &Path,
    log_dir: &Path,
    uid: &str,
    render: impl FnOnce(Option<&str>) -> Result<String, String>,
    mut launchctl: impl FnMut(&[&str]) -> Result<(bool, String), String>,
) -> Result<(), String> {
    if let Some(parent) = plist.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create LaunchAgents dir: {e}"))?;
    }
    fs::create_dir_all(log_dir).map_err(|e| format!("create log dir: {e}"))?;
    let existing = match crate::crypto::read_regular_file_nonblocking(plist) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("read plist: {e}")),
    };
    let content = render(existing.as_deref())?;
    let mut tmp_name = plist.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = plist.with_file_name(tmp_name);
    if let Err(e) = write_private(&tmp, content.as_bytes()).and_then(|()| fs::rename(&tmp, plist)) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write plist: {e}"));
    }
    let plist_arg = plist.to_string_lossy();
    let target = format!("gui/{uid}");
    let (ok, out) = launchctl(&["bootstrap", &target, &plist_arg])?;
    if ok {
        return Ok(());
    }
    let (ok2, out2) = launchctl(&["load", "-w", &plist_arg])?;
    if ok2 {
        return Ok(());
    }
    Err(format!(
        "launchctl bootstrap failed ({}) and load -w fallback failed ({})",
        out.trim(),
        out2.trim()
    ))
}

/// Create `path` readable by its owner only (0600 on Unix) and write `bytes`. A stale
/// file of that name is removed first, so it never lends its wider mode: a preserved
/// `EnvironmentVariables` block can hold credentials.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let _ = fs::remove_file(path);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(bytes)?;
    f.sync_all()
}

/// Who owns the LaunchAgent job that launchd has loaded right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadedLaunchAgent {
    /// launchd has no job under the label.
    NotLoaded,
    /// The loaded job starts this executable.
    Ours,
    /// The loaded job starts another executable (an older CashPilot).
    Foreign(String),
}

/// Classify `launchctl print gui/<uid>/<label>` for the takeover fence. launchd keeps
/// the program of a loaded job in memory, so the plist on disk does not say what a
/// restart starts; this reads the loaded `program` (or the first `arguments` entry).
/// An answer that names no program is an error: the fence fails closed.
pub fn classify_loaded_launch_agent(
    result: Result<(bool, String, String), String>,
    own_exe: &str,
) -> Result<LoadedLaunchAgent, String> {
    let (ok, stdout, stderr) = result?;
    if !ok {
        return match classify_macos_launchctl_print(Ok((false, stdout, stderr)))? {
            None => Ok(LoadedLaunchAgent::NotLoaded),
            Some(_) => Err("launchctl print failed without naming the job".to_owned()),
        };
    }
    let mut lines = stdout.lines().map(str::trim);
    let mut program = None;
    while let Some(line) = lines.next() {
        if let Some(rest) = line.strip_prefix("program = ") {
            program = Some(rest.trim().to_owned());
            break;
        }
        if line == "arguments = {" {
            program = lines
                .find(|l| !l.is_empty())
                .filter(|l| *l != "}")
                .map(str::to_owned);
            break;
        }
    }
    match program {
        Some(p) if p == own_exe || same_file(&p, own_exe) => Ok(LoadedLaunchAgent::Ours),
        Some(p) => Ok(LoadedLaunchAgent::Foreign(p)),
        None => Err("launchctl print named no program for the loaded helper job".to_owned()),
    }
}

/// Whether two paths name one file, through a symlink or another case on a
/// case-insensitive volume. A path that cannot be resolved names no file of ours.
fn same_file(a: &str, b: &str) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// `launchctl print gui/<uid>/<label>`: `(success, stdout, stderr)`.
#[cfg(target_os = "macos")]
pub(crate) fn launchctl_print_helper(timeout: Duration) -> Result<(bool, String, String), String> {
    let target = format!("gui/{}/{DEFAULT_LABEL}", current_uid_string());
    let mut cmd = Command::new("launchctl");
    cmd.args(["print", &target]);
    run_command_with_timeout(cmd, timeout, "launchctl print").map(|out| {
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    })
}

/// Read which program launchd has loaded for the helper label.
#[cfg(target_os = "macos")]
pub(crate) fn loaded_launch_agent(
    own_exe: &str,
    timeout: Duration,
) -> Result<LoadedLaunchAgent, String> {
    classify_loaded_launch_agent(launchctl_print_helper(timeout), own_exe)
}

/// The fence decision for the loaded helper job, from its `launchctl print` result.
/// `Ok(false)`: nothing to unload (no job loaded, or a job of this executable that
/// `verify` accepts). `Ok(true)`: a job of another executable that `verify` accepts,
/// to be booted out. Every loaded job, ours or not, must pass `verify`: a job of this
/// executable may still serve another data folder, so it fails closed too.
pub fn loaded_job_fence_needs_bootout(
    print: Result<(bool, String, String), String>,
    own_exe: &str,
    verify: &dyn Fn(&str) -> Result<(), String>,
) -> Result<bool, String> {
    let stdout = match &print {
        Ok((_, out, _)) => out.clone(),
        Err(_) => String::new(),
    };
    match classify_loaded_launch_agent(print, own_exe)? {
        LoadedLaunchAgent::NotLoaded => Ok(false),
        LoadedLaunchAgent::Ours => {
            verify(&stdout)?;
            Ok(false)
        }
        LoadedLaunchAgent::Foreign(_) => {
            verify(&stdout)?;
            Ok(true)
        }
    }
}

/// When the registration on disk serves another folder: `Ok(())` when launchd has no
/// helper job loaded, the loaded job starts `own_exe` (it waits for the takeover lock),
/// or `verify_another_folder` proves that the loaded job serves another folder. launchd
/// keeps a job it loaded from an older plist, so a sibling's plist on disk does not
/// prove that the loaded job is the sibling's.
pub fn loaded_job_leaves_this_folder(
    print: Result<(bool, String, String), String>,
    own_exe: &str,
    verify_another_folder: &dyn Fn(&str) -> Result<(), String>,
) -> Result<(), String> {
    let stdout = match &print {
        Ok((_, out, _)) => out.clone(),
        Err(_) => String::new(),
    };
    match classify_loaded_launch_agent(print, own_exe)? {
        LoadedLaunchAgent::NotLoaded | LoadedLaunchAgent::Ours => Ok(()),
        LoadedLaunchAgent::Foreign(_) => verify_another_folder(&stdout),
    }
}

/// The two things the unload asks of launchd. Tests give their own.
pub trait LaunchdJob {
    /// `launchctl print` of the helper job: `(success, stdout, stderr)`.
    fn print(&self) -> Result<(bool, String, String), String>;
    /// `launchctl bootout`: takes the job away and ends the process it runs.
    fn bootout(&self) -> Result<(), String>;
    /// The text of the plist, which launchd reads at the next sign-in.
    fn plist(&self) -> Result<Option<String>, String>;
}

/// The process launchd runs for the job right now, from its `launchctl print` output.
/// `Ok(None)`: the job is loaded and runs nothing. A job that runs without an ID that can be
/// read is an error.
pub fn loaded_job_pid(print: &str) -> Result<Option<u32>, String> {
    let mut depth = 0usize;
    let mut pid = None;
    let mut running = false;
    for line in print.lines().map(str::trim) {
        if line == "}" {
            depth = depth.saturating_sub(1);
        } else if line.ends_with('{') {
            depth += 1;
        } else if depth == 1 {
            if let Some(value) = line.strip_prefix("pid = ") {
                let read = value.trim().parse().map_err(|_| {
                    format!("launchctl print names an unreadable process ID ({value})")
                })?;
                if pid.replace(read).is_some() {
                    return Err("launchctl print names the process twice".to_owned());
                }
            }
            running |= matches!(
                line,
                "state = running"
                    | "state = spawning"
                    | "state = activating"
                    | "state = terminating"
            );
        }
    }
    if running && pid.is_none() {
        return Err(
            "launchd runs the helper job, but does not name its process; it was left loaded"
                .to_owned(),
        );
    }
    Ok(pid)
}

/// Unload the loaded helper job, so launchd cannot start its program again while takeover
/// migrates. Returns `true` when a job was unloaded. A job that stays loaded is an error.
///
/// `verify` gets the `launchctl print` output of any loaded job, this executable's included,
/// and must accept it first: the plist on disk does not prove which data folder the loaded
/// job serves. A job that starts `own_exe` stays loaded.
///
/// The unload ends the process the job runs. launchd may have started a new one since the
/// processes were looked at, so its ID is read again right before the unload: it must be the
/// same as at the first look, and `may_end` must accept it both times. launchd has no unload
/// that names a process, so a job that is started or replaced after the last look is unloaded
/// too.
///
/// `note(true)` comes right before the unload, after the last look, and `note(false)` says
/// that it did not happen. When launchd gives no answer after the unload, the note stays.
pub fn unload_job_with(
    launchd: &dyn LaunchdJob,
    own_exe: &str,
    verify: &dyn Fn(&str) -> Result<(), String>,
    may_end: &dyn Fn(u32) -> Result<(), String>,
    note: &dyn Fn(bool) -> Result<(), String>,
) -> Result<bool, String> {
    // `None`: there is nothing to unload.
    let look = || -> Result<Option<Option<u32>>, String> {
        let print = launchd.print()?;
        let out = print.1.clone();
        if !loaded_job_fence_needs_bootout(Ok(print), own_exe, verify)? {
            return Ok(None);
        }
        let pid = loaded_job_pid(&out)?;
        if let Some(pid) = pid {
            may_end(pid)?;
        }
        Ok(Some(pid))
    };
    let plist = launchd.plist()?;
    let Some(first) = look()? else {
        return Ok(false);
    };
    let still_the_same = look().and_then(|now| {
        if now != Some(first) {
            return Err("launchd started or ended the helper job meanwhile".to_owned());
        }
        if launchd.plist()? != plist {
            return Err("the setup of the helper job changed meanwhile".to_owned());
        }
        Ok(())
    });
    if let Err(why) = still_the_same {
        return Err(format!("{why}; the job was left as it is"));
    }
    note(true)?;
    let ended = launchd.bootout();
    if classify_loaded_launch_agent(launchd.print(), own_exe)? != LoadedLaunchAgent::NotLoaded {
        note(false)?;
        ended?;
        return Err("the helper job is still loaded after launchctl bootout".to_owned());
    }
    if launchd.plist()? != plist {
        return Err(
            "the helper job was unloaded, and its setup changed at the same time".to_owned(),
        );
    }
    Ok(true)
}

/// The real launchd, with one deadline for all its answers.
#[cfg(target_os = "macos")]
pub(crate) struct Launchctl(Instant);

#[cfg(target_os = "macos")]
impl Launchctl {
    pub(crate) fn new(timeout: Duration) -> Self {
        Self(Instant::now() + timeout)
    }
    fn left(&self) -> Duration {
        self.0.saturating_duration_since(Instant::now())
    }
}

#[cfg(target_os = "macos")]
impl LaunchdJob for Launchctl {
    fn print(&self) -> Result<(bool, String, String), String> {
        launchctl_print_helper(self.left())
    }

    fn bootout(&self) -> Result<(), String> {
        let mut cmd = Command::new("launchctl");
        cmd.args([
            "bootout",
            &format!("gui/{}/{DEFAULT_LABEL}", current_uid_string()),
        ]);
        let out = run_command_with_timeout(cmd, self.left(), "launchctl bootout")?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
            if !stderr.contains("could not find") && !stderr.contains("no such process") {
                return Err(format!("launchctl bootout failed: {}", stderr.trim()));
            }
        }
        Ok(())
    }

    fn plist(&self) -> Result<Option<String>, String> {
        let home = std::env::var("HOME")
            .map_err(|_| "HOME not set while reading LaunchAgent plist".to_owned())?;
        let path = Path::new(&home)
            .join("Library/LaunchAgents")
            .join(format!("{DEFAULT_LABEL}.plist"));
        match crate::crypto::read_regular_file_nonblocking(&path) {
            Ok(raw) => Ok(Some(raw)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }
}

/// Whether the user has turned the job `label` off, from `launchctl print-disabled`. A job
/// that is not listed is on.
pub fn launchd_has_disabled(print: &str, label: &str) -> bool {
    print.lines().any(|line| {
        line.trim().split_once(" => ").is_some_and(|(name, state)| {
            name.trim_matches('"') == label
                && matches!(state.trim_end_matches([';', ',']), "disabled" | "true")
        })
    })
}

/// Whether systemd starts the unit by itself, from `systemctl --user is-enabled`.
pub fn systemd_unit_is_enabled(stdout: &str, stderr: &str) -> Result<bool, String> {
    match stdout.trim() {
        "enabled" | "enabled-runtime" | "static" | "alias" | "indirect" | "generated"
        | "transient" => Ok(true),
        "disabled" | "masked" | "masked-runtime" | "linked" | "linked-runtime" => Ok(false),
        other => Err(format!(
            "systemctl --user is-enabled gave no answer ({other}{})",
            stderr.trim()
        )),
    }
}

/// Whether the program at `exe` will not stay there: macOS runs a new download from a random
/// place that is gone after a while.
pub fn is_temporary_place(os: TargetOs, exe: &str) -> bool {
    os == TargetOs::MacOs && exe.contains("/AppTranslocation/")
}

/// Whether `exe` is on a read-only disk, such as a disk image that the user will eject.
pub fn is_on_a_disk_image(exe: &str) -> bool {
    #[cfg(target_os = "macos")]
    #[allow(unsafe_code)]
    {
        let Ok(path) = std::ffi::CString::new(exe) else {
            return false;
        };
        let mut disk = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: `path` ends with a zero byte, and `disk` is read only after a success.
        unsafe {
            libc::statvfs(path.as_ptr(), disk.as_mut_ptr()) == 0
                && disk.assume_init().f_flag & libc::ST_RDONLY != 0
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = exe;
        false
    }
}

/// What a setup of background earning has that no version of CashPilot writes: another start
/// than the one at sign-in, or a switch in the file itself. A new setup would lose it. The
/// folder variables are not among it, because they are kept.
pub fn unknown_setting(os: TargetOs, setup: &str) -> Result<Option<String>, String> {
    match os {
        TargetOs::MacOs => unknown_plist_setting(setup),
        TargetOs::Windows => unknown_task_trigger(setup),
        TargetOs::Linux => Ok(unknown_unit_line(setup)),
    }
}

fn unknown_plist_setting(plist: &str) -> Result<Option<String>, String> {
    let is_known = |name: &str, tag: &str, value: &str| match name {
        "RunAtLoad" | "KeepAlive" => tag == "true",
        "ThrottleInterval" => value == "<integer>30</integer>",
        "ProcessType" => value == "<string>Background</string>",
        "Label"
        | "ProgramArguments"
        | "StandardOutPath"
        | "StandardErrorPath"
        | "EnvironmentVariables" => true,
        _ => false,
    };
    Ok(plist_top_level_entries(plist)?
        .into_iter()
        .find(|(name, tag, value)| !is_known(name, tag, value))
        .map(|(name, _, _)| name))
}

/// Task Scheduler writes a task in its own words, so only what starts it is compared. A
/// task without a start is known: it stays without one.
fn unknown_task_trigger(xml: &str) -> Result<Option<String>, String> {
    let Some(from) = xml.find("<Triggers>") else {
        return Ok(None);
    };
    let (_, all, _) = parse_xml_element(&xml[from..])?;
    let mut left = inside(all, "Triggers");
    let mut known = vec!["LogonTrigger", "TimeTrigger"];
    while !skip_xml_trivia(left)?.is_empty() {
        let (tag, trigger, after) = parse_xml_element(skip_xml_trivia(left)?)?;
        // Each of them once.
        let Some(at) = known.iter().position(|one| *one == tag) else {
            return Ok(Some(tag.to_owned()));
        };
        let rounds = known.remove(at) == "TimeTrigger";
        let mut parts = inside(trigger, tag);
        while !skip_xml_trivia(parts)?.is_empty() {
            let (part, value, after) = parse_xml_element(skip_xml_trivia(parts)?)?;
            let is_known = match part {
                "Enabled" => true,
                "UserId" => !rounds,
                "Repetition" => rounds && is_our_repetition(value)?,
                "StartBoundary" => rounds && inside(value, part).starts_with(TASK_ROUNDS_FROM),
                _ => false,
            };
            if !is_known {
                return Ok(Some(part.to_owned()));
            }
            parts = after;
        }
        left = after;
    }
    Ok(None)
}

/// Only the rounds that we write. An end of them, for example, would be lost with a new task.
fn is_our_repetition(repetition: &str) -> Result<bool, String> {
    let mut parts = inside(repetition, "Repetition");
    let mut ours = false;
    while !skip_xml_trivia(parts)?.is_empty() {
        let (part, value, after) = parse_xml_element(skip_xml_trivia(parts)?)?;
        match part {
            "Interval" if value == TASK_ROUND => ours = true,
            "StopAtDurationEnd" if inside(value, part).trim() == "false" => {}
            _ => return Ok(false),
        }
        parts = after;
    }
    Ok(ours)
}

/// The process that systemd runs for the unit, in the answer to `show -p MainPID`. `None`: none.
pub fn systemd_main_pid(show: &str) -> Result<Option<u32>, String> {
    let pid = show.trim().strip_prefix("MainPID=");
    match pid.and_then(|pid| pid.parse().ok()) {
        Some(0) => Ok(None),
        Some(pid) => Ok(Some(pid)),
        None => Err(format!("systemctl named no process ({})", show.trim())),
    }
}

/// Whether the task starts the helper every few minutes. One from before that starts it only at
/// sign-in, and nobody would start it again after an update.
pub fn windows_task_has_rounds(xml: &str) -> bool {
    let rounds = xml.find("<TimeTrigger>").map(|from| &xml[from..]);
    rounds
        .and_then(|rounds| rounds.split("</TimeTrigger>").next())
        .is_some_and(|rounds| rounds.contains(TASK_ROUND))
}

/// What stands between the opening and the closing tag of `element`.
fn inside<'a>(element: &'a str, tag: &str) -> &'a str {
    find_tag_close(element)
        .and_then(|end| element[end + 1..].strip_suffix(&format!("</{tag}>")))
        .unwrap_or_default()
}

fn unknown_unit_line(unit: &str) -> Option<String> {
    let rendered = render_systemd_user_unit("", &[], "");
    let kept = ["Description=", "ExecStart="];
    let only_folder_variables = |assignments: &str| {
        crate::takeover::systemd_environment_words(assignments).is_ok_and(|words| {
            words.iter().all(|word| {
                word.split_once('=')
                    .is_some_and(|(var, _)| crate::process_probe::FOLDER_ENV_KEYS.contains(&var))
            })
        })
    };
    unit.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with(['#', ';']))
        .find(|line| {
            !kept.iter().any(|key| line.starts_with(key))
                && !line
                    .strip_prefix("Environment=")
                    .is_some_and(only_folder_variables)
                && !rendered.lines().any(|l| l == *line)
        })
        .map(str::to_owned)
}

const TASK_ON: &str = "<Enabled>true</Enabled>";
const TASK_OFF: &str = "<Enabled>false</Enabled>";

/// Whether the task may run, and whether it starts at sign-in.
fn windows_task_switches(xml: &str) -> (bool, bool) {
    let block = |tag: &str| {
        let from = xml.find(&format!("<{tag}>"))?;
        let len = xml[from..].find(&format!("</{tag}>"))?;
        Some(&xml[from..from + len])
    };
    (
        !block("Settings").is_some_and(|settings| settings.contains(TASK_OFF)),
        block("Triggers").is_some_and(|t| t.contains("Trigger>") && !t.contains(TASK_OFF)),
    )
}

/// `false`: the user has turned the task, or its start at sign-in, off.
pub fn windows_task_is_enabled(xml: &str) -> bool {
    windows_task_switches(xml) == (true, true)
}

/// `rendered`, with what the user has turned off in the task `current` still off.
pub fn keep_windows_task_switches(rendered: &str, current: &str) -> String {
    let (runs, starts) = windows_task_switches(current);
    let mut out = rendered.to_owned();
    for (tag, on) in [("<Settings>", runs), ("<Triggers>", starts)] {
        let Some(from) = out.find(tag).filter(|_| !on) else {
            continue;
        };
        let end = tag.replace('<', "</");
        let len = out[from..].find(&end).unwrap_or(0);
        let off = out[from..from + len].replace(TASK_ON, TASK_OFF);
        out.replace_range(from..from + len, &off);
    }
    out
}

/// Whether the user has turned the helper job off (`launchctl disable`, or the switch in the
/// system settings).
#[cfg(target_os = "macos")]
pub(crate) fn launch_agent_is_disabled(timeout: Duration) -> Result<bool, String> {
    let mut cmd = Command::new("launchctl");
    cmd.args(["print-disabled", &format!("gui/{}", current_uid_string())]);
    let out = run_command_with_timeout(cmd, timeout, "launchctl print-disabled")?;
    if !out.status.success() {
        return Err(format!(
            "launchctl print-disabled failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(launchd_has_disabled(
        &String::from_utf8_lossy(&out.stdout),
        DEFAULT_LABEL,
    ))
}

/// Load the helper plist into the user's launchd domain.
#[cfg(target_os = "macos")]
pub(crate) fn bootstrap_launch_agent(plist: &Path, timeout: Duration) -> Result<(), String> {
    let mut cmd = Command::new("launchctl");
    cmd.args(["bootstrap", &format!("gui/{}", current_uid_string())])
        .arg(plist);
    let out = run_command_with_timeout(cmd, timeout, "launchctl bootstrap")?;
    if !out.status.success() {
        return Err(format!(
            "launchctl bootstrap failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// Classify macOS `launchctl print` result: `Ok(Some(running))` if loaded,
/// `Ok(None)` if confirmed not loaded/absent, `Err` on indeterminate failure.
/// Transition states (`spawning`, `activating`, `terminating`) count as pending/running.
pub fn classify_macos_launchctl_print(
    result: Result<(bool, String, String), String>,
) -> Result<Option<bool>, String> {
    let (ok, stdout, stderr) = result?;
    if ok {
        let lower = stdout.to_ascii_lowercase();
        let active_or_transitioning = lower.contains("state = running")
            || lower.contains("state = spawning")
            || lower.contains("state = activating")
            || lower.contains("state = terminating");
        return Ok(Some(active_or_transitioning));
    }
    let lower = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    if lower.contains("could not find service")
        || lower.contains("could not find")
        || lower.contains("not loaded")
        || lower.contains("no such process")
    {
        return Ok(None);
    }
    Err(format!("launchctl print failed: {}", stderr.trim()))
}

/// Classify Windows `schtasks /query` result (O2): `Ok(true)` if task exists,
/// `Ok(false)` on any non-zero exit (localized `schtasks` prints in the OS language;
/// matches Go `internal/bgservice/agent_windows.go:81-90`), `Err` only on spawn/timeout error.
pub fn classify_windows_schtasks_query(
    result: Result<(bool, String, String), String>,
) -> Result<bool, String> {
    let (ok, _stdout, _stderr) = result?;
    Ok(ok)
}

/// Parse the language-independent PowerShell `Schedule.Service` task query output:
/// - `Ok(None)` when the task is confirmed absent (`absent`, from HRESULT 0x80070002/0x80070003),
/// - `Ok(Some(running))` when the task exists with numeric `TASK_STATE` `1..=4`,
/// - `Err` on spawn/timeout/non-zero exit or unrecognized output, and on state `0`: Windows does
///   not know then whether the task runs, and a caller must not take that for "it does not run".
pub fn parse_windows_ps_task_query(
    result: Result<(bool, String, String), String>,
) -> Result<Option<bool>, String> {
    use crate::takeover::WindowsTaskState;
    match windows_task_state_of(result)? {
        Some(WindowsTaskState::Unknown) => {
            Err("Windows does not say whether the task of the helper runs (state 0)".to_owned())
        }
        state => Ok(state.map(WindowsTaskState::is_running)),
    }
}

/// The same answer, for a caller that asks only whether there is such a task. A task whose state
/// Windows does not know is there.
pub fn parse_windows_ps_task_exists(
    result: Result<(bool, String, String), String>,
) -> Result<bool, String> {
    windows_task_state_of(result).map(|state| state.is_some())
}

fn windows_task_state_of(
    result: Result<(bool, String, String), String>,
) -> Result<Option<crate::takeover::WindowsTaskState>, String> {
    let (ok, stdout, stderr) = result?;
    if !ok {
        return Err(format!(
            "PowerShell task state query failed: {}",
            stderr.trim()
        ));
    }
    let trimmed = stdout.trim_start_matches('\u{feff}').trim();
    if trimmed.eq_ignore_ascii_case("absent") {
        return Ok(None);
    }
    crate::takeover::parse_windows_task_state(trimmed).map(Some)
}

/// Resolve Windows task `(installed, running)` from `schtasks /query` and the
/// language-independent PowerShell `Schedule.Service` query (F5).
///
/// When `schtasks /query` exits non-zero, PowerShell is still queried to confirm
/// whether the task is genuinely `absent` (HRESULT 0x80070002/0x80070003). An
/// access-denied or Task Scheduler error returns `Err` and never classifies as absent.
/// Deliberate fail-closed behaviour (R4-6): if `powershell.exe` cannot start (e.g.
/// blocked by AppLocker/WDAC) or times out, uninstall returns `Err` and does not
/// delete user data without confirming task absence.
pub fn resolve_windows_schtasks_status<F>(
    schtasks_result: Result<(bool, String, String), String>,
    query_ps: F,
) -> Result<(bool, bool), String>
where
    F: FnOnce() -> Result<Option<bool>, String>,
{
    let (ok, _stdout, stderr) = schtasks_result?;
    match query_ps() {
        Ok(Some(running)) => Ok((true, running)),
        Ok(None) => Ok((false, false)),
        Err(ps_err) => {
            if ok {
                Err(ps_err)
            } else {
                Err(format!(
                    "schtasks /query failed ({}) and PowerShell could not confirm task absence: {ps_err}",
                    stderr.trim()
                ))
            }
        }
    }
}

/// Classify Linux `systemctl --user is-active` result: `Ok(true)` if active or
/// in a transition state (`deactivating`, `activating`, `reloading`, `maintenance`),
/// `Ok(false)` if confirmed inactive/failed/dead/absent, `Err` on indeterminate failure.
pub fn classify_linux_systemctl_is_active(
    result: Result<(bool, String, String), String>,
) -> Result<bool, String> {
    let (ok, stdout, stderr) = result?;
    if ok {
        return Ok(true);
    }
    let state = stdout.trim().to_ascii_lowercase();
    let err_lower = stderr.to_ascii_lowercase();
    if matches!(
        state.as_str(),
        "deactivating" | "activating" | "reloading" | "maintenance"
    ) {
        return Ok(true);
    }
    if matches!(state.as_str(), "inactive" | "failed" | "dead" | "not-found")
        || err_lower.contains("could not be found")
        || err_lower.contains("not-found")
    {
        return Ok(false);
    }
    Err(format!(
        "systemctl --user is-active failed: {}",
        stderr.trim()
    ))
}

/// Unescape basic XML entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`).
pub fn xml_unescape(s: &str) -> String {
    s.replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

/// XML 1.0 (Fifth Edition, §2.2) `Char` production:
/// `#x9 | #xA | #xD | [#x20-#xD7FF] | [#xE000-#xFFFD] | [#x10000-#x10FFFF]`.
fn is_valid_xml10_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

/// Decode XML character data: the five named entities and decimal or hex character
/// references, as a plist parser reads a `<key>`. `None` for a malformed reference,
/// a character forbidden by XML 1.0 (raw or via reference), or bare `]]>` in text.
fn decode_xml_text(s: &str) -> Option<String> {
    if !s.chars().all(is_valid_xml10_char) {
        return None;
    }
    // XML 1.0 §2.11: a parser reads every literal `\r\n` and lone `\r` as `\n`, CDATA
    // included, before any reference is decoded, so `&#13;` stays a carriage return.
    let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
    // A CDATA section is literal text, as Apple's plist parser reads it. Any other
    // markup in a text node is not decoded here: the caller refuses it.
    let mut out = String::with_capacity(normalized.len());
    let mut rest = normalized.as_str();
    while let Some(start) = rest.find("<![CDATA[") {
        out.push_str(&decode_xml_entities(&rest[..start])?);
        let body = &rest[start + 9..];
        let end = body.find("]]>")?;
        out.push_str(&body[..end]);
        rest = &body[end + 3..];
    }
    out.push_str(&decode_xml_entities(rest)?);
    Some(out)
}

fn decode_xml_entities(s: &str) -> Option<String> {
    if s.contains('<') || s.contains("]]>") || !s.chars().all(is_valid_xml10_char) {
        return None;
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp + 1..];
        let end = tail.find(';')?;
        let entity = &tail[..end];
        let ch = match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                // XML 1.0 `CharRef` allows only a lowercase `x` for hex references.
                let code = if let Some(hex) = entity.strip_prefix("#x") {
                    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return None;
                    }
                    u32::from_str_radix(hex, 16).ok()?
                } else {
                    let dec = entity.strip_prefix('#')?;
                    if dec.is_empty() || !dec.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    dec.parse::<u32>().ok()?
                };
                let ch = char::from_u32(code)?;
                if !is_valid_xml10_char(ch) {
                    return None;
                }
                ch
            }
        };
        out.push(ch);
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// Escape text for XML / macOS plist nodes.
pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // A literal carriage return would be read back as a line feed (XML 1.0 §2.11).
            '\r' => out.push_str("&#13;"),
            other => out.push(other),
        }
    }
    out
}

/// Quote one argument for Windows Task Scheduler `<Arguments>` (CommandLineToArgvW rules),
/// ensuring paths with spaces (e.g. `C:\Users\Jane Doe\My CashPilot Data`) stay intact.
pub fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Quote one argument for systemd `ExecStart=`: `%` becomes `%%` (specifier
/// expansion) and `$` becomes `$$` (systemd expands environment variables in the
/// argument list). Whitespace, quotes and backslashes force double quotes, and a
/// newline or carriage return is written as the C escape `\n` / `\r` inside quotes,
/// so the value stays on one unit-file line and systemd decodes it back.
pub fn systemd_quote(s: &str) -> String {
    systemd_quote_token(&s.replace('$', "$$"))
}

/// Quote the executable path for systemd `ExecStart=`. systemd expands `%`
/// specifiers in the path but never environment variables: it looks up the path
/// as written, so a `$` must stay a single `$`.
pub fn systemd_quote_exec(s: &str) -> String {
    systemd_quote_token(s)
}

fn systemd_quote_token(s: &str) -> String {
    let expanded = s.replace('%', "%%");
    if expanded.is_empty() || expanded.contains([' ', '\t', '"', '\\', '\'', '\n', '\r']) {
        let escaped = expanded
            .replace('\\', r"\\")
            .replace('"', r#"\""#)
            .replace('\n', r"\n")
            .replace('\r', r"\r");
        format!("\"{escaped}\"")
    } else {
        expanded
    }
}

/// Render a macOS LaunchAgent plist matching Go `internal/bgservice/render.go:22-44`.
pub fn render_launch_agent_plist(
    label: &str,
    exec_path: &str,
    args: &[String],
    stdout_path: &str,
    stderr_path: &str,
) -> String {
    render_launch_agent_plist_preserving_env(label, exec_path, args, stdout_path, stderr_path, None)
}

/// Render a macOS LaunchAgent plist, preserving any `<key>EnvironmentVariables</key><dict>...</dict>`
/// block present in an existing 2.x plist.
pub fn render_launch_agent_plist_preserving_env(
    label: &str,
    exec_path: &str,
    args: &[String],
    stdout_path: &str,
    stderr_path: &str,
    existing_plist: Option<&str>,
) -> String {
    let env_block = existing_plist.and_then(|p| try_extract_plist_env_block(p).ok().flatten());
    render_launch_agent_plist_with_env_block(
        label,
        exec_path,
        args,
        stdout_path,
        stderr_path,
        env_block.as_deref(),
    )
}

/// Checked variant of [`render_launch_agent_plist_preserving_env`] that validates any
/// existing plist XML before rewriting, returning `Err` if the plist is malformed.
pub fn try_render_launch_agent_plist_preserving_env(
    label: &str,
    exec_path: &str,
    args: &[String],
    stdout_path: &str,
    stderr_path: &str,
    existing_plist: Option<&str>,
) -> Result<String, String> {
    let env_block = match existing_plist {
        Some(raw) => try_extract_plist_env_block(raw)?,
        None => None,
    };
    Ok(render_launch_agent_plist_with_env_block(
        label,
        exec_path,
        args,
        stdout_path,
        stderr_path,
        env_block.as_deref(),
    ))
}

fn render_launch_agent_plist_with_env_block(
    label: &str,
    exec_path: &str,
    args: &[String],
    stdout_path: &str,
    stderr_path: &str,
    env_block: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n");
    out.push_str("<plist version=\"1.0\">\n<dict>\n");
    out.push_str(&format!(
        "\t<key>Label</key>\n\t<string>{}</string>\n",
        xml_escape(label)
    ));
    out.push_str("\t<key>ProgramArguments</key>\n\t<array>\n");
    out.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(exec_path)));
    for arg in args {
        out.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(arg)));
    }
    out.push_str("\t</array>\n");
    out.push_str("\t<key>RunAtLoad</key>\n\t<true/>\n");
    out.push_str("\t<key>KeepAlive</key>\n\t<true/>\n");
    out.push_str("\t<key>ThrottleInterval</key>\n\t<integer>30</integer>\n");
    out.push_str("\t<key>ProcessType</key>\n\t<string>Background</string>\n");
    out.push_str(&format!(
        "\t<key>StandardOutPath</key>\n\t<string>{}</string>\n",
        xml_escape(stdout_path)
    ));
    out.push_str(&format!(
        "\t<key>StandardErrorPath</key>\n\t<string>{}</string>\n",
        xml_escape(stderr_path)
    ));
    if let Some(env_block) = env_block {
        out.push_str(env_block);
        if !env_block.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("</dict>\n</plist>\n");
    out
}

/// Skip XML whitespace, comments (`<!-- ... -->`), processing instructions (`<?...?>`),
/// and DOCTYPE declarations (`<!DOCTYPE ...>`) in a UTF-8 char-boundary-safe manner.
fn skip_xml_trivia(mut s: &str) -> Result<&str, String> {
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("<!--") {
            s = &rest[xml_comment_len(rest)?..];
        } else if let Some(rest) = s.strip_prefix("<?") {
            let end = rest
                .find("?>")
                .ok_or_else(|| "unterminated XML processing instruction in plist".to_owned())?;
            s = &rest[end + 2..];
        } else if let Some(rest) = s.strip_prefix("<!DOCTYPE") {
            let end = find_tag_close(rest)
                .ok_or_else(|| "unterminated DOCTYPE declaration in plist".to_owned())?;
            s = &rest[end + 1..];
        } else {
            return Ok(s);
        }
    }
}

/// Length of an XML comment's body and its closing `-->`, given the text right after
/// `<!--`. XML 1.0 (§2.5) forbids `--` inside a comment and a comment ending in `--->`,
/// so either is malformed, as an XML or plist parser reads it.
fn xml_comment_len(after_open: &str) -> Result<usize, String> {
    let end = after_open
        .find("--")
        .ok_or_else(|| "unterminated XML comment in plist".to_owned())?;
    if !after_open[end..].starts_with("-->") {
        return Err("'--' inside an XML comment in plist".to_owned());
    }
    if after_open[..end].ends_with('-') {
        return Err("XML comment ending in '--->' in plist".to_owned());
    }
    Ok(end + 3)
}

/// Find the byte offset of the closing `>` of an XML tag, respecting quoted attributes
/// and advancing strictly on UTF-8 character boundaries.
fn find_tag_close(s: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (idx, ch) in s.char_indices() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '>' => return Some(idx),
            None => {}
        }
    }
    None
}

/// Parse one complete XML element starting at `s` (after trivia) and return
/// `(tag_name, full_element_slice, remaining_slice)`. Strictly UTF-8 char-boundary safe.
fn parse_xml_element(input: &str) -> Result<(&str, &str, &str), String> {
    let s = skip_xml_trivia(input)?;
    if !s.starts_with('<') || s.starts_with("</") {
        return Err("expected XML opening tag in plist".to_owned());
    }
    let close_idx = find_tag_close(s).ok_or_else(|| "unterminated XML opening tag".to_owned())?;
    let open_tag = &s[1..close_idx];
    let self_closing = open_tag.trim_end().ends_with('/');
    let tag_name = open_tag
        .trim_end_matches('/')
        .split_whitespace()
        .next()
        .filter(|n| !n.is_empty())
        .ok_or_else(|| "empty XML tag name in plist".to_owned())?;

    let after_open = close_idx + 1;
    if self_closing {
        return Ok((tag_name, &s[..after_open], &s[after_open..]));
    }

    let mut depth = 1usize;
    let mut pos = after_open;
    let close_marker = format!("</{tag_name}>");
    let open_prefix = format!("<{tag_name}");

    while pos < s.len() {
        let rem = &s[pos..];
        if let Some(after_comment) = rem.strip_prefix("<!--") {
            pos += 4 + xml_comment_len(after_comment)?;
        } else if let Some(after_cdata) = rem.strip_prefix("<![CDATA[") {
            let end = after_cdata
                .find("]]>")
                .ok_or_else(|| "unterminated CDATA section in plist".to_owned())?;
            pos += 9 + end + 3;
        } else if rem.starts_with(&close_marker) {
            depth -= 1;
            pos += close_marker.len();
            if depth == 0 {
                return Ok((tag_name, &s[..pos], &s[pos..]));
            }
        } else if rem.starts_with(&open_prefix)
            && rem[open_prefix.len()..]
                .chars()
                .next()
                .is_some_and(|c| c == '>' || c == '/' || c.is_whitespace())
        {
            let inner_close = find_tag_close(rem)
                .ok_or_else(|| format!("unterminated <{tag_name}> tag in plist"))?;
            let inner_self_closing = rem[1..inner_close].trim_end().ends_with('/');
            if !inner_self_closing {
                depth += 1;
            }
            pos += inner_close + 1;
        } else {
            let ch = rem.chars().next().expect("pos < s.len()");
            pos += ch.len_utf8();
        }
    }

    Err(format!("unclosed <{tag_name}> element in plist"))
}

/// How deep plist arrays and dictionaries may nest. The deepest plist a LaunchAgent
/// needs is a few levels; the bound keeps validation linear and the recursion short.
const MAX_PLIST_DEPTH: usize = 32;

/// Validate one complete plist value element (as returned by [`parse_xml_element`]):
/// a known plist element with no attributes, text-only content for scalars, and a
/// strictly alternating `<key>`/value sequence for every nested `<dict>`.
fn validate_plist_value(elem: &str) -> Result<(), String> {
    validate_plist_value_at(elem, 0)
}

fn validate_plist_value_at(elem: &str, depth: usize) -> Result<(), String> {
    if depth > MAX_PLIST_DEPTH {
        return Err(format!(
            "plist values nest deeper than {MAX_PLIST_DEPTH} levels"
        ));
    }
    let close_idx = find_tag_close(elem).ok_or_else(|| "unterminated XML tag".to_owned())?;
    let open_tag = &elem[1..close_idx];
    let self_closing = open_tag.trim_end().ends_with('/');
    let open_tag = open_tag.trim_end().trim_end_matches('/');
    let name = open_tag.trim_end();
    if name.is_empty() || name.contains(char::is_whitespace) {
        return Err(format!("unsupported plist element <{open_tag}>"));
    }
    let inner = if self_closing {
        ""
    } else {
        elem[close_idx + 1..]
            .strip_suffix(&format!("</{name}>"))
            .ok_or_else(|| format!("malformed </{name}> closing tag in plist"))?
    };
    match name {
        "string" | "integer" | "real" | "date" | "data" => {
            if decode_xml_text(inner).is_none() {
                return Err(format!("unsupported markup inside a plist <{name}>"));
            }
        }
        "true" | "false" => {
            if !skip_xml_trivia(inner)?.is_empty() {
                return Err(format!("unexpected content inside a plist <{name}>"));
            }
        }
        "array" => {
            let mut rest = skip_xml_trivia(inner)?;
            while !rest.is_empty() {
                let (_, value, after) = parse_xml_element(rest)?;
                validate_plist_value_at(value, depth + 1)?;
                rest = skip_xml_trivia(after)?;
            }
        }
        "dict" => {
            let mut rest = skip_xml_trivia(inner)?;
            while !rest.is_empty() {
                let (key_tag, key_elem, after_key) = parse_xml_element(rest)?;
                if key_tag != "key" {
                    return Err(format!("expected <key> in plist <dict>, found <{key_tag}>"));
                }
                key_elem
                    .strip_prefix("<key>")
                    .and_then(|k| k.strip_suffix("</key>"))
                    .and_then(decode_xml_text)
                    .ok_or_else(|| "unsupported markup in a plist <key>".to_owned())?;
                if skip_xml_trivia(after_key)?.is_empty() {
                    return Err("plist <key> without a value".to_owned());
                }
                let (_, value, after_value) = parse_xml_element(after_key)?;
                validate_plist_value_at(value, depth + 1)?;
                rest = skip_xml_trivia(after_value)?;
            }
        }
        other => return Err(format!("unsupported plist element <{other}>")),
    }
    Ok(())
}

/// Extract the top-level `<key>EnvironmentVariables</key>` + `<dict>...</dict>` block
/// from an XML plist by parsing the top-level `<plist><dict>` key-value pairs.
/// Every `(key, value tag, value element)` of the plist's top-level `<dict>`, after the
/// whole document is validated: only trivia may follow the root and its dictionary, every
/// nested value must be a well-formed plist value, and every key must decode.
fn plist_top_level_entries(plist: &str) -> Result<Vec<(String, &str, &str)>, String> {
    if !plist.chars().all(is_valid_xml10_char) {
        return Err("plist contains characters forbidden by XML 1.0".to_owned());
    }
    let s = skip_xml_trivia(plist)?;
    let (root_tag, root_elem, after_root) = parse_xml_element(s)?;
    if root_tag != "plist" {
        return Err(format!("expected <plist> root element, found <{root_tag}>"));
    }
    let open_end =
        find_tag_close(root_elem).ok_or_else(|| "malformed <plist> opening tag".to_owned())?;
    let plist_body = root_elem[open_end + 1..]
        .strip_suffix("</plist>")
        .ok_or_else(|| "malformed </plist> closing tag".to_owned())?;

    let (dict_tag, dict_elem, after_dict) = parse_xml_element(plist_body)?;
    if dict_tag != "dict" {
        return Err(format!(
            "expected top-level <dict> in plist, found <{dict_tag}>"
        ));
    }
    // Parse the whole document before any of it is used: a malformed block can never be
    // copied into the rewritten LaunchAgent or read as an argument.
    if !skip_xml_trivia(after_root)?.is_empty() || !skip_xml_trivia(after_dict)?.is_empty() {
        return Err("unexpected content after the plist root <dict>".to_owned());
    }
    validate_plist_value(dict_elem)?;
    let dict_open_end =
        find_tag_close(dict_elem).ok_or_else(|| "malformed <dict> opening tag".to_owned())?;
    if dict_elem[1..dict_open_end].trim_end().ends_with('/') {
        return Ok(Vec::new());
    }
    let mut cursor = dict_elem[dict_open_end + 1..]
        .strip_suffix("</dict>")
        .ok_or_else(|| "malformed </dict> closing tag".to_owned())?;

    let mut entries = Vec::new();
    loop {
        cursor = skip_xml_trivia(cursor)?;
        if cursor.is_empty() {
            return Ok(entries);
        }
        let (key_tag, key_elem, after_key) = parse_xml_element(cursor)?;
        if key_tag != "key" {
            return Err(format!(
                "expected <key> in top-level plist <dict>, found <{key_tag}>"
            ));
        }
        let (val_tag, val_elem, after_val) = parse_xml_element(after_key)?;
        // A key we cannot decode might be one we read; refusing is safer than guessing.
        let key_text = key_elem
            .strip_prefix("<key>")
            .and_then(|k| k.strip_suffix("</key>"))
            .and_then(decode_xml_text)
            .ok_or_else(|| "unsupported markup in a top-level plist <key>".to_owned())?;
        entries.push((key_text, val_tag, val_elem));
        cursor = after_val;
    }
}

/// The one top-level value of `key`, or `None` when absent; `Err` when it appears twice.
fn plist_top_level_value<'p>(
    plist: &'p str,
    key: &str,
) -> Result<Option<(&'p str, &'p str)>, String> {
    let mut found = None;
    for (name, tag, elem) in plist_top_level_entries(plist)? {
        if name == key {
            if found.is_some() {
                return Err(format!("plist has more than one {key} key"));
            }
            found = Some((tag, elem));
        }
    }
    Ok(found)
}

fn try_extract_plist_env_block(plist: &str) -> Result<Option<String>, String> {
    const KEY_TAG: &str = "<key>EnvironmentVariables</key>";
    match plist_top_level_value(plist, "EnvironmentVariables")? {
        None => Ok(None),
        Some(("dict", elem)) => Ok(Some(format!("\t{KEY_TAG}\n\t{elem}\n"))),
        Some((tag, _)) => Err(format!(
            "expected <dict> for EnvironmentVariables, found <{tag}>"
        )),
    }
}

/// The LaunchAgent's `ProgramArguments`, read through the validated plist parser and
/// decoded the way launchd reads them: named entities, numeric character references and
/// CDATA, with literal whitespace kept. `Ok(None)` when the key is absent. Fails on a
/// malformed plist, a duplicate key, a value that is not an `<array>` of `<string>`s, or
/// a string with markup this reader does not decode.
pub fn try_extract_plist_program_args(plist: &str) -> Result<Option<Vec<String>>, String> {
    let Some((tag, elem)) = plist_top_level_value(plist, "ProgramArguments")? else {
        return Ok(None);
    };
    if tag != "array" {
        return Err(format!(
            "expected <array> for ProgramArguments, found <{tag}>"
        ));
    }
    let open_end =
        find_tag_close(elem).ok_or_else(|| "malformed <array> opening tag".to_owned())?;
    if elem[1..open_end].trim_end().ends_with('/') {
        return Ok(Some(Vec::new()));
    }
    let mut cursor = elem[open_end + 1..]
        .strip_suffix("</array>")
        .ok_or_else(|| "malformed </array> closing tag".to_owned())?;
    let mut args = Vec::new();
    loop {
        cursor = skip_xml_trivia(cursor)?;
        if cursor.is_empty() {
            return Ok(Some(args));
        }
        let (val_tag, val_elem, after) = parse_xml_element(cursor)?;
        if val_tag != "string" {
            return Err(format!("ProgramArguments holds a <{val_tag}>"));
        }
        let close = find_tag_close(val_elem).ok_or_else(|| "malformed <string>".to_owned())?;
        let value = if val_elem[1..close].trim_end().ends_with('/') {
            String::new()
        } else {
            val_elem[close + 1..]
                .strip_suffix("</string>")
                .and_then(decode_xml_text)
                .ok_or_else(|| "unsupported markup in a ProgramArguments <string>".to_owned())?
        };
        args.push(value);
        cursor = after;
    }
}

/// The folder-locating variables ([`crate::process_probe::FOLDER_ENV_KEYS`]) that the
/// LaunchAgent sets in `EnvironmentVariables`, read through the validated plist parser
/// and kept verbatim (an empty value is kept: Go treats it as unset). Fails on any form
/// it does not read exactly: a malformed plist, a duplicate key, a value that is not a
/// `<string>`, or markup it does not decode.
pub fn try_extract_plist_folder_env(
    plist: &str,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let mut out = std::collections::BTreeMap::new();
    let Some((tag, dict_elem)) = plist_top_level_value(plist, "EnvironmentVariables")? else {
        return Ok(out);
    };
    if tag != "dict" {
        return Err(format!(
            "expected <dict> for EnvironmentVariables, found <{tag}>"
        ));
    }
    let open_end =
        find_tag_close(dict_elem).ok_or_else(|| "malformed <dict> opening tag".to_owned())?;
    if dict_elem[1..open_end].trim_end().ends_with('/') {
        return Ok(out);
    }
    let mut cursor = dict_elem[open_end + 1..]
        .strip_suffix("</dict>")
        .ok_or_else(|| "malformed </dict> closing tag".to_owned())?;
    loop {
        cursor = skip_xml_trivia(cursor)?;
        if cursor.is_empty() {
            return Ok(out);
        }
        let (_, key_elem, after_key) = parse_xml_element(cursor)?;
        let name = key_elem
            .strip_prefix("<key>")
            .and_then(|k| k.strip_suffix("</key>"))
            .and_then(decode_xml_text)
            .ok_or_else(|| "unsupported markup in an EnvironmentVariables <key>".to_owned())?;
        let (val_tag, val_elem, after_val) = parse_xml_element(after_key)?;
        cursor = after_val;
        if !crate::process_probe::FOLDER_ENV_KEYS.contains(&name.as_str()) {
            continue;
        }
        if out.contains_key(&name) {
            return Err(format!("the LaunchAgent sets {name} more than once"));
        }
        if val_tag != "string" {
            return Err(format!("the LaunchAgent sets {name} to a <{val_tag}>"));
        }
        let close = find_tag_close(val_elem).ok_or_else(|| "malformed <string>".to_owned())?;
        let value = if val_elem[1..close].trim_end().ends_with('/') {
            String::new()
        } else {
            val_elem[close + 1..]
                .strip_suffix("</string>")
                .and_then(decode_xml_text)
                .ok_or_else(|| format!("unsupported markup in the LaunchAgent's {name}"))?
        };
        out.insert(name, value);
    }
}

/// Read `key` from the LaunchAgent's `EnvironmentVariables`, through the validated
/// plist parser. The value is returned verbatim (`None` when absent or empty, which Go
/// treats as unset). Fails, so takeover refuses, on any form it does not read exactly:
/// a malformed plist, a duplicate key, a value that is not a `<string>`, or another
/// variable that decides the helper's data folder (`HOME`, `XDG_DATA_HOME`, `APPDATA`,
/// `USERPROFILE`).
pub fn try_extract_plist_env_var(plist: &str, key: &str) -> Result<Option<String>, String> {
    let Some(block) = try_extract_plist_env_block(plist)? else {
        return Ok(None);
    };
    let after_key = block
        .trim_start()
        .strip_prefix("<key>EnvironmentVariables</key>")
        .ok_or_else(|| "malformed EnvironmentVariables block".to_owned())?;
    let (_, dict_elem, _) = parse_xml_element(after_key)?;
    let open_end =
        find_tag_close(dict_elem).ok_or_else(|| "malformed <dict> opening tag".to_owned())?;
    if dict_elem[1..open_end].trim_end().ends_with('/') {
        return Ok(None);
    }
    let mut cursor = dict_elem[open_end + 1..]
        .strip_suffix("</dict>")
        .ok_or_else(|| "malformed </dict> closing tag".to_owned())?;
    let mut found: Option<Option<String>> = None;
    loop {
        cursor = skip_xml_trivia(cursor)?;
        if cursor.is_empty() {
            return Ok(found.flatten());
        }
        let (_, key_elem, after_key) = parse_xml_element(cursor)?;
        let name = key_elem
            .strip_prefix("<key>")
            .and_then(|k| k.strip_suffix("</key>"))
            .and_then(decode_xml_text)
            .ok_or_else(|| "unsupported markup in an EnvironmentVariables <key>".to_owned())?;
        let (val_tag, val_elem, after_val) = parse_xml_element(after_key)?;
        cursor = after_val;
        if !crate::process_probe::FOLDER_ENV_KEYS.contains(&name.as_str()) {
            continue;
        }
        if name != key {
            return Err(format!(
                "the LaunchAgent sets {name}, which decides the helper's data folder"
            ));
        }
        if found.is_some() {
            return Err(format!("the LaunchAgent sets {name} more than once"));
        }
        if val_tag != "string" {
            return Err(format!("the LaunchAgent sets {name} to a <{val_tag}>"));
        }
        let close = find_tag_close(val_elem).ok_or_else(|| "malformed <string>".to_owned())?;
        let value = if val_elem[1..close].trim_end().ends_with('/') {
            String::new()
        } else {
            val_elem[close + 1..]
                .strip_suffix("</string>")
                .and_then(decode_xml_text)
                .ok_or_else(|| format!("unsupported markup in the LaunchAgent's {name}"))?
        };
        found = Some((!value.is_empty()).then_some(value));
    }
}

/// Render a Linux systemd `--user` unit matching Go `internal/bgservice/render.go:53-66`.
pub fn render_systemd_user_unit(exec_path: &str, args: &[String], description: &str) -> String {
    let mut exec_parts = Vec::with_capacity(args.len() + 1);
    exec_parts.push(systemd_quote_exec(exec_path));
    for arg in args {
        exec_parts.push(systemd_quote(arg));
    }
    format!(
        "[Unit]\nDescription={description}\nStartLimitIntervalSec=0\n\n\
         [Service]\nType=simple\nExecStart={}\nRestart=always\nRestartSec=5\n\n\
         [Install]\nWantedBy=default.target\n",
        exec_parts.join(" ")
    )
}

/// How often Windows starts the helper again. Only one runs at a time (`IgnoreNew`).
const TASK_ROUND: &str = "<Interval>PT5M</Interval>";
/// Any time that is over, so that the rounds run at once.
const TASK_ROUNDS_FROM: &str = "2026-01-01T00:00:00";

/// Render a Windows Task Scheduler XML definition with properly quoted `<Arguments>`
/// so `--data-dir` paths containing spaces work cleanly (fixes Go `render.go:95`).
///
/// Go asks Windows for a restart after a failure, three times. A helper ends itself after each
/// update, so this task has a start every few minutes instead. The start at sign-in alone could
/// not have such rounds: they would begin only with the next sign-in.
pub fn render_windows_task_xml(
    exec_path: &str,
    args: &[String],
    user_id: &str,
    description: &str,
) -> String {
    let command = xml_escape(exec_path);
    let joined_args = args
        .iter()
        .map(|a| quote_windows_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    let arguments = xml_escape(&joined_args);
    let desc = xml_escape(description);
    let uid = xml_escape(user_id);

    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n");
    out.push_str(
        "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n",
    );
    out.push_str(&format!(
        "  <RegistrationInfo>\n    <Description>{desc}</Description>\n  </RegistrationInfo>\n"
    ));
    out.push_str("  <Triggers>\n    <LogonTrigger>\n      <Enabled>true</Enabled>\n");
    if !user_id.is_empty() {
        out.push_str(&format!("      <UserId>{uid}</UserId>\n"));
    }
    out.push_str("    </LogonTrigger>\n    <TimeTrigger>\n      <Repetition>\n");
    out.push_str(&format!("        {TASK_ROUND}\n"));
    out.push_str("        <StopAtDurationEnd>false</StopAtDurationEnd>\n      </Repetition>\n");
    out.push_str(&format!(
        "      <StartBoundary>{TASK_ROUNDS_FROM}</StartBoundary>\n"
    ));
    out.push_str("      <Enabled>true</Enabled>\n    </TimeTrigger>\n  </Triggers>\n");
    out.push_str("  <Principals>\n    <Principal id=\"Author\">\n");
    if !user_id.is_empty() {
        out.push_str(&format!("      <UserId>{uid}</UserId>\n"));
    }
    out.push_str("      <LogonType>InteractiveToken</LogonType>\n");
    out.push_str("      <RunLevel>LeastPrivilege</RunLevel>\n");
    out.push_str("    </Principal>\n  </Principals>\n");
    out.push_str("  <Settings>\n");
    out.push_str("    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n");
    out.push_str("    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n");
    out.push_str("    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n");
    out.push_str("    <AllowHardTerminate>true</AllowHardTerminate>\n");
    out.push_str("    <StartWhenAvailable>true</StartWhenAvailable>\n");
    out.push_str("    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\n");
    out.push_str("    <AllowStartOnDemand>true</AllowStartOnDemand>\n");
    out.push_str("    <Enabled>true</Enabled>\n");
    out.push_str("    <Hidden>false</Hidden>\n");
    out.push_str("    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n");
    out.push_str("  </Settings>\n");
    out.push_str("  <Actions Context=\"Author\">\n    <Exec>\n");
    out.push_str(&format!("      <Command>{command}</Command>\n"));
    if !arguments.is_empty() {
        out.push_str(&format!("      <Arguments>{arguments}</Arguments>\n"));
    }
    out.push_str("    </Exec>\n  </Actions>\n</Task>\n");
    out
}

/// Encode XML as UTF-16LE with BOM, as required by `schtasks.exe /create /xml`.
pub fn utf16le_with_bom(s: &str) -> Vec<u8> {
    let mut buf = Vec::with_capacity(2 + s.len() * 2);
    buf.extend_from_slice(&[0xFF, 0xFE]);
    for unit in s.encode_utf16() {
        buf.extend_from_slice(&unit.to_le_bytes());
    }
    buf
}

/// Live OS helper manager.
pub struct OsHelperManager {
    pub log_dir: PathBuf,
    pub app_dir: PathBuf,
}

impl OsHelperManager {
    pub fn new(app_dir: &Path) -> Self {
        Self {
            log_dir: app_dir.join("logs"),
            app_dir: app_dir.to_path_buf(),
        }
    }
}

impl HelperManager for OsHelperManager {
    fn try_lock_registration(&self) -> Result<Option<RegistrationLock>, String> {
        try_lock_registration_at(&registration_lock_path()?)
    }

    fn registration_binding(&self, app_dir: &Path) -> Result<Option<RegistrationBinding>, String> {
        let registrar = crate::takeover::OsHelperRegistrar::new(&self.app_dir);
        let on_disk = crate::takeover::registration_binding_for(
            &registrar,
            crate::paths::TargetOs::current(),
            app_dir,
        )?;
        Ok(Some(crate::takeover::effective_registration_binding(
            on_disk,
            registrar.active_registration_binding(app_dir),
        )))
    }

    fn status(&self) -> Result<HelperStatus, String> {
        self.status_with_timeout(DEFAULT_STOP_TIMEOUT)
    }

    fn status_with_timeout(&self, timeout: Duration) -> Result<HelperStatus, String> {
        let deadline = Instant::now() + timeout;
        #[cfg(target_os = "macos")]
        {
            let mut st = HelperStatus {
                installed: false,
                running: false,
                label: DEFAULT_LABEL.to_owned(),
            };
            if let Ok(home) = std::env::var("HOME") {
                let plist = Path::new(&home)
                    .join("Library")
                    .join("LaunchAgents")
                    .join(format!("{DEFAULT_LABEL}.plist"));
                if plist.exists() {
                    st.installed = true;
                }
            }
            let uid = current_uid_string();
            let target = format!("gui/{uid}/{DEFAULT_LABEL}");
            let mut cmd = Command::new("launchctl");
            cmd.args(["print", &target]);
            let remaining = deadline.saturating_duration_since(Instant::now());
            let res = run_command_with_timeout(cmd, remaining, "launchctl print").map(|out| {
                (
                    out.status.success(),
                    String::from_utf8_lossy(&out.stdout).into_owned(),
                    String::from_utf8_lossy(&out.stderr).into_owned(),
                )
            });
            if let Some(running) = classify_macos_launchctl_print(res)? {
                st.installed = true;
                st.running = running;
            }
            Ok(st)
        }
        #[cfg(target_os = "windows")]
        {
            let mut st = HelperStatus {
                installed: false,
                running: false,
                label: WINDOWS_TASK_NAME.to_owned(),
            };
            let mut cmd = Command::new("schtasks");
            cmd.args(["/query", "/tn", WINDOWS_TASK_NAME, "/fo", "list"]);
            let remaining = deadline.saturating_duration_since(Instant::now());
            let res = run_command_with_timeout(cmd, remaining, "schtasks /query").map(|out| {
                (
                    out.status.success(),
                    String::from_utf8_lossy(&out.stdout).into_owned(),
                    String::from_utf8_lossy(&out.stderr).into_owned(),
                )
            });
            let (installed, running) = resolve_windows_schtasks_status(res, || {
                let ps_remaining = deadline.saturating_duration_since(Instant::now());
                query_windows_task_state(WINDOWS_TASK_NAME, ps_remaining)
            })?;
            st.installed = installed;
            st.running = running;
            Ok(st)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let mut st = HelperStatus {
                installed: false,
                running: false,
                label: LINUX_UNIT_NAME.to_owned(),
            };
            if let Ok(home) = std::env::var("HOME") {
                let unit = Path::new(&home)
                    .join(".config")
                    .join("systemd")
                    .join("user")
                    .join(LINUX_UNIT_NAME);
                // A removal whose reload failed still counts as installed, so the
                // next cleanup routes through the removal and finishes the reload.
                if unit.exists() || systemd_removal_pending(&unit) {
                    st.installed = true;
                }
            }
            let mut cmd = Command::new("systemctl");
            cmd.args(["--user", "is-active", LINUX_UNIT_NAME]);
            let remaining = deadline.saturating_duration_since(Instant::now());
            let res =
                run_command_with_timeout(cmd, remaining, "systemctl --user is-active").map(|out| {
                    (
                        out.status.success(),
                        String::from_utf8_lossy(&out.stdout).into_owned(),
                        String::from_utf8_lossy(&out.stderr).into_owned(),
                    )
                });
            if classify_linux_systemctl_is_active(res)? {
                st.installed = true;
                st.running = true;
            }
            Ok(st)
        }
    }

    #[cfg(target_os = "windows")]
    fn registered_to_another_copy(&self) -> Result<Option<String>, String> {
        let this = std::env::current_exe().map_err(|e| format!("this program: {e}"))?;
        let program = query_windows_task_program(WINDOWS_TASK_NAME, DEFAULT_STOP_TIMEOUT)?;
        another_copy(program, &this)
    }

    fn running_helper(&self, timeout: Duration) -> Result<Option<RunningHelper>, String> {
        #[cfg(target_os = "macos")]
        {
            let (loaded, print, _) = launchctl_print_helper(timeout)?;
            let pid = if loaded {
                loaded_job_pid(&print)?
            } else {
                None
            };
            Ok(pid.map(RunningHelper::Process))
        }
        #[cfg(target_os = "windows")]
        {
            let program = query_windows_task_program(WINDOWS_TASK_NAME, timeout)?;
            Ok(program.map(RunningHelper::Program))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let mut cmd = Command::new("systemctl");
            cmd.args(["--user", "show", "-p", "MainPID", LINUX_UNIT_NAME]);
            let out = run_command_with_timeout(cmd, timeout, "systemctl --user show")?;
            if !out.status.success() {
                let why = String::from_utf8_lossy(&out.stderr);
                return Err(format!("systemctl --user show failed: {}", why.trim()));
            }
            let pid = systemd_main_pid(&String::from_utf8_lossy(&out.stdout))?;
            Ok(pid.map(RunningHelper::Process))
        }
    }

    fn stop(&self) -> Result<(), String> {
        self.stop_with_timeout(DEFAULT_STOP_TIMEOUT)
    }

    fn stop_with_timeout(&self, timeout: Duration) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let uid = current_uid_string();
            let target = format!("gui/{uid}/{DEFAULT_LABEL}");
            let mut cmd = Command::new("launchctl");
            cmd.args(["bootout", &target]);
            let out = run_command_with_timeout(cmd, timeout, "launchctl bootout")?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                // "could not find service" / "no such process" means already stopped.
                if !stderr.contains("could not find")
                    && !stderr.contains("no such process")
                    && !stderr.contains("not loaded")
                {
                    return Err(format!("launchctl bootout failed: {}", stderr.trim()));
                }
            }
            Ok(())
        }
        #[cfg(target_os = "windows")]
        {
            let mut cmd = Command::new("schtasks");
            cmd.args(["/end", "/tn", WINDOWS_TASK_NAME]);
            // Run `schtasks /end` under the remaining deadline; do not match localized
            // English error text (e.g. "not currently running"). `status()` / `stop_and_wait`
            // confirms whether the task is actually stopped (O2).
            let _out = run_command_with_timeout(cmd, timeout, "schtasks /end")?;
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let mut cmd = Command::new("systemctl");
            cmd.args(["--user", "stop", LINUX_UNIT_NAME]);
            let out = run_command_with_timeout(cmd, timeout, "systemctl --user stop")?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                if !stderr.contains("not loaded") && !stderr.contains("not found") {
                    return Err(format!("systemctl --user stop failed: {}", stderr.trim()));
                }
            }
            Ok(())
        }
    }

    fn uninstall(&self) -> Result<(), String> {
        stop_and_wait(self, DEFAULT_STOP_TIMEOUT, DEFAULT_STOP_POLL)?;
        #[cfg(target_os = "macos")]
        {
            if let Ok(home) = std::env::var("HOME") {
                let plist = Path::new(&home)
                    .join("Library")
                    .join("LaunchAgents")
                    .join(format!("{DEFAULT_LABEL}.plist"));
                if plist.exists() {
                    fs::remove_file(&plist)
                        .map_err(|e| format!("failed to remove LaunchAgent plist: {e}"))?;
                }
            }
            Ok(())
        }
        #[cfg(target_os = "windows")]
        {
            // An open step must not answer with the task from before this change, whatever
            // comes of it.
            crate::task_read::forget();
            let mut cmd = Command::new("schtasks");
            cmd.args(["/delete", "/tn", WINDOWS_TASK_NAME, "/f"]);
            let out = run_command_with_timeout(cmd, DEFAULT_STOP_TIMEOUT, "schtasks /delete");
            crate::task_read::forget();
            let out = out?;
            if !out.status.success() {
                let combined = format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                )
                .to_ascii_lowercase();
                if !combined.contains("cannot find") && !combined.contains("does not exist") {
                    return Err(format!("schtasks /delete failed: {}", combined.trim()));
                }
            }
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set while removing the systemd user unit".to_owned())?;
            let unit = Path::new(&home)
                .join(".config")
                .join("systemd")
                .join("user")
                .join(LINUX_UNIT_NAME);
            systemd_uninstall_with(&unit, |args| {
                let out = Command::new("systemctl")
                    .arg("--user")
                    .args(args)
                    .output()
                    .map_err(|e| format!("failed to run systemctl: {e}"))?;
                Ok((
                    out.status.success(),
                    String::from_utf8_lossy(&out.stderr).trim().to_owned(),
                ))
            })
        }
    }

    fn install(&self, exec_path: &str, args: &[String]) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set for LaunchAgent install".to_owned())?;
            let plist = Path::new(&home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist"));
            let stdout = self.log_dir.join("helper.out.log");
            let stderr = self.log_dir.join("helper.err.log");
            launch_agent_install_with(
                &plist,
                &self.log_dir,
                &current_uid_string(),
                |existing| {
                    try_render_launch_agent_plist_preserving_env(
                        DEFAULT_LABEL,
                        exec_path,
                        args,
                        &stdout.to_string_lossy(),
                        &stderr.to_string_lossy(),
                        existing,
                    )
                },
                |la_args| {
                    let out = Command::new("launchctl")
                        .args(la_args)
                        .output()
                        .map_err(|e| format!("failed to run launchctl: {e}"))?;
                    Ok((
                        out.status.success(),
                        String::from_utf8_lossy(&out.stderr).trim().to_owned(),
                    ))
                },
            )
        }
        #[cfg(target_os = "windows")]
        {
            let user_id = std::env::var("USERNAME").unwrap_or_default();
            let xml = render_windows_task_xml(exec_path, args, &user_id, HELPER_DESCRIPTION);
            let tmp =
                std::env::temp_dir().join(format!("cashpilot-task-{}.xml", std::process::id()));
            fs::write(&tmp, utf16le_with_bom(&xml)).map_err(|e| e.to_string())?;
            crate::task_read::forget();
            let out = Command::new("schtasks")
                .args(["/create", "/tn", WINDOWS_TASK_NAME, "/xml"])
                .arg(&tmp)
                .arg("/f")
                .output();
            crate::task_read::forget();
            let _ = fs::remove_file(&tmp);
            let out = out.map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "schtasks /create failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set for systemd user unit install".to_owned())?;
            let unit = Path::new(&home)
                .join(".config")
                .join("systemd")
                .join("user")
                .join(LINUX_UNIT_NAME);
            let content = render_systemd_user_unit(exec_path, args, HELPER_DESCRIPTION);
            let user = std::env::var("USER")
                .or_else(|_| std::env::var("LOGNAME"))
                .ok();
            let note = systemd_install_and_linger_with(
                &unit,
                &content,
                |sc_args| {
                    let out = Command::new("systemctl")
                        .arg("--user")
                        .args(sc_args)
                        .output()
                        .map_err(|e| format!("failed to run systemctl: {e}"))?;
                    Ok((
                        out.status.success(),
                        String::from_utf8_lossy(&out.stderr).trim().to_owned(),
                    ))
                },
                user.as_deref(),
                |lc_args| {
                    let out = Command::new("loginctl")
                        .args(lc_args)
                        .output()
                        .map_err(|e| format!("failed to run loginctl: {e}"))?;
                    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
                    text.push_str(&String::from_utf8_lossy(&out.stderr));
                    Ok((out.status.success(), text))
                },
            )?;
            if let Some(note) = note {
                eprintln!("{note}");
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn current_uid_string() -> String {
    unsafe { libc::getuid() }.to_string()
}

#[cfg(target_os = "windows")]
fn query_windows_task_state(task_name: &str, timeout: Duration) -> Result<Option<bool>, String> {
    parse_windows_ps_task_query(ask_windows_task(task_name, "[string]$task.State", timeout))
}

#[cfg(target_os = "windows")]
pub(crate) fn query_windows_task_exists(
    task_name: &str,
    timeout: Duration,
) -> Result<bool, String> {
    parse_windows_ps_task_exists(ask_windows_task(task_name, "[string]$task.State", timeout))
}

/// The program that the task starts, when that is all it does.
#[cfg(target_os = "windows")]
pub(crate) fn query_windows_task_program(
    task_name: &str,
    timeout: Duration,
) -> Result<Option<String>, String> {
    parse_windows_task_program(ask_windows_task(
        task_name,
        "$(if ($task.Definition.Actions.Count -eq 1) { 'path:' + $task.Definition.Actions.Item(1).Path })",
        timeout,
    ))
}

/// `path:` and the program, `absent`, or nothing when the task does something else too.
pub fn parse_windows_task_program(
    result: Result<(bool, String, String), String>,
) -> Result<Option<String>, String> {
    let (ok, stdout, stderr) = result?;
    if !ok {
        return Err(format!("PowerShell task query failed: {}", stderr.trim()));
    }
    Ok(stdout
        .trim_start_matches('\u{feff}')
        .trim()
        .strip_prefix("path:")
        .map(str::to_owned))
}

/// Connect `$s` to Task Scheduler, with UTF-8 output. It uses no PowerShell command such as
/// `New-Object`: for the first one PowerShell may look through every installed module, and that
/// took 22 to 31 seconds on a Windows computer with an ARM processor.
#[cfg(any(target_os = "windows", test))]
pub(crate) const WINDOWS_TASK_CONNECT: &str = "\
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)\n\
    $s = [Activator]::CreateInstance([type]::GetTypeFromProgID('Schedule.Service'))\n\
    $s.Connect()";

/// Write `value`, a PowerShell expression about `$task`, or `absent`.
#[cfg(target_os = "windows")]
fn ask_windows_task(
    task_name: &str,
    value: &str,
    timeout: Duration,
) -> Result<(bool, String, String), String> {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;

    let (folder, name) = match task_name.rfind('\\') {
        Some(i) => (
            format!("\\{}", task_name[..i].trim_matches('\\')),
            &task_name[i + 1..],
        ),
        None => ("\\".to_owned(), task_name),
    };
    let ps_lit = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let script = format!(
        "$ErrorActionPreference = 'Stop'\n\
         $ProgressPreference = 'SilentlyContinue'\n\
         {connect}\n\
         try {{ $task = $s.GetFolder({folder}).GetTask({name}) }} catch {{\n\
           for ($e = $_.Exception; $e; $e = $e.InnerException) {{\n\
             if ($e.HResult -eq -2147024894 -or $e.HResult -eq -2147024893) {{ [Console]::Out.Write('absent'); exit 0 }}\n\
           }}\n\
           throw\n\
         }}\n\
         [Console]::Out.Write({value})\n\
         exit 0\n",
        connect = WINDOWS_TASK_CONNECT,
        folder = ps_lit(&folder),
        name = ps_lit(name),
    );
    let mut utf16_bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16_bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let encoded = STANDARD.encode(utf16_bytes);
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded]);
    run_command_with_timeout(cmd, timeout, "powershell.exe task query").map(|out| {
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    })
}

#[cfg(test)]
mod tests {
    /// The caller holds the locks of a takeover, so a holder that never lets go must not
    /// keep it waiting without end.
    #[test]
    fn a_held_unit_lock_is_given_up_after_its_time() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("unit.lock");
        let held = fs::File::create(&path).unwrap();
        held.lock().unwrap();
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let lock = fs::File::options().write(true).open(&path).unwrap();
            let _ = tell.send(lock_waiting(
                &lock,
                &path,
                Duration::from_millis(100),
                &|| {},
            ));
        });
        let answer = told.recv_timeout(Duration::from_secs(20));
        drop(held);
        let why = answer.expect("it waits without end").unwrap_err();
        assert!(why.contains("unit.lock"), "{why}");
    }

    use super::*;

    /// A command (`Verb-Noun`) makes PowerShell look for its module, which can take longer than
    /// the time limit of the query.
    #[test]
    fn the_task_query_connects_without_a_powershell_command() {
        let command = WINDOWS_TASK_CONNECT
            .split(|c: char| !c.is_alphanumeric() && c != '-')
            .find(|word| word.trim_matches('-').contains('-'));
        assert_eq!(command, None);
    }

    /// A child process has a copy of every open handle for a moment. The second handle here
    /// is such a copy, and it must not keep the registration locked.
    #[test]
    fn a_released_registration_is_free_while_a_copy_of_its_handle_is_open() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("registration.lock");
        let held = try_lock_registration_at(&path).unwrap().unwrap();
        let copy = held._file.as_ref().unwrap().file.try_clone().unwrap();
        assert!(try_lock_registration_at(&path).unwrap().is_none());
        drop(held);
        assert!(try_lock_registration_at(&path).unwrap().is_some());
        drop(copy);
    }

    /// CodeRabbit #1446 4949085539: a command that writes more than one pipe buffer
    /// must finish. Waiting for exit before reading blocks the writer on a full pipe,
    /// so the old runner reported a timeout here.
    #[cfg(unix)]
    #[test]
    fn r7_runner_drains_large_output_while_the_command_runs() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "head -c 1048576 /dev/zero; head -c 300000 /dev/zero >&2",
        ]);
        let out = run_command_with_timeout(cmd, Duration::from_secs(20), "big writer")
            .expect("a 1 MiB writer must complete when its pipes are drained");
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 1_048_576);
        assert_eq!(out.stderr.len(), 300_000);
    }

    /// The deadline still bounds a command that never exits.
    #[cfg(unix)]
    #[test]
    fn r7_runner_kills_a_command_past_the_deadline() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 30"]);
        let start = Instant::now();
        let err = run_command_with_timeout(cmd, Duration::from_millis(200), "sleeper")
            .expect_err("a command past its deadline must fail");
        assert!(err.contains("timed out"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    /// CodeRabbit #1446 4949103112: a spent budget never starts another OS query.
    #[test]
    fn r7_runner_does_not_start_a_command_with_no_budget_left() {
        let cmd = Command::new("this-binary-does-not-exist-cashpilot-r7");
        let err = run_command_with_timeout(cmd, Duration::ZERO, "probe")
            .expect_err("a zero budget must refuse to start");
        assert!(err.contains("not started"), "{err}");
    }
}

#[cfg(test)]
mod b19j_install_tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn linger_runs_loginctl_enable_linger_for_the_user() {
        let calls = RefCell::new(Vec::new());
        let note = enable_linger_with(Some("alice"), |args| {
            calls.borrow_mut().push(args.join(" "));
            Ok((true, String::new()))
        });
        assert_eq!(note, None);
        assert_eq!(*calls.borrow(), ["enable-linger alice"]);
    }

    #[test]
    fn a_linger_failure_is_a_note_never_an_error() {
        let refused =
            enable_linger_with(Some("alice"), |_| Ok((false, "Access denied\n".to_owned())))
                .unwrap();
        assert!(refused.starts_with(LINGER_FAILED_NOTE), "{refused}");
        assert!(refused.ends_with("Access denied"), "{refused}");
        let missing = enable_linger_with(Some("alice"), |_| Err("no loginctl".to_owned())).unwrap();
        assert!(missing.ends_with("no loginctl"), "{missing}");
        let unknown = enable_linger_with(None, |_| panic!("no user, no call")).unwrap();
        assert!(unknown.starts_with(LINGER_FAILED_NOTE), "{unknown}");
    }

    #[test]
    fn install_enables_the_unit_then_asks_for_linger() {
        let dir = tempfile::tempdir().unwrap();
        let unit = dir
            .path()
            .join("systemd")
            .join("user")
            .join(LINUX_UNIT_NAME);
        let calls = RefCell::new(Vec::new());
        let note = systemd_install_and_linger_with(
            &unit,
            "[Unit]\n",
            |args| {
                calls
                    .borrow_mut()
                    .push(format!("systemctl --user {}", args.join(" ")));
                Ok((true, String::new()))
            },
            Some("alice"),
            |args| {
                calls
                    .borrow_mut()
                    .push(format!("loginctl {}", args.join(" ")));
                Ok((false, "denied".to_owned()))
            },
        )
        .unwrap();
        assert!(note.unwrap().ends_with("denied"));
        assert_eq!(
            *calls.borrow(),
            [
                "systemctl --user daemon-reload".to_owned(),
                format!("systemctl --user enable --now {LINUX_UNIT_NAME}"),
                "loginctl enable-linger alice".to_owned(),
            ]
        );
    }

    #[test]
    fn a_failed_enable_returns_before_linger() {
        let dir = tempfile::tempdir().unwrap();
        let unit = dir
            .path()
            .join("systemd")
            .join("user")
            .join(LINUX_UNIT_NAME);
        let err = systemd_install_and_linger_with(
            &unit,
            "[Unit]\n",
            |args| Ok((args[0] != "enable", "no bus".to_owned())),
            Some("alice"),
            |_| panic!("linger must not run after a failed install"),
        )
        .unwrap_err();
        assert!(err.contains("enable --now"), "{err}");
    }

    fn plist_paths(dir: &Path) -> (PathBuf, PathBuf) {
        (
            dir.join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist")),
            dir.join("logs"),
        )
    }

    #[test]
    fn launch_agent_install_falls_back_to_load_w_and_keeps_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let (plist, logs) = plist_paths(dir.path());
        std::fs::create_dir_all(plist.parent().unwrap()).unwrap();
        let old = render_launch_agent_plist(DEFAULT_LABEL, "/old", &[], "/o", "/e").replace(
            "</dict>\n</plist>",
            "\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>HTTPS_PROXY</key>\n\t\t<string>http://proxy.invalid:3128</string>\n\t</dict>\n</dict>\n</plist>",
        );
        std::fs::write(&plist, &old).unwrap();
        let calls = RefCell::new(Vec::new());
        launch_agent_install_with(
            &plist,
            &logs,
            "501",
            |existing| {
                try_render_launch_agent_plist_preserving_env(
                    DEFAULT_LABEL,
                    "/new",
                    &["--daemon".to_owned()],
                    "/o",
                    "/e",
                    existing,
                )
            },
            |args| {
                calls.borrow_mut().push(args.join(" "));
                Ok((
                    args[0] == "load",
                    "bootstrap: 5: Input/output error".to_owned(),
                ))
            },
        )
        .unwrap();
        let p = plist.to_string_lossy();
        assert_eq!(
            *calls.borrow(),
            [format!("bootstrap gui/501 {p}"), format!("load -w {p}")]
        );
        let written = std::fs::read_to_string(&plist).unwrap();
        assert!(written.contains("<string>/new</string>"));
        assert!(written.contains("HTTPS_PROXY"), "{written}");
        assert!(logs.is_dir());
        let tmp = plist.with_file_name(format!("{DEFAULT_LABEL}.plist.tmp"));
        assert!(!tmp.exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_launch_agent_plist_is_private_even_over_a_stale_temporary_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (plist, logs) = plist_paths(dir.path());
        std::fs::create_dir_all(plist.parent().unwrap()).unwrap();
        // A world-readable plist and a stale temporary file must not lend their mode.
        std::fs::write(&plist, "old").unwrap();
        std::fs::set_permissions(&plist, std::fs::Permissions::from_mode(0o644)).unwrap();
        let tmp = plist.with_file_name(format!("{DEFAULT_LABEL}.plist.tmp"));
        std::fs::write(&tmp, "stale").unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
        launch_agent_install_with(
            &plist,
            &logs,
            "501",
            |_| Ok("<plist/>".to_owned()),
            |_| Ok((true, String::new())),
        )
        .unwrap();
        let mode = std::fs::metadata(&plist).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(std::fs::read_to_string(&plist).unwrap(), "<plist/>");
    }

    #[test]
    fn launch_agent_install_reports_both_launchctl_failures() {
        let dir = tempfile::tempdir().unwrap();
        let (plist, logs) = plist_paths(dir.path());
        let err = launch_agent_install_with(
            &plist,
            &logs,
            "501",
            |_| Ok("<plist/>".to_owned()),
            |args| Ok((false, format!("{} refused", args[0]))),
        )
        .unwrap_err();
        assert_eq!(
            err,
            "launchctl bootstrap failed (bootstrap refused) and load -w fallback failed (load refused)"
        );
    }

    #[test]
    fn a_failed_plist_write_leaves_the_old_plist_whole() {
        let dir = tempfile::tempdir().unwrap();
        let (plist, logs) = plist_paths(dir.path());
        std::fs::create_dir_all(plist.parent().unwrap()).unwrap();
        std::fs::write(&plist, "old").unwrap();
        // A directory where the temporary file goes makes the write fail.
        let tmp = plist.with_file_name(format!("{DEFAULT_LABEL}.plist.tmp"));
        std::fs::create_dir_all(&tmp).unwrap();
        let err = launch_agent_install_with(
            &plist,
            &logs,
            "501",
            |_| Ok("new".to_owned()),
            |_| panic!("no load after a failed write"),
        )
        .unwrap_err();
        assert!(err.starts_with("write plist:"), "{err}");
        assert_eq!(std::fs::read_to_string(&plist).unwrap(), "old");
    }
}
