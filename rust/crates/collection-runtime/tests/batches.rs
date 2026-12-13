use cashpilot_collection_runtime::{
    Context, ErrorKind, Job, Rejection, Response, Runtime, State, Stream,
};
use serde_json::{Value, json};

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

fn job(stream: &Stream, responses: Vec<Response>) -> Job {
    Job {
        stream: stream.clone(),
        arguments: json!({}),
        context: Context::default(),
        responses,
    }
}

fn credit(cents: u32) -> Response {
    get("/reports/current", 200, json!({"centsCredited": cents}))
}

fn pool(stream: &Stream, body: Value) -> Job {
    let address = format!("bc1{}", "q".repeat(39));
    Job {
        responses: vec![get(&format!("/statsnap/{address}"), 200, body)],
        arguments: json!({"address": address}),
        ..job(stream, vec![])
    }
}

#[test]
fn mixed_failures_preserve_only_their_own_history_and_zero_replaces_a_balance() {
    let mut runtime = Runtime::default();
    let id = Some("00000000-0000-4000-8000-000000000001");
    let server = Stream::new("repocket", "server", id).unwrap();
    let imported = Stream::new("repocket", "worker", id).unwrap();
    let legacy = Stream::new("repocket", "server", None).unwrap();
    let ocean = Stream::new("ocean", "server", id).unwrap();
    let first = runtime.run_batch(
        100,
        [
            job(&server, vec![credit(625)]),
            job(&imported, vec![credit(625)]),
            job(&legacy, vec![credit(200)]),
            pool(
                &ocean,
                json!({"result":{"unpaid": 0.01, "hashrate_300s": 25}}),
            ),
        ],
    );
    assert_eq!(first.readings().count(), 4);

    let mixed = runtime.run_batch(
        200,
        [
            pool(&ocean, json!({"error": "No such user"})),
            job(&imported, vec![get("/reports/current", 503, json!({}))]),
            job(&legacy, vec![]),
            job(&server, vec![credit(0)]),
        ],
    );
    assert_eq!(mixed.configured, 4);
    let attempts = &mixed.attempts;
    let unknown = attempts[0].result.as_ref().unwrap();
    assert_eq!(unknown.state, State::Unknown);
    assert_eq!((unknown.balance, unknown.hashrate), (None, None));
    let failed = attempts[1].result.as_ref().unwrap();
    assert_eq!(failed.state, State::Error);
    assert_eq!(failed.error_kind, Some(ErrorKind::Transient));
    assert_eq!(failed.balance, None);
    assert!(matches!(attempts[2].result, Err(Rejection::Collector(_))));
    let current: Vec<_> = mixed.readings().map(|(s, o)| (s, o.balance)).collect();
    assert_eq!(current, [(&server, Some(0.0))]);
    for (stream, at, balance) in [
        (&imported, 100, 6.25),
        (&legacy, 100, 2.0),
        (&server, 200, 0.0),
        (&ocean, 100, 0.01),
    ] {
        let last = runtime.last_good(stream).unwrap();
        assert_eq!((last.observed_at, last.output.balance), (at, Some(balance)));
    }
    assert_eq!(
        runtime.last_good(&ocean).unwrap().output.hashrate,
        Some(25.0)
    );

    let outage = runtime.run_batch(300, [job(&server, vec![])]);
    assert_eq!(outage.configured, 1);
    assert_eq!(outage.readings().count(), 0);
    assert_eq!(runtime.last_good(&server).unwrap().observed_at, 200);
    let empty = runtime.run_batch(400, []);
    assert_eq!(empty.configured, 0);
    assert!(empty.attempts.is_empty());
    runtime.run_batch(150, [job(&server, vec![credit(999)])]);
    assert_eq!(
        runtime.last_good(&server).unwrap().output.balance,
        Some(0.0)
    );
    runtime.run_batch(500, [job(&server, vec![credit(123)])]);
    assert_eq!(
        runtime.last_good(&server).unwrap().output.balance,
        Some(1.23)
    );
}

#[test]
fn duplicates_do_not_replace_first_attempts_or_collapse_distinct_accounts() {
    let account = |id: &str| Stream::new("repocket", "server", Some(id)).unwrap();
    let a = account("00000000-0000-4000-8000-000000000001");
    let b = account("00000000-0000-4000-8000-000000000002");
    let c = account("00000000-0000-4000-8000-000000000003");
    let mut runtime = Runtime::default();
    let batch = runtime.run_batch(
        42,
        [
            job(&b, vec![credit(250)]),
            job(&c, vec![]),
            job(&b, vec![credit(999)]),
            job(&a, vec![credit(250)]),
            job(&c, vec![credit(555)]),
        ],
    );
    assert_eq!(batch.configured, 3);
    assert_eq!(batch.attempts.len(), 5);
    for i in [2, 4] {
        assert_eq!(batch.attempts[i].result, Err(Rejection::DuplicateStream));
    }
    assert_eq!(
        batch.readings().map(|(s, _)| s).collect::<Vec<_>>(),
        [&b, &a]
    );
    assert_eq!(runtime.last_good(&b).unwrap().output.balance, Some(2.5));
    assert_eq!(runtime.last_good(&c), None);
}

#[test]
fn invalid_sequences_stay_local_even_when_a_probe_is_optional() {
    let repocket =
        |source: &str, responses| job(&Stream::new("repocket", source, None).unwrap(), responses);
    let earnapp = Stream::new("earnapp", "server", None).unwrap();
    let unknown = Stream::new("unsupported", "server", None).unwrap();
    let mut wrong_method = credit(100);
    wrong_method.method = "POST".into();
    let mut runtime = Runtime::default();
    let batch = runtime.run_batch(
        1,
        [
            job(&unknown, vec![]),
            repocket("method", vec![wrong_method]),
            repocket("path", vec![get("/wrong", 200, json!({}))]),
            repocket("extra", vec![credit(1), credit(2)]),
            repocket(
                "missing-retry",
                vec![get("/reports/current", 401, json!({}))],
            ),
            // EarnApp ignores the first probe's HTTP status. The protocol mismatch
            // must still invalidate the apparent success of the balance request.
            job(
                &earnapp,
                vec![
                    get("/wrong", 200, json!({})),
                    get("/money", 200, json!({"balance": 3})),
                ],
            ),
            repocket(
                "good",
                vec![get("/reports/current", 401, json!({})), credit(450)],
            ),
        ],
    );
    assert_eq!(batch.configured, 7);
    for (attempt, fragment) in batch.attempts.iter().zip([
        "unknown collector",
        "expected POST",
        "…/wrong",
        "unused responses",
        "extra request",
        "request 1",
    ]) {
        let Err(Rejection::Collector(message)) = &attempt.result else {
            panic!("unexpected result {attempt:?}");
        };
        assert!(message.contains(fragment), "{message}");
        assert_eq!(runtime.last_good(&attempt.stream), None);
    }
    let current: Vec<_> = batch
        .readings()
        .map(|(s, o)| (s.source(), o.balance))
        .collect();
    assert_eq!(current, [("good", Some(4.5))]);
}
