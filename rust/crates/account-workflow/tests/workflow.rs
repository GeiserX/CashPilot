use std::cell::Cell;

use cashpilot_account_history::load;
use cashpilot_account_schema::upgrade;
use cashpilot_account_workflow::{Caller, Clock, Error, Row, RowHandle, Scope, Source, Workflow};
use rusqlite::{Connection, params, types::Value};
use tempfile::{TempDir, tempdir};

const OWNER: Caller = Caller::Owner(7);
const NOW: i64 = 3 * 86_400 + 100;
const LOCAL: &str = "0faeca01-0000-4000-8000-000000000001";
const WORKER: &str = "synthetic-worker-identifier";

fn open(dir: &TempDir) -> Connection {
    Connection::open(dir.path().join("server.db")).unwrap()
}

fn fixture() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let mut db = open(&dir);
    db.execute_batch(
        "PRAGMA user_version=21;
         CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT, updated_at TEXT);
         CREATE TABLE workers(id INTEGER PRIMARY KEY, client_id TEXT UNIQUE);
         CREATE TABLE earnings(
             id INTEGER PRIMARY KEY, platform TEXT NOT NULL, source TEXT NOT NULL,
             date TEXT NOT NULL, balance REAL NOT NULL, currency TEXT NOT NULL DEFAULT 'USD',
             fx_rate_usd REAL, earned REAL, created_at TEXT, payout_address TEXT, daily_low REAL
         );",
    )
    .unwrap();
    db.execute("INSERT INTO workers VALUES(912345, ?1)", [WORKER])
        .unwrap();
    upgrade(&mut db).unwrap();
    for day in 1..=3 {
        for source in ["server", WORKER] {
            db.execute(
                "INSERT INTO earnings(platform,source,account_id,date,balance,daily_low)
                 VALUES('grass',?1,?2,date(?3*86400,'unixepoch'),9+?3,8+?3)",
                params![source, LOCAL, day],
            )
            .unwrap();
        }
    }
    (dir, db)
}

fn raw(db: &Connection) -> Vec<Vec<Value>> {
    let mut stmt = db.prepare("SELECT * FROM earnings ORDER BY id").unwrap();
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

fn rules(db: &Connection) -> i64 {
    db.query_row("SELECT count(*) FROM account_rules", [], |row| row.get(0))
        .unwrap()
}

fn handles(rows: &[Row]) -> Vec<RowHandle> {
    rows.iter().map(|row| row.handle).collect()
}

fn select(workflow: &mut Workflow<impl Clock>) -> Vec<RowHandle> {
    handles(&workflow.list(OWNER).unwrap())
}

fn assert_totals(db: &Connection, held: f64, accrued: f64) {
    let report = load(db).unwrap().report("grass", 3);
    assert_eq!(report.latest(Some("USD")), Some(held));
    assert_eq!(report.total.accrued_usd, Some(accrued));
}

#[test]
fn matching_local_accounts_remain_distinct_until_explicit_history_approval() {
    let (dir, db) = fixture();
    let original = raw(&db);
    assert_eq!(original.len(), 6);
    let mut flow = Workflow::open(open(&dir), || NOW);
    let rows = flow.list(OWNER).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].source, Source::Server);
    assert_eq!(rows[1].source, Source::Worker);
    assert_ne!(rows[0].handle, rows[1].handle);
    assert!(
        rows.iter()
            .all(|r| !r.legacy && r.group.is_none() && r.balance == 12.0)
    );

    let selected = handles(&rows);
    let review = flow.preview(OWNER, &selected, Scope::History).unwrap();
    assert_eq!(review.selected, selected);
    assert_eq!(review.scope, Scope::History);
    assert_eq!(review.effective_date, "1970-01-02");
    assert_eq!(review.before.balances["USD"], 24.0);
    assert_eq!(review.before.accrued_usd, Some(4.0));
    assert_eq!(review.after.balances["USD"], 12.0);
    assert_eq!(review.after.accrued_usd, Some(2.0));
    assert_eq!(review.changes.len(), 3);
    for (i, change) in review.changes.iter().enumerate() {
        assert_eq!(change.date, format!("1970-01-0{}", i + 2));
        assert_eq!(change.before.balances["USD"], (10.0 + i as f64) * 2.0);
        assert_eq!(change.after.balances["USD"], 10.0 + i as f64);
        assert_eq!(change.before.accrued_usd, (i > 0).then_some(2.0));
        assert_eq!(change.after.accrued_usd, (i > 0).then_some(1.0));
    }
    assert_totals(&db, 24.0, 4.0);
    assert_eq!(rules(&db), 0);
    flow.confirm(OWNER, review.proposal, true).unwrap();
    assert_eq!(
        flow.confirm(OWNER, review.proposal, true),
        Err(Error::StaleProposal)
    );
    assert_eq!(
        flow.preview(OWNER, &selected, Scope::History),
        Err(Error::StaleList)
    );
    let linked = flow.list(OWNER).unwrap();
    assert!(linked[0].group.is_some());
    assert_eq!(linked[0].group, linked[1].group);
    let split = flow
        .preview(OWNER, &[linked[0].handle], Scope::History)
        .unwrap();
    assert_eq!(split.after.balances["USD"], 24.0);
    flow.cancel(OWNER, split.proposal).unwrap();
    drop(flow);
    let reopened = open(&dir);
    assert_eq!(rules(&reopened), 2);
    assert_totals(&reopened, 12.0, 2.0);
    assert_eq!(raw(&reopened), original);
}

#[test]
fn scheduled_link_redacts_worker_registry_and_group_keys_including_fallback_labels() {
    let (dir, db) = fixture();
    let mut flow = Workflow::open(open(&dir), || NOW);
    let rows = flow.list(OWNER).unwrap();
    let preview = flow.preview(OWNER, &handles(&rows), Scope::Future).unwrap();
    assert_eq!(preview.effective_date, "1970-01-05");
    assert_eq!(preview.before, preview.after);
    assert!(preview.changes.is_empty());
    flow.confirm(OWNER, preview.proposal, true).unwrap();
    db.execute("DELETE FROM workers", []).unwrap();
    let scheduled = flow.list(OWNER).unwrap();
    assert_eq!(scheduled[1].source, Source::Worker);
    assert!(scheduled.iter().all(|r| r.group.is_none()));
    assert_eq!(scheduled[0].pending, scheduled[1].pending);
    assert_eq!(
        scheduled[1].pending.as_ref().unwrap().effective_date,
        "1970-01-05"
    );
    assert_totals(&db, 24.0, 4.0);
    let debug = format!("{rows:?} {preview:?} {scheduled:?}");
    for private in [LOCAL, WORKER, "912345", "Worker #"] {
        assert!(!debug.contains(private));
    }
    let mut stmt = db
        .prepare("SELECT stream,canonical FROM account_rules")
        .unwrap();
    let mut rules = stmt.query([]).unwrap();
    while let Some(row) = rules.next().unwrap() {
        for column in [0, 1] {
            let key: String = row.get(column).unwrap();
            assert!(!debug.contains(&key[..8]));
        }
    }
}

#[test]
fn wrong_owner_or_role_cannot_use_or_revive_an_existing_review() {
    let (dir, db) = fixture();
    let mut flow = Workflow::open(open(&dir), || NOW);
    for denied in [
        Caller::Anonymous,
        Caller::Reader,
        Caller::Worker,
        Caller::Owner(0),
        Caller::Owner(8),
    ] {
        if denied != Caller::Owner(8) {
            assert_eq!(flow.list(denied), Err(Error::OwnerRequired));
        }
        let rows = select(&mut flow);
        assert_eq!(
            flow.preview(denied, &rows, Scope::History),
            Err(Error::OwnerRequired)
        );
        let rows = select(&mut flow);
        let proposal = flow.preview(OWNER, &rows, Scope::History).unwrap().proposal;
        assert_eq!(flow.cancel(denied, proposal), Err(Error::OwnerRequired));
        assert_eq!(
            flow.confirm(OWNER, proposal, true),
            Err(Error::StaleProposal)
        );
        let rows = select(&mut flow);
        let proposal = flow.preview(OWNER, &rows, Scope::History).unwrap().proposal;
        assert_eq!(
            flow.confirm(denied, proposal, true),
            Err(Error::OwnerRequired)
        );
        assert_eq!(
            flow.confirm(OWNER, proposal, true),
            Err(Error::StaleProposal)
        );
    }
    assert_eq!(rules(&db), 0);
}

#[test]
fn only_the_current_proposal_can_be_cancelled_or_confirmed_once() {
    let (dir, db) = fixture();
    let mut flow = Workflow::open(open(&dir), || NOW);
    let rows = select(&mut flow);
    let old = flow.preview(OWNER, &rows, Scope::History).unwrap().proposal;
    let next = flow.preview(OWNER, &rows, Scope::Future).unwrap().proposal;
    assert_eq!(flow.confirm(OWNER, old, true), Err(Error::StaleProposal));
    assert_eq!(flow.cancel(OWNER, old), Err(Error::StaleProposal));
    flow.cancel(OWNER, next).unwrap();
    assert_eq!(flow.confirm(OWNER, next, true), Err(Error::StaleProposal));

    let declined = flow.preview(OWNER, &rows, Scope::History).unwrap().proposal;
    assert_eq!(
        flow.confirm(OWNER, declined, false),
        Err(Error::NotApproved)
    );
    assert_eq!(
        flow.confirm(OWNER, declined, true),
        Err(Error::StaleProposal)
    );

    let current = flow.preview(OWNER, &rows, Scope::History).unwrap().proposal;
    let mut other = Workflow::open(open(&dir), || NOW);
    let foreign = select(&mut other);
    assert_eq!(
        other.preview(OWNER, &rows, Scope::History),
        Err(Error::StaleList)
    );
    let alternate = other
        .preview(OWNER, &foreign, Scope::History)
        .unwrap()
        .proposal;
    assert_eq!(
        other.confirm(OWNER, current, true),
        Err(Error::StaleProposal)
    );
    other.cancel(OWNER, alternate).unwrap();
    let refreshed = select(&mut flow);
    assert_ne!(rows, refreshed);
    assert_eq!(
        flow.confirm(OWNER, current, true),
        Err(Error::StaleProposal)
    );
    assert_eq!(
        flow.preview(OWNER, &rows, Scope::History),
        Err(Error::StaleList)
    );
    assert_eq!(rules(&db), 0);
}

#[test]
fn invalid_replacement_and_changed_listing_cannot_authorize_an_old_selection() {
    let (dir, db) = fixture();
    db.execute("INSERT INTO earnings(platform,source,date,balance) VALUES('other','server','1970-01-03',4)", []).unwrap();
    let mut flow = Workflow::open(open(&dir), || NOW);
    let rows = select(&mut flow);
    let proposal = flow
        .preview(OWNER, &rows[..2], Scope::History)
        .unwrap()
        .proposal;
    for bad in [vec![], vec![rows[0]; 2], vec![rows[0]; 257], rows.clone()] {
        assert_eq!(
            flow.preview(OWNER, &bad, Scope::History),
            Err(Error::InvalidSelection)
        );
    }
    assert_eq!(
        flow.confirm(OWNER, proposal, true),
        Err(Error::StaleProposal)
    );
    db.execute(
        "UPDATE earnings SET balance=17 WHERE source='server' AND date='1970-01-04'",
        [],
    )
    .unwrap();
    assert_eq!(
        flow.preview(OWNER, &rows[..2], Scope::History),
        Err(Error::StaleList)
    );
    assert_eq!(rules(&db), 0);
}

#[test]
fn concurrent_edit_expiry_and_failed_write_all_consume_the_review() {
    let (dir, db) = fixture();
    let now = Cell::new(NOW);
    let mut flow = Workflow::open(open(&dir), || now.get());
    let rows = select(&mut flow);
    let proposal = flow.preview(OWNER, &rows, Scope::Future).unwrap().proposal;
    db.execute("UPDATE earnings SET daily_low=0 WHERE id=1", [])
        .unwrap();
    let original = raw(&db);
    assert_eq!(
        flow.confirm(OWNER, proposal, true),
        Err(Error::StaleProposal)
    );
    let rows = select(&mut flow);
    let expired = flow.preview(OWNER, &rows, Scope::History).unwrap().proposal;
    now.set(NOW + 901);
    assert_eq!(
        flow.confirm(OWNER, expired, true),
        Err(Error::StaleProposal)
    );
    now.set(NOW);
    assert_eq!(
        flow.confirm(OWNER, expired, true),
        Err(Error::StaleProposal)
    );

    let rows = select(&mut flow);
    let proposal = flow.preview(OWNER, &rows, Scope::History).unwrap().proposal;
    db.execute_batch(
        "CREATE TRIGGER fail_second BEFORE INSERT ON account_rules
         WHEN EXISTS(SELECT 1 FROM account_rules)
         BEGIN SELECT RAISE(ABORT,'synthetic-worker-identifier'); END;",
    )
    .unwrap();
    let error = flow.confirm(OWNER, proposal, true).unwrap_err();
    assert_eq!(error, Error::Unavailable);
    assert!(!format!("{error:?} {error}").contains(WORKER));
    db.execute_batch("DROP TRIGGER fail_second").unwrap();
    assert_eq!(
        flow.confirm(OWNER, proposal, true),
        Err(Error::StaleProposal)
    );
    assert_eq!(rules(&db), 0);
    assert_totals(&db, 24.0, 4.0);
    assert_eq!(raw(&db), original);
}
