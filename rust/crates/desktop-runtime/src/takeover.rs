//! Desktop 3.0 takeover engine (`C1B-SPEC.md`).
//!
//! One entry point `takeover::run(ctx) -> TakeoverOutcome` shared by `--daemon`
//! and the GUI window (after single-instance check), under `<appDir>/.takeover.lock`,
//! with `<appDir>/data/takeover.json` and `<appDir>/.takeover.run/3x-processes.json`.
//!
//! Never calls `launchctl bootout`, `systemctl stop`, or `schtasks /end`.

use crate::client_id::{ClientIdentity, device_hostname};
use crate::config::{carry_over_env_into_config, detect_desktop_1x, load_config, save_config};
use crate::crypto::{load_native_registry_or_empty, write_private_atomic};
#[cfg(target_os = "macos")]
use crate::helper::{DEFAULT_LABEL, render_launch_agent_plist_preserving_env};
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use crate::helper::{HELPER_DESCRIPTION, LINUX_UNIT_NAME, render_systemd_user_unit};
#[cfg(target_os = "windows")]
use crate::helper::{
    HELPER_DESCRIPTION, WINDOWS_TASK_NAME, render_windows_task_xml, utf16le_with_bom,
};
use crate::helper::{HELPER_RECORD_FILE, helper_args, read_helper_record};
use crate::keychain::{KeychainBackend, MasterKeyError, has_any_ciphertext, resolve_master_key};
use crate::paths::TargetOs;
use crate::upgrade::{BackupState, inspect_pre_300_backup};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const TAKEOVER_LOCK_FILE: &str = ".takeover.lock";
pub const TAKEOVER_STATE_REL: &str = "data/takeover.json";
pub const TAKEOVER_RUN_DIR: &str = ".takeover.run";
pub const PROCESSES_3X_FILE: &str = "3x-processes.json";
const PROCESSES_3X_LOCK: &str = "3x-processes.lock";
pub const DEFAULT_LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(120);
pub const DEFAULT_HELPER_STOP_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerRole {
    Daemon,
    Window,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TakeoverState {
    Pending,
    Done,
    Refused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RegistrationStatus {
    Unchanged,
    Rewritten,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeoverRecord {
    pub state: TakeoverState,
    pub reason: String,
    pub detail: String,
    pub at: String,
    pub registration: RegistrationStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeoverOutcome {
    pub state: TakeoverState,
    pub reason: String,
    pub detail: String,
    pub registration: RegistrationStatus,
    pub migrated: bool,
    pub stopped_pids: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordedProcess {
    pid: u32,
    start_time_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordedProcessList {
    #[serde(default)]
    entries: Vec<RecordedProcess>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcIdentity {
    pub exe_path: String,
    pub start_time_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcProbe {
    Alive(ProcIdentity),
    Unreadable {
        exe_path: Option<String>,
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
    fn probe(&self, pid: u32) -> ProcProbe;
    fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewriteResult {
    Rewritten,
    Unchanged,
}

pub trait HelperRegistrar: Send + Sync {
    fn registered_exe(&self) -> Result<Option<String>, String>;
    fn rewrite_in_place(&self, exec_path: &str, args: &[String]) -> Result<RewriteResult, String>;
}

pub trait Clock: Send + Sync {
    fn now_rfc3339(&self) -> String;
    fn now_ms(&self) -> u64;
    fn sleep(&self, dur: Duration);
}

#[cfg(any(test, feature = "fault-injection"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TakeoverFault {
    #[default]
    None,
    /// Fault inside Step 7 (Migrate) after migration writes complete, before Step 8 (T8).
    AfterMigrate,
    /// Fault inside Step 8 (Registration rewrite) after rewrite completes, before Step 9 (T9).
    AfterRegistrationRewrite,
    /// Simulate insufficient free disk space during Step 4 preflight.
    InsufficientDiskSpace,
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
    pub const fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }
}

/// Parse Windows Task Scheduler numeric `State` from PowerShell output (T13).
/// Matches Go `internal/bgservice/taskcommand.go:47-49`: strips UTF-8 BOM and
/// whitespace, and parses ONLY the numeric code (`0..=4`), never English text.
pub fn parse_windows_task_state(out: &str) -> WindowsTaskState {
    let trimmed = out.trim_start_matches('\u{feff}').trim();
    match trimmed {
        "0" => WindowsTaskState::Unknown,
        "1" => WindowsTaskState::Disabled,
        "2" => WindowsTaskState::Queued,
        "3" => WindowsTaskState::Ready,
        "4" => WindowsTaskState::Running,
        _ => WindowsTaskState::Unknown,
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
    #[cfg(any(test, feature = "fault-injection"))]
    pub fault: TakeoverFault,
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
            #[cfg(any(test, feature = "fault-injection"))]
            fault: TakeoverFault::None,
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

    #[cfg(any(test, feature = "fault-injection"))]
    pub fn with_fault(mut self, fault: TakeoverFault) -> Self {
        self.fault = fault;
        self
    }
}

pub fn read_takeover_record(app_dir: &Path) -> Option<TakeoverRecord> {
    let raw = fs::read_to_string(app_dir.join(TAKEOVER_STATE_REL)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_takeover_record(app_dir: &Path, rec: &TakeoverRecord) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(rec)
        .map_err(|e| format!("failed to serialize takeover.json: {e}"))?;
    write_private_atomic(&app_dir.join(TAKEOVER_STATE_REL), &bytes)
        .map_err(|e| format!("failed to write takeover.json: {e}"))
}

/// Step 0: Append `(ctx.own_pid, ctx.own_start_time_ms)` to
/// `<appDir>/.takeover.run/3x-processes.json` atomically, pruning dead or
/// start-time-mismatched entries. Called automatically at the start of `run(ctx)`.
pub fn record_self_process(ctx: &TakeoverContext<'_>) -> Result<(), String> {
    let run_dir = ctx.app_dir.join(TAKEOVER_RUN_DIR);
    fs::create_dir_all(&run_dir)
        .map_err(|e| format!("failed to create {}: {e}", run_dir.display()))?;

    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(run_dir.join(PROCESSES_3X_LOCK))
        .map_err(|e| format!("failed to open 3x-processes lock: {e}"))?;
    lock_file
        .lock()
        .map_err(|e| format!("failed to lock 3x-processes: {e}"))?;

    let list_path = run_dir.join(PROCESSES_3X_FILE);
    let existing: RecordedProcessList = fs::read_to_string(&list_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    // Prune entries whose PID is no longer alive with the recorded start time.
    let mut entries: Vec<RecordedProcess> = existing
        .entries
        .into_iter()
        .filter(|e| {
            if e.pid == ctx.own_pid {
                return false;
            }
            matches!(
                ctx.processes.probe(e.pid),
                ProcProbe::Alive(id) if id.start_time_ms == e.start_time_ms
            )
        })
        .collect();

    entries.push(RecordedProcess {
        pid: ctx.own_pid,
        start_time_ms: ctx.own_start_time_ms,
    });

    let bytes = serde_json::to_vec_pretty(&RecordedProcessList { entries })
        .map_err(|e| format!("failed to serialize 3x-processes.json: {e}"))?;
    let write_res = write_private_atomic(&list_path, &bytes)
        .map_err(|e| format!("failed to write 3x-processes.json: {e}"));
    let _ = lock_file.unlock();
    write_res
}

fn read_recorded_3x(app_dir: &Path) -> Vec<RecordedProcess> {
    let list_path = app_dir.join(TAKEOVER_RUN_DIR).join(PROCESSES_3X_FILE);
    fs::read_to_string(&list_path)
        .ok()
        .and_then(|s| serde_json::from_str::<RecordedProcessList>(&s).ok())
        .map(|l| l.entries)
        .unwrap_or_default()
}

fn is_recorded_3x(recorded: &[RecordedProcess], pid: u32, start_time_ms: i64) -> bool {
    recorded
        .iter()
        .any(|r| r.pid == pid && r.start_time_ms == start_time_ms)
}

/// Go's `samePath`: lexically cleaned, case-insensitive on Windows.
pub fn same_path(a: &str, b: &str, os: TargetOs) -> bool {
    let ca = clean_path(a);
    let cb = clean_path(b);
    if os == TargetOs::Windows {
        ca.eq_ignore_ascii_case(&cb)
    } else {
        ca == cb
    }
}

fn clean_path(raw: &str) -> String {
    let is_win = raw.contains('\\')
        || (raw.len() >= 2 && raw.as_bytes()[0].is_ascii_alphabetic() && raw.as_bytes()[1] == b':');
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
    for seg in rest.split(['/', '\\']) {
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

fn matches_any_target(exe: &str, targets: &[String], os: TargetOs) -> bool {
    targets.iter().any(|t| same_path(exe, t, os))
}

fn has_legacy_install(app_dir: &Path) -> bool {
    app_dir.join("data").join(DATABASE_NAME).exists()
        || app_dir.join(HELPER_RECORD_FILE).exists()
        || app_dir.join("config.json").exists()
        || app_dir.join("desktop.db").exists()
        || app_dir.join("data").join("desktop.db").exists()
}

fn verify_registration_when_done(
    ctx: &TakeoverContext<'_>,
    prev: &TakeoverRecord,
) -> Result<TakeoverOutcome, String> {
    // Step 1 -> Step 9: Never stop anything, never migrate.
    // Only rewrite if a registration exists and differs from expected 3.0 args.
    let reg_status = if prev.registration == RegistrationStatus::Unchanged
        && ctx.registrar.registered_exe()?.is_none()
    {
        RegistrationStatus::Unchanged
    } else {
        let args = helper_args(ctx.custom_data_dir);
        match ctx.registrar.rewrite_in_place(ctx.own_exe, &args)? {
            RewriteResult::Rewritten => RegistrationStatus::Rewritten,
            RewriteResult::Unchanged => RegistrationStatus::Unchanged,
        }
    };

    Ok(TakeoverOutcome {
        state: TakeoverState::Done,
        reason: prev.reason.clone(),
        detail: prev.detail.clone(),
        registration: reg_status,
        migrated: false,
        stopped_pids: Vec::new(),
    })
}

fn refuse(
    ctx: &TakeoverContext<'_>,
    reason: &str,
    detail: String,
    stopped_pids: Vec<u32>,
) -> Result<TakeoverOutcome, String> {
    let rec = TakeoverRecord {
        state: TakeoverState::Refused,
        reason: reason.to_owned(),
        detail: detail.clone(),
        at: ctx.clock.now_rfc3339(),
        registration: RegistrationStatus::Unchanged,
    };
    write_takeover_record(ctx.app_dir, &rec)?;
    Ok(TakeoverOutcome {
        state: TakeoverState::Refused,
        reason: reason.to_owned(),
        detail,
        registration: RegistrationStatus::Unchanged,
        migrated: false,
        stopped_pids,
    })
}

/// Execute the unified Desktop 3.0 takeover (`C1B-SPEC.md` steps 0–9).
pub fn run(ctx: &TakeoverContext<'_>) -> Result<TakeoverOutcome, String> {
    // Step 0: Self-record BEFORE step 1 so concurrent 3.0 processes never stop each other.
    record_self_process(ctx)?;

    // Step 1: Read existing takeover state.
    if let Some(rec) = read_takeover_record(ctx.app_dir)
        && rec.state == TakeoverState::Done
    {
        return verify_registration_when_done(ctx, &rec);
    }

    // Step 2: Detect legacy (2.x or 1.x) install.
    if !has_legacy_install(ctx.app_dir) {
        let rec = TakeoverRecord {
            state: TakeoverState::Done,
            reason: "fresh_install".to_owned(),
            detail: String::new(),
            at: ctx.clock.now_rfc3339(),
            registration: RegistrationStatus::Unchanged,
        };
        write_takeover_record(ctx.app_dir, &rec)?;
        return Ok(TakeoverOutcome {
            state: TakeoverState::Done,
            reason: rec.reason,
            detail: rec.detail,
            registration: RegistrationStatus::Unchanged,
            migrated: false,
            stopped_pids: Vec::new(),
        });
    }

    // Step 3: Exclusive non-blocking OS file lock on `<appDir>/.takeover.lock`.
    fs::create_dir_all(ctx.app_dir)
        .map_err(|e| format!("failed to create {}: {e}", ctx.app_dir.display()))?;
    let lock_path = ctx.app_dir.join(TAKEOVER_LOCK_FILE);
    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("failed to open {TAKEOVER_LOCK_FILE}: {e}"))?;

    match lock_file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return wait_for_lock_holder(ctx, &lock_file);
        }
        Err(TryLockError::Error(e)) => {
            return Err(format!("failed to acquire {TAKEOVER_LOCK_FILE}: {e}"));
        }
    }

    let result = run_locked(ctx);
    let _ = lock_file.unlock();
    result
}

fn wait_for_lock_holder(
    ctx: &TakeoverContext<'_>,
    lock_file: &fs::File,
) -> Result<TakeoverOutcome, String> {
    let start_ms = ctx.clock.now_ms();
    let timeout_ms = ctx.lock_wait_timeout.as_millis() as u64;

    loop {
        if let Some(rec) = read_takeover_record(ctx.app_dir) {
            match rec.state {
                TakeoverState::Done => {
                    return match ctx.role {
                        CallerRole::Daemon => verify_registration_when_done(ctx, &rec),
                        CallerRole::Window => Ok(TakeoverOutcome {
                            state: TakeoverState::Done,
                            reason: rec.reason,
                            detail: rec.detail,
                            registration: rec.registration,
                            migrated: false,
                            stopped_pids: Vec::new(),
                        }),
                    };
                }
                TakeoverState::Refused => {
                    return Ok(TakeoverOutcome {
                        state: TakeoverState::Refused,
                        reason: rec.reason,
                        detail: rec.detail,
                        registration: rec.registration,
                        migrated: false,
                        stopped_pids: Vec::new(),
                    });
                }
                TakeoverState::Pending => {}
            }
        }

        // If the previous holder crashed and dropped the lock without writing a final state,
        // take over cleanly rather than waiting forever.
        if lock_file.try_lock().is_ok() {
            let res = run_locked(ctx);
            let _ = lock_file.unlock();
            return res;
        }

        let elapsed = ctx.clock.now_ms().saturating_sub(start_ms);
        if ctx.role == CallerRole::Window && elapsed >= timeout_ms {
            return Ok(TakeoverOutcome {
                state: TakeoverState::Refused,
                reason: "lock_timeout".to_owned(),
                detail: "timed out waiting for another CashPilot process to finish takeover"
                    .to_owned(),
                registration: RegistrationStatus::Unchanged,
                migrated: false,
                stopped_pids: Vec::new(),
            });
        }
        ctx.clock.sleep(ctx.poll_interval);
    }
}

fn run_locked(ctx: &TakeoverContext<'_>) -> Result<TakeoverOutcome, String> {
    // Re-check state now that we hold the lock (in case the previous holder just finished).
    if let Some(rec) = read_takeover_record(ctx.app_dir)
        && rec.state == TakeoverState::Done
    {
        return verify_registration_when_done(ctx, &rec);
    }

    // Step 4: Preflight. Nothing is written here except `data/takeover.json` on refusal.
    if let Some(refusal) = step_preflight(ctx)? {
        return Ok(refusal);
    }

    // Step 5: Backup verification (c1b checks only; never overwrites a manifest).
    match inspect_pre_300_backup(ctx.app_dir) {
        BackupState::Complete => {}
        BackupState::Absent | BackupState::IncompleteNoManifest => {
            return refuse(
                ctx,
                "backup_missing",
                "complete backups/pre-3.0.0/ with manifest.json is required before takeover"
                    .to_owned(),
                Vec::new(),
            );
        }
        BackupState::CorruptManifest(msg) => {
            return refuse(ctx, "corrupt_backup", msg, Vec::new());
        }
    }

    // Step 6: Stop old helper process(es) — and ONLY unrecorded same-path processes.
    // Never calls launchctl bootout, systemctl stop, or schtasks /end.
    let stopped_pids = match step_stop_old_helpers(ctx) {
        Ok(pids) => pids,
        Err((reason, detail, pids)) => return refuse(ctx, &reason, detail, pids),
    };

    // Mark takeover pending right before Step 7 so a crash in Step 7 or Step 8 is visible on disk.
    write_takeover_record(
        ctx.app_dir,
        &TakeoverRecord {
            state: TakeoverState::Pending,
            reason: "migrating".to_owned(),
            detail: String::new(),
            at: ctx.clock.now_rfc3339(),
            registration: RegistrationStatus::Unchanged,
        },
    )?;

    // Step 7: Migrate under lock (idempotent).
    if let Err(err) = step_migrate(ctx) {
        #[cfg(any(test, feature = "fault-injection"))]
        if ctx.fault == TakeoverFault::AfterMigrate {
            return Err(err);
        }
        return refuse(ctx, "migration_failed", err, stopped_pids);
    }

    // Step 8: Rewrite registration on disk without stopping/restarting the job.
    let registration = match step_rewrite_registration(ctx) {
        Ok(status) => status,
        Err(err) => {
            #[cfg(any(test, feature = "fault-injection"))]
            if ctx.fault == TakeoverFault::AfterRegistrationRewrite {
                return Err(err);
            }
            return refuse(ctx, "registration_failed", err, stopped_pids);
        }
    };

    // Step 9: Done.
    let done_rec = TakeoverRecord {
        state: TakeoverState::Done,
        reason: "ok".to_owned(),
        detail: String::new(),
        at: ctx.clock.now_rfc3339(),
        registration,
    };
    write_takeover_record(ctx.app_dir, &done_rec)?;

    Ok(TakeoverOutcome {
        state: TakeoverState::Done,
        reason: done_rec.reason,
        detail: done_rec.detail,
        registration,
        migrated: true,
        stopped_pids,
    })
}

fn step_preflight(ctx: &TakeoverContext<'_>) -> Result<Option<TakeoverOutcome>, String> {
    // 4a. Refuse Desktop 1.x (D5).
    if ctx.app_dir.join("desktop.db").exists()
        || ctx.app_dir.join("data").join("desktop.db").exists()
    {
        return Ok(Some(refuse(
            ctx,
            "desktop_1x",
            "Desktop 1.x database (desktop.db) is unsupported; upgrade through Desktop 2.3 first"
                .to_owned(),
            Vec::new(),
        )?));
    }

    // 4b. Parse 2.x config.json and check 1.x markers.
    match load_config(ctx.app_dir) {
        Err(err) => {
            return Ok(Some(refuse(ctx, "invalid_config", err, Vec::new())?));
        }
        Ok((cfg, exists)) => {
            if exists && let Some(reason) = detect_desktop_1x(ctx.app_dir, &cfg) {
                return Ok(Some(refuse(ctx, "desktop_1x", reason, Vec::new())?));
            }
        }
    }

    // 4c. Free disk space check.
    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::InsufficientDiskSpace {
        return Ok(Some(refuse(
            ctx,
            "insufficient_disk_space",
            "insufficient free disk space for Desktop takeover".to_owned(),
            Vec::new(),
        )?));
    }

    // 4d. No-mint rule: ciphertext present and key unreadable -> refuse without minting.
    let db_path = ctx.app_dir.join("data").join(DATABASE_NAME);
    let has_ciphertext = if db_path.exists() {
        let wal_exists = ctx
            .app_dir
            .join("data")
            .join(format!("{DATABASE_NAME}-wal"))
            .exists();
        let conn_res = if wal_exists {
            Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        } else {
            let uri = format!(
                "file:{}?mode=ro&immutable=1",
                db_path
                    .to_string_lossy()
                    .replace('?', "%3f")
                    .replace('#', "%23")
            );
            Connection::open_with_flags(
                &uri,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
            )
        };
        let conn = match conn_res {
            Ok(c) => c,
            Err(e) => {
                return Ok(Some(refuse(
                    ctx,
                    "database_unreadable",
                    format!("cannot open {}: {e}", db_path.display()),
                    Vec::new(),
                )?));
            }
        };
        match has_any_ciphertext(Some(&conn), ctx.app_dir) {
            Ok(v) => v,
            Err(e) => {
                return Ok(Some(refuse(ctx, "database_query_failed", e, Vec::new())?));
            }
        }
    } else {
        has_any_ciphertext(None, ctx.app_dir).unwrap_or(false)
    };

    if has_ciphertext {
        if let Err(err) = resolve_master_key(ctx.keychain, ctx.app_dir, true, false) {
            return Ok(Some(refuse(
                ctx,
                "key_unreadable",
                err.to_string(),
                Vec::new(),
            )?));
        }
    } else if db_path.exists()
        && let Err(MasterKeyError::KeychainLocked(msg)) =
            resolve_master_key(ctx.keychain, ctx.app_dir, false, false)
    {
        return Ok(Some(refuse(ctx, "key_unreadable", msg, Vec::new())?));
    }

    Ok(None)
}

fn collect_target_exes(ctx: &TakeoverContext<'_>) -> Result<Vec<String>, String> {
    let mut targets = Vec::new();
    if !ctx.own_exe.trim().is_empty() {
        targets.push(ctx.own_exe.to_owned());
    }
    if let Some(reg_exe) = ctx.registrar.registered_exe()?
        && !reg_exe.trim().is_empty()
        && !matches_any_target(&reg_exe, &targets, ctx.os)
    {
        targets.push(reg_exe);
    }
    if let Some(rec) = read_helper_record(ctx.app_dir)
        && !rec.exe.trim().is_empty()
        && !matches_any_target(&rec.exe, &targets, ctx.os)
    {
        targets.push(rec.exe);
    }
    Ok(targets)
}

fn step_stop_old_helpers(
    ctx: &TakeoverContext<'_>,
) -> Result<Vec<u32>, (String, String, Vec<u32>)> {
    let targets =
        collect_target_exes(ctx).map_err(|e| ("old_helper_alive".to_owned(), e, Vec::new()))?;
    let recorded = read_recorded_3x(ctx.app_dir);

    let pids = ctx
        .processes
        .list_pids()
        .map_err(|e| ("old_helper_alive".to_owned(), e, Vec::new()))?;

    let mut stopped_pids = Vec::new();

    for pid in pids {
        if pid == ctx.own_pid || ctx.parent_pid == Some(pid) {
            continue;
        }
        let ProcProbe::Alive(id) = ctx.processes.probe(pid) else {
            continue;
        };
        if !matches_any_target(&id.exe_path, &targets, ctx.os) {
            continue;
        }
        if is_recorded_3x(&recorded, pid, id.start_time_ms) {
            continue;
        }

        // Re-read exe path, start time, and 3x-processes.json immediately before signalling.
        let ProcProbe::Alive(verified) = ctx.processes.probe(pid) else {
            continue;
        };
        if !same_path(&verified.exe_path, &id.exe_path, ctx.os)
            || verified.start_time_ms != id.start_time_ms
        {
            continue;
        }
        let recorded_now = read_recorded_3x(ctx.app_dir);
        if is_recorded_3x(&recorded_now, pid, verified.start_time_ms) {
            continue;
        }

        let _ = ctx.processes.signal(pid, StopSignal::Term);
        stopped_pids.push(pid);

        // Wait up to `stop_timeout` (10s) for exit.
        let start_ms = ctx.clock.now_ms();
        let timeout_ms = ctx.stop_timeout.as_millis() as u64;
        let mut exited = false;
        loop {
            match ctx.processes.probe(pid) {
                ProcProbe::Gone => {
                    exited = true;
                    break;
                }
                ProcProbe::Alive(cur)
                    if !same_path(&cur.exe_path, &id.exe_path, ctx.os)
                        || cur.start_time_ms != id.start_time_ms =>
                {
                    exited = true;
                    break;
                }
                _ => {}
            }
            if ctx.clock.now_ms().saturating_sub(start_ms) >= timeout_ms {
                break;
            }
            ctx.clock.sleep(ctx.poll_interval);
        }

        if !exited {
            // Re-verify identity before SIGKILL / TerminateProcess.
            if let ProcProbe::Alive(cur) = ctx.processes.probe(pid)
                && same_path(&cur.exe_path, &id.exe_path, ctx.os)
                && cur.start_time_ms == id.start_time_ms
            {
                let _ = ctx.processes.signal(pid, StopSignal::Kill);
                ctx.clock.sleep(ctx.poll_interval);
            }
        }
    }

    // Refuse when in doubt (T15): re-scan after stop.
    // If ANY unrecorded same-path process is still alive, OR any same-path process's
    // identity cannot be read, refuse with `old_helper_alive`.
    let recorded_after = read_recorded_3x(ctx.app_dir);
    let pids_after = ctx
        .processes
        .list_pids()
        .map_err(|e| ("old_helper_alive".to_owned(), e, stopped_pids.clone()))?;

    for pid in pids_after {
        if pid == ctx.own_pid || ctx.parent_pid == Some(pid) {
            continue;
        }
        match ctx.processes.probe(pid) {
            ProcProbe::Gone => {}
            ProcProbe::Alive(id) => {
                if matches_any_target(&id.exe_path, &targets, ctx.os)
                    && !is_recorded_3x(&recorded_after, pid, id.start_time_ms)
                {
                    return Err((
                        "old_helper_alive".to_owned(),
                        format!(
                            "unrecorded same-path process pid={pid} is still alive after stop; refusing to migrate"
                        ),
                        stopped_pids,
                    ));
                }
            }
            ProcProbe::Unreadable { exe_path, reason } => {
                let maybe_same = exe_path
                    .as_deref()
                    .is_none_or(|p| matches_any_target(p, &targets, ctx.os));
                if maybe_same {
                    return Err((
                        "old_helper_alive".to_owned(),
                        format!(
                            "cannot verify identity of candidate process pid={pid} ({reason}); refusing to migrate"
                        ),
                        stopped_pids,
                    ));
                }
            }
        }
    }

    Ok(stopped_pids)
}

fn step_migrate(ctx: &TakeoverContext<'_>) -> Result<(), String> {
    let data_dir = ctx.app_dir.join("data");
    let db_existed = data_dir.join(DATABASE_NAME).exists();

    // 7a. Carry over config.json (idempotent; only write if changed or absent).
    let (mut cfg, cfg_existed) = load_config(ctx.app_dir)?;
    let carry = carry_over_env_into_config(&mut cfg, ctx.env);
    let had_dead_fields = !cfg.legacy_timezone.is_empty() || cfg.legacy_auto_update;
    if !carry.is_empty() || had_dead_fields || !cfg_existed {
        save_config(ctx.app_dir, &cfg)?;
    }

    // 7b. Open/upgrade Desktop DB via Store::open_with_accounts (idempotent).
    let store = Store::open_with_accounts(&data_dir)
        .map_err(|e| format!("failed to open Desktop database: {e}"))?;
    let has_ciphertext = has_any_ciphertext(Some(store.connection()), ctx.app_dir)?;
    drop(store);

    // 7c. Verify/resolve master key (no-mint enforced).
    let _key = resolve_master_key(ctx.keychain, ctx.app_dir, has_ciphertext, true)
        .map_err(|e| e.to_string())?;

    // 7d. Preserve native/state.json plaintext (corrupt treated as empty).
    let _ = load_native_registry_or_empty(ctx.app_dir);

    // 7e. Initialize persisted UUID data/.client_id (idempotent).
    let legacy_host = if cfg_existed || db_existed {
        Some(
            ctx.legacy_hostname
                .map(str::to_owned)
                .unwrap_or_else(device_hostname),
        )
    } else {
        None
    };
    let _ = ClientIdentity::load_or_init(ctx.app_dir, legacy_host.as_deref())?;

    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::AfterMigrate {
        return Err("fault injected after Step 7 (Migrate)".to_owned());
    }

    Ok(())
}

fn step_rewrite_registration(ctx: &TakeoverContext<'_>) -> Result<RegistrationStatus, String> {
    let has_registration =
        ctx.registrar.registered_exe()?.is_some() || read_helper_record(ctx.app_dir).is_some();

    let status = if has_registration {
        let args = helper_args(ctx.custom_data_dir);
        match ctx.registrar.rewrite_in_place(ctx.own_exe, &args)? {
            RewriteResult::Rewritten => RegistrationStatus::Rewritten,
            RewriteResult::Unchanged => RegistrationStatus::Unchanged,
        }
    } else {
        RegistrationStatus::Unchanged
    };

    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::AfterRegistrationRewrite {
        return Err("fault injected after Step 8 (Registration rewrite)".to_owned());
    }

    Ok(status)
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

    fn sleep(&self, dur: Duration) {
        std::thread::sleep(dur);
    }
}

fn format_unix_rfc3339(secs: u64) -> String {
    // Howard Hinnant civil-from-days algorithm (UTC, zero external deps).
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

/// Live OS registrar that rewrites the helper registration on disk WITHOUT
/// stopping, booting out, or restarting the running job (`C1B-SPEC.md` Step 8).
pub struct OsHelperRegistrar {
    pub log_dir: PathBuf,
}

impl OsHelperRegistrar {
    pub fn new(app_dir: &Path) -> Self {
        Self {
            log_dir: app_dir.join("logs"),
        }
    }
}

impl HelperRegistrar for OsHelperRegistrar {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        #[cfg(target_os = "macos")]
        {
            let Ok(home) = std::env::var("HOME") else {
                return Ok(None);
            };
            let plist = Path::new(&home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist"));
            let Ok(raw) = fs::read_to_string(&plist) else {
                return Ok(None);
            };
            Ok(extract_plist_first_program_arg(&raw))
        }
        #[cfg(target_os = "windows")]
        {
            Ok(query_windows_registered_exe())
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let Ok(home) = std::env::var("HOME") else {
                return Ok(None);
            };
            let unit = Path::new(&home)
                .join(".config")
                .join("systemd")
                .join("user")
                .join(LINUX_UNIT_NAME);
            let Ok(raw) = fs::read_to_string(&unit) else {
                return Ok(None);
            };
            Ok(extract_systemd_exec_start(&raw))
        }
    }

    fn rewrite_in_place(&self, exec_path: &str, args: &[String]) -> Result<RewriteResult, String> {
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
            let existing = fs::read_to_string(&plist).ok();
            let rendered = render_launch_agent_plist_preserving_env(
                DEFAULT_LABEL,
                exec_path,
                args,
                &self.log_dir.join("helper.out.log").to_string_lossy(),
                &self.log_dir.join("helper.err.log").to_string_lossy(),
                existing.as_deref(),
            );
            if existing.as_deref() == Some(rendered.as_str()) {
                return Ok(RewriteResult::Unchanged);
            }
            // Write plist ONLY: no launchctl bootout and no launchctl bootstrap.
            write_private_atomic(&plist, rendered.as_bytes()).map_err(|e| e.to_string())?;
            Ok(RewriteResult::Rewritten)
        }
        #[cfg(target_os = "windows")]
        {
            let user_id = std::env::var("USERNAME").unwrap_or_default();
            let xml = render_windows_task_xml(exec_path, args, &user_id, HELPER_DESCRIPTION);
            if let Ok(out) = std::process::Command::new("schtasks")
                .args(["/query", "/tn", WINDOWS_TASK_NAME, "/xml"])
                .output()
                && out.status.success()
            {
                let current_xml = String::from_utf8_lossy(&out.stdout);
                if current_xml.contains(exec_path) && args.iter().all(|a| current_xml.contains(a)) {
                    return Ok(RewriteResult::Unchanged);
                }
            }
            let tmp =
                std::env::temp_dir().join(format!("cashpilot-task-{}.xml", std::process::id()));
            fs::write(&tmp, utf16le_with_bom(&xml)).map_err(|e| e.to_string())?;
            // Redefine task WITHOUT `/end` so any running instance survives.
            let out = std::process::Command::new("schtasks")
                .args(["/create", "/tn", WINDOWS_TASK_NAME, "/xml"])
                .arg(&tmp)
                .arg("/f")
                .output();
            let _ = fs::remove_file(&tmp);
            let out = out.map_err(|e| e.to_string())?;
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
            if let Some(parent) = unit.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let existing = fs::read_to_string(&unit).ok();
            let rendered = render_systemd_user_unit(exec_path, args, HELPER_DESCRIPTION);
            if existing.as_deref() == Some(rendered.as_str()) {
                return Ok(RewriteResult::Unchanged);
            }
            write_private_atomic(&unit, rendered.as_bytes()).map_err(|e| e.to_string())?;
            // Reload unit definitions WITHOUT stopping or restarting the running unit.
            let out = std::process::Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .output()
                .map_err(|e| format!("failed to run systemctl --user daemon-reload: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "systemctl --user daemon-reload failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(RewriteResult::Rewritten)
        }
    }
}

#[cfg(target_os = "macos")]
fn extract_plist_first_program_arg(plist: &str) -> Option<String> {
    let idx = plist.find("<key>ProgramArguments</key>")?;
    let after = &plist[idx..];
    let start = after.find("<string>")? + "<string>".len();
    let rest = &after[start..];
    let end = rest.find("</string>")?;
    Some(rest[..end].trim().to_owned())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn extract_systemd_exec_start(unit: &str) -> Option<String> {
    for line in unit.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("ExecStart=") {
            let rest = rest.trim();
            if let Some(stripped) = rest.strip_prefix('"') {
                if let Some(end) = stripped.find('"') {
                    return Some(stripped[..end].to_owned());
                }
            } else if let Some(first) = rest.split_whitespace().next() {
                return Some(first.to_owned());
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn query_windows_registered_exe() -> Option<String> {
    let out = std::process::Command::new("schtasks")
        .args(["/query", "/tn", WINDOWS_TASK_NAME, "/xml"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let start = text.find("<Command>")? + "<Command>".len();
    let rest = &text[start..];
    let end = rest.find("</Command>")?;
    let cmd = rest[..end].trim().trim_matches('"');
    if cmd.is_empty() {
        None
    } else {
        Some(cmd.to_owned())
    }
}

/// Live OS process table for Step 0 (self-record) and Step 6 (stop old helper).
pub struct OsProcessTable;

impl OsProcessTable {
    pub fn current_start_time_ms(&self) -> i64 {
        match self.probe(std::process::id()) {
            ProcProbe::Alive(id) => id.start_time_ms,
            _ => 0,
        }
    }

    pub fn current_parent_pid() -> Option<u32> {
        #[cfg(unix)]
        #[allow(unsafe_code)]
        {
            let ppid = unsafe { libc::getppid() };
            (ppid > 0).then_some(ppid as u32)
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

impl ProcessTable for OsProcessTable {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        #[cfg(unix)]
        {
            #[allow(unsafe_code)]
            let uid = unsafe { libc::getuid() };
            let out = std::process::Command::new("ps")
                .args(["-u", &uid.to_string(), "-o", "pid="])
                .output()
                .map_err(|e| format!("failed to enumerate user processes: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "ps failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            let pids = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|l| l.trim().parse::<u32>().ok())
                .collect();
            Ok(pids)
        }
        #[cfg(windows)]
        {
            windows_list_pids()
        }
    }

    fn probe(&self, pid: u32) -> ProcProbe {
        #[cfg(target_os = "linux")]
        {
            linux_probe_pid(pid)
        }
        #[cfg(target_os = "macos")]
        {
            macos_probe_pid(pid)
        }
        #[cfg(target_os = "windows")]
        {
            windows_probe_pid(pid)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = pid;
            ProcProbe::Gone
        }
    }

    fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
        #[cfg(unix)]
        #[allow(unsafe_code)]
        {
            let signum = match sig {
                StopSignal::Term => libc::SIGTERM,
                StopSignal::Kill => libc::SIGKILL,
            };
            let rc = unsafe { libc::kill(pid as i32, signum) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::ESRCH) {
                    return Err(format!("kill({pid}, {signum}) failed: {err}"));
                }
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            let _ = sig;
            windows_terminate_pid(pid)
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_probe_pid(pid: u32) -> ProcProbe {
    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    if !proc_dir.exists() {
        return ProcProbe::Gone;
    }
    let exe_path = match fs::read_link(proc_dir.join("exe")) {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(e) => {
            if !proc_dir.exists() {
                return ProcProbe::Gone;
            }
            return ProcProbe::Unreadable {
                exe_path: None,
                reason: format!("readlink /proc/{pid}/exe: {e}"),
            };
        }
    };
    let stat = match fs::read_to_string(proc_dir.join("stat")) {
        Ok(s) => s,
        Err(e) => {
            if !proc_dir.exists() {
                return ProcProbe::Gone;
            }
            return ProcProbe::Unreadable {
                exe_path: Some(exe_path),
                reason: format!("read /proc/{pid}/stat: {e}"),
            };
        }
    };
    // Field 22 (1-based) in `/proc/<pid>/stat` is starttime in clock ticks after the closing `)` of comm.
    let Some(after_comm) = stat.rsplit_once(')').map(|(_, r)| r) else {
        return ProcProbe::Unreadable {
            exe_path: Some(exe_path),
            reason: "malformed /proc/stat".to_owned(),
        };
    };
    let Some(start_ticks) = after_comm
        .split_whitespace()
        .nth(19)
        .and_then(|s| s.parse::<i64>().ok())
    else {
        return ProcProbe::Unreadable {
            exe_path: Some(exe_path),
            reason: "missing starttime in /proc/stat".to_owned(),
        };
    };
    ProcProbe::Alive(ProcIdentity {
        exe_path,
        start_time_ms: start_ticks,
    })
}

#[cfg(target_os = "macos")]
fn macos_probe_pid(pid: u32) -> ProcProbe {
    let out = match std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "lstart=,comm="])
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            return ProcProbe::Unreadable {
                exe_path: None,
                reason: format!("ps failed: {e}"),
            };
        }
    };
    if !out.status.success() {
        return ProcProbe::Gone;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return ProcProbe::Gone;
    }
    // `lstart` on macOS has 5 whitespace-separated tokens: `Mon Dec 14 15:30:00 2026`
    // followed by the executable path (`comm`).
    let mut parts = trimmed.splitn(6, char::is_whitespace);
    let mut tokens = Vec::with_capacity(5);
    let mut rest_comm = String::new();
    // Skip consecutive whitespace accurately by scanning tokens.
    let mut idx = 0usize;
    let bytes = trimmed.as_bytes();
    while tokens.len() < 5 && idx < bytes.len() {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        let start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if start < idx {
            tokens.push(&trimmed[start..idx]);
        }
    }
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    if idx < bytes.len() {
        rest_comm = trimmed[idx..].trim().to_owned();
    }
    let _ = parts.next();
    if tokens.len() < 5 || rest_comm.is_empty() {
        return ProcProbe::Unreadable {
            exe_path: None,
            reason: "unparseable ps lstart/comm output".to_owned(),
        };
    }
    // Deterministic hash of the exact `lstart` timestamp string (stable for process lifetime).
    let lstart_joined = tokens.join(" ");
    let mut h: i64 = 1469598103934665603_u64 as i64;
    for b in lstart_joined.as_bytes() {
        h = h.wrapping_mul(1099511628211).wrapping_add(i64::from(*b));
    }
    ProcProbe::Alive(ProcIdentity {
        exe_path: rest_comm,
        start_time_ms: h.abs(),
    })
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_list_pids() -> Result<Vec<u32>, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return Err("CreateToolhelp32Snapshot failed".to_owned());
    }
    let mut pids = Vec::new();
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
    while ok != 0 {
        pids.push(entry.th32ProcessID);
        ok = unsafe { Process32NextW(snap, &mut entry) };
    }
    unsafe {
        CloseHandle(snap);
    }
    Ok(pids)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_probe_pid(pid: u32) -> ProcProbe {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        // System/other-user processes or already exited PIDs cannot be opened.
        return ProcProbe::Gone;
    }
    let mut buf = vec![0u16; 4096];
    let mut len = buf.len() as u32;
    let got_name = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut user = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let got_times =
        unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    unsafe {
        CloseHandle(handle);
    }

    if got_name == 0 {
        return ProcProbe::Unreadable {
            exe_path: None,
            reason: "QueryFullProcessImageNameW failed".to_owned(),
        };
    }
    let exe_path = String::from_utf16_lossy(&buf[..len as usize]);
    if got_times == 0 {
        return ProcProbe::Unreadable {
            exe_path: Some(exe_path),
            reason: "GetProcessTimes failed".to_owned(),
        };
    }
    let filetime_100ns =
        ((u64::from(creation.dwHighDateTime)) << 32) | u64::from(creation.dwLowDateTime);
    let start_time_ms = (filetime_100ns / 10_000) as i64;
    ProcProbe::Alive(ProcIdentity {
        exe_path,
        start_time_ms,
    })
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_terminate_pid(pid: u32) -> Result<(), String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

    let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if handle.is_null() {
        return Ok(());
    }
    let rc = unsafe { TerminateProcess(handle, 1) };
    unsafe {
        CloseHandle(handle);
    }
    if rc == 0 {
        return Err(format!("TerminateProcess failed for pid {pid}"));
    }
    Ok(())
}
