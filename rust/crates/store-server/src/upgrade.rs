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

use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};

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

const V22_TRIGGERS: &[(&str, &str, &str)] = &[
    (
        "register_earning_account",
        "earnings",
        "AFTER INSERT ON earnings BEGIN
            INSERT INTO source_accounts(platform,source,account_id)
            VALUES(NEW.platform,NEW.source,NEW.account_id)
            ON CONFLICT(platform,source,account_id) DO NOTHING;
        END",
    ),
    (
        "retire_collector",
        "collector_accounts",
        "BEFORE DELETE ON collector_accounts BEGIN
            UPDATE source_accounts SET retired=1 WHERE platform=OLD.platform AND source='server'
                AND account_id=OLD.account_id;
        END",
    ),
    (
        "rotate_collector_insert",
        "config",
        "AFTER INSERT ON config BEGIN
            DELETE FROM collector_accounts WHERE setting=NEW.key;
        END",
    ),
    (
        "rotate_collector_UPDATE",
        "config",
        "AFTER UPDATE ON config BEGIN
            DELETE FROM collector_accounts WHERE setting=OLD.key AND NEW.value IS NOT OLD.value;
        END",
    ),
    (
        "rotate_collector_DELETE",
        "config",
        "AFTER DELETE ON config BEGIN
            DELETE FROM collector_accounts WHERE setting=OLD.key ;
        END",
    ),
];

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
    upgrade_to_v4_inner(path.as_ref(), true, false)
}

/// CR-5: Run the additive 4.0.0 schema upgrade ONLY on an existing database file (omits
/// `SQLITE_OPEN_CREATE`), used by the CLI `upgrade --database <path>` subcommand so a missing or
/// mistyped path fails instead of creating an empty v23 database.
pub fn upgrade_existing_to_v4(path: impl AsRef<Path>) -> Result<UpgradeReport, MigrationError> {
    upgrade_to_v4_inner(path.as_ref(), false, false)
}

/// Upgrade with an optional fault injection point (matrix row 18; `fault-injection` feature only).
#[cfg(feature = "fault-injection")]
pub fn upgrade_to_v4_with_fault(
    path: impl AsRef<Path>,
    fault: Option<UpgradeFault>,
) -> Result<UpgradeReport, MigrationError> {
    upgrade_to_v4_inner(
        path.as_ref(),
        true,
        fault == Some(UpgradeFault::BeforeCommit),
    )
}

fn check_v4_version(db: &Connection) -> Result<i32, MigrationError> {
    let version: i32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if !(0..=SCHEMA_VERSION).contains(&version) {
        return Err(MigrationError::UnsupportedVersion(version));
    }
    Ok(version)
}

/// Validate that an existing database has the CashPilot server layout before mutating
/// journal mode or running any DDL. Empty databases are permitted only when `allow_empty`
/// is true (`upgrade_to_v4`); `upgrade_existing_to_v4` rejects empty or unrelated databases.
fn validate_cashpilot_layout(db: &Connection, allow_empty: bool) -> Result<(), MigrationError> {
    let user_tables: HashSet<String> = db
        .prepare(
            "SELECT name FROM main.sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if user_tables.is_empty() {
        if allow_empty {
            return Ok(());
        }
        return Err(MigrationError::IncompatibleSchema(
            "database is empty and does not contain CashPilot tables",
        ));
    }
    if !user_tables.contains("earnings") || !user_tables.contains("config") {
        return Err(MigrationError::IncompatibleSchema(
            "database does not have the CashPilot server layout",
        ));
    }
    let earnings_cols = columns(db, "earnings")?;
    let has_earnings_core = ["id", "platform", "date", "balance"]
        .iter()
        .all(|col| earnings_cols.contains(*col));
    let config_cols = columns(db, "config")?;
    let has_config_core = ["key", "value"]
        .iter()
        .all(|col| config_cols.contains(*col));
    if !has_earnings_core || !has_config_core {
        return Err(MigrationError::IncompatibleSchema(
            "database does not have the CashPilot server layout",
        ));
    }
    Ok(())
}

fn upgrade_to_v4_inner(
    path: &Path,
    create_if_missing: bool,
    abort_before_commit: bool,
) -> Result<UpgradeReport, MigrationError> {
    if path.as_os_str().is_empty() || path == Path::new(":memory:") {
        return Err(MigrationError::InvalidPath);
    }
    let flags = if create_if_missing {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let mut db = Connection::open_with_flags(path, flags)
        .map_err(|e| MigrationError::Sqlite(SqliteErrorKind::from_error_for_path(&e, path)))?;
    db.busy_timeout(Duration::from_secs(5))?;
    check_v4_version(&db)?;
    validate_cashpilot_layout(&db, create_if_missing)?;

    let pages: i64 = db.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    if pages == 0 {
        db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
    }
    db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let report = upgrade_in_tx(&tx, create_if_missing, abort_before_commit)?;
    tx.commit()?;
    db.close()
        .map_err(|(_, error)| MigrationError::Sqlite(SqliteErrorKind::from(&error)))?;
    Ok(report)
}

/// Run the additive 4.0 migration inside an already-open `IMMEDIATE` transaction.
pub(crate) fn upgrade_in_tx(
    tx: &Transaction<'_>,
    allow_empty: bool,
    abort_before_commit: bool,
) -> Result<UpgradeReport, MigrationError> {
    let previous = check_v4_version(tx)?;
    validate_cashpilot_layout(tx, allow_empty)?;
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
    // CR-11: Run legacy deduplicate_earnings ONLY for pre-account layouts (no `account_id` column).
    // For account-aware databases (v22+), count duplicate readings up front and return a dedicated
    // actionable error naming the count and fix, preserving all rows on rollback.
    let had_account_id =
        tables.contains("earnings") && columns(tx, "earnings")?.contains("account_id");
    if tables.contains("earnings") {
        if had_account_id {
            let duplicate_rows: i64 = tx.query_row(
                "SELECT COALESCE(SUM(cnt - 1), 0) FROM (
                     SELECT COUNT(*) AS cnt FROM earnings
                     GROUP BY platform, source, account_id, date
                     HAVING COUNT(*) > 1
                 )",
                [],
                |r| r.get(0),
            )?;
            if duplicate_rows > 0 {
                return Err(MigrationError::DuplicateEarningsReadings(duplicate_rows));
            }
        } else {
            deduplicate_earnings(tx)?;
        }
    }

    // 1. Base v21 tables and v22 earning_accounts tables (strictly additive via CREATE TABLE IF NOT EXISTS)
    // Create v22 tables before any `config` write so existing `rotate_collector_*` triggers never
    // reference a missing `collector_accounts` table during partial-schema repair.
    tx.execute_batch(SCHEMA)?;
    tx.execute_batch(V22_TABLES_SQL)?;
    if !tables.contains("image_updates") {
        let settings = if tables.is_empty() {
            r#"{"mode": "auto", "hour": 4}"#
        } else {
            r#"{"mode": "off", "hour": 4, "offer": true}"#
        };
        // CR #12: record `seed_image_updates` only if the insert actually wrote a row.
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO config (key, value) VALUES ('image_updates', ?1)",
            [settings],
        )?;
        if inserted > 0 {
            applied.push("seed_image_updates".to_owned());
        }
    }

    // 2. v21 worker & column guards (m5, CR #13: record all added worker columns and column changes)
    let worker_changes = migrate_workers(tx)?;
    applied.extend(worker_changes);

    let col_changes = migrate_columns(tx, previous)?;
    applied.extend(col_changes);

    // 3. v22 earning_accounts repair recording, column, 4-column index, triggers & backfill
    // CR #13: record each repaired table/trigger individually even when sibling objects exist.
    for tbl in [
        "source_accounts",
        "node_sources",
        "account_rules",
        "collector_accounts",
    ] {
        if !tables.contains(tbl) {
            applied.push(format!("v22.table.{tbl}"));
        }
    }
    if !had_account_id {
        tx.execute_batch("ALTER TABLE earnings ADD COLUMN account_id TEXT NOT NULL DEFAULT '';")?;
        applied.push("earnings.account_id".to_owned());
    }
    ensure_v22_earnings_index(tx, &mut applied)?;
    ensure_v22_triggers(tx, &mut applied)?;
    // CR #19: plain INSERT with anti-join (matching account-schema) so any PK/constraint failure
    // aborts and rolls back the upgrade instead of silently skipping registration.
    let registered = tx.execute(
        "INSERT INTO source_accounts(platform, source, account_id)
         SELECT DISTINCT e.platform, e.source, e.account_id FROM earnings e
         WHERE NOT EXISTS (
             SELECT 1 FROM source_accounts a
             WHERE a.platform = e.platform
               AND a.source = e.source
               AND a.account_id = e.account_id
         )",
        [],
    )?;
    if registered > 0 {
        applied.push(format!("v22.register_source_accounts({registered})"));
    }
    // CR-12: Verify every earnings stream is now registered before stamping v23 (catches silent
    // `BEFORE INSERT` trigger skips while preserving valid zero-insert retries).
    let unregistered: i64 = tx.query_row(
        "SELECT COUNT(*) FROM (
             SELECT DISTINCT e.platform, e.source, e.account_id FROM earnings e
             WHERE NOT EXISTS (
                 SELECT 1 FROM source_accounts a
                 WHERE a.platform = e.platform
                   AND a.source = e.source
                   AND a.account_id = e.account_id
             )
         )",
        [],
        |r| r.get(0),
    )?;
    if unregistered > 0 {
        return Err(MigrationError::IncompleteAccountRegistration(unregistered));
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

/// Validate the target table and canonical definition of each v22 account/collector trigger
/// before stamping v23. Creates missing triggers and rejects same-named triggers whose target
/// table or SQL body does not match the canonical definition.
fn ensure_v22_triggers(tx: &Connection, applied: &mut Vec<String>) -> Result<(), MigrationError> {
    for &(name, expected_table, body) in V22_TRIGGERS {
        let existing: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT tbl_name, sql FROM main.sqlite_master
                 WHERE type='trigger' AND name=?1 COLLATE NOCASE",
                [name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((tbl_name, sql_opt)) = existing {
            let expected_sql = format!("CREATE TRIGGER {name} {body}");
            let sql_matches = sql_opt
                .as_deref()
                .is_some_and(|sql| sql.split_whitespace().eq(expected_sql.split_whitespace()));
            if !tbl_name.eq_ignore_ascii_case(expected_table) || !sql_matches {
                return Err(MigrationError::IncompatibleSchema(
                    "existing account trigger has unexpected target or definition",
                ));
            }
        } else {
            tx.execute_batch(&format!("CREATE TRIGGER main.{name} {body};"))?;
            applied.push(format!("v22.trigger.{name}"));
        }
    }
    Ok(())
}

/// CR #14 / R1-M3 / R1-N14: Validate index ownership, uniqueness, non-partiality, key column
/// order, BINARY collation, and ascending direction via `pragma_index_xinfo`. Reject a name
/// collision on another table; repair noncanonical `earnings` indexes inside the transaction.
fn ensure_v22_earnings_index(
    tx: &Connection,
    applied: &mut Vec<String>,
) -> Result<(), MigrationError> {
    let foreign_index: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_master WHERE type='index'
             AND name COLLATE NOCASE = 'idx_earnings_platform_source_date'
             AND tbl_name <> 'earnings')",
        [],
        |row| row.get(0),
    )?;
    if foreign_index {
        return Err(MigrationError::IncompatibleSchema(
            "idx_earnings_platform_source_date belongs to another table",
        ));
    }

    let mut has_legacy_index_on_earnings = false;
    {
        let mut stmt = tx.prepare("PRAGMA index_list(earnings)")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            if name == "idx_earnings_platform_date" {
                has_legacy_index_on_earnings = true;
            }
        }
    }
    // CR-14: Drop legacy `idx_earnings_platform_date` whenever it belongs to `earnings`,
    // independently of whether the 4-column replacement index is already valid.
    if has_legacy_index_on_earnings {
        tx.execute_batch("DROP INDEX IF EXISTS main.idx_earnings_platform_date;")?;
        applied.push("v22.drop_idx_earnings_platform_date".to_owned());
    }

    let current: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_index_list('earnings','main')
            WHERE name='idx_earnings_platform_source_date' AND [unique]=1 AND partial=0
              AND (SELECT count(*)=4 AND min(coll='BINARY' AND [desc]=0 AND
                        name IS CASE seqno WHEN 0 THEN 'platform' WHEN 1 THEN 'source'
                                          WHEN 2 THEN 'account_id' WHEN 3 THEN 'date' END)
                   FROM pragma_index_xinfo('idx_earnings_platform_source_date','main')
                   WHERE [key]=1))",
        [],
        |row| row.get(0),
    )?;
    if !current {
        tx.execute_batch(
            "DROP INDEX IF EXISTS main.idx_earnings_platform_source_date;
             CREATE UNIQUE INDEX main.idx_earnings_platform_source_date
                 ON earnings(platform, source, account_id, date);",
        )?;
        applied.push("v22.idx_earnings_platform_source_date".to_owned());
    }
    Ok(())
}
