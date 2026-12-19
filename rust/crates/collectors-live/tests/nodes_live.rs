use std::collections::BTreeMap;

use axum::{
    Json, Router,
    http::header::SET_COOKIE,
    routing::{get, post},
};
use cashpilot_collectors_live::{
    ClaimResult, Context, EndpointOverrides, HttpClient, MysteriumClaimAdapter, State, collect_one,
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

#[tokio::test]
async fn live_node_collectors_and_mysterium_claim_match_python_parity() {
    let router = Router::new()
        // Anyone Protocol
        .route(
            "/as/rewards",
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

    let claimer = MysteriumClaimAdapter::new("a@b.com", "pw");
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
