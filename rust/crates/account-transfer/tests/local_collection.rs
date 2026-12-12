use std::path::Path;

use cashpilot_account_decisions::{Caller, Error, Scope, Selection, Service};
use cashpilot_account_transfer::{Heartbeat, Outcome, push, receive};
use cashpilot_collection_api::{Rates, run_account_batch};
use cashpilot_collection_runtime::{Context, Job, Response, Runtime, Stream};
use cashpilot_readings::{DESKTOP_SOURCE, write_desktop};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use tempfile::tempdir;

const DAY: i64 = 86_400;
const NOW: i64 = 1_735_732_800; // 2025-01-01 noon UTC
const ID: &str = "0faeca01-0000-4000-8000-000000000001";
const SLUG: &str = "repocket";
const OWNER: Caller = Caller::Owner(1);
const READY: Heartbeat<'static> = Heartbeat {
    target: "https://example.invalid",
    client_id: "worker-a",
    sent_worker_key: true,
    received_worker_key: false,
    earnings_account_ids: true,
};

fn stream(source: &str) -> Stream {
    Stream::new(SLUG, source, Some(ID)).unwrap()
}

fn repocket(source: &str, cents: u32) -> Job {
    Job {
        stream: stream(source),
        arguments: json!({}),
        context: Context::default(),
        responses: vec![Response {
            method: "GET".into(),
            path_suffix: "/reports/current".into(),
            status: 200,
            json: json!({"centsCredited": cents}),
            text: None,
            final_path: None,
        }],
    }
}

fn collect(db: &mut Connection, dir: &Path, samples: &[(i64, u32, u32)]) {
    let mut store = Store::open_with_accounts(dir).unwrap();
    let mut desktop = Runtime::default();
    for &(at, server_cents, desktop_cents) in samples {
        let batch = run_account_batch(
            db,
            at,
            vec![repocket("server", server_cents)],
            &Rates::default(),
        )
        .unwrap();
        let (source, reading) = batch.readings().next().unwrap();
        assert_eq!(source, &stream("server"));
        assert_eq!(reading.balance, Some(f64::from(server_cents) / 100.0));
        assert_eq!(reading.currency.as_deref(), Some("USD"));

        let batch = desktop.run_batch(at, [repocket(DESKTOP_SOURCE, desktop_cents)]);
        let (local, reading) = batch.readings().next().unwrap();
        write_desktop(&mut store, local, reading, at, None).unwrap();
    }
    store.close().unwrap();

    let mut local = Connection::open(dir.join(DATABASE_NAME)).unwrap();
    let now = samples.last().unwrap().0;
    let result = push(
        &mut local,
        READY,
        now,
        || true,
        |_, body| receive(db, READY.client_id, &[SLUG], now, body),
    )
    .unwrap();
    assert!(
        matches!(result, Outcome::Confirmed { imported, skipped: 0, .. } if imported == samples.len())
    );
}

fn check(path: &Path, linked: bool, [server, worker]: [f64; 2], [held, accrued]: [f64; 2]) {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let ledger = cashpilot_account_history::load(&db).unwrap();
    let today = NOW / DAY;
    let local = stream("server");
    let remote = stream(READY.client_id);
    for (source, last) in [(&local, server), (&remote, worker)] {
        let closes: Vec<_> = ledger.raw(source).map(|r| (r.day, r.balance)).collect();
        assert_eq!(
            closes,
            [(today - 2, 10.0), (today - 1, 11.0), (today, last)]
        );
    }
    let rows: i64 = db
        .query_row("SELECT count(*) FROM earnings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 6);
    let rules: i64 = db
        .query_row("SELECT count(*) FROM account_rules", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rules, if linked { 2 } else { 0 });
    for day in today - 2..=today {
        let group = ledger.group(&local, day);
        assert_eq!(group.is_some(), linked);
        assert_eq!(group, ledger.group(&remote, day));
    }
    let report = ledger.report(SLUG, today);
    assert_eq!(report.latest(Some("USD")), Some(held));
    assert_eq!(report.total.accrued_usd, Some(accrued));
}

#[test]
fn identical_server_and_desktop_closes_require_an_explicit_history_link() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("server.db");
    migrate(&path, SkipForCompatibility).unwrap();
    let mut db = Connection::open(&path).unwrap();
    cashpilot_account_schema::upgrade(&mut db).unwrap();
    // The host already registered this fixture before collection began.
    db.execute(
        "INSERT INTO collector_accounts(platform, account_id, setting) VALUES(?1, ?2, 'synthetic')",
        [SLUG, ID],
    )
    .unwrap();
    collect(
        &mut db,
        dir.path(),
        &[
            (NOW - 2 * DAY, 1000, 1000),
            (NOW - DAY, 1100, 1100),
            (NOW, 1200, 1200),
        ],
    );
    check(&path, false, [12.0, 12.0], [24.0, 4.0]);

    let selection = {
        let mut decisions = Service::new(&mut db, || NOW);
        let accounts = decisions.accounts(OWNER).unwrap();
        assert_eq!(accounts.len(), 2);
        assert!(
            accounts
                .iter()
                .all(|a| a.account_id.as_deref() == Some(ID) && a.canonical_id.is_none())
        );
        let selection = Selection {
            ids: accounts.into_iter().map(|a| a.id).collect(),
            scope: Scope::History,
        };
        let mut preview = decisions.preview(OWNER, &selection).unwrap();
        let review = preview.review();
        assert_eq!(review.before.balances["USD"], 24.0);
        assert_eq!(review.before.accrued_usd, Some(4.0));
        assert_eq!(review.after.balances["USD"], 12.0);
        assert_eq!(review.after.accrued_usd, Some(2.0));
        assert_eq!(review.changes.len(), 3);
        check(&path, false, [12.0, 12.0], [24.0, 4.0]);
        assert!(matches!(
            decisions.confirm(OWNER, &selection, &mut preview, false),
            Err(Error::NotApproved)
        ));
        selection
    };
    drop(db);
    check(&path, false, [12.0, 12.0], [24.0, 4.0]);

    {
        let mut db = Connection::open(&path).unwrap();
        let mut decisions = Service::new(&mut db, || NOW);
        let mut preview = decisions.preview(OWNER, &selection).unwrap();
        decisions
            .confirm(OWNER, &selection, &mut preview, true)
            .unwrap();
        assert!(matches!(
            decisions.confirm(OWNER, &selection, &mut preview, true),
            Err(Error::StalePreview)
        ));
    }
    check(&path, true, [12.0, 12.0], [12.0, 2.0]);

    // The later worker import keeps its own correction. The server wins the linked day.
    let mut db = Connection::open(&path).unwrap();
    collect(&mut db, dir.path(), &[(NOW + 60, 1300, 1400)]);
    drop(db);
    check(&path, true, [13.0, 14.0], [13.0, 3.0]);
}
