//! Offline SQLite schema migration for the CashPilot server.
//!
//! This is a blocking operation. Call it only on a private copy of a server
//! database. Application startup also requires credential conversion.

use std::{collections::HashSet, error::Error, fmt, path::Path, time::Duration};

use rusqlite::{Connection, OpenFlags, TransactionBehavior};

pub const SCHEMA_VERSION: i32 = 21;
const PAYOUT_EVIDENCE_SINCE: i32 = 21;
const SCHEMA: &str = include_str!("schema.sql");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialMigration {
    /// Leave stored values opaque for offline schema comparisons.
    SkipForCompatibility,
    /// Fail before opening the database until conversion is implemented.
    RequireConversion,
}

#[derive(Debug)]
pub enum MigrationError {
    CredentialConversionUnavailable,
    InvalidPath,
    UnsupportedVersion(i32),
    UnsupportedWorkers,
    Sqlite(rusqlite::Error),
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CredentialConversionUnavailable => write!(f, "credential conversion unavailable"),
            Self::InvalidPath => write!(f, "expected a database file path"),
            Self::UnsupportedVersion(version) => write!(f, "unsupported schema version {version}"),
            Self::UnsupportedWorkers => write!(f, "cannot safely rebuild legacy workers"),
            // SQLite errors can contain trigger text supplied by the database.
            Self::Sqlite(_) => write!(f, "SQLite operation failed"),
        }
    }
}

impl Error for MigrationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for MigrationError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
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
    let mut db = Connection::open_with_flags(path, flags)?;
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
    if previous != SCHEMA_VERSION {
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    tx.commit()?;
    db.close()
        .map_err(|(_, error)| MigrationError::Sqlite(error))
}

fn version(db: &Connection) -> Result<i32, MigrationError> {
    let version = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if !(0..=SCHEMA_VERSION).contains(&version) {
        return Err(MigrationError::UnsupportedVersion(version));
    }
    Ok(version)
}

fn columns(db: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    db.prepare("SELECT name FROM pragma_table_info(?1)")?
        .query_map([table], |row| row.get(0))?
        .collect()
}

// Table names, column names and definitions are all internal SQL literals.
// Return the original layout for migrations that depend on column presence.
fn add_missing(
    db: &Connection,
    table: &str,
    additions: &[(&str, &str)],
) -> rusqlite::Result<HashSet<String>> {
    let before = columns(db, table)?;
    for &(name, definition) in additions {
        if !before.contains(name) {
            db.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {name} {definition}"),
                [],
            )?;
        }
    }
    Ok(before)
}

fn deduplicate_earnings(db: &Connection) -> rusqlite::Result<()> {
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
    let group = if columns(db, "earnings")?.contains("source") {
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

fn migrate_workers(db: &Connection) -> Result<(), MigrationError> {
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
    }
    let old = add_missing(
        db,
        "workers",
        &[
            ("apps", "TEXT NOT NULL DEFAULT '[]'"),
            ("api_key_enc", "TEXT"),
            ("key_confirmed", "INTEGER NOT NULL DEFAULT 0"),
            ("key_issued_at", "TEXT"),
        ],
    )?;
    if !old.contains("key_issued_at") {
        db.execute(
            "UPDATE workers SET key_issued_at = datetime('now')
             WHERE api_key_enc IS NOT NULL AND api_key_enc != '' AND key_confirmed = 0",
            [],
        )?;
    }
    Ok(())
}

fn migrate_columns(db: &Connection, previous: i32) -> rusqlite::Result<()> {
    add_missing(db, "deployment_specs", &[("prior_spec_encrypted", "TEXT")])?;
    add_missing(
        db,
        "proxied_copies",
        &[
            ("removing_since", "TEXT"),
            ("rename_pending", "INTEGER NOT NULL DEFAULT 0"),
            ("acknowledged", "TEXT NOT NULL DEFAULT '[]'"),
            ("runs_alone", "INTEGER"),
        ],
    )?;
    add_missing(
        db,
        "user_preferences",
        &[("theme", "TEXT"), ("language", "TEXT")],
    )?;

    let earnings = add_missing(
        db,
        "earnings",
        &[
            ("fx_rate_usd", "REAL"),
            ("source", "TEXT NOT NULL DEFAULT 'server'"),
            ("earned", "REAL"),
            ("payout_address", "TEXT"),
            ("daily_low", "REAL"),
        ],
    )?;
    // Older volumes can still forbid a second source for the same day.
    // Both fresh and upgraded files need the index only after source exists.
    db.execute_batch(
        "DROP INDEX IF EXISTS idx_earnings_platform_date;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_earnings_platform_source_date
             ON earnings (platform, source, date);",
    )?;

    add_missing(
        db,
        "health_events",
        &[("worker_id", "INTEGER"), ("instance", "INTEGER")],
    )?;
    add_missing(
        db,
        "alerts",
        &[
            ("category", "TEXT"),
            ("push_pending", "INTEGER NOT NULL DEFAULT 0"),
            ("refused_at", "TEXT"),
            ("account_evidence", "TEXT"),
        ],
    )?;
    add_missing(
        db,
        "deployments",
        &[("spec_encrypted", "TEXT NOT NULL DEFAULT ''")],
    )?;
    // Unknown config ages must stay NULL on upgrade.
    add_missing(db, "config", &[("updated_at", "TEXT")])?;
    add_missing(
        db,
        "device_identities",
        &[("holders", "INTEGER NOT NULL DEFAULT 1")],
    )?;
    add_missing(
        db,
        "claim_state",
        &[
            ("notify_pending", "TEXT"),
            ("login_fp", "TEXT"),
            ("status_fp", "TEXT"),
        ],
    )?;
    add_missing(db, "claim_log", &[("login_fp", "TEXT")])?;
    add_missing(db, "users", &[("password_changed_at", "REAL DEFAULT 0")])?;

    // A stamped older writer could change balances without updating these
    // fields. An unstamped file or a partial column addition proves no such write.
    if (1..PAYOUT_EVIDENCE_SINCE).contains(&previous)
        && earnings.contains("payout_address")
        && earnings.contains("daily_low")
    {
        db.execute(
            "UPDATE earnings SET payout_address = NULL, daily_low = NULL
             WHERE payout_address IS NOT NULL OR daily_low IS NOT NULL",
            [],
        )?;
    }
    Ok(())
}
