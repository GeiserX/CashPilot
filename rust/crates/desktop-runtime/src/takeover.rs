//! What a takeover is made of: the processes, the registration and the records.
//!
//! One entry point, [`run`], shared by `--daemon` and the window (after its
//! single-instance check), under `<appDir>/.takeover.lock`,
//! with `<appDir>/data/takeover.json` and `<appDir>/.takeover.run/3x-processes.json`.
//!
//! # What a takeover guarantees
//!
//! The old data is always kept, and there is always a way forward.
//!
//! 1. **Forward only.** Until the fence, a failure leaves the data and the old helper as
//!    they were. From the fence on, nothing gives control back: the next launch goes on.
//! 2. **No migration without a copy.** Once the old helper is stopped, the whole folder is
//!    copied into a private work folder and test-restored there. A copy equal to the
//!    newest one in `backups/` is dropped and that one is used; any other is published
//!    under the next `handover-NNNN-<time>` name. A published copy is never changed,
//!    replaced, renamed or deleted.
//! 3. **Unclear means refuse.** It stops, copies and changes nothing, and the text says
//!    what to do on this system.
//!
//! The data itself says whether it needs a migration: the store's read-only answer,
//! `config.json` and `data/.client_id`. `takeover.json` is only a hint, so losing it
//! never migrates a current folder again. `.takeover.run/fenced-from.json` marks an
//! unfinished takeover from the fence until after `Done`.
//!
//! # Order
//!
//! 1. Check the paths and decide. A current folder without an old helper starts here.
//! 2. Remove this takeover's own abandoned work folders, then check the room, then try a
//!    write, a sync and a rename in the real place.
//! 3. Fence the registration, then stop the old helper of this folder.
//! 4. Take `config.json.lock` before the files are listed, and keep it until
//!    `config.json` is saved, so a copy never holds half a pairing.
//! 5. Copy, test-restore, publish or reuse, and sync both parent folders.
//! 6. In one writer transaction, compare the database, `config.json` and
//!    `data/.client_id` with the copy before the first change. Changed inputs roll back
//!    and are copied again, once. Then save the database, `config.json` and the ID, in
//!    that order.
//! 7. Install this version's registration, write `Done`, remove the unfinished mark.
//!
//! Lock order: takeover, registration, `.migrate.lock`, `config.json.lock`, the
//! account's keychain, `.client_id.lock`. All waits share one deadline.
//!
//! What stays outside: an old version may add rows after the commit or overwrite
//! `config.json` after the save; the rows stay, and the next start sees the setting.
//! The daemon's work needs its own lock per folder for as long as it runs.
//!
//! Never calls `systemctl stop` or `schtasks /end`. On macOS it unloads (`launchctl
//! bootout`) only a loaded helper job that starts another executable, with the fence,
//! so launchd cannot restart the old program while the data folder migrates.

use crate::crypto::write_private_atomic;
use crate::handover::folder::link_count;
use crate::handover::old_vm::{OsVmHost, VmHost};
use crate::handover::{Stop, texts};
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use crate::helper::LINUX_UNIT_NAME;
#[cfg(target_os = "macos")]
use crate::helper::{
    DEFAULT_LABEL, Launchctl, bootstrap_launch_agent, launch_agent_is_disabled,
    launchctl_print_helper, loaded_job_fence_needs_bootout, loaded_job_leaves_this_folder,
    loaded_launch_agent, try_render_launch_agent_plist_preserving_env, unload_job_with,
};
use crate::helper::{
    HELPER_DESCRIPTION, LoadedLaunchAgent, RegistrationBinding, RegistrationLock,
    classify_loaded_launch_agent, helper_args, keep_windows_task_switches, quote_windows_arg,
    read_helper_record_strict, render_systemd_user_unit, render_windows_task_xml,
    windows_task_has_rounds, xml_unescape,
};
#[cfg(target_os = "windows")]
use crate::helper::{WINDOWS_TASK_NAME, utf16le_with_bom};
use crate::keychain::KeychainBackend;
use crate::paths::TargetOs;
use crate::process_probe::{self, LiveProcessProbe, SecondLooks, strip_linux_deleted_suffix};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const TAKEOVER_LOCK_FILE: &str = ".takeover.lock";
pub const TAKEOVER_STATE_REL: &str = "data/takeover.json";
pub const TAKEOVER_RUN_DIR: &str = ".takeover.run";
pub const PROCESSES_3X_FILE: &str = "3x-processes.json";
/// The programs of the old version, noted before the fence rewrites the registration, so
/// every retry still looks for them. While the file is there, a takeover is not finished.
pub const FENCED_FROM_FILE: &str = "fenced-from.json";
/// Present in `.takeover.run/` from just before takeover unloads a verified macOS job
/// that has no plist until its replacement is written,
/// so a takeover that stops in between still owes the replacement on its next run.
pub const REPLACE_UNLOADED_JOB_FILE: &str = "replace-unloaded-job";
const PROCESSES_3X_LOCK: &str = "3x-processes.lock";
/// How long a second copy waits for the one that is at work. On Windows that one reads the
/// scheduled task again before each change, and one read can take 50 s on a slow computer.
pub const DEFAULT_LOCK_WAIT_TIMEOUT: Duration =
    Duration::from_secs(if cfg!(windows) { 300 } else { 120 });
pub const DEFAULT_HELPER_STOP_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Minimum free disk headroom required before migrating (16 MiB).
pub const MIN_FREE_DISK_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerRole {
    Daemon,
    Window,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TakeoverState {
    Done,
    Refused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RegistrationStatus {
    Unchanged,
    Rewritten,
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeoverRecord {
    pub state: TakeoverState,
    pub reason: String,
    pub detail: String,
    pub at: String,
    /// Monotonic/epoch milliseconds when this record was written, used by waiters
    /// to ignore stale `refused` records from an earlier run (Finding 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
    pub registration: RegistrationStatus,
    /// The identity of this computer in this folder after the last finished takeover. A
    /// refusal keeps it, so a lost `.client_id` is written again with the same value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// The daemon has stopped its own attempts and waits for the user.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub daemon_waits: bool,
    /// Count of encrypted rows that could not be decrypted with the active master key
    /// and were preserved verbatim (F4).
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub undecryptable_rows: usize,
    /// This version has worked in the folder. A refusal keeps it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ours: bool,
    /// The user has not read yet what this version does not have
    /// ([`crate::handover::flow::news`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub news: bool,
}

impl TakeoverRecord {
    pub fn is_ours(&self) -> bool {
        self.ours || self.state == TakeoverState::Done
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeoverOutcome {
    pub state: TakeoverState,
    pub reason: String,
    pub detail: String,
    pub registration: RegistrationStatus,
    pub migrated: bool,
    pub stopped_pids: Vec<u32>,
    /// Number of undecryptable encrypted rows preserved verbatim during takeover (F4).
    pub undecryptable_rows: usize,
    /// This run gave a new copy of the data its name in `backups/`.
    pub published_copy: bool,
}

impl TakeoverOutcome {
    /// A refusal without a reason yet, in which nothing was done.
    pub(crate) fn refused() -> Self {
        Self {
            state: TakeoverState::Refused,
            reason: String::new(),
            detail: String::new(),
            registration: RegistrationStatus::Unchanged,
            migrated: false,
            stopped_pids: Vec::new(),
            undecryptable_rows: 0,
            published_copy: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecordedProcess {
    pub(crate) pid: u32,
    pub(crate) start_time_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordedProcessList {
    #[serde(default)]
    entries: Vec<RecordedProcess>,
    /// 3.0 executable paths that have recorded themselves in this app directory (R5-1).
    /// Persists across restarts so a moved 3.0 install still recognizes its prior 3.0
    /// registration path and never mistakes it for a 2.x helper.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    known_exes: Vec<String>,
}

pub use crate::handover::check::{CheckFinding, CheckReport, run_check};
pub use crate::handover::flow::{enter_folder, is_done_since, run, run_daemon_with_backoff};
pub use crate::process_probe::ObservedProcessRole;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcIdentity {
    pub exe_path: String,
    pub start_time_ms: i64,
    pub role: ObservedProcessRole,
    /// True when the process's OS command line (`argv`) was actually read.
    pub argv_known: bool,
    /// Explicit `--data-dir` / `-data-dir` binding parsed from the process's `argv`, if any.
    pub data_dir: Option<String>,
    /// See [`process_probe::names_a_settings_folder`].
    pub settings_dir_named: bool,
    /// True when the process's OS environment (`envp`) was read in full, so `env_vars`
    /// is authoritative.
    pub env_known: bool,
    /// The folder-locating variables (`CASHPILOT_DESKTOP_DATA_DIR`, `HOME`,
    /// `XDG_DATA_HOME`, `APPDATA`, `USERPROFILE`) from the process's own OS environment,
    /// verbatim. Read only when `env_known` is true.
    pub env_vars: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcProbe {
    Alive(ProcIdentity),
    Unreadable {
        exe_path: Option<String>,
        start_time_ms: Option<i64>,
        reason: String,
    },
    Gone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopSignal {
    Term,
    Kill,
}

pub trait ProcessTable: Send + Sync {
    fn list_pids(&self) -> Result<Vec<u32>, String>;
    /// One question of a search. All of them together wait at most one second for programs
    /// that are just ending.
    fn probe(&self, pid: u32) -> ProcProbe;
    /// A question about this one process, with a second of its own.
    fn probe_alone(&self, pid: u32) -> ProcProbe {
        self.probe(pid)
    }
    /// A single look, for a caller that asks again by itself or that must not wait.
    fn look(&self, pid: u32) -> ProcProbe {
        self.probe(pid)
    }
    fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String>;
    /// Whether the system says that another computer account owns this process. `false` also
    /// when it does not say.
    fn is_of_another_account(&self, _pid: u32) -> bool {
        false
    }
    /// Whether the system says that this account owns the process. `false` also when it does not
    /// say.
    fn is_of_this_account(&self, pid: u32) -> bool {
        !self.is_of_another_account(pid)
    }
    /// Which start of the process this is, whatever the clock says.
    fn start_mark(&self, _pid: u32) -> Option<crate::uninstall::StartMark> {
        None
    }
    /// The folder variables of a process that [`Self::probe`] says nothing about, by its ID and
    /// start time ([`process_probe::folder_env_of`]). `None`: not known.
    fn folder_env(&self, _pid: u32, _start_time_ms: i64) -> Option<BTreeMap<String, String>> {
        None
    }
    /// Which sign-in to the computer a process belongs to, by its ID and start time
    /// ([`process_probe::sign_in_of`]). `None`: not known.
    fn sign_in_of(&self, _pid: u32, _start_time_ms: i64) -> Option<u64> {
        None
    }
    /// The sign-in that this program belongs to. `None`: not known.
    fn own_sign_in(&self) -> Option<u64> {
        None
    }
    /// Another name of a program whose path cannot be read: what its command line says, or
    /// what the kernel noted.
    fn called_as(&self, _pid: u32) -> Option<String> {
        None
    }
    /// The programs other accounts run and whose name is `wanted`, for a note to the user.
    fn of_other_accounts(&self, _wanted: &dyn Fn(&str) -> bool) -> Vec<(u32, String)> {
        Vec::new()
    }
    /// Instance-bound signal verifying `expected` identity before delivering `sig`.
    /// Defaults to `signal(pid, sig)` for simple test doubles; `OsProcessTable`
    /// overrides this with the OS instance-bound verified stop path.
    fn signal_verified(
        &self,
        pid: u32,
        _expected: &ProcIdentity,
        sig: StopSignal,
    ) -> Result<(), String> {
        self.signal(pid, sig)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewriteResult {
    Rewritten,
    Unchanged,
}

/// Whether the process with this ID may be ended now. A service manager that unloads a job
/// ends the process it runs, so it asks this right before.
pub type MayEnd<'a> = &'a dyn Fn(u32) -> Result<(), String>;

pub trait HelperRegistrar: Send + Sync {
    /// Return `Ok(Some(exe))` when registered, `Ok(None)` ONLY when the registration
    /// does not exist (`NotFound`), or `Err` on permission/IO/query errors (Finding 7).
    fn registered_exe(&self) -> Result<Option<String>, String>;

    /// Prepare and validate the registration rewrite BEFORE stopping any old helper.
    /// Defaults to `Ok(())` for test doubles that do not model pre-stop validation.
    fn prepare_rewrite(&self, _exec_path: &str, _args: &[String]) -> Result<(), String> {
        Ok(())
    }

    /// Take the launch authority from the old version BEFORE its helper is stopped, so
    /// that any start the OS supervisor makes after the final scan runs `exec_path`, which
    /// waits for `.takeover.lock`, and never the old program. Linux and Windows rewrite
    /// the unit or task (and reload systemd) here; macOS unloads a loaded job that starts
    /// another executable and writes the plist without loading it, so a login
    /// loads this version and not the legacy plist; `rewrite_in_place` loads it at the end. Test doubles
    /// that do not model a supervisor keep the default.
    ///
    /// The unload ends the process launchd runs, so it happens only when `_may_end` accepts
    /// that process at that moment. Otherwise the job stays loaded, and it is an error.
    fn fence_launch_authority(
        &self,
        _exec_path: &str,
        _args: &[String],
        _may_end: MayEnd<'_>,
    ) -> Result<RewriteResult, String> {
        Ok(RewriteResult::Unchanged)
    }

    /// Whether the registration starts the helper with exactly `args`, so it serves this
    /// data folder. The registration is one per OS account: when it carries another
    /// folder's arguments, it serves that folder. Test doubles that do not model the
    /// arguments keep the default.
    fn registered_args_match(&self, _args: &[String]) -> Result<bool, String> {
        Ok(true)
    }

    /// The arguments the registration starts the helper with, after the executable, so
    /// an explicit `--data-dir` can be compared with a folder by identity, not by text.
    /// The OS registrar always reads them or fails (a systemd drop-in that may override
    /// `ExecStart=` fails too). `Ok(None)` is for test doubles that do not model them.
    fn registered_args(&self) -> Result<Option<Vec<String>>, String> {
        Ok(None)
    }

    /// Return `CASHPILOT_DESKTOP_DATA_DIR` set in the registration's environment
    /// (macOS LaunchAgent `<key>EnvironmentVariables</key>` or Linux systemd `Environment=`),
    /// or `Ok(None)` when absent or not applicable.
    fn registered_env_data_dir(&self) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// The folder-locating variables ([`process_probe::FOLDER_ENV_KEYS`]) that a bare
    /// registered helper (`--daemon` alone) starts with: the OS supervisor's environment
    /// for this user (launchd's user domain, the systemd user manager, the user's
    /// Task Scheduler environment) with the registration's own settings on top. The OS
    /// registrar always reads it or fails, so a bare registration's folder is decided by
    /// the environment its helper really gets, never by this session's environment.
    /// `Ok(None)` is for test doubles that do not model a supervisor.
    fn registered_helper_env(&self) -> Result<Option<BTreeMap<String, String>>, String> {
        Ok(None)
    }

    /// What the registration has that no version of CashPilot writes
    /// ([`crate::helper::unknown_setting`]). A new registration would lose it.
    fn unknown_setting(&self) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// The file beside the registration that may change what it does, or cannot be read: a
    /// systemd drop-in, or a unit that systemd takes instead. Other systems have none.
    fn registration_changed_by(&self) -> Option<PathBuf> {
        None
    }

    /// [`crate::helper::is_on_a_disk_image`].
    fn is_on_a_disk_image(&self, _exe: &str) -> bool {
        false
    }

    /// The helper job the service manager has loaded, whatever the registration on disk
    /// says. Only launchd keeps one after its plist changed or went away, so other systems
    /// and test doubles that do not model it answer `None` and ask nothing. `is_ours` tells
    /// whether this version has run from a program.
    fn loaded_job(
        &self,
        _own_exe: &str,
        _is_ours: IsOurs<'_>,
    ) -> Result<Option<LoadedJob>, String> {
        Ok(None)
    }

    /// Try to take the account-wide registration lock
    /// ([`crate::helper::try_lock_registration_at`]); `Ok(None)` while another process
    /// holds it. Test doubles that do not model it get an empty guard.
    fn try_lock_registration(&self) -> Result<Option<RegistrationLock>, String> {
        Ok(Some(RegistrationLock::unmodelled()))
    }

    /// Take the launch authority when no registration is on disk. On macOS launchd can
    /// keep a legacy job loaded after its plist is gone; that job must be unloaded
    /// before the stop as well. Other systems start nothing without a registration.
    /// Returns `true` when a job (proven to serve this folder) was unloaded: the takeover then
    /// writes a registration for this version in its place, so the folder keeps a
    /// background helper.
    ///
    /// `note(true)` runs after the job is verified and before it is unloaded; an error from
    /// it leaves the job loaded and is returned. `note(false)` says that the job was not
    /// unloaded after all. `may_end` is as in [`Self::fence_launch_authority`].
    fn fence_unregistered_launch_authority(
        &self,
        _exec_path: &str,
        _may_end: MayEnd<'_>,
        _note: &dyn Fn(bool) -> Result<(), String>,
    ) -> Result<bool, String> {
        Ok(false)
    }

    /// The registration's text as it is on disk (the plist, the unit or the task XML),
    /// so a write that keeps the executable and arguments but changes anything else is
    /// still seen as published. `Ok(None)` when there is none. Test doubles that do not
    /// model it keep the default.
    fn registration_content(&self) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// Before the `Done` path settles a replacement a takeover still owes: `Ok(())` when
    /// no helper job is loaded, or the loaded job runs this executable and is proven to
    /// serve this folder. A missing plist does not prove that launchd has no job loaded:
    /// a job of another folder, of another executable, or whose folder cannot be proven
    /// is an error, and the replacement stays owed. Other systems start nothing without
    /// a registration; test doubles that do not model a loaded job keep the default.
    fn check_loaded_job_for_replacement(&self, _exec_path: &str) -> Result<(), String> {
        Ok(())
    }

    /// When the registration on disk serves another folder, before the stop: `Ok(())` when
    /// no helper job is loaded, the loaded job runs `exec_path`, or the loaded job is
    /// proven to serve another folder. launchd keeps a job it loaded from an older plist,
    /// so the sibling's plist on disk does not prove who owns the loaded job. A job of
    /// another executable that serves this folder, or whose folder cannot be proven, is an
    /// error: the takeover refuses and touches neither the job nor the sibling's
    /// registration. Other systems start nothing but what the registration names; test
    /// doubles that do not model a loaded job keep the default.
    fn check_loaded_job_leaves_this_folder(&self, _exec_path: &str) -> Result<(), String> {
        Ok(())
    }

    /// Rewrite the helper registration on disk without stopping/restarting the job.
    /// When `force_reload` is true (takeover not yet `done`), Linux still runs
    /// `systemctl --user daemon-reload` even if the unit file is byte-equal (Finding 10).
    fn rewrite_in_place(
        &self,
        exec_path: &str,
        args: &[String],
        force_reload: bool,
    ) -> Result<RewriteResult, String>;
}

pub trait Clock: Send + Sync {
    fn now_rfc3339(&self) -> String;
    fn now_ms(&self) -> u64;
    /// Monotonic clock in milliseconds for elapsed-time deadlines (immune to wall-clock jumps).
    /// Defaults to `now_ms()` for deterministic fake clocks unless overridden.
    fn monotonic_ms(&self) -> u64 {
        self.now_ms()
    }
    fn sleep(&self, dur: Duration);
}

/// Windows Task Scheduler numeric state (`TASK_STATE` COM enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsTaskState {
    Unknown,
    Disabled,
    Queued,
    Ready,
    Running,
}

impl WindowsTaskState {
    /// A queued task counts too: Windows starts it as soon as it can, without asking again.
    pub const fn is_running(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

/// Parse Windows Task Scheduler numeric `State` from PowerShell output (T13, Finding 12).
/// Matches Go `internal/bgservice/taskcommand.go:47-49`: strips UTF-8 BOM and
/// whitespace, and accepts ONLY numeric codes `0..=4`. Anything else (including
/// English/localized strings, empty output, or out-of-range numbers) returns `Err`.
pub fn parse_windows_task_state(out: &str) -> Result<WindowsTaskState, String> {
    let trimmed = out.trim_start_matches('\u{feff}').trim();
    match trimmed {
        "0" => Ok(WindowsTaskState::Unknown),
        "1" => Ok(WindowsTaskState::Disabled),
        "2" => Ok(WindowsTaskState::Queued),
        "3" => Ok(WindowsTaskState::Ready),
        "4" => Ok(WindowsTaskState::Running),
        other => Err(format!(
            "invalid Windows Task Scheduler numeric state {other:?}; refusing to guess"
        )),
    }
}

pub struct TakeoverContext<'a> {
    pub role: CallerRole,
    pub os: TargetOs,
    pub app_dir: &'a Path,
    pub custom_data_dir: Option<&'a Path>,
    pub env: &'a BTreeMap<String, String>,
    pub own_pid: u32,
    pub parent_pid: Option<u32>,
    pub own_exe: &'a str,
    pub own_start_time_ms: i64,
    pub legacy_hostname: Option<&'a str>,
    pub processes: &'a dyn ProcessTable,
    pub registrar: &'a dyn HelperRegistrar,
    pub keychain: &'a dyn KeychainBackend,
    pub clock: &'a dyn Clock,
    pub lock_wait_timeout: Duration,
    pub stop_timeout: Duration,
    pub poll_interval: Duration,
    /// Optional override for available disk bytes (for deterministic tests; `None` queries real OS).
    pub free_disk_bytes_override: Option<Result<u64, String>>,
    /// The last attempt of this daemon published a copy and failed.
    pub published_last_time: bool,
    /// Where the guard of an old Secure VM is looked for.
    pub vm_host: &'a dyn VmHost,
}

impl<'a> TakeoverContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        role: CallerRole,
        os: TargetOs,
        app_dir: &'a Path,
        custom_data_dir: Option<&'a Path>,
        env: &'a BTreeMap<String, String>,
        own_pid: u32,
        parent_pid: Option<u32>,
        own_exe: &'a str,
        own_start_time_ms: i64,
        processes: &'a dyn ProcessTable,
        registrar: &'a dyn HelperRegistrar,
        keychain: &'a dyn KeychainBackend,
        clock: &'a dyn Clock,
    ) -> Self {
        Self {
            role,
            os,
            app_dir,
            custom_data_dir,
            env,
            own_pid,
            parent_pid,
            own_exe,
            own_start_time_ms,
            legacy_hostname: None,
            processes,
            registrar,
            keychain,
            clock,
            lock_wait_timeout: DEFAULT_LOCK_WAIT_TIMEOUT,
            stop_timeout: DEFAULT_HELPER_STOP_TIMEOUT,
            poll_interval: DEFAULT_POLL_INTERVAL,
            free_disk_bytes_override: None,
            published_last_time: false,
            vm_host: &OsVmHost,
        }
    }

    pub fn with_legacy_hostname(mut self, host: &'a str) -> Self {
        self.legacy_hostname = Some(host);
        self
    }

    pub fn with_timeouts(
        mut self,
        lock_wait_timeout: Duration,
        stop_timeout: Duration,
        poll_interval: Duration,
    ) -> Self {
        self.lock_wait_timeout = lock_wait_timeout;
        self.stop_timeout = stop_timeout;
        self.poll_interval = poll_interval;
        self
    }

    pub fn with_vm_host(mut self, vm_host: &'a dyn VmHost) -> Self {
        self.vm_host = vm_host;
        self
    }

    pub fn with_free_disk_bytes(mut self, free: Result<u64, String>) -> Self {
        self.free_disk_bytes_override = Some(free);
        self
    }
}

/// Read `data/takeover.json`. It is only a hint, so a damaged one counts as missing.
/// `Err` when it cannot be read at all.
pub fn read_takeover_record(app_dir: &Path) -> Result<Option<TakeoverRecord>, String> {
    let path = app_dir.join(TAKEOVER_STATE_REL);
    let raw = crate::fault::reached("look at", &path)
        .and_then(|()| crate::crypto::read_regular_file_nonblocking(&path));
    match raw {
        Ok(raw) => Ok(serde_json::from_str(&raw).ok()),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

pub(crate) fn write_takeover_record(app_dir: &Path, rec: &TakeoverRecord) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(rec)
        .map_err(|e| format!("failed to serialize takeover.json: {e}"))?;
    write_private_atomic(&app_dir.join(TAKEOVER_STATE_REL), &bytes)
        .map_err(|e| format!("failed to write takeover.json: {e}"))
}

/// How long the startup recorder waits for `3x-processes.lock` before it gives up.
pub const STARTUP_RECORD_LOCK_WAIT: Duration = Duration::from_secs(10);

const RECORD_LOCK_TIMEOUT: &str = "timed out waiting for 3x-processes.lock";

/// Whether a recorder error is the lock deadline passing (another process holds
/// `3x-processes.lock`), rather than a read or write failure.
pub fn is_record_lock_timeout(err: &str) -> bool {
    err.starts_with(RECORD_LOCK_TIMEOUT)
}

/// Record the current live 3.0 process into `<appDir>/.takeover.run/3x-processes.json`
/// at the very start of `main()` for EVERY mode (window, daemon, `--check`,
/// `--uninstall-cleanup`, headless, single-instance second process) (Finding 3). Waits
/// at most [`STARTUP_RECORD_LOCK_WAIT`] for the list's lock.
pub fn record_current_process_at_startup(app_dir: &Path) -> Result<(), String> {
    record_current_process_at_startup_within(app_dir, STARTUP_RECORD_LOCK_WAIT)
}

/// [`record_current_process_at_startup`] with its lock deadline: when another process
/// holds `3x-processes.lock` for `wait`, it returns an error that
/// [`is_record_lock_timeout`] recognizes, and writes nothing.
pub fn record_current_process_at_startup_within(
    app_dir: &Path,
    wait: Duration,
) -> Result<(), String> {
    let start_ms = process_probe::current_start_time_ms()?;
    let procs = OsProcessTable::new();
    let own_exe = std::env::current_exe()
        .ok()
        .map(|p| p.display().to_string());
    record_process_entry(
        app_dir,
        std::process::id(),
        start_ms,
        own_exe.as_deref(),
        TargetOs::current(),
        &procs,
        false,
        Some(wait),
    )
}

/// Append `(ctx.own_pid, ctx.own_start_time_ms)` to
/// `<appDir>/.takeover.run/3x-processes.json` atomically, pruning dead or
/// start-time-mismatched entries. Fails closed if `3x-processes.json` is corrupt
/// or unreadable (Finding 4).
pub fn record_self_process(ctx: &TakeoverContext<'_>) -> Result<(), String> {
    if ctx.own_start_time_ms <= 0 {
        return Err("cannot self-record: current process start time is unreadable".to_owned());
    }
    // The same deadline as the startup recorder: a process holding the list's lock
    // must not keep a window or daemon from reaching its `.takeover.lock` wait.
    record_process_entry(
        ctx.app_dir,
        ctx.own_pid,
        ctx.own_start_time_ms,
        Some(ctx.own_exe),
        ctx.os,
        ctx.processes,
        true,
        Some(STARTUP_RECORD_LOCK_WAIT),
    )
}

/// Try to lock `lock_file` within `wait`: one immediate attempt, then every later one
/// only before the deadline, after a sleep capped to the time left. A later attempt that
/// takes the lock once the deadline has passed (the holder released it between the
/// deadline check and that attempt) releases it again, so no lock is taken after the
/// deadline. `Ok(false)` when the deadline passed without the lock. `now` and `sleep`
/// are the clock and the pause between attempts.
pub(crate) fn try_lock_until(
    lock_file: &fs::File,
    wait: Duration,
    now: &dyn Fn() -> std::time::Instant,
    sleep: &dyn Fn(Duration),
) -> std::io::Result<bool> {
    let deadline = now() + wait;
    let mut first = true;
    loop {
        match lock_file.try_lock() {
            Ok(()) if first || now() < deadline => return Ok(true),
            Ok(()) => {
                lock_file.unlock()?;
                return Ok(false);
            }
            Err(fs::TryLockError::WouldBlock) => {
                first = false;
                let left = deadline.saturating_duration_since(now());
                if left.is_zero() {
                    return Ok(false);
                }
                sleep(left.min(Duration::from_millis(50)));
                if now() >= deadline {
                    return Ok(false);
                }
            }
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_process_entry(
    app_dir: &Path,
    own_pid: u32,
    own_start_time_ms: i64,
    own_exe: Option<&str>,
    os: TargetOs,
    processes: &dyn ProcessTable,
    create_app_dir: bool,
    lock_wait: Option<Duration>,
) -> Result<(), String> {
    let run_dir = app_dir.join(TAKEOVER_RUN_DIR);
    if create_app_dir {
        fs::create_dir_all(&run_dir)
            .map_err(|e| format!("failed to create {}: {e}", run_dir.display()))?;
    } else {
        match fs::create_dir(&run_dir) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("failed to create {}: {e}", run_dir.display())),
        }
    }

    let lock_file = crate::crypto::open_regular_lock_file(&run_dir.join(PROCESSES_3X_LOCK), true)
        .map_err(|e| format!("failed to open 3x-processes lock: {e}"))?;
    match lock_wait {
        None => lock_file
            .lock()
            .map_err(|e| format!("failed to lock 3x-processes: {e}"))?,
        Some(wait) => match try_lock_until(
            &lock_file,
            wait,
            &std::time::Instant::now,
            &std::thread::sleep,
        ) {
            Ok(true) => {}
            Ok(false) => {
                return Err(format!(
                    "{RECORD_LOCK_TIMEOUT} in {} after {} ms",
                    run_dir.display(),
                    wait.as_millis()
                ));
            }
            Err(e) => return Err(format!("failed to lock 3x-processes: {e}")),
        },
    }

    let list_path = run_dir.join(PROCESSES_3X_FILE);
    let existing = match read_recorded_3x_list_unlocked(&list_path) {
        Ok(list) => list,
        Err(err) => {
            let _ = lock_file.unlock();
            return Err(err);
        }
    };

    // Prune entries whose PID is no longer alive with the recorded start time.
    // Keep entries whose probe is Unreadable (fail safe: never drop a live 3.0 entry).
    let mut entries: Vec<RecordedProcess> = existing
        .entries
        .into_iter()
        .filter(|e| {
            if e.pid == own_pid {
                return false;
            }
            // Never a wait under this lock. What is still ending goes with a later start.
            match processes.look(e.pid) {
                ProcProbe::Alive(id) => id.start_time_ms == e.start_time_ms,
                ProcProbe::Unreadable { .. } => true,
                ProcProbe::Gone => false,
            }
        })
        .collect();

    entries.push(RecordedProcess {
        pid: own_pid,
        start_time_ms: own_start_time_ms,
    });

    let mut known_exes = existing.known_exes;
    if let Some(exe) = own_exe
        && !exe.trim().is_empty()
        && !matches_any_target(exe, &known_exes, os)
    {
        known_exes.push(exe.to_owned());
    }

    let bytes = serde_json::to_vec_pretty(&RecordedProcessList {
        entries,
        known_exes,
    })
    .map_err(|e| format!("failed to serialize 3x-processes.json: {e}"))?;
    let write_res = write_private_atomic(&list_path, &bytes)
        .map_err(|e| format!("failed to write 3x-processes.json: {e}"));
    let _ = lock_file.unlock();
    write_res
}

/// Strictly read `<appDir>/.takeover.run/3x-processes.json` (Finding 4).
/// ONLY `ErrorKind::NotFound` returns `Ok(Vec::new())`. Any IO or JSON parse error
/// returns `Err`, which causes takeover to refuse with `old_helper_alive`.
pub(crate) fn read_recorded_3x(app_dir: &Path) -> Result<Vec<RecordedProcess>, String> {
    read_recorded_3x_list(app_dir).map(|l| l.entries)
}

fn read_recorded_3x_list(app_dir: &Path) -> Result<RecordedProcessList, String> {
    let list_path = app_dir.join(TAKEOVER_RUN_DIR).join(PROCESSES_3X_FILE);
    read_recorded_3x_list_unlocked(&list_path)
}

fn read_recorded_3x_list_unlocked(list_path: &Path) -> Result<RecordedProcessList, String> {
    match crate::crypto::read_regular_file_nonblocking(list_path) {
        Ok(raw) => serde_json::from_str::<RecordedProcessList>(&raw)
            .map_err(|e| format!("corrupt {}: {e}", list_path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(RecordedProcessList::default()),
        Err(e) => Err(format!("unreadable {}: {e}", list_path.display())),
    }
}

/// The programs this version or a later one has run from on this folder.
pub(crate) fn known_programs_of_ours(app_dir: &Path) -> Result<Vec<String>, String> {
    read_recorded_3x_list(app_dir).map(|list| list.known_exes)
}

/// Whether `exe` is this program, or a program this version or a later one has run from on
/// this folder. A registration that starts anything else belongs to an earlier version, and
/// only a takeover may change it.
pub fn is_program_of_ours(
    app_dir: &Path,
    exe: &str,
    own_exe: &str,
    os: TargetOs,
) -> Result<bool, String> {
    Ok(same_path(exe, own_exe, os)
        || matches_any_target(exe, &read_recorded_3x_list(app_dir)?.known_exes, os))
}

pub(crate) fn is_recorded_3x(recorded: &[RecordedProcess], pid: u32, start_time_ms: i64) -> bool {
    recorded
        .iter()
        .any(|r| r.pid == pid && r.start_time_ms == start_time_ms)
}

/// Go's `samePath`: lexically cleaned, case-insensitive on Windows.
/// On Linux, strips a trailing `" (deleted)"` suffix from replaced binaries (Finding 1).
pub fn same_path(a: &str, b: &str, os: TargetOs) -> bool {
    let (a_norm, _) = if os == TargetOs::Linux {
        strip_linux_deleted_suffix(a)
    } else {
        (a, false)
    };
    let (b_norm, _) = if os == TargetOs::Linux {
        strip_linux_deleted_suffix(b)
    } else {
        (b, false)
    };
    let ca = clean_path(a_norm, os);
    let cb = clean_path(b_norm, os);
    if os == TargetOs::Windows {
        ca.eq_ignore_ascii_case(&cb)
    } else {
        ca == cb
    }
}

pub(crate) fn path_basename(raw: &str) -> &str {
    raw.rsplit(['/', '\\']).next().unwrap_or(raw)
}

fn clean_path(raw: &str, os: TargetOs) -> String {
    let is_win = os == TargetOs::Windows;
    let sep = if is_win { '\\' } else { '/' };
    let mut prefix = String::new();
    let rest = if is_win
        && raw.len() >= 2
        && raw.as_bytes()[0].is_ascii_alphabetic()
        && raw.as_bytes()[1] == b':'
    {
        prefix.push_str(&raw[..2]);
        let after = &raw[2..];
        if after.starts_with(['\\', '/']) {
            prefix.push('\\');
            after.trim_start_matches(['\\', '/'])
        } else {
            after
        }
    } else if !is_win && raw.starts_with('/') {
        prefix.push('/');
        raw.trim_start_matches('/')
    } else {
        raw
    };

    let mut parts: Vec<&str> = Vec::new();
    let segments: Vec<&str> = if is_win {
        rest.split(['/', '\\']).collect()
    } else {
        // On Unix, backslash is a literal filename character, never a path separator (#10).
        rest.split('/').collect()
    };
    for seg in segments {
        match seg {
            "" | "." => {}
            ".." => {
                if !parts.is_empty() && parts.last() != Some(&"..") {
                    parts.pop();
                } else if prefix.is_empty() {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }

    if parts.is_empty() {
        if prefix.is_empty() {
            ".".to_owned()
        } else {
            prefix
        }
    } else {
        let mut out = prefix;
        out.push_str(&parts.join(&sep.to_string()));
        out
    }
}

pub(crate) fn matches_any_target(exe: &str, targets: &[String], os: TargetOs) -> bool {
    targets.iter().any(|t| same_path(exe, t, os))
}

pub(crate) fn is_unclassifiable_deleted_exe(exe: &str, os: TargetOs) -> bool {
    if os != TargetOs::Linux {
        return false;
    }
    let (stripped, deleted) = strip_linux_deleted_suffix(exe);
    deleted && stripped.trim().is_empty()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FolderComparison {
    Same,
    Different,
    Indeterminate(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TargetFolderMatch {
    ThisFolder,
    AnotherFolder,
    Unknown(String),
}

/// Canonicalize `path` by resolving its deepest existing ancestor and re-appending
/// any non-existent trailing components. Non-`NotFound` errors (e.g. `PermissionDenied`)
/// are returned so callers fail closed.
fn canonicalize_best_effort(path: &Path) -> Result<PathBuf, String> {
    let mut cur = path.to_path_buf();
    let mut tail = Vec::new();
    loop {
        match fs::canonicalize(&cur) {
            Ok(mut base) => {
                for comp in tail.into_iter().rev() {
                    base.push(comp);
                }
                return Ok(base);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let Some(name) = cur.file_name().map(std::ffi::OsString::from) else {
                    return Ok(path.to_path_buf());
                };
                tail.push(name);
                if !cur.pop() {
                    return Ok(path.to_path_buf());
                }
            }
            Err(e) => return Err(format!("cannot resolve {}: {e}", cur.display())),
        }
    }
}

/// Compare two data-folder paths by real filesystem identity, never by text alone:
/// - a `..` component in either path is `Indeterminate` (it may cross a symlink);
/// - on Unix, when both folders exist, their `(dev, ino)` decides;
/// - otherwise both are canonicalized (`canonicalize_best_effort`: the deepest existing
///   ancestor resolved through symlinks and junctions, the missing tail kept) and the
///   results compared component by component;
/// - on Windows, when those texts differ, what stands there decides
///   ([`compare_windows_folders`]), because a Windows folder can tell `Pilot` from `pilot`.
///
/// The exe-path quirks of `same_path` (Linux `" (deleted)"` stripping, lexical `..`
/// cleaning) never apply. A resolve error is `Indeterminate`, so callers refuse.
pub(crate) fn compare_folders(a: &Path, b: &Path, os: TargetOs) -> FolderComparison {
    let has_parent = |p: &Path| p.to_string_lossy().split(['/', '\\']).any(|c| c == "..");
    if has_parent(a) || has_parent(b) {
        return FolderComparison::Indeterminate(format!(
            "{} or {} contains '..'",
            a.display(),
            b.display()
        ));
    }
    #[cfg(unix)]
    if os != TargetOs::Windows {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) {
            return if ma.dev() == mb.dev() && ma.ino() == mb.ino() {
                FolderComparison::Same
            } else {
                FolderComparison::Different
            };
        }
    }
    match (canonicalize_best_effort(a), canonicalize_best_effort(b)) {
        (Ok(ca), Ok(cb)) if ca == cb => FolderComparison::Same,
        (Ok(ca), Ok(cb)) if os == TargetOs::Windows => {
            compare_windows_folders((&ca, look_at_folder(a)), (&cb, look_at_folder(b)))
        }
        (Ok(_), Ok(_)) => FolderComparison::Different,
        (Err(e), _) | (_, Err(e)) => FolderComparison::Indeterminate(e),
    }
}

/// What stands at the path of a folder.
#[derive(Debug)]
pub(crate) enum FolderSeen {
    Missing,
    Is(FolderId),
    /// Something is there, and which folder it is cannot be told.
    Unknown(String),
}

/// Which folder it is on this computer.
#[derive(Debug)]
pub(crate) struct FolderId {
    volume: u64,
    index: u64,
    /// The longer form, where the file system has it. Only that one tells all folders of a ReFS
    /// volume apart.
    long: Option<(u64, [u8; 16])>,
    /// Open while two folders are compared: it keeps the number with this folder, so no new one
    /// gets it. The folder can still be renamed.
    _open: Option<fs::File>,
}

impl FolderId {
    /// One folder always has the same short number, so two of them are two folders. When only one
    /// has the longer form, an equal short number is no proof: `None`.
    fn is(&self, other: &Self) -> Option<bool> {
        let same_short = (self.volume, self.index) == (other.volume, other.index);
        match (&self.long, &other.long) {
            (Some(a), Some(b)) => Some(a == b),
            (None, None) => Some(same_short),
            _ if same_short => None,
            _ => Some(false),
        }
    }
}

pub(crate) fn look_at_folder(path: &Path) -> FolderSeen {
    match folder_id(path) {
        Ok(id) if id.index == 0 && id.long.is_none() => {
            FolderSeen::Unknown(format!("{} has no file number", path.display()))
        }
        Ok(id) => FolderSeen::Is(id),
        Err(e) if e.kind() == ErrorKind::NotFound => FolderSeen::Missing,
        Err(e) => FolderSeen::Unknown(format!("cannot identify {}: {e}", path.display())),
    }
}

#[cfg(unix)]
fn folder_id(path: &Path) -> std::io::Result<FolderId> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(path)?;
    Ok(FolderId {
        volume: meta.dev(),
        index: meta.ino(),
        long: None,
        _open: None,
    })
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn folder_id(path: &Path) -> std::io::Result<FolderId> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    let folder = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let (volume, index) = file_identity(&folder).map_err(std::io::Error::other)?;
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the handle is open, and the buffer is as long as the call is told.
    let has_long = unsafe {
        GetFileInformationByHandleEx(
            folder.as_raw_handle() as _,
            FileIdInfo,
            (&raw mut info).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } != 0;
    let long = (info.VolumeSerialNumber, info.FileId.Identifier);
    let is_known = has_long && long.1 != [0; 16] && long.1 != [0xFF; 16];
    Ok(FolderId {
        volume,
        index,
        long: is_known.then_some(long),
        _open: Some(folder),
    })
}

#[cfg(not(any(unix, windows)))]
fn folder_id(_path: &Path) -> std::io::Result<FolderId> {
    Err(ErrorKind::Unsupported.into())
}

/// Two folders of Windows whose resolved paths are not the same text. Letters alone never
/// decide while a folder is there.
fn compare_windows_folders(a: (&Path, FolderSeen), b: (&Path, FolderSeen)) -> FolderComparison {
    let ((a, a_seen), (b, b_seen)) = (a, b);
    let same_letters = same_path(
        &a.to_string_lossy(),
        &b.to_string_lossy(),
        TargetOs::Windows,
    );
    let unknown = |why: &str| {
        FolderComparison::Indeterminate(format!("{} and {}: {why}", a.display(), b.display()))
    };
    match (&a_seen, &b_seen) {
        (FolderSeen::Is(a), FolderSeen::Is(b)) => match a.is(b) {
            Some(false) => FolderComparison::Different,
            Some(true) if same_letters => FolderComparison::Same,
            // A copy of a whole volume has the numbers of the first one.
            Some(true) => {
                unknown("two places with the same file number, which can be one folder or a copy")
            }
            None => unknown("only one of them has a long file number"),
        },
        (FolderSeen::Unknown(why), _) | (_, FolderSeen::Unknown(why)) => unknown(why),
        // Neither is there, so there is no data that could be mixed up.
        (FolderSeen::Missing, FolderSeen::Missing) if same_letters => FolderComparison::Same,
        _ if same_letters => unknown("only one of them is there"),
        _ => FolderComparison::Different,
    }
}

fn folder_match_of(comparison: FolderComparison) -> TargetFolderMatch {
    match comparison {
        FolderComparison::Same => TargetFolderMatch::ThisFolder,
        FolderComparison::Different => TargetFolderMatch::AnotherFolder,
        FolderComparison::Indeterminate(err) => TargetFolderMatch::Unknown(err),
    }
}

/// Which folder a bare registration (`--daemon`, no `--data-dir`, no environment keys
/// of its own) serves. Its helper takes the folder from the OS supervisor's environment
/// (launchd, the systemd user manager, Task Scheduler), which takeover cannot read.
/// Takeover therefore lists every folder that environment can plausibly resolve to and
/// decides only when all of them agree:
/// - the OS default from this user's `HOME` / `APPDATA` without any override (Go 2.4
///   never writes one into a registration);
/// - on Linux, both the `XDG_DATA_HOME` folder and `~/.local/share` when this
///   takeover's environment sets `XDG_DATA_HOME`, since a user manager may not have it;
/// - this takeover's own `CASHPILOT_DESKTOP_DATA_DIR`, when set, since a supervisor
///   started from the same session (`launchctl setenv`, user environment variables) may
///   carry it too.
///
/// When the takeover has no explicit folder (`custom_data_dir` is `None`), `app_dir` is
/// by construction this environment's OS default with no override, so the list is
/// just `app_dir`.
fn bare_registration_folder_match(ctx: &TakeoverContext<'_>) -> TargetFolderMatch {
    if ctx.custom_data_dir.is_none() {
        return TargetFolderMatch::ThisFolder;
    }
    let mut without_override = ctx.env.clone();
    without_override.remove(crate::paths::DATA_DIR_ENV);
    let mut candidates = Vec::new();
    match crate::paths::resolve_app_dir_for(ctx.os, None, &without_override) {
        Ok(dir) => candidates.push(dir),
        Err(err) => {
            return TargetFolderMatch::Unknown(format!(
                "cannot resolve the OS default data folder to compare against {}: {err}",
                ctx.app_dir.display()
            ));
        }
    }
    if ctx.os == TargetOs::Linux && without_override.contains_key("XDG_DATA_HOME") {
        let mut no_xdg = without_override.clone();
        no_xdg.remove("XDG_DATA_HOME");
        match crate::paths::resolve_app_dir_for(ctx.os, None, &no_xdg) {
            Ok(dir) => candidates.push(dir),
            Err(err) => {
                return TargetFolderMatch::Unknown(format!(
                    "cannot resolve ~/.local/share without XDG_DATA_HOME: {err}"
                ));
            }
        }
    }
    if ctx
        .env
        .get(crate::paths::DATA_DIR_ENV)
        .is_some_and(|v| !v.trim().is_empty())
    {
        match crate::paths::resolve_app_dir_for(ctx.os, None, ctx.env) {
            Ok(dir) => candidates.push(dir),
            Err(err) => return TargetFolderMatch::Unknown(err),
        }
    }
    let mut this = Vec::new();
    let mut other = Vec::new();
    for dir in &candidates {
        match folder_match_of(compare_folders(dir, ctx.app_dir, ctx.os)) {
            TargetFolderMatch::ThisFolder => this.push(dir),
            TargetFolderMatch::AnotherFolder => other.push(dir),
            TargetFolderMatch::Unknown(err) => return TargetFolderMatch::Unknown(err),
        }
    }
    match (this.is_empty(), other.is_empty()) {
        (false, true) => TargetFolderMatch::ThisFolder,
        (true, false) => TargetFolderMatch::AnotherFolder,
        _ => TargetFolderMatch::Unknown(format!(
            "its environment decides between {} and {}, and takeover cannot read that environment; quit CashPilot Club 2.x and remove its login item / systemd unit / scheduled task, or open CashPilot Club 4.0 for the folder the helper serves",
            this.first()
                .map_or_else(String::new, |d| d.display().to_string()),
            other
                .first()
                .map_or_else(String::new, |d| d.display().to_string()),
        )),
    }
}

/// Determine whether the OS registration serves this folder, another folder, or cannot
/// be determined (fail closed). An explicit `--data-dir` in the registration decides;
/// a bare `--daemon` registration takes its folder from its own environment keys, else
/// from the supervisor's environment (`bare_registration_folder_match`). A read error
/// is returned as `Err`; callers treat it like `Unknown` and refuse.
pub(crate) fn registration_folder_match(
    ctx: &TakeoverContext<'_>,
    reg_exe: Option<&str>,
) -> Result<TargetFolderMatch, String> {
    registration_folder_match_with(ctx, reg_exe, TargetFolderMatch::AnotherFolder)
}

/// [`registration_folder_match`], with `unmodelled` as the answer when the registration
/// names a folder but the registrar does not model its arguments (test doubles). The OS
/// registrar always models them: an explicit `--data-dir` is compared with this folder
/// by identity, and any other argument list is `Unknown`.
fn registration_folder_match_with(
    ctx: &TakeoverContext<'_>,
    reg_exe: Option<&str>,
    unmodelled: TargetFolderMatch,
) -> Result<TargetFolderMatch, String> {
    if reg_exe.is_none() {
        return Ok(TargetFolderMatch::ThisFolder);
    }
    if ctx.custom_data_dir.is_some()
        && ctx
            .registrar
            .registered_args_match(&helper_args(ctx.custom_data_dir))?
    {
        return Ok(TargetFolderMatch::ThisFolder);
    }
    if !ctx.registrar.registered_args_match(&helper_args(None))? {
        return Ok(match ctx.registrar.registered_args()? {
            Some(args) => match explicit_registration_folder(ctx.os, &args, ctx.app_dir) {
                Ok((_, comparison)) => folder_match_of(comparison),
                Err(err) => TargetFolderMatch::Unknown(err),
            },
            None => unmodelled,
        });
    }
    if let Some(env) = ctx.registrar.registered_helper_env()? {
        return Ok(match crate::paths::helper_env_app_dir_for(ctx.os, &env) {
            Ok(dir) => folder_match_of(compare_folders(&dir, ctx.app_dir, ctx.os)),
            Err(err) => TargetFolderMatch::Unknown(format!(
                "the registered helper's environment does not decide its data folder ({err})"
            )),
        });
    }
    if let Some(env_dir) = ctx.registrar.registered_env_data_dir()? {
        if !crate::paths::is_absolute_for(ctx.os, &env_dir) {
            return Ok(TargetFolderMatch::Unknown(format!(
                "the registration sets CASHPILOT_DESKTOP_DATA_DIR to a relative path ({env_dir})"
            )));
        }
        return Ok(folder_match_of(compare_folders(
            Path::new(&env_dir),
            ctx.app_dir,
            ctx.os,
        )));
    }
    Ok(bare_registration_folder_match(ctx))
}

/// The folder a registration's explicit `--daemon --data-dir <dir>` names, compared with
/// `app_dir` by identity ([`compare_folders`]). Any other argument list, or a relative
/// or `..` folder, is an error, so callers refuse rather than guess.
fn explicit_registration_folder(
    os: TargetOs,
    args: &[String],
    app_dir: &Path,
) -> Result<(PathBuf, FolderComparison), String> {
    if !matches!(args, [daemon, flag, _] if daemon == "--daemon" && flag == "--data-dir") {
        return Err(format!(
            "the registration starts the helper with arguments takeover does not read: {args:?}"
        ));
    }
    let dir = helper_folder_for(os, args, &BTreeMap::new())?;
    let comparison = compare_folders(&dir, app_dir, os);
    Ok((dir, comparison))
}

/// The helper arguments that replace this folder's registration. A launch with
/// `--data-dir` names its folder. Otherwise a registration bound explicitly to this
/// folder (`--daemon --data-dir <dir>`) keeps that binding: the rewrite keeps the
/// registration's own environment, which may name another folder that the argument
/// overrides, so a bare `--daemon` could start serving that other folder (r15b
/// re-check A1/I7). Anything else gets the bare `--daemon`, whose folder the
/// unchanged supervisor environment and the kept registration environment decide,
/// as they did when the registration was proven this folder's.
pub(crate) fn replacement_helper_args(ctx: &TakeoverContext<'_>) -> Result<Vec<String>, String> {
    if ctx.custom_data_dir.is_some() {
        return Ok(helper_args(ctx.custom_data_dir));
    }
    if ctx.registrar.registered_exe()?.is_some()
        && !ctx.registrar.registered_args_match(&helper_args(None))?
        && let Some(args) = ctx.registrar.registered_args()?
        && let Ok((dir, FolderComparison::Same)) =
            explicit_registration_folder(ctx.os, &args, ctx.app_dir)
    {
        return Ok(helper_args(Some(&dir)));
    }
    Ok(helper_args(None))
}

/// Which data folder the account's helper registration serves, compared with `app_dir`,
/// for uninstall cleanup: an explicit `--data-dir` equal to `app_dir`, or a bare
/// `--daemon` whose supervisor environment resolves to `app_dir`. Anything else is
/// another folder or unknown, never this folder.
pub fn registration_binding_for(
    registrar: &dyn HelperRegistrar,
    os: TargetOs,
    app_dir: &Path,
) -> Result<RegistrationBinding, String> {
    if registrar.registered_exe()?.is_none() {
        return Ok(RegistrationBinding::NotRegistered);
    }
    if registrar.registered_args_match(&helper_args(Some(app_dir)))? {
        return Ok(RegistrationBinding::ThisFolder);
    }
    if !registrar.registered_args_match(&helper_args(None))? {
        let Some(args) = registrar.registered_args()? else {
            return Ok(RegistrationBinding::Unknown(
                "the registration starts the helper with arguments that do not name this folder"
                    .to_owned(),
            ));
        };
        return Ok(match explicit_registration_folder(os, &args, app_dir) {
            Ok((_, FolderComparison::Same)) => RegistrationBinding::ThisFolder,
            Ok((dir, FolderComparison::Different)) => {
                RegistrationBinding::AnotherFolder(dir.display().to_string())
            }
            Ok((_, FolderComparison::Indeterminate(e))) | Err(e) => RegistrationBinding::Unknown(e),
        });
    }
    let Some(env) = registrar.registered_helper_env()? else {
        return Ok(RegistrationBinding::Unknown(
            "the helper's environment cannot be read".to_owned(),
        ));
    };
    Ok(match crate::paths::helper_env_app_dir_for(os, &env) {
        Ok(dir) => match compare_folders(&dir, app_dir, os) {
            FolderComparison::Same => RegistrationBinding::ThisFolder,
            FolderComparison::Different => {
                RegistrationBinding::AnotherFolder(dir.display().to_string())
            }
            FolderComparison::Indeterminate(e) => RegistrationBinding::Unknown(e),
        },
        Err(e) => RegistrationBinding::Unknown(format!(
            "the helper's environment does not decide its data folder ({e})"
        )),
    })
}

/// The binding of the helper the supervisor really runs: `on_disk` from
/// [`registration_binding_for`], corrected by `active`, what the supervisor has loaded
/// (`None` when nothing is loaded or the system has no separate loaded state). launchd
/// keeps a job after its plist is removed or replaced, and systemd can load the unit
/// from another search folder, so a stop is allowed only when the loaded helper is not
/// proven to serve another folder and its folder is known. An on-disk registration of
/// another folder stays the sibling's only when nothing is loaded or the loaded helper is
/// proven to serve another folder too; a loaded helper of this folder, or one whose folder
/// is unknown, makes the binding unknown, so cleanup refuses instead of skipping the stop.
pub fn effective_registration_binding(
    on_disk: RegistrationBinding,
    active: Option<Result<RegistrationBinding, String>>,
) -> RegistrationBinding {
    match (on_disk, active) {
        (b @ RegistrationBinding::Unknown(_), _) => b,
        (b, None | Some(Ok(RegistrationBinding::NotRegistered))) => b,
        (
            RegistrationBinding::AnotherFolder(dir),
            Some(Ok(RegistrationBinding::AnotherFolder(_))),
        ) => RegistrationBinding::AnotherFolder(dir),
        (RegistrationBinding::AnotherFolder(dir), Some(Ok(RegistrationBinding::ThisFolder))) => {
            RegistrationBinding::Unknown(format!(
                "the registration names {dir}, but the helper the service manager has loaded serves this folder"
            ))
        }
        (_, Some(Ok(RegistrationBinding::ThisFolder))) => RegistrationBinding::ThisFolder,
        (
            _,
            Some(Ok(b @ (RegistrationBinding::AnotherFolder(_) | RegistrationBinding::Unknown(_)))),
        ) => b,
        (_, Some(Err(e))) => RegistrationBinding::Unknown(format!(
            "cannot read the helper the service manager has loaded ({e})"
        )),
    }
}

/// Whether the locked `.takeover.lock` handle is still the file linked at `lock_path`.
///
/// `--uninstall-cleanup --delete-data` holds this lock while it erases the folder, so a
/// waiter that opened the lock before the erase can acquire the lock of a deleted file
/// while a newer takeover holds the lock of a recreated one. Every holder checks this
/// right after locking and treats a mismatch as a lost lock.
pub fn lock_file_still_linked(lock_file: &fs::File, lock_path: &Path) -> Result<bool, String> {
    let linked = match fs::File::open(lock_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("cannot reopen {}: {e}", lock_path.display())),
    };
    Ok(file_identity(lock_file)? == file_identity(&linked)?)
}

#[cfg(unix)]
pub(crate) fn file_identity(file: &fs::File) -> Result<(u64, u64), String> {
    use std::os::unix::fs::MetadataExt;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat {TAKEOVER_LOCK_FILE}: {e}"))?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn file_identity(file: &fs::File) -> Result<(u64, u64), String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
        return Err(format!(
            "cannot identify {TAKEOVER_LOCK_FILE}: {}",
            std::io::Error::last_os_error()
        ));
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((u64::from(info.dwVolumeSerialNumber), index))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn file_identity(_file: &fs::File) -> Result<(u64, u64), String> {
    Ok((0, 0))
}

pub(crate) fn lost_lock_error() -> String {
    format!(
        "the data folder was erased or replaced while waiting for {TAKEOVER_LOCK_FILE}; start CashPilot Club again"
    )
}

/// The programs an old helper of this folder may run from: the registration, the record the
/// old version left, and what an unfinished takeover has fenced off. They only say which
/// processes to look at, never what those serve.
///
/// Each of the three has its own answer for the user when it cannot be read: only the record
/// is a mere note.
pub(crate) fn old_program_paths(ctx: &TakeoverContext<'_>) -> Result<Vec<String>, Stop> {
    let stop = |why: String, next: String| Stop::new("old_helper_alive", why, next);
    let mut paths = read_fenced_from(ctx.app_dir).map_err(|e| {
        let note = ctx.app_dir.join(TAKEOVER_RUN_DIR).join(FENCED_FROM_FILE);
        stop(e, texts::unfinished_note_unreadable(&note))
    })?;
    paths.extend(ctx.registrar.registered_exe().map_err(|e| {
        Stop::new(
            "registration_failed",
            format!("the setup of background earning cannot be read: {e}"),
            texts::registration_unreadable(ctx.os),
        )
    })?);
    let record = read_helper_record_strict(ctx.app_dir).map_err(|e| {
        let record = ctx.app_dir.join(crate::helper::HELPER_RECORD_FILE);
        stop(e, texts::process_list_unreadable(&record))
    })?;
    paths.extend(record.map(|rec| rec.exe));
    paths.retain(|path| !path.trim().is_empty());
    Ok(paths)
}

fn read_fenced_from(app_dir: &Path) -> Result<Vec<String>, String> {
    let path = app_dir.join(TAKEOVER_RUN_DIR).join(FENCED_FROM_FILE);
    match crate::crypto::read_regular_file_nonblocking(&path) {
        Ok(raw) => {
            serde_json::from_str(&raw).map_err(|e| format!("cannot parse {}: {e}", path.display()))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// What a takeover still owes after it recorded `Done` with an unloaded job's
/// replacement not yet installed.
pub const REPLACEMENT_PENDING_DETAIL: &str = "this folder's background helper registration is still pending: another folder's registration holds this account's job, so it was left alone";

/// The registration as the registrar reads it, to tell whether a failed step had
/// already published a replacement: its executable, its arguments and its whole text,
/// so a write that changes only other text (a unit's `Description=`) counts too.
/// `None` when it cannot be read.
pub(crate) type RegistrationSnapshot =
    Option<(Option<String>, Option<Vec<String>>, Option<String>)>;

pub(crate) fn registration_snapshot(ctx: &TakeoverContext<'_>) -> RegistrationSnapshot {
    let exe = ctx.registrar.registered_exe().ok()?;
    // No registration has no arguments to read (the OS registrar would fail on the
    // missing file). Arguments or text that cannot be read count as none: a write that
    // makes them readable is a change, and two failed reads are not.
    let (args, content) = match exe {
        Some(_) => (
            ctx.registrar.registered_args().unwrap_or(None),
            ctx.registrar.registration_content().unwrap_or(None),
        ),
        None => (None, None),
    };
    Some((exe, args, content))
}

/// `Rewritten` when the registration changed since `before` (a step wrote it and then
/// failed to activate it), otherwise `otherwise`. An unreadable registration after a
/// readable one counts as changed: it is not known to be unchanged.
pub(crate) fn published_status(
    ctx: &TakeoverContext<'_>,
    before: &RegistrationSnapshot,
    otherwise: RegistrationStatus,
) -> RegistrationStatus {
    match (before, registration_snapshot(ctx)) {
        (Some(before), Some(after)) if *before == after => otherwise,
        (None, _) => otherwise,
        _ => RegistrationStatus::Rewritten,
    }
}

// ---------------------------------------------------------------------------
// Real free disk space check (Finding 13)
// ---------------------------------------------------------------------------

/// Compute the required free disk space for takeover: at least `MIN_FREE_DISK_BYTES` (16 MiB)
/// or 2× the existing `data/` + `config.json` size.
pub fn required_takeover_disk_bytes(app_dir: &Path) -> u64 {
    let mut live_bytes = 0u64;
    if let Ok(m) = fs::metadata(app_dir.join("config.json")) {
        live_bytes = live_bytes.saturating_add(m.len());
    }
    let data_dir = app_dir.join("data");
    if let Ok(entries) = fs::read_dir(&data_dir) {
        for entry in entries.flatten() {
            if let Ok(m) = entry.metadata()
                && m.is_file()
            {
                live_bytes = live_bytes.saturating_add(m.len());
            }
        }
    }
    live_bytes.saturating_mul(2).max(MIN_FREE_DISK_BYTES)
}

/// Query real available disk space in bytes on the volume containing `path` (or its
/// nearest existing ancestor). Fails closed (`Err`) if the OS call fails.
pub fn available_disk_space(path: &Path) -> Result<u64, String> {
    let mut probe = path;
    while !probe.exists() {
        match probe.parent() {
            Some(parent) => probe = parent,
            None => {
                return Err(format!(
                    "no existing ancestor directory for {}",
                    path.display()
                ));
            }
        }
    }
    #[cfg(unix)]
    #[allow(unsafe_code)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c_path = CString::new(probe.as_os_str().as_bytes())
            .map_err(|_| "path contains interior NUL byte".to_owned())?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut st) };
        if rc != 0 {
            return Err(format!(
                "statvfs({}) failed: {}",
                probe.display(),
                std::io::Error::last_os_error()
            ));
        }
        #[allow(clippy::unnecessary_cast)]
        let avail = (st.f_bavail as u64).saturating_mul(st.f_frsize as u64);
        Ok(avail)
    }
    #[cfg(windows)]
    #[allow(unsafe_code)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = probe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free_bytes: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free_bytes,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(format!(
                "GetDiskFreeSpaceExW({}) failed: {}",
                probe.display(),
                std::io::Error::last_os_error()
            ));
        }
        Ok(free_bytes)
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err("unsupported OS for disk space check".to_owned())
    }
}

// ---------------------------------------------------------------------------
// Registration XML / plist / systemd parsers (Findings 7, 11, 15)
// ---------------------------------------------------------------------------

/// The first `<string>` of `<key>ProgramArguments</key>` in a macOS LaunchAgent plist
/// (Finding 15), decoded as a plist string. `None` when the plist cannot be read exactly.
pub fn extract_plist_first_program_arg(plist: &str) -> Option<String> {
    extract_plist_program_args(plist)?.into_iter().next()
}

/// Every `<string>` of `<key>ProgramArguments</key>`, decoded as plist strings through the
/// validated plist reader: the executable, then its arguments. `None` when the plist
/// cannot be read exactly, so callers fail closed.
pub fn extract_plist_program_args(plist: &str) -> Option<Vec<String>> {
    crate::helper::try_extract_plist_program_args(plist)
        .ok()
        .flatten()
}

pub use crate::helper::try_extract_plist_env_var;

/// The variables that decide where the systemd user manager looks for units.
const SYSTEMD_SEARCH_VARS: [&str; 6] = [
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CONFIG_DIRS",
    "XDG_DATA_DIRS",
    "XDG_RUNTIME_DIR",
    "SYSTEMD_UNIT_PATH",
];

/// This process's values of [`SYSTEMD_SEARCH_VARS`]; one that is not Unicode fails.
fn systemd_search_env() -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for key in SYSTEMD_SEARCH_VARS {
        match std::env::var(key) {
            Ok(v) => {
                env.insert(key.to_owned(), v);
            }
            Err(std::env::VarError::NotPresent) => {}
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(format!("{key} is not valid Unicode"));
            }
        }
    }
    Ok(env)
}

/// The systemd user unit search path for `home`, highest priority first, as
/// systemd.unit(5) lists it: the control, transient and generator folders under
/// `XDG_RUNTIME_DIR`, the configuration folders (`XDG_CONFIG_HOME`, `XDG_CONFIG_DIRS`,
/// `/etc`), the runtime folders (`/run`), and the data folders (`XDG_DATA_HOME`,
/// `XDG_DATA_DIRS`, `/usr/local/lib`, `/usr/lib`). Relative XDG values are ignored, as
/// systemd ignores them. `SYSTEMD_UNIT_PATH` replaces the path in ways this does not
/// model, and a `XDG_CONFIG_HOME` away from `~/.config` means the manager does not
/// read the unit the helper installs, so both fail.
pub fn systemd_user_unit_dirs(
    home: &Path,
    env: &BTreeMap<String, String>,
) -> Result<Vec<PathBuf>, String> {
    if env.contains_key("SYSTEMD_UNIT_PATH") {
        return Err(
            "SYSTEMD_UNIT_PATH is set, so the unit search path is not the standard one".to_owned(),
        );
    }
    let abs = |key: &str| {
        env.get(key)
            .filter(|v| v.starts_with('/'))
            .map(PathBuf::from)
    };
    let list = |key: &str, default: &[&str]| -> Vec<PathBuf> {
        let dirs: Vec<PathBuf> = env
            .get(key)
            .map(|v| {
                v.split(':')
                    .filter(|d| d.starts_with('/'))
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();
        if dirs.is_empty() {
            default.iter().map(PathBuf::from).collect()
        } else {
            dirs
        }
    };
    let config_home = abs("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
    if config_home != home.join(".config") {
        return Err(format!(
            "XDG_CONFIG_HOME is {}, so the systemd user manager does not read the helper unit under {}",
            config_home.display(),
            home.join(".config").display()
        ));
    }
    let data_home = abs("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local").join("share"));
    let runtime = abs("XDG_RUNTIME_DIR").or_else(default_runtime_dir);
    let sd = |base: &Path, leaf: &str| base.join("systemd").join(leaf);
    let mut dirs = vec![sd(&config_home, "user.control")];
    if let Some(rt) = &runtime {
        dirs.push(sd(rt, "user.control"));
        dirs.push(sd(rt, "transient"));
        dirs.push(sd(rt, "generator.early"));
    }
    dirs.push(sd(&config_home, "user"));
    dirs.extend(
        list("XDG_CONFIG_DIRS", &["/etc/xdg"])
            .iter()
            .map(|d| sd(d, "user")),
    );
    dirs.push(PathBuf::from("/etc/systemd/user"));
    if let Some(rt) = &runtime {
        dirs.push(sd(rt, "user"));
    }
    dirs.push(PathBuf::from("/run/systemd/user"));
    if let Some(rt) = &runtime {
        dirs.push(sd(rt, "generator"));
    }
    dirs.push(sd(&data_home, "user"));
    dirs.extend(
        list("XDG_DATA_DIRS", &["/usr/local/share", "/usr/share"])
            .iter()
            .map(|d| sd(d, "user")),
    );
    dirs.push(PathBuf::from("/usr/local/lib/systemd/user"));
    dirs.push(PathBuf::from("/usr/lib/systemd/user"));
    if let Some(rt) = &runtime {
        dirs.push(sd(rt, "generator.late"));
    }
    Ok(dirs)
}

/// `/run/user/<uid>`, the runtime folder a systemd user manager uses when this process
/// was not given `XDG_RUNTIME_DIR`.
fn default_runtime_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        #[allow(unsafe_code)]
        let uid = unsafe { libc::getuid() };
        Some(PathBuf::from(format!("/run/user/{uid}")))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// The drop-in folder names systemd reads for `unit`: `<unit>.d`, one for each
/// dash-truncated prefix (`cashpilot-.service.d` for `cashpilot-helper.service`), and
/// `<type>.d` for every unit of its type.
fn systemd_dropin_dir_names(unit: &str) -> Vec<String> {
    let (stem, kind) = unit.rsplit_once('.').unwrap_or((unit, "service"));
    let mut names = vec![format!("{unit}.d")];
    for (i, _) in stem
        .match_indices('-')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        names.push(format!("{}.{kind}.d", &stem[..=i]));
    }
    names.push(format!("{kind}.d"));
    names
}

/// Whether a drop-in only sets keys that cannot change how the helper starts or which
/// folder it serves (timeouts, restart policy, resource limits, ordering). Anything
/// else, a line continuation, or a line this does not read fails closed.
fn systemd_dropin_is_inert(text: &str) -> bool {
    // systemd ends a line at `\r` and treats NUL its own way; this reader splits on
    // `\n` only, so a file with either is not read at all (r15c re-check F5).
    if text.contains(['\r', '\0']) {
        return false;
    }
    const INERT: [&str; 33] = [
        "Description",
        "Documentation",
        "After",
        "Before",
        "Wants",
        "Requires",
        "PartOf",
        "DefaultDependencies",
        "StartLimitIntervalSec",
        "StartLimitBurst",
        "TimeoutSec",
        "TimeoutStartSec",
        "TimeoutStopSec",
        "TimeoutAbortSec",
        "TimeoutStartFailureMode",
        "TimeoutStopFailureMode",
        "Restart",
        "RestartSec",
        "WatchdogSec",
        "Nice",
        "CPUWeight",
        "IOWeight",
        "MemoryHigh",
        "MemoryMax",
        "TasksMax",
        "OOMScoreAdjust",
        "OOMPolicy",
        "LimitNOFILE",
        "KillMode",
        "KillSignal",
        "FinalKillSignal",
        "SendSIGKILL",
        "WantedBy",
    ];
    text.lines().all(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            return true;
        }
        if line.ends_with('\\') {
            return false;
        }
        if line.starts_with('[') && line.ends_with(']') {
            return true;
        }
        line.split_once('=')
            .is_some_and(|(key, _)| INERT.contains(&key.trim()))
    })
}

/// The first file that may change how systemd starts the helper unit, other than the
/// unit itself under `~/.config/systemd/user`, if any: a unit file of the same name in
/// a folder searched before that one (it replaces ours), or a drop-in for the unit in
/// any folder of the search path ([`systemd_user_unit_dirs`], every name of
/// [`systemd_dropin_dir_names`]) that sets more than [`systemd_dropin_is_inert`]
/// allows. Takeover does not merge drop-ins, so one that exists makes the
/// registration's arguments and environment unknown. Read errors other than `NotFound`
/// fail. Uses this process's XDG variables when `home` is this process's `HOME` (they
/// belong to that account); for another home, the defaults under it.
pub fn systemd_dropin_for(home: &Path) -> Result<Option<PathBuf>, String> {
    let own_home = std::env::var_os("HOME").is_some_and(|h| Path::new(&h) == home);
    let env = if own_home {
        systemd_search_env()?
    } else {
        BTreeMap::new()
    };
    systemd_dropin_for_env(home, &env)
}

/// [`systemd_dropin_for`] with the XDG variables given.
pub fn systemd_dropin_for_env(
    home: &Path,
    env: &BTreeMap<String, String>,
) -> Result<Option<PathBuf>, String> {
    find_systemd_dropin(home, env).map_err(|(_, why)| why)
}

/// The file that [`systemd_dropin_for_env`] finds, or the one it fails on.
pub fn systemd_dropin_or_unreadable(
    home: &Path,
    env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    find_systemd_dropin(home, env).unwrap_or_else(|(file, _)| file)
}

/// An error says which file or folder could not be read, when it is one.
fn find_systemd_dropin(
    home: &Path,
    env: &BTreeMap<String, String>,
) -> Result<Option<PathBuf>, (Option<PathBuf>, String)> {
    let failed = |file: &Path, why: String| (Some(file.to_path_buf()), why);
    let unit = crate::helper::LINUX_UNIT_NAME;
    let ours = home.join(".config").join("systemd").join("user");
    let dirs = systemd_user_unit_dirs(home, env).map_err(|why| (None, why))?;
    let mut before_ours = true;
    for dir in &dirs {
        if *dir == ours {
            before_ours = false;
        } else if before_ours {
            let shadow = dir.join(unit);
            match fs::symlink_metadata(&shadow) {
                Ok(_) => return Ok(Some(shadow)),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => {
                    let why = format!("cannot inspect {}: {e}", shadow.display());
                    return Err(failed(&shadow, why));
                }
            }
        }
        for name in systemd_dropin_dir_names(unit) {
            let dropins = dir.join(name);
            let unlisted = |e: std::io::Error| {
                failed(&dropins, format!("cannot read {}: {e}", dropins.display()))
            };
            let entries = match fs::read_dir(&dropins) {
                Ok(entries) => entries,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(unlisted(e)),
            };
            for entry in entries {
                let path = entry.map_err(unlisted)?.path();
                if path.extension().is_some_and(|ext| ext == "conf")
                    && !systemd_file_is_inert(&path).map_err(|why| failed(&path, why))?
                {
                    return Ok(Some(path));
                }
            }
        }
    }
    Ok(None)
}

/// [`systemd_dropin_is_inert`] on a file; a file that cannot be read fails.
fn systemd_file_is_inert(path: &Path) -> Result<bool, String> {
    let text = crate::crypto::read_regular_file_nonblocking(path)
        .map_err(|e| format!("cannot read systemd drop-in {}: {e}", path.display()))?;
    Ok(systemd_dropin_is_inert(&text))
}

/// What the running systemd user manager says about the helper unit: a unit file other
/// than `ours`, or a drop-in that [`systemd_dropin_is_inert`] does not allow, is
/// returned. A manager that cannot be asked (no user bus, no `systemctl`) or that has
/// not loaded the unit answers nothing, and the folder scan of
/// [`systemd_dropin_for`] decides alone.
#[cfg(target_os = "linux")]
fn systemd_manager_override(ours: &Path) -> Result<Option<PathBuf>, String> {
    let mut cmd = std::process::Command::new("systemctl");
    cmd.args([
        "--user",
        "show",
        "-p",
        "FragmentPath",
        "-p",
        "DropInPaths",
        crate::helper::LINUX_UNIT_NAME,
    ]);
    let Ok(out) = crate::helper::run_command_with_timeout(
        cmd,
        SUPERVISOR_COMMAND_TIMEOUT,
        "systemctl --user show",
    ) else {
        return Ok(None);
    };
    if !out.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(fragment) = line.strip_prefix("FragmentPath=") {
            if !fragment.is_empty() && Path::new(fragment) != ours {
                return Ok(Some(PathBuf::from(fragment)));
            }
        } else if let Some(paths) = line.strip_prefix("DropInPaths=") {
            for path in paths.split_whitespace().map(Path::new) {
                if !systemd_file_is_inert(path)? {
                    return Ok(Some(path.to_path_buf()));
                }
            }
        }
    }
    Ok(None)
}

/// [`systemd_dropin_for`], then (on Linux) the running manager's own answer
/// ([`systemd_manager_override`]). The OS registrar uses this; tests use the folder
/// scan alone, so a real unit on the test machine does not change their result.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn systemd_override_for_registrar(home: &Path) -> Result<Option<PathBuf>, String> {
    if let Some(found) = systemd_dropin_for(home)? {
        return Ok(Some(found));
    }
    #[cfg(target_os = "linux")]
    {
        let ours = home
            .join(".config")
            .join("systemd")
            .join("user")
            .join(crate::helper::LINUX_UNIT_NAME);
        systemd_manager_override(&ours)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(None)
    }
}

/// Read `key` from `Environment=` lines in the `[Service]` section of a Linux systemd
/// user unit: later assignments win and an empty `Environment=` clears earlier ones,
/// as in systemd. The value is returned verbatim (`None` when absent or empty). Fails,
/// so takeover refuses, on any form this reader does not decode exactly: a line
/// continuation, `EnvironmentFile=` or `UnsetEnvironment=`, `Environment=` outside
/// `[Service]`, an unterminated quote, a backslash escape or a `%` specifier on a line
/// that names a folder variable, or another variable that decides the helper's data
/// folder (`HOME`, `XDG_DATA_HOME`, `APPDATA`, `USERPROFILE`). Drop-in files are
/// checked by the caller.
pub fn try_extract_systemd_env_var(unit: &str, key: &str) -> Result<Option<String>, String> {
    let mut found: Option<String> = None;
    for assignment in systemd_folder_env_assignments(unit)? {
        let Some((var, value)) = assignment else {
            found = None;
            continue;
        };
        if var != key {
            return Err(format!(
                "the systemd unit sets {var}, which decides the helper's data folder"
            ));
        }
        let value = systemd_unspecify(&var, &value)?;
        found = (!value.is_empty()).then_some(value);
    }
    Ok(found)
}

/// Every folder-locating variable ([`process_probe::FOLDER_ENV_KEYS`]) that the unit's
/// `[Service]` `Environment=` lines set, as systemd applies them: later assignments win,
/// an empty `Environment=` clears the unit's earlier ones, and an empty value is kept
/// (Go treats it as unset). Fails on the same forms as [`try_extract_systemd_env_var`],
/// except that it reads `HOME`, `XDG_DATA_HOME` and the other folder variables instead
/// of refusing them. Drop-in files are checked by the caller.
pub fn try_extract_systemd_folder_env(unit: &str) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for assignment in systemd_folder_env_assignments(unit)? {
        match assignment {
            None => env.clear(),
            Some((var, value)) => {
                let value = systemd_unspecify(&var, &value)?;
                env.insert(var, value);
            }
        }
    }
    Ok(env)
}

/// `%%` is a literal `%`; any other `%` specifier is not decoded, so it fails.
fn systemd_unspecify(var: &str, value: &str) -> Result<String, String> {
    if value.replace("%%", "").contains('%') {
        return Err(format!("the systemd unit sets {var} with a % specifier"));
    }
    Ok(value.replace("%%", "%"))
}

/// The assignments of one `Environment=` line, split and unquoted as systemd does it. A
/// backslash and the character after it stay as they are, so `\"` ends no quote.
pub(crate) fn systemd_environment_words(rest: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            word.push(ch);
            word.extend(chars.next());
            in_word = true;
            continue;
        }
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => word.push(ch),
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                in_word = true;
            }
            None if ch.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            None => {
                word.push(ch);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return Err("the systemd unit has an unterminated quote in Environment=".to_owned());
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

/// The folder-variable assignments of a unit's `Environment=` lines, in order, with
/// `None` for an empty `Environment=` (which clears the earlier ones). Values are raw
/// (`%` specifiers not yet decoded).
#[allow(clippy::type_complexity)]
fn systemd_folder_env_assignments(unit: &str) -> Result<Vec<Option<(String, String)>>, String> {
    use crate::process_probe::FOLDER_ENV_KEYS;
    if unit.contains(['\r', '\0']) {
        return Err(
            "the systemd unit contains a carriage return or NUL, which takeover does not read"
                .to_owned(),
        );
    }
    let mut out = Vec::new();
    let mut section = "";
    for raw_line in unit.lines() {
        let line = raw_line.trim();
        if line.ends_with('\\') {
            return Err(
                "the systemd unit uses a line continuation, which takeover does not read"
                    .to_owned(),
            );
        }
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            section = line;
            continue;
        }
        let Some((name, rest)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name == "EnvironmentFile" || name == "UnsetEnvironment" {
            return Err(format!(
                "the systemd unit uses {name}=, which takeover does not read"
            ));
        }
        if name != "Environment" {
            continue;
        }
        if section != "[Service]" {
            return Err(format!("the systemd unit sets Environment= in {section}"));
        }
        let rest = rest.trim();
        if rest.is_empty() {
            out.push(None);
            continue;
        }
        let words = systemd_environment_words(rest)?;
        // systemd decodes C escapes in `Environment=`, in names as well as values, and it
        // drops the rest of a line with an escape it does not know. So a line with a
        // backslash passes only when no name on it is escaped or is a folder variable.
        let may_set_a_folder = |word: &String| {
            let name = word.split_once('=').map_or(word.as_str(), |(name, _)| name);
            name.contains('\\') || FOLDER_ENV_KEYS.contains(&name)
        };
        if rest.contains('\\') && words.iter().any(may_set_a_folder) {
            return Err(
                "the systemd unit escapes characters in an Environment= line, which takeover does not decode"
                    .to_owned(),
            );
        }
        for word in words {
            let Some((var, value)) = word.split_once('=') else {
                continue;
            };
            if var.contains('%') {
                return Err(format!(
                    "the systemd unit names a variable with a % specifier ({var})"
                ));
            }
            if FOLDER_ENV_KEYS.contains(&var) {
                out.push(Some((var.to_owned(), value.to_owned())));
            }
        }
    }
    Ok(out)
}

/// The folder-locating variables in `systemctl --user show-environment` output (the
/// user manager's environment, which every user unit starts with). A value systemd
/// prints in `$'...'` quoting is not decoded here, so it fails.
pub fn parse_systemd_show_environment(out: &str) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for line in out.lines() {
        if line.is_empty() {
            continue;
        }
        let Some((var, value)) = line.split_once('=') else {
            return Err(format!(
                "systemctl --user show-environment printed a line that is not NAME=value: {line}"
            ));
        };
        if !process_probe::FOLDER_ENV_KEYS.contains(&var) {
            continue;
        }
        if value.starts_with("$'") {
            return Err(format!(
                "the systemd user manager sets {var} to a quoted value, which takeover does not read"
            ));
        }
        env.insert(var.to_owned(), value.to_owned());
    }
    Ok(env)
}

/// The environment a supervised helper starts with: `supervisor` (the supervisor's own
/// environment) with `registration` (the unit's or plist's own settings) on top, and the
/// user's account home as `HOME` when neither sets it (launchd and systemd set `HOME`
/// from the account for the jobs they start).
pub fn supervised_helper_env(
    supervisor: BTreeMap<String, String>,
    registration: BTreeMap<String, String>,
    account_home: Option<String>,
) -> BTreeMap<String, String> {
    let mut env = supervisor;
    env.extend(registration);
    if let Some(home) = account_home
        && !env.contains_key("HOME")
    {
        env.insert("HOME".to_owned(), home);
    }
    env
}

/// The data folder a helper started with `args` (after the executable) and `env` opens:
/// `--daemon --data-dir <dir>` names it, `--daemon` alone takes it from `env` the way
/// Go 2.4.0 does ([`crate::paths::helper_env_app_dir_for`]). Any other argument list,
/// or a relative or `..` folder, fails so callers refuse.
pub fn helper_folder_for(
    os: TargetOs,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> Result<PathBuf, String> {
    match args {
        [daemon] if daemon == "--daemon" => crate::paths::helper_env_app_dir_for(os, env),
        [daemon, flag, dir] if daemon == "--daemon" && flag == "--data-dir" => {
            if !crate::paths::is_absolute_for(os, dir) || dir.split(['/', '\\']).any(|c| c == "..")
            {
                return Err(format!(
                    "the helper's --data-dir {dir} is not a plain absolute path"
                ));
            }
            Ok(PathBuf::from(dir))
        }
        _ => Err(format!(
            "the helper starts with arguments takeover does not read: {args:?}"
        )),
    }
}

/// What `launchctl print` says about a loaded job: its arguments (the executable first)
/// and the folder-locating variables of its `environment` (the job's own) and
/// `inherited environment` (the user domain's) blocks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadedJobBinding {
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub inherited_env: BTreeMap<String, String>,
}

/// Parse the job-level `program`, `arguments`, `environment` and `inherited
/// environment` of `launchctl print gui/<uid>/<label>`. Fails on output it cannot read
/// exactly: no arguments, a block that does not close, text after the job block, a
/// job line that is not `key = value`, or a program, arguments or folder variable
/// listed twice.
pub fn parse_launchctl_print_job(out: &str) -> Result<LoadedJobBinding, String> {
    let mut binding = LoadedJobBinding::default();
    let mut program: Option<String> = None;
    let mut saw_args = false;
    // Depth 0 is outside the job block. The first line opens it (`gui/<uid>/<label> = {`),
    // and its closing `}` must be the last non-empty line.
    let mut depth = 0usize;
    let mut opened = false;
    let mut closed = false;
    let mut lines = out.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if closed {
            return Err(format!(
                "launchctl print has text after the job block: {trimmed}"
            ));
        }
        if !opened {
            if !trimmed.ends_with(" = {") {
                return Err(format!(
                    "launchctl print does not start with a job block: {trimmed}"
                ));
            }
            opened = true;
            depth = 1;
            continue;
        }
        if trimmed == "}" {
            depth -= 1;
            closed = depth == 0;
            continue;
        }
        if depth == 1 {
            if let Some(p) = trimmed.strip_prefix("program = ") {
                if program.replace(p.to_owned()).is_some() {
                    return Err("launchctl print lists the program twice".to_owned());
                }
                continue;
            }
            let block = match trimmed {
                "arguments = {" => Some(0),
                "environment = {" => Some(1),
                "inherited environment = {" => Some(2),
                _ => None,
            };
            if let Some(kind) = block {
                if kind == 0 && saw_args {
                    return Err("launchctl print lists the arguments twice".to_owned());
                }
                let mut block_closed = false;
                for item in lines.by_ref() {
                    if item.trim() == "}" {
                        block_closed = true;
                        break;
                    }
                    if kind == 0 {
                        binding.args.push(item.trim_start_matches('\t').to_owned());
                        continue;
                    }
                    let Some((var, value)) = item.trim_start_matches('\t').split_once(" => ")
                    else {
                        return Err(format!("launchctl print has an unreadable line: {item}"));
                    };
                    if !process_probe::FOLDER_ENV_KEYS.contains(&var) {
                        continue;
                    }
                    let map = if kind == 1 {
                        &mut binding.env
                    } else {
                        &mut binding.inherited_env
                    };
                    if map.insert(var.to_owned(), value.to_owned()).is_some() {
                        return Err(format!("launchctl print lists {var} twice"));
                    }
                }
                if !block_closed {
                    return Err("launchctl print output ends inside a block".to_owned());
                }
                saw_args |= kind == 0;
                continue;
            }
            if !trimmed.ends_with('{') && !trimmed.contains(" = ") {
                return Err(format!(
                    "launchctl print has a job line it does not read: {trimmed}"
                ));
            }
        }
        if trimmed.ends_with('{') {
            depth += 1;
        }
    }
    if !closed {
        return Err("launchctl print output ends inside the job block".to_owned());
    }
    if !saw_args || binding.args.is_empty() {
        return Err("launchctl print lists no arguments for the loaded helper job".to_owned());
    }
    if let Some(p) = program
        && p != binding.args[0]
    {
        return Err(format!(
            "the loaded helper job runs {p} with arguments that name {}",
            binding.args[0]
        ));
    }
    Ok(binding)
}

/// The data folder the loaded launchd job serves, from its own `launchctl print`
/// output, the user domain's variables (`launchctl getenv`) and the account home.
pub fn loaded_job_folder(
    binding: &LoadedJobBinding,
    domain_env: BTreeMap<String, String>,
    account_home: Option<String>,
) -> Result<PathBuf, String> {
    let mut supervisor = domain_env;
    supervisor.extend(binding.inherited_env.clone());
    let env = supervised_helper_env(supervisor, binding.env.clone(), account_home);
    helper_folder_for(TargetOs::MacOs, &binding.args[1..], &env)
}

/// The executable and arguments of a systemd `ExecStart=` line, decoded the way
/// `render_systemd_user_unit` encodes them: quoted tokens with C escapes, `%%` in
/// every token and `$$` in the arguments.
///
/// Fails closed (`None`) on anything else: no effective `ExecStart=` or more than one,
/// an `ExecStart=` outside `[Service]`, a line continuation, a carriage return or NUL,
/// an executable prefix (`-`, `@`, `:`, `+`, `!`), a single-quoted token, a quote or
/// backslash inside an unquoted token, and any escape other than `\\`, `\"`, `\'`,
/// `\n`, `\r` and `\t` (`\x41`, octal and `\u` are never decoded, r15c re-check F6).
pub fn extract_systemd_exec_start_args(unit: &str) -> Option<Vec<String>> {
    let line = effective_systemd_exec_start(unit)?;
    let mut chars = line.chars().peekable();
    let exe = systemd_exec_start_exe(&mut chars)?;
    let mut args = vec![exe];
    while let Some(token) = next_systemd_token(&mut chars)? {
        args.push(decode_systemd_literal(&token, true)?);
    }
    Some(args)
}

/// The executable of an `ExecStart=` line: its first token, decoded. Reading it needs
/// nothing from the arguments after it.
fn systemd_exec_start_exe(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    let exe = next_systemd_token(chars)??;
    if exe.starts_with(['-', '@', ':', '+', '!']) {
        return None;
    }
    decode_systemd_literal(&exe, false)
}

/// The next raw token of an `ExecStart=` line: `Some(None)` at the end, `None` for a
/// form `extract_systemd_exec_start_args` refuses.
fn next_systemd_token(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Option<Option<String>> {
    while chars.peek().is_some_and(|c| c.is_whitespace()) {
        chars.next();
    }
    let Some(&first) = chars.peek() else {
        return Some(None);
    };
    let mut token = String::new();
    if first == '"' {
        chars.next();
        loop {
            match chars.next()? {
                '\\' => token.push(match chars.next()? {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    c @ ('\\' | '"' | '\'') => c,
                    _ => return None,
                }),
                '"' => break,
                ch => token.push(ch),
            }
        }
        if chars.peek().is_some_and(|c| !c.is_whitespace()) {
            return None;
        }
    } else {
        while let Some(&ch) = chars.peek() {
            if ch.is_whitespace() {
                break;
            }
            if matches!(ch, '\\' | '"' | '\'') {
                return None;
            }
            token.push(ch);
            chars.next();
        }
    }
    Some(Some(token))
}

/// The value of the one `ExecStart=` that systemd runs: assignments in `[Service]`
/// accumulate, an empty one clears those before it, and a simple service runs exactly
/// one. `None` for zero or several, or for any form this does not read.
fn effective_systemd_exec_start(unit: &str) -> Option<&str> {
    if unit.contains(['\r', '\0']) {
        return None;
    }
    let mut section = "";
    let mut current: Vec<&str> = Vec::new();
    for raw_line in unit.lines() {
        let line = raw_line.trim();
        if line.ends_with('\\') {
            return None;
        }
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            section = line;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "ExecStart" {
            continue;
        }
        if section != "[Service]" {
            return None;
        }
        let value = value.trim();
        if value.is_empty() {
            current.clear();
        } else {
            current.push(value);
        }
    }
    match current.as_slice() {
        [one] => Some(one),
        _ => None,
    }
}

/// A token of `ExecStart=` as the literal systemd passes on, or `None` when systemd
/// would substitute part of it: a `%` specifier other than `%%`, or (in an argument,
/// `dollar`) a `$VAR` or `${VAR}` other than `$$`. A substituted value depends on the
/// manager (`%u`, `%h`, `$USER`), so it is never read as a literal folder (r15b
/// re-check I4/I8).
fn decode_systemd_literal(token: &str, dollar: bool) -> Option<String> {
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars();
    while let Some(c) = chars.next() {
        match c {
            '%' => {
                if chars.next()? != '%' {
                    return None;
                }
                out.push('%');
            }
            '$' if dollar => {
                if chars.next()? != '$' {
                    return None;
                }
                out.push('$');
            }
            c => out.push(c),
        }
    }
    Some(out)
}

/// Extract and unescape the executable path from a systemd `ExecStart=` line (Finding 15).
///
/// systemd expands `%` specifiers in the executable path but not environment
/// variables, so only `%%` collapses; a `$$` in the path stays as written (the
/// renderer never doubles `$` in the path). Inside quotes, the C escapes `\n`,
/// `\r` and `\t` decode to their characters, as systemd decodes them.
pub fn extract_systemd_exec_start(unit: &str) -> Option<String> {
    // The executable comes from the same effective command as the arguments
    // (`extract_systemd_exec_start_args`): after the last empty reset, exactly one
    // `ExecStart=` in `[Service]`. A cleared command never names the executable. Only
    // the first token is read: arguments that do not decode (`%u`, `$USER`) do not hide
    // which executable a registration starts, so another program's unit is still left
    // alone. Claiming or rewriting a registration reads every argument.
    let line = effective_systemd_exec_start(unit)?;
    systemd_exec_start_exe(&mut line.chars().peekable())
}

/// Read a macOS plist file, returning `Ok(None)` ONLY on `NotFound` and `Err` on
/// permission/IO errors or an existing plist with no parseable executable (Finding 7).
pub fn macos_registered_exe_from_path(plist_path: &Path) -> Result<Option<String>, String> {
    match crate::crypto::read_regular_file_nonblocking(plist_path) {
        Ok(raw) => extract_plist_first_program_arg(&raw)
            .filter(|s| !s.trim().is_empty())
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "existing LaunchAgent plist {} has no parseable ProgramArguments executable",
                    plist_path.display()
                )
            }),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "cannot read LaunchAgent plist {}: {e}",
            plist_path.display()
        )),
    }
}

/// Read a Linux systemd unit file, returning `Ok(None)` ONLY on `NotFound` and `Err` on
/// permission/IO errors or an existing unit with no parseable executable (Finding 7).
pub fn linux_registered_exe_from_path(unit_path: &Path) -> Result<Option<String>, String> {
    match crate::crypto::read_regular_file_nonblocking(unit_path) {
        Ok(raw) => extract_systemd_exec_start(&raw)
            .filter(|s| !s.trim().is_empty())
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "existing systemd user unit {} has no parseable ExecStart executable",
                    unit_path.display()
                )
            }),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "cannot read systemd user unit {}: {e}",
            unit_path.display()
        )),
    }
}

/// Parse an existing Windows Task Scheduler XML definition, returning `Err` if
/// the task XML exists but contains no parseable `<Command>` executable.
pub fn windows_registered_exe_from_xml(xml: &str) -> Result<String, String> {
    parse_windows_task_command(xml).ok_or_else(|| {
        "existing Windows scheduled task XML has no parseable <Command> executable".to_owned()
    })
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let rest = &xml[start..];
    let end = rest.find(&close)?;
    Some(xml_unescape(rest[..end].trim()))
}

/// Parse `<Command>` from Windows Task Scheduler XML (Finding 11).
pub fn parse_windows_task_command(xml: &str) -> Option<String> {
    let cmd = extract_xml_tag(xml, "Command")?;
    let trimmed = cmd.trim().trim_matches('"');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// The replacement for the Linux systemd user unit at `unit`: `exec_path args`, with the
/// folder-locating variables the current unit sets for itself (`Environment=`) kept, as
/// the LaunchAgent rewrite keeps its `EnvironmentVariables`. A unit that sets its own
/// folder overrides the user manager's value; dropping that setting would make the next
/// start of the rewritten unit serve another folder than the one takeover verified
/// (CodeRabbit #1434 takeover.rs:4161). An environment this cannot read or write back
/// exactly fails, so nothing is rewritten.
///
/// `unit` must be `<home>/.config/systemd/user/<unit name>`. Before anything is
/// rendered, the drop-ins and earlier unit folders of that home are checked
/// ([`systemd_dropin_for`]): a unit systemd would run differently is never published,
/// whether or not a unit exists yet (r15c re-check F4).
pub fn render_linux_unit_preserving_env(
    unit: &Path,
    exec_path: &str,
    args: &[String],
) -> Result<String, String> {
    let home = unit
        .ancestors()
        .nth(4)
        .filter(|home| {
            home.join(".config")
                .join("systemd")
                .join("user")
                .join(crate::helper::LINUX_UNIT_NAME)
                == unit
        })
        .ok_or_else(|| {
            format!(
                "{} is not the helper unit of a home folder's systemd user directory",
                unit.display()
            )
        })?;
    if let Some(found) = systemd_dropin_for(home)? {
        return Err(format!(
            "{} may change how the helper starts, which takeover does not read; nothing was written",
            found.display()
        ));
    }
    let existing = match crate::crypto::read_regular_file_nonblocking(unit) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => {
            return Err(format!(
                "cannot read existing systemd unit {}: {e}",
                unit.display()
            ));
        }
    };
    render_systemd_unit_preserving_env(existing.as_deref(), exec_path, args)
        .map_err(|e| format!("systemd user unit {}: {e}", unit.display()))
}

/// [`render_linux_unit_preserving_env`] on the unit's text (`None`: no unit yet).
pub fn render_systemd_unit_preserving_env(
    existing: Option<&str>,
    exec_path: &str,
    args: &[String],
) -> Result<String, String> {
    let rendered = render_systemd_user_unit(exec_path, args, HELPER_DESCRIPTION);
    let env = match existing {
        Some(raw) => try_extract_systemd_folder_env(raw)?,
        None => BTreeMap::new(),
    };
    if env.is_empty() {
        return Ok(rendered);
    }
    let mut lines = String::new();
    for (key, value) in &env {
        if value.contains(['"', '\\', '\n', '\r']) {
            return Err(format!(
                "the unit sets {key} to a value takeover cannot write back exactly"
            ));
        }
        lines.push_str(&format!(
            "Environment=\"{key}={}\"\n",
            value.replace('%', "%%")
        ));
    }
    let anchor = "[Service]\nType=simple\n";
    let at = rendered
        .find(anchor)
        .ok_or_else(|| "the rendered unit has no [Service] section".to_owned())?
        + anchor.len();
    Ok(format!("{}{lines}{}", &rendered[..at], &rendered[at..]))
}

/// Fail when the folder scan or the running manager ([`systemd_override_for_registrar`])
/// finds a file that may change how the helper unit starts, so the registrar writes
/// nothing then.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn refuse_systemd_override(home: &Path) -> Result<(), String> {
    match systemd_override_for_registrar(home)? {
        Some(found) => Err(format!(
            "{} may change how the helper starts, which takeover does not read; nothing was written",
            found.display()
        )),
        None => Ok(()),
    }
}

/// [`linux_registered_args_at`] after the running manager's own answer
/// ([`systemd_override_for_registrar`]), for the OS registrar.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn linux_registered_args_for_registrar(home: &Path) -> Result<Vec<String>, String> {
    if let Some(found) = systemd_override_for_registrar(home)? {
        return Err(format!(
            "{} may change how the helper starts, which takeover does not read",
            found.display()
        ));
    }
    linux_registered_args_at(home)
}

/// The helper arguments (after the executable) of the Linux systemd user unit under
/// `home`. A drop-in that may override `ExecStart=` (or anything else) fails, so neither
/// a bare nor an explicit binding is accepted from a base unit that may not be the one
/// systemd runs (CodeRabbit #1434 takeover.rs:3878).
pub fn linux_registered_args_at(home: &Path) -> Result<Vec<String>, String> {
    let unit = home
        .join(".config")
        .join("systemd")
        .join("user")
        .join(crate::helper::LINUX_UNIT_NAME);
    let raw = crate::crypto::read_regular_file_nonblocking(&unit)
        .map_err(|e| format!("cannot read systemd user unit {}: {e}", unit.display()))?;
    if let Some(dropin) = systemd_dropin_for(home)? {
        return Err(format!(
            "systemd drop-in {} may change how the helper starts, which takeover does not read",
            dropin.display()
        ));
    }
    let registered = extract_systemd_exec_start_args(&raw).ok_or_else(|| {
        format!(
            "systemd user unit {} has no ExecStart= that takeover reads exactly (systemd substitutes a % specifier or $ variable in it, or it does not parse)",
            unit.display()
        )
    })?;
    Ok(registered.get(1..).unwrap_or_default().to_vec())
}

/// Split the `<Arguments>` of Windows Task Scheduler XML into arguments, the way the C
/// runtime does. Only an argument string that [`quote_windows_arg`] would write for the
/// result back is accepted; anything else fails, so an unusual quoting is never misread.
pub fn parse_windows_task_args(xml: &str) -> Result<Vec<String>, String> {
    let raw = extract_xml_tag(xml, "Arguments").unwrap_or_default();
    let raw = raw.trim();
    // Task Scheduler expands `%NAME%` in the arguments, so a `%` never names a literal
    // folder the way it is written.
    if raw.contains('%') {
        return Err(format!(
            "the task's arguments contain %, which Task Scheduler may expand: {raw}"
        ));
    }
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_arg = false;
    let mut quoted = false;
    let mut backslashes = 0usize;
    for ch in raw.chars() {
        if ch == '\\' {
            backslashes += 1;
            in_arg = true;
            continue;
        }
        if ch == '"' {
            cur.extend(std::iter::repeat_n('\\', backslashes / 2));
            if backslashes % 2 == 1 {
                cur.push('"');
            } else {
                quoted = !quoted;
            }
            backslashes = 0;
            in_arg = true;
            continue;
        }
        cur.extend(std::iter::repeat_n('\\', backslashes));
        backslashes = 0;
        if (ch == ' ' || ch == '\t') && !quoted {
            if in_arg {
                args.push(std::mem::take(&mut cur));
                in_arg = false;
            }
            continue;
        }
        cur.push(ch);
        in_arg = true;
    }
    cur.extend(std::iter::repeat_n('\\', backslashes));
    if quoted {
        return Err("the helper task's arguments have an unterminated quote".to_owned());
    }
    if in_arg {
        args.push(cur);
    }
    let rendered = args
        .iter()
        .map(|a| quote_windows_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    if rendered != raw {
        return Err(format!(
            "the helper task's arguments use a form takeover does not read: {raw}"
        ));
    }
    Ok(args)
}

/// Compare parsed `<Command>` and `<Arguments>` in Windows Task Scheduler XML
/// against `(exec_path, args)` exactly with XML unescaping (Finding 11: never substring!).
pub fn windows_task_xml_matches(xml: &str, exec_path: &str, args: &[String]) -> bool {
    let Some(existing_cmd) = parse_windows_task_command(xml) else {
        return false;
    };
    same_path(&existing_cmd, exec_path, TargetOs::Windows) && windows_task_args_match(xml, args)
}

/// The task to register in place of `current`, or `None` when that one is up to date: it starts this
/// program with `args`, and has the start every few minutes that an earlier version did not write.
/// What the user turned off stays off.
pub fn windows_task_to_write(
    current: Option<&str>,
    exec_path: &str,
    args: &[String],
    user_id: &str,
) -> Option<String> {
    let new = render_windows_task_xml(exec_path, args, user_id, HELPER_DESCRIPTION);
    match current {
        Some(xml)
            if windows_task_xml_matches(xml, exec_path, args) && windows_task_has_rounds(xml) =>
        {
            None
        }
        Some(xml) => Some(keep_windows_task_switches(&new, xml)),
        None => Some(new),
    }
}

/// Compare the parsed `<Arguments>` of Windows Task Scheduler XML with `args`.
pub fn windows_task_args_match(xml: &str, args: &[String]) -> bool {
    let existing_args = extract_xml_tag(xml, "Arguments").unwrap_or_default();
    // Task Scheduler expands `%NAME%`, so text equal to this folder's arguments does
    // not prove the task starts with them (r15c re-check F7), as in
    // [`parse_windows_task_args`].
    if existing_args.contains('%') {
        return false;
    }
    let expected_args = args
        .iter()
        .map(|a| quote_windows_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    existing_args.trim() == expected_args.trim()
}

// ---------------------------------------------------------------------------
// Live OS adapters (SystemClock, OsHelperRegistrar, OsProcessTable)
// ---------------------------------------------------------------------------

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_rfc3339(&self) -> String {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        format_unix_rfc3339(secs)
    }

    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }

    fn monotonic_ms(&self) -> u64 {
        static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        EPOCH
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis() as u64
    }

    fn sleep(&self, dur: Duration) {
        std::thread::sleep(dur);
    }
}

fn format_unix_rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(target_os = "macos")]
const LAUNCHCTL_TIMEOUT: Duration = Duration::from_secs(30);

/// Deadline for one Task Scheduler or `systemctl --user` command. A stalled supervisor
/// command fails instead of holding `.takeover.lock` and the registration lock forever.
#[cfg(not(target_os = "macos"))]
const SUPERVISOR_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Live OS registrar. It fences the old launch authority (macOS: unloads a job
/// that starts another executable and writes the plist without loading it), then rewrites the registration on disk WITHOUT
/// stopping, booting out, or restarting the running job.
pub struct OsHelperRegistrar {
    pub log_dir: PathBuf,
    /// The data folder this takeover serves: a loaded launchd job is unloaded only when
    /// it is proven to serve this folder.
    pub app_dir: PathBuf,
}

impl OsHelperRegistrar {
    pub fn new(app_dir: &Path) -> Self {
        Self {
            log_dir: app_dir.join("logs"),
            app_dir: app_dir.to_path_buf(),
        }
    }

    /// Accept the `launchctl print` output of the loaded helper job only when the job is
    /// proven to serve this data folder; anything else is refused and stays loaded.
    #[cfg(target_os = "macos")]
    fn verify_loaded_job_serves_this_folder(&self, print: &str) -> Result<(), String> {
        let binding = parse_launchctl_print_job(print)?;
        let domain = launchd_domain_folder_env(LAUNCHCTL_TIMEOUT)?;
        let dir = loaded_job_folder(&binding, domain, account_home_dir())
            .map_err(|e| format!("cannot tell which data folder the loaded helper job serves ({e}); it was left loaded"))?;
        match folder_match_of(compare_folders(&dir, &self.app_dir, TargetOs::MacOs)) {
            TargetFolderMatch::ThisFolder => Ok(()),
            TargetFolderMatch::AnotherFolder => Err(format!(
                "launchd has the helper job of {} loaded, not the one of {}; it was left loaded. Quit the CashPilot Club that uses {}, then reopen CashPilot Club 4.0",
                dir.display(),
                self.app_dir.display(),
                dir.display()
            )),
            TargetFolderMatch::Unknown(e) => Err(format!(
                "cannot tell which data folder the loaded helper job serves ({e}); it was left loaded"
            )),
        }
    }
}

impl OsHelperRegistrar {
    /// What the service manager has loaded for the helper, as a binding to `app_dir`
    /// (see [`effective_registration_binding`]). `None` when nothing is loaded, or on
    /// Windows, where Task Scheduler runs only the registered task.
    pub fn active_registration_binding(
        &self,
        app_dir: &Path,
    ) -> Option<Result<RegistrationBinding, String>> {
        #[cfg(target_os = "macos")]
        {
            let print = launchctl_print_helper(LAUNCHCTL_TIMEOUT);
            let stdout = match &print {
                Ok((_, out, _)) => out.clone(),
                Err(_) => String::new(),
            };
            match classify_loaded_launch_agent(print, "") {
                Ok(LoadedLaunchAgent::NotLoaded) => None,
                Ok(_) => Some(Ok(loaded_print_binding(&stdout, app_dir))),
                Err(e) => Some(Err(e)),
            }
        }
        #[cfg(target_os = "windows")]
        {
            let _ = app_dir;
            None
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = app_dir;
            let home = match std::env::var("HOME") {
                Ok(home) => home,
                Err(_) => return Some(Err("HOME not set".to_owned())),
            };
            let ours = Path::new(&home)
                .join(".config")
                .join("systemd")
                .join("user")
                .join(crate::helper::LINUX_UNIT_NAME);
            #[cfg(target_os = "linux")]
            let loaded = systemd_manager_override(&ours);
            #[cfg(not(target_os = "linux"))]
            let loaded: Result<Option<PathBuf>, String> = {
                let _ = &ours;
                Ok(None)
            };
            match loaded {
                Ok(None) => None,
                Ok(Some(path)) => Some(Ok(RegistrationBinding::Unknown(format!(
                    "systemd loads the helper from {}, which this check does not read",
                    path.display()
                )))),
                Err(e) => Some(Err(e)),
            }
        }
    }

    /// Accept the `launchctl print` output of the loaded helper job only when the job is
    /// proven to serve another data folder.
    #[cfg(target_os = "macos")]
    fn verify_loaded_job_serves_another_folder(&self, print: &str) -> Result<(), String> {
        let binding = parse_launchctl_print_job(print)?;
        let domain = launchd_domain_folder_env(LAUNCHCTL_TIMEOUT)?;
        let dir = loaded_job_folder(&binding, domain, account_home_dir())
            .map_err(|e| format!("cannot tell which data folder the loaded helper job serves ({e}); it was left loaded"))?;
        match folder_match_of(compare_folders(&dir, &self.app_dir, TargetOs::MacOs)) {
            TargetFolderMatch::AnotherFolder => Ok(()),
            TargetFolderMatch::ThisFolder => Err(format!(
                "launchd still has the old helper job of {} loaded; it was left loaded. Quit CashPilot Club, log out and back in, then reopen CashPilot Club 4.0",
                self.app_dir.display()
            )),
            TargetFolderMatch::Unknown(e) => Err(format!(
                "cannot tell which data folder the loaded helper job serves ({e}); it was left loaded"
            )),
        }
    }
}

/// Whether this version has run from a program.
pub type IsOurs<'a> = &'a dyn Fn(&str) -> Result<bool, String>;

/// The helper job that launchd has loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadedJob {
    /// It starts a program of this version. No earlier version comes back through it.
    Ours,
    /// It starts another program.
    Other {
        exe: String,
        serves: RegistrationBinding,
    },
}

/// Judge the loaded job from its `launchctl print` result. `folder` asks launchd more, so it
/// runs only for a program that is not this version's.
pub fn judge_loaded_job(
    print: Result<(bool, String, String), String>,
    own_exe: &str,
    is_ours: IsOurs<'_>,
    folder: &dyn Fn(&str) -> RegistrationBinding,
) -> Result<Option<LoadedJob>, String> {
    let stdout = match &print {
        Ok((_, out, _)) => out.clone(),
        Err(_) => String::new(),
    };
    Ok(match classify_loaded_launch_agent(print, own_exe)? {
        LoadedLaunchAgent::NotLoaded => None,
        LoadedLaunchAgent::Ours => Some(LoadedJob::Ours),
        LoadedLaunchAgent::Foreign(exe) if is_ours(&exe)? => Some(LoadedJob::Ours),
        LoadedLaunchAgent::Foreign(exe) => Some(LoadedJob::Other {
            serves: folder(&stdout),
            exe,
        }),
    })
}

/// The data folder a loaded launchd job serves, from its `launchctl print` output.
#[cfg(target_os = "macos")]
fn loaded_print_binding(print: &str, app_dir: &Path) -> RegistrationBinding {
    let dir = parse_launchctl_print_job(print).and_then(|binding| {
        let domain = launchd_domain_folder_env(LAUNCHCTL_TIMEOUT)?;
        loaded_job_folder(&binding, domain, account_home_dir())
    });
    match dir {
        Ok(dir) => match compare_folders(&dir, app_dir, TargetOs::MacOs) {
            FolderComparison::Same => RegistrationBinding::ThisFolder,
            FolderComparison::Different => {
                RegistrationBinding::AnotherFolder(dir.display().to_string())
            }
            FolderComparison::Indeterminate(e) => RegistrationBinding::Unknown(e),
        },
        Err(e) => RegistrationBinding::Unknown(format!(
            "cannot tell which data folder the loaded helper job serves ({e})"
        )),
    }
}

/// The home folder of this account from the user database (`getpwuid_r`), which launchd
/// and the systemd user manager give the jobs they start as `HOME`.
#[cfg(unix)]
#[allow(unsafe_code)]
fn account_home_dir() -> Option<String> {
    use std::ffi::CStr;
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let rc = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    let dir = unsafe { CStr::from_ptr(pwd.pw_dir) }.to_str().ok()?;
    (!dir.is_empty()).then(|| dir.to_owned())
}

/// The folder variables set in this user's launchd domain (`launchctl setenv`), which
/// every job the domain starts inherits.
#[cfg(target_os = "macos")]
fn launchd_domain_folder_env(timeout: Duration) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for key in [crate::paths::DATA_DIR_ENV, "HOME"] {
        let mut cmd = std::process::Command::new("launchctl");
        cmd.args(["getenv", key]);
        let out = crate::helper::run_command_with_timeout(cmd, timeout, "launchctl getenv")?;
        if !out.status.success() {
            return Err(format!(
                "launchctl getenv {key} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let value = String::from_utf8(out.stdout)
            .map_err(|_| format!("launchctl getenv {key} printed invalid UTF-8"))?;
        let value = value.strip_suffix('\n').unwrap_or(&value);
        if !value.is_empty() {
            env.insert(key.to_owned(), value.to_owned());
        }
    }
    Ok(env)
}

/// The folder variables of the systemd user manager's environment.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn systemd_manager_folder_env() -> Result<BTreeMap<String, String>, String> {
    let mut cmd = std::process::Command::new("systemctl");
    cmd.args(["--user", "show-environment"]);
    let out = crate::helper::run_command_with_timeout(
        cmd,
        Duration::from_secs(30),
        "systemctl --user show-environment",
    )?;
    if !out.status.success() {
        return Err(format!(
            "systemctl --user show-environment failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text = String::from_utf8(out.stdout)
        .map_err(|_| "systemctl --user show-environment printed invalid UTF-8".to_owned())?;
    parse_systemd_show_environment(&text)
}

/// The folder variables of this user's default environment (`CreateEnvironmentBlock`),
/// which Task Scheduler gives the helper task. Names compare case-insensitively.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_user_folder_env() -> Result<BTreeMap<String, String>, String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY};
    use windows_sys::Win32::System::Environment::{
        CreateEnvironmentBlock, DestroyEnvironmentBlock,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token = std::ptr::null_mut();
    let ok = unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_IMPERSONATE,
            &mut token,
        )
    };
    if ok == 0 {
        return Err(format!(
            "OpenProcessToken failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut block: *mut core::ffi::c_void = std::ptr::null_mut();
    let ok = unsafe { CreateEnvironmentBlock(&mut block, token, 0) };
    let err = std::io::Error::last_os_error();
    unsafe { CloseHandle(token) };
    if ok == 0 || block.is_null() {
        return Err(format!("CreateEnvironmentBlock failed: {err}"));
    }
    let mut entries = Vec::new();
    let mut cursor = block as *const u16;
    loop {
        let mut len = 0usize;
        while unsafe { *cursor.add(len) } != 0 {
            len += 1;
        }
        if len == 0 {
            break;
        }
        entries.push(String::from_utf16(unsafe {
            std::slice::from_raw_parts(cursor, len)
        }));
        cursor = unsafe { cursor.add(len + 1) };
    }
    unsafe { DestroyEnvironmentBlock(block) };
    let mut env = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|_| "the user environment holds invalid UTF-16".to_owned())?;
        let Some((name, value)) = entry.split_once('=') else {
            continue;
        };
        if let Some(key) = process_probe::FOLDER_ENV_KEYS
            .iter()
            .find(|k| k.eq_ignore_ascii_case(name))
        {
            env.entry((*key).to_owned())
                .or_insert_with(|| value.to_owned());
        }
    }
    Ok(env)
}

impl HelperRegistrar for OsHelperRegistrar {
    fn try_lock_registration(&self) -> Result<Option<RegistrationLock>, String> {
        crate::helper::try_lock_registration_at(&crate::helper::registration_lock_path()?)
    }

    fn registered_exe(&self) -> Result<Option<String>, String> {
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set while reading LaunchAgent plist".to_owned())?;
            let plist = Path::new(&home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist"));
            macos_registered_exe_from_path(&plist)
        }
        #[cfg(target_os = "windows")]
        {
            query_windows_registered_exe()
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set while reading systemd user unit".to_owned())?;
            let unit = Path::new(&home)
                .join(".config")
                .join("systemd")
                .join("user")
                .join(LINUX_UNIT_NAME);
            linux_registered_exe_from_path(&unit)
        }
    }

    fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set while reading LaunchAgent plist".to_owned())?;
            let plist = Path::new(&home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist"));
            let raw = crate::crypto::read_regular_file_nonblocking(&plist)
                .map_err(|e| format!("cannot read LaunchAgent plist {}: {e}", plist.display()))?;
            let registered = extract_plist_program_args(&raw).ok_or_else(|| {
                format!(
                    "LaunchAgent plist {} has no ProgramArguments",
                    plist.display()
                )
            })?;
            Ok(registered.get(1..) == Some(args))
        }
        #[cfg(target_os = "windows")]
        {
            Ok(query_windows_task_xml()?.is_some_and(|xml| windows_task_args_match(&xml, args)))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set while reading systemd user unit".to_owned())?;
            Ok(linux_registered_args_for_registrar(Path::new(&home))? == args)
        }
    }

    fn registered_args(&self) -> Result<Option<Vec<String>>, String> {
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set while reading LaunchAgent plist".to_owned())?;
            let plist = Path::new(&home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist"));
            let raw = crate::crypto::read_regular_file_nonblocking(&plist)
                .map_err(|e| format!("cannot read LaunchAgent plist {}: {e}", plist.display()))?;
            let registered = extract_plist_program_args(&raw).ok_or_else(|| {
                format!(
                    "LaunchAgent plist {} has no ProgramArguments",
                    plist.display()
                )
            })?;
            Ok(Some(registered.get(1..).unwrap_or_default().to_vec()))
        }
        #[cfg(target_os = "windows")]
        {
            let xml = query_windows_task_xml()?
                .ok_or_else(|| "the helper task disappeared while takeover read it".to_owned())?;
            parse_windows_task_args(&xml).map(Some)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set while reading systemd user unit".to_owned())?;
            linux_registered_args_for_registrar(Path::new(&home)).map(Some)
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn registration_changed_by(&self) -> Option<PathBuf> {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let env = systemd_search_env().ok()?;
        systemd_dropin_or_unreadable(&home, &env)
            .or_else(|| systemd_override_for_registrar(&home).ok().flatten())
    }

    fn registered_helper_env(&self) -> Result<Option<BTreeMap<String, String>>, String> {
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set while reading LaunchAgent plist".to_owned())?;
            let plist = Path::new(&home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist"));
            let raw = crate::crypto::read_regular_file_nonblocking(&plist)
                .map_err(|e| format!("cannot read LaunchAgent plist {}: {e}", plist.display()))?;
            let own = crate::helper::try_extract_plist_folder_env(&raw)
                .map_err(|e| format!("LaunchAgent plist {}: {e}", plist.display()))?;
            let domain = launchd_domain_folder_env(LAUNCHCTL_TIMEOUT)?;
            Ok(Some(supervised_helper_env(domain, own, account_home_dir())))
        }
        #[cfg(target_os = "windows")]
        {
            // A scheduled task has no environment of its own.
            Ok(Some(windows_user_folder_env()?))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set while reading systemd user unit".to_owned())?;
            let unit = Path::new(&home)
                .join(".config")
                .join("systemd")
                .join("user")
                .join(LINUX_UNIT_NAME);
            let raw = crate::crypto::read_regular_file_nonblocking(&unit)
                .map_err(|e| format!("cannot read systemd user unit {}: {e}", unit.display()))?;
            if let Some(dropin) = systemd_override_for_registrar(Path::new(&home))? {
                return Err(format!(
                    "systemd drop-in {} may change the helper's environment, which takeover does not read",
                    dropin.display()
                ));
            }
            let own = try_extract_systemd_folder_env(&raw)
                .map_err(|e| format!("systemd user unit {}: {e}", unit.display()))?;
            let manager = systemd_manager_folder_env()?;
            Ok(Some(supervised_helper_env(
                manager,
                own,
                account_home_dir(),
            )))
        }
    }

    fn registered_env_data_dir(&self) -> Result<Option<String>, String> {
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set while reading LaunchAgent plist".to_owned())?;
            let plist = Path::new(&home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist"));
            match crate::crypto::read_regular_file_nonblocking(&plist) {
                Ok(raw) => try_extract_plist_env_var(&raw, crate::paths::DATA_DIR_ENV)
                    .map_err(|e| format!("LaunchAgent plist {}: {e}", plist.display())),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!(
                    "cannot read LaunchAgent plist {}: {e}",
                    plist.display()
                )),
            }
        }
        #[cfg(target_os = "windows")]
        {
            Ok(None)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set while reading systemd user unit".to_owned())?;
            let unit = Path::new(&home)
                .join(".config")
                .join("systemd")
                .join("user")
                .join(LINUX_UNIT_NAME);
            match crate::crypto::read_regular_file_nonblocking(&unit) {
                Ok(raw) => {
                    if let Some(dropin) = systemd_override_for_registrar(Path::new(&home))? {
                        return Err(format!(
                            "systemd drop-in {} may change the helper's environment, which takeover does not read",
                            dropin.display()
                        ));
                    }
                    try_extract_systemd_env_var(&raw, crate::paths::DATA_DIR_ENV)
                        .map_err(|e| format!("systemd user unit {}: {e}", unit.display()))
                }
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!(
                    "cannot read systemd user unit {}: {e}",
                    unit.display()
                )),
            }
        }
    }

    fn fence_unregistered_launch_authority(
        &self,
        exec_path: &str,
        may_end: MayEnd<'_>,
        note: &dyn Fn(bool) -> Result<(), String>,
    ) -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        {
            unload_job_with(
                &Launchctl::new(LAUNCHCTL_TIMEOUT),
                exec_path,
                &|print| self.verify_loaded_job_serves_this_folder(print),
                may_end,
                note,
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (exec_path, may_end, note);
            Ok(false)
        }
    }

    fn registration_content(&self) -> Result<Option<String>, String> {
        #[cfg(target_os = "windows")]
        {
            query_windows_task_xml()
        }
        #[cfg(not(target_os = "windows"))]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set while reading the helper registration".to_owned())?;
            #[cfg(target_os = "macos")]
            let path = Path::new(&home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist"));
            #[cfg(not(target_os = "macos"))]
            let path = Path::new(&home)
                .join(".config")
                .join("systemd")
                .join("user")
                .join(LINUX_UNIT_NAME);
            match crate::crypto::read_regular_file_nonblocking(&path) {
                Ok(raw) => Ok(Some(raw)),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!("cannot read {}: {e}", path.display())),
            }
        }
    }

    fn is_on_a_disk_image(&self, exe: &str) -> bool {
        crate::helper::is_on_a_disk_image(exe)
    }

    fn unknown_setting(&self) -> Result<Option<String>, String> {
        match self.registration_content()? {
            Some(setup) => crate::helper::unknown_setting(TargetOs::current(), &setup),
            None => Ok(None),
        }
    }

    #[cfg(target_os = "macos")]
    fn loaded_job(&self, own_exe: &str, is_ours: IsOurs<'_>) -> Result<Option<LoadedJob>, String> {
        judge_loaded_job(
            launchctl_print_helper(LAUNCHCTL_TIMEOUT),
            own_exe,
            is_ours,
            &|print| loaded_print_binding(print, &self.app_dir),
        )
    }

    fn check_loaded_job_leaves_this_folder(&self, exec_path: &str) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            loaded_job_leaves_this_folder(
                launchctl_print_helper(LAUNCHCTL_TIMEOUT),
                exec_path,
                &|print| self.verify_loaded_job_serves_another_folder(print),
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = exec_path;
            Ok(())
        }
    }

    fn check_loaded_job_for_replacement(&self, exec_path: &str) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            if loaded_job_fence_needs_bootout(
                launchctl_print_helper(LAUNCHCTL_TIMEOUT),
                exec_path,
                &|print| self.verify_loaded_job_serves_this_folder(print),
            )? {
                return Err(
                    "launchd has a helper job of another executable loaded for this folder; it was left loaded"
                        .to_owned(),
                );
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = exec_path;
            Ok(())
        }
    }

    fn prepare_rewrite(&self, exec_path: &str, args: &[String]) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set for LaunchAgent rewrite".to_owned())?;
            let plist = Path::new(&home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist"));
            let existing = match crate::crypto::read_regular_file_nonblocking(&plist) {
                Ok(s) => Some(s),
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                Err(e) => {
                    return Err(format!(
                        "cannot read existing LaunchAgent plist {}: {e}",
                        plist.display()
                    ));
                }
            };
            let _ = try_render_launch_agent_plist_preserving_env(
                DEFAULT_LABEL,
                exec_path,
                args,
                &self.log_dir.join("helper.out.log").to_string_lossy(),
                &self.log_dir.join("helper.err.log").to_string_lossy(),
                existing.as_deref(),
            )?;
            // Read now what the end needs, and try the places it writes to.
            launch_agent_is_disabled(LAUNCHCTL_TIMEOUT)?;
            try_new_file(plist.parent())?;
            try_new_file(Some(&self.log_dir))?;
            try_log_file(&self.log_dir.join("helper.out.log"))?;
            try_log_file(&self.log_dir.join("helper.err.log"))
        }
        #[cfg(target_os = "windows")]
        {
            let user_id = std::env::var("USERNAME").unwrap_or_default();
            let _ = render_windows_task_xml(exec_path, args, &user_id, HELPER_DESCRIPTION);
            let _ = query_windows_task_xml()?;
            try_new_file(Some(&std::env::temp_dir()))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set for systemd user unit rewrite".to_owned())?;
            let unit = Path::new(&home)
                .join(".config")
                .join("systemd")
                .join("user")
                .join(LINUX_UNIT_NAME);
            refuse_systemd_override(Path::new(&home))?;
            let _ = render_linux_unit_preserving_env(&unit, exec_path, args)?;
            try_new_file(unit.parent())
        }
    }

    fn fence_launch_authority(
        &self,
        exec_path: &str,
        args: &[String],
        may_end: MayEnd<'_>,
    ) -> Result<RewriteResult, String> {
        #[cfg(target_os = "macos")]
        {
            fence_then_publish(
                || {
                    unload_job_with(
                        &Launchctl::new(LAUNCHCTL_TIMEOUT),
                        exec_path,
                        &|print| self.verify_loaded_job_serves_this_folder(print),
                        may_end,
                        &|_| Ok(()),
                    )
                },
                || self.rewrite_in_place(exec_path, args, false),
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = may_end;
            self.rewrite_in_place(exec_path, args, true)
        }
    }

    fn rewrite_in_place(
        &self,
        exec_path: &str,
        args: &[String],
        force_reload: bool,
    ) -> Result<RewriteResult, String> {
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set for LaunchAgent rewrite".to_owned())?;
            let plist = Path::new(&home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist"));
            if let Some(parent) = plist.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::create_dir_all(&self.log_dir).map_err(|e| e.to_string())?;
            let existing = match crate::crypto::read_regular_file_nonblocking(&plist) {
                Ok(s) => Some(s),
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                Err(e) => {
                    return Err(format!(
                        "cannot read existing LaunchAgent plist {}: {e}",
                        plist.display()
                    ));
                }
            };
            let rendered = try_render_launch_agent_plist_preserving_env(
                DEFAULT_LABEL,
                exec_path,
                args,
                &self.log_dir.join("helper.out.log").to_string_lossy(),
                &self.log_dir.join("helper.err.log").to_string_lossy(),
                existing.as_deref(),
            )?;
            let result = if existing.as_deref() == Some(rendered.as_str()) {
                RewriteResult::Unchanged
            } else {
                // Write the plist only: a loaded job of ours keeps running.
                write_private_atomic(&plist, rendered.as_bytes()).map_err(|e| e.to_string())?;
                RewriteResult::Rewritten
            };
            // Takeover (force_reload): the fence unloaded a foreign job, so load
            // the rewritten plist now. Its daemon waits for `.takeover.lock`. A job that the
            // user has turned off is not loaded.
            if force_reload
                && loaded_launch_agent(exec_path, LAUNCHCTL_TIMEOUT)?
                    == LoadedLaunchAgent::NotLoaded
                // The last look before the start.
                && !launch_agent_is_disabled(LAUNCHCTL_TIMEOUT)?
            {
                bootstrap_launch_agent(&plist, LAUNCHCTL_TIMEOUT)?;
            }
            Ok(result)
        }
        #[cfg(target_os = "windows")]
        {
            let _ = force_reload;
            let user_id = std::env::var("USERNAME").unwrap_or_default();
            // Right before the write, never what an open step has read.
            crate::task_read::forget();
            let current = query_windows_task_xml()?;
            let new = windows_task_to_write(current.as_deref(), exec_path, args, &user_id);
            let Some(xml) = new else {
                return Ok(RewriteResult::Unchanged);
            };
            let tmp =
                std::env::temp_dir().join(format!("cashpilot-task-{}.xml", std::process::id()));
            fs::write(&tmp, utf16le_with_bom(&xml)).map_err(|e| e.to_string())?;
            crate::task_read::forget();
            // Redefine task WITHOUT `/end` so any running instance survives.
            let mut cmd = std::process::Command::new("schtasks");
            cmd.args(["/create", "/tn", WINDOWS_TASK_NAME, "/xml"])
                .arg(&tmp)
                .arg("/f");
            let out = crate::helper::run_command_with_timeout(
                cmd,
                SUPERVISOR_COMMAND_TIMEOUT,
                "schtasks /create",
            );
            let _ = fs::remove_file(&tmp);
            let out = out?;
            if !out.status.success() {
                return Err(format!(
                    "schtasks /create failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(RewriteResult::Rewritten)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set for systemd user unit rewrite".to_owned())?;
            let unit = Path::new(&home)
                .join(".config")
                .join("systemd")
                .join("user")
                .join(LINUX_UNIT_NAME);
            // The reload state belongs to the per-user unit, not to one data folder:
            // two Desktop data folders share this unit, so the marker and its lock
            // sit next to the unit file.
            let reload_marker = unit.with_file_name(format!("{LINUX_UNIT_NAME}.reload-pending"));
            refuse_systemd_override(Path::new(&home))?;
            let rendered = render_linux_unit_preserving_env(&unit, exec_path, args)?;
            rewrite_systemd_unit_with_reload_marker(
                &unit,
                &reload_marker,
                &rendered,
                force_reload,
                || {
                    let mut cmd = std::process::Command::new("systemctl");
                    cmd.args(["--user", "daemon-reload"]);
                    // A timeout is an error like any failed reload: the reload marker
                    // stays, so the next attempt reloads again.
                    let out = crate::helper::run_command_with_timeout(
                        cmd,
                        SUPERVISOR_COMMAND_TIMEOUT,
                        "systemctl --user daemon-reload",
                    )?;
                    if !out.status.success() {
                        return Err(format!(
                            "systemctl --user daemon-reload failed: {}",
                            String::from_utf8_lossy(&out.stderr).trim()
                        ));
                    }
                    Ok(())
                },
            )
        }
    }
}

/// Can a file be made in `dir`? The file is removed at once.
pub fn try_new_file(dir: Option<&Path>) -> Result<(), String> {
    let dir = dir.ok_or("the folder of the registration is not known")?;
    let path = dir.join(format!(".cashpilot-probe-{}.tmp", std::process::id()));
    let tried = fs::create_dir_all(dir)
        .and_then(|()| write_private_atomic(&path, b"probe"))
        .and_then(|()| fs::remove_file(&path));
    if tried.is_err() {
        let _ = fs::remove_file(&path);
    }
    tried.map_err(|e| format!("cannot write in {}: {e}", dir.display()))
}

/// Can the service manager write this log? It is a file with one name, or there is none yet.
/// Nothing is written.
pub fn try_log_file(path: &Path) -> Result<(), String> {
    let failed = |why: String| format!("the log {} cannot be written: {why}", path.display());
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(failed(e.to_string())),
        Ok(found) if !found.is_file() => Err(failed("it is no file".to_owned())),
        Ok(_) if link_count(path).map_err(|e| failed(e.to_string()))? > 1 => {
            Err(failed("it has a second name (a hard link)".to_owned()))
        }
        Ok(_) => fs::OpenOptions::new()
            .append(true)
            .open(path)
            .map(drop)
            .map_err(|e| failed(e.to_string())),
    }
}

/// The macOS fence: unload a loaded job that starts another executable (`unload`), then
/// write this version's plist without loading it (`publish`). Until the end of the takeover loads it,
/// a login loads this version, whose daemon waits for `.takeover.lock`, and never the
/// old helper from the legacy plist. A failed unload writes nothing.
#[cfg(any(target_os = "macos", test))]
fn fence_then_publish(
    unload: impl FnOnce() -> Result<bool, String>,
    publish: impl FnOnce() -> Result<RewriteResult, String>,
) -> Result<RewriteResult, String> {
    unload()?;
    publish()
}

/// The helper's scheduled task, read once per [`crate::task_read::Step`].
#[cfg(target_os = "windows")]
fn query_windows_task_xml() -> Result<Option<String>, String> {
    crate::task_read::read(read_windows_task_xml)
}

/// How long the first and the second try of the scheduled task query may take. The second one has
/// as long as every other command, so a computer that is only slow still gets its answer.
#[cfg(target_os = "windows")]
const TASK_QUERY_TRIES: [Duration; 2] = [Duration::from_secs(20), SUPERVISOR_COMMAND_TIMEOUT];

/// A try of that query that takes longer than this says so.
#[cfg(target_os = "windows")]
const TASK_QUERY_SLOW: Duration = Duration::from_secs(5);

/// Run a query, and once more only when the first try did not end within its limit. A busy
/// computer can take that long to start the first one. Any other failure is the answer at once.
/// `log` gets a line about a try that did not end in time or took longer than `slow`.
#[cfg(any(target_os = "windows", test))]
fn try_again_after_a_timeout<T>(
    what: &str,
    limits: [Duration; 2],
    slow: Duration,
    mut log: impl FnMut(String),
    mut query: impl FnMut(&str, Duration) -> Result<T, String>,
) -> Result<T, String> {
    let mut timed = |number: u8, limit: Duration| {
        let began = std::time::Instant::now();
        let answer = query(what, limit);
        let took = began.elapsed();
        let too_long = crate::helper::command_timed_out(what, limit);
        let timed_out = matches!(&answer, Err(e) if *e == too_long);
        if timed_out || took > slow {
            log(format!("{what}: try {number} took {}ms", took.as_millis()));
        }
        (answer, timed_out)
    };
    let [first, second] = limits;
    match timed(1, first) {
        (_, true) => timed(2, second).0,
        (answer, false) => answer,
    }
}

#[cfg(target_os = "windows")]
fn read_windows_task_xml() -> Result<Option<String>, String> {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;

    let (folder, name) = match WINDOWS_TASK_NAME.rfind('\\') {
        Some(i) => (
            format!("\\{}", WINDOWS_TASK_NAME[..i].trim_matches('\\')),
            &WINDOWS_TASK_NAME[i + 1..],
        ),
        None => ("\\".to_owned(), WINDOWS_TASK_NAME),
    };
    let ps_lit = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let script = format!(
        "$ErrorActionPreference = 'Stop'\n\
         $ProgressPreference = 'SilentlyContinue'\n\
         {connect}\n\
         try {{ $task = $s.GetFolder({folder}).GetTask({name}) }} catch {{\n\
           for ($e = $_.Exception; $e; $e = $e.InnerException) {{\n\
             if ($e.HResult -eq -2147024894 -or $e.HResult -eq -2147024893) {{ exit 0 }}\n\
           }}\n\
           throw\n\
         }}\n\
         [Console]::Out.Write($task.Xml)\n\
         exit 0\n",
        connect = crate::helper::WINDOWS_TASK_CONNECT,
        folder = ps_lit(&folder),
        name = ps_lit(name),
    );
    let mut utf16_bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16_bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let encoded = STANDARD.encode(utf16_bytes);
    let out = try_again_after_a_timeout(
        "the PowerShell scheduled task query",
        TASK_QUERY_TRIES,
        TASK_QUERY_SLOW,
        |line| {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "{line}");
        },
        |what, limit| {
            let mut cmd = std::process::Command::new("powershell.exe");
            cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded]);
            crate::helper::run_command_with_timeout(cmd, limit, what)
        },
    )?;
    if !out.status.success() {
        return Err(format!(
            "PowerShell scheduled task query failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if text.is_empty() {
        Ok(None)
    } else {
        Ok(Some(text))
    }
}

/// Rewrite a systemd user unit file and track reload completion independently of
/// file equality via `reload_marker_path`. If a reload fails after writing a changed
/// unit, the marker stays on disk so the next retry runs `reload_fn` even when
/// `force_reload` is false and the unit file is already byte-equal. When both file
/// and manager are already in sync (no marker, unchanged file, `!force_reload`),
/// `reload_fn` is NOT called.
///
/// The read, unit write, reload and marker removal run under an exclusive lock on
/// `<reload_marker_path>.lock`. Without it, one caller's successful reload of an
/// older unit could delete the marker another caller wrote for a newer unit whose
/// reload then failed, and the retry would skip the reload.
pub fn rewrite_systemd_unit_with_reload_marker<F>(
    unit_path: &Path,
    reload_marker_path: &Path,
    rendered: &str,
    force_reload: bool,
    reload_fn: F,
) -> Result<RewriteResult, String>
where
    F: FnOnce() -> Result<(), String>,
{
    rewrite_systemd_unit_with_reload_marker_observed(
        unit_path,
        reload_marker_path,
        rendered,
        force_reload,
        reload_fn,
        &|| {},
    )
}

/// [`rewrite_systemd_unit_with_reload_marker`], with `on_contention` run when the
/// marker's lock is found held, before the rewrite waits for it.
#[doc(hidden)]
pub fn rewrite_systemd_unit_with_reload_marker_observed<F>(
    unit_path: &Path,
    reload_marker_path: &Path,
    rendered: &str,
    force_reload: bool,
    reload_fn: F,
    on_contention: &dyn Fn(),
) -> Result<RewriteResult, String>
where
    F: FnOnce() -> Result<(), String>,
{
    if let Some(parent) = unit_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if let Some(parent) = reload_marker_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut lock_name = reload_marker_path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    lock_name.push(".lock");
    let lock_path = reload_marker_path.with_file_name(lock_name);
    let lock_file = crate::crypto::open_regular_lock_file(&lock_path, true)
        .map_err(|e| format!("failed to open {}: {e}", lock_path.display()))?;
    crate::helper::lock_waiting(
        &lock_file,
        &lock_path,
        crate::helper::UNIT_LOCK_WAIT,
        on_contention,
    )?;
    let res = rewrite_systemd_unit_with_reload_marker_locked(
        unit_path,
        reload_marker_path,
        rendered,
        force_reload,
        reload_fn,
    );
    let _ = lock_file.unlock();
    res
}

fn rewrite_systemd_unit_with_reload_marker_locked<F>(
    unit_path: &Path,
    reload_marker_path: &Path,
    rendered: &str,
    force_reload: bool,
    reload_fn: F,
) -> Result<RewriteResult, String>
where
    F: FnOnce() -> Result<(), String>,
{
    let existing = match crate::crypto::read_regular_file_nonblocking(unit_path) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => {
            return Err(format!(
                "cannot read existing systemd unit {}: {e}",
                unit_path.display()
            ));
        }
    };
    let file_changed = existing.as_deref() != Some(rendered);
    let reload_pending = reload_marker_path.exists();
    if file_changed {
        // Persist the reload-pending marker BEFORE writing the unit so any crash
        // or reload failure forces a retry even when the unit file matches on disk.
        write_private_atomic(reload_marker_path, b"pending\n").map_err(|e| e.to_string())?;
        write_private_atomic(unit_path, rendered.as_bytes()).map_err(|e| e.to_string())?;
    }
    if file_changed || force_reload || reload_pending {
        reload_fn()?;
        if reload_marker_path.exists() {
            let _ = fs::remove_file(reload_marker_path);
        }
    }
    if file_changed {
        Ok(RewriteResult::Rewritten)
    } else {
        Ok(RewriteResult::Unchanged)
    }
}

#[cfg(target_os = "windows")]
fn query_windows_registered_exe() -> Result<Option<String>, String> {
    let Some(xml) = query_windows_task_xml()? else {
        return Ok(None);
    };
    windows_registered_exe_from_xml(&xml).map(Some)
}

/// Live OS process table backed by the shared `crate::process_probe` module
/// (Findings 1, 2, 4, 8).
///
/// One table serves one takeover, because all its searches share the time for second looks.
pub struct OsProcessTable {
    exe_hints: Mutex<BTreeMap<u32, String>>,
    second_looks: SecondLooks,
}

impl Default for OsProcessTable {
    fn default() -> Self {
        Self {
            exe_hints: Mutex::default(),
            second_looks: SecondLooks::one_second(),
        }
    }
}

impl OsProcessTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read our own real start time in Unix milliseconds. Fails closed (`Err`) on
    /// probe error — NEVER returns `0` (Finding 4).
    pub fn current_start_time_ms(&self) -> Result<i64, String> {
        process_probe::current_start_time_ms()
    }

    pub fn current_parent_pid() -> Option<u32> {
        process_probe::current_parent_pid()
    }

    fn probe_within(&self, pid: u32, looks: &SecondLooks) -> ProcProbe {
        let hint = self
            .exe_hints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&pid)
            .cloned();
        match process_probe::probe_pid_with_hint(pid as i32, hint, looks) {
            LiveProcessProbe::Alive(id) => ProcProbe::Alive(ProcIdentity {
                exe_path: id.exe_path,
                start_time_ms: id.create_time_ms,
                role: id.role,
                argv_known: id.argv_known,
                data_dir: id.data_dir,
                settings_dir_named: id.settings_dir_named,
                env_known: id.env_known,
                env_vars: id.env_vars,
            }),
            LiveProcessProbe::NotFound => ProcProbe::Gone,
            LiveProcessProbe::Unreadable {
                exe_hint,
                create_time_ms,
                reason,
            } => ProcProbe::Unreadable {
                exe_path: exe_hint,
                start_time_ms: create_time_ms,
                reason,
            },
        }
    }
}

/// How long an ended Windows process may take until it is really gone.
const WINDOWS_END_WAIT: Duration = Duration::from_secs(10);

impl ProcessTable for OsProcessTable {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        let listed = process_probe::list_candidate_pids()?;
        let mut hints = self.exe_hints.lock().unwrap_or_else(|e| e.into_inner());
        hints.clear();
        let mut pids = Vec::with_capacity(listed.len());
        for (pid, hint) in listed {
            if let Some(h) = hint {
                hints.insert(pid, h);
            }
            pids.push(pid);
        }
        Ok(pids)
    }

    fn probe(&self, pid: u32) -> ProcProbe {
        self.probe_within(pid, &self.second_looks)
    }

    fn probe_alone(&self, pid: u32) -> ProcProbe {
        self.probe_within(pid, &SecondLooks::one_second())
    }

    fn look(&self, pid: u32) -> ProcProbe {
        self.probe_within(pid, &SecondLooks::none())
    }

    fn is_of_another_account(&self, pid: u32) -> bool {
        process_probe::is_of_another_account(pid)
    }

    fn is_of_this_account(&self, pid: u32) -> bool {
        process_probe::is_of_this_account(pid)
    }

    fn start_mark(&self, pid: u32) -> Option<crate::uninstall::StartMark> {
        crate::uninstall::StartMark::of_process(i32::try_from(pid).ok()?)
    }

    fn folder_env(&self, pid: u32, start_time_ms: i64) -> Option<BTreeMap<String, String>> {
        process_probe::folder_env_of(pid, start_time_ms)
    }

    fn sign_in_of(&self, pid: u32, start_time_ms: i64) -> Option<u64> {
        process_probe::sign_in_of(pid, start_time_ms)
    }

    fn own_sign_in(&self) -> Option<u64> {
        process_probe::own_sign_in()
    }

    fn called_as(&self, pid: u32) -> Option<String> {
        process_probe::called_as(pid)
    }

    fn of_other_accounts(&self, wanted: &dyn Fn(&str) -> bool) -> Vec<(u32, String)> {
        process_probe::programs_of_other_accounts(wanted)
    }

    fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
        process_probe::signal_pid(pid, matches!(sig, StopSignal::Kill))
    }

    fn signal_verified(
        &self,
        pid: u32,
        expected: &ProcIdentity,
        sig: StopSignal,
    ) -> Result<(), String> {
        // Windows has the exit code of a process a moment before the process has ended, and until
        // then its files can be open. So the end is waited for here, on the process itself.
        if cfg!(windows) {
            return process_probe::stop_verified_pid(
                i32::try_from(pid).map_err(|_| format!("{pid} is no process ID"))?,
                &expected.exe_path,
                expected.start_time_ms,
                WINDOWS_END_WAIT,
            );
        }
        process_probe::signal_verified_pid(
            pid,
            &expected.exe_path,
            expected.start_time_ms,
            matches!(sig, StopSignal::Kill),
        )
    }
}

#[cfg(test)]
mod r18_macos_fence {
    use super::*;
    use std::cell::RefCell;

    /// CodeRabbit #1434 architecture finding (r18): the macOS fence writes this
    /// version's plist once the old job is unloaded, so a login between the migration
    /// and nothing loads the old helper from the legacy plist. A failed unload
    /// writes nothing.
    #[test]
    fn the_fence_writes_the_plist_after_the_unload() {
        let calls = RefCell::new(Vec::new());
        let out = fence_then_publish(
            || {
                calls.borrow_mut().push("unload");
                Ok(true)
            },
            || {
                calls.borrow_mut().push("publish");
                Ok(RewriteResult::Rewritten)
            },
        );
        assert_eq!(out, Ok(RewriteResult::Rewritten));
        assert_eq!(*calls.borrow(), ["unload", "publish"]);

        calls.borrow_mut().clear();
        let failed = fence_then_publish(
            || {
                calls.borrow_mut().push("unload");
                Err("launchctl bootout failed".to_owned())
            },
            || {
                calls.borrow_mut().push("publish");
                Ok(RewriteResult::Rewritten)
            },
        );
        assert!(failed.is_err());
        assert_eq!(
            *calls.borrow(),
            ["unload"],
            "a failed unload wrote the plist"
        );
    }
}

#[cfg(test)]
mod second_try {
    use super::*;
    use crate::helper::run_command_with_timeout;
    use std::process::Command;

    const LIMITS: [Duration; 2] = [Duration::from_millis(500), Duration::from_millis(900)];
    /// No try here takes this long.
    const NEVER: Duration = Duration::from_secs(3600);

    /// It runs for a minute when nobody ends it.
    fn hangs(what: &str, limit: Duration) -> Result<bool, String> {
        let mut command = Command::new(if cfg!(windows) { "ping" } else { "sleep" });
        command.args(if cfg!(windows) {
            &["-n", "60", "127.0.0.1"][..]
        } else {
            &["60"]
        });
        run_command_with_timeout(command, limit, what).map(|out| out.status.success())
    }

    struct Asked {
        answer: Result<bool, String>,
        /// The limit of each try.
        limits: Vec<Duration>,
        /// The start of each line, without the time.
        lines: Vec<String>,
    }

    fn ask(
        slow: Duration,
        answers: impl Fn(usize, &str, Duration) -> Result<bool, String>,
    ) -> Asked {
        let (mut limits, mut lines) = (Vec::new(), Vec::new());
        let answer = try_again_after_a_timeout(
            "the query",
            LIMITS,
            slow,
            |line| {
                let (start, time) = line.split_once(" took ").unwrap();
                assert!(time.strip_suffix("ms").unwrap().parse::<u64>().is_ok());
                lines.push(start.to_owned());
            },
            |what, limit| {
                limits.push(limit);
                answers(limits.len(), what, limit)
            },
        );
        Asked {
            answer,
            limits,
            lines,
        }
    }

    #[test]
    fn the_second_try_has_longer_and_can_answer_after_the_first_one_hangs() {
        let asked = ask(NEVER, |number, what, limit| match number {
            1 => hangs(what, limit),
            _ => Ok(true),
        });
        assert_eq!(asked.answer, Ok(true));
        assert_eq!(asked.limits, LIMITS);
        assert_eq!(asked.lines, ["the query: try 1"]);
    }

    #[test]
    fn two_tries_that_hang_are_a_timeout() {
        let asked = ask(NEVER, |_, what, limit| hangs(what, limit));
        let refused = "the query timed out after 900ms".to_owned();
        assert_eq!(asked.answer, Err(refused));
        assert_eq!(asked.limits, LIMITS);
        assert_eq!(asked.lines, ["the query: try 1", "the query: try 2"]);
    }

    #[test]
    fn an_answer_or_another_failure_gets_no_second_try_and_no_line() {
        let once = |answer: &dyn Fn(&str, Duration) -> Result<bool, String>| {
            let asked = ask(NEVER, |_, what, limit| answer(what, limit));
            assert_eq!(asked.limits, LIMITS[..1]);
            assert!(asked.lines.is_empty(), "{:?}", asked.lines);
            asked.answer
        };
        assert_eq!(once(&|_, _| Ok(true)), Ok(true));
        let missing = once(&|what, limit| {
            run_command_with_timeout(Command::new("cashpilot-no-such-program"), limit, what)
                .map(|out| out.status.success())
        });
        assert!(
            missing
                .unwrap_err()
                .starts_with("failed to run the query: ")
        );
        // The output of a program that has ended is another failure, though it names a limit too.
        let open = Err("the query exited but its output was not closed within 500ms".to_owned());
        assert_eq!(once(&|_, _| open.clone()), open);
        // This is not the limit of the first try.
        let other = Err("the query timed out after 900ms".to_owned());
        assert_eq!(once(&|_, _| other.clone()), other);
    }

    #[test]
    fn a_slow_answer_gets_a_line_and_no_second_try() {
        let asked = ask(Duration::from_millis(10), |_, _, _| {
            std::thread::sleep(Duration::from_millis(50));
            Ok(true)
        });
        assert_eq!(asked.answer, Ok(true));
        assert_eq!(asked.limits, LIMITS[..1]);
        assert_eq!(asked.lines, ["the query: try 1"]);
    }
}

#[cfg(test)]
mod r17_record_deadline {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::time::Instant;

    /// CodeRabbit #1434 takeover.rs:566 (r17), test reworked in r18 (takeover.rs:5523):
    /// a `3x-processes.lock` released once the deadline has passed is not taken. The
    /// clock is a test clock that only the sleeps move. The holder is released inside
    /// the sleep that brings the clock to the deadline, and the test checks that the
    /// release happened, so the result is not a lock that was never released.
    #[test]
    fn a_lock_released_after_the_deadline_is_not_taken() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join(PROCESSES_3X_LOCK);
        let holder = crate::crypto::open_regular_lock_file(&path, true).unwrap();
        holder.lock().unwrap();
        let waiter = crate::crypto::open_regular_lock_file(&path, true).unwrap();
        let wait = Duration::from_millis(60);
        let base = Instant::now();
        let clock = Cell::new(base);
        let held = RefCell::new(Some(holder));
        let now = || clock.get();
        let sleep = |d: Duration| {
            clock.set(clock.get() + d);
            if clock.get() >= base + wait
                && let Some(h) = held.borrow_mut().take()
            {
                h.unlock().unwrap();
            }
        };
        assert!(
            !try_lock_until(&waiter, wait, &now, &sleep).unwrap(),
            "a lock released at the deadline was taken"
        );
        assert!(
            held.borrow().is_none(),
            "the holder was never released, so the test proves nothing"
        );

        // Released before the deadline, the lock is taken. (The waiter never held it:
        // Windows refuses to unlock a range that is not locked.)
        let holder = crate::crypto::open_regular_lock_file(&path, true).unwrap();
        holder.lock().unwrap();
        let held = RefCell::new(Some(holder));
        let release_at_once = |d: Duration| {
            if let Some(h) = held.borrow_mut().take() {
                h.unlock().unwrap();
            }
            std::thread::sleep(d.min(Duration::from_millis(1)));
        };
        assert!(
            try_lock_until(
                &waiter,
                Duration::from_secs(10),
                &Instant::now,
                &release_at_once
            )
            .unwrap()
        );
    }

    /// CodeRabbit #1434 takeover.rs:589 (r18): the holder releases the lock between the
    /// deadline check after a sleep and the next attempt, and that attempt lands after
    /// the deadline. Each clock read moves the test clock by 1 ms, so the check reads
    /// just before the deadline and the read after the attempt reads the deadline. The
    /// lock taken late is released again, and the call reports the deadline passed.
    #[test]
    fn a_lock_taken_after_the_deadline_is_released_again() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join(PROCESSES_3X_LOCK);
        let holder = crate::crypto::open_regular_lock_file(&path, true).unwrap();
        holder.lock().unwrap();
        let waiter = crate::crypto::open_regular_lock_file(&path, true).unwrap();
        let tick = Duration::from_millis(1);
        let wait = Duration::from_millis(9);
        let base = Instant::now();
        let clock = Cell::new(base);
        let held = RefCell::new(Some(holder));
        let now = || {
            let t = clock.get();
            clock.set(t + tick);
            t
        };
        // The next read is the check after this sleep: release when it is the last
        // reading before the deadline.
        let sleep = |_: Duration| {
            if clock.get() + tick == base + wait
                && let Some(h) = held.borrow_mut().take()
            {
                h.unlock().unwrap();
            }
        };
        assert!(
            !try_lock_until(&waiter, wait, &now, &sleep).unwrap(),
            "a lock taken after the deadline was kept"
        );
        assert!(held.borrow().is_none(), "the holder was never released");
        // The late attempt gave the lock back.
        let probe = crate::crypto::open_regular_lock_file(&path, true).unwrap();
        assert!(probe.try_lock().is_ok(), "the late lock was not released");
        probe.unlock().unwrap();
    }
}

#[cfg(test)]
mod folder_tests {
    use super::*;

    fn is(volume: u64, index: u64, long: Option<u8>) -> FolderSeen {
        FolderSeen::Is(FolderId {
            volume,
            index,
            long: long.map(|id| (volume, [id; 16])),
            _open: None,
        })
    }

    /// Letters never decide while a folder is there, and what is not known is never a yes or a no.
    #[test]
    fn a_windows_folder_is_told_by_what_stands_there() {
        use FolderSeen::{Missing, Unknown};
        let (large, small) = (Path::new(r"C:\Data\Pilot"), Path::new(r"C:\Data\pilot"));
        let elsewhere = Path::new(r"D:\Data\Pilot");
        let compare = |a: (&Path, FolderSeen), b: (&Path, FolderSeen)| {
            let mut found = compare_windows_folders(a, b);
            if let FolderComparison::Indeterminate(why) = &mut found {
                assert!(why.contains("Pilot"), "{why}");
                why.clear();
            }
            found
        };
        let unknown = || FolderComparison::Indeterminate(String::new());
        let (same, different) = (FolderComparison::Same, FolderComparison::Different);
        let failed = || Unknown("no answer".to_owned());

        // Two folders beside each other, and one folder with two spellings.
        assert_eq!(
            compare((large, is(1, 7, None)), (small, is(1, 8, None))),
            different
        );
        assert_eq!(
            compare((large, is(1, 7, None)), (small, is(1, 7, None))),
            same
        );
        // The long number decides where both have one.
        assert_eq!(
            compare((large, is(1, 7, Some(1))), (small, is(1, 7, Some(2)))),
            different
        );
        assert_eq!(
            compare((large, is(1, 7, None)), (elsewhere, is(2, 7, None))),
            different
        );
        // Only one has a long number, as our folder has and one on a USB stick may not: another
        // short number is another folder, the same one is no proof.
        for (a, b) in [(Some(1), None), (None, Some(1))] {
            let usb_stick = (elsewhere, is(2, 7, b));
            assert_eq!(compare((large, is(1, 7, a)), usb_stick), different);
            assert_eq!(
                compare((large, is(1, 7, a)), (small, is(1, 7, b))),
                unknown()
            );
        }
        // The same number at two places: one folder, or the copy of a volume.
        assert_eq!(
            compare((large, is(1, 7, Some(1))), (elsewhere, is(1, 7, Some(1)))),
            unknown()
        );
        assert_eq!(compare((large, failed()), (elsewhere, Missing)), unknown());
        assert_eq!(compare((large, Missing), (elsewhere, failed())), unknown());
        for (a, b) in [
            (failed(), is(1, 7, None)),
            (is(1, 7, None), failed()),
            (failed(), failed()),
        ] {
            assert_eq!(compare((large, a), (small, b)), unknown());
        }
        assert_eq!(
            compare((large, failed()), (elsewhere, is(1, 7, None))),
            unknown()
        );
        // One of the two is not there.
        assert_eq!(
            compare((large, is(1, 7, None)), (small, Missing)),
            unknown()
        );
        assert_eq!(
            compare((large, Missing), (small, is(1, 7, None))),
            unknown()
        );
        assert_eq!(
            compare((large, is(1, 7, None)), (elsewhere, Missing)),
            different
        );
        assert_eq!(compare((large, Missing), (small, Missing)), same);
        assert_eq!(compare((large, Missing), (elsewhere, Missing)), different);
    }

    /// The same on the disk of this computer, whether it tells large and small letters apart or not.
    #[test]
    fn two_spellings_are_one_folder_only_where_the_disk_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let (large, small) = (tmp.path().join("Pilot"), tmp.path().join("pilot"));
        fs::create_dir(&large).unwrap();
        let expected = match fs::create_dir(&small) {
            Ok(()) => FolderComparison::Different,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => FolderComparison::Same,
            Err(e) => panic!("{e}"),
        };
        assert_eq!(compare_folders(&large, &small, TargetOs::Windows), expected);
        assert_eq!(
            compare_folders(&large, &large, TargetOs::Windows),
            FolderComparison::Same
        );
        assert_eq!(
            compare_folders(&large, tmp.path(), TargetOs::Windows),
            FolderComparison::Different
        );
    }
}
