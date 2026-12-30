use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{
    Json, Router,
    extract::RawQuery,
    http::{HeaderMap, StatusCode, header},
    routing::{get, post},
};
use cashpilot_collectors_live::{
    ClaimResult, Context, CookieJar, EndpointOverrides, ErrorKind, HttpClient, HttpError,
    MysteriumClaimAdapter, NOT_AWARDED, STATUS_CLAIMED, State, classify_http_error, collect_one,
    login_fingerprint, providers::grass::retry_after_wait, retry_transient,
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
async fn cross_origin_redirect_drops_authorization_and_cookie_and_scopes_jar() {
    let saw_auth = Arc::new(AtomicUsize::new(0));
    let saw_cookie = Arc::new(AtomicUsize::new(0));
    let saw_auth_b = Arc::clone(&saw_auth);
    let saw_cookie_b = Arc::clone(&saw_cookie);

    // Server B (different origin: different port on 127.0.0.1)
    let server_b = spawn_mock(Router::new().route(
        "/landing",
        get(move |headers: HeaderMap| {
            let a = Arc::clone(&saw_auth_b);
            let c = Arc::clone(&saw_cookie_b);
            async move {
                if headers.contains_key(header::AUTHORIZATION) {
                    a.fetch_add(1, Ordering::SeqCst);
                }
                if headers.contains_key(header::COOKIE) {
                    c.fetch_add(1, Ordering::SeqCst);
                }
                Json(json!({"ok": true}))
            }
        }),
    ))
    .await;

    let target = format!("{server_b}/landing");
    let server_a = spawn_mock(Router::new().route(
        "/start",
        get(move || {
            let loc = target.clone();
            async move { (StatusCode::FOUND, [(header::LOCATION, loc)], "redirecting") }
        }),
    ))
    .await;

    let client = HttpClient::default();
    let jar = CookieJar::new();
    jar.set_for_url(&server_a, "bytelixir_session", "secret-session");
    let resp = client
        .get(
            &format!("{server_a}/start"),
            &[
                ("Authorization", "Bearer top-secret"),
                ("Cookie", "inline=1"),
            ],
            Some(&jar),
            true,
        )
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(
        saw_auth.load(Ordering::SeqCst),
        0,
        "Authorization must be dropped on cross-origin redirect"
    );
    assert_eq!(
        saw_cookie.load(Ordering::SeqCst),
        0,
        "Cookie header must be dropped on cross-origin redirect"
    );

    // Host-scoped CookieJar: cookies for dash.bytelixir.com must never be sent to evil.example.
    let scoped = CookieJar::new();
    scoped.set_for_host("dash.bytelixir.com", "bytelixir_session", "tok123");
    assert_eq!(
        scoped
            .header_value_for_host("dash.bytelixir.com")
            .as_deref(),
        Some("bytelixir_session=tok123")
    );
    assert_eq!(scoped.header_value_for_host("evil.example"), None);
    assert_eq!(scoped.header_value_for_host("other.bytelixir.com"), None);
}

#[tokio::test]
async fn transient_classification_and_retry_port_base_py() {
    assert_eq!(
        classify_http_error(&HttpError::Timeout),
        Some(ErrorKind::Transient)
    );
    assert_eq!(
        classify_http_error(&HttpError::Connect("refused".into())),
        Some(ErrorKind::Transient)
    );
    assert_eq!(
        classify_http_error(&HttpError::Tls("handshake".into())),
        Some(ErrorKind::Transient)
    );
    assert_eq!(
        classify_http_error(&HttpError::InvalidUrl("bad".into())),
        None
    );

    // 2 retries with backoff: fails twice transiently, succeeds on 3rd attempt.
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_c = Arc::clone(&attempts);
    let val = retry_transient(2, Duration::from_millis(1), move || {
        let a = Arc::clone(&attempts_c);
        async move {
            let n = a.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                Err(HttpError::Connect("transient reset".into()))
            } else {
                Ok("ok")
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(val, "ok");
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    // Unreachable port classifies as ErrorKind::Transient in collector output.
    let client = HttpClient::new(Duration::from_millis(200)).with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("grass", "http://127.0.0.1:1");
    let cfg = BTreeMap::from([("grass_access_token".into(), "tok".into())]);
    let out = collect_one("grass", &cfg, Context::default(), None, &client, &overrides).await;
    assert_eq!(out.state, State::Error);
    assert_eq!(out.error_kind, Some(ErrorKind::Transient));
}

#[test]
fn webpki_roots_client_builds_without_system_ca_file() {
    let client = HttpClient::with_webpki_roots_only(Duration::from_secs(5));
    assert!(
        client.root_cert_count() >= 100,
        "expected embedded WebPKI roots, got {}",
        client.root_cert_count()
    );
}

#[tokio::test]
async fn earnapp_sends_appid_and_version_query_on_all_three_endpoints() {
    let seen_queries = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let q1 = Arc::clone(&seen_queries);
    let q2 = Arc::clone(&seen_queries);
    let q3 = Arc::clone(&seen_queries);

    let router = Router::new()
        .route(
            "/dashboard/api/sec/rotate_xsrf",
            get(move |RawQuery(q): RawQuery| {
                let log = Arc::clone(&q1);
                async move {
                    log.lock()
                        .unwrap()
                        .push(("rotate_xsrf".into(), q.unwrap_or_default()));
                    (
                        [(header::SET_COOKIE, "xsrf-token=tok99; Path=/")],
                        StatusCode::OK,
                    )
                }
            }),
        )
        .route(
            "/dashboard/api/money",
            get(move |RawQuery(q): RawQuery| {
                let log = Arc::clone(&q2);
                async move {
                    log.lock()
                        .unwrap()
                        .push(("money".into(), q.unwrap_or_default()));
                    Json(json!({"balance": 12.34}))
                }
            }),
        )
        .route(
            "/dashboard/api/devices",
            get(move |RawQuery(q): RawQuery| {
                let log = Arc::clone(&q3);
                async move {
                    log.lock()
                        .unwrap()
                        .push(("devices".into(), q.unwrap_or_default()));
                    Json(json!([{"uuid": "sdk-node-1"}]))
                }
            }),
        );

    let base = spawn_mock(router).await;
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("earnapp", &base);
    let cfg = BTreeMap::from([("earnapp_oauth_token".into(), "ea-tok".into())]);
    let ctx = Context {
        device_ids: BTreeSet::from(["sdk-node-1".to_owned(), "sdk-node-missing".to_owned()]),
        ..Context::default()
    };
    let out = collect_one("earnapp", &cfg, ctx, None, &client, &overrides).await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(12.34));
    assert_eq!(
        out.unlinked_devices,
        Some(vec!["sdk-node-missing".to_owned()])
    );

    let queries = seen_queries.lock().unwrap().clone();
    assert_eq!(
        queries,
        vec![
            (
                "rotate_xsrf".into(),
                "appid=earnapp&version=1.627.783".into()
            ),
            ("money".into(), "appid=earnapp&version=1.627.783".into()),
            ("devices".into(), "appid=earnapp&version=1.627.783".into()),
        ]
    );
}

#[tokio::test]
async fn grass_retries_429_three_times_caps_retry_after_and_handles_missing_total_points() {
    // Verify Retry-After cap at 60s and default 30s.
    let make_resp = |hdr: Option<&str>| {
        let mut headers = BTreeMap::new();
        if let Some(v) = hdr {
            headers.insert("retry-after".to_owned(), vec![v.to_owned()]);
        }
        cashpilot_collectors_live::HttpResponse {
            method: "GET".into(),
            path_suffix: "/retrieveUser".into(),
            status: 429,
            headers,
            body: Default::default(),
            final_path: "/retrieveUser".into(),
        }
    };
    assert_eq!(retry_after_wait(&make_resp(None)), Duration::from_secs(30));
    assert_eq!(
        retry_after_wait(&make_resp(Some("120"))),
        Duration::from_secs(60)
    );
    assert_eq!(
        retry_after_wait(&make_resp(Some("15"))),
        Duration::from_secs(15)
    );

    // 3x 429 with Retry-After: 0, then 4th attempt succeeds with missing totalPoints,
    // which must fall back to /activeDevices.
    let user_hits = Arc::new(AtomicUsize::new(0));
    let dev_hits = Arc::new(AtomicUsize::new(0));
    let uh = Arc::clone(&user_hits);
    let dh = Arc::clone(&dev_hits);

    let router = Router::new()
        .route(
            "/retrieveUser",
            get(move || {
                let h = Arc::clone(&uh);
                async move {
                    let n = h.fetch_add(1, Ordering::SeqCst);
                    if n < 3 {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            [(header::RETRY_AFTER, "0")],
                            Json(json!({"error": "rate limited"})),
                        )
                    } else {
                        // Missing totalPoints key altogether — must be treated as 0.
                        (
                            StatusCode::OK,
                            [(header::RETRY_AFTER, "0")],
                            Json(json!({"result": {"data": {"username": "test"}}})),
                        )
                    }
                }
            }),
        )
        .route(
            "/activeDevices",
            get(move || {
                let h = Arc::clone(&dh);
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "result": {
                            "data": [
                                {"aggUptime": 7200, "ipScore": 100, "multiplier": 1}
                            ]
                        }
                    }))
                }
            }),
        );

    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new().with_base("grass", &base);
    let cfg = BTreeMap::from([("grass_access_token".into(), "grass-jwt".into())]);
    let out = collect_one("grass", &cfg, Context::default(), None, &client, &overrides).await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    // (7200 / 3600) * 50 * (100 / 100) * 1 = 100.0
    assert_eq!(out.balance, Some(100.0));
    assert_eq!(user_hits.load(Ordering::SeqCst), 4);
    assert_eq!(dev_hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mysterium_claim_adapter_matches_3x_fixtures() {
    // Case 1: awarded with amount == 0 is NOT due.
    let r_zero = spawn_mock(
        Router::new()
            .route(
                "/api/v2/auth/login",
                post(|| async { Json(json!({"accessToken": "tok", "refreshToken": "ref"})) }),
            )
            .route(
                "/api/v2/reward-program/reward",
                get(|| async { Json(json!({"status": "awarded", "amount": 0})) }),
            ),
    )
    .await;
    let client = HttpClient::default();
    let adapter = MysteriumClaimAdapter::new("a@b.com", "pw");
    let ov_zero = EndpointOverrides::new().with_base("mysterium", format!("{r_zero}/api/v2"));
    let st = adapter.status(&client, &ov_zero).await;
    assert_eq!(st.result, ClaimResult::NotDue);
    assert_eq!(st.detail, NOT_AWARDED);

    // Case 2: POST returns 200 without txHash -> must read back GET /reward-program/reward.
    // If read-back says status="claimed", succeeds; if still "awarded", returns Error("unexpected answer").
    let call_num = Arc::new(AtomicUsize::new(0));
    let cn = Arc::clone(&call_num);
    let r_readback = spawn_mock(
        Router::new()
            .route(
                "/api/v2/auth/login",
                post(|| async { Json(json!({"accessToken": "tok", "refreshToken": "ref"})) }),
            )
            .route(
                "/api/v2/reward-program/reward",
                get(move || {
                    let c = Arc::clone(&cn);
                    async move {
                        if c.fetch_add(1, Ordering::SeqCst) == 0 {
                            Json(json!({"status": "awarded", "amount": 1.25}))
                        } else {
                            Json(json!({"status": "claimed", "amount": 1.25}))
                        }
                    }
                }),
            )
            .route(
                "/api/v2/reward-program/reward/claim",
                post(|| async { Json(json!({"ok": true})) }),
            ),
    )
    .await;
    let ov_rb = EndpointOverrides::new().with_base("mysterium", format!("{r_readback}/api/v2"));
    let out = adapter.claim(&client, &ov_rb).await;
    assert_eq!(out.result, ClaimResult::Claimed);
    assert_eq!(out.amount, Some(1.25));
    assert_eq!(out.posts, Some(1));

    // Read-back still "awarded" (not "claimed") -> must NOT claim success!
    let r_unconfirmed = spawn_mock(
        Router::new()
            .route(
                "/api/v2/auth/login",
                post(|| async { Json(json!({"accessToken": "tok", "refreshToken": "ref"})) }),
            )
            .route(
                "/api/v2/reward-program/reward",
                get(|| async { Json(json!({"status": "awarded", "amount": 1.25})) }),
            )
            .route(
                "/api/v2/reward-program/reward/claim",
                post(|| async { Json(json!({"ok": true})) }),
            ),
    )
    .await;
    let ov_unc = EndpointOverrides::new().with_base("mysterium", format!("{r_unconfirmed}/api/v2"));
    let out_unc = adapter.claim(&client, &ov_unc).await;
    assert_eq!(out_unc.result, ClaimResult::Error);
    assert_eq!(out_unc.detail, "unexpected answer");
    assert_eq!(out_unc.posts, Some(1));

    // Direct status "claimed" -> NotDue("status claimed")
    let r_claimed = spawn_mock(
        Router::new()
            .route(
                "/api/v2/auth/login",
                post(|| async { Json(json!({"accessToken": "tok", "refreshToken": "ref"})) }),
            )
            .route(
                "/api/v2/reward-program/reward",
                get(|| async { Json(json!({"status": "claimed", "amount": 1.25})) }),
            ),
    )
    .await;
    let ov_cl = EndpointOverrides::new().with_base("mysterium", format!("{r_claimed}/api/v2"));
    let st_cl = adapter.status(&client, &ov_cl).await;
    assert_eq!(st_cl.result, ClaimResult::NotDue);
    assert_eq!(st_cl.detail, STATUS_CLAIMED);
}

#[test]
fn login_fingerprint_uses_unicode_lowercasing() {
    let cfg_upper = BTreeMap::from([
        ("honeygain_email".into(), "  ÜSER@Example.COM  ".into()),
        ("honeygain_password".into(), "pw1".into()),
    ]);
    let cfg_lower = BTreeMap::from([
        ("honeygain_email".into(), "üser@example.com".into()),
        ("honeygain_password".into(), "pw2".into()),
    ]);
    assert_eq!(
        login_fingerprint("honeygain", &cfg_upper),
        login_fingerprint("honeygain", &cfg_lower)
    );
}

/// A client reads 32 MiB of an answer at most, unless its caller set another limit.
#[tokio::test]
async fn an_answer_is_cut_at_the_default_limit() {
    let base =
        spawn_mock(Router::new().route("/", get(|| async { vec![b'x'; (32 << 20) + 1] }))).await;
    let read = |http: HttpClient| {
        let base = base.clone();
        async move { http.get(&base, &[], None, false).await.unwrap().body.len() }
    };
    let http = HttpClient::new(Duration::from_secs(30));
    assert_eq!(read(http.clone()).await, 32 << 20);
    assert_eq!(read(http.with_max_body(64 << 20)).await, (32 << 20) + 1);
}
