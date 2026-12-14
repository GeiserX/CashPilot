//! High-level CashPilot 4.0 server store API.
//!
//! Combines the additive 4.0 schema upgrade, 3.x-compatible Fernet credential
//! encryption, legacy plaintext credential migration, and config/deployment
//! accessors that later batches (B17b2, B17c, B17d, B17e) stack on.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use crate::fernet::{
    ENC_PREFIX, FernetError, FernetKey, KeySource, KeyVerifyOutcome, is_secret_config_key,
    resolve_fernet_key, verify_encryption_key_matches,
};
use crate::upgrade::{UpgradeReport, upgrade_to_v4};
use crate::{MigrationError, is_supported_reader_version};

/// Default server database filename inside the data directory.
pub const SERVER_DB_FILENAME: &str = "cashpilot.db";

/// One entry from the `migrations` history table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationRecord {
    pub id: i64,
    pub name: String,
    pub applied_at: String,
}

/// Errors returned by [`ServerStore`] operations. Never contains secret values.
#[derive(Debug)]
pub enum StoreError {
    Migration(MigrationError),
    Fernet(FernetError),
    Sqlite(rusqlite::Error),
    UnsupportedSchema(i32),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Migration(e) => write!(f, "{e}"),
            Self::Fernet(e) => write!(f, "{e}"),
            Self::Sqlite(_) => f.write_str("database operation failed"),
            Self::UnsupportedSchema(v) => write!(f, "unsupported server schema version {v}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Migration(e) => Some(e),
            Self::Fernet(e) => Some(e),
            Self::Sqlite(e) => Some(e),
            Self::UnsupportedSchema(_) => None,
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
        Self::Sqlite(e)
    }
}

/// Options for opening a [`ServerStore`] against a data directory.
#[derive(Default)]
pub struct OpenOptions<'a> {
    pub key_file_env: Option<&'a Path>,
    pub key_env: Option<&'a str>,
    pub allow_ephemeral_key: bool,
    pub accept_unreadable_credentials: bool,
}

impl fmt::Debug for OpenOptions<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenOptions")
            .field("has_key_file_env", &self.key_file_env.is_some())
            .field("has_key_env", &self.key_env.is_some())
            .field("allow_ephemeral_key", &self.allow_ephemeral_key)
            .field(
                "accept_unreadable_credentials",
                &self.accept_unreadable_credentials,
            )
            .finish()
    }
}

/// Summary returned by [`ServerStore::open`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenReport {
    pub upgrade: UpgradeReport,
    pub key_source: KeySource,
    pub key_verify: KeyVerifyOutcome,
    pub key_warnings: Vec<String>,
    pub encrypted_legacy_keys: Vec<String>,
}

/// Opened CashPilot 4.0 server store holding the SQLite connection and active Fernet key.
/// Never prints secrets in `Debug`.
pub struct ServerStore {
    db: Connection,
    db_path: Option<PathBuf>,
    fernet: FernetKey,
    key_source: KeySource,
}

impl fmt::Debug for ServerStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerStore")
            .field("key_source", &self.key_source)
            .finish_non_exhaustive()
    }
}

impl ServerStore {
    /// Open a server data directory: resolve and verify the Fernet key, run the
    /// additive 4.0 schema upgrade, open the connection with `busy_timeout`, and
    /// encrypt any legacy plaintext secret keys in `config`.
    pub fn open(
        data_dir: impl AsRef<Path>,
        options: OpenOptions<'_>,
    ) -> Result<(Self, OpenReport), StoreError> {
        let data_dir = data_dir.as_ref();
        let db_path = data_dir.join(SERVER_DB_FILENAME);

        // 1. Resolve Fernet key (3.x order)
        let resolved = resolve_fernet_key(
            data_dir,
            options.key_file_env,
            options.key_env,
            options.allow_ephemeral_key,
        )?;

        // 2. Verify key against any existing ciphertexts before modifying the database
        let key_verify = verify_encryption_key_matches(
            &db_path,
            &resolved,
            options.accept_unreadable_credentials,
        )?;

        // 3. Run additive 4.0 schema upgrade
        let upgrade = upgrade_to_v4(&db_path)?;

        // 4. Open runtime connection with busy_timeout and pragmas
        let db = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;

        let store = Self {
            db,
            db_path: Some(db_path),
            fernet: resolved.key,
            key_source: resolved.source,
        };

        // 5. Encrypt any legacy plaintext secret config rows (app/database.py:1590-1605)
        let encrypted_legacy_keys = store.encrypt_legacy_plaintext_credentials()?;

        let report = OpenReport {
            upgrade,
            key_source: resolved.source,
            key_verify,
            key_warnings: resolved.warnings,
            encrypted_legacy_keys,
        };
        Ok((store, report))
    }

    /// Wrap an already-open SQLite connection (verifying it is at schema 21, 22, or 23).
    pub fn from_connection(
        db: Connection,
        fernet: FernetKey,
        key_source: KeySource,
    ) -> Result<Self, StoreError> {
        let version: i32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if !is_supported_reader_version(version) {
            return Err(StoreError::UnsupportedSchema(version));
        }
        Ok(Self {
            db,
            db_path: None,
            fernet,
            key_source,
        })
    }

    pub fn db_path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    pub fn connection(&self) -> &Connection {
        &self.db
    }

    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.db
    }

    pub fn fernet(&self) -> &FernetKey {
        &self.fernet
    }

    pub fn key_source(&self) -> KeySource {
        self.key_source
    }

    /// Read a key from `config`, automatically decrypting secret keys (`enc:` prefix).
    pub fn get_config(&self, key: &str) -> Result<Option<String>, StoreError> {
        let raw: Option<String> = self
            .db
            .query_row("SELECT value FROM config WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?;
        match raw {
            None => Ok(None),
            Some(val) if is_secret_config_key(key) => Ok(Some(self.fernet.decrypt_value(&val)?)),
            Some(val) => Ok(Some(val)),
        }
    }

    /// Write a key to `config`, automatically encrypting secret keys with Fernet (`enc:` prefix).
    pub fn set_config(&self, key: &str, value: &str, now_iso: &str) -> Result<(), StoreError> {
        let stored = if is_secret_config_key(key) && !value.is_empty() {
            self.fernet.encrypt_value(value)?
        } else {
            value.to_owned()
        };
        self.db.execute(
            "INSERT INTO config (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, stored, now_iso],
        )?;
        Ok(())
    }

    /// Delete a key from `config`, returning `true` if a row was removed.
    pub fn delete_config(&self, key: &str) -> Result<bool, StoreError> {
        let deleted = self
            .db
            .execute("DELETE FROM config WHERE key = ?1", [key])?;
        Ok(deleted > 0)
    }

    /// List all `config` rows whose key starts with `prefix` (decrypting any secret values).
    pub fn list_config_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>, StoreError> {
        let mut stmt = self
            .db
            .prepare("SELECT key, value FROM config ORDER BY key")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (key, val) = row?;
            if key.starts_with(prefix) {
                let decoded = if is_secret_config_key(&key) {
                    self.fernet.decrypt_value(&val)?
                } else {
                    val
                };
                out.push((key, decoded));
            }
        }
        Ok(out)
    }

    /// Encrypt any secret `config` rows still stored in plaintext (no `enc:` prefix).
    /// Returns the sorted list of key names that were encrypted (never their values).
    pub fn encrypt_legacy_plaintext_credentials(&self) -> Result<Vec<String>, StoreError> {
        let mut stmt = self.db.prepare("SELECT key, value FROM config")?;
        let rows: Vec<(String, String)> = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);

        let mut stale: Vec<(String, String)> = rows
            .into_iter()
            .filter(|(k, v)| !v.is_empty() && is_secret_config_key(k) && !v.starts_with(ENC_PREFIX))
            .collect();
        if stale.is_empty() {
            return Ok(Vec::new());
        }
        stale.sort_by(|a, b| a.0.cmp(&b.0));

        let mut encrypted_names = Vec::with_capacity(stale.len());
        for (key, value) in stale {
            let enc = self.fernet.encrypt_value(&value)?;
            self.db.execute(
                "UPDATE config SET value = ?1 WHERE key = ?2",
                params![enc, key],
            )?;
            encrypted_names.push(key);
        }
        Ok(encrypted_names)
    }

    /// Read non-empty legacy `deployments.env_vars_encrypted` values for wallet-phrase scanning (§7 #50).
    /// 4.0 keeps the column and this read path, carries any non-empty value, and never writes it.
    pub fn legacy_deployment_env_vars(&self) -> Result<Vec<(String, String)>, StoreError> {
        let mut stmt = self.db.prepare(
            "SELECT slug, env_vars_encrypted FROM deployments
             WHERE env_vars_encrypted IS NOT NULL AND env_vars_encrypted != ''
             ORDER BY slug",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (slug, enc) = row?;
            let plain = self.fernet.decrypt_value(&enc)?;
            out.push((slug, plain));
        }
        Ok(out)
    }

    /// Return the recorded entries from the `migrations` table in chronological order.
    pub fn migrations_history(&self) -> Result<Vec<MigrationRecord>, StoreError> {
        let mut stmt = self
            .db
            .prepare("SELECT id, name, applied_at FROM migrations ORDER BY id")?;
        let rows = stmt.query_map([], |row| {
            Ok(MigrationRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                applied_at: row.get(2)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(StoreError::Sqlite)
    }
}
