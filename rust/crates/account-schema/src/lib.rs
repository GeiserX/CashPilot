//! Explicit, offline account schema upgrade for a synthetic v21 server copy.

use std::fmt;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use cashpilot_store_server::{LEGACY_3X_SCHEMA_PIN, is_supported_reader_version};

const TARGET_ACCOUNTS_VERSION: i32 = cashpilot_store_server::ACCOUNTS_SCHEMA_VERSION;

#[derive(Debug)]
pub enum Error {
    UnsupportedVersion(i32),
    IncompatibleSchema,
    JournalingDisabled,
    Sqlite(rusqlite::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => write!(f, "unsupported schema version {version}"),
            Self::IncompatibleSchema => f.write_str("incompatible earnings account schema"),
            Self::JournalingDisabled => f.write_str("SQLite rollback requires journaling"),
            Self::Sqlite(_) => f.write_str("account schema upgrade failed"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

/// Upgrade the main database in one immediate transaction. Replaying on v22
/// preserves existing stream IDs, owner rules, retirement and raw readings.
pub fn upgrade(db: &mut Connection) -> Result<(), Error> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i32 = tx.query_row("PRAGMA main.user_version", [], |row| row.get(0))?;
    if !is_supported_reader_version(version) {
        return Err(Error::UnsupportedVersion(version));
    }
    let mode: String = tx.query_row("PRAGMA main.journal_mode", [], |row| row.get(0))?;
    if mode == "off" {
        return Err(Error::JournalingDisabled);
    }

    check_server(&tx)?;
    ensure_account_column(&tx)?;
    ensure_daily_key(&tx)?;
    for &(name, body) in TABLES {
        ensure_object(&tx, "table", name, body)?;
    }
    for &(name, body) in TRIGGERS {
        ensure_object(&tx, "trigger", name, body)?;
    }

    // Only register missing triples. A collision on the random registry ID
    // must abort the upgrade, never silently leave a reading unregistered.
    tx.execute(
        "INSERT INTO main.source_accounts(platform,source,account_id)
         SELECT DISTINCT e.platform,e.source,e.account_id FROM main.earnings e
         WHERE NOT EXISTS (
             SELECT 1 FROM main.source_accounts a
             WHERE a.platform=e.platform AND a.source=e.source AND a.account_id=e.account_id
         )",
        [],
    )?;
    if version == LEGACY_3X_SCHEMA_PIN {
        tx.pragma_update(None, "user_version", TARGET_ACCOUNTS_VERSION)?;
    }
    tx.commit()?;
    Ok(())
}

fn check_server(db: &Connection) -> Result<(), Error> {
    // A version stamp alone does not identify a server file. Only the registry
    // receives inserts during the upgrade, so reject foreign triggers there.
    let valid: bool = db.query_row(
        "SELECT
           (SELECT count(*) FROM main.sqlite_schema
            WHERE type='table' AND name IN ('earnings','config'))=2
           AND (SELECT count(*) FROM pragma_table_info('earnings','main')
                WHERE (name='id' AND type='INTEGER' AND pk=1)
                   OR (name IN ('platform','source','date') AND type='TEXT' AND [notnull]=1)
                   OR name IN ('balance','currency','created_at','fx_rate_usd',
                               'earned','payout_address','daily_low'))=11
           AND (SELECT count(*) FROM pragma_table_info('config','main')
                WHERE name IN ('key','value','updated_at'))=3
           AND NOT EXISTS (SELECT 1 FROM main.sqlite_schema
                           WHERE type='trigger' AND tbl_name='source_accounts')
           AND NOT EXISTS (SELECT 1 FROM temp.sqlite_schema
                           WHERE type='trigger' AND tbl_name='source_accounts')",
        [],
        |row| row.get(0),
    )?;
    if !valid {
        return Err(Error::IncompatibleSchema);
    }
    Ok(())
}

fn ensure_account_column(db: &Connection) -> Result<(), Error> {
    let valid: Option<bool> = db
        .query_row(
            "SELECT type='TEXT' AND [notnull]=1 AND dflt_value IS quote('') AND hidden=0
             FROM pragma_table_xinfo('earnings','main') WHERE name='account_id'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match valid {
        None => db.execute_batch(
            "ALTER TABLE main.earnings ADD COLUMN account_id TEXT NOT NULL DEFAULT '';",
        )?,
        Some(false) => return Err(Error::IncompatibleSchema),
        Some(true) => {}
    }
    Ok(())
}

fn ensure_daily_key(db: &Connection) -> Result<(), Error> {
    // Never drop a same-named index belonging to another table.
    let conflict: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='index'
             AND name COLLATE NOCASE IN ('idx_earnings_platform_date','idx_earnings_platform_source_date')
             AND tbl_name<>'earnings')",
        [],
        |row| row.get(0),
    )?;
    if conflict {
        return Err(Error::IncompatibleSchema);
    }
    db.execute_batch("DROP INDEX IF EXISTS main.idx_earnings_platform_date;")?;
    let current: bool = db.query_row(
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
        db.execute_batch(
            "DROP INDEX IF EXISTS main.idx_earnings_platform_source_date;
             CREATE UNIQUE INDEX main.idx_earnings_platform_source_date
                 ON earnings(platform, source, account_id, date);",
        )?;
    }
    Ok(())
}

// SQLite stores CREATE statements without the schema qualifier or IF NOT
// EXISTS. Require the pinned definitions on replay, so a name collision cannot
// silently suppress a constraint or install a different trigger. All fragments
// are private SQL constants.
fn ensure_object(db: &Connection, kind: &str, name: &str, body: &str) -> Result<(), Error> {
    let existing: Option<String> = db
        .query_row(
            "SELECT sql FROM main.sqlite_schema WHERE type=?1 AND name=?2 COLLATE NOCASE",
            [kind, name],
            |row| row.get(0),
        )
        .optional()?;
    let kind = kind.to_ascii_uppercase();
    if let Some(sql) = existing {
        let expected = format!("CREATE {kind} {name} {body}");
        if !sql.split_whitespace().eq(expected.split_whitespace()) {
            return Err(Error::IncompatibleSchema);
        }
    } else {
        db.execute_batch(&format!("CREATE {kind} main.{name} {body};"))?;
    }
    Ok(())
}

const TABLES: &[(&str, &str)] = &[
    (
        "source_accounts",
        "(
        id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
        platform TEXT NOT NULL,
        source TEXT NOT NULL,
        account_id TEXT NOT NULL,
        retired INTEGER NOT NULL DEFAULT 0,
        UNIQUE(platform, source, account_id)
    )",
    ),
    (
        "node_sources",
        "(
        platform TEXT NOT NULL,
        worker_id INTEGER NOT NULL,
        account_id TEXT NOT NULL,
        node TEXT NOT NULL,
        PRIMARY KEY (platform, worker_id, account_id, node)
    )",
    ),
    (
        "account_rules",
        "(
        stream TEXT NOT NULL,
        effective TEXT NOT NULL,
        canonical TEXT NOT NULL,
        PRIMARY KEY(stream, effective)
    )",
    ),
    (
        "collector_accounts",
        "(
        platform TEXT PRIMARY KEY,
        account_id TEXT NOT NULL,
        setting TEXT NOT NULL
    )",
    ),
];

const TRIGGERS: &[(&str, &str)] = &[
    (
        "register_earning_account",
        "AFTER INSERT ON earnings BEGIN
        INSERT INTO source_accounts(platform,source,account_id)
        VALUES(NEW.platform,NEW.source,NEW.account_id)
        ON CONFLICT(platform,source,account_id) DO NOTHING;
    END",
    ),
    (
        "retire_collector",
        "BEFORE DELETE ON collector_accounts BEGIN
        UPDATE source_accounts SET retired=1 WHERE platform=OLD.platform AND source='server'
            AND account_id=OLD.account_id;
    END",
    ),
    (
        "rotate_collector_insert",
        "AFTER INSERT ON config BEGIN
        DELETE FROM collector_accounts WHERE setting=NEW.key;
    END",
    ),
    (
        // Python interpolates the uppercase SQL event in these two names.
        "rotate_collector_UPDATE",
        "AFTER UPDATE ON config BEGIN
        DELETE FROM collector_accounts WHERE setting=OLD.key AND NEW.value IS NOT OLD.value;
    END",
    ),
    (
        "rotate_collector_DELETE",
        "AFTER DELETE ON config BEGIN
        DELETE FROM collector_accounts WHERE setting=OLD.key ;
    END",
    ),
];
