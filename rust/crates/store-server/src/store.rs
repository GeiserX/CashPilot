//! High-level CashPilot 4.0 server store API.
//!
//! Combines the additive 4.0 schema upgrade, 3.x-compatible Fernet credential
//! encryption, legacy plaintext credential migration, and config/deployment
//! accessors that later batches (B17b2, B17c, B17d, B17e) stack on.
//!
//! Concurrency: `ServerStore` wraps its `rusqlite::Connection` in
//! `Arc<Mutex<Connection>>`, making `ServerStore: Clone + Send + Sync` for
//! shared axum handlers and background tasks without requiring a connection pool.

use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

pub use crate::SqliteErrorKind;
use crate::fernet::{
    ENC_PREFIX, FernetError, FernetKey, KeySource, KeyVerifyOutcome, ResolvedKey,
    is_secret_config_key, resolve_fernet_key_for_db, verify_encryption_key_matches,
    verify_encryption_key_matches_conn,
};
use crate::upgrade::{UpgradeReport, check_v4_version, upgrade_to_v4, validate_cashpilot_layout};
use crate::{
    MigrationError, SCHEMA_VERSION, is_supported_account_version, is_supported_reader_version,
};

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
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str(system_info_json) else {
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
    pub upgrade: UpgradeReport,
    pub key_source: KeySource,
    pub ephemeral_key: bool,
    pub key_verify: KeyVerifyOutcome,
    pub key_warnings: Vec<String>,
    pub encrypted_legacy_keys: Vec<String>,
}

/// Opened CashPilot 4.0 server store holding a synchronized SQLite connection and active Fernet key.
/// `Clone + Send + Sync`. Never prints secrets in `Debug`.
#[derive(Clone)]
pub struct ServerStore {
    db: Arc<Mutex<Connection>>,
    db_path: Option<PathBuf>,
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
    pub fn upgrade_schema(data_dir: impl AsRef<Path>) -> Result<UpgradeReport, StoreError> {
        let db_path = data_dir.as_ref().join(SERVER_DB_FILENAME);
        Ok(upgrade_to_v4(&db_path)?)
    }

    /// Step 4: open the runtime SQLite connection and encrypt legacy plaintext credentials
    /// (skipped when running with an ephemeral key, matching `app/database.py:1577-1583`).
    pub fn finish_open(
        data_dir: impl AsRef<Path>,
        resolved: ResolvedKey,
        key_verify: KeyVerifyOutcome,
        upgrade: UpgradeReport,
    ) -> Result<(Self, OpenReport), StoreError> {
        let accept_unreadable = matches!(key_verify, KeyVerifyOutcome::AcceptedUnreadable { .. });
        Self::finish_open_inner(data_dir.as_ref(), resolved, upgrade, accept_unreadable)
    }

    fn finish_open_inner(
        data_dir: &Path,
        resolved: ResolvedKey,
        upgrade: UpgradeReport,
        accept_unreadable: bool,
    ) -> Result<(Self, OpenReport), StoreError> {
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
        let key_warnings = resolved.warnings;
        let store = Self {
            db: Arc::new(Mutex::new(db)),
            db_path: Some(db_path),
            fernet: resolved.key,
            key_source,
            ephemeral,
        };

        // M4: never re-encrypt plaintext credentials under an ephemeral key.
        let encrypted_legacy_keys = if ephemeral {
            Vec::new()
        } else {
            store.encrypt_legacy_plaintext_credentials()?
        };

        let report = OpenReport {
            upgrade,
            key_source,
            ephemeral_key: ephemeral,
            key_verify,
            key_warnings,
            encrypted_legacy_keys,
        };
        Ok((store, report))
    }

    /// Full open sequence: preflight -> `resolve_key` -> `verify_key` -> `upgrade_schema` -> `finish_open`.
    pub fn open(
        data_dir: impl AsRef<Path>,
        options: OpenOptions<'_>,
    ) -> Result<(Self, OpenReport), StoreError> {
        let data_dir = data_dir.as_ref();
        // A22-1: Reject foreign / non-empty incompatible databases BEFORE generating `.fernet_key`.
        let db_path = data_dir.join(SERVER_DB_FILENAME);
        if let Ok(meta) = std::fs::metadata(&db_path)
            && meta.file_type().is_file()
            && let Ok(ro) = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        {
            check_v4_version(&ro)?;
            validate_cashpilot_layout(&ro, true)?;
        }
        let resolved = Self::resolve_key(data_dir, &options)?;
        let _key_verify =
            Self::verify_key(data_dir, &resolved, options.accept_unreadable_credentials)?;
        let upgrade = Self::upgrade_schema(data_dir)?;
        // R3-H: Pass `options.accept_unreadable_credentials` directly into final verification
        // so the explicit override is honored even if the earlier check matched an inert key
        // that the upgrade subsequently deleted.
        Self::finish_open_inner(
            data_dir,
            resolved,
            upgrade,
            options.accept_unreadable_credentials,
        )
    }

    /// Wrap an already-open SQLite connection (verifying it is at schema 21, 22, or 23).
    ///
    /// A schema-21 connection reads, but cannot move a worker: that needs `source_accounts`
    /// (schema 22 or later), so [`Self::move_worker_client_id`] refuses it with
    /// `UnsupportedSchema`. Run the upgrade path ([`Self::open`]) first.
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
            db_path: None,
            fernet,
            key_source,
            ephemeral,
        })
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
    /// (M6, matching Python `app/database.py:518-536`). Never prints the value or key.
    fn decrypt_lossy(&self, raw: &str, context_key: &str) -> String {
        match self.fernet.decrypt_value(raw) {
            Ok(plain) => plain,
            Err(_) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "error: failed to decrypt stored value for '{context_key}': encryption key mismatch"
                );
                String::new()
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
            Some(val) if is_secret_config_key(key) => Ok(Some(self.decrypt_lossy(&val, key))),
            Some(val) => Ok(Some(val)),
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

    /// Explicit scope variant of [`Self::set_config`].
    pub fn set_config_with_scope(
        &self,
        key: &str,
        value: &str,
        scoped_email: bool,
    ) -> Result<(), StoreError> {
        // CR-8: Reject secret writes (including empty secrets) under an ephemeral key.
        if self.ephemeral && is_secret_config_key(key) {
            return Err(StoreError::EphemeralKeyRefused);
        }
        let db = self.connection_lock();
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

    /// Delete a key from `config`, returning `true` if a row was removed.
    pub fn delete_config(&self, key: &str) -> Result<bool, StoreError> {
        let deleted =
            self.with_connection(|db| db.execute("DELETE FROM config WHERE key = ?1", [key]))?;
        Ok(deleted > 0)
    }

    /// List all `config` rows whose key starts with `prefix` (decrypting any secret values).
    /// A single unreadable secret returns `""` instead of failing the whole list (M6).
    /// Non-text SQLite values are stringified (N7).
    pub fn list_config_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>, StoreError> {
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
                    self.decrypt_lossy(&val, &key)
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

    /// Read non-empty legacy `deployments.env_vars_encrypted` values for wallet-phrase scanning (§7 #50).
    /// A row encrypted under another key returns `""` instead of failing the whole scan (M6).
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
            let plain = self.decrypt_lossy(&enc, &slug);
            out.push((slug, plain));
        }
        Ok(out)
    }

    /// Return the recorded entries from the `migrations` table in chronological order.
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
fn try_value_ref_to_owned(val: ValueRef<'_>) -> Option<SqlValue> {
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
fn value_ref_to_string(val: ValueRef<'_>) -> String {
    match val {
        ValueRef::Null => String::new(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) => f.to_string(),
        ValueRef::Text(b) | ValueRef::Blob(b) => String::from_utf8_lossy(b).into_owned(),
    }
}
