use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{
    Json, Router,
    http::header::SET_COOKIE,
    routing::{get, post},
};
use cashpilot_collectors_live::{
    ClaimResult, Context, EndpointOverrides, HttpClient, State, collect_one, providers,
};
use serde_json::json;
use tokio::net::TcpListener;

async fn spawn_mock(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

/// Read the whole request (headers plus any Content-Length body) before answering.
/// On Windows, closing a socket that still holds unread request bytes sends a reset,
/// and that reset can destroy the response before the client reads it.
async fn read_http_request(stream: &tokio::net::TcpStream) -> bool {
    let mut request = Vec::new();
    let mut chunk = [0u8; 1024];
    let mut needed: Option<usize> = None;
    loop {
        if let Some(total) = needed {
            if request.len() >= total {
                return true;
            }
        } else if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
            let body_len = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            needed = Some(end + 4 + body_len);
            continue;
        }
        if stream.readable().await.is_err() {
            return false;
        }
        match stream.try_read(&mut chunk) {
            Ok(0) => return false,
            Ok(read) => request.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => return false,
        }
    }
}

async fn write_http_response(stream: tokio::net::TcpStream, response: &[u8]) {
    let mut remaining = response;
    while !remaining.is_empty() {
        if stream.writable().await.is_err() {
            return;
        }
        match stream.try_write(remaining) {
            Ok(0) => return,
            Ok(written) => remaining = &remaining[written..],
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => return,
        }
    }
}

#[tokio::test]
async fn live_node_collectors_and_mysterium_claim_match_python_parity() {
    let router = Router::new()
        // Anyone Protocol
        .route(
            "/pb-19qeB0qlobop3QHOCiR_rQLUR7phal0avuJQJLSs~process@1.0/as/rewards",
            get(|| async {
                Json(json!({
                    "fingerprint": "AABBCCDD",
                    "reward": "2500000000000000000"
                }))
            }),
        )
        // Bitping
        .route(
            "/auth/login",
            post(|| async {
                (
                    [(SET_COOKIE, "token=bp-jwt; HttpOnly; Path=/")],
                    Json(json!({"ok": true})),
                )
            }),
        )
        .route(
            "/api/v2/payouts/earnings",
            get(|| async { Json(json!({"usdEarnings": 4.75})) }),
        )
        // Mysterium cloud + daily-reward claim adapter
        .route(
            "/api/v2/auth/login",
            post(|| async { Json(json!({"accessToken": "myst-acc", "refreshToken": "myst-ref"})) }),
        )
        .route(
            "/api/v2/node",
            get(|| async {
                Json(json!({
                    "nodes": [
                        {
                            "identity": "0xnode1",
                            "nodeStatus": {"online": true},
                            "lifetimeEarnings": {
                                "totalEther": "10.5",
                                "settledEther": "8.0",
                                "unsettledEther": "2.5"
                            }
                        }
                    ]
                }))
            }),
        )
        .route(
            "/api/v2/reward-program/reward",
            get(|| async { Json(json!({"status": "awarded", "amount": 0.15})) }),
        )
        .route(
            "/api/v2/reward-program/reward/claim",
            post(|| async { Json(json!({"txHash": "0xdeadbeef", "amount": 0.15})) }),
        )
        // Storj
        .route(
            "/api/sno/estimated-payout",
            get(|| async {
                Json(json!({
                    "currentMonth": {
                        "egressBandwidthPayout": 100.0,
                        "egressRepairAuditPayout": 25.0,
                        "diskSpacePayout": 25.0
                    }
                }))
            }),
        )
        .route(
            "/api/sno/",
            get(|| async {
                Json(json!({
                    "lastPinged": "2026-12-18T12:00:00Z",
                    "quicStatus": "OK"
                }))
            }),
        );

    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new()
        .with_base("anyone-protocol", &base)
        .with_base("bitping", &base)
        .with_base("mysterium", format!("{base}/api/v2"))
        .with_base("storj", &base);

    // 18. anyone-protocol
    let cfg = BTreeMap::from([("anyone-protocol_fingerprints".into(), "AABBCCDD".into())]);
    let out = collect_one(
        "anyone-protocol",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(2.5));
    assert_eq!(out.currency.as_deref(), Some("ANYONE"));

    // 19. bitping
    let cfg = BTreeMap::from([
        ("bitping_email".into(), "a@b.com".into()),
        ("bitping_password".into(), "pw".into()),
    ]);
    let out = collect_one(
        "bitping",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(4.75));

    // 20. mysterium (+ MysteriumClaimAdapter)
    let cfg = BTreeMap::from([
        ("mysterium_email".into(), "a@b.com".into()),
        ("mysterium_password".into(), "pw".into()),
    ]);
    let myst_ctx = Context {
        node_readings: Some(vec![json!({
            "node": "0xnode1",
            "balance": 2.5,
            "lifetime": 10.5,
            "settled_net": 7.8,
            "settled_fees": 0.2
        })]),
        ..Context::default()
    };
    let out = collect_one("mysterium", &cfg, myst_ctx, None, &client, &overrides).await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(2.5));
    assert_eq!(out.currency.as_deref(), Some("MYST"));
    assert!(!out.warning);

    let nodes = providers::per_node("mysterium", &cfg, &client, &overrides)
        .await
        .unwrap();
    assert_eq!(
        nodes,
        vec![
            json!({"identity":"0xnode1","name":"","local_ip":"","online":true,
        "country":"","version":"","earnings_myst":null,"lifetime_myst":10.5,
        "lifetime_settled_myst":8.0,"lifetime_unsettled_myst":2.5})
        ]
    );
    let claimer = providers::claim_adapter("mysterium", &cfg).unwrap();
    let status = claimer.status(&client, &overrides).await;
    assert_eq!(status.result, ClaimResult::Due);
    assert_eq!(status.amount, Some(0.15));
    let outcome = claimer.claim(&client, &overrides).await;
    assert_eq!(outcome.result, ClaimResult::Claimed);
    assert_eq!(outcome.amount, Some(0.15));
    assert_eq!(outcome.posts, Some(1));

    // 21. storj (multi-node comma-separated URLs across two distinct nodes)
    let storj2 = spawn_mock(
        Router::new()
            .route(
                "/api/sno/estimated-payout",
                get(|| async {
                    Json(json!({
                        "currentMonth": {
                            "egressBandwidthPayout": 150.0,
                            "diskSpacePayout": 0.0
                        }
                    }))
                }),
            )
            .route(
                "/api/sno/",
                get(|| async {
                    Json(json!({
                        "lastPinged": "2026-12-18T12:00:00Z",
                        "quicStatus": "OK"
                    }))
                }),
            ),
    )
    .await;
    let cfg = BTreeMap::from([("storj_api_url".into(), format!("{base}, {storj2}"))]);
    let out = collect_one(
        "storj",
        &cfg,
        Context::default(),
        Some(1797595200),
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(3.0));
    assert_eq!(out.currency.as_deref(), Some("USD"));
}

/// The field types were checked against a real account on 2026-12-30. The values are invented.
#[tokio::test]
async fn a_mysterium_amount_that_is_not_known_is_null_and_keeps_the_other_nodes() {
    let account = json!({"nodes": [
        {"identity": "0xa1", "lifetimeEarnings": null, "earnings": [
            {"etherAmount": "1.25"}, {"etherAmount": "0.5000004"}]},
        {"identity": "0xa2", "lifetimeEarnings": null, "earnings": []},
        {"identity": "0xa3", "nodeStatus": null, "country": null, "earnings": [
            {"etherAmount": 1.75}, {"etherAmount": "n/a"}],
         "lifetimeEarnings": {"totalEther": 10.5, "settledEther": "n/a"}},
        {"identity": "0xa4", "earnings": null},
        {"identity": "0xa5", "earnings": [{"service": "scraping"}]},
    ]});
    let router = Router::new()
        .route(
            "/auth/login",
            post(|| async { Json(json!({"accessToken": "t"})) }),
        )
        .route("/node", get(move || async move { Json(account) }));
    let overrides = EndpointOverrides::new().with_base("mysterium", spawn_mock(router).await);
    let cfg = BTreeMap::from([
        ("mysterium_email".into(), "a@b.com".into()),
        ("mysterium_password".into(), "pw".into()),
    ]);
    let nodes = providers::per_node("mysterium", &cfg, &HttpClient::default(), &overrides).await;
    let nodes = nodes.unwrap();
    let of = |key: &str| -> Vec<Option<f64>> { nodes.iter().map(|n| n[key].as_f64()).collect() };
    assert_eq!(
        of("earnings_myst"),
        [Some(1.75), Some(0.0), None, None, None]
    );
    assert_eq!(of("lifetime_myst"), [None, None, Some(10.5), None, None]);
    assert_eq!(of("lifetime_settled_myst"), [None; 5]);
    assert_eq!(of("lifetime_unsettled_myst"), [None; 5]);
    assert!(nodes[0]["lifetime_myst"].is_null());
}

#[tokio::test]
async fn anyone_network_exhaustion_is_unclassified_with_transport_text() {
    let client = HttpClient::new(Duration::from_millis(200)).with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("anyone-protocol", "http://127.0.0.1:1");
    let cfg = BTreeMap::from([("anyone-protocol_fingerprints".into(), "AABBCCDD".into())]);
    let out = collect_one(
        "anyone-protocol",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.error_kind, None, "{out:?}");
    assert!(out.error.contains("HttpError:"), "{out:?}");
    // A closed port is refused at once on Linux and macOS, but Windows may let the
    // connect attempt run into the client timeout instead. Both are transport errors.
    assert!(
        out.error.contains("connection failed") || out.error.contains("request timed out"),
        "{out:?}"
    );
}

async fn spawn_anyone_retry_server() -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let task_hits = Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let hits = Arc::clone(&task_hits);
            tokio::spawn(async move {
                let hit = hits.fetch_add(1, Ordering::SeqCst);
                if hit == 0 {
                    return;
                }
                if !read_http_request(&stream).await {
                    return;
                }
                let body = r#"{"fingerprint":"AABBCCDD","reward":"2500000000000000000"}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                write_http_response(stream, response.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}"), hits)
}

#[tokio::test]
async fn anyone_retries_connection_reset_before_reading() {
    let (base, hits) = spawn_anyone_retry_server().await;
    let client = HttpClient::new(Duration::from_secs(2)).with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("anyone-protocol", &base);
    let cfg = BTreeMap::from([("anyone-protocol_fingerprints".into(), "AABBCCDD".into())]);
    let out = collect_one(
        "anyone-protocol",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(2.5), "{out:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 2, "{out:?}");
}

#[tokio::test]
async fn vast_ai_live_collect() {
    use axum::http::{HeaderMap, StatusCode};

    let router = Router::new().route(
        "/api/v0/users/me/machine-earnings",
        get(|headers: HeaderMap| async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            match auth {
                "Bearer key-earning" => (
                    StatusCode::OK,
                    Json(json!({
                        "summary": {
                            "total_gpu": 10.0,
                            "total_stor": 5.0,
                            "total_bwu": 2.0,
                            "total_bwd": 1.43219
                        }
                    })),
                ),
                "Bearer key-zero" => (
                    StatusCode::OK,
                    Json(json!({
                        "machines": []
                    })),
                ),
                _ => (StatusCode::UNAUTHORIZED, Json(json!({"error": "denied"}))),
            }
        }),
    );

    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new().with_base("vast-ai", &base);

    // 1. Machine earnings rounded to 4 decimals (half away from zero).
    let cfg = BTreeMap::from([("api_key".into(), "key-earning".into())]);
    let out = cashpilot_collectors_live::providers::vast::collect(
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(18.4322));

    // 2. Zero balance.
    let cfg = BTreeMap::from([("api_key".into(), "key-zero".into())]);
    let out = cashpilot_collectors_live::providers::vast::collect(
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(0.0));

    // 3. Auth 401 returns error state.
    let cfg = BTreeMap::from([("api_key".into(), "key-bad".into())]);
    let out = cashpilot_collectors_live::providers::vast::collect(
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Error, "{out:?}");
    assert!(out.error.contains("401"), "{out:?}");
}
