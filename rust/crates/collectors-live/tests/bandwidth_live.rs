use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use cashpilot_collectors_live::{
    Context, DeviceRegisterOutcome, EndpointOverrides, HttpClient, State, collect_one,
    providers::proxyrack::register_device,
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
async fn live_bandwidth_collectors_match_python_parity() {
    let iproyal_hits = Arc::new(AtomicUsize::new(0));
    let iproyal_hits_c = Arc::clone(&iproyal_hits);

    let router = Router::new()
        // Bytelixir HTML dashboard with balance
        .route(
            "/",
            get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html")],
                    r#"<html><body><div class="balance"><span>$</span>4.25<span></span></div></body></html>"#,
                )
            }),
        )
        .route(
            "/api/v1/user",
            get(|| async { Json(json!({"data": {"balance": "4.25"}})) }),
        )
        // Earn.fm Supabase login + balance
        .route(
            "/auth/v1/token",
            post(|| async { Json(json!({"access_token": "efm-tok"})) }),
        )
        .route(
            "/v2/harvester/view_balance",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers.get("x-api-key").unwrap(), "efm-tok");
                Json(json!({"data": {"totalBalance": 7.89}}))
            }),
        )
        // IPRoyal login + 401-then-refresh balance
        .route(
            "/api/v1/users/tokens",
            post(|| async { Json(json!({"access_token": "pawns-tok"})) }),
        )
        .route(
            "/api/v1/users/me/balance-dashboard",
            get(move || {
                let hits = Arc::clone(&iproyal_hits_c);
                async move {
                    if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                        (StatusCode::UNAUTHORIZED, Json(json!({"error": "expired"})))
                    } else {
                        (StatusCode::OK, Json(json!({"balance": "3.45"})))
                    }
                }
            }),
        )
        // PacketStream HTML dashboard
        .route(
            "/dashboard",
            get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html")],
                    r#"<html><body><div class="metric-card-balance"><span>$9.12</span></div></body></html>"#,
                )
            }),
        )
        // ProxyRack balance + device status + device add
        .route(
            "/api/balance",
            post(|| async { Json(json!({"status": "success", "data": {"balance": 6.50}})) }),
        )
        .route(
            "/api/device/status",
            post(|| async { Json(json!({"status": "success"})) }),
        )
        .route(
            "/api/device/add",
            post(|| async { Json(json!({"status": "success"})) }),
        )
        // Repocket Firebase login + balance
        .route(
            "/v1/accounts:signInWithPassword",
            post(|| async { Json(json!({"idToken": "rp-id", "refreshToken": "rp-ref"})) }),
        )
        .route(
            "/api/reports/current",
            get(|| async { Json(json!({"centsCredited": 1234})) }),
        )
        // Traffmonetizer balance
        .route(
            "/api/app_user/get_balance",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers.get("authorization").unwrap(), "Bearer tm-tok");
                Json(json!({"data": {"balance": 5.67}})).into_response()
            }),
        );

    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new()
        .with_base("bytelixir", &base)
        .with_base("earnfm", &base)
        .with_base("iproyal", &base)
        .with_base("packetstream", &base)
        .with_base("proxyrack", &base)
        .with_base("repocket", &base)
        .with_base("traffmonetizer", &base);

    // 6. bytelixir
    let cfg = BTreeMap::from([("bytelixir_session_cookie".into(), "sess".into())]);
    let out = collect_one(
        "bytelixir",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(4.25));

    // 7. earnfm
    let cfg = BTreeMap::from([
        ("earnfm_email".into(), "a@b.com".into()),
        ("earnfm_password".into(), "pw".into()),
    ]);
    let out = collect_one(
        "earnfm",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(7.89));

    // 8. iproyal (verifies 401 -> re-login -> 200)
    let cfg = BTreeMap::from([
        ("iproyal_email".into(), "a@b.com".into()),
        ("iproyal_password".into(), "pw".into()),
    ]);
    let out = collect_one(
        "iproyal",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(3.45));
    assert_eq!(iproyal_hits.load(Ordering::SeqCst), 2);

    // 9. packetstream
    let cfg = BTreeMap::from([("packetstream_auth_token".into(), "jwt-ps".into())]);
    let out = collect_one(
        "packetstream",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(9.12));

    // 10. proxyrack (+ register_device)
    let cfg = BTreeMap::from([("proxyrack_api_key".into(), "pr-key".into())]);
    let ctx = Context {
        device_ids: BTreeSet::from(["dev-1".into()]),
        ..Context::default()
    };
    let out = collect_one("proxyrack", &cfg, ctx, None, &client, &overrides).await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(6.5));
    assert_eq!(
        register_device("pr-key", "dev-1", "box", &client, &overrides).await,
        DeviceRegisterOutcome::Registered
    );

    // 11. repocket
    let cfg = BTreeMap::from([
        ("repocket_email".into(), "a@b.com".into()),
        ("repocket_password".into(), "pw".into()),
    ]);
    let out = collect_one(
        "repocket",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(12.34));

    // 12. traffmonetizer
    let cfg = BTreeMap::from([("traffmonetizer_token".into(), "tm-tok".into())]);
    let out = collect_one(
        "traffmonetizer",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(5.67));
}
