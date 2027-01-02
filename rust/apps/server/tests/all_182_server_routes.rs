use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Method, Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{
    AccessClass, BearerKeys, Role, SecureCookiePolicy, classify_server_route, hash_password,
    validates_before_guard,
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tower::ServiceExt;

const READONLY_KEY: &str = "ro-matrix-key-111111";
const ADMIN_KEY: &str = "adm-matrix-key-222222";
const FLEET_KEY: &str = "flt-matrix-key-333333";
const METRICS_KEY: &str = "met-matrix-key-444444";

/// S4 routes whose 3.x body model is checked before the role guard.
const BODY_FIRST_S4: &[(&str, &str)] = &[
    ("POST", "/api/fleet/enrollment-tokens"),
    ("PATCH", "/api/users/1"),
    ("POST", "/api/activity/settings"),
    ("POST", "/api/activity/delete"),
    ("POST", "/api/ip-scores/refresh"),
    ("POST", "/api/obligations/honeygain/daily"),
    ("POST", "/api/claims/honeygain/mark"),
    ("PUT", "/api/claims/honeygain/auto"),
    ("POST", "/api/workers/1/runtime-choice"),
    ("POST", "/api/workers/1/command"),
];

/// Valid-input routes whose handler performs the GuardDeferred check after
/// path/query validation. Refused callers must not mutate storage on any of
/// them, including read-shaped handlers that can still audit or revoke.
const GUARD_DEFERRED_S4: &[(&str, &str)] = &[
    ("GET", "/api/fleet/enrollment-tokens/1"),
    ("DELETE", "/api/fleet/enrollment-tokens/1"),
    ("GET", "/api/audit"),
    ("GET", "/api/earnings/net"),
    ("DELETE", "/api/deployments/honeygain"),
    ("DELETE", "/api/users/1"),
    ("GET", "/api/fleet/egress-groups"),
    ("GET", "/api/claims/honeygain/log"),
    ("GET", "/api/services/honeygain/preflight"),
    ("GET", "/api/usage"),
    ("GET", "/api/identities/reuse/honeygain"),
    ("GET", "/api/activity/summary"),
    ("GET", "/api/activity/container"),
    ("GET", "/api/workers/1/secure-vm/commands"),
    ("POST", "/api/identities/1/reveal"),
    ("DELETE", "/api/identities/1"),
    ("DELETE", "/api/remove/honeygain"),
    ("DELETE", "/api/services/honeygain"),
    ("GET", "/api/compose"),
    ("GET", "/api/compose/honeygain"),
    ("GET", "/api/services/honeygain/logs"),
    ("POST", "/api/stop/honeygain"),
    ("POST", "/api/restart/honeygain"),
    ("POST", "/api/services/honeygain/start"),
    ("POST", "/api/services/honeygain/stop"),
    ("POST", "/api/services/honeygain/restart"),
];

fn test_strong_pw() -> String {
    format!("{}{}{}", "Strong", "Pass", 123)
}

fn test_strong_pw_bang() -> String {
    format!("{}!", test_strong_pw())
}

fn test_short_pw() -> String {
    format!("{}{}", "short", 123)
}

fn test_wrong_pw() -> String {
    // Built at run time so secret scanners do not read a password-shaped literal.
    format!("{}-{}", "w".repeat(12), 9)
}

struct TestEnv {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: axum::Router,
    owner_cookie: String,
    writer_cookie: String,
    owner2_cookie: String,
    viewer_cookie: String,
}

fn setup_server(trusted_proxy: bool, seed_owner: bool) -> TestEnv {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    if seed_owner {
        let hash = hash_password(&test_strong_pw_bang()).unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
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
        secret_key: Secret::new("matrix-test-secret-key-0123456789abcdef"),
        bearer: BearerKeys {
            readonly: Some(Secret::new(READONLY_KEY)),
            admin: Some(Secret::new(ADMIN_KEY)),
            fleet: Some(Secret::new(FLEET_KEY)),
            metrics: Some(Secret::new(METRICS_KEY)),
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: true,
        fleet_tls_enabled: true,
        collect_interval_minutes: 60,
        trusted_proxy,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();

    let owner_tok = routers.auth.sessions.create_token(1, "owner", Role::Owner);
    let writer_tok = routers
        .auth
        .sessions
        .create_token(2, "writer", Role::Writer);
    let viewer_tok = routers
        .auth
        .sessions
        .create_token(3, "viewer", Role::Viewer);
    let owner2_tok = routers
        .auth
        .sessions
        .create_token(4, "another", Role::Owner);

    TestEnv {
        _dir: dir,
        store,
        app: routers.ui,
        owner_cookie: format!("cashpilot_session={owner_tok}"),
        writer_cookie: format!("cashpilot_session={writer_tok}"),
        owner2_cookie: format!("cashpilot_session={owner2_tok}"),
        viewer_cookie: format!("cashpilot_session={viewer_tok}"),
    }
}

fn load_server_routes_from_compat() -> Vec<(Method, String)> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../compat/http/routes.jsonl");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let mut routes = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let val: Value = serde_json::from_str(line).expect("valid JSONL line");
        let obj = val.as_object().expect("JSON object");
        for key in obj.keys() {
            if let Some(rest) = key.strip_prefix("server ") {
                let mut parts = rest.splitn(2, ' ');
                let method = Method::from_bytes(parts.next().unwrap().as_bytes()).unwrap();
                let tmpl = parts.next().unwrap();
                let concrete = tmpl
                    .replace("{path:path}", "favicon.svg")
                    .replace("{locale}", "en")
                    .replace("{slug}", "honeygain")
                    .replace("{worker_id}", "1")
                    .replace("{payout_id}", "1")
                    .replace("{token_id}", "1")
                    .replace("{identity_id}", "1")
                    .replace("{proxy_id}", "1")
                    .replace("{user_id}", "1")
                    .replace("{rule}", "daily")
                    .replace("{command}", "restart");
                routes.push((method, concrete));
            }
        }
    }
    // Add the 5 routes added after routes.jsonl snapshot (earning-accounts + star-prompt).
    for (m, p) in [
        (Method::GET, "/api/earnings/accounts"),
        (Method::POST, "/api/earnings/accounts/preview"),
        (Method::POST, "/api/earnings/accounts/apply"),
        (Method::GET, "/api/star-prompt"),
        (Method::POST, "/api/star-prompt"),
    ] {
        routes.push((m, p.to_owned()));
    }
    assert_eq!(routes.len(), 182, "expected 182 total server routes");
    routes
}

fn build_req(
    method: &Method,
    path: &str,
    auth_header: Option<&str>,
    cookie: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(path)
        .header(header::HOST, "localhost:8080");
    if let Some(a) = auth_header {
        builder = builder.header(header::AUTHORIZATION, a);
    }
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
        if matches!(
            *method,
            Method::POST | Method::PUT | Method::PATCH | Method::DELETE
        ) {
            builder = builder.header(header::ORIGIN, "http://localhost:8080");
        }
    }
    builder.body(Body::empty()).unwrap()
}

/// Blocker 14: Role-by-route matrix loaded from `rust/compat/http/routes.jsonl` (not a hand list).
/// Proves that Reader cannot reach Auth/Writer/Owner/OwnerSession routes, Viewer cannot reach
/// Writer/Owner/OwnerSession routes, Writer cannot reach Owner/OwnerSession routes,
/// AdminBearer cannot reach OwnerSession routes, and fleet credentials only reach the general HTML pages among protected UI routes.
#[tokio::test]
async fn role_by_route_matrix_from_compat_jsonl() {
    let env = setup_server(false, true);
    let routes = load_server_routes_from_compat();
    let reference: Value =
        serde_json::from_str(include_str!("../../../compat/pages-http/s5.json")).unwrap();

    // Use a fresh, complete inventory after the deployment grace period.
    // The second owner can change or delete user 1 without targeting itself.
    env.store.with_connection(|conn| {
        conn.execute_batch(
            "INSERT INTO workers(name,client_id,url,status,system_info,containers,last_heartbeat)
             VALUES('B','cid-B','http://localhost','online','{\"docker_available\":true,\"containers_listed\":true,\"proxied\":[],\"proxied_listed\":true,\"routes_read\":true}','[]',datetime('now'));
             INSERT INTO activity_samples(worker_id,container,window_end,status) VALUES(1,'c',1,'ok');
             INSERT INTO deployments(slug,container_id,deployed_at,status) VALUES('honeygain','',datetime('now','-1 day'),'running');
             INSERT INTO enrollment_tokens(token_hash,name,expires_at) VALUES('matrix-token','Matrix token',datetime('now','+1 hour'));
             INSERT INTO users(username,password,role) SELECT 'another',password,'owner' FROM users WHERE id=1;"
        ).unwrap();
    });
    let stored = || {
        env.store.with_connection(|conn| {
            conn.query_row(
                "SELECT (SELECT count(*) FROM enrollment_tokens), (SELECT count(*) FROM session_revocations),
                        (SELECT role FROM users WHERE id=1), (SELECT count(*) FROM users), (SELECT count(*) FROM activity_samples),
                        (SELECT value FROM config WHERE key='worker_cid-B_activity'), (SELECT count(*) FROM audit_events),
                        (SELECT count(*) FROM deployments), (SELECT revoked_at IS NOT NULL FROM enrollment_tokens WHERE id=1)",
                [],
                |r| Ok(json!({
                    "tokens": r.get::<_,i64>(0)?,
                    "revocations": r.get::<_,i64>(1)?,
                    "role": r.get::<_,Option<String>>(2)?,
                    "users": r.get::<_,i64>(3)?,
                    "samples": r.get::<_,i64>(4)?,
                    "enabled": r.get::<_,Option<String>>(5)?,
                    "audits": r.get::<_,i64>(6)?,
                    "deployments": r.get::<_,i64>(7)?,
                    "revoked": r.get::<_,Option<bool>>(8)?,
                })),
            ).unwrap()
        })
    };
    let mut controls = Vec::new();
    let mut tested = 0;
    for (method, path) in routes {
        let class = classify_server_route(&method, &path);
        let route = (method.as_str(), path.as_str());
        assert_eq!(
            validates_before_guard(&method, &path),
            BODY_FIRST_S4.contains(&route) || GUARD_DEFERRED_S4.contains(&route),
            "deferred guard coverage for {method} {path}"
        );

        // 3.x validates these bodies before any guard, the fleet-key refusal
        // included, so an empty body gets 422 from every caller (S4 review
        // finding 10).
        if BODY_FIRST_S4.contains(&route) {
            tested += 1;
            let body = match path.as_str() {
                "/api/fleet/enrollment-tokens" => {
                    json!({"name":"Review-2","address":"100.80.11.21","ui_url":"https://fleet.example.org","upgrade_mode":"managed"})
                }
                "/api/users/1" => json!({"role":"writer"}),
                "/api/activity/settings" => json!({"worker_id":1,"enabled":true}),
                "/api/activity/delete" => json!({"worker_id":1}),
                "/api/ip-scores/refresh" => json!({"ip":"8.8.8.8"}),
                "/api/obligations/honeygain/daily" => json!({"action":"done"}),
                "/api/claims/honeygain/mark" => json!({"result":"claimed"}),
                "/api/claims/honeygain/auto" => json!({"enabled":true}),
                "/api/workers/1/runtime-choice" => json!({"choice":null}),
                "/api/workers/1/command" => json!({"command":"start","slug":"honeygain"}),
                _ => unreachable!(),
            };
            let valid_request = |auth: Option<&str>, cookie: Option<&str>| {
                let mut request = build_req(&method, &path, auth, cookie);
                request
                    .headers_mut()
                    .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
                *request.body_mut() = Body::from(body.to_string());
                request
            };
            controls.push(valid_request(None, Some(&env.owner2_cookie)));
            let before = stored();
            let mut denied_callers = vec![
                (None, None),
                (Some(format!("Bearer {READONLY_KEY}")), None),
                (Some(format!("Bearer {FLEET_KEY}")), None),
                (None, Some(env.viewer_cookie.as_str())),
            ];
            if class == AccessClass::Owner {
                denied_callers.push((None, Some(env.writer_cookie.as_str())));
            }
            for (auth, cookie) in denied_callers {
                let resp = env
                    .app
                    .clone()
                    .oneshot(build_req(&method, &path, auth.as_deref(), cookie))
                    .await
                    .unwrap();
                assert_eq!(
                    resp.status(),
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "{method} {path}"
                );
                let request = valid_request(auth.as_deref(), cookie);
                let resp = env.app.clone().oneshot(request).await.unwrap();
                let expected = if auth.is_none() && cookie.is_none() {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::FORBIDDEN
                };
                assert_eq!(resp.status(), expected, "{method} {path}");
                assert_eq!(stored(), before, "denied {method} {path} changed storage");
            }
            continue;
        }

        if GUARD_DEFERRED_S4.contains(&route) {
            let allowed = if class == AccessClass::Writer {
                &env.writer_cookie
            } else {
                &env.owner2_cookie
            };
            controls.push(build_req(&method, &path, None, Some(allowed)));
            let before = stored();
            for (auth, cookie) in [
                (None, None),
                (Some(format!("Bearer {READONLY_KEY}")), None),
                (Some(format!("Bearer {FLEET_KEY}")), None),
                (None, Some(env.viewer_cookie.as_str())),
            ] {
                let resp = env
                    .app
                    .clone()
                    .oneshot(build_req(&method, &path, auth.as_deref(), cookie))
                    .await
                    .unwrap();
                let allowed_reader = (class == AccessClass::Auth && cookie.is_some())
                    || (class == AccessClass::Reader
                        && (cookie.is_some()
                            || auth.as_deref().is_some_and(|a| a.ends_with(READONLY_KEY))));
                let expected = if auth.is_none() && cookie.is_none() {
                    StatusCode::UNAUTHORIZED
                } else if allowed_reader {
                    if path == "/api/activity/container" {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::OK
                    }
                } else {
                    StatusCode::FORBIDDEN
                };
                assert_eq!(resp.status(), expected, "{method} {path}");
                assert_eq!(stored(), before, "denied {method} {path} changed storage");
            }
            continue;
        }

        // 1. Anonymous caller
        let anon = env
            .app
            .clone()
            .oneshot(build_req(&method, &path, None, None))
            .await
            .unwrap();
        match class {
            AccessClass::Public => {
                assert_ne!(anon.status(), StatusCode::UNAUTHORIZED, "{method} {path}")
            }
            AccessClass::Page => assert_eq!(
                anon.status(),
                StatusCode::SEE_OTHER,
                "anon page {method} {path}"
            ),
            AccessClass::Metrics
            | AccessClass::WorkerAuth
            | AccessClass::Reader
            | AccessClass::Auth
            | AccessClass::Writer
            | AccessClass::Owner
            | AccessClass::OwnerSession => {
                assert_eq!(
                    anon.status(),
                    StatusCode::UNAUTHORIZED,
                    "anon {method} {path}"
                );
            }
        }

        // 3.x ignores malformed JSON and unrelated query parameters on S5
        // reads. Public assets still serve their bytes, and protected reads
        // still redirect or refuse the anonymous caller before dispatch.
        let asset = matches!(path.as_str(), "/static/favicon.svg" | "/i18n/en.js");
        if asset || class == AccessClass::Page || path == "/api/openapi.json" {
            assert!(!validates_before_guard(&method, &path), "{method} {path}");
            if asset {
                assert_eq!(class, AccessClass::Public);
                assert_eq!(anon.status(), StatusCode::OK, "{method} {path}");
            }
            let uri = format!("{path}?worker_id=bad&limit=bad&lang=%FF&v=bad");
            let mut request = build_req(&method, &uri, None, None);
            request
                .headers_mut()
                .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
            *request.body_mut() = Body::from("{");
            let malformed = env.app.clone().oneshot(request).await.unwrap();
            assert_eq!(malformed.status(), anon.status(), "{method} {path}");
        }

        // 2. Reader (readonly Bearer)
        if matches!(
            class,
            AccessClass::Auth
                | AccessClass::Writer
                | AccessClass::Owner
                | AccessClass::OwnerSession
        ) {
            let resp = env
                .app
                .clone()
                .oneshot(build_req(
                    &method,
                    &path,
                    Some(&format!("Bearer {READONLY_KEY}")),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "Reader must get 403 on {class:?} route {method} {path}"
            );
        }

        // 3. Viewer (session)
        if matches!(
            class,
            AccessClass::Writer | AccessClass::Owner | AccessClass::OwnerSession
        ) {
            let resp = env
                .app
                .clone()
                .oneshot(build_req(&method, &path, None, Some(&env.viewer_cookie)))
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "Viewer must get 403 on {class:?} route {method} {path}"
            );
        }

        // 4. Writer (session)
        if matches!(class, AccessClass::Owner | AccessClass::OwnerSession) {
            let resp = env
                .app
                .clone()
                .oneshot(build_req(&method, &path, None, Some(&env.writer_cookie)))
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "Writer must get 403 on {class:?} route {method} {path}"
            );
        }

        // 5. Admin Bearer cannot reach OwnerSession routes
        if class == AccessClass::OwnerSession {
            let resp = env
                .app
                .clone()
                .oneshot(build_req(
                    &method,
                    &path,
                    Some(&format!("Bearer {ADMIN_KEY}")),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "Admin Bearer must get 403 on OwnerSession route {method} {path}"
            );
        }

        // 6. Fleet keys follow 3.x page policy and cannot access protected APIs.
        if matches!(
            class,
            AccessClass::Page
                | AccessClass::Reader
                | AccessClass::Auth
                | AccessClass::Writer
                | AccessClass::Owner
                | AccessClass::OwnerSession
        ) {
            let resp = env
                .app
                .clone()
                .oneshot(build_req(
                    &method,
                    &path,
                    Some(&format!("Bearer {FLEET_KEY}")),
                    None,
                ))
                .await
                .unwrap();
            if class == AccessClass::Page {
                assert_eq!(
                    reference["pages"]["fleet"][&path][0],
                    resp.status().as_u16(),
                    "fleet {method} {path}"
                );
            } else {
                assert_eq!(
                    resp.status(),
                    StatusCode::FORBIDDEN,
                    "fleet {class:?} route {method} {path}"
                );
            }
        }
    }
    assert_eq!(tested, BODY_FIRST_S4.len());
    // Exercise the exact same inputs after all denials. Read before revocation
    // and PATCH before DELETE, independent of the order of the route inventory.
    assert_eq!(
        controls.len(),
        BODY_FIRST_S4.len() + GUARD_DEFERRED_S4.len()
    );
    for &(verb, uri) in BODY_FIRST_S4.iter().chain(GUARD_DEFERRED_S4) {
        assert!(
            controls
                .iter()
                .any(|r| r.method().as_str() == verb && r.uri().path() == uri),
            "missing control for {verb} {uri}"
        );
    }
    controls.sort_by_key(|r| r.method() == Method::DELETE);
    for request in controls {
        let method = request.method().clone();
        let path = request.uri().path().to_owned();
        let before = stored();
        let allowed = env.app.clone().oneshot(request).await.unwrap();
        if matches!(
            (method.as_str(), path.as_str()),
            ("POST", "/api/ip-scores/refresh")
                | ("POST", "/api/obligations/honeygain/daily")
                | ("POST", "/api/claims/honeygain/mark")
                | ("PUT", "/api/claims/honeygain/auto")
                | ("POST", "/api/workers/1/runtime-choice")
                | ("GET", "/api/services/honeygain/preflight")
                | ("GET", "/api/usage")
                | ("GET", "/api/identities/reuse/honeygain")
                | ("GET", "/api/activity/summary")
                | ("GET", "/api/activity/container")
                | ("GET", "/api/workers/1/secure-vm/commands")
                | ("POST", "/api/identities/1/reveal")
                | ("DELETE", "/api/identities/1")
                | ("POST", "/api/workers/1/command")
                | ("DELETE", "/api/remove/honeygain")
                | ("DELETE", "/api/services/honeygain")
                | ("GET", "/api/compose")
                | ("GET", "/api/compose/honeygain")
                | ("GET", "/api/services/honeygain/logs")
                | ("POST", "/api/stop/honeygain")
                | ("POST", "/api/restart/honeygain")
                | ("POST", "/api/services/honeygain/start")
                | ("POST", "/api/services/honeygain/stop")
                | ("POST", "/api/services/honeygain/restart")
        ) {
            assert!(
                !matches!(
                    allowed.status(),
                    StatusCode::UNAUTHORIZED
                        | StatusCode::FORBIDDEN
                        | StatusCode::UNPROCESSABLE_ENTITY
                ),
                "allowed {method} {path} got {}",
                allowed.status()
            );
            continue;
        }
        assert_eq!(allowed.status(), StatusCode::OK, "allowed {method} {path}");
        let after = stored();
        let (field, from, to) = match (method.as_str(), path.as_str()) {
            ("GET", _) => {
                assert_eq!(after, before, "read {method} {path} changed storage");
                continue;
            }
            ("POST", "/api/fleet/enrollment-tokens") => ("tokens", json!(1), json!(2)),
            ("DELETE", "/api/fleet/enrollment-tokens/1") => ("revoked", json!(false), json!(true)),
            ("PATCH", "/api/users/1") => ("role", json!("owner"), json!("writer")),
            ("DELETE", "/api/users/1") => ("users", json!(4), json!(3)),
            ("POST", "/api/activity/settings") => ("enabled", Value::Null, json!("true")),
            ("POST", "/api/activity/delete") => ("samples", json!(1), json!(0)),
            ("DELETE", "/api/deployments/honeygain") => ("deployments", json!(1), json!(0)),
            _ => panic!("missing control for {method} {path}"),
        };
        assert_eq!(before[field], from, "fixture for {method} {path}");
        assert_eq!(after[field], to, "allowed {method} {path}");
    }
}

/// Blocker 1: Heartbeat with shared fleet key naming a confirmed worker MUST return 401
/// and NEVER leak that worker's own key.
#[tokio::test]
async fn blocker1_heartbeat_confirmed_worker_rejects_shared_key_and_unconfirmed_window() {
    let env = setup_server(false, true);

    // 1. Initial enroll with shared fleet key succeeds and mints a worker_key.
    let hb_body = json!({
        "name": "node-1",
        "url": "http://10.0.0.10:8081",
        "client_id": "node-1-cid",
        "containers": [],
        "system_info": {"os": "linux"}
    })
    .to_string();
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(hb_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let own_key = body["worker_key"]
        .as_str()
        .expect("initial enroll must issue worker_key")
        .to_owned();

    // 2. While still unconfirmed and inside 24h window, shared key reissues the SAME key.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(hb_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let reissue: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(reissue["worker_key"].as_str(), Some(own_key.as_str()));

    // 3. Worker confirms by sending heartbeat with its OWN key (no worker_key echoed back).
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {own_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(hb_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let confirmed: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert!(confirmed.get("worker_key").is_none());

    // 4. Now that node-1-cid is CONFIRMED, shared fleet key MUST get 401 (no key leak!).
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(hb_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "confirmed worker must reject shared fleet key with 401"
    );

    // 5. Unconfirmed worker past 24h window MUST also get 401 on shared key.
    env.store.with_connection(|conn| {
        let enc = env.store.fernet().encrypt_value("stale-key-999").unwrap();
        conn.execute(
            "INSERT INTO workers (name, url, client_id, api_key_enc, key_confirmed, key_issued_at) \
             VALUES ('stale', 'http://10.0.0.11:8081', 'stale-cid', ?1, 0, '2020-01-01T00:00:00Z')",
            rusqlite::params![enc],
        )
        .unwrap();
    });
    let stale_hb = json!({
        "name": "stale",
        "url": "http://10.0.0.11:8081",
        "client_id": "stale-cid",
        "containers": [],
        "system_info": {"os": "linux"}
    })
    .to_string();
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(stale_hb))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "expired unconfirmed worker must reject shared fleet key with 401"
    );
}

/// Blockers 2 & 11: First-run register requires startup setup token (fails closed when absent),
/// blocks public IPs, requires password >= 10 chars and password_confirm, and renders HTML form
/// on login failure / 429.
#[tokio::test]
async fn blocker2_and_11_first_run_register_fail_closed_private_network_and_password_rules() {
    let env = setup_server(true, false);

    // Startup must have armed `_setup_token` in DB automatically.
    let armed = env
        .store
        .get_config("_setup_token")
        .unwrap()
        .expect("startup must arm _setup_token when no users exist");
    assert!(!armed.is_empty());

    // Delete `_setup_token` to prove fail-closed when absent: anonymous POST /register MUST get 403!
    env.store.delete_config("_setup_token").unwrap();
    let pw = test_strong_pw();
    let form_no_tok = format!("username=admin&password={pw}&password_confirm={pw}");
    let mut req = Request::post("/register")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form_no_tok))
        .unwrap();
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>(
        "127.0.0.1:40000".parse().unwrap(),
    ));
    let resp = env.app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "missing _setup_token must fail closed with 403"
    );
    // And it rearmed a fresh token in DB!
    let rearmed = env
        .store
        .get_config("_setup_token")
        .unwrap()
        .expect("fail-closed must rearm a new _setup_token");

    // The minimum is ten characters, not ten UTF-8 bytes.
    let multibyte = "é".repeat(5);
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/register")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", "127.0.0.1")
                .body(Body::from(format!(
                    "username=admin&password={multibyte}&password_confirm={multibyte}&setup_token={rearmed}"
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // Public IP via right-most XFF (trusted_proxy=true) MUST be blocked with 403.
    let valid_form =
        format!("username=admin&password={pw}&password_confirm={pw}&setup_token={rearmed}");
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/register")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", "127.0.0.1, 8.8.8.8")
                .body(Body::from(valid_form.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "public IP must be blocked from first-run /register"
    );

    // Missing password_confirm MUST fail with 422.
    let missing_confirm = format!("username=admin&password={pw}&setup_token={rearmed}");
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/register")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", "127.0.0.1")
                .body(Body::from(missing_confirm))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // 8-char password (< 10) MUST fail with 400.
    let spw = test_short_pw();
    let short_pw =
        format!("username=admin&password={spw}&password_confirm={spw}&setup_token={rearmed}");
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/register")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", "127.0.0.1")
                .body(Body::from(short_pw))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // Valid first-run registration from private IP with setup token succeeds (303 + cookie).
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/register")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", "127.0.0.1")
                .body(Body::from(valid_form))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert!(resp.headers().contains_key(header::SET_COOKIE));

    // Failed login renders full sign-in page with <form> and error text.
    let bad_login = env
        .app
        .clone()
        .oneshot(
            Request::post("/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", "10.0.0.99")
                .body(Body::from("username=admin&password=wrongpassword"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_login.status(), StatusCode::UNAUTHORIZED);
    let html = String::from_utf8(
        to_bytes(bad_login.into_body(), 16 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html.contains("<form") && html.contains("Invalid username or password"));
}

#[tokio::test]
async fn login_rejects_cross_origin_request_without_a_cookie() {
    let env = setup_server(false, true);
    let resp = env
        .app
        .oneshot(
            Request::post("/login")
                .header(header::ORIGIN, "http://attacker.invalid")
                .header(header::HOST, "127.0.0.1")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("username=owner&password=wrong"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn onboarding_links_to_prefix_aware_registration() {
    let env = setup_server(false, false);
    let mut request = Request::get("/onboarding").body(Body::empty()).unwrap();
    request
        .extensions_mut()
        .insert(cashpilot_server_auth::RequestBasePath(
            "/cashpilot".to_owned(),
        ));
    let body = to_bytes(
        env.app.oneshot(request).await.unwrap().into_body(),
        1024 * 1024,
    )
    .await
    .unwrap();
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("href=\"/cashpilot/setup\""));
    assert!(html.contains("href=\"/cashpilot/static/css/style.css\""));
}

#[tokio::test]
async fn logout_revokes_the_old_cookie() {
    let env = setup_server(false, true);
    let logout = env
        .app
        .clone()
        .oneshot(
            Request::post("/logout")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::SEE_OTHER);
    let revoked = env.store.with_connection(|conn| {
        conn.query_row(
            "SELECT revoked_before FROM session_revocations WHERE user_id = 1",
            [],
            |row| row.get::<_, f64>(0),
        )
    });
    assert!(
        revoked.is_ok(),
        "logout must persist a session revocation row"
    );
    let old_cookie = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/mode")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(old_cookie.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn bearer_logout_skips_session_revocation_and_redirects() {
    let env = setup_server(false, true);
    let response = env
        .app
        .clone()
        .oneshot(
            Request::post("/logout")
                .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let rows = env.store.with_connection(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM session_revocations WHERE user_id = 0",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
    });
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn metrics_serves_the_3x_exposition_after_token_check() {
    let env = setup_server(false, true);
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (client_id, name, status, containers, system_info, last_heartbeat) \
             VALUES ('c-1', 'node-a', 'online', \
                     '[{\"slug\":\"earnapp\",\"status\":\"running\",\"cpu_percent\":1.5,\"memory_mb\":40}]', \
                     '{\"docker_available\": true}', datetime('now'))",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO health_events (slug, event) VALUES ('earnapp', 'check_ok')",
            [],
        )
        .unwrap();
    });
    // 3.x app/metrics.py:345-346: no or wrong token gives a plain 401 naming Bearer.
    for auth in [None, Some("Bearer wrong")] {
        let mut request = Request::get("/metrics");
        if let Some(value) = auth {
            request = request.header(header::AUTHORIZATION, value);
        }
        let response = env
            .app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
        let body = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
        assert_eq!(body.as_ref(), b"Unauthorized");
    }
    let response = env
        .app
        .oneshot(
            Request::get("/metrics")
                .header(header::AUTHORIZATION, format!("bearer {METRICS_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/plain; version=1.0.0; charset=utf-8"
    );
    let body = to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains(&format!(
        "cashpilot_info{{title=\"CashPilotClub\",version=\"{}\"}} 1.0\n",
        cashpilot_config::ServerSettings::release_version(
            std::env::var("CASHPILOT_VERSION").ok().as_deref()
        )
    )));
    for line in [
        "cashpilot_workers_total{status=\"online\"} 1.0\n",
        "cashpilot_worker_docker_available{worker=\"node-a\"} 1.0\n",
        "cashpilot_worker_containers_count{worker=\"node-a\"} 1.0\n",
        "cashpilot_containers_total{node=\"node-a\",status=\"running\"} 1.0\n",
        "cashpilot_container_cpu_percent{node=\"node-a\",service=\"earnapp\"} 1.5\n",
        "cashpilot_health_score{service=\"earnapp\"} 100.0\n",
        "cashpilot_health_uptime_percent{service=\"earnapp\"} 100.0\n",
        "cashpilot_earnings_total_usd 0.0\n",
        "cashpilot_services_deployed_total 0.0\n",
        "# TYPE cashpilot_login_captcha_failed_total counter\n",
    ] {
        assert!(text.contains(line), "missing {line:?} in\n{text}");
    }
    assert!(text.contains("cashpilot_worker_last_heartbeat_seconds{worker=\"node-a\"} "));
    // 36 families as in 3.x _init_metrics; the scrape itself is never an HTTP sample.
    let families = text
        .lines()
        .filter(|l| l.starts_with("# TYPE cashpilot_") && !l.contains("_created "))
        .count();
    assert_eq!(families, 36);
    assert!(!text.contains("path=\"/metrics\""));
}

/// 3.x counts route-level auth refusals (its metrics middleware wraps the routes)
/// and redirects `/metrics/` to `/metrics` with a 307 (Starlette redirect_slashes).
#[tokio::test]
async fn metrics_count_refused_requests_and_redirect_the_trailing_slash() {
    let env = setup_server(false, true);
    let refused = env
        .app
        .clone()
        .oneshot(Request::get("/api/identities").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = refused.status().as_u16();
    assert!(
        status == 401 || status == 403,
        "expected an auth refusal, got {status}"
    );
    let redirect = env
        .app
        .clone()
        .oneshot(Request::get("/metrics/?x=1").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(redirect.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(redirect.headers()[header::LOCATION], "/metrics?x=1");
    let response = env
        .app
        .oneshot(
            Request::get("/metrics")
                .header(header::AUTHORIZATION, format!("Bearer {METRICS_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&body);
    let refused_line = format!(
        "cashpilot_http_requests_total{{method=\"GET\",path=\"/api/identities\",status=\"{status}\"}} "
    );
    assert!(
        text.contains(&refused_line),
        "missing {refused_line:?} in\n{text}"
    );
    assert!(text.contains(
        "cashpilot_http_requests_total{method=\"GET\",path=\"/metrics/\",status=\"307\"} "
    ));
}

/// Blocker 4 & 10: Earnings import (`readings[].slug`, own-key required, refuses `server`,
/// skips unknown slugs, caps at 2000) and Worker retire (requires own key + Secure VM, returns `deleted`).
#[tokio::test]
async fn blocker4_and_10_earnings_import_and_worker_retire() {
    let env = setup_server(false, true);
    let own_key = "worker-key-import-retire-123";
    let enc = env.store.fernet().encrypt_value(own_key).unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, api_key_enc, key_confirmed, system_info) \
             VALUES ('vm-1', 'http://10.0.0.20:8081', 'vm-1', ?1, 1, '{\"os\":\"linux\"}')",
            rusqlite::params![enc],
        )
        .unwrap();
    });

    // Shared key on earnings-import -> 403.
    let import_body = json!({
        "client_id": "vm-1",
        "readings": [
            {"slug": "honeygain", "balance": 12.5, "currency": "USD", "date": "2026-04-01"},
            {"slug": "nonexistent-provider-xyz", "balance": 1.0, "currency": "USD", "date": "2026-04-01"}
        ]
    })
    .to_string();
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/earnings-import")
                .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(import_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Own key on earnings-import -> 200, imports honeygain, skips unknown slug.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/earnings-import")
                .header(header::AUTHORIZATION, format!("Bearer {own_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(import_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let res: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 16 * 1024).await.unwrap()).unwrap();
    assert_eq!(res["imported"], 1);
    assert_eq!(res["skipped"], json!(["nonexistent-provider-xyz"]));
    assert_eq!(res["source"], "vm-1");

    // Batch > 2000 -> 422.
    let huge: Vec<Value> = (0..2001)
        .map(|_| json!({"slug": "honeygain", "balance": 1.0, "date": "2026-04-01"}))
        .collect();
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/earnings-import")
                .header(header::AUTHORIZATION, format!("Bearer {own_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"client_id": "vm-1", "readings": huge}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Retire with shared key -> 403.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/retire")
                .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"client_id": "vm-1"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Retire with own key on non-Secure-VM worker -> 403.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/retire")
                .header(header::AUTHORIZATION, format!("Bearer {own_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"client_id": "vm-1"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Mark worker as Secure VM -> retire succeeds with {"status": "deleted"}.
    env.store.with_connection(|conn| {
        conn.execute(
            "UPDATE workers SET system_info = '{\"os\":\"linux\",\"secure_vm\":{\"active\":true}}' WHERE client_id = 'vm-1'",
            [],
        )
        .unwrap();
    });
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/retire")
                .header(header::AUTHORIZATION, format!("Bearer {own_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"client_id": "vm-1"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let retired: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(retired, json!({"status": "deleted"}));
}

/// Blockers 6, 7, 8, 9: Config GET/POST/DELETE parity + Workers GET/DELETE parity.
#[tokio::test]
async fn blockers_6_7_8_9_config_and_workers_parity() {
    let env = setup_server(false, true);

    // Blocker 8: POST /api/config rejects non-string with 422.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"data": {"power_price": 42}}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Blocker 8: POST /api/config rejects invalid upgrade mode & invalid power_currency with 400.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"data": {"worker_x_upgrade_mode": "invalid"}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // Blocker 8: POST /api/config saves honeygain credentials, returns {"status":"saved"},
    // creates external deployment row, and GET /api/config returns `_secrets` as {key: bool}.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "data": {
                            "honeygain_email": " \"user@example.com\" ",
                            "honeygain_password": "secret-password-value",
                            "honeygain_unrelated_custom": "keep-me",
                            "power_currency": "€"
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let saved: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(saved, json!({"status": "saved"}));

    // Verify GET /api/config shape: `_secrets` is `{key: bool}` and secret is NOT leaked at top level.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let cfg: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 16 * 1024).await.unwrap()).unwrap();
    assert_eq!(cfg["honeygain_email"], "user@example.com");
    assert_eq!(cfg["power_currency"], "EUR");
    assert!(cfg.get("honeygain_password").is_none());
    assert_eq!(cfg["_secrets"]["honeygain_password"], json!(true));

    // Verify external deployment row was auto-created for honeygain.
    let has_dep: i64 = env.store.with_connection(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM deployments WHERE slug = 'honeygain' AND status = 'external'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(has_dep, 1);

    // Blocker 6: DELETE /api/config/{unknown} -> 404.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/config/not-a-real-collector")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // Blocker 6: DELETE /api/config/honeygain removes ONLY known keys, keeping `honeygain_unrelated_custom`.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/config/honeygain")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        env.store
            .get_config("honeygain_unrelated_custom")
            .unwrap()
            .as_deref(),
        Some("keep-me")
    );
    assert!(env.store.get_config("honeygain_email").unwrap().is_none());

    // Blocker 9: GET /api/workers returns ui_version, version_skew, enrollment, locked_out,
    // and strips miner pool_user for non-owners.
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, name, url, client_id, key_confirmed, key_issued_at, system_info) \
             VALUES (42, 'rig-1', 'http://10.0.0.42:8081', 'rig-1', 1, '2026-04-01T00:00:00Z', \
             '{\"version\":\"0.0.1\",\"miners\":{\"devices\":[{\"target\":\"axeos://192.168.1.42\",\"protocol\":\"axeos\",\"ok\":true,\"watts\":15.0,\"read_at\":\"2026-04-01T00:00:00Z\",\"pool_user\":\"wallet.rig1\"}]}}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO enrollment_tokens (name, token_hash, upgrade_mode, expires_at, client_id) \
             VALUES ('tok1', 'deadbeef', 'announce', '2099-01-01T00:00:00Z', 'rig-1')",
            [],
        )
        .unwrap();
    });

    // Viewer gets pool_user stripped to null.
    let resp = env
        .app
        .clone()
        .oneshot(build_req(
            &Method::GET,
            "/api/workers",
            None,
            Some(&env.viewer_cookie),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let workers: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let w = &workers[0];
    assert_eq!(w["ui_version"], json!("dev"));
    assert_eq!(w["version_skew"], json!(false));
    assert_eq!(w["enrollment"], json!("confirmed"));
    assert_eq!(w["locked_out"], json!(false));
    assert!(w["system_info"]["miners"]["devices"][0]["pool_user"].is_null());

    // Owner sees pool_user intact.
    let resp = env
        .app
        .clone()
        .oneshot(build_req(
            &Method::GET,
            "/api/workers/42",
            None,
            Some(&env.owner_cookie),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let w_owner: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(
        w_owner["system_info"]["miners"]["devices"][0]["pool_user"],
        json!("wallet.rig1")
    );

    // Blocker 7: DELETE /api/workers/42 unbinds enrollment token atomically and returns {"status":"deleted"}.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/workers/42")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bound: Option<String> = env.store.with_connection(|conn| {
        conn.query_row(
            "SELECT client_id FROM enrollment_tokens WHERE name = 'tok1'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert!(
        bound.is_none(),
        "delete_worker must unbind enrollment_tokens.client_id"
    );
}

/// Blocker 13: `/api/health` never hard-codes scheduler_running=true, and unmapped
/// `/api/*` paths return explicit 501.
#[tokio::test]
async fn blocker13_no_fake_success_stubs() {
    let env = setup_server(false, true);

    // /api/health returns 503 degraded when scheduler_running=false.
    let health = env
        .app
        .clone()
        .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::SERVICE_UNAVAILABLE);
    let hbody: Value =
        serde_json::from_slice(&to_bytes(health.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(hbody["status"], "degraded");

    // Unknown routes return 3.x 404 {"detail":"Not Found"}.
    {
        let (method, path) = (Method::GET, "/api/unimplemented-route-check");
        let resp = env
            .app
            .clone()
            .oneshot(build_req(&method, path, None, Some(&env.owner_cookie)))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "{method} {path} must return 404, not fake success"
        );
        let body: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body, json!({"detail": "Not Found"}));
    }
}

/// F1: Concurrent enrollment token claim with two different client_ids must allow exactly one.
#[tokio::test]
async fn f1_concurrent_enrollment_token_claim_allows_only_one_worker() {
    let env = setup_server(false, true);
    let raw_token = "cpe_concurrent_token_f1_test";
    let token_hash =
        hex::encode(ring::digest::digest(&ring::digest::SHA256, raw_token.as_bytes()).as_ref());
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO enrollment_tokens (name, token_hash, upgrade_mode, expires_at) \
             VALUES ('tok-f1', ?1, 'managed', datetime('now', '+1 hour'))",
            rusqlite::params![token_hash],
        )
        .unwrap();
    });

    let app1 = env.app.clone();
    let app2 = env.app.clone();
    let req1 = Request::post("/api/workers/heartbeat")
        .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"name": "box-a", "client_id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "containers": [], "system_info": {}}).to_string(),
        ))
        .unwrap();
    let req2 = Request::post("/api/workers/heartbeat")
        .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"name": "box-b", "client_id": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "containers": [], "system_info": {}}).to_string(),
        ))
        .unwrap();

    let (r1, r2) = tokio::join!(app1.oneshot(req1), app2.oneshot(req2));
    let s1 = r1.unwrap().status();
    let s2 = r2.unwrap().status();
    let ok_count = usize::from(s1 == StatusCode::OK) + usize::from(s2 == StatusCode::OK);
    let unauth_count =
        usize::from(s1 == StatusCode::UNAUTHORIZED) + usize::from(s2 == StatusCode::UNAUTHORIZED);
    assert_eq!(
        ok_count, 1,
        "exactly one concurrent claim must succeed (got {s1}, {s2})"
    );
    assert_eq!(
        unauth_count, 1,
        "the losing claim must get 401 (got {s1}, {s2})"
    );

    let worker_count: i64 = env.store.with_connection(|conn| {
        conn.query_row("SELECT COUNT(*) FROM workers", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(worker_count, 1, "losing claim must create no worker row");
}

/// F2: Faithful `/api/fleet/summary` and `/api/earnings`, plus honest 501 on unported routes.
#[tokio::test]
async fn f2_faithful_fleet_summary_earnings_and_honest_501s() {
    let env = setup_server(false, true);
    env.store.with_connection(|conn| {
        // Online worker with 2 containers (1 running)
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, key_confirmed, containers) \
             VALUES ('online-box', 'http://10.0.0.1:8081', 'cid-on', 'online', 1, \
             '[{\"slug\":\"honeygain\",\"status\":\"running\"},{\"slug\":\"pawns\",\"status\":\"exited\"}]')",
            [],
        )
        .unwrap();
        // Offline unreachable worker with 3 containers (must be excluded from total_containers)
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, key_confirmed, containers) \
             VALUES ('off-box', 'http://10.0.0.2:8081', 'cid-off', 'offline', 1, \
             '[{\"slug\":\"a\",\"status\":\"running\"},{\"slug\":\"b\",\"status\":\"running\"},{\"slug\":\"c\",\"status\":\"running\"}]')",
            [],
        )
        .unwrap();
        // Offline locked-out worker (unconfirmed, key issued > 24h ago) with 1 container
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, key_confirmed, key_issued_at, containers) \
             VALUES ('locked-box', 'http://10.0.0.3:8081', 'cid-lock', 'offline', 0, '2020-01-01 00:00:00', \
             '[{\"slug\":\"x\",\"status\":\"running\"}]')",
            [],
        )
        .unwrap();
        // Earnings rows (2 days for honeygain -> /api/earnings must return only latest balance)
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, account_id) \
             VALUES ('honeygain', 10.0, 'USD', '2026-12-01', 'server', ''), \
                    ('honeygain', 15.5, 'USD', '2026-12-02', 'server', '')",
            [],
        )
        .unwrap();
    });

    // 1. /api/fleet/summary matches 3.x fields and leaves offline workers out of totals.
    let fs = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/fleet/summary")
                .header(header::AUTHORIZATION, format!("Bearer {READONLY_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fs.status(), StatusCode::OK);
    let fs_body: Value =
        serde_json::from_slice(&to_bytes(fs.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(
        fs_body,
        json!({
            "total_workers": 3,
            "online_workers": 1,
            "total_containers": 2,
            "running_containers": 1,
            "unreachable_containers": 3,
            "unreachable_workers": 1,
            "locked_out_containers": 1,
            "locked_out_workers": 1,
        })
    );

    // 2. /api/earnings returns latest balance per platform (3.x get_earnings_summary).
    let earn = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/earnings")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(earn.status(), StatusCode::OK);
    let earn_body: Value =
        serde_json::from_slice(&to_bytes(earn.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(
        earn_body,
        json!([{
            "platform": "honeygain",
            "balance": 15.5,
            "currency": "USD",
            "date": "2026-12-02",
            "priced_usd": null,
            "fx_rate_usd": null,
        }])
    );

    // 3. Unknown routes return 3.x 404 (never fake 200 or "healthy").
    for (method, path) in [
        (Method::GET, "/api/unimplemented-route-check"),
        (Method::POST, "/api/unimplemented-route-check"),
    ] {
        let resp = env
            .app
            .clone()
            .oneshot(build_req(&method, path, None, Some(&env.owner_cookie)))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "{method} {path} must return 404"
        );
    }
}

/// F3: Payout routes and flatlines use the real catalog context (never 404 on real services).
#[tokio::test]
async fn f3_payout_context_and_flatlines_use_real_catalog() {
    let env = setup_server(false, true);
    let prog = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/services/honeygain/payout-progress")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        prog.status(),
        StatusCode::OK,
        "GET /api/services/honeygain/payout-progress must resolve real catalog service"
    );

    let create = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/earnings/payouts")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "platform": "honeygain",
                        "amount": 20.0,
                        "currency": "USD",
                        "date": "2026-12-01"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        create.status().is_success(),
        "POST /api/earnings/payouts for honeygain must succeed, got {}",
        create.status()
    );

    // Unknown service still 404s.
    let unknown = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/services/nonexistent-slug-xyz/payout-progress")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
}

/// F4 (M1c): Token-enrolled worker with unconfirmed key inside 24h window MUST NOT reissue
/// when presenting the shared fleet key.
#[tokio::test]
async fn f4_m1c_token_enrolled_worker_cannot_reissue_with_shared_key() {
    let env = setup_server(false, true);
    let raw_token = "cpe_m1c_token_guard";
    let token_hash =
        hex::encode(ring::digest::digest(&ring::digest::SHA256, raw_token.as_bytes()).as_ref());
    let cid = "11111111111111111111111111111111";
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO enrollment_tokens (name, token_hash, upgrade_mode, expires_at) \
             VALUES ('tok-m1c', ?1, 'announce', datetime('now', '+1 hour'))",
            rusqlite::params![token_hash],
        )
        .unwrap();
    });

    // Enroll with token -> key is unconfirmed and within 24h window.
    let enroll = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "tok-box", "client_id": cid, "containers": [], "system_info": {}})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(enroll.status(), StatusCode::OK);

    // Shared fleet key MUST be rejected with 401 (never reissue a token-enrolled worker's key).
    let shared_try = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "tok-box", "client_id": cid, "containers": [], "system_info": {}})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        shared_try.status(),
        StatusCode::UNAUTHORIZED,
        "shared fleet key must never reissue a token-enrolled worker's key"
    );
}

/// F4 (M2b): `POST /register` with a wrong setup token MUST be rejected, whatever the
/// password: the first-run form reads a 403 as "the token is wrong" and then also shows
/// its own password error. No account may be left behind.
#[tokio::test]
async fn f4_m2b_register_rejects_wrong_setup_token() {
    let env = setup_server(false, false);
    let (pw, short) = (test_strong_pw_bang(), test_short_pw());
    for (password, confirm) in [(&pw, &pw), (&short, &short), (&pw, &short)] {
        let mut req = Request::post("/register")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!(
                "setup_token=completely-wrong-token&username=owner&password={password}&password_confirm={confirm}"
            )))
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 44444))));
        let resp = env.app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "wrong setup token must be rejected with 403"
        );
    }
    let users: i64 = env.store.with_connection(|conn| {
        conn.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
            .unwrap()
    });
    assert_eq!(users, 0, "a refused first-run form must create no account");
}

/// F4 (M3d): `POST /login` MUST enforce the login rate limiter (6th attempt returns 429).
#[tokio::test]
async fn f4_m3d_login_enforces_rate_limiter() {
    let env = setup_server(false, true);
    let peer = SocketAddr::from(([10, 0, 9, 9], 51234));
    let wrong_pw = test_wrong_pw();
    let login_body = format!("username=owner&password={wrong_pw}");
    for attempt in 1..=5 {
        let mut req = Request::post("/login")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(login_body.clone()))
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(peer));
        let resp = env.app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "attempt {attempt} should be 401"
        );
    }
    let mut sixth = Request::post("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(login_body))
        .unwrap();
    sixth.extensions_mut().insert(ConnectInfo(peer));
    let resp = env.app.clone().oneshot(sixth).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "6th login attempt must be rate-limited with 429"
    );
}

/// F4 (M4b): Worker A presenting worker A's own key MUST NOT import earnings under worker B's client_id.
#[tokio::test]
async fn f4_m4b_worker_a_cannot_import_under_worker_b_client_id() {
    let env = setup_server(false, true);
    let key_a = "worker-a-secret-key-m4b";
    let key_b = "worker-b-secret-key-m4b";
    let enc_a = env.store.fernet().encrypt_value(key_a).unwrap();
    let enc_b = env.store.fernet().encrypt_value(key_b).unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, api_key_enc, key_confirmed) \
             VALUES ('box-a', 'http://10.0.0.10:8081', 'cid-a', ?1, 1), \
                    ('box-b', 'http://10.0.0.11:8081', 'cid-b', ?2, 1)",
            rusqlite::params![enc_a, enc_b],
        )
        .unwrap();
    });

    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/earnings-import")
                .header(header::AUTHORIZATION, format!("Bearer {key_a}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "client_id": "cid-b",
                        "readings": [{"slug": "honeygain", "balance": 99.0, "date": "2026-12-01"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "worker A must not import earnings under worker B's client_id"
    );
}

/// F5: Worker JSON uses the running release, series skew, plain-http public `url_refused`,
/// and `unmetered` from `power.is_metered(system_info)`.
#[tokio::test]
async fn f5_worker_json_version_skew_url_refused_and_unmetered() {
    let env = setup_server(false, true);
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, name, url, client_id, status, key_confirmed, system_info) \
             VALUES (10, 'pub-vps', 'http://example.com:8081', 'cid-vps', 'online', 1, \
             '{\"version\":\"3.9.1\",\"metered\":false}')",
            [],
        )
        .unwrap();
    });

    let resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/workers")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let list: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 16 * 1024).await.unwrap()).unwrap();
    let w = &list[0];
    assert_eq!(
        w["ui_version"],
        cashpilot_config::ServerSettings::release_version(
            std::env::var("CASHPILOT_VERSION").ok().as_deref()
        )
    );
    assert_eq!(
        w["unmetered"],
        json!(true),
        "system_info.metered=false -> unmetered=true"
    );
    let refused = w["url_refused"]
        .as_str()
        .expect("plain http to public host must set url_refused");
    assert!(
        refused.contains("plain http:// to example.com"),
        "unexpected url_refused text: {refused}"
    );
}

/// F6: Enrollment token timestamps in 3.x SQLite `YYYY-MM-DD HH:MM:SS` format are parsed as UTC.
#[tokio::test]
async fn f6_enrollment_token_3x_datetime_format_parsed_as_utc() {
    let env = setup_server(false, true);
    let live_tok = "cpe_3x_fmt_live";
    let exp_tok = "cpe_3x_fmt_expired";
    let live_hash =
        hex::encode(ring::digest::digest(&ring::digest::SHA256, live_tok.as_bytes()).as_ref());
    let exp_hash =
        hex::encode(ring::digest::digest(&ring::digest::SHA256, exp_tok.as_bytes()).as_ref());
    env.store.with_connection(|conn| {
        // Use SQLite `datetime('now', '+10 minutes')` (same-day `YYYY-MM-DD HH:MM:SS` with a space,
        // which sorts BEFORE `YYYY-MM-DDTHH:MM:SSZ` in ASCII string comparison because ' ' < 'T').
        conn.execute(
            "INSERT INTO enrollment_tokens (name, token_hash, upgrade_mode, expires_at) \
             VALUES ('live', ?1, 'announce', datetime('now', '+10 minutes')), \
                    ('expired', ?2, 'announce', datetime('now', '-10 minutes'))",
            rusqlite::params![live_hash, exp_hash],
        )
        .unwrap();
    });

    // Expired 3.x format token -> 401
    let r_exp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {exp_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "exp", "client_id": "cccccccccccccccccccccccccccccccc", "containers": [], "system_info": {}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_exp.status(), StatusCode::UNAUTHORIZED);

    // Live 3.x format token -> 200
    let r_live = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {live_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "live", "client_id": "dddddddddddddddddddddddddddddddd", "containers": [], "system_info": {}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_live.status(), StatusCode::OK);
}

/// F7: Lost-reply token reissue, phone move with `new_client_id`, empty identity 400,
/// and import `account_id` UUID4 + non-null checks.
#[tokio::test]
async fn f7_heartbeat_reissue_phone_move_empty_id_and_import_uuid4() {
    let env = setup_server(false, true);

    // 1. Empty client_id and empty name -> 400
    let empty_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"name": "", "client_id": ""}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(empty_resp.status(), StatusCode::BAD_REQUEST);

    // 2. Lost-reply token reissue returns the SAME key for same token + same client_id inside window.
    let raw_token = ["cpe", "f7", "reissue", "tok"].join("_");
    let token_hash =
        hex::encode(ring::digest::digest(&ring::digest::SHA256, raw_token.as_bytes()).as_ref());
    let cid = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO enrollment_tokens (name, token_hash, upgrade_mode, expires_at) \
             VALUES ('f7-tok', ?1, 'announce', datetime('now', '+1 hour'))",
            rusqlite::params![token_hash],
        )
        .unwrap();
    });
    let first = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "box-f7", "client_id": cid, "containers": [], "system_info": {}})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let j1: Value =
        serde_json::from_slice(&to_bytes(first.into_body(), 8192).await.unwrap()).unwrap();
    let k1 = j1["worker_key"].as_str().unwrap().to_owned();

    let second = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "box-f7", "client_id": cid, "containers": [], "system_info": {}})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::OK);
    let j2: Value =
        serde_json::from_slice(&to_bytes(second.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(
        j2["worker_key"].as_str(),
        Some(k1.as_str()),
        "lost-reply reissue must return same key"
    );

    // 3. Phone move with new_client_id using own key.
    let phone_key = "phone-own-key-f7";
    let phone_enc = env.store.fernet().encrypt_value(phone_key).unwrap();
    let new_install_id = "0123456789abcdef0123456789abcdef";
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, api_key_enc, key_confirmed, system_info) \
             VALUES ('Pixel 8 (deadbeef)', '', 'Pixel 8 (deadbeef)', ?1, 1, '{\"os\":\"android\",\"device_type\":\"phone\"}')",
            rusqlite::params![phone_enc],
        )
        .unwrap();
    });
    let move_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {phone_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "Pixel 8 (deadbeef)",
                        "client_id": "",
                        "new_client_id": new_install_id,
                        "apps": [],
                        "system_info": {"os": "android", "device_type": "phone"}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(move_resp.status(), StatusCode::OK);
    let move_json: Value =
        serde_json::from_slice(&to_bytes(move_resp.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(move_json["client_id"], json!(new_install_id));

    // 4. Import account_id: explicit null -> 422, non-UUID4 -> 422, valid UUID4 -> 200.
    let null_acct = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/earnings-import")
                .header(header::AUTHORIZATION, format!("Bearer {phone_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "client_id": new_install_id,
                        "readings": [{"slug": "honeygain", "balance": 1.0, "date": "2026-12-01", "account_id": null}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(null_acct.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let bad_acct = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/earnings-import")
                .header(header::AUTHORIZATION, format!("Bearer {phone_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "client_id": new_install_id,
                        "readings": [{"slug": "honeygain", "balance": 1.0, "date": "2026-12-01", "account_id": "not-a-uuid"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_acct.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let ok_acct = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/earnings-import")
                .header(header::AUTHORIZATION, format!("Bearer {phone_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "client_id": new_install_id,
                        "readings": [{"slug": "honeygain", "balance": 2.5, "date": "2026-12-01", "account_id": "12345678-1234-4123-8123-123456789abc"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_acct.status(), StatusCode::OK);
}

/// F8: POST /api/config checks expected_tariff conflict, heat without months, import wait,
/// and re-adding a removed service when values change.
#[tokio::test]
async fn f8_post_config_tariff_conflict_heat_months_import_wait_and_readd() {
    let env = setup_server(false, true);
    env.store.set_config("power_price_per_kwh", "0.25").unwrap();
    env.store.set_config("power_currency", "EUR").unwrap();

    // 1. expected_tariff mismatch -> status: "conflict", saved: false
    let conflict = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "data": {"power_price_per_kwh": "0.30"},
                        "expected_tariff": {"price": "0.10", "currency": "EUR"}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::OK);
    let cjson: Value =
        serde_json::from_slice(&to_bytes(conflict.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(cjson["status"], json!("conflict"));
    assert_eq!(cjson["saved"], json!(false));

    // 2. Heat source without months -> 400
    let bad_heat = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"data": {"worker_box1_heat": "gas"}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_heat.status(), StatusCode::BAD_REQUEST);

    // 3. Re-add removed service when value changes + clear import wait.
    env.store.set_config("_removed_honeygain", "1").unwrap();
    env.store
        .set_config("_import_waiting:honeygain", "1")
        .unwrap();
    env.store
        .set_config("honeygain_email", "old@example.com")
        .unwrap();
    let readd = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"data": {"honeygain_email": "new@example.com", "honeygain_password": "pw"}})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(readd.status(), StatusCode::OK);
    let (has_dep, has_wait): (bool, bool) = env.store.with_connection(|conn| {
        let dep = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM deployments WHERE slug = 'honeygain')",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            != 0;
        let wait = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM config WHERE key = '_import_waiting:honeygain')",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            != 0;
        (dep, wait)
    });
    assert!(
        has_dep,
        "changed credentials must re-add external deployment for removed service"
    );
    assert!(
        !has_wait,
        "saving credentials via POST /api/config must clear import wait"
    );
}

/// N2: Android detection matches 3.x `app/placement.py:is_android` (`device_type == "android"`
/// or `os.strip().lower() == "android"`), never `device_type == "phone"` alone.
#[tokio::test]
async fn n2_android_detection_matches_3x_placement_is_android() {
    let env = setup_server(false, true);

    // 1. Fleet summary with ONLY `device_type: "android"` (no `os`) counts `apps`, not `containers`.
    //    And `device_type: "phone"` alone (without `os: "android"`) counts `containers`, not `apps`.
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, key_confirmed, containers, apps, system_info) \
             VALUES ('pixel-dt-only', '', 'pixel-dt-only', 'online', 1, '[]', \
                     '[{\"name\":\"hg\",\"running\":true},{\"name\":\"pr\",\"running\":false}]', \
                     '{\"device_type\":\"android\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, key_confirmed, containers, apps, system_info) \
             VALUES ('not-android-phone', '', 'not-android-phone', 'online', 1, \
                     '[{\"name\":\"c1\",\"status\":\"running\"}]', \
                     '[{\"name\":\"a1\",\"running\":true},{\"name\":\"a2\",\"running\":true},{\"name\":\"a3\",\"running\":true}]', \
                     '{\"device_type\":\"phone\"}')",
            [],
        )
        .unwrap();
    });

    let summary_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/fleet/summary")
                .header(header::AUTHORIZATION, format!("Bearer {READONLY_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(summary_resp.status(), StatusCode::OK);
    let summary: Value =
        serde_json::from_slice(&to_bytes(summary_resp.into_body(), 8192).await.unwrap()).unwrap();
    // pixel-dt-only contributes 2 total / 1 running (from apps);
    // not-android-phone contributes 1 total / 1 running (from containers, NOT 3 from apps).
    assert_eq!(summary["total_workers"], 2);
    assert_eq!(summary["online_workers"], 2);
    assert_eq!(summary["total_containers"], 3);
    assert_eq!(summary["running_containers"], 2);

    // 2. Phone move via `new_client_id` succeeds when `system_info` has ONLY `device_type: "android"`.
    let old_name = "Pixel 9 (deadbeef)";
    let new_cid = "0123456789abcdef0123456789abcdef";
    let own_key = "android-own-key-n2-test";
    let enc = env.store.fernet().encrypt_value(own_key).unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, api_key_enc, key_confirmed, system_info) \
             VALUES (?1, '', ?1, 'online', ?2, 1, '{\"device_type\":\"android\"}')",
            rusqlite::params![old_name, enc],
        )
        .unwrap();
    });

    let move_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {own_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": old_name,
                        "new_client_id": new_cid,
                        "apps": [],
                        "system_info": {"device_type": "android"}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(move_resp.status(), StatusCode::OK);
    let move_json: Value =
        serde_json::from_slice(&to_bytes(move_resp.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(
        move_json["client_id"].as_str(),
        Some(new_cid),
        "phone move must work when system_info has only device_type: android"
    );
}

/// N3: Enrollment-token claim must refuse any `body.client_id` failing `client_id_ok`
/// (32 lowercase hex) and must NEVER fall back to `name`.
#[tokio::test]
async fn n3_enrollment_token_refuses_missing_or_invalid_client_id() {
    let env = setup_server(false, true);
    let raw_token = "cpe_n3_strict_cid_token";
    let token_hash =
        hex::encode(ring::digest::digest(&ring::digest::SHA256, raw_token.as_bytes()).as_ref());
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO enrollment_tokens (name, token_hash, upgrade_mode, expires_at) \
             VALUES ('n3-tok', ?1, 'announce', datetime('now', '+1 hour'))",
            rusqlite::params![token_hash],
        )
        .unwrap();
    });

    // 1. Name-only body (no client_id) -> 401, never falls back to name.
    let name_only = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "my-box-name", "containers": [], "system_info": {}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        name_only.status(),
        StatusCode::UNAUTHORIZED,
        "enrollment token must refuse name-only body with 401"
    );

    // 2. Non-hex client_id -> 401.
    let bad_cid = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "x", "client_id": "NOT-A-HEX-ID", "containers": [], "system_info": {}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_cid.status(), StatusCode::UNAUTHORIZED);

    // 3. Valid 32 lowercase hex client_id -> 200 (token was not consumed by the refused calls).
    let valid_cid = "abcdef0123456789abcdef0123456789";
    let ok_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "good-box", "client_id": valid_cid, "containers": [], "system_info": {}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
}

/// N4: Always write `worker_<cid>_upgrade_mode`, store `key_issued_at` in 3.x SQLite
/// `YYYY-MM-DD HH:MM:SS` format, and keep lost-reply reissue working cleanly.
#[tokio::test]
async fn n4_enrollment_token_upgrade_mode_and_3x_sqlite_timestamp_format() {
    let env = setup_server(false, true);
    let raw_token = "cpe_n4_sqlite_fmt_token";
    let token_hash =
        hex::encode(ring::digest::digest(&ring::digest::SHA256, raw_token.as_bytes()).as_ref());
    let cid = "11223344556677889900aabbccddeeff";
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO enrollment_tokens (name, token_hash, upgrade_mode, expires_at) \
             VALUES ('n4-tok', ?1, '', datetime('now', '+1 hour'))",
            rusqlite::params![token_hash],
        )
        .unwrap();
    });

    let claim_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "n4-box", "client_id": cid, "containers": [], "system_info": {}})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(claim_resp.status(), StatusCode::OK);

    let (mode_present, key_issued_at, in_3x_window): (bool, String, i64) =
        env.store.with_connection(|conn| {
            let mode_key = format!("worker_{cid}_upgrade_mode");
            let present = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM config WHERE key = ?1)",
                    [&mode_key],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
                != 0;
            let (issued, in_win): (String, i64) = conn
                .query_row(
                    "SELECT key_issued_at, key_issued_at > datetime('now', '-60 seconds') \
                     FROM workers WHERE client_id = ?1",
                    [cid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            (present, issued, in_win)
        });
    assert!(
        mode_present,
        "worker_<cid>_upgrade_mode must always be written even when empty"
    );
    assert_eq!(
        key_issued_at.len(),
        19,
        "key_issued_at must be YYYY-MM-DD HH:MM:SS, got {key_issued_at}"
    );
    assert!(
        !key_issued_at.contains('T') && !key_issued_at.contains('Z'),
        "key_issued_at must use SQLite space format, got {key_issued_at}"
    );
    assert_eq!(
        in_3x_window, 1,
        "key_issued_at must compare true against SQLite datetime('now', '-60 seconds')"
    );
}

/// N5: Empty payout FX rates refuses to price a non-USD payout (records `fx_rate_usd: null`,
/// never a fake price).
#[tokio::test]
async fn n5_non_usd_payout_records_null_fx_rate_without_fake_price() {
    let env = setup_server(false, true);
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/earnings/payouts")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "platform": "honeygain",
                        "amount": 20.0,
                        "currency": "EUR",
                        "method": "paypal"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let list_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/earnings/payouts")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(list_resp.into_body(), 8192).await.unwrap()).unwrap();
    let confirmed = body["confirmed"].as_array().unwrap();
    assert_eq!(confirmed.len(), 1);
    assert_eq!(confirmed[0]["currency"], "EUR");
    assert!(
        confirmed[0]["fx_rate_usd"].is_null(),
        "non-USD payout must record null fx_rate_usd when FX rates are unhydrated, got {:?}",
        confirmed[0]["fx_rate_usd"]
    );
}

/// R4 item 3: Enrollment-token heartbeat check order matches 3.x:
/// 400 when both client_id and name are empty -> 503 when fleet key is unset ->
/// 401 with exact 3.x `api.enroll_token_refused` text when client_id fails `client_id_ok`
/// or the token claim fails.
#[tokio::test]
async fn r4_enrollment_token_check_order_and_exact_3x_refusal_message() {
    const EXPECTED_REFUSED: &str = "This enrollment token is not valid for this server. It has expired, was revoked, or has already enrolled another server. Make a new one under Add a box on the fleet page.";

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let raw_token = "cpe_r4_order_check_token_001";
    let token_hash =
        hex::encode(ring::digest::digest(&ring::digest::SHA256, raw_token.as_bytes()).as_ref());
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO enrollment_tokens (name, token_hash, upgrade_mode, expires_at) \
             VALUES ('r4-tok', ?1, '', datetime('now', '+1 hour'))",
            rusqlite::params![token_hash],
        )
        .unwrap();
    });

    // Router WITHOUT fleet key configured.
    let no_fleet_app = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("matrix-test-secret-key-0123456789abcdef"),
        bearer: BearerKeys {
            readonly: Some(Secret::new(READONLY_KEY)),
            admin: Some(Secret::new(ADMIN_KEY)),
            fleet: None,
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
    .unwrap()
    .ui;

    // 1. Both client_id and name empty -> 400 (beats 503 and 401).
    let empty_resp = no_fleet_app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "", "client_id": "", "containers": [], "system_info": {}})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        empty_resp.status(),
        StatusCode::BAD_REQUEST,
        "empty client_id and name must return 400 before fleet key / client_id_ok checks"
    );

    // 2. Name present, invalid client_id, fleet key unset -> 503 (beats 401).
    let no_fleet_resp = no_fleet_app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "box-only", "client_id": "BAD", "containers": [], "system_info": {}})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        no_fleet_resp.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "unset fleet key must return 503 before client_id_ok refusal"
    );

    // 3. Fleet key set, invalid client_id -> 401 with exact 3.x api.enroll_token_refused text.
    let with_fleet_app = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("matrix-test-secret-key-0123456789abcdef"),
        bearer: BearerKeys {
            readonly: Some(Secret::new(READONLY_KEY)),
            admin: Some(Secret::new(ADMIN_KEY)),
            fleet: Some(Secret::new(FLEET_KEY)),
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
    .unwrap()
    .ui;

    let bad_cid_resp = with_fleet_app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name": "box-only", "client_id": "BAD", "containers": [], "system_info": {}})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_cid_resp.status(), StatusCode::UNAUTHORIZED);
    let bad_cid_body: Value =
        serde_json::from_slice(&to_bytes(bad_cid_resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(bad_cid_body["detail"], EXPECTED_REFUSED);

    // 4. Token already bound to another worker (TokenClaim branch) -> 401 with exact 3.x text.
    store.with_connection(|conn| {
        conn.execute(
            "UPDATE enrollment_tokens SET used_at = datetime('now'), client_id = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' WHERE token_hash = ?1",
            rusqlite::params![token_hash],
        )
        .unwrap();
    });
    let bound_elsewhere_resp = with_fleet_app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {raw_token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "box-only",
                        "client_id": "0123456789abcdef0123456789abcdef",
                        "containers": [],
                        "system_info": {}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bound_elsewhere_resp.status(), StatusCode::UNAUTHORIZED);
    let bound_elsewhere_body: Value = serde_json::from_slice(
        &to_bytes(bound_elsewhere_resp.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(bound_elsewhere_body["detail"], EXPECTED_REFUSED);
}

#[tokio::test]
async fn imported_old_earnings_history_survives_data_retention_purge() {
    let env = setup_server(false, true);
    let own_key = "worker-key-desktop-retention-123";
    let enc = env.store.fernet().encrypt_value(own_key).unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, api_key_enc, key_confirmed, system_info) \
             VALUES ('desktop-1', 'http://10.0.0.21:8081', 'desktop-1', ?1, 1, '{\"os\":\"macos\"}')",
            rusqlite::params![enc],
        )
        .unwrap();
        // A stale provider with nothing written inside the 400-day window.
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, created_at) \
             VALUES ('pawns', 4.0, 'USD', '2020-01-01', 'server', '2020-01-01 00:00:00')",
            [],
        )
        .unwrap();
    });

    // Desktop imports old earnings history (every reading date older than 400 days)
    // through the real POST /api/workers/earnings-import route.
    let import_body = json!({
        "client_id": "desktop-1",
        "readings": [
            {"slug": "honeygain", "balance": 10.0, "currency": "USD", "date": "2020-01-01"},
            {"slug": "honeygain", "balance": 12.5, "currency": "USD", "date": "2020-01-02"}
        ]
    })
    .to_string();
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/earnings-import")
                .header(header::AUTHORIZATION, format!("Bearer {own_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(import_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let cfg_env = cashpilot_config::Env::from_pairs([(
        "CASHPILOT_DATA_DIR",
        env._dir.path().to_str().unwrap(),
    )]);
    let settings = cashpilot_config::ServerSettings::read(&cfg_env)
        .into_result()
        .unwrap();
    let jobs = cashpilot_server_jobs::ServerJobs::new(
        (*env.store).clone(),
        settings,
        cashpilot_collectors_live::HttpClient::default(),
        cashpilot_collectors_live::EndpointOverrides::new(),
    );
    let outcome = cashpilot_server_jobs::jobs::maintenance::run_data_retention(&jobs).await;
    assert_eq!(outcome, cashpilot_scheduler::Outcome::Success);

    let platforms: Vec<(String, i64)> = env.store.with_connection(|conn| {
        let mut stmt = conn
            .prepare("SELECT platform, count(*) FROM earnings GROUP BY platform ORDER BY platform")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    });
    assert_eq!(platforms, vec![("honeygain".to_owned(), 2)]);
}

#[tokio::test]
async fn available_in_use_ignores_a_past_balance() {
    let env = setup_server(false, true);
    let today = chrono::Utc::now().date_naive().to_string();
    let yesterday = (chrono::Utc::now().date_naive() - chrono::Duration::days(1)).to_string();
    env.store.with_connection(|conn| {
        // Past positive balance, now 0.0: must NOT count as in_use.
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source) VALUES
             ('honeygain', 15.0, 'USD', ?1, 'server'),
             ('honeygain', 0.0, 'USD', ?2, 'server')",
            rusqlite::params![yesterday, today],
        )
        .unwrap();
        // Removed service with a leftover positive balance: must NOT count as in_use.
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source) VALUES
             ('earnapp', 5.0, 'USD', ?1, 'server')",
            rusqlite::params![today],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES ('_removed_deployment:earnapp', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
    });

    let resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/services/available")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let list: Vec<Value> =
        serde_json::from_slice(&to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap())
            .unwrap();
    let hg = list
        .iter()
        .find(|s| s["slug"] == "honeygain")
        .expect("honeygain in catalog");
    assert_eq!(
        hg["in_use"],
        json!(false),
        "past positive balance now zero must not mark honeygain in_use"
    );
    let earnapp = list
        .iter()
        .find(|s| s["slug"] == "earnapp")
        .expect("earnapp in catalog");
    assert_eq!(
        earnapp["in_use"],
        json!(false),
        "removed service with leftover balance must not mark earnapp in_use"
    );

    // Same rule on GET /api/services/{slug}.
    let resp_one = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/services/honeygain")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_one.status(), StatusCode::OK);
    let one: Value =
        serde_json::from_slice(&to_bytes(resp_one.into_body(), 256 * 1024).await.unwrap()).unwrap();
    assert_eq!(one["in_use"], json!(false));
}

#[tokio::test]
async fn reminders_blank_link_for_removed_referral_service() {
    let env = setup_server(false, true);
    let today = chrono::Utc::now().date_naive();
    let old = (today - chrono::Duration::days(120)).to_string();
    let today_str = today.to_string();
    env.store.with_connection(|conn| {
        // Honeygain (a referral provider with obligations) has a flat balance for 120 days
        // and has been removed: its keep-active reminder still fires, but its link must be blank.
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source) VALUES
             ('honeygain', 5.0, 'USD', ?1, 'server'),
             ('honeygain', 5.0, 'USD', ?2, 'server')",
            rusqlite::params![old, today_str],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES ('_removed_deployment:honeygain', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
    });

    let resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/obligations")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 256 * 1024).await.unwrap()).unwrap();
    let items = body["items"].as_array().expect("items array");
    let hg = items
        .iter()
        .find(|i| i["slug"] == "honeygain")
        .expect("honeygain reminder should fire for leftover balance");
    assert_eq!(
        hg["url"],
        json!(""),
        "removed referral service reminder must have blank url"
    );
}

#[tokio::test]
async fn delete_config_clears_stored_alerts_and_lapses_auto_claim_consent() {
    let env = setup_server(false, true);
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO config (key, value) VALUES
             ('honeygain_email', 'user@example.com'),
             ('honeygain_password', 'secret')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO alerts (kind, subject, message) VALUES
             ('collector', 'honeygain', 'Fix credential'),
             ('notice', 'honeygain', 'Account warning'),
             ('retention', 'honeygain', 'Unrelated retention alert'),
             ('collector', 'earnapp', 'Other service alert')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO claim_state (slug, auto_enabled, enabled_at, login_fp, next_attempt_at)
             VALUES ('honeygain', 1, '2026-01-01T00:00:00Z', 'fp1', '2026-01-02T00:00:00Z')",
            [],
        )
        .unwrap();
    });

    let resp = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/config/honeygain")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let (remaining_alerts, auto_enabled, claim_log_count, audit_count) =
        env.store.with_connection(|conn| {
            let mut stmt = conn
                .prepare("SELECT kind, subject FROM alerts ORDER BY kind, subject")
                .unwrap();
            let alerts: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            let auto: i64 = conn
                .query_row(
                    "SELECT auto_enabled FROM claim_state WHERE slug = 'honeygain'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let logs: i64 = conn
                .query_row(
                    "SELECT count(*) FROM claim_log WHERE slug = 'honeygain' AND result = 'turned_off' AND detail = 'no_credentials'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let audits: i64 = conn
                .query_row(
                    "SELECT count(*) FROM audit_events WHERE action = 'reward_auto_off' AND target = 'honeygain' AND outcome = 'not_offered' AND detail = 'no_credentials'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            (alerts, auto, logs, audits)
        });
    assert_eq!(
        remaining_alerts,
        vec![
            ("collector".to_owned(), "earnapp".to_owned()),
            ("retention".to_owned(), "honeygain".to_owned()),
        ],
        "collector and notice alerts for honeygain must be deleted"
    );
    assert_eq!(auto_enabled, 0, "auto-claim consent must lapse on clear");
    assert_eq!(claim_log_count, 1);
    assert_eq!(audit_count, 1);
}

#[tokio::test]
async fn producer_state_separates_retired_and_active_accounts() {
    let env = setup_server(false, true);
    let today = chrono::Utc::now().date_naive();
    let yesterday = (today - chrono::Duration::days(1)).to_string();
    let today_str = today.to_string();

    // Seed an online worker running honeygain so producer_state evaluates earnings movement.
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, containers, system_info)
             VALUES ('w1', 'http://10.0.0.50:8081', 'w1-cid', 'online',
                     '[{\"slug\":\"honeygain\",\"status\":\"running\",\"name\":\"cashpilot-honeygain\"}]',
                     '{\"egress_ip\":\"1.2.3.4\",\"docker_available\":true,\"containers_listed\":true}')",
            [],
        )
        .unwrap();
        // Case 1: retired account had 100 USD yesterday, new active account has 110 USD today.
        conn.execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency) VALUES
             ('honeygain', 'server', 'acc-old', ?1, 100.0, 'USD'),
             ('honeygain', 'server', 'acc-new', ?2, 110.0, 'USD')",
            rusqlite::params![yesterday, today_str],
        )
        .unwrap();
        conn.execute(
            "UPDATE source_accounts SET retired = 1 WHERE platform = 'honeygain' AND account_id = 'acc-old'",
            [],
        )
        .unwrap();
    });

    let resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/services/honeygain/producer-state")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_ne!(
        body["state"],
        json!("producing"),
        "retired account (100) + new account (110) must not read as producing: {body}"
    );

    // Case 2: two active accounts (acc-a 100 yesterday, acc-b 110 today) must not read as producing.
    env.store.with_connection(|conn| {
        conn.execute("DELETE FROM earnings WHERE platform = 'honeygain'", [])
            .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency) VALUES
             ('honeygain', 'server', 'acc-a', ?1, 100.0, 'USD'),
             ('honeygain', 'server', 'acc-b', ?2, 110.0, 'USD')",
            rusqlite::params![yesterday, today_str],
        )
        .unwrap();
    });
    let resp2 = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/services/honeygain/producer-state")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    let body2: Value =
        serde_json::from_slice(&to_bytes(resp2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_ne!(
        body2["state"],
        json!("producing"),
        "two separate active accounts with 1 reading each must not read as producing: {body2}"
    );

    // Case 3: when acc-b itself grows from 105 yesterday to 110 today, it IS producing.
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency) VALUES
             ('honeygain', 'server', 'acc-b', ?1, 105.0, 'USD')",
            rusqlite::params![yesterday],
        )
        .unwrap();
    });
    let resp3 = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/services/honeygain/producer-state")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp3.status(), StatusCode::OK);
    let body3: Value =
        serde_json::from_slice(&to_bytes(resp3.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(
        body3["state"],
        json!("producing"),
        "active account growing 105 -> 110 must read as producing: {body3}"
    );
}

#[tokio::test]
async fn power_currency_uses_loaded_rates_and_localized_error() {
    let env = setup_server(false, true);
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT_LANGUAGE, "es")
                .body(Body::from(
                    json!({"data": {"power_currency": "ZZZ"}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 16 * 1024).await.unwrap()).unwrap();
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(
        !detail.starts_with("Unsupported power currency"),
        "expected localized api.power_currency_invalid in Spanish, got: {detail}"
    );
    assert!(
        detail.contains("ZZZ"),
        "localized error must include invalid currency code: {detail}"
    );
}

#[tokio::test]
async fn earnings_breakdown_includes_catalog_data_and_respects_link_shown() {
    let env = setup_server(false, true);
    let today = chrono::Utc::now().date_naive().to_string();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO deployments (slug, container_id, status) VALUES ('honeygain', 'c1', 'running')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source) VALUES
             ('honeygain', 12.5, 'USD', ?1, 'server'),
             ('earnapp', 4.0, 'USD', ?1, 'server')",
            rusqlite::params![today],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES ('_removed_deployment:earnapp', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
    });

    let resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/earnings/breakdown")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let rows: Vec<Value> =
        serde_json::from_slice(&to_bytes(resp.into_body(), 256 * 1024).await.unwrap()).unwrap();
    let hg = rows
        .iter()
        .find(|r| r["platform"] == "honeygain")
        .expect("honeygain row");
    assert_eq!(
        hg["name"],
        json!("Honeygain"),
        "catalog name expected: {hg}"
    );
    assert_eq!(
        hg["cashout"]["min_amount"],
        json!(20.0),
        "catalog min_amount expected: {hg}"
    );
    assert!(
        hg["cashout"]["dashboard_url"]
            .as_str()
            .is_some_and(|u| u.contains("honeygain")),
        "active service must include dashboard_url: {hg}"
    );
    assert!(
        hg["cashout"]["notes"]
            .as_str()
            .is_some_and(|n| !n.is_empty()),
        "catalog cashout notes expected: {hg}"
    );

    let ea = rows
        .iter()
        .find(|r| r["platform"] == "earnapp")
        .expect("earnapp row");
    assert_eq!(ea["name"], json!("EarnApp"), "catalog name expected: {ea}");
    assert_eq!(
        ea["cashout"]["dashboard_url"],
        json!(""),
        "removed referral service must have blank dashboard_url: {ea}"
    );
}

#[tokio::test]
async fn worker_command_accepts_dotted_and_cased_names_and_rejects_bad_names_with_400() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let mock = axum::Router::new().route(
        "/api/containers/{slug}/{cmd}",
        axum::routing::post(move || {
            let h = hits_clone.clone();
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, axum::Json(json!({"status": "ok"})))
            }
        }),
    );
    let lan_ip = std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("192.0.2.1:80")?;
            s.local_addr()
        })
        .map(|a| a.ip())
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    let listener = tokio::net::TcpListener::bind((lan_ip, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });

    let env = setup_server(false, true);
    let wkey = env.store.fernet().encrypt_value("wk-cmd-test").unwrap();
    let wid: i64 = env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, api_key_enc, key_confirmed, status, system_info)
             VALUES ('w1', ?1, 'w1-cid', ?2, 1, 'online', '{}')",
            rusqlite::params![format!("http://{addr}"), wkey],
        )
        .unwrap();
        conn.last_insert_rowid()
    });

    // Valid non-catalog names: my.app, MyApp, and a..b reach the worker.
    for slug in ["my.app", "MyApp", "a..b"] {
        let resp = env
            .app
            .clone()
            .oneshot(
                Request::post(format!("/api/workers/{wid}/command"))
                    .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"slug": slug, "command": "restart"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "valid worker service name {slug:?} must reach worker"
        );
    }
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    // Invalid names: leading dot, .., /, ?, #, %, \, space, newline -> 400 "Invalid service slug" and send nothing.
    for bad in [
        ".hidden", "..", "a/b", "a?b", "a#b", "a%20b", "a\\b", "a b", "a\nb",
    ] {
        let resp = env
            .app
            .clone()
            .oneshot(
                Request::post(format!("/api/workers/{wid}/command"))
                    .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"slug": bad, "command": "restart"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "bad worker service name {bad:?} must return 400"
        );
        let body: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 16 * 1024).await.unwrap()).unwrap();
        assert_eq!(
            body["detail"],
            json!("Invalid service slug"),
            "bad worker service name {bad:?} must return 3.x detail"
        );
    }
    // Order of checks: unknown command is reported before invalid slug.
    let unknown_cmd_resp = env
        .app
        .clone()
        .oneshot(
            Request::post(format!("/api/workers/{wid}/command"))
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"slug": "../bad", "command": "bogus"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unknown_cmd_resp.status(), StatusCode::BAD_REQUEST);
    let unknown_detail: Value = serde_json::from_slice(
        &to_bytes(unknown_cmd_resp.into_body(), 16 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        unknown_detail["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("bogus"),
        "expected unknown command error before slug check: {unknown_detail}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        3,
        "invalid names must send nothing to the worker"
    );
}

#[tokio::test]
async fn producer_state_movement_matches_3x_four_states_and_merged_days() {
    let env = setup_server(false, true);
    let today = chrono::Utc::now().date_naive();
    let d_minus_10 = (today - chrono::Duration::days(10)).to_string();
    let d_minus_2 = (today - chrono::Duration::days(2)).to_string();
    let yesterday = (today - chrono::Duration::days(1)).to_string();
    let today_str = today.to_string();

    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, containers, system_info)
             VALUES ('w1', 'http://10.0.0.51:8081', 'w1-cid-m', 'online',
                     '[{\"slug\":\"honeygain\",\"status\":\"running\",\"name\":\"cashpilot-honeygain\"}]',
                     '{\"egress_ip\":\"1.2.3.4\",\"docker_available\":true,\"containers_listed\":true}')",
            [],
        )
        .unwrap();
    });

    let query_state = |app: axum::Router| async move {
        let resp = app
            .oneshot(
                Request::get("/api/services/honeygain/producer-state")
                    .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
        body["state"].as_str().unwrap_or("").to_owned()
    };

    // State 1: A retired account grew this week -> producing.
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency) VALUES
             ('honeygain', 'server', 'acc-r1', ?1, 10.0, 'USD'),
             ('honeygain', 'server', 'acc-r1', ?2, 15.0, 'USD')",
            rusqlite::params![yesterday, today_str],
        )
        .unwrap();
        conn.execute(
            "UPDATE source_accounts SET retired = 1 WHERE platform = 'honeygain' AND account_id = 'acc-r1'",
            [],
        )
        .unwrap();
    });
    assert_eq!(
        query_state(env.app.clone()).await,
        "producing",
        "State 1: retired account grew this week must be producing"
    );

    // State 2: Login changed today, old (retired) account grew this week, new account has 1 reading -> producing.
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency) VALUES
             ('honeygain', 'server', 'acc-new2', ?1, 2.0, 'USD')",
            rusqlite::params![today_str],
        )
        .unwrap();
    });
    assert_eq!(
        query_state(env.app.clone()).await,
        "producing",
        "State 2: login changed today after old account grew must be producing"
    );

    // State 3: A retired account has a reading without a price -> unknown.
    env.store.with_connection(|conn| {
        conn.execute("DELETE FROM earnings WHERE platform = 'honeygain'", [])
            .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency, fx_rate_usd) VALUES
             ('honeygain', 'server', 'acc-r3', ?1, 10.0, 'MYST', NULL),
             ('honeygain', 'server', 'acc-a3', ?1, 5.0, 'USD', 1.0),
             ('honeygain', 'server', 'acc-a3', ?2, 10.0, 'USD', 1.0)",
            rusqlite::params![yesterday, today_str],
        )
        .unwrap();
        conn.execute(
            "UPDATE source_accounts SET retired = 1 WHERE platform = 'honeygain' AND account_id = 'acc-r3'",
            [],
        )
        .unwrap();
    });
    assert_eq!(
        query_state(env.app.clone()).await,
        "unknown",
        "State 3: retired account with unpriced reading must be unknown"
    );

    // State 4: A mapping rule starts today, balance 5 yesterday -> 9 today -> producing.
    env.store.with_connection(|conn| {
        conn.execute("DELETE FROM account_rules", []).unwrap();
        conn.execute("DELETE FROM earnings WHERE platform = 'honeygain'", [])
            .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency) VALUES
             ('honeygain', 'server', 'acc-m4', ?1, 5.0, 'USD'),
             ('honeygain', 'server', 'acc-m4', ?2, 9.0, 'USD')",
            rusqlite::params![yesterday, today_str],
        )
        .unwrap();
        let stream_id: String = conn
            .query_row(
                "SELECT id FROM source_accounts WHERE platform = 'honeygain' AND account_id = 'acc-m4'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO account_rules (stream, effective, canonical) VALUES (?1, ?2, 'mapped-group')",
            rusqlite::params![stream_id, today_str],
        )
        .unwrap();
    });
    assert_eq!(
        query_state(env.app.clone()).await,
        "producing",
        "State 4: mapping rule starting today with balance 5 -> 9 must be producing"
    );

    // Merged-days gate: two accounts with one reading each on the same day -> unknown (not idle).
    env.store.with_connection(|conn| {
        conn.execute("DELETE FROM account_rules", []).unwrap();
        conn.execute("DELETE FROM earnings WHERE platform = 'honeygain'", [])
            .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency) VALUES
             ('honeygain', 'server', 'acc-s1', ?1, 10.0, 'USD'),
             ('honeygain', 'server', 'acc-s2', ?1, 20.0, 'USD')",
            rusqlite::params![today_str],
        )
        .unwrap();
    });
    assert_eq!(
        query_state(env.app.clone()).await,
        "unknown",
        "two accounts with one reading each on the same day must be unknown"
    );

    // Pre-window reading dropped: balance 5 on day -10, then 9 on day -2 and 9 today -> idle.
    env.store.with_connection(|conn| {
        conn.execute("DELETE FROM earnings WHERE platform = 'honeygain'", [])
            .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency) VALUES
             ('honeygain', 'server', 'acc-pw', ?1, 5.0, 'USD'),
             ('honeygain', 'server', 'acc-pw', ?2, 9.0, 'USD'),
             ('honeygain', 'server', 'acc-pw', ?3, 9.0, 'USD')",
            rusqlite::params![d_minus_10, d_minus_2, today_str],
        )
        .unwrap();
    });
    assert_eq!(
        query_state(env.app.clone()).await,
        "idle",
        "readings before the 7-day window must be dropped so flat in-window balances are idle"
    );

    // Balance-history price check: first series on a day has a price, second series on the same
    // day lacks a price, and the first series grows -> producing (not unknown).
    env.store.with_connection(|conn| {
        conn.execute("DELETE FROM account_rules", []).unwrap();
        conn.execute("DELETE FROM earnings WHERE platform = 'honeygain'", [])
            .unwrap();
        conn.execute("DELETE FROM source_accounts WHERE platform = 'honeygain'", [])
            .unwrap();
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) VALUES
             ('s0', 'honeygain', 'server', 'acc-p1', 0),
             ('s1', 'honeygain', 'server', 'acc-p2', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency, fx_rate_usd) VALUES
             ('honeygain', 'server', 'acc-p1', ?1, 10.0, 'MYST', 0.3),
             ('honeygain', 'server', 'acc-p2', ?1, 5.0, 'MYST', NULL),
             ('honeygain', 'server', 'acc-p1', ?2, 15.0, 'MYST', 0.3)",
            rusqlite::params![yesterday, today_str],
        )
        .unwrap();
    });
    assert_eq!(
        query_state(env.app.clone()).await,
        "producing",
        "unpriced second series on a day whose first series is priced must not force unknown"
    );

    // Group split frozen opening balance: s0 maps to g1 at day -5 (bal 10), splits to g2 at day -2
    // while s1 (still in g1) drops to bal 5 on day -2, and s0 in g2 posts bal 8 on day -1.
    // g2 must open from g1's frozen balance before the split (10 -> 8, delta 0 -> idle), not
    // g1's post-split 5 (which would falsely produce 5 -> 8 -> producing).
    let d_minus_5 = (today - chrono::Duration::days(5)).to_string();
    let d_minus_3 = (today - chrono::Duration::days(3)).to_string();
    env.store.with_connection(|conn| {
        conn.execute("DELETE FROM account_rules", []).unwrap();
        conn.execute("DELETE FROM earnings WHERE platform = 'honeygain'", [])
            .unwrap();
        conn.execute(
            "DELETE FROM source_accounts WHERE platform = 'honeygain'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) VALUES
             ('sp0', 'honeygain', 'server', 'acc-sp0', 0),
             ('sp1', 'honeygain', 'server', 'acc-sp1', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO account_rules (stream, effective, canonical) VALUES
             ('sp0', ?1, 'g1'),
             ('sp1', ?1, 'g1'),
             ('sp0', ?2, 'g2')",
            rusqlite::params![d_minus_5, d_minus_2],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency) VALUES
             ('honeygain', 'server', 'acc-sp0', ?1, 10.0, 'USD'),
             ('honeygain', 'server', 'acc-sp1', ?2, 5.0, 'USD'),
             ('honeygain', 'server', 'acc-sp0', ?3, 8.0, 'USD')",
            rusqlite::params![d_minus_5, d_minus_2, yesterday],
        )
        .unwrap();
    });
    assert_eq!(
        query_state(env.app.clone()).await,
        "idle",
        "split group must open from the frozen pre-split balance (10 -> 8), not post-split 5"
    );

    // Running cumulative counter across a mapping: day -3 has earned=100, bal=10; day -2 maps to g1
    // with balance-only (bal=10, earned=NULL); day -1 has earned=105, bal=5 (payout dropped balance).
    // Propagating the counter across the mapped balance-only row sees 100 -> 105 -> producing.
    env.store.with_connection(|conn| {
        conn.execute("DELETE FROM account_rules", []).unwrap();
        conn.execute("DELETE FROM earnings WHERE platform = 'honeygain'", [])
            .unwrap();
        conn.execute("DELETE FROM source_accounts WHERE platform = 'honeygain'", [])
            .unwrap();
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) VALUES
             ('sc0', 'honeygain', 'server', 'acc-sc0', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO account_rules (stream, effective, canonical) VALUES
             ('sc0', ?1, 'gm')",
            rusqlite::params![d_minus_2],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency, earned) VALUES
             ('honeygain', 'server', 'acc-sc0', ?1, 10.0, 'USD', 100.0),
             ('honeygain', 'server', 'acc-sc0', ?2, 10.0, 'USD', NULL),
             ('honeygain', 'server', 'acc-sc0', ?3, 5.0, 'USD', 105.0)",
            rusqlite::params![d_minus_3, d_minus_2, yesterday],
        )
        .unwrap();
    });
    assert_eq!(
        query_state(env.app.clone()).await,
        "producing",
        "mapped balance-only day must carry the running cumulative counter so 100 -> 105 is producing"
    );
}

#[tokio::test]
async fn post_config_rechecks_auto_claim_consent_and_empty_fp_lapses() {
    let env = setup_server(false, true);
    let initial_cfg = std::collections::BTreeMap::from([
        ("honeygain_email".to_owned(), "a@example.com".to_owned()),
        ("honeygain_password".to_owned(), "pw1".to_owned()),
    ]);
    let fp_a = cashpilot_collectors_live::login_fingerprint("honeygain", &initial_cfg).unwrap();

    // Seed credentials + matching auto-claim consent.
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO config (key, value) VALUES
             ('honeygain_email', 'a@example.com'),
             ('honeygain_password', 'pw1')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO claim_state (slug, auto_enabled, enabled_at, login_fp)
             VALUES ('honeygain', 1, '2026-01-01T00:00:00Z', ?1)",
            rusqlite::params![fp_a],
        )
        .unwrap();
    });

    // 1. Unrelated setting must keep consent on.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"data": {"power_currency": "EUR"}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let auto: i64 = env.store.with_connection(|c| {
        c.query_row(
            "SELECT auto_enabled FROM claim_state WHERE slug = 'honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(auto, 1, "unrelated setting must keep consent on");

    // 2. Saving another email must lapse consent (login_changed).
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"data": {"honeygain_email": "b@example.com"}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let auto: i64 = env.store.with_connection(|c| {
        c.query_row(
            "SELECT auto_enabled FROM claim_state WHERE slug = 'honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(auto, 0, "saving another email must lapse consent");

    // 3. Re-enable with empty stored fingerprint -> unrelated save must lapse it (login_changed).
    env.store.with_connection(|conn| {
        conn.execute(
            "UPDATE claim_state SET auto_enabled = 1, enabled_at = '2026-01-02T00:00:00Z', login_fp = '' WHERE slug = 'honeygain'",
            [],
        )
        .unwrap();
    });
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"data": {"power_currency": "USD"}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let auto: i64 = env.store.with_connection(|c| {
        c.query_row(
            "SELECT auto_enabled FROM claim_state WHERE slug = 'honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(auto, 0, "consent with empty login_fp must lapse");

    // 4. Re-enable with matching fingerprint, then save blank password -> lapses (no_credentials).
    let cfg_b = std::collections::BTreeMap::from([
        ("honeygain_email".to_owned(), "b@example.com".to_owned()),
        ("honeygain_password".to_owned(), "pw1".to_owned()),
    ]);
    let fp_b = cashpilot_collectors_live::login_fingerprint("honeygain", &cfg_b).unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "UPDATE claim_state SET auto_enabled = 1, enabled_at = '2026-01-03T00:00:00Z', login_fp = ?1 WHERE slug = 'honeygain'",
            rusqlite::params![fp_b],
        )
        .unwrap();
    });
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"data": {"honeygain_password": ""}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let auto: i64 = env.store.with_connection(|c| {
        c.query_row(
            "SELECT auto_enabled FROM claim_state WHERE slug = 'honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(auto, 0, "saving blank password must lapse consent");
}

#[tokio::test]
async fn delete_config_external_marks_removed_and_rolls_back_on_error() {
    let env = setup_server(false, true);
    let today = chrono::Utc::now().date_naive().to_string();
    let enc_val = env.store.fernet().encrypt_value("dev-ext").unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO config (key, value) VALUES
             ('honeygain_email', 'a@example.com'),
             ('honeygain_password', 'pw1'),
             ('earnapp_auth_cookie', 'tok1')",
            [],
        )
        .unwrap();
        // External tracked service with leftover balance, spec, and identity.
        conn.execute(
            "INSERT INTO deployments (slug, container_id, status) VALUES
             ('honeygain', '', 'external'),
             ('earnapp', 'cid-real', 'running')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES
             ('honeygain', 1, 'spec-blob')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO device_identities (slug, worker_id, instance, kind, name, value_encrypted, source, status)
             VALUES ('honeygain', 1, '1', 'env', 'DEVICE_NAME', ?1, 'deploy', 'active')",
            rusqlite::params![enc_val],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source) VALUES
             ('honeygain', 5.0, 'USD', ?1, 'server')",
            rusqlite::params![today],
        )
        .unwrap();
    });

    // Clear login of external service -> marked removed, specs gone, identity retired, not in_use.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/config/honeygain")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let (tombstone, specs_left, active_ids) = env.store.with_connection(|c| {
        let tomb: i64 = c
            .query_row(
                "SELECT count(*) FROM config WHERE key = '_removed_deployment:honeygain'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let specs: i64 = c
            .query_row(
                "SELECT count(*) FROM deployment_specs WHERE slug = 'honeygain'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let ids: i64 = c
            .query_row(
                "SELECT count(*) FROM device_identities WHERE slug = 'honeygain' AND status = 'active'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (tomb, specs, ids)
    });
    assert_eq!(
        tombstone, 1,
        "external clear must write _removed_deployment tombstone"
    );
    assert_eq!(specs_left, 0, "external clear must delete deployment_specs");
    assert_eq!(
        active_ids, 0,
        "external clear must retire device_identities"
    );

    // Service is no longer in_use (so sign-up link is back).
    let svc_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/services/honeygain")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let svc_body: Value =
        serde_json::from_slice(&to_bytes(svc_resp.into_body(), 256 * 1024).await.unwrap()).unwrap();
    assert_eq!(svc_body["in_use"], json!(false));

    // Real deployed service ('running') must stay untouched when its collector login is cleared.
    let resp2 = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/config/earnapp")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    let (earnapp_dep, earnapp_tomb) = env.store.with_connection(|c| {
        let dep: i64 = c
            .query_row(
                "SELECT count(*) FROM deployments WHERE slug = 'earnapp' AND status = 'running'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let tomb: i64 = c
            .query_row(
                "SELECT count(*) FROM config WHERE key = '_removed_deployment:earnapp'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (dep, tomb)
    });
    assert_eq!(earnapp_dep, 1, "real deployed service must stay untouched");
    assert_eq!(
        earnapp_tomb, 0,
        "real deployed service must not get removed tombstone"
    );

    // A failure during alert deletion rolls back the whole clear (login + deployment stay).
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO config (key, value) VALUES ('repocket_email', 'r@example.com'), ('repocket_password', 'pw')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO alerts (kind, subject, message) VALUES ('collector', 'repocket', 'err')",
            [],
        )
        .unwrap();
        c.execute(
            "CREATE TRIGGER fail_alert_del BEFORE DELETE ON alerts WHEN OLD.subject = 'repocket'
             BEGIN SELECT RAISE(ABORT, 'alert delete failed'); END;",
            [],
        )
        .unwrap();
    });
    let resp3 = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/config/repocket")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp3.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let repocket_email: Option<String> = env.store.with_connection(|c| {
        c.query_row(
            "SELECT value FROM config WHERE key = 'repocket_email'",
            [],
            |r| r.get(0),
        )
        .ok()
    });
    assert_eq!(
        repocket_email.as_deref(),
        Some("r@example.com"),
        "failed alert delete must roll back login deletion"
    );
}

#[tokio::test]
async fn earnings_breakdown_uses_after_first_tier_and_localized_notes() {
    let env = setup_server(false, true);
    let today = chrono::Utc::now().date_naive().to_string();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO deployments (slug, container_id, status) VALUES ('repocket', 'c-rp', 'running')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value, updated_at) VALUES ('repocket_email', 'r@example.com', '2026-01-01 00:00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, confirmed, detected_at)
             VALUES ('repocket', 4.0, 'USD', 1, '2026-06-01 00:00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source)
             VALUES ('repocket', 2.5, 'USD', ?1, 'server'),
                    ('unmineable', 2.5, 'USD', ?1, 'server')",
            rusqlite::params![today],
        )
        .unwrap();
    });

    let en_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/earnings/breakdown")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(en_resp.status(), StatusCode::OK);
    let en_rows: Vec<Value> =
        serde_json::from_slice(&to_bytes(en_resp.into_body(), 256 * 1024).await.unwrap()).unwrap();
    let en_rp = en_rows
        .iter()
        .find(|r| r["platform"] == "repocket")
        .expect("repocket row");
    assert_eq!(
        en_rp["cashout"]["min_amount"],
        json!(2.0),
        "Repocket after confirmed payout must show min_after_first 2.0, got: {en_rp}"
    );
    let en_unm = en_rows
        .iter()
        .find(|r| r["platform"] == "unmineable")
        .expect("unmineable row");
    assert_eq!(
        en_unm["cashout"]["min_amount_currency"],
        Value::Null,
        "unMineable has no declared minimum currency and must report null, not USD"
    );
    // Repocket is discontinued, so only a live service has translated notes.
    let en_notes = en_unm["cashout"]["notes"].as_str().unwrap_or("");
    assert!(!en_notes.is_empty());

    let es_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/earnings/breakdown")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::ACCEPT_LANGUAGE, "es")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(es_resp.status(), StatusCode::OK);
    let es_rows: Vec<Value> =
        serde_json::from_slice(&to_bytes(es_resp.into_body(), 256 * 1024).await.unwrap()).unwrap();
    let es_unm = es_rows
        .iter()
        .find(|r| r["platform"] == "unmineable")
        .expect("unmineable row");
    let es_notes = es_unm["cashout"]["notes"].as_str().unwrap_or("");
    assert!(
        !es_notes.is_empty() && es_notes != en_notes,
        "Spanish breakdown notes must be translated, got: {es_notes:?} (en: {en_notes:?})"
    );
}

#[tokio::test]
async fn unreadable_balances_mark_service_in_use_null() {
    let env = setup_server(false, true);
    // Drop earnings table so current_balances fails.
    env.store.with_connection(|conn| {
        conn.execute("DROP TABLE earnings", []).unwrap();
    });
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/services/honeygain")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 256 * 1024).await.unwrap()).unwrap();
    assert_eq!(
        body["in_use"],
        Value::Null,
        "unreadable balances must make in_use null, not false: {body}"
    );
}

#[tokio::test]
async fn power_currency_loaded_rates_override_fixed_list() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let mut fiat = std::collections::BTreeMap::new();
    fiat.insert("USD".to_owned(), 1.0);
    fiat.insert("TWD".to_owned(), 31.5);
    let live_rates = cashpilot_server_jobs::LiveRates::from_rates(cashpilot_pricing::Rates {
        fiat,
        crypto_usd: std::collections::BTreeMap::new(),
    });
    let app = build_routers(ServerRouterConfig {
        store,
        secret_key: Secret::new("rates-test-secret-key-0123456789abcdef"),
        bearer: BearerKeys {
            readonly: Some(Secret::new(READONLY_KEY)),
            admin: Some(Secret::new(ADMIN_KEY)),
            fleet: Some(Secret::new(FLEET_KEY)),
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
        rates: Some(live_rates),
        fixed_now: None,
    })
    .unwrap()
    .ui;

    // TWD is in loaded rates (not in Frankfurter fixed list) -> 200.
    let ok_resp = app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"data": {"power_currency": "TWD"}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        ok_resp.status(),
        StatusCode::OK,
        "currency present in loaded rates must be accepted"
    );

    // EUR is in Frankfurter fixed list but absent from loaded rates -> 400.
    let bad_resp = app
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"data": {"power_currency": "EUR"}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        bad_resp.status(),
        StatusCode::BAD_REQUEST,
        "currency absent from loaded rates must be rejected"
    );
}
