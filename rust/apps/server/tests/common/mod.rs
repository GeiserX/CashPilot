//! Shared helpers for live server action integration tests.
#![allow(dead_code)]

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::IntoResponse,
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

pub const CID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub const ALL_WORKER_FEATURES: &str = r#"["instances","proxy_tunnel","route_at_deploy","proxied_isolation","wallet_seed_file","proxied_if_running","copy_volumes","fence_gated"]"#;

pub type DisconnectLog = Arc<Mutex<Vec<(String, String, Option<String>)>>>;

pub fn runtime_secret(prefix: &str, seed: u32) -> String {
    format!("{prefix}-{seed:08x}-{}", "x".repeat(16))
}

pub fn runtime_pw() -> String {
    format!("{}{}{}", "StepUp", "Pass", 987)
}

pub struct TestEnv {
    pub image_updates: Arc<cashpilot_server::action_routes::ImageUpdateJob>,
    pub _dir: tempfile::TempDir,
    pub store: Arc<ServerStore>,
    pub app: Router,
    pub owner_cookie: String,
    pub writer_cookie: String,
    pub viewer_cookie: String,
    pub fleet_key: String,
}

pub fn setup_server() -> TestEnv {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password(&runtime_pw()).unwrap();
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

    let fleet_key = runtime_secret("flt", 33);
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new(runtime_secret("sec", 11)),
        bearer: BearerKeys {
            readonly: Some(Secret::new(runtime_secret("ro", 1))),
            admin: Some(Secret::new(runtime_secret("adm", 2))),
            fleet: Some(Secret::new(fleet_key.clone())),
            metrics: Some(Secret::new(runtime_secret("met", 4))),
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        fixed_now: None,
        rates: None,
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

    TestEnv {
        _dir: dir,
        store,
        app: routers.ui,
        image_updates: routers.image_updates,
        owner_cookie: format!("cashpilot_session={owner_tok}"),
        writer_cookie: format!("cashpilot_session={writer_tok}"),
        viewer_cookie: format!("cashpilot_session={viewer_tok}"),
        fleet_key,
    }
}

pub fn insert_worker(
    store: &ServerStore,
    client_id: &str,
    name: &str,
    url: &str,
    status: &str,
    worker_key: Option<&str>,
    containers_json: &str,
) -> i64 {
    let enc_key = worker_key.map(|k| store.fernet().encrypt_value(k).unwrap());
    let confirmed: i64 = if worker_key.is_some() { 1 } else { 0 };
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (client_id, name, url, status, containers, system_info, api_key_enc, key_confirmed) \
             VALUES (?1, ?2, ?3, ?4, ?5, '{}', ?6, ?7)",
            rusqlite::params![
                client_id,
                name,
                url,
                status,
                containers_json,
                enc_key,
                confirmed
            ],
        )
        .unwrap();
        conn.last_insert_rowid()
    })
}

pub fn req(method: Method, uri: &str, cookie: &str, body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(header::COOKIE, cookie)
        .header(header::HOST, "localhost:8080");
    if !matches!(method, Method::GET | Method::HEAD) {
        b = b.header(header::ORIGIN, "http://localhost:8080");
    }
    let body = match body {
        Some(v) => {
            b = b.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    let mut r = b.body(body).unwrap();
    r.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 42000))));
    r
}

pub fn local_ip() -> std::net::IpAddr {
    // Ask the routing table which interface to bind. No datagram is sent.
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    sock.connect("192.0.2.1:9").unwrap();
    sock.local_addr().unwrap().ip()
}

pub fn count(env: &TestEnv, sql: &str) -> i64 {
    env.store
        .with_connection(|c| c.query_row(sql, [], |r| r.get(0)).unwrap())
}

pub fn honey() -> Value {
    json!({"env":{"HONEYGAIN_EMAIL":"owner@example.org","HONEYGAIN_PASSWORD":runtime_pw()}})
}

pub fn record(env: &TestEnv, id: i64, slug: &str, spec: Value) {
    let enc = env.store.fernet().encrypt_value(&spec.to_string()).unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT OR REPLACE INTO deployments(slug,container_id,spec_encrypted,status) VALUES(?,?,?,'running')",
            rusqlite::params![slug, CID, enc],
        )
        .unwrap();
        c.execute(
            "INSERT OR REPLACE INTO deployment_specs(slug,worker_id,spec_encrypted) VALUES(?,?,?)",
            rusqlite::params![slug, id, enc],
        )
        .unwrap();
    });
}

pub async fn send_heartbeat(env: &TestEnv, client_id: &str, name: &str, url: &str, key: &str) {
    let r = Request::builder()
        .method(Method::POST)
        .uri("/api/workers/heartbeat")
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(format!(
            r#"{{"client_id":"{client_id}","name":"{name}","url":"{url}","containers":[],"apps":[],"system_info":{{"os":"Linux","docker_available":true,"features":{ALL_WORKER_FEATURES}}}}}"#
        )))
        .unwrap();
    assert_eq!(
        env.app.clone().oneshot(r).await.unwrap().status(),
        StatusCode::OK
    );
}

pub async fn overlap_fake_worker(
    in_first: Arc<tokio::sync::Notify>,
    release_first: Arc<tokio::sync::Notify>,
    hold_method: Method,
) -> (
    String,
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<Mutex<Vec<String>>>,
) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let held_once = Arc::new(AtomicBool::new(false));
    let events: Arc<Mutex<Vec<String>>> = Default::default();

    let in_f = in_flight.clone();
    let max_f = max_in_flight.clone();
    let held_f = held_once.clone();
    let ev_f = events.clone();
    let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri| {
        let in_f = in_f.clone();
        let max_f = max_f.clone();
        let held_f = held_f.clone();
        let ev_f = ev_f.clone();
        let in_first = in_first.clone();
        let release_first = release_first.clone();
        let hold_method = hold_method.clone();
        async move {
            let p = uri.path().to_owned();
            if m == Method::GET {
                return Json(if p == "/api/status" {
                    json!({"proxied_only": false})
                } else {
                    json!({"expected_container": CID})
                })
                .into_response();
            }
            if !p.starts_with("/api/proxied/") {
                if p.starts_with("/api/containers/") && !p.contains("deploy") {
                    return (StatusCode::NOT_FOUND, Json(json!({"detail": "nf"}))).into_response();
                }
                return Json(
                    json!({"status": "ok", "container_id": CID, "containers": ["earner"]}),
                )
                .into_response();
            }
            let cur = in_f.fetch_add(1, Ordering::SeqCst) + 1;
            max_f.fetch_max(cur, Ordering::SeqCst);
            ev_f.lock().unwrap().push(format!("{m} {p}"));
            if cur > 1 {
                // Overlap detected: wake the held request immediately so the test finishes fast and fails.
                release_first.notify_waiters();
            } else if m == hold_method && !held_f.swap(true, Ordering::SeqCst) {
                in_first.notify_one();
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    release_first.notified(),
                )
                .await;
            }
            ev_f.lock().unwrap().push(format!("done {m} {p}"));
            in_f.fetch_sub(1, Ordering::SeqCst);
            Json(json!({"status": "ok", "container_id": CID, "containers": ["earner"]}))
                .into_response()
        }
    });
    let li = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", li.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(li, app).await.unwrap() });
    (url, max_in_flight, events)
}

pub async fn fake_disconnect_worker(delay: u64) -> (DisconnectLog, u16) {
    let log: DisconnectLog = Default::default();
    let l = log.clone();
    let app = Router::new().fallback(
        move |m: Method, uri: axum::http::Uri, h: HeaderMap, _b: Bytes| {
            let l = l.clone();
            async move {
                let auth = h
                    .get(header::AUTHORIZATION)
                    .map(|v| v.to_str().unwrap().to_owned());
                l.lock()
                    .unwrap()
                    .push((m.to_string(), uri.path().to_owned(), auth));
                if m != Method::GET && delay > 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                if m == Method::GET && uri.path().ends_with("deploy-checked") {
                    return Json(json!({"expected_container": "none"}));
                }
                Json(json!({
                    "status":"ok",
                    "container_id":CID,
                    "containers":["earner"],
                    "exit_ip":"1.1.1.1",
                    "country":"AU",
                    "ms":5,
                    "logs":"x",
                    "phrase": format!("{} {}", ["abandon"; 11].join(" "), "about"),
                    "address": "addr:test"
                }))
            }
        },
    );
    let listener = TcpListener::bind(("0.0.0.0", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (log, port)
}

pub async fn boxed_disconnect(delay: u64) -> (TestEnv, DisconnectLog) {
    let env = setup_server();
    let (log, port) = fake_disconnect_worker(delay).await;
    insert_worker(
        &env.store,
        "box-id",
        "Box",
        &format!("http://{}:{port}", local_ip()),
        "online",
        Some(&runtime_secret("wk", 88)),
        "[]",
    );
    env.store.with_connection(|c| {
        c.execute(
            r#"UPDATE workers SET system_info='{"docker_available":true,"features":["proxy_tunnel","route_at_deploy","wallet_seed_file"]}'"#,
            [],
        )
        .unwrap();
    });
    (env, log)
}
