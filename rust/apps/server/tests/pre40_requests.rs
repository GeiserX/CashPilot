use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{Method, Request, StatusCode, header},
    routing::{get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tower::ServiceExt;

const READONLY_KEY: &str = "fixture-ro-key";
const ADMIN_KEY: &str = "fixture-adm-key";
const FLEET_KEY: &str = "fixture-flt-key";
const METRICS_KEY: &str = "fixture-met-key";

struct TestEnv {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: Router,
    owner_cookie: String,
}

fn setup_server() -> TestEnv {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password("FixturePass123!").unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
            rusqlite::params![hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('viewer', ?1, 'viewer')",
            rusqlite::params![hash],
        )
        .unwrap();
    });

    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("fixture-secret-key"),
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
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();

    let owner_tok = routers.auth.sessions.create_token(1, "owner", Role::Owner);

    TestEnv {
        _dir: dir,
        store,
        app: routers.ui,
        owner_cookie: format!("cashpilot_session={owner_tok}"),
    }
}

async fn read_json(resp: axum::response::Response) -> (StatusCode, Value) {
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

fn load_all_3x_routes() -> Vec<(Method, String)> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../compat/http/routes.jsonl");
    let raw = std::fs::read_to_string(&path).unwrap();
    let mut routes = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let val: Value = serde_json::from_str(line).unwrap();
        let obj = val.as_object().unwrap();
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
    for (m, p) in [
        (Method::GET, "/api/earnings/accounts"),
        (Method::POST, "/api/earnings/accounts/preview"),
        (Method::POST, "/api/earnings/accounts/apply"),
        (Method::GET, "/api/star-prompt"),
        (Method::POST, "/api/star-prompt"),
    ] {
        routes.push((m, p.to_owned()));
    }
    routes
}

// ---------------------------------------------------------------------------
// Row 1: Unknown /api/* fallback returns 404 {"detail":"Not Found"} and
// all 182 3.x routes are mounted (none fall through to the unknown fallback).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn row1_unknown_api_fallback_returns_3x_404_and_no_3x_route_is_missing() {
    let env = setup_server();

    for (method, path) in [
        (Method::GET, "/api/unimplemented-route-check"),
        (Method::POST, "/api/unimplemented-route-check"),
        (Method::DELETE, "/api/does-not-exist"),
    ] {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, "localhost:8080")
            .header(header::COOKIE, &env.owner_cookie);
        if method != Method::GET {
            builder = builder.header(header::ORIGIN, "http://localhost:8080");
        }
        let resp = env
            .app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (status, body) = read_json(resp).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path} must be 404");
        assert_eq!(body, json!({"detail": "Not Found"}));
    }

    // Verify none of the 182 known 3.x routes hit the unknown-route fallback.
    let mut missing = Vec::new();
    for (method, path) in load_all_3x_routes() {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(&path)
            .header(header::HOST, "localhost:8080");
        if path == "/metrics" {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {METRICS_KEY}"));
        } else if path.starts_with("/api/workers/heartbeat")
            || path.starts_with("/api/workers/earnings-import")
            || path.starts_with("/api/workers/retire")
        {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"));
        } else {
            builder = builder.header(header::COOKIE, &env.owner_cookie);
            if method != Method::GET {
                builder = builder.header(header::ORIGIN, "http://localhost:8080");
            }
        }
        let resp = env
            .app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (status, body) = read_json(resp).await;
        if status == StatusCode::NOT_IMPLEMENTED
            || status == StatusCode::METHOD_NOT_ALLOWED
            || (status == StatusCode::NOT_FOUND && body == json!({"detail": "Not Found"}))
        {
            missing.push(format!("{method} {path} -> {status} {body}"));
        }
    }
    assert!(
        missing.is_empty(),
        "3.x routes missing in Rust router:\n{}",
        missing.join("\n")
    );
}

// ---------------------------------------------------------------------------
// Row 2: DeployRequest.rename_devices on POST /api/deploy/{slug}
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct FakeWorkerLog {
    deploys: Arc<Mutex<Vec<(String, Value)>>>,
}

async fn start_fake_worker() -> (SocketAddr, FakeWorkerLog) {
    let log = FakeWorkerLog::default();
    let app = Router::new()
        .route(
            "/api/containers/{slug}/deploy-checked",
            get(|| async { Json(json!({"expected_container": "aabbccddeeff1122"})) }).post(
                |State(log): State<FakeWorkerLog>,
                 axum::extract::Path(slug): axum::extract::Path<String>,
                 Json(body): Json<Value>| async move {
                    log.deploys
                        .lock()
                        .unwrap()
                        .push((format!("direct:{slug}"), body));
                    Json(json!({"container_id": "newcid1234567890"}))
                },
            ),
        )
        .route(
            "/api/containers/{slug}/deploy",
            post(
                |State(log): State<FakeWorkerLog>,
                 axum::extract::Path(slug): axum::extract::Path<String>,
                 Json(body): Json<Value>| async move {
                    log.deploys
                        .lock()
                        .unwrap()
                        .push((format!("direct:{slug}"), body));
                    Json(json!({"container_id": "newcid1234567890"}))
                },
            ),
        )
        .route(
            "/api/proxied/{slug}/{proxy_id}/deploy",
            get(|| async { Json(json!({"expected_container": "112233445566aabb"})) }).post(
                |State(log): State<FakeWorkerLog>,
                 axum::extract::Path((slug, pid)): axum::extract::Path<(String, i64)>,
                 Json(body): Json<Value>| async move {
                    log.deploys
                        .lock()
                        .unwrap()
                        .push((format!("proxied:{pid}:{slug}"), body));
                    Json(json!({"container_id": "newproxied123456"}))
                },
            ),
        )
        .with_state(log.clone());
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
        let _ = axum::serve(listener, app).await;
    });
    (addr, log)
}

#[tokio::test]
async fn row2_deploy_rename_devices_catalog_custom_unrecorded_and_proxied() {
    let (addr, log) = start_fake_worker().await;
    let env = setup_server();
    let wkey = env
        .store
        .fernet()
        .encrypt_value("fixture-worker-key")
        .unwrap();
    let sys_info = json!({
        "docker_available": true,
        "containers_listed": true,
        "proxied_listed": true,
        "routes_read": true,
        "features": ["proxy_tunnel", "proxied_if_running", "deploy_checked", "route_at_deploy"],
        "proxied": [{
            "proxy_id": 1,
            "slug": "honeygain",
            "status": "running",
            "held": false
        }]
    })
    .to_string();
    let containers = json!([{"slug": "honeygain", "status": "running"}]).to_string();
    let wid: i64 = env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, api_key_enc, key_confirmed, status, containers, system_info)
             VALUES ('box-a', ?1, 'cid-rename-test', ?2, 1, 'online', ?3, ?4)",
            rusqlite::params![format!("http://{addr}"), wkey, containers, sys_info],
        )
        .unwrap();
        conn.last_insert_rowid()
    });

    // (a) Running catalog service WITHOUT a deployment record:
    // rename_devices: false keeps legacy "cashpilot-cashpilot"; rename_devices: true renames to box suffix.
    let resp_keep = env
        .app
        .clone()
        .oneshot(
            Request::post(format!("/api/deploy/honeygain?worker_id={wid}"))
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "env": {"HONEYGAIN_EMAIL": "a@example.com", "HONEYGAIN_PASSWORD": "fixture-pw"},
                        "rename_devices": false
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, body) = read_json(resp_keep).await;
    assert_eq!(st, StatusCode::OK, "unrecorded keep failed: {body}");
    {
        let deploys = log.deploys.lock().unwrap();
        let (_, sent) = deploys.last().unwrap();
        assert_eq!(sent["env"]["HONEYGAIN_DEVICE_NAME"], "cashpilot-cashpilot");
    }

    // Remove the just-saved deployment_specs so we test (b) catalog WITH recorded legacy name,
    // plus proxied copy confirmation & refresh.
    let proxy_def_enc = env
        .store
        .fernet()
        .encrypt_value(
            &json!({"name": "p1", "kind": "socks5", "host": "192.0.2.10", "port": 1080})
                .to_string(),
        )
        .unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO proxies (id, definition_encrypted, state) VALUES (1, ?1, '{}')",
            rusqlite::params![proxy_def_enc],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO proxied_copies (proxy_id, worker_id, slug, acknowledged, runs_alone)
             VALUES (1, ?1, 'honeygain', '[\"account_risk\"]', 0)",
            rusqlite::params![wid],
        )
        .unwrap();
    });

    // With replace_existing: true, rename_devices: true, and no expected_containers,
    // confirmation must ask about BOTH direct copy "1" AND proxied copy "p1".
    let resp_confirm = env
        .app
        .clone()
        .oneshot(
            Request::post(format!("/api/deploy/honeygain?worker_id={wid}"))
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "env": {},
                        "replace_existing": true,
                        "rename_devices": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, confirm_body) = read_json(resp_confirm).await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "expected confirm 409: {confirm_body}"
    );
    assert_eq!(confirm_body["detail"]["error"], "confirm_deploy_targets");
    assert!(
        confirm_body["detail"]["expected_containers"]["p1"].is_string(),
        "confirm_deploy_targets must include proxied copy p1 when rename_devices=true: {confirm_body}"
    );

    // Now confirm both "1" and "p1" with rename_devices: true:
    // direct copy gets renamed device name AND proxied copy p1 is refreshed.
    log.deploys.lock().unwrap().clear();
    let expected = confirm_body["detail"]["expected_containers"].clone();
    let resp_rename = env
        .app
        .clone()
        .oneshot(
            Request::post(format!("/api/deploy/honeygain?worker_id={wid}"))
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "env": {},
                        "replace_existing": true,
                        "expected_containers": expected,
                        "rename_devices": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, rename_body) = read_json(resp_rename).await;
    assert_eq!(st, StatusCode::OK, "rename deploy failed: {rename_body}");
    {
        let deploys = log.deploys.lock().unwrap();
        let (_, direct_sent) = deploys
            .iter()
            .find(|(k, _)| k == "direct:honeygain")
            .expect("direct deploy sent");
        let new_name = direct_sent["env"]["HONEYGAIN_DEVICE_NAME"]
            .as_str()
            .unwrap();
        assert_ne!(new_name, "cashpilot-cashpilot");
        assert!(
            new_name.starts_with("cashpilot-cashpilot-"),
            "expected per-worker device name, got {new_name}"
        );
        assert!(
            deploys.iter().any(|(k, _)| k == "proxied:1:honeygain"),
            "proxied copy p1 must be refreshed when rename_devices=true; deploys={deploys:?}"
        );
    }

    // (c) Custom service with {hostname} template and recorded legacy name.
    let custom_def = json!({
        "name": "My Custom",
        "image": "alpine:latest",
        "env": [{"key": "NODE_NAME", "value": "node-{hostname}", "secret": false}],
        "command": "",
        "data_path": "",
        "mem_limit": ""
    })
    .to_string();
    let custom_enc = env.store.fernet().encrypt_value(&custom_def).unwrap();
    let custom_rec = json!({
        "image": "alpine:latest",
        "env": {"NODE_NAME": "node-cashpilot"}
    })
    .to_string();
    let custom_rec_enc = env.store.fernet().encrypt_value(&custom_rec).unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO custom_services (slug, definition_encrypted) VALUES ('custom-my-app', ?1)",
            rusqlite::params![custom_enc],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('custom-my-app', ?1, ?2)",
            rusqlite::params![wid, custom_rec_enc],
        )
        .unwrap();
    });
    log.deploys.lock().unwrap().clear();
    let resp_custom = env
        .app
        .clone()
        .oneshot(
            Request::post(format!("/api/deploy/custom-my-app?worker_id={wid}"))
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"rename_devices": true}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, custom_body) = read_json(resp_custom).await;
    assert_eq!(st, StatusCode::OK, "custom rename failed: {custom_body}");
    {
        let deploys = log.deploys.lock().unwrap();
        let (_, sent) = deploys.last().unwrap();
        let new_name = sent["env"]["NODE_NAME"].as_str().unwrap();
        assert_ne!(new_name, "node-cashpilot");
        assert!(
            new_name.starts_with("node-cashpilot-"),
            "expected renamed custom NODE_NAME, got {new_name}"
        );
    }
}

// ---------------------------------------------------------------------------
// Row 3: Python-lenient JSON on worker_routes::model routes
// ---------------------------------------------------------------------------

#[tokio::test]
async fn row3_worker_routes_model_accepts_python_lenient_json() {
    let env = setup_server();

    // Non-standard JSON values Python accepts in unknown keys / spec:
    // NaN, -Infinity, 1e400, 400-digit int, UTF-8 BOM, UTF-16LE, lone surrogate, >127 nesting.
    let big_400 = "9".repeat(400);
    let deep = format!(
        "{{\"command\":\"bogus\",\"spec\":{{\"nested\":{}1{}}}}}",
        "[".repeat(200),
        "]".repeat(200)
    );
    let mut utf16le = vec![0xFFu8, 0xFEu8];
    for u in r#"{"command":"bogus"}"#.encode_utf16() {
        utf16le.extend_from_slice(&u.to_le_bytes());
    }
    let lenient_bodies: Vec<(&str, Vec<u8>)> = vec![
        ("NaN", br#"{"command":"bogus","extra":NaN}"#.to_vec()),
        (
            "-Infinity",
            br#"{"command":"bogus","extra":-Infinity}"#.to_vec(),
        ),
        ("1e400", br#"{"command":"bogus","extra":1e400}"#.to_vec()),
        (
            "400-digit int",
            format!("{{\"command\":\"bogus\",\"extra\":{big_400}}}").into_bytes(),
        ),
        (
            "UTF-8 BOM",
            [b"\xef\xbb\xbf".as_slice(), br#"{"command":"bogus"}"#].concat(),
        ),
        ("UTF-16LE", utf16le),
        (
            "lone surrogate",
            br#"{"command":"bogus","extra":"\ud800"}"#.to_vec(),
        ),
        ("deep nesting 200", deep.into_bytes()),
    ];

    for (label, raw) in lenient_bodies {
        let resp = env
            .app
            .clone()
            .oneshot(
                Request::post("/api/workers/1/command")
                    .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(raw))
                    .unwrap(),
            )
            .await
            .unwrap();
        let (st, body) = read_json(resp).await;
        // Handler reaches unknown-command 400 ("bogus"), NOT 422 json_invalid!
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "{label}: expected 400 unknown command, got {st} {body}"
        );
        assert!(
            body["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("bogus"),
            "{label}: expected unknown command detail, got {body}"
        );
    }

    // Invalid UTF-8 and >4300-digit integer must return 400 "There was an error parsing the body"
    // (including for an unauthenticated caller on GuardDeferred route POST /api/workers/1/command,
    // which exercises BodyParseReject through enforce_server_auth).
    let huge_4301 = format!("{{\"command\":\"restart\",\"extra\":{}}}", "9".repeat(4301));
    for (label, raw, cookie) in [
        (
            "invalid utf8 (owner)",
            b"{\"command\":\"\x80\"}".to_vec(),
            Some(env.owner_cookie.as_str()),
        ),
        (
            "4301-digit int (owner)",
            huge_4301.as_bytes().to_vec(),
            Some(env.owner_cookie.as_str()),
        ),
        (
            "4301-digit int (unauthenticated GuardDeferred)",
            huge_4301.into_bytes(),
            None,
        ),
    ] {
        let mut builder = Request::post("/api/workers/1/command")
            .header(header::HOST, "localhost:8080")
            .header(header::ORIGIN, "http://localhost:8080")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(c) = cookie {
            builder = builder.header(header::COOKIE, c);
        }
        let resp = env
            .app
            .clone()
            .oneshot(builder.body(Body::from(raw)).unwrap())
            .await
            .unwrap();
        let (st, body) = read_json(resp).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{label}: got {st} {body}");
        assert_eq!(
            body,
            json!({"detail": "There was an error parsing the body"}),
            "{label}"
        );
    }
}

// ---------------------------------------------------------------------------
// Row 4: Content-Type check in s6a_support::model_body
// ---------------------------------------------------------------------------

#[tokio::test]
async fn row4_s6a_model_body_rejects_non_json_content_type() {
    let env = setup_server();

    let cases = [
        (
            Method::POST,
            "/api/custom-services",
            r#"{"name":"Test","image":"alpine:latest"}"#,
        ),
        (
            Method::PUT,
            "/api/custom-services/test",
            r#"{"name":"Test","image":"alpine:latest"}"#,
        ),
        (
            Method::POST,
            "/api/workers/1/runtime-choice",
            r#"{"choice":"runc"}"#,
        ),
        (
            Method::POST,
            "/api/deploy/honeygain/device-names",
            r#"{"env":{}}"#,
        ),
    ];

    for (method, path, payload) in cases {
        let resp = env
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                    .header(header::CONTENT_TYPE, "text/plain")
                    .body(Body::from(payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        let (st, body) = read_json(resp).await;
        assert_eq!(
            st,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{method} {path} must reject text/plain with 422, got {st} {body}"
        );
        assert_eq!(body["detail"][0]["type"], "model_attributes_type");
        assert_eq!(body["detail"][0]["loc"], json!(["body"]));
    }
}

// ---------------------------------------------------------------------------
// Row 5: JSON syntax before path/query validation (CashPilot-73jg)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn row5_malformed_json_clears_earlier_path_and_query_errors() {
    let env = setup_server();

    for (method, path) in [
        (Method::PATCH, "/api/users/abc"),
        (Method::POST, "/api/workers/abc/runtime-choice"),
        (
            Method::POST,
            "/api/deploy/honeygain/device-names?worker_id=abc",
        ),
    ] {
        let resp = env
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(path)
                    .header(header::HOST, "localhost:8080")
                    .header(header::ORIGIN, "http://localhost:8080")
                    .header(header::COOKIE, &env.owner_cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{bad"))
                    .unwrap(),
            )
            .await
            .unwrap();
        let (st, body) = read_json(resp).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{method} {path}");
        let items = body["detail"].as_array().expect("422 detail array");
        assert_eq!(
            items.len(),
            1,
            "{method} {path}: expected only json_invalid, got {body}"
        );
        assert_eq!(items[0]["type"], "json_invalid", "{method} {path}: {body}");
    }
}

// ---------------------------------------------------------------------------
// Row 7: Query and body errors together on wallet-seed/reveal
// ---------------------------------------------------------------------------

#[tokio::test]
async fn row7_wallet_seed_reveal_collects_query_and_body_errors_together() {
    let env = setup_server();

    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/services/storj/wallet-seed/reveal?worker_id=abc")
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"step_up_password":123}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, body) = read_json(resp).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    let items = body["detail"].as_array().expect("422 detail array");
    let locs: Vec<&Value> = items.iter().map(|i| &i["loc"]).collect();
    assert!(
        locs.contains(&&json!(["query", "worker_id"]))
            && locs.contains(&&json!(["body", "step_up_password"])),
        "expected both query and body errors, got {body}"
    );

    // Malformed JSON still returns only json_invalid.
    let resp_bad = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/services/storj/wallet-seed/reveal?worker_id=abc")
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{bad"))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, body) = read_json(resp_bad).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    let items = body["detail"].as_array().unwrap();
    assert_eq!(items.len(), 1, "expected only json_invalid, got {body}");
    assert_eq!(items[0]["type"], "json_invalid");
}

// ---------------------------------------------------------------------------
// Row 9: Forget when system_info holds NaN
// ---------------------------------------------------------------------------

#[tokio::test]
async fn row9_forget_accepts_nan_in_worker_system_info() {
    // No other test here deploys EarnApp: deploy locks are shared by the whole test process.
    let env = setup_server();

    let spec_enc = env.store.fernet().encrypt_value("{}").unwrap();
    let sys_info_nan = r#"{"docker_available": true, "containers_listed": true, "proxied": [], "proxied_listed": true, "routes_read": true, "cpu_temp": NaN}"#;
    let wid: i64 = env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, last_heartbeat, containers, apps, system_info)
             VALUES ('box-nan', 'http://127.0.0.1:9999', 'cid-nan', 'online', datetime('now'), '[]', '[]', ?1)",
            rusqlite::params![sys_info_nan],
        )
        .unwrap();
        let wid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO deployments (slug, container_id, deployed_at, status)
             VALUES ('earnapp', 'oldcid', datetime('now', '-2 hours'), 'running')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at)
             VALUES ('earnapp', ?1, ?2, datetime('now', '-2 hours'))",
            rusqlite::params![wid, spec_enc],
        )
        .unwrap();
        wid
    });

    // Per-box forget succeeds despite NaN in system_info.
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::delete(format!("/api/deployments/earnapp?worker_id={wid}"))
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, body) = read_json(resp).await;
    assert_eq!(st, StatusCode::OK, "per-box forget with NaN failed: {body}");
    assert_eq!(body, json!({"status": "forgotten"}));

    // Re-seed and test whole-service forget with NaN in system_info.
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO deployments (slug, container_id, deployed_at, status)
             VALUES ('earnapp', 'oldcid', datetime('now', '-2 hours'), 'running')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at)
             VALUES ('earnapp', ?1, ?2, datetime('now', '-2 hours'))",
            rusqlite::params![wid, spec_enc],
        )
        .unwrap();
    });
    let resp_all = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/deployments/earnapp")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, body) = read_json(resp_all).await;
    assert_eq!(
        st,
        StatusCode::OK,
        "whole-service forget with NaN failed: {body}"
    );
    assert_eq!(body, json!({"status": "forgotten"}));
}

// ---------------------------------------------------------------------------
// Review Finding 1: Non-ASCII byte in a sibling cookie must not sign the user
// out on pages or API routes through the full router.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn review_f1_non_ascii_sibling_cookie_keeps_session_on_full_router() {
    let env = setup_server();
    let mut raw = env.owner_cookie.as_bytes().to_vec();
    raw.extend_from_slice(b"; other=\xe9; cp-lang=es");
    let cookie_val = axum::http::HeaderValue::from_bytes(&raw).unwrap();

    // Page route (/setup): must render 200 in Spanish, not 303 to /login.
    let page_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/setup")
                .header(header::HOST, "localhost:8080")
                .header(header::COOKIE, cookie_val.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        page_resp.status(),
        StatusCode::OK,
        "page with non-ASCII sibling cookie must stay signed in"
    );
    let page_html = String::from_utf8(
        to_bytes(page_resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        page_html.contains("Añadir servicios"),
        "page must render in Spanish from cp-lang=es"
    );

    // API route (/api/services): must answer 200, not 401.
    let api_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/services")
                .header(header::HOST, "localhost:8080")
                .header(header::COOKIE, cookie_val)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        api_resp.status(),
        StatusCode::OK,
        "API with non-ASCII sibling cookie must stay signed in"
    );
}

// ---------------------------------------------------------------------------
// Review Finding 2: Deeply nested 422 on secret prefixes must never echo
// secrets in the response body.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn review_f2_deeply_nested_422_never_echoes_secrets_on_secret_prefixes() {
    let env = setup_server();
    let nest_open = "[".repeat(200);
    let nest_close = "]".repeat(200);
    let typed = "typed-by-the-caller";

    // 1. POST /api/workers/1/command missing `command`, with step_up_password and 200 nested lists.
    let cmd_body = format!(r#"{{"step_up_password":"{typed}","extra":{nest_open}1{nest_close}}}"#);
    let cmd_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/1/command")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(cmd_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cmd_resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let cmd_text = String::from_utf8(
        to_bytes(cmd_resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        !cmd_text.contains(typed),
        "422 on /api/workers/1/command must not echo password: {cmd_text}"
    );

    // 2. POST /api/deploy/honeygain with wrong env value and 200 nested lists.
    let deploy_body = format!(
        r#"{{"env":{{"HONEYGAIN_PASSWORD":"{typed}","BAD":1}},"extra":{nest_open}1{nest_close}}}"#
    );
    let deploy_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/deploy/honeygain")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(deploy_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deploy_resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let deploy_text = String::from_utf8(
        to_bytes(deploy_resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        !deploy_text.contains(typed),
        "422 on /api/deploy/honeygain must not echo env secret: {deploy_text}"
    );
}

// ---------------------------------------------------------------------------
// Review Finding 3: Integers beyond 64 bits and NaN in text fields must
// return 422 string_type, never be accepted as strings or treated as null.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn review_f3_big_int_and_nan_in_text_fields_return_string_type_422() {
    let env = setup_server();
    let big = "9".repeat(40);
    let cases = [
        ("env big int", format!(r#"{{"env":{{"K":{big}}}}}"#)),
        ("env NaN", r#"{"env":{"K":NaN}}"#.to_owned()),
        ("image big int", format!(r#"{{"image":{big}}}"#)),
        ("image NaN", r#"{"image":NaN}"#.to_owned()),
        (
            "step_up_password big int",
            format!(r#"{{"step_up_password":{big}}}"#),
        ),
        (
            "step_up_password NaN",
            r#"{"step_up_password":NaN}"#.to_owned(),
        ),
        (
            "route_acknowledged big int",
            format!(r#"{{"route_acknowledged":[{big}]}}"#),
        ),
        (
            "route_acknowledged NaN",
            r#"{"route_acknowledged":[NaN]}"#.to_owned(),
        ),
        (
            "expected_containers big int",
            format!(r#"{{"expected_containers":{{"1":{big}}}}}"#),
        ),
        (
            "wallet_seed phrase big int",
            format!(r#"{{"wallet_seed":{{"mode":"import","phrase":{big}}}}}"#),
        ),
        (
            "wallet_seed phrase NaN",
            r#"{"wallet_seed":{"mode":"import","phrase":NaN}}"#.to_owned(),
        ),
    ];

    for (label, payload) in cases {
        let resp = env
            .app
            .clone()
            .oneshot(
                Request::post("/api/deploy/honeygain")
                    .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        let (st, body) = read_json(resp).await;
        assert_eq!(
            st,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{label}: expected 422 string_type, got {st} {body}"
        );
        assert_eq!(
            body["detail"][0]["type"], "string_type",
            "{label}: expected string_type, got {body}"
        );
    }
}

// ---------------------------------------------------------------------------
// Review Finding 5: Routed deploy with rename_devices=true refreshes a second
// plain proxied copy without deadlocking on the deploy lock.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn review_f5_routed_rename_refreshes_second_plain_copy_with_timeout() {
    let (addr, log) = start_fake_worker().await;
    let env = setup_server();
    let wkey = env
        .store
        .fernet()
        .encrypt_value("fixture-worker-key")
        .unwrap();
    let sys_info = json!({
        "docker_available": true,
        "containers_listed": true,
        "proxied_listed": true,
        "routes_read": true,
        "features": ["proxy_tunnel", "proxied_if_running", "deploy_checked", "route_at_deploy"],
        "proxied": [
            {"proxy_id": 1, "slug": "honeygain", "status": "running", "held": false, "routed": true},
            {"proxy_id": 2, "slug": "honeygain", "status": "running", "held": false, "routed": false}
        ]
    })
    .to_string();
    let p1_enc = env
        .store
        .fernet()
        .encrypt_value(
            &json!({"name": "p1", "kind": "socks5", "host": "192.0.2.10", "port": 1080})
                .to_string(),
        )
        .unwrap();
    let p2_enc = env
        .store
        .fernet()
        .encrypt_value(
            &json!({"name": "p2", "kind": "socks5", "host": "192.0.2.11", "port": 1080})
                .to_string(),
        )
        .unwrap();
    let rec_enc = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "image": "honeygain/honeygain:0.9.0@sha256:159d120caac9f482074d3e8d82d4cc247cd07e65af37bcc8e6b89c60674d5ed4",
                "env": {
                    "HONEYGAIN_EMAIL": "a@example.com",
                    "HONEYGAIN_PASSWORD": "fixture-pw",
                    "HONEYGAIN_DEVICE_NAME": "cashpilot-cashpilot"
                },
                "route": {"proxy_id": 1, "acknowledged": ["account_risk"]}
            })
            .to_string(),
        )
        .unwrap();
    let wid: i64 = env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, api_key_enc, key_confirmed, status, containers, system_info)
             VALUES ('box-routed', ?1, 'cid-routed-rename', ?2, 1, 'online', '[]', ?3)",
            rusqlite::params![format!("http://{addr}"), wkey, sys_info],
        )
        .unwrap();
        let wid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO proxies (id, definition_encrypted, state) VALUES (1, ?1, '{}')",
            rusqlite::params![p1_enc],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO proxies (id, definition_encrypted, state) VALUES (2, ?1, '{}')",
            rusqlite::params![p2_enc],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO proxied_copies (proxy_id, worker_id, slug, acknowledged, runs_alone)
             VALUES (1, ?1, 'honeygain', '[\"account_risk\"]', 1)",
            rusqlite::params![wid],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO proxied_copies (proxy_id, worker_id, slug, acknowledged, runs_alone)
             VALUES (2, ?1, 'honeygain', '[\"account_risk\"]', 0)",
            rusqlite::params![wid],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('honeygain', ?1, ?2)",
            rusqlite::params![wid, rec_enc],
        )
        .unwrap();
        wid
    });

    let resp = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        env.app.clone().oneshot(
            Request::post(format!("/api/deploy/honeygain?worker_id={wid}"))
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "env": {},
                        "route": 1,
                        "route_acknowledged": ["account_risk"],
                        "replace_existing": true,
                        "expected_containers": {
                            "p1": "112233445566aabb",
                            "p2": "112233445566aabb"
                        },
                        "rename_devices": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        ),
    )
    .await
    .expect("routed rename timed out (likely deploy lock deadlock)")
    .unwrap();
    let (st, body) = read_json(resp).await;
    assert_eq!(st, StatusCode::OK, "routed rename failed: {body}");
    let deploys = log.deploys.lock().unwrap();
    assert!(
        deploys.iter().any(|(k, _)| k == "proxied:1:honeygain"),
        "primary routed copy p1 must be deployed; deploys={deploys:?}"
    );
    assert!(
        deploys.iter().any(|(k, _)| k == "proxied:2:honeygain"),
        "second plain copy p2 must be refreshed on routed rename; deploys={deploys:?}"
    );
}

// ---------------------------------------------------------------------------
// Review Finding 7: HEAD /api/update-info and HEAD /api/services/{slug}/producer-state
// must return 405 Method Not Allowed as in 3.x, never 500.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn review_f7_head_on_update_info_and_producer_state_returns_405() {
    let env = setup_server();
    for path in ["/api/update-info", "/api/services/honeygain/producer-state"] {
        let resp = env
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::HEAD)
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "HEAD {path} must return 405, got {}",
            resp.status()
        );
    }
}

// ---------------------------------------------------------------------------
// Review Finding 9: Other readers (load_worker) must decode system_info with NaN
// so worker features are preserved instead of degrading to empty {}.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn review_f9_load_worker_preserves_features_when_system_info_has_nan() {
    let env = setup_server();
    let sys_info_nan =
        r#"{"docker_available": true, "features": ["wallet_seed_file"], "cpu_temp": NaN}"#;
    let wid: i64 = env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, system_info)
             VALUES ('box-nan-feat', 'http://192.0.2.50:9999', 'cid-nan-feat', 'online', ?1)",
            rusqlite::params![sys_info_nan],
        )
        .unwrap();
        conn.last_insert_rowid()
    });

    // POST /api/services/sia-hostd/wallet-seed/reveal with no step_up_password:
    // If load_worker parsed features properly, it passes the wallet_seed_file check
    // and reaches 403 step_up_required (NOT 409 worker_too_old_keep_seed).
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post(format!(
                "/api/services/sia-hostd/wallet-seed/reveal?worker_id={wid}"
            ))
            .header(header::HOST, "localhost:8080")
            .header(header::ORIGIN, "http://localhost:8080")
            .header(header::COOKIE, &env.owner_cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap(),
        )
        .await
        .unwrap();
    let (st, body) = read_json(resp).await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "load_worker with NaN must preserve wallet_seed_file feature and reach 403 step_up_required, got {st} {body}"
    );
    assert_eq!(body["detail"]["error"], "step_up_required");
}

// ---------------------------------------------------------------------------
// Review extra: wallet-seed/reveal must refuse a caller without an owner session
// (e.g. an admin Bearer API key).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn review_wallet_seed_reveal_refuses_bearer_api_key_without_session() {
    let env = setup_server();
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/services/storj/wallet-seed/reveal")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"step_up_password":"FixturePass123!"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, body) = read_json(resp).await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "wallet-seed/reveal must refuse Bearer API key without owner session, got {st} {body}"
    );
}

// ---------------------------------------------------------------------------
// A confirmed rename that stops right after the new record is saved (here: the next
// database write fails) must leave the proxied copies marked, so a retry finds them.
// ---------------------------------------------------------------------------

async fn rename_that_stops_after_the_record(routed: bool) {
    let (addr, log) = start_fake_worker().await;
    let env = setup_server();
    let seal = |text: String| env.store.fernet().encrypt_value(&text).unwrap();
    let sys_info = json!({
        "docker_available": true,
        "containers_listed": true,
        "proxied_listed": true,
        "routes_read": true,
        "features": ["proxy_tunnel", "proxied_if_running", "deploy_checked", "route_at_deploy"],
        "proxied": [
            {"proxy_id": 1, "slug": "honeygain", "status": "running", "held": false, "routed": routed},
            {"proxy_id": 2, "slug": "honeygain", "status": "running", "held": false, "routed": false}
        ]
    });
    let containers = if routed {
        json!([])
    } else {
        json!([{"slug": "honeygain", "status": "running"}])
    };
    let mut record = json!({
        "image": "honeygain/honeygain:0.9.0@sha256:159d120caac9f482074d3e8d82d4cc247cd07e65af37bcc8e6b89c60674d5ed4",
        "env": {
            "HONEYGAIN_EMAIL": "a@example.com",
            "HONEYGAIN_PASSWORD": "typed-by-the-caller",
            "HONEYGAIN_DEVICE_NAME": "cashpilot-cashpilot"
        }
    });
    if routed {
        record["route"] = json!({"proxy_id": 1, "acknowledged": ["account_risk"]});
    }
    let wid: i64 = env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, api_key_enc, key_confirmed, status, containers, system_info)
             VALUES ('box', ?1, 'cid-rename-stops', ?2, 1, 'online', ?3, ?4)",
            rusqlite::params![
                format!("http://{addr}"),
                seal("fixture-worker-key".into()),
                containers.to_string(),
                sys_info.to_string()
            ],
        )
        .unwrap();
        let wid = conn.last_insert_rowid();
        for pid in [1, 2] {
            let host = format!("192.0.2.{pid}");
            let definition = json!({"name": format!("p{pid}"), "kind": "socks5", "host": host, "port": 1080});
            conn.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (?1, ?2, '{}')",
                rusqlite::params![pid, seal(definition.to_string())],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, acknowledged, runs_alone)
                 VALUES (?1, ?2, 'honeygain', '[\"account_risk\"]', 0)",
                rusqlite::params![pid, wid],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('honeygain', ?1, ?2)",
            rusqlite::params![wid, seal(record.to_string())],
        )
        .unwrap();
        wid
    });

    let mut request = json!({"env": {}, "replace_existing": true, "rename_devices": true});
    if routed {
        request["route"] = json!(1);
        request["route_acknowledged"] = json!(["account_risk"]);
    }
    let deploy = |body: Value| {
        env.app.clone().oneshot(
            Request::post(format!("/api/deploy/honeygain?worker_id={wid}"))
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    };
    let (status, asked) = read_json(deploy(request.clone()).await.unwrap()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{asked}");
    request["expected_containers"] = asked["detail"]["expected_containers"].clone();
    env.store.with_connection(|conn| {
        conn.execute_batch(
            "CREATE TABLE fixture_saved (slug TEXT);
             CREATE TRIGGER fixture_save AFTER INSERT ON deployment_specs
               BEGIN INSERT INTO fixture_saved VALUES (NEW.slug); END;
             CREATE TRIGGER fixture_stop_insert BEFORE INSERT ON device_identities
               WHEN EXISTS (SELECT 1 FROM fixture_saved)
               BEGIN SELECT RAISE(ABORT, 'fixture stop'); END;
             CREATE TRIGGER fixture_stop_delete BEFORE DELETE ON device_identities
               WHEN EXISTS (SELECT 1 FROM fixture_saved)
               BEGIN SELECT RAISE(ABORT, 'fixture stop'); END;",
        )
        .unwrap();
    });
    let (status, body) = read_json(deploy(request).await.unwrap()).await;
    assert!(
        status.is_server_error(),
        "the deploy had to stop: {status} {body}"
    );
    let sent = log.deploys.lock().unwrap().clone();
    assert!(
        !sent
            .iter()
            .any(|(target, _)| target == "proxied:2:honeygain"),
        "the copy must not be rebuilt yet: {sent:?}"
    );

    let marks: Vec<(i64, i64)> = env.store.with_connection(|conn| {
        conn.prepare("SELECT proxy_id, rename_pending FROM proxied_copies ORDER BY proxy_id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    });
    // A routed copy is the service itself: it has the new name already.
    let first = i64::from(!routed);
    assert_eq!(marks, [(1, first), (2, 1)]);
}

#[tokio::test]
async fn rename_that_stops_early_leaves_the_copies_marked() {
    rename_that_stops_after_the_record(false).await;
}

#[tokio::test]
async fn routed_rename_that_stops_early_leaves_the_other_copies_marked() {
    rename_that_stops_after_the_record(true).await;
}

// ---------------------------------------------------------------------------
// Of several cookies with one name, 3.x (Starlette) uses the last one.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_last_session_cookie_counts() {
    let env = setup_server();
    let good = &env.owner_cookie;
    let other = "cashpilot_session=not-a-session";
    for (cookies, expected) in [
        (vec![format!("{other}; {good}")], StatusCode::OK),
        (vec![format!("{good}; {other}")], StatusCode::UNAUTHORIZED),
        (vec![other.to_owned(), good.clone()], StatusCode::OK),
    ] {
        let mut request = Request::get("/api/services").header(header::HOST, "localhost:8080");
        for cookie in &cookies {
            request = request.header(header::COOKIE, cookie);
        }
        let response = env
            .app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{cookies:?}");
    }
}

// ---------------------------------------------------------------------------
// A number where a proxied entry's name belongs makes the report malformed (3.x),
// also after the conversion that turns NaN into null and a huge integer into text.
// ---------------------------------------------------------------------------

#[test]
fn a_number_as_proxied_name_keeps_the_report_partial() {
    use cashpilot_server::placement::{decode_info, heartbeat_partial};
    for name in [
        "NaN",
        "-Infinity",
        "7",
        "1.5",
        "123456789012345678901234567890",
    ] {
        for key in ["slug", "service"] {
            let raw = format!(r#"{{"proxied": [{{"slug": "a"}}, {{"{key}": {name}}}]}}"#);
            let info = decode_info(Some(&raw)).unwrap();
            assert!(heartbeat_partial(&info), "{raw}");
        }
    }
    for fine in [
        r#"{"proxied": [{"slug": "a", "service": null, "cpu": NaN}], "temp": NaN}"#,
        r#"{"proxied": []}"#,
        "{}",
    ] {
        assert!(
            !heartbeat_partial(&decode_info(Some(fine)).unwrap()),
            "{fine}"
        );
    }
}

#[tokio::test]
async fn raw_command_spec_env_rejects_non_string_values() {
    let env = setup_server();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, name, client_id, url, status, key_confirmed, containers, system_info) \
             VALUES (1, 'box-a', 'cid-a', 'http://10.0.0.5:8080', 'online', 1, '[]', '{}')",
            [],
        )
        .unwrap();
    });
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/1/command")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"command":"deploy","spec":{"env":{"BIG":99999999999999999999,"NUM":42,"FLAG":true}}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, body) = read_json(resp).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let details = body["detail"].as_array().expect("422 detail array");
    for key in ["BIG", "NUM", "FLAG"] {
        assert!(
            details.iter().any(|e| {
                e["type"] == "string_type" && e["loc"] == json!(["body", "spec", "env", key])
            }),
            "missing string_type for spec.env.{key}: {body}"
        );
    }
}

#[tokio::test]
async fn raw_command_stop_ignores_spec_env_numbers_and_writer_deploy_gets_403() {
    let env = setup_server();
    // 1. stop ignores spec.env numbers (reaches worker lookup -> 404, not 422).
    let stop_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/999/command")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"command":"stop","slug":"honeygain","spec":{"env":{"N":1,"BIG":99999999999999999999}}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, body) = read_json(stop_resp).await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "stop must ignore spec.env: {body}"
    );

    // 2. Unknown command gets 400, not 422.
    let unknown_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/999/command")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"command":"bogus","slug":"honeygain","spec":{"env":{"N":1}}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, body) = read_json(unknown_resp).await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "unknown command must return 400, not 422: {body}"
    );

    // 3. Writer sending deploy with non-string spec.env gets 403 (role check precedes spec.env).
    let writer_id: i64 = env.store.with_connection(|conn| {
        let hash = hash_password("FixturePass123!").unwrap();
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('writer', ?1, 'writer')",
            rusqlite::params![hash],
        )
        .unwrap();
        conn.last_insert_rowid()
    });
    let writer_tok = cashpilot_server_auth::SessionManager::new(
        &Secret::new("fixture-secret-key"),
        0.0,
        SecureCookiePolicy::Never,
    )
    .create_token(writer_id, "writer", Role::Writer);
    let writer_cookie = format!("cashpilot_session={writer_tok}");
    let writer_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/999/command")
                .header(header::COOKIE, &writer_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"command":"deploy","slug":"honeygain","spec":{"env":{"N":1}}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, body) = read_json(writer_resp).await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "writer deploy must be refused with 403 before spec.env check: {body}"
    );

    // 4. Owner deploy with non-string spec.env still gets 422 string_type.
    let deploy_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/workers/999/command")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"command":"deploy","slug":"honeygain","spec":{"env":{"BIG":99999999999999999999,"N":1}}}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, body) = read_json(deploy_resp).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let details = body["detail"].as_array().expect("422 detail array");
    for key in ["BIG", "N"] {
        assert!(
            details.iter().any(|e| {
                e["type"] == "string_type" && e["loc"] == json!(["body", "spec", "env", key])
            }),
            "missing string_type for spec.env.{key}: {body}"
        );
    }
}

#[tokio::test]
async fn nan_in_system_info_preserves_phone_and_worker_metadata_in_answers() {
    let env = setup_server();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, name, client_id, url, status, key_confirmed, containers, apps, system_info) \
             VALUES (1, 'phone-a', 'cid-phone', 'http://10.0.0.5:8080', 'offline', 1, '[]', '[]', \
                     '{\"device_type\":\"android\",\"temp\":NaN,\"egress_ip\":\"8.8.4.4\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workers (id, name, client_id, url, status, key_confirmed, containers, apps, system_info) \
             VALUES (2, 'box-a', 'cid-box', 'http://10.0.0.6:8080', 'online', 1, '[]', '[]', \
                     '{\"docker_available\":true,\"temp\":NaN,\"egress_ip\":\"8.8.8.8\"}')",
            [],
        )
        .unwrap();
    });

    // 1. /api/usage must not list the offline phone as a server.
    let usage_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/usage?days=1")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, usage) = read_json(usage_resp).await;
    assert_eq!(st, StatusCode::OK, "{usage}");
    let servers = usage["servers"].as_array().expect("usage servers array");
    assert!(
        !servers.iter().any(|w| w["name"] == "phone-a"),
        "offline phone with NaN must not appear as a server in /api/usage: {usage}"
    );
    assert!(
        servers.iter().any(|w| w["name"] == "box-a"),
        "online docker worker must appear in /api/usage: {usage}"
    );

    // 2. /api/workers must preserve system_info fields when NaN is present.
    let workers_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/workers")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (st, body) = read_json(workers_resp).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let list = body.as_array().expect("workers array");
    let phone = list
        .iter()
        .find(|w| w["name"] == "phone-a")
        .expect("phone-a in /api/workers");
    assert_eq!(phone["system_info"]["device_type"], "android", "{phone}");

    // 3. known_egress_ips must read Docker worker egress_ip despite NaN and skip phone.
    let ips = env.store.known_egress_ips().unwrap();
    assert!(
        ips.contains(&"8.8.8.8".to_owned()),
        "docker worker egress_ip must be kept despite NaN: {ips:?}"
    );
    assert!(
        !ips.contains(&"8.8.4.4".to_owned()),
        "phone egress_ip must be excluded: {ips:?}"
    );
}

#[tokio::test]
async fn bool_field_float_errors_match_pydantic() {
    let env = setup_server();
    for (raw_val, expected_type, expected_msg) in [
        ("0.5", "bool_type", "Input should be a valid boolean"),
        ("Infinity", "bool_type", "Input should be a valid boolean"),
        ("-Infinity", "bool_type", "Input should be a valid boolean"),
        ("1e300", "bool_type", "Input should be a valid boolean"),
        (
            "9223372036854775808.0",
            "bool_type",
            "Input should be a valid boolean",
        ),
        (
            "-9223372036854775808.0",
            "bool_type",
            "Input should be a valid boolean",
        ),
        (
            "2.0",
            "bool_parsing",
            "Input should be a valid boolean, unable to interpret input",
        ),
        (
            "-1.0",
            "bool_parsing",
            "Input should be a valid boolean, unable to interpret input",
        ),
    ] {
        let payload = format!(r#"{{"command":"deploy","allow_shared_identity":{raw_val}}}"#);
        let resp = env
            .app
            .clone()
            .oneshot(
                Request::post("/api/workers/1/command")
                    .header(header::COOKIE, &env.owner_cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        let (st, body) = read_json(resp).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{raw_val}: {body}");
        let err = &body["detail"][0];
        assert_eq!(err["type"], expected_type, "{raw_val}: {body}");
        assert_eq!(err["msg"], expected_msg, "{raw_val}: {body}");
    }
}
