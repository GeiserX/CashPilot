use cashpilot_scheduler::{Action, Clock, Config, Job, Outcome, Restored, Scheduler};
use cashpilot_scheduler_runtime::{Failed, Stamp, Stamps};
use cashpilot_scheduler_store::start;
use cashpilot_store_server::{
    CredentialMigration::SkipForCompatibility, SCHEMA_VERSION, migrate, upgrade_to_v4,
};
use rusqlite::{Connection, functions::FunctionFlags};
use std::sync::mpsc::sync_channel;
use std::task::{Context, Waker};
use std::time::Duration;
use tokio::runtime::Builder;

const WALL: Duration = Duration::new(1_700_000_000, 123_456_000);
const WEEK: Duration = Duration::from_secs(604_800);

fn database() -> (tempfile::TempDir, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("private.db");
    migrate(&path, SkipForCompatibility).unwrap();
    (dir, Connection::open(path).unwrap())
}

fn restore(db: Connection) -> Restored {
    let (stamps, worker) = start(db).unwrap();
    let state = Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(stamps.restore());
    worker.shutdown().unwrap();
    state
}

fn startup(wall: Duration, state: Restored) -> (Scheduler, Vec<Action>) {
    let now = Clock {
        wall,
        monotonic: Duration::ZERO,
    };
    Scheduler::start(Config::default(), now, now, state)
}

fn vacuum(actions: &[Action]) -> Option<cashpilot_scheduler::Run> {
    actions.iter().find_map(|action| match action {
        Action::Run(run) if run.job == Job::DbVacuum => Some(*run),
        _ => None,
    })
}

#[test]
fn persisted_vacuum_skips_restart_until_exactly_one_week() {
    let (dir, db) = database();
    db.execute(
        "INSERT INTO config(key,value) VALUES ('_last_vacuum_at','bad')",
        [],
    )
    .unwrap();
    let rt = Builder::new_current_thread().build().unwrap();
    let (stamps, worker) = start(db).unwrap();
    let state = rt.block_on(stamps.restore());
    assert_eq!(state.last_vacuum_at, None);
    let (mut scheduler, actions) = startup(WALL, state);
    let now = Clock {
        wall: WALL,
        monotonic: Duration::ZERO,
    };
    let finished = scheduler.finish(vacuum(&actions).unwrap(), now, Outcome::Success);
    let [Action::SaveVacuumStamp(at)] = finished.as_slice() else {
        panic!("missing vacuum stamp")
    };
    rt.block_on(stamps.save(Stamp::Vacuum(*at))).unwrap();
    assert_eq!(
        rt.block_on(stamps.save(Stamp::Vacuum(Duration::MAX))),
        Err(Failed)
    );
    worker.shutdown().unwrap();

    let db = Connection::open(dir.path().join("private.db")).unwrap();
    let value: String = db
        .query_row(
            "SELECT value FROM config WHERE key='_last_vacuum_at' AND updated_at IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(value, "2023-11-14T22:13:20.123456+00:00");
    let state = restore(db);
    assert_eq!(state.last_vacuum_at, Some(WALL));
    assert!(vacuum(&startup(WALL + WEEK - Duration::from_nanos(1), state).1).is_none());
    assert!(vacuum(&startup(WALL + WEEK, state).1).is_some());
}

#[test]
fn unreadable_attempt_preserves_eligible_alerts_and_an_offset_vacuum() {
    let (_dir, db) = database();
    db.execute_batch(
        "DROP TABLE collection_status;
         INSERT INTO alerts(kind,subject) VALUES ('payout','demo');
         INSERT INTO config(key,value) VALUES ('_last_vacuum_at','2023-11-14T23:13:20.123456+01:00');"
    ).unwrap();
    let state = restore(db);
    assert_eq!(state.last_collection_attempt, None);
    assert!(state.has_alerts_or_earnings);
    assert_eq!(state.last_vacuum_at, Some(WALL));
    let health = startup(WALL, state).0.health();
    assert!(health.collected);
    assert_eq!(health.alert, None);
}

#[test]
fn legacy_evidence_restores_without_an_attempt() {
    for rows in [
        "INSERT INTO alerts(kind,subject) VALUES ('notice','demo')",
        "INSERT INTO earnings(platform,balance,date) VALUES ('demo',0,'2023-11-14')",
    ] {
        let (_dir, db) = database();
        db.execute_batch(rows).unwrap();
        let state = restore(db);
        assert_eq!(state.last_collection_attempt, None);
        assert!(state.has_alerts_or_earnings);
        assert!(startup(WALL, state).0.health().collected);
    }
}

#[test]
fn history_warning_and_activity_are_not_collection_evidence() {
    for rows in [
        "INSERT INTO alerts(kind,subject) VALUES ('activity_mail','demo')",
        "INSERT INTO alerts(kind,subject,message) VALUES ('collector','demo',x'ff')",
        "INSERT INTO alerts(kind,subject,category,refused_at) VALUES ('account_disabled','demo','log','2023-01-01T00:00:00Z');
         INSERT INTO config(key,value) VALUES ('_balance_read_at:demo','2023-01-02T00:00:00Z')",
    ] {
        let (_dir, db) = database();
        db.execute_batch(rows).unwrap();
        let state = restore(db);
        assert!(!state.has_alerts_or_earnings);
        assert!(!startup(WALL, state).0.health().collected);
    }
}

#[test]
fn earnings_and_attempt_survive_bad_history_and_unreadable_time() {
    for value in ["2024-06-01T01:02:03", "1969-12-31T23:59:59Z", "invalid"] {
        let (_dir, db) = database();
        db.execute_batch(
            "INSERT INTO alerts(kind,subject,message) VALUES ('collector','demo',x'ff');
             INSERT INTO earnings(platform,balance,date) VALUES ('demo',0,'2023-11-14');
             INSERT INTO collection_status(id,succeeded) VALUES (1,0);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO config(key,value) VALUES ('_last_vacuum_at',?1)",
            [value],
        )
        .unwrap();
        let state = restore(db);
        assert_eq!(state.last_collection_attempt, Some(false));
        assert!(state.has_alerts_or_earnings);
        assert_eq!(state.last_vacuum_at, None);
    }
}

#[test]
fn cancelled_in_flight_success_cannot_overwrite_the_next_attempt() {
    let (dir, db) = database();
    let limit = Duration::from_secs(5);
    let (entered, waiting) = sync_channel(1);
    let (release, blocked) = sync_channel(1);
    db.create_scalar_function("hold_success", 0, FunctionFlags::SQLITE_UTF8, move |_| {
        entered.send(()).unwrap();
        blocked.recv_timeout(limit).unwrap();
        Ok(0_i64)
    })
    .unwrap();
    db.execute_batch(
        "CREATE TABLE writes (succeeded INTEGER);
         CREATE TEMP TRIGGER record_write AFTER INSERT ON collection_status BEGIN
             INSERT INTO writes VALUES (NEW.succeeded);
             SELECT hold_success() WHERE NEW.succeeded = 1;
         END;",
    )
    .unwrap();
    let rt = Builder::new_current_thread().build().unwrap();
    let (stamps, worker) = start(db).unwrap();
    let (mut scheduler, _) = startup(WALL, Restored::default());
    let Action::BeginCollection(run) = scheduler.collect_now(Clock::default())[0] else {
        panic!("no attempt")
    };
    let mut context = Context::from_waker(Waker::noop());
    let mut stale = Box::pin(stamps.save(Stamp::Success));
    assert!(stale.as_mut().poll(&mut context).is_pending());
    waiting.recv_timeout(limit).unwrap();
    drop(stale);

    let mut next = Box::pin(stamps.save(Stamp::Attempt(run)));
    assert!(next.as_mut().poll(&mut context).is_pending());
    // The worker is inside SQLite and the single waiting slot is occupied.
    assert_eq!(rt.block_on(stamps.save(Stamp::Vacuum(WALL))), Err(Failed));
    release.send(()).unwrap();
    // Teardown must drain the accepted attempt without its receiver running.
    worker.shutdown().unwrap();
    rt.block_on(next).unwrap();
    assert_eq!(rt.block_on(stamps.save(Stamp::Success)), Err(Failed));

    let db = Connection::open(dir.path().join("private.db")).unwrap();
    let writes: String = db
        .query_row("SELECT group_concat(succeeded) FROM writes", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(writes, "0");
    assert_eq!(restore(db).last_collection_attempt, Some(false));
}

#[test]
fn rejects_unmigrated_or_already_borrowed_transactions() {
    assert!(start(Connection::open_in_memory().unwrap()).is_err());
    let (_dir, db) = database();
    db.execute_batch("BEGIN").unwrap();
    assert!(start(db).is_err());
}

#[test]
fn accepts_every_account_schema() {
    for version in 22..=SCHEMA_VERSION {
        let (_dir, db) = database();
        db.pragma_update(None, "user_version", version).unwrap();
        let (_stamps, worker) = start(db).unwrap();
        worker.shutdown().unwrap();
    }
}

#[test]
fn round_trips_scheduler_state_on_v4_upgraded_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("upgraded.db");
    let report = upgrade_to_v4(&path).unwrap();
    assert_eq!(report.current_version, SCHEMA_VERSION);

    let rt = Builder::new_current_thread().build().unwrap();
    let db = Connection::open(&path).unwrap();
    let (stamps, worker) = start(db).unwrap();
    let (mut scheduler, _) = startup(WALL, Restored::default());
    let Action::BeginCollection(run) = scheduler.collect_now(Clock::default())[0] else {
        panic!("expected BeginCollection action");
    };
    rt.block_on(stamps.save(Stamp::Attempt(run))).unwrap();
    rt.block_on(stamps.save(Stamp::Success)).unwrap();
    rt.block_on(stamps.save(Stamp::Vacuum(WALL))).unwrap();
    worker.shutdown().unwrap();

    let restored = restore(Connection::open(&path).unwrap());
    assert_eq!(restored.last_collection_attempt, Some(true));
    assert_eq!(restored.last_vacuum_at, Some(WALL));
}
