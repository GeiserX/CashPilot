//! Desktop 3.0 takeover engine (`C1B-SPEC.md`).
//!
//! One entry point `takeover::run(ctx) -> TakeoverOutcome` shared by `--daemon`
//! and the GUI window (after single-instance check), under `<appDir>/.takeover.lock`,
//! with `<appDir>/data/takeover.json` and `<appDir>/.takeover.run/3x-processes.json`.
//!
//! Never calls `systemctl stop` or `schtasks /end`. On macOS it unloads (`launchctl
//! bootout`) only a loaded helper job that starts another executable, before Step 6,
//! so launchd cannot restart the old program while the data folder migrates.

use crate::client_id::ClientIdentity;
use crate::config::{carry_over_env_into_config, detect_desktop_1x, load_config};
use crate::crypto::{write_private_atomic, write_private_durable};
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use crate::helper::LINUX_UNIT_NAME;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use crate::helper::classify_linux_systemctl_is_active;
#[cfg(target_os = "macos")]
use crate::helper::classify_macos_launchctl_print;
#[cfg(target_os = "macos")]
use crate::helper::{
    DEFAULT_LABEL, LoadedLaunchAgent, bootstrap_launch_agent, classify_loaded_launch_agent,
    launchctl_print_helper, loaded_job_fence_needs_bootout, loaded_job_leaves_this_folder,
    loaded_launch_agent, try_render_launch_agent_plist_preserving_env, unload_foreign_launch_agent,
};
use crate::helper::{
    HELPER_DESCRIPTION, HELPER_RECORD_FILE, RegistrationBinding, RegistrationLock, helper_args,
    quote_windows_arg, read_helper_record_strict, render_systemd_user_unit, xml_unescape,
};
#[cfg(target_os = "windows")]
use crate::helper::{WINDOWS_TASK_NAME, render_windows_task_xml, utf16le_with_bom};
use crate::keychain::{KeychainBackend, VerifyKeyError, preflight_master_key_full_scan};
use crate::paths::TargetOs;
use crate::process_probe::{self, LiveProcessProbe, strip_linux_deleted_suffix};
#[cfg(any(test, feature = "fault-injection"))]
use crate::upgrade::FaultPoint;
use crate::upgrade::{
    AccountsDbCoverage, AccountsDbIdentity, BACKUP_VERIFICATION_MARKER, BackupState,
    MigrationParams, accounts_db_created_marker_path, accounts_db_identity,
    check_db_compatible_no_copy, check_opened_accounts_db,
    check_verified_backup_covers_live_accounts_db, connection_holds_no_rows,
    inspect_pre_300_backup_with_manifest, inspect_pre_300_backup_with_marker,
    open_db_readonly_without_sidecars, run_migration_locked, settle_accounts_db_created_marker,
};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const TAKEOVER_LOCK_FILE: &str = ".takeover.lock";
pub const TAKEOVER_STATE_REL: &str = "data/takeover.json";
/// Relative path inside `<appDir>` for the append-only auditable takeover consent log (R5-1).
pub const TAKEOVER_LOG_REL: &str = "data/takeover.log";
/// Fixed confirmation token required for the user-confirmed R5-1 `backup_missing` recovery
/// path ("Continue without a backup").
pub const BACKUP_MISSING_CONSENT_TOKEN: &str = "continue-without-backup";

/// Explicit user confirmation for the R5-1 `backup_missing` recovery path
/// ("Continue without a backup").
///
/// Automatic launches leave this `None` on [`TakeoverContext`], preserving the fail-closed
/// refusal where a helper signal alone never stops helpers. Only an explicit user choice
/// that supplies [`BACKUP_MISSING_CONSENT_TOKEN`] and a non-empty `acknowledged_loss`
/// statement naming what is lost is accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupMissingConsent {
    pub token: String,
    pub acknowledged_loss: String,
}

impl BackupMissingConsent {
    pub fn new(acknowledged_loss: impl Into<String>) -> Self {
        Self {
            token: BACKUP_MISSING_CONSENT_TOKEN.to_owned(),
            acknowledged_loss: acknowledged_loss.into(),
        }
    }

    pub fn is_valid(&self) -> bool {
        self.token == BACKUP_MISSING_CONSENT_TOKEN && !self.acknowledged_loss.trim().is_empty()
    }
}

/// One auditable consent record written as a JSON line to `<appDir>/data/takeover.log` (R5-1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeoverConsentLogEntry {
    pub event: String,
    pub at: String,
    pub at_ms: u64,
    pub token: String,
    pub acknowledged_loss: String,
    pub role: String,
    pub own_pid: u32,
    pub own_exe: String,
}

/// Read all recorded consent entries from `<appDir>/data/takeover.log`.
///
/// Rejects symlinks, FIFOs, and other non-regular files, and fails closed if any line
/// (including a torn trailing line) is not valid JSON.
pub fn read_takeover_consent_log(app_dir: &Path) -> Result<Vec<TakeoverConsentLogEntry>, String> {
    let path = app_dir.join(TAKEOVER_LOG_REL);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot stat {}: {e}", path.display())),
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return Err(format!(
                    "{} is not a regular file; refusing to trust consent log",
                    path.display()
                ));
            }
        }
    }
    let raw = crate::crypto::read_regular_file_nonblocking(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if !raw.is_empty() && !raw.ends_with('\n') {
        return Err(format!(
            "{} has a truncated trailing line (missing newline); refusing to trust consent log",
            path.display()
        ));
    }
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        if line.trim().is_empty() {
            return Err(format!(
                "{} contains an empty line at line {}; refusing to trust consent log",
                path.display(),
                idx + 1
            ));
        }
        let entry: TakeoverConsentLogEntry = serde_json::from_str(line).map_err(|e| {
            format!(
                "cannot parse consent entry at line {} in {}: {e}",
                idx + 1,
                path.display()
            )
        })?;
        out.push(entry);
    }
    Ok(out)
}

fn append_takeover_consent_log(
    ctx: &TakeoverContext<'_>,
    consent: &BackupMissingConsent,
) -> Result<(), String> {
    let path = ctx.app_dir.join(TAKEOVER_LOG_REL);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    // Validate every existing entry (including torn tails and non-regular files) BEFORE
    // publishing the new entry, so an untrustworthy log fails closed before stopping helpers.
    let mut entries = read_takeover_consent_log(ctx.app_dir)?;
    let role_str = match ctx.role {
        CallerRole::Window => "window",
        CallerRole::Daemon => "daemon",
    };
    let entry = TakeoverConsentLogEntry {
        event: "backup_missing_continue_without_backup".to_owned(),
        at: ctx.clock.now_rfc3339(),
        at_ms: ctx.clock.now_ms(),
        token: consent.token.clone(),
        acknowledged_loss: consent.acknowledged_loss.trim().to_owned(),
        role: role_str.to_owned(),
        own_pid: ctx.own_pid,
        own_exe: ctx.own_exe.to_owned(),
    };
    entries.push(entry.clone());

    let mut payload = String::new();
    for item in &entries {
        let line = serde_json::to_string(item)
            .map_err(|e| format!("cannot serialize consent entry: {e}"))?;
        payload.push_str(&line);
        payload.push('\n');
    }
    // Crash-safe private publication (exclusive temp file, 0o600 / private ACL, sync_all,
    // atomic rename, and parent dir sync).
    write_private_atomic(&path, payload.as_bytes())
        .map_err(|e| format!("cannot publish {}: {e}", path.display()))?;
    if let Some(parent) = path.parent() {
        crate::client_id::sync_dir(parent).map_err(|e| {
            format!(
                "cannot sync {} after publishing consent log: {e}",
                parent.display()
            )
        })?;
    }
    // Re-read and verify the persisted log ends with the exact entry we just published.
    let verified = read_takeover_consent_log(ctx.app_dir)?;
    if verified.last() != Some(&entry) {
        return Err(format!(
            "consent log verification failed after writing {}",
            path.display()
        ));
    }
    Ok(())
}

/// Persisted pre-fence launch authority state in `.takeover.run/fence-rollback.json` so
/// rollback and retries after a partial fence never lose the original registration or
/// active service state (D12).
pub const FENCE_ROLLBACK_FILE: &str = "fence-rollback.json";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FenceRollbackState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_exe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_content: Option<String>,
    pub had_registration: bool,
    pub prior_service_active: bool,
    #[serde(default)]
    pub prior_job_loaded: bool,
    #[serde(default)]
    pub unloaded_job: bool,
    /// A fence/reload was published or left partially published. This obligation is
    /// durable so an identical retry still rolls the original authority back if the
    /// snapshot step fails.
    #[serde(default)]
    pub fence_pending: bool,
}

fn read_fence_rollback_state(app_dir: &Path) -> Result<Option<FenceRollbackState>, String> {
    let path = app_dir.join(TAKEOVER_RUN_DIR).join(FENCE_ROLLBACK_FILE);
    match crate::crypto::read_regular_file_nonblocking(&path) {
        Ok(raw) => {
            let mut state: FenceRollbackState = serde_json::from_str(&raw)
                .map_err(|e| format!("cannot parse {}: {e}", path.display()))?;
            // Markers written before loaded-vs-running tracking was introduced only
            // carried the running bit. A running job was necessarily loaded, so this
            // migration preserves rollback authority across the format transition.
            if state.prior_service_active {
                state.prior_job_loaded = true;
            }
            Ok(Some(state))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

fn write_fence_rollback_state(app_dir: &Path, state: &FenceRollbackState) -> Result<(), String> {
    let path = app_dir.join(TAKEOVER_RUN_DIR).join(FENCE_ROLLBACK_FILE);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let bytes = serde_json::to_vec(state)
        .map_err(|e| format!("cannot serialize {}: {e}", path.display()))?;
    write_private_atomic(&path, &bytes)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    if let Some(parent) = path.parent() {
        crate::client_id::sync_dir(parent).map_err(|e| {
            format!(
                "cannot sync {} after writing rollback state: {e}",
                parent.display()
            )
        })?;
    }
    Ok(())
}

/// Present in `.takeover.run/` once this version may have changed the data in the folder,
/// until the takeover is `Done`. From then on no attempt gives control back to the old
/// helper, whatever its phase or outcome.
pub const DATA_CHANGED_FILE: &str = "data-changed.json";

/// What [`DATA_CHANGED_FILE`] says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum DataChange {
    /// An earlier takeover was `Done`, so this version has used the data since.
    UsedByThisVersion,
    /// Step 7 started, with a verified pre-3.0.0 backup in place.
    MigrationStarted,
    /// Step 7 started without one: the user agreed to that, or the backup is gone.
    MigrationStartedWithoutBackup,
}

/// `Ok(None)` only when there is no record. A record that says nothing this version knows
/// still says that the data may have changed, so it gets the reading that trusts least:
/// no rollback, no new snapshot, no trust in a snapshot that has a marker.
fn read_data_change(app_dir: &Path) -> Result<Option<DataChange>, String> {
    let path = app_dir.join(TAKEOVER_RUN_DIR).join(DATA_CHANGED_FILE);
    match crate::crypto::read_regular_file_nonblocking(&path) {
        Ok(raw) => Ok(Some(
            serde_json::from_str(&raw).unwrap_or(DataChange::MigrationStartedWithoutBackup),
        )),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        // Bytes that are no text are content nobody knows, not a failed read.
        Err(e) if e.kind() == ErrorKind::InvalidData => {
            Ok(Some(DataChange::MigrationStartedWithoutBackup))
        }
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// On disk when this returns `Ok`, so it survives a power loss that the change it
/// announces survives.
fn write_data_change(app_dir: &Path, change: DataChange) -> Result<(), String> {
    let path = app_dir.join(TAKEOVER_RUN_DIR).join(DATA_CHANGED_FILE);
    let bytes = serde_json::to_vec(&change)
        .map_err(|e| format!("cannot serialize {}: {e}", path.display()))?;
    write_private_durable(&path, &bytes)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    // `.takeover.run` itself may be new.
    crate::client_id::sync_dir(app_dir)
        .map_err(|e| format!("cannot sync {}: {e}", app_dir.display()))
}

/// Remove what only an unfinished takeover needs. Every old helper is stopped; a stale list
/// would only widen a later Step 6. The change record goes last: `Done` now says that this
/// version uses the data.
fn remove_run_state(app_dir: &Path) {
    for name in [FENCED_FROM_FILE, FENCE_ROLLBACK_FILE, DATA_CHANGED_FILE] {
        let _ = fs::remove_file(app_dir.join(TAKEOVER_RUN_DIR).join(name));
    }
}

/// A takeover that stopped right after it wrote `Done` left its run state behind. Only once
/// `Done` is on disk for good, because until then the change record is what counts.
fn clear_leftovers_when_done(app_dir: &Path, out: &TakeoverOutcome) {
    let record = app_dir.join(TAKEOVER_RUN_DIR).join(DATA_CHANGED_FILE);
    if out.state == TakeoverState::Done
        && fs::symlink_metadata(record).is_ok()
        && crate::client_id::sync_dir(&app_dir.join("data")).is_ok()
    {
        remove_run_state(app_dir);
    }
}

/// Whether Step 7 of an unfinished takeover started from a verified pre-3.0.0 backup.
pub(crate) fn migration_started_with_backup(app_dir: &Path) -> bool {
    matches!(
        read_data_change(app_dir),
        Ok(Some(DataChange::MigrationStarted))
    )
}
pub const TAKEOVER_RUN_DIR: &str = ".takeover.run";
pub const PROCESSES_3X_FILE: &str = "3x-processes.json";
/// Executables the old registration named before the Step 5c fence rewrote it. Step 6
/// of this run and of every retry stops helpers at these paths; removed at Done.
pub const FENCED_FROM_FILE: &str = "fenced-from.json";
/// Present in `.takeover.run/` from just before takeover unloads a verified macOS job
/// that has no plist and no `helper-version` until Step 8 has written its replacement,
/// so a takeover that stops in between still owes the replacement on its next run.
pub const REPLACE_UNLOADED_JOB_FILE: &str = "replace-unloaded-job";
/// Written empty (pending) to `.takeover.run/` just before Step 7 creates the Accounts
/// database of a 2.x install that had none. Right after Step 7 it is bound to the file
/// Step 7 created (its device, inode and birth time), or removed when Step 7 stopped
/// before creating one. It is kept after `Done`: that file is this takeover's own, not 2.x
/// data the pre-3.0.0 snapshot had to hold, so a retry or a later takeover of the demoted
/// install does not ask the snapshot to hold it. Any other file at that path, such as
/// one 2.x creates after a rollback, still needs the snapshot.
pub const ACCOUNTS_DB_CREATED_FILE: &str = "accounts-db-created";
const PROCESSES_3X_LOCK: &str = "3x-processes.lock";
pub const DEFAULT_LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(120);
pub const DEFAULT_HELPER_STOP_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Minimum free disk headroom required before migrating (16 MiB).
pub const MIN_FREE_DISK_BYTES: u64 = 16 * 1024 * 1024;
/// Exponential backoff schedule (seconds) for `--daemon` on takeover refusal (Finding 5).
/// Prevents KeepAlive / Restart=always rapid restart storms and repeated SIGTERM/SIGKILL.
pub const DAEMON_REFUSAL_BACKOFF_SECS: &[u64] = &[30, 60, 120, 300];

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

/// Snapshot of the installed data generation bound to a `TakeoverState::Done` record.
///
/// Ordinary 3.0 runtime writes (SQLite DML, normal settings changes) preserve this
/// generation so completed launches stay on the fast path and never stop anything.
/// A backup restore, Go 2.x rollback, or post-fresh-install legacy DB drop-in changes
/// the generation and causes preflight/migration to re-run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataGeneration {
    pub fresh_install: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    pub db_present: bool,
    pub config_present: bool,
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
    /// Data generation bound to `Done` so restored/rolled-back installs re-run preflight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<DataGeneration>,
    /// Count of encrypted rows that could not be decrypted with the active master key
    /// and were preserved verbatim (F4).
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub undecryptable_rows: usize,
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
    /// 3.0 executable paths that have recorded themselves in this app directory (R5-1).
    /// Persists across restarts so a moved 3.0 install still recognizes its prior 3.0
    /// registration path and never mistakes it for a 2.x helper.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    known_exes: Vec<String>,
}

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
    fn probe(&self, pid: u32) -> ProcProbe;
    fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String>;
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

pub trait HelperRegistrar: Send + Sync {
    /// Return `Ok(Some(exe))` when registered, `Ok(None)` ONLY when the registration
    /// does not exist (`NotFound`), or `Err` on permission/IO/query errors (Finding 7).
    fn registered_exe(&self) -> Result<Option<String>, String>;

    /// Prepare and validate the registration rewrite BEFORE stopping any old helper.
    /// Defaults to `Ok(())` for test doubles that do not model pre-stop validation.
    fn prepare_rewrite(&self, _exec_path: &str, _args: &[String]) -> Result<(), String> {
        Ok(())
    }

    /// Take the launch authority from the old version BEFORE Step 6 stops its helper, so
    /// that any start the OS supervisor makes after the final scan runs `exec_path`, which
    /// waits for `.takeover.lock`, and never the old program. Linux and Windows rewrite
    /// the unit or task (and reload systemd) here; macOS unloads a loaded job that starts
    /// another executable and writes the plist without loading it, so a login before
    /// Step 8 loads this version and not the legacy plist; Step 8 loads it. Test doubles
    /// that do not model a supervisor keep the default.
    fn fence_launch_authority(
        &self,
        _exec_path: &str,
        _args: &[String],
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

    /// Try to take the account-wide registration lock
    /// ([`crate::helper::try_lock_registration_at`]); `Ok(None)` while another process
    /// holds it. Test doubles that do not model it get an empty guard.
    fn try_lock_registration(&self) -> Result<Option<RegistrationLock>, String> {
        Ok(Some(RegistrationLock::unmodelled()))
    }

    /// Take the launch authority when no registration is on disk. On macOS launchd can
    /// keep a legacy job loaded after its plist is gone; that job must be unloaded
    /// before Step 6 as well. Other systems start nothing without a registration.
    /// Returns `true` when a job (proven to serve this folder) was unloaded: Step 8 then
    /// writes a registration for this version in its place, so the folder keeps a
    /// background helper.
    ///
    /// `before_unload` runs after the job is verified and before it is unloaded; an
    /// error from it leaves the job loaded and is returned.
    fn fence_unregistered_launch_authority(
        &self,
        _exec_path: &str,
        _before_unload: &dyn Fn() -> Result<(), String>,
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

    /// When the registration on disk serves another folder, before Step 6: `Ok(())` when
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

    /// Capture the exact prior registration and active service state BEFORE fencing (D12).
    ///
    /// Must fail closed if a registration exists on disk but cannot be read, so takeover
    /// never fences an authority it cannot restore.
    fn capture_rollback_state(&self) -> Result<FenceRollbackState, String> {
        let exe = self.registered_exe()?;
        let had_registration = exe.is_some();
        let prior_content = if had_registration {
            self.registration_content()?
        } else {
            None
        };
        Ok(FenceRollbackState {
            prior_exe: exe,
            prior_content,
            had_registration,
            prior_service_active: had_registration,
            prior_job_loaded: false,
            unloaded_job: false,
            fence_pending: false,
        })
    }

    /// Fence launch authority and report both whether the on-disk registration changed
    /// and whether a loaded supervisor job was unloaded (even if on-disk content was
    /// already current and returned [`RewriteResult::Unchanged`]).
    fn fence_launch_authority_detailed(
        &self,
        exec_path: &str,
        args: &[String],
    ) -> Result<(RewriteResult, bool), String> {
        let res = self.fence_launch_authority(exec_path, args)?;
        Ok((res, res == RewriteResult::Rewritten))
    }

    /// Roll back a Step 5c fence after a post-fence failure (such as Step 6b snapshot
    /// failure) before migration has modified any data (D12).
    ///
    /// Restores the prior on-disk registration (`state.prior_content`, when
    /// `state.had_registration` is true) and reloads/restarts the prior service ONLY when
    /// `state.prior_service_active` was true, checking command results and service
    /// identity. Returns `Ok(true)` when restored to the pre-fence state, `Ok(false)`
    /// when there was nothing to restore, or `Err(msg)` on incomplete restoration.
    fn rollback_fence(&self, _state: &FenceRollbackState) -> Result<bool, String> {
        Ok(false)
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

#[cfg(any(test, feature = "fault-injection"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TakeoverFault {
    #[default]
    None,
    /// Fail INSIDE the schema SQLite transaction after a write so SQLite rolls back atomically.
    DuringSchemaStep,
    /// Fail during key reading (row 18: refuses without minting).
    DuringKeyRead,
    /// Fail immediately after `config.json` atomic rename, before DB migration.
    AfterConfigWrite,
    /// Fail immediately after DB schema commit, before `data/.client_id` persistence.
    AfterDbCommit,
    /// Fault inside Step 7 (Migrate) after migration writes complete, before Step 8 (T8).
    AfterMigrate,
    /// Fault inside Step 8 (Registration rewrite) after rewrite completes, before Step 9 (T9).
    AfterRegistrationRewrite,
    /// Simulate insufficient free disk space during Step 4 preflight.
    InsufficientDiskSpace,
    /// 2.x creates an Accounts database with a row right after Step 5 checked the backup.
    AccountsDbAppearsAfterBackupCheck,
    /// The Accounts database is replaced by a copy (another file) while Step 6 stops helpers.
    AccountsDbReplacedDuringStop,
    /// 2.x creates an Accounts database with a row after Step 7a and right before Step 7
    /// opens it.
    AccountsDbAppearsBeforeOpen,
    /// The Accounts database is replaced by a copy (another file) after Step 7a and right
    /// before Step 7 opens it.
    AccountsDbReplacedBeforeOpen,
    /// The empty Accounts database Step 7 created is replaced by a database with a row
    /// after Step 7 opens it and before Step 7 checks it.
    AccountsDbReplacedAfterOpen,
    /// Step 7 stops (a crash or an error) right after it marks the Accounts database it
    /// created and before it restores the mark.
    AccountsDbCreatedStopsAfterMark,
    /// A sync tool swaps the verified pre-3.0.0 manifest for one that also lists the
    /// Accounts database, right after Step 5 verified it and before the coverage check.
    BackupManifestSwappedAfterInspection,
    /// A legacy helper writes rows into the existing (empty) Accounts database in place,
    /// right after Step 5 admitted it.
    AccountsDbFilledAfterBackupCheck,
    /// The Accounts database Step 7 migrated is replaced by a copy (another file) after
    /// Step 8 and before Step 9 publishes `Done`.
    AccountsDbReplacedBeforeDone,
    /// A writer adds a row to the Accounts database Step 7 migrated, in place, after
    /// Step 8 and before Step 9 publishes `Done`.
    AccountsDbRowAddedBeforeDone,
    /// A writer tries to add a row to an admitted-empty Accounts database after Step 9
    /// checked it and before `Done` is written.
    AccountsDbWriteWhileDoneIsPublished,
    /// The process dies while Step 6b copies the snapshot, before it writes the manifest.
    SnapshotCrashBeforeManifest,
    /// The snapshot Step 6b wrote is damaged on disk before it is verified.
    SnapshotDamagedAfterWrite,
    /// Cleanup of a rejected snapshot fails after the rejection marker is written.
    SnapshotCleanupFailure,
    /// Leave a complete, matching snapshot published while verification is in progress.
    SnapshotCrashAfterManifest,
    /// Fail before publishing a snapshot when its verification marker cannot be written.
    SnapshotMarkerWriteFailure,
    /// Fail to refresh the marker while discarding a failed snapshot.
    SnapshotDiscardMarkerWriteFailure,
    /// A concurrent writer commits a row into the Accounts database at the fence/stop
    /// boundary (between Step 5c and Step 6), proving Step 6b captures it under quiescence (D12).
    CommitAtFenceBoundary,
    /// Step 6b publishes `manifest.json` and then fails (like a post-manifest directory
    /// sync failure), proving D12 durably invalidates the manifest before resuming writers.
    SnapshotPostManifestFailure,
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
    /// Explicit user confirmation for the R5-1 `backup_missing` recovery path.
    /// Always `None` on automatic launches so a helper signal alone never stops helpers.
    pub backup_missing_consent: Option<BackupMissingConsent>,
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
            free_disk_bytes_override: None,
            backup_missing_consent: None,
            #[cfg(any(test, feature = "fault-injection"))]
            fault: TakeoverFault::None,
        }
    }

    /// Supply an explicit user confirmation to continue without a pre-3.0.0 backup (R5-1).
    pub fn with_backup_missing_consent(mut self, consent: BackupMissingConsent) -> Self {
        self.backup_missing_consent = Some(consent);
        self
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

    pub fn with_free_disk_bytes(mut self, free: Result<u64, String>) -> Self {
        self.free_disk_bytes_override = Some(free);
        self
    }

    #[cfg(any(test, feature = "fault-injection"))]
    pub fn with_fault(mut self, fault: TakeoverFault) -> Self {
        self.fault = fault;
        self
    }
}

pub fn read_takeover_record(app_dir: &Path) -> Option<TakeoverRecord> {
    read_takeover_record_strict(app_dir).ok().flatten()
}

/// Strictly read `<appDir>/data/takeover.json`: returns `Ok(None)` ONLY when
/// the file does not exist (`ErrorKind::NotFound`), and returns `Err` on I/O
/// or JSON parse failures so a corrupt/unreadable completion record is never
/// overwritten with `Pending`.
pub fn read_takeover_record_strict(app_dir: &Path) -> Result<Option<TakeoverRecord>, String> {
    let path = app_dir.join(TAKEOVER_STATE_REL);
    let raw = match crate::crypto::read_regular_file_nonblocking(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "failed to read takeover state {}: {e}",
                path.display()
            ));
        }
    };
    let rec: TakeoverRecord = serde_json::from_str(&raw)
        .map_err(|e| format!("failed to parse takeover state {}: {e}", path.display()))?;
    Ok(Some(rec))
}

fn write_takeover_record(app_dir: &Path, rec: &TakeoverRecord) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(rec)
        .map_err(|e| format!("failed to serialize takeover.json: {e}"))?;
    write_private_durable(&app_dir.join(TAKEOVER_STATE_REL), &bytes)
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

/// Step 0: Append `(ctx.own_pid, ctx.own_start_time_ms)` to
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
fn try_lock_until(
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
            match processes.probe(e.pid) {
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
fn read_recorded_3x(app_dir: &Path) -> Result<Vec<RecordedProcess>, String> {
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

fn is_recorded_3x(recorded: &[RecordedProcess], pid: u32, start_time_ms: i64) -> bool {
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

fn path_basename(raw: &str) -> &str {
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

fn matches_any_target(exe: &str, targets: &[String], os: TargetOs) -> bool {
    targets.iter().any(|t| same_path(exe, t, os))
}

fn is_unclassifiable_deleted_exe(exe: &str, os: TargetOs) -> bool {
    if os != TargetOs::Linux {
        return false;
    }
    let (stripped, deleted) = strip_linux_deleted_suffix(exe);
    deleted && stripped.trim().is_empty()
}

/// On Windows, when `OpenProcess` returns `ACCESS_DENIED`, we only have the ToolHelp
/// `szExeFile` basename (no directory separators). Match it case-insensitively against
/// the basename of any target exe (Finding 8).
fn unreadable_hint_matches_targets(hint: Option<&str>, targets: &[String], os: TargetOs) -> bool {
    let Some(h) = hint else {
        return true;
    };
    if h.trim().is_empty() {
        return true;
    }
    if is_unclassifiable_deleted_exe(h, os) {
        return true;
    }
    if matches_any_target(h, targets, os) {
        return true;
    }
    if os == TargetOs::Windows && !h.contains(['\\', '/']) {
        return targets
            .iter()
            .any(|t| path_basename(t).eq_ignore_ascii_case(h));
    }
    false
}

/// Whether `app_dir` holds anything of a 2.x (or 1.x) install. `--check` uses the same
/// test, so it asks for the backup exactly when takeover would.
pub(crate) fn has_legacy_install(app_dir: &Path) -> bool {
    app_dir.join("data").join(DATABASE_NAME).exists()
        || app_dir.join(HELPER_RECORD_FILE).exists()
        || app_dir.join("config.json").exists()
        || app_dir.join("native").join("state.json").exists()
        || app_dir.join("desktop.db").exists()
        || app_dir.join("data").join("desktop.db").exists()
        || legacy_1x_file_present(app_dir)
}

/// A Desktop 1.x pairing file, with or without `config.json`.
fn legacy_1x_file_present(app_dir: &Path) -> bool {
    crate::config::LEGACY_1X_FILES
        .iter()
        .any(|name| app_dir.join(name).exists())
}

/// Remove `data/takeover.json` so a restored or rolled-back installation re-runs
/// preflight and migration on next launch.
pub fn invalidate_takeover_marker(app_dir: &Path) -> Result<(), String> {
    let path = app_dir.join(TAKEOVER_STATE_REL);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("failed to invalidate {}: {e}", path.display())),
    }
}

fn read_existing_client_id(app_dir: &Path) -> Result<Option<String>, String> {
    let path = ClientIdentity::file_path(app_dir);
    let raw = match crate::crypto::read_regular_file_nonblocking(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed to read data/.client_id: {e}")),
    };
    let parsed: ClientIdentity =
        serde_json::from_str(&raw).map_err(|e| format!("failed to parse data/.client_id: {e}"))?;
    if uuid::Uuid::parse_str(&parsed.id).is_err() {
        return Err(format!("invalid UUID in data/.client_id: {}", parsed.id));
    }
    Ok(Some(parsed.id))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DoneGenerationCheck {
    Matches,
    /// Matches, and a newly-present DB on `fresh_install` or a legacy record without
    /// `generation` was validated once; persist the updated generation under lock so
    /// subsequent launches do not stage another database snapshot.
    MatchesRefreshGeneration,
    Changed,
    /// Demoted only by a 2.x helper registration, `helper-version`, or live daemon signal
    /// after a `fresh_install` Done record (R5-1 defence in depth).
    HelperOrDaemonChanged,
    Unknown(String),
}

fn capture_data_generation(app_dir: &Path, fresh_install: bool) -> DataGeneration {
    let db_path = app_dir.join("data").join(DATABASE_NAME);
    let db_present = db_path.exists();
    let client_id = read_existing_client_id(app_dir).ok().flatten();
    let config_present = app_dir.join("config.json").exists();
    DataGeneration {
        fresh_install,
        client_id,
        db_present,
        config_present,
    }
}

/// Detect positive 2.x helper or daemon signals after a `fresh_install` Done marker (R4-2, R5-1):
/// - a registered helper executable pointing at a different path than `own_exe` that is NOT
///   marked as a 3.0 executable (via `3x-processes.json`'s `known_exes` or a `3.x` `helper-version`
///   record);
/// - a non-3.x `helper-version` record (or an unversioned record whose exe is not marked 3.0);
/// - when legacy files are present, a live daemon at a different CashPilot executable path whose
///   `(pid, start_time_ms)` is NOT recorded in `3x-processes.json`.
///
/// Same-path `own_exe` and marked-3.0 helpers/daemons stay on the fast path.
fn check_fresh_install_2x_helper_or_daemon(
    ctx: &TakeoverContext<'_>,
    legacy_present: bool,
) -> DoneGenerationCheck {
    let recorded_list = match read_recorded_3x_list(ctx.app_dir) {
        Ok(list) => list,
        Err(err) => return DoneGenerationCheck::Unknown(err),
    };

    let helper_rec = match read_helper_record_strict(ctx.app_dir) {
        Ok(rec) => rec,
        Err(err) if err.starts_with("failed to read ") => {
            return DoneGenerationCheck::Unknown(err);
        }
        Err(_) => return DoneGenerationCheck::HelperOrDaemonChanged,
    };

    let helper_is_3x = helper_rec
        .as_ref()
        .is_some_and(|h| h.version.starts_with("3."));

    let is_marked_3x_exe = |exe: &str| -> bool {
        same_path(exe, ctx.own_exe, ctx.os)
            || matches_any_target(exe, &recorded_list.known_exes, ctx.os)
            || (helper_is_3x
                && helper_rec
                    .as_ref()
                    .is_some_and(|h| !h.exe.trim().is_empty() && same_path(exe, &h.exe, ctx.os)))
    };

    // A legacy registration demotes this folder only when it may serve it: one proven
    // (by its own arguments or environment, never by its executable) to serve a sibling
    // folder is not this folder's helper. An unproven binding still demotes, so it
    // keeps the backup requirement and the refusal.
    match ctx.registrar.registered_exe() {
        Ok(Some(reg_exe)) if !reg_exe.trim().is_empty() && !is_marked_3x_exe(&reg_exe) => {
            match registration_folder_match_with(
                ctx,
                Some(&reg_exe),
                TargetFolderMatch::Unknown(
                    "the registration's arguments are not modelled".to_owned(),
                ),
            ) {
                Ok(TargetFolderMatch::AnotherFolder) => {}
                Ok(_) => return DoneGenerationCheck::HelperOrDaemonChanged,
                Err(err) => return DoneGenerationCheck::Unknown(err),
            }
        }
        Ok(_) => {}
        Err(err) => return DoneGenerationCheck::Unknown(err),
    }

    if let Some(hrec) = &helper_rec {
        if !hrec.version.is_empty() && !hrec.version.starts_with("3.") {
            return DoneGenerationCheck::HelperOrDaemonChanged;
        }
        if hrec.version.is_empty() && !hrec.exe.trim().is_empty() && !is_marked_3x_exe(&hrec.exe) {
            return DoneGenerationCheck::HelperOrDaemonChanged;
        }
    }

    if legacy_present {
        match ctx.processes.list_pids() {
            Ok(pids) => {
                let own_base = path_basename(ctx.own_exe);
                for pid in pids {
                    if pid == ctx.own_pid || ctx.parent_pid == Some(pid) {
                        continue;
                    }
                    if let ProcProbe::Alive(id) = ctx.processes.probe(pid)
                        && id.role == ObservedProcessRole::Daemon
                        && !id.exe_path.trim().is_empty()
                        && !same_path(&id.exe_path, ctx.own_exe, ctx.os)
                        && !is_recorded_3x(&recorded_list.entries, pid, id.start_time_ms)
                    {
                        let base = path_basename(&id.exe_path);
                        if (base.eq_ignore_ascii_case(own_base)
                            || base.to_ascii_lowercase().contains("cashpilot"))
                            && process_folder_match(ctx, &id, pid)
                                != TargetFolderMatch::AnotherFolder
                        {
                            return DoneGenerationCheck::HelperOrDaemonChanged;
                        }
                    }
                }
            }
            Err(err) => return DoneGenerationCheck::Unknown(err),
        }
    }

    DoneGenerationCheck::Matches
}

/// Check whether a `TakeoverState::Done` marker still matches the installed data
/// generation.
///
/// Tri-state:
/// - `Matches`: stable identifiers match; take the fast path without stopping anything.
/// - `Changed`: a positive 1.x/2.x signal, `.client_id` mismatch/absence, or rollback
///   occurred; re-run preflight and migration.
/// - `Unknown`: a read/stat/open error prevented verification; refuse with
///   `done_unverified` without changing or recording anything, so a later launch checks
///   again. Only a positive match takes the fast path.
fn check_done_record_generation(
    ctx: &TakeoverContext<'_>,
    rec: &TakeoverRecord,
) -> DoneGenerationCheck {
    for legacy_db in [
        ctx.app_dir.join("desktop.db"),
        ctx.app_dir.join("data").join("desktop.db"),
    ] {
        match legacy_db.try_exists() {
            Ok(true) => return DoneGenerationCheck::Changed,
            Ok(false) => {}
            Err(e) => {
                return DoneGenerationCheck::Unknown(format!(
                    "cannot stat {}: {e}",
                    legacy_db.display()
                ));
            }
        }
    }

    // Check config.json for 1.x markers, parse corruption, re-introduced dead fields
    // from a Go 2.x rollback, or dropped carried-over env settings.
    // Transient read errors return Unknown rather than demoting a completed install.
    if legacy_1x_file_present(ctx.app_dir) {
        return DoneGenerationCheck::Changed;
    }
    match load_config(ctx.app_dir) {
        Err(err) if err.starts_with("failed to read config.json:") => {
            return DoneGenerationCheck::Unknown(err);
        }
        Err(_) => return DoneGenerationCheck::Changed,
        Ok((mut cfg, true)) => {
            if detect_desktop_1x(ctx.app_dir, &cfg).is_some() {
                return DoneGenerationCheck::Changed;
            }
            if !cfg.legacy_timezone.is_empty() || cfg.legacy_auto_update {
                return DoneGenerationCheck::Changed;
            }
            // A carried-over setting demotes a migrated install, whose takeover applies
            // it. A fresh install has no pre-3.0.0 data: once the rest of this check
            // confirms it, `run_locked` writes the setting on the `Done` path.
            let fresh_install = rec.generation.as_ref().is_some_and(|g| g.fresh_install);
            if !carry_over_env_into_config(&mut cfg, ctx.env).is_empty() && !fresh_install {
                return DoneGenerationCheck::Changed;
            }
        }
        Ok((_, false)) => {}
    }

    let db_path = ctx.app_dir.join("data").join(DATABASE_NAME);
    let db_exists = match db_path.try_exists() {
        Ok(v) => v,
        Err(e) => {
            return DoneGenerationCheck::Unknown(format!("cannot stat {}: {e}", db_path.display()));
        }
    };
    let current_client_id = match read_existing_client_id(ctx.app_dir) {
        Ok(id) => id,
        Err(err) if err.starts_with("failed to read data/.client_id:") => {
            return DoneGenerationCheck::Unknown(err);
        }
        Err(_) => return DoneGenerationCheck::Changed,
    };

    if let Some(generation) = &rec.generation {
        if generation.fresh_install {
            let legacy_present = has_legacy_install(ctx.app_dir);
            let mut needs_refresh = false;
            // A missing or changed recorded UUID is another generation, with or without
            // legacy files, so it is refused before the Done path writes any setting.
            if let Some(expected_id) = &generation.client_id
                && current_client_id.as_deref() != Some(expected_id.as_str())
            {
                return DoneGenerationCheck::Changed;
            }
            if legacy_present {
                // If a legacy DB/config appeared after fresh_install without a matching 3.0
                // .client_id, or if an incompatible DB was dropped in, re-run preflight/migration.
                if current_client_id.is_none() {
                    return DoneGenerationCheck::Changed;
                }
                if db_exists && !generation.db_present {
                    let guard = match open_db_readonly_without_sidecars(&db_path) {
                        Ok(g) => g,
                        Err(e) => {
                            return DoneGenerationCheck::Unknown(format!(
                                "cannot open {}: {e}",
                                db_path.display()
                            ));
                        }
                    };
                    match Store::validate_accounts_readonly(guard.connection()) {
                        Ok(()) => {
                            needs_refresh = true;
                        }
                        Err(cashpilot_store_desktop::Error::Unsupported(_)) => {
                            return DoneGenerationCheck::Changed;
                        }
                        Err(e) => {
                            return DoneGenerationCheck::Unknown(format!(
                                "cannot validate {}: {e}",
                                db_path.display()
                            ));
                        }
                    }
                } else if db_exists {
                    // Cheap zero-copy read-only check so an incompatible database swapped
                    // in after the first recorded launch is still caught without snapshotting.
                    match check_db_compatible_no_copy(&db_path, true) {
                        Ok(true) => {}
                        Ok(false) => return DoneGenerationCheck::Changed,
                        Err(e) => return DoneGenerationCheck::Unknown(e),
                    }
                } else if generation.db_present {
                    return DoneGenerationCheck::Changed;
                }
            }
            return match check_fresh_install_2x_helper_or_daemon(ctx, legacy_present) {
                DoneGenerationCheck::Matches if needs_refresh => {
                    DoneGenerationCheck::MatchesRefreshGeneration
                }
                other => other,
            };
        }

        // Migrated install: bind to stable identifiers (`.client_id`, `db_present`) rather
        // than an exact SQLite schema hash so future 3.x column additions stay on the fast path.
        if let Some(expected_id) = &generation.client_id
            && current_client_id.as_deref() != Some(expected_id.as_str())
        {
            return DoneGenerationCheck::Changed;
        }
        if generation.db_present != db_exists {
            return DoneGenerationCheck::Changed;
        }
        if db_exists {
            // Cheap zero-copy read-only check so a later incompatible DB swap is still caught.
            match check_db_compatible_no_copy(&db_path, false) {
                Ok(true) => {}
                Ok(false) => return DoneGenerationCheck::Changed,
                Err(e) => return DoneGenerationCheck::Unknown(e),
            }
        }
        return DoneGenerationCheck::Matches;
    }

    // Legacy Done marker without `generation`: validate once and backfill `generation`
    // under `.takeover.lock` so later launches stay on the snapshot-free fast path.
    let legacy_present = if rec.reason == "fresh_install" {
        let lp = has_legacy_install(ctx.app_dir);
        if lp && current_client_id.is_none() {
            return DoneGenerationCheck::Changed;
        }
        Some(lp)
    } else {
        None
    };
    if db_exists {
        let guard = match open_db_readonly_without_sidecars(&db_path) {
            Ok(g) => g,
            Err(e) => {
                return DoneGenerationCheck::Unknown(format!(
                    "cannot open {}: {e}",
                    db_path.display()
                ));
            }
        };
        match Store::validate_accounts_readonly(guard.connection()) {
            Ok(()) => {}
            Err(cashpilot_store_desktop::Error::Unsupported(_)) => {
                return DoneGenerationCheck::Changed;
            }
            Err(e) => {
                return DoneGenerationCheck::Unknown(format!(
                    "cannot validate {}: {e}",
                    db_path.display()
                ));
            }
        }
    }
    if let Some(lp) = legacy_present {
        return match check_fresh_install_2x_helper_or_daemon(ctx, lp) {
            DoneGenerationCheck::Matches => DoneGenerationCheck::MatchesRefreshGeneration,
            other => other,
        };
    }
    DoneGenerationCheck::MatchesRefreshGeneration
}

fn persist_refreshed_done_generation(ctx: &TakeoverContext<'_>, rec: &TakeoverRecord) {
    let mut updated = rec.clone();
    let is_fresh = rec
        .generation
        .as_ref()
        .map_or(rec.reason == "fresh_install", |g| g.fresh_install);
    updated.generation = Some(capture_data_generation(ctx.app_dir, is_fresh));
    if let Err(err) = write_takeover_record(ctx.app_dir, &updated) {
        eprintln!(
            "CashPilotClub Desktop warning: could not refresh Done generation in takeover.json: {err}"
        );
    }
}

/// Whether the unlocked check sends a Done record down the Done path. It only picks the
/// path: `verify_registration_when_done_locked` decides again under the lock. A changed
/// or unknown generation goes through `run_locked`, which also checks under the lock.
fn done_fast_path_applies(ctx: &TakeoverContext<'_>, rec: &TakeoverRecord) -> bool {
    matches!(
        check_done_record_generation(ctx, rec),
        DoneGenerationCheck::Matches | DoneGenerationCheck::MatchesRefreshGeneration
    )
}

fn verify_registration_when_done_locked(
    ctx: &TakeoverContext<'_>,
) -> Result<TakeoverOutcome, String> {
    if erase_marker_present(ctx.app_dir) {
        return Ok(erasing_refusal_outcome(ctx.app_dir));
    }
    // The unlocked check only chose this path. Every Done decision is made again under
    // `.takeover.lock` (registration repair, generation refresh and the plain Done
    // return), so a database, config or helper that changed after the unlocked check
    // goes back through preflight instead of returning Done.
    fs::create_dir_all(ctx.app_dir)
        .map_err(|e| format!("failed to create {}: {e}", ctx.app_dir.display()))?;
    let lock_path = ctx.app_dir.join(TAKEOVER_LOCK_FILE);
    let lock_file = crate::crypto::open_regular_lock_file(&lock_path, true)
        .map_err(|e| format!("failed to open {TAKEOVER_LOCK_FILE}: {e}"))?;
    // CodeRabbit #1434 takeover.rs:1020: a window never blocks past its lock deadline,
    // and the completion record is read again under the lock before any repair.
    let wait_started_mono_ms = ctx.clock.monotonic_ms();
    let timeout_ms = ctx.lock_wait_timeout.as_millis() as u64;
    let mut retried = false;
    while !classify_wait_lock_attempt(lock_file.try_lock())? {
        retried = true;
        let elapsed = ctx
            .clock
            .monotonic_ms()
            .saturating_sub(wait_started_mono_ms);
        if ctx.role == CallerRole::Window && elapsed >= timeout_ms {
            return Ok(lock_timeout_outcome());
        }
        if sleep_until_next_poll(ctx, wait_started_mono_ms, timeout_ms) {
            return Ok(lock_timeout_outcome());
        }
    }
    if retried && window_lock_deadline_passed(ctx, wait_started_mono_ms, timeout_ms) {
        let _ = lock_file.unlock();
        return Ok(lock_timeout_outcome());
    }
    if !lock_file_still_linked(&lock_file, &lock_path)? {
        let _ = lock_file.unlock();
        return Err(lost_lock_error());
    }
    if erase_marker_present(ctx.app_dir) {
        let _ = lock_file.unlock();
        return Ok(erasing_refusal_outcome(ctx.app_dir));
    }
    if let Some(out) = restore_in_progress_refusal(ctx.app_dir) {
        let _ = lock_file.unlock();
        return Ok(out);
    }
    // `run_locked` is the one locked Done decision: it checks the generation, runs the
    // registration step, and confirms the generation before it returns Done.
    let res = run_locked(ctx, wait_started_mono_ms.saturating_add(timeout_ms));
    let _ = lock_file.unlock();
    res
}

/// The Done decision itself, made by `run_locked` while it holds `.takeover.lock` and
/// after the registration step: `Ok(out)` keeps `out` (Done only when the folder still
/// matches its Done record; any other outcome passes through). `Err(check)` is the
/// check that failed, for `run_locked` to act on: a changed folder goes through the
/// takeover, an unknown one refuses. A record that is no longer Done counts as changed.
fn confirm_done_generation(
    ctx: &TakeoverContext<'_>,
    out: TakeoverOutcome,
) -> Result<Result<TakeoverOutcome, DoneGenerationCheck>, String> {
    if out.state != TakeoverState::Done {
        return Ok(Ok(out));
    }
    let Some(rec) =
        read_takeover_record_strict(ctx.app_dir)?.filter(|rec| rec.state == TakeoverState::Done)
    else {
        return Ok(Err(DoneGenerationCheck::Changed));
    };
    Ok(match check_done_record_generation(ctx, &rec) {
        DoneGenerationCheck::Matches | DoneGenerationCheck::MatchesRefreshGeneration => Ok(out),
        other => Err(other),
    })
}

fn erase_marker_present(app_dir: &Path) -> bool {
    fs::symlink_metadata(app_dir.join(crate::paths::ERASE_MARKER_FILE)).is_ok()
}

/// An interrupted `restore-backup` owns the folder until the same restore finishes
/// (`.restore-in-progress`): configuration and Accounts may be from different points.
/// Both startup paths refuse before they act. Coordinating a live restore with the
/// takeover lock ships with the Desktop restore command.
fn restore_in_progress_refusal(app_dir: &Path) -> Option<TakeoverOutcome> {
    let err = cashpilot_backup::check_no_restore_in_progress(app_dir).err()?;
    Some(TakeoverOutcome {
        state: TakeoverState::Refused,
        reason: "restore_in_progress".to_owned(),
        detail: err.to_string(),
        registration: RegistrationStatus::Unchanged,
        migrated: false,
        stopped_pids: Vec::new(),
        undecryptable_rows: 0,
    })
}

fn erasing_refusal_outcome(app_dir: &Path) -> TakeoverOutcome {
    TakeoverOutcome {
        state: TakeoverState::Refused,
        reason: "erasing".to_owned(),
        detail: format!(
            "data folder {} is being erased by an uninstall ({}); finish uninstall cleanup or remove the folder before reopening CashPilot",
            app_dir.display(),
            crate::paths::ERASE_MARKER_FILE
        ),
        registration: RegistrationStatus::Unchanged,
        migrated: false,
        stopped_pids: Vec::new(),
        undecryptable_rows: 0,
    }
}

fn lock_timeout_outcome() -> TakeoverOutcome {
    TakeoverOutcome {
        state: TakeoverState::Refused,
        reason: "lock_timeout".to_owned(),
        detail: "timed out waiting for another CashPilot process to finish takeover".to_owned(),
        registration: RegistrationStatus::Unchanged,
        migrated: false,
        stopped_pids: Vec::new(),
        undecryptable_rows: 0,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FolderComparison {
    Same,
    Different,
    Indeterminate(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TargetFolderMatch {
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
///   results compared component by component (Windows: case-insensitively).
///
/// The exe-path quirks of `same_path` (Linux `" (deleted)"` stripping, lexical `..`
/// cleaning) never apply. A resolve error is `Indeterminate`, so callers refuse.
fn compare_folders(a: &Path, b: &Path, os: TargetOs) -> FolderComparison {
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
        (Ok(ca), Ok(cb)) => {
            let equal = if os == TargetOs::Windows {
                same_path(&ca.to_string_lossy(), &cb.to_string_lossy(), os)
            } else {
                ca == cb
            };
            if equal {
                FolderComparison::Same
            } else {
                FolderComparison::Different
            }
        }
        (Err(e), _) | (_, Err(e)) => FolderComparison::Indeterminate(e),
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
            "its environment decides between {} and {}, and takeover cannot read that environment; quit CashPilot 2.x and remove its login item / systemd unit / scheduled task, or open CashPilot 4.0 for the folder the helper serves",
            this.first()
                .map_or_else(String::new, |d| d.display().to_string()),
            other
                .first()
                .map_or_else(String::new, |d| d.display().to_string()),
        )),
    }
}

/// Whether this folder's `helper-version` names exactly this live process: the record a
/// helper writes into the folder it serves when it starts (Go 2.4.0 `writeHelperRecord`),
/// matched by PID, a non-zero start time and executable. A process that wrote this
/// folder's record serves this folder, whatever its environment says. Read errors fail
/// closed.
fn helper_record_names_process(
    ctx: &TakeoverContext<'_>,
    pid: u32,
    id: &ProcIdentity,
) -> Result<bool, String> {
    Ok(read_helper_record_strict(ctx.app_dir)?.is_some_and(|rec| {
        rec.pid == pid
            && rec.started != 0
            && rec.started == id.start_time_ms
            && !rec.exe.trim().is_empty()
            && same_path(&rec.exe, &id.exe_path, ctx.os)
    }))
}

/// Determine whether the OS registration serves this folder, another folder, or cannot
/// be determined (fail closed). An explicit `--data-dir` in the registration decides;
/// a bare `--daemon` registration takes its folder from its own environment keys, else
/// from the supervisor's environment (`bare_registration_folder_match`). A read error
/// is returned as `Err`; callers treat it like `Unknown` and refuse.
fn registration_folder_match(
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
fn replacement_helper_args(ctx: &TakeoverContext<'_>) -> Result<Vec<String>, String> {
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

/// Whether the registration is proven to serve another data folder. Returns `Err` when
/// the folder cannot be determined so callers fail closed rather than guessing.
fn registration_serves_another_folder(
    ctx: &TakeoverContext<'_>,
    reg_exe: Option<&str>,
) -> Result<bool, String> {
    match registration_folder_match(ctx, reg_exe)? {
        TargetFolderMatch::ThisFolder => Ok(false),
        TargetFolderMatch::AnotherFolder => Ok(true),
        TargetFolderMatch::Unknown(reason) => Err(format!(
            "cannot determine which data folder the registered helper serves ({reason}); quit any running CashPilot processes and set HOME/APPDATA or pass the matching data folder, then reopen CashPilot 4.0"
        )),
    }
}

/// Settle an owed replacement once this folder's registration is in place: save
/// `takeover.json` without the pending note first, then remove the marker. Any failure
/// is returned with the marker kept, so the next launch confirms the registration again
/// and finishes the cleanup.
fn settle_owed_replacement(
    ctx: &TakeoverContext<'_>,
    prev: &TakeoverRecord,
    intent_path: &Path,
) -> Result<String, String> {
    let detail = clear_pending_replacement_note(ctx, prev)?;
    match fs::remove_file(intent_path) {
        Ok(()) => Ok(detail),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(detail),
        Err(e) => Err(format!("cannot remove {}: {e}", intent_path.display())),
    }
}

/// The `Done` detail without the pending-replacement note, persisted in `takeover.json`
/// once this folder's replacement is in place.
fn clear_pending_replacement_note(
    ctx: &TakeoverContext<'_>,
    prev: &TakeoverRecord,
) -> Result<String, String> {
    let detail = prev
        .detail
        .split("; ")
        .filter(|part| *part != REPLACEMENT_PENDING_DETAIL)
        .collect::<Vec<_>>()
        .join("; ");
    if detail != prev.detail {
        let mut rec = prev.clone();
        rec.detail = detail.clone();
        write_takeover_record(ctx.app_dir, &rec)?;
    }
    Ok(detail)
}

fn verify_registration_when_done(
    ctx: &TakeoverContext<'_>,
    prev: &TakeoverRecord,
    deadline_mono_ms: u64,
) -> Result<TakeoverOutcome, String> {
    // Step 1 -> Step 9: Never stop anything, never migrate.
    // Finding 15: Never re-point an existing registration from a second app copy;
    // only verify/rewrite when we are the registered exe (not a different copy).
    let detail = std::cell::RefCell::new(prev.detail.clone());
    let done = |registration| TakeoverOutcome {
        state: TakeoverState::Done,
        reason: prev.reason.clone(),
        detail: detail.borrow().clone(),
        registration,
        migrated: false,
        stopped_pids: Vec::new(),
        undecryptable_rows: prev.undecryptable_rows,
    };
    let ours = |exe: &Option<String>| {
        exe.as_deref()
            .is_some_and(|e| same_path(e, ctx.own_exe, ctx.os))
    };
    // A takeover that unloaded this folder's job while another folder's registration
    // held the account's job still owes the replacement. Install it once no
    // registration is left, under the account-wide registration lock.
    let intent_path = ctx
        .app_dir
        .join(TAKEOVER_RUN_DIR)
        .join(REPLACE_UNLOADED_JOB_FILE);
    let owed = intent_path
        .try_exists()
        .map_err(|e| format!("cannot read {}: {e}", intent_path.display()))?;
    if owed && ctx.registrar.registered_exe()?.is_none() {
        let Some(_registration_lock) = acquire_registration_lock(ctx, deadline_mono_ms)? else {
            return Ok(lock_timeout_outcome());
        };
        if ctx.registrar.registered_exe()?.is_none() {
            // No plist does not mean no loaded job: a job left loaded for another
            // folder, or one whose folder cannot be proven, keeps the replacement owed.
            if ctx
                .registrar
                .check_loaded_job_for_replacement(ctx.own_exe)
                .is_err()
            {
                return Ok(done(RegistrationStatus::Unchanged));
            }
            let status = match ctx.registrar.rewrite_in_place(
                ctx.own_exe,
                &helper_args(Some(ctx.app_dir)),
                true,
            )? {
                RewriteResult::Rewritten => RegistrationStatus::Rewritten,
                RewriteResult::Unchanged => RegistrationStatus::Unchanged,
            };
            *detail.borrow_mut() = settle_owed_replacement(ctx, prev, &intent_path)?;
            return Ok(done(status));
        }
    }
    if !ours(&ctx.registrar.registered_exe()?) {
        return Ok(done(RegistrationStatus::Unchanged));
    }
    // The registration is one per OS account. Hold the account-wide registration lock
    // from reading it through the rewrite, so another folder's takeover cannot replace
    // it after this folder proved it its own.
    let Some(_registration_lock) = acquire_registration_lock(ctx, deadline_mono_ms)? else {
        return Ok(lock_timeout_outcome());
    };
    let reg_exe = ctx.registrar.registered_exe()?;
    if !ours(&reg_exe) {
        return Ok(done(RegistrationStatus::Unchanged));
    }
    let matched = registration_folder_match(ctx, reg_exe.as_deref())
        .unwrap_or_else(TargetFolderMatch::Unknown);
    let reg_status = match matched {
        TargetFolderMatch::AnotherFolder => RegistrationStatus::Unchanged,
        TargetFolderMatch::Unknown(reason) => {
            return Ok(registration_unknown_outcome(&reason));
        }
        TargetFolderMatch::ThisFolder => {
            let args = replacement_helper_args(ctx)?;
            // An owed replacement is settled only once launchd runs this folder's job, so
            // the rewrite also loads the plist when no job is loaded (a `launchctl
            // bootstrap` that failed on an earlier launch is retried). With nothing owed,
            // or a loaded job not proven this folder's, the rewrite stays non-disruptive.
            let settle = owed
                && ctx
                    .registrar
                    .check_loaded_job_for_replacement(ctx.own_exe)
                    .is_ok();
            let status = match ctx.registrar.rewrite_in_place(ctx.own_exe, &args, settle)? {
                RewriteResult::Rewritten => RegistrationStatus::Rewritten,
                RewriteResult::Unchanged => RegistrationStatus::Unchanged,
            };
            if settle {
                *detail.borrow_mut() = settle_owed_replacement(ctx, prev, &intent_path)?;
            }
            status
        }
    };
    Ok(done(reg_status))
}

/// A completed folder whose registration starts this executable but whose data folder
/// cannot be established: nothing is changed and nothing is recorded, so the next launch
/// checks again.
fn registration_unknown_outcome(reason: &str) -> TakeoverOutcome {
    TakeoverOutcome {
        state: TakeoverState::Refused,
        reason: "registration_unknown".to_owned(),
        detail: format!(
            "cannot determine which data folder the registered background helper serves ({reason}); the registration was left unchanged. Fix the registration or its environment, then reopen CashPilot 4.0"
        ),
        registration: RegistrationStatus::Unchanged,
        migrated: false,
        stopped_pids: Vec::new(),
        undecryptable_rows: 0,
    }
}

/// A completed folder whose data could not be checked against its completion record:
/// nothing is recorded, so the next launch checks again. `registration` is what the
/// Done path already did to the helper registration before the final check failed: a
/// rewrite is reported, and only an unchanged registration says nothing was changed.
fn done_unverified_outcome(reason: &str, registration: RegistrationStatus) -> TakeoverOutcome {
    let changed = match registration {
        RegistrationStatus::Rewritten => {
            "the background helper registration was updated to start this version; nothing else was changed"
        }
        RegistrationStatus::Unchanged => "nothing was changed",
    };
    TakeoverOutcome {
        state: TakeoverState::Refused,
        reason: "done_unverified".to_owned(),
        detail: format!(
            "could not check this data folder against its completed takeover ({reason}); {changed}. Fix the cause, then reopen CashPilot 4.0"
        ),
        registration,
        migrated: false,
        stopped_pids: Vec::new(),
        undecryptable_rows: 0,
    }
}

/// Take the account-wide registration lock, waiting like `.takeover.lock` does: a window
/// gives up at its lock deadline (`Ok(None)`), a daemon keeps waiting.
/// Take the account-wide registration lock. A window waits only until its takeover
/// deadline (`deadline_mono_ms`, the same one that ended its `.takeover.lock` wait), so
/// the two waits together stay within one deadline; the daemon waits as long as needed.
fn acquire_registration_lock(
    ctx: &TakeoverContext<'_>,
    deadline_mono_ms: u64,
) -> Result<Option<RegistrationLock>, String> {
    let wait_started_mono_ms = ctx.clock.monotonic_ms();
    let timeout_ms = deadline_mono_ms.saturating_sub(wait_started_mono_ms);
    loop {
        if let Some(lock) = ctx.registrar.try_lock_registration()? {
            return Ok(Some(lock));
        }
        let elapsed = ctx
            .clock
            .monotonic_ms()
            .saturating_sub(wait_started_mono_ms);
        if ctx.role == CallerRole::Window && elapsed >= timeout_ms {
            return Ok(None);
        }
        if sleep_until_next_poll(ctx, wait_started_mono_ms, timeout_ms) {
            return Ok(None);
        }
    }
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

fn refuse(
    ctx: &TakeoverContext<'_>,
    reason: &str,
    detail: String,
    stopped_pids: Vec<u32>,
) -> Result<TakeoverOutcome, String> {
    refuse_with(
        ctx,
        reason,
        detail,
        stopped_pids,
        RegistrationStatus::Unchanged,
    )
}

/// [`refuse`] after the registration may already have changed: `registration` is what
/// the record and the outcome report.
fn refuse_with(
    ctx: &TakeoverContext<'_>,
    reason: &str,
    detail: String,
    stopped_pids: Vec<u32>,
    registration: RegistrationStatus,
) -> Result<TakeoverOutcome, String> {
    let rec = TakeoverRecord {
        state: TakeoverState::Refused,
        reason: reason.to_owned(),
        detail: detail.clone(),
        at: ctx.clock.now_rfc3339(),
        at_ms: Some(ctx.clock.now_ms()),
        registration,
        generation: None,
        undecryptable_rows: 0,
    };
    write_takeover_record(ctx.app_dir, &rec)?;
    Ok(TakeoverOutcome {
        state: TakeoverState::Refused,
        reason: reason.to_owned(),
        detail,
        registration,
        migrated: false,
        stopped_pids,
        undecryptable_rows: 0,
    })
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

fn lost_lock_error() -> String {
    format!(
        "the data folder was erased or replaced while waiting for {TAKEOVER_LOCK_FILE}; start CashPilot again"
    )
}

/// Run the `--daemon` takeover loop with exponential backoff on refusal (Finding 5).
/// Never exits with `FAILURE` on refusal (which would trigger launchd KeepAlive /
/// systemd `Restart=always` every 5–30s and cause a SIGTERM/SIGKILL storm).
/// Returns `Ok(())` once `TakeoverState::Done` is reached, or `Err` only if
/// `max_attempts` (for tests) is exhausted without reaching `Done`.
pub fn run_daemon_with_backoff<F, S>(
    mut attempt: F,
    mut sleep_fn: S,
    max_attempts: Option<usize>,
) -> Result<(), String>
where
    F: FnMut() -> Result<TakeoverOutcome, String>,
    S: FnMut(Duration),
{
    let mut consecutive_refusals = 0usize;
    let mut attempts = 0usize;
    loop {
        attempts += 1;
        match attempt() {
            Ok(out) if out.state == TakeoverState::Done => return Ok(()),
            Ok(out) => {
                if let Some(limit) = max_attempts
                    && attempts >= limit
                {
                    return Err(format!(
                        "daemon takeover remained refused ({}) after {attempts} attempt(s): {}",
                        out.reason, out.detail
                    ));
                }
                let secs = DAEMON_REFUSAL_BACKOFF_SECS
                    [consecutive_refusals.min(DAEMON_REFUSAL_BACKOFF_SECS.len() - 1)];
                consecutive_refusals = consecutive_refusals.saturating_add(1);
                sleep_fn(Duration::from_secs(secs));
            }
            Err(err) => {
                if let Some(limit) = max_attempts
                    && attempts >= limit
                {
                    return Err(err);
                }
                let secs = DAEMON_REFUSAL_BACKOFF_SECS
                    [consecutive_refusals.min(DAEMON_REFUSAL_BACKOFF_SECS.len() - 1)];
                consecutive_refusals = consecutive_refusals.saturating_add(1);
                sleep_fn(Duration::from_secs(secs));
            }
        }
    }
}

/// Execute the unified Desktop 3.0 takeover (`C1B-SPEC.md` steps 0–9).
pub fn run(ctx: &TakeoverContext<'_>) -> Result<TakeoverOutcome, String> {
    if erase_marker_present(ctx.app_dir) {
        return Ok(erasing_refusal_outcome(ctx.app_dir));
    }
    if let Some(out) = restore_in_progress_refusal(ctx.app_dir) {
        return Ok(out);
    }
    // Step 1 (checked first per N2): if takeover is already `done`, a self-record
    // error is only a warning and must NEVER overwrite `takeover.json`.
    // Propagate I/O or JSON parse errors on an existing `takeover.json` so a
    // corrupt/unreadable completion record is never replaced with `Pending`.
    if let Some(rec) = read_takeover_record_strict(ctx.app_dir)?
        && rec.state == TakeoverState::Done
        && done_fast_path_applies(ctx, &rec)
    {
        if let Err(err) = record_self_process(ctx) {
            eprintln!("CashPilotClub Desktop warning: could not update 3x-processes.json: {err}");
        }
        return verify_registration_when_done_locked(ctx);
    }

    // Step 0: Self-record BEFORE acquiring lock/scanning so concurrent 3.0 processes
    // never stop each other.
    // Finding 4 + N2: If own start time is unreadable or `3x-processes.json` is
    // corrupt/unreadable, refuse with `old_helper_alive` naming the file and safe
    // repair WITHOUT overwriting `takeover.json` outside `.takeover.lock`.
    if let Err(err) = record_self_process(ctx) {
        let abs_list_path = ctx.app_dir.join(TAKEOVER_RUN_DIR).join(PROCESSES_3X_FILE);
        let detail = if is_record_lock_timeout(&err) {
            format!(
                "{err}; another CashPilot process is updating {}; start CashPilot again",
                abs_list_path.display()
            )
        } else {
            format!(
                "{err}; safe repair: once no other CashPilot 4.0 process is running, remove {} and restart",
                abs_list_path.display()
            )
        };
        return Ok(TakeoverOutcome {
            state: TakeoverState::Refused,
            reason: "old_helper_alive".to_owned(),
            detail,
            registration: RegistrationStatus::Unchanged,
            migrated: false,
            stopped_pids: Vec::new(),
            undecryptable_rows: 0,
        });
    }

    // Step 3 (taken before Step 2 fresh-install write per Finding 15 so two fresh-install
    // starts never race on writing `takeover.json`): exclusive non-blocking OS file lock.
    fs::create_dir_all(ctx.app_dir)
        .map_err(|e| format!("failed to create {}: {e}", ctx.app_dir.display()))?;
    let lock_path = ctx.app_dir.join(TAKEOVER_LOCK_FILE);
    let lock_file = crate::crypto::open_regular_lock_file(&lock_path, true)
        .map_err(|e| format!("failed to open {TAKEOVER_LOCK_FILE}: {e}"))?;

    match lock_file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return wait_for_lock_holder(ctx, &lock_file, &lock_path);
        }
        Err(TryLockError::Error(e)) => {
            return Err(format!("failed to acquire {TAKEOVER_LOCK_FILE}: {e}"));
        }
    }
    if !lock_file_still_linked(&lock_file, &lock_path)? {
        let _ = lock_file.unlock();
        return Err(lost_lock_error());
    }

    let deadline_mono_ms = ctx
        .clock
        .monotonic_ms()
        .saturating_add(ctx.lock_wait_timeout.as_millis() as u64);
    let result = run_locked(ctx, deadline_mono_ms);
    let _ = lock_file.unlock();
    result
}

fn record_is_fresh_for_waiter(
    rec: &TakeoverRecord,
    wait_started_ms: u64,
    wait_started_at: &str,
) -> bool {
    match rec.at_ms {
        Some(ms) => ms >= wait_started_ms,
        None => rec.at.as_str() > wait_started_at,
    }
}

/// Sleep one poll interval before the next lock attempt. A window caps the sleep at
/// its remaining budget and returns `true` once the deadline has passed, so it never
/// acts on a poll taken after its deadline (Go `filelock.Wait` selects on the
/// deadline before it tries again). A daemon waits without a deadline.
fn sleep_until_next_poll(
    ctx: &TakeoverContext<'_>,
    wait_started_mono_ms: u64,
    timeout_ms: u64,
) -> bool {
    if ctx.role != CallerRole::Window {
        ctx.clock.sleep(ctx.poll_interval);
        return false;
    }
    let elapsed = ctx
        .clock
        .monotonic_ms()
        .saturating_sub(wait_started_mono_ms);
    let remaining = Duration::from_millis(timeout_ms.saturating_sub(elapsed));
    ctx.clock.sleep(ctx.poll_interval.min(remaining));
    ctx.clock
        .monotonic_ms()
        .saturating_sub(wait_started_mono_ms)
        >= timeout_ms
}

/// Classify one non-blocking lock attempt in `wait_for_lock_holder`:
/// - `Ok(())` -> `Ok(true)` (acquired)
/// - `Err(TryLockError::WouldBlock)` -> `Ok(false)` (contention; keep waiting)
/// - `Err(TryLockError::Error(e))` -> `Err(...)` (permanent/OS error; propagate immediately)
pub fn classify_wait_lock_attempt(res: Result<(), TryLockError>) -> Result<bool, String> {
    match res {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(format!("failed to acquire {TAKEOVER_LOCK_FILE}: {e}")),
    }
}

/// A window that got the lock on a retry after its deadline (it was suspended between
/// the clock check and the attempt) still times out. The daemon waits without a deadline.
fn window_lock_deadline_passed(
    ctx: &TakeoverContext<'_>,
    wait_started_mono_ms: u64,
    timeout_ms: u64,
) -> bool {
    ctx.role == CallerRole::Window
        && ctx
            .clock
            .monotonic_ms()
            .saturating_sub(wait_started_mono_ms)
            >= timeout_ms
}

fn wait_for_lock_holder(
    ctx: &TakeoverContext<'_>,
    lock_file: &fs::File,
    lock_path: &Path,
) -> Result<TakeoverOutcome, String> {
    let wait_started_wall_ms = ctx.clock.now_ms();
    let wait_started_mono_ms = ctx.clock.monotonic_ms();
    let wait_started_at = ctx.clock.now_rfc3339();
    let timeout_ms = ctx.lock_wait_timeout.as_millis() as u64;

    loop {
        if let Some(rec) = read_takeover_record_strict(ctx.app_dir)?
            && record_is_fresh_for_waiter(&rec, wait_started_wall_ms, &wait_started_at)
        {
            match rec.state {
                // A fresh Done record is not taken on trust: the daemon decides it under
                // the lock now; a window keeps waiting for the lock it already polls
                // and decides in `run_locked` once it holds it (or times out).
                TakeoverState::Done if ctx.role == CallerRole::Daemon => {
                    return verify_registration_when_done_locked(ctx);
                }
                TakeoverState::Done => {}
                TakeoverState::Refused => {
                    return Ok(TakeoverOutcome {
                        state: TakeoverState::Refused,
                        reason: rec.reason,
                        detail: rec.detail,
                        registration: rec.registration,
                        migrated: false,
                        stopped_pids: Vec::new(),
                        undecryptable_rows: 0,
                    });
                }
                TakeoverState::Pending => {}
            }
        }

        // If the previous holder crashed and dropped the lock without writing a final state,
        // take over cleanly rather than waiting forever. Retry ONLY lock contention
        // (`WouldBlock`) and propagate any permanent OS error immediately.
        if classify_wait_lock_attempt(lock_file.try_lock())? {
            if window_lock_deadline_passed(ctx, wait_started_mono_ms, timeout_ms) {
                let _ = lock_file.unlock();
                return Ok(lock_timeout_outcome());
            }
            if !lock_file_still_linked(lock_file, lock_path)? {
                let _ = lock_file.unlock();
                return Err(lost_lock_error());
            }
            let res = run_locked(ctx, wait_started_mono_ms.saturating_add(timeout_ms));
            let _ = lock_file.unlock();
            return res;
        }

        let elapsed = ctx
            .clock
            .monotonic_ms()
            .saturating_sub(wait_started_mono_ms);
        if ctx.role == CallerRole::Window && elapsed >= timeout_ms {
            return Ok(lock_timeout_outcome());
        }
        if sleep_until_next_poll(ctx, wait_started_mono_ms, timeout_ms) {
            return Ok(lock_timeout_outcome());
        }
    }
}

/// A fresh install has no pre-3.0.0 data, so a carried-over environment setting
/// (`CASHPILOT_PROXIED_ONLY` with `proxiedOnly` unset) is written into its config on the
/// `Done` path instead of demoting it to a takeover that would refuse for a missing
/// pre-3.0.0 backup. `--check` reports the same setting as a planned change, with or
/// without a `config.json`, and one is created only when a setting must be saved. It
/// runs only once the folder is confirmed that fresh install (its `.client_id`, no
/// legacy database, no 1.x or 2.x markers). With no carried-over variable set nothing
/// can change and `config.json.lock` is not taken; otherwise the config is read and
/// written under that lock. A window waits for it only until its takeover deadline
/// (`deadline_mono_ms`, the end of its `.takeover.lock` wait), so the two waits together
/// stay within that one deadline. `Ok(false)` when the deadline passed.
fn apply_fresh_install_env_settings(
    ctx: &TakeoverContext<'_>,
    rec: &TakeoverRecord,
    deadline_mono_ms: u64,
) -> Result<bool, String> {
    if !rec.generation.as_ref().is_some_and(|g| g.fresh_install)
        || carry_over_env_into_config(&mut crate::config::DesktopConfig::default(), ctx.env)
            .is_empty()
    {
        return Ok(true);
    }
    let lock = |file: &fs::File| match ctx.role {
        CallerRole::Window => try_lock_until(
            file,
            Duration::from_millis(deadline_mono_ms.saturating_sub(ctx.clock.monotonic_ms())),
            &std::time::Instant::now,
            &std::thread::sleep,
        )
        .map_err(|e| format!("failed to lock config.json.lock: {e}")),
        CallerRole::Daemon => file
            .lock()
            .map(|()| true)
            .map_err(|e| format!("failed to lock config.json.lock: {e}")),
    };
    let written = crate::config::update_config(ctx.app_dir, &lock, |cfg, _| {
        detect_desktop_1x(ctx.app_dir, cfg).is_none()
            && cfg.legacy_timezone.is_empty()
            && !cfg.legacy_auto_update
            && !carry_over_env_into_config(cfg, ctx.env).is_empty()
    })?;
    Ok(written.is_some())
}

/// `deadline_mono_ms` is the window's takeover deadline on `ctx.clock`'s monotonic
/// clock: the end of its `.takeover.lock` wait. A lock taken under `.takeover.lock` is
/// waited for no longer than that.
fn run_locked(ctx: &TakeoverContext<'_>, deadline_mono_ms: u64) -> Result<TakeoverOutcome, String> {
    if erase_marker_present(ctx.app_dir) {
        return Ok(erasing_refusal_outcome(ctx.app_dir));
    }
    if let Some(out) = restore_in_progress_refusal(ctx.app_dir) {
        return Ok(out);
    }
    // Re-check state now that we hold the lock (in case the previous holder just finished).
    let mut helper_or_daemon_only_demotion = false;
    let mut done_demoted = false;
    if let Some(rec) = read_takeover_record_strict(ctx.app_dir)?
        && rec.state == TakeoverState::Done
    {
        done_demoted = true;
        // Every Done this path returns is decided here, under `.takeover.lock`: the
        // generation matches before the registration step and again after it.
        let mut registration = RegistrationStatus::Unchanged;
        let after_registration = match check_done_record_generation(ctx, &rec) {
            check @ (DoneGenerationCheck::Matches
            | DoneGenerationCheck::MatchesRefreshGeneration) => {
                if check == DoneGenerationCheck::MatchesRefreshGeneration {
                    persist_refreshed_done_generation(ctx, &rec);
                }
                if !apply_fresh_install_env_settings(ctx, &rec, deadline_mono_ms)? {
                    return Ok(lock_timeout_outcome());
                }
                let out = verify_registration_when_done(ctx, &rec, deadline_mono_ms)?;
                registration = out.registration;
                match confirm_done_generation(ctx, out)? {
                    Ok(out) => {
                        clear_leftovers_when_done(ctx.app_dir, &out);
                        return Ok(out);
                    }
                    Err(check) => check,
                }
            }
            other => other,
        };
        match after_registration {
            DoneGenerationCheck::Unknown(reason) => {
                return Ok(done_unverified_outcome(&reason, registration));
            }
            DoneGenerationCheck::HelperOrDaemonChanged => {
                helper_or_daemon_only_demotion = true;
            }
            DoneGenerationCheck::Changed
            | DoneGenerationCheck::Matches
            | DoneGenerationCheck::MatchesRefreshGeneration => {}
        }
    }

    // Step 2: Detect legacy (2.x or 1.x) install (under lock per Finding 15). A `Done`
    // folder demoted by a verified legacy helper or daemon signal is not a fresh install
    // even without legacy files: the 2.x registration still points at it, so it goes to
    // the R5-1 guard below instead of being recorded `fresh_install` again.
    if !helper_or_daemon_only_demotion && !has_legacy_install(ctx.app_dir) {
        // Persist `data/.client_id` (merged=true, no legacy hostname) BEFORE writing Done
        // so later 3.0 runtime writes to config.json, the DB, or native/state.json keep
        // the install on the Done fast path instead of triggering a legacy takeover.
        let _ = ClientIdentity::load_or_init(ctx.app_dir, None)?;
        let rec = TakeoverRecord {
            state: TakeoverState::Done,
            reason: "fresh_install".to_owned(),
            detail: String::new(),
            at: ctx.clock.now_rfc3339(),
            at_ms: Some(ctx.clock.now_ms()),
            registration: RegistrationStatus::Unchanged,
            generation: Some(capture_data_generation(ctx.app_dir, true)),
            undecryptable_rows: 0,
        };
        write_takeover_record(ctx.app_dir, &rec)?;
        // The new install is that fresh install: a carried-over setting `--check` plans
        // is saved now. If the config lock's deadline passes, the window is told
        // `lock_timeout`, as on the `Done` path; the record stays, so the next launch
        // saves the setting without asking for a legacy backup.
        if !apply_fresh_install_env_settings(ctx, &rec, deadline_mono_ms)? {
            return Ok(lock_timeout_outcome());
        }
        return Ok(TakeoverOutcome {
            state: TakeoverState::Done,
            reason: rec.reason,
            detail: rec.detail,
            registration: RegistrationStatus::Unchanged,
            migrated: false,
            stopped_pids: Vec::new(),
            undecryptable_rows: 0,
        });
    }

    // R5-1 defence in depth: when a `fresh_install` Done record is demoted ONLY by a
    // helper or daemon signal and no valid pre-3.0.0 backup exists, refuse BEFORE any
    // stop and WITHOUT overwriting the existing Done record so a transient or false-positive
    // signal can never leave the install permanently refused.
    //
    // Explicit user-confirmed recovery ("Continue without a backup"): only when the caller
    // supplies a valid [`BackupMissingConsent`] naming what is lost do we record an
    // auditable consent entry in `<appDir>/data/takeover.log` and allow demotion to stop
    // helpers and proceed.
    let mut consented_without_backup = false;
    if helper_or_daemon_only_demotion {
        match inspect_pre_300_backup_with_manifest(ctx.app_dir) {
            (BackupState::Complete, verified) => {
                let covered = match &verified {
                    Some(manifest) => {
                        check_verified_backup_covers_live_accounts_db(ctx.app_dir, manifest)
                    }
                    None => Err("the verified pre-3.0.0 backup manifest is missing".to_owned()),
                };
                if let Err(msg) = covered {
                    return Ok(TakeoverOutcome {
                        state: TakeoverState::Refused,
                        reason: "corrupt_backup".to_owned(),
                        detail: with_backup_way_out(ctx, msg),
                        registration: RegistrationStatus::Unchanged,
                        migrated: false,
                        stopped_pids: Vec::new(),
                        undecryptable_rows: 0,
                    });
                }
            }
            (
                BackupState::Absent
                | BackupState::IncompleteNoManifest
                | BackupState::Unverified(_),
                _,
            ) => {
                if ctx.role == CallerRole::Window
                    && let Some(consent) = ctx.backup_missing_consent.as_ref()
                    && consent.is_valid()
                {
                    if let Err(err) = append_takeover_consent_log(ctx, consent) {
                        return Ok(TakeoverOutcome {
                            state: TakeoverState::Refused,
                            reason: "consent_log_error".to_owned(),
                            detail: format!(
                                "could not durably record backup-missing consent before stopping helpers: {err}"
                            ),
                            registration: RegistrationStatus::Unchanged,
                            migrated: false,
                            stopped_pids: Vec::new(),
                            undecryptable_rows: 0,
                        });
                    }
                    consented_without_backup = true;
                } else {
                    return Ok(TakeoverOutcome {
                        state: TakeoverState::Refused,
                        reason: "backup_missing".to_owned(),
                        detail:
                            "complete backups/pre-3.0.0/ with manifest.json is required before takeover; turn off the background helper in the old CashPilot version, then open CashPilot again"
                                .to_owned(),
                        registration: RegistrationStatus::Unchanged,
                        migrated: false,
                        stopped_pids: Vec::new(),
                        undecryptable_rows: 0,
                    });
                }
            }
            (BackupState::CorruptManifest(msg), _) => {
                return Ok(TakeoverOutcome {
                    state: TakeoverState::Refused,
                    reason: "corrupt_backup".to_owned(),
                    detail: with_backup_way_out(ctx, msg),
                    registration: RegistrationStatus::Unchanged,
                    migrated: false,
                    stopped_pids: Vec::new(),
                    undecryptable_rows: 0,
                });
            }
        }
    }

    // Step 5a: the helper registration is one per OS account. Hold the account-wide
    // registration lock from here, before the `Pending` record, through the ownership
    // decision (Step 5b), the fence (Step 5c) and the rewrite (Step 8), so another
    // folder's takeover cannot replace the registration after this folder proved it
    // serves this folder. Taken before `Pending` so a timeout leaves `takeover.json` as
    // it was; only this process's entry in `3x-processes.json` stays behind (Step 0
    // writes it on every launch; nothing removes it on exit, and a later launch prunes
    // it once the PID is gone or its start time no longer matches).
    let Some(_registration_lock) = acquire_registration_lock(ctx, deadline_mono_ms)? else {
        return Ok(lock_timeout_outcome());
    };

    // A `Done` record says that this version has used the data. `Pending` replaces it below,
    // so what it says about the data is kept first.
    if done_demoted {
        write_data_change(ctx.app_dir, DataChange::UsedByThisVersion)?;
    }

    // Finding 6: Write `pending` IMMEDIATELY upon taking the lock so any concurrent
    // waiter never mistakes a stale `refused` record from an earlier run as final.
    write_takeover_record(
        ctx.app_dir,
        &TakeoverRecord {
            state: TakeoverState::Pending,
            reason: "in_progress".to_owned(),
            detail: String::new(),
            at: ctx.clock.now_rfc3339(),
            at_ms: Some(ctx.clock.now_ms()),
            registration: RegistrationStatus::Unchanged,
            generation: None,
            undecryptable_rows: 0,
        },
    )?;

    // Step 4b: `.migrate.lock` serialises this takeover with a pre-3.0.0 restore, which
    // takes the same lock before it reads or writes the folder
    // (`cashpilot_backup::restore_backup`). It is taken for every takeover, before Step 4
    // reads `config.json` and Step 5 reads the backup or the Accounts database, and held
    // to the end, so a restore can never swap files while this takeover checks or
    // migrates them. Nothing is stopped yet.
    let migrate_lock = match cashpilot_backup::MigrateLock::try_acquire(ctx.app_dir) {
        Ok(lock) => lock,
        Err(cashpilot_backup::PreUpgradeError::LockHeld) => {
            return refuse(
                ctx,
                "restore_in_progress",
                "a pre-3.0.0 restore or backup holds .migrate.lock; reopen CashPilot 4.0 once it has finished"
                    .to_owned(),
                Vec::new(),
            );
        }
        Err(e) => {
            return refuse(
                ctx,
                "backup_failed",
                format!("cannot take .migrate.lock: {e}"),
                Vec::new(),
            );
        }
    };

    // Step 4: Preflight. Nothing is written here except `data/takeover.json` on refusal.
    if let Some(refusal) = step_preflight(ctx)? {
        return Ok(refusal);
    }

    // Step 5: Backup verification (c1b checks only; never overwrites a manifest). The
    // Accounts database is observed once before the coverage check and once after it:
    // 2.x may still be running, and a database that appears or is replaced in between
    // is not the one the check passed.
    let accounts_db = ctx.app_dir.join("data").join(DATABASE_NAME);
    let accounts_db_seen = match observe_accounts_db(&accounts_db) {
        Ok(seen) => seen,
        Err(msg) => return refuse(ctx, "corrupt_backup", msg, Vec::new()),
    };
    let data_change = match read_data_change(ctx.app_dir) {
        Ok(change) => change,
        Err(msg) => return refuse(ctx, "migration_failed", msg, Vec::new()),
    };
    // Once Step 7 has started, the only way is forward. A snapshot written now would hold
    // data this version may have changed, under the name of the 2.x backup.
    let migration_started = matches!(
        data_change,
        Some(DataChange::MigrationStarted | DataChange::MigrationStartedWithoutBackup)
    );
    if !migration_started && let Err(msg) = settle_unverified_snapshot(ctx.app_dir) {
        return refuse(
            ctx,
            "corrupt_backup",
            with_backup_way_out(ctx, msg),
            Vec::new(),
        );
    }
    // A marker beside the backup Step 7 started from is one a power loss brought back. It
    // must not outlive this takeover: a later one would discard the only 2.x backup.
    if data_change == Some(DataChange::MigrationStarted)
        && matches!(
            crate::upgrade::inspect_pre_300_backup(ctx.app_dir),
            BackupState::Complete
        )
    {
        let _ = clear_snapshot_verification_marker(ctx.app_dir);
    }
    // Coverage is decided from the manifest the inspection verified, never a second read.
    // With no complete snapshot yet, Step 6b writes it once the old helper is stopped
    // (c2); this step only checks there is room for it and for its restore check.
    let mut write_snapshot = false;
    let mut backed_up = true;
    let coverage = match inspect_pre_300_backup_with_manifest(ctx.app_dir) {
        (BackupState::Complete, verified) => {
            #[cfg(any(test, feature = "fault-injection"))]
            if ctx.fault == TakeoverFault::BackupManifestSwappedAfterInspection {
                fault_swap_manifest_to_list_accounts_db(ctx.app_dir)?;
            }
            let covered = match &verified {
                Some(manifest) => {
                    check_verified_backup_covers_live_accounts_db(ctx.app_dir, manifest)
                }
                None => Err("the verified pre-3.0.0 backup manifest is missing".to_owned()),
            };
            match covered {
                Ok(coverage) => coverage,
                Err(msg) => {
                    return refuse(
                        ctx,
                        "corrupt_backup",
                        with_backup_way_out(ctx, msg),
                        Vec::new(),
                    );
                }
            }
        }
        // Step 7 started without a backup: whatever is there now protects nothing.
        (BackupState::CorruptManifest(_), _)
            if data_change == Some(DataChange::MigrationStartedWithoutBackup) =>
        {
            backed_up = false;
            AccountsDbCoverage::InSnapshot
        }
        (
            BackupState::Absent | BackupState::IncompleteNoManifest | BackupState::Unverified(_),
            _,
        ) => {
            if consented_without_backup || migration_started {
                // User explicitly confirmed "Continue without a backup" (R5-1), or Step 7
                // has started: proceed without staging a pre-3.0.0 snapshot.
                backed_up = false;
                AccountsDbCoverage::InSnapshot
            } else {
                if let Err(msg) = check_room_for_final_snapshot(ctx) {
                    return refuse(ctx, "insufficient_disk_space", msg, Vec::new());
                }
                write_snapshot = true;
                // Decided again by Step 6b from the snapshot it writes.
                AccountsDbCoverage::InSnapshot
            }
        }
        (BackupState::CorruptManifest(msg), _) => {
            return refuse(
                ctx,
                "corrupt_backup",
                with_backup_way_out(ctx, msg),
                Vec::new(),
            );
        }
    };

    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::AccountsDbAppearsAfterBackupCheck {
        fault_create_accounts_db_with_row(&accounts_db)?;
    }
    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::AccountsDbFilledAfterBackupCheck {
        crate::upgrade::fault_2x_creates_accounts_db(&ctx.app_dir.join("data"))?;
    }
    match observe_accounts_db(&accounts_db) {
        Ok(after) if after == accounts_db_seen => {}
        Ok(_) => {
            return refuse(
                ctx,
                "corrupt_backup",
                format!(
                    "the Accounts database {} changed while the pre-3.0.0 backup was checked; refusing to migrate it",
                    accounts_db.display()
                ),
                Vec::new(),
            );
        }
        Err(msg) => return refuse(ctx, "corrupt_backup", msg, Vec::new()),
    }
    // Whether the Accounts database existed when Step 5 checked the snapshot covers it.
    let mut accounts_db_existed = accounts_db_seen.is_some();
    // Step 5 admitted the database only because it held no rows: Step 7 must find it
    // still empty under the migration's writer lock before it binds the marker.
    let mut admitted_empty = coverage == AccountsDbCoverage::PendingAndEmpty;
    let mut accounts_db_seen = accounts_db_seen;

    // Step 5b: Prepare and validate the registration rewrite BEFORE stopping any old helper
    // so a malformed plist or missing HOME fails cleanly while the old helper is still alive.
    // A registration that serves another folder belongs to another install: it is neither
    // ours to rewrite nor "no registration", so Step 5c must not fence its job either.
    // `registration_on_disk` is the plist, unit or task itself; the helper record alone
    // also counts as a registration for the rewrite and process identification, but
    // not for the fence: with no plist, only the unregistered fence records that an
    // unloaded job's replacement must name this folder.
    let (has_registration, registration_on_disk, serves_another_folder) = match (
        ctx.registrar.registered_exe(),
        read_helper_record_strict(ctx.app_dir),
    ) {
        (Ok(reg), Ok(rec)) => match registration_serves_another_folder(ctx, reg.as_deref()) {
            Ok(true) => (false, false, true),
            Ok(false) => (reg.is_some() || rec.is_some(), reg.is_some(), false),
            Err(e) => return refuse(ctx, "old_helper_alive", e, Vec::new()),
        },
        (Err(e), _) | (_, Err(e)) => {
            return refuse(ctx, "old_helper_alive", e, Vec::new());
        }
    };
    let replacement_args = if has_registration {
        match replacement_helper_args(ctx) {
            Ok(args) => args,
            Err(e) => return refuse(ctx, "registration_failed", e, Vec::new()),
        }
    } else {
        helper_args(ctx.custom_data_dir)
    };
    if has_registration {
        let args = &replacement_args;
        if let Err(err) = ctx.registrar.prepare_rewrite(ctx.own_exe, args) {
            return refuse(ctx, "registration_failed", err, Vec::new());
        }
    }

    // Step 5b': run the pre-stop scan now, before Step 5c changes the registration, so
    // an open legacy window refuses with the old install untouched. Step 6 scans again.
    if let Err((reason, detail, pids)) = scan_old_helpers(ctx) {
        return refuse(ctx, &reason, detail, pids);
    }

    // Step 5c: Fence the OS supervisor. From here on a supervisor start (KeepAlive,
    // Restart=always, RestartOnFailure) runs our executable, which waits for this lock.
    // On macOS nothing runs until Step 8 loads the plist the fence wrote, and a login
    // before then loads that plist, not the legacy one. A failure here
    // refuses with nothing stopped and nothing migrated. The launch authority of a
    // registration that serves another folder is another install's live helper: leave it
    // alone (on macOS the unregistered fence would `launchctl bootout` it).
    // A job unloaded by an earlier run that stopped before Step 8 still needs its
    // replacement.
    let intent_path = ctx
        .app_dir
        .join(TAKEOVER_RUN_DIR)
        .join(REPLACE_UNLOADED_JOB_FILE);
    let owed_replacement = match intent_path.try_exists() {
        Ok(owed) => owed,
        Err(e) => {
            return refuse(
                ctx,
                "registration_failed",
                format!("cannot read {}: {e}", intent_path.display()),
                Vec::new(),
            );
        }
    };
    let mut unregistered_job_unloaded = false;
    if has_registration
        && !serves_another_folder
        && let Err(err) = record_fenced_from(ctx)
    {
        return refuse(ctx, "old_helper_alive", err, Vec::new());
    }
    let before_fence = registration_snapshot(ctx);
    // Capture or reload the durable pre-fence rollback state BEFORE Step 5c touches
    // launch authority (D12). If a prior attempt left `fence-rollback.json` after a
    // partial fence, preserve that original authority instead of overwriting it.
    let mut rollback_state = if !serves_another_folder {
        match read_fence_rollback_state(ctx.app_dir) {
            Ok(Some(saved)) => saved,
            Ok(None) => match ctx.registrar.capture_rollback_state() {
                Ok(captured) => captured,
                Err(err) => {
                    return refuse(
                        ctx,
                        "registration_failed",
                        format!(
                            "cannot capture prior helper launch authority before fencing: {err}"
                        ),
                        Vec::new(),
                    );
                }
            },
            Err(err) => {
                return refuse(
                    ctx,
                    "registration_failed",
                    format!("cannot read prior fence rollback state: {err}"),
                    Vec::new(),
                );
            }
        }
    } else {
        FenceRollbackState::default()
    };

    // On macOS, a loaded job with NO plist on disk cannot be re-bootstrapped if Step 6b
    // snapshot creation fails after unloading it; refuse BEFORE unloading when a snapshot
    // is still required (D12).
    if write_snapshot
        && !serves_another_folder
        && !registration_on_disk
        && !rollback_state.had_registration
        && rollback_state.prior_job_loaded
    {
        return refuse(
            ctx,
            "registration_failed",
            "a background helper job is loaded with no registration file on disk, so its launch authority could not be restored if pre-3.0.0 backup creation fails; refusing before unloading it; log out of this account and in again, then open CashPilot again".to_owned(),
            Vec::new(),
        );
    }

    // Persist the rollback obligation before touching launch authority. A systemd
    // daemon-reload can fail after the unit file was written, leaving an identical
    // retry to report `Unchanged`; the marker must still force rollback later.
    if !serves_another_folder
        && (registration_on_disk
            || rollback_state.had_registration
            || rollback_state.prior_service_active
            || rollback_state.prior_job_loaded)
    {
        rollback_state.fence_pending = true;
        if let Err(err) = write_fence_rollback_state(ctx.app_dir, &rollback_state) {
            return refuse(ctx, "registration_failed", err, Vec::new());
        }
    }

    let mut fenced_unloaded_job = false;
    let fenced = if serves_another_folder {
        if let Err(err) = ctx
            .registrar
            .check_loaded_job_leaves_this_folder(ctx.own_exe)
        {
            return refuse(
                ctx,
                "old_helper_alive",
                format!(
                    "the background helper registration serves another folder, but the helper job launchd has loaded may still serve this one: {err}"
                ),
                Vec::new(),
            );
        }
        RewriteResult::Unchanged
    } else if registration_on_disk {
        match ctx
            .registrar
            .fence_launch_authority_detailed(ctx.own_exe, &replacement_args)
        {
            Ok((result, unloaded)) => {
                fenced_unloaded_job = unloaded;
                if unloaded {
                    rollback_state.unloaded_job = true;
                    if let Err(err) = write_fence_rollback_state(ctx.app_dir, &rollback_state) {
                        let status = if result == RewriteResult::Rewritten {
                            RegistrationStatus::Rewritten
                        } else {
                            RegistrationStatus::Unchanged
                        };
                        return refuse_with(
                            ctx,
                            "registration_failed",
                            err,
                            Vec::new(),
                            published_status(ctx, &before_fence, status),
                        );
                    }
                }
                result
            }
            Err(err) => {
                return refuse_with(
                    ctx,
                    "registration_failed",
                    format!(
                        "could not take the background helper registration from the old version before stopping it: {err}"
                    ),
                    Vec::new(),
                    published_status(ctx, &before_fence, RegistrationStatus::Unchanged),
                );
            }
        }
    } else {
        // The intent is written after the job is verified and before it is unloaded.
        let record_intent = || {
            write_private_atomic(&intent_path, b"")
                .map_err(|e| format!("cannot write {}: {e}", intent_path.display()))
        };
        match ctx
            .registrar
            .fence_unregistered_launch_authority(ctx.own_exe, &record_intent)
        {
            Ok(unloaded) => {
                unregistered_job_unloaded = unloaded || owed_replacement;
                if unloaded {
                    rollback_state.unloaded_job = true;
                    if let Err(err) = write_fence_rollback_state(ctx.app_dir, &rollback_state) {
                        return refuse_with(
                            ctx,
                            "registration_failed",
                            err,
                            Vec::new(),
                            published_status(ctx, &before_fence, RegistrationStatus::Unchanged),
                        );
                    }
                }
            }
            Err(err) => {
                return refuse(
                    ctx,
                    "registration_failed",
                    format!(
                        "could not take the background helper launch authority from the old version before stopping it: {err}"
                    ),
                    Vec::new(),
                );
            }
        }
        RewriteResult::Unchanged
    };

    // A fence that already rewrote the registration stays rewritten: every refusal
    // from here on reports it, so a waiter is not told the registration is unchanged.
    let fence_status = if fenced == RewriteResult::Rewritten {
        RegistrationStatus::Rewritten
    } else {
        RegistrationStatus::Unchanged
    };

    #[cfg(any(test, feature = "fault-injection"))]
    let _ = crate::fault::reached("fenced");
    // Step 6: Stop old helper process(es) — and ONLY unrecorded same-path processes
    // started strictly before us. Never calls systemctl stop or schtasks /end.
    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::CommitAtFenceBoundary {
        // Simulate a still-running old helper committing a row to the SQLite DB at the
        // fence/stop boundary (just before Step 6 stops it). Because Step 6b takes the
        // snapshot strictly AFTER writer quiescence, the snapshot MUST capture this commit.
        let conn =
            rusqlite::Connection::open(&accounts_db).map_err(|e| format!("fault open db: {e}"))?;
        conn.execute(
            "INSERT INTO runtime_events(slug, event, detail, created_at) \
             VALUES ('d12', 'boundary_commit', 'committed-at-fence-boundary', '2026-12-20T19:00:00Z')",
            [],
        )
        .map_err(|e| format!("fault insert row: {e}"))?;
    }
    let stopped_pids = match step_stop_old_helpers(ctx) {
        Ok(pids) => pids,
        Err((reason, detail, pids)) => {
            return refuse_with(ctx, &reason, detail, pids, fence_status);
        }
    };
    #[cfg(any(test, feature = "fault-injection"))]
    let _ = crate::fault::reached("helpers stopped");
    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::AccountsDbReplacedDuringStop {
        let aside = accounts_db.with_extension("db.replaced");
        fs::rename(&accounts_db, &aside).map_err(|e| format!("fault: {e}"))?;
        fs::copy(&aside, &accounts_db).map_err(|e| format!("fault: {e}"))?;
    }

    // Step 6b (c2): write the final pre-3.0.0 snapshot now that no old helper can write the
    // folder, verify it restores, and decide coverage from it, under the `.migrate.lock`
    // Step 4b took. Strictly AFTER Step 5c + Step 6 (writer quiescence); on failure, roll
    // back the Step 5c fence so the old registration and service are restored cleanly (D12).
    if write_snapshot {
        match write_and_check_final_snapshot(ctx, &migrate_lock, &accounts_db) {
            Ok((seen, coverage)) => {
                accounts_db_existed = seen.is_some();
                admitted_empty = coverage == AccountsDbCoverage::PendingAndEmpty;
                accounts_db_seen = seen;
            }
            Err((reason, mut detail, snapshot_invalidated)) => {
                let needs_rollback = fenced == RewriteResult::Rewritten
                    || fenced_unloaded_job
                    || unregistered_job_unloaded
                    || rollback_state.unloaded_job
                    || rollback_state.fence_pending;
                let final_status = if data_change.is_some() {
                    detail.push_str(
                        "; the old background helper stays off because this version may already have changed the data; open CashPilot again to continue",
                    );
                    published_status(ctx, &before_fence, fence_status)
                } else if !snapshot_invalidated {
                    detail.push_str(
                        "; leaving helper fenced because the failed snapshot could not be durably invalidated; open CashPilot again to continue",
                    );
                    published_status(ctx, &before_fence, fence_status)
                } else if needs_rollback {
                    match ctx.registrar.rollback_fence(&rollback_state) {
                        Ok(true) => {
                            #[cfg(any(test, feature = "fault-injection"))]
                            let _ = crate::fault::reached("rolled back");
                            let _ = fs::remove_file(
                                ctx.app_dir.join(TAKEOVER_RUN_DIR).join(FENCED_FROM_FILE),
                            );
                            let _ = fs::remove_file(
                                ctx.app_dir.join(TAKEOVER_RUN_DIR).join(FENCE_ROLLBACK_FILE),
                            );
                            if unregistered_job_unloaded {
                                let _ = fs::remove_file(&intent_path);
                            }
                            RegistrationStatus::Unchanged
                        }
                        Ok(false) => {
                            detail.push_str(
                                "; prior helper launch authority could not be restored automatically",
                            );
                            published_status(ctx, &before_fence, fence_status)
                        }
                        Err(rb_err) => {
                            detail.push_str(&format!(
                                "; rollback of fenced helper registration failed: {rb_err}"
                            ));
                            published_status(ctx, &before_fence, fence_status)
                        }
                    }
                } else {
                    fence_status
                };
                return refuse_with(ctx, reason, detail, stopped_pids, final_status);
            }
        }
    }

    // Step 7a: a database Step 7 is about to create is marked pending as this takeover's
    // own; right after Step 7 the marker is bound to the file Step 7 created, or removed.
    // One that appeared since Step 5 was not checked against the snapshot: refuse before
    // migrating it.
    if !accounts_db_existed {
        let created_marker = accounts_db_created_marker_path(ctx.app_dir);
        let marked = match fs::symlink_metadata(&accounts_db) {
            Err(e) if e.kind() == ErrorKind::NotFound => write_private_atomic(&created_marker, b"")
                .map_err(|e| format!("cannot write {}: {e}", created_marker.display())),
            Ok(_) => Err(format!(
                "the Accounts database {} appeared after the pre-3.0.0 backup was checked; refusing to migrate it",
                accounts_db.display()
            )),
            Err(e) => Err(format!("cannot stat {}: {e}", accounts_db.display())),
        };
        if let Err(err) = marked {
            return refuse_with(ctx, "corrupt_backup", err, stopped_pids, fence_status);
        }
    } else if let Some(checked) = &accounts_db_seen {
        // Step 7 must open exactly the file the coverage check passed.
        let same = match observe_accounts_db(&accounts_db) {
            Ok(Some(live)) if &live == checked => Ok(()),
            Ok(_) => Err(format!(
                "the Accounts database {} was replaced after the pre-3.0.0 backup was checked; refusing to migrate it",
                accounts_db.display()
            )),
            Err(msg) => Err(msg),
        };
        if let Err(err) = same {
            return refuse_with(ctx, "corrupt_backup", err, stopped_pids, fence_status);
        }
    }

    // The first write to the user's data is next: from here on no attempt may give control
    // back to the old helper, also one that starts after a crash or a power loss.
    let started = if backed_up {
        DataChange::MigrationStarted
    } else {
        DataChange::MigrationStartedWithoutBackup
    };
    if data_change != Some(started)
        && let Err(err) = write_data_change(ctx.app_dir, started)
    {
        return refuse_with(ctx, "migration_failed", err, stopped_pids, fence_status);
    }

    // Step 7: Migrate under lock (idempotent). Step 7a observed only the path: the file
    // Step 7 opens is checked again on its open connection, before anything is written
    // to it, against what Step 5 observed. A pending marker is then bound to the
    // database Step 7 opened and checked, or removed if Step 7 opened none and none
    // exists, so it never stands for a database 2.x or a restore puts there later.
    let opened: std::cell::RefCell<Option<AccountsDbIdentity>> = std::cell::RefCell::new(None);
    let unchecked: std::cell::RefCell<Option<String>> = std::cell::RefCell::new(None);
    #[cfg(any(test, feature = "fault-injection"))]
    let fail_after_mark = ctx.fault == TakeoverFault::AccountsDbCreatedStopsAfterMark;
    #[cfg(not(any(test, feature = "fault-injection")))]
    let fail_after_mark = false;
    let check_opened_db = |conn: &rusqlite::Connection| match check_opened_accounts_db(
        &accounts_db,
        accounts_db_seen.as_ref(),
        conn,
        fail_after_mark,
    ) {
        Ok(identity) => {
            *opened.borrow_mut() = Some(identity);
            Ok(())
        }
        Err(err) => {
            *unchecked.borrow_mut() = Some(err.clone());
            Err(err)
        }
    };
    let check_under_write_lock = |conn: &rusqlite::Connection| {
        if !admitted_empty {
            return Ok(());
        }
        let err = match connection_holds_no_rows(conn, &accounts_db) {
            Ok(true) => return Ok(()),
            Ok(false) => format!(
                "the Accounts database {} held no rows when the pre-3.0.0 backup was checked, but it holds rows now and the backup does not cover it; refusing to migrate it",
                accounts_db.display()
            ),
            Err(e) => e,
        };
        // Nothing was committed: bind no marker to this file.
        opened.borrow_mut().take();
        *unchecked.borrow_mut() = Some(err.clone());
        Err(err)
    };
    let migrated = step_migrate(ctx, &check_opened_db, &check_under_write_lock);
    let settled = settle_accounts_db_created_marker(ctx.app_dir, opened.borrow().as_ref());
    if let Some(err) = unchecked.take() {
        let err = match settled {
            Ok(()) => err,
            Err(settle_err) => format!("{err}; {settle_err}"),
        };
        return refuse_with(ctx, "corrupt_backup", err, stopped_pids, fence_status);
    }
    let undecryptable_rows = match migrated {
        Ok(count) => count,
        Err(err) => {
            #[cfg(any(test, feature = "fault-injection"))]
            if ctx.fault == TakeoverFault::AfterMigrate {
                return Err(err);
            }
            // A marker that could not be settled stays pending, which exempts only a
            // database that holds no rows.
            let err = match settled {
                Ok(()) => err,
                Err(settle_err) => format!("{err}; {settle_err}"),
            };
            return refuse_with(ctx, "migration_failed", err, stopped_pids, fence_status);
        }
    };
    if let Err(err) = settled {
        // Never reach Done with a pending marker: the retry binds it.
        return refuse_with(
            ctx,
            "migration_failed",
            format!("cannot record the Accounts database this takeover created: {err}"),
            stopped_pids,
            fence_status,
        );
    }

    #[cfg(any(test, feature = "fault-injection"))]
    let _ = crate::fault::reached("migrated");
    // Step 8: Rewrite registration on disk without stopping/restarting the job.
    let before_rewrite = registration_snapshot(ctx);
    let (registration, installed) = match step_rewrite_registration(ctx, unregistered_job_unloaded)
    {
        Ok((_, installed)) if fenced == RewriteResult::Rewritten => {
            (RegistrationStatus::Rewritten, installed)
        }
        Ok(result) => result,
        Err(err) => {
            #[cfg(any(test, feature = "fault-injection"))]
            if ctx.fault == TakeoverFault::AfterRegistrationRewrite {
                return Err(err);
            }
            // A plist or unit written before its activation failed is published:
            // report it, and keep the refusal so the next launch retries.
            let status = published_status(ctx, &before_rewrite, fence_status);
            return refuse_with(ctx, "registration_failed", err, stopped_pids, status);
        }
    };
    #[cfg(any(test, feature = "fault-injection"))]
    let _ = crate::fault::reached("registration rewritten");
    // A replacement owed is cleared only once this folder's registration is installed.
    // When another folder's registration holds the account's job, it stays owed: the
    // `Done` path installs it once that registration is gone.
    let replacement_pending = (unregistered_job_unloaded || owed_replacement) && !installed;
    if !replacement_pending {
        let _ = fs::remove_file(&intent_path);
    }

    // Step 9: Done, only for the file Step 7 migrated: a restore or sync may have put
    // another file at the path since. Keep any registration status already earned.
    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::AccountsDbReplacedBeforeDone {
        crate::upgrade::fault_replace_accounts_db(&accounts_db)?;
    }
    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::AccountsDbRowAddedBeforeDone {
        let conn = rusqlite::Connection::open(&accounts_db).map_err(|e| format!("fault: {e}"))?;
        conn.execute(
            "INSERT INTO earnings(platform,balance,currency,created_at) VALUES ('p',2,'USD','then')",
            [],
        )
        .map_err(|e| format!("fault: {e}"))?;
    }
    let migrated_db = opened.borrow().clone();
    if let Some(migrated_db) = migrated_db {
        match observe_accounts_db(&accounts_db) {
            Ok(Some(live)) if live == migrated_db => {}
            Ok(_) => {
                return refuse_with(
                    ctx,
                    "corrupt_backup",
                    format!(
                        "the Accounts database {} changed after Step 7 migrated it; refusing to report the takeover done",
                        accounts_db.display()
                    ),
                    stopped_pids,
                    registration,
                );
            }
            Err(msg) => return refuse_with(ctx, "corrupt_backup", msg, stopped_pids, registration),
        }
    }
    // A database admitted only because it was empty is checked again before Done, as
    // under the writer lock in Step 7, and SQLite's writer lock is held from that check
    // until `Done` is written. Migrating an empty database writes schema only (the seed
    // derives rows from existing rows), so any row is one a writer added after the
    // migration, and the backup does not cover it. A write committed after the lock is
    // released follows `Done`: it is ordinary use of a database this takeover owns.
    let done_writer_lock = if admitted_empty {
        match hold_admitted_empty_db_for_done(&accounts_db, opened.borrow().as_ref()) {
            Ok(conn) => Some(conn),
            Err(err) => return refuse_with(ctx, "corrupt_backup", err, stopped_pids, registration),
        }
    } else {
        None
    };
    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::AccountsDbWriteWhileDoneIsPublished {
        fault_try_add_accounts_row_without_waiting(&accounts_db);
    }
    let mut notes = Vec::new();
    if undecryptable_rows > 0 {
        notes.push(format!(
            "preserved {undecryptable_rows} undecryptable row(s) verbatim"
        ));
    }
    if replacement_pending {
        notes.push(REPLACEMENT_PENDING_DETAIL.to_owned());
    }
    let detail = notes.join("; ");
    let done_rec = TakeoverRecord {
        state: TakeoverState::Done,
        reason: "ok".to_owned(),
        detail,
        at: ctx.clock.now_rfc3339(),
        at_ms: Some(ctx.clock.now_ms()),
        registration,
        generation: Some(capture_data_generation(ctx.app_dir, false)),
        undecryptable_rows,
    };
    write_takeover_record(ctx.app_dir, &done_rec)?;
    // `Done` is durable: release the writer lock. Nothing was written to the database.
    if let Some(conn) = done_writer_lock {
        let _ = conn.execute_batch("ROLLBACK");
        drop(conn);
    }
    #[cfg(any(test, feature = "fault-injection"))]
    let _ = crate::fault::reached("done");
    remove_run_state(ctx.app_dir);

    Ok(TakeoverOutcome {
        state: TakeoverState::Done,
        reason: done_rec.reason,
        detail: done_rec.detail,
        registration,
        migrated: true,
        stopped_pids,
        undecryptable_rows,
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
        Ok((cfg, _)) => {
            // Without config.json, `cfg` is empty and only the 1.x pairing files count.
            if let Some(reason) = detect_desktop_1x(ctx.app_dir, &cfg) {
                return Ok(Some(refuse(ctx, "desktop_1x", reason, Vec::new())?));
            }
        }
    }

    // 4b2. Validate any existing `data/.client_id` UNDER the lock before stopping helpers (#54).
    if let Err(err) = ClientIdentity::validate_existing(ctx.app_dir) {
        return Ok(Some(refuse(ctx, "invalid_client_id", err, Vec::new())?));
    }

    // 4c. Real free disk space check (Finding 13: fail closed on query error or low space).
    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::InsufficientDiskSpace {
        return Ok(Some(refuse(
            ctx,
            "insufficient_disk_space",
            "insufficient free disk space for Desktop takeover".to_owned(),
            Vec::new(),
        )?));
    }
    let required = required_takeover_disk_bytes(ctx.app_dir);
    let available = match &ctx.free_disk_bytes_override {
        Some(Ok(v)) => Ok(*v),
        Some(Err(e)) => Err(e.clone()),
        None => available_disk_space(ctx.app_dir),
    };
    match available {
        Err(err) => {
            return Ok(Some(refuse(
                ctx,
                "insufficient_disk_space",
                format!("cannot verify free disk space: {err}"),
                Vec::new(),
            )?));
        }
        Ok(avail) if avail < required => {
            return Ok(Some(refuse(
                ctx,
                "insufficient_disk_space",
                format!(
                    "insufficient free disk space ({avail} bytes available, {required} bytes required)"
                ),
                Vec::new(),
            )?));
        }
        Ok(_) => {}
    }

    // 4d. No-mint rule + full-scan key verification (R4-1 / F4 ruling):
    // accept the key when zero ciphertexts exist OR ANY ciphertext in the full scan decrypts;
    // refuse only when zero decrypt and at least one ciphertext exists, BEFORE stopping helpers.
    // Uses the shared sidecar-free read-only snapshot (`open_db_readonly_without_sidecars`) so
    // daemon refusal and `--check` follow one consistent policy and never create `-shm` in live `data/`.
    let db_path = ctx.app_dir.join("data").join(DATABASE_NAME);
    let db_guard = if db_path.exists() {
        let guard = match open_db_readonly_without_sidecars(&db_path) {
            Ok(g) => g,
            Err(e) => {
                return Ok(Some(refuse(
                    ctx,
                    "database_unreadable",
                    format!("cannot open {}: {e}", db_path.display()),
                    Vec::new(),
                )?));
            }
        };
        if let Err(e) = Store::validate_accounts_readonly(guard.connection()) {
            return Ok(Some(refuse(
                ctx,
                "database_incompatible",
                format!("incompatible Desktop database: {e}"),
                Vec::new(),
            )?));
        }
        Some(guard)
    } else {
        None
    };

    if let Err(err) = preflight_master_key_full_scan(
        ctx.keychain,
        ctx.app_dir,
        db_guard.as_ref().map(|g| g.connection()),
    ) {
        return match err {
            VerifyKeyError::ScanFailed(e) => {
                let code = if db_guard.is_some() {
                    "database_query_failed"
                } else {
                    "native_state_unreadable"
                };
                Ok(Some(refuse(ctx, code, e, Vec::new())?))
            }
            // CARRIED E: Credential Manager 1312 is its own outcome, never "unreadable".
            VerifyKeyError::Key(e @ crate::keychain::MasterKeyError::NeedsSignedInSession(_)) => {
                Ok(Some(refuse(
                    ctx,
                    crate::keychain::NEEDS_SIGNED_IN_SESSION,
                    e.to_string(),
                    Vec::new(),
                )?))
            }
            VerifyKeyError::Key(e) => Ok(Some(refuse(
                ctx,
                "key_unreadable",
                e.to_string(),
                Vec::new(),
            )?)),
        };
    }

    Ok(None)
}

fn collect_target_exes(ctx: &TakeoverContext<'_>) -> Result<Vec<String>, String> {
    let mut targets = Vec::new();
    if !ctx.own_exe.trim().is_empty() {
        targets.push(ctx.own_exe.to_owned());
    }
    // A registration that serves another folder starts another install's helper, never
    // this folder's old one, so its executable is not a stop target.
    if let Some(reg_exe) = ctx.registrar.registered_exe()?
        && !reg_exe.trim().is_empty()
        && !matches_any_target(&reg_exe, &targets, ctx.os)
        && !registration_serves_another_folder(ctx, Some(&reg_exe))?
    {
        targets.push(reg_exe);
    }
    if let Some(rec) = read_helper_record_strict(ctx.app_dir)?
        && !rec.exe.trim().is_empty()
        && !matches_any_target(&rec.exe, &targets, ctx.os)
    {
        targets.push(rec.exe);
    }
    for exe in read_fenced_from(ctx.app_dir)? {
        if !exe.trim().is_empty() && !matches_any_target(&exe, &targets, ctx.os) {
            targets.push(exe);
        }
    }
    Ok(targets)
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

/// Persist every old helper executable before the fence rewrites the registration, so
/// a refusal and its retry still know which old helper to stop.
fn record_fenced_from(ctx: &TakeoverContext<'_>) -> Result<(), String> {
    let mut targets = collect_target_exes(ctx)?;
    targets.retain(|exe| !matches_any_target(exe, &[ctx.own_exe.to_owned()], ctx.os));
    let run_dir = ctx.app_dir.join(TAKEOVER_RUN_DIR);
    fs::create_dir_all(&run_dir)
        .map_err(|e| format!("failed to create {}: {e}", run_dir.display()))?;
    let bytes = serde_json::to_vec(&targets).map_err(|e| e.to_string())?;
    write_private_atomic(&run_dir.join(FENCED_FROM_FILE), &bytes)
        .map_err(|e| format!("failed to write {FENCED_FROM_FILE}: {e}"))
}

fn role_refusal_detail(ctx: &TakeoverContext<'_>, id: &ProcIdentity, pid: u32) -> String {
    match id.role {
        ObservedProcessRole::Window => match ctx.os {
            TargetOs::MacOs => format!(
                "a CashPilot window ({}) is still running (pid={pid}) and was not stopped; quit CashPilot 2.x (menu-bar icon → Quit, or ⌘Q), then reopen CashPilot 4.0",
                id.exe_path
            ),
            TargetOs::Windows => format!(
                "a CashPilot window ({}) is still running (pid={pid}) and was not stopped; quit CashPilot 2.x (system tray icon → Quit), then reopen CashPilot 4.0",
                id.exe_path
            ),
            TargetOs::Linux => format!(
                "a CashPilot window ({}) is still running (pid={pid}) and was not stopped; quit CashPilot 2.x, then reopen CashPilot 4.0",
                id.exe_path
            ),
        },
        ObservedProcessRole::Unknown => match ctx.os {
            TargetOs::Windows => format!(
                "cannot verify whether CashPilot process ({}, pid={pid}) is a window or a daemon; quit CashPilot 2.x (system tray icon → Quit) and any running CashPilot processes, then reopen CashPilot 4.0",
                id.exe_path
            ),
            _ => format!(
                "cannot verify whether CashPilot process ({}, pid={pid}) is a window or a daemon; quit any running CashPilot processes, then reopen CashPilot 4.0",
                id.exe_path
            ),
        },
        ObservedProcessRole::Other => format!(
            "another CashPilot process ({}) is still running (pid={pid}) and was not stopped; wait for it to finish or quit it, then reopen CashPilot 4.0",
            id.exe_path
        ),
        ObservedProcessRole::Daemon if !same_path(&id.exe_path, ctx.own_exe, ctx.os) => format!(
            "CashPilot 2.x helper ({}) is still running (pid={pid}) or was restarted by its supervisor; quit CashPilot 2.x, remove its login item / systemd unit / scheduled task for {}, then reopen CashPilot 4.0",
            id.exe_path, id.exe_path
        ),
        ObservedProcessRole::Daemon => format!(
            "an older CashPilot process ({}) is still running (pid={pid}) after stop; quit all running CashPilot processes, then reopen CashPilot 4.0",
            id.exe_path
        ),
    }
}

/// Which folder a live daemon serves. Only what is read from that process decides:
/// an explicit `--data-dir` in its `argv`; else its own environment, resolved the way
/// Go 2.4.0 `appDataDir` does (`helper_env_app_dir_for`); else, when its environment
/// cannot be read (always on Windows; Linux without access to `/proc/<pid>/environ`), a
/// `helper-version` record in this folder that names this exact process. Anything else
/// is `Unknown`, so takeover refuses rather than stops or skips it.
fn process_folder_match(
    ctx: &TakeoverContext<'_>,
    id: &ProcIdentity,
    pid: u32,
) -> TargetFolderMatch {
    let unknown = |why: String| {
        TargetFolderMatch::Unknown(format!(
            "cannot determine which data folder CashPilot helper ({}, pid={pid}) serves ({why}); quit it, then reopen CashPilot 4.0",
            id.exe_path
        ))
    };
    if !id.argv_known {
        return TargetFolderMatch::Unknown(format!(
            "cannot read command-line arguments of CashPilot process ({}, pid={pid}); quit any running CashPilot processes, then reopen CashPilot 4.0",
            id.exe_path
        ));
    }
    let folder = if let Some(proc_dir) = id.data_dir.as_deref() {
        if !crate::paths::is_absolute_for(ctx.os, proc_dir) {
            return unknown(format!("its --data-dir {proc_dir} is a relative path"));
        }
        PathBuf::from(proc_dir)
    } else if id.env_known {
        match crate::paths::helper_env_app_dir_for(ctx.os, &id.env_vars) {
            Ok(dir) => dir,
            Err(err) => return unknown(format!("its environment does not name one folder: {err}")),
        }
    } else {
        return match helper_record_names_process(ctx, pid, id) {
            Ok(true) => TargetFolderMatch::ThisFolder,
            Ok(false) => unknown(
                "its environment cannot be read and this folder's helper-version record does not name it"
                    .to_owned(),
            ),
            Err(err) => unknown(err),
        };
    };
    match compare_folders(&folder, ctx.app_dir, ctx.os) {
        FolderComparison::Same => TargetFolderMatch::ThisFolder,
        FolderComparison::Different => TargetFolderMatch::AnotherFolder,
        FolderComparison::Indeterminate(err) => unknown(format!(
            "cannot compare {} with {}: {err}",
            folder.display(),
            ctx.app_dir.display()
        )),
    }
}

/// The pre-stop scan: refuse when any unrecorded Window, Unknown, Other, deleted-exe
/// or unreadable candidate process is alive, and return the daemon candidates. It
/// signals nothing, so takeover also runs it before Step 5c changes the registration.
#[allow(clippy::type_complexity)]
fn scan_old_helpers(
    ctx: &TakeoverContext<'_>,
) -> Result<Vec<(u32, ProcIdentity)>, (String, String, Vec<u32>)> {
    let targets =
        collect_target_exes(ctx).map_err(|e| ("old_helper_alive".to_owned(), e, Vec::new()))?;
    let recorded = read_recorded_3x(ctx.app_dir)
        .map_err(|e| ("old_helper_alive".to_owned(), e, Vec::new()))?;

    let pids = ctx
        .processes
        .list_pids()
        .map_err(|e| ("old_helper_alive".to_owned(), e, Vec::new()))?;

    let stopped_pids = Vec::new();
    let mut daemon_candidates: Vec<(u32, ProcIdentity)> = Vec::new();

    // M2: Pre-stop scan. If ANY unrecorded Window, Unknown, Other, deleted-exe, or
    // unreadable candidate process is alive, refuse immediately BEFORE stopping any helper.
    for pid in pids {
        if pid == ctx.own_pid || ctx.parent_pid == Some(pid) {
            continue;
        }
        match ctx.processes.probe(pid) {
            ProcProbe::Gone => continue,
            ProcProbe::Alive(id) => {
                if is_unclassifiable_deleted_exe(&id.exe_path, ctx.os) {
                    return Err((
                        "old_helper_alive".to_owned(),
                        format!(
                            "an older process with an unclassifiable deleted executable (pid={pid}) is still running; quit any older CashPilot 2.x processes (or reboot), then reopen CashPilot 4.0"
                        ),
                        stopped_pids,
                    ));
                }
                if !matches_any_target(&id.exe_path, &targets, ctx.os) {
                    continue;
                }
                // Finding 3 + N1: Never signal a process started at or after our own start time
                // ONLY when it runs our own 3.0 executable path. A 2.x helper relaunched by its
                // supervisor from a different path is NOT exempt!
                if id.start_time_ms >= ctx.own_start_time_ms
                    && same_path(&id.exe_path, ctx.own_exe, ctx.os)
                {
                    continue;
                }
                if is_recorded_3x(&recorded, pid, id.start_time_ms) {
                    continue;
                }
                // X13 + M2 + R10c J1: Run the role check BEFORE the folder check so any
                // unrecorded Window, Unknown (unreadable argv), or Other process refuses
                // immediately and is never mistaken for a default-folder helper.
                if id.role != ObservedProcessRole::Daemon {
                    return Err((
                        "old_helper_alive".to_owned(),
                        role_refusal_detail(ctx, &id, pid),
                        stopped_pids,
                    ));
                }
                match process_folder_match(ctx, &id, pid) {
                    TargetFolderMatch::ThisFolder => daemon_candidates.push((pid, id)),
                    TargetFolderMatch::AnotherFolder => continue,
                    TargetFolderMatch::Unknown(detail) => {
                        return Err(("old_helper_alive".to_owned(), detail, stopped_pids));
                    }
                }
            }
            ProcProbe::Unreadable {
                exe_path,
                start_time_ms,
                reason,
            } => {
                let is_positive_new_desktop = start_time_ms.is_some_and(|ct| {
                    is_recorded_3x(&recorded, pid, ct)
                        || (ct >= ctx.own_start_time_ms
                            && exe_path
                                .as_deref()
                                .is_some_and(|p| same_path(p, ctx.own_exe, ctx.os)))
                });
                if is_positive_new_desktop {
                    continue;
                }
                if unreadable_hint_matches_targets(exe_path.as_deref(), &targets, ctx.os) {
                    let target_desc = match exe_path.as_deref() {
                        Some(p) if !p.is_empty() => format!(" ({p})"),
                        _ => String::new(),
                    };
                    return Err((
                        "old_helper_alive".to_owned(),
                        format!(
                            "cannot verify identity of candidate process{target_desc} pid={pid} ({reason}); quit any running CashPilot 2.x processes (including under another user or elevated account), then reopen CashPilot 4.0"
                        ),
                        stopped_pids,
                    ));
                }
            }
        }
    }

    Ok(daemon_candidates)
}

fn step_stop_old_helpers(
    ctx: &TakeoverContext<'_>,
) -> Result<Vec<u32>, (String, String, Vec<u32>)> {
    let daemon_candidates = scan_old_helpers(ctx)?;
    let targets =
        collect_target_exes(ctx).map_err(|e| ("old_helper_alive".to_owned(), e, Vec::new()))?;
    let mut stopped_pids = Vec::new();

    for (pid, id) in daemon_candidates {
        // Re-read exe path, start time, role, and 3x-processes.json immediately before signalling.
        let ProcProbe::Alive(verified) = ctx.processes.probe(pid) else {
            continue;
        };
        if !same_path(&verified.exe_path, &id.exe_path, ctx.os)
            || verified.start_time_ms != id.start_time_ms
            || verified.role != ObservedProcessRole::Daemon
            || verified.data_dir != id.data_dir
            || verified.env_known != id.env_known
            || verified.env_vars != id.env_vars
        {
            continue;
        }
        match process_folder_match(ctx, &verified, pid) {
            TargetFolderMatch::ThisFolder => {}
            TargetFolderMatch::AnotherFolder => continue,
            TargetFolderMatch::Unknown(detail) => {
                return Err(("old_helper_alive".to_owned(), detail, stopped_pids));
            }
        }
        let recorded_now = read_recorded_3x(ctx.app_dir)
            .map_err(|e| ("old_helper_alive".to_owned(), e, stopped_pids.clone()))?;
        if is_recorded_3x(&recorded_now, pid, verified.start_time_ms) {
            continue;
        }

        if let Err(err) = ctx
            .processes
            .signal_verified(pid, &verified, StopSignal::Term)
        {
            return Err((
                "old_helper_alive".to_owned(),
                format!(
                    "failed to send graceful stop signal to old helper pid={pid} ({}): {err}",
                    verified.exe_path
                ),
                stopped_pids,
            ));
        }

        // Wait up to `stop_timeout` (10s) for exit using monotonic clock.
        let start_mono_ms = ctx.clock.monotonic_ms();
        let timeout_ms = ctx.stop_timeout.as_millis() as u64;
        let mut exited = false;
        loop {
            match ctx.processes.probe(pid) {
                ProcProbe::Gone => {
                    exited = true;
                    break;
                }
                ProcProbe::Alive(cur)
                    if !same_path(&cur.exe_path, &verified.exe_path, ctx.os)
                        || cur.start_time_ms != verified.start_time_ms =>
                {
                    exited = true;
                    break;
                }
                _ => {}
            }
            if ctx.clock.monotonic_ms().saturating_sub(start_mono_ms) >= timeout_ms {
                break;
            }
            ctx.clock.sleep(ctx.poll_interval);
        }

        if !exited {
            // Re-verify identity and daemon role before SIGKILL / TerminateProcess and do not ignore errors.
            match ctx.processes.probe(pid) {
                ProcProbe::Gone => {
                    exited = true;
                }
                ProcProbe::Alive(cur)
                    if !same_path(&cur.exe_path, &verified.exe_path, ctx.os)
                        || cur.start_time_ms != verified.start_time_ms =>
                {
                    exited = true;
                }
                ProcProbe::Alive(cur) if cur.role != ObservedProcessRole::Daemon => {
                    return Err((
                        "old_helper_alive".to_owned(),
                        format!(
                            "cannot verify old helper pid={pid} ({}) is still a daemon before force-stop",
                            cur.exe_path
                        ),
                        stopped_pids,
                    ));
                }
                ProcProbe::Alive(cur) => {
                    if let Err(err) = ctx.processes.signal_verified(pid, &cur, StopSignal::Kill) {
                        return Err((
                            "old_helper_alive".to_owned(),
                            format!(
                                "failed to force-stop old helper pid={pid} ({}): {err}",
                                cur.exe_path
                            ),
                            stopped_pids,
                        ));
                    }
                    // Verify exit after force-stop.
                    let kill_start = ctx.clock.monotonic_ms();
                    let kill_wait_ms = timeout_ms
                        .min(2_000)
                        .max(ctx.poll_interval.as_millis() as u64);
                    loop {
                        match ctx.processes.probe(pid) {
                            ProcProbe::Gone => {
                                exited = true;
                                break;
                            }
                            ProcProbe::Alive(after)
                                if !same_path(&after.exe_path, &verified.exe_path, ctx.os)
                                    || after.start_time_ms != verified.start_time_ms =>
                            {
                                exited = true;
                                break;
                            }
                            _ => {}
                        }
                        if ctx.clock.monotonic_ms().saturating_sub(kill_start) >= kill_wait_ms {
                            break;
                        }
                        ctx.clock.sleep(ctx.poll_interval);
                    }
                }
                ProcProbe::Unreadable { reason, .. } => {
                    return Err((
                        "old_helper_alive".to_owned(),
                        format!("cannot verify old helper pid={pid} before force-stop: {reason}"),
                        stopped_pids,
                    ));
                }
            }
        }

        if exited {
            stopped_pids.push(pid);
        } else {
            return Err((
                "old_helper_alive".to_owned(),
                format!(
                    "an older CashPilot process ({}) is still running (pid={pid}) after stop; quit all running CashPilot processes, then reopen CashPilot 4.0",
                    verified.exe_path
                ),
                stopped_pids,
            ));
        }
    }

    // Refuse when in doubt (T15): re-scan after stop.
    // If ANY unrecorded same-path process started before us is still alive, OR any
    // same-path/candidate process's identity cannot be read, refuse with `old_helper_alive`.
    let recorded_after = read_recorded_3x(ctx.app_dir)
        .map_err(|e| ("old_helper_alive".to_owned(), e, stopped_pids.clone()))?;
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
                if is_unclassifiable_deleted_exe(&id.exe_path, ctx.os) {
                    return Err((
                        "old_helper_alive".to_owned(),
                        format!(
                            "an older process with an unclassifiable deleted executable (pid={pid}) is still running; quit any older CashPilot 2.x processes (or reboot), then reopen CashPilot 4.0"
                        ),
                        stopped_pids,
                    ));
                }
                if matches_any_target(&id.exe_path, &targets, ctx.os)
                    && (id.start_time_ms < ctx.own_start_time_ms
                        || !same_path(&id.exe_path, ctx.own_exe, ctx.os))
                    && !is_recorded_3x(&recorded_after, pid, id.start_time_ms)
                {
                    if id.role != ObservedProcessRole::Daemon {
                        return Err((
                            "old_helper_alive".to_owned(),
                            role_refusal_detail(ctx, &id, pid),
                            stopped_pids,
                        ));
                    }
                    match process_folder_match(ctx, &id, pid) {
                        TargetFolderMatch::AnotherFolder => {}
                        TargetFolderMatch::ThisFolder => {
                            return Err((
                                "old_helper_alive".to_owned(),
                                role_refusal_detail(ctx, &id, pid),
                                stopped_pids,
                            ));
                        }
                        TargetFolderMatch::Unknown(detail) => {
                            return Err(("old_helper_alive".to_owned(), detail, stopped_pids));
                        }
                    }
                }
            }
            ProcProbe::Unreadable {
                exe_path,
                start_time_ms,
                reason,
            } => {
                // Only exempt a younger unreadable process when we have positive evidence
                // that it is our new Desktop (either recorded in 3x-processes.json or
                // its exe hint matches our own 3.0 executable path). Age alone must not
                // exempt a younger legacy 2.x process at a different path.
                let is_positive_new_desktop = start_time_ms.is_some_and(|ct| {
                    is_recorded_3x(&recorded_after, pid, ct)
                        || (ct >= ctx.own_start_time_ms
                            && exe_path
                                .as_deref()
                                .is_some_and(|p| same_path(p, ctx.own_exe, ctx.os)))
                });
                if is_positive_new_desktop {
                    continue;
                }
                if unreadable_hint_matches_targets(exe_path.as_deref(), &targets, ctx.os) {
                    let target_desc = match exe_path.as_deref() {
                        Some(p) if !p.is_empty() => format!(" ({p})"),
                        _ => String::new(),
                    };
                    return Err((
                        "old_helper_alive".to_owned(),
                        format!(
                            "cannot verify identity of candidate process{target_desc} pid={pid} ({reason}); quit any running CashPilot 2.x processes (including under another user or elevated account), then reopen CashPilot 4.0"
                        ),
                        stopped_pids,
                    ));
                }
            }
        }
    }

    Ok(stopped_pids)
}

fn step_migrate(
    ctx: &TakeoverContext<'_>,
    check_opened_db: &dyn Fn(&rusqlite::Connection) -> Result<(), String>,
    check_under_write_lock: &dyn Fn(&rusqlite::Connection) -> Result<(), String>,
) -> Result<usize, String> {
    #[cfg(any(test, feature = "fault-injection"))]
    let fault = match ctx.fault {
        TakeoverFault::AccountsDbAppearsBeforeOpen => FaultPoint::AccountsDbAppearsBeforeOpen,
        TakeoverFault::AccountsDbReplacedBeforeOpen => FaultPoint::AccountsDbReplacedBeforeOpen,
        TakeoverFault::AccountsDbReplacedAfterOpen => FaultPoint::AccountsDbReplacedAfterOpen,
        TakeoverFault::DuringSchemaStep => FaultPoint::DuringSchemaStep,
        TakeoverFault::DuringKeyRead => FaultPoint::DuringKeyRead,
        TakeoverFault::AfterConfigWrite => FaultPoint::AfterConfigWrite,
        TakeoverFault::AfterDbCommit => FaultPoint::AfterDbCommit,
        _ => FaultPoint::None,
    };
    // Delegate to the single migration routine under `.takeover.lock` (#54).
    // Backup was already verified in Step 5 before stopping old helpers.
    let out = run_migration_locked(MigrationParams {
        app_dir: ctx.app_dir,
        env: ctx.env,
        keychain: ctx.keychain,
        legacy_hostname: ctx.legacy_hostname,
        check_opened_db,
        check_under_write_lock,
        #[cfg(any(test, feature = "fault-injection"))]
        fault,
    })?;

    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::AfterMigrate {
        return Err("fault injected after Step 7 (Migrate)".to_owned());
    }

    Ok(out.undecryptable_rows)
}

/// Step 8. `replaces_unloaded_job`: the Step 5c fence unloaded this folder's legacy job
/// although no registration was on disk; a registration for this version replaces it,
/// so takeover never ends with the folder's background helper gone and nothing to start
/// it again (CodeRabbit #1434 takeover.rs:2127).
/// Returns the registration status and whether this folder's registration was
/// installed (written or confirmed); `false` when another folder's registration holds
/// the account's job or there is none to write.
fn step_rewrite_registration(
    ctx: &TakeoverContext<'_>,
    replaces_unloaded_job: bool,
) -> Result<(RegistrationStatus, bool), String> {
    let reg_exe = ctx.registrar.registered_exe()?;
    let has_registration = !registration_serves_another_folder(ctx, reg_exe.as_deref())?
        && (reg_exe.is_some()
            || replaces_unloaded_job
            || read_helper_record_strict(ctx.app_dir)?.is_some());

    // Finding 10: takeover is not yet `done`, so pass `force_reload = true` so Linux
    // still runs `systemctl --user daemon-reload` even if the unit file is byte-equal.
    let status = if has_registration {
        // A replacement for an unloaded job with no plist has no arguments or
        // environment to keep, and launchd's own HOME may select another folder: it
        // names the folder the fence verified that job served.
        let args = if reg_exe.is_none() && replaces_unloaded_job {
            helper_args(Some(ctx.app_dir))
        } else {
            replacement_helper_args(ctx)?
        };
        match ctx.registrar.rewrite_in_place(ctx.own_exe, &args, true)? {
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

    Ok((status, has_registration))
}

/// What a takeover still owes after it recorded `Done` with an unloaded job's
/// replacement not yet installed.
pub const REPLACEMENT_PENDING_DETAIL: &str = "this folder's background helper registration is still pending: another folder's registration holds this account's job, so it was left alone";

/// The registration as the registrar reads it, to tell whether a failed step had
/// already published a replacement: its executable, its arguments and its whole text,
/// so a write that changes only other text (a unit's `Description=`) counts too.
/// `None` when it cannot be read.
type RegistrationSnapshot = Option<(Option<String>, Option<Vec<String>>, Option<String>)>;

fn registration_snapshot(ctx: &TakeoverContext<'_>) -> RegistrationSnapshot {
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
fn published_status(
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
    let unit = crate::helper::LINUX_UNIT_NAME;
    let ours = home.join(".config").join("systemd").join("user");
    let dirs = systemd_user_unit_dirs(home, env)?;
    let mut before_ours = true;
    for dir in &dirs {
        if *dir == ours {
            before_ours = false;
        } else if before_ours {
            let shadow = dir.join(unit);
            match fs::symlink_metadata(&shadow) {
                Ok(_) => return Ok(Some(shadow)),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot inspect {}: {e}", shadow.display())),
            }
        }
        for name in systemd_dropin_dir_names(unit) {
            let dropins = dir.join(name);
            let entries = match fs::read_dir(&dropins) {
                Ok(entries) => entries,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("cannot read {}: {e}", dropins.display())),
            };
            for entry in entries {
                let path = entry
                    .map_err(|e| format!("cannot read {}: {e}", dropins.display()))?
                    .path();
                if path.extension().is_some_and(|ext| ext == "conf")
                    && !systemd_file_is_inert(&path)?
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
        // systemd decodes C escapes in `Environment=`, in names as well as values, so
        // an escaped line may set a folder variable this reader cannot see: any
        // backslash fails (r15c re-check F6).
        if rest.contains('\\') {
            return Err(
                "the systemd unit escapes characters in an Environment= line, which takeover does not decode"
                    .to_owned(),
            );
        }
        let mut words = Vec::new();
        let mut word = String::new();
        let mut in_word = false;
        let mut quote: Option<char> = None;
        for ch in rest.chars() {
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

/// Verify that a loaded supervisor job still points at the registration on disk.
pub fn verify_loaded_executable_matches_registration(
    actual: &str,
    expected: &str,
) -> Result<(), String> {
    if std::path::Path::new(actual).eq(std::path::Path::new(expected)) {
        Ok(())
    } else {
        Err(format!(
            "loaded launchd executable {actual} differs from disk registration {expected}"
        ))
    }
}

#[cfg(test)]
mod loaded_executable_tests {
    use super::verify_loaded_executable_matches_registration;

    #[test]
    fn matching_loaded_executable_is_accepted() {
        assert!(
            verify_loaded_executable_matches_registration(
                "/Applications/CashPilot.app/Contents/MacOS/cashpilot-desktop",
                "/Applications/CashPilot.app/Contents/MacOS/cashpilot-desktop",
            )
            .is_ok()
        );
    }

    #[test]
    fn mismatched_loaded_executable_is_refused() {
        let error = verify_loaded_executable_matches_registration(
            "/Applications/Other.app/Contents/MacOS/cashpilot-desktop",
            "/Applications/CashPilot.app/Contents/MacOS/cashpilot-desktop",
        )
        .unwrap_err();
        assert!(error.contains("differs from disk registration"));
    }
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

/// Live OS registrar. Step 5c fences the old launch authority (macOS: unloads a job
/// that starts another executable and writes the plist without loading it); Step 8 rewrites the registration on disk WITHOUT
/// stopping, booting out, or restarting the running job (`C1B-SPEC.md` Step 8).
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
                "launchd has the helper job of {} loaded, not the one of {}; it was left loaded. Quit the CashPilot that uses {}, then reopen CashPilot 4.0",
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
            match crate::helper::classify_loaded_launch_agent(print, "") {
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
                "launchd still has the old helper job of {} loaded; it was left loaded. Quit CashPilot, log out and back in, then reopen CashPilot 4.0",
                self.app_dir.display()
            )),
            TargetFolderMatch::Unknown(e) => Err(format!(
                "cannot tell which data folder the loaded helper job serves ({e}); it was left loaded"
            )),
        }
    }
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
        before_unload: &dyn Fn() -> Result<(), String>,
    ) -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        {
            unload_foreign_launch_agent(
                exec_path,
                &|print| self.verify_loaded_job_serves_this_folder(print),
                before_unload,
                LAUNCHCTL_TIMEOUT,
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (exec_path, before_unload);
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
            Ok(())
        }
        #[cfg(target_os = "windows")]
        {
            let user_id = std::env::var("USERNAME").unwrap_or_default();
            let _ = render_windows_task_xml(exec_path, args, &user_id, HELPER_DESCRIPTION);
            let _ = query_windows_task_xml()?;
            Ok(())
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
            Ok(())
        }
    }

    fn fence_launch_authority(
        &self,
        exec_path: &str,
        args: &[String],
    ) -> Result<RewriteResult, String> {
        #[cfg(target_os = "macos")]
        {
            fence_then_publish(
                || {
                    unload_foreign_launch_agent(
                        exec_path,
                        &|print| self.verify_loaded_job_serves_this_folder(print),
                        &|| Ok(()),
                        LAUNCHCTL_TIMEOUT,
                    )
                },
                || self.rewrite_in_place(exec_path, args, false),
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.rewrite_in_place(exec_path, args, true)
        }
    }

    fn capture_rollback_state(&self) -> Result<FenceRollbackState, String> {
        let prior_exe = self.registered_exe()?;
        let had_registration = prior_exe.is_some();
        let prior_content = if had_registration {
            let content = self.registration_content()?;
            if content.is_none() {
                return Err(
                    "helper registration exists but its content could not be read before fencing"
                        .to_owned(),
                );
            }
            content
        } else {
            None
        };
        #[cfg(target_os = "macos")]
        let (prior_job_loaded, prior_service_active) = {
            let print = launchctl_print_helper(LAUNCHCTL_TIMEOUT);
            match &print {
                Ok((_, stdout, _)) => {
                    let loaded = classify_macos_launchctl_print(print.clone())?;
                    if loaded.is_some() {
                        let actual = parse_launchctl_print_job(stdout)
                            .ok()
                            .and_then(|binding| binding.args.first().cloned())
                            .ok_or_else(|| {
                                "cannot reconstruct loaded launchd executable before fencing"
                                    .to_owned()
                            })?;
                        if let Some(expected) = prior_exe.as_deref() {
                            verify_loaded_executable_matches_registration(&actual, expected)?;
                        }
                    }
                    (loaded.is_some(), loaded.unwrap_or(false))
                }
                Err(e) => {
                    return Err(format!(
                        "cannot determine launchd job state before fencing: {e}"
                    ));
                }
            }
        };
        #[cfg(target_os = "windows")]
        let (prior_job_loaded, prior_service_active) = {
            if !had_registration {
                (false, false)
            } else {
                let (task_path, task_name) = match WINDOWS_TASK_NAME.rfind('\\') {
                    Some(i) => (
                        format!("\\{}\\", WINDOWS_TASK_NAME[..i].trim_matches('\\')),
                        &WINDOWS_TASK_NAME[i + 1..],
                    ),
                    None => ("\\".to_owned(), WINDOWS_TASK_NAME),
                };
                let mut cmd = std::process::Command::new("powershell");
                cmd.args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    &format!(
                        "(Get-ScheduledTask -TaskPath '{}' -TaskName '{}' -ErrorAction Stop).State.value__",
                        task_path.replace('\'', "''"),
                        task_name.replace('\'', "''")
                    ),
                ]);
                match crate::helper::run_command_with_timeout(
                    cmd,
                    SUPERVISOR_COMMAND_TIMEOUT,
                    "Get-ScheduledTask State",
                ) {
                    Ok(out) if out.status.success() => {
                        let text = String::from_utf8_lossy(&out.stdout);
                        let running = parse_windows_task_state(&text)
                            .map(|state| state.is_running())
                            .map_err(|e| {
                                format!("cannot determine scheduled task state before fencing: {e}")
                            })?;
                        (true, running)
                    }
                    Ok(out) => {
                        return Err(format!(
                            "cannot determine scheduled task state before fencing: {}",
                            String::from_utf8_lossy(&out.stderr).trim()
                        ));
                    }
                    Err(e) => {
                        return Err(format!(
                            "cannot determine scheduled task state before fencing: {e}"
                        ));
                    }
                }
            }
        };
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let (prior_job_loaded, prior_service_active) = {
            if !had_registration {
                (false, false)
            } else {
                let mut cmd = std::process::Command::new("systemctl");
                cmd.args(["--user", "is-active", LINUX_UNIT_NAME]);
                match crate::helper::run_command_with_timeout(
                    cmd,
                    SUPERVISOR_COMMAND_TIMEOUT,
                    "systemctl --user is-active",
                ) {
                    Ok(out) => {
                        let state = classify_linux_systemctl_is_active(Ok((
                            out.status.success(),
                            String::from_utf8_lossy(&out.stdout).into_owned(),
                            String::from_utf8_lossy(&out.stderr).into_owned(),
                        )))?;
                        (true, state)
                    }
                    Err(e) => {
                        return Err(format!(
                            "cannot determine systemd service state before fencing: {e}"
                        ));
                    }
                }
            }
        };
        Ok(FenceRollbackState {
            prior_exe,
            prior_content,
            had_registration,
            prior_service_active,
            prior_job_loaded,
            unloaded_job: false,
            fence_pending: false,
        })
    }

    fn fence_launch_authority_detailed(
        &self,
        exec_path: &str,
        args: &[String],
    ) -> Result<(RewriteResult, bool), String> {
        #[cfg(target_os = "macos")]
        {
            let unloaded = unload_foreign_launch_agent(
                exec_path,
                &|print| self.verify_loaded_job_serves_this_folder(print),
                &|| Ok(()),
                LAUNCHCTL_TIMEOUT,
            )?;
            let res = self.rewrite_in_place(exec_path, args, false)?;
            Ok((res, unloaded))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let res = self.rewrite_in_place(exec_path, args, true)?;
            Ok((res, res == RewriteResult::Rewritten))
        }
    }

    fn rollback_fence(&self, state: &FenceRollbackState) -> Result<bool, String> {
        if !state.had_registration {
            return Ok(false);
        }
        let Some(raw) = state.prior_content.as_deref() else {
            return Err("prior helper registration content was not captured".to_owned());
        };
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set for LaunchAgent rollback".to_owned())?;
            let plist = Path::new(&home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist"));
            write_private_atomic(&plist, raw.as_bytes()).map_err(|e| e.to_string())?;
            if let Some(parent) = plist.parent() {
                crate::client_id::sync_dir(parent).map_err(|e| e.to_string())?;
            }
            if state.prior_job_loaded {
                bootstrap_launch_agent(&plist, LAUNCHCTL_TIMEOUT)?;
                wait_for_restored_job(
                    "LaunchAgent",
                    state.prior_service_active,
                    LAUNCHCTL_TIMEOUT,
                    |left| {
                        // One answer names both the program and the state.
                        let print = launchctl_print_helper(left);
                        if let Some(expected_exe) = state.prior_exe.as_deref() {
                            let loaded = classify_loaded_launch_agent(print.clone(), expected_exe)?;
                            if loaded != LoadedLaunchAgent::Ours {
                                return Err(format!(
                                    "LaunchAgent rollback did not restore expected executable {expected_exe} (state: {loaded:?})"
                                ));
                            }
                        }
                        classify_macos_launchctl_print(print)?.ok_or_else(|| {
                            "LaunchAgent rollback did not leave the prior job loaded".to_owned()
                        })
                    },
                )?;
            }
            Ok(true)
        }
        #[cfg(target_os = "windows")]
        {
            use std::io::Write;
            struct TempCleanup(PathBuf);
            impl Drop for TempCleanup {
                fn drop(&mut self) {
                    let _ = fs::remove_file(&self.0);
                }
            }
            let stage_dir = self.app_dir.join(TAKEOVER_RUN_DIR);
            fs::create_dir_all(&stage_dir).map_err(|e| e.to_string())?;
            let mut nonce = [0u8; 16];
            getrandom::fill(&mut nonce)
                .map_err(|e| format!("cannot generate rollback staging nonce: {e}"))?;
            let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
            let tmp = stage_dir.join(format!("task-rollback-{hex}.xml"));
            // Create exclusively with the owner-only Windows DACL. Arm cleanup only
            // after ownership of the path has been acquired, so a collision can never
            // make rollback delete another process's file.
            let mut file = crate::crypto::create_private_windows_file(&tmp).map_err(|e| {
                format!("cannot create private staging file {}: {e}", tmp.display())
            })?;
            let _cleanup = TempCleanup(tmp.clone());
            file.write_all(&utf16le_with_bom(raw))
                .map_err(|e| format!("cannot write staging XML: {e}"))?;
            file.sync_all()
                .map_err(|e| format!("cannot sync staging XML: {e}"))?;
            drop(file);

            let mut create = std::process::Command::new("schtasks");
            create.args([
                "/create",
                "/tn",
                WINDOWS_TASK_NAME,
                "/xml",
                &tmp.to_string_lossy(),
                "/f",
            ]);
            let out = crate::helper::run_command_with_timeout(
                create,
                SUPERVISOR_COMMAND_TIMEOUT,
                "schtasks /create (rollback)",
            )?;
            if !out.status.success() {
                return Err(format!(
                    "schtasks /create rollback failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            if let Some(expected_exe) = state.prior_exe.as_deref() {
                let current_exe = query_windows_registered_exe()?;
                if current_exe.as_deref() != Some(expected_exe) {
                    return Err(format!(
                        "Windows task rollback restored {current_exe:?}, expected {expected_exe:?}"
                    ));
                }
            }
            if state.prior_service_active {
                let mut run = std::process::Command::new("schtasks");
                run.args(["/run", "/tn", WINDOWS_TASK_NAME]);
                let run_out = crate::helper::run_command_with_timeout(
                    run,
                    SUPERVISOR_COMMAND_TIMEOUT,
                    "schtasks /run (rollback)",
                )?;
                if !run_out.status.success() {
                    return Err(format!(
                        "schtasks /run rollback failed: {}",
                        String::from_utf8_lossy(&run_out.stderr).trim()
                    ));
                }
                wait_for_restored_job("Windows task", true, SUPERVISOR_COMMAND_TIMEOUT, |_| {
                    query_windows_task_running()
                })?;
            }
            Ok(true)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set for systemd unit rollback".to_owned())?;
            let unit = Path::new(&home)
                .join(".config")
                .join("systemd")
                .join("user")
                .join(LINUX_UNIT_NAME);
            write_private_atomic(&unit, raw.as_bytes()).map_err(|e| e.to_string())?;
            if let Some(parent) = unit.parent() {
                crate::client_id::sync_dir(parent).map_err(|e| e.to_string())?;
            }
            let mut reload = std::process::Command::new("systemctl");
            reload.args(["--user", "daemon-reload"]);
            let reload_out = crate::helper::run_command_with_timeout(
                reload,
                SUPERVISOR_COMMAND_TIMEOUT,
                "systemctl --user daemon-reload (rollback)",
            )?;
            if !reload_out.status.success() {
                return Err(format!(
                    "systemctl daemon-reload rollback failed: {}",
                    String::from_utf8_lossy(&reload_out.stderr).trim()
                ));
            }
            if let Some(expected_exe) = state.prior_exe.as_deref() {
                let current_exe = linux_registered_exe_from_path(&unit)?;
                if current_exe.as_deref() != Some(expected_exe) {
                    return Err(format!(
                        "systemd unit rollback restored {current_exe:?}, expected {expected_exe:?}"
                    ));
                }
            }
            if state.prior_service_active {
                let mut start = std::process::Command::new("systemctl");
                start.args(["--user", "start", LINUX_UNIT_NAME]);
                let start_out = crate::helper::run_command_with_timeout(
                    start,
                    SUPERVISOR_COMMAND_TIMEOUT,
                    "systemctl --user start (rollback)",
                )?;
                if !start_out.status.success() {
                    return Err(format!(
                        "systemctl --user start rollback failed: {}",
                        String::from_utf8_lossy(&start_out.stderr).trim()
                    ));
                }
                let mut check = std::process::Command::new("systemctl");
                check.args(["--user", "is-active", LINUX_UNIT_NAME]);
                let check_out = crate::helper::run_command_with_timeout(
                    check,
                    SUPERVISOR_COMMAND_TIMEOUT,
                    "systemctl --user is-active (rollback verify)",
                )?;
                if !check_out.status.success() {
                    return Err(format!(
                        "systemctl --user is-active rollback verification failed: {}",
                        String::from_utf8_lossy(&check_out.stderr).trim()
                    ));
                }
                let active_state = String::from_utf8_lossy(&check_out.stdout);
                if active_state.trim() != "active" {
                    return Err(format!(
                        "systemd service did not become active after rollback (state: {})",
                        active_state.trim()
                    ));
                }
                if let Some(expected_exe) = state.prior_exe.as_deref() {
                    let mut show = std::process::Command::new("systemctl");
                    show.args([
                        "--user",
                        "show",
                        LINUX_UNIT_NAME,
                        "-p",
                        "MainPID",
                        "--value",
                    ]);
                    let show_out = crate::helper::run_command_with_timeout(
                        show,
                        SUPERVISOR_COMMAND_TIMEOUT,
                        "systemctl --user show MainPID (rollback verify)",
                    )?;
                    if !show_out.status.success() {
                        return Err("systemctl could not report MainPID after rollback".to_owned());
                    }
                    let pid = String::from_utf8_lossy(&show_out.stdout)
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| "systemd MainPID was not numeric after rollback".to_owned())?;
                    if pid == 0 {
                        return Err("systemd reported no MainPID after rollback".to_owned());
                    }
                    let actual = fs::read_link(format!("/proc/{pid}/exe")).map_err(|e| {
                        format!("cannot read restored systemd process executable: {e}")
                    })?;
                    let actual_canon = fs::canonicalize(&actual).unwrap_or(actual.clone());
                    let expected_canon = fs::canonicalize(expected_exe)
                        .unwrap_or_else(|_| PathBuf::from(expected_exe));
                    if actual_canon != expected_canon {
                        return Err(format!(
                            "systemd rollback process executable {} differs from {}",
                            actual.display(),
                            expected_exe
                        ));
                    }
                }
            }
            Ok(true)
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
            // Takeover (force_reload): the Step 5c fence unloaded a foreign job, so load
            // the rewritten plist now. Its daemon waits for `.takeover.lock`.
            if force_reload
                && loaded_launch_agent(exec_path, LAUNCHCTL_TIMEOUT)?
                    == LoadedLaunchAgent::NotLoaded
            {
                bootstrap_launch_agent(&plist, LAUNCHCTL_TIMEOUT)?;
            }
            Ok(result)
        }
        #[cfg(target_os = "windows")]
        {
            use std::io::Write;
            let _ = force_reload;
            let user_id = std::env::var("USERNAME").unwrap_or_default();
            let xml = render_windows_task_xml(exec_path, args, &user_id, HELPER_DESCRIPTION);
            if let Some(current_xml) = query_windows_task_xml()?
                && windows_task_xml_matches(&current_xml, exec_path, args)
            {
                return Ok(RewriteResult::Unchanged);
            }
            struct TempCleanup(PathBuf);
            impl Drop for TempCleanup {
                fn drop(&mut self) {
                    let _ = fs::remove_file(&self.0);
                }
            }
            let stage_dir = self.app_dir.join(TAKEOVER_RUN_DIR);
            fs::create_dir_all(&stage_dir).map_err(|e| e.to_string())?;
            let mut nonce = [0u8; 16];
            getrandom::fill(&mut nonce)
                .map_err(|e| format!("cannot generate task staging nonce: {e}"))?;
            let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
            let tmp = stage_dir.join(format!("task-forward-{hex}.xml"));
            let mut file = crate::crypto::create_private_windows_file(&tmp)
                .map_err(|e| format!("cannot create private task staging file: {e}"))?;
            let _cleanup = TempCleanup(tmp.clone());
            file.write_all(&utf16le_with_bom(&xml))
                .map_err(|e| format!("cannot write task staging XML: {e}"))?;
            file.sync_all()
                .map_err(|e| format!("cannot sync task staging XML: {e}"))?;
            drop(file);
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

/// After a rollback handed the old job back to the OS supervisor: wait until it reports
/// it running, when it ran before. The supervisor registers a job before it starts it, so
/// the first answers may still be about a job that is on its way. A job that was idle only
/// has to be there: its definition decides whether the supervisor starts it. `probe` gets
/// the time it may take, checks that the job is the right one, and says whether it runs;
/// its error ends the wait.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn wait_for_restored_job(
    what: &str,
    ran_before: bool,
    timeout: Duration,
    mut probe: impl FnMut(Duration) -> Result<bool, String>,
) -> Result<(), String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if probe(left.max(Duration::from_secs(1)))? || !ran_before {
            return Ok(());
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(format!(
                "{what} rollback restored the old job, but it did not start running within {} s",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(DEFAULT_POLL_INTERVAL.min(left));
    }
}

/// The macOS fence: unload a loaded job that starts another executable (`unload`), then
/// write this version's plist without loading it (`publish`). Until Step 8 loads it,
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

#[cfg(target_os = "windows")]
fn query_windows_task_xml() -> Result<Option<String>, String> {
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
         [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false\n\
         $s = New-Object -ComObject Schedule.Service\n\
         $s.Connect()\n\
         try {{ $task = $s.GetFolder({folder}).GetTask({name}) }} catch {{\n\
           for ($e = $_.Exception; $e; $e = $e.InnerException) {{\n\
             if ($e.HResult -eq -2147024894 -or $e.HResult -eq -2147024893) {{ exit 0 }}\n\
           }}\n\
           throw\n\
         }}\n\
         [Console]::Out.Write($task.Xml)\n\
         exit 0\n",
        folder = ps_lit(&folder),
        name = ps_lit(name),
    );
    let mut utf16_bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16_bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let encoded = STANDARD.encode(utf16_bytes);
    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded]);
    let out = crate::helper::run_command_with_timeout(
        cmd,
        SUPERVISOR_COMMAND_TIMEOUT,
        "the PowerShell scheduled task query",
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

#[cfg(target_os = "windows")]
fn query_windows_task_running() -> Result<bool, String> {
    let (task_path, task_name) = match WINDOWS_TASK_NAME.rfind('\\') {
        Some(i) => (
            format!("\\{}\\", WINDOWS_TASK_NAME[..i].trim_matches('\\')),
            &WINDOWS_TASK_NAME[i + 1..],
        ),
        None => ("\\".to_owned(), WINDOWS_TASK_NAME),
    };
    let script = format!(
        "(Get-ScheduledTask -TaskPath '{}' -TaskName '{}' -ErrorAction Stop).State.value__",
        task_path.replace('\'', "''"),
        task_name.replace('\'', "''")
    );
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    let out = crate::helper::run_command_with_timeout(
        cmd,
        SUPERVISOR_COMMAND_TIMEOUT,
        "Get-ScheduledTask State (verify)",
    )?;
    if !out.status.success() {
        return Err(format!(
            "cannot verify scheduled task state: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    parse_windows_task_state(&String::from_utf8_lossy(&out.stdout)).map(|state| state.is_running())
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
    crate::helper::lock_waiting(&lock_file, &lock_path, on_contention)?;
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
#[derive(Default)]
pub struct OsProcessTable {
    exe_hints: Mutex<BTreeMap<u32, String>>,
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
}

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
        let hint = self
            .exe_hints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&pid)
            .cloned();
        match process_probe::probe_pid_with_hint(pid as i32, hint) {
            LiveProcessProbe::Alive(id) => ProcProbe::Alive(ProcIdentity {
                exe_path: id.exe_path,
                start_time_ms: id.create_time_ms,
                role: id.role,
                argv_known: id.argv_known,
                data_dir: id.data_dir,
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

    fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
        process_probe::signal_pid(pid, matches!(sig, StopSignal::Kill))
    }

    fn signal_verified(
        &self,
        pid: u32,
        expected: &ProcIdentity,
        sig: StopSignal,
    ) -> Result<(), String> {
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
    /// and Step 8 cannot load the old helper from the legacy plist. A failed unload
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

/// One observation of the live Accounts database: `None` when it does not exist, its file
/// identity when it does. Any other stat error refuses.
/// Step 5's check when no complete snapshot exists yet: the free space Step 6b needs for
/// the snapshot and its restore check, on top of what the migration needs.
fn check_room_for_final_snapshot(ctx: &TakeoverContext<'_>) -> Result<(), String> {
    let snapshot = crate::final_backup::required_snapshot_bytes(ctx.app_dir)?;
    let required = snapshot.saturating_add(required_takeover_disk_bytes(ctx.app_dir));
    let available = match &ctx.free_disk_bytes_override {
        Some(Ok(v)) => Ok(*v),
        Some(Err(e)) => Err(e.clone()),
        None => available_disk_space(ctx.app_dir),
    }
    .map_err(|e| format!("cannot verify free disk space for the pre-3.0.0 backup: {e}"))?;
    if available < required {
        return Err(format!(
            "insufficient free disk space for the pre-3.0.0 backup ({available} bytes available, {required} bytes required)"
        ));
    }
    Ok(())
}

/// Step 6b: under the `.migrate.lock` Step 4b took, write the final snapshot with the
/// shared module (payload first, manifest last), admit it with the same check Step 5 uses,
/// prove it restores, and decide the Accounts database's coverage from the manifest just
/// verified. Returns the database identity observed after the snapshot and the coverage.
/// `Err` holds the refusal reason and text.
fn write_and_check_final_snapshot(
    ctx: &TakeoverContext<'_>,
    lock: &cashpilot_backup::MigrateLock,
    accounts_db: &Path,
) -> Result<(Option<AccountsDbIdentity>, AccountsDbCoverage), (&'static str, String, bool)> {
    use crate::final_backup::{SnapshotError, verify_snapshot_restores, write_final_snapshot};
    let version = read_helper_record_strict(ctx.app_dir)
        .ok()
        .flatten()
        .map(|rec| rec.version)
        .filter(|v| !v.is_empty());
    #[cfg(feature = "fault-injection")]
    let fault = match ctx.fault {
        TakeoverFault::SnapshotCrashBeforeManifest => {
            Some(cashpilot_backup::BackupFault::BeforeManifest)
        }
        _ => None,
    };
    let verification_marker = ctx
        .app_dir
        .join("backups")
        .join(crate::upgrade::BACKUP_VERIFICATION_MARKER);
    #[cfg(any(test, feature = "fault-injection"))]
    let marker_write_failure = ctx.fault == TakeoverFault::SnapshotMarkerWriteFailure;
    #[cfg(not(any(test, feature = "fault-injection")))]
    let marker_write_failure = false;
    let marked = if marker_write_failure {
        Err(std::io::Error::other("injected failure"))
    } else {
        write_private_durable(&verification_marker, b"snapshot verification pending\n")
    };
    if let Err(e) = marked {
        // Nothing was published under the marker, and Step 4 found no admissible snapshot,
        // so a marker that did reach the disk protects nothing. Left behind it would make
        // every later launch refuse a backup that does not exist.
        let _ = fs::remove_file(&verification_marker);
        return Err((
            "backup_failed",
            format!(
                "cannot write the pre-3.0.0 verification marker {}: {e}",
                verification_marker.display()
            ),
            true,
        ));
    }
    let written = write_final_snapshot(
        ctx.app_dir,
        lock,
        version.as_deref(),
        #[cfg(feature = "fault-injection")]
        fault,
    );
    #[cfg(any(test, feature = "fault-injection"))]
    let cleanup_failure = ctx.fault == TakeoverFault::SnapshotCleanupFailure;
    #[cfg(not(any(test, feature = "fault-injection")))]
    let cleanup_failure = false;
    #[cfg(any(test, feature = "fault-injection"))]
    let discard_marker_write_failure =
        ctx.fault == TakeoverFault::SnapshotDiscardMarkerWriteFailure;
    #[cfg(not(any(test, feature = "fault-injection")))]
    let discard_marker_write_failure = false;
    let discard = |reason: &'static str, msg: String, marker_durable: bool| {
        let (detail, invalidated) = discard_failed_snapshot(
            ctx.app_dir,
            msg,
            marker_durable,
            cleanup_failure,
            discard_marker_write_failure,
        );
        Err((reason, detail, invalidated))
    };
    // The marker written above is durable until it is cleared.
    let fail = |reason, msg| discard(reason, msg, true);
    #[cfg(any(test, feature = "fault-injection"))]
    let _ = crate::fault::reached("snapshot written");
    match written {
        Ok(_) => {}
        Err(SnapshotError::Write(msg)) => return fail("backup_failed", msg),
        Err(SnapshotError::Verify(msg)) => return fail("corrupt_backup", msg),
    }
    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::SnapshotCrashAfterManifest {
        return Err((
            "backup_failed",
            "fault: stopped after publishing the snapshot manifest".to_owned(),
            false,
        ));
    }
    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == TakeoverFault::SnapshotPostManifestFailure {
        // Simulates a post-manifest sync failure (like `backup/src/pre_upgrade.rs` failing
        // on directory sync AFTER `manifest.json` was published).
        return fail(
            "backup_failed",
            "fault: simulated post-manifest directory sync failure".to_owned(),
        );
    }
    #[cfg(any(test, feature = "fault-injection"))]
    if matches!(
        ctx.fault,
        TakeoverFault::SnapshotDamagedAfterWrite
            | TakeoverFault::SnapshotCleanupFailure
            | TakeoverFault::SnapshotDiscardMarkerWriteFailure
    ) && let Err(e) = fault_damage_snapshot_database(ctx.app_dir)
    {
        return fail("backup_failed", e);
    }
    let manifest = match inspect_pre_300_backup_with_marker(ctx.app_dir) {
        (BackupState::Complete, Some(manifest)) => manifest,
        (BackupState::CorruptManifest(msg), _) => return fail("corrupt_backup", msg),
        (state, _) => {
            return fail(
                "corrupt_backup",
                format!("the pre-3.0.0 backup just written is not complete ({state:?})"),
            );
        }
    };
    if let Err(err) = verify_snapshot_restores(ctx.app_dir, &manifest) {
        return fail("corrupt_backup", err);
    }
    let coverage = match check_verified_backup_covers_live_accounts_db(ctx.app_dir, &manifest) {
        Ok(c) => c,
        Err(e) => return fail("corrupt_backup", e),
    };
    let seen = match observe_accounts_db(accounts_db) {
        Ok(s) => s,
        Err(e) => return fail("corrupt_backup", e),
    };
    #[cfg(any(test, feature = "fault-injection"))]
    let _ = crate::fault::reached("snapshot verified");
    if let Err(err) = clear_snapshot_verification_marker(ctx.app_dir) {
        return discard("backup_failed", err, false);
    }
    #[cfg(any(test, feature = "fault-injection"))]
    let _ = crate::fault::reached("marker cleared");
    Ok((seen, coverage))
}

/// What the user can do about a backup that is there but cannot be used. Without the
/// folder there is no backup, and the next launch writes one, or goes on when Step 7 has
/// already started.
fn with_backup_way_out(ctx: &TakeoverContext<'_>, detail: String) -> String {
    format!(
        "{detail}; to continue, move the folder {} somewhere else and open CashPilot again",
        ctx.app_dir.join("backups").display()
    )
}

/// Step 5, under `.migrate.lock` and only while Step 7 has not started: an earlier launch
/// stopped before it verified its snapshot, or could not remove a rejected one. The live
/// data is still what 2.x left, and it may be newer than that snapshot, so the snapshot is
/// discarded and Step 6b writes a new one. A marker without a snapshot is cleared too.
/// `Err` when a snapshot folder is still there or cannot be read.
fn settle_unverified_snapshot(app_dir: &Path) -> Result<(), String> {
    let state = crate::upgrade::inspect_pre_300_backup(app_dir);
    let marker = app_dir.join("backups").join(BACKUP_VERIFICATION_MARKER);
    let detail = match state {
        BackupState::Unverified(msg) => msg,
        BackupState::Absent if fs::symlink_metadata(&marker).is_ok() => {
            "no pre-3.0.0 backup was written".to_owned()
        }
        _ => return Ok(()),
    };
    let (detail, _) = discard_failed_snapshot(app_dir, detail, true, false, false);
    // The marker may stay, when its removal cannot be made durable. It says nothing without
    // a snapshot, and Step 6b writes it again before the next one.
    match crate::upgrade::inspect_pre_300_backup(app_dir) {
        BackupState::Absent => Ok(()),
        _ => Err(detail),
    }
}

/// Sync `dir` after files were removed from it, and say whether that proves that they stay
/// removed after a power loss. Windows has no call that does.
fn sync_removals(dir: &Path) -> std::io::Result<bool> {
    cashpilot_backup::sync_dir(dir)?;
    #[cfg(any(test, feature = "fault-injection"))]
    if crate::fault::unlinks_unproven() {
        return Ok(false);
    }
    Ok(cfg!(unix))
}

/// Remove a snapshot that a takeover wrote but could not admit. `marker_durable`: its
/// marker is known to be on disk for good.
///
/// Returns the refusal text and whether no later launch can trust the snapshot, also after
/// a power loss: its marker is durable, or the snapshot is durably gone. Only then may the
/// old helper write again (D12): once it does, the snapshot no longer matches the folder,
/// so one that could still be trusted would lose what the helper wrote.
fn discard_failed_snapshot(
    app_dir: &Path,
    detail: String,
    marker_durable: bool,
    force_cleanup_failure: bool,
    force_marker_write_failure: bool,
) -> (String, bool) {
    discard_failed_snapshot_with(
        app_dir,
        detail,
        marker_durable,
        force_cleanup_failure,
        force_marker_write_failure,
        sync_removals,
    )
}

fn discard_failed_snapshot_with(
    app_dir: &Path,
    detail: String,
    marker_durable: bool,
    force_cleanup_failure: bool,
    force_marker_write_failure: bool,
    sync_dir: impl Fn(&Path) -> std::io::Result<bool>,
) -> (String, bool) {
    let backups_root = app_dir.join("backups");
    let verification_marker = backups_root.join(BACKUP_VERIFICATION_MARKER);
    let mut errors = Vec::new();
    let marker_write = if force_marker_write_failure {
        Err(std::io::Error::other(
            "injected snapshot marker write failure",
        ))
    } else {
        write_private_durable(&verification_marker, detail.as_bytes())
    };
    // The marker is replaced by a rename, so a failed write leaves the earlier one.
    let rejected = match marker_write {
        Ok(()) => true,
        Err(marker_err) => {
            errors.push(format!(
                "could not mark the failed pre-3.0.0 backup as rejected {}: {marker_err}",
                verification_marker.display()
            ));
            marker_durable
                && fs::symlink_metadata(&verification_marker).is_ok_and(|meta| meta.is_file())
        }
    };
    let backup_dir = backups_root.join(crate::upgrade::BACKUP_DIR_NAME);
    // Unpublish the manifest first. If directory cleanup is interrupted, the
    // next launch still sees the rejection marker and cannot admit the snapshot.
    let manifest = backup_dir.join(crate::upgrade::BACKUP_MANIFEST_FILE);
    match fs::remove_file(&manifest) {
        Ok(()) => {
            if let Err(err) = sync_dir(&backup_dir) {
                errors.push(format!(
                    "could not sync {} after removing its manifest: {err}",
                    backup_dir.display()
                ));
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => errors.push(format!(
            "could not remove manifest {}: {err}",
            manifest.display()
        )),
    }
    #[cfg(any(test, feature = "fault-injection"))]
    let _ = crate::fault::reached("manifest removed");
    let cleanup_result = if force_cleanup_failure {
        Err(std::io::Error::other("injected snapshot cleanup failure"))
    } else {
        match fs::remove_dir_all(&backup_dir) {
            // The write failed before it made the folder: there is nothing to remove.
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            other => other,
        }
    };
    let gone = match cleanup_result {
        Err(err) => {
            errors.push(format!(
                "could not remove failed pre-3.0.0 backup {}: {err}",
                backup_dir.display()
            ));
            false
        }
        Ok(()) => match sync_dir(&backups_root) {
            Ok(proven) => proven,
            Err(err) => {
                errors.push(format!(
                    "could not sync the backups directory {} after cleanup: {err}",
                    backups_root.display()
                ));
                false
            }
        },
    };
    #[cfg(any(test, feature = "fault-injection"))]
    let _ = crate::fault::reached("snapshot removed");
    // The marker guards a snapshot that may still be there, or may come back. Once the
    // snapshot is durably gone it guards nothing.
    if gone {
        if let Err(err) = fs::remove_file(&verification_marker)
            && err.kind() != ErrorKind::NotFound
        {
            errors.push(format!(
                "could not remove the rejected snapshot marker {}: {err}",
                verification_marker.display()
            ));
        } else if let Err(err) = sync_dir(&backups_root) {
            errors.push(format!(
                "could not sync the backups directory {} after marker removal: {err}",
                backups_root.display()
            ));
        }
    }
    if errors.is_empty() {
        (detail, rejected || gone)
    } else {
        (format!("{detail}; {}", errors.join("; ")), rejected || gone)
    }
}

fn clear_snapshot_verification_marker(app_dir: &Path) -> Result<(), String> {
    let backups_root = app_dir.join("backups");
    let marker = backups_root.join(BACKUP_VERIFICATION_MARKER);
    fs::remove_file(&marker).map_err(|e| {
        format!(
            "cannot clear the verified pre-3.0.0 marker {}: {e}",
            marker.display()
        )
    })?;
    // On an error the caller discards the snapshot, and marks it again first.
    cashpilot_backup::sync_dir(&backups_root).map_err(|e| {
        format!(
            "cannot sync the backups directory {} after clearing the verified marker: {e}",
            backups_root.display()
        )
    })
}

#[cfg(test)]
mod d12_invalidation_tests {
    use super::*;
    use crate::upgrade::{BACKUP_DIR_NAME, BACKUP_MANIFEST_FILE};

    fn published_snapshot() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let app = tempfile::TempDir::new().unwrap();
        let backups = app.path().join("backups");
        let backup_dir = backups.join(BACKUP_DIR_NAME);
        fs::create_dir_all(&backup_dir).unwrap();
        fs::write(backup_dir.join(BACKUP_MANIFEST_FILE), b"manifest").unwrap();
        let marker = backups.join(BACKUP_VERIFICATION_MARKER);
        fs::write(&marker, b"pending").unwrap();
        (app, backup_dir, marker)
    }

    /// Neither a durable marker nor a durable removal: the old helper stays off.
    #[test]
    fn sync_failure_without_a_durable_marker_withholds_rollback() {
        let (app, backup_dir, marker) = published_snapshot();
        let (detail, invalidated) = discard_failed_snapshot_with(
            app.path(),
            "snapshot failed".to_owned(),
            false,
            false,
            true,
            |_path| Err(std::io::Error::other("injected sync failure")),
        );
        assert!(
            !invalidated,
            "rollback must remain withheld after sync failure"
        );
        assert!(detail.contains("injected sync failure"));
        assert!(!backup_dir.join(BACKUP_MANIFEST_FILE).exists());
        assert!(marker.is_file(), "the marker still guards the snapshot");
    }

    /// A folder sync that does nothing proves nothing: the marker stays, and it is what
    /// allows the rollback. Without a durable marker there is none.
    #[test]
    fn a_removal_that_is_not_proven_keeps_the_marker_and_counts_for_nothing() {
        for (marker_durable, marker_write_fails, allowed) in [
            (false, false, true),
            (true, true, true),
            (false, true, false),
        ] {
            let (app, backup_dir, marker) = published_snapshot();
            let (detail, invalidated) = discard_failed_snapshot_with(
                app.path(),
                "snapshot failed".to_owned(),
                marker_durable,
                false,
                marker_write_fails,
                |_path| Ok(false),
            );
            assert_eq!(
                invalidated, allowed,
                "durable {marker_durable}, write fails {marker_write_fails}: {detail}"
            );
            assert!(!backup_dir.exists());
            assert!(marker.is_file(), "the snapshot may come back");
        }
        // A marker that was durable once but is gone now guards nothing.
        let (app, _, marker) = published_snapshot();
        fs::remove_file(marker).unwrap();
        let (_, invalidated) =
            discard_failed_snapshot_with(app.path(), String::new(), true, false, true, |_path| {
                Ok(false)
            });
        assert!(!invalidated);
    }

    /// A full disk fails the marker write as well. The snapshot is still durably gone, so
    /// the old helper may resume and the next launch may try again.
    #[test]
    fn a_failed_marker_write_leaves_no_marker_once_the_snapshot_is_gone() {
        let (app, backup_dir, marker) = published_snapshot();
        let (detail, invalidated) =
            discard_failed_snapshot(app.path(), "disk full".to_owned(), false, false, true);
        assert!(invalidated, "{detail}");
        assert!(detail.contains("could not mark"), "{detail}");
        assert!(!backup_dir.exists());
        assert!(!marker.exists(), "nothing is left for the marker to guard");
    }

    /// The snapshot write can fail before its folder exists. That is a clean discard.
    #[test]
    fn a_snapshot_that_never_got_a_folder_is_gone() {
        let app = tempfile::TempDir::new().unwrap();
        let (detail, invalidated) =
            discard_failed_snapshot(app.path(), "no room".to_owned(), false, false, false);
        assert_eq!((detail.as_str(), invalidated), ("no room", true));
        assert!(
            !app.path()
                .join("backups")
                .join(BACKUP_VERIFICATION_MARKER)
                .exists()
        );
    }
}

#[cfg(test)]
mod restored_job_tests {
    use super::*;

    fn wait(ran_before: bool, answers: &[Result<bool, &str>]) -> (Result<(), String>, usize) {
        let mut asked = 0;
        let result = wait_for_restored_job("job", ran_before, Duration::from_secs(1), |_| {
            let answer = answers[asked.min(answers.len() - 1)];
            asked += 1;
            answer.map_err(str::to_owned)
        });
        (result, asked)
    }

    #[test]
    fn a_job_that_takes_a_moment_to_start_is_a_good_rollback() {
        assert_eq!(wait(true, &[Ok(false), Ok(false), Ok(true)]), (Ok(()), 3));
        assert_eq!(wait(true, &[Ok(true)]), (Ok(()), 1));
    }

    #[test]
    fn a_job_that_was_idle_only_has_to_be_there() {
        assert_eq!(wait(false, &[Ok(false)]), (Ok(()), 1));
        assert_eq!(wait(false, &[Ok(true)]), (Ok(()), 1));
    }

    #[test]
    fn a_job_that_never_starts_or_is_another_one_is_a_failed_rollback() {
        let (result, asked) = wait(true, &[Ok(false)]);
        assert!(result.unwrap_err().contains("did not start running"));
        assert!(asked > 1);
        let (result, asked) = wait(true, &[Ok(false), Err("another program")]);
        assert_eq!(
            (result.unwrap_err().as_str(), asked),
            ("another program", 2)
        );
    }
}

/// Flip one byte of the snapshot's copy of the Accounts database, as disk damage would.
#[cfg(any(test, feature = "fault-injection"))]
fn fault_damage_snapshot_database(app_dir: &Path) -> Result<(), String> {
    let copy = app_dir
        .join("backups")
        .join(crate::upgrade::BACKUP_DIR_NAME)
        .join("data")
        .join(DATABASE_NAME);
    let mut bytes = fs::read(&copy).map_err(|e| format!("fault: {e}"))?;
    let last = bytes
        .len()
        .checked_sub(1)
        .ok_or("fault: empty snapshot database")?;
    bytes[last] ^= 0xff;
    fs::write(&copy, bytes).map_err(|e| format!("fault: {e}"))
}

fn observe_accounts_db(db: &Path) -> Result<Option<AccountsDbIdentity>, String> {
    match fs::symlink_metadata(db) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot stat {}: {e}", db.display())),
        Ok(_) => accounts_db_identity(db).map(Some),
    }
}

/// How long Step 9 waits for SQLite's writer lock on an admitted-empty database: the
/// budget Step 7's migration gives the same lock.
const DONE_WRITER_LOCK_WAIT: Duration = Duration::from_secs(30);

/// For a database admitted only because it was empty: take SQLite's writer lock on the
/// file Step 7 migrated and prove, under that lock, that the path still names that file
/// and that it holds no rows. The returned connection holds the lock (an open
/// `BEGIN IMMEDIATE`) until the caller has written `Done`. `Err` holds the refusal text.
fn hold_admitted_empty_db_for_done(
    db: &Path,
    migrated: Option<&AccountsDbIdentity>,
) -> Result<rusqlite::Connection, String> {
    let refuse = |why: String| {
        format!(
            "the Accounts database {} cannot be checked before Done ({why}); refusing to report the takeover done",
            db.display()
        )
    };
    let Some(migrated) = migrated else {
        return Err(refuse("Step 7 checked no database".to_owned()));
    };
    let same_file = || match observe_accounts_db(db) {
        Ok(Some(live)) if &live == migrated => Ok(()),
        Ok(_) => Err(format!(
            "the Accounts database {} changed after Step 7 migrated it; refusing to report the takeover done",
            db.display()
        )),
        Err(e) => Err(e),
    };
    same_file()?;
    let conn = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| refuse(format!("cannot open it: {e}")))?;
    conn.busy_timeout(DONE_WRITER_LOCK_WAIT)
        .map_err(|e| refuse(format!("cannot set its busy timeout: {e}")))?;
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| refuse(format!("cannot take its writer lock: {e}")))?;
    // The path named the migrated file before the open and still names it under the
    // lock, so the locked connection is on that file.
    same_file()?;
    if !connection_holds_no_rows(&conn, db)? {
        return Err(format!(
            "the Accounts database {} held no rows when the pre-3.0.0 backup was checked, but rows were added after Step 7 migrated it and the backup does not cover them; refusing to report the takeover done",
            db.display()
        ));
    }
    Ok(conn)
}

/// A writer tries to add a row, without waiting for the lock, while Step 9 publishes
/// `Done`. Its result is ignored: the test reads the database afterwards.
#[cfg(any(test, feature = "fault-injection"))]
fn fault_try_add_accounts_row_without_waiting(db: &Path) {
    if let Ok(conn) = rusqlite::Connection::open(db) {
        let _ = conn.busy_timeout(Duration::ZERO);
        let _ = conn.execute(
            "INSERT INTO earnings(platform,balance,currency,created_at) VALUES ('p',2,'USD','then')",
            [],
        );
    }
}

#[cfg(any(test, feature = "fault-injection"))]
fn fault_swap_manifest_to_list_accounts_db(app_dir: &Path) -> Result<(), String> {
    let path = app_dir
        .join("backups")
        .join(crate::upgrade::BACKUP_DIR_NAME)
        .join(crate::upgrade::BACKUP_MANIFEST_FILE);
    let raw = fs::read(&path).map_err(|e| format!("fault: {e}"))?;
    let mut manifest: crate::upgrade::BackupManifest =
        serde_json::from_slice(&raw).map_err(|e| format!("fault: {e}"))?;
    let db_rel = format!("data/{DATABASE_NAME}");
    manifest.files.insert(db_rel.clone(), "0".repeat(64));
    manifest.sqlite_files.push(db_rel);
    let out = serde_json::to_vec(&manifest).map_err(|e| format!("fault: {e}"))?;
    fs::write(&path, out).map_err(|e| format!("fault: {e}"))
}

#[cfg(any(test, feature = "fault-injection"))]
fn fault_create_accounts_db_with_row(db: &Path) -> Result<(), String> {
    let conn = rusqlite::Connection::open(db).map_err(|e| format!("fault: {e}"))?;
    conn.execute_batch("CREATE TABLE IF NOT EXISTS t2x(v); INSERT INTO t2x VALUES (1);")
        .map_err(|e| format!("fault: {e}"))
}
