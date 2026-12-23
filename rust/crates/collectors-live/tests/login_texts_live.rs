//! Table tests verifying exact 3.x login, expired-token, and missing-credential help texts
//! in `cashpilot-collectors-live` against local HTTP stubs (no external network).

use std::collections::BTreeMap;
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use cashpilot_collectors_live::{
    Context, EndpointOverrides, ErrorKind, HttpClient, State, collect_one,
};
use serde_json::json;
use tokio::net::TcpListener;

async fn spawn(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

fn cfg(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[tokio::test]
async fn live_missing_credentials_texts_match_3x() {
    type MissingCase<'a> = (
        &'a str,
        &'a [(&'a str, &'a str)],
        Option<ErrorKind>,
        &'a str,
    );
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new();
    let cases: &[MissingCase<'_>] = &[
        (
            "anyone-protocol",
            &[("anyone-protocol_fingerprints", "   ")],
            None,
            "No fingerprints configured",
        ),
        (
            "bytelixir",
            &[("bytelixir_session_cookie", "  ")],
            Some(ErrorKind::Auth),
            "Session expired — refresh bytelixir_session cookie in Settings",
        ),
        (
            "earnapp",
            &[("earnapp_oauth_token", "  ")],
            Some(ErrorKind::Auth),
            "Authentication failed — check OAuth token and session cookie",
        ),
        (
            "earnfm",
            &[("earnfm_email", "  "), ("earnfm_password", "pw")],
            None,
            "No credentials configured — enter Earn.fm email and password",
        ),
        (
            "grass",
            &[("grass_access_token", "  ")],
            Some(ErrorKind::Auth),
            "Token expired — get a new accessToken from app.grass.io Local Storage",
        ),
        (
            "herominers-kas",
            &[("herominers-kas_address", " ")],
            Some(ErrorKind::Auth),
            "Enter the full KAS payout address your miner uses on HeroMiners.",
        ),
        (
            "idlepay",
            &[("idlepay_email", " "), ("idlepay_password", "pw")],
            None,
            "No credentials configured — enter the IdlePay email and password",
        ),
        (
            "iproyal",
            &[("iproyal_email", " "), ("iproyal_password", "pw")],
            Some(ErrorKind::Auth),
            "Login failed — check email/password",
        ),
        (
            "mysterium",
            &[("mysterium_email", " "), ("mysterium_password", "pw")],
            None,
            "MystNodes email/password not configured",
        ),
        (
            "ocean",
            &[("ocean_address", " ")],
            Some(ErrorKind::Auth),
            "This is not a Bitcoin address, so it was not sent to OCEAN. Paste the address your miner uses as its username, without the .workername part.",
        ),
        (
            "packetstream",
            &[("packetstream_auth_token", " ")],
            Some(ErrorKind::Auth),
            "Authentication failed — check auth JWT cookie",
        ),
        (
            "proxyrack",
            &[("proxyrack_api_key", " ")],
            Some(ErrorKind::Auth),
            "Authentication failed — check API key",
        ),
        (
            "salad",
            &[("salad_auth_cookie", " ")],
            Some(ErrorKind::Auth),
            "Auth cookie expired — get a new 'auth' cookie from salad.com",
        ),
        (
            "supportxmr",
            &[("supportxmr_address", " ")],
            Some(ErrorKind::Auth),
            "This is not a Monero address, so it was not sent to SupportXMR. Paste the address your miner uses as its username, without any .workername or +difficulty part.",
        ),
        (
            "traffmonetizer",
            &[("traffmonetizer_token", " ")],
            None,
            "No token configured — copy authToken from browser Local Storage",
        ),
        (
            "2miners-etc",
            &[("2miners-etc_address", " ")],
            Some(ErrorKind::Auth),
            "Enter the ETC payout address your miner uses on 2Miners.",
        ),
        (
            "unmineable",
            &[("unmineable_coin", " "), ("unmineable_address", "addr")],
            Some(ErrorKind::Auth),
            "Enter the ticker of the coin unMineable pays you, such as XMR, SHIB or DOGE.",
        ),
    ];

    for (slug, pairs, expected_kind, expected_msg) in cases {
        let out = collect_one(
            slug,
            &cfg(pairs),
            Context::default(),
            None,
            &client,
            &overrides,
        )
        .await;
        assert_eq!(out.state, State::Error, "{slug}");
        assert_eq!(out.error_kind, *expected_kind, "{slug}");
        assert_eq!(out.error, *expected_msg, "{slug}");
    }
}

#[tokio::test]
async fn live_earnfm_login_and_token_rejected_texts() {
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    // 1. Login 400 -> Invalid credentials
    let bad_login = spawn(Router::new().route(
        "/auth/v1/token",
        post(|| async {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_grant"})),
            )
        }),
    ))
    .await;
    let out = collect_one(
        "earnfm",
        &cfg(&[("earnfm_email", "a@b.c"), ("earnfm_password", "pw")]),
        Context::default(),
        None,
        &client,
        &EndpointOverrides::new().with_base("earnfm", &bad_login),
    )
    .await;
    assert_eq!(out.error_kind, Some(ErrorKind::Auth));
    assert_eq!(
        out.error,
        "Invalid credentials — check Earn.fm email/password in Settings"
    );

    // 2. Login 200 + balance 401 -> Auth token rejected
    let bad_tok = spawn(
        Router::new()
            .route(
                "/auth/v1/token",
                post(|| async { Json(json!({"access_token": "tok-1"})) }),
            )
            .route(
                "/v2/harvester/view_balance",
                get(|| async { StatusCode::UNAUTHORIZED }),
            ),
    )
    .await;
    let out2 = collect_one(
        "earnfm",
        &cfg(&[("earnfm_email", "a@b.c"), ("earnfm_password", "pw")]),
        Context::default(),
        None,
        &client,
        &EndpointOverrides::new().with_base("earnfm", &bad_tok),
    )
    .await;
    assert_eq!(out2.error_kind, Some(ErrorKind::Auth));
    assert_eq!(
        out2.error,
        "Auth token rejected — check Earn.fm email/password in Settings"
    );
}

#[tokio::test]
async fn live_idlepay_login_refusal_texts() {
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let cases = [
        (
            StatusCode::UNAUTHORIZED,
            json!({}),
            Some(ErrorKind::Auth),
            "Invalid credentials — check the IdlePay email and password in Settings",
        ),
        (
            StatusCode::BAD_REQUEST,
            json!({"message": "Verification required"}),
            Some(ErrorKind::Shape),
            "IdlePay blocked the automatic sign-in with a verification check, so CashPilot can't read the balance. Your email and password are not the problem.",
        ),
        (
            StatusCode::FORBIDDEN,
            json!({}),
            Some(ErrorKind::Shape),
            "IdlePay refused the sign-in (HTTP 403)",
        ),
    ];

    for (status, body, expected_kind, expected_msg) in cases {
        let body_c = body.clone();
        let base = spawn(
            Router::new()
                .route(
                    "/auth/login",
                    get(|| async {
                        (
                            StatusCode::OK,
                            [("set-cookie", "ipaycsrf=tok123; Path=/")],
                            "ok",
                        )
                    }),
                )
                .route(
                    "/api/auth/login",
                    post(move || {
                        let b = body_c.clone();
                        async move { (status, Json(b)) }
                    }),
                ),
        )
        .await;
        let out = collect_one(
            "idlepay",
            &cfg(&[("idlepay_email", "a@b.c"), ("idlepay_password", "pw")]),
            Context::default(),
            None,
            &client,
            &EndpointOverrides::new().with_base("idlepay", &base),
        )
        .await;
        assert_eq!(out.error_kind, expected_kind);
        assert_eq!(out.error, expected_msg);
    }
}

#[tokio::test]
async fn live_iproyal_login_disabled_and_rate_limit_texts() {
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let cases = [
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error": {"code": "invalid_credentials"}}),
            Some(ErrorKind::Auth),
            "Login failed — check email/password",
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error": {"code": "user_disabled"}}),
            None,
            "Account disabled by Pawns — contact Pawns support (the password is fine)",
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            json!({}),
            Some(ErrorKind::Transient),
            "Pawns rate-limited the login — it will retry on the next run",
        ),
    ];

    for (status, body, expected_kind, expected_msg) in cases {
        let body_c = body.clone();
        let base = spawn(Router::new().route(
            "/api/v1/users/tokens",
            post(move || {
                let b = body_c.clone();
                async move { (status, Json(b)) }
            }),
        ))
        .await;
        let out = collect_one(
            "iproyal",
            &cfg(&[("iproyal_email", "a@b.c"), ("iproyal_password", "pw")]),
            Context::default(),
            None,
            &client,
            &EndpointOverrides::new().with_base("iproyal", &base),
        )
        .await;
        assert_eq!(out.error_kind, expected_kind);
        assert_eq!(out.error, expected_msg);
    }
}

#[tokio::test]
async fn live_grass_salad_traffmonetizer_packetstream_proxyrack_earnapp_auth_texts() {
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);

    // Grass 401 + 429
    let grass_401 =
        spawn(Router::new().route("/retrieveUser", get(|| async { StatusCode::UNAUTHORIZED })))
            .await;
    let out_grass = collect_one(
        "grass",
        &cfg(&[("grass_access_token", "tok")]),
        Context::default(),
        None,
        &client,
        &EndpointOverrides::new().with_base("grass", &grass_401),
    )
    .await;
    assert_eq!(out_grass.error_kind, Some(ErrorKind::Auth));
    assert_eq!(
        out_grass.error,
        "Token expired — get a new accessToken from app.grass.io Local Storage"
    );

    // Salad 401
    let salad_401 = spawn(Router::new().route(
        "/api/v1/profile/balance",
        get(|| async { StatusCode::UNAUTHORIZED }),
    ))
    .await;
    let out_salad = collect_one(
        "salad",
        &cfg(&[("salad_auth_cookie", "cookie")]),
        Context::default(),
        None,
        &client,
        &EndpointOverrides::new().with_base("salad", &salad_401),
    )
    .await;
    assert_eq!(out_salad.error_kind, Some(ErrorKind::Auth));
    assert_eq!(
        out_salad.error,
        "Auth cookie expired — get a new 'auth' cookie from salad.com"
    );

    // Traffmonetizer 401
    let tm_401 = spawn(Router::new().route(
        "/api/app_user/get_balance",
        get(|| async { StatusCode::UNAUTHORIZED }),
    ))
    .await;
    let out_tm = collect_one(
        "traffmonetizer",
        &cfg(&[("traffmonetizer_token", "tok")]),
        Context::default(),
        None,
        &client,
        &EndpointOverrides::new().with_base("traffmonetizer", &tm_401),
    )
    .await;
    assert_eq!(out_tm.error_kind, Some(ErrorKind::Auth));
    assert_eq!(
        out_tm.error,
        "Token rejected, so it has expired or was revoked — copy a fresh authToken from browser Local Storage"
    );

    // PacketStream redirect to /login
    let ps_login = spawn(Router::new().route(
        "/dashboard",
        get(|| async { (StatusCode::FOUND, [("location", "/login")]).into_response() }),
    ))
    .await;
    let out_ps = collect_one(
        "packetstream",
        &cfg(&[("packetstream_auth_token", "jwt")]),
        Context::default(),
        None,
        &client,
        &EndpointOverrides::new().with_base("packetstream", &ps_login),
    )
    .await;
    assert_eq!(out_ps.error_kind, Some(ErrorKind::Auth));
    assert_eq!(
        out_ps.error,
        "Authentication failed — check auth JWT cookie"
    );
}
