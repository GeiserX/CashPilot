use cashpilot_account_schema::{Error, upgrade};
use cashpilot_store_server::{CredentialMigration, SCHEMA_VERSION, migrate};
use rusqlite::{Connection, types::FromSql};
use tempfile::{TempDir, tempdir};

fn read<T: FromSql>(db: &Connection, sql: &str) -> T {
    db.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn server() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("synthetic.db");
    migrate(&path, CredentialMigration::SkipForCompatibility).unwrap();
    let db = Connection::open(path).unwrap();
    assert_eq!(read::<i32>(&db, "PRAGMA user_version"), 21);
    (dir, db)
}

fn schema(db: &Connection) -> String {
    read(
        db,
        "SELECT group_concat(sql, char(10) ORDER BY type,name) FROM sqlite_schema",
    )
}

#[test]
fn preserves_every_legacy_cell_and_registers_each_stream_once() {
    let (_dir, mut db) = server();
    db.execute_batch(
        "INSERT INTO earnings(id,platform,balance,currency,date,fx_rate_usd,source,
                              created_at,earned,payout_address,daily_low) VALUES
           (7,'pool',10.5,'XMR','2026-01-01',200,'server','original',20,'address',8.25),
           (21,'pool',1,'XMR','2026-01-02',NULL,'server','settled',21,'',0),
           (42,'pool',1,'XMR','2026-01-02',NULL,'desk','import',NULL,NULL,NULL),
           (99,'other',1,'USD','2026-01-02',1,'desk','other',NULL,NULL,NULL);
         CREATE INDEX keep_me ON earnings(currency);
         CREATE TEMP TABLE original AS SELECT * FROM earnings;",
    )
    .unwrap();
    upgrade(&mut db).unwrap();
    assert_eq!(read::<i32>(&db, "PRAGMA user_version"), 22);
    assert_eq!(
        read::<i64>(&db, "SELECT seq FROM sqlite_sequence WHERE name='earnings'"),
        99
    );
    assert_eq!(read::<i64>(&db, "SELECT count(*) FROM earnings"), 4);
    assert!(read::<bool>(
        &db,
        "SELECT NOT EXISTS (SELECT * FROM original EXCEPT
           SELECT id,platform,balance,currency,date,fx_rate_usd,source,created_at,
                  earned,payout_address,daily_low FROM earnings)"
    ));
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT count(*) FROM source_accounts WHERE account_id='' AND retired=0
           AND length(id)=32 AND id NOT GLOB '*[^0-9a-f]*'"
        ),
        3
    );
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT count(*) FROM earnings JOIN source_accounts USING(platform,source,account_id)
         WHERE account_id=''"
        ),
        4
    );
    assert_eq!(read::<i64>(&db, "SELECT count(*) FROM account_rules"), 0);
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT count(*) FROM pragma_index_list('earnings')
         WHERE name IN ('keep_me','idx_earnings_created','idx_earnings_date')"
        ),
        3
    );
    assert_eq!(read::<String>(&db, "PRAGMA integrity_check"), "ok");
}

#[test]
fn candidate_columns_keys_and_triggers_match_the_upgrade_layout() {
    let (_dir, mut db) = server();
    upgrade(&mut db).unwrap();
    // Ordered name, affinity, NOT NULL, primary-key position and default.
    for (table, expected) in [
        (
            "source_accounts",
            "id TEXT 1 1 lower(hex(randomblob(16))),platform TEXT 1 0 -,source TEXT 1 0 -,account_id TEXT 1 0 -,retired INTEGER 1 0 0",
        ),
        (
            "node_sources",
            "platform TEXT 1 1 -,worker_id INTEGER 1 2 -,account_id TEXT 1 3 -,node TEXT 1 4 -",
        ),
        (
            "account_rules",
            "stream TEXT 1 1 -,effective TEXT 1 2 -,canonical TEXT 1 0 -",
        ),
        (
            "collector_accounts",
            "platform TEXT 0 1 -,account_id TEXT 1 0 -,setting TEXT 1 0 -",
        ),
        ("earnings", "account_id TEXT 1 0 ''"),
    ] {
        let actual: String = db
            .query_row(
                "SELECT group_concat(printf('%s %s %d %d %s',name,type,[notnull],pk,
                                        coalesce(dflt_value,'-')) ORDER BY cid)
             FROM pragma_table_info(?1) WHERE ?1<>'earnings' OR name='account_id'",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(actual, expected, "{table}");
    }
    assert!(read::<bool>(
        &db,
        "SELECT [unique]=1 AND partial=0 FROM pragma_index_list('earnings')
         WHERE name='idx_earnings_platform_source_date'"
    ));
    assert_eq!(
        read::<String>(
            &db,
            "SELECT group_concat(name ORDER BY seqno)
         FROM pragma_index_info('idx_earnings_platform_source_date')"
        ),
        "platform,source,account_id,date"
    );
    assert_eq!(
        read::<String>(
            &db,
            "SELECT group_concat(name ORDER BY name) FROM sqlite_schema
         WHERE type='trigger' AND tbl_name IN ('config','collector_accounts','earnings')"
        ),
        "register_earning_account,retire_collector,rotate_collector_DELETE,rotate_collector_UPDATE,rotate_collector_insert"
    );
}

#[test]
fn interrupted_column_addition_keeps_local_ids_and_owner_state_across_replay() {
    let (_dir, mut db) = server();
    db.execute_batch(
        "ALTER TABLE earnings ADD COLUMN account_id TEXT NOT NULL DEFAULT '';
         CREATE UNIQUE INDEX idx_earnings_platform_date ON earnings(platform,date);
         INSERT INTO earnings(platform,balance,date,source,account_id)
         VALUES ('pool',1,'2026-01-01','desk','11111111-1111-4111-8111-111111111111');",
    )
    .unwrap();
    upgrade(&mut db).unwrap();
    db.execute_batch(
        "INSERT INTO earnings(platform,balance,date,source,account_id) VALUES
           ('pool',1,'2026-01-01','desk','22222222-2222-4222-8222-222222222222'),
           ('pool',1,'2026-01-01','server','11111111-1111-4111-8111-111111111111');
         INSERT INTO earnings(platform,balance,date) VALUES ('pool',1,'2026-01-01');",
    )
    .unwrap();
    assert_eq!(
        read::<i64>(&db, "SELECT count(DISTINCT id) FROM source_accounts"),
        4
    );
    assert_eq!(read::<i64>(&db, "SELECT count(*) FROM account_rules"), 0);
    assert!(
        db.execute(
            "INSERT INTO earnings(platform,balance,date) VALUES ('pool',2,'2026-01-01')",
            []
        )
        .is_err()
    );
    assert!(
        db.execute(
            "INSERT INTO source_accounts(platform,source,account_id) VALUES ('pool','server','')",
            []
        )
        .is_err()
    );
    db.execute_batch(
        "UPDATE source_accounts SET retired=1 WHERE source='server' AND account_id<>'';
         INSERT INTO account_rules SELECT id,'2026-02-01','owner-choice' FROM source_accounts
             WHERE source='desk';
         INSERT INTO node_sources VALUES ('pool',3,'local','node');
         INSERT INTO collector_accounts VALUES ('pool','new','setting');
         CREATE TEMP TABLE streams AS SELECT * FROM source_accounts;",
    )
    .unwrap();
    let before = schema(&db);
    let changes = db.total_changes();
    upgrade(&mut db).unwrap();
    assert_eq!(schema(&db), before);
    assert_eq!(db.total_changes(), changes);
    assert!(read::<bool>(
        &db,
        "SELECT NOT EXISTS (SELECT * FROM streams EXCEPT SELECT * FROM source_accounts)"
    ));
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT count(*) FROM account_rules JOIN source_accounts ON stream=id
         WHERE canonical='owner-choice' AND effective='2026-02-01'"
        ),
        2
    );
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT count(*) FROM earnings JOIN source_accounts USING(platform,source,account_id)"
        ),
        4
    );
}

#[test]
fn config_changes_retire_only_the_matching_server_stream() {
    let (_dir, mut db) = server();
    upgrade(&mut db).unwrap();
    db.execute_batch(
        "INSERT INTO earnings(platform,balance,date,source,account_id) VALUES
           ('pool',1,'2026-01-01','server','a'), ('pool',2,'2026-01-01','desk','a'),
           ('pool',3,'2026-01-01','server','b'), ('other',4,'2026-01-01','server','a');
         INSERT INTO config(key,value) VALUES ('setting','first');
         INSERT INTO collector_accounts VALUES ('pool','a','setting');
         UPDATE config SET value='first' WHERE key='setting';",
    )
    .unwrap();
    assert_eq!(
        read::<i64>(&db, "SELECT count(*) FROM collector_accounts"),
        1
    );
    db.execute_batch(
        "UPDATE config SET value='second' WHERE key='setting';
         INSERT INTO collector_accounts VALUES ('pool','b','setting');
         DELETE FROM config WHERE key='setting';
         INSERT INTO collector_accounts VALUES ('other','a','setting');
         INSERT INTO config(key,value) VALUES ('setting','third');",
    )
    .unwrap();
    assert_eq!(
        read::<i64>(&db, "SELECT count(*) FROM collector_accounts"),
        0
    );
    assert_eq!(
        read::<i64>(&db, "SELECT count(*) FROM source_accounts WHERE retired=1"),
        3
    );
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT retired FROM source_accounts WHERE source='desk'"
        ),
        0
    );
    assert_eq!(read::<f64>(&db, "SELECT sum(balance) FROM earnings"), 10.0);
}

#[test]
fn duplicate_history_aborts_without_deduplication_or_partial_ddl() {
    let (_dir, mut db) = server();
    db.execute_batch(
        "DROP INDEX idx_earnings_platform_source_date;
         INSERT INTO earnings(id,platform,balance,date) VALUES
           (1,'pool',10,'2026-01-01'), (2,'pool',5,'2026-01-01');",
    )
    .unwrap();
    let before = schema(&db);
    assert!(matches!(upgrade(&mut db), Err(Error::Sqlite(_))));
    assert!(db.is_autocommit());
    assert_eq!(read::<i32>(&db, "PRAGMA user_version"), 21);
    assert_eq!(schema(&db), before);
    assert_eq!(
        read::<String>(&db, "SELECT group_concat(id ORDER BY id) FROM earnings"),
        "1,2"
    );
}

#[test]
fn late_trigger_collision_restores_old_index_and_allows_retry() {
    let (_dir, mut db) = server();
    db.execute_batch(
        "CREATE TRIGGER rotate_collector_delete AFTER DELETE ON config BEGIN SELECT 1; END;
         INSERT INTO earnings(platform,balance,date) VALUES ('pool',1,'2026-01-01');",
    )
    .unwrap();
    let before = schema(&db);
    assert!(matches!(upgrade(&mut db), Err(Error::IncompatibleSchema)));
    assert_eq!(read::<i32>(&db, "PRAGMA user_version"), 21);
    assert_eq!(schema(&db), before);
    db.execute_batch("DROP TRIGGER rotate_collector_delete;")
        .unwrap();
    upgrade(&mut db).unwrap();
    assert_eq!(read::<i64>(&db, "SELECT count(*) FROM source_accounts"), 1);
}

#[test]
fn a_later_server_database_keeps_its_version() {
    let (_dir, mut db) = server();
    upgrade(&mut db).unwrap();
    let before = schema(&db);
    for version in 23..=SCHEMA_VERSION {
        db.pragma_update(None, "user_version", version).unwrap();
        upgrade(&mut db).unwrap();
        assert_eq!(read::<i32>(&db, "PRAGMA user_version"), version);
        assert_eq!(schema(&db), before);
    }
}

#[test]
fn refuses_unrelated_versions_and_wrong_layouts() {
    let (_dir, mut db) = server();
    let before = schema(&db);
    for version in [-1, 0, 20, SCHEMA_VERSION + 1] {
        db.pragma_update(None, "user_version", version).unwrap();
        assert!(matches!(upgrade(&mut db), Err(Error::UnsupportedVersion(v)) if v==version));
        assert_eq!(read::<i32>(&db, "PRAGMA user_version"), version);
        assert_eq!(schema(&db), before);
    }
    db.execute_batch("PRAGMA user_version=21; ALTER TABLE earnings ADD COLUMN account_id TEXT;")
        .unwrap();
    let before = schema(&db);
    assert!(matches!(upgrade(&mut db), Err(Error::IncompatibleSchema)));
    assert_eq!(read::<i32>(&db, "PRAGMA user_version"), 21);
    assert_eq!(schema(&db), before);
    let mut unrelated = Connection::open_in_memory().unwrap();
    unrelated.execute_batch("PRAGMA user_version=21;").unwrap();
    assert!(matches!(
        upgrade(&mut unrelated),
        Err(Error::IncompatibleSchema)
    ));
}

#[test]
fn repairs_a_partial_index_and_rolls_back_registrations_with_the_writer() {
    let (_dir, mut db) = server();
    upgrade(&mut db).unwrap();
    db.execute_batch(
        "DROP INDEX idx_earnings_platform_source_date;
         CREATE UNIQUE INDEX idx_earnings_platform_source_date
             ON earnings(platform,source,account_id,date) WHERE account_id<>'';",
    )
    .unwrap();
    upgrade(&mut db).unwrap();
    let tx = db.transaction().unwrap();
    tx.execute_batch(
        "INSERT INTO earnings(platform,balance,date) VALUES ('pool',1,'2026-01-01')
         ON CONFLICT(platform,source,account_id,date) DO UPDATE SET balance=excluded.balance;",
    )
    .unwrap();
    assert_eq!(read::<i64>(&tx, "SELECT count(*) FROM source_accounts"), 1);
    tx.rollback().unwrap();
    assert_eq!(read::<i64>(&db, "SELECT count(*) FROM source_accounts"), 0);
    assert_eq!(read::<i64>(&db, "SELECT count(*) FROM earnings"), 0);
}
