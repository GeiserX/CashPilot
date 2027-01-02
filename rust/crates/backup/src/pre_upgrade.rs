//! Shared pre-upgrade backup (`backups/pre-4.0.0/`, `backups/pre-3.0.0/`),
//! process-lifetime `.migrate.lock`, disk-space preflight, and `restore_backup`
//! for CashPilot server, worker, and Desktop (§5.1, §5.4).
//!
//! Spec-driven: callers pass a [`BackupSpec`] naming the root folder, backup
//! label, and explicit entries (plain files, SQLite databases, or folders with
//! exclusions). No product-specific database names are hardcoded here.
//!
//! ## Shared B17b / B17c Desktop backup contract
//!
//! Both server/worker (`pre-4.0.0`) and Desktop (`pre-3.0.0` / `pre-4.0.0`) share
//! ONE manifest schema ([`BackupManifest`], format [`BACKUP_MANIFEST_VERSION`] = `1`)
//! and ONE lifecycle order:
//!
//! 1. **Read-only preflight before stopping writers or helpers:**
//!    call [`inspect_existing_backup_readonly`] (or [`verify_backup_readonly`])
//!    to check whether an existing backup is absent (`ExistingBackupState::Missing`),
//!    valid (`ExistingBackupState::Valid`), or damaged (`Err(PreUpgradeError::CorruptBackup)`).
//!    This never creates, modifies, or deletes files.
//! 2. **Stop writers / 2.x helper, then acquire [`MigrateLock::try_acquire`].**
//! 3. **Publish a new snapshot only after writers stop:**
//!    call [`create_pre_upgrade_backup`] with a [`BackupSpec`] (setting
//!    [`BackupSpec::source_app_version`] when recording the source app version separately
//!    from the numeric format [`BackupManifest::version`]). Payload files and parent
//!    directories are synced before [`write_manifest`] publishes `manifest.json` last.
//! 4. **Restore:**
//!    call [`restore_backup`] (which acquires [`MigrateLock`], verifies the backup
//!    read-only, validates every intermediate path component against symlinks/reparse
//!    points, stages exclusively, removes SQLite sidecars, and commits atomically).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fs2::FileExt;
use rusqlite::backup::{Backup, StepResult};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Format version written to and required by [`BackupManifest::version`].
pub const BACKUP_MANIFEST_VERSION: u32 = 1;
/// Exclusive lock file taken for the lifetime of a running CashPilot process
/// and checked by `restore_backup`.
pub const MIGRATE_LOCK_FILENAME: &str = ".migrate.lock";
/// Default backup label for the 3.x -> 4.0.0 server/worker upgrade.
pub const PRE_4_0_BACKUP_NAME: &str = "pre-4.0.0";
/// Backup label for the 4.0.x -> 4.1.0 server/worker upgrade.
pub const PRE_4_1_BACKUP_NAME: &str = "pre-4.1.0";
/// Server schema version that 4.0.x writes: a `pre-4.0.0` snapshot holds anything older.
pub const SCHEMA_4_0: i32 = 23;
/// Server schema version that 4.1 writes: a `pre-4.1.0` snapshot holds anything older.
pub const SCHEMA_4_1: i32 = 24;
/// Default backup label for the 2.x -> 3.0.0 Desktop upgrade.
pub const PRE_3_0_BACKUP_NAME: &str = "pre-3.0.0";
/// Manifest written LAST to mark a backup complete.
pub const MANIFEST_FILENAME: &str = "manifest.json";
/// Synced marker written before restore commit phase and removed on completion (N3).
pub const RESTORE_IN_PROGRESS_FILENAME: &str = ".restore-in-progress";
/// The Python worker's record of Docker-volume restores that did not finish
/// (`app/orchestrator.py` `RESTORE_MARKER`). It describes Docker volumes, which a `/data` restore
/// never rolls back, so restore always keeps the live record and never writes the snapshot's copy.
pub const WORKER_RESTORE_RECORD_FILENAME: &str = ".restore_unfinished";
/// The Python worker's other records of Docker state (`app/orchestrator.py` `STOPPED_MARKER`,
/// `FAILED_MARKER`, `IDENTITY_DIR`; `app/lan_fence.py` `.isolation_on`; `app/route_gate.py`
/// `.routed`; `app/proxy_tunnel.py` `.proxied_*`, the copy-move and tunnel-promotion journals
/// included). Each describes containers or host network state that a `/data` restore never rolls
/// back, so restore keeps the live copy like [`WORKER_RESTORE_RECORD_FILENAME`] and never writes
/// the snapshot's: an older copy would drop a later stop or pending move, and revive a mark,
/// route history, isolation flag, or promotion that Docker has since moved past.
pub const WORKER_DOCKER_RECORD_FILENAMES: [&str; 5] = [
    ".fence_gated_stopped",
    ".fence_gated_failed",
    ".isolation_on",
    ".routed",
    ".recovered_asides",
];
/// Folder of per-container records (see [`WORKER_DOCKER_RECORD_FILENAMES`]).
pub const WORKER_DOCKER_RECORD_DIR: &str = ".fence_gated_identity";
/// Prefix of the top-level proxy and tunnel records (see [`WORKER_DOCKER_RECORD_FILENAMES`]).
pub const WORKER_DOCKER_RECORD_PREFIX: &str = ".proxied_";
/// `backups/.restored` is written once any worker restore began ([`restore_worker_backup`]),
/// whichever folder it restored: a numbered archive rolls `/data` back just as much. The
/// worker's next start then takes a fresh automatic snapshot, because the current one can be
/// older than what ran after the rollback. It sits beside the snapshots, never in one, so a
/// restore leaves every snapshot folder unchanged. [`mark_snapshot_stale`] writes it too, when
/// the worker sees that something else changed `/data` since it last ran.
///
/// This stamp speaks for the `pre-4.0.0` snapshot, and 4.0.x reads it too. The `pre-4.1.0`
/// snapshot has its own ([`RESTORED_STAMP_4_1_FILENAME`]).
pub const RESTORED_STAMP_FILENAME: &str = ".restored";
/// The stamp of the `pre-4.1.0` snapshot. Going back to 4.0.x must not make 4.0.x replace its
/// `pre-4.0.0` snapshot, so restoring `pre-4.1.0` writes only this one, which 4.0.x ignores.
pub const RESTORED_STAMP_4_1_FILENAME: &str = ".restored-pre-4.1.0";

/// True for `pre-4.1.0` and its numbered archives.
fn is_pre_4_1_label(label: &str) -> bool {
    is_valid_manifest_name_for_folder(PRE_4_1_BACKUP_NAME, label)
}

/// The stamp that makes the snapshot named `label` stale.
fn restored_stamp_path(backups_root: &Path, label: &str) -> PathBuf {
    backups_root.join(if is_pre_4_1_label(label) {
        RESTORED_STAMP_4_1_FILENAME
    } else {
        RESTORED_STAMP_FILENAME
    })
}

/// The stamps a worker restore of `label` writes. A folder older than 4.0 also takes the data
/// back past the `pre-4.1.0` snapshot, so it makes both stale.
fn stamps_after_restore(backups_root: &Path, label: &str) -> Vec<PathBuf> {
    let mut stamps = vec![restored_stamp_path(backups_root, PRE_4_1_BACKUP_NAME)];
    if !is_pre_4_1_label(label) {
        stamps.push(restored_stamp_path(backups_root, label));
    }
    stamps
}

/// True for a manifest key that a `/data` restore keeps live: the worker's record of unfinished
/// volume restores and its other records of Docker state.
pub fn is_live_docker_record(rel_key: &str) -> bool {
    let lower = rel_key.to_ascii_lowercase();
    if lower == WORKER_RESTORE_RECORD_FILENAME
        || WORKER_DOCKER_RECORD_FILENAMES.contains(&lower.as_str())
    {
        return true;
    }
    if lower
        .strip_prefix(WORKER_DOCKER_RECORD_DIR)
        .is_some_and(|rest| rest.starts_with('/'))
    {
        return true;
    }
    !lower.contains('/') && lower.starts_with(WORKER_DOCKER_RECORD_PREFIX)
}

/// Strip a `-wal`, `-shm` or `-journal` suffix (case-insensitive) from `rel_key`.
fn strip_sqlite_sidecar_suffix(rel_key: &str) -> Option<&str> {
    ["-wal", "-shm", "-journal"].iter().find_map(|suffix| {
        let cut = rel_key.len().checked_sub(suffix.len()).filter(|&n| n > 0)?;
        (rel_key.is_char_boundary(cut) && rel_key[cut..].eq_ignore_ascii_case(suffix))
            .then(|| &rel_key[..cut])
    })
}

/// For a `-wal`, `-shm` or `-journal` sidecar of a known database name, that database's name.
fn known_sqlite_sidecar_main(rel_key: &str) -> Option<&str> {
    strip_sqlite_sidecar_suffix(rel_key).filter(|main| is_known_sqlite_name(main))
}

/// True for a `-wal`, `-shm` or `-journal` sidecar of a known database name or of any declared
/// SQLite file in `declared_sqlite_files`.
fn is_known_sqlite_sidecar<S: AsRef<str>>(rel_key: &str, declared_sqlite_files: &[S]) -> bool {
    let Some(main) = strip_sqlite_sidecar_suffix(rel_key) else {
        return false;
    };
    is_known_sqlite_name(main)
        || declared_sqlite_files
            .iter()
            .any(|db| main.eq_ignore_ascii_case(db.as_ref()))
}

/// Refuse any backup spec entry whose name matches a known or declared SQLite sidecar (`-wal`,
/// `-shm`, `-journal`). Uses the same [`is_known_sqlite_sidecar`] predicate as restore so the
/// writer never approves an upgrade whose snapshot restore would refuse.
fn reject_known_sqlite_sidecar_for_backup<S: AsRef<str>>(
    rel_key: &str,
    declared_sqlite_files: &[S],
) -> Result<(), PreUpgradeError> {
    if is_known_sqlite_sidecar(rel_key, declared_sqlite_files) {
        return Err(PreUpgradeError::UnsafeDatabase(format!(
            "'{rel_key}' has a name reserved for a SQLite sidecar; rename the database file and retry"
        )));
    }
    Ok(())
}

/// True for a `-wal`, `-shm` or `-journal` of a database the server downloads or rebuilds
/// (`ipgeo.sqlite`, `ipq-*.sqlite`). A server backup never holds these files.
fn is_rebuilt_database_sidecar(rel_key: &str) -> bool {
    strip_sqlite_sidecar_suffix(rel_key).is_some_and(|main| {
        let leaf = main.rsplit('/').next().unwrap_or(main).to_ascii_lowercase();
        leaf == "ipgeo.sqlite" || (leaf.starts_with("ipq-") && leaf.ends_with(".sqlite"))
    })
}

/// Refuse any snapshot manifest entry whose name matches a known or declared SQLite sidecar,
/// or one of a database the server rebuilds.
fn reject_known_sqlite_sidecar_for_restore<S: AsRef<str>>(
    rel_key: &str,
    declared_sqlite_files: &[S],
) -> Result<(), PreUpgradeError> {
    if is_known_sqlite_sidecar(rel_key, declared_sqlite_files)
        || is_rebuilt_database_sidecar(rel_key)
    {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "the snapshot lists '{rel_key}', a name reserved for a SQLite sidecar; restore never writes a sidecar"
        )));
    }
    Ok(())
}

/// What [`restore_backup_keeping_live`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    /// The verified manifest of the restored backup.
    pub manifest: BackupManifest,
    /// Manifest files left as they are in the live data directory instead of being restored.
    pub kept_live: Vec<String>,
}

const SAFETY_MARGIN_BYTES: u64 = 64 * 1024;
const RESTORE_TMP_SUFFIX: &str = ".restore.tmp";

/// One entry in a [`BackupSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    /// A single plain file at `rel_path` (skipped if absent).
    PlainFile(String),
    /// A SQLite database at `rel_path` (copied via SQLite backup API; `-wal`/`-shm`
    /// sidecars are accounted for in preflight and removed only after tmp+fsync on restore).
    SqliteFile(String),
    /// A directory under `root` (`""` means `root` itself). `exclude_names` are paths from
    /// `root`: `name` for what lies in `root` itself, `folder/name` below it.
    Folder {
        rel_path: String,
        recursive: bool,
        exclude_names: Vec<String>,
        exclude_prefixes: Vec<String>,
    },
}

/// Declarative specification of what to back up and restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSpec {
    pub root: PathBuf,
    pub label: String,
    pub entries: Vec<EntryKind>,
    /// When set, skip creating a fresh backup if the spec's SQLite database already exists
    /// at `PRAGMA user_version >= this value` (N7: pre-4.0.0 is taken only when DB < 23 or absent).
    pub skip_if_user_version_at_least: Option<i32>,
    /// When true alongside `skip_if_user_version_at_least = Some(target)`, a live database at
    /// `user_version == target` still takes a backup if no verified pre-upgrade (`< target`)
    /// snapshot already exists (e.g. a schema-only v23 database that still holds plaintext
    /// credentials). If a verified snapshot with `source_user_version < target` already exists
    /// (e.g. retrying after schema 23 committed and credential conversion failed), that original
    /// pre-upgrade snapshot is kept under `spec.label` instead of being archived and replaced.
    pub allow_target_version_backup: bool,
    /// Optional source application version (e.g. `"3.7.0"` or `"2.3.0"`), stored separately
    /// from the numeric manifest format version [`BACKUP_MANIFEST_VERSION`].
    pub source_app_version: Option<String>,
    /// Service role that owns this snapshot (`server`, `worker`, or `desktop`), recorded in
    /// [`BackupManifest::role`] so restore binaries refuse snapshots owned by another role.
    pub role: Option<BackupRole>,
}

/// Worker identity files that `restore_worker_backup` brings back to the snapshot's state:
/// present in the snapshot -> restored; absent from the snapshot -> removed if 4.0 created them.
pub const WORKER_IDENTITY_FILENAMES: &[&str] = &[".worker_key", ".worker_id", ".node-accounts.db"];

/// The dashboard identity a 4.1 worker is paired with. A worker restore always removes it: the
/// snapshot is the way back to a version without pairing, and a later 4.1 start must begin
/// unpaired instead of trusting a pairing that the restored server no longer knows.
///
/// This crate does not depend on `cashpilot-fleet-tls`, which owns the name as `UI_PIN_FILE`. The
/// worker's tests see both and compare them.
pub const WORKER_PIN_FILENAME: &str = ".ui_pin";
/// Files that only a 4.1 worker makes: the pin, and the worker's own identity with its TLS leaf.
/// A worker snapshot of 4.1 never holds them, and a restore leaves them out of an older one, so
/// an old identity or pairing never comes back.
pub const WORKER_4_1_FILENAMES: &[&str] = &[
    WORKER_PIN_FILENAME,
    ".identity_key",
    ".tls_key",
    ".tls_chain.pem",
    ".fleet_tls.lock",
];

/// Deterministic, safe backup label for a custom (non-`cashpilot.db`) database upgraded with
/// `upgrade --database <path>`, kept separate from the canonical server label `base`
/// ([`PRE_4_0_BACKUP_NAME`] or [`PRE_4_1_BACKUP_NAME`]).
pub fn custom_database_backup_label(base: &str, db_name: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(db_name.as_bytes());
    let digest = hasher.finalize();
    let short_hex = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    let safe: String = db_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = safe.trim_matches('_');
    let safe = if safe.len() > 32 { &safe[..32] } else { safe };
    if safe.is_empty() {
        format!("{base}-db-{short_hex}")
    } else {
        format!("{base}-db-{safe}-{short_hex}")
    }
}

/// The schema version an upgrade away from the snapshot `label` (or a custom label built on it)
/// ends at. A database already there needs no such snapshot.
fn target_schema(label: &str) -> i32 {
    if label.starts_with(PRE_4_1_BACKUP_NAME) {
        SCHEMA_4_1
    } else {
        SCHEMA_4_0
    }
}

impl BackupSpec {
    /// Standard server `/data` spec (§1.8, §5.1 item 3).
    pub fn server(data_dir: impl Into<PathBuf>, label: impl Into<String>) -> Self {
        Self::server_database(data_dir, "cashpilot.db", label)
    }

    /// Single-file spec for a custom (non-`cashpilot.db`) database upgraded via
    /// `upgrade --database <path>`, using its own backup label so it never touches the
    /// canonical server rollback snapshot `base` or copies `cashpilot.db`.
    pub fn custom_database(data_dir: impl Into<PathBuf>, base: &str, db_name: &str) -> Self {
        Self {
            skip_if_user_version_at_least: Some(target_schema(base)),
            ..Self::database_only(
                data_dir,
                db_name,
                custom_database_backup_label(base, db_name),
            )
        }
    }

    /// Single-file spec for one SQLite database (and its `-wal`/`-shm`/`-journal` via SQLite
    /// backup), without capturing arbitrary sibling files in `data_dir`.
    pub fn database_only(
        data_dir: impl Into<PathBuf>,
        db_name: &str,
        label: impl Into<String>,
    ) -> Self {
        let label = label.into();
        Self {
            root: data_dir.into(),
            skip_if_user_version_at_least: Some(target_schema(&label)),
            label,
            allow_target_version_backup: false,
            source_app_version: None,
            role: Some(BackupRole::Server),
            entries: vec![EntryKind::SqliteFile(db_name.into())],
        }
    }

    /// The server spec for a database file named `db_name` in `data_dir`. Only the canonical
    /// `cashpilot.db` captures the full server data folder; any other filename is scoped to
    /// that single database file so it cannot copy or clobber the server's `cashpilot.db`.
    pub fn server_database(
        data_dir: impl Into<PathBuf>,
        db_name: &str,
        label: impl Into<String>,
    ) -> Self {
        if db_name != "cashpilot.db" {
            return Self::database_only(data_dir, db_name, label);
        }
        let label = label.into();
        Self {
            root: data_dir.into(),
            skip_if_user_version_at_least: Some(target_schema(&label)),
            label,
            allow_target_version_backup: false,
            source_app_version: None,
            role: Some(BackupRole::Server),
            entries: vec![
                EntryKind::SqliteFile(db_name.into()),
                EntryKind::Folder {
                    rel_path: String::new(),
                    recursive: false,
                    exclude_names: vec![
                        MIGRATE_LOCK_FILENAME.into(),
                        RESTORE_IN_PROGRESS_FILENAME.into(),
                        "backups".into(),
                        db_name.into(),
                        db_name.to_owned() + "-wal",
                        db_name.to_owned() + "-shm",
                        db_name.to_owned() + "-journal",
                        ".fleet_tls.lock".into(),
                        ".fernet_key.lock".into(),
                    ],
                    exclude_prefixes: vec![
                        "ipgeo.sqlite".into(),
                        "ipq-".into(),
                        ".tls_".into(),
                        ".fernet_key.tmp.".into(),
                    ],
                },
            ],
        }
    }

    /// Standard worker `/data` spec (§1.8, §5.1 item 3), without [`WORKER_4_1_FILENAMES`].
    pub fn worker(data_dir: impl Into<PathBuf>, label: impl Into<String>) -> Self {
        let mut exclude_names: Vec<String> = vec![
            MIGRATE_LOCK_FILENAME.into(),
            RESTORE_IN_PROGRESS_FILENAME.into(),
            "backups".into(),
            ".node-accounts.db".into(),
            ".node-accounts.db-wal".into(),
            ".node-accounts.db-shm".into(),
            ".node-accounts.db-journal".into(),
        ];
        exclude_names.extend(WORKER_4_1_FILENAMES.iter().map(|&name| name.to_owned()));
        Self {
            root: data_dir.into(),
            label: label.into(),
            skip_if_user_version_at_least: None,
            allow_target_version_backup: false,
            source_app_version: None,
            role: Some(BackupRole::Worker),
            entries: vec![
                EntryKind::SqliteFile(".node-accounts.db".into()),
                EntryKind::Folder {
                    rel_path: String::new(),
                    recursive: true,
                    exclude_names,
                    exclude_prefixes: Vec::new(),
                },
            ],
        }
    }

    /// Attach the source application version recorded in [`BackupManifest::source_app_version`].
    pub fn with_source_app_version(mut self, version: impl Into<String>) -> Self {
        self.source_app_version = Some(version.into());
        self
    }

    /// Attach the service role recorded in [`BackupManifest::role`].
    pub fn with_role(mut self, role: BackupRole) -> Self {
        self.role = Some(role);
        self
    }

    /// Snapshot scope implied by this spec's entries (`DataDir` when a folder entry is captured,
    /// `DatabaseOnly` when only SQLite database file(s) are captured).
    pub fn scope(&self) -> BackupScope {
        if self
            .entries
            .iter()
            .any(|e| matches!(e, EntryKind::Folder { .. }))
        {
            BackupScope::DataDir
        } else {
            BackupScope::DatabaseOnly
        }
    }
}

/// Scope of a pre-upgrade snapshot: either a single SQLite database file (`database-only`,
/// created by file-mode `upgrade --database`) or a full data directory (`data-dir`, created by
/// `ServerStore::open`, `compat upgrade --data-dir`, or worker startup).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackupScope {
    DatabaseOnly,
    DataDir,
}

impl BackupScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DatabaseOnly => "database-only",
            Self::DataDir => "data-dir",
        }
    }
}

/// Service role that owns a pre-upgrade snapshot and its recovery transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackupRole {
    Server,
    Worker,
    Desktop,
}

impl BackupRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Worker => "worker",
            Self::Desktop => "desktop",
        }
    }
}

/// Shared pre-upgrade manifest stored at `<root>/backups/<label>/manifest.json`.
///
/// Format `version` is always the numeric [`BACKUP_MANIFEST_VERSION`] (`1`).
/// The source application version (if known) is stored separately in `source_app_version`.
/// `sqlite_files` is required (never defaulted to empty) so restore always knows which
/// databases require `-wal`/`-shm`/`-journal` sidecar removal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    pub version: u32,
    pub name: String,
    /// Optional source application version (e.g. `"3.7.0"`, `"2.3.0"`), distinct from `version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_app_version: Option<String>,
    /// Relative path (forward-slash separated) -> lowercase hex SHA-256.
    pub files: BTreeMap<String, String>,
    /// Relative paths in `files` that are SQLite databases (whose `-wal`/`-shm`/`-journal`
    /// sidecars must be cleared right before renaming into place on restore).
    /// Required field — never defaulted to empty.
    pub sqlite_files: Vec<String>,
    /// True if a primary SQLite database file existed when the backup was taken (N7).
    #[serde(default)]
    pub source_db_present: bool,
    /// Source SQLite `PRAGMA user_version` recorded when the backup was taken (N7).
    #[serde(default)]
    pub source_user_version: Option<i32>,
    /// Raw SHA-256 of the checkpointed primary source SQLite database taken under `.migrate.lock`
    /// right before copying it into the backup. Used on retries to detect an unchanged live DB
    /// without being fooled by SQLite backup-API header resets (such as schema cookie bytes 40-43).
    /// `None` when the checkpoint was busy, because the hash could then miss committed WAL frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_db_sha256: Option<String>,
    /// Snapshot scope (`database-only` vs `data-dir`). Recorded on every new snapshot so
    /// file-mode and folder-mode upgrades never reuse each other's snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<BackupScope>,
    /// Service role that owns this snapshot (`server`, `worker`, or `desktop`). Recorded on every
    /// new snapshot so restore binaries refuse snapshots owned by another role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<BackupRole>,
}

/// Result of read-only preflight inspection of `<root>/backups/<label>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExistingBackupState {
    /// No `manifest.json` exists yet for this backup label.
    Missing,
    /// A complete backup exists and every listed file passed path and SHA-256 verification.
    Valid(BackupManifest),
}

/// Result of running the one-time pre-upgrade backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupOutcome {
    /// A complete, verified backup with a valid `manifest.json` already existed; left untouched.
    AlreadyExists,
    /// Source DB was already at or above the target schema version; no pre-upgrade backup needed (N7).
    SkippedUpToDate { user_version: i32 },
    /// Created a new backup with `files_backed_up` entries.
    Created { files_backed_up: usize, bytes: u64 },
}

/// Fault injection points for matrix row 18 & M2/M3/K3 testing.
#[cfg(feature = "fault-injection")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupFault {
    MidCopy,
    BeforeManifest,
    RestoreMidCopy,
    /// Fires during SQLite sidecar removal after staging and `.restore-in-progress` write.
    SidecarRemoveFailed,
    /// Fires in the restore commit phase after sidecars are removed and before renames (K3).
    BeforeRestoreRenames,
}

/// Errors from locking, preflight, backup, or restore.
pub enum PreUpgradeError {
    LockHeld,
    RestoreInProgress(PathBuf),
    InsufficientSpace {
        required: u64,
        available: u64,
    },
    MissingBackup(String),
    CorruptBackup(String),
    /// Snapshot belongs to a different service role or records no role; refused fail-closed.
    WrongRole(String),
    /// Conversion retry after schema 23 switched backup scope (`data-dir` <-> `database-only`);
    /// refused so the original pre-23 rollback snapshot stays at `spec.label`.
    ScopeSwitchRefused(String),
    InvalidBackupName(String),
    Interrupted,
    Io(io::Error),
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
    /// A database file SQLite might not read correctly has recovery data beside it (`-wal`,
    /// `-journal`, `-shm`). The backup refuses before any SQLite open, which could delete that
    /// data, and changes nothing.
    UnsafeDatabase(String),
}

impl fmt::Debug for PreUpgradeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LockHeld => f.write_str("LockHeld"),
            Self::RestoreInProgress(p) => f.debug_tuple("RestoreInProgress").field(p).finish(),
            Self::InsufficientSpace {
                required,
                available,
            } => f
                .debug_struct("InsufficientSpace")
                .field("required", required)
                .field("available", available)
                .finish(),
            Self::MissingBackup(name) => f.debug_tuple("MissingBackup").field(name).finish(),
            Self::CorruptBackup(reason) => f.debug_tuple("CorruptBackup").field(reason).finish(),
            Self::WrongRole(reason) => f.debug_tuple("WrongRole").field(reason).finish(),
            Self::ScopeSwitchRefused(reason) => {
                f.debug_tuple("ScopeSwitchRefused").field(reason).finish()
            }
            Self::InvalidBackupName(name) => {
                f.debug_tuple("InvalidBackupName").field(name).finish()
            }
            Self::Interrupted => f.write_str("Interrupted"),
            Self::Io(e) => f.debug_tuple("Io").field(&e.kind()).finish(),
            // Never expose raw rusqlite::Error text (which may include trigger messages or values).
            Self::Sqlite(e) => f
                .debug_tuple("Sqlite")
                .field(&e.sqlite_error_code())
                .finish(),
            Self::Json(e) => f.debug_tuple("Json").field(&e.classify()).finish(),
            Self::UnsafeDatabase(reason) => f.debug_tuple("UnsafeDatabase").field(reason).finish(),
        }
    }
}

impl fmt::Display for PreUpgradeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LockHeld => f.write_str("another CashPilotClub process holds .migrate.lock"),
            Self::RestoreInProgress(marker) => write!(
                f,
                "a previous restore-backup did not finish (.restore-in-progress exists); re-run restore-backup with the same backup and the same key settings to complete it and clear {}; never delete that marker by hand, because the data may be half restored",
                marker.display()
            ),
            Self::InsufficientSpace {
                required,
                available,
            } => write!(
                f,
                "insufficient disk space for pre-upgrade backup: need {required} bytes, only {available} bytes available"
            ),
            Self::MissingBackup(name) => {
                write!(f, "backup '{name}' does not exist or is incomplete")
            }
            Self::CorruptBackup(reason) => write!(f, "backup integrity check failed: {reason}"),
            Self::WrongRole(reason) => write!(f, "backup role mismatch: {reason}"),
            Self::ScopeSwitchRefused(reason) => {
                write!(f, "backup scope switch refused: {reason}")
            }
            Self::InvalidBackupName(name) => write!(f, "invalid backup name '{name}'"),
            Self::Interrupted => f.write_str("backup or restore interrupted"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
            // N6: show the SQLite error code without leaking trigger text or values.
            Self::Sqlite(e) => match e.sqlite_error_code() {
                Some(code) => write!(f, "SQLite backup error ({code:?})"),
                None => f.write_str("SQLite backup error"),
            },
            Self::Json(_) => f.write_str("manifest JSON error"),
            Self::UnsafeDatabase(reason) => {
                write!(f, "refusing to take the pre-upgrade backup: {reason}")
            }
        }
    }
}

impl std::error::Error for PreUpgradeError {}

impl From<io::Error> for PreUpgradeError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<rusqlite::Error> for PreUpgradeError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

impl From<serde_json::Error> for PreUpgradeError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

/// Process-lifetime guard holding an exclusive OS file lock on `<root>/.migrate.lock`.
/// Keep this alive for the full lifetime of a running server, worker, or Desktop process
/// so `restore_backup` refuses with `PreUpgradeError::LockHeld` while live (C1).
pub struct MigrateLock {
    file: File,
    path: PathBuf,
    canonical_root: PathBuf,
}

impl fmt::Debug for MigrateLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MigrateLock")
            .field("path", &self.path)
            .field("canonical_root", &self.canonical_root)
            .finish()
    }
}

impl MigrateLock {
    /// Acquire a non-blocking exclusive lock on `<root>/.migrate.lock`.
    /// Canonicalizes `root` once before opening the lock file so the lock is bound to the
    /// directory it acquired even if a symlink alias changes later.
    /// Returns `Err(PreUpgradeError::LockHeld)` if another handle or process holds it.
    pub fn try_acquire(root: impl AsRef<Path>) -> Result<Self, PreUpgradeError> {
        Self::try_acquire_with(root, |file| file.try_lock_exclusive())
    }

    fn try_acquire_with<F>(root: impl AsRef<Path>, lock_fn: F) -> Result<Self, PreUpgradeError>
    where
        F: FnOnce(&File) -> io::Result<()>,
    {
        let root = root.as_ref();
        fs::create_dir_all(root)?;
        let canonical_root = resolve_data_root(root)?;
        let path = canonical_root.join(MIGRATE_LOCK_FILENAME);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        // N9: map ONLY fs2::lock_contended_error() to LockHeld; all other OS errors are I/O.
        if let Err(err) = lock_fn(&file) {
            let contended = fs2::lock_contended_error();
            if err.raw_os_error() == contended.raw_os_error() || err.kind() == contended.kind() {
                return Err(PreUpgradeError::LockHeld);
            }
            return Err(PreUpgradeError::Io(err));
        }
        Ok(Self {
            file,
            path,
            canonical_root,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The canonical data directory captured when this lock was acquired.
    pub fn root(&self) -> &Path {
        &self.canonical_root
    }

    /// Returns `true` if this lock guards `root`, comparing against the canonical root captured
    /// at acquisition so a retargeted symlink alias cannot match a lock held on the old directory.
    pub fn is_for_root(&self, root: impl AsRef<Path>) -> bool {
        let b = fs::canonicalize(root.as_ref()).unwrap_or_else(|_| root.as_ref().to_path_buf());
        self.canonical_root == b
    }
}

/// Refuse startup if an interrupted `restore_backup` left `.restore-in-progress` behind (N3).
pub fn check_no_restore_in_progress(root: &Path) -> Result<(), PreUpgradeError> {
    let marker = root.join(RESTORE_IN_PROGRESS_FILENAME);
    if marker.exists() {
        return Err(PreUpgradeError::RestoreInProgress(marker));
    }
    Ok(())
}

impl Drop for MigrateLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Atomically write `data` to `dest` via a sibling temp file, `sync_all`, rename, and
/// parent directory fsync. Sets Unix permissions to `mode` (e.g. `0o600`).
pub fn atomic_write_synced(dest: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let tmp = parent.join(format!(".{name}.tmp.{}", std::process::id()));
    {
        let mut file = open_private_write(&tmp, mode)?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    set_unix_mode(&tmp, mode)?;
    if let Err(err) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    sync_dir(parent)?;
    Ok(())
}

/// Copy `src` to `dest` and `sync_all` `dest`. Sets Unix mode when `mode` is `Some`.
pub fn copy_file_synced(src: &Path, dest: &Path, mode: Option<u32>) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut reader = File::open(src)?;
    let mut writer = match mode {
        Some(m) => open_private_write(dest, m)?,
        None => fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(dest)?,
    };
    io::copy(&mut reader, &mut writer)?;
    writer.sync_all()?;
    if let Some(m) = mode {
        set_unix_mode(dest, m)?;
    }
    Ok(())
}

/// Copy `src` to a brand-new exclusive file at `dest` (`create_new(true)`) and `sync_all` it.
/// Fails if `dest` already exists (including as a symlink), preventing symlink-following attacks.
fn copy_file_synced_exclusive(src: &Path, dest: &Path, mode: u32) -> io::Result<()> {
    let mut reader = File::open(src)?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    let mut writer = opts.open(dest)?;
    io::copy(&mut reader, &mut writer)?;
    writer.sync_all()?;
    set_unix_mode(dest, mode)?;
    Ok(())
}

/// Fsync a directory on Unix (no-op on platforms where directories cannot be opened for sync).
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let d = File::open(dir)?;
        d.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

fn open_private_write(path: &Path, mode: u32) -> io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
    }
    opts.open(path)
}

fn set_unix_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
    Ok(())
}

/// Platform file identity (`(dev, ino)` on Unix; `(volume_serial, file_index)` on Windows).
///
/// Off Unix and Windows, this is an empty struct and [`file_identity_no_follow`] always returns
/// `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(windows)]
    volume_serial: u32,
    #[cfg(windows)]
    file_index_high: u32,
    #[cfg(windows)]
    file_index_low: u32,
}

/// Return the filesystem identity of `path` without following symlinks (`(dev, ino)` on Unix,
/// `(volume_serial, file_index)` via `GetFileInformationByHandle` on Windows), or `None` if the
/// path cannot be inspected.
fn file_identity_no_follow(path: &Path) -> Option<FileIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path).ok()?;
        Some(FileIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;

        #[repr(C)]
        struct FileTime {
            low: u32,
            high: u32,
        }
        #[repr(C)]
        struct ByHandleFileInformation {
            file_attributes: u32,
            creation_time: FileTime,
            last_access_time: FileTime,
            last_write_time: FileTime,
            volume_serial_number: u32,
            file_size_high: u32,
            file_size_low: u32,
            number_of_links: u32,
            file_index_high: u32,
            file_index_low: u32,
        }
        unsafe extern "system" {
            fn GetFileInformationByHandle(
                h_file: *mut std::ffi::c_void,
                lp_file_information: *mut ByHandleFileInformation,
            ) -> i32;
        }

        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

        let file = fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .ok()?;
        let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
        // SAFETY: `file` is a valid open handle and `info` points to aligned, writable storage
        // matching Win32 `BY_HANDLE_FILE_INFORMATION`.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) };
        if ok == 0 {
            return None;
        }
        // SAFETY: `GetFileInformationByHandle` succeeded (returned non-zero).
        let info = unsafe { info.assume_init() };
        Some(FileIdentity {
            volume_serial: info.volume_serial_number,
            file_index_high: info.file_index_high,
            file_index_low: info.file_index_low,
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// True when `a` and `b` both exist (without following symlinks) and refer to the same
/// filesystem object (same `(dev, ino)` on Unix, or same volume serial and file index on Windows).
pub fn same_file_identity(a: &Path, b: &Path) -> bool {
    match (file_identity_no_follow(a), file_identity_no_follow(b)) {
        (Some(id_a), Some(id_b)) => id_a == id_b,
        _ => false,
    }
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn is_known_sqlite_name(rel_key: &str) -> bool {
    let leaf = rel_key.rsplit('/').next().unwrap_or(rel_key);
    leaf.eq_ignore_ascii_case("cashpilot.db")
        || leaf.eq_ignore_ascii_case(".node-accounts.db")
        || leaf.eq_ignore_ascii_case("cashpilot-desktop.db")
}

fn unlisted_known_sqlite_file(manifest: &BackupManifest) -> Option<&str> {
    manifest
        .files
        .keys()
        .find(|k| is_known_sqlite_name(k) && !manifest.sqlite_files.iter().any(|s| s == *k))
        .map(String::as_str)
}

fn is_valid_manifest_name_for_folder(manifest_name: &str, folder_name: &str) -> bool {
    if manifest_name.is_empty() {
        return false;
    }
    if manifest_name == folder_name {
        return true;
    }
    // Minor 1: If a process crashes between renaming `<label>` to `<label>-<n>` and rewriting
    // `manifest.json`, the archived folder still carries `manifest.name == <label>`. Accept
    // `<label>` inside `<label>-<digits>` so `restore_backup` can still restore it.
    folder_name
        .strip_prefix(manifest_name)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

/// Validate a [`BackupManifest`] against the shared contract and `expected_name`.
pub fn validate_manifest(
    manifest: &BackupManifest,
    expected_name: &str,
) -> Result<(), PreUpgradeError> {
    validate_backup_name(expected_name)?;
    if manifest.version != BACKUP_MANIFEST_VERSION {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "unsupported manifest version {}",
            manifest.version
        )));
    }
    if !is_valid_manifest_name_for_folder(&manifest.name, expected_name) {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "manifest name '{}' does not match backup folder '{}'",
            manifest.name, expected_name
        )));
    }
    for rel_key in manifest.files.keys() {
        validate_relative_key(rel_key)?;
        if rel_key.eq_ignore_ascii_case(MANIFEST_FILENAME) {
            return Err(PreUpgradeError::CorruptBackup(
                "manifest cannot contain reserved entry 'manifest.json'".to_owned(),
            ));
        }
    }
    let mut seen_sqlite = BTreeSet::new();
    for sql_key in &manifest.sqlite_files {
        validate_relative_key(sql_key)?;
        if !manifest.files.contains_key(sql_key) {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "manifest sqlite_files entry '{sql_key}' is missing from files"
            )));
        }
        if !seen_sqlite.insert(sql_key.as_str()) {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "duplicate sqlite_files entry in manifest: {sql_key}"
            )));
        }
    }
    if manifest.source_db_present && manifest.sqlite_files.is_empty() {
        return Err(PreUpgradeError::CorruptBackup(
            "manifest records source_db_present=true with empty sqlite_files".to_owned(),
        ));
    }
    if manifest.sqlite_files.is_empty()
        && let Some(db_key) = manifest.files.keys().find(|k| is_known_sqlite_name(k))
    {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "manifest lists database file '{db_key}' without sqlite_files metadata"
        )));
    }
    Ok(())
}

/// Shared typed writer for `<backup_dir>/manifest.json`.
/// Validates `manifest` before writing and publishes it atomically (0600, synced) last.
pub fn write_manifest(backup_dir: &Path, manifest: &BackupManifest) -> Result<(), PreUpgradeError> {
    validate_manifest(manifest, &manifest.name)?;
    // A new manifest lists every file with a known database name in `sqlite_files`, so restore
    // removes its `-wal`/`-shm`/`-journal`. Older manifests are not refused for this on read:
    // restore treats a known database name as SQLite either way.
    if let Some(db_key) = unlisted_known_sqlite_file(manifest) {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "manifest lists database file '{db_key}' without a sqlite_files entry"
        )));
    }
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);
    let manifest_json = serde_json::to_vec_pretty(manifest)?;
    atomic_write_synced(&manifest_path, &manifest_json, 0o600)?;
    sync_dir(backup_dir)?;
    Ok(())
}

/// Shared typed reader for `<backup_dir>/manifest.json` (read-only).
/// Rejects symlinks/reparse points, missing `sqlite_files`, version mismatches, and folder-name mismatches.
pub fn read_manifest(
    backup_dir: &Path,
    expected_name: &str,
) -> Result<BackupManifest, PreUpgradeError> {
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);
    let meta = fs::symlink_metadata(&manifest_path)
        .map_err(|e| PreUpgradeError::CorruptBackup(e.to_string()))?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(PreUpgradeError::CorruptBackup(
            "manifest.json must be a regular file, not a symlink".to_owned(),
        ));
    }
    let raw =
        fs::read(&manifest_path).map_err(|e| PreUpgradeError::CorruptBackup(e.to_string()))?;
    let manifest: BackupManifest = serde_json::from_slice(&raw)
        .map_err(|e| PreUpgradeError::CorruptBackup(format!("invalid manifest.json: {e}")))?;
    validate_manifest(&manifest, expected_name)?;
    Ok(manifest)
}

/// Canonicalize `root` once so a symlinked data root (e.g. bare-metal or relocated Desktop
/// folder) is accepted while symlinks BELOW the canonical root remain forbidden (F4).
fn resolve_data_root(root: &Path) -> Result<PathBuf, PreUpgradeError> {
    let canonical = fs::canonicalize(root).map_err(PreUpgradeError::Io)?;
    let meta = fs::metadata(&canonical).map_err(PreUpgradeError::Io)?;
    if !meta.is_dir() {
        return Err(PreUpgradeError::Io(io::Error::new(
            io::ErrorKind::NotADirectory,
            "data root must be a directory",
        )));
    }
    Ok(canonical)
}

/// Validate that `root/backups/<backup_name>` is a real, non-aliased backup directory and
/// verify its `manifest.json` plus every listed file's path safety and SHA-256 checksum.
/// Strictly read-only: safe to call in preflight BEFORE stopping any writer or helper.
pub fn verify_backup_readonly(
    root: &Path,
    backup_name: &str,
    require_non_empty: bool,
) -> Result<BackupManifest, PreUpgradeError> {
    validate_backup_name(backup_name)?;
    let canonical_root = match resolve_data_root(root) {
        Ok(p) => p,
        Err(PreUpgradeError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            return Err(PreUpgradeError::MissingBackup(backup_name.to_owned()));
        }
        Err(e) => return Err(e),
    };
    let root = canonical_root.as_path();

    let backups_root = root.join("backups");
    let backups_meta = match fs::symlink_metadata(&backups_root) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(PreUpgradeError::MissingBackup(backup_name.to_owned()));
        }
        Err(e) => return Err(PreUpgradeError::Io(e)),
    };
    if is_symlink_or_reparse(&backups_meta) || !backups_meta.is_dir() {
        return Err(PreUpgradeError::CorruptBackup(
            "backups directory must be a regular directory, not a symlink".to_owned(),
        ));
    }

    let backup_dir = backups_root.join(backup_name);
    let bdir_meta = match fs::symlink_metadata(&backup_dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(PreUpgradeError::MissingBackup(backup_name.to_owned()));
        }
        Err(e) => return Err(PreUpgradeError::Io(e)),
    };
    if is_symlink_or_reparse(&bdir_meta) || !bdir_meta.is_dir() {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "backup directory '{backup_name}' must be a regular directory, not a symlink"
        )));
    }
    if let (Some(root_id), Some(bdir_id)) = (
        file_identity_no_follow(root),
        file_identity_no_follow(&backup_dir),
    ) && root_id == bdir_id
    {
        return Err(PreUpgradeError::CorruptBackup(
            "backup directory aliases data root".to_owned(),
        ));
    }

    let manifest_path = backup_dir.join(MANIFEST_FILENAME);
    match fs::symlink_metadata(&manifest_path) {
        Ok(m) if !is_symlink_or_reparse(&m) && m.is_file() => {}
        Ok(_) => {
            return Err(PreUpgradeError::CorruptBackup(
                "manifest.json must be a regular file, not a symlink".to_owned(),
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(PreUpgradeError::MissingBackup(backup_name.to_owned()));
        }
        Err(e) => return Err(PreUpgradeError::Io(e)),
    }

    let manifest = read_manifest(&backup_dir, backup_name)?;
    if require_non_empty && manifest.files.is_empty() {
        return Err(PreUpgradeError::CorruptBackup(
            "this backup is empty because the install had no data before 4.0".to_owned(),
        ));
    }

    for (rel_key, expected_sha) in &manifest.files {
        let src = validate_existing_file_under(&backup_dir, rel_key)?;
        let (actual_sha, _) = sha256_file(&src)?;
        if &actual_sha != expected_sha {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "checksum mismatch for {rel_key}"
            )));
        }
    }

    Ok(manifest)
}

/// Read-only preflight check for an existing backup before anything is stopped or mutated.
/// Returns `Ok(ExistingBackupState::Missing)` if `manifest.json` does not exist,
/// `Ok(ExistingBackupState::Valid(manifest))` if it exists and all files match their hashes,
/// or `Err(PreUpgradeError::CorruptBackup)` if the backup is damaged or invalid.
pub fn inspect_existing_backup_readonly(
    root: &Path,
    backup_name: &str,
) -> Result<ExistingBackupState, PreUpgradeError> {
    validate_backup_name(backup_name)?;
    let canonical_root = match resolve_data_root(root) {
        Ok(p) => p,
        Err(PreUpgradeError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(ExistingBackupState::Missing);
        }
        Err(e) => return Err(e),
    };
    let root = canonical_root.as_path();
    let backups_root = root.join("backups");
    match fs::symlink_metadata(&backups_root) {
        Ok(m) if is_symlink_or_reparse(&m) || !m.is_dir() => {
            return Err(PreUpgradeError::CorruptBackup(
                "backups path must be a regular directory, not a symlink".to_owned(),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ExistingBackupState::Missing),
        Err(e) => return Err(PreUpgradeError::Io(e)),
    }
    let backup_dir = backups_root.join(backup_name);
    match fs::symlink_metadata(&backup_dir) {
        Ok(m) if is_symlink_or_reparse(&m) || !m.is_dir() => {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "backup path '{backup_name}' must be a regular directory, not a symlink"
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ExistingBackupState::Missing),
        Err(e) => return Err(PreUpgradeError::Io(e)),
    }
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);
    match fs::symlink_metadata(&manifest_path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(ExistingBackupState::Missing),
        Err(e) => Err(PreUpgradeError::Io(e)),
        Ok(_) => verify_backup_readonly(root, backup_name, false).map(ExistingBackupState::Valid),
    }
}

/// Walk every component of `rel_key` under `base` using `symlink_metadata`, refusing any
/// symlink/reparse point in intermediate directories or the leaf, and requiring a regular file.
fn validate_existing_file_under(base: &Path, rel_key: &str) -> Result<PathBuf, PreUpgradeError> {
    validate_relative_key(rel_key)?;
    let segments: Vec<&str> = rel_key.split('/').collect();
    let mut cur = base.to_path_buf();
    for (i, seg) in segments.iter().enumerate() {
        cur.push(seg);
        let is_last = i + 1 == segments.len();
        let meta = match fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(PreUpgradeError::CorruptBackup(format!(
                    "missing file in backup: {rel_key}"
                )));
            }
            Err(e) => return Err(PreUpgradeError::Io(e)),
        };
        if is_symlink_or_reparse(&meta) {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "symlink or reparse point forbidden in backup path: {rel_key}"
            )));
        }
        if is_last {
            if !meta.is_file() {
                return Err(PreUpgradeError::CorruptBackup(format!(
                    "backup entry is not a regular file: {rel_key}"
                )));
            }
        } else if !meta.is_dir() {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "backup parent component is not a directory: {rel_key}"
            )));
        }
    }
    Ok(cur)
}

/// Validate every component of `rel_key` under canonical `root` for restore destination safety.
/// Refuses symlinks/reparse points in every intermediate directory and the leaf.
/// When `create_parents` is true, creates missing intermediate directories one segment at a time
/// and records every newly created directory (plus its parent) in `created_dirs` for syncing.
/// Returns `(dest_path, parent_dir_identity)`.
fn ensure_restore_dest_safe(
    root: &Path,
    rel_key: &str,
    create_parents: bool,
    created_dirs: Option<&mut BTreeSet<PathBuf>>,
) -> Result<(PathBuf, Option<FileIdentity>), PreUpgradeError> {
    validate_relative_key(rel_key)?;
    let root_meta = fs::symlink_metadata(root)?;
    if is_symlink_or_reparse(&root_meta) || !root_meta.is_dir() {
        return Err(PreUpgradeError::CorruptBackup(
            "restore root must be a regular directory, not a symlink".to_owned(),
        ));
    }

    let mut created_dirs = created_dirs;
    let segments: Vec<&str> = rel_key.split('/').collect();
    let mut cur = root.to_path_buf();
    for seg in &segments[..segments.len() - 1] {
        let parent_before = cur.clone();
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    return Err(PreUpgradeError::CorruptBackup(format!(
                        "unsafe symlink or non-directory in restore target path: {rel_key}"
                    )));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if create_parents {
                    fs::create_dir(&cur)?;
                    let meta = fs::symlink_metadata(&cur)?;
                    if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                        return Err(PreUpgradeError::CorruptBackup(format!(
                            "unsafe symlink in created restore directory: {rel_key}"
                        )));
                    }
                    if let Some(dirs) = created_dirs.as_deref_mut() {
                        dirs.insert(parent_before);
                        dirs.insert(cur.clone());
                    }
                } else {
                    return Err(PreUpgradeError::CorruptBackup(format!(
                        "restore target parent vanished before commit: {rel_key}"
                    )));
                }
            }
            Err(e) => return Err(PreUpgradeError::Io(e)),
        }
    }
    let parent_id = file_identity_no_follow(&cur);

    cur.push(segments[segments.len() - 1]);
    match fs::symlink_metadata(&cur) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.is_file() {
                return Err(PreUpgradeError::CorruptBackup(format!(
                    "unsafe symlink or non-file at restore destination: {rel_key}"
                )));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(PreUpgradeError::Io(e)),
    }

    Ok((cur, parent_id))
}

/// Validate intermediate components under `root` for a source relative path (rejecting symlinks).
fn ensure_source_parents_safe(root: &Path, rel_key: &str) -> Result<(), PreUpgradeError> {
    let segments: Vec<&str> = rel_key.split('/').collect();
    let mut cur = root.to_path_buf();
    for seg in &segments[..segments.len().saturating_sub(1)] {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    return Err(PreUpgradeError::CorruptBackup(format!(
                        "refusing symlinked or non-directory parent for source path: {rel_key}"
                    )));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(PreUpgradeError::Io(e)),
        }
    }
    Ok(())
}

/// Estimate disk bytes required to create the backup described by `spec`.
pub fn estimate_backup_bytes(spec: &BackupSpec) -> Result<u64, PreUpgradeError> {
    if !spec.root.is_dir() {
        return Ok(SAFETY_MARGIN_BYTES);
    }
    let mut total: u64 = SAFETY_MARGIN_BYTES;
    for entry in collect_spec_entries(spec)? {
        if let Ok(meta) = fs::symlink_metadata(&entry.abs_path) {
            total = total.saturating_add(meta.len());
        }
        // Every known database is copied through SQLite, which takes its WAL along.
        if entry.is_sqlite || is_known_sqlite_name(&entry.rel_key) {
            let wal = path_with_suffix(&entry.abs_path, "-wal");
            if let Ok(meta) = fs::symlink_metadata(&wal) {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

/// Check available disk space on the filesystem containing `path` using `fs2::available_space`
/// (cross-platform: macOS, Linux, and Windows).
pub fn check_free_space(
    path: &Path,
    required_bytes: u64,
    available_override: Option<u64>,
) -> Result<(), PreUpgradeError> {
    let available = match available_override {
        Some(v) => v,
        None => {
            let probe = if path.exists() {
                path
            } else {
                path.parent().unwrap_or_else(|| Path::new("."))
            };
            fs2::available_space(probe)?
        }
    };
    if available < required_bytes {
        return Err(PreUpgradeError::InsufficientSpace {
            required: required_bytes,
            available,
        });
    }
    Ok(())
}

/// Create `<spec.root>/backups/<spec.label>/` once (idempotent).
///
/// Requires a [`MigrateLock`] for `spec.root` so the "stop writers, acquire lock, then snapshot"
/// contract is enforced by the type system (F12).
/// - If the live SQLite DB is already at `>= skip_if_user_version_at_least`, returns
///   `Ok(BackupOutcome::SkippedUpToDate)` without touching or failing on an old snapshot (F1).
/// - If `manifest.json` exists and passes full read-only integrity verification -> `Ok(BackupOutcome::AlreadyExists)`.
/// - If `manifest.json` exists but is corrupt, truncated, missing a listed file, or fails checksum ->
///   `Err(PreUpgradeError::CorruptBackup)` WITHOUT deleting or overwriting the backup directory.
/// - If `manifest.json` does not exist -> redoes any incomplete backup cleanly, writing `manifest.json` last.
pub fn create_pre_upgrade_backup(
    spec: &BackupSpec,
    lock: &MigrateLock,
) -> Result<BackupOutcome, PreUpgradeError> {
    create_pre_upgrade_backup_inner(
        spec,
        lock,
        None,
        None,
        SQLITE_BACKUP_CONTENTION_TIMEOUT,
        #[cfg(test)]
        None,
    )
}

/// Fault-injection test entry point (`fault-injection` feature only).
#[cfg(feature = "fault-injection")]
pub fn create_pre_upgrade_backup_with_hooks(
    spec: &BackupSpec,
    lock: &MigrateLock,
    fault: Option<BackupFault>,
    available_space_override: Option<u64>,
) -> Result<BackupOutcome, PreUpgradeError> {
    create_pre_upgrade_backup_inner(
        spec,
        lock,
        fault,
        available_space_override,
        SQLITE_BACKUP_CONTENTION_TIMEOUT,
        #[cfg(test)]
        None,
    )
}

fn validate_backup_name(name: &str) -> Result<(), PreUpgradeError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
    {
        return Err(PreUpgradeError::InvalidBackupName(name.to_owned()));
    }
    Ok(())
}

fn check_free_space_at(
    path: &Path,
    required: u64,
    available_space_override: Option<u64>,
    #[cfg(test)] observed_space_probe: Option<&mut PathBuf>,
) -> Result<(), PreUpgradeError> {
    #[cfg(test)]
    if let Some(slot) = observed_space_probe {
        *slot = path.to_path_buf();
    }
    check_free_space(path, required, available_space_override)
}

fn create_pre_upgrade_backup_inner(
    spec: &BackupSpec,
    lock: &MigrateLock,
    #[cfg(feature = "fault-injection")] fault: Option<BackupFault>,
    #[cfg(not(feature = "fault-injection"))] _fault: Option<()>,
    available_space_override: Option<u64>,
    sqlite_contention_timeout: Duration,
    #[cfg(test)] observed_space_probe: Option<&mut PathBuf>,
) -> Result<BackupOutcome, PreUpgradeError> {
    validate_backup_name(&spec.label)?;
    let canonical_root = resolve_data_root(&spec.root)?;
    if !lock.is_for_root(&canonical_root) {
        return Err(PreUpgradeError::CorruptBackup(
            "migrate lock does not match the backup data root".to_owned(),
        ));
    }
    let mut canonical_spec = spec.clone();
    canonical_spec.root = canonical_root.clone();
    let spec = &canonical_spec;

    let backups_root = spec.root.join("backups");
    let backup_dir = backups_root.join(&spec.label);

    check_declared_entries(spec)?;

    // Inspect source SQLite DB version first (refuses symlinked/non-regular DBs before any mutation).
    let (source_db_present, source_user_version) = inspect_source_sqlite_version(spec)?;

    // F1: When the live DB is already at or above the target schema version, skip inspecting
    // or creating the old pre-upgrade snapshot so a pruned/damaged snapshot never bricks startup
    // (unless `allow_target_version_backup` is set for a target-version DB with pending work).
    if let (Some(min_ver), Some(actual_ver)) =
        (spec.skip_if_user_version_at_least, source_user_version)
        && (actual_ver > min_ver || (actual_ver == min_ver && !spec.allow_target_version_backup))
    {
        return Ok(BackupOutcome::SkippedUpToDate {
            user_version: actual_ver,
        });
    }

    // M1 + B2 + A2 + N1 + N2 + N4:
    // - For non-version-gated specs (worker), once `manifest.json` exists we parse it, warn if
    //   any listed file is missing/invalid, and return `AlreadyExists` without re-hashing every
    //   file on every startup (N2). Full SHA-256 verification happens in `restore_backup`.
    //   An empty manifest is also the normal fresh-install state on workers (N1).
    // - For version-gated specs (server, live DB < min_ver or absent), verify the existing
    //   snapshot read-only, enforce the empty-manifest guard (A2/N1), and if the live DB
    //   differs from the snapshot (e.g. re-upgrade after rollback + new 3.x writes, N4),
    //   archive the old snapshot under `<label>-<n>` and take a fresh snapshot.
    let mut archive_stale = false;
    if spec.skip_if_user_version_at_least.is_none() {
        if let Some(existing_manifest) =
            inspect_existing_backup_manifest_only(&spec.root, &spec.label)?
        {
            // Without a schema version there is no telling a new upgrade attempt from a
            // restart, except this: once the snapshot was restored, what ran after the
            // rollback may have written newer files (a new worker key, new account IDs), so
            // this attempt needs its own snapshot. The old one is kept under `<label>-<n>`.
            if manifest_matches_scope(spec, &existing_manifest)
                && !restored_stamp_path(&backups_root, &spec.label).exists()
            {
                return Ok(BackupOutcome::AlreadyExists);
            }
            archive_stale = true;
        }
    } else if let ExistingBackupState::Valid(existing_manifest) =
        inspect_existing_backup_readonly(&spec.root, &spec.label)?
    {
        // A2 + N1: An empty fresh-install manifest cannot protect an existing pre-upgrade
        // database on version-gated specs (server).
        if existing_manifest.files.is_empty()
            && !existing_manifest.source_db_present
            && source_db_present
        {
            // A blank database holds nothing to protect: it is what a first start leaves when
            // it stops before its schema commits, and the retry must not fail on it.
            if source_user_version == Some(0)
                && !source_db_has_tables(spec)?
                && manifest_matches_scope(spec, &existing_manifest)
            {
                return Ok(BackupOutcome::AlreadyExists);
            }
            return Err(PreUpgradeError::CorruptBackup(format!(
                "existing backup manifest '{}' is empty and cannot protect an existing database; delete the empty backups/{} folder and retry",
                spec.label, spec.label
            )));
        }
        // Round 6 + Round 9 (Major, pre_upgrade.rs:1417 + Arch Minor): When retrying a partial
        // upgrade after the target schema version already committed (e.g. schema 23 committed,
        // credential conversion failed, so live DB is at `>= min_ver` with pending plaintext),
        // keep the original verified pre-upgrade (`< min_ver`) snapshot under `spec.label`
        // instead of archiving it and replacing `pre-4.0.0` with a v23 intermediate state.
        // If the retry switches scope (`database-only` <-> `data-dir`), refuse fail-closed and
        // direct the operator to retry in the original mode or restore `spec.label` first, so
        // `pre-4.0.0` always stays the original pre-23 rollback point.
        let is_pre_upgrade_conversion_retry =
            matches!(
                (
                    spec.skip_if_user_version_at_least,
                    source_user_version,
                    existing_manifest.source_user_version,
                ),
                (Some(min_ver), Some(live_ver), Some(snap_ver))
                    if live_ver >= min_ver && snap_ver < min_ver
            ) && snapshot_protects_live_db(spec, &backup_dir, &existing_manifest)?;

        // File-mode (`database-only`) and folder-mode (`data-dir`) snapshots must not substitute
        // for each other in either direction. For databases not yet upgraded, archive the
        // existing snapshot under `<label>-<n>` and take a fresh snapshot matching the requested
        // scope.
        if !manifest_matches_scope(spec, &existing_manifest) {
            if is_pre_upgrade_conversion_retry {
                let existing_scope = existing_manifest.scope.unwrap_or(match spec.scope() {
                    BackupScope::DataDir => BackupScope::DatabaseOnly,
                    BackupScope::DatabaseOnly => BackupScope::DataDir,
                });
                let retry_hint = match existing_scope {
                    BackupScope::DataDir => {
                        "normal server startup or 'cashpilot-store-server compat upgrade --data-dir <dir>'"
                    }
                    BackupScope::DatabaseOnly => {
                        "'cashpilot-store-server upgrade --database <path>'"
                    }
                };
                return Err(PreUpgradeError::ScopeSwitchRefused(format!(
                    "existing backups/{} holds the verified pre-upgrade (schema v{}) '{}' rollback snapshot; cannot switch to '{}' while retrying a partial upgrade — retry with {retry_hint}, or restore '{}' first",
                    spec.label,
                    existing_manifest.source_user_version.unwrap_or_default(),
                    existing_scope.as_str(),
                    spec.scope().as_str(),
                    spec.label
                )));
            }
            archive_stale = true;
        } else if is_pre_upgrade_conversion_retry {
            return Ok(BackupOutcome::AlreadyExists);
        } else if source_db_present
            && !live_db_matches_snapshot(spec, &backup_dir, &existing_manifest)?
        {
            // N4: If a pre-upgrade live DB differs from the existing snapshot (e.g. after a
            // rollback followed by new 3.x writes), preserve the old snapshot under a new label
            // and take a fresh snapshot so the new rows are protected.
            archive_stale = true;
        } else {
            return Ok(BackupOutcome::AlreadyExists);
        }
    }

    // Collect and validate all source entries BEFORE creating directories or copying files (A3, A5).
    let entries = list_checked_entries(spec)?;

    // Preflight free-space check on the filesystem where the backup will be written (§5.1 item 2).
    let required = estimate_backup_bytes(spec)?;
    let space_probe = free_space_probe_path(&backup_dir, &backups_root, &spec.root);
    check_free_space_at(
        space_probe,
        required,
        available_space_override,
        #[cfg(test)]
        observed_space_probe,
    )?;

    if archive_stale {
        archive_stale_backup(&backups_root, &backup_dir, &spec.label)?;
    } else if backup_dir.exists() {
        // Clean any incomplete backup left without a manifest.
        fs::remove_dir_all(&backup_dir)?;
    }
    fs::create_dir_all(&backups_root)?;
    set_unix_mode(&backups_root, 0o700)?;
    fs::create_dir_all(&backup_dir)?;
    set_unix_mode(&backup_dir, 0o700)?;

    let (_, total_bytes) = write_payload_and_manifest(
        spec,
        &entries,
        &backup_dir,
        (source_db_present, source_user_version),
        true,
        #[cfg(feature = "fault-injection")]
        fault,
        sqlite_contention_timeout,
    )?;
    // Only once the fresh snapshot is published: a crash before this archives it once more.
    remove_sidecar_strict(&restored_stamp_path(&backups_root, &spec.label))?;
    sync_dir(&backups_root)?;
    sync_dir(&spec.root)?;

    Ok(BackupOutcome::Created {
        files_backed_up: entries.len(),
        bytes: total_bytes,
    })
}

/// Before any SQLite open: refuse reserved sidecar file names (the rule restore uses) and
/// declared databases with unrecoverable data beside them.
fn check_declared_entries(spec: &BackupSpec) -> Result<(), PreUpgradeError> {
    let declared_sqlite_files: Vec<&str> = spec
        .entries
        .iter()
        .filter_map(|kind| match kind {
            EntryKind::SqliteFile(rel) => Some(rel.as_str()),
            _ => None,
        })
        .collect();
    for kind in &spec.entries {
        match kind {
            EntryKind::SqliteFile(rel) => {
                validate_relative_key(rel)?;
                reject_known_sqlite_sidecar_for_backup(rel, &declared_sqlite_files)?;
                ensure_source_parents_safe(&spec.root, rel)?;
                check_database_recoverable(&spec.root.join(rel))?;
            }
            EntryKind::PlainFile(rel) => {
                validate_relative_key(rel)?;
                reject_known_sqlite_sidecar_for_backup(rel, &declared_sqlite_files)?;
            }
            EntryKind::Folder { .. } => {}
        }
    }
    Ok(())
}

/// Every entry `spec` selects, listed and checked before anything is copied or opened. A
/// known database the folder walk found gets the same check as a declared one.
fn list_checked_entries(spec: &BackupSpec) -> Result<Vec<CollectedEntry>, PreUpgradeError> {
    let entries = collect_spec_entries(spec)?;
    for entry in &entries {
        if !entry.is_sqlite && is_known_sqlite_name(&entry.rel_key) {
            check_database_recoverable(&entry.abs_path)?;
        }
    }
    Ok(entries)
}

/// Copy `entries` into the existing, empty `backup_dir`, sync them and their folders, and
/// write `manifest.json` last. `hash_source_db` also checkpoints and hashes the live
/// database, which only a retry that compares it with the snapshot needs.
fn write_payload_and_manifest(
    spec: &BackupSpec,
    entries: &[CollectedEntry],
    backup_dir: &Path,
    (source_db_present, source_user_version): (bool, Option<i32>),
    hash_source_db: bool,
    #[cfg(feature = "fault-injection")] fault: Option<BackupFault>,
    sqlite_contention_timeout: Duration,
) -> Result<(BackupManifest, u64), PreUpgradeError> {
    let mut files_map = BTreeMap::new();
    let mut sqlite_files = Vec::new();
    let mut source_db_sha256: Option<String> = None;
    let mut source_db_hashed = false;
    let mut created_dirs = BTreeSet::new();
    created_dirs.insert(backup_dir.to_path_buf());
    let mut total_bytes: u64 = 0;

    for (idx, entry) in entries.iter().enumerate() {
        #[cfg(feature = "fault-injection")]
        if fault == Some(BackupFault::MidCopy) && idx > 0 {
            return Err(PreUpgradeError::Interrupted);
        }
        #[cfg(not(feature = "fault-injection"))]
        let _ = idx;

        let dest = backup_dir.join(&entry.rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
            let mut cur = parent;
            while cur != backup_dir && cur.starts_with(backup_dir) {
                created_dirs.insert(cur.to_path_buf());
                let Some(next) = cur.parent() else {
                    break;
                };
                cur = next;
            }
        }
        if entry.is_sqlite {
            if hash_source_db && !source_db_hashed {
                // Only the first SQLite entry (the live DB) is hashed. A busy checkpoint records
                // `None`: the hash could miss WAL frames, so it cannot prove a later DB unchanged.
                source_db_hashed = true;
                source_db_sha256 = checkpoint_and_hash_sqlite(&entry.abs_path)?
                    .map(|(live_raw_sha, _)| live_raw_sha);
            }
            sqlite_backup_file_synced_with_timeout(
                &entry.abs_path,
                &dest,
                sqlite_contention_timeout,
            )?;
            sqlite_files.push(entry.rel_key.clone());
        } else if is_known_sqlite_name(&entry.rel_key) {
            // A second file with a known database name, found by a folder walk. The walk
            // skips its sidecars, so copy it through SQLite to take any committed WAL frames
            // with it, and list it so restore removes its sidecars too. A file SQLite cannot
            // read as a database, because its header is not SQLite's, is copied as it is. Any
            // other failure (an unreadable WAL, I/O, corruption) stops the backup: a plain copy
            // would drop the committed rows in the WAL and still verify.
            if let Err(err) = sqlite_backup_file_synced_with_timeout(
                &entry.abs_path,
                &dest,
                sqlite_contention_timeout,
            ) {
                let _ = fs::remove_file(&dest);
                if has_sqlite_header(&entry.abs_path)? {
                    return Err(err);
                }
                eprintln!(
                    "cashpilot-backup: warning: '{}' is not a readable database ({err}); copying it as a plain file",
                    entry.rel_key
                );
                copy_file_synced(&entry.abs_path, &dest, Some(0o600))?;
            }
            sqlite_files.push(entry.rel_key.clone());
        } else {
            copy_file_synced(&entry.abs_path, &dest, Some(0o600))?;
        }
        let (digest, len) = sha256_file(&dest)?;
        total_bytes = total_bytes.saturating_add(len);
        files_map.insert(entry.rel_key.clone(), digest);
    }

    #[cfg(feature = "fault-injection")]
    if fault == Some(BackupFault::BeforeManifest) {
        return Err(PreUpgradeError::Interrupted);
    }

    // N8: fsync every created parent dir BEFORE writing manifest.json.
    for dir in &created_dirs {
        sync_dir(dir)?;
    }

    let manifest = BackupManifest {
        version: BACKUP_MANIFEST_VERSION,
        name: spec.label.clone(),
        source_app_version: spec.source_app_version.clone(),
        files: files_map,
        sqlite_files,
        source_db_present,
        source_user_version,
        source_db_sha256,
        scope: Some(spec.scope()),
        role: spec.role,
    };
    write_manifest(backup_dir, &manifest)?;
    Ok((manifest, total_bytes))
}

/// Whether [`copy_data_root_into`] could read everything `spec` selects: it lists the same
/// paths with the same checks, and opens every file. It writes nothing and does not open a
/// database, so a program that still uses the folder is not disturbed. The error names the
/// file.
pub fn check_source_readable(spec: &BackupSpec) -> Result<(), PreUpgradeError> {
    check_declared_entries(spec)?;
    for entry in list_checked_entries(spec)? {
        let read = File::open(&entry.abs_path).and_then(|mut f| f.read(&mut [0u8; 1]));
        match read {
            Ok(_) => {}
            // A running program removed it since the listing.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(PreUpgradeError::Io(io::Error::new(
                    e.kind(),
                    format!("cannot read {}: {e}", entry.abs_path.display()),
                )));
            }
        }
    }
    Ok(())
}

/// Every database a copy of `spec` takes through SQLite, by its path. An empty one holds
/// nothing and is left out.
pub fn databases_in(spec: &BackupSpec) -> Result<Vec<PathBuf>, PreUpgradeError> {
    Ok(list_checked_entries(spec)?
        .into_iter()
        .filter(|entry| entry.is_sqlite || is_known_sqlite_name(&entry.rel_key))
        .map(|entry| entry.abs_path)
        .filter(|path| fs::metadata(path).is_ok_and(|meta| meta.len() > 0))
        .collect())
}

/// Copy the data root `spec.root` into a new folder `<dest_root>/backups/<spec.label>`, for a
/// caller that checks the copy in `dest_root` before it moves it to its final place.
///
/// Unlike [`create_pre_upgrade_backup`] it never reads, archives or replaces an existing
/// backup, and it does not checkpoint the live database. The database goes through the
/// SQLite backup API, so the copy holds one committed state, whatever its WAL or journal
/// looks like. `dest_root` must exist and must not already hold a copy of that name.
///
/// The caller stops every old writer first, and holds the locks of the files that must
/// agree with each other from before this call: every path is listed before the first one
/// is copied.
pub fn copy_data_root_into(
    spec: &BackupSpec,
    lock: &MigrateLock,
    dest_root: &Path,
) -> Result<BackupManifest, PreUpgradeError> {
    copy_data_root_into_inner(
        spec,
        lock,
        dest_root,
        &mut || {},
        #[cfg(feature = "fault-injection")]
        None,
    )
}

/// [`copy_data_root_into`] that runs `after_listing` between the listing and the first copy
/// (`fault-injection` feature only).
#[cfg(feature = "fault-injection")]
pub fn copy_data_root_into_with_hooks(
    spec: &BackupSpec,
    lock: &MigrateLock,
    dest_root: &Path,
    after_listing: &mut dyn FnMut(),
    fault: Option<BackupFault>,
) -> Result<BackupManifest, PreUpgradeError> {
    copy_data_root_into_inner(spec, lock, dest_root, after_listing, fault)
}

fn copy_data_root_into_inner(
    spec: &BackupSpec,
    lock: &MigrateLock,
    dest_root: &Path,
    after_listing: &mut dyn FnMut(),
    #[cfg(feature = "fault-injection")] fault: Option<BackupFault>,
) -> Result<BackupManifest, PreUpgradeError> {
    validate_backup_name(&spec.label)?;
    let canonical_root = resolve_data_root(&spec.root)?;
    if !lock.is_for_root(&canonical_root) {
        return Err(PreUpgradeError::CorruptBackup(
            "migrate lock does not match the backup data root".to_owned(),
        ));
    }
    let mut spec = spec.clone();
    spec.root = canonical_root;
    let spec = &spec;

    check_declared_entries(spec)?;
    let source = inspect_source_sqlite_version(spec)?;
    check_free_space(dest_root, estimate_backup_bytes(spec)?, None)?;
    let entries = list_checked_entries(spec)?;
    after_listing();

    let backups = dest_root.join("backups");
    match fs::create_dir(&backups) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
        _ => set_unix_mode(&backups, 0o700)?,
    }
    let folder = backups.join(&spec.label);
    fs::create_dir(&folder)?;
    set_unix_mode(&folder, 0o700)?;
    let (manifest, _) = write_payload_and_manifest(
        spec,
        &entries,
        &folder,
        source,
        false,
        #[cfg(feature = "fault-injection")]
        fault,
        SQLITE_BACKUP_CONTENTION_TIMEOUT,
    )?;
    sync_dir(&backups)?;
    sync_dir(dest_root)?;
    Ok(manifest)
}

/// Every path whose content differs between two copies made by the same method, or that
/// only one of them holds, except those `ignore` names. Empty means the copies hold the
/// same data. This reads the manifests only: check the files against them first.
pub fn changed_paths(
    a: &BackupManifest,
    b: &BackupManifest,
    ignore: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let is_db = |m: &BackupManifest, rel: &String| m.sqlite_files.contains(rel);
    a.files
        .keys()
        .chain(b.files.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|rel| !ignore(rel))
        .filter(|rel| a.files.get(*rel) != b.files.get(*rel) || is_db(a, rel) != is_db(b, rel))
        .cloned()
        .collect()
}

/// Copy the committed state of the database `src` to the new file `dest`, as every backup
/// does. It reads through its own connection, so it also works while another connection of
/// this process holds the writer lock on `src`.
pub fn copy_database(src: &Path, dest: &Path) -> Result<(), PreUpgradeError> {
    sqlite_backup_file_synced_with_timeout(src, dest, SQLITE_BACKUP_CONTENTION_TIMEOUT)
}

/// Whether two copies made by [`copy_database`] (or a backup) hold the same database: the same
/// valid page image, except for the change counter and its echo, the "version valid for"
/// number. A switch of the journal mode raises both and changes no data.
pub fn same_database_copy(a: &Path, b: &Path) -> Result<bool, PreUpgradeError> {
    let (mut a, a_header) = open_database_copy(a)?;
    let (mut b, b_header) = open_database_copy(b)?;
    if a_header != b_header {
        return Ok(false);
    }
    let (mut left, mut right) = ([0u8; 65536], [0u8; 65536]);
    loop {
        let n = read_full(&mut a, &mut left)?;
        let m = read_full(&mut b, &mut right)?;
        if left[..n] != right[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

/// Open a database copy past its header, and return that header without the two counters.
/// A file that is not exactly the pages its header counts is an error, never "equal".
fn open_database_copy(path: &Path) -> Result<(File, [u8; 100]), PreUpgradeError> {
    let damaged = |why: &str| {
        PreUpgradeError::CorruptBackup(format!("the database copy {} {why}", path.display()))
    };
    let mut file = File::open(path)?;
    let mut header = [0u8; 100];
    if read_full(&mut file, &mut header)? < header.len() || &header[..16] != b"SQLite format 3\0" {
        return Err(damaged("does not start with a SQLite header"));
    }
    let word = |at: usize| {
        u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };
    let page_size = match u16::from_be_bytes([header[16], header[17]]) {
        1 => 65536u64,
        n => u64::from(n),
    };
    if word(24) != word(92) || file.metadata()?.len() != u64::from(word(28)) * page_size {
        return Err(damaged("is not as long as its header says"));
    }
    header[24..28].fill(0);
    header[92..96].fill(0);
    Ok((file, header))
}

/// Fill `buf` as far as the file goes, and return how much was read.
fn read_full(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut len = 0;
    while len < buf.len() {
        match file.read(&mut buf[len..])? {
            0 => break,
            n => len += n,
        }
    }
    Ok(len)
}

fn inspect_existing_backup_manifest_only(
    root: &Path,
    backup_name: &str,
) -> Result<Option<BackupManifest>, PreUpgradeError> {
    let backups_root = root.join("backups");
    match fs::symlink_metadata(&backups_root) {
        Ok(m) if is_symlink_or_reparse(&m) || !m.is_dir() => {
            return Err(PreUpgradeError::CorruptBackup(
                "backups path must be a regular directory, not a symlink".to_owned(),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(PreUpgradeError::Io(e)),
    }
    let backup_dir = backups_root.join(backup_name);
    match fs::symlink_metadata(&backup_dir) {
        Ok(m) if is_symlink_or_reparse(&m) || !m.is_dir() => {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "backup path '{backup_name}' must be a regular directory, not a symlink"
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(PreUpgradeError::Io(e)),
    }
    if let (Some(root_id), Some(bdir_id)) = (
        file_identity_no_follow(root),
        file_identity_no_follow(&backup_dir),
    ) && root_id == bdir_id
    {
        return Err(PreUpgradeError::CorruptBackup(
            "backup directory aliases data root".to_owned(),
        ));
    }
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);
    match fs::symlink_metadata(&manifest_path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(PreUpgradeError::Io(e)),
        Ok(m) if is_symlink_or_reparse(&m) || !m.is_file() => {
            return Err(PreUpgradeError::CorruptBackup(
                "manifest.json must be a regular file, not a symlink".to_owned(),
            ));
        }
        Ok(_) => {}
    }
    let manifest = read_manifest(&backup_dir, backup_name)?;
    for rel_key in manifest.files.keys() {
        if let Err(err) = validate_existing_file_under(&backup_dir, rel_key) {
            eprintln!(
                "cashpilot-backup: warning: existing backup '{backup_name}' has missing or invalid file '{rel_key}': {err}"
            );
        }
    }
    Ok(Some(manifest))
}

fn live_db_matches_snapshot(
    spec: &BackupSpec,
    backup_dir: &Path,
    existing_manifest: &BackupManifest,
) -> Result<bool, PreUpgradeError> {
    let Some(db_rel) = spec.entries.iter().find_map(|kind| match kind {
        EntryKind::SqliteFile(rel) => Some(rel.as_str()),
        _ => None,
    }) else {
        return Ok(true);
    };
    let Some(expected_sha) = existing_manifest.files.get(db_rel) else {
        return Ok(false);
    };
    let live_db = spec.root.join(db_rel);
    // A busy checkpoint leaves WAL frames out of the hash, so nothing can prove the DB unchanged.
    let Some((live_raw_sha, live_norm_sha)) = checkpoint_and_hash_sqlite(&live_db)? else {
        return Ok(false);
    };
    // Primary check: compare the checkpointed live DB directly against the recorded raw SHA-256
    // captured right before the backup copy (immune to SQLite backup-API header resets such as
    // schema cookie bytes 40-43).
    if existing_manifest.source_db_sha256.as_deref() == Some(live_raw_sha.as_str()) {
        return Ok(true);
    }
    // Rollback without new writes: `restore_backup` copied the snapshot bytes verbatim back to
    // the live DB path, so its raw hash matches the snapshot's recorded hash in `files`.
    if &live_raw_sha == expected_sha {
        return Ok(true);
    }
    // Last fallback, for every manifest: compare with the header bytes that hold no row or
    // schema data zeroed. It covers manifests written before `source_db_sha256` existed, and a
    // restored snapshot whose header SQLite has since rewritten (for example the switch to WAL
    // mode, bytes 18-19, before a refused upgrade).
    let backup_db = backup_dir.join(db_rel);
    let backup_norm_sha = sha256_sqlite_normalized(&backup_db)?;
    Ok(live_norm_sha == backup_norm_sha)
}

/// Move the old snapshot to `<label>-<n>` with its manifest unchanged: the reader accepts
/// `<label>` inside a numbered folder, and rewriting would apply the current writer's rules to
/// a manifest an older build wrote.
fn archive_stale_backup(
    backups_root: &Path,
    backup_dir: &Path,
    label: &str,
) -> Result<(), PreUpgradeError> {
    for n in 1u64.. {
        let archived_dir = backups_root.join(format!("{label}-{n}"));
        match fs::symlink_metadata(&archived_dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::rename(backup_dir, &archived_dir)?;
                sync_dir(backups_root)?;
                return Ok(());
            }
            Ok(_) => continue,
            Err(e) => return Err(PreUpgradeError::Io(e)),
        }
    }
    Err(PreUpgradeError::CorruptBackup(format!(
        "exhausted archive labels for stale backup '{label}'"
    )))
}

/// How long a checkpoint waits for other connections. Unit tests use a short wait.
const CHECKPOINT_BUSY_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(5)
};

/// Checkpoint the DB, then return its raw and normalized SHA-256. Returns `None` when the
/// checkpoint is busy or incomplete: the main file may then lack committed WAL frames, so its
/// hash cannot stand for the DB's content.
fn checkpoint_and_hash_sqlite(path: &Path) -> Result<Option<(String, String)>, PreUpgradeError> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    conn.busy_timeout(CHECKPOINT_BUSY_TIMEOUT)?;
    let (busy, log, checkpointed): (i64, i64, i64) =
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    conn.close().map_err(|(_, e)| PreUpgradeError::Sqlite(e))?;
    if busy != 0 || log != checkpointed {
        return Ok(None);
    }
    let (raw_sha, _) = sha256_file(path)?;
    let norm_sha = sha256_sqlite_normalized(path)?;
    Ok(Some((raw_sha, norm_sha)))
}

fn sha256_sqlite_normalized(path: &Path) -> Result<String, PreUpgradeError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut header = [0u8; 100];
    let mut header_len = 0usize;
    while header_len < header.len() {
        let n = file.read(&mut header[header_len..])?;
        if n == 0 {
            break;
        }
        header_len += n;
    }
    if header_len == 100 && &header[..16] == b"SQLite format 3\0" {
        // Ignore header bytes that SQLite updates when running the backup API and converting
        // WAL -> DELETE mode (write/read format versions, file change counter, schema cookie,
        // version-valid-for, SQLite version).
        header[18..20].fill(0);
        header[24..28].fill(0);
        header[40..44].fill(0);
        header[92..100].fill(0);
    }
    hasher.update(&header[..header_len]);
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// Open a live database to read it. It is opened for writing, so that a hot rollback journal
/// is rolled back first. The last connection that closes normally moves the WAL into the main
/// file and removes it; here a WAL that holds something stays as it is.
fn open_live_database(path: &Path) -> Result<Connection, PreUpgradeError> {
    let has_wal = fs::symlink_metadata(path_with_suffix(path, "-wal")).is_ok_and(|m| m.len() > 0);
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    if has_wal {
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    }
    Ok(conn)
}

fn inspect_source_sqlite_version(
    spec: &BackupSpec,
) -> Result<(bool, Option<i32>), PreUpgradeError> {
    for kind in &spec.entries {
        if let EntryKind::SqliteFile(rel) = kind {
            validate_relative_key(rel)?;
            ensure_source_parents_safe(&spec.root, rel)?;
            let abs = spec.root.join(rel);
            let meta = match fs::symlink_metadata(&abs) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((false, None)),
                Err(e) => return Err(PreUpgradeError::Io(e)),
            };
            if is_symlink_or_reparse(&meta) || !meta.is_file() {
                return Err(PreUpgradeError::CorruptBackup(format!(
                    "refusing symlinked or non-regular database file: {rel}"
                )));
            }
            let conn = open_live_database(&abs)?;
            conn.busy_timeout(Duration::from_secs(5))?;
            let uv: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            return Ok((true, Some(uv)));
        }
    }
    Ok((false, None))
}

/// True when the existing manifest's scope matches what `spec` requests so file-mode
/// (`database-only`) and folder-mode (`data-dir`) snapshots do not substitute for each other.
fn manifest_matches_scope(spec: &BackupSpec, existing: &BackupManifest) -> bool {
    let requested = spec.scope();
    match existing.scope {
        Some(recorded) => recorded == requested,
        None => {
            // Legacy manifests written before `scope` was recorded could come from either
            // file-mode (`database-only`) or folder-mode (`data-dir`) backups, so never assume
            // a scope-less manifest is full-folder. Infer scope from the manifest's file list:
            // - `data-dir` matches an empty fresh-install manifest (`files` empty and no source
            //   DB, which is handled separately by the server empty-manifest guard and keeps
            //   fresh-install worker manifests valid) or a manifest listing at least one
            //   non-SQLite file (keeping legacy worker and folder snapshots intact while
            //   rejecting legacy DB-only snapshots).
            // - `database-only` matches only when every listed file is one of the spec's SQLite
            //   entries.
            let spec_sqlite: BTreeSet<&str> = spec
                .entries
                .iter()
                .filter_map(|e| match e {
                    EntryKind::SqliteFile(rel) => Some(rel.as_str()),
                    _ => None,
                })
                .collect();
            match requested {
                BackupScope::DataDir => {
                    (existing.files.is_empty() && !existing.source_db_present)
                        || existing
                            .files
                            .keys()
                            .any(|k| !spec_sqlite.contains(k.as_str()))
                }
                BackupScope::DatabaseOnly => existing
                    .files
                    .keys()
                    .all(|k| spec_sqlite.contains(k.as_str())),
            }
        }
    }
}

/// True when an older (`< min_ver`) snapshot actually protects the selected live database:
/// it must contain the spec's primary database file and, when the live database has tables,
/// the snapshot database must also have tables (so a table-free v0 snapshot left by an
/// interrupted first start is treated as stale rather than reused for a populated v23 DB).
fn snapshot_protects_live_db(
    spec: &BackupSpec,
    backup_dir: &Path,
    existing_manifest: &BackupManifest,
) -> Result<bool, PreUpgradeError> {
    let Some(db_rel) = spec.entries.iter().find_map(|kind| match kind {
        EntryKind::SqliteFile(rel) => Some(rel.as_str()),
        _ => None,
    }) else {
        return Ok(false);
    };
    if !existing_manifest.source_db_present || !existing_manifest.files.contains_key(db_rel) {
        return Ok(false);
    }
    if !source_db_has_tables(spec)? {
        return Ok(true);
    }
    let backup_db = backup_dir.join(db_rel);
    let uri = sqlite_immutable_ro_uri(&backup_db);
    let conn = Connection::open_with_flags(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    let tables: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
        [],
        |r| r.get(0),
    )?;
    Ok(tables > 0)
}

/// Build a SQLite `file:` URI with `mode=ro&immutable=1` so read-only snapshot inspection
/// never creates `-wal`/`-shm` sidecars in the backup folder.
fn sqlite_immutable_ro_uri(path: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut encoded = String::from("file:");
        for &b in path.as_os_str().as_bytes() {
            if b.is_ascii() && !matches!(b, b'%' | b'?' | b'#') && b != 0 {
                encoded.push(char::from(b));
            } else {
                encoded.push_str(&format!("%{b:02X}"));
            }
        }
        encoded.push_str("?mode=ro&immutable=1");
        encoded
    }
    #[cfg(not(unix))]
    {
        let raw = path.to_string_lossy();
        let mut encoded = String::with_capacity(raw.len() + 32);
        encoded.push_str("file:");
        #[cfg(windows)]
        let raw_owned = {
            let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
                format!(r"\\{unc}")
            } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
                rest.to_owned()
            } else {
                raw.into_owned()
            };
            stripped.replace('\\', "/")
        };
        #[cfg(windows)]
        let raw_str = raw_owned.as_str();
        #[cfg(not(windows))]
        let raw_str = raw.as_ref();
        for ch in raw_str.chars() {
            match ch {
                '%' => encoded.push_str("%25"),
                '?' => encoded.push_str("%3F"),
                '#' => encoded.push_str("%23"),
                _ => encoded.push(ch),
            }
        }
        encoded.push_str("?mode=ro&immutable=1");
        encoded
    }
}

/// True when the spec's primary database has at least one table. Called only once
/// [`inspect_source_sqlite_version`] found it as a regular file.
fn source_db_has_tables(spec: &BackupSpec) -> Result<bool, PreUpgradeError> {
    let Some(rel) = spec.entries.iter().find_map(|kind| match kind {
        EntryKind::SqliteFile(rel) => Some(rel),
        _ => None,
    }) else {
        return Ok(false);
    };
    let conn = open_live_database(&spec.root.join(rel))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    let tables: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
        [],
        |r| r.get(0),
    )?;
    Ok(tables > 0)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RestoreInProgressMarker {
    backup_name: String,
    manifest_sha256: String,
    /// The manifest files this restore leaves live. A retry must keep the same ones, or a file
    /// the first attempt already wrote (such as `.fernet_key`) would stay behind unreported.
    #[serde(default)]
    kept_live: Vec<String>,
    /// Service role bound to this recovery transaction so another binary cannot resume or clear
    /// an interrupted restore under different protections.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<BackupRole>,
}

/// Nearest existing directory where the backup will be written (`backup_dir`, then
/// `backups_root`, then `root`), so a separate mount at `/data/backups` is probed rather than
/// `/data`.
fn free_space_probe_path<'a>(
    backup_dir: &'a Path,
    backups_root: &'a Path,
    root: &'a Path,
) -> &'a Path {
    if backup_dir.exists() {
        backup_dir
    } else if backups_root.exists() {
        backups_root
    } else {
        root
    }
}

/// Verify that `manifest` records `expected` service role before any restore mutation.
/// Every role-less manifest is refused fail-closed.
fn verify_manifest_role(
    manifest: &BackupManifest,
    expected: BackupRole,
) -> Result<(), PreUpgradeError> {
    match manifest.role {
        Some(recorded) if recorded == expected => Ok(()),
        Some(recorded) => Err(PreUpgradeError::WrongRole(format!(
            "backup '{}' belongs to '{}' and cannot be restored by '{}'; run the matching cashpilot-{} binary",
            manifest.name,
            recorded.as_str(),
            expected.as_str(),
            recorded.as_str()
        ))),
        None => Err(PreUpgradeError::WrongRole(format!(
            "backup '{}' does not record a service role and cannot be restored by '{}'; refusing fail-closed",
            manifest.name,
            expected.as_str()
        ))),
    }
}

/// Restore `<root>/backups/<backup_name>` back into `<root>`.
/// Refuses while another process holds `<root>/.migrate.lock` (C1).
/// Uses tmp -> fsync -> remove SQLite sidecars -> rename -> fsync dir so a copy failure
/// never deletes the live WAL or corrupts live files (M2, M3).
pub fn restore_backup(root: &Path, backup_name: &str) -> Result<BackupManifest, PreUpgradeError> {
    restore_backup_inner(root, backup_name, &[], None, &[], false, true, None, None)
        .map(|r| r.manifest)
}

/// Restore like [`restore_backup`], but leave each manifest file named in `keep_live` (and,
/// for worker-role manifests only, [`WORKER_RESTORE_RECORD_FILENAME`] and the live Docker-state
/// records) as it is in the live data directory.
pub fn restore_backup_keeping_live(
    root: &Path,
    backup_name: &str,
    keep_live: &[&str],
) -> Result<RestoreReport, PreUpgradeError> {
    restore_backup_inner(
        root,
        backup_name,
        keep_live,
        None,
        &[],
        false,
        true,
        None,
        None,
    )
}

/// Restore like [`restore_backup_keeping_live`], and also leave live any manifest file for which
/// `keep_if(rel_key, backup_file_path)` returns `true` (evaluated under `.migrate.lock` after
/// full backup verification).
pub fn restore_backup_keeping_live_where<F>(
    root: &Path,
    backup_name: &str,
    keep_live: &[&str],
    keep_if: F,
) -> Result<RestoreReport, PreUpgradeError>
where
    F: Fn(&str, &Path) -> bool,
{
    restore_backup_inner(
        root,
        backup_name,
        keep_live,
        Some(&keep_if),
        &[],
        false,
        true,
        None,
        None,
    )
}

/// Restore a server backup like [`restore_backup_keeping_live_where`], binding both the verified
/// backup manifest and the `.restore-in-progress` recovery transaction to [`BackupRole::Server`].
/// Refuses worker snapshots and manifests whose server role cannot be proven.
pub fn restore_server_backup_keeping_live_where<F>(
    root: &Path,
    backup_name: &str,
    keep_live: &[&str],
    keep_if: F,
) -> Result<RestoreReport, PreUpgradeError>
where
    F: Fn(&str, &Path) -> bool,
{
    restore_backup_inner(
        root,
        backup_name,
        keep_live,
        Some(&keep_if),
        &[],
        false,
        true,
        Some(BackupRole::Server),
        None,
    )
}

/// Restore a worker backup like [`restore_backup`]. It binds the verified snapshot and recovery
/// transaction to [`BackupRole::Worker`], accepts verified empty fresh-install worker snapshots,
/// removes live worker identity files (`.worker_key`, `.worker_id`, `.node-accounts.db` and its
/// SQLite sidecars) that the snapshot does not hold, always removes [`WORKER_PIN_FILENAME`],
/// keeps the other [`WORKER_4_1_FILENAMES`] and the live Docker state records as they are,
/// and marks the snapshot as restored so the worker's next start takes a fresh snapshot.
pub fn restore_worker_backup(
    root: &Path,
    backup_name: &str,
) -> Result<RestoreReport, PreUpgradeError> {
    let remove_omitted = [WORKER_IDENTITY_FILENAMES, &[WORKER_PIN_FILENAME]].concat();
    restore_backup_inner(
        root,
        backup_name,
        // A 4.0 worker on the folder of a paired one copies these files too.
        WORKER_4_1_FILENAMES,
        None,
        &remove_omitted,
        true,
        false,
        Some(BackupRole::Worker),
        None,
    )
}

/// Make the next [`create_pre_upgrade_backup`] of `label`, for a spec without a schema version,
/// keep the current snapshot under `<label>-<n>` and take a fresh one, as after [`restore_worker_backup`].
/// The worker calls it when its live files changed in a way it did not write itself, such as a
/// 3.x worker run on the same `/data` without `restore-backup`. Without a `backups` folder there
/// is no snapshot to replace, and nothing is written.
pub fn mark_snapshot_stale(
    root: &Path,
    label: &str,
    lock: &MigrateLock,
) -> Result<(), PreUpgradeError> {
    let canonical_root = resolve_data_root(root)?;
    if !lock.is_for_root(&canonical_root) {
        return Err(PreUpgradeError::CorruptBackup(
            "migrate lock does not match the backup data root".to_owned(),
        ));
    }
    let backups_root = canonical_root.join("backups");
    match fs::symlink_metadata(&backups_root) {
        Ok(m) if is_symlink_or_reparse(&m) || !m.is_dir() => Err(PreUpgradeError::CorruptBackup(
            "backups path must be a regular directory, not a symlink".to_owned(),
        )),
        Ok(_) => {
            atomic_write_synced(&restored_stamp_path(&backups_root, label), b"", 0o600)?;
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(PreUpgradeError::Io(e)),
    }
}

/// Fault-injection test entry point for restore (`fault-injection` feature only).
#[cfg(feature = "fault-injection")]
pub fn restore_backup_with_fault(
    root: &Path,
    backup_name: &str,
    fault: Option<BackupFault>,
) -> Result<BackupManifest, PreUpgradeError> {
    restore_backup_inner(root, backup_name, &[], None, &[], false, true, None, fault)
        .map(|r| r.manifest)
}

type KeepLivePredicate<'a> = &'a dyn Fn(&str, &Path) -> bool;

#[allow(clippy::too_many_arguments)]
fn restore_backup_inner(
    root: &Path,
    backup_name: &str,
    keep_live: &[&str],
    keep_if: Option<KeepLivePredicate<'_>>,
    remove_omitted: &[&str],
    stamp_restored: bool,
    require_non_empty: bool,
    expected_role: Option<BackupRole>,
    #[cfg(feature = "fault-injection")] fault: Option<BackupFault>,
    #[cfg(not(feature = "fault-injection"))] _fault: Option<()>,
) -> Result<RestoreReport, PreUpgradeError> {
    validate_backup_name(backup_name)?;
    // F4: Canonicalize the data root once; refuse symlinks only below it.
    let canonical_root = resolve_data_root(root)?;
    let root = canonical_root.as_path();
    let _lock = MigrateLock::try_acquire(root)?;

    // Verify EVERY manifest path, symlink safety, sqlite_files metadata, and SHA-256
    // BEFORE modifying anything in root.
    let manifest = verify_backup_readonly(root, backup_name, require_non_empty)?;
    if let Some(role) = expected_role {
        verify_manifest_role(&manifest, role)?;
    }
    let backup_dir = root.join("backups").join(backup_name);
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);
    let (manifest_sha256, _) = sha256_file(&manifest_path)?;

    // A sidecar is never restored as an ordinary file: it would land next to a database it
    // was not captured with. Writers and restore share the same predicate.
    for rel_key in manifest.files.keys() {
        reject_known_sqlite_sidecar_for_restore(rel_key, &manifest.sqlite_files)?;
    }

    // Worker Docker-state records (`.restore_unfinished`, `.routed`, `.fence_gated_*`,
    // `.isolation_on`, `.proxied_*`) belong solely to worker backups; server and desktop
    // restores must never classify a manifest entry as live worker Docker state.
    let keep_worker_records = manifest.role == Some(BackupRole::Worker);

    // The live record is the only hold on a half-written Docker volume, and a worker `/data`
    // restore never rolls volumes back: it is always kept, whether or not the snapshot has one.
    // Fail closed when it cannot be kept as a plain file.
    if keep_worker_records {
        match fs::symlink_metadata(root.join(WORKER_RESTORE_RECORD_FILENAME)) {
            Ok(m) if !is_symlink_or_reparse(&m) && m.is_file() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Ok(_) | Err(_) => {
                return Err(PreUpgradeError::CorruptBackup(format!(
                    "the live {WORKER_RESTORE_RECORD_FILENAME} is not a readable regular file, so restore cannot keep the worker's holds on unfinished volume restores; make it a regular file (or remove it only after every service it lists is cleaned up) and retry"
                )));
            }
        }
    }

    // The manifest files left live: for worker restores, the worker's records of Docker state;
    // plus what the caller asked to keep by name, and any manifest file matched by the caller's
    // content filter. Neither is ever written from the snapshot.
    let kept_live: Vec<String> = manifest
        .files
        .keys()
        .filter(|k| {
            (keep_worker_records && is_live_docker_record(k))
                || keep_live.iter().any(|w| k.eq_ignore_ascii_case(w))
                || keep_if.is_some_and(|pred| pred(k, &backup_dir.join(k)))
        })
        .cloned()
        .collect();

    let sqlite_set: BTreeSet<&str> = manifest.sqlite_files.iter().map(String::as_str).collect();
    let is_sqlite_entry =
        |rel_key: &str| sqlite_set.contains(rel_key) || is_known_sqlite_name(rel_key);

    // A server restore promises to restore every verified SQLite database entry in the manifest;
    // refuse fail-closed if any keep-live rule would skip one.
    if manifest.role == Some(BackupRole::Server)
        && let Some(skipped_db) = kept_live.iter().find(|k| is_sqlite_entry(k))
    {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "server restore cannot skip database entry '{skipped_db}'"
        )));
    }

    // Refuse before creating directories or staging if any kept-live path traverses a symlinked
    // parent directory or is a symlink whose target chain would be created, replaced, or removed
    // by this restore (e.g. a dangling `.fernet_key` symlink pointing to a snapshot file `key.txt`
    // or a kept `.routed` symlink pointing to an omitted `.worker_key`).
    ensure_kept_live_symlinks_not_targeted_by_restore(
        root,
        keep_live,
        &manifest,
        &kept_live,
        remove_omitted,
        keep_worker_records,
    )?;

    // A10: If an earlier restore left `.restore-in-progress`, refuse any different backup
    // label, manifest generation, or set of kept files, so we never clear an interrupted
    // restore's marker and never leave a file the first attempt wrote but this one would skip.
    let marker_path = root.join(RESTORE_IN_PROGRESS_FILENAME);
    match fs::symlink_metadata(&marker_path) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.is_file() {
                return Err(PreUpgradeError::RestoreInProgress(marker_path));
            }
            let raw = fs::read(&marker_path)?;
            let matches = serde_json::from_slice::<RestoreInProgressMarker>(&raw).is_ok_and(|m| {
                m.backup_name == backup_name
                    && m.manifest_sha256 == manifest_sha256
                    && m.kept_live == kept_live
                    && m.role == expected_role
            });
            if !matches {
                return Err(PreUpgradeError::RestoreInProgress(marker_path));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(PreUpgradeError::Io(e)),
    }

    // A4 + F6: Validate EVERY destination path (and intermediate directories) BEFORE staging,
    // record any newly created ancestor dirs for fsync, and clean up any leftover `.restore.tmp`
    // for our target paths only.
    let mut created_ancestor_dirs = BTreeSet::new();
    let mut targets: Vec<(String, PathBuf, PathBuf, Option<FileIdentity>, bool)> =
        Vec::with_capacity(manifest.files.len());
    for rel_key in manifest.files.keys() {
        if kept_live.contains(rel_key) {
            continue;
        }
        let src = validate_existing_file_under(&backup_dir, rel_key)?;
        let (dest, parent_id) =
            ensure_restore_dest_safe(root, rel_key, true, Some(&mut created_ancestor_dirs))?;
        let tmp = restore_tmp_path(&dest);
        match fs::symlink_metadata(&tmp) {
            Ok(m) if !is_symlink_or_reparse(&m) && m.is_file() => {}
            Ok(_) => {
                return Err(PreUpgradeError::CorruptBackup(format!(
                    "unsafe symlink or non-file at restore staging path: {rel_key}"
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(PreUpgradeError::Io(e)),
        }
        let is_sqlite = is_sqlite_entry(rel_key);
        targets.push((rel_key.clone(), src, dest, parent_id, is_sqlite));
    }
    // A staging path must never be a destination of the same restore: removing the stale
    // staging file would then delete a live file this manifest restores.
    let dests: BTreeSet<&Path> = targets.iter().map(|t| t.2.as_path()).collect();
    for (rel_key, _, dest, _, _) in &targets {
        if dests.contains(restore_tmp_path(dest).as_path()) {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "manifest lists both '{rel_key}' and its restore staging path"
            )));
        }
    }
    // Validate any live files to remove because the snapshot omits them (e.g. 4.0 worker
    // identity files when restoring a snapshot that did not have them) BEFORE staging or
    // touching anything on disk. Refuse symlinks/non-regular files using the same safety checks.
    // Skip only exact manifest keys (and live Docker records) at preflight — never skip based
    // on pre-restore inode identity, because a separate hard link to a restored entry retains
    // the pre-restore inode after `fs::rename` replaces the manifest pathname. Post-rename
    // `restored_ids` distinguishes a genuine case-insensitive alias of a restored entry
    // from a separate hard link (and never includes kept-live records).
    let mut omitted_to_remove: Vec<(PathBuf, bool)> = Vec::new();
    for &rel_key in remove_omitted {
        if (manifest.files.contains_key(rel_key) && rel_key != WORKER_PIN_FILENAME)
            || (keep_worker_records && is_live_docker_record(rel_key))
        {
            continue;
        }
        let (dest, _) = ensure_restore_dest_safe(root, rel_key, false, None)?;
        let is_sqlite = is_known_sqlite_name(rel_key);
        if is_sqlite {
            for suffix in ["-wal", "-shm", "-journal"] {
                let sidecar = path_with_suffix(&dest, suffix);
                match fs::symlink_metadata(&sidecar) {
                    Ok(m) if !is_symlink_or_reparse(&m) && m.is_file() => {}
                    Ok(_) => {
                        return Err(PreUpgradeError::CorruptBackup(format!(
                            "unsafe symlink or non-file at omitted database sidecar for '{rel_key}'"
                        )));
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(PreUpgradeError::Io(e)),
                }
            }
        }
        omitted_to_remove.push((dest, is_sqlite));
    }

    // Only after every destination validated: clear leftover staging files for our targets.
    for (_, _, dest, _, _) in &targets {
        let tmp = restore_tmp_path(dest);
        if fs::symlink_metadata(&tmp).is_ok_and(|m| !is_symlink_or_reparse(&m) && m.is_file()) {
            let _ = fs::remove_file(&tmp);
        }
    }

    // Stage ALL files to exclusive *.restore.tmp files and fsync them BEFORE touching any live file or WAL (M2, M3).
    let mut staged: Vec<(String, PathBuf, PathBuf, Option<FileIdentity>, bool)> =
        Vec::with_capacity(targets.len());
    for (rel_key, src, dest, parent_id, is_sqlite) in targets {
        let tmp = restore_tmp_path(&dest);
        // The staged copy must still match the verified manifest digest, so a backup file
        // changed after the hash pass is never restored.
        let staged_ok = copy_file_synced_exclusive(&src, &tmp, 0o600)
            .map_err(PreUpgradeError::Io)
            .and_then(|()| {
                let (digest, _) = sha256_file(&tmp)?;
                if manifest.files.get(&rel_key) == Some(&digest) {
                    Ok(())
                } else {
                    Err(PreUpgradeError::CorruptBackup(format!(
                        "backup file '{rel_key}' changed after verification"
                    )))
                }
            });
        if let Err(err) = staged_ok {
            let _ = fs::remove_file(&tmp);
            for (_, prev_tmp, _, _, _) in &staged {
                let _ = fs::remove_file(prev_tmp);
            }
            return Err(err);
        }
        staged.push((rel_key, tmp, dest, parent_id, is_sqlite));

        // N4: fire RestoreMidCopy AFTER the SQLite file has been staged so the test proves
        // staging ran while the live WAL remained untouched and byte-equal.
        #[cfg(feature = "fault-injection")]
        if fault == Some(BackupFault::RestoreMidCopy) && is_sqlite {
            for (_, prev_tmp, _, _, _) in &staged {
                let _ = fs::remove_file(prev_tmp);
            }
            return Err(PreUpgradeError::Interrupted);
        }
    }

    // N3 + A10: Write a synced `.restore-in-progress` marker bound to `(backup_name, manifest_sha256, role)`.
    let marker_payload = serde_json::to_vec(&RestoreInProgressMarker {
        backup_name: backup_name.to_owned(),
        manifest_sha256,
        kept_live: kept_live.clone(),
        role: expected_role,
    })?;
    atomic_write_synced(&marker_path, &marker_payload, 0o600)?;
    // From here the live data may differ from what ran before, so the worker's next start takes
    // a fresh snapshot instead of trusting this one.
    if stamp_restored {
        for stamp in stamps_after_restore(&root.join("backups"), backup_name) {
            atomic_write_synced(&stamp, b"", 0o600)?;
        }
    }

    // N1 + N3: Remove SQLite sidecars (-wal, -shm, -journal) strictly (any error except NotFound
    // is fatal BEFORE renaming!), then fsync their parent dirs before the renames.
    let mut sidecar_dirs = BTreeSet::new();
    for (_, _, dest, _, is_sqlite) in &staged {
        if *is_sqlite {
            for suffix in ["-wal", "-shm", "-journal"] {
                let sidecar = path_with_suffix(dest, suffix);
                #[cfg(feature = "fault-injection")]
                if fault == Some(BackupFault::SidecarRemoveFailed) && suffix == "-wal" {
                    for (_, prev_tmp, _, _, _) in &staged {
                        let _ = fs::remove_file(prev_tmp);
                    }
                    return Err(PreUpgradeError::Io(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "failed to remove sidecar {}: injected fault",
                            sidecar.display()
                        ),
                    )));
                }
                if let Err(err) = remove_sidecar_strict(&sidecar) {
                    for (_, prev_tmp, _, _, _) in &staged {
                        let _ = fs::remove_file(prev_tmp);
                    }
                    return Err(PreUpgradeError::Io(err));
                }
            }
            if let Some(parent) = dest.parent() {
                sidecar_dirs.insert(parent.to_path_buf());
            }
        }
    }
    for dir in &sidecar_dirs {
        sync_dir(dir)?;
    }

    // K3: Fault point after sidecar removal and before renames to prove `.restore-in-progress`
    // was written and synced before the commit phase began.
    #[cfg(feature = "fault-injection")]
    if fault == Some(BackupFault::BeforeRestoreRenames) {
        return Err(PreUpgradeError::Interrupted);
    }

    // Commit phase: re-verify destination path safety and parent identity before each atomic rename.
    // Record each replaced destination's filesystem identity immediately after its rename so that on
    // case-insensitive filesystems a newly restored case-variant entry (e.g. `.WORKER_KEY`) is never
    // deleted by an omitted-identity removal (e.g. `.worker_key`), while aliases hard-linked to kept
    // live records (which are never renamed) are still removed.
    let mut synced_dirs = created_ancestor_dirs;
    let mut restored_ids: BTreeSet<FileIdentity> = BTreeSet::new();
    for (rel_key, tmp, dest, expected_parent_id, _) in staged {
        let (_, current_parent_id) = ensure_restore_dest_safe(root, &rel_key, false, None)?;
        if expected_parent_id.is_some() && current_parent_id != expected_parent_id {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "restore target directory changed before commit: {rel_key}"
            )));
        }
        fs::rename(&tmp, &dest)?;
        if let Some(id) = file_identity_no_follow(&dest) {
            restored_ids.insert(id);
        }
        if let Some(parent) = dest.parent() {
            synced_dirs.insert(parent.to_path_buf());
        }
    }
    // Remove omitted live identity files (and any SQLite sidecars) so the restored state matches
    // the snapshot's identity file set rather than keeping 4.0-created files.
    for (dest, is_sqlite) in &omitted_to_remove {
        if file_identity_no_follow(dest).is_some_and(|id| restored_ids.contains(&id)) {
            continue;
        }
        if *is_sqlite {
            for suffix in ["-wal", "-shm", "-journal"] {
                remove_sidecar_strict(&path_with_suffix(dest, suffix))?;
            }
        }
        remove_sidecar_strict(dest)?;
        if let Some(parent) = dest.parent() {
            synced_dirs.insert(parent.to_path_buf());
        }
    }
    for dir in synced_dirs {
        sync_dir(&dir)?;
    }

    // N3: Remove `.restore-in-progress` and fsync root dir once restore is complete.
    remove_sidecar_strict(&marker_path)?;
    sync_dir(root)?;

    Ok(RestoreReport {
        manifest,
        kept_live,
    })
}

/// Refuse before staging if any protected live path (the union of explicit `keep_live` names
/// and effective `kept_live` entries, including `keep_if` matches) traverses a symlinked parent
/// directory or is a live symlink whose target chain touches a destination file, a missing parent
/// directory that this restore would create, or a planned cleanup/removal path (or cannot be
/// resolved).
///
/// For example, if `data/.fernet_key` is a dangling symlink to `key.txt` (or to a missing
/// folder `sub` when `sub/note.txt` is restored), creating that target would materialize
/// `data/.fernet_key`. Links to existing directories that the restore plan leaves in place
/// remain allowed.
fn ensure_kept_live_symlinks_not_targeted_by_restore(
    canonical_root: &Path,
    keep_live: &[&str],
    manifest: &BackupManifest,
    kept_live: &[String],
    remove_omitted: &[&str],
    keep_worker_records: bool,
) -> Result<(), PreUpgradeError> {
    let restored_keys: Vec<&str> = manifest
        .files
        .keys()
        .filter(|k| !kept_live.contains(k))
        .map(String::as_str)
        .collect();
    let sqlite_set: BTreeSet<&str> = manifest.sqlite_files.iter().map(String::as_str).collect();
    let mut planned_removals = BTreeSet::new();
    for &rel_key in &restored_keys {
        planned_removals.insert(format!("{rel_key}{RESTORE_TMP_SUFFIX}"));
        if sqlite_set.contains(rel_key) || is_known_sqlite_name(rel_key) {
            for suffix in ["-wal", "-shm", "-journal"] {
                planned_removals.insert([rel_key, suffix].concat());
            }
        }
    }
    for &rel_key in remove_omitted {
        if (manifest.files.contains_key(rel_key) && rel_key != WORKER_PIN_FILENAME)
            || (keep_worker_records && is_live_docker_record(rel_key))
        {
            continue;
        }
        planned_removals.insert(rel_key.to_owned());
        if is_known_sqlite_name(rel_key) {
            for suffix in ["-wal", "-shm", "-journal"] {
                planned_removals.insert([rel_key, suffix].concat());
            }
        }
    }
    if restored_keys.is_empty() && planned_removals.is_empty() {
        return Ok(());
    }
    let mut missing_parent_dirs = BTreeSet::new();
    for &rel_key in &restored_keys {
        let segments: Vec<&str> = rel_key.split('/').collect();
        let mut cur = canonical_root.to_path_buf();
        let mut rel_dir = String::new();
        for seg in &segments[..segments.len().saturating_sub(1)] {
            cur.push(seg);
            if !rel_dir.is_empty() {
                rel_dir.push('/');
            }
            rel_dir.push_str(seg);
            if matches!(
                fs::symlink_metadata(&cur),
                Err(e) if e.kind() == io::ErrorKind::NotFound
            ) {
                missing_parent_dirs.insert(rel_dir.clone());
            }
        }
    }
    let mut protected_live: BTreeSet<String> = keep_live
        .iter()
        .map(|&s| s.to_owned())
        .chain(kept_live.iter().cloned())
        .collect();
    if keep_worker_records {
        collect_live_docker_record_paths(canonical_root, &mut protected_live)?;
    }
    for keep_name in &protected_live {
        let segments: Vec<&str> = keep_name.split('/').collect();
        let mut ancestor = canonical_root.to_path_buf();
        let mut rel_parent = String::new();
        for seg in &segments[..segments.len().saturating_sub(1)] {
            ancestor.push(seg);
            if !rel_parent.is_empty() {
                rel_parent.push('/');
            }
            rel_parent.push_str(seg);
            match fs::symlink_metadata(&ancestor) {
                Ok(m) if is_symlink_or_reparse(&m) => {
                    return Err(PreUpgradeError::CorruptBackup(format!(
                        "kept live path '{keep_name}' traverses symlinked parent directory '{rel_parent}'; replace the symlink with a real directory before running restore-backup"
                    )));
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(PreUpgradeError::Io(e)),
            }
        }
        let link_path = canonical_root.join(keep_name);
        let meta = match fs::symlink_metadata(&link_path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(PreUpgradeError::Io(e)),
        };
        if !is_symlink_or_reparse(&meta) {
            continue;
        }
        let hop_targets =
            resolve_symlink_hop_targets(&link_path, canonical_root, &missing_parent_dirs).map_err(
                |reason| {
                    PreUpgradeError::CorruptBackup(format!(
                        "kept live path '{keep_name}' is a symlink whose target could not be resolved ({reason}); remove or fix '{keep_name}' before running restore-backup"
                    ))
                },
            )?;
        for target in &hop_targets {
            for &rel_key in &restored_keys {
                if target_matches_rel_path(canonical_root, target, rel_key) {
                    return Err(PreUpgradeError::CorruptBackup(format!(
                        "kept live path '{keep_name}' is a symlink targeting restore destination '{rel_key}'; remove or retarget '{keep_name}' before running restore-backup"
                    )));
                }
            }
            for rel_dir in &missing_parent_dirs {
                if target_matches_rel_path(canonical_root, target, rel_dir) {
                    return Err(PreUpgradeError::CorruptBackup(format!(
                        "kept live path '{keep_name}' is a symlink targeting missing restore directory '{rel_dir}'; remove or retarget '{keep_name}' before running restore-backup"
                    )));
                }
            }
            for rel_rem in &planned_removals {
                if target_matches_rel_path(canonical_root, target, rel_rem) {
                    return Err(PreUpgradeError::CorruptBackup(format!(
                        "kept live path '{keep_name}' is a symlink targeting restore cleanup path '{rel_rem}'; remove or retarget '{keep_name}' before running restore-backup"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn collect_live_docker_record_paths(
    canonical_root: &Path,
    out: &mut BTreeSet<String>,
) -> Result<(), PreUpgradeError> {
    for entry in fs::read_dir(canonical_root)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if is_live_docker_record(&name) {
            out.insert(name);
            continue;
        }
        if !name.eq_ignore_ascii_case(WORKER_DOCKER_RECORD_DIR) {
            continue;
        }
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(PreUpgradeError::Io(e)),
        };
        if is_symlink_or_reparse(&meta) {
            out.insert(name);
            continue;
        }
        if !meta.is_dir() {
            continue;
        }
        let mut stack = vec![(path, name)];
        while let Some((dir_path, rel_prefix)) = stack.pop() {
            let unreadable = |e| record_folder_unreadable(&dir_path, &e);
            for child in fs::read_dir(&dir_path).map_err(unreadable)? {
                let child = child.map_err(unreadable)?;
                let Ok(child_name) = child.file_name().into_string() else {
                    continue;
                };
                let child_rel = [rel_prefix.as_str(), "/", child_name.as_str()].concat();
                let child_path = child.path();
                let child_meta = match fs::symlink_metadata(&child_path) {
                    Ok(m) => m,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(unreadable(e)),
                };
                if is_symlink_or_reparse(&child_meta) {
                    out.insert(child_rel);
                } else if child_meta.is_dir() {
                    stack.push((child_path, child_rel));
                } else {
                    out.insert(child_rel);
                }
            }
        }
    }
    Ok(())
}

/// The restore stops: a folder that cannot be read may hold a record that it must keep.
fn record_folder_unreadable(dir: &Path, e: &io::Error) -> PreUpgradeError {
    let dir = dir.display();
    PreUpgradeError::Io(io::Error::new(
        e.kind(),
        format!(
            "this run restored nothing, because the folder {dir} cannot be read ({e}). It may hold records of containers that must be kept. Give the user that runs CashPilotClub read, write and search permission on it (chmod u+rwx), and make that user its owner if it is not, then run restore-backup again"
        ),
    ))
}

fn target_matches_rel_path(canonical_root: &Path, target: &Path, rel_key: &str) -> bool {
    let dest = canonical_root.join(rel_key);
    target == dest
        || (cfg!(any(target_os = "macos", windows))
            && target
                .strip_prefix(canonical_root)
                .ok()
                .and_then(|p| p.to_str())
                .is_some_and(|p| p.replace('\\', "/").eq_ignore_ascii_case(rel_key)))
}

fn resolve_symlink_hop_targets(
    link_path: &Path,
    canonical_root: &Path,
    missing_parent_dirs: &BTreeSet<String>,
) -> Result<Vec<PathBuf>, String> {
    let mut hops = Vec::new();
    let mut current = link_path.to_path_buf();
    for _ in 0..40 {
        let target = fs::read_link(&current).map_err(|e| e.kind().to_string())?;
        let next = if target.is_absolute() {
            target
        } else {
            current
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .join(target)
        };
        let Some(resolved) = normalize_with_existing_ancestor(
            &next,
            canonical_root,
            missing_parent_dirs,
            &mut hops,
        )?
        else {
            return Ok(hops);
        };
        current = resolved;
        if hops.last() != Some(&current) {
            hops.push(current.clone());
        }
        match fs::symlink_metadata(&current) {
            Ok(meta) if is_symlink_or_reparse(&meta) => continue,
            Ok(_) => return Ok(hops),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(hops),
            Err(e) => return Err(e.kind().to_string()),
        }
    }
    Err("too many symlink levels".to_owned())
}

fn normalize_with_existing_ancestor(
    path: &Path,
    canonical_root: &Path,
    missing_parent_dirs: &BTreeSet<String>,
    hops: &mut Vec<PathBuf>,
) -> Result<Option<PathBuf>, String> {
    use std::path::Component;

    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // Resolve existing symlinks in the prefix before popping so `a/..` where
                // `a -> x/y` resolves to `x` just as the OS does, rather than collapsing lexically.
                // Fail closed if the prefix is a dangling symlink or a missing directory that
                // restore will create (which would let the link resolve to an existing file).
                // A missing prefix that restore will not create stays missing and keeps the link
                // dangling, so stop unresolved and record no reachable target past it.
                if let Ok(canon) = fs::canonicalize(&normalized) {
                    normalized = canon;
                } else {
                    match fs::symlink_metadata(&normalized) {
                        Ok(m) if is_symlink_or_reparse(&m) => {
                            return Err("dangling symlink in path".to_owned());
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {
                            let resolved_prefix = resolve_existing_ancestor(&normalized)?;
                            if missing_parent_dirs.iter().any(|rel_dir| {
                                target_matches_rel_path(canonical_root, &resolved_prefix, rel_dir)
                            }) {
                                return Err("missing directory before '..' in path".to_owned());
                            }
                            return Ok(None);
                        }
                        _ => {}
                    }
                }
                if !normalized.pop() {
                    normalized.push(comp.as_os_str());
                }
            }
            Component::Normal(c) => {
                normalized.push(c);
                if fs::symlink_metadata(&normalized).is_ok_and(|m| is_symlink_or_reparse(&m)) {
                    let link_hop = resolve_existing_ancestor(&normalized)?;
                    if hops.last() != Some(&link_hop) {
                        hops.push(link_hop);
                    }
                }
            }
        }
    }
    resolve_existing_ancestor(&normalized).map(Some)
}

fn resolve_existing_ancestor(normalized: &Path) -> Result<PathBuf, String> {
    let mut probe = normalized.to_path_buf();
    let mut tail = Vec::new();
    loop {
        let probe_is_symlink =
            fs::symlink_metadata(&probe).is_ok_and(|m| is_symlink_or_reparse(&m));
        // Preserve a final symlink's own pathname by resolving only its parent components;
        // `resolve_symlink_hop_targets` follows the symlink on the next hop so every intermediate
        // link pathname is checked against restored, missing-parent, and cleanup paths.
        if !(tail.is_empty() && probe_is_symlink)
            && let Ok(canon) = fs::canonicalize(&probe)
        {
            let mut result = canon;
            for part in tail.into_iter().rev() {
                result.push(part);
            }
            return Ok(result);
        }
        if !tail.is_empty() && probe_is_symlink {
            return Err("dangling symlink in path".to_owned());
        }
        let Some(name) = probe.file_name().map(std::ffi::OsStr::to_os_string) else {
            return Ok(normalized.to_path_buf());
        };
        tail.push(name);
        if !probe.pop() {
            return Ok(normalized.to_path_buf());
        }
    }
}

fn remove_sidecar_strict(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io::Error::new(
            e.kind(),
            format!("failed to remove sidecar {}: {e}", path.display()),
        )),
    }
}

fn restore_tmp_path(dest: &Path) -> PathBuf {
    path_with_suffix(dest, RESTORE_TMP_SUFFIX)
}

/// `path` with `suffix` appended to its last component, keeping every native byte (a
/// `display()` round trip would replace non-UTF-8 bytes and name another file).
pub fn path_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// Reject path traversal, absolute paths, Windows drive letters (`C:...`), backslashes, and UNC paths (M7a).
pub fn validate_relative_key(rel: &str) -> Result<(), PreUpgradeError> {
    if rel.is_empty() || rel.starts_with('/') || rel.starts_with('\\') || rel.contains('\\') {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "unsafe relative path in manifest: {rel}"
        )));
    }
    // Reject Windows drive prefixes like "C:foo" or "c:/foo" on every OS.
    let bytes = rel.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "Windows drive path forbidden in manifest: {rel}"
        )));
    }
    for segment in rel.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "unsafe path segment in manifest: {rel}"
            )));
        }
    }
    let p = Path::new(rel);
    if p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "unsafe relative path in manifest: {rel}"
        )));
    }
    Ok(())
}

#[derive(Debug)]
struct CollectedEntry {
    abs_path: PathBuf,
    rel_path: PathBuf,
    rel_key: String,
    is_sqlite: bool,
}

/// Convert a relative filesystem path to a forward-slash UTF-8 manifest key, refusing any
/// non-UTF-8 component instead of silently lossily mangling it (F9).
fn rel_path_to_manifest_key(rel_path: &Path) -> Result<String, PreUpgradeError> {
    let mut parts = Vec::new();
    for comp in rel_path.components() {
        let Some(s) = comp.as_os_str().to_str() else {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "non-UTF-8 filename cannot be represented in backup manifest: {}",
                rel_path.display()
            )));
        };
        parts.push(s);
    }
    Ok(parts.join("/"))
}

fn collect_spec_entries(spec: &BackupSpec) -> Result<Vec<CollectedEntry>, PreUpgradeError> {
    let canonical_root = match resolve_data_root(&spec.root) {
        Ok(p) => p,
        Err(PreUpgradeError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(e) => return Err(e),
    };
    let root = canonical_root.as_path();
    let mut seen = BTreeSet::new();
    let mut claimed_ids = BTreeSet::new();
    let mut entries = Vec::new();

    let declared_sqlite_files: Vec<&str> = spec
        .entries
        .iter()
        .filter_map(|kind| match kind {
            EntryKind::SqliteFile(rel) => Some(rel.as_str()),
            _ => None,
        })
        .collect();

    // Pass 1: explicit SqliteFile and PlainFile entries first so they claim their paths and identities.
    for kind in &spec.entries {
        match kind {
            EntryKind::SqliteFile(rel) | EntryKind::PlainFile(rel) => {
                validate_relative_key(rel)?;
                reject_known_sqlite_sidecar_for_backup(rel, &declared_sqlite_files)?;
                if rel.eq_ignore_ascii_case(MANIFEST_FILENAME) {
                    return Err(PreUpgradeError::CorruptBackup(
                        "reserved filename 'manifest.json' cannot be backed up".to_owned(),
                    ));
                }
                ensure_source_parents_safe(root, rel)?;
                let abs = root.join(rel);
                let meta = match fs::symlink_metadata(&abs) {
                    Ok(m) => m,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(PreUpgradeError::Io(e)),
                };
                if is_symlink_or_reparse(&meta) || !meta.is_file() {
                    return Err(PreUpgradeError::CorruptBackup(format!(
                        "refusing symlinked or non-regular source file: {rel}"
                    )));
                }
                if let Some(id) = file_identity_no_follow(&abs) {
                    claimed_ids.insert(id);
                }
                if seen.insert(rel.clone()) {
                    entries.push(CollectedEntry {
                        abs_path: abs,
                        rel_path: PathBuf::from(rel),
                        rel_key: rel.clone(),
                        is_sqlite: matches!(kind, EntryKind::SqliteFile(_)),
                    });
                }
            }
            EntryKind::Folder { .. } => {}
        }
    }

    // Pass 2: Folder entries (skipping already-claimed paths/identities, symlinks, and exclusions).
    for kind in &spec.entries {
        if let EntryKind::Folder {
            rel_path,
            recursive,
            exclude_names,
            exclude_prefixes,
        } = kind
        {
            if !rel_path.is_empty() {
                validate_relative_key(rel_path)?;
                ensure_source_parents_safe(root, rel_path)?;
            }
            let base = if rel_path.is_empty() {
                root.to_path_buf()
            } else {
                root.join(rel_path)
            };
            match fs::symlink_metadata(&base) {
                Ok(m) if !is_symlink_or_reparse(&m) && m.is_dir() => {}
                Ok(_) => continue,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(PreUpgradeError::Io(e)),
            }
            collect_folder(
                root,
                &base,
                *recursive,
                exclude_names,
                exclude_prefixes,
                &declared_sqlite_files,
                &mut seen,
                &mut claimed_ids,
                &mut entries,
            )?;
        }
    }

    entries.sort_by(|a, b| a.rel_key.cmp(&b.rel_key));
    Ok(entries)
}

#[allow(clippy::too_many_arguments)]
fn collect_folder(
    root: &Path,
    dir: &Path,
    recursive: bool,
    exclude_names: &[String],
    exclude_prefixes: &[String],
    declared_sqlite_files: &[&str],
    seen: &mut BTreeSet<String>,
    claimed_ids: &mut BTreeSet<FileIdentity>,
    out: &mut Vec<CollectedEntry>,
) -> Result<(), PreUpgradeError> {
    for item in fs::read_dir(dir)? {
        let item = item?;
        let abs = item.path();
        let meta = fs::symlink_metadata(&abs)?;
        if is_symlink_or_reparse(&meta) {
            continue;
        }
        let raw_name = item.file_name();
        if let Some(name) = raw_name.to_str() {
            // A database's sidecars are never payload: each known database is copied through
            // SQLite, which reads its WAL, and restore removes the live sidecars. A sidecar whose
            // database is missing would be left out of the backup: refuse if it holds data.
            if let Some(main_name) = known_sqlite_sidecar_main(name) {
                let main = dir.join(main_name);
                if fs::symlink_metadata(&main).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
                    check_database_recoverable(&main)?;
                }
                continue;
            }
            if name.ends_with(RESTORE_TMP_SUFFIX) {
                continue;
            }
            let name_lower = name.to_ascii_lowercase();
            let excluded = abs
                .strip_prefix(root)
                .ok()
                .and_then(|rel| rel_path_to_manifest_key(rel).ok())
                .is_some_and(|rel| exclude_names.iter().any(|e| e.eq_ignore_ascii_case(&rel)));
            if excluded
                || (dir == root
                    && exclude_prefixes
                        .iter()
                        .any(|p| name_lower.starts_with(&p.to_ascii_lowercase())))
            {
                continue;
            }
        }
        if meta.is_dir() {
            if recursive {
                let rel_path = abs
                    .strip_prefix(root)
                    .expect("child under root")
                    .to_path_buf();
                let rel_key = match rel_path_to_manifest_key(&rel_path) {
                    Ok(k) => k,
                    Err(err) => {
                        eprintln!(
                            "cashpilot-backup: warning: skipping directory with unrepresentable name '{}': {err}",
                            rel_path.display()
                        );
                        continue;
                    }
                };
                if let Err(err) = validate_relative_key(&rel_key) {
                    eprintln!(
                        "cashpilot-backup: warning: skipping directory with unrepresentable name '{}': {err}",
                        rel_path.display()
                    );
                    continue;
                }
                collect_folder(
                    root,
                    &abs,
                    recursive,
                    exclude_names,
                    exclude_prefixes,
                    declared_sqlite_files,
                    seen,
                    claimed_ids,
                    out,
                )?;
            }
        } else if meta.is_file() {
            // A5: Deduplicate APFS/case-insensitive aliases of already-claimed explicit entries
            // (e.g. `CashPilot.DB` aliasing `cashpilot.db`).
            if let Some(id) = file_identity_no_follow(&abs)
                && !claimed_ids.insert(id)
            {
                continue;
            }
            let rel_path = abs
                .strip_prefix(root)
                .expect("child under root")
                .to_path_buf();
            // N3: In folder walks, skip unrepresentable names (non-UTF-8, backslashes, Windows
            // drive prefixes, root-level `manifest.json`) with a warning instead of blocking
            // startup. Explicit `SqliteFile`/`PlainFile` entries remain strict.
            let rel_key = match rel_path_to_manifest_key(&rel_path) {
                Ok(k) => k,
                Err(err) => {
                    eprintln!(
                        "cashpilot-backup: warning: skipping file with unrepresentable name '{}': {err}",
                        rel_path.display()
                    );
                    continue;
                }
            };
            if let Err(err) = validate_relative_key(&rel_key) {
                eprintln!(
                    "cashpilot-backup: warning: skipping file with unrepresentable name '{}': {err}",
                    rel_path.display()
                );
                continue;
            }
            if rel_key.eq_ignore_ascii_case(MANIFEST_FILENAME) {
                eprintln!(
                    "cashpilot-backup: warning: skipping reserved filename '{rel_key}' in data folder"
                );
                continue;
            }
            reject_known_sqlite_sidecar_for_backup(&rel_key, declared_sqlite_files)?;
            if seen.insert(rel_key.clone()) {
                out.push(CollectedEntry {
                    abs_path: abs,
                    rel_path,
                    rel_key,
                    is_sqlite: false,
                });
            }
        }
    }
    Ok(())
}

/// Maximum time `sqlite_backup_file_synced_with_timeout` waits on `SQLITE_BUSY` /
/// `SQLITE_LOCKED` contention before failing closed without publishing a manifest (bounds
/// startup wait while holding `.migrate.lock`).
const SQLITE_BACKUP_CONTENTION_TIMEOUT: Duration = Duration::from_secs(5);

fn sqlite_backup_file_synced_with_timeout(
    src: &Path,
    dest: &Path,
    contention_timeout: Duration,
) -> Result<(), PreUpgradeError> {
    let reader = open_live_database(src)?;
    // Cap SQLite's internal busy wait so the outer contention deadline is enforced promptly.
    reader.busy_timeout(contention_timeout.min(Duration::from_millis(250)))?;
    let mut writer = Connection::open(dest)?;
    {
        let backup = Backup::new(&reader, &mut writer)?;
        let mut contention_since: Option<Instant> = None;
        loop {
            match backup.step(100) {
                Ok(StepResult::Done) => break,
                Ok(StepResult::More) => {
                    contention_since = None;
                }
                Ok(StepResult::Busy) | Ok(StepResult::Locked) => {
                    let start = *contention_since.get_or_insert_with(Instant::now);
                    if start.elapsed() >= contention_timeout {
                        return Err(PreUpgradeError::Sqlite(rusqlite::Error::SqliteFailure(
                            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                            Some(format!(
                                "SQLite backup timed out after {}ms waiting for database lock",
                                contention_timeout.as_millis()
                            )),
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(rusqlite::Error::SqliteFailure(err, msg))
                    if matches!(
                        err.code,
                        rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                    ) =>
                {
                    let start = *contention_since.get_or_insert_with(Instant::now);
                    if start.elapsed() >= contention_timeout {
                        return Err(PreUpgradeError::Sqlite(rusqlite::Error::SqliteFailure(
                            err, msg,
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => return Err(PreUpgradeError::Sqlite(err)),
                Ok(other) => {
                    return Err(PreUpgradeError::CorruptBackup(format!(
                        "unexpected SQLite backup step result: {other:?}"
                    )));
                }
            }
        }
    }
    // F2: Switch the snapshot copy to DELETE journal mode BEFORE closing and hashing so
    // header bytes 18-19 are 01 01 (never WAL-flagged), read-only opens never create
    // `-wal`/`-shm` sidecars in the backup folder, and the recorded SHA-256 stays stable.
    let _: String = writer.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    writer
        .close()
        .map_err(|(_, e)| PreUpgradeError::Sqlite(e))?;
    set_unix_mode(dest, 0o600)?;
    // N2: Open write(true) so FlushFileBuffers succeeds on Windows as well as Unix.
    fs::OpenOptions::new().write(true).open(dest)?.sync_all()?;
    Ok(())
}

/// Refuse a known database that SQLite might not read correctly while recovery data sits beside
/// it: a non-empty `-wal` or `-journal`, or a `-shm`. SQLite deletes a WAL when it opens a main
/// file with no whole page, and a damaged main cannot be copied with its WAL. So the main must
/// be a regular file with SQLite's header, a valid page size, and whole pages, no fewer than its
/// header counts. Only plain
/// file reads happen here; nothing is opened through SQLite and nothing changes.
pub fn check_database_recoverable(main: &Path) -> Result<(), PreUpgradeError> {
    let leaf = main
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let holds_data = |suffix: &str, any_size: bool| -> Result<bool, PreUpgradeError> {
        match fs::symlink_metadata(path_with_suffix(main, suffix)) {
            // A symlink or reparse point counts as present whatever its own size: on Windows
            // its metadata length is 0 even when the file it points at holds data.
            Ok(m) => Ok(any_size || is_symlink_or_reparse(&m) || m.len() > 0),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(PreUpgradeError::Io(e)),
        }
    };
    let mut recovery = Vec::new();
    for (suffix, any_size) in [("-wal", false), ("-journal", false), ("-shm", true)] {
        if holds_data(suffix, any_size)? {
            recovery.push(leaf.clone() + suffix);
        }
    }
    if recovery.is_empty() {
        return Ok(());
    }
    let refuse = |why: &str| {
        Err(PreUpgradeError::UnsafeDatabase(format!(
            "the database file {leaf} {why}, but {} beside it may hold committed data that SQLite could delete on open. Nothing was changed. Repair or restore {leaf} so SQLite opens it, or move it together with {} out of the data folder, then start again",
            recovery.join(" and "),
            recovery.join(" and ")
        )))
    };
    let meta = match fs::symlink_metadata(main) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return refuse("is missing"),
        Err(e) => return Err(PreUpgradeError::Io(e)),
    };
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        // Refused later as a symlinked or non-regular database, before any SQLite open.
        return Ok(());
    }
    let mut header = [0u8; 100];
    let mut len = 0;
    let mut file = File::open(main)?;
    while len < header.len() {
        let n = file.read(&mut header[len..])?;
        if n == 0 {
            break;
        }
        len += n;
    }
    if len < header.len() || &header[..16] != b"SQLite format 3\0" {
        return refuse(if meta.len() == 0 {
            "is empty"
        } else {
            "does not start with a SQLite header"
        });
    }
    let page_size = match u16::from_be_bytes([header[16], header[17]]) {
        1 => 65536u64,
        n => u64::from(n),
    };
    if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
        return refuse("has an invalid page size");
    }
    if meta.len() < page_size {
        return refuse("is shorter than one page");
    }
    if meta.len() % page_size != 0 {
        return refuse("ends partway through a page");
    }
    // The header's page count is valid when it is non-zero and its version-valid-for number
    // matches the change counter. A file shorter than that count was cut short.
    let header_pages = u32::from_be_bytes([header[28], header[29], header[30], header[31]]);
    if header_pages != 0
        && header[24..28] == header[92..96]
        && meta.len() < u64::from(header_pages) * page_size
    {
        return refuse("is shorter than the page count in its header");
    }
    Ok(())
}

/// True when `path` starts with SQLite's 16-byte header. A read error propagates.
fn has_sqlite_header(path: &Path) -> Result<bool, PreUpgradeError> {
    let mut header = [0u8; 16];
    let mut file = File::open(path)?;
    let mut len = 0;
    while len < header.len() {
        let n = file.read(&mut header[len..])?;
        if n == 0 {
            break;
        }
        len += n;
    }
    Ok(len == header.len() && &header == b"SQLite format 3\0")
}

fn sha256_file(path: &Path) -> Result<(String, u64), PreUpgradeError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok((hex, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// K11 (N9): Non-contention errors returned by `try_lock_exclusive` itself (after `open()`
    /// succeeds) must map to `PreUpgradeError::Io`, while `fs2::lock_contended_error()` maps to
    /// `PreUpgradeError::LockHeld`.
    #[test]
    fn k11_try_lock_non_contention_error_maps_to_io_not_lock_held() {
        let dir = tempfile::tempdir().unwrap();

        let err = MigrateLock::try_acquire_with(dir.path(), |_| {
            Err(io::Error::new(io::ErrorKind::Unsupported, "ENOLCK"))
        })
        .unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::Io(ref e) if e.kind() == io::ErrorKind::Unsupported),
            "non-contention lock error must map to PreUpgradeError::Io, got {err:?}"
        );

        let contended_err =
            MigrateLock::try_acquire_with(dir.path(), |_| Err(fs2::lock_contended_error()))
                .unwrap_err();
        assert!(
            matches!(contended_err, PreUpgradeError::LockHeld),
            "contended lock error must map to PreUpgradeError::LockHeld, got {contended_err:?}"
        );
        assert_eq!(
            contended_err.to_string(),
            "another CashPilotClub process holds .migrate.lock"
        );
    }

    /// Backup contract gate (B): end-to-end creation -> read-only verification -> restart
    /// (second start sees AlreadyExists) -> restore, using the shared typed manifest reader/writer
    /// with separate numeric `version` and `source_app_version` (Desktop `pre-3.0.0` shape).
    #[test]
    fn backup_contract_create_verify_restart_restore_desktop_shape() {
        let dir = tempfile::tempdir().unwrap();
        let data_sub = dir.path().join("data");
        fs::create_dir_all(&data_sub).unwrap();
        let db_path = data_sub.join("cashpilot-desktop.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute(
                "CREATE TABLE accounts (id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
                [],
            )
            .unwrap();
            conn.execute("INSERT INTO accounts VALUES (1, 'v2-orig')", [])
                .unwrap();
        }
        fs::write(dir.path().join("config.json"), br#"{"mode":"lead"}"#).unwrap();

        let spec = BackupSpec {
            root: dir.path().to_path_buf(),
            label: PRE_3_0_BACKUP_NAME.to_owned(),
            entries: vec![
                EntryKind::SqliteFile("data/cashpilot-desktop.db".to_owned()),
                EntryKind::PlainFile("config.json".to_owned()),
            ],
            skip_if_user_version_at_least: None,
            allow_target_version_backup: false,
            source_app_version: Some("2.3.0".to_owned()),
            role: Some(BackupRole::Desktop),
        };

        // 1. Read-only preflight before stopping writers: Missing, writes nothing.
        assert_eq!(
            inspect_existing_backup_readonly(dir.path(), PRE_3_0_BACKUP_NAME).unwrap(),
            ExistingBackupState::Missing
        );
        assert!(!dir.path().join("backups").exists());

        // 2. Writers stopped -> acquire lock and create snapshot (manifest written last).
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        let created = create_pre_upgrade_backup(&spec, &lock).unwrap();
        assert!(matches!(
            created,
            BackupOutcome::Created {
                files_backed_up: 2,
                ..
            }
        ));

        // 3. Shared typed reader + read-only verifier accept the published manifest.
        let backup_dir = dir.path().join("backups").join(PRE_3_0_BACKUP_NAME);
        let manifest = read_manifest(&backup_dir, PRE_3_0_BACKUP_NAME).unwrap();
        assert_eq!(manifest.version, BACKUP_MANIFEST_VERSION);
        assert_eq!(manifest.name, PRE_3_0_BACKUP_NAME);
        assert_eq!(manifest.source_app_version.as_deref(), Some("2.3.0"));
        assert_eq!(manifest.sqlite_files, vec!["data/cashpilot-desktop.db"]);
        assert!(manifest.source_db_present);

        let verified = verify_backup_readonly(dir.path(), PRE_3_0_BACKUP_NAME, true).unwrap();
        assert_eq!(verified, manifest);
        assert_eq!(
            inspect_existing_backup_readonly(dir.path(), PRE_3_0_BACKUP_NAME).unwrap(),
            ExistingBackupState::Valid(manifest.clone())
        );

        // Mutate live state after upgrade (including WAL write).
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.execute("INSERT INTO accounts VALUES (2, 'v4-new')", [])
                .unwrap();
        }
        fs::write(dir.path().join("config.json"), br#"{"mode":"upgraded"}"#).unwrap();

        // 4. Restart: second backup call sees verified AlreadyExists and touches nothing.
        assert_eq!(
            create_pre_upgrade_backup(&spec, &lock).unwrap(),
            BackupOutcome::AlreadyExists
        );
        drop(lock);

        // 5. Restore brings back exact v2 DB (no v4 WAL row) and exact v2 config.json.
        let restored = restore_backup(dir.path(), PRE_3_0_BACKUP_NAME).unwrap();
        assert_eq!(restored, manifest);
        assert_eq!(
            fs::read_to_string(dir.path().join("config.json")).unwrap(),
            r#"{"mode":"lead"}"#
        );
        let conn = Connection::open(&db_path).unwrap();
        let rows: Vec<(i64, String)> = conn
            .prepare("SELECT id, label FROM accounts ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, vec![(1, "v2-orig".to_owned())]);
    }

    /// F3: `validate_manifest` and backup collection allow distinct files differing only by case
    /// (`Notes.txt` and `notes.txt`); APFS aliasing is handled by inode dedupe instead.
    #[test]
    fn f3_case_differing_filenames_are_allowed() {
        let mut files = BTreeMap::new();
        files.insert("Notes.txt".to_owned(), "a".repeat(64));
        files.insert("notes.txt".to_owned(), "b".repeat(64));
        let manifest = BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            name: PRE_4_0_BACKUP_NAME.to_owned(),
            source_app_version: None,
            files,
            sqlite_files: Vec::new(),
            source_db_present: false,
            source_user_version: None,
            source_db_sha256: None,
            scope: None,
            role: None,
        };
        validate_manifest(&manifest, PRE_4_0_BACKUP_NAME)
            .expect("Notes.txt and notes.txt must be accepted by validate_manifest");

        // On a case-sensitive filesystem, also prove end-to-end backup + verify succeeds.
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Notes.txt"), b"upper").unwrap();
        fs::write(dir.path().join("notes.txt"), b"lower").unwrap();
        let upper_bytes = fs::read(dir.path().join("Notes.txt")).unwrap();
        let lower_bytes = fs::read(dir.path().join("notes.txt")).unwrap();
        if upper_bytes != lower_bytes {
            let lock = MigrateLock::try_acquire(dir.path()).unwrap();
            let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
            create_pre_upgrade_backup(&spec, &lock).unwrap();
            let verified = verify_backup_readonly(dir.path(), PRE_4_0_BACKUP_NAME, true).unwrap();
            assert!(verified.files.contains_key("Notes.txt"));
            assert!(verified.files.contains_key("notes.txt"));
        }
    }

    /// F6 (sync_dir): Unix directory-open failures must propagate instead of silently succeeding.
    #[cfg(unix)]
    #[test]
    fn f6_sync_dir_propagates_open_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        let err = sync_dir(&missing).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    /// F6 (Debug redaction): `PreUpgradeError::Sqlite` Debug output must not expose raw SQLite
    /// trigger or constraint messages.
    #[test]
    fn f6_pre_upgrade_error_debug_hides_raw_sqlite_message() {
        let conn = Connection::open_in_memory().unwrap();
        let sentinel = ["SENTINEL", "SQLITE", "SECRET", "9911"].join("_");
        conn.execute_batch(&format!(
            "CREATE TABLE t (x INT);
             CREATE TRIGGER tr BEFORE INSERT ON t BEGIN
               SELECT RAISE(ABORT, '{sentinel}');
             END;"
        ))
        .unwrap();
        let sql_err = conn.execute("INSERT INTO t VALUES (1)", []).unwrap_err();
        let err = PreUpgradeError::Sqlite(sql_err);
        let dbg = format!("{err:?}");
        let disp = format!("{err}");
        assert!(
            !dbg.contains(&sentinel),
            "PreUpgradeError Debug leaked sentinel: {dbg}"
        );
        assert!(
            !disp.contains(&sentinel),
            "PreUpgradeError Display leaked sentinel: {disp}"
        );
    }

    /// F9 + N3: `rel_path_to_manifest_key` refuses non-UTF-8 components cleanly, and folder walks
    /// skip non-UTF-8 filenames instead of blocking backup creation / startup.
    #[cfg(unix)]
    #[test]
    fn f9_non_utf8_filename_is_refused() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let bad = Path::new(OsStr::from_bytes(b"subdir/bad-\xff-file.txt"));
        let err = rel_path_to_manifest_key(bad).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref msg) if msg.contains("non-UTF-8")),
            "expected non-UTF-8 CorruptBackup error, got {err:?}"
        );

        let good = Path::new("subdir/good-file.txt");
        assert_eq!(
            rel_path_to_manifest_key(good).unwrap(),
            "subdir/good-file.txt"
        );

        // On filesystems that allow non-UTF-8 filenames (e.g. Linux ext4/tmpfs), folder walks
        // must skip them instead of failing backup creation.
        let dir = tempfile::tempdir().unwrap();
        let bad_file = dir.path().join(OsStr::from_bytes(b"bad-\xff-note.txt"));
        if fs::write(&bad_file, b"keep-me").is_ok() {
            fs::write(dir.path().join("good.txt"), b"ok").unwrap();
            let lock = MigrateLock::try_acquire(dir.path()).unwrap();
            let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
            let outcome = create_pre_upgrade_backup(&spec, &lock).unwrap();
            assert!(matches!(
                outcome,
                BackupOutcome::Created {
                    files_backed_up: 1,
                    ..
                }
            ));
            assert_eq!(fs::read(&bad_file).unwrap(), b"keep-me");
        }
    }

    /// N1: Empty-manifest guard fires for version-gated (server) specs when an existing
    /// pre-upgrade DB is present, while worker specs (`skip_if_user_version_at_least: None`)
    /// treat an empty manifest as the normal fresh-install state.
    #[test]
    fn n1_empty_manifest_guard_is_server_only() {
        // 1. Server spec (version-gated) with an existing v22 DB refuses an empty manifest.
        let server_dir = tempfile::tempdir().unwrap();
        let server_db = server_dir.path().join("cashpilot.db");
        {
            let conn = Connection::open(&server_db).unwrap();
            conn.pragma_update(None, "user_version", 22).unwrap();
        }
        let server_backup = server_dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
        fs::create_dir_all(&server_backup).unwrap();
        let empty = BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            name: PRE_4_0_BACKUP_NAME.to_owned(),
            source_app_version: None,
            files: BTreeMap::new(),
            sqlite_files: Vec::new(),
            source_db_present: false,
            source_user_version: None,
            source_db_sha256: None,
            scope: None,
            role: None,
        };
        write_manifest(&server_backup, &empty).unwrap();

        let server_lock = MigrateLock::try_acquire(server_dir.path()).unwrap();
        let server_spec = BackupSpec::server(server_dir.path(), PRE_4_0_BACKUP_NAME);
        let err = create_pre_upgrade_backup(&server_spec, &server_lock).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref msg) if msg.contains("delete the empty")),
            "server empty-manifest guard must refuse with remedy, got {err:?}"
        );

        // 2. Worker spec (no version gate) with an existing .node-accounts.db accepts the empty
        // fresh-install manifest as AlreadyExists.
        let worker_dir = tempfile::tempdir().unwrap();
        let worker_db = worker_dir.path().join(".node-accounts.db");
        {
            let conn = Connection::open(&worker_db).unwrap();
            conn.execute_batch("CREATE TABLE accounts (id INTEGER PRIMARY KEY);")
                .unwrap();
        }
        let worker_backup = worker_dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
        fs::create_dir_all(&worker_backup).unwrap();
        write_manifest(&worker_backup, &empty).unwrap();

        let worker_lock = MigrateLock::try_acquire(worker_dir.path()).unwrap();
        let worker_spec = BackupSpec::worker(worker_dir.path(), PRE_4_0_BACKUP_NAME);
        assert_eq!(
            create_pre_upgrade_backup(&worker_spec, &worker_lock).unwrap(),
            BackupOutcome::AlreadyExists
        );
    }

    /// F12: `create_pre_upgrade_backup` requires a `MigrateLock` for the target root and
    /// refuses a lock acquired for a different directory.
    #[test]
    fn f12_create_backup_rejects_lock_for_wrong_directory() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let lock_b = MigrateLock::try_acquire(dir_b.path()).unwrap();
        let spec_a = BackupSpec::server(dir_a.path(), PRE_4_0_BACKUP_NAME);
        let err = create_pre_upgrade_backup(&spec_a, &lock_b).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref msg) if msg.contains("migrate lock")),
            "expected lock mismatch error, got {err:?}"
        );
    }

    /// Mutation gap A1 layer 1: serde MUST require `sqlite_files` even when `source_db_present`
    /// is false and no known SQLite filename is listed.
    #[test]
    fn a1_layer1_serde_requires_sqlite_files_field() {
        let dir = tempfile::tempdir().unwrap();
        let raw = serde_json::json!({
            "version": 1,
            "name": PRE_4_0_BACKUP_NAME,
            "files": { "config.json": "a".repeat(64) },
            "source_db_present": false
        });
        fs::write(
            dir.path().join(MANIFEST_FILENAME),
            serde_json::to_vec(&raw).unwrap(),
        )
        .unwrap();
        let err = read_manifest(dir.path(), PRE_4_0_BACKUP_NAME).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref msg) if msg.contains("sqlite_files")),
            "missing sqlite_files field must fail serde deserialization, got {err:?}"
        );
    }

    /// Mutation gap A1 layer 2: `source_db_present: true` with empty `sqlite_files` MUST fail
    /// even when the database filename is not in `is_known_sqlite_name`.
    #[test]
    fn a1_layer2_source_db_present_requires_non_empty_sqlite_files() {
        let mut files = BTreeMap::new();
        files.insert("custom-app.sqlite".to_owned(), "a".repeat(64));
        let manifest = BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            name: PRE_4_0_BACKUP_NAME.to_owned(),
            source_app_version: None,
            files,
            sqlite_files: Vec::new(),
            source_db_present: true,
            source_user_version: Some(22),
            source_db_sha256: None,
            scope: None,
            role: None,
        };
        let err = validate_manifest(&manifest, PRE_4_0_BACKUP_NAME).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref msg) if msg.contains("source_db_present")),
            "source_db_present=true with empty sqlite_files must fail, got {err:?}"
        );
    }

    /// Mutation gap A1 layer 3: a known SQLite filename with `source_db_present: false` and
    /// empty `sqlite_files` MUST fail `validate_manifest`.
    #[test]
    fn a1_layer3_known_sqlite_name_requires_sqlite_files_entry() {
        let mut files = BTreeMap::new();
        files.insert("cashpilot.db".to_owned(), "a".repeat(64));
        let manifest = BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            name: PRE_4_0_BACKUP_NAME.to_owned(),
            source_app_version: None,
            files,
            sqlite_files: Vec::new(),
            source_db_present: false,
            source_user_version: None,
            source_db_sha256: None,
            scope: None,
            role: None,
        };
        let err = validate_manifest(&manifest, PRE_4_0_BACKUP_NAME).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref msg) if msg.contains("without sqlite_files")),
            "known SQLite filename without sqlite_files entry must fail, got {err:?}"
        );
    }

    /// Mutation gap A3 layers 3 & 4: `inspect_source_sqlite_version` and `collect_spec_entries`
    /// each independently refuse a symlinked SQLite database file.
    #[cfg(unix)]
    #[test]
    fn a3_layers_3_and_4_backup_inspect_and_collect_refuse_symlinked_db() {
        let real_dir = tempfile::tempdir().unwrap();
        let real_db = real_dir.path().join("real.db");
        {
            let conn = Connection::open(&real_db).unwrap();
            conn.pragma_update(None, "user_version", 22).unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(&real_db, dir.path().join("cashpilot.db")).unwrap();
        let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);

        let err_inspect = inspect_source_sqlite_version(&spec).unwrap_err();
        assert!(
            matches!(err_inspect, PreUpgradeError::CorruptBackup(ref msg) if msg.contains("symlink")),
            "layer 3 (inspect_source_sqlite_version) must refuse symlinked DB, got {err_inspect:?}"
        );

        let err_collect = collect_spec_entries(&spec).unwrap_err();
        assert!(
            matches!(err_collect, PreUpgradeError::CorruptBackup(ref msg) if msg.contains("symlink")),
            "layer 4 (collect_spec_entries) must refuse symlinked DB, got {err_collect:?}"
        );
    }

    /// Major 1 (p2v4 review): A real 3.x DB has schema cookie > 1, while SQLite's backup API
    /// resets the snapshot's schema cookie (bytes 40-43) to 1. Five retries on an unchanged live
    /// DB must all return `AlreadyExists` and create zero archive copies.
    #[test]
    fn major1_unchanged_db_with_schema_cookie_gt_one_is_reused_on_retry() {
        let cookie = |p: &Path| -> u32 {
            let b = fs::read(p).unwrap();
            u32::from_be_bytes([b[40], b[41], b[42], b[43]])
        };

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cashpilot.db");
        {
            let c = Connection::open(&db).unwrap();
            c.pragma_update(None, "journal_mode", "WAL").unwrap();
            c.pragma_update(None, "user_version", 22).unwrap();
            c.execute_batch("CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            c.execute_batch("CREATE TABLE zz_probe(a);").unwrap();
            c.execute_batch("DROP TABLE zz_probe;").unwrap();
            c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        }
        assert!(
            cookie(&db) > 1,
            "live DB must have schema cookie > 1, got {}",
            cookie(&db)
        );

        let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        assert!(matches!(
            create_pre_upgrade_backup(&spec, &lock).unwrap(),
            BackupOutcome::Created { .. }
        ));

        let snap = dir
            .path()
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .join("cashpilot.db");
        assert_eq!(
            cookie(&snap),
            1,
            "SQLite backup API resets snapshot schema cookie to 1"
        );

        for attempt in 0..5 {
            let outcome = create_pre_upgrade_backup(&spec, &lock).unwrap();
            assert_eq!(
                outcome,
                BackupOutcome::AlreadyExists,
                "retry {attempt} on unchanged DB must return AlreadyExists"
            );
        }

        let mut names: Vec<String> = fs::read_dir(dir.path().join("backups"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![PRE_4_0_BACKUP_NAME.to_owned()],
            "unchanged retries must create zero archive folders"
        );
    }

    /// Minor 1 (p2v4 review): If a process crashes between renaming `backups/pre-4.0.0` to
    /// `backups/pre-4.0.0-1` and rewriting `manifest.name`, `restore_backup` must still accept
    /// and restore `pre-4.0.0-1`, while still rejecting unrelated folder names.
    #[test]
    fn minor1_archived_backup_with_pre_rename_manifest_name_is_restorable() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cashpilot.db");
        {
            let c = Connection::open(&db).unwrap();
            c.pragma_update(None, "user_version", 22).unwrap();
            c.execute_batch(
                "CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO config VALUES ('k', 'orig');",
            )
            .unwrap();
        }
        let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
        {
            let lock = MigrateLock::try_acquire(dir.path()).unwrap();
            assert!(matches!(
                create_pre_upgrade_backup(&spec, &lock).unwrap(),
                BackupOutcome::Created { .. }
            ));
        }

        // Simulate a crash immediately after fs::rename, before manifest.name is rewritten.
        let backups_root = dir.path().join("backups");
        fs::rename(
            backups_root.join(PRE_4_0_BACKUP_NAME),
            backups_root.join("pre-4.0.0-1"),
        )
        .unwrap();

        // Mutate live DB so restore proves real data recovery.
        {
            let c = Connection::open(&db).unwrap();
            c.execute("UPDATE config SET value = 'mutated' WHERE key = 'k'", [])
                .unwrap();
        }

        // Restoring `pre-4.0.0-1` with manifest.name still "pre-4.0.0" MUST succeed.
        restore_backup(dir.path(), "pre-4.0.0-1")
            .expect("archived backup with pre-rename manifest.name must be restorable");
        let val: String = Connection::open(&db)
            .unwrap()
            .query_row("SELECT value FROM config WHERE key = 'k'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(val, "orig");

        // An unrelated non-numeric suffix folder name must still be rejected.
        fs::rename(
            backups_root.join("pre-4.0.0-1"),
            backups_root.join("pre-4.0.0-evil"),
        )
        .unwrap();
        let err = restore_backup(dir.path(), "pre-4.0.0-evil").unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref msg) if msg.contains("does not match")),
            "non-numeric suffix folder must still be rejected, got {err:?}"
        );
    }
    /// Finding 3 (p2v5 review): an empty manifest name must not match a folder named
    /// `-<digits>`, even though `<label>` inside `<label>-<digits>` is accepted.
    #[test]
    fn nit3_empty_manifest_name_is_rejected_for_dash_digits_folder() {
        assert!(!is_valid_manifest_name_for_folder("", "-1"));
        assert!(!is_valid_manifest_name_for_folder("", "-12"));
        assert!(!is_valid_manifest_name_for_folder("", ""));
        assert!(is_valid_manifest_name_for_folder(
            "pre-4.0.0",
            "pre-4.0.0-1"
        ));
        assert!(is_valid_manifest_name_for_folder("pre-4.0.0", "pre-4.0.0"));

        let dir = tempfile::tempdir().unwrap();
        {
            let c = Connection::open(dir.path().join("cashpilot.db")).unwrap();
            c.pragma_update(None, "user_version", 22).unwrap();
        }
        let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        create_pre_upgrade_backup(&spec, &lock).unwrap();
        let mut manifest = read_manifest(
            &dir.path().join("backups").join(PRE_4_0_BACKUP_NAME),
            PRE_4_0_BACKUP_NAME,
        )
        .unwrap();
        manifest.name = String::new();
        let err = validate_manifest(&manifest, "-1").unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref msg) if msg.contains("does not match")),
            "empty manifest name in folder '-1' must be refused, got {err:?}"
        );
    }

    /// Finding 2 (p2v5 review): while another connection holds a read transaction, the
    /// checkpoint is busy and the main file lacks committed WAL frames. The retry must not trust
    /// the main file's hash: it takes a new snapshot that holds the new row, and records `None`.
    #[test]
    fn low2_busy_checkpoint_never_proves_db_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cashpilot.db");
        {
            let c = Connection::open(&db).unwrap();
            c.pragma_update(None, "journal_mode", "WAL").unwrap();
            c.pragma_update(None, "user_version", 22).unwrap();
            c.execute_batch(
                "CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO config VALUES ('k', 'orig');",
            )
            .unwrap();
        }
        let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        assert!(matches!(
            create_pre_upgrade_backup(&spec, &lock).unwrap(),
            BackupOutcome::Created { .. }
        ));
        let backups_root = dir.path().join("backups");
        let first =
            read_manifest(&backups_root.join(PRE_4_0_BACKUP_NAME), PRE_4_0_BACKUP_NAME).unwrap();
        assert!(first.source_db_sha256.is_some());

        // A reader pins the WAL before the new commit, so no frame can be checkpointed.
        let reader = Connection::open(&db).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM config;")
            .unwrap();
        {
            let w = Connection::open(&db).unwrap();
            w.execute("INSERT INTO config VALUES ('new', 'row')", [])
                .unwrap();
        }
        assert!(
            checkpoint_and_hash_sqlite(&db).unwrap().is_none(),
            "a busy checkpoint must not return a hash"
        );

        assert!(
            matches!(
                create_pre_upgrade_backup(&spec, &lock).unwrap(),
                BackupOutcome::Created { .. }
            ),
            "a busy checkpoint must not prove the DB unchanged"
        );
        let mut names: Vec<String> = fs::read_dir(&backups_root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["pre-4.0.0".to_owned(), "pre-4.0.0-1".to_owned()]
        );
        let fresh =
            read_manifest(&backups_root.join(PRE_4_0_BACKUP_NAME), PRE_4_0_BACKUP_NAME).unwrap();
        assert_eq!(
            fresh.source_db_sha256, None,
            "a busy checkpoint must record no source hash"
        );
        let rows: i64 =
            Connection::open(backups_root.join(PRE_4_0_BACKUP_NAME).join("cashpilot.db"))
                .unwrap()
                .query_row("SELECT count(*) FROM config WHERE key = 'new'", [], |r| {
                    r.get(0)
                })
                .unwrap();
        assert_eq!(
            rows, 1,
            "the new snapshot must hold the row committed to the WAL"
        );

        // Once the reader is gone the checkpoint completes, and the unchanged DB is reused.
        reader.execute_batch("COMMIT;").unwrap();
        drop(reader);
        assert_eq!(
            create_pre_upgrade_backup(&spec, &lock).unwrap(),
            BackupOutcome::AlreadyExists
        );
    }

    /// CodeRabbit (#1451): a manifest that lists both `a.txt` and `a.txt.restore.tmp` must be
    /// refused before restore deletes anything, so the live `a.txt.restore.tmp` survives.
    #[test]
    fn cr_restore_never_deletes_a_live_destination_as_a_stale_staging_file() {
        let dir = tempfile::tempdir().unwrap();
        let backup_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
        fs::create_dir_all(&backup_dir).unwrap();
        let mut files = BTreeMap::new();
        for (name, bytes) in [
            ("a.txt", b"old-a".as_slice()),
            ("a.txt.restore.tmp", b"old-tmp"),
        ] {
            fs::write(backup_dir.join(name), bytes).unwrap();
            files.insert(
                name.to_owned(),
                sha256_file(&backup_dir.join(name)).unwrap().0,
            );
        }
        let manifest = BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            name: PRE_4_0_BACKUP_NAME.to_owned(),
            source_app_version: None,
            files,
            sqlite_files: Vec::new(),
            source_db_present: false,
            source_user_version: None,
            source_db_sha256: None,
            scope: None,
            role: None,
        };
        write_manifest(&backup_dir, &manifest).unwrap();
        let live_tmp = dir.path().join("a.txt.restore.tmp");
        fs::write(&live_tmp, b"live-tmp").unwrap();

        let err = restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains("staging path")),
            "got {err:?}"
        );
        assert_eq!(fs::read(&live_tmp).unwrap(), b"live-tmp");
    }
    /// CodeRabbit (#1451, architecture Major): the worker's `.restore_unfinished` record holds
    /// services whose Docker-volume restore did not finish. A `/data` restore never rolls those
    /// volumes back, so it must keep the live record (a later hold included) and never write
    /// the snapshot's older copy. It refuses when the live record is not a regular file.
    #[test]
    fn cr_worker_restore_keeps_live_restore_unfinished_holds() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join(WORKER_RESTORE_RECORD_FILENAME);
        let older = b"slug-a vol-a:n1\n";
        let later = b"slug-a vol-a:n1\nslug-b vol-b:n2\n";
        fs::write(&record, older).unwrap();
        fs::write(dir.path().join("settings.json"), b"old").unwrap();
        let spec = BackupSpec::worker(dir.path(), PRE_4_0_BACKUP_NAME);
        {
            let lock = MigrateLock::try_acquire(dir.path()).unwrap();
            create_pre_upgrade_backup(&spec, &lock).unwrap();
        }
        let snap = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
        assert_eq!(
            fs::read(snap.join(WORKER_RESTORE_RECORD_FILENAME)).unwrap(),
            older
        );

        // A later volume restore failed: its hold is only in the live record.
        fs::write(&record, later).unwrap();
        fs::write(dir.path().join("settings.json"), b"new").unwrap();
        let report = restore_backup_keeping_live(dir.path(), PRE_4_0_BACKUP_NAME, &[]).unwrap();
        assert_eq!(
            report.kept_live,
            vec![WORKER_RESTORE_RECORD_FILENAME.to_owned()]
        );
        assert_eq!(fs::read(dir.path().join("settings.json")).unwrap(), b"old");
        assert_eq!(
            fs::read(&record).unwrap(),
            later,
            "the later hold must survive"
        );

        // No live record means no live hold: the snapshot's older record is not written back.
        fs::remove_file(&record).unwrap();
        restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
        assert!(
            !record.exists(),
            "a cleared hold must not come back from the snapshot"
        );

        // Fail closed: a live record restore cannot keep as a plain file refuses the restore.
        fs::create_dir(&record).unwrap();
        fs::write(dir.path().join("settings.json"), b"new").unwrap();
        let err = restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(WORKER_RESTORE_RECORD_FILENAME)),
            "got {err:?}"
        );
        assert_eq!(fs::read(dir.path().join("settings.json")).unwrap(), b"new");
    }

    /// CodeRabbit (#1451, pre_upgrade.rs:955): sidecar paths keep non-UTF-8 bytes of the data
    /// root, so restore removes the real `-wal` and the free-space estimate counts it.
    #[cfg(unix)]
    #[test]
    fn cr_sidecar_paths_keep_non_utf8_bytes() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let db = PathBuf::from(std::ffi::OsString::from_vec(
            b"/data\xff/cashpilot.db".to_vec(),
        ));
        let wal = path_with_suffix(&db, "-wal");
        assert_eq!(wal.as_os_str().as_bytes(), b"/data\xff/cashpilot.db-wal");
        assert_eq!(
            restore_tmp_path(&db).as_os_str().as_bytes(),
            b"/data\xff/cashpilot.db.restore.tmp"
        );
    }

    /// CodeRabbit (#1451, pre_upgrade.rs:619): a second file with a known database name is
    /// listed in `sqlite_files` by the producer, a new manifest that leaves one out is refused,
    /// and restore removes the sidecars of a known database name even in an older manifest.
    #[test]
    fn cr_every_known_database_name_is_listed_and_its_sidecars_removed() {
        let dir = tempfile::tempdir().unwrap();
        {
            let c = Connection::open(dir.path().join("cashpilot.db")).unwrap();
            c.pragma_update(None, "user_version", 22).unwrap();
        }
        fs::write(dir.path().join(".node-accounts.db"), b"stray").unwrap();
        let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
        {
            let lock = MigrateLock::try_acquire(dir.path()).unwrap();
            create_pre_upgrade_backup(&spec, &lock).unwrap();
        }
        let backup_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
        let mut manifest = read_manifest(&backup_dir, PRE_4_0_BACKUP_NAME).unwrap();
        assert!(
            manifest
                .sqlite_files
                .contains(&".node-accounts.db".to_owned())
        );

        // A new manifest that leaves it out is refused.
        manifest.sqlite_files.retain(|k| k != ".node-accounts.db");
        let mut bad = manifest.clone();
        let err = write_manifest(&backup_dir, &bad).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".node-accounts.db"))
        );

        // An older manifest that left it out still restores, and its sidecar is removed.
        bad.source_db_sha256 = None;
        let json = serde_json::to_vec_pretty(&bad).unwrap();
        fs::write(backup_dir.join(MANIFEST_FILENAME), json).unwrap();
        fs::write(dir.path().join(".node-accounts.db-wal"), b"stale wal").unwrap();
        restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
        assert!(!dir.path().join(".node-accounts.db-wal").exists());
    }

    fn worker_snapshot(dir: &Path) {
        let spec = BackupSpec::worker(dir, PRE_4_0_BACKUP_NAME);
        let lock = MigrateLock::try_acquire(dir).unwrap();
        create_pre_upgrade_backup(&spec, &lock).unwrap();
    }

    /// #1457: the restore stops at a record folder it cannot read, and says which and what to do.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_record_folder_is_named_and_nothing_is_restored() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("settings.json"), b"old").unwrap();
        worker_snapshot(root);
        fs::write(root.join("settings.json"), b"new").unwrap();
        let locked = root.join(".fence_gated_identity/x");
        fs::create_dir_all(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let root_reads_all = fs::read_dir(&locked).is_ok();

        let result = restore_backup_keeping_live(root, PRE_4_0_BACKUP_NAME, &[]);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        if root_reads_all {
            return;
        }
        let said = result.unwrap_err().to_string();
        assert!(said.contains(".fence_gated_identity/x"), "{said}");
        assert!(said.contains("chmod u+rwx"), "{said}");
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"new");
        assert!(!root.join(".restore-in-progress").exists());

        restore_backup_keeping_live(root, PRE_4_0_BACKUP_NAME, &[]).unwrap();
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old");
    }

    /// CodeRabbit (#1451, round 2 architecture Major): the LAN-fence guard's stop and
    /// failed-deploy records, and the per-container identity records, govern containers a
    /// `/data` restore never rolls back. Restore keeps the live copies: a later stop survives,
    /// and a mark that a start or redeploy cleared does not come back from the snapshot.
    #[test]
    fn cr_worker_restore_keeps_live_fence_records() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".fence_gated_stopped"), b"node-a\n").unwrap();
        fs::write(root.join(".fence_gated_failed"), b"node-x\n").unwrap();
        fs::create_dir(root.join(".fence_gated_identity")).unwrap();
        fs::write(root.join(".fence_gated_identity/node-a"), b"id-old").unwrap();
        fs::write(root.join("settings.json"), b"old").unwrap();
        worker_snapshot(root);

        // After the snapshot: the owner stopped node-b, a redeploy cleared node-x's mark, and
        // node-a now runs on a new identity.
        fs::write(root.join(".fence_gated_stopped"), b"node-a\nnode-b\n").unwrap();
        fs::remove_file(root.join(".fence_gated_failed")).unwrap();
        fs::write(root.join(".fence_gated_identity/node-a"), b"id-new").unwrap();
        fs::write(root.join("settings.json"), b"new").unwrap();

        let report = restore_backup_keeping_live(root, PRE_4_0_BACKUP_NAME, &[]).unwrap();
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old");
        assert_eq!(
            fs::read(root.join(".fence_gated_stopped")).unwrap(),
            b"node-a\nnode-b\n",
            "a later stop must survive"
        );
        assert!(
            !root.join(".fence_gated_failed").exists(),
            "a cleared failed-deploy mark must not come back"
        );
        assert_eq!(
            fs::read(root.join(".fence_gated_identity/node-a")).unwrap(),
            b"id-new"
        );
        for key in [
            ".fence_gated_failed",
            ".fence_gated_identity/node-a",
            ".fence_gated_stopped",
        ] {
            assert!(report.kept_live.contains(&key.to_owned()), "{key}");
        }
    }

    /// CodeRabbit (#1451, round 2 architecture Major): the proxy copy-move and tunnel-promotion
    /// journals record Docker operations a `/data` restore never rewinds. A later pending move
    /// (its record is its only trace) survives, and a stale promotion is not revived.
    #[test]
    fn cr_worker_restore_keeps_live_proxy_journals() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".proxied_moves"), b"move-1\n").unwrap();
        fs::write(root.join(".proxied_tunnel_promotions"), b"promo-1 id-1\n").unwrap();
        fs::write(root.join(".worker_id"), b"client-1").unwrap();
        worker_snapshot(root);

        fs::write(root.join(".proxied_moves"), b"move-1\nmove-2\n").unwrap();
        fs::remove_file(root.join(".proxied_tunnel_promotions")).unwrap();
        fs::write(root.join(".worker_id"), b"client-2").unwrap();

        restore_backup(root, PRE_4_0_BACKUP_NAME).unwrap();
        assert_eq!(fs::read(root.join(".worker_id")).unwrap(), b"client-1");
        assert_eq!(
            fs::read(root.join(".proxied_moves")).unwrap(),
            b"move-1\nmove-2\n",
            "a later pending move must survive"
        );
        assert!(
            !root.join(".proxied_tunnel_promotions").exists(),
            "a stale promotion record must not be revived"
        );
    }

    /// CodeRabbit (#1451, round 2 architecture Minor): once a worker snapshot was restored,
    /// what ran after the rollback can write a newer worker key. The next start archives the
    /// old snapshot and takes a fresh one, so a later restore cannot bring the old key back.
    #[test]
    fn cr_worker_takes_a_fresh_snapshot_after_a_restore() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".worker_key"), b"key-1").unwrap();
        worker_snapshot(root);
        let spec = BackupSpec::worker(root, PRE_4_0_BACKUP_NAME);
        // Control: a restart without a restore reuses the snapshot.
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            assert_eq!(
                create_pre_upgrade_backup(&spec, &lock).unwrap(),
                BackupOutcome::AlreadyExists
            );
        }

        restore_worker_backup(root, PRE_4_0_BACKUP_NAME).unwrap();
        // The rolled-back 3.x worker re-enrolled and saved a new key.
        fs::write(root.join(".worker_key"), b"key-2").unwrap();
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            assert!(matches!(
                create_pre_upgrade_backup(&spec, &lock).unwrap(),
                BackupOutcome::Created { .. }
            ));
            assert_eq!(
                create_pre_upgrade_backup(&spec, &lock).unwrap(),
                BackupOutcome::AlreadyExists,
                "the fresh snapshot is reused until it is restored"
            );
        }
        let backups = root.join("backups");
        assert_eq!(
            fs::read(backups.join(PRE_4_0_BACKUP_NAME).join(".worker_key")).unwrap(),
            b"key-2"
        );
        assert_eq!(
            fs::read(backups.join("pre-4.0.0-1").join(".worker_key")).unwrap(),
            b"key-1"
        );
        restore_worker_backup(root, PRE_4_0_BACKUP_NAME).unwrap();
        assert_eq!(fs::read(root.join(".worker_key")).unwrap(), b"key-2");
    }

    fn empty_manifest() -> BackupManifest {
        BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            name: PRE_4_0_BACKUP_NAME.to_owned(),
            source_app_version: None,
            files: BTreeMap::new(),
            sqlite_files: Vec::new(),
            source_db_present: false,
            source_user_version: None,
            source_db_sha256: None,
            scope: None,
            role: None,
        }
    }

    /// CodeRabbit (#1451, pre_upgrade.rs:1121): a first start that stopped after creating
    /// `cashpilot.db` and before its schema committed left a blank database next to an empty
    /// snapshot. The retry passes; a database with tables still refuses.
    #[test]
    fn cr_retry_after_interrupted_first_start_passes_on_a_blank_database() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let backup_dir = root.join("backups").join(PRE_4_0_BACKUP_NAME);
        fs::create_dir_all(&backup_dir).unwrap();
        write_manifest(&backup_dir, &empty_manifest()).unwrap();
        {
            let c = Connection::open(root.join("cashpilot.db")).unwrap();
            c.pragma_update(None, "journal_mode", "WAL").unwrap();
        }
        assert!(root.join("cashpilot.db").exists());
        let spec = BackupSpec::server(root, PRE_4_0_BACKUP_NAME);
        let lock = MigrateLock::try_acquire(root).unwrap();
        assert_eq!(
            create_pre_upgrade_backup(&spec, &lock).unwrap(),
            BackupOutcome::AlreadyExists
        );

        // Control: once the database holds a table, the empty snapshot cannot protect it.
        Connection::open(root.join("cashpilot.db"))
            .unwrap()
            .execute_batch("CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);")
            .unwrap();
        let err = create_pre_upgrade_backup(&spec, &lock).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains("delete the empty")),
            "got {err:?}"
        );
    }

    /// CodeRabbit (#1451, pre_upgrade.rs:1199): a secondary database's sidecars are never
    /// payload. The backup takes its committed WAL frames through SQLite instead, and restore
    /// refuses a manifest that lists a sidecar.
    #[test]
    fn cr_secondary_database_sidecars_are_never_payload() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        {
            let c = Connection::open(root.join("cashpilot.db")).unwrap();
            c.pragma_update(None, "user_version", 22).unwrap();
        }
        // A second known database with a committed row still only in its WAL.
        let holder = Connection::open(root.join(".node-accounts.db")).unwrap();
        holder.pragma_update(None, "journal_mode", "WAL").unwrap();
        holder
            .execute_batch(
                "PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE accounts (slug TEXT, account_id TEXT);
                 INSERT INTO accounts VALUES ('s', 'a-1');",
            )
            .unwrap();
        assert!(root.join(".node-accounts.db-wal").exists());

        let spec = BackupSpec::server(root, PRE_4_0_BACKUP_NAME);
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            create_pre_upgrade_backup(&spec, &lock).unwrap();
        }
        drop(holder);
        let backup_dir = root.join("backups").join(PRE_4_0_BACKUP_NAME);
        let manifest = read_manifest(&backup_dir, PRE_4_0_BACKUP_NAME).unwrap();
        let sidecars: Vec<&String> = manifest
            .files
            .keys()
            .filter(|k| is_known_sqlite_sidecar(k, &manifest.sqlite_files))
            .collect();
        assert!(
            sidecars.is_empty(),
            "sidecars stored as payload: {sidecars:?}"
        );
        let rows: i64 = Connection::open(backup_dir.join(".node-accounts.db"))
            .unwrap()
            .query_row("SELECT count(*) FROM accounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1, "the copy must hold the row committed to the WAL");

        // Restore refuses a manifest that lists a sidecar, before touching anything.
        let mut bad = manifest.clone();
        fs::write(backup_dir.join("cashpilot.db-wal"), b"wal").unwrap();
        bad.files.insert(
            "cashpilot.db-wal".to_owned(),
            sha256_file(&backup_dir.join("cashpilot.db-wal")).unwrap().0,
        );
        write_manifest(&backup_dir, &bad).unwrap();
        fs::write(root.join("cashpilot.db-wal"), b"live").unwrap();
        let err = restore_backup(root, PRE_4_0_BACKUP_NAME).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains("sidecar") && m.contains("restore never writes a sidecar") && !m.contains("rename")),
            "got {err:?}"
        );
        assert_eq!(fs::read(root.join("cashpilot.db-wal")).unwrap(), b"live");
    }

    /// CodeRabbit (#1451, pre_upgrade.rs:1346): an older manifest that the reader accepts but
    /// the current writer would refuse is archived as it is, and the fresh snapshot follows.
    #[test]
    fn cr_archive_keeps_a_legacy_manifest_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        {
            let c = Connection::open(root.join("cashpilot.db")).unwrap();
            c.pragma_update(None, "user_version", 22).unwrap();
            c.execute_batch(
                "CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO config VALUES ('k', 'orig');",
            )
            .unwrap();
        }
        fs::write(root.join(".node-accounts.db"), b"stray").unwrap();
        let spec = BackupSpec::server(root, PRE_4_0_BACKUP_NAME);
        let lock = MigrateLock::try_acquire(root).unwrap();
        create_pre_upgrade_backup(&spec, &lock).unwrap();
        let backup_dir = root.join("backups").join(PRE_4_0_BACKUP_NAME);
        let mut legacy = read_manifest(&backup_dir, PRE_4_0_BACKUP_NAME).unwrap();
        legacy.sqlite_files.retain(|k| k != ".node-accounts.db");
        let legacy_json = serde_json::to_vec_pretty(&legacy).unwrap();
        fs::write(backup_dir.join(MANIFEST_FILENAME), &legacy_json).unwrap();
        read_manifest(&backup_dir, PRE_4_0_BACKUP_NAME).unwrap();

        Connection::open(root.join("cashpilot.db"))
            .unwrap()
            .execute("INSERT INTO config VALUES ('new', 'row')", [])
            .unwrap();
        assert!(matches!(
            create_pre_upgrade_backup(&spec, &lock).unwrap(),
            BackupOutcome::Created { .. }
        ));
        let archived = root.join("backups").join("pre-4.0.0-1");
        assert_eq!(
            fs::read(archived.join(MANIFEST_FILENAME)).unwrap(),
            legacy_json
        );
        verify_backup_readonly(root, "pre-4.0.0-1", true).unwrap();
    }

    /// CodeRabbit (#1451, pre_upgrade.rs:1516, security): a first attempt that wrote
    /// `.fernet_key` and then failed leaves a marker; a retry that would now keep the key live
    /// would leave that copy behind while reporting it skipped. The retry must use the same
    /// set of kept files; the unchanged plan resumes.
    #[test]
    fn cr_restore_retry_must_keep_the_same_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".fernet_key"), b"snapshot-key").unwrap();
        fs::write(root.join("a.txt"), b"old").unwrap();
        worker_snapshot(root);
        let backup_dir = root.join("backups").join(PRE_4_0_BACKUP_NAME);
        let (manifest_sha256, _) = sha256_file(&backup_dir.join(MANIFEST_FILENAME)).unwrap();

        // The first attempt kept nothing, wrote the key and stopped before finishing.
        let marker = RestoreInProgressMarker {
            backup_name: PRE_4_0_BACKUP_NAME.to_owned(),
            manifest_sha256,
            kept_live: Vec::new(),
            role: None,
        };
        let marker_path = root.join(RESTORE_IN_PROGRESS_FILENAME);
        fs::write(&marker_path, serde_json::to_vec(&marker).unwrap()).unwrap();
        fs::write(root.join("a.txt"), b"new").unwrap();

        let err =
            restore_backup_keeping_live(root, PRE_4_0_BACKUP_NAME, &[".fernet_key"]).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::RestoreInProgress(_)),
            "got {err:?}"
        );
        assert!(marker_path.exists(), "the marker must stay");
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"new");

        // The unchanged plan resumes and clears the marker.
        restore_backup_keeping_live(root, PRE_4_0_BACKUP_NAME, &[]).unwrap();
        assert!(!marker_path.exists());
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"old");
    }

    /// CodeRabbit (#1451, pre_upgrade.rs:1539): the live `.restore_unfinished` is checked even
    /// when the snapshot has none, so a live path restore cannot keep refuses the restore.
    #[test]
    fn cr_live_worker_hold_is_checked_without_a_snapshot_copy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("settings.json"), b"old").unwrap();
        worker_snapshot(root);
        fs::write(root.join("settings.json"), b"new").unwrap();
        fs::create_dir(root.join(WORKER_RESTORE_RECORD_FILENAME)).unwrap();
        let err = restore_backup(root, PRE_4_0_BACKUP_NAME).unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(WORKER_RESTORE_RECORD_FILENAME)),
            "got {err:?}"
        );
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"new");
        // Control: a regular live hold, or none, restores.
        fs::remove_dir(root.join(WORKER_RESTORE_RECORD_FILENAME)).unwrap();
        restore_backup(root, PRE_4_0_BACKUP_NAME).unwrap();
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old");
    }

    /// Round 3 review (blocker 1): when SQLite cannot read a second known database (here its
    /// WAL is unreadable), the backup must fail, not fall back to a plain copy that drops the
    /// committed WAL rows and still verifies. Control: a file without SQLite's header is still
    /// copied as it is.
    #[cfg(unix)]
    #[test]
    fn r3_unreadable_secondary_wal_never_publishes_a_backup() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        {
            let c = Connection::open(root.join("cashpilot.db")).unwrap();
            c.pragma_update(None, "user_version", 22).unwrap();
        }
        let holder = Connection::open(root.join(".node-accounts.db")).unwrap();
        holder.pragma_update(None, "journal_mode", "WAL").unwrap();
        holder
            .execute_batch(
                "PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE accounts (slug TEXT, account_id TEXT);
                 PRAGMA wal_checkpoint(TRUNCATE);
                 INSERT INTO accounts VALUES ('s', 'a-1');",
            )
            .unwrap();
        let wal = root.join(".node-accounts.db-wal");
        let shm = root.join(".node-accounts.db-shm");
        fs::set_permissions(&wal, fs::Permissions::from_mode(0o000)).unwrap();
        fs::set_permissions(&shm, fs::Permissions::from_mode(0o000)).unwrap();
        // A runner that reads mode-000 files anyway (root) cannot make the WAL unreadable.
        if fs::File::open(&wal).is_ok() {
            fs::set_permissions(&wal, fs::Permissions::from_mode(0o600)).unwrap();
            fs::set_permissions(&shm, fs::Permissions::from_mode(0o600)).unwrap();
            return;
        }

        let spec = BackupSpec::server(root, PRE_4_0_BACKUP_NAME);
        let result = {
            let lock = MigrateLock::try_acquire(root).unwrap();
            create_pre_upgrade_backup(&spec, &lock)
        };
        fs::set_permissions(&wal, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&shm, fs::Permissions::from_mode(0o600)).unwrap();
        drop(holder);
        assert!(result.is_err(), "got {result:?}");
        assert!(
            !root
                .join("backups")
                .join(PRE_4_0_BACKUP_NAME)
                .join(MANIFEST_FILENAME)
                .exists(),
            "a backup that lost committed rows must never be published"
        );

        // Control: junk under a known name is not a database, and is copied as it is.
        let junk = tempfile::tempdir().unwrap();
        {
            let c = Connection::open(junk.path().join("cashpilot.db")).unwrap();
            c.pragma_update(None, "user_version", 22).unwrap();
        }
        fs::write(
            junk.path().join(".node-accounts.db"),
            b"stray bytes, no header",
        )
        .unwrap();
        let spec = BackupSpec::server(junk.path(), PRE_4_0_BACKUP_NAME);
        let lock = MigrateLock::try_acquire(junk.path()).unwrap();
        create_pre_upgrade_backup(&spec, &lock).unwrap();
        assert_eq!(
            fs::read(
                junk.path()
                    .join("backups")
                    .join(PRE_4_0_BACKUP_NAME)
                    .join(".node-accounts.db")
            )
            .unwrap(),
            b"stray bytes, no header"
        );
    }

    /// Round 3 review (blocker 2): restoring a numbered archive rolls `/data` back too, so the
    /// worker's automatic snapshot must be retaken on the next start; a later default restore
    /// must then bring back the key saved after that rollback, never an older one.
    #[test]
    fn r3_restoring_a_numbered_archive_refreshes_the_worker_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let spec = BackupSpec::worker(root, PRE_4_0_BACKUP_NAME);
        let snapshot = || {
            let lock = MigrateLock::try_acquire(root).unwrap();
            create_pre_upgrade_backup(&spec, &lock).unwrap()
        };
        fs::write(root.join(".worker_key"), b"key-1").unwrap();
        snapshot();
        restore_worker_backup(root, PRE_4_0_BACKUP_NAME).unwrap();
        fs::write(root.join(".worker_key"), b"key-2").unwrap();
        assert!(matches!(snapshot(), BackupOutcome::Created { .. }));
        // Roll back to the archived first generation, then the rolled-back worker saves key 3.
        restore_worker_backup(root, "pre-4.0.0-1").unwrap();
        assert_eq!(fs::read(root.join(".worker_key")).unwrap(), b"key-1");
        fs::write(root.join(".worker_key"), b"key-3").unwrap();
        assert!(
            matches!(snapshot(), BackupOutcome::Created { .. }),
            "a restore of any folder must refresh the automatic snapshot"
        );
        restore_worker_backup(root, PRE_4_0_BACKUP_NAME).unwrap();
        assert_eq!(fs::read(root.join(".worker_key")).unwrap(), b"key-3");
    }

    /// Round 3 review (finding 5): the free-space estimate counts a second known database's
    /// WAL, because the backup copies that database through SQLite with its WAL frames.
    #[test]
    fn r3_estimate_counts_a_secondary_database_wal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".node-accounts.db"), b"db").unwrap();
        fs::write(root.join(".node-accounts.db-wal"), vec![0u8; 1 << 20]).unwrap();
        let spec = BackupSpec::server(root, PRE_4_0_BACKUP_NAME);
        assert!(estimate_backup_bytes(&spec).unwrap() >= SAFETY_MARGIN_BYTES + (1 << 20));
    }

    /// Copy a WAL database pair into `dir` as `name` while its writer is still open, so the
    /// committed row exists only in the copied `-wal`. With `checkpoint_table`, the table is
    /// checkpointed into the main file first and only the row stays in the WAL.
    fn copy_wal_pair(dir: &Path, name: &str, checkpoint_table: bool) {
        let scratch = tempfile::tempdir().unwrap();
        let src = scratch.path().join("src.db");
        let c = Connection::open(&src).unwrap();
        c.pragma_update(None, "journal_mode", "WAL").unwrap();
        c.execute_batch("PRAGMA wal_autocheckpoint = 0; CREATE TABLE t (v TEXT);")
            .unwrap();
        if checkpoint_table {
            c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        }
        c.execute("INSERT INTO t VALUES ('committed')", []).unwrap();
        fs::copy(&src, dir.join(name)).unwrap();
        fs::copy(
            path_with_suffix(&src, "-wal"),
            path_with_suffix(&dir.join(name), "-wal"),
        )
        .unwrap();
        drop(c);
    }

    fn assert_refused_untouched(root: &Path, spec: &BackupSpec, wal: &Path) {
        let before = fs::read(wal).unwrap();
        assert!(!before.is_empty());
        let result = {
            let lock = MigrateLock::try_acquire(root).unwrap();
            create_pre_upgrade_backup(spec, &lock)
        };
        assert!(
            matches!(result, Err(PreUpgradeError::UnsafeDatabase(_))),
            "got {result:?}"
        );
        assert_eq!(
            fs::read(wal).unwrap(),
            before,
            "the WAL must stay as it was"
        );
        assert!(
            !root
                .join("backups")
                .join(&spec.label)
                .join(MANIFEST_FILENAME)
                .exists(),
            "no backup may be published"
        );
    }

    /// Round 3b review (blocker 1): a second known database whose header is damaged, with its
    /// committed row only in the WAL, was copied as a plain file that verified and lost the
    /// row on restore. The backup now refuses and leaves the WAL as it was, whether SQLite
    /// would report NotADatabase (read-only main) or CannotOpen (unreadable WAL).
    #[cfg(unix)]
    #[test]
    fn r3b_damaged_secondary_database_with_wal_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        for unreadable_wal in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            {
                let c = Connection::open(root.join("cashpilot.db")).unwrap();
                c.pragma_update(None, "user_version", 22).unwrap();
            }
            copy_wal_pair(root, ".node-accounts.db", true);
            let main = root.join(".node-accounts.db");
            let wal = root.join(".node-accounts.db-wal");
            let mut bytes = fs::read(&main).unwrap();
            bytes[0] = b'X';
            fs::write(&main, bytes).unwrap();
            let spec = BackupSpec::server(root, PRE_4_0_BACKUP_NAME);
            if unreadable_wal {
                // The check reads only the main file; the WAL's size is enough.
                fs::set_permissions(&wal, fs::Permissions::from_mode(0o000)).unwrap();
                let result = {
                    let lock = MigrateLock::try_acquire(root).unwrap();
                    create_pre_upgrade_backup(&spec, &lock)
                };
                fs::set_permissions(&wal, fs::Permissions::from_mode(0o600)).unwrap();
                assert!(
                    matches!(result, Err(PreUpgradeError::UnsafeDatabase(_))),
                    "got {result:?}"
                );
                assert!(
                    !root
                        .join("backups")
                        .join(PRE_4_0_BACKUP_NAME)
                        .join(MANIFEST_FILENAME)
                        .exists()
                );
            } else {
                fs::set_permissions(&main, fs::Permissions::from_mode(0o400)).unwrap();
                assert_refused_untouched(root, &spec, &wal);
            }
        }
    }

    /// Round 3b review (blocker 2): a zero-byte main file with a recoverable WAL. SQLite deletes
    /// the WAL of a main file without a whole page when it opens it, so the backup used to
    /// destroy the only copy of the data and publish an empty database. It now refuses before
    /// any SQLite open, for a second known database and for the worker's own database.
    #[test]
    fn r3b_zero_byte_database_with_wal_is_refused_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        {
            let c = Connection::open(root.join("cashpilot.db")).unwrap();
            c.pragma_update(None, "user_version", 22).unwrap();
        }
        copy_wal_pair(root, ".node-accounts.db", false);
        fs::write(root.join(".node-accounts.db"), b"").unwrap();
        let spec = BackupSpec::server(root, PRE_4_0_BACKUP_NAME);
        assert_refused_untouched(root, &spec, &root.join(".node-accounts.db-wal"));

        let worker = tempfile::tempdir().unwrap();
        copy_wal_pair(worker.path(), ".node-accounts.db", false);
        fs::write(worker.path().join(".node-accounts.db"), b"").unwrap();
        let spec = BackupSpec::worker(worker.path(), PRE_4_0_BACKUP_NAME);
        assert_refused_untouched(
            worker.path(),
            &spec,
            &worker.path().join(".node-accounts.db-wal"),
        );
        assert_eq!(
            fs::read(worker.path().join(".node-accounts.db")).unwrap(),
            b""
        );
    }

    /// A known database's WAL whose main file is missing would be left out of the backup: the
    /// backup refuses. Control: a healthy pair is backed up with its WAL row.
    #[test]
    fn r3b_orphan_wal_is_refused_and_a_healthy_pair_is_captured() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        {
            let c = Connection::open(root.join("cashpilot.db")).unwrap();
            c.pragma_update(None, "user_version", 22).unwrap();
        }
        copy_wal_pair(root, ".node-accounts.db", false);
        fs::remove_file(root.join(".node-accounts.db")).unwrap();
        let spec = BackupSpec::server(root, PRE_4_0_BACKUP_NAME);
        assert_refused_untouched(root, &spec, &root.join(".node-accounts.db-wal"));

        let ok = tempfile::tempdir().unwrap();
        {
            let c = Connection::open(ok.path().join("cashpilot.db")).unwrap();
            c.pragma_update(None, "user_version", 22).unwrap();
        }
        copy_wal_pair(ok.path(), ".node-accounts.db", true);
        let spec = BackupSpec::server(ok.path(), PRE_4_0_BACKUP_NAME);
        {
            let lock = MigrateLock::try_acquire(ok.path()).unwrap();
            create_pre_upgrade_backup(&spec, &lock).unwrap();
        }
        let rows: i64 = Connection::open(
            ok.path()
                .join("backups")
                .join(PRE_4_0_BACKUP_NAME)
                .join(".node-accounts.db"),
        )
        .unwrap()
        .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
        .unwrap();
        assert_eq!(rows, 1);
    }

    /// Round 3c review: a main file with a valid header but cut short (fewer pages than its
    /// header counts, or partway through a page) passed the check, took the WAL in a checkpoint
    /// and was published as a malformed backup. It is refused and its WAL stays as it was.
    #[test]
    fn r3c_truncated_database_with_wal_is_refused() {
        let probe = tempfile::tempdir().unwrap();
        copy_wal_pair(probe.path(), "p.db", true);
        let full = fs::read(probe.path().join("p.db")).unwrap();
        let page = u64::from(u16::from_be_bytes([full[16], full[17]]));
        let pages = u32::from_be_bytes([full[28], full[29], full[30], full[31]]);
        assert!(pages >= 2, "the fixture needs a page to cut");
        for cut in [u64::from(pages - 1) * page, u64::from(pages) * page - 100] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            {
                let c = Connection::open(root.join("cashpilot.db")).unwrap();
                c.pragma_update(None, "user_version", 22).unwrap();
            }
            copy_wal_pair(root, ".node-accounts.db", true);
            let main = root.join(".node-accounts.db");
            let bytes = fs::read(&main).unwrap();
            fs::write(&main, &bytes[..usize::try_from(cut).unwrap()]).unwrap();
            let spec = BackupSpec::server(root, PRE_4_0_BACKUP_NAME);
            assert_refused_untouched(root, &spec, &root.join(".node-accounts.db-wal"));
        }
    }

    /// Round 3c review: on Windows a symlinked `-wal` reports length 0 through its own metadata,
    /// so it looked absent and a zero-byte main beside it was not refused. A symlinked sidecar
    /// now counts as present. Skipped when this Windows account may not create symlinks.
    #[cfg(windows)]
    #[test]
    fn r3c_symlinked_wal_counts_as_present_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let target = root.join("elsewhere-wal");
        fs::write(&target, b"wal bytes").unwrap();
        fs::write(root.join(".node-accounts.db"), b"").unwrap();
        let link = root.join(".node-accounts.db-wal");
        if let Err(e) = std::os::windows::fs::symlink_file(&target, &link) {
            eprintln!("skipped: cannot create a symlink here: {e}");
            return;
        }
        let result = check_database_recoverable(&root.join(".node-accounts.db"));
        assert!(
            matches!(result, Err(PreUpgradeError::UnsafeDatabase(_))),
            "got {result:?}"
        );
    }

    /// Round 5 review (PRRT_kwDORwZVOM7FdKxA): worker restore must remove 4.0-created identity
    /// files (`.worker_key`, `.node-accounts.db` and its sidecars) when the snapshot did not hold
    /// them, while keeping live Docker state records untouched and refusing unsafe symlinks.
    #[test]
    fn r5_worker_restore_removes_omitted_identity_files_and_keeps_docker_records() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // 3.x worker snapshot has `.worker_id` only (no `.worker_key`, no `.node-accounts.db`).
        fs::write(root.join(".worker_id"), "id-from-3x").unwrap();
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            create_pre_upgrade_backup(&BackupSpec::worker(root, PRE_4_0_BACKUP_NAME), &lock)
                .unwrap();
        }

        // 4.0 worker enrols, writes `.worker_key`, creates `.node-accounts.db` (with WAL), and
        // has a live Docker record `.routed`.
        fs::write(root.join(".worker_id"), "id-from-4").unwrap();
        fs::write(root.join(".worker_key"), "key-from-4").unwrap();
        {
            let conn = Connection::open(root.join(".node-accounts.db")).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.execute_batch(
                "CREATE TABLE accounts(slug TEXT, instance INTEGER, account_id TEXT);
                 INSERT INTO accounts VALUES ('s', 1, 'acc-4');",
            )
            .unwrap();
        }
        fs::write(root.join(".node-accounts.db-wal"), b"wal-bytes").unwrap();
        fs::write(root.join(".routed"), "1").unwrap();

        restore_worker_backup(root, PRE_4_0_BACKUP_NAME).unwrap();

        assert_eq!(
            fs::read_to_string(root.join(".worker_id")).unwrap(),
            "id-from-3x"
        );
        assert!(
            !root.join(".worker_key").exists(),
            "worker restore must remove 4.0-created .worker_key absent from snapshot"
        );
        assert!(
            !root.join(".node-accounts.db").exists(),
            "worker restore must remove 4.0-created .node-accounts.db absent from snapshot"
        );
        assert!(
            !root.join(".node-accounts.db-wal").exists(),
            "worker restore must remove sidecars of omitted .node-accounts.db"
        );
        assert_eq!(
            fs::read_to_string(root.join(".routed")).unwrap(),
            "1",
            "live Docker state records must remain untouched"
        );

        // Safety check: an unsafe symlink at an omitted identity file refuses before modifying anything.
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let secret = outside.path().join("outside-file");
            fs::write(&secret, "keep-me").unwrap();
            std::os::unix::fs::symlink(&secret, root.join(".worker_key")).unwrap();
            let err = restore_worker_backup(root, PRE_4_0_BACKUP_NAME).unwrap_err();
            assert!(
                matches!(err, PreUpgradeError::CorruptBackup(_)),
                "symlinked omitted identity file must be refused, got {err:?}"
            );
            assert_eq!(fs::read_to_string(&secret).unwrap(), "keep-me");
        }
    }

    /// Round 5 review (outside-diff Minor at store.rs:399): `MigrateLock` must bind to the
    /// canonical root captured at acquisition so retargeting a symlink alias cannot make
    /// `is_for_root` match a different directory.
    #[cfg(unix)]
    #[test]
    fn r5_migrate_lock_stays_bound_to_canonical_root_after_symlink_retarget() {
        let base = tempfile::tempdir().unwrap();
        let old_dir = base.path().join("old");
        let new_dir = base.path().join("new");
        fs::create_dir_all(&old_dir).unwrap();
        fs::create_dir_all(&new_dir).unwrap();
        let alias = base.path().join("current");
        std::os::unix::fs::symlink(&old_dir, &alias).unwrap();

        let lock = MigrateLock::try_acquire(&alias).unwrap();
        assert!(lock.is_for_root(&alias));
        assert!(lock.is_for_root(&old_dir));

        // Retarget symlink `current` from `old` to `new`.
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&new_dir, &alias).unwrap();

        assert!(
            !lock.is_for_root(&alias),
            "lock acquired on old target must not match retargeted symlink alias"
        );
        assert!(!lock.is_for_root(&new_dir));
        assert!(lock.is_for_root(&old_dir));

        let err =
            create_pre_upgrade_backup(&BackupSpec::server(&alias, PRE_4_0_BACKUP_NAME), &lock)
                .unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(_)),
            "backup against retargeted symlink must be refused, got {err:?}"
        );
    }

    /// CodeRabbit (#1451, round 6, 4960642959): omitted worker identity removal must use
    /// filesystem identity rather than ASCII case folding. On case-sensitive filesystems, a
    /// snapshot holding `.WORKER_KEY` (and no `.worker_key`) must still remove a 4.0-created
    /// `.worker_key`; on case-insensitive filesystems, the restored `.WORKER_KEY` alias must not
    /// be deleted.
    #[test]
    fn r6_omitted_identity_removal_respects_file_identity() {
        let dir = tempfile::tempdir().unwrap();
        let probe_lo = dir.path().join(".cp_case_probe");
        let probe_hi = dir.path().join(".CP_CASE_PROBE");
        fs::write(&probe_lo, b"p").unwrap();
        let case_insensitive = same_file_identity(&probe_lo, &probe_hi);
        let _ = fs::remove_file(&probe_lo);

        // Verify `same_file_identity` distinguishes two different files and equates hard links.
        let file_a = dir.path().join("file_a");
        let file_b = dir.path().join("file_b");
        let file_a_link = dir.path().join("file_a_link");
        fs::write(&file_a, b"a").unwrap();
        fs::write(&file_b, b"b").unwrap();
        fs::hard_link(&file_a, &file_a_link).unwrap();
        assert!(same_file_identity(&file_a, &file_a));
        assert!(same_file_identity(&file_a, &file_a_link));
        assert!(!same_file_identity(&file_a, &file_b));
        let _ = fs::remove_file(&file_a);
        let _ = fs::remove_file(&file_b);
        let _ = fs::remove_file(&file_a_link);

        // Snapshot contains `.WORKER_KEY` only (no `.worker_key`).
        let backup_root = dir.path().join("worker");
        fs::create_dir_all(&backup_root).unwrap();
        fs::write(backup_root.join(".WORKER_KEY"), b"upper-payload").unwrap();
        {
            let lock = MigrateLock::try_acquire(&backup_root).unwrap();
            create_pre_upgrade_backup(
                &BackupSpec::worker(&backup_root, PRE_4_0_BACKUP_NAME),
                &lock,
            )
            .unwrap();
        }
        // Remove `.WORKER_KEY` and simulate 4.0 creating `.worker_key`.
        fs::remove_file(backup_root.join(".WORKER_KEY")).unwrap();
        fs::write(backup_root.join(".worker_key"), b"v4-enrolled-key").unwrap();

        restore_worker_backup(&backup_root, PRE_4_0_BACKUP_NAME).unwrap();

        assert_eq!(
            fs::read(backup_root.join(".WORKER_KEY")).unwrap(),
            b"upper-payload",
            "restored .WORKER_KEY must be present with snapshot contents"
        );
        if !case_insensitive {
            assert!(
                !backup_root.join(".worker_key").exists(),
                "on a case-sensitive filesystem, distinct 4.0 .worker_key must be removed"
            );
        }
    }

    /// Round 7 M2: when the snapshot holds `.WORKER_KEY` and live `/data` holds neither spelling,
    /// the post-rename `manifest_dest_ids` filter must prevent omitted-identity removal of
    /// `.worker_key` from deleting the `.WORKER_KEY` just restored on case-insensitive filesystems.
    #[test]
    fn r7_worker_restore_keeps_newly_restored_case_variant_key() {
        let dir = tempfile::tempdir().unwrap();
        let backup_root = dir.path().join("worker");
        fs::create_dir_all(&backup_root).unwrap();
        fs::write(backup_root.join(".WORKER_KEY"), b"upper-payload").unwrap();
        {
            let lock = MigrateLock::try_acquire(&backup_root).unwrap();
            create_pre_upgrade_backup(
                &BackupSpec::worker(&backup_root, PRE_4_0_BACKUP_NAME),
                &lock,
            )
            .unwrap();
        }
        // Leave live dir with neither `.WORKER_KEY` nor `.worker_key`.
        fs::remove_file(backup_root.join(".WORKER_KEY")).unwrap();

        restore_worker_backup(&backup_root, PRE_4_0_BACKUP_NAME).unwrap();

        assert_eq!(
            fs::read(backup_root.join(".WORKER_KEY")).unwrap(),
            b"upper-payload",
            "post-rename omitted-identity filter must not delete the restored .WORKER_KEY"
        );
    }

    /// Round 8 (Major, pre_upgrade.rs:1389): a table-free v0 snapshot left by an interrupted
    /// first start must NOT be reused for a populated v23 database with `allow_target_version_backup`.
    /// It must be archived as stale and replaced by a fresh snapshot of the populated v23 DB,
    /// while a populated v22 snapshot is still preserved on a failed-conversion retry.
    #[test]
    fn r8_blank_v0_snapshot_not_reused_for_populated_v23_db() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cashpilot.db");

        // 1. Create a table-free v0 database and snapshot it (simulating interrupted first start).
        {
            let conn = Connection::open(&db).unwrap();
            conn.pragma_update(None, "user_version", 0).unwrap();
        }
        {
            let lock = MigrateLock::try_acquire(dir.path()).unwrap();
            let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
            assert!(matches!(
                create_pre_upgrade_backup(&spec, &lock).unwrap(),
                BackupOutcome::Created { .. }
            ));
        }

        // 2. Replace live DB with a populated schema-only v23 database.
        fs::remove_file(&db).unwrap();
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch("CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            conn.execute("INSERT INTO config VALUES ('k', 'plain')", [])
                .unwrap();
            conn.pragma_update(None, "user_version", 23).unwrap();
        }

        // 3. Running backup with `allow_target_version_backup = true` must NOT return AlreadyExists:
        //    it must archive the blank v0 snapshot and capture the populated v23 DB.
        {
            let lock = MigrateLock::try_acquire(dir.path()).unwrap();
            let mut spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
            spec.allow_target_version_backup = true;
            let outcome = create_pre_upgrade_backup(&spec, &lock).unwrap();
            assert!(
                matches!(outcome, BackupOutcome::Created { .. }),
                "blank v0 snapshot must be archived and replaced for populated v23 DB, got {outcome:?}"
            );
        }
        assert!(
            dir.path()
                .join("backups")
                .join(format!("{PRE_4_0_BACKUP_NAME}-1"))
                .join(MANIFEST_FILENAME)
                .is_file(),
            "old blank v0 snapshot must be archived under pre-4.0.0-1"
        );
        let manifest = read_manifest(
            &dir.path().join("backups").join(PRE_4_0_BACKUP_NAME),
            PRE_4_0_BACKUP_NAME,
        )
        .unwrap();
        assert_eq!(manifest.source_user_version, Some(23));
        let snap_db = dir
            .path()
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .join("cashpilot.db");
        let conn = Connection::open_with_flags(
            sqlite_immutable_ro_uri(&snap_db),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .unwrap();
        let val: String = conn
            .query_row("SELECT value FROM config WHERE key = 'k'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(val, "plain");

        // 4. Control (r6 Arch-a): a populated v22 snapshot MUST still be kept on v23 retry.
        let dir2 = tempfile::tempdir().unwrap();
        let db2 = dir2.path().join("cashpilot.db");
        {
            let conn = Connection::open(&db2).unwrap();
            conn.execute_batch("CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            conn.execute("INSERT INTO config VALUES ('k', 'v22-row')", [])
                .unwrap();
            conn.pragma_update(None, "user_version", 22).unwrap();
        }
        {
            let lock = MigrateLock::try_acquire(dir2.path()).unwrap();
            let spec = BackupSpec::server(dir2.path(), PRE_4_0_BACKUP_NAME);
            assert!(matches!(
                create_pre_upgrade_backup(&spec, &lock).unwrap(),
                BackupOutcome::Created { .. }
            ));
        }
        {
            let conn = Connection::open(&db2).unwrap();
            conn.pragma_update(None, "user_version", 23).unwrap();
        }
        {
            let lock = MigrateLock::try_acquire(dir2.path()).unwrap();
            let mut spec = BackupSpec::server(dir2.path(), PRE_4_0_BACKUP_NAME);
            spec.allow_target_version_backup = true;
            assert_eq!(
                create_pre_upgrade_backup(&spec, &lock).unwrap(),
                BackupOutcome::AlreadyExists,
                "populated v22 snapshot must be preserved on v23 retry"
            );
        }
    }

    /// Round 8 (Major, main.rs:76): `database_only` (file-mode) and `server` (folder-mode)
    /// snapshots must never substitute for each other in either direction; the original recovery
    /// point is preserved under `<label>-1` and a fresh snapshot matching the requested scope is
    /// created under `<label>`.
    #[test]
    fn r8_database_only_and_data_dir_snapshots_do_not_substitute() {
        // Direction 1: file-mode (`database-only`) followed by folder-mode (`data-dir`).
        let dir1 = tempfile::tempdir().unwrap();
        let db1 = dir1.path().join("cashpilot.db");
        {
            let conn = Connection::open(&db1).unwrap();
            conn.execute_batch("CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            conn.pragma_update(None, "user_version", 22).unwrap();
        }
        fs::write(dir1.path().join(".fernet_key"), b"local-key-bytes").unwrap();
        {
            let lock = MigrateLock::try_acquire(dir1.path()).unwrap();
            let file_spec =
                BackupSpec::database_only(dir1.path(), "cashpilot.db", PRE_4_0_BACKUP_NAME);
            assert!(matches!(
                create_pre_upgrade_backup(&file_spec, &lock).unwrap(),
                BackupOutcome::Created { .. }
            ));
            // Same-mode retry still returns AlreadyExists.
            assert_eq!(
                create_pre_upgrade_backup(&file_spec, &lock).unwrap(),
                BackupOutcome::AlreadyExists
            );
            // Folder-mode must NOT reuse the database-only snapshot.
            let dir_spec = BackupSpec::server(dir1.path(), PRE_4_0_BACKUP_NAME);
            assert!(
                matches!(
                    create_pre_upgrade_backup(&dir_spec, &lock).unwrap(),
                    BackupOutcome::Created { .. }
                ),
                "folder-mode must not reuse a database-only snapshot"
            );
        }
        let m_dir1 = read_manifest(
            &dir1.path().join("backups").join(PRE_4_0_BACKUP_NAME),
            PRE_4_0_BACKUP_NAME,
        )
        .unwrap();
        assert_eq!(m_dir1.scope, Some(BackupScope::DataDir));
        assert!(m_dir1.files.contains_key(".fernet_key"));
        let arch1_name = format!("{PRE_4_0_BACKUP_NAME}-1");
        let m_arch1 =
            read_manifest(&dir1.path().join("backups").join(&arch1_name), &arch1_name).unwrap();
        assert_eq!(m_arch1.scope, Some(BackupScope::DatabaseOnly));
        assert!(!m_arch1.files.contains_key(".fernet_key"));

        // Direction 2: folder-mode (`data-dir`) followed by file-mode (`database-only`).
        let dir2 = tempfile::tempdir().unwrap();
        let db2 = dir2.path().join("cashpilot.db");
        {
            let conn = Connection::open(&db2).unwrap();
            conn.execute_batch("CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            conn.pragma_update(None, "user_version", 22).unwrap();
        }
        fs::write(dir2.path().join("sibling.txt"), b"sibling-data").unwrap();
        {
            let lock = MigrateLock::try_acquire(dir2.path()).unwrap();
            let dir_spec = BackupSpec::server(dir2.path(), PRE_4_0_BACKUP_NAME);
            assert!(matches!(
                create_pre_upgrade_backup(&dir_spec, &lock).unwrap(),
                BackupOutcome::Created { .. }
            ));
            // File-mode must NOT reuse the folder-mode snapshot.
            let file_spec =
                BackupSpec::database_only(dir2.path(), "cashpilot.db", PRE_4_0_BACKUP_NAME);
            assert!(
                matches!(
                    create_pre_upgrade_backup(&file_spec, &lock).unwrap(),
                    BackupOutcome::Created { .. }
                ),
                "file-mode must not reuse a folder-mode snapshot"
            );
        }
        let m_dir2 = read_manifest(
            &dir2.path().join("backups").join(PRE_4_0_BACKUP_NAME),
            PRE_4_0_BACKUP_NAME,
        )
        .unwrap();
        assert_eq!(m_dir2.scope, Some(BackupScope::DatabaseOnly));
        assert!(!m_dir2.files.contains_key("sibling.txt"));
        let arch2_name = format!("{PRE_4_0_BACKUP_NAME}-1");
        let m_arch2 =
            read_manifest(&dir2.path().join("backups").join(&arch2_name), &arch2_name).unwrap();
        assert_eq!(m_arch2.scope, Some(BackupScope::DataDir));
        assert!(m_arch2.files.contains_key("sibling.txt"));
    }

    /// Round 8 (Minor, pre_upgrade.rs:1990): omitted worker identity files hard-linked to a
    /// manifest entry before restore must NOT be skipped by pre-restore inode identity. After
    /// `fs::rename` replaces the manifest entry with a new inode, the separate hard link still
    /// points to the pre-restore inode and must be removed, while live Docker records stay live.
    #[test]
    fn r8_worker_restore_removes_hard_linked_omitted_key() {
        let dir = tempfile::tempdir().unwrap();
        let backup_root = dir.path().join("worker");
        fs::create_dir_all(&backup_root).unwrap();

        // Snapshot contains `snapshot_key` (not `.worker_key`).
        fs::write(backup_root.join("snapshot_key"), b"snapshot-payload").unwrap();
        {
            let lock = MigrateLock::try_acquire(&backup_root).unwrap();
            create_pre_upgrade_backup(
                &BackupSpec::worker(&backup_root, PRE_4_0_BACKUP_NAME),
                &lock,
            )
            .unwrap();
        }

        // Before restore: mutate `snapshot_key` and hard-link `.worker_key` to it, plus add a
        // live Docker record that must stay untouched.
        fs::write(backup_root.join("snapshot_key"), b"old-live-payload").unwrap();
        fs::hard_link(
            backup_root.join("snapshot_key"),
            backup_root.join(".worker_key"),
        )
        .unwrap();
        fs::write(backup_root.join(".isolation_on"), b"1").unwrap();

        restore_worker_backup(&backup_root, PRE_4_0_BACKUP_NAME).unwrap();

        assert_eq!(
            fs::read(backup_root.join("snapshot_key")).unwrap(),
            b"snapshot-payload"
        );
        assert!(
            !backup_root.join(".worker_key").exists(),
            "hard-linked omitted .worker_key must be removed after restore replaces snapshot_key"
        );
        assert_eq!(
            fs::read(backup_root.join(".isolation_on")).unwrap(),
            b"1",
            "live Docker record must remain unchanged"
        );

        // On case-sensitive filesystems (Linux), also test the exact `.WORKER_KEY` / `.worker_key`
        // hard-link pair.
        let probe_lo = dir.path().join(".r8_case_probe");
        let probe_hi = dir.path().join(".R8_CASE_PROBE");
        fs::write(&probe_lo, b"p").unwrap();
        let case_insensitive = same_file_identity(&probe_lo, &probe_hi);
        let _ = fs::remove_file(&probe_lo);
        if !case_insensitive {
            let cs_root = dir.path().join("worker_cs");
            fs::create_dir_all(&cs_root).unwrap();
            fs::write(cs_root.join(".WORKER_KEY"), b"upper-snap").unwrap();
            {
                let lock = MigrateLock::try_acquire(&cs_root).unwrap();
                create_pre_upgrade_backup(
                    &BackupSpec::worker(&cs_root, PRE_4_0_BACKUP_NAME),
                    &lock,
                )
                .unwrap();
            }
            fs::write(cs_root.join(".WORKER_KEY"), b"old-live").unwrap();
            fs::hard_link(cs_root.join(".WORKER_KEY"), cs_root.join(".worker_key")).unwrap();

            restore_worker_backup(&cs_root, PRE_4_0_BACKUP_NAME).unwrap();

            assert_eq!(
                fs::read(cs_root.join(".WORKER_KEY")).unwrap(),
                b"upper-snap"
            );
            assert!(
                !cs_root.join(".worker_key").exists(),
                "hard-linked .worker_key must be removed on case-sensitive FS"
            );
        }
    }

    /// Round 8b (Minor 1): a scope-less `pre-4.0.0` manifest written by a pre-round-8 file-mode
    /// (`database-only`) run must NOT be reused by folder-mode (`BackupSpec::server`), which must
    /// archive it under `pre-4.0.0-1` and take a fresh `data-dir` snapshot including `.fernet_key`.
    /// Conversely, a scope-less worker folder manifest containing non-DB files must still be
    /// reused (`AlreadyExists`) so workers do not re-snapshot their live 4.0 state.
    #[test]
    fn r8b_scopeless_db_only_manifest_not_reused_for_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cashpilot.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch("CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            conn.pragma_update(None, "user_version", 22).unwrap();
        }
        fs::write(dir.path().join(".fernet_key"), b"local-key-bytes").unwrap();

        let manifest_path = dir
            .path()
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .join("manifest.json");
        {
            let lock = MigrateLock::try_acquire(dir.path()).unwrap();
            let file_spec =
                BackupSpec::database_only(dir.path(), "cashpilot.db", PRE_4_0_BACKUP_NAME);
            assert!(matches!(
                create_pre_upgrade_backup(&file_spec, &lock).unwrap(),
                BackupOutcome::Created { .. }
            ));

            // Strip `scope` from manifest.json to reproduce a pre-round-8 file-mode manifest.
            let mut raw: serde_json::Value =
                serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
            raw.as_object_mut().unwrap().remove("scope");
            fs::write(&manifest_path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();

            let dir_spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
            assert!(
                matches!(
                    create_pre_upgrade_backup(&dir_spec, &lock).unwrap(),
                    BackupOutcome::Created { .. }
                ),
                "folder-mode must not reuse a scope-less database-only manifest"
            );
        }

        let m_new = read_manifest(
            &dir.path().join("backups").join(PRE_4_0_BACKUP_NAME),
            PRE_4_0_BACKUP_NAME,
        )
        .unwrap();
        assert_eq!(m_new.scope, Some(BackupScope::DataDir));
        assert!(m_new.files.contains_key("cashpilot.db"));
        assert!(m_new.files.contains_key(".fernet_key"));

        let arch_name = format!("{PRE_4_0_BACKUP_NAME}-1");
        let m_arch =
            read_manifest(&dir.path().join("backups").join(&arch_name), &arch_name).unwrap();
        assert_eq!(m_arch.scope, None);
        assert_eq!(
            m_arch.files.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["cashpilot.db"]
        );

        // Worker control: a scope-less worker manifest with non-DB files must still return
        // AlreadyExists so workers running 4.0 do not overwrite `pre-4.0.0`.
        let wdir = tempfile::tempdir().unwrap();
        fs::write(wdir.path().join(".worker_key"), b"worker-key-bytes").unwrap();
        let w_manifest_path = wdir
            .path()
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .join("manifest.json");
        {
            let lock = MigrateLock::try_acquire(wdir.path()).unwrap();
            let worker_spec = BackupSpec::worker(wdir.path(), PRE_4_0_BACKUP_NAME);
            assert!(matches!(
                create_pre_upgrade_backup(&worker_spec, &lock).unwrap(),
                BackupOutcome::Created { .. }
            ));
            let mut raw: serde_json::Value =
                serde_json::from_slice(&fs::read(&w_manifest_path).unwrap()).unwrap();
            raw.as_object_mut().unwrap().remove("scope");
            fs::write(&w_manifest_path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();

            assert_eq!(
                create_pre_upgrade_backup(&worker_spec, &lock).unwrap(),
                BackupOutcome::AlreadyExists,
                "scope-less worker manifest with non-DB files must still be reused"
            );
        }
    }

    /// Round 9 (Major, pre_upgrade.rs:68): `.routed` and `.isolation_on` are live Docker state
    /// records. When present in the snapshot and later modified or removed live, worker restore
    /// must preserve the live state instead of overwriting or recreating them.
    #[test]
    fn r9_worker_restore_preserves_live_routed_and_isolation_on() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".worker_id"), b"snap-worker").unwrap();
        fs::write(root.join(".routed"), b"old-route\n").unwrap();
        fs::write(root.join(".isolation_on"), b"1\n").unwrap();
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            create_pre_upgrade_backup(&BackupSpec::worker(root, PRE_4_0_BACKUP_NAME), &lock)
                .unwrap();
        }
        // Mutate .routed and remove .isolation_on after the snapshot.
        fs::write(root.join(".worker_id"), b"new-worker").unwrap();
        fs::write(root.join(".routed"), b"live-route\n").unwrap();
        fs::remove_file(root.join(".isolation_on")).unwrap();

        let report = restore_worker_backup(root, PRE_4_0_BACKUP_NAME).unwrap();
        assert_eq!(fs::read(root.join(".worker_id")).unwrap(), b"snap-worker");
        assert_eq!(
            fs::read(root.join(".routed")).unwrap(),
            b"live-route\n",
            "live .routed must not be overwritten by snapshot copy"
        );
        assert!(
            !root.join(".isolation_on").exists(),
            "removed .isolation_on must not be recreated from snapshot"
        );
        assert!(report.kept_live.iter().any(|k| k == ".routed"));
        assert!(report.kept_live.iter().any(|k| k == ".isolation_on"));
    }

    /// Round 9 (Major, pre_upgrade.rs:1417 + Arch Minor): switching backup scope during a
    /// conversion retry after schema 23 committed must refuse rather than archiving the v22
    /// `pre-4.0.0` rollback point and replacing it with a v23 intermediate snapshot.
    #[test]
    fn r9_conversion_retry_scope_switch_keeps_pre23_rollback_point() {
        // Direction 1: directory-mode v22 snapshot, schema 23 commits, retry in database-only mode.
        let dir1 = tempfile::tempdir().unwrap();
        let db1 = dir1.path().join("cashpilot.db");
        {
            let conn = Connection::open(&db1).unwrap();
            conn.execute_batch("CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            conn.pragma_update(None, "user_version", 22).unwrap();
        }
        fs::write(dir1.path().join(".fernet_key"), b"key-bytes").unwrap();
        {
            let lock = MigrateLock::try_acquire(dir1.path()).unwrap();
            let dir_spec = BackupSpec::server(dir1.path(), PRE_4_0_BACKUP_NAME);
            assert!(matches!(
                create_pre_upgrade_backup(&dir_spec, &lock).unwrap(),
                BackupOutcome::Created { .. }
            ));
            // Simulate schema 23 committing while plaintext conversion has not finished.
            let conn = Connection::open(&db1).unwrap();
            conn.pragma_update(None, "user_version", 23).unwrap();
            drop(conn);

            let mut file_spec =
                BackupSpec::database_only(dir1.path(), "cashpilot.db", PRE_4_0_BACKUP_NAME);
            file_spec.allow_target_version_backup = true;
            let err = create_pre_upgrade_backup(&file_spec, &lock)
                .expect_err("scope switch on v23 conversion retry must refuse");
            assert!(
                matches!(err, PreUpgradeError::ScopeSwitchRefused(_)),
                "expected ScopeSwitchRefused, got {err:?}"
            );
            let msg = err.to_string();
            assert!(
                !msg.contains("backup integrity check failed"),
                "scope switch refusal must not say backup integrity check failed: {msg}"
            );
            assert!(
                msg.contains("data-dir") && msg.contains("compat upgrade --data-dir"),
                "scope switch refusal must name existing data-dir scope and retry command: {msg}"
            );
        }
        let m1 = read_manifest(
            &dir1.path().join("backups").join(PRE_4_0_BACKUP_NAME),
            PRE_4_0_BACKUP_NAME,
        )
        .unwrap();
        assert_eq!(m1.source_user_version, Some(22));
        assert_eq!(m1.scope, Some(BackupScope::DataDir));
        assert!(
            !dir1
                .path()
                .join("backups")
                .join(format!("{PRE_4_0_BACKUP_NAME}-1"))
                .exists(),
            "original pre-23 snapshot must not be archived away"
        );

        // Direction 2: database-only v22 snapshot, schema 23 commits, retry in directory mode.
        let dir2 = tempfile::tempdir().unwrap();
        let db2 = dir2.path().join("cashpilot.db");
        {
            let conn = Connection::open(&db2).unwrap();
            conn.execute_batch("CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            conn.pragma_update(None, "user_version", 22).unwrap();
        }
        {
            let lock = MigrateLock::try_acquire(dir2.path()).unwrap();
            let file_spec =
                BackupSpec::database_only(dir2.path(), "cashpilot.db", PRE_4_0_BACKUP_NAME);
            assert!(matches!(
                create_pre_upgrade_backup(&file_spec, &lock).unwrap(),
                BackupOutcome::Created { .. }
            ));
            let conn = Connection::open(&db2).unwrap();
            conn.pragma_update(None, "user_version", 23).unwrap();
            drop(conn);

            let mut dir_spec = BackupSpec::server(dir2.path(), PRE_4_0_BACKUP_NAME);
            dir_spec.allow_target_version_backup = true;
            let err = create_pre_upgrade_backup(&dir_spec, &lock)
                .expect_err("scope switch from database-only to data-dir on v23 retry must refuse");
            assert!(
                matches!(err, PreUpgradeError::ScopeSwitchRefused(_)),
                "expected ScopeSwitchRefused, got {err:?}"
            );
            let msg = err.to_string();
            assert!(
                !msg.contains("backup integrity check failed"),
                "scope switch refusal must not say backup integrity check failed: {msg}"
            );
            assert!(
                msg.contains("database-only") && msg.contains("upgrade --database"),
                "scope switch refusal must name existing database-only scope and retry command: {msg}"
            );
        }
        let m2 = read_manifest(
            &dir2.path().join("backups").join(PRE_4_0_BACKUP_NAME),
            PRE_4_0_BACKUP_NAME,
        )
        .unwrap();
        assert_eq!(m2.source_user_version, Some(22));
        assert_eq!(m2.scope, Some(BackupScope::DatabaseOnly));
        assert!(
            !dir2
                .path()
                .join("backups")
                .join(format!("{PRE_4_0_BACKUP_NAME}-1"))
                .exists(),
            "original pre-23 database-only snapshot must not be archived away"
        );
    }

    /// Round 9 (Minor, pre_upgrade.rs:2053): worker restore must accept a verified empty
    /// fresh-install snapshot and remove worker identity files (and SQLite sidecars) created
    /// after that snapshot.
    #[test]
    fn r9_worker_restore_applies_verified_empty_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            let outcome =
                create_pre_upgrade_backup(&BackupSpec::worker(root, PRE_4_0_BACKUP_NAME), &lock)
                    .unwrap();
            assert!(matches!(
                outcome,
                BackupOutcome::Created {
                    files_backed_up: 0,
                    ..
                }
            ));
        }
        // Worker creates identity files and .node-accounts.db after the empty snapshot.
        fs::write(root.join(".worker_key"), b"key").unwrap();
        fs::write(root.join(".worker_id"), b"wid").unwrap();
        {
            let conn = Connection::open(root.join(".node-accounts.db")).unwrap();
            let _: String = conn
                .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
                .unwrap();
            conn.execute_batch(
                "CREATE TABLE accounts (id TEXT); INSERT INTO accounts VALUES ('a');",
            )
            .unwrap();
        }
        let report = restore_worker_backup(root, PRE_4_0_BACKUP_NAME).unwrap();
        assert!(report.manifest.files.is_empty());
        assert!(!root.join(".worker_key").exists());
        assert!(!root.join(".worker_id").exists());
        assert!(!root.join(".node-accounts.db").exists());
        assert!(!root.join(".node-accounts.db-wal").exists());
        assert!(!root.join(".node-accounts.db-shm").exists());
        assert!(root.join("backups").join(RESTORED_STAMP_FILENAME).is_file());
    }

    /// Round 9 (Arch Major): `restore_worker_backup` must refuse a server snapshot so pointing
    /// the worker binary at a server data directory can never restore `.fernet_key` beside the DB.
    #[test]
    fn r9_worker_restore_refuses_server_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = root.join("cashpilot.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch("CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            conn.pragma_update(None, "user_version", 22).unwrap();
        }
        fs::write(root.join(".fernet_key"), b"secret-key-bytes").unwrap();
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            create_pre_upgrade_backup(&BackupSpec::server(root, PRE_4_0_BACKUP_NAME), &lock)
                .unwrap();
        }
        // Operator removed .fernet_key under external-key policy.
        fs::remove_file(root.join(".fernet_key")).unwrap();

        let err = restore_worker_backup(root, PRE_4_0_BACKUP_NAME)
            .expect_err("worker restore must refuse a server snapshot");
        assert!(
            matches!(err, PreUpgradeError::WrongRole(_)),
            "expected WrongRole, got {err:?}"
        );
        let msg = err.to_string();
        assert!(
            !msg.contains("backup integrity check failed"),
            "role refusal must not say backup integrity check failed: {msg}"
        );
        assert!(
            msg.contains("server") && msg.contains("cashpilot-server"),
            "role refusal must name the snapshot role and matching binary: {msg}"
        );
        assert!(
            !root.join(".fernet_key").exists(),
            "refused restore must not write .fernet_key back"
        );
    }

    /// Round 9 (Arch Major): `restore_server_backup_keeping_live_where` must refuse a worker
    /// snapshot, refuse a role-less manifest, and bind `.restore-in-progress` to the role so the
    /// other binary cannot resume it.
    #[test]
    fn r9_server_restore_refuses_worker_and_unproven_snapshots() {
        // 1. Worker snapshot refused by server restore.
        let wdir = tempfile::tempdir().unwrap();
        fs::write(wdir.path().join(".worker_key"), b"wkey").unwrap();
        {
            let lock = MigrateLock::try_acquire(wdir.path()).unwrap();
            create_pre_upgrade_backup(&BackupSpec::worker(wdir.path(), PRE_4_0_BACKUP_NAME), &lock)
                .unwrap();
        }
        let err = restore_server_backup_keeping_live_where(
            wdir.path(),
            PRE_4_0_BACKUP_NAME,
            &[],
            |_, _| false,
        )
        .expect_err("server restore must refuse a worker snapshot");
        assert!(matches!(err, PreUpgradeError::WrongRole(_)));
        let msg = err.to_string();
        assert!(!msg.contains("backup integrity check failed"), "{msg}");
        assert!(
            msg.contains("worker") && msg.contains("cashpilot-worker"),
            "{msg}"
        );

        // 2. Role-less manifest refused by both roles.
        let adir = tempfile::tempdir().unwrap();
        let bdir = adir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
        fs::create_dir_all(&bdir).unwrap();
        fs::write(bdir.join("note.txt"), b"ambiguous").unwrap();
        let (sha, _) = sha256_file(&bdir.join("note.txt")).unwrap();
        let mut files = BTreeMap::new();
        files.insert("note.txt".to_owned(), sha);
        let legacy = BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            name: PRE_4_0_BACKUP_NAME.to_owned(),
            source_app_version: None,
            files,
            sqlite_files: Vec::new(),
            source_db_present: false,
            source_user_version: None,
            source_db_sha256: None,
            scope: None,
            role: None,
        };
        write_manifest(&bdir, &legacy).unwrap();
        assert!(matches!(
            restore_server_backup_keeping_live_where(
                adir.path(),
                PRE_4_0_BACKUP_NAME,
                &[],
                |_, _| false
            ),
            Err(PreUpgradeError::WrongRole(_))
        ));
        assert!(matches!(
            restore_worker_backup(adir.path(), PRE_4_0_BACKUP_NAME),
            Err(PreUpgradeError::WrongRole(_))
        ));

        // 3. `.restore-in-progress` written by server role cannot be resumed by worker role.
        let mdir = tempfile::tempdir().unwrap();
        fs::write(mdir.path().join(".worker_key"), b"wkey").unwrap();
        {
            let lock = MigrateLock::try_acquire(mdir.path()).unwrap();
            create_pre_upgrade_backup(&BackupSpec::worker(mdir.path(), PRE_4_0_BACKUP_NAME), &lock)
                .unwrap();
        }
        let manifest_path = mdir
            .path()
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .join(MANIFEST_FILENAME);
        let (manifest_sha256, _) = sha256_file(&manifest_path).unwrap();
        let wrong_role_marker = serde_json::to_vec(&RestoreInProgressMarker {
            backup_name: PRE_4_0_BACKUP_NAME.to_owned(),
            manifest_sha256,
            kept_live: Vec::new(),
            role: Some(BackupRole::Server),
        })
        .unwrap();
        fs::write(
            mdir.path().join(RESTORE_IN_PROGRESS_FILENAME),
            wrong_role_marker,
        )
        .unwrap();
        assert!(matches!(
            restore_worker_backup(mdir.path(), PRE_4_0_BACKUP_NAME),
            Err(PreUpgradeError::RestoreInProgress(_))
        ));
    }

    /// Round 9 (Minor, pre_upgrade.rs:1457): free-space preflight probes the existing backup
    /// directory or `backups/` parent when present, falling back to `spec.root` only when
    /// neither exists yet.
    #[test]
    fn r9_free_space_probes_existing_backup_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let backups_root = root.join("backups");
        let backup_dir = backups_root.join(PRE_4_0_BACKUP_NAME);

        // Neither exists -> falls back to root.
        assert_eq!(
            free_space_probe_path(&backup_dir, &backups_root, root),
            root
        );

        // `backups/` exists (e.g. separate mount) -> probes `backups/`.
        fs::create_dir_all(&backups_root).unwrap();
        assert_eq!(
            free_space_probe_path(&backup_dir, &backups_root, root),
            backups_root.as_path()
        );

        // `backups/pre-4.0.0/` exists -> probes `backup_dir`.
        fs::create_dir_all(&backup_dir).unwrap();
        assert_eq!(
            free_space_probe_path(&backup_dir, &backups_root, root),
            backup_dir.as_path()
        );
    }

    /// Round 9 (Major, pre_upgrade.rs:2657): SQLite backup bounds `Busy`/`Locked` retries with a
    /// deadline instead of looping forever while holding `.migrate.lock`, and still succeeds when
    /// a transient exclusive lock releases before the deadline.
    #[test]
    fn r9_sqlite_backup_bounds_contention_retries() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("secondary.db");
        {
            let conn = Connection::open(&src).unwrap();
            conn.execute_batch(
                "CREATE TABLE t (id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1);",
            )
            .unwrap();
        }

        // 1. Exclusive lock held past the deadline -> returns Sqlite busy error promptly.
        // Run on a background thread with `recv_timeout` so an unbounded retry fails instead of hanging.
        let locker = Connection::open(&src).unwrap();
        locker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let src_for_fail = src.clone();
        let dest_fail = dir.path().join("dest_fail.db");
        let (fail_tx, fail_rx) = std::sync::mpsc::channel();
        let fail_handle = std::thread::spawn(move || {
            let res = sqlite_backup_file_synced_with_timeout(
                &src_for_fail,
                &dest_fail,
                Duration::from_millis(120),
            );
            let _ = fail_tx.send(res);
        });
        let err = fail_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("bounded retry must time out promptly instead of hanging")
            .expect_err("persistent exclusive lock must time out");
        assert!(
            matches!(err, PreUpgradeError::Sqlite(_)),
            "unexpected error: {err:?}"
        );
        locker.execute_batch("ROLLBACK").unwrap();
        drop(locker);
        fail_handle.join().unwrap();

        // 2. Transient exclusive lock released before the deadline -> backup finishes cleanly.
        let src_clone = src.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let conn = Connection::open(&src_clone).unwrap();
            conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
            tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(80));
            conn.execute_batch("ROLLBACK").unwrap();
        });
        rx.recv().unwrap();
        let dest_ok = dir.path().join("dest_ok.db");
        sqlite_backup_file_synced_with_timeout(&src, &dest_ok, Duration::from_secs(2))
            .expect("transient lock released before deadline must allow backup to finish");
        handle.join().unwrap();
        let verify = Connection::open(&dest_ok).unwrap();
        let count: i64 = verify
            .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    /// Round 9b (F1 + F2): every role-less manifest (even one containing `cashpilot.db` or
    /// `.worker_key`) must be refused outright without using "backup integrity check failed".
    #[test]
    fn r9b_roleless_manifest_with_db_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cashpilot.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch("CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            conn.pragma_update(None, "user_version", 22).unwrap();
        }
        {
            let lock = MigrateLock::try_acquire(dir.path()).unwrap();
            create_pre_upgrade_backup(&BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME), &lock)
                .unwrap();
        }
        let manifest_path = dir
            .path()
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .join(MANIFEST_FILENAME);
        let mut raw: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        raw.as_object_mut().unwrap().remove("role");
        fs::write(&manifest_path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();

        let err = restore_server_backup_keeping_live_where(
            dir.path(),
            PRE_4_0_BACKUP_NAME,
            &[],
            |_, _| false,
        )
        .expect_err("role-less manifest must be refused outright");
        let msg = err.to_string();
        assert!(
            !msg.contains("backup integrity check failed"),
            "role refusal must not say backup integrity check failed: {msg}"
        );
        assert!(
            msg.contains("server") && msg.contains("role"),
            "role refusal must name the expected role: {msg}"
        );
        assert!(matches!(err, PreUpgradeError::WrongRole(_)));
    }

    /// Round 9b (F5): `create_pre_upgrade_backup_inner` must pass the nearest existing backup
    /// ancestor (`backups/` or `backups/<label>`) to `check_free_space_at`, not `&spec.root`.
    #[test]
    fn r9b_create_backup_probes_existing_backup_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        let root = resolve_data_root(dir.path()).unwrap();
        fs::write(root.join(".worker_key"), b"wkey").unwrap();

        // When `backups/` exists (e.g. a separate mount), free-space preflight must probe `backups/`.
        let backups_root = root.join("backups");
        fs::create_dir_all(&backups_root).unwrap();
        let mut probed = PathBuf::new();
        {
            let lock = MigrateLock::try_acquire(&root).unwrap();
            let spec = BackupSpec::worker(&root, PRE_4_0_BACKUP_NAME);
            create_pre_upgrade_backup_inner(
                &spec,
                &lock,
                None,
                None,
                SQLITE_BACKUP_CONTENTION_TIMEOUT,
                Some(&mut probed),
            )
            .unwrap();
        }
        assert_eq!(
            probed, backups_root,
            "create_pre_upgrade_backup must probe backups/ when it exists, not spec.root"
        );

        // When `backups/<label>` already exists (incomplete manifest-less dir), probe `backups/<label>`.
        let incomplete_dir = backups_root.join("pre-4.0.0-retry");
        fs::create_dir_all(&incomplete_dir).unwrap();
        let mut probed2 = PathBuf::new();
        {
            let lock = MigrateLock::try_acquire(&root).unwrap();
            let spec = BackupSpec::worker(&root, "pre-4.0.0-retry");
            create_pre_upgrade_backup_inner(
                &spec,
                &lock,
                None,
                None,
                SQLITE_BACKUP_CONTENTION_TIMEOUT,
                Some(&mut probed2),
            )
            .unwrap();
        }
        assert_eq!(
            probed2, incomplete_dir,
            "create_pre_upgrade_backup must probe backups/<label> when it exists"
        );
    }

    /// Round 9b (F6): a timed-out SQLite backup during `create_pre_upgrade_backup` must leave no
    /// `manifest.json` (so `inspect_existing_backup_readonly` reports `Missing`), and a retry
    /// after the lock releases must wipe the incomplete directory and publish a valid manifest.
    #[test]
    fn r9b_sqlite_backup_timeout_publishes_no_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // Secondary known SQLite DB discovered by the folder walk (not the spec's primary DB,
        // so folder scan and header checks pass and contention hits `sqlite_backup_file_synced_with_timeout`).
        let secondary = root.join("cashpilot.db");
        {
            let conn = Connection::open(&secondary).unwrap();
            conn.execute_batch(
                "CREATE TABLE accounts (id TEXT); INSERT INTO accounts VALUES ('a');",
            )
            .unwrap();
        }

        let locker = Connection::open(&secondary).unwrap();
        locker.execute_batch("BEGIN EXCLUSIVE").unwrap();

        let root_buf = root.to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let lock = MigrateLock::try_acquire(&root_buf).unwrap();
            let spec = BackupSpec::worker(&root_buf, PRE_4_0_BACKUP_NAME);
            let res = create_pre_upgrade_backup_inner(
                &spec,
                &lock,
                None,
                None,
                Duration::from_millis(120),
                None,
            );
            let _ = tx.send(res);
        });
        let err = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("create_pre_upgrade_backup must time out promptly")
            .expect_err("locked SQLite DB must fail backup creation");
        assert!(
            matches!(err, PreUpgradeError::Sqlite(_)),
            "expected Sqlite timeout error, got {err:?}"
        );
        locker.execute_batch("ROLLBACK").unwrap();
        drop(locker);
        handle.join().unwrap();

        let backup_dir = root.join("backups").join(PRE_4_0_BACKUP_NAME);
        assert!(
            !backup_dir.join(MANIFEST_FILENAME).exists(),
            "timed-out backup must never publish manifest.json"
        );
        assert_eq!(
            inspect_existing_backup_readonly(root, PRE_4_0_BACKUP_NAME).unwrap(),
            ExistingBackupState::Missing,
            "manifest-less directory after timeout must not be treated as valid"
        );

        // Retry after the lock is released succeeds cleanly and publishes manifest.json.
        let lock = MigrateLock::try_acquire(root).unwrap();
        let spec = BackupSpec::worker(root, PRE_4_0_BACKUP_NAME);
        assert!(matches!(
            create_pre_upgrade_backup(&spec, &lock).unwrap(),
            BackupOutcome::Created { .. }
        ));
        assert!(backup_dir.join(MANIFEST_FILENAME).is_file());
    }

    /// Round 10 (Arch Major): worker Docker-record keep-live rules apply only to worker backups.
    /// A server backup of a custom database whose filename matches a worker Docker record (e.g.
    /// `.routed`) must restore that database instead of skipping it and returning `Ok`, and a
    /// server restore must refuse fail-closed if any `sqlite_files` entry is placed in `kept_live`.
    #[test]
    fn r10_server_restore_restores_db_named_like_worker_record_and_refuses_skipped_db() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db_name = ".routed";
        let db_path = root.join(db_name);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "PRAGMA user_version = 22; CREATE TABLE items (v TEXT); INSERT INTO items VALUES ('v22');",
            )
            .unwrap();
        }
        let spec = BackupSpec::custom_database(root, PRE_4_0_BACKUP_NAME, db_name);
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            assert!(matches!(
                create_pre_upgrade_backup(&spec, &lock).unwrap(),
                BackupOutcome::Created { .. }
            ));
        }

        // Simulate upgrade advancing the selected database to schema 23.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch("PRAGMA user_version = 23; UPDATE items SET v = 'v23';")
                .unwrap();
        }

        // Server restore must not classify `.routed` as a worker Docker record.
        let report = restore_server_backup_keeping_live_where(root, &spec.label, &[], |_, _| false)
            .expect("server restore of custom DB named .routed must succeed");
        assert!(
            report.kept_live.is_empty(),
            "server restore must not keep .routed live as a worker record, got {:?}",
            report.kept_live
        );
        {
            let conn = Connection::open(&db_path).unwrap();
            let version: i64 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            let val: String = conn
                .query_row("SELECT v FROM items", [], |r| r.get(0))
                .unwrap();
            assert_eq!(version, 22, "selected DB must be restored to schema 22");
            assert_eq!(val, "v22");
        }

        // Fail closed: if a keep_live rule would skip a server manifest's SQLite entry, refuse.
        let err =
            restore_server_backup_keeping_live_where(root, &spec.label, &[db_name], |_, _| false)
                .expect_err("server restore must refuse when a sqlite_files entry is skipped");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(db_name)),
            "expected CorruptBackup naming {db_name}, got {err:?}"
        );

        // The generic role-less API must refuse too: the guard follows the manifest role.
        let err = restore_backup_keeping_live(root, &spec.label, &[db_name]).expect_err(
            "role-less restore must refuse when a server sqlite_files entry is skipped",
        );
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(db_name)),
            "expected CorruptBackup naming {db_name}, got {err:?}"
        );
    }

    /// Round 10 (PRRT_kwDORwZVOM7F1QRh): omitted-file cleanup must compare against identities
    /// actually replaced during the staged rename loop, not kept-live manifest entries. A live
    /// `.worker_key` hard-linked to a kept `.routed` must still be removed while `.routed` stays.
    #[test]
    fn r10_omitted_identity_hard_linked_to_kept_live_record_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".routed"), b"route-v3\n").unwrap();
        fs::write(root.join("settings.json"), b"old").unwrap();
        let spec = BackupSpec::worker(root, PRE_4_0_BACKUP_NAME);
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            create_pre_upgrade_backup(&spec, &lock).unwrap();
        }

        // Live `.routed` advances and an omitted `.worker_key` is hard-linked to its inode.
        fs::write(root.join(".routed"), b"route-v4\n").unwrap();
        fs::write(root.join("settings.json"), b"new").unwrap();
        fs::hard_link(root.join(".routed"), root.join(".worker_key")).unwrap();

        restore_worker_backup(root, PRE_4_0_BACKUP_NAME).unwrap();

        assert!(
            !root.join(".worker_key").exists(),
            "omitted .worker_key hard-linked to kept .routed must be removed"
        );
        assert_eq!(
            fs::read(root.join(".routed")).unwrap(),
            b"route-v4\n",
            "kept live .routed must remain intact"
        );
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old");
    }

    /// Round 11 (Minor, pre_upgrade.rs:2333-2335): a legacy server manifest can list
    /// `cashpilot.db` in `sqlite_files` and `.node-accounts.db` only in `files`. The kept-file
    /// guard must use the same SQLite predicate as restore planning (explicit `sqlite_files` OR
    /// known SQLite name), refusing when `.node-accounts.db` would be kept live while still
    /// restoring the legacy manifest cleanly when nothing skips it.
    #[test]
    fn r11_server_restore_refuses_skipping_unlisted_known_sqlite_in_legacy_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        for (name, val) in [("cashpilot.db", "main-v3"), (".node-accounts.db", "acc-v3")] {
            let conn = Connection::open(root.join(name)).unwrap();
            conn.execute_batch(&format!(
                "CREATE TABLE t (v TEXT); INSERT INTO t VALUES ('{val}');"
            ))
            .unwrap();
        }
        let spec = BackupSpec::server(root, PRE_4_0_BACKUP_NAME);
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            create_pre_upgrade_backup(&spec, &lock).unwrap();
        }

        // Rewrite manifest.json into the legacy shape: `sqlite_files` lists only `cashpilot.db`,
        // while `files` still contains both `cashpilot.db` and `.node-accounts.db`.
        let manifest_path = root
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .join(MANIFEST_FILENAME);
        let mut manifest: BackupManifest =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest.sqlite_files = vec!["cashpilot.db".to_owned()];
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();

        // Advance both live DBs and leave a WAL sidecar on `.node-accounts.db`.
        for (name, val) in [("cashpilot.db", "main-v4"), (".node-accounts.db", "acc-v4")] {
            let conn = Connection::open(root.join(name)).unwrap();
            conn.execute_batch(&format!("UPDATE t SET v = '{val}';"))
                .unwrap();
        }
        fs::write(root.join(".node-accounts.db-wal"), b"stale-wal").unwrap();

        // Keeping `.node-accounts.db` live must be refused fail-closed.
        let err = restore_server_backup_keeping_live_where(
            root,
            PRE_4_0_BACKUP_NAME,
            &[".node-accounts.db"],
            |_, _| false,
        )
        .expect_err("server restore must refuse skipping unlisted known SQLite DB");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".node-accounts.db")),
            "expected CorruptBackup naming .node-accounts.db, got {err:?}"
        );

        // Control: restoring the legacy manifest without skipping `.node-accounts.db` succeeds,
        // restores both databases, and removes `.node-accounts.db-wal`.
        restore_server_backup_keeping_live_where(root, PRE_4_0_BACKUP_NAME, &[], |_, _| false)
            .expect("legacy server manifest must still restore when no DB is skipped");
        assert!(
            !root.join(".node-accounts.db-wal").exists(),
            "legacy known SQLite DB sidecar must be removed during restore"
        );
        for (name, expected) in [("cashpilot.db", "main-v3"), (".node-accounts.db", "acc-v3")] {
            let conn = Connection::open(root.join(name)).unwrap();
            let val: String = conn.query_row("SELECT v FROM t", [], |r| r.get(0)).unwrap();
            assert_eq!(val, expected, "{name} must be restored to {expected}");
        }
    }

    #[cfg(unix)]
    fn assert_no_restore_marker_or_staging(root: &Path) {
        assert!(
            matches!(
                fs::symlink_metadata(root.join(RESTORE_IN_PROGRESS_FILENAME)),
                Err(e) if e.kind() == io::ErrorKind::NotFound
            ),
            "refused restore must not leave {RESTORE_IN_PROGRESS_FILENAME}"
        );
        fn check_dir(dir: &Path, is_root: bool) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name();
                if is_root && name == "backups" {
                    continue;
                }
                let path = entry.path();
                let name_str = name.to_string_lossy();
                assert!(
                    !name_str.ends_with(RESTORE_TMP_SUFFIX),
                    "refused restore must not leave staging file {}",
                    path.display()
                );
                let meta = fs::symlink_metadata(&path).unwrap();
                if !meta.file_type().is_symlink() && meta.is_dir() {
                    check_dir(&path, false);
                }
            }
        }
        check_dir(root, true);
    }

    #[cfg(unix)]
    fn create_server_snapshot_with_files(root: &Path, files: &[(&str, &[u8])]) {
        let backup_dir = root.join("backups").join(PRE_4_0_BACKUP_NAME);
        fs::create_dir_all(&backup_dir).unwrap();
        let mut manifest_files = BTreeMap::new();
        for (rel, bytes) in files {
            let live_path = root.join(rel);
            if let Some(parent) = live_path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&live_path, bytes).unwrap();
            let snap_path = backup_dir.join(rel);
            if let Some(parent) = snap_path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&snap_path, bytes).unwrap();
            let (digest, _) = sha256_file(&snap_path).unwrap();
            manifest_files.insert((*rel).to_owned(), digest);
        }
        let manifest = BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            name: PRE_4_0_BACKUP_NAME.to_owned(),
            source_app_version: None,
            files: manifest_files,
            sqlite_files: Vec::new(),
            source_db_present: false,
            source_user_version: None,
            source_db_sha256: None,
            scope: Some(BackupScope::DataDir),
            role: Some(BackupRole::Server),
        };
        write_manifest(&backup_dir, &manifest).unwrap();
    }

    /// Round 11b (Item 1): `..` after a symlinked directory must resolve like the OS
    /// (`data/a -> x/y`, `data/.fernet_key -> a/../key.txt` resolves to `data/x/key.txt`,
    /// not `data/key.txt`). When the snapshot restores `x/key.txt`, restore must refuse before
    /// staging.
    #[cfg(unix)]
    #[test]
    fn r11b_kept_live_symlink_with_dotdot_after_symlinked_dir_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();

        create_server_snapshot_with_files(
            &root,
            &[("x/key.txt", b"key-b"), ("note.txt", b"v3-note")],
        );

        fs::remove_file(root.join("x/key.txt")).unwrap();
        fs::write(root.join("note.txt"), b"v4-note").unwrap();
        fs::create_dir_all(root.join("x/y")).unwrap();
        std::os::unix::fs::symlink("x/y", root.join("a")).unwrap();
        std::os::unix::fs::symlink("a/../key.txt", root.join(".fernet_key")).unwrap();

        let err = restore_server_backup_keeping_live_where(
            &root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect_err("dangling .fernet_key -> a/../key.txt must be refused when x/key.txt restores");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".fernet_key") && m.contains("x/key.txt")),
            "expected CorruptBackup naming .fernet_key and x/key.txt, got {err:?}"
        );
        assert!(!root.join("x/key.txt").exists());
        assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v4-note");
        assert_no_restore_marker_or_staging(&root);
    }

    /// Round 11b (Item 2, kills mutation D): multi-hop symlink chain
    /// `data/.fernet_key -> mid -> key.txt` must be refused when `key.txt` is restored.
    #[cfg(unix)]
    #[test]
    fn r11b_kept_live_symlink_multi_hop_chain_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();

        create_server_snapshot_with_files(
            &root,
            &[("key.txt", b"key-b"), ("note.txt", b"v3-note")],
        );
        fs::remove_file(root.join("key.txt")).unwrap();
        fs::write(root.join("note.txt"), b"v4-note").unwrap();
        std::os::unix::fs::symlink("key.txt", root.join("mid")).unwrap();
        std::os::unix::fs::symlink("mid", root.join(".fernet_key")).unwrap();

        let err = restore_server_backup_keeping_live_where(
            &root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect_err("multi-hop .fernet_key -> mid -> key.txt must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".fernet_key") && m.contains("key.txt")),
            "expected CorruptBackup naming .fernet_key and key.txt, got {err:?}"
        );
        assert!(!root.join("key.txt").exists());
        assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v4-note");
        assert_no_restore_marker_or_staging(&root);
    }

    /// Round 11b (Item 2): relative `../<root>/./key.txt` target must be refused.
    #[cfg(unix)]
    #[test]
    fn r11b_kept_live_symlink_relative_dotdot_root_dot_target_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();

        create_server_snapshot_with_files(
            &root,
            &[("key.txt", b"key-b"), ("note.txt", b"v3-note")],
        );
        fs::remove_file(root.join("key.txt")).unwrap();
        fs::write(root.join("note.txt"), b"v4-note").unwrap();
        std::os::unix::fs::symlink("../data/./key.txt", root.join(".fernet_key")).unwrap();

        let err = restore_server_backup_keeping_live_where(
            &root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect_err("relative ../data/./key.txt symlink target must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".fernet_key") && m.contains("key.txt")),
            "expected CorruptBackup naming .fernet_key and key.txt, got {err:?}"
        );
        assert!(!root.join("key.txt").exists());
        assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v4-note");
        assert_no_restore_marker_or_staging(&root);
    }

    /// Round 11b (Item 2): absolute target pointing to a restored file must be refused.
    #[cfg(unix)]
    #[test]
    fn r11b_kept_live_symlink_absolute_target_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();

        create_server_snapshot_with_files(
            &root,
            &[("key.txt", b"key-b"), ("note.txt", b"v3-note")],
        );
        fs::remove_file(root.join("key.txt")).unwrap();
        fs::write(root.join("note.txt"), b"v4-note").unwrap();
        std::os::unix::fs::symlink(root.join("key.txt"), root.join(".fernet_key")).unwrap();

        let err = restore_server_backup_keeping_live_where(
            &root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect_err("absolute symlink target into data/ must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".fernet_key") && m.contains("key.txt")),
            "expected CorruptBackup naming .fernet_key and key.txt, got {err:?}"
        );
        assert!(!root.join("key.txt").exists());
        assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v4-note");
        assert_no_restore_marker_or_staging(&root);
    }

    /// Round 11b (Item 2): target in a missing folder that restore would create (`sub/key.txt`)
    /// must be refused BEFORE `sub/` is created.
    #[cfg(unix)]
    #[test]
    fn r11b_kept_live_symlink_target_in_missing_restore_dir_is_refused_without_creating_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();

        create_server_snapshot_with_files(
            &root,
            &[("sub/key.txt", b"key-b"), ("note.txt", b"v3-note")],
        );
        fs::remove_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("note.txt"), b"v4-note").unwrap();
        std::os::unix::fs::symlink("sub/key.txt", root.join(".fernet_key")).unwrap();

        let err = restore_server_backup_keeping_live_where(
            &root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect_err("symlink targeting missing sub/key.txt must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".fernet_key") && m.contains("sub/key.txt")),
            "expected CorruptBackup naming .fernet_key and sub/key.txt, got {err:?}"
        );
        assert!(
            !root.join("sub").exists(),
            "refused restore must not create missing ancestor directory sub/"
        );
        assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v4-note");
        assert_no_restore_marker_or_staging(&root);
    }

    /// Round 11b (Item 2): a symlink loop on a kept-live path must be refused fail-closed.
    #[cfg(unix)]
    #[test]
    fn r11b_kept_live_symlink_loop_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();

        create_server_snapshot_with_files(&root, &[("note.txt", b"v3-note")]);
        fs::write(root.join("note.txt"), b"v4-note").unwrap();
        std::os::unix::fs::symlink("loop_b", root.join("loop_a")).unwrap();
        std::os::unix::fs::symlink("loop_a", root.join("loop_b")).unwrap();
        std::os::unix::fs::symlink("loop_a", root.join(".fernet_key")).unwrap();

        let err = restore_server_backup_keeping_live_where(
            &root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect_err("symlink loop on kept-live path must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".fernet_key") && m.contains("could not be resolved")),
            "expected CorruptBackup naming .fernet_key and unresolvable reason, got {err:?}"
        );
        assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v4-note");
        assert_no_restore_marker_or_staging(&root);
    }

    /// Round 11c (P1): a dangling directory symlink in the link's path prefix (`data/a -> x/y`
    /// with `x/` missing, `data/.fernet_key -> a/key.txt`) must be refused fail-closed when the
    /// snapshot restores `x/y/key.txt`.
    #[cfg(unix)]
    #[test]
    fn r11c_p1_dangling_dir_symlink_in_prefix_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();

        create_server_snapshot_with_files(
            &root,
            &[("x/y/key.txt", b"key-b"), ("note.txt", b"v3-note")],
        );
        fs::remove_dir_all(root.join("x")).unwrap();
        fs::write(root.join("note.txt"), b"v4-note").unwrap();
        std::os::unix::fs::symlink("x/y", root.join("a")).unwrap();
        std::os::unix::fs::symlink("a/key.txt", root.join(".fernet_key")).unwrap();

        let err = restore_server_backup_keeping_live_where(
            &root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect_err("P1: dangling directory symlink in .fernet_key prefix must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".fernet_key") && m.contains("could not be resolved")),
            "expected CorruptBackup naming .fernet_key and unresolvable reason, got {err:?}"
        );
        assert!(
            !root.join("x").exists(),
            "refused restore must not create x/"
        );
        assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v4-note");
        assert_no_restore_marker_or_staging(&root);
    }

    /// Round 11c (P2): a dangling directory symlink before `..` (`data/a -> x/y` with `x/`
    /// missing, `data/.fernet_key -> a/../key.txt`) must be refused fail-closed when the snapshot
    /// restores `x/y/f` and `x/key.txt`.
    #[cfg(unix)]
    #[test]
    fn r11c_p2_dangling_dir_symlink_before_dotdot_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();

        create_server_snapshot_with_files(
            &root,
            &[
                ("x/y/f", b"f-v3"),
                ("x/key.txt", b"key-b"),
                ("note.txt", b"v3-note"),
            ],
        );
        fs::remove_dir_all(root.join("x")).unwrap();
        fs::write(root.join("note.txt"), b"v4-note").unwrap();
        std::os::unix::fs::symlink("x/y", root.join("a")).unwrap();
        std::os::unix::fs::symlink("a/../key.txt", root.join(".fernet_key")).unwrap();

        let err = restore_server_backup_keeping_live_where(
            &root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect_err("P2: dangling directory symlink before .. in .fernet_key must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".fernet_key") && m.contains("could not be resolved")),
            "expected CorruptBackup naming .fernet_key and unresolvable reason, got {err:?}"
        );
        assert!(
            !root.join("x").exists(),
            "refused restore must not create x/"
        );
        assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v4-note");
        assert_no_restore_marker_or_staging(&root);
    }

    /// Round 12 (Arch Major): in file mode, a standalone valid SQLite DB whose filename matches
    /// a known SQLite sidecar (e.g. `cashpilot.db-wal` with no `cashpilot.db`) must be refused
    /// at backup time using the same predicate as restore, rather than publishing a snapshot
    /// that restore can never accept.
    #[test]
    fn r12_backup_writer_refuses_standalone_db_named_like_known_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db_name = "cashpilot.db-wal";
        {
            let conn = Connection::open(root.join(db_name)).unwrap();
            conn.execute_batch(
                "PRAGMA user_version = 22; CREATE TABLE items (v TEXT); INSERT INTO items VALUES ('v22');",
            )
            .unwrap();
        }
        assert!(!root.join("cashpilot.db").exists());

        let spec = BackupSpec::custom_database(root, PRE_4_0_BACKUP_NAME, db_name);
        let lock = MigrateLock::try_acquire(root).unwrap();
        let err = create_pre_upgrade_backup(&spec, &lock).expect_err(
            "backup writer must refuse standalone DB named like a known SQLite sidecar",
        );
        assert!(
            matches!(err, PreUpgradeError::UnsafeDatabase(ref m) if m.contains(db_name) && m.contains("sidecar")),
            "expected UnsafeDatabase naming {db_name} and sidecar, got {err:?}"
        );
        assert!(
            !err.to_string().contains("backup integrity check failed"),
            "writer refusal must not say backup integrity check failed: {err}"
        );
        assert!(
            !root.join("backups").join(&spec.label).exists(),
            "refused backup must not create backup directory"
        );
    }

    /// Round 12 (Minor, 4971906243): a live symlink kept via `keep_if` (not in explicit
    /// `keep_live`) whose target is a file being restored must be refused before staging.
    #[cfg(unix)]
    #[test]
    fn r12_keep_if_symlink_targeting_restored_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();

        create_server_snapshot_with_files(
            &root,
            &[
                ("settings.txt", b"secret-key"),
                ("other.txt", b"other-v3"),
                ("note.txt", b"v3-note"),
            ],
        );
        fs::remove_file(root.join("settings.txt")).unwrap();
        fs::remove_file(root.join("other.txt")).unwrap();
        fs::write(root.join("note.txt"), b"v4-note").unwrap();
        std::os::unix::fs::symlink("other.txt", root.join("settings.txt")).unwrap();

        let err =
            restore_server_backup_keeping_live_where(&root, PRE_4_0_BACKUP_NAME, &[], |rel, _| {
                rel == "settings.txt"
            })
            .expect_err("keep_if symlink targeting restored file other.txt must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains("settings.txt") && m.contains("other.txt")),
            "expected CorruptBackup naming settings.txt and other.txt, got {err:?}"
        );
        assert!(!root.join("other.txt").exists());
        assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v4-note");
        assert_no_restore_marker_or_staging(&root);
    }

    /// Round 12 (Minor, 4971906247): a kept `.fernet_key` symlink targeting a missing parent
    /// directory (`sub`) that the restore plan will create (for `sub/note.txt`) must be refused
    /// before `sub/` is created. Control: when `sub/` already exists on disk, restore leaves it
    /// in place and succeeds.
    #[cfg(unix)]
    #[test]
    fn r12_kept_live_symlink_targeting_missing_parent_dir_is_refused_and_existing_dir_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();

        create_server_snapshot_with_files(
            &root,
            &[("sub/note.txt", b"sub-v3"), ("note.txt", b"v3-note")],
        );
        fs::remove_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("note.txt"), b"v4-note").unwrap();
        std::os::unix::fs::symlink("sub", root.join(".fernet_key")).unwrap();

        let err = restore_server_backup_keeping_live_where(
            &root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect_err("kept symlink targeting missing parent directory sub must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".fernet_key") && m.contains("sub")),
            "expected CorruptBackup naming .fernet_key and sub, got {err:?}"
        );
        assert!(
            !root.join("sub").exists(),
            "refused restore must not create missing parent directory sub/"
        );
        assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v4-note");
        assert_no_restore_marker_or_staging(&root);

        // Control: when `sub/` already exists on disk, the restore plan does not create it,
        // so a link to the existing directory is still allowed.
        fs::create_dir_all(root.join("sub")).unwrap();
        restore_server_backup_keeping_live_where(
            &root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect("kept symlink targeting existing directory sub/ must be allowed");
        assert_eq!(fs::read(root.join("sub/note.txt")).unwrap(), b"sub-v3");
        assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v3-note");
    }

    /// Round 12b (Item 1): a `..` after a missing non-symlink directory (`data/.fernet_key ->
    /// sub/../key.txt` when `sub/` is missing, live `key.txt` exists outside the snapshot, and
    /// the snapshot restores `sub/note.txt` and `note.txt`) must be refused before `sub/` is
    /// created, otherwise creating `sub/` lets `.fernet_key` resolve to live `key.txt`.
    #[cfg(unix)]
    #[test]
    fn r12b_kept_live_symlink_with_dotdot_after_missing_dir_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();

        create_server_snapshot_with_files(
            &root,
            &[("sub/note.txt", b"sub-v3"), ("note.txt", b"v3-note")],
        );
        fs::remove_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("note.txt"), b"v4-note").unwrap();
        fs::write(root.join("key.txt"), b"live-key-not-in-snapshot").unwrap();
        std::os::unix::fs::symlink("sub/../key.txt", root.join(".fernet_key")).unwrap();

        let err = restore_server_backup_keeping_live_where(
            &root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect_err("kept symlink with '..' after missing dir sub/ must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".fernet_key") && m.contains("could not be resolved")),
            "expected CorruptBackup naming .fernet_key and unresolvable reason, got {err:?}"
        );
        assert!(
            !root.join("sub").exists(),
            "refused restore must not create missing directory sub/"
        );
        assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v4-note");
        assert_no_restore_marker_or_staging(&root);
    }

    /// Round 12b (Item 2 + Item 3 + Item 4): an up-to-date standalone DB (`user_version = 23`)
    /// named like a known sidecar (`cashpilot.db-wal`) must be refused by the early guard in
    /// `create_pre_upgrade_backup_inner` before any SQLite open or `SkippedUpToDate` return,
    /// using the backup-specific error text rather than "backup integrity check failed".
    #[test]
    fn r12b_backup_writer_refuses_up_to_date_sidecar_named_db_before_sqlite_open() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db_name = "cashpilot.db-wal";
        {
            let conn = Connection::open(root.join(db_name)).unwrap();
            conn.execute_batch("PRAGMA user_version = 23; CREATE TABLE items (v TEXT);")
                .unwrap();
        }
        let spec = BackupSpec::custom_database(root, PRE_4_0_BACKUP_NAME, db_name);
        let lock = MigrateLock::try_acquire(root).unwrap();
        let err = create_pre_upgrade_backup(&spec, &lock)
            .expect_err("up-to-date standalone DB named like a sidecar must be refused early");
        assert!(
            matches!(err, PreUpgradeError::UnsafeDatabase(ref m) if m.contains(db_name) && m.contains("sidecar")),
            "expected UnsafeDatabase naming {db_name} and sidecar, got {err:?}"
        );
        let display = err.to_string();
        assert!(
            !display.contains("backup integrity check failed")
                && display.contains("rename the database file and retry"),
            "unexpected writer error display: {display}"
        );
        assert!(!root.join("backups").join(&spec.label).exists());
    }

    /// Round 13 (Finding 1): a kept-live file whose parent directory is a live symlink
    /// (`nested -> .` with `keep_if` matching `nested/settings.txt` while root `settings.txt`
    /// is restored) must be refused before staging. A real separate `nested/` directory remains
    /// allowed.
    #[cfg(unix)]
    #[test]
    fn r13_kept_file_with_symlinked_parent_dir_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(&root).unwrap();

        create_server_snapshot_with_files(
            &root,
            &[
                ("nested/settings.txt", b"nested-v3"),
                ("settings.txt", b"root-v3"),
            ],
        );
        fs::remove_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("settings.txt"), b"live-root").unwrap();
        std::os::unix::fs::symlink(".", root.join("nested")).unwrap();

        let err =
            restore_server_backup_keeping_live_where(&root, PRE_4_0_BACKUP_NAME, &[], |rel, _| {
                rel == "nested/settings.txt"
            })
            .expect_err("kept file behind symlinked parent directory must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains("nested/settings.txt") && m.contains("nested")),
            "expected CorruptBackup naming nested/settings.txt and nested, got {err:?}"
        );
        assert_eq!(fs::read(root.join("settings.txt")).unwrap(), b"live-root");
        assert_no_restore_marker_or_staging(&root);

        // Control: a real separate `nested/` directory must still be allowed.
        fs::remove_file(root.join("nested")).unwrap();
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("nested/settings.txt"), b"live-nested").unwrap();
        let report =
            restore_server_backup_keeping_live_where(&root, PRE_4_0_BACKUP_NAME, &[], |rel, _| {
                rel == "nested/settings.txt"
            })
            .expect("kept file under a real separate parent directory must be allowed");
        assert_eq!(report.kept_live, vec!["nested/settings.txt".to_owned()]);
        assert_eq!(
            fs::read(root.join("nested/settings.txt")).unwrap(),
            b"live-nested"
        );
        assert_eq!(fs::read(root.join("settings.txt")).unwrap(), b"root-v3");
    }

    /// Round 13 (Finding 2): kept symlinks must be checked against planned cleanup paths
    /// (omitted-file removals including removal-only restores, SQLite sidecars, and stale
    /// staging files) before staging.
    #[cfg(unix)]
    #[test]
    fn r13_kept_symlink_targeting_cleanup_paths_is_refused() {
        // Part A: removal-only worker restore where `.routed` is kept live and `.worker_key`
        // is omitted from the snapshot (so it is planned for removal).
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("worker");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(".routed"), b"route-state").unwrap();
        let worker_spec = BackupSpec::worker(&root, PRE_4_0_BACKUP_NAME);
        {
            let lock = MigrateLock::try_acquire(&root).unwrap();
            create_pre_upgrade_backup(&worker_spec, &lock).unwrap();
        }
        fs::write(root.join(".worker_key"), b"live-worker-key").unwrap();
        fs::remove_file(root.join(".routed")).unwrap();
        std::os::unix::fs::symlink(".worker_key", root.join(".routed")).unwrap();

        let err = restore_worker_backup(&root, PRE_4_0_BACKUP_NAME)
            .expect_err("kept .routed symlink targeting omitted .worker_key must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".routed") && m.contains(".worker_key")),
            "expected CorruptBackup naming .routed and .worker_key, got {err:?}"
        );
        assert_eq!(
            fs::read(root.join(".worker_key")).unwrap(),
            b"live-worker-key"
        );
        assert_no_restore_marker_or_staging(&root);

        // Part B: restore with replacement files where a kept symlink targets a SQLite sidecar
        // or a stale staging file (`*.restore.tmp`) planned for cleanup.
        let srv_dir = tempfile::tempdir().unwrap();
        let srv_root = srv_dir.path().join("server");
        fs::create_dir_all(&srv_root).unwrap();
        {
            let conn = Connection::open(srv_root.join("cashpilot.db")).unwrap();
            conn.execute_batch("PRAGMA user_version = 10; CREATE TABLE items (v TEXT);")
                .unwrap();
        }
        fs::write(srv_root.join("note.txt"), b"v3-note").unwrap();
        {
            let srv_spec = BackupSpec::server(&srv_root, PRE_4_0_BACKUP_NAME);
            let lock = MigrateLock::try_acquire(&srv_root).unwrap();
            create_pre_upgrade_backup(&srv_spec, &lock).unwrap();
        }
        fs::write(srv_root.join("note.txt"), b"v4-note").unwrap();
        fs::write(srv_root.join("cashpilot.db-wal"), b"live-wal").unwrap();
        fs::write(srv_root.join("note.txt.restore.tmp"), b"stale-tmp").unwrap();

        std::os::unix::fs::symlink("cashpilot.db-wal", srv_root.join(".fernet_key")).unwrap();
        let err = restore_server_backup_keeping_live_where(
            &srv_root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect_err("kept symlink targeting SQLite sidecar cleanup path must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".fernet_key") && m.contains("cashpilot.db-wal")),
            "expected CorruptBackup naming .fernet_key and cashpilot.db-wal, got {err:?}"
        );
        assert_eq!(
            fs::read(srv_root.join("cashpilot.db-wal")).unwrap(),
            b"live-wal"
        );
        assert_eq!(fs::read(srv_root.join("note.txt")).unwrap(), b"v4-note");

        fs::remove_file(srv_root.join(".fernet_key")).unwrap();
        std::os::unix::fs::symlink("note.txt.restore.tmp", srv_root.join(".fernet_key")).unwrap();
        let err = restore_server_backup_keeping_live_where(
            &srv_root,
            PRE_4_0_BACKUP_NAME,
            &[".fernet_key"],
            |_, _| false,
        )
        .expect_err("kept symlink targeting stale staging cleanup path must be refused");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".fernet_key") && m.contains("note.txt.restore.tmp")),
            "expected CorruptBackup naming .fernet_key and note.txt.restore.tmp, got {err:?}"
        );
        assert_eq!(
            fs::read(srv_root.join("note.txt.restore.tmp")).unwrap(),
            b"stale-tmp"
        );
        assert_eq!(fs::read(srv_root.join("note.txt")).unwrap(), b"v4-note");
    }

    /// Round 13 (Finding 3) + Round 14 (Finding 3): a kept symlink with `..` after a missing
    /// directory that restore will NOT create (`.fernet_key -> unrelated/../key.txt` or
    /// `.fernet_key -> unrelated/../note.txt` when only `cashpilot.db` and `note.txt` are
    /// restored) must be allowed and left dangling, even when the final component names a
    /// restored file.
    #[cfg(unix)]
    #[test]
    fn r13_kept_symlink_with_missing_prefix_not_created_by_restore_is_allowed() {
        for link_target in ["unrelated/../key.txt", "unrelated/../note.txt"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("data");
            fs::create_dir_all(&root).unwrap();

            create_server_snapshot_with_files(&root, &[("note.txt", b"v3-note")]);
            fs::write(root.join("note.txt"), b"v4-note").unwrap();
            fs::write(root.join("key.txt"), b"live-key").unwrap();
            std::os::unix::fs::symlink(link_target, root.join(".fernet_key")).unwrap();

            restore_server_backup_keeping_live_where(
                &root,
                PRE_4_0_BACKUP_NAME,
                &[".fernet_key"],
                |_, _| false,
            )
            .unwrap_or_else(|e| {
                panic!(
                    "kept symlink '{link_target}' whose missing prefix will stay missing must be allowed, got {e:?}"
                )
            });
            assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"v3-note");
            assert!(!root.join("unrelated").exists());
            assert_eq!(
                fs::read_link(root.join(".fernet_key")).unwrap(),
                PathBuf::from(link_target)
            );
        }
    }

    /// A snapshot folder that lists a sidecar is refused before anything is written, also for
    /// a database that no manifest declares.
    #[test]
    fn restore_never_writes_a_sidecar_of_a_rebuilt_database() {
        for name in [
            "ipgeo.sqlite-wal",
            "ipq-cache.sqlite-journal",
            "IPQ-Cache.sqlite-SHM",
            "cashpilot.db-wal",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            Connection::open(root.join("cashpilot.db"))
                .unwrap()
                .execute_batch("PRAGMA user_version = 10; CREATE TABLE t (v TEXT);")
                .unwrap();
            {
                let lock = MigrateLock::try_acquire(root).unwrap();
                let spec = BackupSpec::server(root, "snap");
                create_pre_upgrade_backup(&spec, &lock).unwrap();
            }
            let backup_dir = root.join("backups/snap");
            fs::write(backup_dir.join(name), b"extra").unwrap();
            let (sha, _) = sha256_file(&backup_dir.join(name)).unwrap();
            let mut manifest = read_manifest(&backup_dir, "snap").unwrap();
            manifest.files.insert(name.to_owned(), sha);
            fs::write(
                backup_dir.join(MANIFEST_FILENAME),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();

            let err = restore_backup(root, "snap").expect_err(name);
            assert!(err.to_string().contains("sidecar"), "{name}: {err}");
            assert!(!root.join(name).exists(), "{name}");
        }
    }

    /// Round 13 (Finding 4): sidecars of declared custom SQLite files (`custom.db-wal` alongside
    /// `SqliteFile("custom.db")`) must be rejected on backup (both explicit entries and
    /// folder-walk entries) and on restore against `manifest.sqlite_files`, while a standalone
    /// `custom.db` without a sidecar entry remains accepted.
    #[test]
    fn r13_declared_sqlite_sidecar_rejected_on_backup_and_restore() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let holder = {
            let conn = Connection::open(root.join("custom.db")).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode = WAL; PRAGMA user_version = 10; CREATE TABLE items (v TEXT); INSERT INTO items VALUES ('a');",
            )
            .unwrap();
            conn
        };
        assert!(
            root.join("custom.db-wal").exists(),
            "WAL sidecar must exist while holder connection is open"
        );

        // 1. Explicit PlainFile sidecar of a declared SqliteFile is refused on backup.
        let explicit_spec = BackupSpec {
            root: root.to_path_buf(),
            label: "explicit-custom".to_owned(),
            entries: vec![
                EntryKind::SqliteFile("custom.db".to_owned()),
                EntryKind::PlainFile("custom.db-wal".to_owned()),
            ],
            skip_if_user_version_at_least: None,
            allow_target_version_backup: false,
            source_app_version: None,
            role: None,
        };
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            let err = create_pre_upgrade_backup(&explicit_spec, &lock)
                .expect_err("explicit PlainFile sidecar of declared SqliteFile must be refused");
            assert!(
                matches!(err, PreUpgradeError::UnsafeDatabase(ref m) if (m.contains("custom.db-wal") || m.contains("custom.db-shm")) && m.contains("sidecar")),
                "expected UnsafeDatabase naming custom.db sidecar, got {err:?}"
            );
        }
        assert!(!root.join("backups/explicit-custom").exists());

        // 2. Folder-walk sidecar of a declared SqliteFile (without exclusion) is refused on backup.
        let folder_spec = BackupSpec {
            root: root.to_path_buf(),
            label: "folder-custom".to_owned(),
            entries: vec![
                EntryKind::SqliteFile("custom.db".to_owned()),
                EntryKind::Folder {
                    rel_path: String::new(),
                    recursive: false,
                    exclude_names: vec!["backups".to_owned(), ".migrate.lock".to_owned()],
                    exclude_prefixes: vec![],
                },
            ],
            skip_if_user_version_at_least: None,
            allow_target_version_backup: false,
            source_app_version: None,
            role: None,
        };
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            let err = create_pre_upgrade_backup(&folder_spec, &lock)
                .expect_err("folder-walk sidecar of declared SqliteFile must be refused");
            assert!(
                matches!(err, PreUpgradeError::UnsafeDatabase(ref m) if (m.contains("custom.db-wal") || m.contains("custom.db-shm")) && m.contains("sidecar")),
                "expected UnsafeDatabase naming custom.db sidecar, got {err:?}"
            );
        }
        assert!(!root.join("backups/folder-custom").exists());

        // 3. Standalone custom.db with no sidecar entry is still accepted.
        drop(holder);
        let standalone_spec = BackupSpec {
            root: root.to_path_buf(),
            label: "standalone-custom".to_owned(),
            entries: vec![EntryKind::SqliteFile("custom.db".to_owned())],
            skip_if_user_version_at_least: None,
            allow_target_version_backup: false,
            source_app_version: None,
            role: None,
        };
        {
            let lock = MigrateLock::try_acquire(root).unwrap();
            let outcome = create_pre_upgrade_backup(&standalone_spec, &lock)
                .expect("standalone custom.db without sidecar entry must succeed");
            assert!(matches!(outcome, BackupOutcome::Created { .. }));
        }

        // 4. Restore refuses a manifest that lists custom.db in sqlite_files and custom.db-wal in files.
        let backup_dir = root.join("backups/standalone-custom");
        fs::write(backup_dir.join("custom.db-wal"), b"injected-wal").unwrap();
        let (wal_sha, _) = sha256_file(&backup_dir.join("custom.db-wal")).unwrap();
        let mut manifest = read_manifest(&backup_dir, "standalone-custom").unwrap();
        manifest.files.insert("custom.db-wal".to_owned(), wal_sha);
        fs::write(
            backup_dir.join(MANIFEST_FILENAME),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let err = restore_backup(root, "standalone-custom")
            .expect_err("restore must refuse sidecar of declared sqlite_files entry");
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains("custom.db-wal") && m.contains("sidecar")),
            "expected CorruptBackup naming custom.db-wal and sidecar, got {err:?}"
        );
    }

    /// Round 14 (Finding 1): existing live Docker records (fixed names like `.routed`,
    /// `.proxied_*`, and `.fence_gated_identity/*`) must be protected by preflight even when
    /// absent from the worker snapshot manifest, while omitted identity cleanup still runs when
    /// no conflict exists.
    #[cfg(unix)]
    #[test]
    fn r14_live_docker_records_absent_from_snapshot_are_protected() {
        let cases = [".routed", ".proxied_moves", ".fence_gated_identity/node-a"];
        for record in cases {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("worker");
            fs::create_dir_all(&root).unwrap();

            // Create an empty worker snapshot (contains neither the Docker record nor `.worker_key`).
            let worker_spec = BackupSpec::worker(&root, PRE_4_0_BACKUP_NAME);
            {
                let lock = MigrateLock::try_acquire(&root).unwrap();
                create_pre_upgrade_backup(&worker_spec, &lock).unwrap();
            }

            fs::write(root.join(".worker_key"), b"live-worker-key").unwrap();
            let record_path = root.join(record);
            if let Some(parent) = record_path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            let target = if record.contains('/') {
                "../.worker_key"
            } else {
                ".worker_key"
            };
            std::os::unix::fs::symlink(target, &record_path).unwrap();

            let err = restore_worker_backup(&root, PRE_4_0_BACKUP_NAME).expect_err(&format!(
                "live Docker record '{record}' absent from snapshot targeting omitted .worker_key must be refused"
            ));
            assert!(
                matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(record) && m.contains(".worker_key")),
                "expected CorruptBackup naming {record} and .worker_key, got {err:?}"
            );
            assert_eq!(
                fs::read(root.join(".worker_key")).unwrap(),
                b"live-worker-key"
            );
            assert_no_restore_marker_or_staging(&root);

            // Control: when the live Docker record is a plain file, restore keeps it and still
            // removes the omitted `.worker_key`.
            fs::remove_file(&record_path).unwrap();
            fs::write(&record_path, b"live-record-data").unwrap();
            restore_worker_backup(&root, PRE_4_0_BACKUP_NAME).expect(
                "non-conflicting live Docker record must allow restore and identity cleanup",
            );
            assert_eq!(fs::read(&record_path).unwrap(), b"live-record-data");
            assert!(!root.join(".worker_key").exists());
        }
    }

    /// Round 14 (Finding 2): symlink chain resolution must preserve each intermediate symlink's
    /// own pathname (e.g. `.routed -> .node-accounts.db-wal -> external-record`) so cleanup
    /// checks refuse before unlinking `.node-accounts.db-wal`. A chain whose hops are all
    /// outside restored, missing-parent, and cleanup paths remains allowed.
    #[cfg(unix)]
    #[test]
    fn r14_kept_symlink_chain_retains_intermediate_hop_pathname() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("worker");
        fs::create_dir_all(&root).unwrap();
        {
            let conn = Connection::open(root.join(".node-accounts.db")).unwrap();
            conn.execute_batch("PRAGMA user_version = 10; CREATE TABLE items (v TEXT);")
                .unwrap();
        }
        fs::write(root.join(".routed"), b"v3-routed").unwrap();
        let worker_spec = BackupSpec::worker(&root, PRE_4_0_BACKUP_NAME);
        {
            let lock = MigrateLock::try_acquire(&root).unwrap();
            create_pre_upgrade_backup(&worker_spec, &lock).unwrap();
        }

        fs::write(root.join("external-record"), b"external-state").unwrap();
        std::os::unix::fs::symlink("external-record", root.join(".node-accounts.db-wal")).unwrap();
        fs::remove_file(root.join(".routed")).unwrap();
        std::os::unix::fs::symlink(".node-accounts.db-wal", root.join(".routed")).unwrap();

        let err = restore_worker_backup(&root, PRE_4_0_BACKUP_NAME).expect_err(
            "kept .routed symlink chained through .node-accounts.db-wal must be refused",
        );
        assert!(
            matches!(err, PreUpgradeError::CorruptBackup(ref m) if m.contains(".routed") && m.contains(".node-accounts.db-wal")),
            "expected CorruptBackup naming .routed and .node-accounts.db-wal, got {err:?}"
        );
        assert_eq!(
            fs::read_link(root.join(".node-accounts.db-wal")).unwrap(),
            PathBuf::from("external-record")
        );
        assert_no_restore_marker_or_staging(&root);

        // Control: a chain through an unrelated intermediate symlink (`safe-hop -> external-record`)
        // must still be allowed.
        fs::remove_file(root.join(".node-accounts.db-wal")).unwrap();
        std::os::unix::fs::symlink("external-record", root.join("safe-hop")).unwrap();
        fs::remove_file(root.join(".routed")).unwrap();
        std::os::unix::fs::symlink("safe-hop", root.join(".routed")).unwrap();

        restore_worker_backup(&root, PRE_4_0_BACKUP_NAME)
            .expect("kept .routed chain through unrelated safe-hop must be allowed");
        assert_eq!(fs::read(root.join(".routed")).unwrap(), b"external-state");
    }

    /// A Desktop-shaped folder: a WAL database with a row, the config and a dotfile.
    fn desktop_folder() -> (tempfile::TempDir, BackupSpec, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("data")).unwrap();
        fs::create_dir_all(dir.path().join(".run/work")).unwrap();
        let db = dir.path().join("data/cashpilot-desktop.db");
        let conn = Connection::open(&db).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch("CREATE TABLE t(v); INSERT INTO t VALUES (1);")
            .unwrap();
        drop(conn);
        fs::write(dir.path().join("config.json"), b"{}").unwrap();
        fs::write(dir.path().join(".credential"), b"one").unwrap();
        let spec = BackupSpec {
            root: dir.path().to_path_buf(),
            label: "copy".to_owned(),
            entries: vec![
                EntryKind::SqliteFile("data/cashpilot-desktop.db".to_owned()),
                EntryKind::Folder {
                    rel_path: String::new(),
                    recursive: true,
                    exclude_names: vec![
                        "backups".to_owned(),
                        ".run".to_owned(),
                        MIGRATE_LOCK_FILENAME.to_owned(),
                    ],
                    exclude_prefixes: Vec::new(),
                },
            ],
            skip_if_user_version_at_least: None,
            allow_target_version_backup: false,
            source_app_version: None,
            role: Some(BackupRole::Desktop),
        };
        (dir, spec, db)
    }

    fn copy_as(dir: &Path, spec: &BackupSpec, name: &str) -> BackupManifest {
        let dest = dir.join(".run/work").join(name);
        fs::create_dir(&dest).unwrap();
        let lock = MigrateLock::try_acquire(dir).unwrap();
        let manifest = copy_data_root_into(spec, &lock, &dest).unwrap();
        assert_eq!(
            verify_backup_readonly(&dest, &spec.label, true).unwrap(),
            manifest
        );
        manifest
    }

    #[test]
    fn copies_of_unchanged_data_are_equal_whatever_the_wal_looks_like() {
        let (dir, spec, db) = desktop_folder();
        let dir = dir.path();
        let first = copy_as(dir, &spec, "first");
        let same = |name: &str| {
            let changed = changed_paths(&first, &copy_as(dir, &spec, name), &|_| false);
            assert_eq!(changed, Vec::<String>::new(), "{name}");
        };
        same("again");

        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE; INSERT INTO t VALUES (2); ROLLBACK;")
            .unwrap();
        same("rolled-back");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        same("checkpointed");
        let reader = Connection::open(&db).unwrap();
        reader.execute_batch("BEGIN; SELECT * FROM t;").unwrap();
        same("pinned-reader");
        drop(reader);

        // The new row is committed in the WAL only, and the copy leaves it there.
        conn.execute("INSERT INTO t VALUES (3)", []).unwrap();
        let wal = path_with_suffix(&db, "-wal");
        let wal_len = fs::metadata(&wal).unwrap().len();
        assert!(wal_len > 0);
        let changed = changed_paths(&first, &copy_as(dir, &spec, "wal-row"), &|_| false);
        assert_eq!(changed, ["data/cashpilot-desktop.db"]);
        assert_eq!(fs::metadata(&wal).unwrap().len(), wal_len);
        let copied = dir.join(".run/work/wal-row/backups/copy/data/cashpilot-desktop.db");
        let rows: i64 = Connection::open(copied)
            .unwrap()
            .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 2);
    }

    /// Nobody has the database open, so our connections are the last ones that close. The WAL
    /// with the newest row stays beside it, and the copy has that row.
    #[test]
    fn a_copy_leaves_the_wal_of_a_database_nobody_has_open() {
        let (from, _, open) = desktop_folder();
        let (dir, spec, db) = desktop_folder();
        let conn = Connection::open(&open).unwrap();
        conn.execute("INSERT INTO t VALUES (2)", []).unwrap();
        for suffix in ["", "-wal"] {
            fs::copy(
                path_with_suffix(&open, suffix),
                path_with_suffix(&db, suffix),
            )
            .unwrap();
        }
        drop((conn, from));
        let files = || ["", "-wal"].map(|s| fs::read(path_with_suffix(&db, s)).ok());
        let before = files();
        assert!(before[1].as_ref().is_some_and(|wal| !wal.is_empty()));
        copy_as(dir.path(), &spec, "one");
        assert!(files() == before, "the copy changed the live database");
        assert!(!source_db_has_tables(&spec).is_err() && files() == before);
        let copied = dir
            .path()
            .join(".run/work/one/backups/copy/data/cashpilot-desktop.db");
        let rows: i64 = Connection::open(copied)
            .unwrap()
            .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 2);
    }

    #[test]
    fn changed_added_and_missing_files_are_named_and_ignored_ones_are_not() {
        let (dir, spec, _) = desktop_folder();
        let dir = dir.path();
        let first = copy_as(dir, &spec, "first");
        fs::write(dir.join("config.json"), b"{ }").unwrap();
        fs::remove_file(dir.join(".credential")).unwrap();
        fs::write(dir.join(".credential-alt"), b"two").unwrap();
        fs::write(dir.join("run.json"), b"now").unwrap();
        let second = copy_as(dir, &spec, "second");
        let ignore = |rel: &str| rel == "run.json";
        for (a, b) in [(&first, &second), (&second, &first)] {
            assert_eq!(
                changed_paths(a, b, &ignore),
                [".credential", ".credential-alt", "config.json"]
            );
        }
    }

    #[test]
    fn a_copy_lists_every_file_first_and_leaves_published_backups_alone() {
        let (dir, spec, _) = desktop_folder();
        let dir = dir.path();
        let published = dir.join("backups/copy");
        fs::create_dir_all(&published).unwrap();
        fs::write(published.join("keep"), b"keep").unwrap();
        fs::write(
            restored_stamp_path(&dir.join("backups"), PRE_4_0_BACKUP_NAME),
            b"",
        )
        .unwrap();

        let dest = dir.join(".run/work/one");
        fs::create_dir(&dest).unwrap();
        let lock = MigrateLock::try_acquire(dir).unwrap();
        let manifest = copy_data_root_into_with_hooks(
            &spec,
            &lock,
            &dest,
            &mut || {
                assert!(!dest.join("backups").exists(), "nothing is copied yet");
                fs::write(dir.join(".credential-alt"), b"late").unwrap();
            },
            None,
        )
        .unwrap();
        assert!(!manifest.files.contains_key(".credential-alt"));
        assert_eq!(fs::read(published.join("keep")).unwrap(), b"keep");
        assert!(restored_stamp_path(&dir.join("backups"), PRE_4_0_BACKUP_NAME).exists());

        // The same place is never written twice.
        let before = fs::read(dest.join("backups/copy/manifest.json")).unwrap();
        let again = copy_data_root_into(&spec, &lock, &dest).unwrap_err();
        assert!(
            matches!(again, PreUpgradeError::Io(e) if e.kind() == io::ErrorKind::AlreadyExists)
        );
        assert_eq!(
            fs::read(dest.join("backups/copy/manifest.json")).unwrap(),
            before
        );
    }

    #[test]
    fn a_database_copy_ignores_only_the_change_counter() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let db = at("live.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE t(v); INSERT INTO t VALUES (1);")
            .unwrap();
        copy_database(&db, &at("before")).unwrap();

        // The first writer lock after the switch to WAL: other bytes, the same data.
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        copy_database(&db, &at("locked")).unwrap();
        conn.execute_batch("ROLLBACK").unwrap();
        assert_ne!(
            fs::read(at("before")).unwrap(),
            fs::read(at("locked")).unwrap()
        );
        assert!(same_database_copy(&at("before"), &at("locked")).unwrap());

        for (name, change) in [
            ("row", "UPDATE t SET v=2"),
            ("schema", "ALTER TABLE t ADD COLUMN w"),
            ("version", "PRAGMA user_version=7"),
        ] {
            let previous = at(&format!("{name}-previous"));
            copy_database(&db, &previous).unwrap();
            conn.execute_batch(change).unwrap();
            copy_database(&db, &at(name)).unwrap();
            assert!(!same_database_copy(&previous, &at(name)).unwrap(), "{name}");
        }

        // A cut-off or foreign file is an error, not a difference and never "equal".
        let bytes = fs::read(at("before")).unwrap();
        fs::write(at("short"), &bytes[..bytes.len() - 1]).unwrap();
        fs::write(at("text"), b"not a database").unwrap();
        for bad in ["short", "text"] {
            let result = same_database_copy(&at(bad), &at(bad));
            assert!(
                matches!(result, Err(PreUpgradeError::CorruptBackup(_))),
                "{bad}"
            );
        }
    }
}
