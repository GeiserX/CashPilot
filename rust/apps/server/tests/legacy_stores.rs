//! Offline copies of the 3.x migration, release and account upgrade cases.
//! Linux CI supplies the two sibling replay executables in CASHPILOT_REPLAY_BIN.
#![cfg(target_os = "linux")]

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
};

use base64::Engine;
use flate2::read::GzDecoder;
use rusqlite::{
    Connection, ErrorCode,
    types::{FromSql, Value},
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

static STORES: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    let archive = include_bytes!("../../../compat/storage/stores.json.gz");
    let stores: BTreeMap<String, String> =
        serde_json::from_reader(GzDecoder::new(&archive[..])).unwrap();
    assert_eq!(stores.len(), 25);
    stores
});

fn load(path: &Path, name: &str) {
    assert!(!path.exists());
    if !STORES[name].is_empty() {
        let db = Connection::open(path).unwrap();
        // SQLite dumps recreate tables in name order, including children before parents.
        db.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
        db.execute_batch(&STORES[name]).unwrap();
    }
}

fn read<T: FromSql>(db: &Connection, sql: &str) -> T {
    db.query_row(sql, [], |row| row.get(0)).unwrap()
}

type Snapshot = BTreeMap<String, Vec<Vec<Value>>>;

fn rows(db: &Connection, sql: &str) -> Vec<Vec<Value>> {
    let mut stmt = db.prepare(sql).unwrap();
    let n = stmt.column_count();
    stmt.query_map([], |row| {
        (0..n)
            .map(|i| row.get::<_, Value>(i))
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

fn snapshot(path: &Path, account_ddl: bool) -> Snapshot {
    assert!(path.is_file());
    let db = Connection::open(path).unwrap();
    assert_eq!(read::<String>(&db, "PRAGMA integrity_check"), "ok");
    assert!(rows(&db, "PRAGMA foreign_key_check").is_empty());
    let mut result = Snapshot::new();
    for name in ["journal_mode", "auto_vacuum", "user_version"] {
        result.insert(name.into(), rows(&db, &format!("PRAGMA {name}")));
    }
    let objects = rows(
        &db,
        "SELECT type,name,tbl_name FROM sqlite_schema ORDER BY type,name",
    );
    for object in &objects {
        let [Value::Text(kind), Value::Text(name), _] = object.as_slice() else {
            panic!("unexpected schema object")
        };
        assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        if kind == "index" {
            result.insert(
                format!("index {name}"),
                rows(&db, &format!("PRAGMA index_xinfo('{name}')")),
            );
        } else if kind == "table" {
            for what in ["table_xinfo", "foreign_key_list"] {
                result.insert(
                    format!("{what} {name}"),
                    rows(&db, &format!("PRAGMA {what}('{name}')")),
                );
            }
            let indexes = format!(
                "SELECT name,\"unique\",origin,partial FROM pragma_index_list('{name}') ORDER BY name"
            );
            result.insert(format!("indexes {name}"), rows(&db, &indexes));
            let mut data = rows(&db, &format!("SELECT * FROM \"{name}\""));
            data.sort_by_cached_key(|r| format!("{r:?}"));
            result.insert(format!("data {name}"), data);
        }
    }
    result.insert("objects".into(), objects);
    if account_ddl {
        // Compare CHECK expressions and trigger bodies too, preserving quoted whitespace.
        let tokens = regex::Regex::new(r"--[^\n]*|'(?:''|[^'])*'|\w+|\S").unwrap();
        for row in rows(
            &db,
            "SELECT type,name,sql FROM sqlite_schema WHERE sql IS NOT NULL",
        ) {
            let [Value::Text(kind), Value::Text(name), Value::Text(sql)] = row.as_slice() else {
                unreachable!()
            };
            let ddl = tokens
                .find_iter(sql)
                .map(|m| Value::Text(m.as_str().into()))
                .collect();
            result.insert(format!("ddl {kind} {name}"), vec![ddl]);
        }
    }
    result
}

fn expected(name: &str, account_ddl: bool) -> Snapshot {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("recorded.db");
    load(&path, name);
    snapshot(&path, account_ddl)
}

fn same(actual: &Snapshot, want: &Snapshot) {
    assert_eq!(actual.len(), want.len());
    for (key, value) in want {
        assert!(actual.get(key) == Some(value), "store differs at {key}");
    }
}

#[test]
#[should_panic(expected = "store differs at data workers")]
fn rejects_changed_worker_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cashpilot.db");
    load(&path, "release");
    let before = snapshot(&path, false);
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        db.execute("UPDATE workers SET client_id='changed' WHERE id=42", [])
            .unwrap(),
        1
    );
    same(&snapshot(&path, false), &before);
}

#[test]
#[should_panic(expected = "store differs at ddl trigger rotate_collector_DELETE")]
fn rejects_changed_trigger_body() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cashpilot.db");
    load(&path, "v22");
    let before = snapshot(&path, true);
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "DROP TRIGGER rotate_collector_DELETE;
         CREATE TRIGGER rotate_collector_DELETE AFTER DELETE ON config BEGIN SELECT 1; END;",
        )
        .unwrap();
    same(&snapshot(&path, true), &before);
}

#[test]
#[should_panic(expected = "store differs at ddl table shared")]
fn trigger_with_same_name_cannot_hide_a_changed_table_constraint() {
    let dir = tempfile::tempdir().unwrap();
    let schema = |limit: i32| {
        let path = dir.path().join(format!("{limit}.db"));
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE shared(n INTEGER CHECK(n>{limit}));
                 CREATE TRIGGER shared AFTER INSERT ON shared BEGIN SELECT 1; END;"
            ))
            .unwrap();
        snapshot(&path, true)
    };
    same(&schema(1), &schema(0));
}

fn fixture_key() -> String {
    base64::engine::general_purpose::URL_SAFE.encode(Sha256::digest(b"cashpilot-fernet-fixture-v1"))
}

fn run(path: &Path, bin: &str, args: &[&str], status: i32) {
    let dir = path.parent().unwrap();
    let exe = PathBuf::from(
        std::env::var_os("CASHPILOT_REPLAY_BIN").expect("directory of compatibility binaries"),
    )
    .join(bin);
    let result = Command::new(exe)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("HOME", dir)
        .env("TMPDIR", dir)
        .env("CASHPILOT_DATA_DIR", dir)
        .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(status), "{bin} {args:?}");
}

fn migrate(path: &Path, status: i32) {
    run(
        path,
        "cashpilot-store-server",
        &[
            "compat",
            "storage",
            "migrate",
            "--database",
            path.to_str().unwrap(),
        ],
        status,
    );
}

fn reject(db: &Connection, sql: &str) {
    let error = db.execute(sql, []).unwrap_err();
    assert_eq!(
        error.sqlite_error_code(),
        Some(ErrorCode::ConstraintViolation)
    );
}

fn rollback_probe(path: &Path) {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "PRAGMA foreign_keys=ON; BEGIN;
        UPDATE payouts SET amount=0; DELETE FROM device_identities;
        DELETE FROM users WHERE id=12; DELETE FROM collection_status;",
    )
    .unwrap();
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT count(*) FROM user_preferences WHERE user_id=12"
        ),
        0
    );
    for sql in [
        "INSERT INTO user_preferences(user_id) VALUES (999)",
        "INSERT INTO workers(client_id) VALUES ('fixture-42')",
        "INSERT INTO earnings(platform,source,date,balance) VALUES ('demo','42','2025-01-02',1)",
        "INSERT INTO collection_status(id,succeeded) VALUES (1,2)",
        "INSERT INTO collection_status(id,succeeded) VALUES (2,1)",
        "INSERT INTO activity_hourly(worker_id,container,hour,dim,value) VALUES (42,'demo',1,'bad','x')",
    ] {
        reject(&db, sql);
    }
    db.execute_batch("ROLLBACK").unwrap();
}

#[test]
#[ignore = "Linux CI builds the storage CLI first"]
fn seven_v21_migrations_and_rollback() {
    for name in [
        "fresh",
        "legacy",
        "old-index",
        "v20",
        "unstamped",
        "current",
        "failed-seed",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cashpilot.db");
        load(&path, name);
        if name == "failed-seed" {
            let mut before = snapshot(&path, false);
            migrate(&path, 1);
            let after = snapshot(&path, false);
            before.insert("journal_mode".into(), after["journal_mode"].clone());
            same(&after, &before);
            Connection::open(&path)
                .unwrap()
                .execute_batch("DROP TRIGGER reject_seed")
                .unwrap();
        }
        migrate(&path, 0);
        same(
            &snapshot(&path, false),
            &expected(&format!("{name}-first"), false),
        );
        if matches!(name, "fresh" | "legacy" | "old-index" | "failed-seed") {
            Connection::open(&path)
                .unwrap()
                .execute_batch(include_str!("../../../compat/storage/rows.sql"))
                .unwrap();
        }
        let populated = expected(&format!("{name}-rows"), false);
        same(&snapshot(&path, false), &populated);
        rollback_probe(&path);
        same(&snapshot(&path, false), &populated);
        migrate(&path, 0);
        same(&snapshot(&path, false), &populated);
    }
}

fn probe_rotation(path: &Path) {
    let db = Connection::open(path).unwrap();
    db.execute_batch("PRAGMA foreign_keys=ON; BEGIN;").unwrap();
    let insert = "INSERT INTO earnings(platform,source,date,balance,account_id,created_at)
                VALUES ('pool','server','2025-01-02',4,'local','2025-01-02')";
    db.execute(insert, []).unwrap();
    reject(&db, insert);
    let registry = "SELECT retired FROM source_accounts WHERE platform='pool' AND source='server' AND account_id='local'";
    let first = "INSERT INTO config(key,value) VALUES ('fixture_rotation','first')";
    for change in [
        first,
        "UPDATE config SET value='second' WHERE key='fixture_rotation'",
        "DELETE FROM config WHERE key='fixture_rotation'",
    ] {
        db.execute_batch("SAVEPOINT rotation").unwrap();
        if change != first {
            db.execute(first, []).unwrap();
        }
        db.execute_batch(
            "INSERT INTO collector_accounts VALUES ('pool','local','fixture_rotation');
            UPDATE config SET value=value WHERE key='fixture_rotation';",
        )
        .unwrap();
        assert_eq!(read::<i64>(&db, registry), 0);
        db.execute(change, []).unwrap();
        assert_eq!(read::<i64>(&db, registry), 1);
        assert_eq!(
            read::<i64>(&db, "SELECT count(*) FROM collector_accounts"),
            0
        );
        assert_eq!(
            read::<i64>(&db, "SELECT sum(retired) FROM source_accounts"),
            1
        );
        db.execute_batch("ROLLBACK TO rotation; RELEASE rotation")
            .unwrap();
    }
    db.execute_batch("ROLLBACK").unwrap();
}

#[test]
#[ignore = "Linux CI builds the account replay first"]
fn v21_to_v22_registers_the_same_streams_and_preserves_ids() {
    let dir = tempfile::Builder::new()
        .prefix("cashpilot-account-upgrade-")
        .tempdir_in("/tmp")
        .unwrap();
    let original = dir.path().join("original.db");
    load(&original, "v21");
    let before = snapshot(&original, true);
    let saved = dir.path().join("backup.db");
    fs::copy(&original, &saved).unwrap();
    let work = dir.path().join("rust");
    fs::create_dir(&work).unwrap();
    let path = work.join("cashpilot.db");
    fs::copy(&saved, &path).unwrap();
    same(&snapshot(&path, true), &before);
    let upgrade = || run(&path, "cashpilot-account-upgrade-replay", &[], 0);
    upgrade();
    let first = snapshot(&path, true);
    // Only the cross-engine comparison substitutes the three random IDs.
    let mut comparable = first.clone();
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT count(DISTINCT id) FROM source_accounts WHERE length(id)=32 AND id NOT GLOB '*[^0-9a-f]*'"
        ),
        3
    );
    let streams = rows(
        &db,
        "SELECT platform||'/'||source,platform,source,account_id,retired
         FROM source_accounts ORDER BY 1",
    );
    comparable.insert("data source_accounts".into(), streams);
    drop(db);
    same(&comparable, &expected("v22", true));
    upgrade();
    same(&snapshot(&path, true), &first);
    probe_rotation(&path);
    same(&snapshot(&path, true), &first);
    fs::copy(&saved, &path).unwrap();
    same(&snapshot(&path, true), &before);
    same(&snapshot(&original, true), &before);
}

#[test]
#[ignore = "Linux CI builds the storage and server CLIs first"]
fn release_37_upgrades_twice_and_restores_over_a_live_wal() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("cashpilot.db");
    load(&path, "release");
    let before = snapshot(&path, false);
    let copy_dir = TempDir::new().unwrap();
    let saved = copy_dir.path().join("copy.db");
    fs::copy(&path, &saved).unwrap();
    let want = expected("with-claims", false);
    for _ in 0..2 {
        migrate(&path, 0);
        same(&snapshot(&path, false), &want);
        let db = Connection::open(&path).unwrap();
        db.execute_batch("BEGIN").unwrap();
        for id in [1, 2] {
            db.execute("INSERT INTO claim_log(slug,at,trigger,result) VALUES ('demo','2025-01-02','manual','skip')",[]).unwrap();
            assert_eq!(db.last_insert_rowid(), id);
            db.execute("DELETE FROM claim_log", []).unwrap();
        }
        db.execute_batch("ROLLBACK").unwrap();
    }
    rollback_probe(&path);
    same(&snapshot(&path, false), &want);
    Connection::open(&path).unwrap().execute_batch("
        INSERT INTO claim_state(slug,status_amount) VALUES ('demo',0.125);
        INSERT INTO claim_log(slug,at,trigger,result) VALUES ('demo','2025-01-02','manual','skip');").unwrap();
    let populated = snapshot(&path, false);
    migrate(&path, 0);
    same(&snapshot(&path, false), &populated);
    same(&snapshot(&saved, false), &before);
    fs::copy(&saved, &path).unwrap();
    let db = Connection::open(&path).unwrap();
    let key = cashpilot_store_server::FernetKey::from_base64(&fixture_key()).unwrap();
    let encrypted: String = read(&db, "SELECT value FROM config WHERE key='fixture_secret'");
    assert!(
        encrypted.starts_with("enc:")
            && key.decrypt_value(&encrypted).unwrap() == "synthetic marker"
    );
    db.execute(
        "INSERT INTO config(key,value) VALUES ('earnapp_token','synthetic conversion')",
        [],
    )
    .unwrap();
    drop(db);
    let mut original = snapshot(&path, false);
    for _ in 0..2 {
        run(
            &path,
            "cashpilot-store-server",
            &[
                "compat",
                "upgrade",
                "--data-dir",
                dir.path().to_str().unwrap(),
            ],
            0,
        );
    }
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(dir.path().join("backups/pre-4.0.0/manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["version"], 1);
    assert!(
        manifest["sqlite_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "cashpilot.db")
    );
    let db = Connection::open(&path).unwrap();
    assert_eq!(read::<i64>(&db, "PRAGMA user_version"), 23);
    let converted: String = read(&db, "SELECT value FROM config WHERE key='earnapp_token'");
    assert!(
        converted.starts_with("enc:")
            && key.decrypt_value(&converted).unwrap() == "synthetic conversion"
    );
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
        INSERT INTO config(key,value) VALUES ('v4_only_wal_marker','must-not-survive');",
    )
    .unwrap();
    let wal = dir.path().join("cashpilot.db-wal");
    let shm = dir.path().join("cashpilot.db-shm");
    let frames = fs::read(&wal).unwrap();
    assert!(frames.len() > 32);
    let index = fs::read(&shm).unwrap();
    drop(db);
    fs::write(&wal, frames).unwrap();
    fs::write(&shm, index).unwrap();
    run(
        &path,
        env!("CARGO_BIN_EXE_cashpilot-server"),
        &["restore-backup", "pre-4.0.0"],
        0,
    );
    assert!(!wal.exists());
    assert!(!shm.exists());
    let restored = snapshot(&path, false);
    original.insert("journal_mode".into(), restored["journal_mode"].clone());
    same(&restored, &original);
    same(&snapshot(&saved, false), &before);
}
