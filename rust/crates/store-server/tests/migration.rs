use std::{fs, path::Path, process::Command};

use cashpilot_store_server::{
    CredentialMigration::{RequireConversion, SkipForCompatibility},
    LEGACY_3X_SCHEMA_PIN as SCHEMA_VERSION, MigrationError, migrate,
};
use rusqlite::{Connection, types::FromSql};
use tempfile::tempdir;

fn read<T: FromSql>(db: &Connection, sql: &str) -> T {
    db.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn candidate(path: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["compat", "storage", "migrate", "--database"])
        .arg(path)
        .current_dir(path.parent().unwrap())
        .output()
        .unwrap()
}

#[test]
fn fresh_file_and_repair_at_current_version() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("server copy.db");
    assert!(candidate(&path).status.success());
    {
        let db = Connection::open(&path).unwrap();
        assert_eq!(read::<i32>(&db, "PRAGMA user_version"), SCHEMA_VERSION);
        assert_eq!(read::<i32>(&db, "PRAGMA auto_vacuum"), 2);
        assert_eq!(read::<String>(&db, "PRAGMA journal_mode"), "wal");
        assert_eq!(
            read::<String>(&db, "SELECT value FROM config WHERE key='image_updates'"),
            r#"{"mode": "auto", "hour": 4}"#
        );
        db.execute_batch(
            "DELETE FROM config WHERE key='image_updates';
             ALTER TABLE workers DROP COLUMN key_issued_at;
             INSERT INTO workers(client_id,api_key_enc,key_confirmed)
                 VALUES ('pending','opaque',0), ('empty','',0), ('confirmed','opaque',1);
             ALTER TABLE claim_state DROP COLUMN status_fp;
             INSERT INTO claim_state(slug) VALUES ('service');",
        )
        .unwrap();
    }
    migrate(&path, SkipForCompatibility).unwrap();
    {
        let db = Connection::open(&path).unwrap();
        assert_eq!(
            read::<String>(
                &db,
                "SELECT group_concat(client_id) FROM workers WHERE key_issued_at IS NOT NULL"
            ),
            "pending"
        );
        assert!(read::<bool>(
            &db,
            "SELECT status_fp IS NULL FROM claim_state"
        ));
        assert_eq!(read::<i32>(&db, "SELECT count(*) FROM config"), 0);
        db.execute_batch("UPDATE workers SET key_issued_at=NULL;")
            .unwrap();
    }
    migrate(&path, SkipForCompatibility).unwrap();
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        read::<i32>(&db, "SELECT count(key_issued_at) FROM workers"),
        0
    );
    assert_eq!(read::<String>(&db, "PRAGMA integrity_check"), "ok");
}

#[test]
fn rejects_conversion_and_unsupported_versions_before_writing() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("version.db");
    assert!(matches!(
        migrate(&path, RequireConversion),
        Err(MigrationError::CredentialConversionUnavailable)
    ));
    assert!(!path.exists());
    for version in [-1, SCHEMA_VERSION + 1] {
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE IF NOT EXISTS usage_daily(day TEXT);")
            .unwrap();
        db.pragma_update(None, "user_version", version).unwrap();
        drop(db);
        let original = fs::read(&path).unwrap();
        assert!(
            matches!(migrate(&path, SkipForCompatibility), Err(MigrationError::UnsupportedVersion(v)) if v == version)
        );
        assert_eq!(original, fs::read(&path).unwrap());
    }
}

#[test]
fn seed_failure_rolls_back_deduplication_and_ddl_then_retries() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("retry.db");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE usage_daily(day TEXT);
             CREATE TABLE earnings(id INTEGER PRIMARY KEY, platform TEXT, date TEXT, created_at TEXT, balance REAL);
             INSERT INTO earnings VALUES (90,'a','2024-08-01','first',0.125), (21,'a','2024-08-01','last',5);
             CREATE TABLE config(key TEXT PRIMARY KEY,value TEXT NOT NULL);
             INSERT INTO config VALUES ('display','opaque');
             CREATE TRIGGER block_insert BEFORE INSERT ON config
             BEGIN SELECT RAISE(ABORT,'private error text'); END;
             PRAGMA user_version=12;"
        ).unwrap();
    }
    let output = candidate(&path);
    assert_eq!(output.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private error text"));
    {
        let db = Connection::open(&path).unwrap();
        assert_eq!(read::<i32>(&db, "PRAGMA user_version"), 12);
        assert_eq!(read::<i32>(&db, "SELECT count(*) FROM earnings"), 2);
        assert_eq!(
            read::<i32>(&db, "SELECT count(*) FROM sqlite_master WHERE type='table'"),
            3
        );
        assert_eq!(read::<i32>(&db, "SELECT count(*) FROM usage_daily"), 0);
        db.execute_batch("DROP TRIGGER block_insert;").unwrap();
    }
    assert!(candidate(&path).status.success());
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        read::<String>(&db, "SELECT value FROM config WHERE key='image_updates'"),
        r#"{"mode": "off", "hour": 4, "offer": true}"#
    );
    assert!(read::<bool>(
        &db,
        "SELECT updated_at IS NULL AND value='opaque' FROM config WHERE key='display'"
    ));
    assert_eq!(read::<i32>(&db, "SELECT count(*) FROM earnings"), 1);
    assert!(read::<bool>(
        &db,
        "SELECT id=90 AND balance=0.125 AND source='server' AND fx_rate_usd IS NULL FROM earnings"
    ));
    assert_eq!(
        read::<i32>(
            &db,
            "SELECT count(*) FROM sqlite_master WHERE name='usage_daily'"
        ),
        0
    );
}

#[test]
fn worker_rebuild_keeps_ids_apps_and_display_names() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("workers.db");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE workers_new (partial TEXT);
             CREATE TABLE workers(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT UNIQUE, url TEXT,
                 status TEXT, containers TEXT, apps TEXT, system_info TEXT, last_heartbeat TEXT, registered_at TEXT);
             INSERT INTO workers VALUES (41,'old','','offline','[]','[1]','{}',NULL,'2024-01-01');"
        ).unwrap();
    }
    migrate(&path, SkipForCompatibility).unwrap();
    let db = Connection::open(&path).unwrap();
    assert!(read::<bool>(
        &db,
        "SELECT id=41 AND name=client_id AND client_id='old' AND apps='[1]' AND status='offline' FROM workers"
    ));
    db.execute(
        "INSERT INTO workers(client_id,name) VALUES ('second','old')",
        [],
    )
    .unwrap();
    assert_eq!(db.last_insert_rowid(), 42);
    assert!(
        db.execute("INSERT INTO workers(client_id) VALUES ('old')", [])
            .is_err()
    );
}

#[test]
fn orphaned_worker_copy_is_preserved() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("orphan.db");
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE workers_new(id INTEGER); INSERT INTO workers_new VALUES (4);")
        .unwrap();
    assert!(matches!(
        migrate(&path, SkipForCompatibility),
        Err(MigrationError::UnsupportedWorkers)
    ));
    let db = Connection::open(&path).unwrap();
    assert_eq!(read::<i32>(&db, "SELECT id FROM workers_new"), 4);
    assert_eq!(
        read::<i32>(
            &db,
            "SELECT count(*) FROM sqlite_master WHERE name='workers'"
        ),
        0
    );
}

#[test]
fn separate_sources_and_only_invalidate_stale_payout_evidence() {
    for version in [0, 1, 20, 21] {
        let dir = tempdir().unwrap();
        let path = dir.path().join("readings.db");
        migrate(&path, SkipForCompatibility).unwrap();
        {
            let db = Connection::open(&path).unwrap();
            db.pragma_update(None, "user_version", version).unwrap();
            db.execute_batch(
                "DROP INDEX idx_earnings_platform_source_date;
                 INSERT INTO earnings(id,platform,source,date,balance,payout_address,daily_low) VALUES
                     (9,'a','server','2024-05-10',2,'old',1),
                     (12,'a','server','2024-05-10',3,'new',0.125),
                     (7,'a','desktop','2024-05-10',1,NULL,NULL);"
            ).unwrap();
        }
        migrate(&path, SkipForCompatibility).unwrap();
        let db = Connection::open(&path).unwrap();
        assert_eq!(
            read::<String>(
                &db,
                "SELECT group_concat(id) FROM (SELECT id FROM earnings ORDER BY id)"
            ),
            "7,12"
        );
        let keep = version == 0 || version == 21;
        assert_eq!(
            read::<Option<f64>>(&db, "SELECT daily_low FROM earnings WHERE id=12"),
            keep.then_some(0.125)
        );
        assert_eq!(
            read::<Option<String>>(&db, "SELECT payout_address FROM earnings WHERE id=12"),
            keep.then(|| "new".to_owned())
        );
        assert!(db.execute("INSERT INTO earnings(platform,source,date,balance) VALUES ('a','desktop','2024-05-10',9)", []).is_err());
    }
}

#[test]
fn partial_evidence_survives_and_obsolete_index_allows_a_second_source() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("partial.db");
    {
        // Build the partial v20 layout directly. Dropping the last column
        // from the commented v21 DDL can leave invalid SQL on some SQLite versions.
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "PRAGMA user_version=20;
             CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT);
             INSERT INTO config (key, value) VALUES ('image_updates', 'saved');
             CREATE TABLE earnings (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 platform TEXT NOT NULL, balance REAL NOT NULL,
                 currency TEXT NOT NULL DEFAULT 'USD', date TEXT NOT NULL,
                 fx_rate_usd REAL, source TEXT NOT NULL DEFAULT 'server',
                 created_at TEXT NOT NULL DEFAULT (datetime('now')),
                 earned REAL, payout_address TEXT
             );
             CREATE UNIQUE INDEX idx_earnings_platform_date ON earnings(platform,date);
             INSERT INTO earnings(platform,date,balance,payout_address)
             VALUES ('a','2025-01-01',0.5,'known');",
        )
        .unwrap();
    }
    migrate(&path, SkipForCompatibility).unwrap();
    let db = Connection::open(&path).unwrap();
    assert!(read::<bool>(
        &db,
        "SELECT payout_address='known' AND daily_low IS NULL FROM earnings"
    ));
    assert_eq!(
        read::<String>(&db, "SELECT value FROM config WHERE key='image_updates'"),
        "saved"
    );
    db.execute(
        "INSERT INTO earnings(platform,date,balance,source) VALUES ('a','2025-01-01',1,'other')",
        [],
    )
    .unwrap();
}
