//! Additive CashPilot 4.0 guard-based SQLite schema migration.
//!
//! Accepts any 3.x database (`user_version` 0..=22, including 3.0.0/v20, v3.7.0/v21,
//! and Python main/v22) as well as 4.0 (`user_version` 23), and upgrades in one
//! `IMMEDIATE` transaction to [`SCHEMA_VERSION`] (23).
//!
//! Every step is guarded by `sqlite_master` / `pragma_table_info` / `pragma_index_info`
//! checks. The `migrations` table records what ran on each boot and gates nothing.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use crate::{
    MigrationError, SCHEMA, SCHEMA_VERSION, SqliteErrorKind, columns, deduplicate_earnings,
    migrate_columns, migrate_workers,
};

/// Environment-named rows written by 3.x "Save anyway" that nothing ever read (§1.7, §7 #3).
pub const INERT_CONFIG_KEYS: &[&str] = &[
    "CASHPILOT_API_KEY",
    "CASHPILOT_HOSTNAME_PREFIX",
    "CASHPILOT_COLLECT_INTERVAL",
    "TZ",
];

const V22_TABLES_SQL: &str = "
CREATE TABLE IF NOT EXISTS source_accounts (
    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    platform TEXT NOT NULL,
    source TEXT NOT NULL,
    account_id TEXT NOT NULL,
    retired INTEGER NOT NULL DEFAULT 0,
    UNIQUE(platform, source, account_id)
);
CREATE TABLE IF NOT EXISTS node_sources (
    platform TEXT NOT NULL,
    worker_id INTEGER NOT NULL,
    account_id TEXT NOT NULL,
    node TEXT NOT NULL,
    PRIMARY KEY (platform, worker_id, account_id, node)
);
CREATE TABLE IF NOT EXISTS account_rules (
    stream TEXT NOT NULL,
    effective TEXT NOT NULL,
    canonical TEXT NOT NULL,
    PRIMARY KEY(stream, effective)
);
CREATE TABLE IF NOT EXISTS collector_accounts (
    platform TEXT PRIMARY KEY,
    account_id TEXT NOT NULL,
    setting TEXT NOT NULL
);
";

const V22_TRIGGERS_SQL: &str = "
CREATE TRIGGER IF NOT EXISTS register_earning_account AFTER INSERT ON earnings BEGIN
    INSERT INTO source_accounts(platform,source,account_id)
    VALUES(NEW.platform,NEW.source,NEW.account_id)
    ON CONFLICT(platform,source,account_id) DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS retire_collector BEFORE DELETE ON collector_accounts BEGIN
    UPDATE source_accounts SET retired=1 WHERE platform=OLD.platform AND source='server'
        AND account_id=OLD.account_id;
END;
CREATE TRIGGER IF NOT EXISTS rotate_collector_insert AFTER INSERT ON config BEGIN
    DELETE FROM collector_accounts WHERE setting=NEW.key;
END;
CREATE TRIGGER IF NOT EXISTS rotate_collector_UPDATE AFTER UPDATE ON config BEGIN
    DELETE FROM collector_accounts WHERE setting=OLD.key AND NEW.value IS NOT OLD.value;
END;
CREATE TRIGGER IF NOT EXISTS rotate_collector_DELETE AFTER DELETE ON config BEGIN
    DELETE FROM collector_accounts WHERE setting=OLD.key ;
END;
";

const V4_MIGRATIONS_TABLE_SQL: &str = "
CREATE TABLE IF NOT EXISTS migrations (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT    NOT NULL,
    applied_at TEXT    NOT NULL DEFAULT (datetime('now'))
);
";

/// Summary of what a single `upgrade_to_v4` run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeReport {
    pub previous_version: i32,
    pub current_version: i32,
    pub applied: Vec<String>,
    pub removed_inert_keys: Vec<String>,
}

/// Fault-injection points for interrupted-upgrade testing (matrix row 18).
/// Compiled only when the `fault-injection` feature is enabled (dev-dependencies).
#[cfg(feature = "fault-injection")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeFault {
    BeforeCommit,
}

/// Create or upgrade a server database in place to the additive 4.0 schema (`user_version = 23`).
pub fn upgrade_to_v4(path: impl AsRef<Path>) -> Result<UpgradeReport, MigrationError> {
    upgrade_to_v4_inner(path.as_ref(), false)
}

/// Upgrade with an optional fault injection point (matrix row 18; `fault-injection` feature only).
#[cfg(feature = "fault-injection")]
pub fn upgrade_to_v4_with_fault(
    path: impl AsRef<Path>,
    fault: Option<UpgradeFault>,
) -> Result<UpgradeReport, MigrationError> {
    upgrade_to_v4_inner(path.as_ref(), fault == Some(UpgradeFault::BeforeCommit))
}

fn check_v4_version(db: &Connection) -> Result<i32, MigrationError> {
    let version: i32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if !(0..=SCHEMA_VERSION).contains(&version) {
        return Err(MigrationError::UnsupportedVersion(version));
    }
    Ok(version)
}

fn upgrade_to_v4_inner(
    path: &Path,
    abort_before_commit: bool,
) -> Result<UpgradeReport, MigrationError> {
    if path.as_os_str().is_empty() || path == Path::new(":memory:") {
        return Err(MigrationError::InvalidPath);
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;
    let mut db = Connection::open_with_flags(path, flags)
        .map_err(|e| MigrationError::Sqlite(SqliteErrorKind::from_error_for_path(&e, path)))?;
    db.busy_timeout(Duration::from_secs(5))?;
    check_v4_version(&db)?;

    let pages: i64 = db.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    if pages == 0 {
        db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
    }
    db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let report = upgrade_in_tx(&tx, abort_before_commit)?;
    tx.commit()?;
    db.close()
        .map_err(|(_, error)| MigrationError::Sqlite(SqliteErrorKind::from(&error)))?;
    Ok(report)
}

/// Run the additive 4.0 migration inside an already-open `IMMEDIATE` transaction.
pub(crate) fn upgrade_in_tx(
    tx: &Transaction<'_>,
    abort_before_commit: bool,
) -> Result<UpgradeReport, MigrationError> {
    let previous = check_v4_version(tx)?;
    let mut applied = Vec::new();

    let tables: HashSet<String> = tx
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;

    if tables.contains("workers_new") && !tables.contains("workers") {
        return Err(MigrationError::UnsupportedWorkers);
    }
    if tables.contains("usage_daily") {
        applied.push("drop_usage_daily".to_owned());
    }
    if tables.contains("earnings") {
        deduplicate_earnings(tx)?;
    }

    // 1. Base v21 tables (strictly additive via CREATE TABLE IF NOT EXISTS)
    tx.execute_batch(SCHEMA)?;
    if !tables.contains("image_updates") {
        let settings = if tables.is_empty() {
            r#"{"mode": "auto", "hour": 4}"#
        } else {
            r#"{"mode": "off", "hour": 4, "offer": true}"#
        };
        tx.execute(
            "INSERT OR IGNORE INTO config (key, value) VALUES ('image_updates', ?1)",
            [settings],
        )?;
        applied.push("seed_image_updates".to_owned());
    }

    // 2. v21 worker & column guards (m5: record all added columns and payout evidence reset)
    let had_client_id = tables.contains("workers") && columns(tx, "workers")?.contains("client_id");
    migrate_workers(tx)?;
    if tables.contains("workers") && !had_client_id {
        applied.push("workers.client_id".to_owned());
    }

    let had_account_id = columns(tx, "earnings")?.contains("account_id");
    let col_changes = migrate_columns(tx, previous)?;
    applied.extend(col_changes);

    // 3. v22 earning_accounts additive tables, column, 4-column index, triggers & backfill
    let had_source_accounts = tables.contains("source_accounts");
    tx.execute_batch(V22_TABLES_SQL)?;
    if !had_source_accounts {
        applied.push("v22.earning_accounts_tables".to_owned());
    }
    if !had_account_id {
        tx.execute_batch("ALTER TABLE earnings ADD COLUMN account_id TEXT NOT NULL DEFAULT '';")?;
        applied.push("earnings.account_id".to_owned());
    }
    ensure_v22_earnings_index(tx, &mut applied)?;
    tx.execute_batch(V22_TRIGGERS_SQL)?;
    let registered = tx.execute(
        "INSERT OR IGNORE INTO source_accounts(platform, source, account_id)
         SELECT DISTINCT platform, source, account_id FROM earnings",
        [],
    )?;
    if registered > 0 {
        applied.push(format!("v22.register_source_accounts({registered})"));
    }

    // 4. v23 (4.0) migrations table (records what ran, gates nothing)
    let had_migrations = tables.contains("migrations");
    tx.execute_batch(V4_MIGRATIONS_TABLE_SQL)?;
    if !had_migrations {
        applied.push("v4.migrations_table".to_owned());
    }

    // 5. Delete inert environment-named config rows (§1.7, §7 #3)
    let mut removed_inert_keys = Vec::new();
    for &key in INERT_CONFIG_KEYS {
        let deleted = tx.execute("DELETE FROM config WHERE key = ?1", [key])?;
        if deleted > 0 {
            removed_inert_keys.push(key.to_owned());
            applied.push(format!("v4.delete_inert_config({key})"));
        }
    }

    // Record every applied step; a clean no-op retry writes zero rows.
    for step in &applied {
        tx.execute("INSERT INTO migrations (name) VALUES (?1)", [step])?;
    }

    if previous != SCHEMA_VERSION {
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }

    if abort_before_commit {
        return Err(MigrationError::Interrupted);
    }

    Ok(UpgradeReport {
        previous_version: previous,
        current_version: SCHEMA_VERSION,
        applied,
        removed_inert_keys,
    })
}

fn ensure_v22_earnings_index(tx: &Connection, applied: &mut Vec<String>) -> rusqlite::Result<()> {
    let fields: Vec<String> = tx
        .prepare("PRAGMA index_info(idx_earnings_platform_source_date)")?
        .query_map([], |row| row.get(2))?
        .collect::<rusqlite::Result<_>>()?;
    let expected = ["platform", "source", "account_id", "date"];
    if fields.len() != expected.len() || fields.iter().zip(expected).any(|(a, b)| a != b) {
        tx.execute_batch(
            "DROP INDEX IF EXISTS idx_earnings_platform_date;
             DROP INDEX IF EXISTS idx_earnings_platform_source_date;
             CREATE UNIQUE INDEX idx_earnings_platform_source_date
                 ON earnings(platform, source, account_id, date);",
        )?;
        applied.push("v22.idx_earnings_platform_source_date".to_owned());
    }
    Ok(())
}
