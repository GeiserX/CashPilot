use cashpilot_store_desktop::{DATABASE_NAME, Error, SchemaWork, Store, migrate};
use rusqlite::types::{FromSql, Value};
use rusqlite::{Connection, ErrorCode};
use std::collections::BTreeSet;

fn scalar<T: FromSql>(db: &Connection, sql: &str) -> T {
    db.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn rows(db: &Connection, sql: &str) -> Vec<Vec<Value>> {
    let mut stmt = db.prepare(sql).unwrap();
    let count = stmt.column_count();
    stmt.query_map([], |row| {
        (0..count)
            .map(|i| row.get(i))
            .collect::<rusqlite::Result<Vec<Value>>>()
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

fn metadata(db: &Connection) -> Vec<Vec<Vec<Value>>> {
    [
        "SELECT s.name,c.* FROM sqlite_schema s, pragma_table_xinfo(s.name) c
         WHERE s.type='table' ORDER BY s.name,c.cid",
        "SELECT s.name,i.name,i.[unique],i.origin,i.partial,x.*
         FROM sqlite_schema s, pragma_index_list(s.name) i, pragma_index_xinfo(i.name) x
         WHERE s.type='table' ORDER BY s.name,i.name,x.seqno",
        "SELECT s.name,f.* FROM sqlite_schema s, pragma_foreign_key_list(s.name) f
         WHERE s.type='table' ORDER BY s.name,f.id,f.seq",
        "SELECT name,seq FROM sqlite_sequence ORDER BY name",
        "PRAGMA user_version",
        "PRAGMA application_id",
    ]
    .iter()
    .map(|sql| rows(db, sql))
    .collect()
}

fn compact(sql: &str) -> String {
    sql.replace("IF NOT EXISTS ", "")
        .trim_end_matches(';')
        .split_ascii_whitespace()
        .collect()
}

#[test]
fn fresh_schema_matches_go_inventory_and_reopen_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("nested").join("data");
    let store = Store::open(&data).unwrap();
    assert!(!store.has_accounts());
    let db = store.connection();
    let inventory = include_str!("../../../compat/storage/desktop.txt");
    // Text comparison only. The inventory includes redundant ALTERs and
    // cannot be executed as a migration. Two columns are appended even on
    // a fresh fleet_devices table.
    let mut expected = BTreeSet::new();
    for line in inventory.lines().filter(|line| line.starts_with("CREATE ")) {
        let mut sql = compact(line);
        if line.starts_with("CREATE TABLE IF NOT EXISTS fleet_devices ") {
            assert_eq!(sql.pop(), Some(')'));
            sql.push_str(",api_key_encTEXTNOTNULLDEFAULT'',reportTEXTNOTNULLDEFAULT'')");
        }
        // The Rust-only Secure VM instance column, appended the same way.
        if line.starts_with("CREATE TABLE IF NOT EXISTS securevm_placements ") {
            assert_eq!(sql.pop(), Some(')'));
            sql.push_str(",instance_idTEXTNOTNULLDEFAULT'default')");
        }
        expected.insert(sql);
    }
    let actual: BTreeSet<_> = db
        .prepare("SELECT sql FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'")
        .unwrap()
        .query_map([], |row| Ok(compact(&row.get::<_, String>(0)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(expected.len(), 27 + 11);
    assert_eq!(actual, expected);
    assert_eq!(scalar::<i64>(db, "PRAGMA user_version"), 0);
    assert_eq!(scalar::<i64>(db, "PRAGMA application_id"), 0);
    let before = metadata(db);
    store.close().unwrap();
    assert!(data.join(DATABASE_NAME).is_file());
    assert!(!data.join("cashpilot.db").exists());
    let reopened = Store::open(data).unwrap();
    assert!(!reopened.has_accounts());
    let db = reopened.connection();
    assert_eq!(metadata(db), before);
    assert_eq!(scalar::<String>(db, "PRAGMA journal_mode"), "wal");
    assert_eq!(scalar::<i64>(db, "PRAGMA foreign_keys"), 1);
    assert_eq!(scalar::<i64>(db, "PRAGMA busy_timeout"), 250);
    assert_eq!(scalar::<String>(db, "PRAGMA integrity_check"), "ok");
    assert!(rows(db, "PRAGMA foreign_key_check").is_empty());
}

#[test]
fn explicit_account_upgrade_preserves_legacy_readings_and_reopens_after_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    migrate(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "ALTER TABLE earnings DROP COLUMN pool_address_hash;
         ALTER TABLE earnings DROP COLUMN fx_rate_usd;
         INSERT INTO earnings(platform,balance,currency,created_at) VALUES ('p',1,'USD','then');",
    )
    .unwrap();
    drop(db);

    let mut store = Store::open_with_accounts(dir.path()).unwrap();
    assert!(store.has_accounts());
    assert!(scalar::<bool>(
        store.connection(),
        "SELECT account_id='' AND pool_address_hash='' AND fx_rate_usd IS NULL AND balance=1
         FROM earnings WHERE id=1"
    ));
    store
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO earnings_accounts VALUES('p',X'00FF','local');
                 INSERT INTO earnings(platform,account_id,balance,currency,created_at)
                    VALUES ('p','local',2,'USD','later');
                 INSERT INTO earnings_imports VALUES('server','client',2);",
            )?;
            Ok(())
        })
        .unwrap();
    let before = metadata(store.connection());
    store.close().unwrap();

    assert!(matches!(
        Store::open(dir.path()),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(migrate(&path), Err(Error::Unsupported(_))));
    let reopened = Store::open_with_accounts(dir.path()).unwrap();
    assert!(reopened.has_accounts());
    let db = reopened.connection();
    assert_eq!(metadata(db), before);
    assert!(scalar::<bool>(
        db,
        "SELECT (SELECT account_id FROM earnings WHERE id=1)=''
             AND (SELECT account_id FROM earnings WHERE id=2)='local'
             AND (SELECT lookup FROM earnings_accounts WHERE account_id='local')=X'00FF'
             AND (SELECT through_id FROM earnings_imports WHERE target='server' AND client='client')=2"
    ));
}

#[test]
fn accepts_desktop_553_column_order_and_standalone_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
    // Fresh Desktop #553 places account_id before fx_rate_usd.
    db.execute_batch(
        "CREATE TABLE earnings (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            platform TEXT NOT NULL,
            balance REAL NOT NULL,
            currency TEXT NOT NULL,
            error TEXT NOT NULL DEFAULT '',
            error_kind TEXT NOT NULL DEFAULT '',
            pool_address_hash TEXT NOT NULL DEFAULT '',
            account_id TEXT NOT NULL DEFAULT '',
            fx_rate_usd REAL,
            created_at TEXT NOT NULL
        );
        INSERT INTO earnings(platform,account_id,balance,currency,created_at)
            VALUES ('p','existing',3,'USD','then');",
    )
    .unwrap();
    cashpilot_desktop_accounts::upgrade(&mut db).unwrap();
    drop(db);
    let store = Store::open_with_accounts(dir.path()).unwrap();
    assert!(store.has_accounts());
    assert_eq!(
        scalar::<String>(store.connection(), "SELECT account_id FROM earnings"),
        "existing"
    );
}

#[test]
fn account_opt_in_rejects_unknown_or_incompatible_schema_before_wal() {
    for sql in [
        "ALTER TABLE earnings ADD COLUMN account_id TEXT DEFAULT ''",
        "ALTER TABLE earnings ADD COLUMN account_id TEXT NOT NULL DEFAULT 'assigned'",
        "CREATE TABLE earnings_accounts (
            platform TEXT NOT NULL, lookup BLOB NOT NULL, account_id TEXT NOT NULL,
            PRIMARY KEY(platform, lookup) )",
        "CREATE TABLE earnings_imports(target TEXT, client TEXT, through_id INTEGER)",
        "CREATE TABLE earnings_imports (
            target TEXT NOT NULL, client TEXT NOT NULL, through_id INTEGER NOT NULL,
            PRIMARY KEY(target,client) )",
        "ALTER TABLE earnings ADD COLUMN account_id TEXT NOT NULL DEFAULT '';
         ALTER TABLE earnings ADD COLUMN future TEXT",
        "CREATE TABLE unknown(x)",
        // r17 (CodeRabbit #1434 schema.rs:161): the account migrator compares the raw
        // text, so a comment it refuses is refused before WAL, not stripped first.
        "CREATE TABLE earnings_imports (
            target TEXT NOT NULL,
            client TEXT NOT NULL, -- a note
            through_id INTEGER NOT NULL,
            PRIMARY KEY(target, client)
        )",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_NAME);
        migrate(&path).unwrap();
        let db = Connection::open(&path).unwrap();
        assert_eq!(
            scalar::<String>(&db, "PRAGMA journal_mode=DELETE"),
            "delete"
        );
        db.execute_batch(sql).unwrap();
        drop(db);
        let before = std::fs::read(&path).unwrap();
        assert!(
            matches!(
                Store::open_with_accounts(dir.path()),
                Err(Error::Unsupported(_))
            ),
            "{sql}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn guarded_upgrades_preserve_history_defaults_routes_and_opaque_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    migrate(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    let inventory = include_str!("../../../compat/storage/desktop.txt");
    for line in inventory.lines().filter(|line| line.starts_with("ALTER ")) {
        let words: Vec<_> = line.split_ascii_whitespace().collect();
        db.execute_batch(&format!(
            "ALTER TABLE {} DROP COLUMN {}",
            words[2], words[5]
        ))
        .unwrap();
    }
    db.execute_batch(
        "DROP TABLE obligation_state;
         DROP TABLE securevm_placements;
         INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at)
           VALUES ('a','c1','one','i','running','docker','then','then'),
                  ('b','c2','two','i','running','docker','then','then');
         INSERT INTO proxied_copies VALUES (1,'a',1,'then');
         INSERT INTO securevm_sweeps(install_id,swept_at,removed) VALUES ('vm',1,'[\"old\"]');
         INSERT INTO earnings(id,platform,balance,currency,created_at) VALUES (9,'a',0.125,'XMR','then');
         INSERT INTO fleet_devices(name,kind,created_at,updated_at) VALUES ('pi','worker','then','then');
         INSERT INTO credentials VALUES ('a', 'opaque+/==','then');
         INSERT INTO proxies(value,state,created_at,updated_at) VALUES (x'00ff0102',x'800011','then','then');
         INSERT INTO routes VALUES ('a',1,'then');
         INSERT INTO custom_services(slug,value,created_at,updated_at) VALUES ('test',x'0080ff','then','then');",
    ).unwrap();
    drop(db);

    migrate(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    for query in [
        "SELECT count(*)=2 AND count(DISTINCT generation)=2 FROM deployments
         WHERE length(generation)=16 AND generation NOT GLOB '*[^0-9a-f]*'
         AND instances=1 AND custom_image='' AND wallet_address=''",
        "SELECT stopped_by_cap=1 AND stopped_by_owner=0 AND tripped=0 AND acknowledged='' FROM proxied_copies",
        "SELECT done=0 AND owed='[]' AND removed='[\"old\"]' FROM securevm_sweeps",
        "SELECT balance=0.125 AND currency='XMR' AND error_kind='' AND pool_address_hash='' AND fx_rate_usd IS NULL FROM earnings",
        "SELECT api_key_hash='' AND key_confirmed=0 AND egress_ip='' AND api_key_enc='' AND report='' FROM fleet_devices",
        "SELECT count(*)=0 FROM obligation_state",
        "SELECT count(*)=0 FROM securevm_placements",
        "SELECT group_concat(name)= 'id,platform,balance,currency,error,created_at,error_kind,pool_address_hash,fx_rate_usd'
         FROM (SELECT name FROM pragma_table_info('earnings') ORDER BY cid)",
    ] {
        assert!(scalar::<bool>(&db, query), "{query}");
    }
    db.execute_batch(
        "UPDATE securevm_sweeps SET done=1;
         ALTER TABLE securevm_sweeps DROP COLUMN owed;
         UPDATE fleet_devices SET api_key_enc=x'ff001122',report='opaque';
         UPDATE deployments SET custom_image='pinned',instances=3,wallet_address='public' WHERE slug='a';
         INSERT INTO earnings(platform,balance,currency,error_kind,pool_address_hash,fx_rate_usd,created_at)
            VALUES ('b',0.5,'USD','unread','hash',1.25,'later');
         INSERT INTO payouts(platform,amount,currency,paid_on,created_at)
            VALUES ('a',0.25,'XMR','2026-01-01','then');",
    ).unwrap();
    let snapshot = |db: &Connection| {
        [
            "credentials",
            "proxies",
            "custom_services",
            "routes",
            "deployments",
            "earnings",
            "payouts",
            "fleet_devices",
        ]
        .map(|table| rows(db, &format!("SELECT * FROM {table} ORDER BY rowid")))
    };
    let data = snapshot(&db);
    drop(db);
    migrate(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    assert!(scalar::<bool>(
        &db,
        "SELECT done=1 AND owed='[]' FROM securevm_sweeps"
    ));
    assert_eq!(snapshot(&db), data);
    let before = metadata(&db);
    drop(db);
    migrate(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    assert_eq!(metadata(&db), before);
    assert_eq!(snapshot(&db), data);
    assert_eq!(scalar::<i64>(&db, "SELECT max(id) FROM earnings"), 10);
    assert!(scalar::<bool>(
        &db,
        "SELECT typeof(value)='text' AND value='opaque+/==' FROM credentials"
    ));
    assert!(scalar::<bool>(
        &db,
        "SELECT value=x'00ff0102' AND state=x'800011' FROM proxies"
    ));
    assert!(scalar::<bool>(
        &db,
        "SELECT value=x'0080ff' FROM custom_services"
    ));
    assert!(scalar::<bool>(
        &db,
        "SELECT proxy_id=1 FROM routes WHERE slug='a'"
    ));
}

#[test]
fn fleet_prefers_latest_then_highest_id_and_reinstates_uniqueness() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    migrate(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "DROP INDEX idx_fleet_devices_kind_name;
         INSERT INTO fleet_devices(name,kind,endpoint,last_seen,api_key_enc,created_at,updated_at)
         VALUES ('pi','worker','old','01','old','',''),
                ('pi','worker','new','03',x'00ff','',''),
                ('pi','worker','mid','02','mid','',''),
                ('pi','mobile','other','02','other','',''),
                ('pc','worker','first','04','first','',''),
                ('pc','worker','last','04','last','','');",
    )
    .unwrap();
    drop(db);
    for _ in 0..2 {
        migrate(&path).unwrap();
        let db = Connection::open(&path).unwrap();
        assert_eq!(
            scalar::<String>(
                &db,
                "SELECT group_concat(id) FROM (SELECT id FROM fleet_devices ORDER BY id)"
            ),
            "2,4,6"
        );
        assert!(scalar::<bool>(
            &db,
            "SELECT endpoint='new' AND api_key_enc=x'00ff' FROM fleet_devices WHERE id=2"
        ));
        assert_eq!(
            scalar::<i64>(
                &db,
                "SELECT seq FROM sqlite_sequence WHERE name='fleet_devices'"
            ),
            6
        );
        let err = db.execute("INSERT INTO fleet_devices(kind,name,created_at,updated_at) VALUES ('worker','pi','','')", []).unwrap_err();
        assert_eq!(
            err.sqlite_error_code(),
            Some(ErrorCode::ConstraintViolation)
        );
    }
}

#[test]
fn removals_follow_last_lifecycle_event_and_seed_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    migrate(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "DROP TABLE removed_services;
         INSERT INTO credentials VALUES ('only','opaque','then'),('gone','opaque','then');
         INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at)
            VALUES ('live','c','live','i','running','docker','then','then');
         INSERT INTO runtime_events(slug,event,created_at) VALUES
            ('gone','deployed','later'),('gone','removed','then'),('gone','health_down','later'),
            ('live','removed','then'),
            ('back','removed','then'),('back','deployed','later'),
            ('restore','removed','then'),('restore','restored','later'),
            ('copy','removed','then'),('copy','proxied_deployed','later');",
    )
    .unwrap();
    drop(db);
    migrate(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        scalar::<String>(
            &db,
            "SELECT group_concat(slug||'/'||removed_at) FROM removed_services"
        ),
        "gone/then"
    );
    db.execute("DELETE FROM removed_services", []).unwrap();
    drop(db);
    migrate(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        scalar::<i64>(&db, "SELECT count(*) FROM removed_services"),
        0
    );
}

#[test]
fn unsupported_layouts_are_rejected_before_switching_journal_or_writing() {
    let dir = tempfile::tempdir().unwrap();
    let server = dir.path().join("cashpilot.db");
    assert!(matches!(migrate(&server), Err(Error::Unsupported(_))));
    assert!(!server.exists());

    for sql in [
        "PRAGMA user_version=21",
        "PRAGMA application_id=1",
        "CREATE TABLE earnings(platform TEXT,source TEXT,date TEXT,balance REAL)",
        "CREATE TABLE credentials(slug TEXT PRIMARY KEY, value TEXT, updated_at TEXT)",
        "CREATE TABLE squat(x); CREATE INDEX routes ON squat(x)",
        "CREATE VIEW routes AS SELECT 1",
        "CREATE TABLE routes(slug TEXT PRIMARY KEY,proxy_id INTEGER NOT NULL,created_at TEXT NOT NULL);
         CREATE TRIGGER routes AFTER INSERT ON routes BEGIN SELECT 1; END",
    ] {
        let case = tempfile::tempdir().unwrap();
        let path = case.path().join(DATABASE_NAME);
        let db = Connection::open(&path).unwrap();
        db.execute_batch(sql).unwrap();
        drop(db);
        let before = std::fs::read(&path).unwrap();
        let err = migrate(&path).unwrap_err();
        assert!(matches!(err, Error::Unsupported(_)), "{err}");
        if sql.contains("INDEX routes") {
            assert!(err.to_string().contains("routes"));
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn reject_future_columns_or_a_conflicting_fleet_index() {
    for sql in [
        "ALTER TABLE fleet_devices ADD COLUMN future TEXT",
        "DROP INDEX idx_fleet_devices_kind_name;
         CREATE INDEX idx_fleet_devices_kind_name ON fleet_devices(name,kind)",
        "ALTER TABLE earnings DROP COLUMN balance",
        "ALTER TABLE deployments DROP COLUMN generation;
         ALTER TABLE deployments ADD COLUMN generation INTEGER NOT NULL DEFAULT 0",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_NAME);
        migrate(&path).unwrap();
        let db = Connection::open(&path).unwrap();
        db.execute_batch(sql).unwrap();
        let before = metadata(&db);
        drop(db);
        assert!(
            matches!(migrate(&path), Err(Error::Unsupported(_))),
            "{sql}"
        );
        let db = Connection::open(&path).unwrap();
        assert_eq!(metadata(&db), before);
    }
}

#[test]
fn a_non_sqlite_file_is_never_reinitialized() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    let original = [0xAB; 4096];
    std::fs::write(&path, original).unwrap();
    assert!(migrate(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn deployment_checks_are_rejected_before_wal_even_with_comments() {
    for separator in ["", " ", " /* guard */ ", "-- guard\n"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_NAME);
        let sql = include_str!("../src/schema.sql").replacen(
            "generation TEXT NOT NULL DEFAULT ''",
            &format!("generation TEXT NOT NULL DEFAULT '' CHECK{separator}(generation = '')"),
            1,
        );
        let db = Connection::open(&path).unwrap();
        db.execute_batch(&sql).unwrap();
        db.execute_batch(
            "INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at)
             VALUES ('test','id','app','app','stopped','docker','then','then')",
        ).unwrap();
        drop(db);
        let before = std::fs::read(&path).unwrap();
        assert!(
            matches!(migrate(&path), Err(Error::Unsupported(_))),
            "{separator:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let db = Connection::open(&path).unwrap();
        assert_eq!(scalar::<String>(&db, "PRAGMA journal_mode"), "delete");
    }
}

#[test]
fn go_240_fixture_validates_migrates_and_preserves_obligation_clocks_and_late_sweeps() {
    let fixture = include_bytes!("../../../compat/fixtures/desktop-240/cashpilot-desktop.db");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    std::fs::write(&path, fixture).unwrap();

    // Read-only preflight validation accepts the real Go 2.4.0 fixture without modifying it.
    let ro = Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    Store::validate_accounts_readonly(&ro).unwrap();
    drop(ro);
    assert_eq!(std::fs::read(&path).unwrap(), fixture);

    // Migrate under Layout::Accounts and verify both obligation clocks and late sweep survive.
    let store = Store::open_with_accounts(dir.path()).unwrap();
    assert!(store.has_accounts());
    let anchors = rows(
        store.connection(),
        "SELECT slug, rule, account_id, anchor_at, anchor_censored
         FROM obligation_anchors ORDER BY account_id",
    );
    assert_eq!(
        anchors,
        vec![
            vec![
                Value::Text("alpha-service".into()),
                Value::Text("monthly-checkin".into()),
                Value::Text("acct-alpha".into()),
                Value::Text("2026-01-10".into()),
                Value::Integer(0),
            ],
            vec![
                Value::Text("alpha-service".into()),
                Value::Text("monthly-checkin".into()),
                Value::Text("acct-beta".into()),
                Value::Text("2026-02-14".into()),
                Value::Integer(1),
            ],
        ]
    );
    let sweeps = rows(
        store.connection(),
        "SELECT install_id, done, late FROM securevm_sweeps ORDER BY install_id",
    );
    assert_eq!(
        sweeps,
        vec![vec![
            Value::Text("install-240-fixture".into()),
            Value::Integer(1),
            Value::Text(r#"["late-earner"]"#.into()),
        ]]
    );
    let before = metadata(store.connection());
    store.close().unwrap();

    // Reopen is idempotent and preserves schema metadata and rows.
    let reopened = Store::open_with_accounts(dir.path()).unwrap();
    assert_eq!(metadata(reopened.connection()), before);
    assert_eq!(
        rows(
            reopened.connection(),
            "SELECT slug, rule, account_id, anchor_at, anchor_censored
             FROM obligation_anchors ORDER BY account_id",
        ),
        anchors
    );
    assert_eq!(
        rows(
            reopened.connection(),
            "SELECT install_id, done, late FROM securevm_sweeps ORDER BY install_id",
        ),
        sweeps
    );
    reopened.close().unwrap();
}

#[test]
fn go_240_mutated_obligation_anchors_and_late_sweep_are_refused() {
    let fixture = include_bytes!("../../../compat/fixtures/desktop-240/cashpilot-desktop.db");

    // L2: Unmutated control so reverting the 2.4.0 schema fix makes this test go red
    // instead of passing vacuously when everything is refused.
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_NAME);
        std::fs::write(&path, fixture).unwrap();
        let ro = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        Store::validate_accounts_readonly(&ro)
            .expect("unmutated Go 2.4.0 fixture control must pass readonly validation");
        drop(ro);
        Store::open_with_accounts(dir.path())
            .expect("unmutated Go 2.4.0 fixture control must pass open_with_accounts")
            .close()
            .unwrap();
    }

    let mutations = [
        (
            "extra_column",
            "ALTER TABLE obligation_anchors ADD COLUMN extra TEXT",
        ),
        (
            "wrong_type",
            "DROP TABLE obligation_anchors;
             CREATE TABLE obligation_anchors (
                 slug TEXT NOT NULL,
                 rule TEXT NOT NULL,
                 account_id TEXT NOT NULL,
                 anchor_at TEXT,
                 anchor_censored TEXT NOT NULL DEFAULT '0',
                 updated_at TEXT NOT NULL DEFAULT (datetime('now')),
                 PRIMARY KEY (slug, rule, account_id)
             );",
        ),
        (
            "missing_pk",
            "DROP TABLE obligation_anchors;
             CREATE TABLE obligation_anchors (
                 slug TEXT NOT NULL,
                 rule TEXT NOT NULL,
                 account_id TEXT NOT NULL,
                 anchor_at TEXT,
                 anchor_censored INTEGER NOT NULL DEFAULT 0,
                 updated_at TEXT NOT NULL DEFAULT (datetime('now'))
             );",
        ),
        (
            "extra_index",
            "CREATE INDEX idx_obligation_anchors_extra ON obligation_anchors(slug);",
        ),
        (
            "late_wrong_type",
            "ALTER TABLE securevm_sweeps DROP COLUMN late;
             ALTER TABLE securevm_sweeps ADD COLUMN late INTEGER NOT NULL DEFAULT 0;",
        ),
        (
            "late_wrong_default",
            "ALTER TABLE securevm_sweeps DROP COLUMN late;
             ALTER TABLE securevm_sweeps ADD COLUMN late TEXT NOT NULL DEFAULT '';",
        ),
    ];

    for (label, sql) in mutations {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_NAME);
        std::fs::write(&path, fixture).unwrap();
        let db = Connection::open(&path).unwrap();
        assert_eq!(
            scalar::<String>(&db, "PRAGMA journal_mode=DELETE"),
            "delete"
        );
        db.execute_batch(sql).unwrap();
        drop(db);

        let before = std::fs::read(&path).unwrap();
        let ro = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        assert!(
            matches!(
                Store::validate_accounts_readonly(&ro),
                Err(Error::Unsupported(_))
            ),
            "readonly validation must refuse mutation {label}"
        );
        drop(ro);
        assert!(
            matches!(
                Store::open_with_accounts(dir.path()),
                Err(Error::Unsupported(_))
            ),
            "open_with_accounts must refuse mutation {label}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "refused mutation {label} must not modify database bytes"
        );
    }
}

/// The migrated-install check (`..._allowing_additive_columns`) accepts only plain
/// columns appended by `ALTER TABLE ... ADD COLUMN`. A redefined table (columns,
/// types, constraints, `CHECK`, `REFERENCES`, `STRICT`), a constrained appended column,
/// a missing table and an empty schema are all refused.
#[test]
fn r10d_migrated_check_accepts_only_plain_appended_columns() {
    // Returns (strict ok, lax ok) for a full Desktop database after `mutation`.
    let check = |mutation: &str| -> (bool, bool) {
        let dir = tempfile::tempdir().unwrap();
        drop(Store::open_with_accounts(dir.path()).unwrap());
        let db = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
        db.execute_batch(mutation).unwrap();
        (
            Store::validate_accounts_readonly(&db).is_ok(),
            Store::validate_accounts_readonly_allowing_additive_columns(&db).is_ok(),
        )
    };

    assert_eq!(check(""), (true, true), "untouched database");
    assert_eq!(
        check("ALTER TABLE credentials ADD COLUMN future_note TEXT DEFAULT '';"),
        (false, true),
        "a plain appended column is the one change the migrated check accepts"
    );
    assert_eq!(
        check(
            "ALTER TABLE credentials ADD COLUMN a INTEGER; ALTER TABLE credentials ADD COLUMN b TEXT NOT NULL DEFAULT 'x';"
        ),
        (false, true),
        "several plain appended columns"
    );
    for (label, mutation) in [
        (
            "appended REFERENCES",
            "ALTER TABLE credentials ADD COLUMN e INTEGER REFERENCES earnings ON DELETE CASCADE;",
        ),
        (
            "appended CHECK",
            "ALTER TABLE credentials ADD COLUMN c INTEGER CHECK (c > 0);",
        ),
        (
            "appended COLLATE",
            "ALTER TABLE credentials ADD COLUMN n TEXT COLLATE NOCASE;",
        ),
        (
            "appended generated column",
            "ALTER TABLE credentials ADD COLUMN g INTEGER AS (1) VIRTUAL;",
        ),
        (
            "redefined with one column",
            "DROP TABLE credentials; CREATE TABLE credentials (x TEXT);",
        ),
        (
            "redefined with REFERENCES",
            "DROP TABLE credentials; CREATE TABLE credentials (x TEXT REFERENCES earnings ON DELETE CASCADE);",
        ),
        (
            "redefined with CHECK and STRICT",
            "DROP TABLE credentials; CREATE TABLE credentials (x TEXT CHECK (0)) STRICT;",
        ),
        ("missing table", "DROP TABLE credentials;"),
    ] {
        let (strict, lax) = check(mutation);
        assert!(!lax, "{label}: the migrated check must refuse it");
        if label == "missing table" {
            assert!(
                strict,
                "{label}: the fresh-install check accepts a missing table"
            );
        }
    }

    // An empty schema passes the fresh-install check but not the migrated one.
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
    db.execute_batch("PRAGMA user_version = 0;").unwrap();
    assert!(Store::validate_accounts_readonly(&db).is_ok());
    assert!(Store::validate_accounts_readonly_allowing_additive_columns(&db).is_err());
}

/// The migrated-install check needs every column the migration added (a missing
/// `securevm_sweeps.late` is not that install's file), reads the appended SQL
/// structurally (a quoted `'CHECK'` default or a quoted `"unique"` name is not a
/// constraint), and accepts a column SQLite placed before the table constraints while
/// refusing a changed primary key.
#[test]
fn r11_migrated_check_needs_every_column_and_reads_sql_structurally() {
    let check = |mutation: &str| -> (bool, bool) {
        let dir = tempfile::tempdir().unwrap();
        drop(Store::open_with_accounts(dir.path()).unwrap());
        let db = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
        db.execute_batch(mutation).unwrap();
        (
            Store::validate_accounts_readonly(&db).is_ok(),
            Store::validate_accounts_readonly_allowing_additive_columns(&db).is_ok(),
        )
    };

    assert_eq!(
        check("ALTER TABLE securevm_sweeps DROP COLUMN late;"),
        (true, false),
        "a migrated install lacking a column the migration adds is refused"
    );
    for (label, mutation) in [
        (
            "quoted CHECK default",
            "ALTER TABLE credentials ADD COLUMN future_note TEXT DEFAULT 'CHECK';",
        ),
        (
            "quoted AS default",
            "ALTER TABLE credentials ADD COLUMN future_kind TEXT NOT NULL DEFAULT 'AS';",
        ),
        (
            "quoted identifier",
            r#"ALTER TABLE credentials ADD COLUMN "unique" TEXT;"#,
        ),
        (
            "column before the table PRIMARY KEY",
            "ALTER TABLE obligation_anchors ADD COLUMN future_note TEXT;",
        ),
        (
            "two columns before the table PRIMARY KEY",
            "ALTER TABLE obligation_anchors ADD COLUMN a TEXT; ALTER TABLE obligation_anchors ADD COLUMN b INTEGER NOT NULL DEFAULT 0;",
        ),
    ] {
        assert_eq!(check(mutation), (false, true), "{label} must be accepted");
    }
    for (label, mutation) in [
        (
            "real CHECK after a quoted default",
            "ALTER TABLE credentials ADD COLUMN c INTEGER DEFAULT 'x' CHECK (c > 0);",
        ),
        (
            "changed primary key with an extra column",
            "DROP TABLE obligation_anchors;
             CREATE TABLE obligation_anchors (
                 slug TEXT NOT NULL, rule TEXT NOT NULL, account_id TEXT NOT NULL,
                 anchor_at TEXT, anchor_censored INTEGER NOT NULL DEFAULT 0,
                 updated_at TEXT NOT NULL DEFAULT (datetime('now')), future_note TEXT,
                 PRIMARY KEY (slug, rule)
             );",
        ),
    ] {
        assert!(!check(mutation).1, "{label} must be refused");
    }
}

/// A migrated install from before `securevm_placements.instance_id` existed lacks that
/// column until its next writable open. Both checks accept exactly that text, and only
/// that text; the other checks on the file stay as strict.
#[test]
fn a_migrated_install_may_still_await_the_placement_instance_column() {
    const AWAITS: &str = "ALTER TABLE securevm_placements DROP COLUMN instance_id;";
    // A column an old install got from ALTER TABLE is not where a new file has it.
    const REORDERED: &str = "ALTER TABLE deployments DROP COLUMN custom_image;
         ALTER TABLE deployments ADD COLUMN custom_image TEXT NOT NULL DEFAULT '';";
    let check = |mutation: &str| -> (bool, bool) {
        let dir = tempfile::tempdir().unwrap();
        drop(Store::open_with_accounts(dir.path()).unwrap());
        let db = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
        db.execute_batch(mutation).unwrap();
        (
            Store::validate_accounts_readonly(&db).is_ok(),
            Store::validate_accounts_readonly_allowing_additive_columns(&db).is_ok(),
        )
    };
    assert_eq!(check(REORDERED), (true, true), "control: reordered column");
    assert_eq!(check(AWAITS), (true, true));
    assert_eq!(check(&format!("{AWAITS}{REORDERED}")), (true, true));
    assert_eq!(
        check(&format!(
            "{AWAITS}ALTER TABLE credentials ADD COLUMN future_note TEXT;"
        )),
        (false, true),
        "beside a plain appended column"
    );
    for (label, mutation) in [
        (
            "another column on the same table",
            "ALTER TABLE securevm_placements ADD COLUMN other TEXT;",
        ),
        (
            "the column with another default",
            "ALTER TABLE securevm_placements ADD COLUMN instance_id TEXT NOT NULL DEFAULT 'x';",
        ),
        (
            "a second missing column on the same table",
            "ALTER TABLE securevm_placements DROP COLUMN container_id;",
        ),
        (
            "the state check removed",
            "DROP TABLE securevm_placements;
             CREATE TABLE securevm_placements (
                 slug TEXT PRIMARY KEY, state TEXT NOT NULL, install_id TEXT NOT NULL,
                 sent_at INTEGER, container_id TEXT NOT NULL DEFAULT '',
                 updated_at TEXT NOT NULL DEFAULT (datetime('now'))
             );",
        ),
        (
            "a missing column on another table",
            "ALTER TABLE securevm_sweeps DROP COLUMN late;",
        ),
        (
            "a constrained column on another table",
            "ALTER TABLE credentials ADD COLUMN c INTEGER CHECK (c > 0);",
        ),
        ("a missing table", "DROP TABLE credentials;"),
    ] {
        let (_, migrated) = check(&format!("{AWAITS}{mutation}"));
        assert!(!migrated, "{label} must be refused");
    }

    // The next writable open adds the column.
    let dir = tempfile::tempdir().unwrap();
    drop(Store::open_with_accounts(dir.path()).unwrap());
    let path = dir.path().join(DATABASE_NAME);
    Connection::open(&path)
        .unwrap()
        .execute_batch(AWAITS)
        .unwrap();
    drop(Store::open_with_accounts(dir.path()).unwrap());
    let added: bool = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('securevm_placements')
             WHERE name='instance_id' AND dflt_value='''default''')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(added);
}

/// CodeRabbit #1434 schema.rs:436: SQLite keeps the line break after a `--` comment
/// in an appended column's text. The validator must still see a `CHECK` on the next
/// line (created here through SQLite itself), while a comment before a plain `DEFAULT`
/// stays accepted.
#[test]
fn r16_a_check_after_a_line_comment_is_still_a_constraint() {
    let lax = |mutation: &str| -> bool {
        let dir = tempfile::tempdir().unwrap();
        drop(Store::open_with_accounts(dir.path()).unwrap());
        let db = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
        db.execute_batch(mutation).unwrap();
        Store::validate_accounts_readonly_allowing_additive_columns(&db).is_ok()
    };
    assert!(
        !lax("ALTER TABLE credentials ADD COLUMN c INTEGER -- a note\n CHECK (c > 0);"),
        "a CHECK after a line comment must be refused"
    );
    assert!(
        !lax("ALTER TABLE credentials ADD COLUMN u TEXT -- it's\n COLLATE NOCASE;"),
        "a quote in the comment must not hide the COLLATE after it"
    );
    assert!(
        lax("ALTER TABLE credentials ADD COLUMN d INTEGER -- a note\n DEFAULT 0;"),
        "a plain column with a comment is still accepted"
    );
}

/// The pinned Go 2.3 baseline (compat/storage/desktop.txt), as Go creates it.
fn go_230_baseline(path: &std::path::Path, edit: impl Fn(&str) -> String) {
    let db = Connection::open(path).unwrap();
    let inventory = include_str!("../../../compat/storage/desktop.txt");
    for line in inventory.lines().filter(|line| line.starts_with("CREATE ")) {
        db.execute_batch(&edit(line)).unwrap();
    }
    for line in inventory.lines().filter(|line| line.starts_with("ALTER ")) {
        // Redundant where the CREATE already has the column, as in Go.
        let _ = db.execute_batch(line);
    }
    db.execute_batch(
        "INSERT INTO securevm_placements(slug,state,install_id,sent_at,container_id)
         VALUES ('x','placed','vm-1',7,'c1')",
    )
    .unwrap();
}

#[test]
fn go_230_placements_read_the_default_instance_after_migration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    go_230_baseline(&path, str::to_owned);
    let db = Connection::open(&path).unwrap();
    assert!(
        !scalar::<String>(
            &db,
            "SELECT sql FROM sqlite_schema WHERE name='securevm_placements'"
        )
        .contains("instance_id")
    );
    drop(db);

    migrate(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        rows(
            &db,
            "SELECT slug,state,install_id,sent_at,container_id,instance_id FROM securevm_placements"
        ),
        vec![vec![
            Value::Text("x".into()),
            Value::Text("placed".into()),
            Value::Text("vm-1".into()),
            Value::Integer(7),
            Value::Text("c1".into()),
            Value::Text("default".into()),
        ]]
    );
    // Go names its columns (internal/store/securevm_placements.go:49), so a
    // downgraded Go still writes, and its rows read `default` too.
    db.execute_batch(
        "INSERT INTO securevm_placements (slug, state, install_id, sent_at, container_id, updated_at)
         VALUES ('y', 'deploying', 'vm-1', NULL, '', datetime('now'))",
    )
    .unwrap();
    assert_eq!(
        scalar::<String>(
            &db,
            "SELECT instance_id FROM securevm_placements WHERE slug='y'"
        ),
        "default"
    );
    let before = metadata(&db);
    drop(db);
    migrate(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    assert_eq!(metadata(&db), before);
}

#[test]
fn go_230_placements_with_a_changed_check_are_still_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    go_230_baseline(&path, |line| {
        line.replace("'placed', 'removing')", "'placed', 'removing', 'gone')")
    });
    let db = Connection::open(&path).unwrap();
    assert!(
        scalar::<String>(
            &db,
            "SELECT sql FROM sqlite_schema WHERE name='securevm_placements'"
        )
        .contains("'gone'")
    );
    let before = metadata(&db);
    drop(db);
    assert!(matches!(migrate(&path), Err(Error::Unsupported(_))));
    let db = Connection::open(&path).unwrap();
    assert_eq!(metadata(&db), before);
}

/// Everything a writable open may not touch unless the database says it needs work.
fn shape_and_rows(db: &Connection) -> Vec<Vec<Vec<Value>>> {
    [
        "SELECT type,name,sql FROM sqlite_schema ORDER BY type,name",
        "SELECT * FROM fleet_devices ORDER BY id",
        "SELECT slug,status FROM deployments ORDER BY slug",
    ]
    .iter()
    .map(|sql| rows(db, sql))
    .collect()
}

/// For every object and every column, "nothing to do" must mean that a writable open
/// really creates, changes and deletes nothing, and anything missing must be found.
#[test]
fn a_database_is_current_exactly_when_a_writable_open_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let template = dir.path().join("template");
    let store = Store::open_with_accounts(&template).unwrap();
    store
        .connection()
        .execute_batch(
            "INSERT INTO fleet_devices(kind,name,created_at,updated_at) VALUES ('worker','a','then','then');
             INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at)
               VALUES ('new','c','n','i','running','docker','then','then');",
        )
        .unwrap();
    let mut changes: Vec<(String, bool)> = vec![("SELECT 1".to_owned(), false)];
    for row in rows(
        store.connection(),
        "SELECT type,name FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'",
    ) {
        let [Value::Text(kind), Value::Text(name)] = &row[..] else {
            panic!("{row:?}")
        };
        // These two are read below, and every open without them fails or is new.
        if name != "fleet_devices" && name != "deployments" {
            changes.push((format!("DROP {kind} {name}"), true));
        }
    }
    for (table, column) in [
        ("securevm_placements", "instance_id"),
        ("securevm_sweeps", "late"),
        ("securevm_sweeps", "owed"),
        ("earnings", "account_id"),
        ("earnings", "fx_rate_usd"),
        ("fleet_devices", "report"),
        ("deployments", "generation"),
        ("proxied_copies", "tripped"),
    ] {
        changes.push((format!("ALTER TABLE {table} DROP COLUMN {column}"), true));
    }
    changes.push((
        "DROP INDEX idx_fleet_devices_kind_name;
         INSERT INTO fleet_devices(kind,name,created_at,updated_at) VALUES ('worker','a','then','then')"
            .to_owned(),
        true,
    ));
    store.close().unwrap();
    // The 27 + 11 objects of the inventory and 3 account tables, without the two above.
    assert_eq!(changes.len(), 1 + (27 + 11 + 3 - 2) + 8 + 1);

    let (dir, template, changes) = (dir.path(), &template, &changes);
    std::thread::scope(|scope| {
        for worker in 0..8 {
            scope.spawn(move || {
                for (i, (sql, pending)) in changes.iter().enumerate().skip(worker).step_by(8) {
                    let data = dir.join(i.to_string());
                    std::fs::create_dir(&data).unwrap();
                    std::fs::copy(template.join(DATABASE_NAME), data.join(DATABASE_NAME)).unwrap();
                    let db = Connection::open(data.join(DATABASE_NAME)).unwrap();
                    db.execute_batch(sql).unwrap();
                    let before = shape_and_rows(&db);
                    let work = Store::accounts_schema_work(&db).unwrap();
                    assert_eq!(
                        matches!(work, SchemaWork::Pending(_)),
                        *pending,
                        "{sql}: {work:?}"
                    );

                    let opened = Store::open_current_accounts(&data);
                    if *pending {
                        let Err(Error::UpgradeNeeded(why)) = opened else {
                            panic!("{sql} was opened")
                        };
                        assert_eq!(work, SchemaWork::Pending(why));
                        assert_eq!(
                            shape_and_rows(&db),
                            before,
                            "{sql}: a refused open changed data"
                        );
                        Store::open_with_accounts(&data).unwrap().close().unwrap();
                        assert_ne!(shape_and_rows(&db), before, "{sql}");
                        assert_eq!(
                            Store::accounts_schema_work(&db).unwrap(),
                            SchemaWork::Current
                        );
                    } else {
                        assert_eq!(work, SchemaWork::Current);
                        opened.unwrap().close().unwrap();
                        assert_eq!(shape_and_rows(&db), before, "{sql}");
                        // The blank generation is filled, and that alone never asks for an upgrade.
                        assert_eq!(
                            scalar::<i64>(&db, "SELECT length(generation) FROM deployments"),
                            16
                        );
                    }
                }
            });
        }
    });
}

#[test]
fn a_new_database_is_created_and_an_emptied_removal_list_stays_empty() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join(DATABASE_NAME), b"").unwrap();
    let db = Connection::open(data.join(DATABASE_NAME)).unwrap();
    assert_eq!(Store::accounts_schema_work(&db).unwrap(), SchemaWork::New);
    Store::open_current_accounts(&data)
        .unwrap()
        .close()
        .unwrap();

    db.execute_batch(
        "INSERT INTO runtime_events(slug,event,created_at) VALUES ('gone','removed','then')",
    )
    .unwrap();
    assert_eq!(
        Store::accounts_schema_work(&db).unwrap(),
        SchemaWork::Current
    );
    Store::open_current_accounts(&data)
        .unwrap()
        .close()
        .unwrap();
    assert_eq!(
        scalar::<i64>(&db, "SELECT count(*) FROM removed_services"),
        0
    );
}

#[test]
fn a_migration_checks_its_input_before_the_first_change() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    Store::open(data).unwrap().close().unwrap();
    let db = Connection::open(data.join(DATABASE_NAME)).unwrap();
    db.execute_batch("PRAGMA journal_mode=DELETE; DROP TABLE removed_services;")
        .unwrap();
    db.busy_timeout(std::time::Duration::ZERO).unwrap();
    let schema = |db: &Connection| rows(db, "SELECT type,name,sql FROM sqlite_schema");
    let before = schema(&db);

    // An error from the check leaves everything as it was, and nobody can write meanwhile.
    let refused = Store::migrate_accounts(
        data,
        |conn| {
            assert_eq!(scalar::<String>(conn, "PRAGMA journal_mode"), "delete");
            Ok(())
        },
        |tx| {
            assert_eq!(schema(tx), before, "the check runs before the first change");
            let blocked = db.execute("INSERT INTO routes VALUES('a',1,'then')", []);
            assert_eq!(
                blocked.unwrap_err().sqlite_error_code(),
                Some(ErrorCode::DatabaseBusy)
            );
            Err(Error::Unsupported("other input".into()))
        },
        |_| panic!("nothing may be committed"),
    );
    assert!(matches!(refused, Err(Error::Unsupported(why)) if why == "other input"));
    assert_eq!(schema(&db), before);

    let mut checked = false;
    Store::migrate_accounts(
        data,
        |_| Ok(()),
        |_| {
            checked = true;
            Ok(())
        },
        |tx| {
            assert_eq!(Store::accounts_schema_work(tx)?, SchemaWork::Current);
            Ok(())
        },
    )
    .unwrap();
    assert!(checked);
    assert_eq!(
        Store::accounts_schema_work(&db).unwrap(),
        SchemaWork::Current
    );
}

/// The first look finds nothing to do, and the need appears while the open waits.
#[test]
fn an_upgrade_that_becomes_needed_while_waiting_for_the_lock_is_still_refused() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_owned();
    Store::open_with_accounts(&data).unwrap().close().unwrap();
    let peer = Connection::open(data.join(DATABASE_NAME)).unwrap();
    peer.execute_batch("BEGIN IMMEDIATE; DROP INDEX idx_payouts_platform;")
        .unwrap();
    let waiting = std::thread::spawn(move || Store::open_current_accounts(&data).map(drop));
    std::thread::sleep(std::time::Duration::from_millis(600));
    assert!(!waiting.is_finished(), "the open waits for the writer lock");
    peer.execute_batch("COMMIT").unwrap();
    let result = waiting.join().unwrap();
    assert!(matches!(result, Err(Error::UpgradeNeeded(_))), "{result:?}");
    assert_eq!(
        scalar::<i64>(
            &peer,
            "SELECT count(*) FROM sqlite_schema WHERE name='idx_payouts_platform'"
        ),
        0
    );
}
