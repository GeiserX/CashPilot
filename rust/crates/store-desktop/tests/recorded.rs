//! Offline replay of the 4.0.7 Desktop drivers. The hosted job builds the
//! executables separately so these tests also exercise their real CLI boundary.
#![cfg(target_os = "linux")]

use cashpilot_store_desktop::DATABASE_NAME;
use flate2::read::GzDecoder;
use rusqlite::{Connection, OpenFlags, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Seek, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
};

static CASES: LazyLock<Value> = LazyLock::new(|| {
    let bytes = include_bytes!("../../../compat/desktop/recordings.json.gz");
    serde_json::from_reader(GzDecoder::new(&bytes[..])).unwrap()
});

fn run(work: &Path, binary: &str, args: &[&str], input: &[u8]) -> Vec<u8> {
    let bin =
        PathBuf::from(std::env::var_os("CASHPILOT_REPLAY_BIN").expect("set CASHPILOT_REPLAY_BIN"));
    let mut stdin = tempfile::tempfile().unwrap();
    stdin.write_all(input).unwrap();
    stdin.rewind().unwrap();
    let output = Command::new(bin.join(binary))
        .args(args)
        .env_clear()
        .env("HOME", work)
        .env("TMPDIR", work)
        .env("TZ", "UTC")
        .current_dir(work)
        .stdin(stdin)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{binary} failed with {}",
        output.status
    );
    output.stdout
}

fn replay(work: &Path, suite: &str, args: &Value, input: &Value) -> Value {
    let argv = array(args)
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect::<Vec<_>>();
    let data = if input.is_null() {
        vec![]
    } else {
        serde_json::to_vec(input).unwrap()
    };
    let output = run(
        work,
        &format!("cashpilot-desktop-{suite}-replay"),
        &argv,
        &data,
    );
    if output.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&output).unwrap()
    }
}

fn array(v: &Value) -> &[Value] {
    v.as_array().unwrap()
}

// The two encoders may spell a whole balance as 7 or 7.0. They must agree
// exactly on the value, the fields present, array order and nulls.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(l, r)| same(l, r))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, l)| y.get(k).is_some_and(|r| same(l, r)))
        }
        (Value::Number(x), Value::Number(y)) if x.is_f64() || y.is_f64() => {
            x.as_f64() == y.as_f64()
        }
        _ => a == b,
    }
}

fn load(path: &Path, name: &str) {
    assert!(!path.exists());
    let db = Connection::open(path).unwrap();
    // iterdump omits the file's journaling mode. Both Go releases enable WAL.
    let mode: String = db
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    db.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
    db.execute_batch(CASES[name].as_str().unwrap()).unwrap();
    db.close().unwrap();
}

fn open(path: &Path) -> Connection {
    // As in the 4.0.7 reader, check for a clean close *before* opening an
    // immutable snapshot. Even a read-only WAL connection can create sidecars.
    for suffix in ["-wal", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        assert!(
            !Path::new(&name).try_exists().unwrap(),
            "unexpected journal after close"
        );
    }
    let path = path
        .to_str()
        .unwrap()
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    Connection::open_with_flags(
        format!("file:{path}?mode=ro&immutable=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .unwrap()
}

fn rows(db: &Connection, query: &str) -> Vec<Vec<Sql>> {
    let mut stmt = db.prepare(query).unwrap();
    let n = stmt.column_count();
    stmt.query_map([], |row| (0..n).map(|i| row.get(i)).collect())
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[derive(PartialEq)]
struct Snapshot {
    schema: Vec<Vec<Sql>>,
    tables: BTreeMap<String, Vec<BTreeMap<String, Sql>>>,
    copy_columns: Vec<Vec<Sql>>,
}

fn snapshot(path: &Path) -> Snapshot {
    let db = open(path);
    assert_eq!(
        rows(&db, "PRAGMA integrity_check"),
        [vec![Sql::Text("ok".into())]]
    );
    assert!(rows(&db, "PRAGMA foreign_key_check").is_empty());
    for name in ["application_id", "user_version"] {
        assert_eq!(
            rows(&db, &format!("PRAGMA {name}")),
            [vec![Sql::Integer(0)]]
        );
    }
    let schema = rows(
        &db,
        "SELECT type,name,sql FROM sqlite_schema ORDER BY type,name",
    );
    let mut tables = BTreeMap::new();
    for item in &schema {
        let [Sql::Text(kind), Sql::Text(table), _] = item.as_slice() else {
            panic!("invalid schema")
        };
        if kind != "table" {
            continue;
        }
        assert!(table.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
        let sql = format!("SELECT rowid AS _rowid, * FROM \"{table}\" ORDER BY rowid");
        let statement = db.prepare(&sql).unwrap();
        let names = statement.column_names();
        let data = rows(&db, &sql)
            .into_iter()
            .map(|values| names.iter().map(|s| s.to_string()).zip(values).collect())
            .collect();
        tables.insert(table.clone(), data);
    }
    Snapshot {
        schema,
        tables,
        copy_columns: rows(&db, "SELECT name FROM pragma_table_xinfo('proxied_copies')"),
    }
}

fn preserved(before: &Snapshot, after: &Snapshot) -> bool {
    before
        .schema
        .iter()
        .filter(|row| row[0] == Sql::Text("index".into()))
        .all(|row| after.schema.contains(row))
        && before.tables.iter().all(|(name, old)| {
            after.tables.get(name).is_some_and(|new| {
                old.len() == new.len()
                    && old
                        .iter()
                        .zip(new)
                        .all(|(a, b)| a.iter().all(|(key, value)| b.get(key) == Some(value)))
            })
        })
}

#[test]
#[ignore = "requires the hosted compatibility executables"]
fn upgrade_and_restore() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    let backup = dir.path().join("backup.db");
    load(&path, "desktop230");
    let before = snapshot(&path);
    let old = &before.tables;
    assert_eq!(old["earnings"].len(), 2);
    assert_eq!(old["runtime_events"].len(), 4);
    assert!(!old["deployments"][0].contains_key("generation"));
    assert!(!old["earnings"][0].contains_key("fx_rate_usd"));
    assert!(!old.contains_key("removed_services"));
    let marker = &old["credentials"][0]["value"];
    assert!(match marker {
        Sql::Text(s) => !s.is_empty() && !s.contains("fixture-only"),
        Sql::Blob(b) => !b.is_empty() && !b.windows(12).any(|s| s == b"fixture-only"),
        _ => false,
    });
    let original = fs::read(&path).unwrap();
    fs::copy(&path, &backup).unwrap();
    let mut first = None;
    for _ in 0..2 {
        let output = run(
            dir.path(),
            "examples/compat_upgrade",
            &[],
            &fs::read(&path).unwrap(),
        );
        fs::write(&path, output).unwrap();
        let after = snapshot(&path);
        assert!(preserved(&before, &after));
        let data = &after.tables;
        let Sql::Text(id) = &data["deployments"][0]["generation"] else {
            panic!("expected generation")
        };
        assert!(id.len() == 16 && id.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f')));
        assert!(
            data["earnings"]
                .iter()
                .all(|r| r["fx_rate_usd"] == Sql::Null)
        );
        let removed = &data["removed_services"];
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0]["slug"], Sql::Text("gone".into()));
        assert_eq!(
            removed[0]["removed_at"],
            old["runtime_events"][0]["created_at"]
        );
        for table in [
            "earnings_currency_cutoffs",
            "securevm_sweeps",
            "securevm_placements",
        ] {
            assert!(data[table].is_empty());
        }
        for col in ["tripped", "stopped_by_owner"] {
            assert!(after.copy_columns.contains(&vec![Sql::Text(col.into())]));
        }
        if let Some(prior) = first {
            assert!(prior == after);
        }
        first = Some(after);
    }
    assert!(fs::read(&backup).unwrap() == original);
    fs::copy(&backup, &path).unwrap();
    assert!(fs::read(&path).unwrap() == original && snapshot(&path) == before);
}

#[test]
fn rejects_a_leftover_wal_before_reading_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    load(&path, "desktop230");
    let _ = snapshot(&path);
    fs::write(dir.path().join(format!("{DATABASE_NAME}-wal")), []).unwrap();
    assert!(std::panic::catch_unwind(|| snapshot(&path)).is_err());
}

#[test]
fn rejects_changed_release_row() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    load(&path, "desktop230");
    let before = snapshot(&path);
    let mut changed = snapshot(&path);
    assert!(preserved(&before, &changed));
    changed.tables.get_mut("earnings").unwrap().pop();
    assert!(!preserved(&before, &changed));
}

fn json_rows(db: &Connection, sql: &str) -> Value {
    Value::Array(
        rows(db, sql)
            .into_iter()
            .map(|r| {
                Value::Array(
                    r.into_iter()
                        .map(|v| match v {
                            Sql::Null => Value::Null,
                            Sql::Integer(i) => json!(i),
                            Sql::Real(f) => json!(f),
                            Sql::Text(s) => json!(s),
                            Sql::Blob(_) => panic!("unexpected binary reading"),
                        })
                        .collect(),
                )
            })
            .collect(),
    )
}

fn columns(args: &Value) -> impl Iterator<Item = Sql> + '_ {
    array(args).iter().map(|v| match v {
        Value::Null => Sql::Null,
        Value::String(s) => Sql::Text(s.clone()),
        Value::Number(n) => n
            .as_i64()
            .map_or_else(|| Sql::Real(n.as_f64().unwrap()), Sql::Integer),
        _ => panic!("unexpected column type"),
    })
}

fn work(prefix: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in("/tmp")
        .unwrap();
    let work = dir.path().join("rust");
    fs::create_dir(&work).unwrap();
    (dir, work)
}

const READINGS: &str = "id,platform,account_id,created_at,balance,currency,pool_address_hash,fx_rate_usd,error,error_kind";

fn accounts(path: &Path) -> Value {
    let db = open(path);
    json!([
        json_rows(&db, &format!("SELECT {READINGS} FROM earnings ORDER BY id")),
        json_rows(
            &db,
            "SELECT target,client,through_id FROM earnings_imports ORDER BY 1,2"
        ),
        json_rows(
            &db,
            "SELECT platform,lookup,account_id FROM earnings_accounts ORDER BY 1,2"
        )
    ])
}

#[test]
#[ignore = "requires the hosted compatibility executables"]
fn account_checkpoints() {
    let (_root, dir) = work("cashpilot-desktop-accounts-");
    let legacy = dir.join("fixture.db");
    let store = dir.join(DATABASE_NAME);
    load(&legacy, "legacy");
    let actions = array(&CASES["desktop-accounts"]);
    assert_eq!(actions.len(), 25);
    for (i, action) in actions.iter().enumerate() {
        let args = &action[0];
        if args == "add" {
            let db = Connection::open(&legacy).unwrap();
            for row in array(&action[1]) {
                db.execute(
                    &format!("INSERT INTO earnings({READINGS}) VALUES(?,?,?,?,?,?,?,?,?,?)"),
                    params_from_iter(columns(row)),
                )
                .unwrap();
            }
            continue;
        }
        let path = if args[0] == "store-pending" {
            if !store.exists() {
                load(&store, "store");
                let initial = accounts(&store);
                assert_eq!(array(&initial[0]).len(), 2);
                assert_eq!(array(&initial[1]).len(), 2);
                assert!(replay(&dir, "account", &json!(["store-add"]), &Value::Null).is_null());
                assert!(same(&accounts(&store), &action[2]));
            }
            &store
        } else {
            &legacy
        };
        let reply = replay(&dir, "account", args, &Value::Null);
        assert!(same(&reply, &action[1]), "reply at step {i}");
        assert!(
            same(&accounts(path), &action[2]),
            "stored state at step {i}"
        );
    }
    assert!(store.exists());
}

#[test]
#[ignore = "requires the hosted compatibility executables"]
fn pools_and_csv() {
    let (_root, dir) = work("cashpilot-desktop-pools-");
    let path = dir.join(DATABASE_NAME);
    load(&path, "pools");
    let (initial, cases) = array(&CASES["desktop-pools"]).split_first().unwrap();
    assert_eq!(array(initial).len(), 26);
    assert_eq!(cases.len(), 6);
    for (i, case) in cases.iter().enumerate() {
        let reply = replay(&dir, "pools", &case[0], &Value::Null);
        assert!(
            same(&reply, &case[1]),
            "pool rows, active accounts and CSV {i}"
        );
        let stored = json_rows(
            &open(&path),
            "SELECT id,platform,account_id,pool_address_hash,created_at,balance,currency,fx_rate_usd,error FROM earnings ORDER BY id",
        );
        assert!(same(&stored, initial));
    }
}

#[test]
#[ignore = "requires the hosted compatibility executables"]
fn calendar_periods() {
    let dir = tempfile::tempdir().unwrap();
    let cases = array(&CASES["desktop-periods"]);
    assert_eq!(cases.len(), 13);
    for case in cases {
        let reply = replay(dir.path(), "periods", &json!([]), &case[1]);
        assert_eq!(array(&case[2]["daily"]).len(), 30);
        assert!(same(&reply, &case[2]), "periods for {}", case[0]);
    }
}

#[test]
fn rejects_changed_checkpoint_csv_and_day() {
    let final_step = array(&CASES["desktop-accounts"]).last().unwrap();
    let mut snapshot = final_step[2].clone();
    snapshot[1][0][2] = json!(-1);
    assert!(!same(&snapshot, &final_step[2]));
    let pool = &CASES["desktop-pools"][1][1];
    let mut reply = pool.clone();
    reply["csv"] = json!("wrong\n");
    assert!(!same(&reply, pool));
    let period = &CASES["desktop-periods"][0][2];
    let mut reply = period.clone();
    reply["daily"][0]["amount"] = json!(-1);
    assert!(!same(&reply, period));
    assert!(same(&json!(7), &json!(7.0)));
    assert!(!same(&json!(1), &json!(true)));
}
