use cashpilot_account_history::load;
use cashpilot_account_readings::{Error, write_balance};
use cashpilot_account_schema::upgrade;
use cashpilot_collection_api::{Rates, run_account_batch, run_server_batch};
use cashpilot_collection_runtime::{Context, Job, Rejection, Response, State, Stream};
use cashpilot_earnings::Reading;
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

const DAY: i64 = 86_400;
const A: &str = "ace00000-0000-4000-8000-000000000001";
const B: &str = "ace00000-0000-4000-8000-000000000002";

fn database() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("synthetic.db");
    migrate(&path, SkipForCompatibility).unwrap();
    let mut db = Connection::open(path).unwrap();
    upgrade(&mut db).unwrap();
    // Fixed registrations in the fixture, present before any job runs.
    db.execute(
        "INSERT INTO collector_accounts(platform, account_id, setting)
         VALUES ('bytelixir', ?1, 'synthetic'), ('repocket', ?2, 'synthetic')",
        [A, B],
    )
    .unwrap();
    (dir, db)
}

fn get(path: &str, status: u16, json: Value) -> Response {
    Response {
        method: "GET".into(),
        path_suffix: path.into(),
        status,
        json,
        text: None,
        final_path: None,
    }
}

fn job(platform: &str, id: Option<&str>, responses: Vec<Response>) -> Job {
    Job {
        stream: Stream::new(platform, "server", id).unwrap(),
        arguments: json!({}),
        context: Context::default(),
        responses,
    }
}

fn credit(cents: u32) -> Job {
    job(
        "repocket",
        Some(B),
        vec![get(
            "/reports/current",
            200,
            json!({"centsCredited": cents}),
        )],
    )
}

fn pool(body: Value) -> Job {
    let address = format!("bc1{}", "q".repeat(39));
    Job {
        arguments: json!({"address":address}),
        ..job(
            "ocean",
            None,
            vec![get(&format!("/statsnap/{address}"), 200, body)],
        )
    }
}

fn fallback(id: Option<&str>, balance: f64) -> Job {
    job(
        "bytelixir",
        id,
        vec![
            get("/", 503, json!({})),
            get("/api/v1/user", 200, json!({"data":{"balance":balance}})),
        ],
    )
}

#[test]
fn bytelixir_uses_only_the_exact_stream_as_of_the_observation() {
    let (_dir, mut db) = database();
    let rates = Rates::new();
    // All three unrelated histories would incorrectly permit the fallback.
    for (source, id) in [("server", None), ("server", Some(B)), ("peer", Some(A))] {
        let stream = Stream::new("bytelixir", source, id).unwrap();
        let close = Reading {
            day: 2,
            balance: 0.5,
            currency: "USD".into(),
            earned: None,
            fx_rate_usd: None,
        };
        write_balance(&mut db, &stream, &close, None, 2 * DAY).unwrap();
    }
    let attempt = |db: &mut Connection, day: i64, amount: f64| {
        let batch =
            run_account_batch(db, day * DAY, vec![fallback(Some(A), amount)], &rates).unwrap();
        batch.attempts.into_iter().next().unwrap().result.unwrap()
    };
    assert_eq!(attempt(&mut db, 3, 1.0).state, State::Error);

    let page = |text: &str| {
        job(
            "bytelixir",
            Some(A),
            vec![Response {
                text: Some(text.into()),
                ..get("/", 200, json!({}))
            }],
        )
    };
    for (day, text) in [
        (1, "<span>$</span>2.00<span>00</span>"),
        (5, "<span>$</span>8.00<span>00</span>"),
    ] {
        run_account_batch(&mut db, day * DAY, vec![page(text)], &rates).unwrap();
    }
    assert_eq!(attempt(&mut db, 3, 1.0).state, State::Error);
    let recovered = attempt(&mut db, 4, 2.5);
    assert!(recovered.warning);
    assert_eq!(recovered.balance, Some(2.5));
    // A newer tagged close must not raise the legacy stream's baseline.
    let legacy = run_account_batch(&mut db, 6 * DAY, vec![fallback(None, 1.0)], &rates).unwrap();
    assert_eq!(legacy.readings().count(), 1);
    let ledger = load(&db).unwrap();
    let stream = Stream::new("bytelixir", "server", Some(A)).unwrap();
    assert_eq!(
        ledger
            .raw(&stream)
            .map(|r| (r.day, r.balance))
            .collect::<Vec<_>>(),
        [(1, 2.0), (4, 2.5), (5, 8.0)]
    );
}

#[test]
fn failed_unknown_and_rejected_jobs_preserve_history_but_zero_is_a_close() {
    let (_dir, mut db) = database();
    let rates = Rates::from([("BTC".into(), 25_000.0)]);
    let success = pool(json!({"result":{"unpaid":0.125}}));
    let ocean = success.stream.clone();
    let repocket = credit(625);
    let tagged = repocket.stream.clone();
    run_account_batch(&mut db, DAY, vec![success, repocket], &rates).unwrap();

    let outage = || {
        vec![
            pool(json!({"error":"No such user"})),
            job(
                "repocket",
                Some(B),
                vec![get("/reports/current", 503, json!({}))],
            ),
            job("earnfm", None, vec![]),
        ]
    };
    let failed = run_account_batch(&mut db, 2 * DAY, outage(), &rates).unwrap();
    assert_eq!(failed.readings().count(), 0);
    assert_eq!(
        failed.attempts[0].result.as_ref().unwrap().state,
        State::Unknown
    );
    assert_eq!(
        failed.attempts[1].result.as_ref().unwrap().state,
        State::Error
    );
    assert!(matches!(
        failed.attempts[2].result,
        Err(Rejection::Collector(_))
    ));

    let mixed = run_account_batch(
        &mut db,
        3 * DAY,
        vec![pool(json!({"error":"No such user"})), credit(0)],
        &rates,
    )
    .unwrap();
    assert_eq!(mixed.readings().count(), 1);
    let ledger = load(&db).unwrap();
    assert_eq!(
        ledger
            .raw(&ocean)
            .map(|r| (r.day, r.balance, r.fx_rate_usd))
            .collect::<Vec<_>>(),
        [(1, 0.125, Some(25_000.0))]
    );
    assert_eq!(
        ledger
            .raw(&tagged)
            .map(|r| (r.day, r.balance))
            .collect::<Vec<_>>(),
        [(1, 6.25), (3, 0.0)]
    );
}

#[test]
fn protocol_retry_duplicate_stream_and_repeated_batch_accrue_one_delta() {
    let (dir, mut db) = database();
    let rates = Rates::new();
    run_account_batch(&mut db, DAY, vec![credit(200)], &rates).unwrap();
    for at in [2 * DAY, 2 * DAY + 1] {
        let mut retry = credit(450);
        retry
            .responses
            .insert(0, get("/reports/current", 401, json!({})));
        let batch = run_account_batch(&mut db, at, vec![retry, credit(999)], &rates).unwrap();
        assert_eq!(batch.configured, 1);
        assert_eq!(batch.attempts[1].result, Err(Rejection::DuplicateStream));
    }
    drop(db);
    let reopened = Connection::open(dir.path().join("synthetic.db")).unwrap();
    let report = load(&reopened).unwrap().report("repocket", 2);
    assert_eq!(report.latest(Some("USD")), Some(4.5));
    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.total.accrued_usd, Some(2.5));
}

#[test]
fn invalid_tail_prevents_partial_writes_and_cannot_seed_a_fallback() {
    let (_dir, mut db) = database();
    let rates = Rates::new();
    let mut nodes = job("mysterium", None, vec![get("/api/v2/node", 200, json!({}))]);
    nodes.context.node_readings = Some(vec![json!({"node":"fixture","balance":1,"lifetime":2})]);
    let mut first = fallback(Some(A), 1.5);
    first.context.previous_balance = Some(1.0);
    assert!(matches!(
        run_account_batch(&mut db, DAY, vec![first, nodes], &rates),
        Err(Error::UnsupportedSettlement)
    ));
    let next = run_account_batch(&mut db, 2 * DAY, vec![fallback(Some(A), 2.0)], &rates).unwrap();
    assert_eq!(next.readings().count(), 0);

    let mut stale = credit(200);
    stale.stream = Stream::new("repocket", "server", Some(A)).unwrap();
    assert!(matches!(
        run_account_batch(&mut db, DAY, vec![credit(100), stale], &rates),
        Err(Error::StaleStream)
    ));
    let count: i64 = db
        .query_row("SELECT count(*) FROM earnings", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn v22_lookup_rejects_v21_and_leaves_the_legacy_worker_usable() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    migrate(&path, SkipForCompatibility).unwrap();
    let mut db = Connection::open(path).unwrap();
    let rates = Rates::new();
    assert!(matches!(
        run_account_batch(&mut db, DAY, vec![fallback(None, 1.0)], &rates),
        Err(Error::UnsupportedSchema)
    ));
    let legacy = pool(json!({"result":{"unpaid":0.125}}));
    let batch = run_server_batch(&mut db, DAY, vec![legacy], &rates).unwrap();
    assert_eq!(batch.readings().count(), 1);
}
