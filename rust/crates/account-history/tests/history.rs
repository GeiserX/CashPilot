//! Synthetic server snapshots following CashPilot #1326 at 254ec12.
use cashpilot_account_history::{Error, RetainError, load, retain};
use cashpilot_account_schema::upgrade;
use cashpilot_earnings::{Day, Ledger, Stream};
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::{Connection, OpenFlags, params};
use tempfile::{TempDir, tempdir};

const SHARED: &str = "0faeca01-0000-4000-8000-000000000001";
const OTHER: &str = "0faeca01-0000-4000-8000-000000000002";
const HISTORY: &str = "0001-01-01";

fn legacy() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("server.db");
    migrate(&path, SkipForCompatibility).unwrap();
    (dir, Connection::open(path).unwrap())
}

fn database() -> (TempDir, Connection) {
    let (dir, mut db) = legacy();
    upgrade(&mut db).unwrap();
    (dir, db)
}

fn stream(source: &str) -> Stream {
    Stream::new("grass", source, Some(SHARED)).unwrap()
}

fn close(db: &Connection, source: &str, day: Day, balance: f64, earned: Option<f64>) {
    db.execute(
        "INSERT INTO earnings(platform, source, account_id, date, balance, earned)
         VALUES ('grass', ?1, ?2, date(?3 * 86400, 'unixepoch'), ?4, ?5)
         ON CONFLICT(platform, source, account_id, date) DO UPDATE SET
           balance=excluded.balance, earned=excluded.earned",
        params![source, SHARED, day, balance, earned],
    )
    .unwrap();
}

fn seed(db: &Connection) {
    for source in ["server", "desktop"] {
        for day in 1..=3 {
            close(db, source, day, 9.0 + day as f64, None);
        }
    }
}

fn rule(db: &Connection, source: &str, effective: &str, canonical: &str) {
    assert_eq!(
        db.execute(
            "INSERT INTO account_rules(stream, effective, canonical)
         SELECT id, ?1, ?2 FROM source_accounts
         WHERE platform='grass' AND source=?3 AND account_id=?4",
            params![effective, canonical, source, SHARED],
        )
        .unwrap(),
        1
    );
}

fn link(db: &Connection, effective: &str) {
    for source in ["server", "desktop"] {
        rule(db, source, effective, "together");
    }
}

fn totals(ledger: &Ledger, day: Day, balance: f64, gains: f64) {
    let report = ledger.report("grass", day);
    assert_eq!(report.latest(Some("USD")), Some(balance));
    assert_eq!(report.total.accrued_usd, Some(gains));
}

#[test]
fn identical_local_ids_and_balances_need_a_rule_even_after_reopen() {
    let (dir, db) = database();
    seed(&db);
    let separate = load(&db).unwrap();
    totals(&separate, 3, 24.0, 4.0);
    link(&db, HISTORY);
    drop(db);

    let db = Connection::open_with_flags(
        dir.path().join("server.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let linked = load(&db).unwrap();
    totals(&linked, 3, 12.0, 2.0);
    for source in ["server", "desktop"] {
        let s = stream(source);
        assert_eq!(separate.group(&s, 3), None);
        assert!(linked.group(&s, -719162).is_some());
        assert_eq!(linked.raw(&s).count(), 3);
        assert!(linked.raw(&s).eq(separate.raw(&s)));
    }
    assert_eq!(
        linked.report("grass", 3),
        load(&db).unwrap().report("grass", 3)
    );
    assert_eq!(db.total_changes(), 0);
}

#[test]
fn an_unselected_sibling_keeps_its_own_history_and_updates() {
    let (_dir, db) = database();
    seed(&db);
    db.execute(
        "INSERT INTO earnings(platform, source, account_id, balance, date)
         SELECT platform, source, ?1, balance, date FROM earnings WHERE source='desktop'",
        [OTHER],
    )
    .unwrap();
    link(&db, HISTORY);
    let linked = load(&db).unwrap();
    let sibling = Stream::new("grass", "desktop", Some(OTHER)).unwrap();
    assert!(linked.group(&sibling, 3).is_none());
    totals(&linked, 3, 24.0, 4.0);

    close(&db, "desktop", 2, 50.0, None);
    let hidden = load(&db).unwrap();
    assert_eq!(hidden.report("grass", 3), linked.report("grass", 3));
    assert_eq!(hidden.raw(&stream("desktop")).nth(1).unwrap().balance, 50.0);
    assert_eq!(hidden.raw(&sibling).nth(1).unwrap().balance, 11.0);
    close(&db, "server", 2, 15.0, None);
    let updated = load(&db).unwrap();
    assert_eq!(updated.raw(&stream("server")).count(), 3);
    totals(&updated, 3, 24.0, 7.0);
}

#[test]
fn future_link_and_split_use_inclusive_utc_starts_even_without_a_close() {
    let (_dir, db) = database();
    seed(&db);
    let before = load(&db).unwrap().report("grass", 3);
    link(&db, "1970-01-05"); // Day 4
    rule(&db, "desktop", "1970-01-06", "apart");
    let scheduled = load(&db).unwrap();
    assert_eq!(scheduled.report("grass", 3), before);
    totals(&scheduled, 4, 12.0, 4.0);
    totals(&scheduled, 5, 24.0, 4.0);
    let server = stream("server");
    let desktop = stream("desktop");
    assert!(scheduled.group(&desktop, 3).is_none());
    assert!(scheduled.group(&desktop, 4).is_some());
    assert_eq!(scheduled.group(&desktop, 4), scheduled.group(&server, 4));
    assert_ne!(scheduled.group(&desktop, 5), scheduled.group(&server, 5));

    for source in ["server", "desktop"] {
        close(&db, source, 4, 13.0, None);
        close(&db, source, 5, 14.0, None);
    }
    let ledger = load(&db).unwrap();
    assert_eq!(ledger.report("grass", 3), before);
    totals(&ledger, 4, 13.0, 5.0);
    totals(&ledger, 5, 28.0, 7.0);
    close(&db, "server", 0, 8.0, None);
    totals(&load(&db).unwrap(), 5, 28.0, 9.0);
}

#[test]
fn settlement_after_a_missing_server_day_uses_the_counter_and_recorded_price() {
    let (_dir, db) = database();
    close(&db, "server", 1, 10.0, Some(10.0));
    close(&db, "desktop", 2, 11.0, None);
    close(&db, "server", 3, 1.0, Some(12.0));
    close(&db, "desktop", 3, 1.1, None);
    link(&db, HISTORY);
    db.execute("UPDATE earnings SET currency='MYST', fx_rate_usd=0.5", [])
        .unwrap();
    let ledger = load(&db).unwrap();
    let report = ledger.report("grass", 3);
    assert_eq!(report.latest(None), Some(1.0));
    assert_eq!(report.previous["MYST"], 11.0);
    assert_eq!(report.total.accrued_native["MYST"], 2.0);
    assert_eq!(report.total.accrued_usd, Some(1.0));
    assert_eq!(
        report.steps.iter().map(|s| s.amount).collect::<Vec<_>>(),
        [1.0, 1.0]
    );
    assert_eq!(
        ledger.raw(&stream("server")).last().unwrap().earned,
        Some(12.0)
    );
    assert_eq!(ledger.raw(&stream("desktop")).last().unwrap().balance, 1.1);
}

#[test]
fn legacy_ties_use_insert_order_and_retired_closes_remain_history() {
    let (_dir, mut db) = legacy();
    db.execute_batch(
        "INSERT INTO earnings(platform, source, date, balance) VALUES
         ('grass','a','1970-01-02',9), ('grass','z','1970-01-02',10),
         ('grass','a','1970-01-03',10), ('grass','z','1970-01-03',11);",
    )
    .unwrap();
    assert!(matches!(load(&db), Err(Error::UnsupportedSchema)));
    upgrade(&mut db).unwrap();
    totals(&load(&db).unwrap(), 2, 11.0, 2.0);
    close(&db, "server", 1, 20.0, None);
    close(&db, "server", 2, 22.0, None);
    db.execute(
        "UPDATE source_accounts SET retired=1 WHERE source='server'",
        [],
    )
    .unwrap();
    let ledger = load(&db).unwrap();
    totals(&ledger, 2, 11.0, 4.0);
    assert_eq!(
        ledger
            .raw(&Stream::new("grass", "z", None).unwrap())
            .count(),
        2
    );
    assert_eq!(ledger.raw(&stream("server")).count(), 2);
}

#[test]
fn invalid_dates_and_missing_registrations_fail_without_ending_caller_transaction() {
    let (_dir, mut db) = database();
    seed(&db);
    let tx = db.transaction().unwrap();
    link(&tx, "1970-02-30");
    assert!(matches!(load(&tx), Err(Error::InvalidHistory)));
    tx.execute("UPDATE account_rules SET effective=?1", [HISTORY])
        .unwrap();
    totals(&load(&tx).unwrap(), 3, 12.0, 2.0);
    tx.execute("DELETE FROM source_accounts WHERE source='desktop'", [])
        .unwrap();
    assert!(matches!(load(&tx), Err(Error::InvalidHistory)));
    tx.rollback().unwrap();
    totals(&load(&db).unwrap(), 3, 24.0, 4.0);
}

#[test]
fn membership_starts_per_stream_and_survives_retention_on_reload() {
    let (_dir, db) = database();
    seed(&db);
    rule(&db, "server", HISTORY, "paired");
    rule(&db, "desktop", "1970-01-04", "paired");
    let ledger = load(&db).unwrap();
    totals(&ledger, 2, 22.0, 2.0);
    totals(&ledger, 3, 12.0, 3.0);
    assert!(ledger.group(&stream("desktop"), 2).is_none());
    assert_eq!(
        ledger.group(&stream("desktop"), 3),
        ledger.group(&stream("server"), 1)
    );

    db.execute("DELETE FROM earnings WHERE source='desktop'", [])
        .unwrap();
    let purged = load(&db).unwrap();
    totals(&purged, 3, 12.0, 2.0);
    assert_eq!(purged.raw(&stream("desktop")).count(), 0);

    close(&db, "desktop", 4, 13.0, None);
    totals(&load(&db).unwrap(), 4, 13.0, 3.0);
}

// Retention cases follow #1326 at 49bbadf. The cutoff is 1970-01-10 UTC.
// Write times deliberately differ from the observation dates.
const CUTOFF: i64 = 9 * 86_400;

fn age_through(db: &Connection, day: Day) {
    db.execute(
        "UPDATE earnings SET created_at = CASE WHEN date <= date(?1 * 86400, 'unixepoch')
             THEN '1970-01-09 23:59:59.999' ELSE '1970-01-10 00:00:00' END",
        [day],
    )
    .unwrap();
}

#[test]
fn retention_keeps_the_previous_observer_and_drops_inactive_history() {
    let (_dir, mut db) = database();
    close(&db, "server", 0, 8.0, None);
    close(&db, "server", 1, 10.0, None);
    close(&db, "desktop", 2, 12.0, None);
    close(&db, "inactive", 1, 50.0, None);
    link(&db, HISTORY);
    age_through(&db, 1);

    assert_eq!(retain(&mut db, CUTOFF).unwrap(), 2);
    let ledger = load(&db).unwrap();
    totals(&ledger, 2, 12.0, 2.0);
    assert_eq!(ledger.raw(&stream("inactive")).count(), 0);
    assert_eq!(ledger.raw(&stream("server")).next().unwrap().day, 1);
    assert_eq!(retain(&mut db, CUTOFF).unwrap(), 0);
    let registrations: i64 = db
        .query_row("SELECT count(*) FROM source_accounts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(registrations, 3);
}

#[test]
fn late_split_and_continuing_group_keep_different_expired_winners() {
    let (_dir, mut db) = database();
    close(&db, "server", 1, 10.0, None);
    close(&db, "desktop", 1, 9.0, None);
    close(&db, "server", 2, 30.0, None);
    close(&db, "server", 3, 31.0, None);
    close(&db, "desktop", 3, 12.0, None);
    link(&db, HISTORY);
    rule(&db, "desktop", "1970-01-03", "apart"); // Day 2
    age_through(&db, 2);

    assert_eq!(retain(&mut db, CUTOFF).unwrap(), 1);
    let ledger = load(&db).unwrap();
    assert!(ledger.raw(&stream("server")).map(|r| r.day).eq([1, 2, 3]));
    assert!(ledger.raw(&stream("desktop")).map(|r| r.day).eq([3]));
    let report = ledger.report("grass", 3);
    let mut today: Vec<_> = report
        .steps
        .iter()
        .filter(|step| step.day == 3)
        .map(|step| (step.since, step.amount))
        .collect();
    today.sort_by_key(|&(since, _)| since);
    assert_eq!(today, [(1, 2.0), (2, 1.0)]);
}

#[test]
fn retention_keeps_an_opening_for_each_backfilled_interval() {
    let (_dir, mut db) = database();
    for day in 0..=5 {
        close(&db, "server", day, day as f64, None);
    }
    age_through(&db, 4);
    db.execute(
        "UPDATE earnings SET created_at='1970-01-10 00:00:00.001' WHERE date='1970-01-03'",
        [],
    )
    .unwrap();
    assert_eq!(retain(&mut db, CUTOFF).unwrap(), 2);
    let ledger = load(&db).unwrap();
    assert!(
        ledger
            .raw(&stream("server"))
            .map(|r| r.day)
            .eq([1, 2, 4, 5])
    );
}

#[test]
fn legacy_last_id_wins_until_mapping_restores_server_priority() {
    let (_dir, db) = database();
    db.execute_batch(
        "INSERT INTO earnings(platform, source, date, balance, earned) VALUES
         ('grass','server','1970-01-02',10,20), ('grass','desktop','1970-01-02',12,NULL);",
    )
    .unwrap();
    let legacy = load(&db).unwrap().report("grass", 1);
    assert_eq!(legacy.latest(None), Some(12.0));
    assert_eq!(legacy.days[&1].balances["USD"], 12.0);
    db.execute(
        "INSERT INTO account_rules(stream, effective, canonical)
         SELECT id, ?1, 'together' FROM source_accounts",
        [HISTORY],
    )
    .unwrap();
    let mapped = load(&db).unwrap().report("grass", 1);
    assert_eq!(mapped.latest(None), Some(10.0));
    assert_eq!(mapped.days[&1].balances["USD"], 10.0);
}

#[test]
fn retention_fails_closed_on_invalid_input_and_rolls_back_partial_deletes() {
    let (_dir, mut db) = legacy();
    assert!(matches!(
        retain(&mut db, CUTOFF),
        Err(RetainError::History(Error::UnsupportedSchema))
    ));
    upgrade(&mut db).unwrap();
    close(&db, "server", 1, 10.0, None);
    close(&db, "server", 2, 11.0, None);
    db.execute("UPDATE earnings SET created_at='bad'", [])
        .unwrap();
    assert!(matches!(
        retain(&mut db, CUTOFF),
        Err(RetainError::InvalidTimestamp)
    ));
    age_through(&db, 2);
    assert!(matches!(
        retain(&mut db, i64::MAX),
        Err(RetainError::InvalidCutoff)
    ));
    // FAIL leaves earlier row changes in the transaction until rollback.
    db.execute_batch(
        "CREATE TRIGGER fail_second BEFORE DELETE ON earnings
         WHEN (SELECT count(*) FROM earnings) = 1
         BEGIN SELECT RAISE(FAIL, 'second delete'); END;",
    )
    .unwrap();
    assert!(matches!(
        retain(&mut db, CUTOFF),
        Err(RetainError::Sqlite(_))
    ));
    assert!(db.is_autocommit());
    assert_eq!(load(&db).unwrap().raw(&stream("server")).count(), 2);
}

#[test]
fn retention_rejects_an_open_transaction_or_incomplete_snapshot() {
    let (_dir, mut db) = database();
    close(&db, "server", 1, 10.0, None);
    age_through(&db, 1);
    db.execute_batch("BEGIN").unwrap();
    assert!(matches!(
        retain(&mut db, CUTOFF),
        Err(RetainError::Sqlite(_))
    ));
    assert!(!db.is_autocommit());
    db.execute_batch("ROLLBACK; DELETE FROM source_accounts")
        .unwrap();
    assert!(matches!(
        retain(&mut db, CUTOFF),
        Err(RetainError::History(Error::InvalidHistory))
    ));
    let count: i64 = db
        .query_row("SELECT count(*) FROM earnings", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
}
