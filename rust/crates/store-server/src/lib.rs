//! Offline SQLite schema migration for the CashPilot server.
//!
//! This is a blocking operation. Call it only on a private copy of a server
//! database. Application startup also requires credential conversion.

pub mod fernet;
pub mod keys;
pub mod ops;
pub mod store;
pub mod upgrade;

pub use keys::{
    KEY_BACKGROUND_LOCALE, KEY_DRIFT_IGNORED, KEY_SETUP_TOKEN, KEY_SUPPORTER_KEY,
    PREFIX_REMOVED_DEPLOYMENT, SETUP_TOKEN_LOG_MARKER, drift_ignore_key,
    format_setup_token_announcement, generate_setup_token,
};
pub use ops::{
    ALERT_COOLDOWN_HOURS, ActivityOpensHourlyRow, AlertRow, ClaimStateRow, ClaimStateUpdate,
    DeploymentPlacement, DeploymentRow, DriftWarning, EarningRow, IP_CHECK_KEEP_SECONDS,
    NewEarning, NodeTotals, ObligationRow, PREFIX_IMPORT_WAITING, PayoutAccount, PendingDeviceLink,
    ProxiedCopyRow, ProxyInfoRow, ProxyRow, RegisterOwnerOutcome, UsageHourlyBytesRow,
    UsageHourlyRow, WorkerFullRow, WorkerRow, public_ip,
};

pub use cashpilot_backup::{
    BACKUP_MANIFEST_VERSION, BackupManifest, BackupOutcome, BackupRole, BackupSpec, EntryKind,
    ExistingBackupState, MANIFEST_FILENAME, MIGRATE_LOCK_FILENAME, MigrateLock,
    PRE_4_0_BACKUP_NAME, PRE_4_1_BACKUP_NAME, PreUpgradeError as BackupError,
    RESTORE_IN_PROGRESS_FILENAME, RestoreReport, WORKER_RESTORE_RECORD_FILENAME,
    check_database_recoverable, check_free_space, check_no_restore_in_progress,
    create_pre_upgrade_backup, custom_database_backup_label, estimate_backup_bytes,
    inspect_existing_backup_readonly, is_live_docker_record, read_manifest, restore_backup,
    restore_backup_keeping_live, restore_backup_keeping_live_where,
    restore_server_backup_keeping_live_where, same_file_identity, validate_manifest,
    verify_backup_readonly, write_manifest,
};
#[cfg(feature = "fault-injection")]
pub use cashpilot_backup::{
    BackupFault, create_pre_upgrade_backup_with_hooks, restore_backup_with_fault,
};
pub use fernet::{
    DataKeyCopy, ENC_PREFIX, EncryptionKeyStatus, FERNET_KEY_FILENAME, FernetError, FernetKey,
    KEY_POLICY_FILENAME, KeySource, KeyVerifyOutcome, RecordedKeyPolicy, ResolvedKey,
    data_key_has_usable_copy, encryption_key_status, encryption_key_value, file_matches_fernet_key,
    is_secret_config_key, read_recorded_key_policy, read_recorded_key_policy_strict,
    remove_data_folder_key, resolve_fernet_key_for_db, sync_recorded_key_policy,
    verify_encryption_key_matches,
};
pub use store::{
    MigrationRecord, MoveWorkerOutcome, OpenOptions, OpenReport, SERVER_DB_FILENAME, ServerStore,
    StoreError, db_has_legacy_plaintext_credentials, db_has_legacy_plaintext_credentials_readonly,
    rollback_spec,
};
#[cfg(feature = "fault-injection")]
pub use upgrade::UpgradeFault;
pub use upgrade::{
    INERT_CONFIG_KEYS, UpgradeReport, upgrade_existing_to_v4, upgrade_to_v4,
    validate_existing_db_readonly,
};

use std::{collections::HashSet, error::Error, fmt, fs, io, path::Path, time::Duration};

/// Parse a persisted Python JSON object (`NaN`, `Infinity`, `-Infinity` become `null`),
/// returning `{}` if the text is malformed or not a JSON object.
/// Numeric proxied names stay invalid, since a null name would mean "absent".
pub fn parse_json_object_lossy(raw: &str) -> serde_json::Value {
    let val = serde_json::from_str::<serde_json::Value>(raw).or_else(|_| {
        let sanitized = replace_nonfinite_json_tokens(raw, "null");
        let mut value = serde_json::from_str::<serde_json::Value>(&sanitized)?;
        // Python rejects numeric names. Only on this fallback path, distinguish a
        // literal null from a replaced number without changing unrelated telemetry.
        if let Some(entries) = value
            .get_mut("proxied")
            .and_then(serde_json::Value::as_array_mut)
        {
            let marked = replace_nonfinite_json_tokens(raw, "false");
            let marked: serde_json::Value = serde_json::from_str(&marked)?;
            for (index, entry) in entries.iter_mut().enumerate() {
                for field in ["slug", "service"] {
                    if entry[field].is_null() && marked["proxied"][index][field] == false {
                        entry[field] = serde_json::Value::Bool(false);
                    }
                }
            }
        }
        Ok::<_, serde_json::Error>(value)
    });
    match val {
        Ok(v @ serde_json::Value::Object(_)) => v,
        _ => serde_json::json!({}),
    }
}

fn replace_nonfinite_json_tokens(raw: &str, replacement: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            let ch = raw[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }
        let prev_ok = i == 0
            || matches!(
                bytes[i - 1],
                b' ' | b'\t' | b'\r' | b'\n' | b':' | b',' | b'['
            );
        if prev_ok {
            let rest = &raw[i..];
            let token_len = if rest.starts_with("-Infinity") {
                Some(9)
            } else if rest.starts_with("Infinity") {
                Some(8)
            } else if rest.starts_with("NaN") {
                Some(3)
            } else {
                None
            };
            if let Some(len) = token_len {
                let after = i + len;
                let next_ok = after == bytes.len()
                    || matches!(
                        bytes[after],
                        b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']'
                    );
                if next_ok {
                    out.push_str(replacement);
                    i = after;
                    continue;
                }
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

use rusqlite::{Connection, OpenFlags, TransactionBehavior};

/// Production schema version of 4.1 (strict additive superset of 21, 22 and 23).
pub const SCHEMA_VERSION: i32 = cashpilot_backup::SCHEMA_4_1;
/// Schema version of 4.0.x.
pub const V4_0_SCHEMA_VERSION: i32 = cashpilot_backup::SCHEMA_4_0;
/// Python main schema version with `earning_accounts`.
pub const ACCOUNTS_SCHEMA_VERSION: i32 = 22;
/// Legacy v21 baseline pin used ONLY by `migrate()` and `compat storage migrate`.
pub const LEGACY_3X_SCHEMA_PIN: i32 = 21;

/// True for any schema version that server reader crates accept (v21, v22, 4.0 v23, or 4.1 v24).
pub const fn is_supported_reader_version(version: i32) -> bool {
    matches!(
        version,
        LEGACY_3X_SCHEMA_PIN | ACCOUNTS_SCHEMA_VERSION | V4_0_SCHEMA_VERSION | SCHEMA_VERSION
    )
}

/// True for any schema version that account-aware crates accept (v22, 4.0 v23, or 4.1 v24).
pub const fn is_supported_account_version(version: i32) -> bool {
    matches!(
        version,
        ACCOUNTS_SCHEMA_VERSION | V4_0_SCHEMA_VERSION | SCHEMA_VERSION
    )
}

const PAYOUT_EVIDENCE_SINCE: i32 = 21;
pub(crate) const SCHEMA: &str = include_str!("schema.sql");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialMigration {
    /// Leave stored values opaque for offline schema comparisons.
    SkipForCompatibility,
    /// Fail before opening the database until conversion is implemented.
    RequireConversion,
}

/// Redacted SQLite error kind — exposes the SQLite error code and OS errno class
/// without leaking trigger text or column values (N9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqliteErrorKind {
    pub code: Option<rusqlite::ErrorCode>,
    pub extended: Option<i32>,
    pub os_kind: Option<io::ErrorKind>,
}

impl SqliteErrorKind {
    /// Construct a redacted error kind, probing the OS error kind for `path` when SQLite
    /// reports an open/I/O/permission failure.
    pub fn from_error_for_path(err: &rusqlite::Error, path: &Path) -> Self {
        let mut kind = Self::from(err);
        if kind.os_kind.is_none()
            && matches!(
                kind.code,
                Some(
                    rusqlite::ErrorCode::CannotOpen
                        | rusqlite::ErrorCode::SystemIoFailure
                        | rusqlite::ErrorCode::ReadOnly
                        | rusqlite::ErrorCode::NotFound
                        | rusqlite::ErrorCode::PermissionDenied
                )
            )
            && let Err(io_err) = fs::File::open(path)
        {
            kind.os_kind = Some(io_err.kind());
        }
        kind
    }
}

impl From<&rusqlite::Error> for SqliteErrorKind {
    fn from(err: &rusqlite::Error) -> Self {
        let (code, extended) = match err.sqlite_error() {
            Some(ffi) => (Some(ffi.code), Some(ffi.extended_code)),
            None => (err.sqlite_error_code(), None),
        };
        let os_kind = match code {
            Some(rusqlite::ErrorCode::PermissionDenied) => Some(io::ErrorKind::PermissionDenied),
            Some(rusqlite::ErrorCode::NotFound) => Some(io::ErrorKind::NotFound),
            _ => None,
        };
        Self {
            code,
            extended,
            os_kind,
        }
    }
}

impl fmt::Display for SqliteErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SQLite operation failed")?;
        match (self.code, self.os_kind) {
            (Some(code), Some(os)) => write!(f, " ({code:?}, os: {os:?})"),
            (Some(code), None) => write!(f, " ({code:?})"),
            (None, Some(os)) => write!(f, " (os: {os:?})"),
            (None, None) => Ok(()),
        }
    }
}

#[derive(Debug)]
pub enum MigrationError {
    CredentialConversionUnavailable,
    InvalidPath,
    UnsupportedVersion(i32),
    UnsupportedWorkers,
    IncompatibleSchema(&'static str),
    DuplicateEarningsReadings(i64),
    IncompleteAccountRegistration(i64),
    Interrupted,
    Sqlite(SqliteErrorKind),
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CredentialConversionUnavailable => write!(f, "credential conversion unavailable"),
            Self::InvalidPath => write!(f, "expected a database file path"),
            Self::UnsupportedVersion(version) => write!(f, "unsupported schema version {version}"),
            Self::UnsupportedWorkers => write!(f, "cannot safely rebuild legacy workers"),
            Self::IncompatibleSchema(reason) => {
                write!(f, "incompatible server database schema: {reason}")
            }
            Self::DuplicateEarningsReadings(n) => write!(
                f,
                "found {n} duplicate earnings reading(s) on an account-aware database; \
                 remove the duplicate earnings readings, then rerun the upgrade"
            ),
            Self::IncompleteAccountRegistration(n) => write!(
                f,
                "earnings backfill left {n} stream(s) unregistered in source_accounts; \
                 remove any trigger blocking source_accounts inserts, then rerun the upgrade"
            ),
            Self::Interrupted => write!(f, "migration interrupted before commit"),
            // SQLite errors can contain trigger text supplied by the database; emit code + OS kind only.
            Self::Sqlite(kind) => write!(f, "{kind}"),
        }
    }
}

impl Error for MigrationError {}

impl From<rusqlite::Error> for MigrationError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(SqliteErrorKind::from(&error))
    }
}

/// Create or upgrade the supplied file in place. All schema and data changes
/// commit together. SQLite can persist WAL mode even if the transaction fails.
pub fn migrate(
    path: impl AsRef<Path>,
    credentials: CredentialMigration,
) -> Result<(), MigrationError> {
    if credentials == CredentialMigration::RequireConversion {
        return Err(MigrationError::CredentialConversionUnavailable);
    }
    let path = path.as_ref();
    if path.as_os_str().is_empty() || path == Path::new(":memory:") {
        return Err(MigrationError::InvalidPath);
    }
    // Treat the argument as a filename, without SQLite URI options.
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;
    let mut db = Connection::open_with_flags(path, flags)
        .map_err(|e| MigrationError::Sqlite(SqliteErrorKind::from_error_for_path(&e, path)))?;
    db.busy_timeout(Duration::from_secs(5))?;
    version(&db)?;
    let pages: i64 = db.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    if pages == 0 {
        db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
    }
    db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Recheck after taking the writer lock. A supported stamp never bypasses
    // the column guards, even if a previous upgrade already stamped v21.
    let previous = version(&tx)?;
    let tables: HashSet<String> = tx
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if tables.contains("workers_new") && !tables.contains("workers") {
        // An interrupted DROP/RENAME may have left the only copy here.
        return Err(MigrationError::UnsupportedWorkers);
    }
    if tables.contains("earnings") {
        deduplicate_earnings(&tx)?;
    }
    tx.execute_batch(SCHEMA)?;
    if !tables.contains("image_updates") {
        // Match the serialized defaults in app/image_updates.py, including
        // whitespace. An owner can already have saved their own preference.
        let settings = if tables.is_empty() {
            r#"{"mode": "auto", "hour": 4}"#
        } else {
            r#"{"mode": "off", "hour": 4, "offer": true}"#
        };
        tx.execute(
            "INSERT OR IGNORE INTO config (key, value) VALUES ('image_updates', ?1)",
            [settings],
        )?;
    }
    migrate_workers(&tx)?;
    migrate_columns(&tx, previous)?;
    if previous != LEGACY_3X_SCHEMA_PIN {
        tx.pragma_update(None, "user_version", LEGACY_3X_SCHEMA_PIN)?;
    }
    tx.commit()?;
    db.close()
        .map_err(|(_, error)| MigrationError::Sqlite(SqliteErrorKind::from(&error)))
}

fn version(db: &Connection) -> Result<i32, MigrationError> {
    let version = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if !(0..=LEGACY_3X_SCHEMA_PIN).contains(&version) {
        return Err(MigrationError::UnsupportedVersion(version));
    }
    Ok(version)
}

pub(crate) fn columns(db: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    db.prepare("SELECT name FROM pragma_table_info(?1)")?
        .query_map([table], |row| row.get(0))?
        .collect()
}

pub(crate) fn deduplicate_earnings(db: &Connection) -> rusqlite::Result<()> {
    let indexed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master
         WHERE type='index' AND name='idx_earnings_platform_source_date')",
        [],
        |row| row.get(0),
    )?;
    if indexed {
        return Ok(());
    }
    // Before source existed, every reading belonged to the server. Group
    // actual columns so delimiters in a platform or source cannot merge rows.
    let cols = columns(db, "earnings")?;
    let group = if cols.contains("source") && cols.contains("account_id") {
        "platform, source, account_id, date"
    } else if cols.contains("source") {
        "platform, source, date"
    } else {
        "platform, date"
    };
    let duplicates: bool = db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM earnings GROUP BY {group} HAVING COUNT(*) > 1)"),
        [],
        |row| row.get(0),
    )?;
    if duplicates {
        db.execute(
            &format!(
                "DELETE FROM earnings WHERE id NOT IN
                      (SELECT MAX(id) FROM earnings GROUP BY {group})"
            ),
            [],
        )?;
    }
    Ok(())
}

pub(crate) fn migrate_workers(db: &Connection) -> Result<Vec<String>, MigrationError> {
    let mut applied = Vec::new();
    let before = columns(db, "workers")?;
    if !before.contains("client_id") {
        // Only the legacy layout can be projected without losing columns.
        for name in &before {
            if !matches!(
                name.as_str(),
                "id" | "name"
                    | "url"
                    | "status"
                    | "containers"
                    | "apps"
                    | "system_info"
                    | "last_heartbeat"
                    | "registered_at"
            ) {
                return Err(MigrationError::UnsupportedWorkers);
            }
        }
        let apps = if before.contains("apps") {
            "apps"
        } else {
            "'[]'"
        };
        // Legacy name was unique. Keep it as the display name and use it as
        // the initial client ID. The original table survives a failed copy.
        db.execute_batch(&format!(
            "DROP TABLE IF EXISTS workers_new;
             CREATE TABLE workers_new (
                 id              INTEGER PRIMARY KEY AUTOINCREMENT,
                 client_id       TEXT    NOT NULL UNIQUE,
                 name            TEXT    NOT NULL DEFAULT '',
                 url             TEXT    NOT NULL DEFAULT '',
                 status          TEXT    NOT NULL DEFAULT 'online',
                 containers      TEXT    NOT NULL DEFAULT '[]',
                 apps            TEXT    NOT NULL DEFAULT '[]',
                 system_info     TEXT    NOT NULL DEFAULT '{{}}',
                 last_heartbeat  TEXT,
                 registered_at   TEXT    NOT NULL DEFAULT (datetime('now'))
             );
             INSERT INTO workers_new
                 (id, client_id, name, url, status, containers, apps, system_info, last_heartbeat, registered_at)
             SELECT id, name, name, url, status, containers, {apps}, system_info, last_heartbeat, registered_at
             FROM workers;
             DROP TABLE workers;
             ALTER TABLE workers_new RENAME TO workers;
             CREATE INDEX IF NOT EXISTS idx_workers_status ON workers (status);"
        ))?;
        applied.push("workers.client_id".to_owned());
    }
    let old = add_missing_recorded(
        db,
        "workers",
        &[
            ("apps", "TEXT NOT NULL DEFAULT '[]'"),
            ("api_key_enc", "TEXT"),
            ("key_confirmed", "INTEGER NOT NULL DEFAULT 0"),
            ("key_issued_at", "TEXT"),
        ],
        &mut applied,
    )?;
    if !old.contains("key_issued_at") {
        db.execute(
            "UPDATE workers SET key_issued_at = datetime('now')
             WHERE api_key_enc IS NOT NULL AND api_key_enc != '' AND key_confirmed = 0",
            [],
        )?;
    }
    Ok(applied)
}

fn add_missing_recorded(
    db: &Connection,
    table: &str,
    additions: &[(&str, &str)],
    applied: &mut Vec<String>,
) -> rusqlite::Result<HashSet<String>> {
    let before = columns(db, table)?;
    for &(name, definition) in additions {
        if !before.contains(name) {
            db.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {name} {definition}"),
                [],
            )?;
            applied.push(format!("{table}.{name}"));
        }
    }
    Ok(before)
}

pub(crate) fn migrate_columns(db: &Connection, previous: i32) -> rusqlite::Result<Vec<String>> {
    let mut applied = Vec::new();
    add_missing_recorded(
        db,
        "deployment_specs",
        &[("prior_spec_encrypted", "TEXT")],
        &mut applied,
    )?;
    add_missing_recorded(
        db,
        "proxied_copies",
        &[
            ("removing_since", "TEXT"),
            ("rename_pending", "INTEGER NOT NULL DEFAULT 0"),
            ("acknowledged", "TEXT NOT NULL DEFAULT '[]'"),
            ("runs_alone", "INTEGER"),
        ],
        &mut applied,
    )?;
    add_missing_recorded(
        db,
        "user_preferences",
        &[("theme", "TEXT"), ("language", "TEXT")],
        &mut applied,
    )?;

    let earnings = add_missing_recorded(
        db,
        "earnings",
        &[
            ("fx_rate_usd", "REAL"),
            ("source", "TEXT NOT NULL DEFAULT 'server'"),
            ("earned", "REAL"),
            ("payout_address", "TEXT"),
            ("daily_low", "REAL"),
        ],
        &mut applied,
    )?;
    // Older volumes can still forbid a second source for the same day.
    // Both fresh and upgraded files need the index only after source exists.
    // On v22+ databases (where account_id exists), the 4-column index is managed
    // by ensure_v22_earnings_index so two accounts on the same day never collide.
    if !earnings.contains("account_id") {
        let legacy_on_earnings: Option<String> = db
            .query_row(
                "SELECT name FROM main.sqlite_master
                 WHERE type='index'
                   AND name COLLATE NOCASE = 'idx_earnings_platform_date'
                   AND tbl_name = 'earnings'",
                [],
                |row| row.get(0),
            )
            .ok();
        if let Some(legacy_name) = legacy_on_earnings {
            let quoted = format!("\"{}\"", legacy_name.replace('"', "\"\""));
            db.execute_batch(&format!("DROP INDEX IF EXISTS main.{quoted};"))?;
        }
        let foreign_current: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_master
                 WHERE type='index'
                   AND name COLLATE NOCASE = 'idx_earnings_platform_source_date'
                   AND tbl_name <> 'earnings')",
            [],
            |row| row.get(0),
        )?;
        if !foreign_current {
            db.execute_batch(
                "CREATE UNIQUE INDEX IF NOT EXISTS main.idx_earnings_platform_source_date
                     ON earnings (platform, source, date);",
            )?;
        }
    }

    add_missing_recorded(
        db,
        "health_events",
        &[("worker_id", "INTEGER"), ("instance", "INTEGER")],
        &mut applied,
    )?;
    add_missing_recorded(
        db,
        "alerts",
        &[
            ("category", "TEXT"),
            ("push_pending", "INTEGER NOT NULL DEFAULT 0"),
            ("refused_at", "TEXT"),
            ("account_evidence", "TEXT"),
        ],
        &mut applied,
    )?;
    add_missing_recorded(
        db,
        "deployments",
        &[("spec_encrypted", "TEXT NOT NULL DEFAULT ''")],
        &mut applied,
    )?;
    // Unknown config ages must stay NULL on upgrade.
    add_missing_recorded(db, "config", &[("updated_at", "TEXT")], &mut applied)?;
    add_missing_recorded(
        db,
        "device_identities",
        &[("holders", "INTEGER NOT NULL DEFAULT 1")],
        &mut applied,
    )?;
    add_missing_recorded(
        db,
        "claim_state",
        &[
            ("notify_pending", "TEXT"),
            ("login_fp", "TEXT"),
            ("status_fp", "TEXT"),
        ],
        &mut applied,
    )?;
    add_missing_recorded(db, "claim_log", &[("login_fp", "TEXT")], &mut applied)?;
    add_missing_recorded(
        db,
        "users",
        &[("password_changed_at", "REAL DEFAULT 0")],
        &mut applied,
    )?;

    // A stamped older writer could change balances without updating these
    // fields. An unstamped file or a partial column addition proves no such write.
    if (1..PAYOUT_EVIDENCE_SINCE).contains(&previous)
        && earnings.contains("payout_address")
        && earnings.contains("daily_low")
    {
        let cleared = db.execute(
            "UPDATE earnings SET payout_address = NULL, daily_low = NULL
             WHERE payout_address IS NOT NULL OR daily_low IS NOT NULL",
            [],
        )?;
        if cleared > 0 {
            applied.push("earnings.payout_evidence_reset".to_owned());
        }
    }
    Ok(applied)
}

#[cfg(test)]
mod parse_json_object_lossy_tests {
    use super::parse_json_object_lossy;

    #[test]
    fn nonfinite_proxied_names_stay_malformed() {
        let raw = r#"{"load":NaN,"proxied":[{"slug":NaN},{"service":-Infinity},{"slug":null},{"service":"Infinity","rx":Infinity}]}"#;
        let parsed = parse_json_object_lossy(raw);
        let entries = &parsed["proxied"];
        for value in [&entries[0]["slug"], &entries[1]["service"]] {
            assert!(!value.is_null() && !value.is_string());
        }
        assert!(entries[2]["slug"].is_null());
        assert_eq!(entries[3]["service"], "Infinity");
        assert!(entries[3]["rx"].is_null());
        assert!(parsed["load"].is_null());
    }

    #[test]
    fn replaces_bare_nonfinite_tokens_without_touching_strings() {
        let raw = r#"{"device_type":"android","a":NaN,"b":Infinity,"c":-Infinity,"label":"NaN Infinity -Infinity"}"#;
        let parsed = parse_json_object_lossy(raw);
        assert_eq!(parsed["device_type"], "android");
        assert!(parsed["a"].is_null());
        assert!(parsed["b"].is_null());
        assert!(parsed["c"].is_null());
        assert_eq!(parsed["label"], "NaN Infinity -Infinity");
    }
}
