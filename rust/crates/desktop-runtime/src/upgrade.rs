//! Desktop 3.0 upgrade preflight (`--check`), fail-closed `backups/pre-3.0.0/` verification,
//! read-only sidecar-free SQLite inspection, and the single migration routine (`run_migration_locked`).
//!
//! `takeover::run` is the sole entry point for Desktop 3.0 upgrades and serializes all
//! migrations under `<appDir>/.takeover.lock`:
//! 1. Preflight (`--check` / `takeover::run` step 4) validates 1.x refusal, `config.json`,
//!    `data/.client_id`, free disk space, schema compatibility, master-key readability, and
//!    `backups/pre-3.0.0/` integrity without modifying live files or creating `-shm` sidecars;
//! 2. `takeover::run` stops verified old 2.x daemon helpers;
//! 3. `run_migration_locked` runs under `.takeover.lock` (key verification before mutation,
//!    `config.json` env carry-over and dead-field cleanup, atomic `Store::open_with_accounts`,
//!    verbatim preservation of `native/state.json` and undecryptable rows, and persisted UUID
//!    `data/.client_id` per M4);
//! 4. `takeover::run` rewrites the helper registration on disk and records `data/takeover.json`.

use crate::client_id::{ClientIdentity, device_hostname};
use crate::config::{carry_over_env_into_config, detect_desktop_1x, load_config, save_config};
use crate::crypto::load_native_registry_or_empty;
use crate::helper::{DEFAULT_STOP_POLL, DEFAULT_STOP_TIMEOUT, HelperManager};
use crate::keychain::{
    KeychainBackend, collect_ciphertext_samples, preflight_master_key_with_samples,
};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const BACKUP_DIR_NAME: &str = "pre-3.0.0";
pub const BACKUP_MANIFEST_FILE: &str = "manifest.json";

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
    //    Align `--check` with daemon takeover: refuse `backup_missing` on legacy installs
    //    that lack a complete pre-3.0.0 backup (until c2 wires backup creation).
    let has_legacy = ctx.app_dir.join("data").join(DATABASE_NAME).exists()
        || ctx.app_dir.join(crate::helper::HELPER_RECORD_FILE).exists()
        || ctx.app_dir.join("config.json").exists()
        || ctx.app_dir.join("desktop.db").exists()
        || ctx.app_dir.join("data").join("desktop.db").exists();
    let has_valid_client_id = ClientIdentity::validate_existing(ctx.app_dir)
        .ok()
        .flatten()
        .is_some();
    let is_legacy = has_legacy && !has_valid_client_id;

    let backup_state = inspect_pre_300_backup(ctx.app_dir);
    let backup_needed = is_legacy
        && matches!(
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
        BackupState::IncompleteNoManifest if is_legacy => {
            refused = true;
            findings.push(CheckFinding {
                level: "refuse".to_owned(),
                code: "backup_missing".to_owned(),
                message:
                    "complete backups/pre-3.0.0/ with manifest.json is required before takeover"
                        .to_owned(),
            });
        }
        BackupState::Absent if is_legacy => {
            refused = true;
            findings.push(CheckFinding {
                level: "refuse".to_owned(),
                code: "backup_missing".to_owned(),
                message:
                    "complete backups/pre-3.0.0/ with manifest.json is required before takeover"
                        .to_owned(),
            });
        }
        BackupState::IncompleteNoManifest | BackupState::Absent | BackupState::Complete => {}
    }

    // 1b. Real free disk space check matching daemon takeover preflight.
    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == FaultPoint::InsufficientDiskSpace {
        refused = true;
        findings.push(CheckFinding {
            level: "refuse".to_owned(),
            code: "insufficient_disk_space".to_owned(),
            message: "insufficient free disk space for pre-3.0.0 backup".to_owned(),
        });
    }
    let required_bytes = crate::takeover::required_takeover_disk_bytes(ctx.app_dir);
    match crate::takeover::available_disk_space(ctx.app_dir) {
        Err(err) => {
            refused = true;
            findings.push(CheckFinding {
                level: "refuse".to_owned(),
                code: "insufficient_disk_space".to_owned(),
                message: format!("cannot verify free disk space: {err}"),
            });
        }
        Ok(avail) if avail < required_bytes => {
            refused = true;
            findings.push(CheckFinding {
                level: "refuse".to_owned(),
                code: "insufficient_disk_space".to_owned(),
                message: format!(
                    "insufficient free disk space ({avail} bytes available, {required_bytes} bytes required)"
                ),
            });
        }
        Ok(_) => {}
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
    //    + native/state.json envEnc + keychain no-mint rule (C2, M3, O4).
    let db_path = ctx.app_dir.join("data").join(DATABASE_NAME);
    let mut sample_ciphertexts: Vec<String> = Vec::new();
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
                    match collect_ciphertext_samples(Some(guard.connection()), ctx.app_dir) {
                        Ok(v) => sample_ciphertexts = v,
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
        match collect_ciphertext_samples(None, ctx.app_dir) {
            Ok(v) => sample_ciphertexts = v,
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
        && let Err(err) = preflight_master_key_with_samples(
            ctx.keychain,
            ctx.app_dir,
            !sample_ciphertexts.is_empty() || native_parse_corrupt,
            &sample_ciphertexts,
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

/// Parameters for the single migration routine used exclusively by `takeover::run`.
pub(crate) struct MigrationParams<'a> {
    pub app_dir: &'a Path,
    pub env: &'a BTreeMap<String, String>,
    pub keychain: &'a dyn KeychainBackend,
    pub legacy_hostname: Option<&'a str>,
    #[cfg(any(test, feature = "fault-injection"))]
    pub fault: FaultPoint,
}

/// Result of the single migration routine used exclusively by `takeover::run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MigrationOutput {
    pub client_id: ClientIdentity,
    pub undecryptable_rows: usize,
}

/// Single migration routine called under `.takeover.lock` exclusively by `takeover::run`.
pub(crate) fn run_migration_locked(params: MigrationParams<'_>) -> Result<MigrationOutput, String> {
    // 1. Validate existing `data/.client_id` UNDER the lock before any mutation.
    let existing_client_id = ClientIdentity::validate_existing(params.app_dir)?;
    let client_id_existed = existing_client_id.is_some();

    let data_dir = params.app_dir.join("data");
    let db_path = data_dir.join(DATABASE_NAME);
    let db_existed = db_path.exists();
    let (mut cfg, cfg_existed) = load_config(params.app_dir)?;
    let is_legacy = (cfg_existed || db_existed) && !client_id_existed;

    // 2. Validate/resolve the master key BEFORE mutating config.json or the database
    //    so a locked/missing/wrong key never leaves partially applied state.
    #[cfg(any(test, feature = "fault-injection"))]
    if params.fault == FaultPoint::DuringKeyRead {
        return Err("fault injected during key reading".to_owned());
    }
    let pre_db_guard = if db_existed {
        Some(
            open_db_readonly_without_sidecars(&db_path)
                .map_err(|e| format!("cannot open {}: {e}", db_path.display()))?,
        )
    } else {
        None
    };
    let (pre_samples, pre_native_corrupt) = match crate::keychain::collect_ciphertext_samples(
        pre_db_guard.as_ref().map(ReadOnlyDbGuard::connection),
        params.app_dir,
    ) {
        Ok(samples) => (samples, false),
        Err(err) if err.starts_with("failed to parse native/state.json:") => (Vec::new(), true),
        Err(err) => return Err(err),
    };
    let resolved_key = crate::keychain::resolve_master_key_with_samples(
        params.keychain,
        params.app_dir,
        !pre_samples.is_empty() || pre_native_corrupt,
        &pre_samples,
        true,
    )
    .map_err(|e| e.to_string())?;
    let undecryptable_rows = crate::keychain::count_undecryptable_ciphertexts(
        &resolved_key.key,
        pre_db_guard.as_ref().map(ReadOnlyDbGuard::connection),
        params.app_dir,
    )?;
    drop(pre_db_guard);
    if undecryptable_rows > 0 {
        eprintln!(
            "CashPilotClub Desktop warning: {undecryptable_rows} encrypted row(s) could not be decrypted with the active master key and were preserved verbatim"
        );
    }

    // 3. For a fresh install, initialize `data/.client_id` (merged=true) before creating
    //    config.json or the database so a transient error cannot leave newly created files
    //    behind that would cause a retry to misclassify as legacy.
    let mut fresh_client_id: Option<ClientIdentity> = None;
    if !is_legacy && !client_id_existed {
        fresh_client_id = Some(ClientIdentity::load_or_init(params.app_dir, None)?);
    }

    // 4. Write `config.json` atomically if changed or absent.
    let carry_over_events = carry_over_env_into_config(&mut cfg, params.env);
    let had_dead_fields = !cfg.legacy_timezone.is_empty() || cfg.legacy_auto_update;
    if !carry_over_events.is_empty() || had_dead_fields || !cfg_existed {
        save_config(params.app_dir, &cfg)?;
    }
    #[cfg(any(test, feature = "fault-injection"))]
    if params.fault == FaultPoint::AfterConfigWrite {
        return Err("fault injected after config.json rename".to_owned());
    }

    // 5. Schema open/upgrade via `store-desktop` (atomic transaction).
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

    // 6. Preserve `native/state.json` plaintext (corrupt treated as empty).
    let _ = load_native_registry_or_empty(params.app_dir);

    // 7. Initialize persisted UUID `data/.client_id` (idempotent).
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
        ClientIdentity::load_or_init(params.app_dir, legacy_host.as_deref())?
    };

    Ok(MigrationOutput {
        client_id,
        undecryptable_rows,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ENV_PROXIED_ONLY;
    use crate::crypto::{EncryptedColumn, MasterKey, encrypt_column_value};
    use crate::keychain::{ACCOUNT_MASTER_KEY, KEYRING_SERVICE, KeychainError, Secret};
    use std::collections::HashMap;
    use std::sync::Mutex;
    use tempfile::TempDir;

    struct UnitKeychain(Mutex<HashMap<(String, String), String>>);

    impl KeychainBackend for UnitKeychain {
        fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
            self.0
                .lock()
                .unwrap()
                .get(&(service.to_owned(), account.to_owned()))
                .cloned()
                .map(Secret::new)
                .ok_or(KeychainError::NotFound)
        }
        fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
            self.0.lock().unwrap().insert(
                (service.to_owned(), account.to_owned()),
                value.expose().to_owned(),
            );
            Ok(())
        }
        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            self.0
                .lock()
                .unwrap()
                .remove(&(service.to_owned(), account.to_owned()));
            Ok(())
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }

    #[test]
    fn r4_f7_run_migration_locked_refuses_wrong_key_before_mutating_files() {
        let tmp = TempDir::new().unwrap();
        let app_dir = tmp.path().join("CashPilot");
        let data_dir = app_dir.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let cfg_path = app_dir.join("config.json");
        fs::write(
            &cfg_path,
            r#"{"firstRunComplete":true,"mode":"standalone","timezone":"UTC"}"#,
        )
        .unwrap();

        let data_key = MasterKey::generate().unwrap();
        let wrong_key = MasterKey::generate().unwrap();
        let ct = encrypt_column_value(
            &data_key,
            EncryptedColumn::CredentialsValue,
            format!("unit-secret-{}", std::process::id()).as_bytes(),
        )
        .unwrap();
        let store = Store::open(&data_dir).unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO credentials (slug, value, updated_at) VALUES ('svc', ?1, '2026-01-01')",
                [&ct],
            )
            .unwrap();
        drop(store);

        let cfg_before = fs::read(&cfg_path).unwrap();
        let db_before = fs::read(data_dir.join(DATABASE_NAME)).unwrap();

        let mut map = HashMap::new();
        map.insert(
            (KEYRING_SERVICE.to_owned(), ACCOUNT_MASTER_KEY.to_owned()),
            wrong_key.to_base64(),
        );
        let kc = UnitKeychain(Mutex::new(map));
        let mut env = BTreeMap::new();
        env.insert(ENV_PROXIED_ONLY.to_owned(), "true".to_owned());

        // Call run_migration_locked directly, bypassing takeover preflight 4d.
        let res = run_migration_locked(MigrationParams {
            app_dir: &app_dir,
            env: &env,
            keychain: &kc,
            legacy_hostname: None,
            fault: FaultPoint::None,
        });
        assert!(
            res.is_err(),
            "run_migration_locked must refuse a wrong master key on its own: {res:?}"
        );
        assert_eq!(
            fs::read(&cfg_path).unwrap(),
            cfg_before,
            "config.json must remain untouched when migration key check fails"
        );
        assert_eq!(
            fs::read(data_dir.join(DATABASE_NAME)).unwrap(),
            db_before,
            "database must remain untouched when migration key check fails"
        );
        assert!(
            !ClientIdentity::file_path(&app_dir).exists(),
            "data/.client_id must not be created when migration key check fails"
        );
    }
}
