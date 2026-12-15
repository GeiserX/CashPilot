//! Desktop 3.0 window takeover engine, preflight (`--check`), exclusive `.migrate.lock`,
//! and fail-closed `backups/pre-3.0.0/` verification.
//!
//! Takeover order (C1 lead decision):
//! 1. Stop the 2.x helper (window only; `--daemon` refuses to stop its own job);
//! 2. Verify it stopped (`stop_and_wait`);
//! 3. Acquire exclusive `<appDir>/.migrate.lock`;
//! 4. Verify pre-3.0.0 backup (M1: fail closed on corrupt/incomplete manifest; never overwrite
//!    a backup with a manifest; `c2` wires B17b's shared `backup.rs` creation here);
//! 5. Migrate (`Store::open_with_accounts` + atomic write tx, keychain + no-mint across all
//!    `ENCRYPTED_COLUMNS` and `native/state.json`, `config.json` carry-over, preserve
//!    `native/state.json` plaintext per M2, persisted UUID `data/.client_id` per M4);
//! 6. Re-register the 3.0 helper with `--data-dir` (`helper.install(...)`) when a helper was
//!    installed, and clear the daemon handoff marker.

use crate::client_id::{ClientIdentity, device_hostname};
use crate::config::{
    CarryOverEvent, carry_over_env_into_config, detect_desktop_1x, load_config, save_config,
};
use crate::crypto::{load_native_registry_or_empty, write_private_atomic};
use crate::helper::{DEFAULT_STOP_POLL, DEFAULT_STOP_TIMEOUT, HelperManager};
use crate::keychain::{
    KeychainBackend, first_ciphertext_sample, preflight_master_key, resolve_master_key_with_sample,
};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const MIGRATE_LOCK_FILE: &str = crate::takeover::TAKEOVER_LOCK_FILE;
pub const BACKUP_DIR_NAME: &str = "pre-3.0.0";
pub const BACKUP_MANIFEST_FILE: &str = "manifest.json";
pub const MIGRATIONS_LOG_FILE: &str = "migrations.json";
const MIGRATIONS_PENDING_FILE: &str = ".migrations-pending.json";

/// Fault-injection hook compiled ONLY into test / `fault-injection` builds (Minor 4, M8).
#[cfg(any(test, feature = "fault-injection"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FaultPoint {
    #[default]
    None,
    /// Fail INSIDE the schema SQLite transaction after a write so SQLite rolls back atomically.
    DuringSchemaStep,
    /// Fail during key reading (row 18: refuses without minting).
    DuringKeyRead,
    /// Simulate insufficient free disk space during preflight.
    InsufficientDiskSpace,
    /// Fail immediately after `config.json` atomic rename, before DB migration.
    AfterConfigWrite,
    /// Fail immediately after DB schema commit, before `data/.client_id` persistence.
    AfterDbCommit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupManifest {
    pub version: String,
    pub files: BTreeMap<String, String>,
}

/// Fail-closed state of `<appDir>/backups/pre-3.0.0/` (M1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupState {
    /// No `backups/pre-3.0.0/` directory yet (c2's shared backup module will create it).
    Absent,
    /// `manifest.json` is present and every listed file matches its SHA-256 -> NEVER overwrite.
    Complete,
    /// `manifest.json` is present but corrupt or a listed file is missing/modified -> REFUSE, NEVER overwrite.
    CorruptManifest(String),
    /// `backups/pre-3.0.0/` exists without `manifest.json` -> incomplete (c2's shared backup module redoes it).
    IncompleteNoManifest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckFinding {
    pub level: String,
    pub code: String,
    pub message: String,
}

/// Output of `cashpilot-desktop --check [--upgrade] [--json]` (§3.9, §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckReport {
    /// 0 = ready, 1 = refuse, 2 = warnings.
    pub exit_code: u8,
    pub app_dir: String,
    pub backup_needed: bool,
    pub planned_steps: Vec<String>,
    pub findings: Vec<CheckFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeOutcome {
    pub stopped_legacy_helper: bool,
    pub reregistered_helper: bool,
    pub carry_over_events: Vec<CarryOverEvent>,
    pub client_id: ClientIdentity,
    pub steps_applied: Vec<String>,
}

pub struct UpgradeContext<'a> {
    pub app_dir: &'a Path,
    pub custom_data_dir: Option<&'a Path>,
    pub env: &'a BTreeMap<String, String>,
    pub keychain: &'a dyn KeychainBackend,
    pub helper: &'a dyn HelperManager,
    pub current_exe: &'a str,
    pub current_version: &'a str,
    pub legacy_hostname: Option<&'a str>,
    pub self_is_daemon: bool,
    pub stop_timeout: Duration,
    pub stop_poll_interval: Duration,
    #[cfg(any(test, feature = "fault-injection"))]
    pub fault: FaultPoint,
}

impl<'a> UpgradeContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app_dir: &'a Path,
        custom_data_dir: Option<&'a Path>,
        env: &'a BTreeMap<String, String>,
        keychain: &'a dyn KeychainBackend,
        helper: &'a dyn HelperManager,
        current_exe: &'a str,
        current_version: &'a str,
        legacy_hostname: Option<&'a str>,
        self_is_daemon: bool,
    ) -> Self {
        Self {
            app_dir,
            custom_data_dir,
            env,
            keychain,
            helper,
            current_exe,
            current_version,
            legacy_hostname,
            self_is_daemon,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            stop_poll_interval: DEFAULT_STOP_POLL,
            #[cfg(any(test, feature = "fault-injection"))]
            fault: FaultPoint::None,
        }
    }

    pub fn default_stop_timeout() -> Duration {
        DEFAULT_STOP_TIMEOUT
    }

    pub fn default_stop_poll() -> Duration {
        DEFAULT_STOP_POLL
    }
}

/// Open a regular file without following a final symlink on Unix (`O_NOFOLLOW`),
/// verifying on the opened handle that it is a regular file.
fn open_regular_file_nofollow(path: &Path) -> Result<(fs::File, fs::Metadata), String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    Ok((file, meta))
}

/// Inspect `<appDir>/backups/pre-3.0.0/` without modifying anything (M1, #48).
/// A backup with `manifest.json` present is NEVER overwritten; if corrupt, aliased
/// (symlinked root/manifest, hard-linked file), or missing listed files, returns
/// `BackupState::CorruptManifest` so the upgrade refuses.
pub fn inspect_pre_300_backup(app_dir: &Path) -> BackupState {
    let backups_root = app_dir.join("backups");
    match fs::symlink_metadata(&backups_root) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return BackupState::CorruptManifest(format!(
                "backups directory {} is a symbolic link; refusing to trust non-independent backup root",
                backups_root.display()
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return BackupState::CorruptManifest(format!(
                "backups path {} is not a directory",
                backups_root.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return BackupState::Absent,
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "backups directory {} is unreadable: {e}",
                backups_root.display()
            ));
        }
    }

    let backup_dir = backups_root.join(BACKUP_DIR_NAME);
    match fs::symlink_metadata(&backup_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup root {} is a symbolic link; refusing to trust aliased backup root",
                backup_dir.display()
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup root {} is not a directory",
                backup_dir.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return BackupState::Absent,
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup root {} is unreadable: {e}",
                backup_dir.display()
            ));
        }
    }

    let manifest_path = backup_dir.join(BACKUP_MANIFEST_FILE);
    match fs::symlink_metadata(&manifest_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is a symbolic link; refusing to trust aliased manifest",
                manifest_path.display()
            ));
        }
        Ok(meta) if !meta.is_file() => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is not a regular file",
                manifest_path.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return BackupState::IncompleteNoManifest;
        }
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is unreadable: {e}",
                manifest_path.display()
            ));
        }
    }

    let (mut manifest_file, manifest_meta) = match open_regular_file_nofollow(&manifest_path) {
        Ok(v) => v,
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is unreadable: {e}; refusing to overwrite an existing backup",
                manifest_path.display()
            ));
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if manifest_meta.nlink() > 1 {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is hard-linked (nlink={}); refusing to trust non-independent manifest",
                manifest_path.display(),
                manifest_meta.nlink()
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = manifest_meta;

    let mut raw = String::new();
    if let Err(e) = std::io::Read::read_to_string(&mut manifest_file, &mut raw) {
        return BackupState::CorruptManifest(format!(
            "pre-3.0.0 backup manifest {} is unreadable: {e}; refusing to overwrite an existing backup",
            manifest_path.display()
        ));
    }
    let manifest: BackupManifest = match serde_json::from_str(&raw) {
        Ok(m) => m,
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is corrupt JSON: {e}; refusing to overwrite an existing backup",
                manifest_path.display()
            ));
        }
    };
    if manifest.files.is_empty() {
        return BackupState::CorruptManifest(format!(
            "pre-3.0.0 backup manifest {} lists no files; refusing to treat an empty manifest as complete",
            manifest_path.display()
        ));
    }
    let canonical_backup_dir = match fs::canonicalize(&backup_dir) {
        Ok(p) => p,
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup directory {} cannot be resolved: {e}",
                backup_dir.display()
            ));
        }
    };
    if let Ok(canonical_app_dir) = fs::canonicalize(app_dir)
        && (canonical_backup_dir == canonical_app_dir
            || canonical_app_dir.starts_with(&canonical_backup_dir))
    {
        return BackupState::CorruptManifest(format!(
            "pre-3.0.0 backup directory {} aliases the live app folder; refusing to trust non-independent backup",
            backup_dir.display()
        ));
    }

    // C1B-SPEC manifest rule (T16/T17, #48): check ONLY the manifest's own recorded entries
    // against the backup's contents, never against the live app folder (which changes
    // after the first launch). Confine every entry path to `backup_dir`, reject symlinks
    // and hard-linked files, require independent regular files, and hash the opened handle.
    for (rel, expected_hash) in &manifest.files {
        let rel_path = Path::new(rel);
        let bytes = rel.as_bytes();
        let has_windows_drive_prefix =
            bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        let starts_with_root_sep = rel.starts_with('/') || rel.starts_with('\\');
        if rel.is_empty()
            || crate::paths::is_absolute_any_os(rel_path)
            || has_windows_drive_prefix
            || starts_with_root_sep
            || rel_path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
            || rel.split(['/', '\\']).any(|seg| seg == "..")
        {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} contains unsafe entry path {rel}; refusing to traverse outside backup folder",
                manifest_path.display()
            ));
        }
        // Reject symlinks anywhere along the relative entry path so the backup cannot
        // point at live files outside `backup_dir`.
        let mut cursor = backup_dir.clone();
        for comp in rel_path.components() {
            if let std::path::Component::Normal(seg) = comp {
                cursor.push(seg);
                match fs::symlink_metadata(&cursor) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return BackupState::CorruptManifest(format!(
                            "pre-3.0.0 backup manifest {} entry {rel} traverses a symbolic link; refusing to trust non-independent backup",
                            manifest_path.display()
                        ));
                    }
                    Ok(_) => {}
                    Err(_) => {
                        return BackupState::CorruptManifest(format!(
                            "pre-3.0.0 backup manifest {} references missing file {rel}; refusing to overwrite an existing backup",
                            manifest_path.display()
                        ));
                    }
                }
            }
        }
        let file_path = backup_dir.join(rel_path);
        match fs::canonicalize(&file_path) {
            Ok(p) if p.starts_with(&canonical_backup_dir) => {}
            Ok(_) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} entry {rel} resolves outside backup directory",
                    manifest_path.display()
                ));
            }
            Err(_) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} references missing file {rel}; refusing to overwrite an existing backup",
                    manifest_path.display()
                ));
            }
        }
        let (mut opened, file_meta) = match open_regular_file_nofollow(&file_path) {
            Ok(v) => v,
            Err(e) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} entry {rel} is not an independent regular file: {e}",
                    manifest_path.display()
                ));
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if file_meta.nlink() > 1 {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} entry {rel} is hard-linked (nlink={}); refusing to trust non-independent backup",
                    manifest_path.display(),
                    file_meta.nlink()
                ));
            }
            let live_candidate = app_dir.join(rel_path);
            if let Ok(live_meta) = fs::symlink_metadata(&live_candidate)
                && live_meta.dev() == file_meta.dev()
                && live_meta.ino() == file_meta.ino()
            {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} entry {rel} aliases the live file; refusing to trust non-independent backup",
                    manifest_path.display()
                ));
            }
        }
        #[cfg(not(unix))]
        let _ = file_meta;

        match sha256_reader(&mut opened, &file_path) {
            Ok(actual) if &actual == expected_hash => {}
            Ok(_) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} hash mismatch for {rel}; refusing to overwrite an existing backup",
                    manifest_path.display()
                ));
            }
            Err(_) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} references missing file {rel}; refusing to overwrite an existing backup",
                    manifest_path.display()
                ));
            }
        }
    }
    BackupState::Complete
}

/// Pure preflight (`--check [--upgrade]`): inspects `app_dir`, `config.json`,
/// `backups/pre-3.0.0/`, `native/state.json`, keychain/no-mint rule, and DB
/// compatibility without writing anything.
pub fn run_preflight(ctx: &UpgradeContext<'_>) -> CheckReport {
    let mut findings = Vec::new();
    let mut planned_steps = Vec::new();
    let mut refused = false;
    let mut warned = false;

    // 1. Check backup state (M1: fail closed on corrupt manifest; never overwrite).
    let backup_state = inspect_pre_300_backup(ctx.app_dir);
    let backup_needed = matches!(
        backup_state,
        BackupState::Absent | BackupState::IncompleteNoManifest
    );
    match &backup_state {
        BackupState::CorruptManifest(msg) => {
            refused = true;
            findings.push(CheckFinding {
                level: "refuse".to_owned(),
                code: "corrupt_backup_manifest".to_owned(),
                message: msg.clone(),
            });
        }
        BackupState::IncompleteNoManifest => {
            planned_steps
                .push("redo incomplete backups/pre-3.0.0/ (via c2 backup module)".to_owned());
        }
        BackupState::Absent => {
            planned_steps.push("create backups/pre-3.0.0/ (via c2 backup module)".to_owned());
        }
        BackupState::Complete => {}
    }

    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == FaultPoint::InsufficientDiskSpace && backup_needed {
        refused = true;
        findings.push(CheckFinding {
            level: "refuse".to_owned(),
            code: "insufficient_disk_space".to_owned(),
            message: "insufficient free disk space for pre-3.0.0 backup".to_owned(),
        });
    }

    // 2. Load config.json and check Desktop 1.x refusal (D5, matrix row 27).
    match load_config(ctx.app_dir) {
        Err(err) => {
            refused = true;
            findings.push(CheckFinding {
                level: "refuse".to_owned(),
                code: "invalid_config".to_owned(),
                message: err,
            });
        }
        Ok((mut cfg, exists)) => {
            if exists && let Some(reason) = detect_desktop_1x(ctx.app_dir, &cfg) {
                refused = true;
                findings.push(CheckFinding {
                    level: "refuse".to_owned(),
                    code: "desktop_1x_unsupported".to_owned(),
                    message: reason,
                });
            }
            if !cfg.legacy_timezone.is_empty() || cfg.legacy_auto_update {
                warned = true;
                findings.push(CheckFinding {
                    level: "warn".to_owned(),
                    code: "dead_settings_removed".to_owned(),
                    message:
                        "dead config.json fields (timezone/autoUpdate) will be dropped on save"
                            .to_owned(),
                });
            }
            let carry = carry_over_env_into_config(&mut cfg, ctx.env);
            if !carry.is_empty() {
                planned_steps.push(format!(
                    "carry over {} environment setting(s) into config.json",
                    carry.len()
                ));
            }
        }
    }

    // 3. Validate any existing `data/.client_id` before mutation.
    if let Err(err) = ClientIdentity::validate_existing(ctx.app_dir) {
        refused = true;
        findings.push(CheckFinding {
            level: "refuse".to_owned(),
            code: "invalid_client_id".to_owned(),
            message: err,
        });
    }

    // 3b. Tolerate corrupt native/state.json as empty (matching Go readRegistry(), Item 7).
    let _ = load_native_registry_or_empty(ctx.app_dir);

    // 4. Inspect DB compatibility & ciphertext (without creating -wal/-shm sidecars in the live dir)
    //    + native/state.json envEnc + keychain no-mint rule (C2, M3).
    let db_path = ctx.app_dir.join("data").join(DATABASE_NAME);
    let mut sample_ciphertext: Option<String> = None;
    let mut native_parse_corrupt = false;
    if db_path.exists() {
        match open_db_readonly_without_sidecars(&db_path) {
            Err(err) => {
                refused = true;
                findings.push(CheckFinding {
                    level: "refuse".to_owned(),
                    code: "database_unreadable".to_owned(),
                    message: format!("cannot open {}: {err}", db_path.display()),
                });
            }
            Ok(guard) => {
                if let Err(err) = Store::validate_accounts_readonly(guard.connection()) {
                    refused = true;
                    findings.push(CheckFinding {
                        level: "refuse".to_owned(),
                        code: "database_incompatible".to_owned(),
                        message: format!("incompatible Desktop database: {err}"),
                    });
                } else {
                    match first_ciphertext_sample(Some(guard.connection()), ctx.app_dir) {
                        Ok(v) => sample_ciphertext = v,
                        Err(err) if err.starts_with("failed to parse native/state.json:") => {
                            // Corrupt native/state.json JSON is tolerated ONLY if a valid master
                            // key already exists (never permits minting).
                            native_parse_corrupt = true;
                        }
                        Err(err) => {
                            refused = true;
                            findings.push(CheckFinding {
                                level: "refuse".to_owned(),
                                code: "database_query_failed".to_owned(),
                                message: err,
                            });
                        }
                    }
                }
            }
        }
    } else {
        match first_ciphertext_sample(None, ctx.app_dir) {
            Ok(v) => sample_ciphertext = v,
            Err(err) if err.starts_with("failed to parse native/state.json:") => {
                native_parse_corrupt = true;
            }
            Err(err) => {
                refused = true;
                findings.push(CheckFinding {
                    level: "refuse".to_owned(),
                    code: "native_state_unreadable".to_owned(),
                    message: err,
                });
            }
        }
    }

    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == FaultPoint::DuringKeyRead {
        refused = true;
        findings.push(CheckFinding {
            level: "refuse".to_owned(),
            code: "key_read_fault".to_owned(),
            message: "fault injected during master key reading; refusing without minting"
                .to_owned(),
        });
    }

    if !refused
        && let Err(err) = preflight_master_key(
            ctx.keychain,
            ctx.app_dir,
            sample_ciphertext.is_some() || native_parse_corrupt,
            sample_ciphertext.as_deref(),
        )
    {
        refused = true;
        let code = match err {
            crate::keychain::MasterKeyError::KeychainLocked(_) => "keychain_unavailable_or_locked",
            _ => "master_key_unreadable",
        };
        findings.push(CheckFinding {
            level: "refuse".to_owned(),
            code: code.to_owned(),
            message: err.to_string(),
        });
    }

    if !ClientIdentity::file_path(ctx.app_dir).exists() {
        planned_steps.push("initialize persisted UUID data/.client_id".to_owned());
    }

    let exit_code = if refused {
        1
    } else if warned {
        2
    } else {
        0
    };

    CheckReport {
        exit_code,
        app_dir: ctx.app_dir.display().to_string(),
        backup_needed,
        planned_steps,
        findings,
    }
}

/// Parameters for the single shared migration routine used by GUI, daemon, and `run_upgrade`.
pub(crate) struct MigrationParams<'a> {
    pub app_dir: &'a Path,
    pub env: &'a BTreeMap<String, String>,
    pub keychain: &'a dyn KeychainBackend,
    pub legacy_hostname: Option<&'a str>,
    pub require_backup_for_legacy: bool,
    #[cfg(any(test, feature = "fault-injection"))]
    pub fault: FaultPoint,
}

pub(crate) struct MigrationResult {
    pub carry_over_events: Vec<CarryOverEvent>,
    pub client_id: ClientIdentity,
    pub steps_applied: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingMigrationIntent {
    op_id: String,
    steps: Vec<String>,
}

/// Execute the Desktop data migration under the shared `.takeover.lock` (preflight,
/// fail-closed `backups/pre-3.0.0/` verification, schema tx, keychain + no-mint,
/// config carry-over, native/state.json preservation, UUID `.client_id`).
///
/// Full takeover orchestration (process stop + registration rewrite) lives in `crate::takeover::run`.
pub fn run_upgrade(ctx: &UpgradeContext<'_>) -> Result<UpgradeOutcome, String> {
    // If app_dir does not exist yet, run preflight first so a refused preflight
    // creates no directories on disk.
    if !ctx.app_dir.exists() {
        let preflight = run_preflight(ctx);
        if preflight.exit_code == 1 {
            let msgs: Vec<&str> = preflight
                .findings
                .iter()
                .filter(|f| f.level == "refuse")
                .map(|f| f.message.as_str())
                .collect();
            return Err(msgs.join("; "));
        }
        fs::create_dir_all(ctx.app_dir).map_err(|e| {
            format!(
                "failed to create app directory {}: {e}",
                ctx.app_dir.display()
            )
        })?;
    }

    // Exclusive shared lock (`.takeover.lock`, same lock as GUI and daemon takeover).
    let lock_path = ctx.app_dir.join(MIGRATE_LOCK_FILE);
    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("failed to open {MIGRATE_LOCK_FILE}: {e}"))?;
    lock_file
        .lock()
        .map_err(|e| format!("failed to acquire exclusive {MIGRATE_LOCK_FILE}: {e}"))?;

    let result = (|| {
        // Re-run preflight UNDER the shared lock so concurrent callers cannot race.
        let preflight = run_preflight(ctx);
        if preflight.exit_code == 1 {
            let msgs: Vec<&str> = preflight
                .findings
                .iter()
                .filter(|f| f.level == "refuse")
                .map(|f| f.message.as_str())
                .collect();
            return Err(msgs.join("; "));
        }
        let res = run_migration_locked(MigrationParams {
            app_dir: ctx.app_dir,
            env: ctx.env,
            keychain: ctx.keychain,
            legacy_hostname: ctx.legacy_hostname,
            require_backup_for_legacy: true,
            #[cfg(any(test, feature = "fault-injection"))]
            fault: ctx.fault,
        })?;
        Ok(UpgradeOutcome {
            stopped_legacy_helper: false,
            reregistered_helper: false,
            carry_over_events: res.carry_over_events,
            client_id: res.client_id,
            steps_applied: res.steps_applied,
        })
    })();
    let _ = lock_file.unlock();
    result
}

/// Single unified migration routine called under `.takeover.lock` by BOTH
/// `takeover::run` (GUI + daemon) and `upgrade::run_upgrade`.
pub(crate) fn run_migration_locked(params: MigrationParams<'_>) -> Result<MigrationResult, String> {
    // 1. Validate existing `data/.client_id` UNDER the lock before any mutation or backup skip.
    let existing_client_id = ClientIdentity::validate_existing(params.app_dir)?;
    let client_id_existed = existing_client_id.is_some();

    let data_dir = params.app_dir.join("data");
    let db_path = data_dir.join(DATABASE_NAME);
    let db_existed = db_path.exists();
    let (mut cfg, cfg_existed) = load_config(params.app_dir)?;
    let is_legacy = (cfg_existed || db_existed) && !client_id_existed;

    // 2. Fail-closed pre-3.0.0 backup verification before mutating a legacy install.
    if params.require_backup_for_legacy {
        match inspect_pre_300_backup(params.app_dir) {
            BackupState::Complete => {}
            BackupState::CorruptManifest(msg) => return Err(msg),
            BackupState::Absent | BackupState::IncompleteNoManifest if is_legacy => {
                return Err(
                    "complete backups/pre-3.0.0/ with manifest.json is required before upgrading an existing install"
                        .to_owned(),
                );
            }
            BackupState::Absent | BackupState::IncompleteNoManifest => {}
        }
    }

    // 3. Validate/resolve the master key BEFORE mutating config.json or the database
    //    so a locked/missing/wrong key never leaves partially applied state.
    #[cfg(any(test, feature = "fault-injection"))]
    if params.fault == FaultPoint::DuringKeyRead {
        return Err("fault injected during master key read".to_owned());
    }
    let (pre_sample, pre_native_corrupt) = if db_existed {
        let guard = open_db_readonly_without_sidecars(&db_path)
            .map_err(|e| format!("cannot open {}: {e}", db_path.display()))?;
        match first_ciphertext_sample(Some(guard.connection()), params.app_dir) {
            Ok(sample) => (sample, false),
            Err(err) if err.starts_with("failed to parse native/state.json:") => (None, true),
            Err(err) => return Err(err),
        }
    } else {
        match first_ciphertext_sample(None, params.app_dir) {
            Ok(sample) => (sample, false),
            Err(err) if err.starts_with("failed to parse native/state.json:") => (None, true),
            Err(err) => return Err(err),
        }
    };
    let _resolved_key = resolve_master_key_with_sample(
        params.keychain,
        params.app_dir,
        pre_sample.is_some() || pre_native_corrupt,
        pre_sample.as_deref(),
        true,
    )
    .map_err(|e| e.to_string())?;

    // 4. Compute planned migration steps and persist intent BEFORE any mutation (#54, #55).
    let carry_over_events = carry_over_env_into_config(&mut cfg, params.env);
    let had_dead_fields = !cfg.legacy_timezone.is_empty() || cfg.legacy_auto_update;
    let mut planned_steps = Vec::new();
    if !client_id_existed {
        planned_steps.push("identity:uuid-client-id".to_owned());
    }
    if !carry_over_events.is_empty() {
        planned_steps.push("config:env-carry-over".to_owned());
    }
    if had_dead_fields {
        planned_steps.push("config:drop-dead-fields".to_owned());
    }

    let pending_path = params.app_dir.join(MIGRATIONS_PENDING_FILE);
    let mut intent = load_pending_migrations(&pending_path)?;
    for step in &planned_steps {
        if !intent.steps.contains(step) {
            intent.steps.push(step.clone());
        }
    }
    if !intent.steps.is_empty() {
        let intent_bytes = serde_json::to_vec(&intent)
            .map_err(|e| format!("failed to serialize pending migrations intent: {e}"))?;
        write_private_atomic(&pending_path, &intent_bytes)
            .map_err(|e| format!("failed to persist migration intent: {e}"))?;
    }

    let mut steps_applied = Vec::new();

    // 5. For a fresh install, initialize `data/.client_id` (merged=true) before creating
    //    config.json or the database so a transient error cannot leave newly created files
    //    behind that would cause a retry to misclassify as legacy.
    let mut fresh_client_id: Option<ClientIdentity> = None;
    if !is_legacy && !client_id_existed {
        let id = ClientIdentity::load_or_init(params.app_dir, None)?;
        steps_applied.push("identity:uuid-client-id".to_owned());
        fresh_client_id = Some(id);
    }

    // 6. Write `config.json` atomically if changed or absent.
    if !carry_over_events.is_empty() || had_dead_fields || !cfg_existed {
        save_config(params.app_dir, &cfg)?;
        if !carry_over_events.is_empty() {
            steps_applied.push("config:env-carry-over".to_owned());
        }
        if had_dead_fields {
            steps_applied.push("config:drop-dead-fields".to_owned());
        }
    }
    #[cfg(any(test, feature = "fault-injection"))]
    if params.fault == FaultPoint::AfterConfigWrite {
        return Err("fault injected after config.json rename".to_owned());
    }

    // 7. Schema open/upgrade via `store-desktop` (atomic transaction).
    #[cfg(any(test, feature = "fault-injection"))]
    let store = if params.fault == FaultPoint::DuringSchemaStep {
        Store::open_with_accounts_before_commit(&data_dir, |_tx| {
            Err(cashpilot_store_desktop::Error::Unsupported(
                "fault injected inside schema transaction".to_owned(),
            ))
        })
        .map_err(|e| format!("schema step rolled back: {e}"))?
    } else {
        Store::open_with_accounts(&data_dir)
            .map_err(|e| format!("failed to open Desktop database: {e}"))?
    };
    #[cfg(not(any(test, feature = "fault-injection")))]
    let store = Store::open_with_accounts(&data_dir)
        .map_err(|e| format!("failed to open Desktop database: {e}"))?;
    drop(store);

    #[cfg(any(test, feature = "fault-injection"))]
    if params.fault == FaultPoint::AfterDbCommit {
        return Err("fault injected after DB commit, before client_id persistence".to_owned());
    }

    // 8. Preserve `native/state.json` plaintext (corrupt treated as empty).
    let _ = load_native_registry_or_empty(params.app_dir);

    // 9. Initialize persisted UUID `data/.client_id` (idempotent).
    let client_id = if let Some(id) = fresh_client_id {
        id
    } else if let Some(id) = existing_client_id {
        id
    } else {
        let legacy_host = if cfg_existed || db_existed {
            Some(
                params
                    .legacy_hostname
                    .map(str::to_owned)
                    .unwrap_or_else(device_hostname),
            )
        } else {
            None
        };
        let id = ClientIdentity::load_or_init(params.app_dir, legacy_host.as_deref())?;
        steps_applied.push("identity:uuid-client-id".to_owned());
        id
    };

    // 10. Commit audit log (`migrations.json`) deduplicated by migration operation,
    //     then clear the intent file.
    if !intent.steps.is_empty() {
        record_migrations(params.app_dir, &intent.steps)?;
        let _ = fs::remove_file(&pending_path);
    }

    Ok(MigrationResult {
        carry_over_events,
        client_id,
        steps_applied,
    })
}

pub(crate) struct ReadOnlyDbGuard {
    conn: Option<Connection>,
    temp_dir: Option<PathBuf>,
}

impl ReadOnlyDbGuard {
    pub(crate) fn connection(&self) -> &Connection {
        self.conn
            .as_ref()
            .expect("SQLite connection is open until ReadOnlyDbGuard is dropped")
    }
}

impl Drop for ReadOnlyDbGuard {
    fn drop(&mut self) {
        // Close SQLite before deleting staging files (prevents Windows sharing violations).
        let _ = self.conn.take();
        if let Some(dir) = self.temp_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Open `db_path` read-only without creating `-wal` or `-shm` sidecar files in the live
/// database directory. When no `-wal` file is present, uses SQLite's `immutable=1` URI
/// (with `%`, `?`, `#` encoded). When a `-wal` file exists, copies the DB and its sidecars
/// to an isolated temporary directory so committed WAL frames are read without touching
/// the live directory.
pub(crate) fn open_db_readonly_without_sidecars(db_path: &Path) -> Result<ReadOnlyDbGuard, String> {
    let wal_path = db_path.with_file_name(format!("{DATABASE_NAME}-wal"));
    if !wal_path.exists() {
        let uri = format!(
            "file:{}?mode=ro&immutable=1",
            db_path
                .to_string_lossy()
                .replace('%', "%25")
                .replace('?', "%3f")
                .replace('#', "%23")
        );
        let conn = Connection::open_with_flags(
            &uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(|e| e.to_string())?;
        return Ok(ReadOnlyDbGuard {
            conn: Some(conn),
            temp_dir: None,
        });
    }

    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir =
        std::env::temp_dir().join(format!("cashpilot-preflight-{}-{seq}", std::process::id()));
    fs::create_dir_all(&stage_dir).map_err(|e| format!("failed to create staging dir: {e}"))?;
    let staged_db = stage_dir.join(DATABASE_NAME);
    if let Err(e) = fs::copy(db_path, &staged_db) {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(format!("failed to stage database for read-only check: {e}"));
    }
    let staged_wal = stage_dir.join(format!("{DATABASE_NAME}-wal"));
    if let Err(e) = fs::copy(&wal_path, &staged_wal) {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(format!("failed to stage WAL for read-only check: {e}"));
    }
    let shm_path = db_path.with_file_name(format!("{DATABASE_NAME}-shm"));
    if shm_path.exists() {
        let _ = fs::copy(&shm_path, stage_dir.join(format!("{DATABASE_NAME}-shm")));
    }
    let conn = match Connection::open_with_flags(&staged_db, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(c) => c,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(e.to_string());
        }
    };
    Ok(ReadOnlyDbGuard {
        conn: Some(conn),
        temp_dir: Some(stage_dir),
    })
}

fn sha256_reader<R: std::io::Read>(reader: &mut R, path: &Path) -> Result<String, String> {
    let mut hasher = Sha256::new();
    std::io::copy(reader, &mut hasher)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

fn load_pending_migrations(path: &Path) -> Result<PendingMigrationIntent, String> {
    match fs::read_to_string(path) {
        Ok(raw) => {
            if let Ok(intent) = serde_json::from_str::<PendingMigrationIntent>(&raw) {
                return Ok(intent);
            }
            // Backward compatibility with legacy Vec<String> pending file.
            let steps: Vec<String> = serde_json::from_str(&raw)
                .map_err(|e| format!("failed to parse pending migrations log: {e}"))?;
            Ok(PendingMigrationIntent {
                op_id: uuid::Uuid::new_v4().to_string(),
                steps,
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PendingMigrationIntent {
            op_id: uuid::Uuid::new_v4().to_string(),
            steps: Vec::new(),
        }),
        Err(e) => Err(format!("failed to read pending migrations log: {e}")),
    }
}

fn record_migrations(app_dir: &Path, applied: &[String]) -> Result<(), String> {
    let path: PathBuf = app_dir.join(MIGRATIONS_LOG_FILE);
    let mut existing: Vec<String> = match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| {
            format!("failed to parse existing migrations.json (preserving original file): {e}")
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("failed to read migrations.json: {e}")),
    };
    for step in applied {
        if !existing.contains(step) {
            existing.push(step.clone());
        }
    }
    let bytes = serde_json::to_vec_pretty(&existing)
        .map_err(|e| format!("failed to serialize migrations.json: {e}"))?;
    write_private_atomic(&path, &bytes).map_err(|e| format!("failed to write migrations.json: {e}"))
}
