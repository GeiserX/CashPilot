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
    tx.execute_batch(include_str!("fleet.sql"))?;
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
    /// the column, so both checks accept it. Any other difference is still refused.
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
        self.validate_columns(db, true)
    }

    /// `validate`, where `allow_missing_guarded` decides whether a guarded column the
    /// upgrade would add may be absent. Before migration it may; on a migrated install
    /// every column was added, so a missing one means the file is not that install's. The
    /// one exception, in both cases, is [`Self::awaits_rust_columns`].
    fn validate_columns(&self, db: &Connection, allow_missing_guarded: bool) -> Result<()> {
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
                if (!guarded || !allow_missing_guarded) && !actual.contains_key(column) {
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
        // The known shapes of a migrated install: every column present, none missing but
        // a Rust column the next open adds. A missing guarded column is accepted only before migration (`validate`).
        if self.validate_columns(db, false).is_ok() {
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
            if original == &sql || self.awaits_rust_columns(&key, &sql) {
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
            if sql_keywords(&appended)
                .iter()
                .any(|token| CONSTRAINT_WORDS.contains(&token.as_str()))
            {
                return Err(Error::Unsupported(name.clone()));
            }
        }
        Ok(())
    }
}

/// The column definitions that `ALTER TABLE ... ADD COLUMN` added to `original` to
/// give `actual`. SQLite inserts `, <column-def>` where the column list ends: before
/// the comma that starts the table constraints (`PRIMARY KEY (...)`, `UNIQUE`, ...),
/// or before the final `)` when there are none. So `actual` must be `original` up to
/// that point, then `,` and the definitions, then the rest of `original` unchanged
/// (constraints and the final `)`). `None` when `actual` differs in any other way.
fn appended_columns(original: &str, actual: &str) -> Option<String> {
    let split = column_list_end(original)?;
    let (head, tail) = original.split_at(split);
    let head = head.trim_end();
    let tail = tail.trim_start();
    let rest = actual.strip_prefix(head)?.trim_start();
    let inner = rest
        .strip_prefix(',')?
        .trim_end()
        .strip_suffix(tail)?
        .trim();
    (!inner.is_empty()).then(|| inner.to_owned())
}

/// Byte offset in a `CREATE TABLE` statement where its column list ends: the top-level
/// comma before the first table constraint, else the closing `)` of the definition.
fn column_list_end(sql: &str) -> Option<usize> {
    const TABLE_CONSTRAINTS: [&str; 5] = ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"];
    let bytes = sql.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => quote = Some(b),
            b'[' => quote = Some(b']'),
            b'(' => depth += 1,
            b')' => {
                if depth == 1 {
                    return Some(i);
                }
                depth = depth.checked_sub(1)?;
            }
            b',' if depth == 1 => {
                let next = sql[i + 1..].trim_start();
                let word: String = next
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if TABLE_CONSTRAINTS.contains(&word.to_ascii_uppercase().as_str()) {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The upper-cased words of SQL text outside string literals, quoted identifiers and
/// comments, so `DEFAULT 'CHECK'`, a column named `"unique"` or `/* CHECK */` is not
/// taken for a constraint, and a quote character inside a comment does not hide the
/// real words after it. SQLite keeps comments in the column text it stores. An
/// unterminated quote or block comment keeps the rest of the text as one hidden
/// region, as SQLite reads it: the caller has already required the text to sit inside
/// a valid table.
fn sql_keywords(sql: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut chars = sql.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        if (ch == '-' || ch == '/') && chars.peek() == Some(&if ch == '-' { '-' } else { '*' }) {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            chars.next();
            if ch == '-' {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            } else {
                let mut star = false;
                for c in chars.by_ref() {
                    if star && c == '/' {
                        break;
                    }
                    star = c == '*';
                }
            }
            continue;
        }
        match ch {
            '\'' | '"' | '`' => quote = Some(ch),
            '[' => quote = Some(']'),
            c if c.is_alphanumeric() || c == '_' || c == '$' => {
                word.push(c.to_ascii_uppercase());
                continue;
            }
            _ => {}
        }
        if !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CodeRabbit #1434 schema.rs:420: SQLite keeps comments in an added column's
    /// text. A comment naming a constraint word is not a constraint, and a quote inside
    /// a comment must not hide a real constraint after it.
    #[test]
    fn r15_sql_keywords_skip_comments() {
        assert_eq!(
            sql_keywords("x INTEGER /* CHECK */ DEFAULT 0"),
            ["X", "INTEGER", "DEFAULT", "0"]
        );
        assert_eq!(
            sql_keywords("x INTEGER -- UNIQUE\n DEFAULT 0"),
            ["X", "INTEGER", "DEFAULT", "0"]
        );
        assert!(
            sql_keywords("x INTEGER /* it's */ CHECK (x > 0)").contains(&"CHECK".to_owned()),
            "a quote inside a comment must not hide the CHECK after it"
        );
        assert!(sql_keywords("x INTEGER -- it's\n UNIQUE").contains(&"UNIQUE".to_owned()));
        assert_eq!(
            sql_keywords("x TEXT DEFAULT '/* a */'"),
            ["X", "TEXT", "DEFAULT"]
        );
        assert_eq!(sql_keywords("x INTEGER/*CHECK*/"), ["X", "INTEGER"]);
        assert_eq!(
            sql_keywords("x INTEGER - 1 / 2"),
            ["X", "INTEGER", "1", "2"]
        );
    }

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
