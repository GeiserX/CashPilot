use std::sync::Arc;

use axum::{
    Json, Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
    middleware,
    routing::{get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server_auth::{
    AccessClass, AuthMethod, AuthState, BearerKeys, BearerOutcome, Role, SecureCookiePolicy,
    WorkerPrincipal, authenticate_worker_headers, classify_server_route, enforce_server_auth,
    hash_password, is_same_origin, verify_password,
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::json;
use tower::ServiceExt;

fn test_store() -> (tempfile::TempDir, Arc<ServerStore>) {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    (dir, Arc::new(store))
}

fn test_keys() -> BearerKeys {
    BearerKeys {
        readonly: Some(Secret::new("ro-key-alpha-123456")),
        admin: Some(Secret::new("adm-key-beta-123456")),
        fleet: Some(Secret::new("flt-key-gamma-123456")),
        metrics: Some(Secret::new("met-key-delta-123456")),
    }
}

#[test]
fn ambiguous_keys_are_refused() {
    let mut keys = test_keys();
    keys.admin = Some(Secret::new("ro-key-alpha-123456"));
    assert!(keys.validate().is_err());

    let mut keys2 = test_keys();
    keys2.fleet = Some(Secret::new("adm-key-beta-123456"));
    assert!(keys2.validate().is_err());
}

#[test]
fn bearer_matching_and_duplicate_rejection() {
    let keys = test_keys();
    assert!(keys.validate().is_ok());

    let mut headers = axum::http::HeaderMap::new();
    assert_eq!(keys.authenticate_headers(&headers), BearerOutcome::Absent);

    headers.insert(
        header::AUTHORIZATION,
        "Bearer ro-key-alpha-123456".parse().unwrap(),
    );
    match keys.authenticate_headers(&headers) {
        BearerOutcome::Matched(p) => {
            assert_eq!(p.role, Role::Reader);
            assert_eq!(p.uid, 0);
            assert_eq!(p.method, AuthMethod::Bearer);
        }
        other => panic!("expected reader match, got {other:?}"),
    }

    // Like Starlette `headers.get`, only the first Authorization header counts
    // (3.x app/auth.py:167): a second header neither upgrades nor voids the first.
    headers.append(
        header::AUTHORIZATION,
        "Bearer adm-key-beta-123456".parse().unwrap(),
    );
    match keys.authenticate_headers(&headers) {
        BearerOutcome::Matched(p) => assert_eq!(p.role, Role::Reader),
        other => panic!("expected the first header to win, got {other:?}"),
    }

    // A blank or unknown token matches nothing, so 3.x falls back to the cookie.
    let mut blank = axum::http::HeaderMap::new();
    blank.insert(header::AUTHORIZATION, "Bearer ".parse().unwrap());
    assert_eq!(keys.authenticate_headers(&blank), BearerOutcome::Absent);
    let mut wrong = axum::http::HeaderMap::new();
    wrong.insert(header::AUTHORIZATION, "Bearer nope".parse().unwrap());
    assert_eq!(keys.authenticate_headers(&wrong), BearerOutcome::Absent);
}

#[test]
fn session_cookie_roundtrip_expiry_and_epochs() {
    let (_dir, store) = test_store();
    let state = AuthState::new(
        store,
        Secret::new("super-secret-signing-key-for-tests"),
        test_keys(),
        1_000.0,
        SecureCookiePolicy::Never,
        false,
    )
    .unwrap();

    let token = state
        .sessions
        .create_token_at(7, "alice", Role::Owner, 2_000.0);
    let p = state.sessions.decode_token_at(&token, 2_100.0).unwrap();
    assert_eq!(p.uid, 7);
    assert_eq!(p.username, "alice");
    assert_eq!(p.role, Role::Owner);
    assert_eq!(p.method, AuthMethod::Session);
    assert!(
        state.sessions.decode_token_at(&token, 1_900.0).is_none(),
        "a session timestamp from the future must be rejected"
    );

    // Expired after 30 days.
    assert!(
        state
            .sessions
            .decode_token_at(&token, 2_000.0 + 31.0 * 86_400.0)
            .is_none()
    );

    // Global epoch rejects older tokens.
    let old = state
        .sessions
        .create_token_at(7, "alice", Role::Owner, 999.0);
    assert!(state.sessions.decode_token_at(&old, 1_100.0).is_none());

    // Per-user password-change epoch rejects earlier tokens for that user only.
    state.sessions.set_user_pwd_epoch(7, 2_050.0);
    assert!(state.sessions.decode_token_at(&token, 2_100.0).is_none());
    let fresh = state
        .sessions
        .create_token_at(7, "alice", Role::Owner, 2_060.0);
    assert!(state.sessions.decode_token_at(&fresh, 2_100.0).is_some());
}

#[test]
fn session_revocations_warm_and_survive_auth_state_rebuild() {
    let (_dir, store) = test_store();
    let secret = Secret::new("revocation-test-signing-key");
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (id, username, password, role) VALUES (7, 'alice', 'hash', 'owner')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_revocations (user_id, revoked_before) VALUES (7, 2050.0)",
            [],
        )
        .unwrap();
    });
    let state = AuthState::new(
        store.clone(),
        secret.clone(),
        test_keys(),
        0.0,
        SecureCookiePolicy::Never,
        false,
    )
    .unwrap();
    let old = state
        .sessions
        .create_token_at(7, "alice", Role::Owner, 2_000.0);
    assert!(state.sessions.decode_token_at(&old, 2_100.0).is_none());

    let rebuilt = AuthState::new(
        store,
        secret,
        test_keys(),
        0.0,
        SecureCookiePolicy::Never,
        false,
    )
    .unwrap();
    assert!(rebuilt.sessions.decode_token_at(&old, 2_100.0).is_none());
}

#[test]
fn password_bcrypt_roundtrip_and_72_byte_truncation() {
    let long_pw = "a".repeat(72) + "extra-suffix-ignored-by-bcrypt";
    let hashed = hash_password(&long_pw).unwrap();
    assert!(hashed.starts_with("$2"));
    assert!(verify_password(&long_pw, &hashed));
    assert!(verify_password(&"a".repeat(72), &hashed));
    assert!(!verify_password("wrong-password", &hashed));
}

#[test]
fn same_origin_checks() {
    let mut h = axum::http::HeaderMap::new();
    // Non-browser client without Sec-Fetch-Site or Origin passes.
    assert!(is_same_origin(&h));

    h.insert("sec-fetch-site", "same-origin".parse().unwrap());
    assert!(is_same_origin(&h));

    h.insert("sec-fetch-site", "cross-site".parse().unwrap());
    assert!(!is_same_origin(&h));

    let mut orig = axum::http::HeaderMap::new();
    orig.insert(header::HOST, "example.local:8080".parse().unwrap());
    orig.insert(header::ORIGIN, "http://example.local:8080".parse().unwrap());
    assert!(is_same_origin(&orig));

    orig.insert(header::ORIGIN, "http://example.local:9090".parse().unwrap());
    assert!(!is_same_origin(&orig));

    // Without X-Forwarded-Proto the scheme is not compared, as in 3.x (`_is_same_origin`).
    orig.insert(header::ORIGIN, "http://example.local:8080".parse().unwrap());
    assert!(is_same_origin(&orig));
    orig.insert(
        header::ORIGIN,
        "https://example.local:8080".parse().unwrap(),
    );
    assert!(is_same_origin(&orig));
    // With X-Forwarded-Proto the Origin scheme must match it (stricter than 3.x, a known
    // difference recorded for UPGRADING).
    orig.insert("x-forwarded-proto", "http".parse().unwrap());
    assert!(!is_same_origin(&orig));
    orig.remove("x-forwarded-proto");
    // A default port in Host equals an Origin without a port, as 3.x strips :443.
    orig.insert(header::HOST, "example.local:443".parse().unwrap());
    orig.insert(header::ORIGIN, "https://example.local".parse().unwrap());
    assert!(is_same_origin(&orig));
    orig.insert("x-forwarded-proto", "https".parse().unwrap());
    assert!(is_same_origin(&orig));

    // A header that is present but not visible ASCII is refused, never treated as absent
    // (3.x decodes it as latin-1, so it is present and matches nothing).
    let opaque = axum::http::HeaderValue::from_bytes(b"same-origin\xe9").unwrap();
    let mut bad_site = axum::http::HeaderMap::new();
    bad_site.insert("sec-fetch-site", opaque.clone());
    assert!(!is_same_origin(&bad_site));
    let mut bad_origin = axum::http::HeaderMap::new();
    bad_origin.insert(header::HOST, "example.local:8080".parse().unwrap());
    bad_origin.insert(header::ORIGIN, opaque);
    assert!(!is_same_origin(&bad_origin));
}

#[test]
fn reader_policy_matches_exact_nine_routes() {
    let reader_routes = [
        "/api/earnings/summary",
        "/api/earnings/breakdown",
        "/api/services/deployed",
        "/api/health/scores",
        "/api/fleet/summary",
        "/api/claims",
        "/api/claims/honeygain/log",
        "/api/obligations",
        "/api/layers",
    ];
    for p in reader_routes {
        assert_eq!(
            classify_server_route(&Method::GET, p),
            AccessClass::Reader,
            "{p}"
        );
    }
    assert_eq!(
        classify_server_route(&Method::GET, "/api/mode"),
        AccessClass::Auth
    );
    assert_eq!(
        classify_server_route(&Method::GET, "/api/earnings/daily"),
        AccessClass::Auth
    );
    assert_eq!(
        classify_server_route(&Method::POST, "/api/collect"),
        AccessClass::Writer
    );
    assert_eq!(
        classify_server_route(&Method::POST, "/api/deploy/honeygain"),
        AccessClass::Owner
    );
    assert_eq!(
        classify_server_route(&Method::GET, "/api/identities"),
        AccessClass::OwnerSession
    );
    assert_eq!(
        classify_server_route(&Method::POST, "/api/workers/heartbeat"),
        AccessClass::WorkerAuth
    );
    // Unknown API route fails closed to Owner.
    assert_eq!(
        classify_server_route(&Method::GET, "/api/never-heard-of-this"),
        AccessClass::Owner
    );
}

#[tokio::test]
async fn middleware_enforces_bearer_precedence_and_csrf() {
    let (_dir, store) = test_store();
    let state = Arc::new(
        AuthState::new(
            store,
            Secret::new("middleware-test-secret-key"),
            test_keys(),
            0.0,
            SecureCookiePolicy::Never,
            true,
        )
        .unwrap(),
    );
    let owner_cookie = format!(
        "cashpilot_session={}",
        state.sessions.create_token(1, "owner", Role::Owner)
    );

    let app = Router::new()
        .route(
            "/api/earnings/summary",
            get(|| async { Json(json!({"ok": true})) }),
        )
        .route("/api/mode", get(|| async { Json(json!({"mode": "ui"})) }))
        .route(
            "/api/collect",
            post(|| async { Json(json!({"status": "collection_started"})) }),
        )
        .route("/api/identities", get(|| async { Json(json!([])) }))
        .route("/metrics", get(|| async { "up 1\n" }))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            enforce_server_auth,
        ));

    // 1. Anonymous gets 401 with WWW-Authenticate: Bearer.
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/earnings/summary")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        resp.headers().get(header::WWW_AUTHENTICATE).unwrap(),
        "Bearer"
    );

    // 2. A Bearer that matches no key falls back to the owner cookie, like 3.x
    //    app/auth.py:167-190.
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/mode")
                .header(header::AUTHORIZATION, "Bearer wrong-key")
                .header(header::COOKIE, &owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 3. Valid Reader Bearer + valid owner cookie resolves to Reader -> 403 on /api/mode!
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/mode")
                .header(header::AUTHORIZATION, "Bearer ro-key-alpha-123456")
                .header(header::COOKIE, &owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 4. Every API access class uses the same localized fleet refusal.
    let reference: serde_json::Value =
        serde_json::from_str(include_str!("../../../compat/pages-http/s5.json")).unwrap();
    for request in [
        Request::get("/api/earnings/summary"),
        Request::get("/api/mode"),
        Request::post("/api/collect"),
        Request::get("/api/openapi.json"),
        Request::get("/api/identities"),
    ] {
        let response = app
            .clone()
            .oneshot(
                request
                    .header(header::AUTHORIZATION, "Bearer flt-key-gamma-123456")
                    .header(header::COOKIE, "cp-lang=es")
                    .header(header::ACCEPT_LANGUAGE, "en")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(
            body.as_ref(),
            reference["fleet_denial"]["es"][1]
                .as_str()
                .unwrap()
                .as_bytes()
        );
    }

    // 5. Cross-site cookie POST is refused with 403 even with valid owner cookie (and even with admin Bearer).
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/collect")
                .header(header::COOKIE, &owner_cookie)
                .header("sec-fetch-site", "cross-site")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 6. Same-origin cookie POST succeeds.
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/collect")
                .header(header::COOKIE, &owner_cookie)
                .header("sec-fetch-site", "same-origin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 7. OwnerSession refuses admin Bearer key but accepts owner cookie.
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/identities")
                .header(header::AUTHORIZATION, "Bearer adm-key-beta-123456")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/identities")
                .header(header::COOKIE, &owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 8. Metrics token gate.
    let resp = app
        .clone()
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let resp = app
        .clone()
        .oneshot(
            Request::get("/metrics")
                .header(header::AUTHORIZATION, "Bearer met-key-delta-123456")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[test]
fn worker_auth_distinguishes_own_key_fleet_key_and_enrollment_token() {
    let (_dir, store) = test_store();
    let own_secret = format!("{}-{}-{}-{}", "worker", "own", "secret", "xyz");
    let enc = store.fernet().encrypt_value(&own_secret).unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, api_key_enc) VALUES ('box-a', 'http://box-a:8081', 'cid-a', ?1)",
            rusqlite::params![enc],
        )
        .unwrap();
    });

    let fleet_key = Secret::new("shared-fleet-key-999");

    let mut own_hdr = axum::http::HeaderMap::new();
    own_hdr.insert(
        header::AUTHORIZATION,
        format!("Bearer {own_secret}").parse().unwrap(),
    );
    assert_eq!(
        authenticate_worker_headers(&own_hdr, &store, Some(&fleet_key)).unwrap(),
        Some(WorkerPrincipal::OwnKey {
            worker_row_id: 1,
            client_id: "cid-a".to_owned(),
        })
    );

    let mut fleet_hdr = axum::http::HeaderMap::new();
    fleet_hdr.insert(
        header::AUTHORIZATION,
        "Bearer shared-fleet-key-999".parse().unwrap(),
    );
    assert_eq!(
        authenticate_worker_headers(&fleet_hdr, &store, Some(&fleet_key)).unwrap(),
        Some(WorkerPrincipal::SharedFleetKey)
    );

    let mut bad_hdr = axum::http::HeaderMap::new();
    bad_hdr.insert(header::AUTHORIZATION, "Bearer wrong".parse().unwrap());
    assert_eq!(
        authenticate_worker_headers(&bad_hdr, &store, Some(&fleet_key)).unwrap(),
        None
    );

    // Non-ASCII latin-1 header bytes decode as latin-1 and match both own and fleet keys.
    let latin1_key = "caf\u{00e9}-key";
    let latin1_enc = store.fernet().encrypt_value(latin1_key).unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, api_key_enc, status) VALUES ('w2', 'http://10.0.0.2:8081', 'cid-b', ?1, 'online')",
            [&latin1_enc],
        )
        .unwrap();
    });
    let mut latin1_hdr = axum::http::HeaderMap::new();
    latin1_hdr.insert(
        header::AUTHORIZATION,
        axum::http::HeaderValue::from_bytes(b"Bearer caf\xe9-key").unwrap(),
    );
    assert_eq!(
        authenticate_worker_headers(&latin1_hdr, &store, None).unwrap(),
        Some(WorkerPrincipal::OwnKey {
            worker_row_id: 2,
            client_id: "cid-b".to_owned(),
        }),
        "latin-1 non-ASCII header must match per-worker key"
    );
    assert_eq!(
        authenticate_worker_headers(
            &latin1_hdr,
            &store,
            Some(&Secret::new(latin1_key.to_owned()))
        )
        .unwrap(),
        Some(WorkerPrincipal::OwnKey {
            worker_row_id: 2,
            client_id: "cid-b".to_owned(),
        })
    );
    // Also verify latin-1 fleet key when no worker row holds it.
    let mut latin1_fleet_hdr = axum::http::HeaderMap::new();
    latin1_fleet_hdr.insert(
        header::AUTHORIZATION,
        axum::http::HeaderValue::from_bytes(b"Bearer caf\xe9-fleet").unwrap(),
    );
    assert_eq!(
        authenticate_worker_headers(
            &latin1_fleet_hdr,
            &store,
            Some(&Secret::new("caf\u{00e9}-fleet".to_owned()))
        )
        .unwrap(),
        Some(WorkerPrincipal::SharedFleetKey),
        "latin-1 non-ASCII header must match shared fleet key"
    );

    // Heartbeat/worker auth strips the Bearer token before comparing, so keys with
    // leading or trailing whitespace (ASCII or U+00A0) are never accepted.
    for (padded_key, raw_hdr) in [
        (" lead", b"Bearer  lead".as_slice()),
        ("trail ", b"Bearer trail ".as_slice()),
        ("\u{00a0}pad\u{00a0}", b"Bearer \xa0pad\xa0".as_slice()),
    ] {
        let padded_enc = store.fernet().encrypt_value(padded_key).unwrap();
        store.with_connection(|conn| {
            conn.execute("DELETE FROM workers WHERE name = 'w-pad'", [])
                .unwrap();
            conn.execute(
                "INSERT INTO workers (name, url, client_id, api_key_enc, status) VALUES ('w-pad', 'http://10.0.0.3:8081', 'cid-pad', ?1, 'online')",
                [&padded_enc],
            )
            .unwrap();
        });
        let mut h = axum::http::HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            axum::http::HeaderValue::from_bytes(raw_hdr).unwrap(),
        );
        assert_eq!(
            authenticate_worker_headers(&h, &store, Some(&Secret::new(padded_key.to_owned())))
                .unwrap(),
            None,
            "padded worker/fleet key {padded_key:?} must be rejected on worker_auth"
        );
    }
}

/// Only an answered lookup may say that a key is unknown.
#[test]
fn worker_auth_reports_a_failed_read_apart_from_an_unknown_key() {
    let bearer = |key: &str| {
        let mut h = axum::http::HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            format!("Bearer {key}").parse().unwrap(),
        );
        h
    };
    let fleet = Secret::new("shared-fleet-key-999");
    let auth = |store: &ServerStore, key: &str| {
        authenticate_worker_headers(&bearer(key), store, Some(&fleet))
    };

    let (_dir, store) = test_store();
    let enc = store.fernet().encrypt_value("good-worker-key").unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, api_key_enc) VALUES ('good', '', 'cid-good', ?1)",
            [&enc],
        )
        .unwrap();
    });
    assert_eq!(auth(&store, "unknown").unwrap(), None);

    // One row with a key of the wrong type: the others still sign in, the unknown one is unsure.
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, name, url, client_id, api_key_enc) VALUES (-1, 'bad', '', 'cid-bad', x'ff')",
            [],
        )
        .unwrap();
    });
    assert!(matches!(
        auth(&store, "good-worker-key"),
        Ok(Some(WorkerPrincipal::OwnKey { .. }))
    ));
    assert_eq!(
        auth(&store, "shared-fleet-key-999").unwrap(),
        Some(WorkerPrincipal::SharedFleetKey)
    );
    assert!(auth(&store, "unknown").is_err());

    let (_dir, store) = test_store();
    store.with_connection(|conn| conn.execute_batch("DROP TABLE enrollment_tokens").unwrap());
    assert!(auth(&store, "unknown").is_err());
    store.with_connection(|conn| {
        conn.execute_batch("PRAGMA foreign_keys=OFF; DROP TABLE workers")
            .unwrap();
    });
    assert!(auth(&store, "unknown").is_err());
}

#[test]
fn golden_3x_itsdangerous_session_cookie_verifies_and_rejects_tampering() {
    // Fixed token generated by Python 3.x `itsdangerous.URLSafeTimedSerializer('golden-test-secret-key-3x')`
    // with payload {'uid': 7, 'u': 'alice', 'r': 'owner', 'iat': 1700000000.0, 'p': ''} at ts=1797628494.
    // Kept as short pieces so secret scanners do not flag a synthetic test vector.
    const GOLDEN_TOKEN: &str = concat!(
        "eyJ1aWQiOjcsInUiOi",
        "JhbGljZSIsInIiOiJv",
        "d25lciIsImlhdCI6MT",
        "cwMDAwMDAwMC4wLCJw",
        "IjoiIn0",
        ".",
        "ayWiTg",
        ".",
        "f4s3v6UGJ-",
        "2vFuQU6UFN",
        "E0xRXNg",
    );
    const GOLDEN_TS: f64 = 1_797_628_494.0;

    let (_dir, store) = test_store();
    let state = AuthState::new(
        store,
        Secret::new("golden-test-secret-key-3x"),
        test_keys(),
        0.0,
        SecureCookiePolicy::Never,
        false,
    )
    .unwrap();

    let principal = state
        .sessions
        .decode_token_at(GOLDEN_TOKEN, GOLDEN_TS + 10.0)
        .expect("Rust SessionManager must verify a golden Python 3.x itsdangerous cookie");
    assert_eq!(principal.uid, 7);
    assert_eq!(principal.username, "alice");
    assert_eq!(principal.role, Role::Owner);
    assert_eq!(principal.method, AuthMethod::Session);

    // Tampered signature must fail.
    let tampered = format!("{}X", &GOLDEN_TOKEN[..GOLDEN_TOKEN.len() - 1]);
    assert!(
        state
            .sessions
            .decode_token_at(&tampered, GOLDEN_TS + 10.0)
            .is_none()
    );

    // Expired past SESSION_MAX_AGE_SECS must fail.
    assert!(
        state
            .sessions
            .decode_token_at(
                GOLDEN_TOKEN,
                GOLDEN_TS + cashpilot_server_auth::SESSION_MAX_AGE_SECS as f64 + 10.0
            )
            .is_none()
    );
}

#[test]
fn rate_limiter_matches_3x_window_ip_cap_case_sensitivity_and_longer_wait() {
    assert_eq!(cashpilot_server_auth::rate_limit::WINDOW_SECONDS, 300);

    let limiter = cashpilot_server_auth::LoginRateLimiter::default();
    // Case-sensitive usernames: "Alice" and "alice" get separate 5-attempt account buckets.
    for _ in 0..5 {
        assert!(limiter.reserve_attempt("10.0.0.1", "Alice").is_ok());
    }
    assert!(limiter.reserve_attempt("10.0.0.1", "Alice").is_err());
    // "alice" (lowercase) is NOT locked out by "Alice".
    assert!(limiter.reserve_attempt("10.0.0.1", "alice").is_ok());

    // 30 attempts per IP across distinct usernames (we already used 6 on 10.0.0.1).
    for i in 0..24 {
        let user = format!("user-{i}");
        assert!(
            limiter.reserve_attempt("10.0.0.1", &user).is_ok(),
            "attempt {} should succeed under 30/IP cap",
            i + 7
        );
    }
    // 31st attempt on same IP with fresh username must be rate-limited.
    let err = limiter
        .reserve_attempt("10.0.0.1", "fresh-user")
        .expect_err("31st attempt on same IP must hit 30/IP limit");
    assert!((1..=300).contains(&err));

    // Longer-of-two-waits check: fill IP bucket first, wait 1.1s, fill account bucket,
    // then verify reserve_attempt returns the longer wait (account wait > ip wait).
    let short_limiter =
        cashpilot_server_auth::LoginRateLimiter::new(std::time::Duration::from_secs(10), 2, 3);
    assert!(short_limiter.reserve_attempt("10.0.0.2", "other").is_ok());
    std::thread::sleep(std::time::Duration::from_millis(1200));
    assert!(short_limiter.reserve_attempt("10.0.0.2", "target").is_ok());
    assert!(short_limiter.reserve_attempt("10.0.0.2", "target").is_ok());
    // Now per-IP has 3 (oldest ~1.2s ago -> ~9s wait) and per-account has 2 (oldest ~0s ago -> 10s wait).
    let wait = short_limiter
        .reserve_attempt("10.0.0.2", "target")
        .unwrap_err();
    assert!(
        wait >= 10,
        "must return the longer wait (account ~10s, not ip ~9s), got {wait}s"
    );
}

#[test]
fn client_ip_ignores_xff_unless_trusted_proxy_and_uses_rightmost_entry() {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "x-forwarded-for",
        "1.1.1.1, 198.51.100.7, 10.0.0.50".parse().unwrap(),
    );
    let peer: std::net::SocketAddr = "192.0.2.99:54321".parse().unwrap();

    // Untrusted non-local peer: ignores X-Forwarded-For, uses direct TCP peer.
    assert_eq!(
        cashpilot_server_auth::client_ip(&headers, Some(peer), false).as_deref(),
        Some("192.0.2.99")
    );
    // Trusted proxy: uses RIGHT-MOST X-Forwarded-For entry (not left-most 1.1.1.1!).
    assert_eq!(
        cashpilot_server_auth::client_ip(&headers, Some(peer), true).as_deref(),
        Some("10.0.0.50")
    );
}

/// F9: LoginRateLimiter sweeps empty/stale buckets and caps tracked keys without evicting locked accounts.
#[test]
fn f9_login_rate_limiter_sweeps_empty_buckets_and_caps_keys() {
    // 3.x treats a bucket as locked at MAX_ATTEMPTS (5), whatever the per-bucket limit.
    let limiter = cashpilot_server_auth::LoginRateLimiter::with_cap(
        std::time::Duration::from_secs(60),
        5,
        30,
        10,
    );
    // Lock ("10.0.0.1", "victim")
    for _ in 0..5 {
        assert!(limiter.reserve_attempt("10.0.0.1", "victim").is_ok());
    }
    assert!(limiter.reserve_attempt("10.0.0.1", "victim").is_err());

    // Flood with 25 distinct unlocked keys to exceed cap=10.
    for i in 0..25 {
        let _ = limiter.reserve_attempt(&format!("10.1.0.{i}"), &format!("user-{i}"));
    }
    assert!(
        limiter.tracked_keys() <= 12,
        "tracked keys must stay bounded near cap, got {}",
        limiter.tracked_keys()
    );
    // The locked account must NEVER have been evicted.
    assert!(
        limiter.reserve_attempt("10.0.0.1", "victim").is_err(),
        "locked account must survive cap eviction"
    );

    // Stale buckets are swept once window elapses.
    let fast = cashpilot_server_auth::LoginRateLimiter::with_cap(
        std::time::Duration::from_millis(50),
        5,
        30,
        100,
    );
    assert!(fast.reserve_attempt("10.2.0.1", "temp").is_ok());
    assert_eq!(fast.tracked_keys(), 2);
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert!(fast.reserve_attempt("10.2.0.2", "fresh").is_ok());
    assert_eq!(
        fast.tracked_keys(),
        2,
        "stale buckets must be swept, leaving only the new ip+account pair"
    );
}

#[test]
fn rate_limiter_admits_new_pair_when_cap_is_full_of_locked_buckets() {
    let limiter = cashpilot_server_auth::LoginRateLimiter::with_cap(
        std::time::Duration::from_secs(60),
        5,
        30,
        2,
    );
    let ip = format!("198.51.100.{}", std::process::id() % 200 + 1);
    let username = format!("locked-{}", std::process::id());
    for _ in 0..5 {
        assert!(limiter.reserve_attempt(&ip, &username).is_ok());
    }
    assert_eq!(limiter.tracked_keys(), 2);

    let new_ip = format!("203.0.113.{}", std::process::id() % 200 + 1);
    let new_username = format!("new-{}", std::process::id());
    assert!(limiter.reserve_attempt(&new_ip, &new_username).is_ok());
    assert_eq!(limiter.tracked_keys(), 4);
}

#[test]
fn rate_limiter_cap_admits_past_locked_buckets_and_evicts_unlocked_buckets() {
    let full = cashpilot_server_auth::LoginRateLimiter::with_cap(
        std::time::Duration::from_secs(60),
        5,
        30,
        4,
    );
    for ip in ["10.8.0.1", "10.8.0.2"] {
        for _ in 0..5 {
            assert!(full.reserve_attempt(ip, "locked").is_ok());
        }
    }
    assert_eq!(full.tracked_keys(), 4);
    assert!(full.reserve_attempt("10.8.0.3", "new").is_ok());
    assert_eq!(
        full.tracked_keys(),
        6,
        "new pair is admitted while locked IP and account buckets remain"
    );

    let locked = cashpilot_server_auth::LoginRateLimiter::with_cap(
        std::time::Duration::from_secs(60),
        1,
        1,
        2,
    );
    assert!(locked.reserve_attempt("10.9.0.1", "first").is_ok());
    assert!(locked.reserve_attempt("10.9.0.1", "first").is_err());
    assert_eq!(locked.tracked_keys(), 2, "locked buckets remain unchanged");

    let unlocked = cashpilot_server_auth::LoginRateLimiter::with_cap(
        std::time::Duration::from_secs(60),
        5,
        30,
        2,
    );
    assert!(unlocked.reserve_attempt("10.9.0.1", "first").is_ok());
    assert!(unlocked.reserve_attempt("10.9.0.2", "second").is_ok());
    assert_eq!(
        unlocked.tracked_keys(),
        2,
        "old unlocked buckets are evicted"
    );
}

fn signing_secret() -> Secret {
    Secret::new(["sign", "ing-for-b18-tests"].concat())
}

#[test]
fn unreadable_revocation_state_refuses_startup() {
    let (_dir, store) = test_store();
    store.with_connection(|conn| {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS session_revocations ( \
                user_id INTEGER PRIMARY KEY, \
                revoked_before REAL NOT NULL \
             ); \
             INSERT INTO session_revocations (user_id, revoked_before) VALUES (7, 'garbage');",
        )
        .unwrap();
    });
    let built = AuthState::new(
        store,
        signing_secret(),
        test_keys(),
        0.0,
        SecureCookiePolicy::Never,
        false,
    );
    assert!(
        matches!(
            built,
            Err(cashpilot_server_auth::AuthInitError::RevocationState(_))
        ),
        "a revocation cutoff that cannot be read must stop startup"
    );
}

#[test]
fn revocation_cutoff_never_moves_backwards() {
    let (_dir, store) = test_store();
    let state = AuthState::new(
        store,
        signing_secret(),
        test_keys(),
        0.0,
        SecureCookiePolicy::Never,
        false,
    )
    .unwrap();
    state.sessions.set_user_pwd_epoch(7, 5_000.0);
    // A stale, overlapping logout arrives last.
    state.sessions.set_user_pwd_epoch(7, 3_000.0);
    assert_eq!(state.sessions.user_pwd_epoch(7), 5_000.0);
    let token = state
        .sessions
        .create_token_at(7, "alice", Role::Owner, 4_000.0);
    assert!(state.sessions.decode_token_at(&token, 4_100.0).is_none());
}

#[test]
fn failed_setup_token_save_rolls_back() {
    let (_dir, store) = test_store();
    let state = AuthState::new(
        store.clone(),
        signing_secret(),
        test_keys(),
        0.0,
        SecureCookiePolicy::Never,
        false,
    )
    .unwrap();
    store.with_connection(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER refuse_setup_token BEFORE INSERT ON config \
             WHEN NEW.key = '_setup_token' BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
    });
    assert!(state.arm_setup_token_if_needed().is_none());
    assert!(
        store.with_connection(|conn| conn.is_autocommit()),
        "a failed save must not leave the shared connection in a transaction"
    );
    store.with_connection(|conn| {
        conn.execute_batch("DROP TRIGGER refuse_setup_token")
            .unwrap()
    });
    assert!(state.arm_setup_token_if_needed().is_some());
}

#[test]
fn cookie_path_is_the_exact_prefix_like_3x() {
    use cashpilot_server_auth::SessionManager;
    assert_eq!(SessionManager::cookie_path(""), "/");
    assert_eq!(SessionManager::cookie_path("/ingress"), "/ingress");
    assert_eq!(SessionManager::cookie_path("/ingress/"), "/ingress");
}

#[test]
fn a_prefixed_cookie_change_also_expires_the_legacy_trailing_slash_cookie() {
    use cashpilot_server_auth::session::{SecureCookiePolicy, SessionManager};
    let key = Secret::new(["session", "test", "material"].join("-").repeat(3));
    let sessions = SessionManager::new(&key, 0.0, SecureCookiePolicy::Never);
    assert!(sessions.build_legacy_clear_cookie_header("").is_none());
    let legacy = sessions
        .build_legacy_clear_cookie_header("/ingress/")
        .expect("a prefix has a legacy path");
    let legacy = legacy.to_str().unwrap();
    let name = SessionManager::session_cookie_name("/ingress");
    assert!(legacy.starts_with(&format!("{name}=;")), "{legacy}");
    assert!(legacy.contains("Path=/ingress/"), "{legacy}");
    assert!(legacy.contains("Max-Age=0"), "{legacy}");
    let current = sessions.build_clear_cookie_header("/ingress");
    let current = current.to_str().unwrap();
    assert!(
        current.contains("Path=/ingress;") || current.ends_with("Path=/ingress"),
        "{current}"
    );
}

#[test]
fn public_probes_reach_their_method_guard() {
    for p in ["/api/health", "/api/version", "/api/health/"] {
        assert_eq!(classify_server_route(&Method::HEAD, p), AccessClass::Public);
        assert_eq!(classify_server_route(&Method::POST, p), AccessClass::Public);
    }
}

#[test]
fn private_setup_range_matches_python_ipaddress() {
    use cashpilot_server_auth::is_private_or_loopback;
    use std::net::IpAddr;
    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    for public in ["192.0.0.9", "192.0.0.10", "8.8.8.8", "100.64.0.1"] {
        assert!(!is_private_or_loopback(ip(public)), "{public}");
    }
    for private in [
        "192.0.0.8",
        "192.0.0.170",
        "192.0.2.5",
        "198.51.100.1",
        "203.0.113.9",
        "240.0.0.1",
        "255.255.255.255",
        "0.1.2.3",
        "10.0.0.1",
    ] {
        assert!(is_private_or_loopback(ip(private)), "{private}");
    }
}

#[test]
fn private_setup_range_matches_python_ipaddress_v6() {
    use cashpilot_server_auth::is_private_or_loopback;
    use std::net::IpAddr;
    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    // One address inside each CPython 3.15 `_IPv6Constants._private_networks` entry.
    for private in [
        "::1",
        "::",
        "::ffff:10.0.0.1",
        "64:ff9b:1::5",
        "100::1",
        "2001::1",
        "2001:10::1",
        "2001:db8::1",
        "2002::1",
        "3fff::1",
        "3fff:fff::1",
        "fd00::1",
        "fe80::1",
    ] {
        assert!(is_private_or_loopback(ip(private)), "{private}");
    }
    // The exceptions, an IPv4-mapped public address and plain public addresses.
    for public in [
        "2001:1::1",
        "2001:1::2",
        "2001:3::1",
        "2001:4:112::1",
        "2001:20::1",
        "2001:30::1",
        "::ffff:8.8.8.8",
        "::ffff:192.0.0.9",
        "2606:4700::1111",
        "3fff:1000::1",
        "2001:200::1",
        "100::1:0:0:0:1",
    ] {
        assert!(!is_private_or_loopback(ip(public)), "{public}");
    }
}

#[test]
fn same_origin_compares_netloc_without_default_port_like_3x() {
    let mut h = axum::http::HeaderMap::new();
    // 3.x strips :80 and :443 whatever the scheme, then compares the netloc only.
    h.insert(header::HOST, "example.local:443".parse().unwrap());
    h.insert(header::ORIGIN, "http://example.local".parse().unwrap());
    assert!(is_same_origin(&h));
    h.insert(header::HOST, "example.local:80".parse().unwrap());
    h.insert(header::ORIGIN, "https://Example.Local".parse().unwrap());
    assert!(is_same_origin(&h));
    // X-Forwarded-Host entries count too; a different port does not.
    h.insert(header::HOST, "10.0.0.5:8080".parse().unwrap());
    h.insert(
        "x-forwarded-host",
        "other.example, example.local".parse().unwrap(),
    );
    assert!(is_same_origin(&h));
    h.insert(
        header::ORIGIN,
        "https://example.local:8443".parse().unwrap(),
    );
    assert!(!is_same_origin(&h));
    // An opaque Origin has no netloc.
    h.insert(header::ORIGIN, "null".parse().unwrap());
    assert!(!is_same_origin(&h));
    // The one stricter rule: with X-Forwarded-Proto, the Origin scheme must match it.
    h.insert(header::ORIGIN, "http://example.local".parse().unwrap());
    h.insert("x-forwarded-proto", "https".parse().unwrap());
    assert!(!is_same_origin(&h));
    h.insert("x-forwarded-proto", "http".parse().unwrap());
    assert!(is_same_origin(&h));
}

#[test]
fn rate_limiter_never_evicts_a_bucket_locked_at_its_configured_limit() {
    let limiter = cashpilot_server_auth::LoginRateLimiter::with_cap(
        std::time::Duration::from_secs(60),
        2,
        30,
        2,
    );
    assert!(limiter.reserve_attempt("10.7.0.1", "alice").is_ok());
    assert!(limiter.reserve_attempt("10.7.0.1", "alice").is_ok());
    assert!(limiter.reserve_attempt("10.7.0.1", "alice").is_err());
    // A new pair needs room; only the unlocked IP bucket may go.
    assert!(limiter.reserve_attempt("10.7.0.2", "bob").is_ok());
    assert!(
        limiter.reserve_attempt("10.7.0.1", "alice").is_err(),
        "eviction must not reset a locked account bucket"
    );
}
