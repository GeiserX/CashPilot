use std::time::Duration;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use cashpilot_collection_api::{Caller, Fixture, Memory, routes, routes_with};
use cashpilot_earnings::Ledger;
use cashpilot_scheduler::{Clock, CollectionAlert};
use serde_json::{Value, json};
use tower::ServiceExt;

const DAY: u64 = 86_400;

fn response(path: &str, status: u16, body: Value) -> Value {
    json!({"method":"GET", "path_suffix":path, "status":status, "json":body})
}

fn credit(cents: u32) -> Value {
    response("/reports/current", 200, json!({"centsCredited":cents}))
}

fn repocket(responses: Vec<Value>) -> Value {
    json!({"slug":"repocket", "responses":responses})
}

fn pool(body: Value) -> Value {
    let address = format!("bc1{}", "q".repeat(39));
    json!({
        "slug":"ocean", "arguments":{"address":address},
        "responses":[response(&format!("/statsnap/{address}"), 200, body)]
    })
}

fn fixture(now: u64, jobs: Vec<Value>) -> Value {
    json!({"now":now, "jobs":jobs, "rates":{"BTC":25000.0}})
}

async fn request(app: &Router, role: Option<&str>, data: Value) -> (StatusCode, Value) {
    // A body is never a source of caller identity or provider observations.
    let mut request = Request::post("/api/collect")
        .body(Body::from(r#"{"role":"owner","jobs":[]}"#))
        .unwrap();
    if let Some(role) = role {
        request.extensions_mut().insert(Caller {
            uid: 1,
            role: role.into(),
        });
    }
    request.extensions_mut().insert(Fixture(data));
    let reply = app.clone().oneshot(request).await.unwrap();
    let status = reply.status();
    let bytes = to_bytes(reply.into_body(), 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn post(app: &Router, role: &str, data: Value) {
    assert_eq!(
        request(app, Some(role), data).await,
        (StatusCode::OK, json!({"status":"collection_started"}))
    );
}

#[tokio::test]
async fn guard_precedes_dispatch_and_empty_installations_succeed() {
    let memory = Memory::new().unwrap();
    let app = routes_with(memory.clone());
    for (role, status, detail) in [
        (None, StatusCode::UNAUTHORIZED, "Not authenticated"),
        (Some("reader"), StatusCode::FORBIDDEN, "Read-only token"),
        (
            Some("fleet"),
            StatusCode::FORBIDDEN,
            "The fleet key only enrolls workers",
        ),
        (
            Some("viewer"),
            StatusCode::FORBIDDEN,
            "Insufficient permissions",
        ),
    ] {
        let data = fixture(DAY, vec![repocket(vec![credit(99)])]);
        assert_eq!(
            request(&app, role, data).await,
            (status, json!({"detail":detail}))
        );
    }
    assert_eq!(memory.last_attempt().unwrap(), None);
    assert!(!memory.health().collected);
    assert!(memory.readings().unwrap().is_empty());
    post(&app, "writer", json!({})).await;
    assert_eq!(memory.last_attempt().unwrap(), Some(true));
    let default_app = routes();
    let mut request = Request::post("/api/collect").body(Body::empty()).unwrap();
    request.extensions_mut().insert(Caller {
        uid: 2,
        role: "owner".into(),
    });
    assert_eq!(
        default_app.oneshot(request).await.unwrap().status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn unknown_error_and_rejected_sequences_never_create_or_advance_history() {
    let memory = Memory::new().unwrap();
    let app = routes_with(memory.clone());
    let outage = |at| {
        fixture(
            at,
            vec![
                pool(json!({"error":"No such user"})),
                repocket(vec![response("/reports/current", 503, json!({}))]),
                json!({"slug":"earnfm","responses":[]}),
            ],
        )
    };
    post(&app, "owner", outage(DAY)).await;
    assert!(memory.readings().unwrap().is_empty());
    assert_eq!(memory.last_attempt().unwrap(), Some(false));
    assert_eq!(memory.health().last_success_wall, None);

    post(
        &app,
        "writer",
        fixture(
            2 * DAY,
            vec![
                pool(json!({"result":{"unpaid":0.125}})),
                repocket(vec![credit(625)]),
            ],
        ),
    )
    .await;
    let before = memory.readings().unwrap();
    assert_eq!(before.len(), 2);
    assert_eq!(before[0].1.fx_rate_usd, Some(25000.0));
    assert_eq!(before[1].1.balance, 6.25);
    assert_eq!(memory.last_attempt().unwrap(), Some(true));

    post(&app, "owner", outage(3 * DAY)).await;
    assert_eq!(memory.readings().unwrap(), before);
    assert_eq!(memory.last_attempt().unwrap(), Some(false));
    let health = memory.health();
    assert_eq!(health.last_success_wall, Some(Duration::from_secs(2 * DAY)));
    assert_eq!(health.last_finished_monotonic, Duration::from_secs(3 * DAY));

    post(
        &app,
        "owner",
        fixture(
            4 * DAY,
            vec![
                pool(json!({"error":"No such user"})),
                repocket(vec![credit(0)]),
            ],
        ),
    )
    .await;
    let after = memory.readings().unwrap();
    assert_eq!(after.len(), 3);
    assert_eq!(&after[..2], before.as_slice());
    assert_eq!(
        (after[2].0.platform(), after[2].1.day, after[2].1.balance),
        ("repocket", 4, 0.0)
    );
    assert_eq!(memory.last_attempt().unwrap(), Some(true));
}

#[tokio::test]
async fn protocol_retry_duplicate_job_and_repeated_post_accrue_one_delta() {
    let memory = Memory::new().unwrap();
    let app = routes_with(memory.clone());
    post(
        &app,
        "writer",
        fixture(DAY, vec![repocket(vec![credit(200)])]),
    )
    .await;
    let retry = fixture(
        2 * DAY,
        vec![
            repocket(vec![
                response("/reports/current", 401, json!({})),
                credit(450),
            ]),
            repocket(vec![credit(999)]),
        ],
    );
    post(&app, "owner", retry.clone()).await;
    post(&app, "writer", retry).await;
    let rows = memory.readings().unwrap();
    assert_eq!(rows.len(), 2);
    let mut ledger = Ledger::default();
    for (stream, reading) in rows {
        assert_eq!(stream.source(), "server");
        ledger.upsert(&stream, reading).unwrap();
    }
    let report = ledger.report("repocket", 2);
    assert_eq!(report.latest(Some("USD")), Some(4.5));
    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.total.accrued_usd, Some(2.5));
}

#[tokio::test]
async fn authorized_overlaps_are_acknowledged_without_running_or_queuing() {
    let memory = Memory::new().unwrap();
    let app = routes_with(memory.clone());
    let pending = memory.begin(Clock::default()).unwrap().unwrap();
    let data = fixture(DAY, vec![repocket(vec![credit(300)])]);
    assert_eq!(
        request(&app, Some("reader"), data.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(memory.health().consecutive_skips, 0);
    post(&app, "owner", data.clone()).await;
    post(&app, "writer", data).await;
    assert_eq!(
        memory.health().alert,
        Some(CollectionAlert::RepeatedSkips(2))
    );
    assert_eq!(memory.last_attempt().unwrap(), Some(false));
    assert!(memory.readings().unwrap().is_empty());
    pending.complete(vec![], &Default::default()).unwrap();
    assert_eq!(memory.health().consecutive_skips, 0);
    assert!(memory.readings().unwrap().is_empty());
    post(
        &app,
        "writer",
        fixture(2 * DAY, vec![repocket(vec![credit(500)])]),
    )
    .await;
    let rows = memory.readings().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.balance, 5.0);
}

#[tokio::test]
async fn unsupported_settlement_rolls_back_the_batch_and_releases_the_slot() {
    let memory = Memory::new().unwrap();
    let app = routes_with(memory.clone());
    let nodes = json!({
        "slug":"mysterium",
        "context":{"node_readings":[{"node":"fixture","balance":1,"lifetime":2}]},
        "responses":[response("/api/v2/node", 200, json!({}))]
    });
    post(
        &app,
        "owner",
        fixture(DAY, vec![repocket(vec![credit(100)]), nodes]),
    )
    .await;
    assert_eq!(memory.last_attempt().unwrap(), Some(false));
    assert_eq!(memory.health().alert, Some(CollectionAlert::Failed));
    assert!(memory.readings().unwrap().is_empty());
    post(
        &app,
        "owner",
        fixture(2 * DAY, vec![repocket(vec![credit(200)])]),
    )
    .await;
    assert_eq!(memory.readings().unwrap().len(), 1);
    assert_eq!(memory.last_attempt().unwrap(), Some(true));
}

#[tokio::test]
async fn fallback_uses_the_last_committed_balance_across_a_failed_read() {
    let memory = Memory::new().unwrap();
    let app = routes_with(memory.clone());
    let page = json!({
        "slug":"bytelixir",
        "responses":[{"method":"GET", "path_suffix":"/", "status":200,
                      "text":"<span>$</span>1.23<span>45</span>"}]
    });
    let fallback = |balance: f64| {
        json!({
            "slug":"bytelixir", "responses":[
                response("/", 503, json!({})),
                response("/api/v1/user", 200, json!({"data":{"balance":balance}}))
            ]
        })
    };
    post(&app, "writer", fixture(DAY, vec![page])).await;
    post(&app, "writer", fixture(2 * DAY, vec![fallback(0.25)])).await;
    assert_eq!(memory.last_attempt().unwrap(), Some(false));
    post(&app, "writer", fixture(3 * DAY, vec![fallback(1.5)])).await;
    let rows = memory.readings().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].1.day, rows[0].1.balance), (1, 1.2345));
    assert_eq!((rows[1].1.day, rows[1].1.balance), (3, 1.5));
    assert_eq!(memory.last_attempt().unwrap(), Some(true));
}

#[test]
fn typed_worker_distinguishes_unknown_from_error_and_releases_a_cancelled_run() {
    use cashpilot_collection_api::collection_outcome;
    use cashpilot_collection_runtime::{Context, Job, Response, State, Stream};
    use cashpilot_scheduler::Outcome;

    let memory = Memory::new().unwrap();
    drop(memory.begin(Clock::default()).unwrap().unwrap());
    assert_eq!(memory.last_attempt().unwrap(), Some(false));
    assert_eq!(memory.health().last_success_wall, None);
    let pending = memory.begin(Clock::default()).unwrap().unwrap();
    let job = |slug: &str, arguments, path_suffix, status, json| Job {
        stream: Stream::new(slug, "server", None).unwrap(),
        arguments,
        context: Context::default(),
        responses: vec![Response {
            method: "GET".into(),
            path_suffix,
            status,
            json,
            text: None,
            final_path: None,
        }],
    };
    let address = format!("bc1{}", "q".repeat(39));
    let batch = pending
        .complete(
            vec![
                job(
                    "ocean",
                    json!({"address":address}),
                    format!("/statsnap/{address}"),
                    200,
                    json!({"error":"No such user"}),
                ),
                job(
                    "repocket",
                    json!({}),
                    "/reports/current".into(),
                    503,
                    json!({}),
                ),
            ],
            &Default::default(),
        )
        .unwrap();
    assert_eq!(
        batch.attempts[0].result.as_ref().unwrap().state,
        State::Unknown
    );
    assert_eq!(
        batch.attempts[1].result.as_ref().unwrap().state,
        State::Error
    );
    assert_eq!(
        collection_outcome(&batch),
        Outcome::Collection {
            configured: 2,
            platforms_ok: 0
        }
    );
    assert!(memory.readings().unwrap().is_empty());
    assert_eq!(memory.last_attempt().unwrap(), Some(false));
}
