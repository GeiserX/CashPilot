//! High-level CashPilot 4.0 server store API.
//!
//! Combines the additive 4.0 schema upgrade, pre-upgrade backup/lock, 3.x-compatible
//! Fernet credential encryption, legacy plaintext credential migration, and
//! config/deployment accessors that later batches (B17c, B17d, B17e) stack on.
//!
//! Concurrency: `ServerStore` wraps its `rusqlite::Connection` in
//! `Arc<Mutex<Connection>>`, making `ServerStore: Clone + Send + Sync` for
//! shared axum handlers and background tasks without requiring a connection pool.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

use cashpilot_backup::{
    BackupOutcome, BackupSpec, ExistingBackupState, MigrateLock, PRE_4_0_BACKUP_NAME,
    PRE_4_1_BACKUP_NAME, PreUpgradeError as BackupError, SCHEMA_4_0, SCHEMA_4_1,
    check_no_restore_in_progress, create_pre_upgrade_backup, inspect_existing_backup_readonly,
    read_manifest,
};

pub use crate::SqliteErrorKind;
use crate::fernet::{
    ENC_PREFIX, FernetError, FernetKey, KeySource, KeyVerifyOutcome, ResolvedKey,
    is_secret_config_key, preflight_no_ciphertexts_before_mint, resolve_fernet_key_for_db,
    verify_encryption_key_matches, verify_encryption_key_matches_conn, will_mint_new_key,
};
use crate::upgrade::{UpgradeReport, check_v4_version, upgrade_to_v4, validate_cashpilot_layout};
use crate::{
    MigrationError, SCHEMA_VERSION, is_supported_account_version, is_supported_reader_version,
};

/// Equivalent of 3.x _ConfigDict. A damaged secret and a cleared login
/// both read as empty, but only the latter can prove that consent lapsed.
pub struct ConfigSnapshot {
    pub values: BTreeMap<String, String>,
    pub unreadable_keys: BTreeSet<String>,
}

/// Default server database filename inside the data directory.
pub const SERVER_DB_FILENAME: &str = "cashpilot.db";

/// SQLite upsert matching `app/database.py` `_UPSERT_CONFIG`:
/// - Uses SQLite `datetime('now')` (or `strftime('%Y-%m-%d %H:%M:%f', 'now')` for scoped emails)
/// - Preserves `updated_at` on an unchanged scoped `*_email` key.
const UPSERT_CONFIG_SQL: &str = "
    INSERT INTO config (key, value, updated_at) VALUES (
        ?1, ?2, CASE WHEN ?3 THEN strftime('%Y-%m-%d %H:%M:%f', 'now') ELSE datetime('now') END
    )
    ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at
    WHERE NOT ?4
       OR config.value IS NOT excluded.value
       OR config.updated_at IS NULL
";

/// Outcome of moving a worker row from an old legacy `client_id` to a new UUID `client_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveWorkerOutcome {
    /// Moved atomically (or already moved on a lost-reply retry).
    Moved,
    /// No worker row exists under `old` (and none under `new`).
    NotFound,
    /// Both `old` and `new` already exist as distinct rows.
    Collision,
    /// Existing row's `device_type` does not match the caller's expected type.
    TypeMismatch,
    /// `"server"` is reserved and cannot be moved or overwritten.
    Reserved,
}

fn device_type_matches(system_info_json: &str, expected: &str) -> bool {
    let serde_json::Value::Object(map) = crate::parse_json_object_lossy(system_info_json) else {
        return false;
    };
    let dt = map.get("device_type").and_then(serde_json::Value::as_str);
    let os_is_android = map
        .get("os")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("android"));
    let detected = if dt == Some("android") || os_is_android {
        Some("android")
    } else if dt == Some("desktop") {
        Some("desktop")
    } else if dt == Some("docker") {
        Some("docker")
    } else {
        None
    };
    detected == Some(expected)
}

/// One entry from the `migrations` history table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationRecord {
    pub id: i64,
    pub name: String,
    pub applied_at: String,
}

/// Errors returned by [`ServerStore`] operations. Never contains secret values or trigger text.
#[derive(Debug)]
pub enum StoreError {
    Backup(BackupError),
    Migration(MigrationError),
    Fernet(FernetError),
    Sqlite(SqliteErrorKind),
    UnsupportedSchema(i32),
    EphemeralKeyRefused,
    ConfigWriteSkipped,
    WorkerMoveIncomplete,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backup(e) => write!(f, "{e}"),
            Self::Migration(e) => write!(f, "{e}"),
            Self::Fernet(e) => write!(f, "{e}"),
            Self::Sqlite(kind) => write!(f, "{kind}"),
            Self::UnsupportedSchema(v) => write!(f, "unsupported server schema version {v}"),
            Self::EphemeralKeyRefused => {
                write!(
                    f,
                    "refusing to write encrypted secret under an ephemeral encryption key"
                )
            }
            Self::ConfigWriteSkipped => {
                write!(
                    f,
                    "config write was skipped without updating the target row"
                )
            }
            Self::WorkerMoveIncomplete => {
                write!(
                    f,
                    "worker move did not complete atomically; transaction rolled back"
                )
            }
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Backup(e) => Some(e),
            Self::Migration(e) => Some(e),
            Self::Fernet(e) => Some(e),
            Self::Sqlite(_)
            | Self::UnsupportedSchema(_)
            | Self::EphemeralKeyRefused
            | Self::ConfigWriteSkipped
            | Self::WorkerMoveIncomplete => None,
        }
    }
}

impl From<BackupError> for StoreError {
    fn from(e: BackupError) -> Self {
        Self::Backup(e)
    }
}

impl From<MigrationError> for StoreError {
    fn from(e: MigrationError) -> Self {
        Self::Migration(e)
    }
}

impl From<FernetError> for StoreError {
    fn from(e: FernetError) -> Self {
        Self::Fernet(e)
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(SqliteErrorKind::from(&e))
    }
}

/// Options for opening a [`ServerStore`] against a data directory.
#[derive(Default)]
pub struct OpenOptions<'a> {
    /// Raw `CASHPILOT_ENCRYPTION_KEY_FILE` string; whitespace-only values count as unset.
    pub key_file_env: Option<&'a str>,
    /// Raw `CASHPILOT_ENCRYPTION_KEY` string; whitespace-only values count as unset.
    pub key_env: Option<&'a str>,
    pub allow_ephemeral_key: bool,
    pub accept_unreadable_credentials: bool,
}

impl fmt::Debug for OpenOptions<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenOptions")
            .field(
                "has_key_file_env",
                &self
                    .key_file_env
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty()),
            )
            .field(
                "has_key_env",
                &self.key_env.map(str::trim).is_some_and(|s| !s.is_empty()),
            )
            .field("allow_ephemeral_key", &self.allow_ephemeral_key)
            .field(
                "accept_unreadable_credentials",
                &self.accept_unreadable_credentials,
            )
            .finish()
    }
}

/// Summary returned by [`ServerStore::open`] / [`ServerStore::finish_open`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenReport {
    pub backup: BackupOutcome,
    pub upgrade: UpgradeReport,
    pub key_source: KeySource,
    pub ephemeral_key: bool,
    pub key_verify: KeyVerifyOutcome,
    pub key_warnings: Vec<String>,
    pub encrypted_legacy_keys: Vec<String>,
}

/// Opened CashPilot 4.0 server store holding a synchronized SQLite connection,
/// the process-lifetime `.migrate.lock` (C1), and the active Fernet key.
/// `Clone + Send + Sync`. Never prints secrets in `Debug`.
#[derive(Clone)]
pub struct ServerStore {
    db: Arc<Mutex<Connection>>,
    _lock: Option<Arc<MigrateLock>>,
    db_path: Option<PathBuf>,
    resolved: Option<Arc<ResolvedKey>>,
    fernet: FernetKey,
    key_source: KeySource,
    ephemeral: bool,
}

impl fmt::Debug for ServerStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerStore")
            .field("key_source", &self.key_source)
            .field("ephemeral", &self.ephemeral)
            .finish_non_exhaustive()
    }
}

/// The snapshot this start owes before it upgrades a database at `version` (`None` when there is
/// no database yet). `spec_for` builds the spec for a label.
///
/// `pre-4.0.0` is the way back to 3.x and `pre-4.1.0` the way back to 4.0.x, so the version that
/// wrote the database picks the label. With credentials still in plaintext, a database already at
/// the target version still gets a snapshot, unless one from before the upgrade exists.
pub fn rollback_spec(
    version: Option<i32>,
    has_plaintext: bool,
    spec_for: impl Fn(&str) -> BackupSpec,
) -> BackupSpec {
    let mut spec = match version {
        Some(v) if v >= SCHEMA_4_0 => spec_for(PRE_4_1_BACKUP_NAME),
        _ => spec_for(PRE_4_0_BACKUP_NAME),
    };
    let source_version = |spec: &BackupSpec| {
        read_manifest(&spec.root.join("backups").join(&spec.label), &spec.label)
            .ok()
            .and_then(|manifest| manifest.source_user_version)
    };
    if has_plaintext && version.is_some_and(|v| v >= SCHEMA_4_1) && source_version(&spec).is_none()
    {
        // 3.x -> 4.1 whose conversion failed after the schema committed: the snapshot of that
        // upgrade is `pre-4.0.0`. Keep it instead of taking one of the half-upgraded database.
        let from_3x = spec_for(PRE_4_0_BACKUP_NAME);
        if source_version(&from_3x).is_some_and(|v| v < SCHEMA_4_0) {
            spec = from_3x;
            spec.skip_if_user_version_at_least = Some(SCHEMA_4_1);
        }
    }
    spec.allow_target_version_backup = has_plaintext;
    spec
}

impl ServerStore {
    /// Step 1: resolve the credential-encryption key (with M7 pre-mint ciphertext protection).
    pub fn resolve_key(
        data_dir: impl AsRef<Path>,
        options: &OpenOptions<'_>,
    ) -> Result<ResolvedKey, StoreError> {
        let data_dir = data_dir.as_ref();
        let db_path = data_dir.join(SERVER_DB_FILENAME);
        let key_file_path = options
            .key_file_env
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let resolved = resolve_fernet_key_for_db(
            data_dir,
            &db_path,
            key_file_path.as_deref(),
            options.key_env,
            options.allow_ephemeral_key,
            options.accept_unreadable_credentials,
        )?;
        Ok(resolved)
    }

    /// Step 2: verify the resolved key against any existing stored ciphertexts.
    pub fn verify_key(
        data_dir: impl AsRef<Path>,
        resolved: &ResolvedKey,
        accept_unreadable: bool,
    ) -> Result<KeyVerifyOutcome, StoreError> {
        let db_path = data_dir.as_ref().join(SERVER_DB_FILENAME);
        Ok(verify_encryption_key_matches(
            &db_path,
            resolved,
            accept_unreadable,
        )?)
    }

    /// Step 3: run the additive 4.0 schema upgrade in a single IMMEDIATE transaction.
    ///
    /// Requires a [`MigrateLock`] for `data_dir` so the split API cannot mutate the database
    /// without holding the process-lifetime lock (F6).
    pub fn upgrade_schema(
        data_dir: impl AsRef<Path>,
        lock: &MigrateLock,
    ) -> Result<UpgradeReport, StoreError> {
        let data_dir = data_dir.as_ref();
        if !lock.is_for_root(data_dir) {
            return Err(StoreError::Backup(BackupError::CorruptBackup(
                "migrate lock does not match data_dir for upgrade_schema".to_owned(),
            )));
        }
        let db_path = data_dir.join(SERVER_DB_FILENAME);
        Ok(upgrade_to_v4(&db_path)?)
    }

    /// Step 4: open the runtime SQLite connection, attach the process-lifetime `.migrate.lock`,
    /// and encrypt legacy plaintext credentials (skipped under an ephemeral key).
    pub fn finish_open(
        data_dir: impl AsRef<Path>,
        lock: MigrateLock,
        resolved: ResolvedKey,
        key_verify: KeyVerifyOutcome,
        backup: BackupOutcome,
        upgrade: UpgradeReport,
    ) -> Result<(Self, OpenReport), StoreError> {
        let accept_unreadable = matches!(key_verify, KeyVerifyOutcome::AcceptedUnreadable { .. });
        Self::finish_open_inner(
            data_dir.as_ref(),
            lock,
            resolved,
            backup,
            upgrade,
            accept_unreadable,
        )
    }

    fn finish_open_inner(
        data_dir: &Path,
        lock: MigrateLock,
        resolved: ResolvedKey,
        backup: BackupOutcome,
        upgrade: UpgradeReport,
        accept_unreadable: bool,
    ) -> Result<(Self, OpenReport), StoreError> {
        if !lock.is_for_root(data_dir) {
            return Err(StoreError::Backup(BackupError::CorruptBackup(
                "migrate lock does not match data_dir for finish_open".to_owned(),
            )));
        }
        let db_path = data_dir.join(SERVER_DB_FILENAME);
        // CR-6: Omit SQLITE_OPEN_CREATE here so a vanished DB fails instead of creating an empty file.
        let db = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(|e| StoreError::Sqlite(SqliteErrorKind::from_error_for_path(&e, &db_path)))?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;

        // A22-3: Re-validate version, CashPilot layout, and encryption key on the final handle
        // before any writes so a database substituted between upgrade and finish_open is rejected.
        let version: i32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version != SCHEMA_VERSION {
            return Err(StoreError::UnsupportedSchema(version));
        }
        validate_cashpilot_layout(&db, false)?;
        let key_verify = verify_encryption_key_matches_conn(&db, &resolved, accept_unreadable)?;

        let ephemeral = resolved.ephemeral;
        let key_source = resolved.source;
        let key_warnings = resolved.warnings.clone();
        let store = Self {
            db: Arc::new(Mutex::new(db)),
            _lock: Some(Arc::new(lock)),
            db_path: Some(db_path),
            resolved: Some(Arc::new(ResolvedKey {
                key: resolved.key.clone(),
                source: resolved.source,
                ephemeral,
                data_key_path: resolved.data_key_path.clone(),
                external_file_path: resolved.external_file_path.clone(),
                warnings: Vec::new(),
                env_key_matches: resolved.env_key_matches,
            })),
            fernet: resolved.key.clone(),
            key_source,
            ephemeral,
        };

        let encrypted_legacy_keys = if ephemeral {
            Vec::new()
        } else {
            store.encrypt_legacy_plaintext_credentials()?
        };
        crate::fernet::sync_recorded_key_policy(data_dir, &resolved)?;

        let report = OpenReport {
            backup,
            upgrade,
            key_source,
            ephemeral_key: ephemeral,
            key_verify,
            key_warnings,
            encrypted_legacy_keys,
        };
        Ok((store, report))
    }

    /// Full open sequence (§5.1, C1, N3):
    /// 1. Acquire process-lifetime `.migrate.lock` FIRST (before any key mint/write).
    /// 2. Refuse if `.restore-in-progress` exists (incomplete prior restore).
    /// 3. Validate source DB path (refuse symlinks/non-regular), recover any real hot rollback
    ///    journal under lock, and validate schema version + CashPilot layout.
    /// 4. If the live DB is missing or below [`SCHEMA_VERSION`], run read-only preflight of any
    ///    existing backup under the label this upgrade uses ([`rollback_spec`]). Already-upgraded
    ///    installs skip this so a pruned or damaged old snapshot never blocks startup (F1).
    /// 5. Separate read-only key verification from key publication so blank installs never back
    ///    up a freshly minted `.fernet_key`; take the one-time backup via [`BackupSpec::server`].
    /// 6. `upgrade_schema` -> `finish_open` (retaining `.migrate.lock` inside `ServerStore`).
    pub fn open(
        data_dir: impl AsRef<Path>,
        options: OpenOptions<'_>,
    ) -> Result<(Self, OpenReport), StoreError> {
        let lock = MigrateLock::try_acquire(data_dir.as_ref())?;
        // Use the canonical root captured at lock acquisition for every subsequent operation so a
        // retargeted symlink alias cannot redirect the upgrade away from the locked directory.
        let canonical_dir = lock.root().to_path_buf();
        let data_dir = canonical_dir.as_path();
        check_no_restore_in_progress(data_dir)?;

        // A3 + A7 + A22-1: Validate `cashpilot.db` path (refuse symlinks/non-regular), check
        // recoverability BEFORE any SQLite open (so a zero-byte main file with a `-wal` cannot
        // lose its WAL), recover any real hot rollback journal under `.migrate.lock` without
        // creating a DB, then validate schema version and CashPilot layout BEFORE inspecting
        // backups, generating `.fernet_key`, or creating a backup.
        let db_path = data_dir.join(SERVER_DB_FILENAME);
        cashpilot_backup::check_database_recoverable(&db_path)?;
        // True when the live DB exists and holds no table yet (a start cut off after its
        // snapshot and before the schema was created).
        let mut live_table_free = false;
        let mut live_has_plaintext_credentials = false;
        let live_user_version: Option<i32> = match std::fs::symlink_metadata(&db_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(StoreError::Sqlite(SqliteErrorKind {
                    code: Some(rusqlite::ErrorCode::CannotOpen),
                    extended: None,
                    os_kind: Some(e.kind()),
                }));
            }
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    return Err(StoreError::Migration(MigrationError::IncompatibleSchema(
                        "database path must be a regular file, not a symlink",
                    )));
                }
                let journal_path = cashpilot_backup::path_with_suffix(&db_path, "-journal");
                if std::fs::symlink_metadata(&journal_path).is_ok() {
                    // A7 + F7: A real hot rollback journal causes SQLITE_READONLY_ROLLBACK (776) on
                    // READ_ONLY open. SQLite requires a read-write open (without CREATE) to roll
                    // back the hot journal — the same rollback any 3.x reader performs on first
                    // open, so committed data is preserved. Because this runs before
                    // `check_v4_version`/`validate_cashpilot_layout`, an unrelated SQLite file
                    // with a hot journal is rolled back before being refused; future hardening
                    // can pre-check the 100-byte SQLite header magic or recover a scratch copy.
                    let rw =
                        Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
                            .map_err(|e| {
                                StoreError::Sqlite(SqliteErrorKind::from_error_for_path(
                                    &e, &db_path,
                                ))
                            })?;
                    rw.busy_timeout(Duration::from_secs(5))?;
                    let _: i32 = rw.query_row("PRAGMA user_version", [], |r| r.get(0))?;
                }
                let ro = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(|e| {
                        StoreError::Fernet(FernetError::DatabaseCheckFailed {
                            sqlite: SqliteErrorKind::from_error_for_path(&e, &db_path),
                        })
                    })?;
                let ver = check_v4_version(&ro)?;
                validate_cashpilot_layout(&ro, true)?;
                let tables: i64 = ro.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
                    [],
                    |r| r.get(0),
                )?;
                live_table_free = tables == 0;
                if !live_table_free {
                    live_has_plaintext_credentials = db_has_legacy_plaintext_credentials(&ro)?;
                }
                Some(ver)
            }
        };

        let spec = rollback_spec(live_user_version, live_has_plaintext_credentials, |label| {
            BackupSpec::server(data_dir, label)
        });
        let label = spec.label.as_str();

        // F1 + A2 + B: Only verify/reuse an existing snapshot when the live DB is missing, still
        // below the current schema, or still has legacy plaintext credentials waiting to be
        // encrypted. An already-upgraded install with no pending plaintext must never be bricked
        // by a pruned or damaged old snapshot.
        if (live_user_version.is_none_or(|v| v < SCHEMA_VERSION) || live_has_plaintext_credentials)
            && let ExistingBackupState::Valid(existing_manifest) =
                inspect_existing_backup_readonly(data_dir, label)?
            && existing_manifest.files.contains_key(SERVER_DB_FILENAME)
        {
            let backup_db = data_dir
                .join("backups")
                .join(label)
                .join(SERVER_DB_FILENAME);
            // F2: Open immutable read-only so even a legacy WAL-flagged snapshot never creates
            // `-wal`/`-shm` sidecars in the backup folder during preflight.
            let bro_uri = sqlite_immutable_ro_uri(&backup_db);
            let bro = Connection::open_with_flags(
                &bro_uri,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
            )
            .map_err(|_| {
                BackupError::CorruptBackup(format!(
                    "existing {label} backup database cannot be opened"
                ))
            })?;
            let bro_ver = check_v4_version(&bro).map_err(|_| {
                BackupError::CorruptBackup(format!(
                    "existing {label} backup database has an unsupported schema version"
                ))
            })?;
            // A verified table-free snapshot (v0, 0 tables) is allowed when the live DB is
            // table-free OR now holds a valid CashPilot layout (3.x initialized it after a cut-off
            // start; `create_pre_upgrade_backup` will archive it as stale and snapshot the live
            // DB). Nonempty unrelated snapshots, non-zero table-free snapshots, and table-free
            // snapshots with a missing live DB are still rejected.
            let allow_table_free_snapshot =
                live_table_free || (live_user_version.is_some() && bro_ver == 0);
            validate_cashpilot_layout(&bro, allow_table_free_snapshot).map_err(|_| {
                BackupError::CorruptBackup(format!(
                    "existing {label} backup database does not have the CashPilot server layout"
                ))
            })?;
        }

        let key_file_path = options
            .key_file_env
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        // A6: Separate read-only checks from key publication so a blank install (or key-less DB)
        // creates its pre-upgrade backup BEFORE minting a brand-new `.fernet_key`.
        let (resolved, _key_verify, backup) =
            if will_mint_new_key(data_dir, key_file_path.as_deref(), options.key_env) {
                preflight_no_ciphertexts_before_mint(
                    data_dir,
                    &db_path,
                    options.accept_unreadable_credentials,
                )?;
                let backup = create_pre_upgrade_backup(&spec, &lock)?;
                let resolved = Self::resolve_key(data_dir, &options)?;
                let key_verify =
                    Self::verify_key(data_dir, &resolved, options.accept_unreadable_credentials)?;
                (resolved, key_verify, backup)
            } else {
                let resolved = Self::resolve_key(data_dir, &options)?;
                let key_verify =
                    Self::verify_key(data_dir, &resolved, options.accept_unreadable_credentials)?;
                let backup = create_pre_upgrade_backup(&spec, &lock)?;
                (resolved, key_verify, backup)
            };

        // Persist the verified key separation policy BEFORE fallible schema upgrade or credential
        // conversion so an offline restore after a mid-upgrade failure still preserves it.
        crate::fernet::sync_recorded_key_policy(data_dir, &resolved)?;

        let upgrade = Self::upgrade_schema(data_dir, &lock)?;
        // R3-H: Pass `options.accept_unreadable_credentials` directly into final verification
        // so the explicit override is honored even if the earlier check matched an inert key
        // that the upgrade subsequently deleted.
        Self::finish_open_inner(
            data_dir,
            lock,
            resolved,
            backup,
            upgrade,
            options.accept_unreadable_credentials,
        )
    }

    /// Fault-injection test helper for row 18 (F6): runs lock acquisition, restore-marker check,
    /// source DB validation, and reads `<data_dir>/.fernet_key`, then injects an interruption
    /// during key resolution BEFORE backup or schema upgrade.
    #[cfg(feature = "fault-injection")]
    pub fn open_with_key_read_fault(
        data_dir: impl AsRef<Path>,
    ) -> Result<(Self, OpenReport), StoreError> {
        let lock = MigrateLock::try_acquire(data_dir.as_ref())?;
        let canonical_dir = lock.root().to_path_buf();
        let data_dir = canonical_dir.as_path();
        check_no_restore_in_progress(data_dir)?;
        let db_path = data_dir.join(SERVER_DB_FILENAME);
        cashpilot_backup::check_database_recoverable(&db_path)?;
        if db_path.exists() {
            let ro = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|e| {
                    StoreError::Fernet(FernetError::DatabaseCheckFailed {
                        sqlite: SqliteErrorKind::from_error_for_path(&e, &db_path),
                    })
                })?;
            let _ = check_v4_version(&ro)?;
            validate_cashpilot_layout(&ro, true)?;
        }
        // Actually touch the key-read phase (read `.fernet_key` if present) before injecting fault.
        let key_path = data_dir.join(crate::FERNET_KEY_FILENAME);
        let _ = std::fs::read(&key_path);
        Err(StoreError::Backup(BackupError::Interrupted))
    }

    /// Offline/test constructor: wrap an already-open SQLite connection (verifying it is at
    /// a schema [`is_supported_reader_version`] accepts).
    ///
    /// A schema-21 connection reads, but cannot move a worker: that needs `source_accounts`
    /// (schema 22 or later), so [`Self::move_worker_client_id`] refuses it with
    /// `UnsupportedSchema`. Run the upgrade path ([`Self::open`]) first.
    ///
    /// **Important (F6):** This constructor holds NO `.migrate.lock` and must NOT be used for
    /// live server runtime opens. Runtime callers must use [`ServerStore::open`] or the
    /// lock-checked split sequence (`MigrateLock::try_acquire` -> `upgrade_schema` -> `finish_open`).
    pub fn from_connection(
        db: Connection,
        fernet: FernetKey,
        key_source: KeySource,
        ephemeral: bool,
    ) -> Result<Self, StoreError> {
        let version: i32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if !is_supported_reader_version(version) {
            return Err(StoreError::UnsupportedSchema(version));
        }
        Ok(Self {
            db: Arc::new(Mutex::new(db)),
            _lock: None,
            db_path: None,
            resolved: None,
            fernet,
            key_source,
            ephemeral,
        })
    }

    /// Runtime key provenance for audited credential-storage operations.
    /// A borrowed connection has no authority over files in a data directory.
    pub fn resolved_key(&self) -> Option<&ResolvedKey> {
        self.resolved.as_deref()
    }

    pub fn db_path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    /// Acquire the connection mutex guard.
    pub fn connection_lock(&self) -> MutexGuard<'_, Connection> {
        self.db
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Run a closure with a shared reference to the underlying SQLite connection.
    pub fn with_connection<R>(&self, f: impl FnOnce(&Connection) -> R) -> R {
        let guard = self.connection_lock();
        f(&guard)
    }

    /// Run a closure with a mutable reference to the underlying SQLite connection.
    pub fn with_connection_mut<R>(&self, f: impl FnOnce(&mut Connection) -> R) -> R {
        let mut guard = self.connection_lock();
        f(&mut guard)
    }

    /// Check database readability for `/api/health` on a dedicated read-only SQLite connection
    /// with a short busy timeout so holding the shared connection mutex never stalls health probes.
    /// Still returns `false` when the database file is missing, unreadable, or corrupt.
    pub fn health_check_readable(&self, busy_timeout: std::time::Duration) -> bool {
        if let Some(path) = self.db_path.as_deref() {
            let Ok(conn) = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ) else {
                return false;
            };
            let _ = conn.busy_timeout(busy_timeout);
            return conn
                .query_row("SELECT COUNT(*) FROM config", [], |r| r.get::<_, i64>(0))
                .is_ok();
        }
        self.with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM config", [], |r| r.get::<_, i64>(0))
                .is_ok()
        })
    }

    pub fn fernet(&self) -> &FernetKey {
        &self.fernet
    }

    pub fn key_source(&self) -> KeySource {
        self.key_source
    }

    /// True when the active encryption key could not be persisted and dies with this process (M4).
    pub fn is_ephemeral_key(&self) -> bool {
        self.ephemeral
    }

    /// Decrypt an `enc:` value, returning `""` and logging an error if encrypted under another key
    /// (M6, matching Python `app/database.py:_decrypt_checked`). Never prints the value or key.
    pub(crate) fn decrypt_lossy(&self, raw: &str) -> String {
        self.decrypt_checked(raw).unwrap_or_default()
    }

    fn decrypt_checked(&self, raw: &str) -> Option<String> {
        match self.fernet.decrypt_value(raw) {
            Ok(plain) => Some(plain),
            Err(_) => {
                // 3.x logs at ERROR on purpose: this is unattended software, and the downstream
                // symptom is a provider auth failure that points nowhere near the real cause.
                // `%s` there is `_FERNET_KEY_FILE`, the data folder's `.fernet_key`.
                let key_file = self
                    .db_path
                    .as_deref()
                    .and_then(Path::parent)
                    .map(|dir| dir.join(crate::FERNET_KEY_FILENAME))
                    .unwrap_or_else(|| PathBuf::from(crate::FERNET_KEY_FILENAME));
                let _ = writeln!(
                    std::io::stderr(),
                    "[ERROR] cashpilot_store_server: Failed to decrypt a stored credential: the \
                     credential-encryption key (CASHPILOT_ENCRYPTION_KEY / {}) does not match the \
                     key this value was encrypted with. This is NOT a bad credential and NOT \
                     CASHPILOT_SECRET_KEY, which only signs sessions. Restore the original \
                     encryption key to recover, or re-enter the affected credentials.",
                    key_file.display()
                );
                None
            }
        }
    }

    /// Read a key from `config`, automatically decrypting secret keys (`enc:` prefix).
    /// A value encrypted under another key returns `Some("")` + error log (M6).
    /// Non-text SQLite values (BLOB, INTEGER, REAL) are stringified (N7, matching Python).
    pub fn get_config(&self, key: &str) -> Result<Option<String>, StoreError> {
        let raw: Option<String> = self.with_connection(|db| {
            db.query_row("SELECT value FROM config WHERE key = ?1", [key], |row| {
                Ok(value_ref_to_string(row.get_ref(0)?))
            })
            .optional()
        })?;
        match raw {
            None => Ok(None),
            Some(val) if is_secret_config_key(key) => Ok(Some(self.decrypt_lossy(&val))),
            Some(val) => Ok(Some(val)),
        }
    }

    /// Read only the key about to be written while holding the write transaction.
    /// A failed decrypt must never make an existing login look available for import.
    pub fn get_config_checked_in(
        &self,
        db: &Connection,
        key: &str,
    ) -> Result<Option<String>, StoreError> {
        let raw = db
            .query_row("SELECT value FROM config WHERE key = ?1", [key], |row| {
                try_value_ref_to_utf8_owned(row.get_ref(0)?)
                    .map(|(text, _)| text)
                    .ok_or(rusqlite::Error::InvalidQuery)
            })
            .optional()?;
        match raw {
            Some(text) if is_secret_config_key(key) => Ok(Some(self.fernet.decrypt_value(&text)?)),
            other => Ok(other),
        }
    }

    /// Upsert a key in `config`, matching Python `app/database.py:2789-2835` (M5, N2):
    /// - Uses SQLite `datetime('now')` (non-scoped default)
    /// - Re-saving an unchanged non-empty secret for a key in `collector_accounts.setting`
    ///   reuses the stored ciphertext so `rotate_collector_UPDATE` does NOT fire
    /// - Encrypts empty secret values (`""` -> `enc:...`)
    /// - Callers with catalog payout-account scope (e.g. `repocket_email`) use
    ///   [`Self::set_config_with_scope`] with `scoped_email = true`.
    pub fn set_config(&self, key: &str, value: &str) -> Result<(), StoreError> {
        self.set_config_with_scope(key, value, false)
    }

    pub fn set_config_with_scope(
        &self,
        key: &str,
        value: &str,
        scoped_email: bool,
    ) -> Result<(), StoreError> {
        let db = self.connection_lock();
        self.set_config_with_scope_in(&db, key, value, scoped_email)
    }

    /// [`Self::set_config_with_scope`] on a connection the caller already holds, for example
    /// inside its own `BEGIN IMMEDIATE` transaction. Never takes the connection lock itself.
    pub fn set_config_with_scope_in(
        &self,
        db: &Connection,
        key: &str,
        value: &str,
        scoped_email: bool,
    ) -> Result<(), StoreError> {
        // CR-8: Reject secret writes (including empty secrets) under an ephemeral key.
        if self.ephemeral && is_secret_config_key(key) {
            return Err(StoreError::EphemeralKeyRefused);
        }
        let (stored, scoped_flag): (SqlValue, bool) = if !value.is_empty()
            && is_secret_config_key(key)
        {
            // CR #9: schema-21 connections lack `collector_accounts`; skip ciphertext-reuse lookup
            // when the table is absent so nonempty secret writes still succeed.
            let has_collector_accounts: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='collector_accounts')",
                [],
                |row| row.get(0),
            )?;
            let existing: Option<(SqlValue, String)> = if has_collector_accounts {
                db.query_row(
                    "SELECT config.value FROM config
                     JOIN collector_accounts ON collector_accounts.setting = config.key
                     WHERE config.key = ?1",
                    [key],
                    |row| {
                        let val_ref = row.get_ref(0)?;
                        let raw = try_value_ref_to_owned(val_ref);
                        let as_str = raw.as_ref().map(|_| value_ref_to_string(val_ref));
                        Ok(raw.zip(as_str))
                    },
                )
                .optional()?
                .flatten()
            } else {
                None
            };
            // CR-9: Bind the original SqlValue on reuse so BLOB stays BLOB and TEXT stays TEXT,
            // preventing `rotate_collector_UPDATE` from firing on an unchanged BLOB secret.
            if let Some((old_raw, old_str)) = existing
                && old_str.starts_with(ENC_PREFIX)
                && self.fernet.decrypt_value(&old_str).ok().as_deref() == Some(value)
            {
                (old_raw, false)
            } else {
                (
                    SqlValue::Text(self.fernet.encrypt_value(value)?),
                    scoped_email,
                )
            }
        } else if is_secret_config_key(key) {
            // Empty secret is still encrypted, matching Python `_config_write_values`.
            (
                SqlValue::Text(self.fernet.encrypt_value(value)?),
                scoped_email,
            )
        } else {
            (SqlValue::Text(value.to_owned()), scoped_email)
        };

        let changed = db.execute(
            UPSERT_CONFIG_SQL,
            params![key, &stored, scoped_flag, scoped_flag],
        )?;
        if changed == 0 {
            let intentional_scoped_noop = scoped_flag
                && db.query_row(
                    "SELECT EXISTS(
                         SELECT 1 FROM config
                         WHERE key = ?1 AND value IS ?2 AND updated_at IS NOT NULL
                     )",
                    params![key, &stored],
                    |row| row.get::<_, bool>(0),
                )?;
            if !intentional_scoped_noop {
                return Err(StoreError::ConfigWriteSkipped);
            }
        }
        Ok(())
    }

    pub fn delete_config(&self, key: &str) -> Result<bool, StoreError> {
        let deleted =
            self.with_connection(|db| db.execute("DELETE FROM config WHERE key = ?1", [key]))?;
        Ok(deleted > 0)
    }

    /// List all `config` rows whose key starts with `prefix` (decrypting any secret values).
    /// A single unreadable secret returns `""` instead of failing the whole list (M6).
    /// Non-text SQLite values are stringified (N7).
    pub fn list_config_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>, StoreError> {
        self.read_config_prefix(prefix, |_| {})
    }

    pub fn config_snapshot(&self) -> Result<ConfigSnapshot, StoreError> {
        self.with_connection(|db| self.config_snapshot_in(db))
            .map_err(Into::into)
    }

    /// Read a consistent `ConfigSnapshot` using an existing connection or transaction.
    pub fn config_snapshot_in(&self, db: &Connection) -> rusqlite::Result<ConfigSnapshot> {
        let mut stmt = db.prepare("SELECT key, value FROM config ORDER BY key")?;
        let rows: Vec<(String, String)> = stmt
            .query_map([], |row| {
                Ok((
                    value_ref_to_string(row.get_ref(0)?),
                    value_ref_to_string(row.get_ref(1)?),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut values = BTreeMap::new();
        let mut unreadable_keys = BTreeSet::new();
        for (key, val) in rows {
            let decoded = if is_secret_config_key(&key) {
                self.decrypt_checked(&val).unwrap_or_else(|| {
                    unreadable_keys.insert(key.clone());
                    String::new()
                })
            } else {
                val
            };
            values.insert(key, decoded);
        }
        Ok(ConfigSnapshot {
            values,
            unreadable_keys,
        })
    }

    fn read_config_prefix(
        &self,
        prefix: &str,
        mut unreadable: impl FnMut(&str),
    ) -> Result<Vec<(String, String)>, StoreError> {
        let rows: Vec<(String, String)> = self.with_connection(|db| {
            let mut stmt = db.prepare("SELECT key, value FROM config ORDER BY key")?;
            let mapped = stmt.query_map([], |row| {
                Ok((
                    value_ref_to_string(row.get_ref(0)?),
                    value_ref_to_string(row.get_ref(1)?),
                ))
            })?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        let mut out = Vec::new();
        for (key, val) in rows {
            if key.starts_with(prefix) {
                let decoded = if is_secret_config_key(&key) {
                    self.decrypt_checked(&val).unwrap_or_else(|| {
                        unreadable(&key);
                        String::new()
                    })
                } else {
                    val
                };
                out.push((key, decoded));
            }
        }
        Ok(out)
    }

    /// Encrypt any secret `config` rows still stored in plaintext (no `enc:` prefix).
    /// Runs the scan and all updates in a single `BEGIN IMMEDIATE` transaction with
    /// compare-and-swap (`WHERE key = ?2 AND value = ?3`) so a partial failure rolls back
    /// cleanly (CR #10) and a concurrent save is never overwritten (CR #11).
    /// Returns the sorted list of key names that were encrypted (never their values).
    /// Skipped when `self.is_ephemeral_key()` is true (M4).
    /// Non-text SQLite values are stringified rather than failing `finish_open` (N7).
    pub fn encrypt_legacy_plaintext_credentials(&self) -> Result<Vec<String>, StoreError> {
        if self.ephemeral {
            return Ok(Vec::new());
        }
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        type Utf8Cell = Option<(String, SqlValue)>;
        let rows: Vec<(Utf8Cell, Utf8Cell)> = {
            let mut stmt = tx.prepare("SELECT key, value FROM config")?;
            let mapped = stmt.query_map([], |row| {
                let key_cell = try_value_ref_to_utf8_owned(row.get_ref(0)?);
                let val_cell = try_value_ref_to_utf8_owned(row.get_ref(1)?);
                Ok((key_cell, val_cell))
            })?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let mut stale: Vec<(String, SqlValue, String, SqlValue)> = Vec::new();
        for (key_cell, val_cell) in rows {
            let Some((k, orig_key)) = key_cell else {
                continue;
            };
            if !is_secret_config_key(&k) {
                continue;
            }
            let Some((v, orig_val)) = val_cell else {
                let _ = writeln!(
                    std::io::stderr(),
                    "warning: skipping malformed non-UTF-8 credential for '{k}'"
                );
                continue;
            };
            if !v.is_empty() && !v.starts_with(ENC_PREFIX) {
                stale.push((k, orig_key, v, orig_val));
            }
        }
        if stale.is_empty() {
            tx.commit()?;
            return Ok(Vec::new());
        }
        stale.sort_by(|a, b| a.0.cmp(&b.0));

        let mut encrypted_names = Vec::with_capacity(stale.len());
        let mut checked_keys: Vec<SqlValue> = Vec::with_capacity(stale.len());
        for (key, orig_key, value_str, orig_value) in stale {
            let enc = self.fernet.encrypt_value(&value_str)?;
            // CR-10 / A22-8: Bind both original key and value SqlValues in CAS so BLOB keys and
            // BLOB plaintext credentials migrate with exact storage-class matching.
            let changed = tx.execute(
                "UPDATE config SET value = ?1 WHERE key = ?2 AND value = ?3",
                params![enc, &orig_key, &orig_value],
            )?;
            if changed == 1 {
                encrypted_names.push(key);
            } else if changed > 1 {
                return Err(StoreError::ConfigWriteSkipped);
            }
            checked_keys.push(orig_key);
        }

        // R1-M9 / A22-8: Verify final row state for EVERY selected credential BEFORE commit.
        // Catches both silent `BEFORE UPDATE` skips and `AFTER UPDATE` triggers that restore an
        // earlier credential back to plaintext, while preserving legitimate concurrent saves
        // that already wrote an `enc:` value or cleared/deleted the row (CR #11).
        for orig_key in &checked_keys {
            let still_plaintext = tx
                .query_row(
                    "SELECT value FROM config WHERE key = ?1",
                    [orig_key],
                    |row| Ok(try_value_ref_to_utf8_owned(row.get_ref(0)?)),
                )
                .optional()?
                .flatten()
                .is_some_and(|(cur, _)| !cur.is_empty() && !cur.starts_with(ENC_PREFIX));
            if still_plaintext {
                return Err(StoreError::ConfigWriteSkipped);
            }
        }

        tx.commit()?;
        Ok(encrypted_names)
    }

    pub fn legacy_deployment_env_vars(&self) -> Result<Vec<(String, String)>, StoreError> {
        let rows: Vec<(String, String)> = self.with_connection(|db| {
            let mut stmt = db.prepare(
                "SELECT slug, env_vars_encrypted FROM deployments
                 WHERE env_vars_encrypted IS NOT NULL AND env_vars_encrypted != ''
                 ORDER BY slug",
            )?;
            let mapped = stmt.query_map([], |row| {
                Ok((
                    value_ref_to_string(row.get_ref(0)?),
                    value_ref_to_string(row.get_ref(1)?),
                ))
            })?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        let mut out = Vec::with_capacity(rows.len());
        for (slug, enc) in rows {
            let plain = self.decrypt_lossy(&enc);
            out.push((slug, plain));
        }
        Ok(out)
    }

    pub fn migrations_history(&self) -> Result<Vec<MigrationRecord>, StoreError> {
        self.with_connection(|db| {
            let mut stmt = db.prepare("SELECT id, name, applied_at FROM migrations ORDER BY id")?;
            let rows = stmt.query_map([], |row| {
                Ok(MigrationRecord {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    applied_at: row.get(2)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(StoreError::from)
    }

    /// Atomically move the authenticated worker `row_id` from `old` to `new` client_id
    /// (port of `app/database.py:move_worker_client_id`).
    ///
    /// - Refuses `"server"` on either side (`Reserved`).
    /// - When `old` exists, requires its `id == row_id` and matching `expected_device_type`.
    /// - When `old` is absent and `new` exists, returns `Moved` (idempotent lost-reply retry)
    ///   ONLY when that row's `id == row_id` and its `device_type` matches; otherwise refuses.
    /// - Refuses collisions (`old` and `new` both exist) and `device_type` mismatches.
    /// - Refuses (`Collision`) a move whose settings would land on another live worker's
    ///   `worker_<new>_…` keys, leaving every setting unchanged.
    /// - Requires schema 22 or later (`source_accounts`); an older connection gets
    ///   `UnsupportedSchema` before anything is written.
    pub fn move_worker_client_id(
        &self,
        row_id: i64,
        old: &str,
        new: &str,
        expected_device_type: &str,
    ) -> Result<MoveWorkerOutcome, StoreError> {
        if old == "server" || new == "server" {
            return Ok(MoveWorkerOutcome::Reserved);
        }
        if old.is_empty() || new.is_empty() || old == new {
            return Ok(MoveWorkerOutcome::NotFound);
        }

        self.with_connection_mut(|db| -> Result<MoveWorkerOutcome, StoreError> {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let version: i32 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            if !is_supported_account_version(version) {
                tx.rollback()?;
                return Err(StoreError::UnsupportedSchema(version));
            }
            let old_row: Option<(i64, String)> = tx
                .query_row(
                    "SELECT id, system_info FROM workers WHERE client_id = ?1",
                    params![old],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let new_row: Option<(i64, String)> = tx
                .query_row(
                    "SELECT id, system_info FROM workers WHERE client_id = ?1",
                    params![new],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;

            match (old_row, new_row) {
                (None, Some((new_row_id, new_info))) => {
                    tx.rollback()?;
                    if new_row_id != row_id {
                        Ok(MoveWorkerOutcome::Collision)
                    } else if device_type_matches(&new_info, expected_device_type) {
                        Ok(MoveWorkerOutcome::Moved)
                    } else {
                        Ok(MoveWorkerOutcome::TypeMismatch)
                    }
                }
                (None, None) => {
                    tx.rollback()?;
                    Ok(MoveWorkerOutcome::NotFound)
                }
                (Some(_), Some(_)) => {
                    tx.rollback()?;
                    Ok(MoveWorkerOutcome::Collision)
                }
                (Some((old_row_id, old_info)), None) => {
                    if old_row_id != row_id {
                        tx.rollback()?;
                        return Ok(MoveWorkerOutcome::NotFound);
                    }
                    if !device_type_matches(&old_info, expected_device_type) {
                        tx.rollback()?;
                        return Ok(MoveWorkerOutcome::TypeMismatch);
                    }

                    // A destination key under a live `<new>_…` worker's prefix is that worker's
                    // setting: copying onto it would overwrite it, so refuse before any write.
                    let new_prefix = format!("worker_{new}_");
                    let new_others: Vec<String> = {
                        let mut stmt = tx.prepare(
                            "SELECT client_id FROM workers WHERE substr(client_id, 1, ?1) = ?2 AND id != ?3",
                        )?;
                        let owner_prefix = format!("{new}_");
                        let rows = stmt.query_map(
                            params![owner_prefix.chars().count() as i64, &owner_prefix, row_id],
                            |r| Ok(format!("worker_{}_", r.get::<_, String>(0)?)),
                        )?;
                        rows.collect::<rusqlite::Result<Vec<_>>>()?
                    };
                    if !new_others.is_empty() {
                        let old_prefix = format!("worker_{old}_");
                        let mut stmt =
                            tx.prepare("SELECT key FROM config WHERE substr(key, 1, ?1) = ?2")?;
                        let old_keys = stmt
                            .query_map(
                                params![old_prefix.chars().count() as i64, &old_prefix],
                                |r| r.get::<_, String>(0),
                            )?
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        drop(stmt);
                        let clobbers = old_keys.iter().any(|key| {
                            let moved = format!("{new_prefix}{}", &key[old_prefix.len()..]);
                            new_others.iter().any(|o| moved.starts_with(o))
                        });
                        if clobbers {
                            tx.rollback()?;
                            return Ok(MoveWorkerOutcome::Collision);
                        }
                    }

                    let workers_updated = tx.execute(
                        "UPDATE workers SET client_id = ?1 WHERE id = ?2 AND client_id = ?3",
                        params![new, old_row_id, old],
                    )?;
                    if workers_updated != 1 {
                        return Err(StoreError::WorkerMoveIncomplete);
                    }
                    let verified_cid: Option<String> = tx
                        .query_row(
                            "SELECT client_id FROM workers WHERE id = ?1",
                            params![old_row_id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if verified_cid.as_deref() != Some(new) {
                        return Err(StoreError::WorkerMoveIncomplete);
                    }

                    for (count_sql, update_sql) in [
                        (
                            "SELECT COUNT(*) FROM enrollment_tokens WHERE client_id = ?1",
                            "UPDATE enrollment_tokens SET client_id = ?1 WHERE client_id = ?2",
                        ),
                        (
                            "SELECT COUNT(*) FROM source_accounts WHERE source = ?1",
                            "UPDATE source_accounts SET source = ?1 WHERE source = ?2",
                        ),
                        (
                            "SELECT COUNT(*) FROM earnings WHERE source = ?1",
                            "UPDATE earnings SET source = ?1 WHERE source = ?2",
                        ),
                        (
                            "SELECT COUNT(*) FROM alerts WHERE kind IN ('worker', 'docker') AND subject = ?1",
                            "UPDATE alerts SET subject = ?1 WHERE kind IN ('worker', 'docker') AND subject = ?2",
                        ),
                    ] {
                        let expected: i64 = tx.query_row(count_sql, params![old], |r| r.get(0))?;
                        let changed = tx.execute(update_sql, params![new, old])?;
                        let remaining: i64 = tx.query_row(count_sql, params![old], |r| r.get(0))?;
                        if changed as i64 != expected || remaining != 0 {
                            return Err(StoreError::WorkerMoveIncomplete);
                        }
                    }

                    let prefix = format!("worker_{old}_");
                    let keys: Vec<String> = {
                        let mut stmt = tx.prepare(
                            "SELECT key FROM config WHERE substr(key, 1, ?1) = ?2",
                        )?;
                        let rows = stmt.query_map(
                            params![prefix.chars().count() as i64, &prefix],
                            |r| r.get::<_, String>(0),
                        )?;
                        rows.collect::<rusqlite::Result<Vec<_>>>()?
                    };
                    let other_prefix = format!("{old}_");
                    let others: Vec<String> = {
                        let mut stmt = tx.prepare(
                            "SELECT client_id FROM workers WHERE substr(client_id, 1, ?1) = ?2 AND id != ?3",
                        )?;
                        let rows = stmt.query_map(
                            params![other_prefix.chars().count() as i64, &other_prefix, row_id],
                            |r| Ok(format!("worker_{}_", r.get::<_, String>(0)?)),
                        )?;
                        rows.collect::<rusqlite::Result<Vec<_>>>()?
                    };
                    for key in keys {
                        if others.iter().any(|o| key.starts_with(o)) {
                            continue;
                        }
                        let suffix = &key[prefix.len()..];
                        let moved = format!("worker_{new}_{suffix}");
                        let expected_row: Option<(SqlValue, SqlValue)> = tx
                            .query_row(
                                "SELECT value, updated_at FROM config WHERE key = ?1",
                                params![key],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .optional()?;
                        let Some(expected_row) = expected_row else {
                            return Err(StoreError::WorkerMoveIncomplete);
                        };
                        let inserted = tx.execute(
                            "INSERT OR REPLACE INTO config (key, value, updated_at) \
                             SELECT ?1, value, updated_at FROM config WHERE key = ?2",
                            params![moved, key],
                        )?;
                        if inserted != 1 {
                            return Err(StoreError::WorkerMoveIncomplete);
                        }
                        let copied_row: Option<(SqlValue, SqlValue)> = tx
                            .query_row(
                                "SELECT value, updated_at FROM config WHERE key = ?1",
                                params![moved],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .optional()?;
                        if copied_row.as_ref() != Some(&expected_row) {
                            return Err(StoreError::WorkerMoveIncomplete);
                        }
                        let deleted =
                            tx.execute("DELETE FROM config WHERE key = ?1", params![key])?;
                        let still_old: i64 = tx.query_row(
                            "SELECT COUNT(*) FROM config WHERE key = ?1",
                            params![key],
                            |r| r.get(0),
                        )?;
                        if deleted != 1 || still_old != 0 {
                            return Err(StoreError::WorkerMoveIncomplete);
                        }
                    }
                    tx.commit()?;
                    Ok(MoveWorkerOutcome::Moved)
                }
            }
        })
    }
}

/// Safely convert a SQLite `ValueRef` to `(String, SqlValue)` only when any TEXT or BLOB bytes
/// are valid UTF-8 (preserving the exact `SqlValue::Text` vs `SqlValue::Blob` storage class).
/// Returns `None` for non-UTF-8 TEXT or BLOB bytes so legacy migration never panics and never
/// corrupts raw bytes into U+FFFD replacement characters before encrypting.
/// Read-only check: true when `conn` has a `config` table with at least one secret key whose
/// value is non-empty UTF-8 without the `enc:` prefix (i.e. pending legacy plaintext conversion).
pub fn db_has_legacy_plaintext_credentials(conn: &Connection) -> Result<bool, StoreError> {
    let has_config: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'config'",
        [],
        |row| row.get(0),
    )?;
    if has_config == 0 {
        return Ok(false);
    }
    let mut stmt = conn.prepare("SELECT key, value FROM config")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let Some((k, _)) = try_value_ref_to_utf8_owned(row.get_ref(0)?) else {
            continue;
        };
        if !is_secret_config_key(&k) {
            continue;
        }
        let Some((v, _)) = try_value_ref_to_utf8_owned(row.get_ref(1)?) else {
            continue;
        };
        if !v.is_empty() && !v.starts_with(ENC_PREFIX) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Open `path` read-only and report whether it still holds legacy plaintext credentials.
pub fn db_has_legacy_plaintext_credentials_readonly(path: &Path) -> Result<bool, StoreError> {
    let ro = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| {
        StoreError::Fernet(FernetError::DatabaseCheckFailed {
            sqlite: SqliteErrorKind::from_error_for_path(&e, path),
        })
    })?;
    db_has_legacy_plaintext_credentials(&ro)
}

fn try_value_ref_to_utf8_owned(val: ValueRef<'_>) -> Option<(String, SqlValue)> {
    match val {
        ValueRef::Null => Some((String::new(), SqlValue::Null)),
        ValueRef::Integer(i) => Some((i.to_string(), SqlValue::Integer(i))),
        ValueRef::Real(f) => Some((f.to_string(), SqlValue::Real(f))),
        ValueRef::Text(b) => std::str::from_utf8(b)
            .ok()
            .map(|s| (s.to_owned(), SqlValue::Text(s.to_owned()))),
        ValueRef::Blob(b) => std::str::from_utf8(b)
            .ok()
            .map(|s| (s.to_owned(), SqlValue::Blob(b.to_vec()))),
    }
}

/// Safely convert a SQLite `ValueRef` to an owned `SqlValue` without panicking on malformed
/// non-UTF-8 `TEXT` cells (`rusqlite::types::ValueRef::to_owned` unwraps `from_utf8`).
/// Returns `None` for malformed `TEXT` so callers never panic or overwrite original bytes with
/// replacement characters.
pub(crate) fn try_value_ref_to_owned(val: ValueRef<'_>) -> Option<SqlValue> {
    match val {
        ValueRef::Null => Some(SqlValue::Null),
        ValueRef::Integer(i) => Some(SqlValue::Integer(i)),
        ValueRef::Real(f) => Some(SqlValue::Real(f)),
        ValueRef::Text(b) => std::str::from_utf8(b)
            .ok()
            .map(|s| SqlValue::Text(s.to_owned())),
        ValueRef::Blob(b) => Some(SqlValue::Blob(b.to_vec())),
    }
}

/// Stringify any SQLite column value so unexpected BLOB/INTEGER/REAL/NULL cells never abort
/// startup or config reads (deliberately safer than Python, which passes raw values through).
pub(crate) fn value_ref_to_string(val: ValueRef<'_>) -> String {
    match val {
        ValueRef::Null => String::new(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) => f.to_string(),
        ValueRef::Text(b) | ValueRef::Blob(b) => String::from_utf8_lossy(b).into_owned(),
    }
}

/// Build a SQLite `file:` URI with `mode=ro&immutable=1` so read-only snapshot inspection
/// never creates `-wal`/`-shm` sidecars in the backup folder (F2).
fn sqlite_immutable_ro_uri(path: &Path) -> String {
    // Unix: percent-encode the native path bytes, so a non-UTF-8 byte reaches SQLite unchanged
    // (SQLite decodes `%XX` in a URI filename back to the byte).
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
    sqlite_immutable_ro_uri_lossy(path)
}

#[cfg(not(unix))]
fn sqlite_immutable_ro_uri_lossy(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut encoded = String::with_capacity(raw.len() + 32);
    encoded.push_str("file:");
    #[cfg(windows)]
    let raw_owned = {
        // `fs::canonicalize` on Windows returns verbatim `\\?\` prefixes; strip them before
        // percent-encoding `?` so SQLite receives a valid `file:` URI.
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

#[cfg(all(test, unix))]
mod uri_tests {
    use super::*;

    /// CodeRabbit (#1451, store.rs:376/914): the snapshot URI keeps non-UTF-8 path bytes
    /// (percent-encoded), and reserved URI characters stay escaped.
    #[test]
    fn cr_immutable_uri_keeps_non_utf8_bytes() {
        use std::os::unix::ffi::OsStringExt;
        let path = PathBuf::from(std::ffi::OsString::from_vec(
            b"/d\xff/a%b?c#d/cashpilot.db".to_vec(),
        ));
        assert_eq!(
            sqlite_immutable_ro_uri(&path),
            "file:/d%FF/a%25b%3Fc%23d/cashpilot.db?mode=ro&immutable=1"
        );
    }
}
