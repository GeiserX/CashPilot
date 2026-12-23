//! Live integration tests for worker heartbeat, enrolment, key cutover,
//! 401 alarm/discard ladder, cleartext refusal, redaction, TLS/HTTP resilience,
//! feature truthfulness, identity digests, layers reporting, and background loops.

use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_health::HeartbeatError;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state,
    heartbeat::{
        self, AUTH_FAILURE_DISCARD_AFTER, HeartbeatOutcome, HeartbeatRuntimeState,
        MAX_HEARTBEAT_REPLY_BYTES,
    },
    loops::{self, LoopConfig},
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tower::ServiceExt;

const TEST_FLEET_KEY: &str = "shared-fleet-key-0123456789abcdef";

async fn spawn_mock_docker(
    containers: Vec<Value>,
    info_json: Value,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let containers = Arc::new(containers);
    let info_json = Arc::new(info_json);
    let c1 = containers.clone();
    let i1 = info_json.clone();
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/containers/json",
            get(move || {
                let c = c1.clone();
                async move { Json((*c).clone()) }
            }),
        )
        .route(
            "/info",
            get(move || {
                let i = i1.clone();
                async move { Json((*i).clone()) }
            }),
        )
        .route(
            "/containers/{id}/json",
            get(|| async {
                Json(json!({
                    "Id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "Config": {
                        "Env": ["DEVICE_NAME=node-alpha", "OTHER=1"]
                    }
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
    worker_key: Option<&str>,
    fleet_key: Option<&str>,
) -> Arc<WorkerState> {
    let docker = DockerClient::new(DockerEndpoint::Tcp {
        host: docker_addr.ip().to_string(),
        port: docker_addr.port(),
    });
    let auth = WorkerAuthConfig {
        worker_key: worker_key.map(Secret::new),
        fleet_key: fleet_key.map(Secret::new),
        key_pending: false,
        worker_name: "box-1".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = data_dir.to_path_buf();
    state.client_id = "cid-box-1".to_owned();
    state.ui_url = ui_url.to_owned();
    state.egress_detect_off = true;
    Arc::new(state)
}

// ---------------------------------------------------------------------------
// 1. Real Rust server end-to-end: enrol -> confirm second heartbeat -> 401 after removal -> re-enrol
// ---------------------------------------------------------------------------

#[tokio::test]
async fn real_rust_server_enrol_confirm_and_401_after_removal() {
    let server_dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(server_dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("e2e-hb-secret-key-0123456789abcdef"),
        bearer: BearerKeys {
            readonly: None,
            admin: None,
            fleet: Some(Secret::new(TEST_FLEET_KEY)),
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
    let ui_app = routers.ui;
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(
            server_listener,
            ui_app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let (docker_addr, docker_handle) = spawn_mock_docker(
        vec![],
        json!({
            "DefaultRuntime": "runc",
            "Runtimes": {
                "runc": {"path": "runc"},
                "runsc-hostnet": {"path": "/usr/bin/runsc", "runtimeArgs": ["--network=host"]}
            }
        }),
    )
    .await;

    let worker_dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(
        worker_dir.path(),
        docker_addr,
        &format!("http://{server_addr}"),
        None,
        Some(TEST_FLEET_KEY),
    );
    let worker_router = build_worker_router_with_state(state.clone());

    // Round 1: Enrol using shared fleet key.
    let r1 = heartbeat::send_heartbeat(&state).await;
    assert_eq!(r1, HeartbeatOutcome::Enrolled);
    let issued_key = state
        .own_worker_key()
        .expect("worker must adopt issued per-worker key");
    assert!(
        state.is_key_pending(),
        "newly enrolled key must start pending"
    );
    let key_file = worker_dir.path().join(".worker_key");
    assert_eq!(
        std::fs::read_to_string(&key_file).unwrap(),
        issued_key.expose()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, ".worker_key must be mode 0600");
    }

    // During key_pending handover, worker accepts BOTH own key and shared fleet key.
    for tok in [issued_key.expose(), TEST_FLEET_KEY] {
        let resp = worker_router
            .clone()
            .oneshot(
                Request::get("/api/status")
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Round 2: Confirm with new per-worker key.
    let r2 = heartbeat::send_heartbeat(&state).await;
    assert_eq!(r2, HeartbeatOutcome::Ok);
    assert!(
        !state.is_key_pending(),
        "confirming heartbeat must clear key_pending"
    );

    // Post-cutover: shared fleet key is rejected with 401; own key is accepted.
    let shared_resp = worker_router
        .clone()
        .oneshot(
            Request::get("/api/status")
                .header(header::AUTHORIZATION, format!("Bearer {TEST_FLEET_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(shared_resp.status(), StatusCode::UNAUTHORIZED);
    let own_resp = worker_router
        .clone()
        .oneshot(
            Request::get("/api/status")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", issued_key.expose()),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(own_resp.status(), StatusCode::OK);

    // Server removes the worker row (deleting its per-worker key).
    store.with_connection_mut(|conn| {
        conn.execute(
            "DELETE FROM workers WHERE client_id = ?1",
            [&state.client_id],
        )
        .unwrap();
    });

    // Round 3: Heartbeat with deleted key returns 401 -> Failed + Unauthorized.
    let r3 = heartbeat::send_heartbeat(&state).await;
    assert_eq!(r3, HeartbeatOutcome::Failed);
    {
        let h = state.health.lock().unwrap();
        assert!(!h.ui_connected);
        assert!(matches!(h.last_error, Some(HeartbeatError::Unauthorized)));
        assert_eq!(h.last_error_text, "authentication rejected (401)");
    }

    // Remaining 9 consecutive 401s reach AUTH_FAILURE_DISCARD_AFTER (10) -> discards key.
    for _ in 1..AUTH_FAILURE_DISCARD_AFTER {
        assert_eq!(
            heartbeat::send_heartbeat(&state).await,
            HeartbeatOutcome::Failed
        );
    }
    assert!(
        state.own_worker_key().is_none(),
        "sustained 401s must discard the stale per-worker key"
    );
    assert!(
        !key_file.exists(),
        ".worker_key file must be deleted on discard"
    );

    // Next heartbeat re-enrols with the shared key and receives a fresh key.
    let r_reenrol = heartbeat::send_heartbeat(&state).await;
    assert_eq!(r_reenrol, HeartbeatOutcome::Enrolled);
    let new_key = state.own_worker_key().expect("worker must re-enrol");
    assert_ne!(new_key.expose(), issued_key.expose());

    server_handle.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 2. Field-by-field 3.x payload parity & truthful feature advertisement
// ---------------------------------------------------------------------------

#[tokio::test]
async fn heartbeat_payload_matches_3x_schema_and_advertises_only_working_features() {
    let captured: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let cap_clone = captured.clone();
    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(move |Json(body): Json<Value>| {
            let cap = cap_clone.clone();
            async move {
                *cap.lock().unwrap() = Some(body);
                Json(json!({"status": "ok", "worker_id": 1}))
            }
        }),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_addr = ui_listener.local_addr().unwrap();
    let ui_handle = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, ui_app).await;
    });

    let (docker_addr, docker_handle) = spawn_mock_docker(
        vec![],
        json!({
            "DefaultRuntime": "runc",
            "Runtimes": {
                "runc": {"path": "runc"},
                "runsc-hostnet": {"path": "/usr/bin/runsc", "runtimeArgs": ["--network=host"]}
            }
        }),
    )
    .await;

    let worker_dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(
        worker_dir.path(),
        docker_addr,
        &format!("http://{ui_addr}"),
        Some("own-key-123"),
        Some(TEST_FLEET_KEY),
    );
    // Simulate a prior gVisor self-test result cached via set_last_check.
    state
        .layers
        .set_last_check(json!({"state": "green", "runtimes": []}));

    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );

    let payload = captured
        .lock()
        .unwrap()
        .clone()
        .expect("UI must receive heartbeat payload");

    // Top-level fields matching 3.x worker_api.py:918-974
    assert_eq!(payload["name"], "box-1");
    assert_eq!(payload["client_id"], "cid-box-1");
    assert_eq!(payload["url"], "http://127.0.0.1:8081");
    assert!(payload["containers"].is_array());
    assert!(
        payload.get("activity").is_none(),
        "activity must not be sent"
    );

    let sys = payload["system_info"].as_object().unwrap();
    for required_key in [
        "os",
        "arch",
        "hostname",
        "docker_available",
        "containers_listed",
        "version",
        "features",
        "egress_ip",
        "egress_network_type",
        "disk",
        "gpu",
        "isolation",
        "layers",
        "proxied",
        "proxied_listed",
        "routes_read",
        "proxied_only",
        "upgrade_lock",
        "docker_access",
        "earner_secrets",
        "gpu_grants",
        "restore_unfinished",
    ] {
        assert!(
            sys.contains_key(required_key),
            "system_info missing 3.x field: {required_key}"
        );
    }
    assert!(
        !sys.contains_key("miners"),
        "miners must not be sent in PR 1"
    );

    // Layers report includes runtimes and cached gvisor_check.
    assert_eq!(sys["layers"]["default_runtime"], "runc");
    assert_eq!(sys["layers"]["gvisor_check"]["state"], "green");

    // Isolation never lies that a fence is active/confirmed.
    assert_eq!(sys["isolation"]["fence"]["state"], "n/a");

    // Feature list: ONLY working features advertised!
    let features: Vec<&str> = sys["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(features.contains(&"state_backup"));
    assert!(features.contains(&"gvisor_check"));
    assert!(features.contains(&"upgrade_lock"));
    for deploy_feature in [
        "instances",
        "deploy_deadline",
        "expected_container",
        "copy_volumes",
        "wallet_seed_file",
        "image_updates",
        "isolation_check",
        "isolation_default",
        "fence_gated",
        "gpu_grant",
        "runtime_choice",
    ] {
        assert!(
            features.contains(&deploy_feature),
            "working deploy feature {deploy_feature:?} must be advertised"
        );
    }

    // Every still-unported feature MUST stay out of the list.
    for unported in [
        "activity",
        "proxy_tunnel",
        "proxy_wireguard",
        "miner_read",
        "route_at_deploy",
        "proxied_if_running",
        "state_restore",
        "proxied_isolation",
    ] {
        assert!(
            !features.contains(&unported),
            "unported feature {unported:?} must NOT be advertised"
        );
    }

    // Verify still-unported routes really do refuse on this worker router.
    let router = build_worker_router_with_state(state.clone());
    let iso_check_resp = router
        .clone()
        .oneshot(
            Request::post("/api/isolation-check")
                .header(header::AUTHORIZATION, "Bearer own-key-123")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(iso_check_resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    ui_handle.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 3. Mandatory safety rule #1: already-enrolled worker NEVER adopts a second key
// ---------------------------------------------------------------------------

#[tokio::test]
async fn enrolled_worker_never_adopts_a_second_key_from_reply() {
    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(|| async {
            Json(json!({
                "status": "ok",
                "worker_id": 1,
                "worker_key": "rogue-replacement-key"
            }))
        }),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_addr = ui_listener.local_addr().unwrap();
    let ui_handle = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, ui_app).await;
    });

    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let worker_dir = tempfile::tempdir().unwrap();
    let key_file = worker_dir.path().join(".worker_key");
    std::fs::write(&key_file, "original-own-key").unwrap();

    let state = make_worker_state(
        worker_dir.path(),
        docker_addr,
        &format!("http://{ui_addr}"),
        Some("original-own-key"),
        Some(TEST_FLEET_KEY),
    );

    let outcome = heartbeat::send_heartbeat(&state).await;
    assert_eq!(outcome, HeartbeatOutcome::Ok);
    assert_eq!(
        state.own_worker_key().unwrap().expose(),
        "original-own-key",
        "already-enrolled worker must never replace its own key"
    );
    assert_eq!(
        std::fs::read_to_string(&key_file).unwrap(),
        "original-own-key"
    );
    assert!(!state.is_key_pending());

    ui_handle.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 4. Persistence failure does not adopt key in memory
// ---------------------------------------------------------------------------

#[tokio::test]
async fn persist_failure_does_not_adopt_issued_key() {
    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(|| async {
            Json(json!({"status": "ok", "worker_id": 1, "worker_key": "issued-key"}))
        }),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_addr = ui_listener.local_addr().unwrap();
    let ui_handle = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, ui_app).await;
    });

    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let tmp = tempfile::tempdir().unwrap();
    // Point data_dir at a regular file so creating `.worker_key` inside it fails.
    let not_a_dir = tmp.path().join("blocker-file");
    std::fs::write(&not_a_dir, "not a directory").unwrap();

    let state = make_worker_state(
        &not_a_dir,
        docker_addr,
        &format!("http://{ui_addr}"),
        None,
        Some(TEST_FLEET_KEY),
    );

    let outcome = heartbeat::send_heartbeat(&state).await;
    assert_eq!(outcome, HeartbeatOutcome::Ok);
    assert!(
        state.own_worker_key().is_none(),
        "key must not be adopted in memory when disk persistence fails"
    );
    assert_eq!(state.active_key().unwrap().expose(), TEST_FLEET_KEY);

    ui_handle.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 5. 401 flaky-link protection: non-401 resets consecutive_auth_failures
// ---------------------------------------------------------------------------

#[tokio::test]
async fn flaky_link_non_401_resets_auth_failure_counter_and_keeps_key() {
    let seq = Arc::new(AtomicUsize::new(0));
    let seq_clone = seq.clone();
    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(move || {
            let n = seq_clone.fetch_add(1, Ordering::SeqCst);
            async move {
                if n.is_multiple_of(2) {
                    StatusCode::UNAUTHORIZED.into_response()
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR.into_response()
                }
            }
        }),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_addr = ui_listener.local_addr().unwrap();
    let ui_handle = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, ui_app).await;
    });

    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let worker_dir = tempfile::tempdir().unwrap();
    let key_file = worker_dir.path().join(".worker_key");
    std::fs::write(&key_file, "own-key").unwrap();
    let state = make_worker_state(
        worker_dir.path(),
        docker_addr,
        &format!("http://{ui_addr}"),
        Some("own-key"),
        Some(TEST_FLEET_KEY),
    );

    for _ in 0..(AUTH_FAILURE_DISCARD_AFTER * 2) {
        assert_eq!(
            heartbeat::send_heartbeat(&state).await,
            HeartbeatOutcome::Failed
        );
    }
    assert_eq!(state.own_worker_key().unwrap().expose(), "own-key");
    assert!(key_file.exists());

    ui_handle.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 6. Cleartext plain-HTTP refusal to public host
// ---------------------------------------------------------------------------

#[tokio::test]
async fn plain_http_to_public_host_is_refused_and_health_degrades_without_leaking_host() {
    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let worker_dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(
        worker_dir.path(),
        docker_addr,
        "http://203.0.113.7:8080",
        Some("own-key"),
        None,
    );

    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Refused
    );
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Refused
    );
    {
        let h = state.health.lock().unwrap();
        assert!(!h.ui_connected);
        assert!(h.consecutive_heartbeat_failures >= 2);
        assert!(h.last_error_text.contains("plain http:// to 203.0.113.7"));
    }

    // /api/health answers 503 degraded without leaking the UI host IP.
    let router = build_worker_router_with_state(state.clone());
    let resp = router
        .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = axum::body::to_bytes(resp.into_body(), 16 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("plain http:// to a host"));
    assert!(!text.contains("203.0.113.7"));

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 7. Mandatory safety rule #3: No key, token or full address in Debug / HTML / errors
// ---------------------------------------------------------------------------

#[tokio::test]
async fn no_secret_or_full_address_in_debug_or_status_page() {
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new("super-secret-worker-key-xyz")),
        fleet_key: Some(Secret::new("super-secret-fleet-key-abc")),
        key_pending: true,
        worker_name: "box-1".to_owned(),
        worker_url: "https://user:hunter2@private.example.internal:8081/secret".to_owned(),
    };
    let dbg_auth = format!("{auth:?}");
    assert!(!dbg_auth.contains("super-secret-worker-key-xyz"));
    assert!(!dbg_auth.contains("super-secret-fleet-key-abc"));
    assert!(!dbg_auth.contains("hunter2"));
    assert!(!dbg_auth.contains("private.example.internal"));

    let rt = HeartbeatRuntimeState {
        consecutive_auth_failures: 2,
        link_hint_logged: false,
        ui_url_refusal_logged: false,
        egress_cache: None,
        secure_vm_fence_file: None,
        secure_vm_selftest_file: None,
    };
    let dbg_rt = format!("{rt:?}");
    assert!(!dbg_rt.contains("hunter2"));

    // Status page redacts userinfo in CASHPILOT_UI_URL.
    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let worker_dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(
        worker_dir.path(),
        docker_addr,
        "https://admin:hunter2@ui.internal:8080",
        Some("own-key"),
        None,
    );
    state.health.lock().unwrap().ui_connected = true;
    let router = build_worker_router_with_state(state);
    let resp = router
        .oneshot(
            Request::get("/")
                .header(header::AUTHORIZATION, "Bearer own-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    let html_text = String::from_utf8_lossy(&html);
    assert!(!html_text.contains("hunter2"));
    assert!(html_text.contains("https://ui.internal:8080"));

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 8. Real TLS HTTP client + resilience (hang, early close, oversized body)
// ---------------------------------------------------------------------------

#[tokio::test]
#[allow(deprecated)]
async fn real_tls_client_connects_over_https_and_survives_hang_early_close_and_huge_body() {
    // 8a. Real HTTPS server with rcgen self-signed cert + tokio-rustls.
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let cert_der = rustls_pki_types::CertificateDer::from(cert.cert.der().to_vec());
    let key_der = rustls_pki_types::PrivateKeyDer::Pkcs8(
        rustls_pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()),
    );
    let server_cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert_der.clone()], key_der)
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));
    let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tls_port = tls_listener.local_addr().unwrap().port();
    let tls_server = tokio::spawn(async move {
        if let Ok((stream, _)) = tls_listener.accept().await
            && let Ok(mut tls_stream) = acceptor.accept(stream).await
        {
            let mut buf = [0u8; 4096];
            let _ = tls_stream.read(&mut buf).await;
            let reply = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 28\r\nConnection: close\r\n\r\n{\"status\":\"ok\",\"worker_id\":1}";
            let _ = tls_stream.write_all(reply).await;
            let _ = tls_stream.shutdown().await;
        }
    });

    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert_der).unwrap();
    let tls_client =
        heartbeat::build_http_client_with_roots(roots, Duration::from_secs(5)).unwrap();

    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let worker_dir = tempfile::tempdir().unwrap();
    let mut raw_state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("own-key")),
            fleet_key: None,
            key_pending: false,
            worker_name: "tls-box".to_owned(),
            worker_url: "http://127.0.0.1:8081".to_owned(),
        },
        DockerClient::new(DockerEndpoint::Tcp {
            host: docker_addr.ip().to_string(),
            port: docker_addr.port(),
        }),
    );
    raw_state.data_dir = worker_dir.path().to_path_buf();
    raw_state.ui_url = format!("https://localhost:{tls_port}");
    raw_state.egress_detect_off = true;
    raw_state.http_client = tls_client;
    let state = Arc::new(raw_state);

    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    assert!(state.health.lock().unwrap().ui_connected);
    let _ = tls_server.await;

    // 8b. Server that hangs (accepts TCP, never replies) hits client timeout cleanly.
    let hang_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hang_addr = hang_listener.local_addr().unwrap();
    let hang_server = tokio::spawn(async move {
        let (_sock, _) = hang_listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    let mut hang_state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("own-key")),
            fleet_key: None,
            key_pending: false,
            worker_name: "hang-box".to_owned(),
            worker_url: "http://127.0.0.1:8081".to_owned(),
        },
        DockerClient::new(DockerEndpoint::Tcp {
            host: docker_addr.ip().to_string(),
            port: docker_addr.port(),
        }),
    );
    hang_state.data_dir = worker_dir.path().to_path_buf();
    hang_state.ui_url = format!("http://{hang_addr}");
    hang_state.egress_detect_off = true;
    hang_state.http_client = heartbeat::build_http_client_with_roots(
        heartbeat::default_roots(),
        Duration::from_millis(300),
    )
    .unwrap();
    let hang_state = Arc::new(hang_state);
    assert_eq!(
        heartbeat::send_heartbeat(&hang_state).await,
        HeartbeatOutcome::Failed
    );
    hang_server.abort();

    // 8c. Server that closes immediately without replying.
    let close_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let close_addr = close_listener.local_addr().unwrap();
    let close_server = tokio::spawn(async move {
        if let Ok((sock, _)) = close_listener.accept().await {
            drop(sock);
        }
    });
    let close_state = make_worker_state(
        worker_dir.path(),
        docker_addr,
        &format!("http://{close_addr}"),
        Some("own-key"),
        None,
    );
    assert_eq!(
        heartbeat::send_heartbeat(&close_state).await,
        HeartbeatOutcome::Failed
    );
    let _ = close_server.await;

    // 8d. Server that sends an oversized body (> MAX_HEARTBEAT_REPLY_BYTES) is capped without OOM.
    let huge_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let huge_addr = huge_listener.local_addr().unwrap();
    let huge_server = tokio::spawn(async move {
        if let Ok((mut sock, _)) = huge_listener.accept().await {
            let mut req_buf = [0u8; 4096];
            let _ = sock.read(&mut req_buf).await;
            let total = MAX_HEARTBEAT_REPLY_BYTES + 256 * 1024;
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
            );
            let _ = sock.write_all(hdr.as_bytes()).await;
            let chunk = vec![b' '; 64 * 1024];
            let mut sent = 0;
            while sent < total {
                if sock.write_all(&chunk).await.is_err() {
                    break;
                }
                sent += chunk.len();
            }
        }
    });
    let huge_state = make_worker_state(
        worker_dir.path(),
        docker_addr,
        &format!("http://{huge_addr}"),
        Some("own-key"),
        None,
    );
    // Heartbeat landed (200), body read was capped and aborted cleanly without panicking.
    assert_eq!(
        heartbeat::send_heartbeat(&huge_state).await,
        HeartbeatOutcome::Ok
    );
    assert!(huge_state.health.lock().unwrap().ui_connected);
    huge_server.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 9. Mandatory safety rule #4: Loop survives errors, confirms enrolment immediately, stops cleanly
// ---------------------------------------------------------------------------

#[tokio::test]
async fn heartbeat_loop_survives_errors_confirms_enrolment_at_once_and_stops_cleanly() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_clone = calls.clone();
    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(move |headers: HeaderMap| {
            let n = calls_clone.fetch_add(1, Ordering::SeqCst);
            async move {
                match n {
                    // Round 0: server returns 500 (error) — loop must survive!
                    0 => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                    // Round 1: enrols and hands back worker_key.
                    1 => {
                        Json(json!({"status": "ok", "worker_id": 1, "worker_key": "loop-own-key"}))
                            .into_response()
                    }
                    // Round 2: immediate confirmation with loop-own-key.
                    _ => {
                        let auth = headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        assert_eq!(auth, "Bearer loop-own-key");
                        Json(json!({"status": "ok", "worker_id": 1})).into_response()
                    }
                }
            }
        }),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_addr = ui_listener.local_addr().unwrap();
    let ui_handle = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, ui_app).await;
    });

    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let worker_dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(
        worker_dir.path(),
        docker_addr,
        &format!("http://{ui_addr}"),
        None,
        Some(TEST_FLEET_KEY),
    );

    let handles = loops::spawn_background_loops(
        state.clone(),
        LoopConfig {
            heartbeat_interval: Duration::from_millis(50),
            guard_interval: Duration::from_secs(60),
            initial_docker_available: true,
            ..Default::default()
        },
    );

    // Wait until at least 3 calls land: 500 -> enrol -> immediate confirm.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while calls.load(Ordering::SeqCst) < 3 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "heartbeat loop did not survive error and complete enrolment confirmation (calls={})",
            calls.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(state.own_worker_key().unwrap().expose(), "loop-own-key");
    assert!(!state.is_key_pending());

    // Shutdown ends loops cleanly and promptly.
    let start_stop = tokio::time::Instant::now();
    state.request_shutdown();
    handles.shutdown(Duration::from_secs(2)).await;
    assert!(
        start_stop.elapsed() < Duration::from_secs(1),
        "loops must exit promptly on shutdown"
    );

    ui_handle.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 10. Client ID bootstrap rules (3.x TestClientId & TestClientIdIsNotTheContainerHostname)
// ---------------------------------------------------------------------------

#[test]
fn client_id_bootstrap_matches_3x_migration_and_ephemeral_rules() {
    // Brand new worker gets a random 32-hex id persisted with mode 0600.
    let dir1 = tempfile::tempdir().unwrap();
    let cid1 = heartbeat::load_or_create_client_id(dir1.path(), "my-host", false, false);
    assert_eq!(cid1.len(), 32);
    assert_ne!(cid1, "my-host");
    assert_eq!(
        heartbeat::load_or_create_client_id(dir1.path(), "renamed-host", false, false),
        cid1
    );

    // Already-enrolled worker with real hostname migrates by reusing hostname.
    let dir2 = tempfile::tempdir().unwrap();
    let cid2 = heartbeat::load_or_create_client_id(dir2.path(), "charlie", true, true);
    assert_eq!(cid2, "charlie");

    // Already-enrolled worker inside Docker with 12-hex container ID does NOT adopt it.
    let dir3 = tempfile::tempdir().unwrap();
    let cid3 = heartbeat::load_or_create_client_id(dir3.path(), "515ccbc46cd9", true, true);
    assert_ne!(cid3, "515ccbc46cd9");
    assert_eq!(cid3.len(), 32);

    // Same 12-hex name OUTSIDE Docker still migrates.
    let dir4 = tempfile::tempdir().unwrap();
    let cid4 = heartbeat::load_or_create_client_id(dir4.path(), "515ccbc46cd9", true, false);
    assert_eq!(cid4, "515ccbc46cd9");
}

// ---------------------------------------------------------------------------
// 11. Secure VM info & feature advertisement
// ---------------------------------------------------------------------------

#[tokio::test]
async fn secure_vm_info_reads_guard_files_and_advertises_secure_vm_feature() {
    let captured: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let cap_clone = captured.clone();
    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(move |Json(body): Json<Value>| {
            let cap = cap_clone.clone();
            async move {
                *cap.lock().unwrap() = Some(body);
                Json(json!({"status": "ok", "worker_id": 1}))
            }
        }),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_addr = ui_listener.local_addr().unwrap();
    let ui_handle = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, ui_app).await;
    });

    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let worker_dir = tempfile::tempdir().unwrap();
    let fence_file = worker_dir.path().join("fence.json");
    let selftest_file = worker_dir.path().join("selftest.json");
    std::fs::write(
        &fence_file,
        json!({"state": "failed", "checked_at": 1795816133, "reason": "x".repeat(500)}).to_string(),
    )
    .unwrap();
    std::fs::write(
        &selftest_file,
        json!({"ok": true, "checked_at": 1795816134, "failed": ["FAIL ui"]}).to_string(),
    )
    .unwrap();

    let mut raw_state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("own-key")),
            fleet_key: None,
            key_pending: false,
            worker_name: "vm-box".to_owned(),
            worker_url: "http://127.0.0.1:8081".to_owned(),
        },
        DockerClient::new(DockerEndpoint::Tcp {
            host: docker_addr.ip().to_string(),
            port: docker_addr.port(),
        }),
    );
    raw_state.data_dir = worker_dir.path().to_path_buf();
    raw_state.ui_url = format!("http://{ui_addr}");
    raw_state.egress_detect_off = true;
    raw_state.secure_vm_of = Some("nas".to_owned());
    {
        let mut rt = raw_state.heartbeat_state.lock().unwrap();
        rt.secure_vm_fence_file = Some(fence_file);
        rt.secure_vm_selftest_file = Some(selftest_file);
    }
    let state = Arc::new(raw_state);

    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    let payload = captured.lock().unwrap().clone().unwrap();
    let sys = &payload["system_info"];
    let features: Vec<&str> = sys["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(features.contains(&"secure_vm"));
    assert_eq!(sys["secure_vm"]["host"], "nas");
    assert_eq!(sys["secure_vm"]["fence"]["state"], "failed");
    assert_eq!(
        sys["secure_vm"]["fence"]["reason"].as_str().unwrap().len(),
        200
    );
    // ok: true with a failed line must evaluate to ok: false.
    assert_eq!(sys["secure_vm"]["selftest"]["ok"], false);

    ui_handle.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 12. Guard loop hold_direct_earners stops direct earners on proxied_only boxes
// ---------------------------------------------------------------------------

#[tokio::test]
async fn hold_direct_earners_stops_only_non_proxied_containers_when_proxied_only() {
    let stopped_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let stopped_clone = stopped_ids.clone();
    let app = Router::new()
        .route(
            "/containers/json",
            get(|| async {
                Json(json!([
                    {
                        "Id": "direct111111",
                        "Names": ["/cashpilot-honeygain"],
                        "State": "running",
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "honeygain"
                        }
                    },
                    {
                        "Id": "proxied22222",
                        "Names": ["/cashpilot-honeygain-p1"],
                        "State": "running",
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "honeygain",
                            "cashpilot.proxy": "1"
                        }
                    }
                ]))
            }),
        )
        .route(
            "/containers/{id}/stop",
            post(
                move |axum::extract::Path(id): axum::extract::Path<String>| {
                    let s = stopped_clone.clone();
                    async move {
                        s.lock().unwrap().push(id);
                        StatusCode::NO_CONTENT
                    }
                },
            ),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let worker_dir = tempfile::tempdir().unwrap();
    let mut raw_state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: "proxied-box".to_owned(),
            worker_url: String::new(),
        },
        DockerClient::new(DockerEndpoint::Tcp {
            host: docker_addr.ip().to_string(),
            port: docker_addr.port(),
        }),
    );
    raw_state.data_dir = worker_dir.path().to_path_buf();
    raw_state.proxied_only = true;
    let state = Arc::new(raw_state);

    let stopped = loops::hold_direct_earners(&state).await;
    assert_eq!(stopped, vec!["cashpilot-honeygain".to_owned()]);
    assert_eq!(
        *stopped_ids.lock().unwrap(),
        vec!["direct111111".to_owned()]
    );

    docker_handle.abort();
}
