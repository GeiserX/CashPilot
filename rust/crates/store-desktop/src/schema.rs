use crate::{Error, Result, SchemaWork};
use cashpilot_desktop_accounts as accounts;
use rusqlite::{Connection, Transaction};
use std::collections::{BTreeMap, BTreeSet};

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

// Rust-only columns, after Go's. Each names the Secure VM instance a row
// belongs to; rows Go wrote read `default`. Go names its columns in every
// statement on these tables, so a downgraded Go still reads and writes them.
const RUST_ADDITIONS: &[(&str, &str, &str)] = &[(
    "securevm_placements",
    "instance_id",
    "TEXT NOT NULL DEFAULT 'default'",
)];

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
    let mut exists =
        tx.prepare("SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)")?;
    for &(table, name, definition) in ADDITIONS.iter().chain(RUST_ADDITIONS) {
        if !exists.query_row([table, name], |row| row.get::<_, bool>(0))? {
            // All interpolated identifiers and definitions are constants above.
            tx.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN {name} {definition}"
            ))?;
        }
    }
    // After the additions: it reads the key column, which a very old table does not have.
    tx.execute_batch(include_str!("fleet.sql"))?;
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
    /// The column names of every table.
    columns: BTreeMap<String, BTreeSet<String>>,
    /// The text Go wrote for each table [`RUST_ADDITIONS`] extends, which
    /// the upgrade still has to extend.
    go_text: BTreeMap<(String, String), String>,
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
        // Match the account migrator's token comparison before enabling WAL, on the
        // raw text as the migrator reads it: a comment it would refuse is refused here,
        // before takeover changes anything. It also requires the pinned spacing around
        // punctuation.
        if matches!(name.as_str(), "earnings_accounts" | "earnings_imports") {
            let tokens = sql.split_whitespace().collect::<Vec<_>>().join(" ");
            return Ok(((row.get(0)?, name), tokens));
        }
        // A `--` comment ends at its line break, which the whitespace normalization
        // below would remove, so the comment would swallow what follows it (a `CHECK`
        // on the next line). Comments carry no meaning in the schema: drop them first.
        let sql = strip_line_comments(&sql);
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

/// `sql` without its `--` comments: each one is removed up to, not including, the line
/// break that ends it. String literals, quoted identifiers and `/* */` comments are
/// copied as they are, so `--` inside them is not a comment. An unterminated quote or
/// block comment is copied to the end, as SQLite would read it.
fn strip_line_comments(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' | '"' | '`' | '[' => {
                let close = if ch == '[' { ']' } else { ch };
                out.push(ch);
                for c in chars.by_ref() {
                    out.push(c);
                    if c == close {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                out.push(ch);
                out.push(chars.next().unwrap_or('*'));
                let mut star = false;
                for c in chars.by_ref() {
                    out.push(c);
                    if star && c == '/' {
                        break;
                    }
                    star = c == '*';
                }
            }
            '-' if chars.peek() == Some(&'-') => {
                while chars.peek().is_some_and(|c| *c != '\n') {
                    chars.next();
                }
            }
            c => out.push(c),
        }
    }
    out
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
        let objects_now = objects(&tx)?;
        let mut all_columns = BTreeMap::new();
        for (kind, name) in objects_now.keys() {
            if kind == "table" {
                let names = columns(&tx, name)?.into_keys().collect();
                all_columns.insert(name.clone(), names);
            }
        }
        let go = Connection::open_in_memory()?;
        go.execute_batch(include_str!("schema.sql"))?;
        let go_objects = objects(&go)?;
        let go_text = RUST_ADDITIONS
            .iter()
            .filter_map(|&(table, _, _)| {
                let key = ("table".to_owned(), table.to_owned());
                go_objects.get(&key).map(|sql| (key, sql.clone()))
            })
            .collect();
        Ok(Self {
            objects: objects_now,
            evolving,
            columns: all_columns,
            go_text,
        })
    }

    /// Whether `sql` is exactly the text of a [`RUST_ADDITIONS`] table before its Rust
    /// column was added. A migrated install has it until its next writable open adds
    /// the column, so it is accepted. Any other difference is still refused.
    fn awaits_rust_columns(&self, key: &(String, String), sql: &str) -> bool {
        self.go_text.get(key).is_some_and(|text| text == sql)
    }

    /// What [`Layout::upgrade`] would do to a database that `validate` accepts, apart from
    /// filling blank deployment generations: that is upkeep on every open, because a new
    /// deployment row starts blank.
    ///
    /// Every statement of the upgrade that can delete or seed rows is tied to an object
    /// it creates: duplicate devices can exist only without their unique index, and the
    /// removals are filled only when their table is new. So the names decide.
    pub(crate) fn work(&self, db: &Connection) -> Result<SchemaWork> {
        let actual = objects(db)?;
        if actual.is_empty() {
            return Ok(SchemaWork::New);
        }
        if let Some((kind, name)) = self.objects.keys().find(|key| !actual.contains_key(*key)) {
            return Ok(SchemaWork::Pending(format!("{kind} {name} is missing")));
        }
        for (table, expected) in &self.columns {
            let present = columns(db, table)?;
            if let Some(name) = expected.iter().find(|name| !present.contains_key(*name)) {
                return Ok(SchemaWork::Pending(format!(
                    "column {table}.{name} is missing"
                )));
            }
        }
        Ok(SchemaWork::Current)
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
            if original == &sql || self.awaits_rust_columns(&key, &sql) {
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

    /// CodeRabbit #1434 schema.rs:436: `--` comments go before the whitespace is
    /// normalized, so the line break that ends one cannot be lost; quoted text and
    /// block comments keep their `--`.
    #[test]
    fn r16_strip_line_comments_keeps_the_line_break_and_quoted_text() {
        assert_eq!(
            strip_line_comments("x INTEGER -- note\n CHECK (x > 0)"),
            "x INTEGER \n CHECK (x > 0)"
        );
        assert_eq!(
            strip_line_comments("x TEXT DEFAULT '--' -- it's\n UNIQUE"),
            "x TEXT DEFAULT '--' \n UNIQUE"
        );
        assert_eq!(
            strip_line_comments("x /* -- */ CHECK (1) \"a--b\" [c--d]"),
            "x /* -- */ CHECK (1) \"a--b\" [c--d]"
        );
        assert_eq!(strip_line_comments("x - 1 -- end"), "x - 1 ");
    }
}
