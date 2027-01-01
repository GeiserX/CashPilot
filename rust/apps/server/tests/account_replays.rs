//! Replay the 4.0.7 account checks against closed v22 databases.
#![cfg(target_os = "linux")]

use flate2::read::GzDecoder;
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Deserialize)]
struct Case {
    name: String,
    args: Vec<String>,
    sql: Option<String>,
    stdin: Option<Value>,
    expected: Value,
    state: Option<Value>,
}

fn cases(archive: &[u8], count: usize) -> Vec<Case> {
    let records: Vec<Case> = serde_json::from_reader(GzDecoder::new(archive)).unwrap();
    assert_eq!(records.len(), count);
    records
}

macro_rules! records {
    ($name:literal,$count:literal) => {
        cases(
            include_bytes!(concat!(
                "../../../compat/earnings/fixtures/",
                $name,
                ".json.gz"
            )),
            $count,
        )
    };
}

// Reports use whole and fractional JSON numbers interchangeably. Only "steps"
// can vary in order because a series gets a random registry ID. Retain duplicates.
fn equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) if x.is_f64() || y.is_f64() => {
            x.as_f64() == y.as_f64()
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| equal(v, w))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter().all(|(k, v)| {
                    y.get(k).is_some_and(|w| {
                        if k == "steps"
                            && let (Some(left), Some(right)) = (v.as_array(), w.as_array())
                        {
                            let mut unused: Vec<_> = right.iter().collect();
                            for step in left {
                                let Some(index) = unused.iter().position(|r| equal(step, r)) else {
                                    return false;
                                };
                                unused.swap_remove(index);
                            }
                            unused.is_empty()
                        } else {
                            equal(v, w)
                        }
                    })
                })
        }
        _ => a == b,
    }
}

type Fingerprint = (u64, i64, i64, i64, i64, std::time::SystemTime, Vec<u8>);

fn fingerprint(path: &Path) -> Fingerprint {
    let parent = path.parent().unwrap();
    assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
    let m = fs::metadata(path).unwrap();
    (
        m.ino(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
        fs::metadata(parent).unwrap().modified().unwrap(),
        fs::read(path).unwrap(),
    )
}

fn query(db: &Connection, sql: &str) -> Vec<Value> {
    let mut stmt = db.prepare(sql).unwrap();
    stmt.query_map([], |row| {
        let mut object = json!({});
        for (i, name) in row.as_ref().column_names().iter().enumerate() {
            object[*name] = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(n) => json!(n),
                ValueRef::Text(s) => json!(std::str::from_utf8(s).unwrap()),
                ValueRef::Blob(_) => panic!("unexpected binary column"),
            }
        }
        Ok(object)
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

fn state(path: &Path, imports: bool) -> Value {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        22
    );
    let mut closes = query(&db, "SELECT * FROM earnings ORDER BY id");
    // Only the six original closes have a fixed creation time.
    for row in closes.iter_mut().skip(6) {
        row.as_object_mut().unwrap().remove("created_at").unwrap();
    }
    if imports {
        let streams = query(
            &db,
            "SELECT platform, source, account_id, retired FROM source_accounts
                               ORDER BY platform, source, account_id",
        );
        json!({"closes":closes,"streams":streams})
    } else {
        let mut groups = BTreeMap::new();
        let rules: Vec<_> = query(
            &db,
            "SELECT a.source,r.effective,r.canonical FROM account_rules r
            LEFT JOIN source_accounts a ON a.id=r.stream ORDER BY a.source,r.effective",
        )
        .into_iter()
        .map(|row| {
            let next = groups.len();
            let group = groups.entry(row["canonical"].to_string()).or_insert(next);
            json!([row["source"], row["effective"], group])
        })
        .collect();
        json!({"closes":closes,"rules":rules})
    }
}

fn decode_views(replies: &mut Value) {
    for reply in replies.as_array_mut().unwrap() {
        assert_eq!(reply.as_array().unwrap().len(), 3);
        reply[2] = serde_json::from_str(reply[2].as_str().unwrap()).unwrap();
    }
}

fn replay(binary: &str, records: Vec<Case>) {
    let exe = PathBuf::from(
        std::env::var_os("CASHPILOT_REPLAY_BIN").expect("set the replay binary directory"),
    )
    .join(format!("cashpilot-{binary}-replay"));
    let batch = tempfile::tempdir().unwrap();
    for mut case in records {
        let label = &case.name;
        let dir = tempfile::tempdir().unwrap();
        let imports = binary == "account-import";
        let root = if imports { batch.path() } else { dir.path() };
        let path = root.join(match binary {
            "account-import" => "import-fixture.sqlite",
            "account-decisions" => "decision-fixture.sqlite",
            _ => "cashpilot.db",
        });
        if let Some(sql) = case.sql {
            assert!(!path.exists());
            let db = Connection::open(&path).unwrap();
            db.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
            db.execute_batch(&sql).unwrap();
        }
        let readonly = matches!(
            binary,
            "account-history" | "account-views" | "account-income"
        );
        let before = readonly.then(|| fingerprint(&path));
        let mut cmd = Command::new(&exe);
        cmd.current_dir(root).env_clear().args(case.args);
        if let Some(payload) = case.stdin {
            let mut input = tempfile::tempfile().unwrap();
            serde_json::to_writer(&mut input, &payload).unwrap();
            std::io::Seek::rewind(&mut input).unwrap();
            cmd.stdin(Stdio::from(input));
        }
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{binary}/{label} failed");
        if let Some(before) = before {
            assert!(
                fingerprint(&path) == before,
                "{binary}/{label} modified the database"
            );
        }
        let mut actual: Value = serde_json::from_slice(&output.stdout).unwrap();
        if binary == "account-views" {
            decode_views(&mut actual);
            decode_views(&mut case.expected);
        }
        if imports {
            assert!(actual == case.expected, "{label} import response changed");
        } else {
            assert!(
                equal(&actual, &case.expected),
                "{binary}/{label} report changed"
            );
        }
        if let Some(expected) = case.state {
            assert!(
                state(&path, imports) == expected,
                "{binary}/{label} committed rows changed"
            );
        }
    }
}

#[test]
#[ignore = "Linux CI builds all six replay binaries first"]
fn all_account_replays() {
    replay("earnings", records!("earnings", 15));
    replay("account-history", records!("history", 23));
    replay("account-decisions", records!("decisions", 6));
    replay("account-import", records!("import", 12));
    let views = records!("views", 15);
    let income = records!("income", 9);
    let count = |records: &[Case]| {
        records
            .iter()
            .map(|c| c.expected.as_array().unwrap().len())
            .sum::<usize>()
    };
    assert_eq!((count(&views), count(&income)), (90, 31));
    replay("account-views", views);
    replay("account-income", income);
}

#[test]
fn compares_nested_types_and_step_multiplicity() {
    assert!(equal(
        &json!([{"id":1,"tags":[false,2.5]}]),
        &json!([{"id":1,"tags":[false,2.5]}])
    ));
    assert!(!equal(
        &json!([{"pending_canonical_id":true}]),
        &json!([{"pending_canonical_id":1}])
    ));
    assert!(!equal(&json!([1]), &json!([1, 2])));
    assert!(equal(
        &json!({"steps":[1,2,1]}),
        &json!({"steps":[1.0,1,2]})
    ));
    assert!(!equal(&json!({"steps":[1,2,1]}), &json!({"steps":[1,2,2]})));
}

#[test]
fn changed_outputs_are_detected_in_each_suite() {
    for (mut actual, field) in [
        (records!("history", 23).remove(0).expected, "latest"),
        (records!("earnings", 15).remove(0).expected, "initial"),
        (records!("import", 12).remove(0).expected, "imported"),
        (records!("decisions", 6).remove(0).expected, "decision"),
        (records!("income", 9).remove(0).expected[0].clone(), "body"),
    ] {
        let expected = actual.clone();
        actual[field] = Value::Null;
        assert!(!equal(&actual, &expected), "{field}");
    }
    let mut views = records!("views", 15).remove(0).expected;
    decode_views(&mut views);
    let expected = views.clone();
    views[0][0] = json!(503);
    assert!(!equal(&views, &expected));
}
