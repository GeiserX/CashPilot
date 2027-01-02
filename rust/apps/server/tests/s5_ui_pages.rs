//! Car S5 parity tests for UI pages, static assets, i18n JS bundles, and API docs.
//!
//! Covers every route from `app/routers/pages.py`, `app/routers/api_docs.py`, and
//! `app/main.py` (`/static/*`, `/i18n/{locale}.js`):
//! - `/`, `/setup`, `/catalog`, `/settings`, `/import`, `/payouts`, `/activity`, `/fleet`
//! - `/static/{*path}` (GET + HEAD + traversal refusal + missing 404 + versioned Cache-Control)
//! - `/i18n/{locale}.js` (GET + HEAD + unknown locale 404 + ETag/304)
//! - `/api/docs` and `/api/openapi.json` (owner-only + `Cache-Control: no-store`)
//! - `/docs` and `/openapi.json` (disabled, 404 as in 3.x `app/main.py`)
use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::Value;
use tower::ServiceExt;

const READONLY_KEY: &str = "s5-ro-key-111111";
const ADMIN_KEY: &str = "s5-adm-key-222222";
const FLEET_KEY: &str = "s5-flt-key-333333";

struct TestEnv {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: axum::Router,
    owner_cookie: String,
    writer_cookie: String,
    viewer_cookie: String,
}

fn setup(seed_users: bool) -> TestEnv {
    // The pinned 3.x snapshots in compat/pages-http/s5.py use this release.
    cashpilot_server::store_bridge::install_release("0.1.0");
    setup_router(seed_users)
}

fn setup_router(seed_users: bool) -> TestEnv {
    setup_behind(seed_users, Vec::new(), false)
}

fn setup_behind(
    seed_users: bool,
    base_path_proxies: Vec<ipnet::IpNet>,
    trusted_proxy: bool,
) -> TestEnv {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    if seed_users {
        let pw = format!("{}{}{}", "Strong", "Pass", 1234);
        let hash = hash_password(&pw).unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO users (username, password, role) VALUES ('alice', ?1, 'owner')",
                rusqlite::params![hash],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO users (username, password, role) VALUES ('writer', ?1, 'writer')",
                rusqlite::params![hash],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO users (username, password, role) VALUES ('viewer', ?1, 'viewer')",
                rusqlite::params![hash],
            )
            .unwrap();
        });
    }

    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("s5-ui-pages-test-secret-key-0123456789abcdef"),
        bearer: BearerKeys {
            readonly: Some(Secret::new(READONLY_KEY)),
            admin: Some(Secret::new(ADMIN_KEY)),
            fleet: Some(Secret::new(FLEET_KEY)),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies,
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();

    let owner_tok = routers.auth.sessions.create_token(1, "alice", Role::Owner);
    let writer_tok = routers
        .auth
        .sessions
        .create_token(2, "writer", Role::Writer);
    let viewer_tok = routers
        .auth
        .sessions
        .create_token(3, "viewer", Role::Viewer);

    TestEnv {
        _dir: dir,
        store,
        app: routers.ui,
        owner_cookie: format!("cashpilot_session={owner_tok}"),
        writer_cookie: format!("cashpilot_session={writer_tok}"),
        viewer_cookie: format!("cashpilot_session={viewer_tok}"),
    }
}

async fn send(
    app: &axum::Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    auth: Option<&str>,
    extra: &[(&str, &str)],
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "testserver");
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    if let Some(a) = auth {
        builder = builder.header(header::AUTHORIZATION, a);
    }
    for &(k, v) in extra {
        builder = builder.header(k, v);
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = resp.into_parts();
    let bytes = to_bytes(body, 4 * 1024 * 1024).await.unwrap().to_vec();
    (parts.status, parts.headers, bytes)
}

/// First-run: unauthenticated `GET /` with no users redirects 303 -> `/onboarding` (`app/routers/pages.py:86-87`).
#[tokio::test]
async fn root_redirects_to_onboarding_when_no_users_exist() {
    let env = setup(false);
    let (status, headers, _) = send(&env.app, Method::GET, "/", None, None, &[]).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/onboarding");
}

/// Unauthenticated page requests redirect 303 to `/login` (bare `/` has no `?next=`;
/// `/?view=week` and every other page carry `?next=...`), matching `app/deps.py:134-144`.
#[tokio::test]
async fn unauthenticated_pages_redirect_to_login_with_next() {
    let env = setup(true);
    let cases = [
        ("/", "/login"),
        ("/?view=week", "/login?next=%2F%3Fview%3Dweek"),
        ("/setup", "/login?next=%2Fsetup"),
        ("/catalog", "/login?next=%2Fcatalog"),
        ("/settings", "/login?next=%2Fsettings"),
        ("/import", "/login?next=%2Fimport"),
        ("/payouts", "/login?next=%2Fpayouts"),
        ("/activity", "/login?next=%2Factivity"),
        ("/fleet", "/login?next=%2Ffleet"),
        ("/api/docs", "/login?next=%2Fapi%2Fdocs"),
    ];
    for (path, expected_loc) in cases {
        let (status, headers, _) = send(&env.app, Method::GET, path, None, None, &[]).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "anon {path}");
        assert_eq!(
            headers[header::LOCATION].to_str().unwrap(),
            expected_loc,
            "Location for anon {path}"
        );
    }
}

/// Every HTML page in `app/routers/pages.py` renders 200 HTML for an owner, with the
/// expected `Content-Type`, `data-page` marker, and navigation/content markers.
#[tokio::test]
async fn owner_renders_all_html_pages_and_import_redirects() {
    let env = setup(true);
    // Seed a saved theme + language preference so we also verify theme/locale hydration.
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO user_preferences (user_id, setup_mode, selected_categories, timezone, setup_completed, theme, language) \
             VALUES (1, 'fresh', '[\"bandwidth\"]', 'UTC', 1, 'dark', 'en')",
            [],
        )
        .unwrap();
    });

    let html_pages = [
        ("/", r#"data-page="dashboard""#, "Dashboard"),
        ("/setup", r#"data-page="setup""#, "Setup"),
        ("/catalog", r#"data-page="catalog""#, "Catalog"),
        ("/settings", r#"data-page="settings""#, r#"id="set-import""#),
        ("/payouts", r#"data-page="payouts""#, "Payouts"),
        ("/activity", r#"data-page="activity""#, "activity"),
        ("/fleet", r#"data-page="fleet""#, "Fleet"),
    ];

    for (path, page_marker, content_marker) in html_pages {
        let (status, headers, body) = send(
            &env.app,
            Method::GET,
            path,
            Some(&env.owner_cookie),
            None,
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "owner GET {path}");
        assert_eq!(
            headers[header::CONTENT_TYPE],
            "text/html; charset=utf-8",
            "Content-Type for {path}"
        );
        let text = String::from_utf8(body).unwrap();
        assert!(text.starts_with("<!DOCTYPE html>"), "doctype on {path}");
        assert!(
            text.contains(r#"data-theme="dark""#),
            "saved theme on {path}"
        );
        assert!(
            text.contains(page_marker),
            "missing {page_marker} on {path}"
        );
        assert!(
            text.to_lowercase().contains(&content_marker.to_lowercase()),
            "missing {content_marker} on {path}"
        );
    }

    // `/import` redirects 307 to `/settings#set-import` with `Cache-Control: no-store`.
    let (status, headers, _) = send(
        &env.app,
        Method::GET,
        "/import",
        Some(&env.owner_cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(headers[header::LOCATION], "/settings#set-import");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
}

fn oracle() -> Value {
    serde_json::from_str(include_str!("../../../compat/pages-http/s5.json")).unwrap()
}

fn credentials<'a>(env: &'a TestEnv, role: &str) -> (Option<&'a str>, Option<String>) {
    match role {
        "owner" => (Some(&env.owner_cookie), None),
        "viewer" => (Some(&env.viewer_cookie), None),
        "writer" => (Some(&env.writer_cookie), None),
        "admin" => (None, Some(format!("Bearer {ADMIN_KEY}"))),
        "anonymous" => (None, None),
        "reader" => (None, Some(format!("Bearer {READONLY_KEY}"))),
        "fleet" => (None, Some(format!("Bearer {FLEET_KEY}"))),
        _ => panic!("unexpected oracle role {role}"),
    }
}

#[tokio::test]
async fn page_role_gates_match_3x() {
    let env = setup(true);
    for (role, pages) in oracle()["pages"].as_object().unwrap() {
        let (cookie, auth) = credentials(&env, role);
        for (path, expected) in pages.as_object().unwrap() {
            let (status, headers, body) =
                send(&env.app, Method::GET, path, cookie, auth.as_deref(), &[]).await;
            assert_eq!(expected[0], status.as_u16(), "{role} {path}");
            assert_eq!(
                expected[1].as_str(),
                headers.get(header::LOCATION).map(|h| h.to_str().unwrap())
            );
            if status == StatusCode::FORBIDDEN {
                assert_eq!(
                    body,
                    expected[2].as_str().unwrap().as_bytes(),
                    "{role} {path}"
                );
            } else if status == StatusCode::OK {
                assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
            }
        }
    }
}

fn check_fragments(html: &str, expected: &Value, path: &str) {
    assert!(!expected.as_array().unwrap().is_empty());
    for line in expected.as_array().unwrap() {
        assert!(
            html.contains(line.as_str().unwrap()),
            "{path} missing {line}"
        );
    }
}

#[tokio::test]
async fn dashboard_and_signed_in_menus_match_3x() {
    let env = setup(true);
    let reference = oracle();
    for (role, pages) in reference["pages"].as_object().unwrap() {
        let (cookie, auth) = credentials(&env, role);
        for (path, expected) in pages.as_object().unwrap() {
            if expected[0] != 200 {
                continue;
            }
            let (status, _, body) = send(
                &env.app,
                Method::GET,
                path,
                cookie,
                auth.as_deref(),
                &[("accept-encoding", "identity")],
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{role} {path}");
            let html = String::from_utf8(body).unwrap();
            if path == "/" {
                check_fragments(&html, &reference["dashboard"], path);
            }
            check_fragments(&html, &reference["menus"][role], path);
        }
    }
}

#[tokio::test]
async fn spanish_docs_chrome_and_nonce_match_3x() {
    let env = setup(true);
    let reference = oracle();
    let mut last = String::new();
    for _ in 0..2 {
        let (status, headers, body) = send(
            &env.app,
            Method::GET,
            "/api/docs",
            Some(&env.owner_cookie),
            None,
            &[("accept-language", "es")],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        let html = String::from_utf8(body).unwrap();
        check_fragments(&html, &reference["docs"], "/api/docs");
        let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        let nonce = policy
            .split_once("'nonce-")
            .unwrap()
            .1
            .split_once('\'')
            .unwrap()
            .0;
        assert!(!nonce.is_empty() && nonce != last);
        assert_eq!(reference["csp"], policy.replace(nonce, "{nonce}"));
        assert_eq!(
            reference["nonce_count"],
            html.matches(&format!(r#"<script nonce="{nonce}">"#))
                .count()
        );
        last = nonce.to_owned();
    }
}

#[tokio::test]
async fn asset_slash_redirects_match_3x() {
    let env = setup(false);
    for (path, expected) in oracle()["redirects"].as_object().unwrap() {
        let (status, headers, body) = send(&env.app, Method::GET, path, None, None, &[]).await;
        assert_eq!(expected[0], status.as_u16(), "{path}");
        assert_eq!(
            expected[1]
                .as_str()
                .unwrap()
                .strip_prefix("http://testserver")
                .unwrap(),
            headers[header::LOCATION].to_str().unwrap(),
            "{path}"
        );
        assert!(body.is_empty());
    }
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, bytes))
}

fn normalize_nonce(body: Vec<u8>) -> String {
    let mut html = String::from_utf8(body).unwrap();
    if let Some((_, rest)) = html.split_once("nonce=\"") {
        let nonce = rest.split_once('"').unwrap().0;
        html = html.replace(&format!("nonce=\"{nonce}\""), "nonce=\"\"");
    }
    html
}

#[tokio::test]
async fn fleet_listener_states_match_3x() {
    use cashpilot_fleet_tls::Status;
    let env = setup(true);
    for (state, status) in [
        ("off", Status::off()),
        ("running", Status::running(9443, "1".repeat(64))),
    ] {
        let app = env.app.clone().layer(axum::Extension(status));
        let (code, _, body) = send(
            &app,
            Method::GET,
            "/fleet",
            Some(&env.owner_cookie),
            None,
            &[],
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(
            oracle()["fleet_listener"][state],
            sha256(normalize_nonce(body).as_bytes()),
            "{state}"
        );
    }
}

#[tokio::test]
async fn the_fleet_page_says_why_its_port_is_closed() {
    use cashpilot_fleet_tls::{Status, StatusState};
    let env = setup(true);
    for (state, port, expected) in [
        (
            StatusState::BrokenKey,
            Some(8443),
            "<code>/data/.key</code> is not a valid key. Restore it from your backup",
        ),
        (
            StatusState::Unreadable,
            Some(8443),
            "cannot read its key file /data/.key (why). Fix the file",
        ),
        (
            StatusState::LooseKey,
            Some(8443),
            "other users can read its key file /data/.key (why)",
        ),
        (
            StatusState::Unwritable,
            Some(8443),
            "could not write its key in /data/.key (why).",
        ),
        (
            StatusState::ListenerFailed,
            Some(8443),
            "The fleet port 8443 is closed: why.",
        ),
        // A setting that is no port has no number to show.
        (
            StatusState::ListenerFailed,
            None,
            "The fleet port is closed: why.",
        ),
    ] {
        let status = Status {
            state,
            port,
            endpoint_id: None,
            path: Some("/data/.key".into()),
            error: Some("why".into()),
        };
        let app = env.app.clone().layer(axum::Extension(status));
        let owner = Some(env.owner_cookie.as_str());
        let (code, _, body) = send(&app, Method::GET, "/fleet", owner, None, &[]).await;
        assert_eq!(code, StatusCode::OK);
        let html = String::from_utf8(body).unwrap();
        let problem = html
            .split_once("id=\"fleet-port-problem\">")
            .and_then(|(_, rest)| rest.split_once("</p>"))
            .unwrap_or_else(|| panic!("{state:?}: no reason on the page"))
            .0;
        assert!(problem.contains(expected), "{state:?}: {problem}");
        assert!(!html.contains("<span id=\"env-fleet-url\">"), "{state:?}");
    }
}

#[tokio::test]
async fn complete_page_responses_match_3x() {
    let env = setup(true);
    let mut failures = vec![];
    for (language, roles) in oracle()["responses"].as_object().unwrap() {
        for (role, pages) in roles.as_object().unwrap() {
            let (cookie, auth) = credentials(&env, role);
            for (path, expected) in pages.as_object().unwrap() {
                let (status, headers, body) = send(
                    &env.app,
                    Method::GET,
                    path,
                    cookie,
                    auth.as_deref(),
                    &[("accept-language", language)],
                )
                .await;
                let html = normalize_nonce(body);
                if let Some(dir) = std::env::var_os("S5_DUMP_DIR") {
                    let name = if path == "/" {
                        "root".to_owned()
                    } else {
                        path[1..].replace('/', "-")
                    };
                    std::fs::write(
                        std::path::Path::new(&dir).join(format!("{language}-{role}-{name}.html")),
                        &html,
                    )
                    .unwrap();
                }
                let location = headers.get(header::LOCATION).map(|v| v.to_str().unwrap());
                if expected[0] != status.as_u16()
                    || expected[1].as_str() != location
                    || expected[2] != sha256(html.as_bytes())
                {
                    failures.push(format!(
                        "{language} {role} {path} ({status}, {} bytes)",
                        html.len()
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn fleet_schema_denial_matches_3x() {
    let env = setup(true);
    for (language, expected) in oracle()["fleet_denial"].as_object().unwrap() {
        let (status, _, body) = send(
            &env.app,
            Method::GET,
            "/api/openapi.json",
            None,
            Some(&format!("Bearer {FLEET_KEY}")),
            &[("accept-language", language)],
        )
        .await;
        assert_eq!(expected[0], status.as_u16());
        assert_eq!(expected[1], String::from_utf8(body).unwrap());
    }
}

#[tokio::test]
async fn static_wildcard_matches_3x() {
    let env = setup(false);
    let (status, _, _) = send(
        &env.app,
        Method::GET,
        "/static/favicon.svg",
        None,
        None,
        &[("if-none-match", "*")],
    )
    .await;
    assert_eq!(oracle()["wildcard"], status.as_u16());
}

#[tokio::test]
async fn static_validators_are_reproducible() {
    let env = setup(false);
    let path = "/static/favicon.svg";
    let (_, headers, bytes) = send(&env.app, Method::GET, path, None, None, &[]).await;
    assert_eq!(headers[header::ETAG], format!("\"{}\"", sha256(&bytes)));
    let date = "Wed, 01 Jan 2020 00:00:00 GMT";
    assert_eq!(headers[header::LAST_MODIFIED], date);
    let (status, _, _) = send(
        &env.app,
        Method::GET,
        path,
        None,
        None,
        &[("if-modified-since", date)],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    let old = oracle();
    let (status, _, body) = send(
        &env.app,
        Method::GET,
        path,
        None,
        None,
        &[(
            "if-none-match",
            old["assets"][0][4]["etag"].as_str().unwrap(),
        )],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, bytes);
}

#[tokio::test]
async fn asset_validators_and_encodings_match_3x() {
    use std::io::Read;
    let env = setup(false);
    let reference = oracle();
    let mut identity = Vec::new();
    for case in reference["assets"].as_array().unwrap() {
        let path = case[0].as_str().unwrap();
        let encoding = case[1].as_str().unwrap();
        let (status, headers, body) = send(
            &env.app,
            Method::GET,
            path,
            None,
            None,
            &[("accept-encoding", encoding)],
        )
        .await;
        assert_eq!(case[2], status.as_u16());
        let tag = headers[header::ETAG].to_str().unwrap();
        for (key, value) in case[4].as_object().unwrap() {
            // Bundled static assets deliberately use reproducible validators.
            if path.starts_with("/static/") && matches!(key.as_str(), "etag" | "last-modified") {
                continue;
            }
            let actual = headers.get(key).map(|v| v.to_str().unwrap());
            assert_eq!(actual, value.as_str(), "{path} {encoding} {key}");
        }
        assert_eq!(
            body.len(),
            headers[header::CONTENT_LENGTH]
                .to_str()
                .unwrap()
                .parse::<usize>()
                .unwrap()
        );
        if encoding == "identity" {
            assert_eq!(case[3], body.len());
            identity = body;
        } else {
            let mut decoded = Vec::new();
            flate2::read::GzDecoder::new(&body[..])
                .read_to_end(&mut decoded)
                .unwrap();
            assert_eq!(decoded, identity);
        }
        let (status, _, body) = send(
            &env.app,
            Method::GET,
            path,
            None,
            None,
            &[("if-none-match", tag)],
        )
        .await;
        assert_eq!(case[5], status.as_u16());
        assert!(body.is_empty());
    }
}

/// Static files: `/static/*` serves bundled assets with 3.x Content-Type, ETag,
/// `Accept-Ranges: bytes`, 304 on `If-None-Match`, `immutable` when `?v=` matches,
/// HEAD support, 404 on missing files, and refuses path traversal.
#[tokio::test]
async fn static_files_headers_head_404_and_traversal_refusal() {
    let env = setup(true);

    // 1. SVG asset
    let (status, headers, body) = send(
        &env.app,
        Method::GET,
        "/static/favicon.svg",
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/svg+xml");
    assert_eq!(headers[header::ACCEPT_RANGES], "bytes");
    let etag = headers[header::ETAG].to_str().unwrap().to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'));
    assert!(
        String::from_utf8_lossy(&body).contains("<svg"),
        "favicon.svg body marker"
    );

    // 2. Conditional 304
    let (status, _, body) = send(
        &env.app,
        Method::GET,
        "/static/favicon.svg",
        None,
        None,
        &[("if-none-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());

    // 3. Versioned ?v=v<release> (matching 3.x version.display()) gets immutable Cache-Control
    let (status, headers, _) = send(
        &env.app,
        Method::GET,
        "/static/favicon.svg?v=v0.1.0",
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers[header::CACHE_CONTROL],
        "public, max-age=31536000, immutable"
    );

    // 4. HEAD returns 200 with headers and empty body
    let (status, headers, body) = send(
        &env.app,
        Method::HEAD,
        "/static/favicon.svg",
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/svg+xml");
    assert!(body.is_empty());

    // 5. Missing file -> 404
    let (status, _, _) = send(
        &env.app,
        Method::GET,
        "/static/does-not-exist.js",
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 6. Path traversal refused (404, never leaks files)
    for traversal in [
        "/static/../Cargo.toml",
        "/static/%2e%2e/Cargo.toml",
        "/static/css/../../Cargo.toml",
        "/static/..%5cCargo.toml",
    ] {
        let (status, _, body) = send(&env.app, Method::GET, traversal, None, None, &[]).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "traversal must be refused: {traversal}"
        );
        assert!(
            !String::from_utf8_lossy(&body).contains("[package]"),
            "must not leak Cargo.toml"
        );
    }

    // 7. FastAPI's built-in /docs and /openapi.json remain disabled (404)
    for disabled in ["/docs", "/openapi.json"] {
        let (status, _, _) = send(&env.app, Method::GET, disabled, None, None, &[]).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{disabled} must be 404");
    }
}

/// `/i18n/{locale}.js`: serves `window.CP_I18N=...` with `text/javascript; charset=utf-8`,
/// `ETag`, `Cache-Control: no-cache`, 304 on `If-None-Match`, HEAD, and 404 `Unknown locale`
/// for unknown locales.
#[tokio::test]
async fn i18n_js_bundles_and_unknown_locale_fallback() {
    let env = setup(true);

    // 1. Known locale (en)
    let (status, headers, body) = send(&env.app, Method::GET, "/i18n/en.js", None, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "text/javascript; charset=utf-8"
    );
    assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
    let etag = headers[header::ETAG].to_str().unwrap().to_owned();
    let text = String::from_utf8(body).unwrap();
    assert!(text.starts_with("window.CP_I18N="));
    assert!(text.contains(r#""lang":"en""#));

    // 2. Second locale (es)
    let (status, _, body) = send(&env.app, Method::GET, "/i18n/es.js", None, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8(body).unwrap();
    assert!(text.contains(r#""lang":"es""#));

    // 3. 304 on If-None-Match
    let (status, _, body) = send(
        &env.app,
        Method::GET,
        "/i18n/en.js",
        None,
        None,
        &[("if-none-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());

    // 4. HEAD works
    let (status, headers, body) =
        send(&env.app, Method::HEAD, "/i18n/en.js", None, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "text/javascript; charset=utf-8"
    );
    assert!(body.is_empty());

    // 5. Unknown locale -> 404 plain text "Unknown locale"
    let (status, _, body) = send(
        &env.app,
        Method::GET,
        "/i18n/xx-INVALID.js",
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(String::from_utf8_lossy(&body), "Unknown locale");
}

/// `/api/openapi.json` and `/api/docs`: owner-only, `Cache-Control: no-store`,
/// OpenAPI 3.x JSON schema (excluding `/api/docs` and `/api/openapi.json`), and
/// server-rendered HTML docs page.
#[tokio::test]
async fn api_openapi_json_and_api_docs_match_3x() {
    let env = setup(true);

    // 1. /api/openapi.json auth refusals
    let (status, headers, _) =
        send(&env.app, Method::GET, "/api/openapi.json", None, None, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(headers[header::WWW_AUTHENTICATE], "Bearer");

    for (cookie, auth, label) in [
        (Some(env.viewer_cookie.as_str()), None, "viewer"),
        (Some(env.writer_cookie.as_str()), None, "writer"),
        (None, Some(format!("Bearer {READONLY_KEY}")), "reader"),
        (None, Some(format!("Bearer {FLEET_KEY}")), "fleet"),
    ] {
        let (status, _, _) = send(
            &env.app,
            Method::GET,
            "/api/openapi.json",
            cookie,
            auth.as_deref(),
            &[],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{label} on /api/openapi.json"
        );
    }

    // 2. /api/openapi.json succeeds for owner session AND admin Bearer
    for (cookie, auth, label) in [
        (Some(env.owner_cookie.as_str()), None, "owner-session"),
        (None, Some(format!("Bearer {ADMIN_KEY}")), "admin-bearer"),
    ] {
        let (status, headers, body) = send(
            &env.app,
            Method::GET,
            "/api/openapi.json",
            cookie,
            auth.as_deref(),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label} on /api/openapi.json");
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        let schema: Value = serde_json::from_slice(&body).unwrap();
        assert!(
            schema["openapi"]
                .as_str()
                .is_some_and(|v| v.starts_with("3.")),
            "OpenAPI 3.x version"
        );
        assert_eq!(schema["info"]["title"], "CashPilotClub");
        let paths = schema["paths"].as_object().unwrap();
        assert!(paths.len() > 100, "full 3.x OpenAPI path set");
        assert!(!paths.contains_key("/api/docs"));
        assert!(!paths.contains_key("/api/openapi.json"));
    }

    // 3. /api/docs succeeds for owner with Cache-Control: no-store and 3.x template markers
    let (status, headers, body) = send(
        &env.app,
        Method::GET,
        "/api/docs",
        Some(&env.owner_cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let html = String::from_utf8(body).unwrap();
    assert!(html.contains(r#"data-page="api-docs""#));
    assert!(html.contains(r#"href="/api/openapi.json""#));
    assert!(html.contains(r#"class="api-index""#));
    assert!(html.contains(r#"class="s-card api-group""#));
}

// Each child starts a fresh server process with its own image version.
#[tokio::test]
async fn runtime_version_matches_3x() {
    let Ok(case) = std::env::var("S5_VERSION_CASE") else {
        let mut failed = Vec::new();
        for value in [
            "4.0.1",
            "unset",
            "   ",
            " v4.0.1 ",
            "latest",
            "vv4.0.1",
            "4.0.1-rc1",
            "4.0",
        ] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", "runtime_version_matches_3x", "--nocapture"])
                .env("S5_VERSION_CASE", value);
            if value == "unset" {
                child.env_remove("CASHPILOT_VERSION");
            } else {
                child.env("CASHPILOT_VERSION", value);
            }
            if !child.status().unwrap().success() {
                failed.push(value);
            }
        }
        assert!(failed.is_empty(), "version cases: {failed:?}");
        return;
    };
    let (raw, display, release) = match case.as_str() {
        "unset" | "   " => ("dev", "dev", false),
        "4.0.1" => ("4.0.1", "v4.0.1", true),
        " v4.0.1 " => ("v4.0.1", "v4.0.1", true),
        "4.0.1-rc1" => ("4.0.1-rc1", "v4.0.1-rc1", true),
        "4.0" => ("4.0", "v4.0", true),
        other => (other, other, false),
    };
    let env = setup_router(true);
    for path in ["/login", "/settings", "/api/docs", "/fleet"] {
        let cookie = (path != "/login").then_some(env.owner_cookie.as_str());
        let (status, _, body) = send(&env.app, Method::GET, path, cookie, None, &[]).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let html = String::from_utf8(body).unwrap();
        assert!(
            html.contains(&format!("/i18n/en.js?v={display}\"")),
            "{path} {display}"
        );
        if path != "/login" {
            assert!(
                html.contains(&format!("CashPilot Club {display}</span>")),
                "{path} {display}"
            );
        }
        if path == "/fleet" {
            assert_eq!(html.contains("drumsergio/cashpilot-worker:4.0"), release);
        }
    }
    for (path, pointer) in [
        ("/api/version", "/version"),
        ("/api/openapi.json", "/info/version"),
    ] {
        let (status, _, body) = send(
            &env.app,
            Method::GET,
            path,
            Some(&env.owner_cookie),
            None,
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&body)
                .unwrap()
                .pointer(pointer)
                .and_then(Value::as_str),
            Some(raw),
            "{path}"
        );
    }
    for path in ["/static/favicon.svg", "/i18n/en.js"] {
        let (_, headers, _) = send(
            &env.app,
            Method::GET,
            &format!("{path}?v={display}"),
            None,
            None,
            &[],
        )
        .await;
        assert_eq!(
            headers
                .get(header::CACHE_CONTROL)
                .is_some_and(|v| v == "public, max-age=31536000, immutable"),
            release,
            "{path}"
        );
    }
}

/// Pages and API answers carry `no-store`; static files, bundles, health and version keep
/// their own caching, and a route's own header wins.
#[tokio::test]
async fn cache_headers_on_pages_api_answers_and_static_files() {
    let env = setup(true);
    let cache = async |path: &str, cookie: Option<&str>, auth: Option<&str>| {
        let (status, headers, _) = send(&env.app, Method::GET, path, cookie, auth, &[]).await;
        let values: Vec<_> = headers.get_all(header::CACHE_CONTROL).iter().collect();
        assert!(values.len() <= 1, "{path} {values:?}");
        (
            status,
            values.first().map(|v| v.to_str().unwrap().to_owned()),
        )
    };
    let no_store = Some("no-store".to_owned());
    let owner = Some(env.owner_cookie.as_str());
    let mut wrong = Vec::new();
    for path in [
        "/",
        "/setup",
        "/catalog",
        "/settings",
        "/payouts",
        "/activity",
        "/fleet",
        "/api/docs",
        "/api/mode",
        "/api/preferences",
        "/api/earnings/summary",
        "/api/workers",
    ] {
        let (status, value) = cache(path, owner, None).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        if value != no_store {
            wrong.push(format!("owner {path}: {value:?}"));
        }
    }
    let key = format!("Bearer {READONLY_KEY}");
    for (path, auth, want) in [
        ("/api/earnings/summary", Some(key.as_str()), StatusCode::OK),
        ("/api/mode", None, StatusCode::UNAUTHORIZED),
        ("/fleet", None, StatusCode::SEE_OTHER),
        ("/login", None, StatusCode::OK),
    ] {
        let (status, value) = cache(path, None, auth).await;
        assert_eq!(status, want, "{path}");
        if value != no_store {
            wrong.push(format!("{want} {path}: {value:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");

    for (path, want) in [
        ("/static/js/app.js", None),
        ("/static/js/session.js", None),
        ("/i18n/en.js", Some("no-cache")),
        ("/api/health", None),
        ("/api/version", None),
    ] {
        let (status, value) = cache(path, None, None).await;
        // The test server has no running scheduler, so health answers 503 here.
        assert_ne!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(value.as_deref(), want, "{path}");
    }
}

/// Behind a trusted proxy the prefix is stripped first, so the same rule applies.
#[tokio::test]
async fn cache_headers_behind_a_trusted_base_path() {
    let env = setup_behind(true, vec!["127.0.0.1/32".parse().unwrap()], false);
    let cookie = env
        .owner_cookie
        .replace("cashpilot_session=", "cashpilot_session_ingress=");
    for (path, want) in [
        ("/fleet", Some("no-store")),
        ("/api/mode", Some("no-store")),
        ("/static/js/app.js", None),
    ] {
        let peer = std::net::SocketAddr::from(([127, 0, 0, 1], 44444));
        let request = Request::builder()
            .uri(format!("/cash{path}"))
            .extension(axum::extract::ConnectInfo(peer))
            .header(header::HOST, "testserver")
            .header("x-forwarded-prefix", "/cash")
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap();
        let response = env.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let value = response.headers().get(header::CACHE_CONTROL);
        assert_eq!(value.map(|v| v.to_str().unwrap()), want, "{path}");
    }
}

/// A form that comes back with an error carries the header too.
#[tokio::test]
async fn cache_headers_on_forms_with_an_error() {
    let post = async |env: &TestEnv, path: &str, form: String| {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(header::HOST, "testserver")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form))
            .unwrap();
        let peer: std::net::SocketAddr = "127.0.0.1:40000".parse().unwrap();
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(peer));
        let response = env.app.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let body = to_bytes(body, 4 * 1024 * 1024).await.unwrap();
        let cache: Vec<_> = parts
            .headers
            .get_all(header::CACHE_CONTROL)
            .iter()
            .map(|v| v.to_str().unwrap().to_owned())
            .collect();
        (
            parts.status,
            cache,
            String::from_utf8(body.to_vec()).unwrap(),
        )
    };
    let typed = ["Typed", "Here", "987"].concat();

    let env = setup(false);
    let code = env
        .store
        .get_config("_setup_token")
        .unwrap()
        .expect("a server without users has a setup token");
    let form = format!(
        "setup_token={code}&username=alice&password={typed}&password_confirm={typed}-other"
    );
    let (status, cache, body) = post(&env, "/register", form).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains(&code), "the form keeps the setup token");
    assert!(!body.contains(&typed));
    assert_eq!(cache, ["no-store"]);

    let env = setup(true);
    let form = format!("username=alice&password={typed}");
    let (status, cache, body) = post(&env, "/login", form).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(!body.contains(&typed));
    assert_eq!(cache, ["no-store"]);
}

/// The line carries the admin key, so behind a TLS proxy it must name the address the
/// owner used. Anyone can send the headers, so without the setting they count for nothing.
#[tokio::test]
async fn the_curl_line_of_the_api_page_follows_a_trusted_proxy_only() {
    for (trusted, want) in [
        (false, "http://testserver/api/openapi.json"),
        (true, "https://cp.example.net/api/openapi.json"),
    ] {
        let env = setup_behind(true, Vec::new(), trusted);
        let (status, _, body) = send(
            &env.app,
            Method::GET,
            "/api/docs",
            Some(&env.owner_cookie),
            None,
            &[
                ("x-forwarded-proto", "https"),
                ("x-forwarded-host", "cp.example.net"),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let html = String::from_utf8(body).unwrap();
        assert!(html.contains(want), "{trusted}: {want}");
        assert_eq!(html.contains("cp.example.net"), trusted);
    }
}

#[tokio::test]
async fn the_service_list_answers_in_the_language_of_the_page() {
    let env = setup(true);
    let mut seen = Vec::new();
    for language in ["en", "es"] {
        let (status, _, body) = send(
            &env.app,
            Method::GET,
            "/api/services",
            Some(&env.owner_cookie),
            None,
            &[("accept-language", language)],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let services: Vec<Value> = serde_json::from_slice(&body).unwrap();
        let honeygain = services
            .into_iter()
            .find(|s| s["slug"] == "honeygain")
            .unwrap();
        seen.push(honeygain["description"].as_str().unwrap().to_owned());
    }
    assert!(
        seen[0].contains("Share your unused internet"),
        "{}",
        seen[0]
    );
    assert!(seen[1].contains("Comparte"), "{}", seen[1]);
}
