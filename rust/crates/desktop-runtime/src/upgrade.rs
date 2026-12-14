//! Desktop 3.0 upgrade engine, preflight (`--check`), exclusive `.migrate.lock`,
//! one-time `backups/pre-3.0.0/` with SHA-256 `manifest.json`, and fault-injection
//! hooks for matrix rows 18, 19, 24, 25, 27, 28, 30, 32.

use crate::client_id::{ClientIdentity, device_hostname};
use crate::config::{
    CONFIG_FILE, CarryOverEvent, PAIRING_FILE, carry_over_env_into_config, detect_desktop_1x,
    load_config, save_config,
};
use crate::crypto::{encrypt_native_state_file, write_private_atomic};
use crate::helper::{HelperManager, stop_legacy_helper_if_needed};
use crate::keychain::{
    FALLBACK_FLEET_KEY, FALLBACK_MASTER_KEY, FALLBACK_PAIRING, FALLBACK_PAIRING_ALT,
    KeychainBackend, db_has_ciphertext, resolve_master_key,
};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use rusqlite::{Connection, OpenFlags, backup::Backup};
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

/// Files in `<appDir>` copied into `backups/pre-3.0.0/` if present.
const BACKUP_DATA_FILES: &[&str] = &[
    CONFIG_FILE,
    PAIRING_FILE,
    FALLBACK_MASTER_KEY,
    FALLBACK_FLEET_KEY,
    FALLBACK_PAIRING,
    FALLBACK_PAIRING_ALT,
    "native/state.json",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FaultPoint {
    #[default]
    None,
    /// Fail mid-backup after copying files but before writing `manifest.json`.
    DuringBackupBeforeManifest,
    /// Fail during the schema step (before committing).
    DuringSchemaStep,
    /// Simulate insufficient free disk space during preflight.
    InsufficientDiskSpace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupManifest {
    pub version: String,
    pub files: BTreeMap<String, String>,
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
    pub estimated_backup_bytes: u64,
    pub backup_needed: bool,
    pub planned_steps: Vec<String>,
    pub findings: Vec<CheckFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeOutcome {
    pub stopped_legacy_helper: bool,
    pub backup_created: bool,
    pub carry_over_events: Vec<CarryOverEvent>,
    pub native_env_encrypted: bool,
    pub client_id: ClientIdentity,
    pub steps_applied: Vec<String>,
}

pub struct UpgradeContext<'a> {
    pub app_dir: &'a Path,
    pub env: &'a BTreeMap<String, String>,
    pub keychain: &'a dyn KeychainBackend,
    pub helper: &'a dyn HelperManager,
    pub current_exe: &'a str,
    pub current_version: &'a str,
    pub legacy_hostname: Option<&'a str>,
    pub available_disk_bytes: Option<u64>,
    pub fault: FaultPoint,
}

/// Pure preflight (`--check [--upgrade]`): inspects `app_dir`, `config.json`,
/// keychain/no-mint rule, disk space, and DB compatibility without writing anything.
pub fn run_preflight(ctx: &UpgradeContext<'_>) -> CheckReport {
    let mut findings = Vec::new();
    let mut planned_steps = Vec::new();
    let mut refused = false;
    let mut warned = false;

    let backup_dir = ctx.app_dir.join("backups").join(BACKUP_DIR_NAME);
    let manifest_path = backup_dir.join(BACKUP_MANIFEST_FILE);
    let backup_needed = !is_manifest_valid(&backup_dir, &manifest_path);
    let estimated_backup_bytes = estimate_backup_size(ctx.app_dir);

    // 1. Free-space check at preflight (§5.1 step 2, matrix row 18).
    if backup_needed {
        planned_steps.push("create backups/pre-3.0.0/".to_owned());
        if ctx.fault == FaultPoint::InsufficientDiskSpace
            || ctx
                .available_disk_bytes
                .is_some_and(|avail| avail < estimated_backup_bytes.saturating_mul(2).max(1024))
        {
            refused = true;
            findings.push(CheckFinding {
                level: "refuse".to_owned(),
                code: "insufficient_disk_space".to_owned(),
                message: format!(
                    "insufficient free disk space for pre-3.0.0 backup (need ~{} bytes)",
                    estimated_backup_bytes.saturating_mul(2).max(1024)
                ),
            });
        }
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

    // 3. Inspect DB ciphertext + keychain no-mint rule (matrix row 28).
    let db_path = ctx.app_dir.join("data").join(DATABASE_NAME);
    let mut has_ciphertext = false;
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
            Ok(conn) => match db_has_ciphertext(&conn) {
                Ok(v) => has_ciphertext = v,
                Err(err) => {
                    refused = true;
                    findings.push(CheckFinding {
                        level: "refuse".to_owned(),
                        code: "database_query_failed".to_owned(),
                        message: err.to_string(),
                    });
                }
            },
        }
    }

    if has_ciphertext {
        if let Err(err) = resolve_master_key(ctx.keychain, ctx.app_dir, true, false) {
            refused = true;
            findings.push(CheckFinding {
                level: "refuse".to_owned(),
                code: "master_key_unreadable".to_owned(),
                message: err.to_string(),
            });
        }
    } else if let Err(crate::keychain::MasterKeyError::KeychainLocked(msg)) =
        resolve_master_key(ctx.keychain, ctx.app_dir, false, false)
    {
        refused = true;
        findings.push(CheckFinding {
            level: "refuse".to_owned(),
            code: "keychain_locked".to_owned(),
            message: msg,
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
        estimated_backup_bytes,
        backup_needed,
        planned_steps,
        findings,
    }
}

/// Execute the full §5.1 Desktop 3.0 startup upgrade sequence:
/// 1. Stop 2.x helper first (before acquiring `.migrate.lock` or writing anything).
/// 2. Acquire exclusive `<appDir>/.migrate.lock`.
/// 3. Run preflight (refuse before writing anything if any refusal is present).
/// 4. Create one-time `backups/pre-3.0.0/` with SQLite backup API + SHA-256 `manifest.json`.
/// 5. Run idempotent upgrade steps:
///    - open/upgrade DB via `store-desktop::Store::open_with_accounts` (2.3.0 & `968759f1`)
///    - resolve/verify master key (no-mint rule)
///    - carry over 6 env vars into `config.json` (when absent)
///    - encrypt plaintext `native/state.json` env
///    - initialize persisted UUID `data/.client_id`
///    - record newly applied steps in `migrations.json` (no-op on retry)
pub fn run_upgrade(ctx: &UpgradeContext<'_>) -> Result<UpgradeOutcome, String> {
    // Step 1: Stop 2.x helper BEFORE writing anything (§3.7, §5.1 step 1, matrix row 24).
    let stopped_legacy_helper = stop_legacy_helper_if_needed(
        ctx.helper,
        ctx.app_dir,
        ctx.current_exe,
        ctx.current_version,
    )?;

    // Step 2: Preflight before creating any files or directories if refused.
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

    // Acquire exclusive `.migrate.lock`.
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

    let result = run_upgrade_locked(ctx, stopped_legacy_helper);
    let _ = lock_file.unlock();
    result
}

fn run_upgrade_locked(
    ctx: &UpgradeContext<'_>,
    stopped_legacy_helper: bool,
) -> Result<UpgradeOutcome, String> {
    let mut steps_applied = Vec::new();

    // Step 3: One-time backup `backups/pre-3.0.0/`.
    let backup_dir = ctx.app_dir.join("backups").join(BACKUP_DIR_NAME);
    let manifest_path = backup_dir.join(BACKUP_MANIFEST_FILE);
    let backup_created = if !is_manifest_valid(&backup_dir, &manifest_path) {
        create_pre_300_backup(ctx.app_dir, &backup_dir, ctx.fault)?;
        steps_applied.push("backup:pre-3.0.0".to_owned());
        true
    } else {
        false
    };

    // Step 4: Schema open/upgrade via `store-desktop` (accepts 2.3.0 baseline & 968759f1 accounts).
    if ctx.fault == FaultPoint::DuringSchemaStep {
        return Err("fault injected during schema step (atomic rollback)".to_owned());
    }
    let data_dir = ctx.app_dir.join("data");
    let store = Store::open_with_accounts(&data_dir)
        .map_err(|e| format!("failed to open Desktop database: {e}"))?;
    let has_ciphertext = db_has_ciphertext(store.connection())
        .map_err(|e| format!("failed to inspect database ciphertext: {e}"))?;
    drop(store);

    // Step 5: Master key resolution with no-mint rule.
    let resolved_key = resolve_master_key(ctx.keychain, ctx.app_dir, has_ciphertext, true)
        .map_err(|e| e.to_string())?;

    // Step 6: `config.json` carry-over (6 env vars when absent, no marker).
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

    // Step 7: Encrypt legacy plaintext `native/state.json` environment (§4 row 8).
    let native_env_encrypted = encrypt_native_state_file(ctx.app_dir, &resolved_key.key)?;
    if native_env_encrypted {
        steps_applied.push("native:encrypt-env".to_owned());
    }

    // Step 8: Initialize persisted UUID `data/.client_id` (§4 row 4, matrix row 32).
    let client_id_existed = ClientIdentity::file_path(ctx.app_dir).exists();
    let legacy_host = if cfg_existed {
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

    // Step 9: Record newly applied steps in `migrations.json` (no-op when nothing ran,
    // preserving byte-identical retry for matrix row 19).
    if !steps_applied.is_empty() {
        record_migrations(ctx.app_dir, &steps_applied)?;
    }

    Ok(UpgradeOutcome {
        stopped_legacy_helper,
        backup_created,
        carry_over_events,
        native_env_encrypted,
        client_id,
        steps_applied,
    })
}

fn create_pre_300_backup(
    app_dir: &Path,
    backup_dir: &Path,
    fault: FaultPoint,
) -> Result<(), String> {
    if backup_dir.exists() {
        fs::remove_dir_all(backup_dir)
            .map_err(|e| format!("failed to clear incomplete backup directory: {e}"))?;
    }
    fs::create_dir_all(backup_dir)
        .map_err(|e| format!("failed to create backup directory: {e}"))?;

    let mut hashes = BTreeMap::new();

    // 1. Copy SQLite database via SQLite online backup API.
    let db_src = app_dir.join("data").join(DATABASE_NAME);
    if db_src.exists() {
        let db_dst = backup_dir.join("data").join(DATABASE_NAME);
        if let Some(parent) = db_dst.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let src_conn = Connection::open_with_flags(&db_src, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("failed to open source database for backup: {e}"))?;
        let mut dst_conn = Connection::open(&db_dst)
            .map_err(|e| format!("failed to create backup database: {e}"))?;
        {
            let backup = Backup::new(&src_conn, &mut dst_conn)
                .map_err(|e| format!("failed to initialize SQLite backup: {e}"))?;
            backup
                .run_to_completion(64, Duration::from_millis(5), None)
                .map_err(|e| format!("SQLite backup failed: {e}"))?;
        }
        drop(dst_conn);
        drop(src_conn);
        let rel = format!("data/{DATABASE_NAME}");
        hashes.insert(rel, sha256_file(&db_dst)?);
    }

    // 2. Copy Desktop data files under `<appDir>`.
    for rel in BACKUP_DATA_FILES {
        let src = app_dir.join(rel);
        if !src.is_file() {
            continue;
        }
        let dst = backup_dir.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::copy(&src, &dst).map_err(|e| format!("failed to copy {rel} to backup: {e}"))?;
        hashes.insert((*rel).to_owned(), sha256_file(&dst)?);
    }

    if fault == FaultPoint::DuringBackupBeforeManifest {
        return Err("fault injected during backup before writing manifest.json".to_owned());
    }

    // 3. Write `manifest.json` LAST (atomic).
    let manifest = BackupManifest {
        version: BACKUP_DIR_NAME.to_owned(),
        files: hashes,
    };
    let bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("failed to serialize backup manifest: {e}"))?;
    write_private_atomic(&backup_dir.join(BACKUP_MANIFEST_FILE), &bytes)
        .map_err(|e| format!("failed to write backup manifest.json: {e}"))?;
    Ok(())
}

/// Verify that `manifest.json` exists, parses, and every listed file matches its SHA-256.
pub fn is_manifest_valid(backup_dir: &Path, manifest_path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(manifest_path) else {
        return false;
    };
    let Ok(manifest) = serde_json::from_str::<BackupManifest>(&raw) else {
        return false;
    };
    for (rel, expected_hash) in &manifest.files {
        let path = backup_dir.join(rel);
        let Ok(actual) = sha256_file(&path) else {
            return false;
        };
        if &actual != expected_hash {
            return false;
        }
    }
    true
}

fn estimate_backup_size(app_dir: &Path) -> u64 {
    let mut total = 0u64;
    let db = app_dir.join("data").join(DATABASE_NAME);
    if let Ok(meta) = fs::metadata(&db) {
        total = total.saturating_add(meta.len());
    }
    for rel in BACKUP_DATA_FILES {
        if let Ok(meta) = fs::metadata(app_dir.join(rel)) {
            total = total.saturating_add(meta.len());
        }
    }
    total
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
