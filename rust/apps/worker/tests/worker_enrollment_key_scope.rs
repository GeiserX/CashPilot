//! End-to-end and route-level tests proving a worker accepts the shared fleet key
//! for enrollment only, across real server and worker listeners and mixed 3.7.x peers.

use std::{
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use axum::{
    Json, Router,
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode, header},
    routing::{get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state,
    heartbeat::{self, AUTH_FAILURE_DISCARD_AFTER, HeartbeatOutcome},
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

const FLEET_KEY: &str = "fixture-shared-fleet-key-e2e";
const ADMIN_KEY: &str = "fixture-admin-key-e2e";

fn local_ip() -> IpAddr {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    sock.connect("192.0.2.1:9").unwrap();
    sock.local_addr().unwrap().ip()
}

async fn spawn_mock_docker() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route("/containers/json", get(|| async { Json(json!([])) }))
        .route(
            "/info",
            get(|| async {
                Json(json!({
                    "DefaultRuntime": "runc",
                    "Runtimes": { "runc": { "path": "runc" } }
                }))
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

fn make_worker_state(
    data_dir: &std::path::Path,
    docker_addr: SocketAddr,
    ui_url: &str,
    worker_url: &str,
    worker_key: Option<&str>,
    fleet_key: Option<&str>,
    key_pending: bool,
) -> Arc<WorkerState> {
    let docker = DockerClient::new(DockerEndpoint::Tcp {
        host: docker_addr.ip().to_string(),
        port: docker_addr.port(),
    });
    let auth = WorkerAuthConfig {
        worker_key: worker_key.map(Secret::new),
        fleet_key: fleet_key.map(Secret::new),
        key_pending,
        worker_name: "box-enroll-test".to_owned(),
        worker_url: worker_url.to_owned(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = data_dir.to_path_buf();
    state.client_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned();
    state.ui_url = ui_url.to_owned();
    state.egress_detect_off = true;
    Arc::new(state)
}

#[tokio::test]
async fn worker_accepts_shared_fleet_key_for_enrollment_only_across_states() {
    let (docker_addr, docker_handle) = spawn_mock_docker().await;
    let tmp = tempfile::tempdir().unwrap();
    let own = "fixture-own-worker-key-1234";

    // 1. Token-only worker before enrollment (worker_key = None, fleet_key = None) -> 503.
    let token_only = build_worker_router_with_state(make_worker_state(
        tmp.path(),
        docker_addr,
        "",
        "http://127.0.0.1:8081",
        None,
        None,
        false,
    ));
    for path in ["/", "/api/status", "/api/containers"] {
        let resp = token_only
            .clone()
            .oneshot(
                Request::get(path)
                    .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "path={path}"
        );
    }

    // 2. Shared-key worker before enrollment -> 401 on authenticated routes, 200 on /api/health.
    let pre = build_worker_router_with_state(make_worker_state(
        tmp.path(),
        docker_addr,
        "",
        "http://127.0.0.1:8081",
        None,
        Some(FLEET_KEY),
        false,
    ));
    for (method, path) in [
        (Method::GET, "/"),
        (Method::GET, "/api/status"),
        (Method::GET, "/api/containers"),
        (Method::POST, "/api/containers/honeygain/stop"),
        (Method::DELETE, "/api/containers/honeygain"),
        (Method::DELETE, "/api/proxied/honeygain/1"),
        (Method::POST, "/api/update/self"),
        (Method::POST, "/api/secure-vm/selftest"),
    ] {
        let resp = pre
            .clone()
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "pre-enroll must refuse shared fleet key on {method} {path}"
        );
    }
    let health = pre
        .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);

    // 3. Pending (key_pending = true): fleet key is 401; own key passes except secure-vm/selftest.
    let pending = build_worker_router_with_state(make_worker_state(
        tmp.path(),
        docker_addr,
        "",
        "http://127.0.0.1:8081",
        Some(own),
        Some(FLEET_KEY),
        true,
    ));
    for path in ["/", "/api/status", "/api/containers"] {
        let fleet_resp = pending
            .clone()
            .oneshot(
                Request::get(path)
                    .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(fleet_resp.status(), StatusCode::UNAUTHORIZED, "path={path}");

        let own_resp = pending
            .clone()
            .oneshot(
                Request::get(path)
                    .header(header::AUTHORIZATION, format!("Bearer {own}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(own_resp.status(), StatusCode::OK, "path={path}");
    }
    let pending_proxied = pending
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/proxied/honeygain/1")
                .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pending_proxied.status(), StatusCode::UNAUTHORIZED);
    let selftest_pending = pending
        .oneshot(
            Request::post("/api/secure-vm/selftest")
                .header(header::AUTHORIZATION, format!("Bearer {own}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(selftest_pending.status(), StatusCode::UNAUTHORIZED);

    // 4. Confirmed (key_pending = false): fleet key is 401; own key passes including selftest auth.
    let confirmed = build_worker_router_with_state(make_worker_state(
        tmp.path(),
        docker_addr,
        "",
        "http://127.0.0.1:8081",
        Some(own),
        Some(FLEET_KEY),
        false,
    ));
    let selftest_confirmed = confirmed
        .oneshot(
            Request::post("/api/secure-vm/selftest")
                .header(header::AUTHORIZATION, format!("Bearer {own}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    // Past auth; 404 because this test worker is not a Secure VM.
    assert_eq!(selftest_confirmed.status(), StatusCode::NOT_FOUND);

    docker_handle.abort();
}

#[tokio::test]
async fn end_to_end_real_server_and_worker_join_confirm_command_and_unreadable_key_recovery() {
    let server_dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(server_dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("fixture-session-secret-key-e2e-0123"),
        bearer: BearerKeys {
            readonly: None,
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
    .unwrap();

    let server_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_addr = server_listener.local_addr().unwrap();
    let server_url = format!("http://{server_addr}");
    let ui_app = routers.ui;
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(
            server_listener,
            ui_app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let (docker_addr, docker_handle) = spawn_mock_docker().await;
    let worker_listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let worker_addr = worker_listener.local_addr().unwrap();
    let worker_url = format!("http://{worker_addr}");

    let worker_dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(
        worker_dir.path(),
        docker_addr,
        &server_url,
        &worker_url,
        None,
        Some(FLEET_KEY),
        false,
    );
    let worker_router = build_worker_router_with_state(state.clone());
    let worker_handle = tokio::spawn(async move {
        let _ = axum::serve(worker_listener, worker_router).await;
    });

    let client = heartbeat::build_http_client().unwrap();

    // Heartbeat 1: enroll with shared fleet key.
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Enrolled
    );
    assert!(state.is_key_pending());
    let worker_id: i64 = store.with_connection(|c| {
        c.query_row(
            "SELECT id FROM workers WHERE client_id = ?1",
            [&state.client_id],
            |r| r.get(0),
        )
        .unwrap()
    });

    // Before Heartbeat 2: server refuses outbound command with 503.
    let pre_cmd = client
        .post(format!(
            "{server_url}/api/services/honeygain/stop?worker_id={worker_id}"
        ))
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
        .send()
        .await
        .unwrap();
    assert_eq!(pre_cmd.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Direct call to worker with shared fleet key also returns 401.
    let direct_fleet = client
        .get(format!("{worker_url}/api/status"))
        .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
        .send()
        .await
        .unwrap();
    assert_eq!(direct_fleet.status(), StatusCode::UNAUTHORIZED);

    // Heartbeat 2: confirm with own key.
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    assert!(!state.is_key_pending());

    // After Heartbeat 2: server command reaches the real worker with its own key
    // (404 because mock Docker has no honeygain container — proves auth passed on both sides).
    let post_cmd = client
        .post(format!(
            "{server_url}/api/services/honeygain/stop?worker_id={worker_id}"
        ))
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
        .send()
        .await
        .unwrap();
    assert_eq!(post_cmd.status(), StatusCode::NOT_FOUND);

    // Simulate unreadable stored key on the server (e.g. rotated .fernet_key).
    let other_enc = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .encrypt_value("fixture-key-under-other-fernet")
        .unwrap();
    store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET api_key_enc = ?1 WHERE id = ?2",
            (&other_enc, worker_id),
        )
        .unwrap();
    });

    // Server refuses commands with 503 while key is unreadable.
    let corrupt_cmd = client
        .post(format!(
            "{server_url}/api/services/honeygain/stop?worker_id={worker_id}"
        ))
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
        .send()
        .await
        .unwrap();
    assert_eq!(corrupt_cmd.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Worker recovers automatically: 10 consecutive 401s discard .worker_key, then
    // the next heartbeat re-enrolls with the shared fleet key and Heartbeat 2 confirms.
    for _ in 0..AUTH_FAILURE_DISCARD_AFTER {
        assert_eq!(
            heartbeat::send_heartbeat(&state).await,
            HeartbeatOutcome::Failed
        );
    }
    assert!(
        state.own_worker_key().is_none(),
        "worker must discard stale key after sustained 401s"
    );
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Enrolled
    );
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    assert!(!state.is_key_pending());

    // Commands work again with the newly issued and confirmed per-worker key.
    let recovered_cmd = client
        .post(format!(
            "{server_url}/api/services/honeygain/stop?worker_id={worker_id}"
        ))
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
        .send()
        .await
        .unwrap();
    assert_eq!(recovered_cmd.status(), StatusCode::NOT_FOUND);

    worker_handle.abort();
    server_handle.abort();
    docker_handle.abort();
}

#[tokio::test]
async fn worker_40_joins_3x_style_server_and_refuses_shared_key_before_confirm() {
    let (docker_addr, docker_handle) = spawn_mock_docker().await;
    let issued_key = "fixture-3x-issued-worker-key-9999";
    let hb_calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = hb_calls.clone();

    let mock_3x_ui = Router::new().route(
        "/api/workers/heartbeat",
        post(move |headers: HeaderMap, Json(_body): Json<Value>| {
            let calls = calls_ref.clone();
            async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let n = calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    assert_eq!(auth, format!("Bearer {FLEET_KEY}"));
                    (
                        StatusCode::OK,
                        Json(json!({"status": "ok", "worker_id": 1, "worker_key": issued_key})),
                    )
                } else {
                    assert_eq!(auth, format!("Bearer {issued_key}"));
                    (
                        StatusCode::OK,
                        Json(json!({"status": "ok", "worker_id": 1})),
                    )
                }
            }
        }),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_url = format!("http://{}", ui_listener.local_addr().unwrap());
    let ui_handle = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, mock_3x_ui).await;
    });

    let worker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let worker_url = format!("http://{}", worker_listener.local_addr().unwrap());
    let worker_dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(
        worker_dir.path(),
        docker_addr,
        &ui_url,
        &worker_url,
        None,
        Some(FLEET_KEY),
        false,
    );
    let worker_router = build_worker_router_with_state(state.clone());
    let worker_handle = tokio::spawn(async move {
        let _ = axum::serve(worker_listener, worker_router).await;
    });

    let client = heartbeat::build_http_client().unwrap();

    // Heartbeat 1 against 3.x-style server issues worker_key.
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Enrolled
    );
    assert!(state.is_key_pending());

    // A worker accepts the shared fleet key for enrollment only.
    let pre = client
        .get(format!("{worker_url}/api/status"))
        .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
        .send()
        .await
        .unwrap();
    assert_eq!(pre.status(), StatusCode::UNAUTHORIZED);

    // Heartbeat 2 confirms with own key.
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    assert!(!state.is_key_pending());

    // 3.x-style server calling with own key succeeds.
    let post = client
        .get(format!("{worker_url}/api/status"))
        .header(header::AUTHORIZATION, format!("Bearer {issued_key}"))
        .send()
        .await
        .unwrap();
    assert_eq!(post.status(), StatusCode::OK);

    worker_handle.abort();
    ui_handle.abort();
    docker_handle.abort();
}
