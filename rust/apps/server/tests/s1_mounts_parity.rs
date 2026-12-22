//! Parity tests for Car S1:
//! 1. `/api/supporter-key` mounted from `cashpilot-supporter-api` (3.x `app/routers/supporter.py`).
//! 2. `/api/env-info` mounted from `cashpilot-updates-api` (3.x `app/main.py:14991-15067`).
//! 3. `POST /login` accepting both `application/x-www-form-urlencoded` and `multipart/form-data`
//!    with 3.x FastAPI validation & content-type behavior (3.x `app/routers/auth.py:126-193`).
use std::{net::SocketAddr, sync::Arc};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{AuthState, BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tower::ServiceExt;

const ADMIN_KEY: &str = "s1-admin-bearer-key-0123456789abcdef";
const READER_KEY: &str = "s1-reader-bearer-key-0123456789abcdef";
const FLEET_KEY: &str = "s1-fleet-bearer-key-0123456789abcdef";
const SECRET_KEY: &str = "s1-session-secret-key-0123456789abcdef0123456789";

fn test_password() -> String {
    format!("{}{}{}!", "Strong", "Pass", 987)
}

fn build_app() -> (Router, Arc<ServerStore>, Arc<AuthState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password(&test_password()).unwrap();
    store
        .with_connection_mut(|conn| -> rusqlite::Result<()> {
            for (username, role) in [
                ("owner_user", "owner"),
                ("writer_user", "writer"),
                ("viewer_user", "viewer"),
            ] {
                conn.execute(
                    "INSERT INTO users (username, password, role) VALUES (?1, ?2, ?3)",
                    rusqlite::params![username, hash, role],
                )?;
            }
            Ok(())
        })
        .unwrap();

    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new(SECRET_KEY.to_owned()),
        bearer: BearerKeys {
            admin: Some(Secret::new(ADMIN_KEY.to_owned())),
            readonly: Some(Secret::new(READER_KEY.to_owned())),
            fleet: Some(Secret::new(FLEET_KEY.to_owned())),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();
    (routers.ui, store, routers.auth, dir)
}

fn session_cookie(auth: &AuthState, uid: i64, username: &str, role: Role) -> String {
    let token = auth.sessions.create_token(uid, username, role);
    format!("cashpilot_session={token}")
}

async fn send_json(
    app: &Router,
    method: &str,
    uri: &str,
    auth_header: Option<(&str, &str)>,
    extra_headers: &[(&str, &str)],
    body: &str,
) -> (StatusCode, Option<String>, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some((k, v)) = auth_header {
        builder = builder.header(k, v);
    }
    for (k, v) in extra_headers {
        builder = builder.header(*k, *v);
    }
    if !body.is_empty() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let req = builder.body(Body::from(body.to_owned())).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let allow = resp
        .headers()
        .get(header::ALLOW)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
    let json = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    (status, allow, json)
}

// =========================================================================
// Item 1: /api/supporter-key
// =========================================================================

#[tokio::test]
async fn supporter_key_owner_auth_methods_and_store_roundtrip() {
    let (app, store, auth, _dir) = build_app();
    let admin = Some(("authorization", format!("Bearer {ADMIN_KEY}")));
    let reader = Some(("authorization", format!("Bearer {READER_KEY}")));
    let fleet = Some(("authorization", format!("Bearer {FLEET_KEY}")));
    let writer_cookie = session_cookie(&auth, 2, "writer_user", Role::Writer);
    let viewer_cookie = session_cookie(&auth, 3, "viewer_user", Role::Viewer);

    // Role enforcement (3.x app/routers/supporter.py:35,41,56 -> deps._require_owner).
    for method in ["GET", "PUT", "DELETE"] {
        let (st, _, body) = send_json(&app, method, "/api/supporter-key", None, &[], "").await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{method} anon");
        assert_eq!(body, json!({"detail": "Not authenticated"}));

        let (st, _, body) = send_json(
            &app,
            method,
            "/api/supporter-key",
            reader.as_ref().map(|(k, v)| (*k, v.as_str())),
            &[],
            "",
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{method} reader");
        assert_eq!(body, json!({"detail": "Read-only token"}));

        let (st, _, body) = send_json(
            &app,
            method,
            "/api/supporter-key",
            fleet.as_ref().map(|(k, v)| (*k, v.as_str())),
            &[],
            "",
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{method} fleet");
        assert_eq!(
            body,
            json!({"detail": "The fleet key only enrolls workers"})
        );

        for (label, cookie) in [("writer", &writer_cookie), ("viewer", &viewer_cookie)] {
            let (st, _, body) = send_json(
                &app,
                method,
                "/api/supporter-key",
                Some(("cookie", cookie.as_str())),
                &[("origin", "http://localhost"), ("host", "localhost")],
                "",
            )
            .await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{method} {label}");
            assert_eq!(body, json!({"detail": "Owner access required"}));
        }
    }

    let admin_hdr = admin.as_ref().map(|(k, v)| (*k, v.as_str()));

    // Initially empty (3.x tests/test_supporter_key.py:254-257).
    let (st, _, body) = send_json(&app, "GET", "/api/supporter-key", admin_hdr, &[], "").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        body,
        json!({"supporter": false, "name": null, "issued": null, "stored": false})
    );

    // The language picker wins over browser preferences, even on malformed JSON.
    let en = "This is not a valid supporter key. Paste the whole key you were sent.";
    let es = "Esta no es una clave de apoyo válida. Pega la clave completa que te enviaron.";
    for (language, cookie, expected) in [
        ("en", "", en),
        ("es", "", es),
        ("en", "cp-lang=es", es),
        ("es", "cp-lang=en", en),
    ] {
        for payload in [
            r#"{"key":"CPC1-NOPE"}"#,
            r#"{"key":5}"#,
            "{}",
            r#"["x"]"#,
            "not-json",
        ] {
            let (st, _, body) = send_json(
                &app,
                "PUT",
                "/api/supporter-key",
                admin_hdr,
                &[("accept-language", language), ("cookie", cookie)],
                payload,
            )
            .await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "payload={payload}");
            assert_eq!(
                body,
                json!({"detail": expected}),
                "{language} {cookie} {payload}"
            );
            assert!(store.get_supporter_key().unwrap().is_none());
        }
    }

    // Stored key that no longer verifies shows supporter: false, stored: true, and DELETE clears it
    // (3.x tests/test_supporter_key.py:308-312).
    store.set_supporter_key("CPC1GARBAGE").unwrap();
    let (st, _, body) = send_json(&app, "GET", "/api/supporter-key", admin_hdr, &[], "").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        body,
        json!({"supporter": false, "name": null, "issued": null, "stored": true})
    );

    let (st, _, body) = send_json(&app, "DELETE", "/api/supporter-key", admin_hdr, &[], "").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        body,
        json!({"supporter": false, "name": null, "issued": null, "stored": false})
    );
    assert!(store.get_supporter_key().unwrap().is_none());

    let admin_actor: (String, i64) = store.with_connection(|conn| {
        conn.query_row(
            "SELECT actor, actor_uid FROM audit_events WHERE action = 'supporter_key_removed' ORDER BY id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(admin_actor, ("api".to_owned(), 0));

    let owner_cookie = session_cookie(&auth, 1, "owner_user", Role::Owner);
    let (st, _, _) = send_json(
        &app,
        "DELETE",
        "/api/supporter-key",
        Some(("cookie", owner_cookie.as_str())),
        &[("origin", "http://localhost"), ("host", "localhost")],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let owner_actor: (String, i64) = store.with_connection(|conn| {
        conn.query_row(
            "SELECT actor, actor_uid FROM audit_events WHERE action = 'supporter_key_removed' ORDER BY id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(owner_actor, ("owner_user".to_owned(), 1));

    // Unsupported method returns 405 with Allow header.
    let (st, allow, body) = send_json(&app, "POST", "/api/supporter-key", admin_hdr, &[], "").await;
    assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(body, json!({"detail": "Method Not Allowed"}));
    assert_eq!(allow.as_deref(), Some("GET"));
}

// =========================================================================
// Item 2: /api/env-info
// =========================================================================

#[tokio::test]
async fn env_info_owner_only_matches_3x_schema_order_and_i18n() {
    let (app, _store, auth, _dir) = build_app();
    let admin_hdr = format!("Bearer {ADMIN_KEY}");
    let reader_hdr = format!("Bearer {READER_KEY}");
    let fleet_hdr = format!("Bearer {FLEET_KEY}");
    let viewer_cookie = session_cookie(&auth, 3, "viewer_user", Role::Viewer);

    // Auth enforcement: Owner only (3.x app/main.py:14993).
    let (st, _, body) = send_json(&app, "GET", "/api/env-info", None, &[], "").await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(body, json!({"detail": "Not authenticated"}));

    let (st, _, body) = send_json(
        &app,
        "GET",
        "/api/env-info",
        Some(("authorization", reader_hdr.as_str())),
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({"detail": "Read-only token"}));

    let (st, _, body) = send_json(
        &app,
        "GET",
        "/api/env-info",
        Some(("authorization", fleet_hdr.as_str())),
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(
        body,
        json!({"detail": "The fleet key only enrolls workers"})
    );

    let (st, _, body) = send_json(
        &app,
        "GET",
        "/api/env-info",
        Some(("cookie", viewer_cookie.as_str())),
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({"detail": "Owner access required"}));

    // POST /api/env-info -> 405 Method Not Allowed.
    let (st, allow, body) = send_json(
        &app,
        "POST",
        "/api/env-info",
        Some(("authorization", admin_hdr.as_str())),
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(body, json!({"detail": "Method Not Allowed"}));
    assert_eq!(allow.as_deref(), Some("GET"));

    // GET /api/env-info -> exact 8 entries in 3.x order (app/main.py:14995-15067).
    let (st, _, body) = send_json(
        &app,
        "GET",
        "/api/env-info",
        Some(("authorization", admin_hdr.as_str())),
        &[],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = body.as_array().expect("env-info must return a JSON array");
    let keys: Vec<&str> = rows
        .iter()
        .map(|r| r["key"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        keys,
        vec![
            "CASHPILOT_API_KEY",
            "CASHPILOT_ADMIN_API_KEY",
            "CASHPILOT_READONLY_API_KEY",
            "CASHPILOT_SECRET_KEY",
            "CASHPILOT_HOSTNAME_PREFIX",
            "CASHPILOT_COLLECT_INTERVAL",
            "CASHPILOT_DATA_DIR",
            "TZ",
        ]
    );

    // Secret entries never carry `value`, always carry `is_set`.
    for (i, row) in rows.iter().enumerate().take(4) {
        assert_eq!(row["secret"], json!(true), "row {i}");
        assert!(
            row.get("value").is_none(),
            "secret row {i} must not expose value"
        );
        assert!(
            row["is_set"].is_boolean(),
            "secret row {i} must have is_set"
        );
    }
    assert_eq!(rows[0]["read_only"], json!(false));
    assert_eq!(rows[1]["read_only"], json!(true));
    assert_eq!(rows[1]["label"], json!("Admin API Key"));
    assert_eq!(rows[2]["read_only"], json!(true));
    assert_eq!(rows[2]["label"], json!("Read-only API Key"));
    assert_eq!(rows[3]["read_only"], json!(true));
    assert_eq!(rows[3]["is_set"], json!(true));

    // Non-secret entries carry `value`, never `is_set`.
    for (i, row) in rows.iter().enumerate().take(8).skip(4) {
        assert_eq!(row["secret"], json!(false), "row {i}");
        assert!(
            row["value"].is_string(),
            "non-secret row {i} must have value"
        );
        assert!(
            row.get("is_set").is_none(),
            "non-secret row {i} must not have is_set"
        );
    }
    assert_eq!(rows[4]["read_only"], json!(false));
    assert_eq!(rows[5]["read_only"], json!(false));
    assert_eq!(rows[6]["read_only"], json!(true));
    assert_eq!(rows[7]["read_only"], json!(false));

    // Accept-Language: es localizes the two dashboard API key rows
    // (3.x tests/test_main_routes.py:2141-2155).
    let (st, _, es_body) = send_json(
        &app,
        "GET",
        "/api/env-info",
        Some(("authorization", admin_hdr.as_str())),
        &[("accept-language", "es")],
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let es_rows = es_body.as_array().unwrap();
    assert_eq!(es_rows[1]["label"], json!("Clave de API de administrador"));
    assert!(
        es_rows[1]["description"]
            .as_str()
            .unwrap()
            .contains("propietario")
    );
    assert_eq!(es_rows[2]["label"], json!("Clave de API de solo lectura"));
    assert!(
        es_rows[2]["description"]
            .as_str()
            .unwrap()
            .contains("solo lectura")
    );
}

// =========================================================================
// Item 3: POST /login (urlencoded + multipart/form-data + 3.x validation)
// =========================================================================

fn multipart_body(boundary: &str, fields: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, val) in fields {
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        out.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
        );
        out.extend_from_slice(val.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}

fn multipart_body_with_file(boundary: &str, file_bytes: usize) -> Vec<u8> {
    let password = test_password();
    let mut out = multipart_body(
        boundary,
        &[("username", "owner_user"), ("password", &password)],
    );
    let closing = format!("--{boundary}--\r\n").into_bytes();
    assert!(out.ends_with(&closing));
    out.truncate(out.len() - closing.len());
    out.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"ignored\"; filename=\"blob.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    out.extend(std::iter::repeat_n(b'x', file_bytes));
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

fn multipart_body_exact_total(boundary: &str, total: usize) -> Vec<u8> {
    let empty_file = multipart_body_with_file(boundary, 0);
    assert!(empty_file.len() <= total);
    multipart_body_with_file(boundary, total - empty_file.len())
}

async fn post_login_raw(
    app: &Router,
    ip: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, Option<String>, Option<String>, String) {
    post_login_raw_with_length(app, ip, content_type, body, None).await
}

async fn post_login_raw_with_length(
    app: &Router,
    ip: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
    declared_length: Option<usize>,
) -> (StatusCode, Option<String>, Option<String>, String) {
    let mut builder = Request::post("/login")
        .header("host", "localhost")
        .header("origin", "http://localhost");
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    if let Some(length) = declared_length {
        builder = builder.header(header::CONTENT_LENGTH, length.to_string());
    }
    let mut req = builder.body(Body::from(body)).unwrap();
    req.extensions_mut().insert(ConnectInfo(
        format!("{ip}:42000").parse::<SocketAddr>().unwrap(),
    ));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let location = resp
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let set_cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let bytes = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
    (
        status,
        location,
        set_cookie,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[tokio::test]
async fn failed_login_localizes_the_error() {
    let (app, _store, _auth, _dir) = build_app();
    for (lang, text) in [
        ("en", "Invalid username or password"),
        ("es", "Nombre de usuario o contraseña no válidos"),
    ] {
        let req = Request::post("/login")
            .header("host", "localhost")
            .header("origin", "http://localhost")
            .header(header::ACCEPT_LANGUAGE, lang)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("username=nobody&password={}", "x")))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let html = String::from_utf8(
            to_bytes(resp.into_body(), 128 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains(text), "{lang}: {text}");
        assert!(html.contains(&format!(r#"<html lang="{lang}""#)));
        if lang == "es" {
            assert!(html.contains(r#"class="gate-title">Iniciar sesión</h1>"#));
        }
    }
}

#[tokio::test]
async fn failed_login_renders_the_auth_template() {
    let (app, _store, _auth, _dir) = build_app();
    let (status, _, _, html) = post_login_raw(
        &app,
        "127.0.0.19",
        Some("application/x-www-form-urlencoded"),
        format!("username=%3Cb%3E&password={}&next=/fleet", "x").into_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(html.contains(r#"class="gate-title">Sign In</h1>"#));
    assert!(html.contains(r#"class="auth-error">Invalid username or password</div>"#));
    assert!(html.contains(r#"name="username" value="&lt;b&gt;""#));
    assert!(html.contains(r#"name="next" value="/fleet""#));
}

#[tokio::test]
async fn login_accepts_multipart_and_urlencoded_and_matches_3x_validation() {
    let (app, _store, _auth, _dir) = build_app();
    let pw = test_password();

    // 1. multipart/form-data valid login -> 303 See Other + session cookie + safe next redirect.
    let boundary = "----CashPilotS1Boundary7MA4YWxkTrZu0gW";
    let ct = format!("multipart/form-data; boundary={boundary}");
    let body = multipart_body(
        boundary,
        &[
            ("username", "owner_user"),
            ("password", &pw),
            ("next", "/fleet"),
        ],
    );
    let (st, loc, cookie, _) = post_login_raw(&app, "127.0.0.10", Some(&ct), body).await;
    assert_eq!(
        st,
        StatusCode::SEE_OTHER,
        "multipart valid login must succeed"
    );
    assert_eq!(loc.as_deref(), Some("/fleet"));
    assert!(
        cookie
            .as_deref()
            .is_some_and(|c| c.starts_with("cashpilot_session=")),
        "expected session cookie, got {cookie:?}"
    );

    // 2. multipart/form-data wrong password -> 401 HTML page preserving username.
    let body = multipart_body(
        boundary,
        &[
            ("username", "owner_user"),
            ("password", "wrong-password-123"),
        ],
    );
    let (st, _, _, html) = post_login_raw(&app, "127.0.0.11", Some(&ct), body).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert!(html.contains("Invalid username or password"));
    assert!(html.contains("owner_user"));

    // 3. multipart/form-data missing required field -> 422 FastAPI validation JSON.
    let body = multipart_body(boundary, &[("username", "owner_user")]);
    let (st, _, _, text) = post_login_raw(&app, "127.0.0.12", Some(&ct), body).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    let json: Value = serde_json::from_str(&text).expect("422 must be JSON");
    assert_eq!(
        json,
        json!({"detail": [{"type": "missing", "loc": ["body", "password"], "msg": "Field required", "input": null}]})
    );

    // 4. multipart/form-data missing boundary -> 400 (exact Starlette/FastAPI detail).
    let (st, _, _, text) = post_login_raw(
        &app,
        "127.0.0.13",
        Some("multipart/form-data"),
        b"--x--".to_vec(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let json: Value = serde_json::from_str(&text).expect("400 must be JSON");
    assert_eq!(json, json!({"detail": "Missing boundary in multipart."}));

    // 5. multipart/form-data malformed body -> 400 (exact FastAPI detail).
    let (st, _, _, text) = post_login_raw(
        &app,
        "127.0.0.14",
        Some("multipart/form-data; boundary=abc"),
        b"not valid multipart".to_vec(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let json: Value = serde_json::from_str(&text).expect("400 must be JSON");
    assert_eq!(
        json,
        json!({"detail": "There was an error parsing the body"})
    );

    // 6. application/x-www-form-urlencoded valid login still works identically.
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("username", "owner_user")
        .append_pair("password", &pw)
        .append_pair("next", "/settings")
        .finish();
    let (st, loc, cookie, _) = post_login_raw(
        &app,
        "127.0.0.15",
        Some("application/x-www-form-urlencoded; charset=utf-8"),
        encoded.into_bytes(),
    )
    .await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    assert_eq!(loc.as_deref(), Some("/settings"));
    assert!(cookie.is_some());

    // 7. Unsupported content types (json, text/plain, missing Content-Type) match FastAPI:
    // 422 with missing username & password (never 415).
    for (idx, (ct, payload)) in [
        (
            Some("application/json"),
            r#"{"username":"owner_user","password":"x"}"#.as_bytes().to_vec(),
        ),
        (
            Some("text/plain"),
            format!("username=owner_user&password={}", "x").into_bytes(),
        ),
        (
            None,
            format!("username=owner_user&password={}", "x").into_bytes(),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let (st, _, _, text) =
            post_login_raw(&app, &format!("127.0.0.{}", 20 + idx), ct, payload).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "ct={ct:?}");
        let json: Value = serde_json::from_str(&text).expect("422 must be JSON");
        assert_eq!(
            json,
            json!({
                "detail": [
                    {"type": "missing", "loc": ["body", "username"], "msg": "Field required", "input": null},
                    {"type": "missing", "loc": ["body", "password"], "msg": "Field required", "input": null},
                ]
            }),
            "ct={ct:?}"
        );
    }
}

#[tokio::test]
async fn login_multipart_edge_cases_match_starlette() {
    let (app, _store, _auth, _dir) = build_app();
    let boundary = "S1Edge";
    let ct = format!("multipart/form-data; boundary={boundary}");

    for body in [
        format!("username=&password={}", "x").into_bytes(),
        format!("username&password={}", "x").into_bytes(),
    ] {
        let (st, _, _, text) = post_login_raw(
            &app,
            "127.0.1.1",
            Some("application/x-www-form-urlencoded"),
            body,
        )
        .await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(text.contains("Field required"));
    }

    let empty_username = multipart_body(boundary, &[("username", ""), ("password", "x")]);
    let (st, _, _, text) = post_login_raw(&app, "127.0.1.2", Some(&ct), empty_username).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(text.contains("username"));
    for _ in 0..12 {
        let (st, _, _, _) = post_login_raw(
            &app,
            "127.0.1.20",
            Some("application/x-www-form-urlencoded"),
            format!("username=&password={}", "x").into_bytes(),
        )
        .await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let (st, _, _, _) = post_login_raw(
        &app,
        "127.0.1.20",
        Some("application/x-www-form-urlencoded"),
        format!("username=owner_user&password={}", test_password()).into_bytes(),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::SEE_OTHER,
        "422 validation must precede rate limiting"
    );

    let cases = [
        (
            format!("preamble\r\n--{boundary}\r\n"),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("--{boundary}\r\nContent-Type: text/plain\r\n\r\nx\r\n--{boundary}--\r\n"),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; filename=note\r\n\r\nx\r\n--{boundary}--\r\n"
            ),
            StatusCode::BAD_REQUEST,
        ),
        (String::new(), StatusCode::UNPROCESSABLE_ENTITY),
    ];
    for (idx, (body, expected)) in cases.into_iter().enumerate() {
        let (st, _, _, _) = post_login_raw(
            &app,
            &format!("127.0.1.{}", idx + 3),
            Some(&ct),
            body.into_bytes(),
        )
        .await;
        assert_eq!(st, expected, "multipart edge case {idx}");
    }

    let missing_name =
        format!("--{boundary}\r\nContent-Type: text/plain\r\n\r\nx\r\n--{boundary}--\r\n");
    let (st, _, _, text) =
        post_login_raw(&app, "127.0.1.30", Some(&ct), missing_name.into_bytes()).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(text.contains("The Content-Disposition header field \\\"name\\\" must be provided."));

    let mut nine_headers = format!("--{boundary}\r\n").into_bytes();
    for i in 0..9 {
        nine_headers.extend_from_slice(format!("X-Test-{i}: x\r\n").as_bytes());
    }
    nine_headers.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"username\"\r\n\r\nowner_user\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    let (st, _, _, _) = post_login_raw(&app, "127.0.1.31", Some(&ct), nine_headers).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let mut long_header = format!("--{boundary}\r\nX-Long: ").into_bytes();
    long_header.extend(std::iter::repeat_n(b'x', 4225));
    long_header.extend_from_slice(
        format!(
            "\r\nContent-Disposition: form-data; name=\"username\"\r\n\r\nowner_user\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    let (st, _, _, _) = post_login_raw(&app, "127.0.1.32", Some(&ct), long_header).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let truncated = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"username\"\r\n\r\nowner_user"
    );
    let (st, _, _, text) =
        post_login_raw(&app, "127.0.1.7", Some(&ct), truncated.into_bytes()).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    let truncated_json: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        truncated_json["detail"],
        json!([
            {"type": "missing", "loc": ["body", "username"], "msg": "Field required", "input": null},
            {"type": "missing", "loc": ["body", "password"], "msg": "Field required", "input": null},
        ])
    );

    let truncated_password = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"username\"\r\n\r\nowner_user\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\n{}",
        test_password()
    );
    let (st, _, cookie, _) = post_login_raw(
        &app,
        "127.0.1.71",
        Some(&ct),
        truncated_password.into_bytes(),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(cookie.is_none());

    let quoted_boundary = "a;b";
    let quoted_ct = format!("multipart/form-data; boundary=\"{quoted_boundary}\"");
    let valid = multipart_body(
        quoted_boundary,
        &[("username", "owner_user"), ("password", &test_password())],
    );
    let (st, _, _, _) = post_login_raw(&app, "127.0.1.8", Some(&quoted_ct), valid).await;
    assert_eq!(st, StatusCode::SEE_OTHER);

    let mut invalid_utf8 =
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"username\"\r\n\r\n")
            .into_bytes();
    invalid_utf8.extend_from_slice(&[0xff, 0xfe]);
    invalid_utf8.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nx\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    let (st, _, _, _) = post_login_raw(&app, "127.0.1.9", Some(&ct), invalid_utf8).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let suffix_value = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"username\"\r\n\r\na\r\n--{boundary}foo\r\nx\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nx\r\n--{boundary}--\r\n"
    );
    let (st, _, _, _) =
        post_login_raw(&app, "127.0.1.91", Some(&ct), suffix_value.into_bytes()).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let mut oversized = multipart_body(boundary, &[("username", "owner_user"), ("password", "x")]);
    let marker = b"x\r\n--S1Edge--";
    let at = oversized
        .windows(marker.len())
        .position(|w| w == marker)
        .unwrap();
    oversized.splice(at..at + 1, std::iter::repeat_n(b'x', 1024 * 1024 + 1));
    let (st, _, _, text) = post_login_raw(&app, "127.0.1.10", Some(&ct), oversized).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(text.contains("Part exceeded maximum size of 1024KB."));

    let mut many = Vec::new();
    for i in 0..1001 {
        many.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"f{i}\"\r\n\r\nx\r\n")
                .as_bytes(),
        );
    }
    many.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    let (st, _, _, text) = post_login_raw(&app, "127.0.1.11", Some(&ct), many).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(text.contains("Too many fields. Maximum number of fields is 1000."));

    let mut many_files = Vec::new();
    for i in 0..1001 {
        many_files.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"f{i}\"; filename=\"f.txt\"\r\n\r\nx\r\n"
            )
            .as_bytes(),
        );
    }
    many_files.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    let (st, _, _, text) = post_login_raw(&app, "127.0.1.33", Some(&ct), many_files).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(text.contains("Too many files. Maximum number of files is 1000."));

    let over_two_meg = multipart_body(
        boundary,
        &[
            ("username", "owner_user"),
            ("password", &"x".repeat(2 * 1024 * 1024)),
        ],
    );
    let (st, _, _, text) = post_login_raw(&app, "127.0.1.34", Some(&ct), over_two_meg).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(text.contains("Part exceeded maximum size of 1024KB."));

    let (st, _, _, text) = post_login_raw(
        &app,
        "127.0.1.35",
        Some("multipart/form-data; boundary="),
        Vec::new(),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(text.contains("Field required"));
    let (st, _, _, text) = post_login_raw(
        &app,
        "127.0.1.36",
        Some("multipart/form-data; boundary="),
        b"junk".to_vec(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(text.contains("There was an error parsing the body"));

    let file_user = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"username\"; filename=\"f.txt\"\r\nContent-Type: text/plain\r\n\r\nowner_user\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nx\r\n--{boundary}--\r\n"
    );
    let (st, _, _, text) =
        post_login_raw(&app, "127.0.1.12", Some(&ct), file_user.into_bytes()).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(text.contains("string_type"));

    let filename_star = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"username\"; filename*=utf-8''f.txt\r\n\r\nowner_user\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\n{}\r\n--{boundary}--\r\n",
        test_password()
    );
    let (st, _, cookie, _) =
        post_login_raw(&app, "127.0.1.15", Some(&ct), filename_star.into_bytes()).await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    assert!(cookie.is_some());

    let file_next = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"username\"\r\n\r\nowner_user\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\n{}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"next\"; filename=\"f.txt\"\r\nContent-Type: text/plain\r\n\r\n/\r\n--{boundary}--\r\n",
        test_password()
    );
    let (st, _, cookie, text) =
        post_login_raw(&app, "127.0.1.14", Some(&ct), file_next.into_bytes()).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(cookie.is_none());
    assert!(text.contains("\"next\""));

    let duplicate_file = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"username\"\r\n\r\nowner_user\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"username\"; filename=\"f.txt\"\r\n\r\nx\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nx\r\n--{boundary}--\r\n"
    );
    let (st, _, _, text) =
        post_login_raw(&app, "127.0.1.13", Some(&ct), duplicate_file.into_bytes()).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(text.contains("string_type"));

    // A valid multipart login just over the 8 MiB safety cap is rejected with
    // the documented deviation detail, with and without Content-Length.
    const LOGIN_CAP: usize = 8 * 1024 * 1024;
    let over_cap = multipart_body_with_file(boundary, LOGIN_CAP + 4096);
    let under_cap = multipart_body_with_file(boundary, LOGIN_CAP - 4096);
    for (ip, body, declared) in [
        ("127.0.1.40", over_cap.clone(), Some(over_cap.len())),
        ("127.0.1.41", over_cap, None),
    ] {
        let (st, _, cookie, text) =
            post_login_raw_with_length(&app, ip, Some(&ct), body, declared).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert!(cookie.is_none());
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap(),
            json!({"detail": "There was an error parsing the body"})
        );
    }

    // A body just below the cap still logs in. Lying Content-Length values do
    // not change the result because the stream's actual bytes are bounded.
    for (ip, declared) in [
        ("127.0.1.42", Some(under_cap.len())),
        ("127.0.1.43", Some(LOGIN_CAP + 1)),
        ("127.0.1.44", Some(1)),
    ] {
        let (st, _, cookie, _) =
            post_login_raw_with_length(&app, ip, Some(&ct), under_cap.clone(), declared).await;
        assert_eq!(st, StatusCode::SEE_OTHER);
        assert!(cookie.is_some());
    }

    // The stream cap is inclusive. Exact-total bodies succeed with both an
    // explicit length and a body with no Content-Length, while one extra byte
    // is rejected before form parsing.
    let exact_total = multipart_body_exact_total(boundary, LOGIN_CAP);
    let one_over = multipart_body_exact_total(boundary, LOGIN_CAP + 1);
    for (ip, body, declared, expected) in [
        (
            "127.0.1.45",
            exact_total.clone(),
            Some(LOGIN_CAP),
            StatusCode::SEE_OTHER,
        ),
        ("127.0.1.46", exact_total, None, StatusCode::SEE_OTHER),
        (
            "127.0.1.47",
            one_over.clone(),
            Some(LOGIN_CAP + 1),
            StatusCode::BAD_REQUEST,
        ),
        ("127.0.1.48", one_over, None, StatusCode::BAD_REQUEST),
    ] {
        let (st, _, cookie, text) =
            post_login_raw_with_length(&app, ip, Some(&ct), body, declared).await;
        assert_eq!(st, expected);
        if expected == StatusCode::SEE_OTHER {
            assert!(cookie.is_some());
        } else {
            assert!(cookie.is_none());
            assert_eq!(
                serde_json::from_str::<Value>(&text).unwrap(),
                json!({"detail": "There was an error parsing the body"})
            );
        }
    }
}
