use crate::Error;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};

/// Add the account column and both tables to a migrated Desktop copy.
/// Existing rows stay unassigned and existing account IDs are never rewritten.
pub fn upgrade(db: &mut Connection) -> Result<(), Error> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    upgrade_in_transaction(&tx)?;
    tx.commit()?;
    Ok(())
}

/// Apply the account upgrade inside the caller's Desktop migration.
/// The caller holds the writer lock and must roll back on error.
pub fn upgrade_in_transaction(tx: &Transaction<'_>) -> Result<(), Error> {
    let mode: String = tx.query_row("PRAGMA main.journal_mode", [], |row| row.get(0))?;
    if mode == "off" {
        return Err(Error::JournalingDisabled);
    }
    let application: i64 = tx.query_row("PRAGMA main.application_id", [], |row| row.get(0))?;
    let version: i64 = tx.query_row("PRAGMA main.user_version", [], |row| row.get(0))?;
    let desktop: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name='earnings')
            AND (SELECT count(*) FROM pragma_table_info('earnings','main')
                 WHERE (name='id' AND type='INTEGER' AND pk=1)
                    OR name IN ('platform','balance','currency','error','created_at',
                                'pool_address_hash','fx_rate_usd')) = 8",
        [],
        |row| row.get(0),
    )?;
    if application != 0 || version != 0 || !desktop {
        return Err(Error::IncompatibleSchema);
    }

    let column: Option<bool> = tx
        .query_row(
            "SELECT type='TEXT' AND [notnull]=1 AND dflt_value IS quote('') AND hidden=0
             FROM pragma_table_xinfo('earnings','main') WHERE name='account_id'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match column {
        None => tx.execute_batch(
            "ALTER TABLE main.earnings ADD COLUMN account_id TEXT NOT NULL DEFAULT '';",
        )?,
        Some(false) => return Err(Error::IncompatibleSchema),
        Some(true) => {}
    }

    // Match the pinned definitions on replay. IF NOT EXISTS alone would
    // accept a table missing its primary key or account ID uniqueness.
    for (name, body) in TABLES {
        let existing: Option<String> = tx
            .query_row(
                "SELECT sql FROM main.sqlite_schema WHERE type='table' AND name=?1",
                [name],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(sql) = existing {
            let expected = format!("CREATE TABLE {name} {body}");
            if !sql.split_whitespace().eq(expected.split_whitespace()) {
                return Err(Error::IncompatibleSchema);
            }
        } else {
            tx.execute_batch(&format!("CREATE TABLE main.{name} {body};"))?;
        }
    }
    Ok(())
}

const TABLES: [(&str, &str); 2] = [
    (
        "earnings_imports",
        "(
            target TEXT NOT NULL,
            client TEXT NOT NULL,
            through_id INTEGER NOT NULL,
            PRIMARY KEY(target, client)
        )",
    ),
    (
        "earnings_accounts",
        "(
            platform TEXT NOT NULL,
            lookup BLOB NOT NULL,
            account_id TEXT NOT NULL UNIQUE,
            PRIMARY KEY(platform, lookup)
        )",
    ),
];
