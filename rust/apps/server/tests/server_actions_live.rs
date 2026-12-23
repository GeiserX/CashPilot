//! Live 3.x parity tests for Car S3 server->worker action routes, service
//! catalog enrichment, and Compose export, using an in-process private-network fake
//! worker HTTP server.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, Path, Query, State},
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::IntoResponse,
    routing::{delete, get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

fn runtime_secret(prefix: &str, seed: u32) -> String {
    format!("{prefix}-{seed:08x}-{}", "x".repeat(16))
}

fn runtime_pw() -> String {
    format!("{}{}{}", "StepUp", "Pass", 987)
}

#[derive(Default)]
struct FakeWorkerState {
    expected_auth: String,
    fail_status: Option<(StatusCode, Value)>,
    expected_container: String,
    last_method: Option<String>,
    last_path: Option<String>,
    last_query: Option<String>,
    last_auth: Option<String>,
    last_step_up: Option<String>,
    last_body: Option<Value>,
    logs_text: String,
    deploy_response: Option<Value>,
}

async fn spawn_fake_worker(state: Arc<Mutex<FakeWorkerState>>) -> String {
    let app = Router::new()
        .route(
            "/api/containers/{slug}/logs",
            get(
                |State(st): State<Arc<Mutex<FakeWorkerState>>>,
                 Path(slug): Path<String>,
                 Query(q): Query<HashMap<String, String>>,
                 headers: HeaderMap| async move {
                    let mut guard = st.lock().unwrap();
                    guard.last_method = Some("GET".into());
                    guard.last_path = Some(format!("/api/containers/{slug}/logs"));
                    guard.last_query = Some(format!("{q:?}"));
                    guard.last_auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    if !guard.expected_auth.is_empty()
                        && guard.last_auth.as_deref()
                            != Some(&format!("Bearer {}", guard.expected_auth))
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"detail": "Invalid API key"})),
                        )
                            .into_response();
                    }
                    if let Some((code, body)) = guard.fail_status.clone() {
                        return (code, Json(body)).into_response();
                    }
                    (StatusCode::OK, Json(json!({"logs": guard.logs_text}))).into_response()
                },
            ),
        )
        .route(
            "/api/containers/{slug}/deploy-checked",
            get(
                |State(st): State<Arc<Mutex<FakeWorkerState>>>,
                 Path(slug): Path<String>,
                 headers: HeaderMap| async move {
                    let mut guard = st.lock().unwrap();
                    guard.last_auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    if !guard.expected_auth.is_empty()
                        && guard.last_auth.as_deref()
                            != Some(&format!("Bearer {}", guard.expected_auth))
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"detail": "Invalid API key"})),
                        )
                            .into_response();
                    }
                    let expected = if guard.expected_container.is_empty() {
                        "none".to_owned()
                    } else {
                        guard.expected_container.clone()
                    };
                    (
                        StatusCode::OK,
                        Json(json!({
                            "slug": slug,
                            "expected_container": expected,
                            "exists": expected != "none",
                        })),
                    )
                        .into_response()
                },
            )
            .post(
                |State(st): State<Arc<Mutex<FakeWorkerState>>>,
                 Path(slug): Path<String>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let mut guard = st.lock().unwrap();
                    guard.last_method = Some("POST".into());
                    guard.last_path = Some(format!("/api/containers/{slug}/deploy-checked"));
                    guard.last_auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    guard.last_body = Some(body);
                    if !guard.expected_auth.is_empty()
                        && guard.last_auth.as_deref()
                            != Some(&format!("Bearer {}", guard.expected_auth))
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"detail": "Invalid API key"})),
                        )
                            .into_response();
                    }
                    if let Some((code, err_body)) = guard.fail_status.clone() {
                        return (code, Json(err_body)).into_response();
                    }
                    let resp = guard.deploy_response.clone().unwrap_or_else(
                        || json!({"status": "deployed", "container_id": "abc123def456"}),
                    );
                    (StatusCode::OK, Json(resp)).into_response()
                },
            ),
        )
        .route(
            "/api/containers/{slug}/{action}",
            post(
                |State(st): State<Arc<Mutex<FakeWorkerState>>>,
                 Path((slug, action)): Path<(String, String)>,
                 Query(q): Query<HashMap<String, String>>,
                 headers: HeaderMap| async move {
                    let mut guard = st.lock().unwrap();
                    guard.last_method = Some("POST".into());
                    guard.last_path = Some(format!("/api/containers/{slug}/{action}"));
                    guard.last_query = Some(format!("{q:?}"));
                    guard.last_auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    if !guard.expected_auth.is_empty()
                        && guard.last_auth.as_deref()
                            != Some(&format!("Bearer {}", guard.expected_auth))
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"detail": "Invalid API key"})),
                        )
                            .into_response();
                    }
                    if let Some((code, err_body)) = guard.fail_status.clone() {
                        return (code, Json(err_body)).into_response();
                    }
                    let status = match action.as_str() {
                        "start" => "started",
                        "stop" => "stopped",
                        "restart" => "restarted",
                        other => other,
                    };
                    (
                        StatusCode::OK,
                        Json(json!({"status": status, "slug": slug})),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/api/containers/{slug}",
            delete(
                |State(st): State<Arc<Mutex<FakeWorkerState>>>,
                 Path(slug): Path<String>,
                 Query(q): Query<HashMap<String, String>>,
                 headers: HeaderMap| async move {
                    let mut guard = st.lock().unwrap();
                    guard.last_method = Some("DELETE".into());
                    guard.last_path = Some(format!("/api/containers/{slug}"));
                    guard.last_query = Some(format!("{q:?}"));
                    guard.last_auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    guard.last_step_up = headers
                        .get("x-cashpilot-step-up")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    if !guard.expected_auth.is_empty()
                        && guard.last_auth.as_deref()
                            != Some(&format!("Bearer {}", guard.expected_auth))
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"detail": "Invalid API key"})),
                        )
                            .into_response();
                    }
                    if let Some((code, err_body)) = guard.fail_status.clone() {
                        return (code, Json(err_body)).into_response();
                    }
                    (
                        StatusCode::OK,
                        Json(json!({"status": "removed", "slug": slug})),
                    )
                        .into_response()
                },
            ),
        )
        .with_state(state);

    let listener = TcpListener::bind((live_helpers::local_ip(), 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

struct TestEnv {
    image_updates: Arc<cashpilot_server::action_routes::ImageUpdateJob>,
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: Router,
    owner_cookie: String,
    writer_cookie: String,
    viewer_cookie: String,
    fleet_key: String,
}

fn setup_server() -> TestEnv {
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

fn insert_worker(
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

fn req(method: Method, uri: &str, cookie: &str, body: Option<Value>) -> Request<Body> {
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

#[tokio::test]
async fn s3_services_available_returns_enriched_catalog() {
    let env = setup_server();
    insert_worker(
        &env.store,
        "w-avail-1",
        "box-a",
        "http://127.0.0.1:18081",
        "online",
        None,
        r#"[{"slug":"honeygain","status":"running","name":"cashpilot-honeygain"}]"#,
    );

    let resp = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/services/available",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let arr = body.as_array().expect("available must be array");
    assert!(!arr.is_empty());
    let hg = arr
        .iter()
        .find(|s| s["slug"] == "honeygain")
        .expect("honeygain must be in available");
    assert_eq!(hg["deployed"], true);
    assert_eq!(hg["node_count"], 1);
    assert_eq!(hg["has_collector"], true);
    assert_eq!(hg["manual_only"], false);
    assert!(hg.get("rating_result").is_some());
    assert!(hg.get("route_needs").is_some());
    assert!(hg.get("routes").is_some());
}

#[tokio::test]
async fn s3_service_detail_returns_enriched_service_and_404_for_unknown() {
    let env = setup_server();
    let resp = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/services/honeygain",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(body["slug"], "honeygain");
    assert_eq!(body["has_collector"], true);
    assert!(body["max_instances"].as_i64().unwrap_or(0) >= 1);
    assert!(body.get("custom_images").is_some());
    assert!(body.get("rating_result").is_some());

    let missing = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/services/does-not-exist-xyz",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn s3_compose_single_all_and_multi() {
    let env = setup_server();

    let single = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/compose/honeygain",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(single.status(), StatusCode::OK);
    let text = String::from_utf8(
        to_bytes(single.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(text.contains("# Generated by CashPilotClub for: honeygain"));
    assert!(text.contains("cashpilot-honeygain"));

    let all = env
        .app
        .clone()
        .oneshot(req(Method::GET, "/api/compose", &env.owner_cookie, None))
        .await
        .unwrap();
    assert_eq!(all.status(), StatusCode::OK);
    let all_text = String::from_utf8(
        to_bytes(all.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(all_text.contains("# Generated by CashPilotClub for: cashpilot-services"));
    assert!(all_text.contains("cashpilot-honeygain"));

    let multi = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            "/api/compose",
            &env.owner_cookie,
            Some(json!({"slugs": ["honeygain"]})),
        ))
        .await
        .unwrap();
    assert_eq!(multi.status(), StatusCode::OK);
    let multi_text = String::from_utf8(
        to_bytes(multi.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(multi_text.contains("cashpilot-honeygain"));

    let bad_arch = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/compose/honeygain?arch=mips64",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(bad_arch.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn s3_service_logs_start_stop_restart_and_legacy_aliases() {
    let env = setup_server();
    let wk = runtime_secret("wk", 101);
    let st = Arc::new(Mutex::new(FakeWorkerState {
        expected_auth: wk.clone(),
        logs_text: "hello from worker container\n".into(),
        ..Default::default()
    }));
    let url = spawn_fake_worker(st.clone()).await;
    let wid = insert_worker(
        &env.store,
        "w-act-1",
        "box-1",
        &url,
        "online",
        Some(&wk),
        "[]",
    );

    // GET /api/services/honeygain/logs
    let logs = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            &format!("/api/services/honeygain/logs?worker_id={wid}&lines=25"),
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(logs.status(), StatusCode::OK);
    let logs_body: Value =
        serde_json::from_slice(&to_bytes(logs.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(logs_body["logs"], "hello from worker container\n");

    // POST /api/services/honeygain/start
    let start = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/services/honeygain/start?worker_id={wid}"),
            &env.writer_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(start.status(), StatusCode::OK);
    let start_body: Value =
        serde_json::from_slice(&to_bytes(start.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(start_body["status"], "started");

    // POST /api/services/honeygain/stop and legacy POST /api/stop/honeygain
    for path in [
        format!("/api/services/honeygain/stop?worker_id={wid}"),
        format!("/api/stop/honeygain?worker_id={wid}"),
    ] {
        let stop = env
            .app
            .clone()
            .oneshot(req(Method::POST, &path, &env.writer_cookie, None))
            .await
            .unwrap();
        assert_eq!(stop.status(), StatusCode::OK, "path {path}");
        let body: Value =
            serde_json::from_slice(&to_bytes(stop.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(body["status"], "stopped");
    }

    // POST /api/services/honeygain/restart and legacy POST /api/restart/honeygain
    for path in [
        format!("/api/services/honeygain/restart?worker_id={wid}"),
        format!("/api/restart/honeygain?worker_id={wid}"),
    ] {
        let restart = env
            .app
            .clone()
            .oneshot(req(Method::POST, &path, &env.writer_cookie, None))
            .await
            .unwrap();
        assert_eq!(restart.status(), StatusCode::OK, "path {path}");
        let body: Value =
            serde_json::from_slice(&to_bytes(restart.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(body["status"], "restarted");
    }
}

#[tokio::test]
async fn s3_service_delete_and_step_up_critical_hmac() {
    let env = setup_server();
    let wk = runtime_secret("wk", 202);
    let st = Arc::new(Mutex::new(FakeWorkerState {
        expected_auth: wk.clone(),
        ..Default::default()
    }));
    let url = spawn_fake_worker(st.clone()).await;
    let wid = insert_worker(
        &env.store,
        "w-del-1",
        "box-del",
        &url,
        "online",
        Some(&wk),
        "[]",
    );

    // Regular DELETE /api/services/honeygain
    let del = env
        .app
        .clone()
        .oneshot(req(
            Method::DELETE,
            &format!("/api/services/honeygain?worker_id={wid}"),
            &env.writer_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
    let del_body: Value =
        serde_json::from_slice(&to_bytes(del.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(del_body["status"], "removed");

    // Critical volume delete without step_up_password -> 403 step_up_required
    let no_pw = env
        .app
        .clone()
        .oneshot(req(
            Method::DELETE,
            &format!(
                "/api/services/honeygain?worker_id={wid}&delete_volumes=true&allow_delete_critical=true"
            ),
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(no_pw.status(), StatusCode::FORBIDDEN);
    let no_pw_body: Value =
        serde_json::from_slice(&to_bytes(no_pw.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(no_pw_body["detail"]["error"], "step_up_required");

    // Critical volume delete with valid owner password -> sends signed X-CashPilot-Step-Up
    let with_pw = env
        .app
        .clone()
        .oneshot(req(
            Method::DELETE,
            &format!(
                "/api/remove/honeygain?worker_id={wid}&delete_volumes=true&allow_delete_critical=true"
            ),
            &env.owner_cookie,
            Some(json!({"step_up_password": runtime_pw()})),
        ))
        .await
        .unwrap();
    assert_eq!(with_pw.status(), StatusCode::OK);
    let step_up_hdr = st.lock().unwrap().last_step_up.clone();
    assert!(
        step_up_hdr.as_deref().is_some_and(|h| h.contains('.')),
        "expected signed X-CashPilot-Step-Up header, got {step_up_hdr:?}"
    );
}

#[tokio::test]
async fn s3_deploy_proxies_to_worker_and_records_deployment() {
    let env = setup_server();
    let wk = runtime_secret("wk", 303);
    let st = Arc::new(Mutex::new(FakeWorkerState {
        expected_auth: wk.clone(),
        expected_container: "none".into(),
        deploy_response: Some(json!({"status": "deployed", "container_id": "deadbeef1234"})),
        ..Default::default()
    }));
    let url = spawn_fake_worker(st.clone()).await;
    let wid = insert_worker(
        &env.store,
        "w-dep-1",
        "box-dep",
        &url,
        "online",
        Some(&wk),
        "[]",
    );

    let deploy = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/deploy/honeygain?worker_id={wid}"),
            &env.owner_cookie,
            Some(json!({
                "env": {
                    "HONEYGAIN_EMAIL": "ops@example.com",
                    "HONEYGAIN_PASSWORD": runtime_pw()
                }
            })),
        ))
        .await
        .unwrap();
    assert_eq!(deploy.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(deploy.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(body["status"], "deployed");
    assert_eq!(body["container_id"], "deadbeef1234");

    // Verify worker received deploy-checked with expected_container="none"
    let guard = st.lock().unwrap();
    assert_eq!(
        guard.last_path.as_deref(),
        Some("/api/containers/honeygain/deploy-checked")
    );
    assert_eq!(
        guard
            .last_body
            .as_ref()
            .and_then(|b| b.get("expected_container"))
            .and_then(Value::as_str),
        Some("none")
    );
    drop(guard);

    // Verify deployment persisted in SQLite
    let saved: i64 = env.store.with_connection(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM deployments WHERE slug = 'honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(saved, 1);
}

#[tokio::test]
async fn s3_worker_error_mapping_unknown_offline_down_401_409() {
    let env = setup_server();

    // Unknown worker -> 404
    let unknown = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            "/api/services/honeygain/start?worker_id=99999",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

    // Offline worker -> 503
    let off_id = insert_worker(
        &env.store,
        "w-off-1",
        "box-off",
        "http://127.0.0.1:19999",
        "offline",
        None,
        "[]",
    );
    let offline = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/services/honeygain/start?worker_id={off_id}"),
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(offline.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Worker returns 401 -> mapped to 503 (never leaks 401 to client)
    let st = Arc::new(Mutex::new(FakeWorkerState {
        expected_auth: runtime_secret("other", 404),
        ..Default::default()
    }));
    let url = spawn_fake_worker(st.clone()).await;
    let wid = insert_worker(
        &env.store, "w-401-1", "box-401", &url, "online",
        None, // falls back to fleet_key, which won't match expected_auth
        "[]",
    );
    let auth_fail = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/services/honeygain/start?worker_id={wid}"),
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(auth_fail.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Worker returns 409 with structured critical_volume error -> forwarded as 409
    {
        let mut g = st.lock().unwrap();
        g.expected_auth = env.fleet_key.clone();
        g.fail_status = Some((
            StatusCode::CONFLICT,
            json!({
                "detail": {
                    "error": "critical_volume",
                    "message": "Refusing to delete node identity",
                    "hint": "Confirm with your password",
                    "critical_set": "hg_data",
                    "blocked": [{"volume": "hg_data", "target": "/data", "holds": "identity"}]
                }
            }),
        ));
    }
    let conflict = env
        .app
        .clone()
        .oneshot(req(
            Method::DELETE,
            &format!("/api/services/honeygain?worker_id={wid}&delete_volumes=true"),
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let conflict_body: Value =
        serde_json::from_slice(&to_bytes(conflict.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(conflict_body["detail"]["error"], "critical_volume");

    // Worker unreachable (closed port) -> 503
    let dead_listener = TcpListener::bind((live_helpers::local_ip(), 0))
        .await
        .unwrap();
    let dead_addr = dead_listener.local_addr().unwrap();
    drop(dead_listener);
    let dead_id = insert_worker(
        &env.store,
        "w-dead-1",
        "box-dead",
        &format!("http://{dead_addr}"),
        "online",
        None,
        "[]",
    );
    let dead = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/services/honeygain/start?worker_id={dead_id}"),
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(dead.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn s3_worker_command_route_proxies_actions_and_guards_deploy() {
    let env = setup_server();
    let wk = runtime_secret("wk", 505);
    let st = Arc::new(Mutex::new(FakeWorkerState {
        expected_auth: wk.clone(),
        expected_container: "none".into(),
        ..Default::default()
    }));
    let url = spawn_fake_worker(st.clone()).await;
    let wid = insert_worker(
        &env.store,
        "w-cmd-1",
        "box-cmd",
        &url,
        "online",
        Some(&wk),
        "[]",
    );

    // Writer can send start/stop/restart
    let start = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/workers/{wid}/command"),
            &env.writer_cookie,
            Some(json!({"command": "start", "slug": "honeygain"})),
        ))
        .await
        .unwrap();
    assert_eq!(start.status(), StatusCode::OK);
    let start_body: Value =
        serde_json::from_slice(&to_bytes(start.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(start_body["status"], "started");

    // Writer cannot bypass owner gate with command="deploy"
    let writer_deploy = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/workers/{wid}/command"),
            &env.writer_cookie,
            Some(json!({"command": "deploy", "slug": "honeygain", "spec": {"image": "honeygain/honeygain"}})),
        ))
        .await
        .unwrap();
    assert_eq!(writer_deploy.status(), StatusCode::FORBIDDEN);

    // Owner can deploy via worker command
    let owner_deploy = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/workers/{wid}/command"),
            &env.owner_cookie,
            Some(json!({"command": "deploy", "slug": "honeygain", "spec": {"image": "honeygain/honeygain"}})),
        ))
        .await
        .unwrap();
    assert_eq!(owner_deploy.status(), StatusCode::OK);
}

#[path = "server_actions_live/live_helpers.rs"]
mod live_helpers;

#[path = "server_actions_live/worker_api.rs"]
mod worker_api;

#[tokio::test]
async fn action_routes_localize_errors_for_accept_language_and_cp_lang_cookie() {
    let env = setup_server();
    // Test both Accept-Language: es and cp-lang=es cookie against 3.x Spanish strings.
    for mode in ["accept-language", "cp-lang-cookie"] {
        let send_es = |method: Method, path: &str, cookie: &str, body: Option<Value>| {
            let full_cookie = if mode == "cp-lang-cookie" {
                format!("{cookie}; cp-lang=es")
            } else {
                cookie.to_owned()
            };
            let mut r = req(method, path, &full_cookie, body);
            if mode == "accept-language" {
                r.headers_mut()
                    .insert(header::ACCEPT_LANGUAGE, "es".parse().unwrap());
            }
            let app = env.app.clone();
            async move {
                let resp = app.oneshot(r).await.unwrap();
                let status = resp.status();
                let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                (status, body)
            }
        };

        let (st, b) = send_es(
            Method::GET,
            "/api/compose/nonexistent-slug",
            &env.owner_cookie,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{mode}");
        assert_eq!(
            b["detail"], "No se encontró el servicio «nonexistent-slug»",
            "{mode}"
        );

        let (st, b) = send_es(
            Method::GET,
            "/api/compose/honeygain?arch=mips",
            &env.owner_cookie,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{mode}");
        assert_eq!(
            b["detail"], "Arquitectura desconocida «mips»: usa una de estas: amd64, arm, arm64",
            "{mode}"
        );

        let (st, b) = send_es(
            Method::GET,
            "/api/compose/honeygain?worker_id=999",
            &env.owner_cookie,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{mode}");
        assert_eq!(b["detail"], "No se encontró el worker", "{mode}");

        let (st, b) = send_es(
            Method::GET,
            "/api/services/nonexistent-slug",
            &env.owner_cookie,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{mode}");
        assert_eq!(
            b["detail"], "No se encontró el servicio «nonexistent-slug»",
            "{mode}"
        );

        let (st, b) = send_es(
            Method::GET,
            "/api/services/honeygain/logs?worker_id=1&instance=999",
            &env.owner_cookie,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{mode}");
        assert_eq!(b["detail"], "instance debe estar entre 1 y 10", "{mode}");

        let (st, b) = send_es(
            Method::POST,
            "/api/services/honeygain/start?worker_id=999",
            &env.owner_cookie,
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{mode}");
        assert_eq!(b["detail"], "No se encontró el worker", "{mode}");

        let (st, b) = send_es(
            Method::POST,
            "/api/services/honeygain/start",
            &env.owner_cookie,
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{mode}");
        assert_eq!(
            b["detail"], "No hay workers en línea que puedan recibir comandos",
            "{mode}"
        );

        let (st, b) = send_es(
            Method::POST,
            "/api/workers/1/command",
            &env.writer_cookie,
            Some(json!({"command":"deploy","slug":"honeygain"})),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{mode}");
        assert_eq!(b["detail"], "Se requiere acceso de propietario", "{mode}");

        let (st, b) = send_es(
            Method::POST,
            "/api/workers/1/command",
            &env.owner_cookie,
            Some(json!({"command":"bogus","slug":"honeygain"})),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{mode}");
        assert_eq!(b["detail"], "Comando desconocido: bogus", "{mode}");

        let (st, b) = send_es(
            Method::POST,
            "/api/compose",
            &env.owner_cookie,
            Some(json!({"slugs": []})),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{mode}");
        assert_eq!(
            b["detail"], "No se encontraron servicios que se puedan desplegar",
            "{mode}"
        );

        let (st, b) = send_es(
            Method::GET,
            "/api/services/honeygain",
            &env.owner_cookie,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{mode}");
        let reason = b["max_instances_reason"].as_str().unwrap_or("");
        assert!(reason.contains("por dirección IP"), "{mode} got: {reason}");
    }
}

#[tokio::test]
async fn encoded_slug_cannot_leave_containers_path() {
    let env = setup_server();
    let seen: Arc<Mutex<Vec<(String, String)>>> = Default::default();
    let seen_cb = seen.clone();
    let worker_app = Router::new().fallback(move |m: Method, uri: axum::http::Uri| {
        let seen_cb = seen_cb.clone();
        async move {
            seen_cb
                .lock()
                .unwrap()
                .push((m.to_string(), uri.path().to_owned()));
            Json(json!({"status": "ok"}))
        }
    });
    let listener = TcpListener::bind((live_helpers::local_ip(), 0))
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, worker_app).await.unwrap() });
    insert_worker(
        &env.store,
        "w1",
        "Box",
        &url,
        "online",
        Some(&runtime_secret("wk", 55)),
        "[]",
    );

    let resp = env
        .app
        .clone()
        .oneshot(req(
            Method::DELETE,
            "/api/services/..%2Fproxied%2Fhoneygain%2F5",
            &env.writer_cookie,
            None,
        ))
        .await
        .unwrap();
    let paths: Vec<_> = seen.lock().unwrap().clone();
    assert!(
        paths.is_empty(),
        "status {} worker saw {paths:?}",
        resp.status()
    );
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

async fn deploy_over_tcp(hang_up: bool) -> i64 {
    use tokio::io::AsyncWriteExt;
    const CID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let env = setup_server();
    let seen: Arc<Mutex<Vec<(String, String)>>> = Default::default();
    let seen_cb = seen.clone();
    let worker_app = Router::new().fallback(move |m: Method, uri: axum::http::Uri| {
        let seen_cb = seen_cb.clone();
        async move {
            seen_cb
                .lock()
                .unwrap()
                .push((m.to_string(), uri.path().to_owned()));
            if m == Method::POST {
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            }
            if m == Method::GET && uri.path().ends_with("deploy-checked") {
                return Json(json!({"expected_container": "none"})).into_response();
            }
            Json(json!({"status": "ok", "container_id": CID})).into_response()
        }
    });
    let worker_listener = TcpListener::bind((live_helpers::local_ip(), 0))
        .await
        .unwrap();
    let worker_url = format!("http://{}", worker_listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(worker_listener, worker_app).await.unwrap() });
    insert_worker(
        &env.store,
        "box-id",
        "Box",
        &worker_url,
        "online",
        Some(&runtime_secret("wk", 88)),
        "[]",
    );

    let ui_listener = TcpListener::bind((live_helpers::local_ip(), 0))
        .await
        .unwrap();
    let ui_addr = ui_listener.local_addr().unwrap();
    let app = env.app.clone();
    tokio::spawn(async move {
        let (stream, peer) = ui_listener.accept().await.unwrap();
        let svc =
            hyper::service::service_fn(move |mut r: hyper::Request<hyper::body::Incoming>| {
                let app = app.clone();
                async move {
                    r.extensions_mut().insert(axum::extract::ConnectInfo(peer));
                    app.oneshot(r.map(Body::new)).await
                }
            });
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
            .await;
    });

    let payload = json!({"env": {"HONEYGAIN_EMAIL": "a@b.invalid", "HONEYGAIN_PASSWORD": format!("{}{}", "pw_", "secret_val")}}).to_string();
    let mut stream = tokio::net::TcpStream::connect(ui_addr).await.unwrap();
    stream
        .write_all(
            format!(
                "POST /api/deploy/honeygain HTTP/1.1
Host: localhost:8080
Origin: http://localhost:8080
Cookie: {}
Content-Type: application/json
Content-Length: {}

{payload}",
                env.owner_cookie,
                payload.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    for _ in 0..100 {
        if seen.lock().unwrap().iter().any(|r| r.0 == "POST") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        seen.lock().unwrap().iter().any(|r| r.0 == "POST"),
        "worker never received deploy POST"
    );
    if hang_up {
        drop(stream);
    } else {
        std::mem::forget(stream);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let rows = loop {
        let rows = env.store.with_connection(|c| {
            c.query_row(
                "SELECT count(*) FROM deployment_specs WHERE slug='honeygain'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        });
        if rows > 0 || std::time::Instant::now() >= deadline {
            break rows;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|r| r.0 == "POST")
            .count(),
        1,
        "worker must be called once"
    );
    rows
}

#[tokio::test]
async fn browser_disconnect_keeps_deploy_record() {
    assert_eq!(
        deploy_over_tcp(true).await,
        1,
        "worker deployed it, dashboard lost the record on client disconnect"
    );
}

#[tokio::test]
async fn bell_clips_image_alert_at_200() {
    let env = setup_server();
    let id = insert_worker(
        &env.store,
        "box-200",
        "Box",
        "http://10.0.0.5:8080",
        "online",
        Some(&runtime_secret("wk", 44)),
        r#"[{"slug":"honeygain","status":"running"}]"#,
    );
    env.store.with_connection(|c| {
        c.execute(
            r#"UPDATE workers SET system_info='{"docker_available":true}' WHERE id=?"#,
            [id],
        )
        .unwrap();
        c.execute(
            "INSERT INTO image_updates(worker_id,slug,result,old_image,new_image,old_digest,new_digest,detail) \
             VALUES(?,'honeygain','skipped','a','b','','',?)",
            rusqlite::params![id, "d".repeat(500)],
        )
        .unwrap();
    });
    let put_resp = env
        .app
        .clone()
        .oneshot(req(
            Method::PUT,
            "/api/image-updates",
            &env.owner_cookie,
            Some(json!({"mode":"notify","hour":4})),
        ))
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);
    let bell_resp = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/collector-alerts",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(bell_resp.status(), StatusCode::OK);
    let bell: Value =
        serde_json::from_slice(&to_bytes(bell_resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let entry = bell["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "image_update")
        .unwrap_or_else(|| panic!("no image_update alert in {bell}"));
    assert_eq!(entry["error"].as_str().unwrap().chars().count(), 203);
}

#[tokio::test]
async fn deploy_holds_shared_deploy_lock_blocking_forget() {
    const CID: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let env = setup_server();
    let arrived = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let arrived_cb = arrived.clone();
    let release_cb = release.clone();
    let worker_app = Router::new().fallback(move |m: Method, uri: axum::http::Uri| {
        let arrived_cb = arrived_cb.clone();
        let release_cb = release_cb.clone();
        async move {
            if m == Method::GET && uri.path().ends_with("deploy-checked") {
                return Json(json!({"expected_container": "none"})).into_response();
            }
            if m == Method::POST {
                arrived_cb.notify_one();
                release_cb.notified().await;
            }
            Json(json!({"status": "ok", "container_id": CID})).into_response()
        }
    });
    let listener = TcpListener::bind((live_helpers::local_ip(), 0))
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, worker_app).await.unwrap() });
    let wid = insert_worker(
        &env.store,
        "box-lock",
        "Box",
        &url,
        "online",
        Some(&runtime_secret("wk", 71)),
        "[]",
    );
    let enc_spec = env
        .store
        .fernet()
        .encrypt_value(&json!({"image":"honeygain/honeygain","env":{}}).to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            r#"UPDATE workers SET last_heartbeat=datetime('now'), system_info='{"docker_available":true,"containers_listed":true,"proxied":[],"proxied_listed":true,"routes_read":true}' WHERE id=?"#,
            [wid],
        )
        .unwrap();
        c.execute(
            "INSERT INTO deployments(slug,container_id,spec_encrypted,deployed_at,status) VALUES('honeygain',?,'',datetime('now','-1 hour'),'running')",
            [CID],
        )
        .unwrap();
        c.execute(
            "INSERT INTO deployment_specs(slug,worker_id,spec_encrypted,deployed_at) VALUES('honeygain',?,?,datetime('now','-1 hour'))",
            rusqlite::params![wid, enc_spec],
        )
        .unwrap();
    });

    let app_deploy = env.app.clone();
    let cookie = env.owner_cookie.clone();
    let deploy_task = tokio::spawn(async move {
        let payload = json!({
            "env": {
                "HONEYGAIN_EMAIL": "a@b.invalid",
                "HONEYGAIN_PASSWORD": format!("{}{}", "pw_", "lock_test")
            }
        });
        app_deploy
            .oneshot(req(
                Method::POST,
                &format!("/api/deploy/honeygain?worker_id={wid}"),
                &cookie,
                Some(payload),
            ))
            .await
            .unwrap()
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), arrived.notified())
        .await
        .expect("deploy never reached worker");

    // While deploy is in-flight, forget on the same (worker_id, slug) MUST return 409.
    let forget_resp = env
        .app
        .clone()
        .oneshot(req(
            Method::DELETE,
            &format!("/api/deployments/honeygain?worker_id={wid}"),
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    release.notify_one();
    let deploy_resp = deploy_task.await.unwrap();
    assert_eq!(deploy_resp.status(), StatusCode::OK);
    assert_eq!(
        forget_resp.status(),
        StatusCode::CONFLICT,
        "forget must observe the shared deploy lock while deploy is in-flight"
    );
    let forget_body: Value =
        serde_json::from_slice(&to_bytes(forget_resp.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(
        forget_body["detail"].as_str(),
        Some(
            "CashPilotClub could not check whether every recorded deployment still runs. Reload the page to try again."
        ),
        "forget 409 must come from the deploy lock, got {forget_body}"
    );
}

#[tokio::test]
async fn worker_proxy_does_not_follow_redirects() {
    let env = setup_server();
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let seen_cb = seen.clone();
    let worker_app = Router::new().fallback(move |uri: axum::http::Uri| {
        let seen_cb = seen_cb.clone();
        async move {
            let path = uri.path().to_owned();
            seen_cb.lock().unwrap().push(path.clone());
            if path == "/redirected-secret" {
                return (StatusCode::OK, Json(json!({"logs": "leaked"}))).into_response();
            }
            (
                StatusCode::FOUND,
                [(header::LOCATION, "/redirected-secret")],
                "",
            )
                .into_response()
        }
    });
    let listener = TcpListener::bind((live_helpers::local_ip(), 0))
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, worker_app).await.unwrap() });
    let wid = insert_worker(
        &env.store,
        "box-redir",
        "Box",
        &url,
        "online",
        Some(&runtime_secret("wk", 72)),
        "[]",
    );

    let resp = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            &format!("/api/services/honeygain/logs?worker_id={wid}"),
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    let paths = seen.lock().unwrap().clone();
    assert!(
        !paths.iter().any(|p| p == "/redirected-secret"),
        "worker_proxy followed a 302 redirect: {paths:?}"
    );
    assert_ne!(resp.status(), StatusCode::OK);
}
#[path = "server_actions_live/deploy_parity.rs"]
mod deploy_parity;

#[path = "server_actions_live/disconnect_and_proxy_flows.rs"]
mod disconnect_and_proxy_flows;
