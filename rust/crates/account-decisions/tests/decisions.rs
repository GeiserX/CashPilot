//! Synthetic SQLite cases adapted from test_account_mapping.py at 254ec12.
use std::cell::Cell;

use cashpilot_account_decisions::{
    Account, Caller, Clock, Error, OwnedService, Preview, Scope, Selection, Service,
};
use cashpilot_account_history::load;
use cashpilot_account_schema::upgrade;
use rusqlite::{Connection, OpenFlags, params, types::Value};
use tempfile::{TempDir, tempdir};

const OWNER: Caller = Caller::Owner(7);
const NOW: i64 = 3 * 86400 + 100;
const LOCAL: &str = "0faeca01-0000-4000-8000-000000000001";

fn fixture(local: &str) -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let mut db = Connection::open(dir.path().join("server.db")).unwrap();
    // Only the v21 tables used by the upgrade and this service.
    db.execute_batch(
        "PRAGMA user_version=21;
         CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT, updated_at TEXT);
         CREATE TABLE workers(id INTEGER PRIMARY KEY, client_id TEXT UNIQUE);
         INSERT INTO workers VALUES(8,'desktop');
         CREATE TABLE earnings(
             id INTEGER PRIMARY KEY, platform TEXT NOT NULL, source TEXT NOT NULL,
             date TEXT NOT NULL, balance REAL NOT NULL, currency TEXT NOT NULL DEFAULT 'USD',
             fx_rate_usd REAL, earned REAL, created_at TEXT, payout_address TEXT, daily_low REAL
         );",
    )
    .unwrap();
    upgrade(&mut db).unwrap();
    for day in 1..=3 {
        close(&db, day, local);
    }
    (dir, db)
}

fn close(db: &Connection, day: i64, local: &str) {
    for source in ["server", "desktop"] {
        db.execute(
            "INSERT INTO earnings(platform,source,account_id,date,balance)
             VALUES('grass',?1,?2,date(?3*86400,'unixepoch'),9+?3)",
            params![source, local, day],
        )
        .unwrap();
    }
}

fn open(dir: &TempDir) -> Connection {
    Connection::open(dir.path().join("server.db")).unwrap()
}

fn rows(db: &Connection, sql: &str) -> Vec<Vec<Value>> {
    let mut stmt = db.prepare(sql).unwrap();
    let width = stmt.column_count();
    stmt.query_map([], |row| {
        (0..width)
            .map(|i| row.get::<_, Value>(i))
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

fn raw(db: &Connection) -> Vec<Vec<Value>> {
    rows(db, "SELECT * FROM earnings ORDER BY id")
}

fn rules(db: &Connection) -> Vec<Vec<Value>> {
    rows(db, "SELECT * FROM account_rules ORDER BY stream,effective")
}

fn totals(db: &Connection, day: i64, balance: f64, gains: f64) {
    let report = load(db).unwrap().report("grass", day);
    assert_eq!(report.latest(Some("USD")), Some(balance));
    assert_eq!(report.total.accrued_usd, Some(gains));
}

fn select(service: &mut Service<'_, impl Clock>, scope: Scope) -> Selection {
    select_accounts(service.accounts(OWNER).unwrap(), scope)
}

fn select_accounts(accounts: Vec<Account>, scope: Scope) -> Selection {
    let ids = accounts.into_iter().map(|a| a.id).collect();
    Selection { ids, scope }
}

fn apply(service: &mut Service<'_, impl Clock>, selection: &Selection) {
    let mut preview = service.preview(OWNER, selection).unwrap();
    service
        .confirm(OWNER, selection, &mut preview, true)
        .unwrap();
}

#[test]
fn owned_service_and_preview_are_send_with_a_send_clock() {
    fn assert_send<T: Send>() {}
    fn assert_service_send<C: Clock + Send>() {
        assert_send::<OwnedService<C>>();
    }
    assert_service_send::<fn() -> i64>();
    assert_send::<Preview>();
}

#[test]
fn owned_service_reuses_its_connection_and_issuer_across_calls() {
    let (dir, db) = fixture(LOCAL);
    let now = Cell::new(NOW);
    let mut service = OwnedService::open(db, || now.get());
    let history = select_accounts(service.accounts(OWNER).unwrap(), Scope::History);
    let mut preview = service.preview(OWNER, &history).unwrap();
    assert_eq!(preview.review().after.balances["USD"], 12.0);
    assert!(matches!(
        service.confirm(OWNER, &history, &mut preview, false),
        Err(Error::NotApproved)
    ));
    assert!(rules(&open(&dir)).is_empty());
    service
        .confirm(OWNER, &history, &mut preview, true)
        .unwrap();
    assert!(matches!(
        service.confirm(OWNER, &history, &mut preview, true),
        Err(Error::StalePreview)
    ));

    let accounts = service.accounts(OWNER).unwrap();
    assert!(accounts[0].canonical_id.is_some());
    assert_eq!(accounts[0].canonical_id, accounts[1].canonical_id);
    let mut split = select_accounts(accounts, Scope::Future);
    split.ids.truncate(1);
    let mut expired = service.preview(OWNER, &split).unwrap();
    now.set(NOW + 901);
    assert!(matches!(
        service.confirm(OWNER, &split, &mut expired, true),
        Err(Error::StalePreview)
    ));
    let mut fresh = service.preview(OWNER, &split).unwrap();
    service.confirm(OWNER, &split, &mut fresh, true).unwrap();
    assert_eq!(rules(&open(&dir)).len(), 3);
}

#[test]
fn independent_owned_connections_reject_foreign_and_outdated_previews() {
    let (dir, db) = fixture(LOCAL);
    let mut first = OwnedService::open(db, || NOW);
    let mut second = OwnedService::open(open(&dir), || NOW);
    let history = select_accounts(first.accounts(OWNER).unwrap(), Scope::History);
    let mut preview = first.preview(OWNER, &history).unwrap();
    let mut competing = second.preview(OWNER, &history).unwrap();
    assert!(matches!(
        second.confirm(OWNER, &history, &mut preview, true),
        Err(Error::StalePreview)
    ));
    first.confirm(OWNER, &history, &mut preview, true).unwrap();
    assert!(matches!(
        second.confirm(OWNER, &history, &mut competing, true),
        Err(Error::StalePreview)
    ));
    assert_eq!(
        second.accounts(OWNER).unwrap(),
        first.accounts(OWNER).unwrap()
    );
}

#[test]
fn identical_local_ids_stay_separate_until_single_use_history_approval() {
    let (dir, db) = fixture(LOCAL);
    let original = raw(&db);
    assert_eq!(original.len(), 6);
    drop(db);

    {
        let mut read_only = Connection::open_with_flags(
            dir.path().join("server.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        totals(&read_only, 3, 24.0, 4.0);
        let mut service = Service::new(&mut read_only, || NOW);
        let accounts = service.accounts(OWNER).unwrap();
        assert_eq!(accounts.len(), 2);
        assert_ne!(accounts[0].id, accounts[1].id);
        assert_eq!(accounts[0].source_label, "Server");
        assert_eq!(accounts[1].source_label, "Worker #8");
        for account in &accounts {
            assert_eq!(account.account_id.as_deref(), Some(LOCAL));
            assert_ne!(account.id.as_str(), LOCAL);
            assert!(account.canonical_id.is_none());
        }
        let selection = select(&mut service, Scope::History);
        let preview = service.preview(OWNER, &selection).unwrap();
        let review = preview.review();
        assert_eq!(review.before.balances["USD"], 24.0);
        assert_eq!(review.before.accrued_usd, Some(4.0));
        assert_eq!(review.after.balances["USD"], 12.0);
        assert_eq!(review.after.accrued_usd, Some(2.0));
        assert_eq!(review.effective_day, 1);
        assert_eq!(review.changes.len(), 3);
        assert_eq!(read_only.total_changes(), 0);
    }
    {
        let mut db = open(&dir);
        let mut service = Service::new(&mut db, || NOW);
        let mut selection = select(&mut service, Scope::History);
        let mut preview = service.preview(OWNER, &selection).unwrap();
        let mut competing = service.preview(OWNER, &selection).unwrap();
        assert!(rules(&open(&dir)).is_empty());
        selection.ids.reverse();
        service
            .confirm(OWNER, &selection, &mut preview, true)
            .unwrap();
        for stale in [&mut preview, &mut competing] {
            assert!(matches!(
                service.confirm(OWNER, &selection, stale, true),
                Err(Error::StalePreview)
            ));
        }
    }
    let db = open(&dir);
    totals(&db, 3, 12.0, 2.0);
    assert_eq!(raw(&db), original);
    let saved = rules(&db);
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0][1], Value::Text("0001-01-01".into()));
    assert_eq!(saved[0][2], saved[1][2]);
}

#[test]
fn refusals_and_expiry_preserve_raw_history_and_decisions() {
    let (dir, mut db) = fixture(LOCAL);
    let original = raw(&db);
    let now = Cell::new(NOW);
    {
        let mut service = Service::new(&mut db, || now.get());
        let selection = select(&mut service, Scope::History);
        let mut preview = service.preview(OWNER, &selection).unwrap();
        for denied in [
            Caller::Anonymous,
            Caller::Reader,
            Caller::Worker,
            Caller::Owner(0),
        ] {
            assert!(matches!(
                service.accounts(denied),
                Err(Error::OwnerRequired)
            ));
            assert!(matches!(
                service.preview(denied, &selection),
                Err(Error::OwnerRequired)
            ));
            assert!(matches!(
                service.confirm(denied, &selection, &mut preview, true),
                Err(Error::OwnerRequired)
            ));
        }
        assert!(matches!(
            service.confirm(OWNER, &selection, &mut preview, false),
            Err(Error::NotApproved)
        ));
        let mut future = selection.clone();
        future.scope = Scope::Future;
        let mut split = selection.clone();
        split.ids.pop();
        for (caller, request, at) in [
            (Caller::Owner(8), &selection, NOW),
            (OWNER, &future, NOW),
            (OWNER, &split, NOW),
            (OWNER, &selection, NOW - 1),
            (OWNER, &selection, NOW + 901),
        ] {
            now.set(at);
            assert!(matches!(
                service.confirm(caller, request, &mut preview, true),
                Err(Error::StalePreview)
            ));
        }
        now.set(4 * 86400 - 1);
        let mut midnight = service.preview(OWNER, &future).unwrap();
        now.set(4 * 86400);
        assert!(matches!(
            service.confirm(OWNER, &future, &mut midnight, true),
            Err(Error::StalePreview)
        ));
    }
    drop(db);
    let db = open(&dir);
    totals(&db, 3, 24.0, 4.0);
    assert!(rules(&db).is_empty());
    assert_eq!(raw(&db), original);
}

#[test]
fn scheduled_link_and_split_preserve_past_and_first_gains() {
    let (dir, mut db) = fixture(LOCAL);
    {
        let mut service = Service::new(&mut db, || NOW);
        let selection = select(&mut service, Scope::Future);
        let mut preview = service.preview(OWNER, &selection).unwrap();
        assert_eq!(preview.review().effective_day, 4);
        assert!(preview.review().changes.is_empty());
        assert_eq!(preview.review().before, preview.review().after);
        service
            .confirm(OWNER, &selection, &mut preview, true)
            .unwrap();
        for account in service.accounts(OWNER).unwrap() {
            assert_eq!(account.canonical_id, None);
            assert!(account.pending_canonical_id.is_some());
            assert_eq!(account.pending_date.as_deref(), Some("1970-01-05"));
        }
    }
    drop(db);
    let mut db = open(&dir);
    totals(&db, 3, 24.0, 4.0);
    close(&db, 4, LOCAL);
    totals(&db, 4, 13.0, 5.0);
    {
        let mut service = Service::new(&mut db, || NOW + 86400);
        let mut split = select(&mut service, Scope::Future);
        split.ids.truncate(1);
        apply(&mut service, &split);
        apply(&mut service, &split); // replace the scheduled rule, keep the active link
    }
    assert_eq!(rules(&db).len(), 3);
    close(&db, 5, LOCAL);
    drop(db);
    let mut db = open(&dir);
    totals(&db, 3, 24.0, 4.0);
    totals(&db, 4, 13.0, 5.0);
    totals(&db, 5, 28.0, 7.0);
    let mut service = Service::new(&mut db, || NOW + 2 * 86400);
    let link = select(&mut service, Scope::History);
    apply(&mut service, &link);
    assert_eq!(rules(&db).len(), 2);
    totals(&db, 5, 14.0, 4.0);
}

#[test]
fn hidden_close_registration_and_schedule_changes_invalidate_a_preview() {
    let (dir, mut db) = fixture(LOCAL);
    let other = open(&dir);
    let mut service = Service::new(&mut db, || NOW);
    let history = select(&mut service, Scope::History);
    apply(&mut service, &history);
    let mut split = history.clone();
    split.ids.truncate(1);
    split.scope = Scope::Future;
    for sql in [
        "UPDATE earnings SET balance=50 WHERE source='desktop' AND date='1970-01-03'",
        "UPDATE source_accounts SET retired=1 WHERE source='desktop'",
        "INSERT INTO account_rules SELECT id,'1970-01-08','later' FROM source_accounts",
        "INSERT INTO earnings(platform,source,date,balance) VALUES('grass','third','1970-01-04',99)",
    ] {
        let mut preview = service.preview(OWNER, &split).unwrap();
        assert!(other.execute(sql, []).unwrap() > 0);
        let before = (raw(&other), rules(&other));
        assert!(matches!(
            service.confirm(OWNER, &split, &mut preview, true),
            Err(Error::StalePreview)
        ));
        assert_eq!(before, (raw(&other), rules(&other)));
    }
}

#[test]
fn unrelated_writes_are_allowed_but_a_second_insert_failure_rolls_back_replacement() {
    let (dir, mut db) = fixture(LOCAL);
    let other = open(&dir);
    let now = Cell::new(NOW);
    let mut service = Service::new(&mut db, || now.get());
    let history = select(&mut service, Scope::History);
    let mut preview = service.preview(OWNER, &history).unwrap();
    other.execute("INSERT INTO earnings(platform,source,date,balance) VALUES('other','server','1970-01-04',5)", []).unwrap();
    now.set(NOW + 900);
    service
        .confirm(OWNER, &history, &mut preview, true)
        .unwrap();
    let before = (raw(&other), rules(&other));
    let mut preview = service.preview(OWNER, &history).unwrap();
    other
        .execute_batch(
            "CREATE TRIGGER fail_second BEFORE INSERT ON account_rules
         WHEN EXISTS(SELECT 1 FROM account_rules)
         BEGIN SELECT RAISE(ABORT,'second rule'); END;",
        )
        .unwrap();
    assert!(matches!(
        service.confirm(OWNER, &history, &mut preview, true),
        Err(Error::Sqlite(_))
    ));
    assert_eq!(before, (raw(&other), rules(&other)));
    totals(&other, 3, 12.0, 2.0);
}

#[test]
fn legacy_streams_can_link_but_empty_duplicate_mixed_and_purged_selections_fail() {
    let (dir, mut db) = fixture("");
    let other = open(&dir);
    let mut service = Service::new(&mut db, || NOW);
    assert!(
        service
            .accounts(OWNER)
            .unwrap()
            .iter()
            .all(|a| a.account_id.is_none())
    );
    let legacy = select(&mut service, Scope::History);
    let original = raw(&other);
    totals(&other, 3, 12.0, 4.0);
    apply(&mut service, &legacy);
    totals(&other, 3, 12.0, 2.0);
    assert_eq!(raw(&other), original);
    other.execute("INSERT INTO earnings(platform,source,date,balance) VALUES('other','server','1970-01-04',5)", []).unwrap();
    let mixed = select(&mut service, Scope::History);
    for ids in [
        vec![],
        vec![legacy.ids[0].clone(); 2],
        vec![legacy.ids[0].clone(); 257],
        mixed.ids,
    ] {
        assert!(matches!(
            service.preview(
                OWNER,
                &Selection {
                    ids,
                    scope: Scope::History
                }
            ),
            Err(Error::InvalidSelection)
        ));
    }
    other
        .execute("DELETE FROM earnings WHERE source='desktop'", [])
        .unwrap();
    assert!(matches!(
        service.preview(OWNER, &legacy),
        Err(Error::InvalidSelection)
    ));
}

#[test]
fn approval_is_bound_to_one_service_and_clock_is_checked_with_writer_lock_held() {
    let (dir, mut db) = fixture(LOCAL);
    let other = open(&dir);
    other.busy_timeout(std::time::Duration::ZERO).unwrap();
    let probe = Cell::new(false);
    let mut service = Service::new(&mut db, || {
        if probe.get() {
            let error = other.execute_batch("BEGIN IMMEDIATE").unwrap_err();
            assert_eq!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy)
            );
            return NOW + 901;
        }
        NOW
    });
    let selection = select(&mut service, Scope::History);
    let mut preview = service.preview(OWNER, &selection).unwrap();
    let mut another_db = open(&dir);
    let mut another = Service::new(&mut another_db, || NOW);
    assert!(matches!(
        another.confirm(OWNER, &selection, &mut preview, true),
        Err(Error::StalePreview)
    ));
    probe.set(true);
    assert!(matches!(
        service.confirm(OWNER, &selection, &mut preview, true),
        Err(Error::StalePreview)
    ));
    assert!(rules(&other).is_empty());
    totals(&other, 3, 24.0, 4.0);
}
