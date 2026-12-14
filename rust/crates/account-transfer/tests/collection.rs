use std::path::Path;

use cashpilot_account_transfer::{Error, Heartbeat, Outcome, push, receive};
use cashpilot_collectors::{Context, Input, Output, Response, State, parse};
use cashpilot_dashboard::{Status, Valuation};
use cashpilot_dashboard_store::{Database, Service, dashboard};
use cashpilot_earnings::Stream;
use cashpilot_pricing::Rates;
use cashpilot_readings::{DESKTOP_SOURCE, load_desktop, write_desktop};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use tempfile::tempdir;

const DAY: i64 = 86_400;
const NOW: i64 = 1_735_732_800; // 2025-01-01 noon UTC
const ID: &str = "0faeca01-0000-4000-8000-000000000001";
const SERVICE: Service<'static> = Service {
    slug: "repocket",
    name: "Repocket",
    status: Status::Running,
};
const READY: Heartbeat<'static> = Heartbeat {
    target: "https://example.invalid",
    client_id: "worker-a",
    sent_worker_key: true,
    received_worker_key: false,
    earnings_account_ids: true,
};

fn replay(id: &str) -> Output {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../compat/collectors/fixtures/repocket.json"
    ))
    .unwrap();
    assert_eq!(fixture["slug"], SERVICE.slug);
    let case = fixture["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["id"] == id)
        .unwrap();
    let responses = case["responses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| Response {
            method: r["method"].as_str().unwrap().into(),
            path_suffix: r["path_suffix"].as_str().unwrap().into(),
            status: r["status"].as_u64().unwrap().try_into().unwrap(),
            json: r["json"].clone(),
            text: None,
            final_path: None,
        })
        .collect();
    let input = Input::new(
        fixture["arguments"].clone(),
        fixture["now_unix"].as_i64(),
        Context::default(),
        responses,
    );
    let output = parse(SERVICE.slug, input).unwrap();
    assert_eq!(output.state, State::Reading);
    assert_eq!(output.currency.as_deref(), Some("USD"));
    assert_eq!(output.balance, case["expected"]["balance"].as_f64());
    output
}

fn assert_dashboard(db: Database<'_>, at: i64, held: f64) {
    let view = dashboard(db, &[SERVICE], &Rates::default(), at).unwrap();
    assert_eq!(view.services.len(), 1);
    assert_eq!(view.services[0].currency.as_deref(), Some("USD"));
    assert_eq!(view.services[0].balance, Some(held));
    assert_eq!(view.summary.unwrap().valuation(), Valuation::Priced(held));
}

fn assert_server(path: &Path) {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let count: i64 = db
        .query_row("SELECT count(*) FROM earnings", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 2);
    let ledger = cashpilot_account_history::load(&db).unwrap();
    let stream = Stream::new(SERVICE.slug, READY.client_id, Some(ID)).unwrap();
    let closes: Vec<_> = ledger.raw(&stream).map(|r| (r.day, r.balance)).collect();
    assert_eq!(closes, [(NOW / DAY - 1, 0.0), (NOW / DAY, 6.25)]);
    assert_eq!(
        ledger.report(SERVICE.slug, NOW / DAY).total.accrued_usd,
        Some(6.25)
    );
    assert_dashboard(
        Database::Server {
            db: &db,
            fiat_updated: Some(NOW),
            crypto_updated: Some(NOW),
        },
        NOW,
        6.25,
    );
}

#[test]
fn recorded_closes_survive_desktop_upgrade_and_incomplete_import_acknowledgement() {
    let dir = tempdir().unwrap();
    let desktop = dir.path().join(DATABASE_NAME);
    let server = dir.path().join("server.db");
    let legacy = Stream::new(SERVICE.slug, DESKTOP_SOURCE, None).unwrap();
    let account = Stream::new(SERVICE.slug, DESKTOP_SOURCE, Some(ID)).unwrap();
    let zero = replay("zero");
    let balance = replay("desktop-success");

    let mut baseline = Store::open(dir.path()).unwrap();
    write_desktop(&mut baseline, &legacy, &balance, NOW - 2 * DAY, None).unwrap();
    baseline.close().unwrap();

    let mut store = Store::open_with_accounts(dir.path()).unwrap();
    for (stream, reading, at) in [
        // The last observation wins even when it drops to zero.
        (&account, &balance, NOW - DAY - 1),
        (&account, &zero, NOW - DAY),
        (&account, &balance, NOW - 1),
        (&legacy, &balance, NOW),
    ] {
        write_desktop(&mut store, stream, reading, at, None).unwrap();
    }
    store.close().unwrap();

    let store = Store::open_with_accounts(dir.path()).unwrap();
    let rows = load_desktop(&store).unwrap();
    let closes: Vec<_> = rows.iter().map(|(s, r)| (s, r.day, r.balance)).collect();
    assert_eq!(
        closes,
        [
            (&legacy, NOW / DAY - 2, 6.25),
            (&account, NOW / DAY - 1, 0.0),
            (&account, NOW / DAY, 6.25),
            (&legacy, NOW / DAY, 6.25),
        ]
    );
    for (at, held) in [(NOW - 2 * DAY, 6.25), (NOW - DAY, 0.0), (NOW, 6.25)] {
        assert_dashboard(
            Database::Desktop {
                store: &store,
                display: "USD",
                updated: Some(at),
            },
            at,
            held,
        );
    }
    store.close().unwrap();

    migrate(&server, SkipForCompatibility).unwrap();
    let mut remote = Connection::open(&server).unwrap();
    cashpilot_account_schema::upgrade(&mut remote).unwrap();
    let mut local = Connection::open(&desktop).unwrap();
    let mut sent = Vec::new();
    let failed = push(
        &mut local,
        READY,
        NOW,
        || true,
        |_, body| {
            sent = body.to_vec();
            receive(&mut remote, READY.client_id, &[SERVICE.slug], NOW, body)?;
            // Both closes committed, but the reply accounts for only one.
            Ok(br#"{"status":"ok","imported":1}"#.to_vec())
        },
    );
    assert!(matches!(failed, Err(Error::Incomplete)));
    drop(local);
    drop(remote);
    assert_server(&server);

    let mut local = Connection::open(&desktop).unwrap();
    let checkpoints: i64 = local
        .query_row("SELECT count(*) FROM earnings_imports", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(checkpoints, 0);
    let mut remote = Connection::open(&server).unwrap();
    let retry = push(
        &mut local,
        READY,
        NOW,
        || true,
        |_, body| {
            assert_eq!(body, sent.as_slice());
            receive(&mut remote, READY.client_id, &[SERVICE.slug], NOW, body)
        },
    )
    .unwrap();
    assert_eq!(
        retry,
        Outcome::Confirmed {
            through: 5,
            imported: 2,
            skipped: 0
        }
    );
    drop(remote);
    assert_server(&server);
    assert_eq!(
        push(&mut local, READY, NOW, || true, |_, _| panic!()).unwrap(),
        Outcome::CaughtUp
    );
    drop(local);
    let store = Store::open_with_accounts(dir.path()).unwrap();
    assert_eq!(load_desktop(&store).unwrap(), rows);
}
