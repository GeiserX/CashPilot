use std::collections::BTreeMap;

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode, header::SET_COOKIE},
    routing::{get, post},
};
use cashpilot_collectors_live::{
    Context, EndpointOverrides, ErrorKind, HttpClient, State, collect_one,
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
async fn live_device_collectors_match_python_parity() {
    let router = Router::new()
        // EarnApp
        .route(
            "/dashboard/api/sec/rotate_xsrf",
            get(|| async { ([(SET_COOKIE, "xsrf-token=abc123; Path=/")], StatusCode::OK) }),
        )
        .route(
            "/dashboard/api/money",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers.get("xsrf-token").unwrap(), "abc123");
                Json(json!({"balance": 8.42}))
            }),
        )
        // Grass
        .route(
            "/retrieveUser",
            get(|| async { Json(json!({"result": {"data": {"totalPoints": "1500"}}})) }),
        )
        // Honeygain
        .route(
            "/api/v1/users/tokens",
            post(|| async { Json(json!({"data": {"access_token": "hg-jwt"}})) }),
        )
        .route(
            "/api/v1/users/balances",
            get(|| async { Json(json!({"data": {"payout": {"usd_cents": 1950}}})) }),
        )
        // IdlePay
        .route(
            "/auth/login",
            get(|| async { ([(SET_COOKIE, "ipaycsrf=csrf-tok; Path=/")], "login") }),
        )
        .route(
            "/api/auth/login",
            post(|headers: HeaderMap| async move {
                assert_eq!(headers.get("x-csrf-token").unwrap(), "csrf-tok");
                Json(json!({"ok": true}))
            }),
        )
        .route(
            "/api/overview",
            get(|| async {
                Json(json!({"balance": {"available": 2_000_000, "estimated": 1_210_000}}))
            }),
        )
        // Salad
        .route(
            "/api/v1/profile/balance",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers.get("x-xsrf-token").unwrap(), "salad-cookie");
                Json(json!({"currentBalance": 11.75}))
            }),
        );

    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new()
        .with_base("earnapp", &base)
        .with_base("grass", &base)
        .with_base("honeygain", &base)
        .with_base("idlepay", &base)
        .with_base("salad", &base);

    // 13. earnapp
    let cfg = BTreeMap::from([("earnapp_oauth_token".into(), "ea-tok".into())]);
    let out = collect_one(
        "earnapp",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(8.42));

    // 14. grass
    let cfg = BTreeMap::from([("grass_access_token".into(), "grass-jwt".into())]);
    let out = collect_one("grass", &cfg, Context::default(), None, &client, &overrides).await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(1500.0));
    assert_eq!(out.currency.as_deref(), Some("GRASS"));

    // 15. honeygain
    let cfg = BTreeMap::from([
        ("honeygain_email".into(), "a@b.com".into()),
        ("honeygain_password".into(), "pw".into()),
    ]);
    let out = collect_one(
        "honeygain",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(19.5));

    // 16. idlepay
    let cfg = BTreeMap::from([
        ("idlepay_email".into(), "a@b.com".into()),
        ("idlepay_password".into(), "pw".into()),
    ]);
    let out = collect_one(
        "idlepay",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(3.21));

    // 17. salad
    let cfg = BTreeMap::from([("salad_auth_cookie".into(), "salad-cookie".into())]);
    let out = collect_one("salad", &cfg, Context::default(), None, &client, &overrides).await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(11.75));
}

// 3.x grass.py classifies 401/403 before trying to decode the response body.
#[tokio::test]
async fn grass_401_with_text_body_is_auth() {
    let router = Router::new().route(
        "/retrieveUser",
        get(|| async { (StatusCode::UNAUTHORIZED, "Unauthorized") }),
    );
    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new().with_base("grass", &base);
    let cfg = BTreeMap::from([("grass_access_token".into(), "tok".into())]);
    let out = collect_one("grass", &cfg, Context::default(), None, &client, &overrides).await;
    assert_eq!(out.error_kind, Some(ErrorKind::Auth), "{out:?}");
}

#[tokio::test]
async fn idlepay_plain_400_is_not_an_auth_error() {
    let client = HttpClient::default();
    let cfg = BTreeMap::from([
        ("idlepay_email".into(), "a@b.com".into()),
        ("idlepay_password".into(), "pw".into()),
    ]);

    let login_page = || async {
        (
            StatusCode::OK,
            [(axum::http::header::SET_COOKIE, "ipaycsrf=tok123; Path=/")],
            "ok",
        )
    };

    // 1. Plain HTTP 400 at sign-in must NOT be ErrorKind::Auth.
    let router = Router::new().route("/auth/login", get(login_page)).route(
        "/api/auth/login",
        post(|| async {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"message": "bad payload"})),
            )
        }),
    );
    let base = spawn_mock(router).await;
    let overrides = EndpointOverrides::new().with_base("idlepay", &base);
    let out = collect_one(
        "idlepay",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_ne!(
        out.error_kind,
        Some(ErrorKind::Auth),
        "plain 400 at sign-in must not be classified as Auth: {out:?}"
    );

    // 2. Verification 400 at sign-in -> ErrorKind::Shape with reassuring message.
    let router = Router::new().route("/auth/login", get(login_page)).route(
        "/api/auth/login",
        post(|| async {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"message": "Verification required"})),
            )
        }),
    );
    let base = spawn_mock(router).await;
    let overrides = EndpointOverrides::new().with_base("idlepay", &base);
    let out = collect_one(
        "idlepay",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.error_kind, Some(ErrorKind::Shape), "{out:?}");
    assert!(
        out.error
            .contains("Your email and password are not the problem"),
        "verification message must reassure user: {}",
        out.error
    );

    // 3. HTTP 403 at sign-in -> ErrorKind::Shape.
    let router = Router::new().route("/auth/login", get(login_page)).route(
        "/api/auth/login",
        post(|| async { (StatusCode::FORBIDDEN, "blocked") }),
    );
    let base = spawn_mock(router).await;
    let overrides = EndpointOverrides::new().with_base("idlepay", &base);
    let out = collect_one(
        "idlepay",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.error_kind, Some(ErrorKind::Shape), "{out:?}");

    // 4. HTTP 401 or 403 on /api/overview -> ErrorKind::Shape (never Auth).
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        let router = Router::new()
            .route("/auth/login", get(login_page))
            .route(
                "/api/auth/login",
                post(|| async { (StatusCode::OK, Json(json!({"ok": true}))) }),
            )
            .route("/api/overview", get(move || async move { (status, "no") }));
        let base = spawn_mock(router).await;
        let overrides = EndpointOverrides::new().with_base("idlepay", &base);
        let out = collect_one(
            "idlepay",
            &cfg,
            Context::default(),
            None,
            &client,
            &overrides,
        )
        .await;
        assert_eq!(
            out.error_kind,
            Some(ErrorKind::Shape),
            "overview {status} must be Shape: {out:?}"
        );
    }

    // 5. Only HTTP 401 at sign-in -> ErrorKind::Auth.
    let router = Router::new().route("/auth/login", get(login_page)).route(
        "/api/auth/login",
        post(|| async { (StatusCode::UNAUTHORIZED, "bad creds") }),
    );
    let base = spawn_mock(router).await;
    let overrides = EndpointOverrides::new().with_base("idlepay", &base);
    let out = collect_one(
        "idlepay",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.error_kind, Some(ErrorKind::Auth), "{out:?}");
}

#[tokio::test]
async fn idlepay_verification_only_checks_json_message() {
    let client = HttpClient::default();
    let cfg = BTreeMap::from([
        ("idlepay_email".into(), "a@b.com".into()),
        ("idlepay_password".into(), "pw".into()),
    ]);
    let login_page = || async {
        (
            StatusCode::OK,
            [(axum::http::header::SET_COOKIE, "ipaycsrf=tok123; Path=/")],
            "ok",
        )
    };

    // 400 with "verification" in JSON `error` field (not `message`) must NOT be Shape.
    let router = Router::new().route("/auth/login", get(login_page)).route(
        "/api/auth/login",
        post(|| async {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "verification failed"})),
            )
        }),
    );
    let base = spawn_mock(router).await;
    let overrides = EndpointOverrides::new().with_base("idlepay", &base);
    let out = collect_one(
        "idlepay",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_ne!(
        out.error_kind,
        Some(ErrorKind::Shape),
        "error field must not trigger verification shape error: {out:?}"
    );

    // 400 with "verification" in plain text body must NOT be Shape.
    let router = Router::new().route("/auth/login", get(login_page)).route(
        "/api/auth/login",
        post(|| async { (StatusCode::BAD_REQUEST, "verification required") }),
    );
    let base = spawn_mock(router).await;
    let overrides = EndpointOverrides::new().with_base("idlepay", &base);
    let out = collect_one(
        "idlepay",
        &cfg,
        Context::default(),
        None,
        &client,
        &overrides,
    )
    .await;
    assert_ne!(
        out.error_kind,
        Some(ErrorKind::Shape),
        "plain text body must not trigger verification shape error: {out:?}"
    );
}
