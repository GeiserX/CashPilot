use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use cashpilot_collectors_live::{
    Context, DeviceRegisterOutcome, EndpointOverrides, ErrorKind, HttpClient, State, collect_one,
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
            post(|headers: HeaderMap| async move {
                assert_eq!(
                    headers.get("apikey").unwrap(),
                    "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.ewogICJyb2xlIjogImFub24iLAogICJpc3MiOiAic3VwYWJhc2UiLAogICJpYXQiOiAxNjkyNjU1MjAwLAogICJleHAiOiAxODUwNTA4MDAwCn0.jp-Uj5ro0jj7MHnlE8HHZRsZAFOI1d_T9n_9tnE09vM"
                );
                Json(json!({"access_token": "efm-tok"}))
            }),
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
            get(|headers: HeaderMap| async move {
                assert_eq!(headers.get("auth-token").unwrap(), "rp-id");
                Json(json!({"centsCredited": 1234}))
            }),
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

/// Read the whole request (headers plus any Content-Length body) before answering.
/// On Windows, closing a socket that still holds unread request bytes sends a reset,
/// and that reset can destroy the response before the client reads it.
async fn read_http_request(stream: &tokio::net::TcpStream) -> Option<Vec<u8>> {
    let mut request = Vec::new();
    let mut chunk = [0u8; 1024];
    let mut needed: Option<usize> = None;
    loop {
        if let Some(total) = needed {
            if request.len() >= total {
                return Some(request);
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
            return None;
        }
        match stream.try_read(&mut chunk) {
            Ok(0) => return None,
            Ok(read) => request.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => return None,
        }
    }
}

async fn write_http_response(stream: tokio::net::TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut remaining = response.as_bytes();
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

async fn spawn_repocket_retry_server() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let balance_hits = Arc::new(AtomicUsize::new(0));
    let balance_hits_task = Arc::clone(&balance_hits);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let hits = Arc::clone(&balance_hits_task);
            tokio::spawn(async move {
                let Some(request) = read_http_request(&stream).await else {
                    return;
                };
                let first_line = String::from_utf8_lossy(&request);
                if first_line.starts_with("POST /v1/accounts:signInWithPassword") {
                    write_http_response(
                        stream,
                        "200 OK",
                        r#"{"idToken":"rp-id","refreshToken":"rp-ref"}"#,
                    )
                    .await;
                } else if first_line.starts_with("POST /v1/token") {
                    write_http_response(stream, "200 OK", r#"{"id_token":"rp-fresh"}"#).await;
                } else if first_line.starts_with("GET /api/reports/current") {
                    let hit = hits.fetch_add(1, Ordering::SeqCst);
                    if hit == 0 || hit == 2 {
                        return;
                    }
                    if hit == 1 {
                        write_http_response(stream, "401 Unauthorized", "{}").await;
                    } else {
                        write_http_response(stream, "200 OK", r#"{"centsCredited":1234}"#).await;
                    }
                }
            });
        }
    });
    (format!("http://{addr}"), balance_hits)
}

#[tokio::test]
async fn repocket_retries_both_balance_requests() {
    let (base, balance_hits) = spawn_repocket_retry_server().await;
    let client = HttpClient::new(Duration::from_secs(2)).with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new()
        .with_base("repocket", &base)
        .with_base("repocket_firebase", &base)
        .with_base("repocket_refresh", &base);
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
    assert_eq!(out.balance, Some(12.34), "{out:?}");
    assert_eq!(balance_hits.load(Ordering::SeqCst), 4, "{out:?}");
}

#[tokio::test]
async fn repocket_login_network_error_is_transient_with_context() {
    let client = HttpClient::new(Duration::from_millis(200)).with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new()
        .with_base("repocket", "http://127.0.0.1:1")
        .with_base("repocket_firebase", "http://127.0.0.1:1")
        .with_base("repocket_refresh", "http://127.0.0.1:1");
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
    assert_eq!(out.error_kind, Some(ErrorKind::Transient), "{out:?}");
    assert!(out.error.contains("Repocket login failed"), "{out:?}");
    // A closed port is refused at once on Linux and macOS, but Windows may let the
    // connect attempt run into the client timeout instead. Both are transport errors.
    assert!(
        out.error.contains("connection failed") || out.error.contains("request timed out"),
        "{out:?}"
    );
}

#[tokio::test]
async fn repocket_login_400_is_unclassified() {
    let router = Router::new().route(
        "/v1/accounts:signInWithPassword",
        post(|| async { (StatusCode::BAD_REQUEST, "bad credentials") }),
    );
    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new()
        .with_base("repocket", &base)
        .with_base("repocket_firebase", &base)
        .with_base("repocket_refresh", &base);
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
    assert_eq!(out.error_kind, None, "{out:?}");
    assert!(out.error.contains("HTTP 400"), "{out:?}");
}

#[tokio::test]
async fn repocket_login_500_is_transient() {
    let router = Router::new().route(
        "/v1/accounts:signInWithPassword",
        post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
    );
    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new()
        .with_base("repocket", &base)
        .with_base("repocket_firebase", &base)
        .with_base("repocket_refresh", &base);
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
    assert_eq!(out.error_kind, Some(ErrorKind::Transient), "{out:?}");
}

#[tokio::test]
async fn repocket_refresh_429_is_unclassified() {
    let router = Router::new()
        .route(
            "/v1/accounts:signInWithPassword",
            post(|| async {
                axum::Json(serde_json::json!({"idToken": "rp-id", "refreshToken": "rp-ref"}))
            }),
        )
        .route(
            "/api/reports/current",
            get(|| async { StatusCode::UNAUTHORIZED }),
        )
        .route(
            "/v1/token",
            post(|| async { StatusCode::TOO_MANY_REQUESTS }),
        );
    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new()
        .with_base("repocket", &base)
        .with_base("repocket_firebase", &base)
        .with_base("repocket_refresh", &base);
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
    assert_eq!(out.error_kind, None, "{out:?}");
    assert!(out.error.contains("HTTP 429"), "{out:?}");
}

#[tokio::test]
async fn bytelixir_decodes_url_encoded_cookies_before_sending_them() {
    let router =
        Router::new().route(
            "/",
            get(|headers: HeaderMap| async move {
                let cookie = headers.get("cookie").unwrap().to_str().unwrap();
                assert!(cookie.contains("bytelixir_session=session=value"));
                assert!(cookie.contains(
                    "remember_web_59ba36addc2b2f9401580f014c7f58ea4e30989d=remember=value"
                ));
                assert!(cookie.contains("XSRF-TOKEN=xsrf=value"));
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html")],
                    r#"<span>$</span>1.00<span></span>"#,
                )
            }),
        );
    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new().with_base("bytelixir", &base);
    let cfg = BTreeMap::from([
        ("bytelixir_session_cookie".into(), "session%3Dvalue".into()),
        ("bytelixir_remember_web".into(), "remember%3Dvalue".into()),
        ("bytelixir_xsrf_token".into(), "xsrf%3Dvalue".into()),
    ]);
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
    assert_eq!(out.balance, Some(1.0));
}

#[tokio::test]
async fn repocket_refresh_failure_is_returned_as_transient() {
    let router = Router::new()
        .route(
            "/v1/accounts:signInWithPassword",
            post(|| async { Json(json!({"idToken": "rp-id", "refreshToken": "rp-ref"})) }),
        )
        .route(
            "/api/reports/current",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers.get("auth-token").unwrap(), "rp-id");
                StatusCode::UNAUTHORIZED
            }),
        )
        .route(
            "/v1/token",
            post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        );
    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new()
        .with_base("repocket", &base)
        .with_base("repocket_firebase", &base)
        .with_base("repocket_refresh", &base);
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
    assert_eq!(out.state, State::Error, "{out:?}");
    assert_eq!(out.error_kind, Some(ErrorKind::Transient), "{out:?}");
}

/// ProxyRack refuses a request that does not accept JSON by name, so its balance stayed old.
#[tokio::test]
async fn proxyrack_asks_for_json_on_every_path() {
    async fn answer(headers: HeaderMap, ok: serde_json::Value) -> axum::response::Response {
        if headers
            .get("accept")
            .is_some_and(|v| v == "application/json")
        {
            Json(ok).into_response()
        } else {
            let refused = json!({"status": "error", "error": "Invalid headers."});
            (StatusCode::BAD_REQUEST, Json(refused)).into_response()
        }
    }
    let status_hits = Arc::new(AtomicUsize::new(0));
    let hits = Arc::clone(&status_hits);
    let base = spawn_mock(
        Router::new()
            .route(
                "/api/balance",
                post(|h: HeaderMap| {
                    answer(
                        h,
                        json!({"status": "success", "data": {"balance": "$1.83"}}),
                    )
                }),
            )
            .route(
                "/api/device/status",
                post(move |h: HeaderMap| {
                    if h.get("accept").is_some_and(|v| v == "application/json") {
                        hits.fetch_add(1, Ordering::SeqCst);
                    }
                    answer(h, json!({"status": "success"}))
                }),
            )
            .route(
                "/api/device/add",
                post(|h: HeaderMap, Json(body): Json<serde_json::Value>| {
                    // A device that is there already: the client then asks for its status.
                    let known = body["device_id"] == "known";
                    answer(
                        h,
                        json!({"status": if known { "error" } else { "success" }}),
                    )
                }),
            ),
    )
    .await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new().with_base("proxyrack", &base);
    let cfg = BTreeMap::from([("proxyrack_api_key".into(), "pr-key".into())]);
    let ctx = Context {
        device_ids: BTreeSet::from(["dev-1".into()]),
        ..Context::default()
    };
    let out = collect_one("proxyrack", &cfg, ctx, None, &client, &overrides).await;
    let added = register_device("pr-key", "new", "box", &client, &overrides).await;
    let known = register_device("pr-key", "known", "box", &client, &overrides).await;
    assert_eq!(
        (out.state, out.balance),
        (State::Reading, Some(1.83)),
        "{out:?}"
    );
    assert_eq!(added, DeviceRegisterOutcome::Registered);
    assert_eq!(known, DeviceRegisterOutcome::Registered);
    assert_eq!(status_hits.load(Ordering::SeqCst), 2);
}

/// Every request says what it accepts, as 3.x did, and a provider's own value replaces the default.
#[tokio::test]
async fn the_shared_client_always_sends_accept() {
    let base = spawn_mock(Router::new().fallback(|headers: HeaderMap| async move {
        let sent: Vec<_> = headers
            .get_all("accept")
            .iter()
            .map(|v| v.to_str().unwrap().to_owned())
            .collect();
        Json(json!({"accept": sent, "agent": headers.contains_key("user-agent")}))
    }))
    .await;
    let client = HttpClient::default();
    let json_body = json!({});
    for (own, want) in [(None, "*/*"), (Some(("accept", "text/html")), "text/html")] {
        let headers: Vec<_> = own.into_iter().collect();
        let got = client.get(&base, &headers, None, false).await.unwrap();
        let sent = client
            .post_json(&base, &headers, &json_body, None)
            .await
            .unwrap();
        for resp in [got, sent] {
            assert_eq!(resp.json(), json!({"accept": [want], "agent": true}));
        }
    }
}

/// Both logins and both balance reads carry the browser headers that 3.x sent.
#[tokio::test]
async fn honeygain_sends_its_browser_headers_on_every_request() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let base = spawn_mock(Router::new().fallback(
        move |uri: axum::http::Uri, headers: HeaderMap| async move {
            let named = |name| headers.get(name).unwrap().to_str().unwrap().to_owned();
            let mut log = log.lock().unwrap();
            log.push((uri.path().to_owned(), named("user-agent"), named("referer")));
            // The first token has run out, so the client signs in once more.
            match log.len() {
                1 | 3 => Json(json!({"data": {"access_token": "t"}})).into_response(),
                2 => StatusCode::UNAUTHORIZED.into_response(),
                _ => Json(json!({"data": {"payout": {"usd_cents": 1950}}})).into_response(),
            }
        },
    ))
    .await;
    let cfg = BTreeMap::from([
        ("honeygain_email".into(), "a@b.com".into()),
        ("honeygain_password".into(), "pw".into()),
    ]);
    let out = collect_one(
        "honeygain",
        &cfg,
        Context::default(),
        None,
        &HttpClient::default(),
        &EndpointOverrides::new().with_base("honeygain", &base),
    )
    .await;
    assert_eq!(out.balance, Some(19.5), "{out:?}");
    let call = |path: &str| {
        (
            path.to_owned(),
            "Mozilla/5.0".to_owned(),
            "https://dashboard.honeygain.com/".to_owned(),
        )
    };
    let (login, balance) = ("/api/v1/users/tokens", "/api/v1/users/balances");
    assert_eq!(
        *seen.lock().unwrap(),
        [call(login), call(balance), call(login), call(balance)]
    );
}
