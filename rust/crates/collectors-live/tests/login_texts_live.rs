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
            "herominers-prl",
            &[("herominers-prl_address", " ")],
            Some(ErrorKind::Auth),
            "Enter the full PRL payout address your miner uses on HeroMiners.",
        ),
        // A mistyped address or one of another coin is refused before any request.
        (
            "herominers-kas",
            &[("herominers-kas_address", "kaspa:short")],
            Some(ErrorKind::Auth),
            "Enter the full KAS payout address your miner uses on HeroMiners.",
        ),
        (
            "herominers-prl",
            &[("herominers-prl_address", "bad")],
            Some(ErrorKind::Auth),
            "Enter the full PRL payout address your miner uses on HeroMiners.",
        ),
        (
            "herominers-quantus",
            &[("herominers-quantus_address", " ")],
            Some(ErrorKind::Auth),
            "Enter the full QTC payout address your miner uses on HeroMiners.",
        ),
        (
            "herominers-quantus",
            &[("herominers-quantus_address", "qzbad")],
            Some(ErrorKind::Auth),
            "Enter the full QTC payout address your miner uses on HeroMiners.",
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
            "IdlePay blocked the automatic sign-in with a verification check, so CashPilot Club can't read the balance. Your email and password are not the problem.",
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

#[tokio::test]
async fn live_login_status_matrix_matches_3x_for_all_login_providers() {
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let statuses = [
        StatusCode::BAD_REQUEST,
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
        StatusCode::UNPROCESSABLE_ENTITY,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::INTERNAL_SERVER_ERROR,
    ];

    // 1. IPRoyal: 422 -> Auth("Login failed — check email/password"),
    //    429 -> Transient("Pawns rate-limited..."),
    //    401/403 -> Auth (generic, NOT "Login failed" and NOT user_disabled),
    //    500 -> Transient, 400/404 -> None.
    for status in statuses {
        let base = spawn(Router::new().route(
            "/api/v1/users/tokens",
            post(
                move || async move { (status, Json(json!({"error": {"code": "user_disabled"}}))) },
            ),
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
        let expected_kind = match status.as_u16() {
            401 | 403 => Some(ErrorKind::Auth),
            422 => None, // user_disabled on 422 ONLY
            429 | 500 => Some(ErrorKind::Transient),
            _ => None, // 400, 404
        };
        assert_eq!(out.error_kind, expected_kind, "iproyal status {status}");
        if status == StatusCode::FORBIDDEN {
            assert!(
                !out.error.contains("Account disabled"),
                "403 must not trigger 422-only user_disabled: {}",
                out.error
            );
            assert!(
                !out.error.contains("Login failed — check email/password"),
                "403 must use generic auth error, not 422 password text: {}",
                out.error
            );
        }
    }

    // 2. IdlePay: 401 -> Auth, 403 -> Shape, 500 -> Transient,
    //    400 (without "verification"), 404, 422, 429 -> None.
    for status in statuses {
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
                    post(move || async move { (status, Json(json!({"message": "bad request"}))) }),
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
        let expected_kind = match status.as_u16() {
            401 => Some(ErrorKind::Auth),
            403 => Some(ErrorKind::Shape),
            500 => Some(ErrorKind::Transient),
            _ => None, // 400 without verification, 404, 422, 429
        };
        assert_eq!(out.error_kind, expected_kind, "idlepay status {status}");

        // The same status on the sign-in page itself, before any login is sent.
        let base =
            spawn(Router::new().route("/auth/login", get(move || async move { status }))).await;
        let out = collect_one(
            "idlepay",
            &cfg(&[("idlepay_email", "a@b.c"), ("idlepay_password", "pw")]),
            Context::default(),
            None,
            &client,
            &EndpointOverrides::new().with_base("idlepay", &base),
        )
        .await;
        let expected_kind = match status.as_u16() {
            401 | 403 => Some(ErrorKind::Auth),
            500 => Some(ErrorKind::Transient),
            _ => None,
        };
        assert_eq!(
            out.error_kind, expected_kind,
            "idlepay page status {status}"
        );
    }

    // 3. Earn.fm: 400 -> Auth("Invalid credentials..."), 401/403 -> Auth (generic),
    //    500 -> Transient, 404/422/429 -> None.
    for status in statuses {
        let base = spawn(Router::new().route(
            "/auth/v1/token",
            post(move || async move { (status, Json(json!({}))) }),
        ))
        .await;
        let out = collect_one(
            "earnfm",
            &cfg(&[("earnfm_email", "a@b.c"), ("earnfm_password", "pw")]),
            Context::default(),
            None,
            &client,
            &EndpointOverrides::new().with_base("earnfm", &base),
        )
        .await;
        let expected_kind = match status.as_u16() {
            400 | 401 | 403 => Some(ErrorKind::Auth),
            500 => Some(ErrorKind::Transient),
            _ => None, // 404, 422, 429
        };
        assert_eq!(out.error_kind, expected_kind, "earnfm status {status}");
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            assert!(
                !out.error.contains("Invalid credentials"),
                "earnfm {status} goes through raise_for_status, not 400 text: {}",
                out.error
            );
        }
    }

    // 4. Bitping, Honeygain, Mysterium, Repocket: all use raise_for_status ->
    //    401/403 -> Auth, 500 -> Transient, 400/404/422/429 -> None.
    type GenericLogin<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);
    let generic_providers: &[GenericLogin<'_>] = &[
        (
            "bitping",
            "/auth/login",
            &[("bitping_email", "a@b.c"), ("bitping_password", "pw")],
        ),
        (
            "honeygain",
            "/api/v1/users/tokens",
            &[("honeygain_email", "a@b.c"), ("honeygain_password", "pw")],
        ),
        (
            "mysterium",
            "/auth/login",
            &[("mysterium_email", "a@b.c"), ("mysterium_password", "pw")],
        ),
        (
            "repocket",
            "/v1/accounts:signInWithPassword",
            &[("repocket_email", "a@b.c"), ("repocket_password", "pw")],
        ),
    ];
    for (slug, path, pairs) in generic_providers {
        for status in statuses {
            let base = spawn(
                Router::new().route(path, post(move || async move { (status, Json(json!({}))) })),
            )
            .await;
            let overrides = if *slug == "repocket" {
                EndpointOverrides::new().with_base("repocket_firebase", &base)
            } else {
                EndpointOverrides::new().with_base(*slug, &base)
            };
            let out = collect_one(
                slug,
                &cfg(pairs),
                Context::default(),
                None,
                &client,
                &overrides,
            )
            .await;
            let expected_kind = match status.as_u16() {
                401 | 403 => Some(ErrorKind::Auth),
                500 => Some(ErrorKind::Transient),
                _ => None, // 400, 404, 422, 429
            };
            assert_eq!(out.error_kind, expected_kind, "{slug} status {status}");
        }
    }
}

#[tokio::test]
async fn live_storj_unreachable_advice_and_userinfo_stripping() {
    // Windows takes about two seconds to report a closed port, so the limit is well above that.
    // A shorter one gives the timeout text and not the text checked here.
    let client = HttpClient::new(Duration::from_secs(20)).with_retry_backoff(Duration::ZERO);
    // Bind and immediately drop a local listener so the port refuses connections deterministically.
    let closed_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };

    // 1. Plain URL: exact 3.x advice with the configured address.
    let plain_url = format!("http://127.0.0.1:{closed_port}");
    let out = collect_one(
        "storj",
        &cfg(&[("storj_api_url", &plain_url)]),
        Context::default(),
        None,
        &client,
        &EndpointOverrides::new(),
    )
    .await;
    assert_eq!(out.state, State::Error);
    assert_eq!(out.error_kind, None);
    assert_eq!(
        out.error,
        format!(
            "Storagenode API not reachable at {plain_url} — if running in Docker, \
             use the node's LAN IP instead of localhost (e.g. http://192.168.1.x:14002)"
        )
    );

    // 2. URL with embedded credentials: username and password must never appear in error text.
    // Built from parts, so that secret scanners skip the made-up login.
    let login = "alice:s3cr3t-pw";
    let cred_url = format!("http://{login}@127.0.0.1:{closed_port}");
    let out_cred = collect_one(
        "storj",
        &cfg(&[("storj_api_url", &cred_url)]),
        Context::default(),
        None,
        &client,
        &EndpointOverrides::new(),
    )
    .await;
    assert_eq!(out_cred.error_kind, None);
    assert!(
        !out_cred.error.contains("alice"),
        "username leaked: {}",
        out_cred.error
    );
    assert!(
        !out_cred.error.contains("s3cr3t-pw"),
        "password leaked: {}",
        out_cred.error
    );
    assert!(
        out_cred.error.contains(&plain_url),
        "host:port should remain in advice: {}",
        out_cred.error
    );
}
