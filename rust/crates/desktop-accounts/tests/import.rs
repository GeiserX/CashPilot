use cashpilot_desktop_accounts::{Balance, Batch, Error, confirm, pending, upgrade};
use rusqlite::{Connection, types::FromSql};
use tempfile::{TempDir, tempdir};

const MIDNIGHT: i64 = 1_735_689_600; // 2025-01-01 00:00:00 UTC
const DATABASE_NAME: &str = "cashpilot-desktop.db";

fn desktop() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let db = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
    let earnings = include_str!("../../../compat/storage/desktop.txt")
        .lines()
        .find(|line| line.starts_with("CREATE TABLE IF NOT EXISTS earnings ("))
        .unwrap();
    db.execute_batch(earnings).unwrap();
    (dir, db)
}

fn read<T: FromSql>(db: &Connection, sql: &str) -> T {
    db.query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn upgrade_preserves_legacy_data_and_replays_partial_and_complete_schemas() {
    let (_dir, mut db) = desktop();
    db.execute_batch(
        "INSERT INTO earnings(id,platform,currency,balance,created_at)
         VALUES(7,'p','USD',4.5,'2025-01-01');
         ALTER TABLE earnings ADD COLUMN account_id TEXT NOT NULL DEFAULT '';
         INSERT INTO earnings(id,platform,currency,balance,created_at,account_id)
         VALUES(11,'p','USD',8,'2025-01-01','local');",
    )
    .unwrap();
    upgrade(&mut db).unwrap();
    assert_eq!(
        read::<i64>(&db, "SELECT count(*) FROM earnings_accounts"),
        0
    );
    db.execute_batch("INSERT INTO earnings_accounts VALUES('p',X'01','local')")
        .unwrap();
    confirm(&mut db, "s", "c", 7).unwrap();
    upgrade(&mut db).unwrap();

    assert_eq!(read::<i64>(&db, "PRAGMA user_version"), 0);
    assert_eq!(read::<i64>(&db, "SELECT count(*) FROM earnings"), 2);
    assert_eq!(
        read::<f64>(
            &db,
            "SELECT balance FROM earnings WHERE id=7 AND account_id=''"
        ),
        4.5
    );
    assert_eq!(
        read::<String>(&db, "SELECT account_id FROM earnings WHERE id=11"),
        "local"
    );
    assert_eq!(
        read::<i64>(&db, "SELECT through_id FROM earnings_imports"),
        7
    );
    assert_eq!(
        read::<String>(&db, "SELECT account_id FROM earnings_accounts"),
        "local"
    );
    assert!(
        db.execute(
            "INSERT INTO earnings_accounts VALUES('q',X'02','local')",
            []
        )
        .is_err()
    );
    assert!(
        db.execute(
            "INSERT INTO earnings_accounts VALUES('p',X'01','other')",
            []
        )
        .is_err()
    );
    db.execute(
        "INSERT INTO earnings_accounts VALUES('q',X'01','other')",
        [],
    )
    .unwrap();
}

#[test]
fn late_schema_conflict_rolls_back_the_column_and_first_table() {
    let (_dir, mut db) = desktop();
    db.execute_batch(
        "INSERT INTO earnings(id,platform,currency,balance,created_at)
         VALUES(43,'p','USD',8.25,'2025-01-01');
         CREATE TABLE earnings_accounts(old TEXT);
         INSERT INTO earnings_accounts VALUES('keep');",
    )
    .unwrap();
    assert!(matches!(upgrade(&mut db), Err(Error::IncompatibleSchema)));
    assert!(db.is_autocommit());
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT count(*) FROM pragma_table_info('earnings') WHERE name='account_id'"
        ),
        0
    );
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT count(*) FROM sqlite_schema WHERE name='earnings_imports'"
        ),
        0
    );
    assert_eq!(
        read::<String>(&db, "SELECT old FROM earnings_accounts"),
        "keep"
    );
    assert_eq!(
        read::<f64>(&db, "SELECT balance FROM earnings WHERE id=43"),
        8.25
    );

    db.execute_batch("DROP TABLE earnings_accounts").unwrap();
    upgrade(&mut db).unwrap();
    assert_eq!(
        read::<String>(&db, "SELECT account_id FROM earnings WHERE id=43"),
        ""
    );
}

#[test]
fn retry_and_concurrent_close_are_scoped_to_the_acknowledged_pair() {
    let (dir, mut db) = desktop();
    upgrade(&mut db).unwrap();
    let collector = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
    collector
        .execute_batch(
            "INSERT INTO earnings(platform,currency,balance,account_id,created_at) VALUES
             ('p','USD',10,'a','2025-01-01'), ('q','EUR',20,'b','2025-01-01');",
        )
        .unwrap();
    let first = pending(&db, "server", "worker", 1, MIDNIGHT).unwrap();
    assert_eq!(first.through, 2);
    assert_eq!(first.rows.len(), 2);
    assert_eq!(
        pending(&db, "server", "worker", 1, MIDNIGHT).unwrap(),
        first
    );

    // A separate connection commits between selection and acknowledgement.
    collector
        .execute_batch(
            "INSERT INTO earnings(platform,currency,balance,account_id,created_at)
             VALUES('p','USD',11,'a','2025-01-01')",
        )
        .unwrap();
    confirm(&mut db, "server", "worker", first.through).unwrap();
    let next = pending(&db, "server", "worker", 1, MIDNIGHT).unwrap();
    assert_eq!(next.through, 3);
    assert_eq!(next.rows.len(), 1);
    assert_eq!(next.rows[0].balance, 11.0);
    for through in [next.through, next.through, first.through] {
        confirm(&mut db, "server", "worker", through).unwrap();
    }
    assert_eq!(
        pending(&db, "server", "worker", 1, MIDNIGHT).unwrap(),
        Batch::default()
    );
    for (target, client) in [("other", "worker"), ("server", "other")] {
        let batch = pending(&db, target, client, 1, MIDNIGHT).unwrap();
        assert_eq!(batch.through, 3);
        assert_eq!(batch.rows, [next.rows[0].clone(), first.rows[1].clone()]);
    }
}

#[test]
fn filtered_rows_still_advance_the_read_bound() {
    let (_dir, mut db) = desktop();
    upgrade(&mut db).unwrap();
    assert_eq!(
        pending(&db, "s", "c", 1, MIDNIGHT).unwrap(),
        Batch::default()
    );
    db.execute_batch(
        "INSERT INTO earnings(platform,currency,balance,account_id,error,created_at) VALUES
         ('p','USD',1,'','','2025-01-01'),
         ('p','USD',2,'a','failed','2025-01-01'),
         ('p','USD',3,'a','','2024-12-30 23:59:59'),
         ('p','USD',4,'a','','bad date');",
    )
    .unwrap();
    let filtered = pending(&db, "s", "c", 1, MIDNIGHT).unwrap();
    assert!(filtered.rows.is_empty());
    assert_eq!(filtered.through, 4);
    confirm(&mut db, "s", "c", filtered.through).unwrap();
    assert_eq!(
        pending(&db, "s", "c", 30, MIDNIGHT).unwrap(),
        Batch::default()
    );
}

#[test]
fn latest_success_by_id_per_account_uses_inclusive_utc_days_and_stable_order() {
    let (_dir, mut db) = desktop();
    upgrade(&mut db).unwrap();
    db.execute_batch(
        "INSERT INTO earnings(platform,currency,balance,account_id,error,created_at,pool_address_hash,fx_rate_usd) VALUES
         ('z','USD',1,'a','','2025-01-01 00:00:00','',NULL),
         ('p','USD',2,'a','','2025-01-01 12:00:00','old',8),
         ('p','USD',3,'z','','2025-01-01 00:00:00','',0),
         ('p','EUR',4,'a','','2024-12-31T23:00:00-01:00','new',1.25),
         ('p','USD',5,'a','','2025-01-01T00:59:59+01:00','',-1),
         ('p','USD',6,'a','failed','2025-01-01 18:00:00','',3),
         ('p','USD',7,'b','','2024-12-31 00:00:00','',1e999);",
    ).unwrap();
    let today = pending(&db, "s", "c", 0, MIDNIGHT).unwrap();
    assert_eq!(today.through, 7);
    assert_eq!(
        today.rows.iter().map(|r| r.balance).collect::<Vec<_>>(),
        [3.0, 4.0, 1.0]
    );
    assert_eq!(
        today.rows[1],
        Balance {
            platform: "p".into(),
            currency: "EUR".into(),
            day: "2025-01-01".into(),
            account_id: "a".into(),
            pool_address_hash: "new".into(),
            balance: 4.0,
            fx_rate_usd: Some(1.25),
        }
    );
    let both = pending(&db, "s", "c", 1, MIDNIGHT).unwrap();
    assert_eq!(both, pending(&db, "s", "c", 0, MIDNIGHT - 1).unwrap());
    assert_eq!(both.rows[0].day, "2024-12-31");
    assert_eq!(both.rows[0].balance, 5.0);
    assert_eq!(both.rows[1].balance, 7.0);
    assert_eq!(both.rows[2..], today.rows[..]);
    assert_eq!(
        both.rows.iter().map(|r| r.fx_rate_usd).collect::<Vec<_>>(),
        [None, None, None, Some(1.25), None]
    );
}

#[test]
fn errors_never_return_a_partial_batch_or_move_the_checkpoint() {
    let (_dir, mut db) = desktop();
    assert!(pending(&db, "s", "c", 0, MIDNIGHT).is_err());
    assert!(confirm(&mut db, "s", "c", 1).is_err());
    upgrade(&mut db).unwrap();
    db.execute_batch(
        "INSERT INTO earnings(platform,currency,balance,account_id,created_at) VALUES
         ('a','USD',1,'a','2025-01-01'), ('z','USD','invalid','b','2025-01-01');",
    )
    .unwrap();
    assert!(matches!(
        pending(&db, "s", "c", 0, MIDNIGHT),
        Err(Error::Sqlite(_))
    ));
    assert!(matches!(
        pending(&db, "s", "c", 0, i64::MAX),
        Err(Error::InvalidWindow)
    ));
    assert_eq!(read::<i64>(&db, "SELECT count(*) FROM earnings_imports"), 0);
    db.execute_batch("UPDATE earnings SET balance=2 WHERE id=2")
        .unwrap();
    assert_eq!(pending(&db, "s", "c", 0, MIDNIGHT).unwrap().rows.len(), 2);
}

#[test]
fn upgrade_requires_a_desktop_base_and_rollback_support() {
    let mut blank = Connection::open_in_memory().unwrap();
    assert!(matches!(
        upgrade(&mut blank),
        Err(Error::IncompatibleSchema)
    ));
    let (_dir, mut db) = desktop();
    db.execute_batch("PRAGMA user_version = 21").unwrap();
    assert!(matches!(upgrade(&mut db), Err(Error::IncompatibleSchema)));
    db.execute_batch("PRAGMA user_version = 0").unwrap();
    let mode: String = read(&db, "PRAGMA journal_mode = OFF");
    assert_eq!(mode, "off");
    assert!(matches!(upgrade(&mut db), Err(Error::JournalingDisabled)));
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT count(*) FROM sqlite_schema WHERE name='earnings_imports'"
        ),
        0
    );
}
