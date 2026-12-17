use crate::{Error, Result};
use cashpilot_desktop_accounts as accounts;
use rusqlite::{Connection, Transaction};
use std::collections::BTreeMap;

pub(crate) const SEED_REMOVALS: &str = include_str!("seed.sql");

// The order matters on older files. SQLite appends missing columns, even
// when their positions in the fresh CREATE TABLE differ.
const EMPTY: &str = "TEXT NOT NULL DEFAULT ''";
const ZERO: &str = "INTEGER NOT NULL DEFAULT 0";
const ADDITIONS: &[(&str, &str, &str)] = &[
    ("fleet_devices", "api_key_hash", EMPTY),
    ("fleet_devices", "key_confirmed", ZERO),
    ("deployments", "custom_image", EMPTY),
    ("deployments", "instances", "INTEGER NOT NULL DEFAULT 1"),
    ("earnings", "error_kind", EMPTY),
    ("earnings", "pool_address_hash", EMPTY),
    ("earnings", "fx_rate_usd", "REAL"),
    ("fleet_devices", "egress_ip", EMPTY),
    ("deployments", "wallet_address", EMPTY),
    ("fleet_devices", "api_key_enc", EMPTY),
    ("fleet_devices", "report", EMPTY),
    ("deployments", "generation", EMPTY),
    ("proxied_copies", "acknowledged", EMPTY),
    ("proxied_copies", "stopped_by_owner", ZERO),
    ("proxied_copies", "tripped", ZERO),
    ("securevm_sweeps", "done", ZERO),
    ("securevm_sweeps", "owed", "TEXT NOT NULL DEFAULT '[]'"),
];

// Go Desktop 2.4.0 (CashPilot-Desktop@25918aaf) always creates `obligation_anchors`
// and adds `securevm_sweeps.late` on top of the accounts schema. Keep them in
// `Layout::Accounts` so the pinned v2.3.0 baseline inventory stays unchanged.
const OBLIGATION_ANCHORS_DDL: &str = "
CREATE TABLE IF NOT EXISTS obligation_anchors (
    slug TEXT NOT NULL,
    rule TEXT NOT NULL,
    account_id TEXT NOT NULL,
    anchor_at TEXT,
    anchor_censored INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (slug, rule, account_id)
);
";

const ACCOUNTS_240_ADDITIONS: &[(&str, &str, &str)] =
    &[("securevm_sweeps", "late", "TEXT NOT NULL DEFAULT '[]'")];

#[derive(Clone, Copy)]
pub(crate) enum Layout {
    Baseline,
    Accounts,
}

impl Layout {
    pub(crate) fn upgrade(self, tx: &Transaction<'_>, seed: &str) -> Result<()> {
        upgrade_baseline(tx, seed)?;
        if let Self::Accounts = self {
            accounts::upgrade_in_transaction(tx).map_err(|err| match err {
                // Keep SQLite busy errors eligible for the store's transaction retry.
                accounts::Error::Sqlite(err) => Error::Sqlite(err),
                other => Error::Unsupported(other.to_string()),
            })?;
            upgrade_accounts_bridge_240(tx)?;
        }
        Ok(())
    }
}

fn upgrade_accounts_bridge_240(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(OBLIGATION_ANCHORS_DDL)?;
    let mut exists =
        tx.prepare("SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)")?;
    for &(table, name, definition) in ACCOUNTS_240_ADDITIONS {
        if !exists.query_row([table, name], |row| row.get::<_, bool>(0))? {
            // All interpolated identifiers and definitions are constants above.
            tx.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN {name} {definition}"
            ))?;
        }
    }
    Ok(())
}

fn upgrade_baseline(tx: &Transaction<'_>, seed: &str) -> rusqlite::Result<()> {
    let had_removals: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='removed_services')",
        [],
        |row| row.get(0),
    )?;
    tx.execute_batch(include_str!("schema.sql"))?;
    tx.execute_batch(include_str!("fleet.sql"))?;
    let mut exists =
        tx.prepare("SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)")?;
    for &(table, name, definition) in ADDITIONS {
        if !exists.query_row([table, name], |row| row.get::<_, bool>(0))? {
            // All interpolated identifiers and definitions are constants above.
            tx.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN {name} {definition}"
            ))?;
        }
    }
    tx.execute(
        "UPDATE deployments SET generation = lower(hex(randomblob(8))) WHERE generation = ''",
        [],
    )?;
    if !had_removals {
        tx.execute_batch(seed)?;
    }
    Ok(())
}

// The pinned Desktop schema has no version stamp. Recognize only its tables
// and indexes, allowing missing objects and the guarded column additions.
// Build the reference in memory so SQLite interprets defaults and keys.
pub(crate) struct Reference {
    objects: BTreeMap<(String, String), String>,
    evolving: BTreeMap<String, BTreeMap<String, Column>>,
}

#[derive(PartialEq)]
struct Column {
    declared_type: String,
    required: bool,
    default: Option<String>,
    primary_key: i64,
    hidden: i64,
}

fn columns(db: &Connection, table: &str) -> rusqlite::Result<BTreeMap<String, Column>> {
    db.prepare(
        r#"SELECT name, type, "notnull", dflt_value, pk, hidden FROM pragma_table_xinfo(?1)"#,
    )?
    .query_map([table], |row| {
        Ok((
            row.get(0)?,
            Column {
                declared_type: row.get(1)?,
                required: row.get(2)?,
                default: row.get(3)?,
                primary_key: row.get(4)?,
                hidden: row.get(5)?,
            },
        ))
    })?
    .collect()
}

fn objects(db: &Connection) -> rusqlite::Result<BTreeMap<(String, String), String>> {
    db.prepare(
        "SELECT type, name, sql FROM sqlite_schema
         WHERE name NOT GLOB 'sqlite_*' ORDER BY type, name",
    )?
    .query_map([], |row| {
        let name: String = row.get(1)?;
        let sql: String = row.get(2)?;
        // Match the account migrator's token comparison before enabling WAL.
        // It also requires the pinned spacing around punctuation.
        if matches!(name.as_str(), "earnings_accounts" | "earnings_imports") {
            let tokens = sql.split_whitespace().collect::<Vec<_>>().join(" ");
            return Ok(((row.get(0)?, name), tokens));
        }
        // Normalize indentation without merging adjacent identifiers or
        // changing the contents of quoted defaults.
        let mut compact = String::new();
        let mut literal = false;
        let mut space = false;
        for ch in sql.chars() {
            if !literal && ch.is_ascii_whitespace() {
                space = true;
                continue;
            }
            if space && !matches!(ch, ')' | ',' | '(') && !compact.ends_with(['(', ',']) {
                compact.push(' ');
            }
            space = false;
            if ch == '\'' {
                literal = !literal;
            }
            compact.push(ch);
        }
        Ok(((row.get(0)?, name), compact))
    })?
    .collect()
}

impl Reference {
    pub(crate) fn new(layout: Layout) -> Result<Self> {
        let mut db = Connection::open_in_memory()?;
        let tx = db.transaction()?;
        layout.upgrade(&tx, SEED_REMOVALS)?;
        let mut evolving = BTreeMap::new();
        for &(table, _, _) in ADDITIONS {
            if !evolving.contains_key(table) {
                evolving.insert(table.to_owned(), columns(&tx, table)?);
            }
        }
        Ok(Self {
            objects: objects(&tx)?,
            evolving,
        })
    }

    pub(crate) fn validate(&self, db: &Connection) -> Result<()> {
        for pragma in ["application_id", "user_version"] {
            let value: i64 = db.pragma_query_value(None, pragma, |row| row.get(0))?;
            if value != 0 {
                return Err(Error::Unsupported(format!("{pragma}={value}")));
            }
        }

        for (key, sql) in objects(db)? {
            let name = &key.1;
            let Some(original) = self.objects.get(&key) else {
                return Err(Error::Unsupported(name.clone()));
            };
            if original == &sql {
                continue;
            }
            let Some(expected) = self.evolving.get(name) else {
                return Err(Error::Unsupported(name.clone()));
            };
            // Reject views, virtual tables and constraints that could alter a
            // write without changing the columns returned by table_xinfo.
            let upper = sql.to_ascii_uppercase();
            // SQLite permits whitespace or comments between CHECK and '('.
            // Match the keyword without confusing it with e.g. checked_at.
            let has_check = upper
                .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                .any(|token| token == "CHECK");
            if !upper.starts_with("CREATE TABLE ")
                || has_check
                || [
                    "COLLATE",
                    "REFERENCES",
                    "UNIQUE",
                    "WITHOUT ROWID",
                    ") STRICT",
                    "ON CONFLICT",
                ]
                .iter()
                .any(|word| upper.contains(*word))
                || upper.contains("AUTOINCREMENT") != original.contains("AUTOINCREMENT")
            {
                return Err(Error::Unsupported(name.clone()));
            }
            let actual = columns(db, name)?;
            for (column, info) in &actual {
                if expected.get(column) != Some(info) {
                    return Err(Error::Unsupported(format!("{name}.{column}")));
                }
            }
            for column in expected.keys() {
                // Only the opt-in reference contains these guarded additions.
                let guarded = (name == "earnings" && column == "account_id")
                    || ACCOUNTS_240_ADDITIONS
                        .iter()
                        .any(|&(table, col, _)| table == name && col == column)
                    || ADDITIONS
                        .iter()
                        .any(|&(table, col, _)| table == name && col == column);
                if !guarded && !actual.contains_key(column) {
                    return Err(Error::Unsupported(format!("missing {name}.{column}")));
                }
            }
        }
        Ok(())
    }

    /// Like `validate`, but also accepts columns appended to a known Desktop table with
    /// `ALTER TABLE ... ADD COLUMN`, as a later 3.x release may add on a migrated
    /// install. SQLite keeps the table's `CREATE TABLE` text and inserts
    /// `, <column-def>` before its closing parenthesis, so a table is accepted only when
    /// its text is the reference text with plain column definitions appended: no change
    /// to an existing column, type, constraint, `CHECK`, `REFERENCES`, `STRICT` or other
    /// table option, and no constraint (`CHECK`, `REFERENCES`, `UNIQUE`, `PRIMARY KEY`,
    /// `COLLATE`, generated `AS`, ...) on an appended column. Every reference table must
    /// exist (checked first, so an empty schema is refused too), and non-zero `application_id`/`user_version`, unknown tables,
    /// indexes, triggers and views are refused as in `validate`.
    pub(crate) fn validate_allowing_additive_columns(&self, db: &Connection) -> Result<()> {
        // A migrated install created every Desktop table; a missing one means the
        // database is not that install's, even where `validate` (which also accepts a
        // fresh, still empty file) would pass.
        let actual = objects(db)?;
        for key in self.objects.keys() {
            if key.0 == "table" && !actual.contains_key(key) {
                return Err(Error::Unsupported(format!("missing {}", key.1)));
            }
        }
        if self.validate(db).is_ok() {
            return Ok(());
        }
        for pragma in ["application_id", "user_version"] {
            let value: i64 = db.pragma_query_value(None, pragma, |row| row.get(0))?;
            if value != 0 {
                return Err(Error::Unsupported(format!("{pragma}={value}")));
            }
        }
        for (key, sql) in actual {
            let (kind, name) = (&key.0, &key.1);
            let Some(original) = self.objects.get(&key) else {
                return Err(Error::Unsupported(name.clone()));
            };
            if original == &sql {
                continue;
            }
            if kind != "table" {
                return Err(Error::Unsupported(name.clone()));
            }
            let Some(appended) = appended_columns(original, &sql) else {
                return Err(Error::Unsupported(name.clone()));
            };
            const CONSTRAINT_WORDS: [&str; 12] = [
                "CHECK",
                "REFERENCES",
                "UNIQUE",
                "PRIMARY",
                "COLLATE",
                "GENERATED",
                "AS",
                "CONSTRAINT",
                "FOREIGN",
                "AUTOINCREMENT",
                "CONFLICT",
                "STRICT",
            ];
            let upper = appended.to_ascii_uppercase();
            if upper
                .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                .any(|token| CONSTRAINT_WORDS.contains(&token))
            {
                return Err(Error::Unsupported(name.clone()));
            }
        }
        Ok(())
    }
}

/// The column definitions that `ALTER TABLE ... ADD COLUMN` appended to `original` to
/// give `actual`: `actual` must be `original` up to (not including) its final `)`, then
/// `,`, the definitions, and `)`. `None` when `actual` differs in any other way, or when
/// `original` ends in a table option rather than `)`.
fn appended_columns<'a>(original: &str, actual: &'a str) -> Option<&'a str> {
    let body = original.trim_end().strip_suffix(')')?.trim_end();
    let rest = actual.strip_prefix(body)?.trim_start();
    let inner = rest.strip_prefix(',')?.trim_end().strip_suffix(')')?;
    (!inner.trim().is_empty()).then_some(inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn additions_match_the_pinned_go_inventory_in_order() {
        let inventory = include_str!("../../../compat/storage/desktop.txt");
        let expected: Vec<_> = inventory
            .lines()
            .filter(|line| line.starts_with("ALTER "))
            .collect();
        let actual: Vec<_> = ADDITIONS
            .iter()
            .map(|(table, name, definition)| {
                format!("ALTER TABLE {table} ADD COLUMN {name} {definition}")
            })
            .collect();
        assert_eq!(actual, expected);
    }
}
