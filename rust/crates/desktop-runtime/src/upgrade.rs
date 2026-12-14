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

pub const MIGRATE_LOCK_FILE: &str = ".migrate.lock";
pub const BACKUP_DIR_NAME: &str = "pre-3.0.0";
pub const BACKUP_MANIFEST_FILE: &str = "manifest.json";
pub const MIGRATIONS_LOG_FILE: &str = "migrations.json";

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

/// Inspect `<appDir>/backups/pre-3.0.0/` without modifying anything (M1).
/// A backup with `manifest.json` present is NEVER overwritten; if corrupt or
/// missing listed files, returns `BackupState::CorruptManifest` so the upgrade refuses.
pub fn inspect_pre_300_backup(app_dir: &Path) -> BackupState {
    let backup_dir = app_dir.join("backups").join(BACKUP_DIR_NAME);
    if !backup_dir.exists() {
        return BackupState::Absent;
    }
    let manifest_path = backup_dir.join(BACKUP_MANIFEST_FILE);
    if !manifest_path.exists() {
        return BackupState::IncompleteNoManifest;
    }
    let raw = match fs::read_to_string(&manifest_path) {
        Ok(s) => s,
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is unreadable: {e}; refusing to overwrite an existing backup",
                manifest_path.display()
            ));
        }
    };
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
    // C1B-SPEC manifest rule (T16/T17): check ONLY the manifest's own recorded entries
    // against the backup's contents, never against the live app folder (which changes
    // after the first launch). Confine every entry path to `backup_dir` (reject absolute
    // paths and `..` traversal).
    for (rel, expected_hash) in &manifest.files {
        let rel_path = Path::new(rel);
        if crate::paths::is_absolute_any_os(rel_path)
            || rel_path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            || rel.split(['/', '\\']).any(|seg| seg == "..")
        {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} contains unsafe entry path {rel}; refusing to traverse outside backup folder",
                manifest_path.display()
            ));
        }
        let file_path = backup_dir.join(rel_path);
        match sha256_file(&file_path) {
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

    // 3. Tolerate corrupt native/state.json as empty (matching Go readRegistry(), Item 7).
    let _ = load_native_registry_or_empty(ctx.app_dir);

    // 4. Inspect DB ciphertext (all ENCRYPTED_COLUMNS) + native/state.json envEnc + keychain no-mint rule (C2, M3).
    let db_path = ctx.app_dir.join("data").join(DATABASE_NAME);
    let mut sample_ciphertext: Option<String> = None;
    if db_path.exists() {
        match Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Err(err) => {
                refused = true;
                findings.push(CheckFinding {
                    level: "refuse".to_owned(),
                    code: "database_unreadable".to_owned(),
                    message: format!("cannot open {}: {err}", db_path.display()),
                });
            }
            Ok(conn) => match first_ciphertext_sample(Some(&conn), ctx.app_dir) {
                Ok(v) => sample_ciphertext = v,
                Err(err) => {
                    refused = true;
                    findings.push(CheckFinding {
                        level: "refuse".to_owned(),
                        code: "database_query_failed".to_owned(),
                        message: err,
                    });
                }
            },
        }
    } else {
        match first_ciphertext_sample(None, ctx.app_dir) {
            Ok(v) => sample_ciphertext = v,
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
            sample_ciphertext.is_some(),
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

/// Execute the Desktop data migration under `.migrate.lock` (preflight, fail-closed
/// `backups/pre-3.0.0/` verification, schema tx, keychain + no-mint, config carry-over,
/// native/state.json preservation, UUID `.client_id`).
///
/// Full takeover orchestration (process stop + registration rewrite) lives in `crate::takeover::run`.
pub fn run_upgrade(ctx: &UpgradeContext<'_>) -> Result<UpgradeOutcome, String> {
    // Preflight before creating any files or directories if refused.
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

    // Exclusive `.migrate.lock`.
    let lock_path = ctx.app_dir.join(MIGRATE_LOCK_FILE);
    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("failed to open .migrate.lock: {e}"))?;
    lock_file
        .lock()
        .map_err(|e| format!("failed to acquire exclusive .migrate.lock: {e}"))?;

    let result = run_upgrade_locked(ctx);
    let _ = lock_file.unlock();
    result
}

fn run_upgrade_locked(ctx: &UpgradeContext<'_>) -> Result<UpgradeOutcome, String> {
    let mut steps_applied = Vec::new();

    // Step 4: Fail-closed pre-3.0.0 backup verification (M1; backup creation lives in c2).
    if let BackupState::CorruptManifest(msg) = inspect_pre_300_backup(ctx.app_dir) {
        return Err(msg);
    }

    // Track whether a 2.x DB already existed BEFORE opening (M4).
    let data_dir = ctx.app_dir.join("data");
    let db_existed = data_dir.join(DATABASE_NAME).exists();

    // Step 5a: `config.json` carry-over (6 env vars when absent, no marker).
    let (mut cfg, cfg_existed) = load_config(ctx.app_dir)?;
    let carry_over_events = carry_over_env_into_config(&mut cfg, ctx.env);
    let had_dead_fields = !cfg.legacy_timezone.is_empty() || cfg.legacy_auto_update;
    if !carry_over_events.is_empty() || had_dead_fields || !cfg_existed {
        save_config(ctx.app_dir, &cfg)?;
        if !carry_over_events.is_empty() {
            steps_applied.push("config:env-carry-over".to_owned());
        }
        if had_dead_fields {
            steps_applied.push("config:drop-dead-fields".to_owned());
        }
    }

    // Step 5b: Schema open/upgrade via `store-desktop` (accepts 2.3.0 baseline & 968759f1 accounts),
    // with `DuringSchemaStep` fault INSIDE the SQLite write transaction so SQLite rolls back atomically (M8).
    #[cfg_attr(not(any(test, feature = "fault-injection")), allow(unused_mut))]
    let mut store = Store::open_with_accounts(&data_dir)
        .map_err(|e| format!("failed to open Desktop database: {e}"))?;

    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == FaultPoint::DuringSchemaStep {
        let tx_res: Result<(), cashpilot_store_desktop::Error> = store.write(|tx| {
            // Mutate inside the transaction, then fail so SQLite rolls back atomically.
            tx.execute(
                "INSERT INTO runtime_events (slug, event, detail, created_at)
                 VALUES ('__upgrade_probe__', 'fault', 'must_rollback', '2026-01-01T00:00:00Z')",
                [],
            )?;
            Err(cashpilot_store_desktop::Error::Unsupported(
                "fault injected inside schema transaction".to_owned(),
            ))
        });
        if let Err(e) = tx_res {
            return Err(format!("schema step rolled back: {e}"));
        }
    }

    // Step 5c: Master key resolution with no-mint rule & AES-GCM authentication across ALL encrypted columns + native/state.json (C2, M3, M8).
    let sample_ciphertext = first_ciphertext_sample(Some(store.connection()), ctx.app_dir)?;
    drop(store);
    let _resolved_key = resolve_master_key_with_sample(
        ctx.keychain,
        ctx.app_dir,
        sample_ciphertext.is_some(),
        sample_ciphertext.as_deref(),
        true,
    )
    .map_err(|e| e.to_string())?;

    // Step 5d: Preserve native/state.json plaintext (M2 lead decision: no envEnc; corrupt treated as empty).
    let _ = load_native_registry_or_empty(ctx.app_dir);

    // Step 5e: Initialize persisted UUID `data/.client_id` using `cfg_existed || db_existed` (M4).
    let client_id_existed = ClientIdentity::file_path(ctx.app_dir).exists();
    let legacy_host = if cfg_existed || db_existed {
        Some(
            ctx.legacy_hostname
                .map(str::to_owned)
                .unwrap_or_else(device_hostname),
        )
    } else {
        None
    };
    let client_id = ClientIdentity::load_or_init(ctx.app_dir, legacy_host.as_deref())?;
    if !client_id_existed {
        steps_applied.push("identity:uuid-client-id".to_owned());
    }

    // Step 5f: Record newly applied steps in `migrations.json` (no-op on retry, gates nothing).
    if !steps_applied.is_empty() {
        record_migrations(ctx.app_dir, &steps_applied)?;
    }

    Ok(UpgradeOutcome {
        stopped_legacy_helper: false,
        reregistered_helper: false,
        carry_over_events,
        client_id,
        steps_applied,
    })
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

fn record_migrations(app_dir: &Path, applied: &[String]) -> Result<(), String> {
    let path: PathBuf = app_dir.join(MIGRATIONS_LOG_FILE);
    let mut existing: Vec<String> = if path.exists() {
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read migrations.json: {e}"))?;
        serde_json::from_str(&raw).unwrap_or_default()
    } else {
        Vec::new()
    };
    existing.extend(applied.iter().cloned());
    let bytes = serde_json::to_vec_pretty(&existing)
        .map_err(|e| format!("failed to serialize migrations.json: {e}"))?;
    write_private_atomic(&path, &bytes).map_err(|e| format!("failed to write migrations.json: {e}"))
}
