use std::collections::BTreeMap;

use axum::{Json, Router, routing::get};
use cashpilot_collectors_live::{Context, EndpointOverrides, HttpClient, State, collect_one};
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
async fn live_pool_collectors_match_python_parity() {
    let router = Router::new()
        .route(
            "/v1/statsnap/{addr}",
            get(|| async {
                Json(json!({
                    "result": {
                        "unpaid": "0.00250000",
                        "hashrate_300s": 1200000000000.0,
                        "lastshare": 1766000000
                    }
                }))
            }),
        )
        .route(
            "/api/miner/{addr}/stats",
            get(|| async {
                Json(json!({
                    "amtDue": 500_000_000_000u64,
                    "amtPaid": 0u64,
                    "hash": 2500,
                    "lastHash": 1766000000u64,
                    "totalHashes": 10000u64
                }))
            }),
        )
        .route(
            "/api/stats_address",
            get(|| async {
                Json(json!({
                    "stats": {
                        "balance": "1500000000",
                        "hashrate": 5000,
                        "lastShare": 1766000000
                    }
                }))
            }),
        )
        .route(
            "/api/accounts/{addr}",
            get(|| async {
                Json(json!({
                    "stats": {
                        "balance": 2_500_000_000u64,
                        "lastShare": 1766000000
                    },
                    "currentHashrate": 45000000.0
                }))
            }),
        )
        .route(
            "/v4/address/{addr}",
            get(|| async {
                Json(json!({
                    "success": true,
                    "data": {
                        "fresh": false,
                        "balance": "12.5",
                        "balance_payable": "12.5",
                        "payment_threshold": "30"
                    }
                }))
            }),
        );

    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new()
        .with_base("ocean", &base)
        .with_base("supportxmr", &base)
        .with_base("herominers-kas", &base)
        .with_base("2miners-etc", &base)
        .with_base("unmineable", &base);

    let now = Some(1766000100);

    // 1. ocean
    let cfg = BTreeMap::from([(
        "ocean_address".into(),
        "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4".into(),
    )]);
    let out = collect_one("ocean", &cfg, Context::default(), now, &client, &overrides).await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(0.0025));
    assert_eq!(out.currency.as_deref(), Some("BTC"));

    // 2. supportxmr
    let xmr_addr = "4".to_owned() + &"1".repeat(94);
    let cfg = BTreeMap::from([("supportxmr_address".into(), xmr_addr)]);
    let out = collect_one(
        "supportxmr",
        &cfg,
        Context::default(),
        now,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(0.5));
    assert_eq!(out.currency.as_deref(), Some("XMR"));

    // 3. herominers-kas
    let cfg = BTreeMap::from([(
        "herominers-kas_address".into(),
        "kaspa:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqkx9awp4e".into(),
    )]);
    let out = collect_one(
        "herominers-kas",
        &cfg,
        Context::default(),
        now,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(15.0));
    assert_eq!(out.currency.as_deref(), Some("KAS"));

    // 4. 2miners-etc
    let cfg = BTreeMap::from([(
        "2miners-etc_address".into(),
        "0x1234567890abcdef1234567890abcdef12345678".into(),
    )]);
    let out = collect_one(
        "2miners-etc",
        &cfg,
        Context::default(),
        now,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(2.5));
    assert_eq!(out.currency.as_deref(), Some("ETC"));

    // 5. unmineable
    let cfg = BTreeMap::from([
        (
            "unmineable_address".into(),
            "D7Y55R6Yoc1G8EECxkQ6SuSjTgGJJ7M6yD".into(),
        ),
        ("unmineable_coin".into(), "doge".into()),
    ]);
    let out = collect_one(
        "unmineable",
        &cfg,
        Context::default(),
        now,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(12.5));
    assert_eq!(out.currency.as_deref(), Some("DOGE"));
}
