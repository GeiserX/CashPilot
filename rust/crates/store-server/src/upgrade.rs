//! Additive CashPilot 4.0 guard-based SQLite schema migration.
//!
//! Accepts any 3.x database (`user_version` 0..=22, including 3.0.0/v20, v3.7.0/v21,
//! and Python main/v22), 4.0 (23) and 4.1 (24), and upgrades in one `IMMEDIATE` transaction to
//! [`SCHEMA_VERSION`] (24).
//!
//! Every step is guarded by `sqlite_master` / `pragma_table_info` / `pragma_index_info`
//! checks. The `migrations` table records what ran on each boot and gates nothing.

use std::collections::HashSet;
use std::io::Read;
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

/// Schema 24 (4.1): the pinned identity of each worker, and the browser desktops the owner made.
///
/// In `worker_identities`, `endpoint_id` is the confirmed pin (NULL when not pinned),
/// `approved_id` the one id the owner admits until `approved_until`, `presented_id` the last id
/// seen that nobody approved, `run_id` the worker process that holds the row, and `refused_run`
/// a second process on a copy of the same `/data`. It holds no secret. Times are UTC text, as in
/// `workers`. `desktop_instances` holds what the owner asked for; the worker reports what runs.
/// Its `pending` is JSON: a change the server has sent and the worker has not confirmed. It counts
/// for the limits per household, so two requests at the same moment cannot both pass.
const V24_TABLES: &[(&str, &str)] = &[
    (
        "worker_identities",
        "CREATE TABLE IF NOT EXISTS worker_identities (
    worker_id      INTEGER PRIMARY KEY REFERENCES workers(id) ON DELETE CASCADE,
    endpoint_id    TEXT,
    confirmed_at   TEXT,
    approved_id    TEXT,
    approved_until TEXT,
    presented_id   TEXT,
    presented_at   TEXT,
    run_id         TEXT,
    run_addr       TEXT,
    previous_run   TEXT,
    refused_run    TEXT,
    refused_addr   TEXT,
    refused_at     TEXT
);",
    ),
    (
        "desktop_instances",
        "CREATE TABLE IF NOT EXISTS desktop_instances (
    worker_id    INTEGER NOT NULL REFERENCES workers(id) ON DELETE CASCADE,
    instance_id  TEXT    NOT NULL,
    name         TEXT    NOT NULL DEFAULT '',
    desired      TEXT    NOT NULL DEFAULT 'running' CHECK (desired IN ('running', 'stopped')),
    proxy_id     INTEGER,
    extensions   TEXT    NOT NULL DEFAULT '[]',
    pending      TEXT,
    created_by   INTEGER,
    created_at   TEXT    NOT NULL DEFAULT (datetime('now')),
    updated_at   TEXT    NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (worker_id, instance_id)
);",
    ),
];

/// Summary of what a single `upgrade_to_v4` run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeReport {
    pub previous_version: i32,
    pub current_version: i32,
    pub applied: Vec<String>,
    pub removed_inert_keys: Vec<String>,
    /// The database was empty, so `applied` lists its creation and not a migration.
    pub created: bool,
}

/// The line 3.x logged at every start (app/database.py:init_db). The names in `applied`
/// include the config keys that were removed, never their values.
impl std::fmt::Display for UpgradeReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let version = self.current_version;
        if self.created || self.applied.is_empty() {
            return write!(
                f,
                "Schema at version {version}; no migration needed this boot."
            );
        }
        write!(
            f,
            "Schema now at version {version} (was {}). Migrations applied this boot: {}",
            self.previous_version,
            self.applied.join(", ")
        )
    }
}

/// Fault-injection points for interrupted-upgrade testing (matrix row 18).
/// Compiled only when the `fault-injection` feature is enabled (dev-dependencies).
#[cfg(feature = "fault-injection")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeFault {
    BeforeCommit,
}

/// Create or upgrade a server database in place to the additive 4.x schema ([`SCHEMA_VERSION`]).
pub fn upgrade_to_v4(path: impl AsRef<Path>) -> Result<UpgradeReport, MigrationError> {
    upgrade_to_v4_inner(path.as_ref(), true, false)
}

/// CR-5: Run the additive 4.0.0 schema upgrade ONLY on an existing database file (omits
/// `SQLITE_OPEN_CREATE`), used by the CLI `upgrade --database <path>` subcommand so a missing or
/// mistyped path fails instead of creating an empty database.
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

pub(crate) fn check_v4_version(db: &Connection) -> Result<i32, MigrationError> {
    let version: i32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if !(0..=SCHEMA_VERSION).contains(&version) {
        return Err(MigrationError::UnsupportedVersion(version));
    }
    Ok(version)
}

/// Validate that an existing database has a supported historical CashPilot server layout before
/// mutating journal mode, generating a key, or running any DDL.
///
/// - Empty-database creation (`allow_empty == true`) requires a genuinely empty user schema
///   (zero user tables, views, indexes, or triggers, escaping `_` in `sqlite\_%`).
/// - Non-empty databases must have typed primary-keyed `earnings` and `config` tables plus
///   independent CashPilot server markers (`deployments` and `workers`/`workers_new`), compatible
///   index ownership, and compatible pre-existing v22 constraints/triggers.
pub(crate) fn validate_cashpilot_layout(
    db: &Connection,
    allow_empty: bool,
) -> Result<(), MigrationError> {
    let user_objects: i64 = db.query_row(
        "SELECT COUNT(*) FROM main.sqlite_master WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
        [],
        |row| row.get(0),
    )?;
    if user_objects == 0 {
        if allow_empty {
            return Ok(());
        }
        return Err(MigrationError::IncompatibleSchema(
            "database is empty and does not contain CashPilot tables",
        ));
    }

    let user_tables: HashSet<String> = db
        .prepare(
            "SELECT name FROM main.sqlite_master
             WHERE type='table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;

    if !user_tables.contains("earnings")
        || !user_tables.contains("config")
        || !user_tables.contains("deployments")
        || (!user_tables.contains("workers") && !user_tables.contains("workers_new"))
    {
        return Err(MigrationError::IncompatibleSchema(
            "database does not have the CashPilot server layout",
        ));
    }

    let earnings_valid: bool = db.query_row(
        "SELECT (SELECT count(*) FROM pragma_table_info('earnings','main')
                 WHERE (name='id' AND UPPER(type)='INTEGER' AND pk=1)
                    OR (name='platform' AND UPPER(type)='TEXT' AND [notnull]=1)
                    OR (name='balance' AND UPPER(type)='REAL' AND [notnull]=1)
                    OR (name='currency' AND UPPER(type)='TEXT' AND [notnull]=1)
                    OR (name='date' AND UPPER(type)='TEXT' AND [notnull]=1)
                    OR (name='created_at' AND UPPER(type)='TEXT')) = 6",
        [],
        |row| row.get(0),
    )?;
    let config_valid: bool = db.query_row(
        "SELECT (SELECT count(*) FROM pragma_table_info('config','main')
                 WHERE (name='key' AND UPPER(type)='TEXT' AND pk=1)
                    OR (name='value' AND UPPER(type)='TEXT' AND [notnull]=1)) = 2",
        [],
        |row| row.get(0),
    )?;
    let deployments_valid: bool = db.query_row(
        "SELECT (SELECT count(*) FROM pragma_table_info('deployments','main')
                 WHERE (name='slug' AND UPPER(type)='TEXT' AND pk=1)
                    OR (name='container_id' AND UPPER(type)='TEXT')
                    OR (name='status' AND UPPER(type)='TEXT')) = 3",
        [],
        |row| row.get(0),
    )?;
    let workers_valid: bool = if user_tables.contains("workers") {
        db.query_row(
            "SELECT (SELECT count(*) FROM pragma_table_info('workers','main')
                     WHERE (name='id' AND UPPER(type)='INTEGER' AND pk=1)
                        OR (name='name' AND UPPER(type)='TEXT')
                        OR (name='url' AND UPPER(type)='TEXT')) = 3",
            [],
            |row| row.get(0),
        )?
    } else {
        true
    };
    if !earnings_valid || !config_valid || !deployments_valid || !workers_valid {
        return Err(MigrationError::IncompatibleSchema(
            "database does not have the CashPilot server layout",
        ));
    }

    // Check pre-existing v22 constraints & ownership before any journal mode change.
    check_earnings_index_ownership(db)?;
    validate_existing_account_column(db)?;
    if user_tables.contains("source_accounts") {
        validate_source_accounts_table(db)?;
    }
    validate_existing_v22_triggers(db)?;

    Ok(())
}

fn check_earnings_index_ownership(db: &Connection) -> Result<(), MigrationError> {
    let conflict: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_master WHERE type='index'
             AND name COLLATE NOCASE IN ('idx_earnings_platform_date','idx_earnings_platform_source_date')
             AND tbl_name <> 'earnings')",
        [],
        |row| row.get(0),
    )?;
    if conflict {
        return Err(MigrationError::IncompatibleSchema(
            "earnings index name belongs to another table",
        ));
    }
    Ok(())
}

fn validate_existing_account_column(db: &Connection) -> Result<(), MigrationError> {
    let valid: Option<bool> = db
        .query_row(
            "SELECT UPPER(type)='TEXT' AND [notnull]=1 AND dflt_value IS quote('') AND hidden=0
             FROM pragma_table_xinfo('earnings','main') WHERE name='account_id'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if valid == Some(false) {
        return Err(MigrationError::IncompatibleSchema(
            "earnings.account_id has incompatible type, nullability, or default",
        ));
    }
    Ok(())
}

fn validate_source_accounts_table(db: &Connection) -> Result<(), MigrationError> {
    // R3-D: Require canonical defaults on both omitted columns (`id` and `retired`) so
    // `INSERT INTO source_accounts(platform, source, account_id)` succeeds for future streams.
    let cols_ok: bool = db.query_row(
        "SELECT (SELECT count(*) FROM pragma_table_info('source_accounts','main')
                 WHERE (name='id' AND UPPER(type)='TEXT' AND pk=1
                        AND dflt_value IS NOT NULL
                        AND LOWER(REPLACE(dflt_value, ' ', '')) = 'lower(hex(randomblob(16)))')
                    OR (name IN ('platform','source','account_id') AND UPPER(type)='TEXT' AND [notnull]=1)
                    OR (name='retired' AND UPPER(type)='INTEGER' AND [notnull]=1 AND dflt_value='0')) = 5",
        [],
        |row| row.get(0),
    )?;
    let has_unique_triple: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_index_list('source_accounts','main') il
             WHERE il.[unique]=1 AND il.partial=0
               AND (SELECT count(*)=3 AND min(coll='BINARY' AND [desc]=0 AND
                         name IS CASE seqno WHEN 0 THEN 'platform'
                                           WHEN 1 THEN 'source'
                                           WHEN 2 THEN 'account_id' END)
                    FROM pragma_index_xinfo(il.name,'main')
                    WHERE [key]=1))",
        [],
        |row| row.get(0),
    )?;
    if !cols_ok || !has_unique_triple {
        return Err(MigrationError::IncompatibleSchema(
            "source_accounts is missing required columns, defaults, or UNIQUE(platform, source, account_id)",
        ));
    }
    // R3-E: Validate column-level collations on registry key columns (not just index collations)
    // so NOCASE/RTRIM/custom collations cannot diverge from BINARY account-history joins.
    for col in ["platform", "source", "account_id"] {
        let non_binary: bool = db
            .query_row(
                &format!(
                    "SELECT (c = 'A') OR (c = 'a ')
                     FROM (SELECT {col} AS c FROM source_accounts WHERE 0 UNION ALL SELECT 'a')"
                ),
                [],
                |row| row.get(0),
            )
            .map_err(|_| {
                MigrationError::IncompatibleSchema(
                    "source_accounts key column has non-BINARY collation",
                )
            })?;
        if non_binary {
            return Err(MigrationError::IncompatibleSchema(
                "source_accounts key column has non-BINARY collation",
            ));
        }
    }
    Ok(())
}

fn validate_existing_v22_triggers(db: &Connection) -> Result<(), MigrationError> {
    for &(name, expected_table, body) in V22_TRIGGERS {
        let existing: Option<(String, Option<String>)> = db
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
        }
    }
    Ok(())
}

fn has_sqlite_header_magic(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 16];
    file.read_exact(&mut magic).is_ok() && &magic == b"SQLite format 3\0"
}

/// Read-only preflight: verify `path` is an existing regular file with a supported CashPilot
/// schema version and layout before key resolution or migration (F5). If a hot rollback
/// `-journal` is present on a genuine SQLite file, recover it first via a read-write open
/// without CREATE (A7 / N5) so read-only validation does not fail with `ReadOnly`.
pub fn validate_existing_db_readonly(path: &Path) -> Result<i32, MigrationError> {
    if path.as_os_str().is_empty() || path == Path::new(":memory:") {
        return Err(MigrationError::InvalidPath);
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
            return Err(MigrationError::IncompatibleSchema(
                "database path must be a regular file, not a symlink",
            ));
        }
        Ok(_) => {}
        Err(e) => {
            return Err(MigrationError::Sqlite(crate::SqliteErrorKind {
                code: Some(rusqlite::ErrorCode::CannotOpen),
                extended: None,
                os_kind: Some(e.kind()),
            }));
        }
    }
    // Before any SQLite open: refuse a zero-byte or damaged DB with recovery sidecars so
    // opening it cannot delete committed WAL frames.
    if cashpilot_backup::check_database_recoverable(path).is_err() {
        return Err(MigrationError::IncompatibleSchema(
            "database file cannot be safely opened while recovery sidecars are present",
        ));
    }
    let journal_path = cashpilot_backup::path_with_suffix(path, "-journal");
    if std::fs::symlink_metadata(&journal_path)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file())
        && has_sqlite_header_magic(path)
    {
        let rw = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(|e| MigrationError::Sqlite(SqliteErrorKind::from_error_for_path(&e, path)))?;
        rw.busy_timeout(Duration::from_secs(5))?;
        let _: i32 = rw.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    }
    let ro = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let ver = check_v4_version(&ro)?;
    validate_cashpilot_layout(&ro, false)?;
    Ok(ver)
}

fn upgrade_to_v4_inner(
    path: &Path,
    create_if_missing: bool,
    abort_before_commit: bool,
) -> Result<UpgradeReport, MigrationError> {
    if path.as_os_str().is_empty() || path == Path::new(":memory:") {
        return Err(MigrationError::InvalidPath);
    }
    // A3: Refuse symlinked or non-regular database files before opening or mutating.
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
            return Err(MigrationError::IncompatibleSchema(
                "database path must be a regular file, not a symlink",
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(MigrationError::Sqlite(SqliteErrorKind {
                code: Some(rusqlite::ErrorCode::CannotOpen),
                extended: None,
                os_kind: Some(e.kind()),
            }));
        }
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
    let journal_mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    if journal_mode.eq_ignore_ascii_case("off") {
        return Err(MigrationError::IncompatibleSchema(
            "SQLite rollback requires journaling",
        ));
    }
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

    // 4. v23 (4.0) migrations table (records what ran, gates nothing)
    let had_migrations = tables.contains("migrations");
    tx.execute_batch(V4_MIGRATIONS_TABLE_SQL)?;
    if !had_migrations {
        applied.push("v4.migrations_table".to_owned());
    }

    // 4b. v24 (4.1) tables, after `migrate_workers`, which may rebuild the table they point at.
    for &(table, sql) in V24_TABLES {
        if !tables.contains(table) {
            tx.execute_batch(sql)?;
            applied.push(format!("v24.table.{table}"));
        } else if !has_columns_of(tx, table, sql)? {
            return Err(MigrationError::IncompatibleSchema(
                "a 4.1 table exists with other columns",
            ));
        }
    }

    // 5. Delete inert environment-named config rows (§1.7, §7 #3), matching both TEXT and BLOB
    // keys by exact bytes (R3-I).
    let mut removed_inert_keys = Vec::new();
    for &key in INERT_CONFIG_KEYS {
        let deleted = tx.execute(
            "DELETE FROM config
             WHERE (typeof(key) = 'text' AND key = ?1 COLLATE BINARY)
                OR (typeof(key) = 'blob' AND key = ?2)",
            rusqlite::params![key, key.as_bytes()],
        )?;
        if deleted > 0 {
            removed_inert_keys.push(key.to_owned());
            applied.push(format!("v4.delete_inert_config({key})"));
        }
    }

    // Record every applied step; a clean no-op retry writes zero rows.
    // R3-J: Each recorded step must insert exactly 1 row (fail if a trigger ignores the insert).
    for step in &applied {
        let inserted = tx.execute("INSERT INTO migrations (name) VALUES (?1)", [step])?;
        if inserted != 1 {
            return Err(MigrationError::IncompatibleSchema(
                "migrations insert did not record applied step",
            ));
        }
    }

    // R3-K: Verify zero inert config rows (TEXT or BLOB) survived all migration writes before
    // stamping v23 (catches BEFORE DELETE RAISE(IGNORE) triggers or late re-inserts).
    for &key in INERT_CONFIG_KEYS {
        let surviving: bool = tx.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM config
                 WHERE (typeof(key) = 'text' AND key = ?1 COLLATE BINARY)
                    OR (typeof(key) = 'blob' AND key = ?2)
             )",
            rusqlite::params![key, key.as_bytes()],
            |row| row.get(0),
        )?;
        if surviving {
            return Err(MigrationError::IncompatibleSchema(
                "inert config row survived deletion before stamping v23",
            ));
        }
    }

    // CR-12 / A22-7: Verify every earnings stream is registered AFTER the last mutating step
    // (catches both `BEFORE INSERT` trigger skips and late config-delete triggers), and reject
    // any foreign triggers on `source_accounts` that could suppress future registrations.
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
    let has_registry_trigger: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_master
                       WHERE type='trigger' AND tbl_name='source_accounts')
             OR EXISTS(SELECT 1 FROM temp.sqlite_master
                       WHERE type='trigger' AND tbl_name='source_accounts')",
        [],
        |row| row.get(0),
    )?;
    if has_registry_trigger {
        return Err(MigrationError::IncompatibleSchema(
            "unexpected trigger on source_accounts",
        ));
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
        created: tables.is_empty(),
    })
}

/// True when the existing `table` has every column that the `CREATE TABLE` in `sql` names.
fn has_columns_of(tx: &Connection, table: &str, sql: &str) -> Result<bool, MigrationError> {
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(sql)?;
    let have = columns(tx, table)?;
    Ok(columns(&expected, table)?
        .iter()
        .all(|name| have.contains(name)))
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

/// CR #14 / R1-M3 / R1-N14 / A22-5 / A22-6: Validate ownership of both earnings index names
/// case-insensitively, drop any case-variant legacy `idx_earnings_platform_date` owned by
/// `earnings`, verify canonical BINARY 4-column index via `pragma_index_xinfo`, rebuild if
/// needed, and re-verify after rebuild so column-level non-BINARY collations cannot slip through.
fn ensure_v22_earnings_index(
    tx: &Connection,
    applied: &mut Vec<String>,
) -> Result<(), MigrationError> {
    check_earnings_index_ownership(tx)?;

    let legacy_names: Vec<String> = tx
        .prepare(
            "SELECT name FROM main.sqlite_master
             WHERE type='index'
               AND tbl_name = 'earnings'
               AND name COLLATE NOCASE = 'idx_earnings_platform_date'",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for legacy_name in legacy_names {
        let quoted = format!("\"{}\"", legacy_name.replace('"', "\"\""));
        tx.execute_batch(&format!("DROP INDEX IF EXISTS main.{quoted};"))?;
        applied.push("v22.drop_idx_earnings_platform_date".to_owned());
    }

    let is_canonical = |conn: &Connection| -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_index_list('earnings','main')
                WHERE name='idx_earnings_platform_source_date' AND [unique]=1 AND partial=0
                  AND (SELECT count(*)=4 AND min(coll='BINARY' AND [desc]=0 AND
                            name IS CASE seqno WHEN 0 THEN 'platform' WHEN 1 THEN 'source'
                                              WHEN 2 THEN 'account_id' WHEN 3 THEN 'date' END)
                       FROM pragma_index_xinfo('idx_earnings_platform_source_date','main')
                       WHERE [key]=1))",
            [],
            |row| row.get(0),
        )
    };

    if !is_canonical(tx)? {
        let existing_names: Vec<String> = tx
            .prepare(
                "SELECT name FROM main.sqlite_master
                 WHERE type='index'
                   AND tbl_name = 'earnings'
                   AND name COLLATE NOCASE = 'idx_earnings_platform_source_date'",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for idx_name in existing_names {
            let quoted = format!("\"{}\"", idx_name.replace('"', "\"\""));
            tx.execute_batch(&format!("DROP INDEX IF EXISTS main.{quoted};"))?;
        }
        tx.execute_batch(
            "CREATE UNIQUE INDEX main.idx_earnings_platform_source_date
                 ON earnings(platform, source, account_id, date);",
        )?;
        if !is_canonical(tx)? {
            return Err(MigrationError::IncompatibleSchema(
                "earnings key columns do not use BINARY collation",
            ));
        }
        applied.push("v22.idx_earnings_platform_source_date".to_owned());
    }
    Ok(())
}
