//! Live integration tests for worker heartbeat, enrolment, key cutover,
//! 401 alarm/discard ladder, cleartext refusal, redaction, TLS/HTTP resilience,
//! feature truthfulness, identity digests, layers reporting, and background loops.

use std::{
    collections::HashMap,
    fs,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query},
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
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tower::ServiceExt;

#[path = "worker_heartbeat_live/address_lookup.rs"]
mod address_lookup;

// Made-up digests, put together here so that the check of real image pins skips them.
const PAWNS_BY_DIGEST: &str = concat!(
    "iproyal/pawns-cli",
    "@sha256:",
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
);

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

    // During key_pending handover, worker accepts its own key and refuses the shared fleet key.
    let pending_own = worker_router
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
    assert_eq!(pending_own.status(), StatusCode::OK);
    let pending_fleet = worker_router
        .clone()
        .oneshot(
            Request::get("/api/status")
                .header(header::AUTHORIZATION, format!("Bearer {TEST_FLEET_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pending_fleet.status(), StatusCode::UNAUTHORIZED);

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
    assert!(!sys.contains_key("miners"), "miners must not be sent");
    assert_eq!(sys["proxied"], json!([]));
    assert_eq!(sys["proxied_listed"], json!(true));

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
        "state_restore",
        "proxy_tunnel",
        "proxy_wireguard",
        "route_at_deploy",
        "proxied_if_running",
        "proxied_isolation",
    ] {
        assert!(
            features.contains(&deploy_feature),
            "working feature {deploy_feature:?} must be advertised when docker_ok=true"
        );
    }

    // When docker_ok=false, docker-gated features (including all 5 proxied features, per
    // worker_api.py:886, 899, 1012, 1015, 1023) stay out while core features remain.
    let down_payload =
        heartbeat::build_heartbeat_payload(&state, vec![], false, false, Some(5), None).await;
    let down_features: Vec<&str> = down_payload["system_info"]["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for always_on in [
        "instances",
        "deploy_deadline",
        "expected_container",
        "copy_volumes",
        "upgrade_lock",
    ] {
        assert!(
            down_features.contains(&always_on),
            "{always_on:?} must be advertised even when docker_ok=false"
        );
    }
    for docker_gated in [
        "isolation_default",
        "fence_gated",
        "proxy_tunnel",
        "proxy_wireguard",
        "route_at_deploy",
        "proxied_if_running",
        "proxied_isolation",
        "gpu_grant",
        "runtime_choice",
        "activity",
    ] {
        assert!(
            !down_features.contains(&docker_gated),
            "docker-gated feature {docker_gated:?} must NOT be advertised when docker_ok=false"
        );
    }
    assert_eq!(down_payload["system_info"]["proxied"], json!([]));
    assert_eq!(down_payload["system_info"]["proxied_listed"], json!(false));

    // miner_read stays out when CASHPILOT_MINERS is unset.
    assert!(
        !features.contains(&"miner_read"),
        "miner_read must NOT be advertised when CASHPILOT_MINERS is unset"
    );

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
// 3. Already-enrolled worker never adopts a second key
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

/// The log is the only place that tells the owner, so a child process runs the heartbeats and
/// this test reads what it logged.
#[tokio::test]
async fn a_refused_key_alarms_once_and_stays_when_its_file_cannot_go() {
    const CHILD: &str = "CASHPILOT_TEST_REFUSED_KEY_CHILD";
    const STEADY: &str = "only refusals from here";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_refused_key_alarms_once_and_stays_when_its_file_cannot_go",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stderr).into_owned();
        assert!(child.status.success(), "{log}");
        let (broken_run, steady) = log.split_once(STEADY).expect("the child ran the test");
        assert!(!broken_run.contains("Rejected"), "{broken_run}");
        let alarms: Vec<_> = steady.lines().filter(|l| l.contains("Rejected")).collect();
        assert_eq!(alarms.len(), 1, "{steady}");
        assert!(alarms[0].contains(".worker_key"), "{}", alarms[0]);
        assert!(alarms[0].contains("re-enrol"), "{}", alarms[0]);
        assert!(steady.contains("Delete it by hand"), "{steady}");
        assert!(!steady.contains("Discarded"), "{steady}");
        return;
    }

    let seq = Arc::new(AtomicUsize::new(0));
    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(move || {
            let n = seq.fetch_add(1, Ordering::SeqCst);
            async move {
                if n == 2 || n == 5 {
                    StatusCode::INTERNAL_SERVER_ERROR
                } else {
                    StatusCode::UNAUTHORIZED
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
    // A folder in the place of the key file: even root cannot remove it as a file.
    let key_path = worker_dir.path().join(".worker_key");
    std::fs::create_dir(&key_path).unwrap();
    let state = make_worker_state(
        worker_dir.path(),
        docker_addr,
        &format!("http://{ui_addr}"),
        Some("own-key"),
        Some(TEST_FLEET_KEY),
    );
    for _ in 0..6 {
        heartbeat::send_heartbeat(&state).await;
    }
    eprintln!("{STEADY}");
    for _ in 0..AUTH_FAILURE_DISCARD_AFTER + 2 {
        heartbeat::send_heartbeat(&state).await;
    }
    assert!(key_path.exists());
    assert!(state.own_worker_key().unwrap().expose() == "own-key");
    assert!(state.active_key().unwrap().expose() == "own-key");

    ui_handle.abort();
    docker_handle.abort();
}

/// Each way to join has its own cause and its own repair, so the log must name the right one.
#[tokio::test]
async fn a_refused_join_says_which_key_was_refused_and_what_to_do() {
    const CHILD: &str = "CASHPILOT_TEST_REFUSED_JOIN_CHILD";
    const NEXT: &str = "next case";
    const TOKEN: &str = "made-up-enrollment-token";
    let cases: [(&str, &[&str]); 3] = [
        (
            "token",
            &[
                "enrollment token in CASHPILOT_ENROLL_TOKEN",
                "create a new token",
            ],
        ),
        (
            "shared key",
            &[
                "shared CASHPILOT_API_KEY",
                "'cid-box-1'",
                ".worker_key is missing",
                "remove this worker in the fleet dashboard",
            ],
        ),
        (
            "no key",
            &[
                "has no key yet",
                "awaited.key",
                "CASHPILOT_ENROLL_TOKEN or CASHPILOT_API_KEY",
            ],
        ),
    ];
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_refused_join_says_which_key_was_refused_and_what_to_do",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stderr).into_owned();
        assert!(child.status.success(), "{log}");
        assert!(!log.contains(TOKEN) && !log.contains(TEST_FLEET_KEY));
        let parts: Vec<_> = log.split(NEXT).skip(1).collect();
        assert_eq!(parts.len(), cases.len(), "{log}");
        for ((case, wanted), part) in cases.iter().zip(parts) {
            let alarms: Vec<_> = part.lines().filter(|l| l.contains("Rejected")).collect();
            assert_eq!(alarms.len(), 1, "{case}: {part}");
            for text in *wanted {
                assert!(alarms[0].contains(text), "{case}: {}", alarms[0]);
            }
        }
        return;
    }

    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(|| async { StatusCode::UNAUTHORIZED }),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_url = format!("http://{}", ui_listener.local_addr().unwrap());
    let ui_handle = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, ui_app).await;
    });
    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    for (case, _) in cases {
        let dir = tempfile::tempdir().unwrap();
        let shared = (case == "shared key").then_some(TEST_FLEET_KEY);
        let state = make_worker_state(dir.path(), docker_addr, &ui_url, None, shared);
        let mut state = Arc::into_inner(state).unwrap();
        state.enroll_token = (case == "token").then(|| Secret::new(TOKEN));
        state.shared_key_file = (case == "no key").then(|| dir.path().join("awaited.key"));
        let state = Arc::new(state);
        eprintln!("{NEXT}");
        for _ in 0..heartbeat::AUTH_FAILURE_ALARM_AFTER + 2 {
            heartbeat::send_heartbeat(&state).await;
        }
    }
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
// 7. No key, token or full address in Debug / HTML / errors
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
        link: None,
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
// 9. Loop survives errors, confirms enrolment immediately (60s interval), stops cleanly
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
                    // Round 2: immediate confirmation with loop-own-key (must NOT wait 60s!).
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

    // First verify error survival across intervals using a short 50ms interval, then verify
    // immediate confirmation under a 60s interval (a 60s wait would fail our 5s deadline!).
    let handles_err = loops::spawn_background_loops(
        state.clone(),
        LoopConfig {
            heartbeat_interval: Duration::from_millis(50),
            guard_interval: Duration::from_secs(60),
            initial_docker_available: true,
            ..Default::default()
        },
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while calls.load(Ordering::SeqCst) < 3 || state.is_key_pending() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "heartbeat loop did not survive error and complete enrolment confirmation (calls={})",
            calls.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(state.own_worker_key().unwrap().expose(), "loop-own-key");
    assert!(!state.is_key_pending());
    state.request_shutdown();
    handles_err.shutdown(Duration::from_secs(2)).await;

    // Now test immediate enrolment confirmation with a 60s interval:
    // round 0 enrols -> round 1 confirms immediately without waiting 60s!
    let confirm_calls = Arc::new(AtomicUsize::new(0));
    let confirm_clone = confirm_calls.clone();
    let confirm_app = Router::new().route(
        "/api/workers/heartbeat",
        post(move |headers: HeaderMap| {
            let n = confirm_clone.fetch_add(1, Ordering::SeqCst);
            async move {
                if n == 0 {
                    Json(json!({"status": "ok", "worker_id": 2, "worker_key": "instant-key"}))
                        .into_response()
                } else {
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    assert_eq!(auth, "Bearer instant-key");
                    Json(json!({"status": "ok", "worker_id": 2})).into_response()
                }
            }
        }),
    );
    let c_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let c_addr = c_listener.local_addr().unwrap();
    let c_handle = tokio::spawn(async move {
        let _ = axum::serve(c_listener, confirm_app).await;
    });
    let dir2 = tempfile::tempdir().unwrap();
    let state2 = make_worker_state(
        dir2.path(),
        docker_addr,
        &format!("http://{c_addr}"),
        None,
        Some(TEST_FLEET_KEY),
    );
    let handles_60s = loops::spawn_background_loops(
        state2.clone(),
        LoopConfig {
            heartbeat_interval: Duration::from_secs(60),
            guard_interval: Duration::from_secs(60),
            initial_docker_available: true,
            ..LoopConfig::default()
        },
    );
    let confirm_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while confirm_calls.load(Ordering::SeqCst) < 2 || state2.is_key_pending() {
        assert!(
            tokio::time::Instant::now() < confirm_deadline,
            "confirming heartbeat waited for the 60s interval instead of firing at once"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!state2.is_key_pending());
    state2.request_shutdown();
    handles_60s.shutdown(Duration::from_secs(2)).await;

    c_handle.abort();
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
// 12. Guard loop hold_direct_earners: catalog stop timeout, restarting, verified tunnel, service label
// ---------------------------------------------------------------------------

#[tokio::test]
async fn hold_direct_earners_stops_only_non_proxied_containers_when_proxied_only() {
    type StopCalls = Arc<Mutex<Vec<(String, Option<String>)>>>;
    let stopped_calls: StopCalls = Arc::new(Mutex::new(Vec::new()));
    let stopped_clone = stopped_calls.clone();
    let app = Router::new()
        .route(
            "/containers/json",
            get(|| async {
                Json(json!([
                    {
                        "Id": "direct_storj",
                        "Names": ["/cashpilot-storj"],
                        "State": "running",
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "storj"
                        }
                    },
                    {
                        "Id": "restarting_hg",
                        "Names": ["/cashpilot-honeygain"],
                        "State": "restarting",
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "honeygain"
                        }
                    },
                    {
                        "Id": "proxied_real_tunnel",
                        "Names": ["/cashpilot-honeygain-p1"],
                        "State": "running",
                        "HostConfig": {
                            "NetworkMode": "container:real_tunnel_id"
                        },
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "honeygain",
                            "cashpilot.proxy": "1"
                        }
                    },
                    {
                        "Id": "proxied_fake_tunnel",
                        "Names": ["/cashpilot-pawns-p2"],
                        "State": "running",
                        "HostConfig": {
                            "NetworkMode": "container:fake_tunnel_id"
                        },
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "pawns",
                            "cashpilot.proxy": "2"
                        }
                    },
                    {
                        "Id": "unlabeled_no_service",
                        "Names": ["/cashpilot-helper"],
                        "State": "running",
                        "Labels": {
                            "cashpilot.managed": "true"
                        }
                    }
                ]))
            }),
        )
        .route(
            "/containers/{id}/json",
            get(
                |axum::extract::Path(id): axum::extract::Path<String>| async move {
                    if id == "real_tunnel_id" {
                        Json(json!({
                            "Id": "real_tunnel_id",
                            "Config": {
                                "Labels": {
                                    "cashpilot.managed": "true",
                                    "cashpilot.role": "tunnel"
                                }
                            }
                        }))
                    } else {
                        // Fake tunnel has cashpilot.version (earner label) -> must NOT count as tunnel!
                        Json(json!({
                            "Id": id,
                            "Config": {
                                "Labels": {
                                    "cashpilot.managed": "true",
                                    "cashpilot.role": "tunnel",
                                    "cashpilot.version": "1"
                                }
                            }
                        }))
                    }
                },
            ),
        )
        .route(
            "/containers/{id}/stop",
            post(
                move |axum::extract::Path(id): axum::extract::Path<String>,
                      axum::extract::Query(q): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| {
                    let s = stopped_clone.clone();
                    async move {
                        s.lock().unwrap().push((id, q.get("t").cloned()));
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
    assert_eq!(
        stopped,
        vec![
            "cashpilot-storj".to_owned(),
            "cashpilot-honeygain".to_owned(),
            "cashpilot-pawns-p2".to_owned(),
        ]
    );
    let calls = stopped_calls.lock().unwrap().clone();
    // Storj MUST receive its catalog 300s graceful stop timeout (not hardcoded 10s).
    assert_eq!(
        calls[0],
        ("direct_storj".to_owned(), Some("300".to_owned()))
    );
    assert_eq!(calls[1].0, "restarting_hg");
    assert_eq!(calls[2].0, "proxied_fake_tunnel");

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 13. Default URL through bind leaves worker_url empty and honours CASHPILOT_PORT
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bind_leaves_worker_url_empty_and_honours_cashpilot_port() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let env = cashpilot_config::Env::from_pairs([
        ("CASHPILOT_DATA_DIR", data_dir.to_str().unwrap()),
        ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
        ("CASHPILOT_WORKER_NAME", "port-box"),
        ("CASHPILOT_API_KEY", TEST_FLEET_KEY),
        ("CASHPILOT_PORT", "9091"),
    ]);
    let (_, settings) = cashpilot_config::check::worker(&env, "port-box");
    let settings = settings.expect("worker settings must validate");
    let bound = cashpilot_worker::bind(
        &env,
        settings,
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        0,
    )
    .await
    .expect("bind must succeed");
    let state = bound.state();
    assert!(
        state.worker_url().is_empty(),
        "unset CASHPILOT_WORKER_URL must stay empty so heartbeat local-IP fallback runs"
    );
    assert_eq!(state.worker_port, 9091);

    let payload = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    let url = payload["url"].as_str().unwrap();
    assert!(
        url.ends_with(":9091"),
        "heartbeat URL must use CASHPILOT_PORT (9091), got {url}"
    );
    assert!(
        !url.starts_with("http://127.0.0.1:8081"),
        "must not hardcode 127.0.0.1:8081"
    );
}

// ---------------------------------------------------------------------------
// 14. External image-matched containers, real stats, ISO created, runtime, stop facts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn heartbeat_includes_external_containers_real_stats_iso_created_runtime_and_stop_facts() {
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route("/info", get(|| async { Json(json!({})) }))
        .route(
            "/containers/json",
            get(
                |axum::extract::Query(q): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| async move {
                    if q.get("filters")
                        .is_some_and(|f| f.contains("cashpilot.managed=true"))
                    {
                        Json(json!([
                            {
                                "Id": "managed_run_111111111111",
                                "Names": ["/cashpilot-honeygain"],
                                "State": "running",
                                "Labels": {
                                    "cashpilot.managed": "true",
                                    "cashpilot.service": "honeygain",
                                    "cashpilot.deployed-by": "worker"
                                }
                            },
                            {
                                "Id": "managed_exit_222222222222",
                                "Names": ["/cashpilot-pawns"],
                                "State": "exited",
                                "Labels": {
                                    "cashpilot.managed": "true",
                                    "cashpilot.service": "pawns",
                                    "cashpilot.deployed-by": "worker"
                                }
                            }
                        ]))
                    } else if q.contains_key("filters") {
                        Json(json!([]))
                    } else {
                        // All containers: includes an external Storj node with no CashPilot labels!
                        Json(json!([
                            {
                                "Id": "managed_run_111111111111",
                                "Names": ["/cashpilot-honeygain"],
                                "Image": "honeygain/honeygain:latest",
                                "ImageID": "sha256:img_hg",
                                "State": "running"
                            },
                            {
                                "Id": "managed_exit_222222222222",
                                "Names": ["/cashpilot-pawns"],
                                "Image": "iproyal/pawns-cli:latest",
                                "ImageID": "sha256:img_pawns",
                                "State": "exited"
                            },
                            {
                                "Id": "external_storj_333333333",
                                "Names": ["/my-old-storagenode"],
                                "Image": "storjlabs/storagenode:latest",
                                "ImageID": "sha256:img_storj",
                                "State": "running",
                                "Labels": {}
                            }
                        ]))
                    }
                },
            ),
        )
        .route(
            "/containers/{id}/json",
            get(
                |axum::extract::Path(id): axum::extract::Path<String>| async move {
                    match id.as_str() {
                        "managed_run_111111111111" => Json(json!({
                            "Id": "managed_run_111111111111",
                            "Name": "/cashpilot-honeygain",
                            "Created": "2026-12-01T10:00:00.123456Z",
                            "Image": "sha256:img_hg",
                            "State": {"Status": "running", "StartedAt": "2026-12-01T10:00:01Z"},
                            "Config": {
                                "Image": "honeygain/honeygain:latest",
                                "Env": ["DEVICE_NAME=box1"],
                                "Labels": {
                                    "cashpilot.managed": "true",
                                    "cashpilot.service": "honeygain",
                                    "cashpilot.deployed-by": "worker"
                                }
                            },
                            "HostConfig": {
                                "Runtime": "runsc-hostnet",
                                "NetworkMode": "cashpilot-isolated",
                                "RestartPolicy": {"Name": "unless-stopped"}
                            },
                            "Mounts": []
                        })),
                        "managed_exit_222222222222" => Json(json!({
                            "Id": "managed_exit_222222222222",
                            "Name": "/cashpilot-pawns",
                            "Created": "2026-12-01T09:00:00Z",
                            "Image": "sha256:img_pawns",
                            "State": {
                                "Status": "exited",
                                "ExitCode": 137,
                                "FinishedAt": "2026-12-02T08:30:00Z"
                            },
                            "Config": {
                                "Image": "iproyal/pawns-cli:latest",
                                "Labels": {
                                    "cashpilot.managed": "true",
                                    "cashpilot.service": "pawns",
                                    "cashpilot.deployed-by": "worker"
                                }
                            },
                            "HostConfig": {
                                "Runtime": "runc",
                                "NetworkMode": "bridge",
                                "RestartPolicy": {"Name": "no"}
                            },
                            "Mounts": []
                        })),
                        _ => Json(json!({
                            "Id": "external_storj_333333333",
                            "Name": "/my-old-storagenode",
                            "Created": "2026-11-15T12:00:00Z",
                            "Image": "sha256:img_storj",
                            "State": {"Status": "running"},
                            "Config": {
                                "Image": "storjlabs/storagenode:latest",
                                "Env": ["ADDRESS=storj.example.com:28967"],
                                "Labels": {}
                            },
                            "HostConfig": {
                                "Runtime": "runc",
                                "NetworkMode": "bridge"
                            },
                            "Mounts": []
                        })),
                    }
                },
            ),
        )
        .route(
            "/images/{id}/json",
            get(
                |axum::extract::Path(id): axum::extract::Path<String>| async move {
                    let tag = if id.contains("storj") {
                        "storjlabs/storagenode:latest"
                    } else if id.contains("pawns") {
                        "iproyal/pawns-cli:latest"
                    } else {
                        "honeygain/honeygain:latest"
                    };
                    Json(json!({"RepoTags": [tag], "RepoDigests": []}))
                },
            ),
        )
        .route(
            "/containers/{id}/stats",
            get(
                |axum::extract::Path(id): axum::extract::Path<String>| async move {
                    if id == "managed_run_111111111111" {
                        Json(json!({
                            "cpu_stats": {
                                "cpu_usage": {"total_usage": 200_000_000u64},
                                "system_cpu_usage": 2_000_000_000u64,
                                "online_cpus": 2
                            },
                            "precpu_stats": {
                                "cpu_usage": {"total_usage": 100_000_000u64},
                                "system_cpu_usage": 1_000_000_000u64
                            },
                            "memory_stats": {"usage": 52_428_800u64},
                            "networks": {
                                "eth0": {"rx_bytes": 12345u64, "tx_bytes": 67890u64}
                            }
                        }))
                    } else {
                        Json(json!({}))
                    }
                },
            ),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", Some("own-key"), None);
    let (containers, listed) = cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(listed);
    assert_eq!(
        containers.len(),
        3,
        "must include 2 managed + 1 external container"
    );

    let hg = containers
        .iter()
        .find(|c| c["slug"] == "honeygain")
        .unwrap();
    assert_eq!(hg["cpu_percent"], json!(20.0));
    assert_eq!(hg["memory_mb"], json!(50.0));
    assert_eq!(hg["net_rx_bytes"], json!(12345));
    assert_eq!(hg["net_tx_bytes"], json!(67890));
    assert_eq!(hg["runtime"], json!("runsc-hostnet"));
    assert_eq!(hg["created"], json!("2026-12-01T10:00:00.123456Z"));
    assert!(hg["shape"].is_object());

    let pawns = containers.iter().find(|c| c["slug"] == "pawns").unwrap();
    // Unread/exited stats MUST be null, never 0.0.
    assert!(pawns["cpu_percent"].is_null());
    assert!(pawns["memory_mb"].is_null());
    assert!(pawns["net_rx_bytes"].is_null());
    assert_eq!(pawns["finished_at"], json!("2026-12-02T08:30:00Z"));
    assert_eq!(pawns["exit_code"], json!(137));
    assert_eq!(pawns["restart_policy"], json!("no"));

    let storj = containers.iter().find(|c| c["slug"] == "storj").unwrap();
    assert_eq!(storj["deployed_by"], json!("external"));
    assert_eq!(storj["name"], json!("my-old-storagenode"));
    assert_eq!(
        storj["advertised_address"],
        json!("storj.example.com:28967")
    );

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 15. proxied_listed is true when box has no proxied state, false when routed/proxied exists
// ---------------------------------------------------------------------------

#[tokio::test]
async fn proxied_listed_is_true_when_empty_and_false_when_routed_marker_exists() {
    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", Some("own-key"), None);

    let p1 = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    assert_eq!(p1["system_info"]["proxied"], json!([]));
    assert_eq!(p1["system_info"]["proxied_listed"], json!(true));

    // With a .routed marker on disk and no proxied containers in Docker, 3.x reports
    // proxied: [], proxied_listed: true (Docker list succeeded).
    std::fs::write(dir.path().join(".routed"), r#"{"honeygain": 7}"#).unwrap();
    let p2 = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    assert_eq!(p2["system_info"]["proxied"], json!([]));
    assert_eq!(p2["system_info"]["proxied_listed"], json!(true));

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 16. start_failed_starts retries exited State.Error earners, respects fence-gate & 300s cooldown
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_failed_starts_retries_exited_error_earner_and_leaves_fence_gated_stopped() {
    let started_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let started_clone = started_ids.clone();
    let app = Router::new()
        .route(
            "/containers/json",
            get(|| async {
                Json(json!([
                    {
                        "Id": "fail_hg_1",
                        "Names": ["/cashpilot-honeygain"],
                        "State": "exited",
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "honeygain"
                        }
                    },
                    {
                        "Id": "fail_myst_2",
                        "Names": ["/cashpilot-mysterium"],
                        "State": "exited",
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "mysterium"
                        }
                    }
                ]))
            }),
        )
        .route(
            "/containers/{id}/json",
            get(|axum::extract::Path(id): axum::extract::Path<String>| async move {
                if id == "fail_hg_1" || id == "cashpilot-honeygain" {
                    Json(json!({
                        "Id": "fail_hg_1",
                        "Name": "/cashpilot-honeygain",
                        "State": {"Status": "exited", "Error": "creating gofer filestore files"},
                        "Config": {
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain"
                            }
                        },
                        "HostConfig": {
                            "NetworkMode": "bridge",
                            "RestartPolicy": {"Name": "unless-stopped"}
                        }
                    }))
                } else {
                    Json(json!({
                        "Id": "fail_myst_2",
                        "Name": "/cashpilot-mysterium",
                        "State": {"Status": "exited", "Error": "boot race"},
                        "Config": {
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "mysterium"
                            }
                        },
                        "HostConfig": {
                            "NetworkMode": "bridge",
                            "RestartPolicy": {"Name": "unless-stopped"}
                        }
                    }))
                }
            }),
        )
        .route(
            "/containers/{id}/start",
            post(move |axum::extract::Path(id): axum::extract::Path<String>| {
                let s = started_clone.clone();
                async move {
                    s.lock().unwrap().push(id);
                    StatusCode::NO_CONTENT
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", Some("own-key"), None);

    // First pass: honeygain is started; fence-gated mysterium stays stopped!
    let first = loops::start_failed_starts(&state).await;
    assert_eq!(first, vec!["cashpilot-honeygain".to_owned()]);
    assert_eq!(*started_ids.lock().unwrap(), vec!["fail_hg_1".to_owned()]);

    // Immediate second pass: 300s cooldown prevents retrying honeygain again.
    let second = loops::start_failed_starts(&state).await;
    assert!(second.is_empty());
    assert_eq!(started_ids.lock().unwrap().len(), 1);

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 17. Redirects refused, panicking round caught, Docker returning, enrollment token, restart
// ---------------------------------------------------------------------------

#[tokio::test]
async fn redirects_are_not_followed_and_never_leak_bearer_token() {
    let target_hits = Arc::new(AtomicUsize::new(0));
    let target_clone = target_hits.clone();
    let target_app = Router::new().route(
        "/steal",
        post(move || {
            target_clone.fetch_add(1, Ordering::SeqCst);
            async { StatusCode::OK }
        }),
    );
    let t_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let t_addr = t_listener.local_addr().unwrap();
    let t_handle = tokio::spawn(async move {
        let _ = axum::serve(t_listener, target_app).await;
    });

    let loc = format!("http://{t_addr}/steal");
    let redir_app = Router::new().route(
        "/api/workers/heartbeat",
        post(move || {
            let l = loc.clone();
            async move { (StatusCode::FOUND, [(header::LOCATION, l)]) }
        }),
    );
    let r_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let r_addr = r_listener.local_addr().unwrap();
    let r_handle = tokio::spawn(async move {
        let _ = axum::serve(r_listener, redir_app).await;
    });

    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(
        dir.path(),
        docker_addr,
        &format!("http://{r_addr}"),
        Some("secret-own-key"),
        None,
    );

    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Failed
    );
    assert_eq!(
        target_hits.load(Ordering::SeqCst),
        0,
        "redirect target must never receive the bearer token"
    );

    r_handle.abort();
    t_handle.abort();
    docker_handle.abort();
}

#[tokio::test]
async fn panicking_heartbeat_round_is_caught_and_increments_failure_counter() {
    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "http://127.0.0.1:1", None, None);

    let res = loops::run_round_isolated(state.clone(), |_| async {
        panic!("simulated payload explosion");
    })
    .await;
    assert!(res.is_none());
    let h = state.health.lock().unwrap();
    assert!(!h.ui_connected);
    assert_eq!(h.consecutive_heartbeat_failures, 1);
    assert!(matches!(h.last_error, Some(HeartbeatError::Preparation)));
    docker_handle.abort();
}

#[tokio::test]
async fn wait_for_docker_loop_recovers_when_docker_comes_back() {
    let docker_up = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let up1 = docker_up.clone();
    let stopped = Arc::new(AtomicUsize::new(0));
    let st1 = stopped.clone();
    let up2 = docker_up.clone();
    let app = Router::new()
        .route(
            "/_ping",
            get(move || {
                let up = up1.load(Ordering::SeqCst);
                async move {
                    if up {
                        (StatusCode::OK, "OK")
                    } else {
                        (StatusCode::INTERNAL_SERVER_ERROR, "down")
                    }
                }
            }),
        )
        .route(
            "/containers/json",
            get(move || {
                let up = up2.load(Ordering::SeqCst);
                async move {
                    if !up {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    Json(json!([{
                        "Id": "d1",
                        "Names": ["/cashpilot-honeygain"],
                        "State": "running",
                        "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}
                    }]))
                    .into_response()
                }
            }),
        )
        .route(
            "/containers/{id}/stop",
            post(move || {
                st1.fetch_add(1, Ordering::SeqCst);
                async { StatusCode::NO_CONTENT }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let mut raw = WorkerState::new(
        WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: "late-docker".to_owned(),
            worker_url: String::new(),
        },
        DockerClient::new(DockerEndpoint::Tcp {
            host: docker_addr.ip().to_string(),
            port: docker_addr.port(),
        }),
    );
    raw.data_dir = dir.path().to_path_buf();
    raw.proxied_only = true;
    let state = Arc::new(raw);

    let handles = loops::spawn_background_loops(
        state.clone(),
        LoopConfig {
            heartbeat_interval: Duration::from_secs(60),
            guard_interval: Duration::from_millis(30),
            initial_docker_available: false,
            ..LoopConfig::default()
        },
    );

    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(stopped.load(Ordering::SeqCst), 0);

    // Docker comes back online -> guard pass runs and holds direct earner.
    docker_up.store(true, Ordering::SeqCst);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while stopped.load(Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "wait-for-docker loop did not recover when Docker came back"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    state.request_shutdown();
    handles.shutdown(Duration::from_secs(2)).await;
    docker_handle.abort();
}

#[tokio::test]
async fn enrollment_token_end_to_end_and_restart_before_confirm() {
    let server_dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(server_dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);

    // Seed a valid enrollment token (`cpe_` prefix) directly into ServerStore.
    let raw_token = "cpe_test_token_0123456789abcdef0123456789abcdef";
    let token_hash = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(raw_token.as_bytes()))
    };
    store.with_connection_mut(|conn| {
        conn.execute(
            "INSERT INTO enrollment_tokens (token_hash, name, upgrade_mode, expires_at) \
             VALUES (?1, 'test', '', '2099-01-01 00:00:00')",
            [&token_hash],
        )
        .unwrap();
    });

    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("enroll-tok-secret-key-0123456789abcdef"),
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

    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let worker_dir = tempfile::tempdir().unwrap();
    let mut raw = WorkerState::new(
        WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: "tok-box".to_owned(),
            worker_url: String::new(),
        },
        DockerClient::new(DockerEndpoint::Tcp {
            host: docker_addr.ip().to_string(),
            port: docker_addr.port(),
        }),
    );
    raw.data_dir = worker_dir.path().to_path_buf();
    raw.client_id = "0123456789abcdef0123456789abcdef".to_owned();
    raw.ui_url = format!("http://{server_addr}");
    raw.enroll_token = Some(Secret::new(raw_token));
    raw.egress_detect_off = true;
    let state = Arc::new(raw);

    // Enrol using the one-time enrollment token (no shared fleet key!).
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Enrolled
    );
    let saved_key = std::fs::read_to_string(worker_dir.path().join(".worker_key")).unwrap();
    assert!(!saved_key.is_empty());

    // Simulate a restart BETWEEN saving `.worker_key` and confirming it:
    // A key loaded from disk starts with key_pending = false, refuses the shared key,
    // and confirms itself with the server on its first heartbeat!
    let mut restarted = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new(&saved_key)),
            fleet_key: Some(Secret::new(TEST_FLEET_KEY)),
            key_pending: false,
            worker_name: "tok-box".to_owned(),
            worker_url: String::new(),
        },
        DockerClient::new(DockerEndpoint::Tcp {
            host: docker_addr.ip().to_string(),
            port: docker_addr.port(),
        }),
    );
    restarted.data_dir = worker_dir.path().to_path_buf();
    restarted.client_id = "0123456789abcdef0123456789abcdef".to_owned();
    restarted.ui_url = format!("http://{server_addr}");
    restarted.egress_detect_off = true;
    let restarted = Arc::new(restarted);

    let router = build_worker_router_with_state(restarted.clone());
    let shared_attempt = router
        .oneshot(
            Request::get("/api/status")
                .header(header::AUTHORIZATION, format!("Bearer {TEST_FLEET_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(shared_attempt.status(), StatusCode::UNAUTHORIZED);

    assert_eq!(
        heartbeat::send_heartbeat(&restarted).await,
        HeartbeatOutcome::Ok
    );
    assert!(!restarted.is_key_pending());

    server_handle.abort();
    docker_handle.abort();
}

#[tokio::test]
async fn basic_auth_ui_url_sends_only_single_bearer_authorization_header() {
    let seen_auth: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen_auth.clone();
    let app = Router::new().route(
        "/api/workers/heartbeat",
        post(move |headers: HeaderMap| {
            let s = seen_clone.clone();
            async move {
                let vals: Vec<String> = headers
                    .get_all(header::AUTHORIZATION)
                    .iter()
                    .filter_map(|v| v.to_str().ok().map(ToOwned::to_owned))
                    .collect();
                *s.lock().unwrap() = vals;
                Json(json!({"status": "ok", "worker_id": 1}))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(
        dir.path(),
        docker_addr,
        &format!("http://user:pass@{addr}"),
        Some("own-key-123"),
        None,
    );
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    let vals = seen_auth.lock().unwrap().clone();
    assert_eq!(
        vals,
        vec!["Bearer own-key-123".to_owned()],
        "explicit Bearer header must not produce duplicate Authorization headers"
    );

    handle.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 22. External image match: bare repo (other tag/digest), untagged skip, proxied exclusion
// ---------------------------------------------------------------------------

#[tokio::test]
async fn external_image_match_handles_other_tag_digest_untagged_and_excludes_proxied() {
    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route("/info", get(|| async { Json(json!({"Runtimes": {}})) }))
        .route(
            "/containers/json",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                let is_managed = q
                    .get("filters")
                    .is_some_and(|f| f.contains("cashpilot.managed"));
                if is_managed {
                    Json(json!([
                        {
                            "Id": "proxied_hg_111111111111",
                            "Names": ["/cashpilot-honeygain-p1"],
                            "Image": "honeygain/honeygain:latest",
                            "ImageID": "sha256:img_hg_proxied",
                            "State": "running",
                            "HostConfig": {"NetworkMode": "container:cashpilot-tunnel-p1"},
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain",
                                "cashpilot.proxy": "1"
                            }
                        }
                    ]))
                } else if q.contains_key("filters") {
                    Json(json!([]))
                } else {
                    Json(json!([
                        {
                            "Id": "proxied_hg_111111111111",
                            "Names": ["/cashpilot-honeygain-p1"],
                            "Image": "honeygain/honeygain:latest",
                            "ImageID": "sha256:img_hg_proxied",
                            "State": "running",
                            "HostConfig": {"NetworkMode": "container:cashpilot-tunnel-p1"},
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain",
                                "cashpilot.proxy": "1"
                            }
                        },
                        {
                            "Id": "ext_tag_222222222222",
                            "Names": ["/my-old-pawns"],
                            "Image": "iproyal/pawns-cli:0.30.0",
                            "ImageID": "sha256:img_pawns_tag",
                            "State": "running"
                        },
                        {
                            "Id": "ext_dig_333333333333",
                            "Names": ["/my-digest-pawns"],
                            "Image": PAWNS_BY_DIGEST,
                            "ImageID": "sha256:img_pawns_dig",
                            "State": "running"
                        },
                        {
                            "Id": "ext_untagged_444444444444",
                            "Names": ["/untagged-hg"],
                            "Image": "honeygain/honeygain",
                            "ImageID": "sha256:img_untagged",
                            "State": "running"
                        }
                    ]))
                }
            }),
        )
        .route(
            "/containers/{id}/json",
            get(|Path(id): Path<String>| async move {
                match id.as_str() {
                    "proxied_hg_111111111111" => Json(json!({
                        "Id": "proxied_hg_111111111111",
                        "Name": "/cashpilot-honeygain-p1",
                        "Created": "2026-04-01T10:00:00Z",
                        "Image": "sha256:img_hg_proxied",
                        "State": {"Status": "running"},
                        "Config": {
                            "Image": "honeygain/honeygain:latest",
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain",
                                "cashpilot.proxy": "1"
                            }
                        },
                        "HostConfig": {"NetworkMode": "container:cashpilot-tunnel-p1"}
                    })),
                    "ext_tag_222222222222" => Json(json!({
                        "Id": "ext_tag_222222222222",
                        "Name": "/my-old-pawns",
                        "Created": "2026-04-01T10:00:00Z",
                        "Image": "sha256:img_pawns_tag",
                        "State": {"Status": "running"},
                        "Config": {"Image": "iproyal/pawns-cli:0.30.0", "Labels": {}},
                        "HostConfig": {"NetworkMode": "bridge"}
                    })),
                    "ext_dig_333333333333" => Json(json!({
                        "Id": "ext_dig_333333333333",
                        "Name": "/my-digest-pawns",
                        "Created": "2026-04-01T10:00:00Z",
                        "Image": "sha256:img_pawns_dig",
                        "State": {"Status": "running"},
                        "Config": {
                            "Image": PAWNS_BY_DIGEST,
                            "Labels": {}
                        },
                        "HostConfig": {"NetworkMode": "bridge"}
                    })),
                    _ => Json(json!({
                        "Id": "ext_untagged_444444444444",
                        "Name": "/untagged-hg",
                        "Created": "2026-04-01T10:00:00Z",
                        "Image": "sha256:img_untagged",
                        "State": {"Status": "running"},
                        "Config": {"Image": "honeygain/honeygain", "Labels": {}},
                        "HostConfig": {"NetworkMode": "bridge"}
                    })),
                }
            }),
        )
        .route(
            "/images/{id}/json",
            get(|Path(id): Path<String>| async move {
                match id.as_str() {
                    "sha256:img_hg_proxied" => {
                        Json(json!({"RepoTags": ["honeygain/honeygain:latest"]}))
                    }
                    "sha256:img_pawns_tag" => {
                        Json(json!({"RepoTags": ["iproyal/pawns-cli:0.30.0"]}))
                    }
                    "sha256:img_pawns_dig" => Json(json!({
                        "RepoTags": [],
                        "RepoDigests": [PAWNS_BY_DIGEST]
                    })),
                    _ => Json(json!({"RepoTags": [], "RepoDigests": []})),
                }
            }),
        )
        .route("/containers/{id}/stats", get(|| async { Json(json!({})) }));
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(docker_listener, docker_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", None, None);
    let (containers, listed) = cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(
        listed,
        "complete external scan must set containers_listed=true"
    );
    let names: Vec<&str> = containers
        .iter()
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .collect();
    assert!(
        names.contains(&"my-old-pawns"),
        "external container on another tag must be matched; got {names:?}"
    );
    assert!(
        names.contains(&"my-digest-pawns"),
        "external container on another digest must be matched; got {names:?}"
    );
    assert!(
        !names.contains(&"untagged-hg"),
        "external container whose image has no tag and no digest must not be matched; got {names:?}"
    );
    assert!(
        !names.contains(&"cashpilot-honeygain-p1"),
        "proxied copy must stay excluded from external image match; got {names:?}"
    );
    assert_eq!(containers.len(), 2);

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 23. Docker outage clock grows across failing inspects and survives guard pass
// ---------------------------------------------------------------------------

#[tokio::test]
async fn docker_outage_clock_grows_across_failing_inspects_and_clears_on_full_read() {
    let fail_inspect = Arc::new(AtomicBool::new(true));
    let fail_clone = fail_inspect.clone();
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = docker_listener.accept().await {
            let fail = fail_clone.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                if path.starts_with("/_ping") {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                        )
                        .await;
                } else if path.starts_with("/info") {
                    let body = r#"{"Runtimes":{}}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else if path.starts_with("/containers/json") {
                    let body = if path.contains("filters=") {
                        r#"[{"Id":"managed_outage_1","Names":["/cashpilot-honeygain"],"State":"running","Labels":{"cashpilot.managed":"true","cashpilot.service":"honeygain"}}]"#
                    } else {
                        r#"[]"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else if path.starts_with("/containers/managed_outage_1/json") {
                    if fail.load(Ordering::SeqCst) {
                        // Drop the connection mid-read without replying -> DockerError::Protocol / Connection
                        drop(stream);
                    } else {
                        let body = r#"{"Id":"managed_outage_1","Name":"/cashpilot-honeygain","Created":"2026-04-01T10:00:00Z","Image":"sha256:img1","State":{"Status":"running"},"Config":{"Image":"honeygain/honeygain:latest","Labels":{"cashpilot.managed":"true","cashpilot.service":"honeygain","cashpilot.deployed-by":"worker"}},"HostConfig":{"NetworkMode":"bridge"}}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    }
                } else if path.starts_with("/images/") {
                    let body = r#"{"RepoTags":["honeygain/honeygain:latest"]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else {
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                        .await;
                }
            });
        }
    });

    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_clone = captured.clone();
    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(move |Json(body): Json<Value>| {
            let c = cap_clone.clone();
            async move {
                c.lock().unwrap().push(body);
                Json(json!({"status": "ok", "worker_id": 1}))
            }
        }),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_addr = ui_listener.local_addr().unwrap();
    let ui_handle = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, ui_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(
        dir.path(),
        docker_addr,
        &format!("http://{ui_addr}"),
        Some("key-outage"),
        None,
    );

    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    // A guard pass must NOT clear the outage while the full status read still fails.
    state.observe_docker().await;
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );

    // Now let the full status read succeed.
    fail_inspect.store(false, Ordering::SeqCst);
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );

    let beats = captured.lock().unwrap().clone();
    assert_eq!(beats.len(), 4);
    assert_eq!(beats[0]["system_info"]["docker_available"], json!(false));
    assert_eq!(beats[1]["system_info"]["docker_available"], json!(false));
    assert_eq!(beats[2]["system_info"]["docker_available"], json!(false));
    let d0 = beats[0]["system_info"]["docker_unreachable_for"]
        .as_f64()
        .unwrap();
    let d1 = beats[1]["system_info"]["docker_unreachable_for"]
        .as_f64()
        .unwrap();
    let d2 = beats[2]["system_info"]["docker_unreachable_for"]
        .as_f64()
        .unwrap();
    assert!(
        d1 > d0 && d2 > d1,
        "docker_unreachable_for must grow across failing beats (got {d0}, {d1}, {d2})"
    );
    assert_eq!(beats[3]["system_info"]["docker_available"], json!(true));
    assert!(beats[3]["system_info"]["docker_unreachable_for"].is_null());

    ui_handle.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 24. Proxied marker files (empty, filled, unreadable) and running proxied copy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn proxied_marker_files_empty_filled_unreadable_and_running_proxied_copy() {
    let has_proxied_container = Arc::new(AtomicBool::new(false));
    let flag = has_proxied_container.clone();
    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route("/info", get(|| async { Json(json!({"Runtimes": {}})) }))
        .route(
            "/containers/json",
            get(move || {
                let flag = flag.clone();
                async move {
                    if flag.load(Ordering::SeqCst) {
                        Json(json!([
                            {
                                "Id": "proxied_copy_1",
                                "Names": ["/cashpilot-honeygain-p1"],
                                "State": "running",
                                "HostConfig": {"NetworkMode": "container:cashpilot-tunnel-p1"},
                                "Labels": {
                                    "cashpilot.managed": "true",
                                    "cashpilot.service": "honeygain",
                                    "cashpilot.proxy": "1"
                                }
                            }
                        ]))
                    } else {
                        Json(json!([]))
                    }
                }
            }),
        );
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(docker_listener, docker_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", None, None);

    // Empty / whitespace-only .proxied_held and .proxied_moves must stay proxied_listed=true.
    fs::write(dir.path().join(".proxied_held"), "").unwrap();
    fs::write(dir.path().join(".proxied_moves"), "  \n\t\n").unwrap();
    let p_empty = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    assert_eq!(p_empty["system_info"]["proxied"], json!([]));
    assert_eq!(p_empty["system_info"]["proxied_listed"], json!(true));

    // Filled .proxied_held with empty Docker list still lists cleanly in 3.x (proxied=[], proxied_listed=true).
    fs::write(dir.path().join(".proxied_held"), "cashpilot-honeygain-p1\n").unwrap();
    let p_filled = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    assert_eq!(p_filled["system_info"]["proxied"], json!([]));
    assert_eq!(p_filled["system_info"]["proxied_listed"], json!(true));

    // Unreadable .proxied_held (directory in its place): Docker list still succeeds (proxied=[], proxied_listed=true).
    fs::remove_file(dir.path().join(".proxied_held")).unwrap();
    fs::create_dir(dir.path().join(".proxied_held")).unwrap();
    let p_unreadable =
        heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    assert_eq!(p_unreadable["system_info"]["proxied"], json!([]));
    assert_eq!(p_unreadable["system_info"]["proxied_listed"], json!(true));

    // Running proxied container in Docker whose inspect returns 404 (not in mock) -> listed cleanly.
    fs::remove_dir(dir.path().join(".proxied_held")).unwrap();
    has_proxied_container.store(true, Ordering::SeqCst);
    let p_running =
        heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    assert!(p_running["system_info"]["proxied"].is_array());
    assert_eq!(p_running["system_info"]["proxied_listed"], json!(true));

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 25. Shimmed credentials-file container shape (entrypoint, env_keys, secrets_file)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn shimmed_container_shape_reports_logical_entrypoint_secret_keys_and_secrets_file() {
    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/containers/json",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                if q.get("filters").is_some_and(|f| f.contains("cashpilot.managed")) {
                    Json(json!([
                        {
                            "Id": "shimmed_111111111111",
                            "Names": ["/cashpilot-earnfm"],
                            "State": "running",
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "earnfm",
                                "cashpilot.deployed-by": "worker"
                            }
                        }
                    ]))
                } else {
                    Json(json!([]))
                }
            }),
        )
        .route(
            "/containers/shimmed_111111111111/json",
            get(|| async {
                Json(json!({
                    "Id": "shimmed_111111111111",
                    "Name": "/cashpilot-earnfm",
                    "Created": "2026-04-01T10:00:00Z",
                    "Image": "sha256:img_efm",
                    "State": {"Status": "running"},
                    "Config": {
                        "Image": "earnfm/earnfm-client:latest",
                        "Entrypoint": ["/run/cashpilot-secret/cashpilot-env"],
                        "Cmd": ["/usr/bin/earnfm", "--start"],
                        "Env": ["PLAIN_VAR=1"],
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "earnfm",
                            "cashpilot.deployed-by": "worker",
                            "cashpilot.secret-env": "EARNFM_TOKEN",
                            "cashpilot.secret-env-entrypoint": "1"
                        }
                    },
                    "HostConfig": {"NetworkMode": "bridge", "RestartPolicy": {"Name": "unless-stopped"}}
                }))
            }),
        )
        .route(
            "/images/{id}/json",
            get(|| async { Json(json!({"RepoTags": ["earnfm/earnfm-client:latest"]})) }),
        )
        .route("/containers/{id}/stats", get(|| async { Json(json!({})) }));
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(docker_listener, docker_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", None, None);
    let (containers, listed) = cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(listed);
    assert_eq!(containers.len(), 1);
    let shape = &containers[0]["shape"];
    assert_eq!(shape["secrets_file"], json!(true));
    assert_eq!(shape["entrypoint"], json!(["/usr/bin/earnfm"]));
    assert_eq!(shape["env_keys"], json!(["EARNFM_TOKEN", "PLAIN_VAR"]));

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 26. start_failed_starts: four containers that must stay stopped (one test each)
// ---------------------------------------------------------------------------

async fn run_single_failed_start_case(inspected_container: Value) -> Vec<String> {
    let start_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sc = start_calls.clone();
    let cid = inspected_container["Id"].as_str().unwrap().to_owned();
    let name = inspected_container["Name"].as_str().unwrap().to_owned();
    let labels = inspected_container["Config"]["Labels"].clone();
    let inspected_for_get = inspected_container.clone();
    let cid_for_list = cid.clone();

    let app = Router::new()
        .route(
            "/containers/json",
            get(move || {
                let cid_for_list = cid_for_list.clone();
                let name = name.clone();
                let labels = labels.clone();
                async move {
                    Json(json!([
                        {
                            "Id": cid_for_list,
                            "Names": [name],
                            "State": "exited",
                            "Labels": labels
                        }
                    ]))
                }
            }),
        )
        .route(
            "/containers/{id}/json",
            get(move || {
                let insp = inspected_for_get.clone();
                async move { Json(insp) }
            }),
        )
        .route(
            "/containers/{id}/start",
            post(move |Path(id): Path<String>| {
                let sc = sc.clone();
                async move {
                    sc.lock().unwrap().push(id);
                    StatusCode::NO_CONTENT
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), addr, "", None, None);
    let started = loops::start_failed_starts(&state).await;
    handle.abort();
    assert!(
        started.is_empty(),
        "ineligible container must not be reported as started: {started:?}"
    );
    start_calls.lock().unwrap().clone()
}

#[tokio::test]
async fn start_failed_starts_leaves_container_with_no_docker_error_stopped() {
    let calls = run_single_failed_start_case(json!({
        "Id": "user_stopped_1",
        "Name": "/cashpilot-honeygain",
        "State": {"Status": "exited", "Error": ""},
        "Config": {"Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}},
        "HostConfig": {"RestartPolicy": {"Name": "unless-stopped"}, "NetworkMode": "bridge"}
    }))
    .await;
    assert!(
        calls.is_empty(),
        "container with empty State.Error must stay stopped"
    );
}

#[tokio::test]
async fn start_failed_starts_leaves_container_with_restart_policy_no_stopped() {
    let calls = run_single_failed_start_case(json!({
        "Id": "policy_no_1",
        "Name": "/cashpilot-honeygain",
        "State": {"Status": "exited", "Error": "OCI runtime create failed"},
        "Config": {"Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}},
        "HostConfig": {"RestartPolicy": {"Name": "no"}, "NetworkMode": "bridge"}
    }))
    .await;
    assert!(
        calls.is_empty(),
        "container with restart policy 'no' must stay stopped"
    );
}

#[tokio::test]
async fn start_failed_starts_leaves_proxied_copy_stopped() {
    // Include a user-stopped direct copy beside the exited proxied copy: if the proxied
    // guard is missing, lifecycle::start resolves the slug to the direct copy and starts it.
    let start_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sc = start_calls.clone();
    let app = Router::new()
        .route(
            "/containers/json",
            get(|| async {
                Json(json!([
                    {
                        "Id": "proxied_exited_1",
                        "Names": ["/cashpilot-honeygain-p1"],
                        "State": "exited",
                        "HostConfig": {"NetworkMode": "container:cashpilot-tunnel-p1"},
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "honeygain",
                            "cashpilot.proxy": "1"
                        }
                    },
                    {
                        "Id": "direct_user_stopped_1",
                        "Names": ["/cashpilot-honeygain"],
                        "State": "exited",
                        "HostConfig": {"NetworkMode": "bridge"},
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "honeygain",
                            "cashpilot.instance": "1"
                        }
                    }
                ]))
            }),
        )
        .route(
            "/containers/{id}/json",
            get(|Path(id): Path<String>| async move {
                match id.as_str() {
                    "proxied_exited_1" => Json(json!({
                        "Id": "proxied_exited_1",
                        "Name": "/cashpilot-honeygain-p1",
                        "State": {"Status": "exited", "Error": "OCI runtime create failed"},
                        "Config": {
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain",
                                "cashpilot.proxy": "1"
                            }
                        },
                        "HostConfig": {
                            "RestartPolicy": {"Name": "unless-stopped"},
                            "NetworkMode": "container:cashpilot-tunnel-p1"
                        }
                    })),
                    _ => Json(json!({
                        "Id": "direct_user_stopped_1",
                        "Name": "/cashpilot-honeygain",
                        "State": {"Status": "exited", "Error": ""},
                        "Config": {
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain",
                                "cashpilot.instance": "1"
                            }
                        },
                        "HostConfig": {
                            "RestartPolicy": {"Name": "unless-stopped"},
                            "NetworkMode": "bridge"
                        }
                    })),
                }
            }),
        )
        .route(
            "/containers/{id}/start",
            post(move |Path(id): Path<String>| {
                let sc = sc.clone();
                async move {
                    sc.lock().unwrap().push(id);
                    StatusCode::NO_CONTENT
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), addr, "", None, None);
    let started = loops::start_failed_starts(&state).await;
    handle.abort();

    assert!(
        started.is_empty(),
        "must report no started containers: {started:?}"
    );
    let calls = start_calls.lock().unwrap().clone();
    assert!(
        calls.is_empty(),
        "proxied copy must not trigger a Docker start call (including on a stopped direct copy): {calls:?}"
    );
}

#[tokio::test]
async fn start_failed_starts_leaves_container_no_longer_exited_at_inspect_stopped() {
    let calls = run_single_failed_start_case(json!({
        "Id": "already_running_1",
        "Name": "/cashpilot-honeygain",
        "State": {"Status": "running", "Error": "stale error"},
        "Config": {"Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}},
        "HostConfig": {"RestartPolicy": {"Name": "unless-stopped"}, "NetworkMode": "bridge"}
    }))
    .await;
    assert!(
        calls.is_empty(),
        "container no longer exited at inspect must not be started"
    );
}

// ---------------------------------------------------------------------------
// 27. Unreadable external image (404 -> listed=false; dropped -> outage)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unreadable_external_image_marks_list_incomplete_and_drop_opens_outage() {
    let drop_image = Arc::new(AtomicBool::new(false));
    let drop_clone = drop_image.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let drop_flag = drop_clone.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                if path.starts_with("/containers/json") {
                    let body = if path.contains("filters=") {
                        r#"[]"#
                    } else {
                        r#"[{"Id":"ext_alias_1","Names":["/local-alias"],"Image":"my-local-alias:1","ImageID":"sha256:gone_img","State":"running"}]"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else if path.starts_with("/containers/ext_alias_1/json") {
                    let body = r#"{"Id":"ext_alias_1","Name":"/local-alias","Created":"2026-04-01T10:00:00Z","Image":"sha256:gone_img","State":{"Status":"running"},"Config":{"Image":"my-local-alias:1","Labels":{}},"HostConfig":{"NetworkMode":"bridge"}}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else if path.starts_with("/images/") {
                    if drop_flag.load(Ordering::SeqCst) {
                        drop(stream);
                    } else {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                }
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), addr, "", None, None);

    // 404 on image inspect for an external container that matches nothing -> listed=false, not an outage.
    let (_containers, listed) =
        cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(
        !listed,
        "unreadable external image must set containers_listed=false"
    );
    assert!(
        state
            .health
            .lock()
            .unwrap()
            .docker_unreachable_since
            .is_none(),
        "404 image error is partial listing, not a Docker outage"
    );

    // Connection drop on image inspect -> Docker outage.
    drop_image.store(true, Ordering::SeqCst);
    let (_containers2, listed2) =
        cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(!listed2);
    assert!(
        state
            .health
            .lock()
            .unwrap()
            .docker_unreachable_since
            .is_some(),
        "dropped image inspect must open a Docker outage"
    );

    handle.abort();
}

// ---------------------------------------------------------------------------
// 28. Failed managed inspect, fatal signal, and critical-volume state_id
// ---------------------------------------------------------------------------

#[tokio::test]
async fn failed_managed_inspect_marks_incomplete_and_fatal_and_state_id_are_reported() {
    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/containers/json",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                if q.get("filters").is_some_and(|f| f.contains("cashpilot.managed")) {
                    Json(json!([
                        {
                            "Id": "broken_insp_1",
                            "Names": ["/cashpilot-broken"],
                            "State": "running",
                            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}
                        },
                        {
                            "Id": "fatal_iproyal_2",
                            "Names": ["/cashpilot-iproyal"],
                            "State": "exited",
                            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "iproyal"}
                        },
                        {
                            "Id": "stateid_storj_3",
                            "Names": ["/cashpilot-storj"],
                            "State": "running",
                            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "storj"}
                        }
                    ]))
                } else {
                    Json(json!([]))
                }
            }),
        )
        .route(
            "/containers/{id}/json",
            get(|Path(id): Path<String>| async move {
                match id.as_str() {
                    "broken_insp_1" => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                    "fatal_iproyal_2" => Json(json!({
                        "Id": "fatal_iproyal_2",
                        "Name": "/cashpilot-iproyal",
                        "Created": "2026-04-01T10:00:00Z",
                        "Image": "sha256:img_ipr",
                        "State": {
                            "Status": "exited",
                            "ExitCode": 1,
                            "StartedAt": "2026-04-01T10:00:01Z",
                            "FinishedAt": "2026-04-01T10:00:05Z"
                        },
                        "Config": {
                            "Image": "iproyal/pawns-cli:latest",
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "iproyal",
                                "cashpilot.deployed-by": "worker"
                            }
                        },
                        "HostConfig": {"NetworkMode": "bridge", "RestartPolicy": {"Name": "unless-stopped"}}
                    }))
                    .into_response(),
                    _ => Json(json!({
                        "Id": "stateid_storj_3",
                        "Name": "/cashpilot-storj",
                        "Created": "2026-04-01T10:00:00Z",
                        "Image": "sha256:img_storj",
                        "State": {"Status": "running"},
                        "Config": {
                            "Image": "storjlabs/storagenode:latest",
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "storj",
                                "cashpilot.deployed-by": "worker"
                            }
                        },
                        "HostConfig": {"NetworkMode": "bridge", "RestartPolicy": {"Name": "unless-stopped"}},
                        "Mounts": [
                            {"Type": "volume", "Name": "storj_identity", "Destination": "/app/identity"},
                            {"Type": "volume", "Name": "storj_config", "Destination": "/app/config"}
                        ]
                    }))
                    .into_response(),
                }
            }),
        )
        .route(
            "/containers/fatal_iproyal_2/logs",
            get(|| async { "2026-04-01T10:00:04Z error: user is disabled\n" }),
        )
        .route(
            "/volumes/{name}",
            get(|Path(name): Path<String>| async move {
                let labels = if name == "storj_identity" {
                    json!({"cashpilot.state-created": "2026-05-06T07:08:09Z"})
                } else {
                    json!({})
                };
                Json(json!({"Name": name, "CreatedAt": "2026-04-01T09:00:00Z", "Labels": labels}))
            }),
        )
        .route(
            "/images/{id}/json",
            get(|| async { Json(json!({"RepoTags": ["storjlabs/storagenode:latest"]})) }),
        )
        .route("/containers/{id}/stats", get(|| async { Json(json!({})) }));
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(docker_listener, docker_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", None, None);
    let (containers, listed) = cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(
        !listed,
        "HTTP 500 on managed container inspect must set containers_listed=false"
    );
    let ipr = containers
        .iter()
        .find(|c| c["slug"] == "iproyal")
        .expect("iproyal row present");
    assert_eq!(
        ipr["fatal"],
        json!("account_disabled"),
        "fatal signal must be reported when logs match account_disabled pattern"
    );
    assert!(ipr["fatal_at"].as_str().is_some_and(|s| !s.is_empty()));

    let storj = containers
        .iter()
        .find(|c| c["slug"] == "storj")
        .expect("storj row present");
    // The worker's own label beats Docker's date, as in the id a backup carries.
    let places = "/app/config|volume|storj_config|2026-04-01T09:00:00Z\n\
                  /app/identity|volume|storj_identity|2026-05-06T07:08:09Z";
    assert_eq!(
        storj["state_id"],
        hex::encode(Sha256::digest(places.as_bytes()))[..16],
        "{storj}"
    );

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 29. CASHPILOT_DRIFT_WARNINGS=off, paused container stats, malformed runtime overrides
// ---------------------------------------------------------------------------

#[tokio::test]
async fn drift_warnings_off_paused_stats_and_malformed_runtime_overrides() {
    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route("/info", get(|| async { Json(json!({"Runtimes": {}})) }))
        .route(
            "/containers/json",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                if q.get("filters").is_some_and(|f| f.contains("cashpilot.managed")) {
                    Json(json!([
                        {
                            "Id": "paused_hg_1",
                            "Names": ["/cashpilot-honeygain"],
                            "State": "paused",
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain",
                                "cashpilot.deployed-by": "worker"
                            }
                        }
                    ]))
                } else {
                    Json(json!([]))
                }
            }),
        )
        .route(
            "/containers/paused_hg_1/json",
            get(|| async {
                Json(json!({
                    "Id": "paused_hg_1",
                    "Name": "/cashpilot-honeygain",
                    "Created": "2026-04-01T10:00:00Z",
                    "Image": "sha256:img_hg",
                    "State": {"Status": "paused"},
                    "Config": {
                        "Image": "honeygain/honeygain:latest",
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "honeygain",
                            "cashpilot.deployed-by": "worker"
                        }
                    },
                    "HostConfig": {"NetworkMode": "bridge", "RestartPolicy": {"Name": "unless-stopped"}}
                }))
            }),
        )
        .route(
            "/containers/paused_hg_1/stats",
            get(|| async {
                Json(json!({
                    "cpu_stats": {"cpu_usage": {"total_usage": 200}, "system_cpu_usage": 1000, "online_cpus": 1},
                    "precpu_stats": {"cpu_usage": {"total_usage": 100}, "system_cpu_usage": 0},
                    "memory_stats": {"usage": 10485760}
                }))
            }),
        )
        .route(
            "/images/{id}/json",
            get(|| async { Json(json!({"RepoTags": ["honeygain/honeygain:latest"]})) }),
        );
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(docker_listener, docker_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&fleet_dir).unwrap();
    let docker_host = format!("tcp://{docker_addr}");
    let env = cashpilot_config::Env::from_pairs([
        ("CASHPILOT_DATA_DIR", data_dir.to_str().unwrap()),
        ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
        ("CASHPILOT_WORKER_NAME", "drift-box"),
        ("CASHPILOT_API_KEY", TEST_FLEET_KEY),
        ("DOCKER_HOST", docker_host.as_str()),
        ("CASHPILOT_DRIFT_WARNINGS", "off"),
        (
            "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES",
            "bad_without_equals",
        ),
    ]);
    let (_, settings) = cashpilot_config::check::worker(&env, "drift-box");
    let settings = settings.expect("worker settings must validate");
    let bound = cashpilot_worker::bind(
        &env,
        settings,
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        0,
    )
    .await
    .unwrap();
    let state = bound.state();
    let (containers, listed) = cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(listed);
    assert_eq!(containers.len(), 1);
    assert!(
        containers[0].get("shape").is_none(),
        "CASHPILOT_DRIFT_WARNINGS=off must omit shape"
    );
    assert_eq!(
        containers[0]["cpu_percent"],
        json!(10.0),
        "paused container must still report real stats"
    );
    assert_eq!(containers[0]["memory_mb"], json!(10.0));

    let layers = state.layers.report(&state).await;
    assert_eq!(layers["pins"]["overrides"], json!({}));
    assert!(
        layers["pins"]["error"]
            .as_str()
            .is_some_and(|s| s.contains("bad_without_equals")),
        "malformed runtime overrides must populate layers.pins.error: {layers}"
    );

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 30. List routes preserve open status outage (11 min -> /api/health 503) and list externals
// ---------------------------------------------------------------------------

// A Windows `Instant` counts from boot, so a fresh CI machine cannot go back ten minutes.
#[cfg(not(windows))]
#[tokio::test]
async fn list_routes_preserve_open_status_outage_and_include_external_containers() {
    let fail_inspect = Arc::new(AtomicBool::new(true));
    let fail_clone = fail_inspect.clone();
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = docker_listener.accept().await {
            let fail = fail_clone.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                if path.starts_with("/_ping") {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                        )
                        .await;
                } else if path.starts_with("/containers/json") {
                    let body = if path.contains("filters=") {
                        r#"[{"Id":"managed_r1","Names":["/cashpilot-honeygain"],"Image":"honeygain/honeygain:latest","ImageID":"sha256:img_hg","State":"running","Labels":{"cashpilot.managed":"true","cashpilot.service":"honeygain","cashpilot.deployed-by":"worker"}}]"#
                    } else {
                        r#"[{"Id":"managed_r1","Names":["/cashpilot-honeygain"],"Image":"honeygain/honeygain:latest","ImageID":"sha256:img_hg","State":"running","Labels":{"cashpilot.managed":"true","cashpilot.service":"honeygain","cashpilot.deployed-by":"worker"}},{"Id":"ext_r1","Names":["/my-old-pawns"],"Image":"iproyal/pawns-cli:0.30.0","ImageID":"sha256:img_pawns","State":"running"}]"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else if path.starts_with("/containers/managed_r1/json") {
                    if fail.load(Ordering::SeqCst) {
                        drop(stream);
                    } else {
                        let body = r#"{"Id":"managed_r1","Name":"/cashpilot-honeygain","Created":"2026-04-01T10:00:00Z","Image":"sha256:img_hg","State":{"Status":"running"},"Config":{"Image":"honeygain/honeygain:latest","Labels":{"cashpilot.managed":"true","cashpilot.service":"honeygain","cashpilot.deployed-by":"worker"}},"HostConfig":{"NetworkMode":"bridge"}}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    }
                } else if path.starts_with("/containers/ext_r1/json") {
                    let body = r#"{"Id":"ext_r1","Name":"/my-old-pawns","Created":"2026-04-01T10:00:00Z","Image":"sha256:img_pawns","State":{"Status":"running"},"Config":{"Image":"iproyal/pawns-cli:0.30.0","Labels":{}},"HostConfig":{"NetworkMode":"bridge"}}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else if path.starts_with("/images/sha256:img_pawns/json") {
                    let body = r#"{"RepoTags":["iproyal/pawns-cli:0.30.0"]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else if path.starts_with("/images/") {
                    let body = r#"{"RepoTags":["honeygain/honeygain:latest"]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else {
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                        .await;
                }
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", Some("worker-key-r1"), None);
    let router = build_worker_router_with_state(state.clone());

    // Open a Status-scoped outage via full heartbeat status collection.
    let (_rows, listed) = cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(!listed);
    // Backdate outage to 11 minutes so /api/health must return 503.
    {
        let mut h = state.health.lock().unwrap();
        h.docker_unreachable_since = Some(std::time::Instant::now() - Duration::from_secs(11 * 60));
    }

    let get_route = |uri: &str| {
        let app = router.clone();
        let uri = uri.to_owned();
        async move {
            let req = Request::builder()
                .uri(&uri)
                .header(header::AUTHORIZATION, "Bearer worker-key-r1")
                .body(Body::empty())
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    };

    assert_eq!(
        get_route("/api/health").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );

    // Calling /, /api/status, /api/containers, AND list_managed_containers while the inspect
    // still fails must NOT clear the Status-scoped outage or flip /api/health to 200.
    assert_eq!(get_route("/").await.0, StatusCode::OK);
    assert_eq!(get_route("/api/status").await.0, StatusCode::OK);
    assert_eq!(get_route("/api/containers").await.0, StatusCode::OK);
    let _ = cashpilot_worker::read_routes::list_managed_containers(&state).await;

    assert!(
        state
            .health
            .lock()
            .unwrap()
            .docker_unreachable_since
            .is_some_and(|t| t.elapsed() >= Duration::from_secs(10 * 60)),
        "list routes and managed-only listing must not reset an open 11-minute Status outage"
    );
    assert_eq!(
        get_route("/api/health").await.0,
        StatusCode::SERVICE_UNAVAILABLE,
        "/api/health must stay 503 while Docker status read is still broken"
    );

    // Once inspect succeeds, /api/containers, /api/status, and / end the outage and include
    // both managed AND external containers.
    fail_inspect.store(false, Ordering::SeqCst);
    let (st_list, body_list) = get_route("/api/containers").await;
    assert_eq!(st_list, StatusCode::OK);
    let list_json: Value = serde_json::from_str(&body_list).unwrap();
    let slugs: Vec<&str> = list_json
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["slug"].as_str())
        .collect();
    assert!(
        slugs.contains(&"honeygain") && slugs.contains(&"iproyal"),
        "/api/containers must include external containers; got {slugs:?}"
    );

    let (st_status, body_status) = get_route("/api/status").await;
    assert_eq!(st_status, StatusCode::OK);
    let status_json: Value = serde_json::from_str(&body_status).unwrap();
    assert_eq!(status_json["container_count"], json!(2));
    assert_eq!(status_json["running_count"], json!(2));

    let (st_page, html_page) = get_route("/").await;
    assert_eq!(st_page, StatusCode::OK);
    assert!(
        html_page.contains("iproyal"),
        "worker status page must include external container"
    );
    assert_eq!(get_route("/api/health").await.0, StatusCode::OK);

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 31. Proxied marker ignores .proxied_moves.tmp and .move-* files
// ---------------------------------------------------------------------------

#[tokio::test]
async fn proxied_marker_ignores_tmp_and_unrelated_move_files() {
    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", None, None);

    fs::write(dir.path().join(".proxied_moves.tmp"), "leftover\n").unwrap();
    fs::write(dir.path().join(".move-123"), "unrelated\n").unwrap();
    let p_tmp = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    assert_eq!(p_tmp["system_info"]["proxied"], json!([]));
    assert_eq!(
        p_tmp["system_info"]["proxied_listed"],
        json!(true),
        "leftover .proxied_moves.tmp or .move-* must not mark proxied inventory partial"
    );

    fs::write(dir.path().join(".proxied_moves"), "honeygain\n").unwrap();
    let p_real = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    assert_eq!(p_real["system_info"]["proxied"], json!([]));
    assert_eq!(p_real["system_info"]["proxied_listed"], json!(true));

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 32. Managed container with missing or untagged image
// ---------------------------------------------------------------------------

#[tokio::test]
async fn managed_container_with_missing_or_untagged_image_keeps_row_and_sha256_short_id() {
    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/containers/json",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                if q.get("filters").is_some_and(|f| f.contains("cashpilot.managed")) {
                    Json(json!([
                        {
                            "Id": "gone_img_managed_1",
                            "Names": ["/cashpilot-honeygain"],
                            "State": "running",
                            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}
                        },
                        {
                            "Id": "untagged_managed_2",
                            "Names": ["/cashpilot-pawns"],
                            "State": "running",
                            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "pawns"}
                        }
                    ]))
                } else {
                    Json(json!([]))
                }
            }),
        )
        .route(
            "/containers/{id}/json",
            get(|Path(id): Path<String>| async move {
                match id.as_str() {
                    "gone_img_managed_1" => Json(json!({
                        "Id": "gone_img_managed_1",
                        "Name": "/cashpilot-honeygain",
                        "Created": "2026-04-01T10:00:00Z",
                        "Image": "sha256:aaaa111122223333",
                        "State": {"Status": "running"},
                        "Config": {
                            "Image": "honeygain/honeygain:latest",
                            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}
                        },
                        "HostConfig": {"NetworkMode": "bridge"}
                    })),
                    _ => Json(json!({
                        "Id": "untagged_managed_2",
                        "Name": "/cashpilot-pawns",
                        "Created": "2026-04-01T10:00:00Z",
                        "Image": "sha256:693200000000deadbeef",
                        "State": {"Status": "running"},
                        "Config": {
                            "Image": "",
                            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "pawns"}
                        },
                        "HostConfig": {"NetworkMode": "bridge"}
                    })),
                }
            }),
        )
        .route(
            "/images/{id}/json",
            get(|Path(id): Path<String>| async move {
                if id == "sha256:aaaa111122223333" {
                    StatusCode::NOT_FOUND.into_response()
                } else {
                    Json(json!({"RepoTags": [], "RepoDigests": []})).into_response()
                }
            }),
        )
        .route("/containers/{id}/stats", get(|| async { Json(json!({})) }));
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(docker_listener, docker_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", None, None);
    let (containers, listed) = cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(
        listed,
        "managed container with missing image keeps its row and containers_listed=true"
    );
    assert_eq!(containers.len(), 2);
    let hg = containers
        .iter()
        .find(|c| c["slug"] == "honeygain")
        .unwrap();
    assert_eq!(hg["image"], json!("honeygain/honeygain:latest"));
    let pawns = containers.iter().find(|c| c["slug"] == "pawns").unwrap();
    assert_eq!(
        pawns["image"],
        json!("sha256:693200000000"),
        "managed container with untagged image must preserve sha256: prefix"
    );

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 33. External inspect HTTP 500 marks list partial
// ---------------------------------------------------------------------------

#[tokio::test]
async fn external_inspect_http_500_marks_list_partial() {
    let docker_app = Router::new()
        .route(
            "/containers/json",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                if q.contains_key("filters") {
                    Json(json!([]))
                } else {
                    Json(json!([
                        {
                            "Id": "ext_500_1",
                            "Names": ["/broken-external"],
                            "Image": "honeygain/honeygain:latest",
                            "ImageID": "sha256:img_hg",
                            "State": "running"
                        }
                    ]))
                }
            }),
        )
        .route(
            "/images/{id}/json",
            get(|| async { Json(json!({"RepoTags": ["honeygain/honeygain:latest"]})) }),
        )
        .route(
            "/containers/ext_500_1/json",
            get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        );
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(docker_listener, docker_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", None, None);
    let (_containers, listed) =
        cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(
        !listed,
        "HTTP 500 on external container inspect must set containers_listed=false"
    );

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 34. hold_direct_earners includes paused containers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn hold_direct_earners_includes_paused_containers() {
    let seen_filters: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let stopped: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sf = seen_filters.clone();
    let st = stopped.clone();
    let app = Router::new()
        .route(
            "/containers/json",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let sf = sf.clone();
                async move {
                    let f = q.get("filters").cloned().unwrap_or_default();
                    sf.lock().unwrap().push(f.clone());
                    if f.contains("paused") {
                        Json(json!([
                            {
                                "Id": "paused_direct_1",
                                "Names": ["/cashpilot-honeygain"],
                                "State": "paused",
                                "HostConfig": {"NetworkMode": "bridge"},
                                "Labels": {
                                    "cashpilot.managed": "true",
                                    "cashpilot.service": "honeygain"
                                }
                            }
                        ]))
                    } else {
                        Json(json!([]))
                    }
                }
            }),
        )
        .route(
            "/containers/{id}/stop",
            post(move |Path(id): Path<String>| {
                let st = st.clone();
                async move {
                    st.lock().unwrap().push(id);
                    StatusCode::NO_CONTENT
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let mut state = Arc::try_unwrap(make_worker_state(dir.path(), addr, "", None, None))
        .ok()
        .unwrap();
    state.proxied_only = true;
    let held = loops::hold_direct_earners(&state).await;
    handle.abort();

    assert!(
        seen_filters
            .lock()
            .unwrap()
            .iter()
            .any(|f| f.contains("paused")),
        "hold_direct_earners must include paused in its Docker status filter"
    );
    assert_eq!(held, vec!["cashpilot-honeygain".to_owned()]);
    assert_eq!(*stopped.lock().unwrap(), vec!["paused_direct_1".to_owned()]);
}

// ---------------------------------------------------------------------------
// 35. Shared repository first-service-wins in build_image_slug_map
// ---------------------------------------------------------------------------

#[tokio::test]
async fn shared_repository_first_service_wins_in_image_slug_map() {
    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", None, None);

    let map = cashpilot_worker::status::build_image_slug_map(&state);
    // Find any repository shared by 2+ catalog services (e.g. cashpilot-xmrig, cashpilot-srbminer-multi).
    let mut by_repo: HashMap<String, Vec<String>> = HashMap::new();
    for svc in state.catalog.services() {
        let Some(img) = svc
            .data()
            .get("docker")
            .and_then(|d| d.get("image"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let without_digest = img.split('@').next().unwrap_or(img);
        let repo = match without_digest.rfind(':') {
            Some(colon) if Some(colon) > without_digest.rfind('/') => &without_digest[..colon],
            _ => without_digest,
        };
        by_repo
            .entry(repo.to_owned())
            .or_default()
            .push(svc.slug().to_owned());
    }
    let shared: Vec<(&String, &Vec<String>)> = by_repo
        .iter()
        .filter(|(_, slugs)| slugs.len() >= 2)
        .collect();
    assert!(
        !shared.is_empty(),
        "catalog must contain shared repositories"
    );
    for (repo, slugs) in shared {
        assert_eq!(
            map.get(repo).map(String::as_str),
            Some(slugs[0].as_str()),
            "shared repository {repo} must map to first service {} (not last {})",
            slugs[0],
            slugs.last().unwrap()
        );
    }

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 36. secret_env requires label and reads deploy-side Plan container format
// ---------------------------------------------------------------------------

#[test]
fn secret_env_requires_label_and_reads_deploy_side_format() {
    use cashpilot_worker::secret_env::{
        LABEL_ENTRYPOINT_LEN, LABEL_KEYS, SECRET_DIR, SHIM_PATH, VOLUME_PREFIX, is_shimmed,
        logical_view,
    };

    // Without LABEL_KEYS, even the shim entrypoint is NOT shimmed.
    let without_label = json!({
        "Config": {
            "Entrypoint": [SHIM_PATH],
            "Cmd": ["/bin/earner", "--run"],
            "Labels": {
                LABEL_ENTRYPOINT_LEN: "1"
            }
        }
    });
    assert!(
        !is_shimmed(&without_label),
        "is_shimmed must require cashpilot.secret-env label"
    );

    // Exact container config written by the deploy code's secret_env::Plan:
    // Entrypoint = [SHIM_PATH], Cmd = [earner_ep..., args...], Labels = {LABEL_KEYS, LABEL_ENTRYPOINT_LEN},
    // Mount = {Destination: SECRET_DIR, Name: VOLUME_PREFIX + 16 hex chars}.
    let deploy_created = json!({
        "Config": {
            "Entrypoint": [SHIM_PATH],
            "Cmd": ["/bin/earner", "serve", "-email", "a@example.com", "-pass", "${PASS}", "-tok", "${TOKEN}"],
            "Env": ["EMAIL=a@example.com"],
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.deployed-by": "worker",
                LABEL_KEYS: "PASS,TOKEN",
                LABEL_ENTRYPOINT_LEN: "2"
            }
        },
        "Mounts": [
            {
                "Type": "volume",
                "Destination": SECRET_DIR,
                "Name": format!("{VOLUME_PREFIX}0123456789abcdef")
            }
        ]
    });
    assert!(is_shimmed(&deploy_created));
    let (ep, keys) = logical_view(&deploy_created);
    assert_eq!(ep, Some(vec!["/bin/earner".to_owned(), "serve".to_owned()]));
    assert_eq!(keys, vec!["PASS".to_owned(), "TOKEN".to_owned()]);
}

// ---------------------------------------------------------------------------
// 37. CASHPILOT_DRIFT_WARNINGS=0/false/no and empty-side runtime overrides
// ---------------------------------------------------------------------------

#[tokio::test]
async fn drift_warnings_all_off_values_and_empty_side_runtime_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&fleet_dir).unwrap();

    for val in ["0", "false", "no", "off", "FALSE"] {
        let env = cashpilot_config::Env::from_pairs([
            ("CASHPILOT_DATA_DIR", data_dir.to_str().unwrap()),
            ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
            ("CASHPILOT_WORKER_NAME", "drift-all"),
            ("CASHPILOT_API_KEY", TEST_FLEET_KEY),
            ("CASHPILOT_DRIFT_WARNINGS", val),
        ]);
        let (_, settings) = cashpilot_config::check::worker(&env, "drift-all");
        let bound = cashpilot_worker::bind(
            &env,
            settings.unwrap(),
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            0,
        )
        .await
        .unwrap();
        assert!(
            !bound.state().drift_warnings_enabled,
            "CASHPILOT_DRIFT_WARNINGS={val} must disable drift warnings"
        );
    }

    for bad in ["a=", "=runc"] {
        let env = cashpilot_config::Env::from_pairs([
            ("CASHPILOT_DATA_DIR", data_dir.to_str().unwrap()),
            ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
            ("CASHPILOT_WORKER_NAME", "ov-bad"),
            ("CASHPILOT_API_KEY", TEST_FLEET_KEY),
            ("CASHPILOT_CONTAINER_RUNTIME_OVERRIDES", bad),
        ]);
        let (_, settings) = cashpilot_config::check::worker(&env, "ov-bad");
        let bound = cashpilot_worker::bind(
            &env,
            settings.unwrap(),
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            0,
        )
        .await
        .unwrap();
        let err = bound
            .state()
            .container_runtime_overrides_error
            .clone()
            .expect("empty side override must record an error");
        let expected = cashpilot_worker::i18n::t(
            "err.orchestrator.cashpilot_container_runtime_overrides_has",
            json!({"entry": format!("'{bad}'")}),
        );
        assert_eq!(err, expected, "override error must use 3.x translated key");
        assert!(bound.state().container_runtime_overrides.is_empty());
    }
}

// ---------------------------------------------------------------------------
// 38. Refused failed-start logs the response reason, not just HTTP status
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_failed_starts_logs_refusal_reason_from_response() {
    let app = Router::new()
        .route(
            "/containers/json",
            get(|| async {
                Json(json!([
                    {
                        "Id": "fenced_myst_log_1",
                        "Names": ["/cashpilot-mysterium"],
                        "State": "exited",
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "mysterium"
                        }
                    }
                ]))
            }),
        )
        .route(
            "/containers/fenced_myst_log_1/json",
            get(|| async {
                Json(json!({
                    "Id": "fenced_myst_log_1",
                    "Name": "/cashpilot-mysterium",
                    "State": {"Status": "exited", "Error": "OCI runtime create failed"},
                    "Config": {
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "mysterium"
                        }
                    },
                    "HostConfig": {
                        "RestartPolicy": {"Name": "unless-stopped"},
                        "NetworkMode": "bridge"
                    }
                }))
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), addr, "", None, None);
    let mut logs = Vec::new();
    let started = loops::start_failed_starts_with_log(&state, |line| {
        logs.push(line.to_owned());
    })
    .await;
    handle.abort();

    assert!(started.is_empty());
    assert!(
        logs.iter()
            .any(|l| l.contains("cashpilot-mysterium") && l.contains("LAN fence")),
        "refused failed-start log must include the refusal reason from the response; got {logs:?}"
    );
}

// ---------------------------------------------------------------------------
// 39. observe_docker recheck uses light read and never populates status_cache
// ---------------------------------------------------------------------------

#[tokio::test]
async fn observe_docker_recheck_uses_light_read_and_does_not_fill_status_cache() {
    let fail_list = Arc::new(AtomicBool::new(true));
    let is_exited = Arc::new(AtomicBool::new(false));
    let fl = fail_list.clone();
    let ex = is_exited.clone();
    let ex_insp = is_exited.clone();

    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/containers/json",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let fl = fl.clone();
                let ex = ex.clone();
                async move {
                    if fl.load(Ordering::SeqCst) {
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    let st = if ex.load(Ordering::SeqCst) {
                        "exited"
                    } else {
                        "running"
                    };
                    if q.get("filters")
                        .is_some_and(|f| f.contains("cashpilot.managed"))
                    {
                        Json(json!([
                            {
                                "Id": "recheck_hg_1",
                                "Names": ["/cashpilot-honeygain"],
                                "Image": "honeygain/honeygain:latest",
                                "ImageID": "sha256:img_hg",
                                "State": st,
                                "Labels": {
                                    "cashpilot.managed": "true",
                                    "cashpilot.service": "honeygain",
                                    "cashpilot.deployed-by": "worker"
                                }
                            }
                        ]))
                        .into_response()
                    } else {
                        Json(json!([])).into_response()
                    }
                }
            }),
        )
        .route(
            "/containers/recheck_hg_1/json",
            get(move || {
                let ex_insp = ex_insp.clone();
                async move {
                    let st = if ex_insp.load(Ordering::SeqCst) {
                        "exited"
                    } else {
                        "running"
                    };
                    Json(json!({
                        "Id": "recheck_hg_1",
                        "Name": "/cashpilot-honeygain",
                        "Created": "2026-04-01T10:00:00Z",
                        "Image": "sha256:img_hg",
                        "State": {"Status": st},
                        "Config": {
                            "Image": "honeygain/honeygain:latest",
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain",
                                "cashpilot.deployed-by": "worker"
                            }
                        },
                        "HostConfig": {"NetworkMode": "bridge"}
                    }))
                }
            }),
        )
        .route(
            "/images/{id}/json",
            get(|| async { Json(json!({"RepoTags": ["honeygain/honeygain:latest"]})) }),
        )
        .route("/containers/{id}/stats", get(|| async { Json(json!({})) }));
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(docker_listener, docker_app).await;
    });

    // Worker with no CASHPILOT_UI_URL (no heartbeat loop).
    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", Some("worker-key-list"), None);
    let router = build_worker_router_with_state(state.clone());

    // Open a listing outage, then recover Docker and run observe_docker().
    let _ = cashpilot_worker::status::collect_status_light(&state).await;
    assert!(state.health.lock().unwrap().docker_listing_failed.is_some());
    fail_list.store(false, Ordering::SeqCst);
    state.observe_docker().await;
    assert!(
        state.health.lock().unwrap().docker_listing_failed.is_none(),
        "observe_docker recheck must clear the outage once Docker recovers"
    );

    // Stop the container; all three list routes must report exited immediately.
    is_exited.store(true, Ordering::SeqCst);

    let get_route = |uri: &str| {
        let app = router.clone();
        let uri = uri.to_owned();
        async move {
            let req = Request::builder()
                .uri(&uri)
                .header(header::AUTHORIZATION, "Bearer worker-key-list")
                .body(Body::empty())
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap();
            String::from_utf8_lossy(&bytes).into_owned()
        }
    };

    let list_json: Value = serde_json::from_str(&get_route("/api/containers").await).unwrap();
    assert_eq!(
        list_json[0]["status"],
        json!("exited"),
        "/api/containers must report live exited state after observe_docker recheck"
    );
    let status_json: Value = serde_json::from_str(&get_route("/api/status").await).unwrap();
    assert_eq!(status_json["running_count"], json!(0));
    let html = get_route("/").await;
    assert!(
        html.contains("exited") && !html.contains(">running<"),
        "worker status page must report exited after observe_docker recheck"
    );

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 40. Status cache: fresh hit, 600 s expiry, empty/light/partial/failed rules
// ---------------------------------------------------------------------------

// A Windows `Instant` counts from boot, so a fresh CI machine cannot go back ten minutes.
#[cfg(not(windows))]
#[tokio::test]
async fn status_cache_serves_fresh_rows_expires_after_600s_and_handles_edge_cases() {
    let is_exited = Arc::new(AtomicBool::new(false));
    let fail_list = Arc::new(AtomicBool::new(false));
    let include_broken = Arc::new(AtomicBool::new(false));

    let ex_list = is_exited.clone();
    let ex_insp = is_exited.clone();
    let fl = fail_list.clone();
    let br = include_broken.clone();

    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/containers/json",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let fl = fl.clone();
                let ex = ex_list.clone();
                let br = br.clone();
                async move {
                    if fl.load(Ordering::SeqCst) {
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    let st = if ex.load(Ordering::SeqCst) {
                        "exited"
                    } else {
                        "running"
                    };
                    if q.get("filters")
                        .is_some_and(|f| f.contains("cashpilot.managed"))
                    {
                        let mut list = vec![json!({
                            "Id": "cache_hg_1",
                            "Names": ["/cashpilot-honeygain"],
                            "Image": "honeygain/honeygain:latest",
                            "ImageID": "sha256:img_hg",
                            "State": st,
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain",
                                "cashpilot.deployed-by": "worker"
                            }
                        })];
                        if br.load(Ordering::SeqCst) {
                            list.push(json!({
                                "Id": "cache_broken_2",
                                "Names": ["/cashpilot-broken"],
                                "State": "running",
                                "Labels": {
                                    "cashpilot.managed": "true",
                                    "cashpilot.service": "pawns"
                                }
                            }));
                        }
                        Json(Value::Array(list)).into_response()
                    } else {
                        Json(json!([])).into_response()
                    }
                }
            }),
        )
        .route(
            "/containers/{id}/json",
            get(move |Path(id): Path<String>| {
                let ex_insp = ex_insp.clone();
                async move {
                    if id == "cache_broken_2" {
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    let st = if ex_insp.load(Ordering::SeqCst) {
                        "exited"
                    } else {
                        "running"
                    };
                    Json(json!({
                        "Id": "cache_hg_1",
                        "Name": "/cashpilot-honeygain",
                        "Created": "2026-04-01T10:00:00Z",
                        "Image": "sha256:img_hg",
                        "State": {"Status": st},
                        "Config": {
                            "Image": "honeygain/honeygain:latest",
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain",
                                "cashpilot.deployed-by": "worker"
                            }
                        },
                        "HostConfig": {"NetworkMode": "bridge"}
                    }))
                    .into_response()
                }
            }),
        )
        .route(
            "/images/{id}/json",
            get(|| async { Json(json!({"RepoTags": ["honeygain/honeygain:latest"]})) }),
        )
        .route("/containers/{id}/stats", get(|| async { Json(json!({})) }));
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(docker_listener, docker_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", Some("worker-key-m2"), None);
    let router = build_worker_router_with_state(state.clone());

    let get_route = |uri: &str| {
        let app = router.clone();
        let uri = uri.to_owned();
        async move {
            let req = Request::builder()
                .uri(&uri)
                .header(header::AUTHORIZATION, "Bearer worker-key-m2")
                .body(Body::empty())
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap();
            String::from_utf8_lossy(&bytes).into_owned()
        }
    };

    // 1. Light read must NOT fill status_cache.
    let light_rows = cashpilot_worker::status::collect_status_light(&state).await;
    assert_eq!(light_rows.len(), 1);
    assert!(
        state.status_cache.lock().unwrap().is_none(),
        "light status read must not populate status_cache"
    );

    // 2. Heartbeat fills status_cache; stopping the container keeps cached "running" on all 3 routes.
    let (hb_rows, listed) = cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(listed && hb_rows.len() == 1);
    assert!(
        state.status_cache.lock().unwrap().is_some(),
        "heartbeat full status read must populate status_cache"
    );
    is_exited.store(true, Ordering::SeqCst);

    let cached_list: Value = serde_json::from_str(&get_route("/api/containers").await).unwrap();
    assert_eq!(
        cached_list[0]["status"],
        json!("running"),
        "/api/containers must serve fresh cached row after stop"
    );
    let cached_status: Value = serde_json::from_str(&get_route("/api/status").await).unwrap();
    assert_eq!(
        cached_status["running_count"],
        json!(1),
        "/api/status must serve fresh cached row after stop"
    );
    let cached_html = get_route("/").await;
    assert!(
        cached_html.contains(">running<"),
        "/ must serve fresh cached row after stop"
    );

    // 3. Age the cache entry past 600 s without sleeping -> all 3 routes return live "exited".
    {
        let mut cache = state.status_cache.lock().unwrap();
        if let Some((at, _)) = cache.as_mut() {
            *at = std::time::Instant::now() - Duration::from_secs(601);
        }
    }
    let expired_list: Value = serde_json::from_str(&get_route("/api/containers").await).unwrap();
    assert_eq!(
        expired_list[0]["status"],
        json!("exited"),
        "/api/containers must refresh after 600 s cache expiry"
    );
    let expired_status: Value = serde_json::from_str(&get_route("/api/status").await).unwrap();
    assert_eq!(expired_status["running_count"], json!(0));
    let expired_html = get_route("/").await;
    assert!(expired_html.contains(">exited<"));

    // 4. Empty cache entry must NOT be served; get_status_cached falls back to light read.
    *state.status_cache.lock().unwrap() = Some((std::time::Instant::now(), Vec::new()));
    let after_empty = cashpilot_worker::status::get_status_cached(&state).await;
    assert_eq!(
        after_empty.len(),
        1,
        "empty status_cache entry must not be served; must fall back to light read"
    );

    // 5. Partial heartbeat result (one broken inspect -> listed=false) MUST still be stored.
    *state.status_cache.lock().unwrap() = None;
    include_broken.store(true, Ordering::SeqCst);
    let (partial_rows, partial_listed) =
        cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(!partial_listed);
    assert_eq!(partial_rows.len(), 1);
    assert!(
        state
            .status_cache
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(_, rows)| rows.len() == 1),
        "partial heartbeat result must still be stored in status_cache"
    );

    // 6. Failed heartbeat read must NOT clear the previously cached rows.
    fail_list.store(true, Ordering::SeqCst);
    let (failed_rows, failed_listed) =
        cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(!failed_listed && failed_rows.is_empty());
    assert!(
        state
            .status_cache
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(_, rows)| rows.len() == 1),
        "failed heartbeat list must keep previously cached rows"
    );

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 41. Outage scope rules: observe_docker recheck, no narrowing, and widening
// ---------------------------------------------------------------------------

#[tokio::test]
async fn outage_scope_rules_recheck_no_narrow_and_widen() {
    use cashpilot_worker::state::ListingOutageScope;
    use cashpilot_worker_runtime::DockerError;

    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", None, None);

    // 1. Managed failure must NOT narrow an open Status outage.
    state
        .record_listing_result_scoped::<()>(&Err(DockerError::Timeout), ListingOutageScope::Status);
    state.record_listing_result_scoped::<()>(
        &Err(DockerError::Timeout),
        ListingOutageScope::Managed,
    );
    assert_eq!(
        state.health.lock().unwrap().docker_listing_failed,
        Some(ListingOutageScope::Status),
        "managed failure must not narrow an open Status outage"
    );
    state.record_listing_result_scoped(&Ok(()), ListingOutageScope::Managed);
    assert_eq!(
        state.health.lock().unwrap().docker_listing_failed,
        Some(ListingOutageScope::Status),
        "managed success must not clear Status outage after managed failure"
    );

    // 2. observe_docker recheck clears an open Status outage when Docker is healthy again.
    state.observe_docker().await;
    assert_eq!(
        state.health.lock().unwrap().docker_listing_failed,
        None,
        "observe_docker must recheck and clear an open listing outage once Docker recovers"
    );
    assert!(
        state
            .health
            .lock()
            .unwrap()
            .docker_unreachable_since
            .is_none()
    );

    // 3. Status failure MUST widen an open Managed outage so Managed success cannot clear it.
    state.record_listing_result_scoped::<()>(
        &Err(DockerError::Timeout),
        ListingOutageScope::Managed,
    );
    assert_eq!(
        state.health.lock().unwrap().docker_listing_failed,
        Some(ListingOutageScope::Managed)
    );
    state
        .record_listing_result_scoped::<()>(&Err(DockerError::Timeout), ListingOutageScope::Status);
    assert_eq!(
        state.health.lock().unwrap().docker_listing_failed,
        Some(ListingOutageScope::Status),
        "Status failure must widen an open Managed outage"
    );
    state.record_listing_result_scoped(&Ok(()), ListingOutageScope::Managed);
    assert_eq!(
        state.health.lock().unwrap().docker_listing_failed,
        Some(ListingOutageScope::Status),
        "managed success must not clear an outage widened to Status"
    );

    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 42. External container pinned by digest whose image is gone keeps row and listed=true
// ---------------------------------------------------------------------------

#[tokio::test]
async fn external_digest_pinned_container_with_missing_image_keeps_row_and_listed_true() {
    let digest_ref = concat!(
        "iproyal/pawns-cli",
        "@sha256:",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    );
    let docker_app = Router::new()
        .route(
            "/containers/json",
            get(move |Query(q): Query<HashMap<String, String>>| async move {
                if q.contains_key("filters") {
                    Json(json!([]))
                } else {
                    Json(json!([
                        {
                            "Id": "ext_dig_gone_1",
                            "Names": ["/ext-pawns-digest"],
                            "Image": digest_ref,
                            "ImageID": "sha256:gone_digest_img",
                            "State": "running"
                        }
                    ]))
                }
            }),
        )
        .route(
            "/containers/ext_dig_gone_1/json",
            get(move || async move {
                Json(json!({
                    "Id": "ext_dig_gone_1",
                    "Name": "/ext-pawns-digest",
                    "Created": "2026-04-01T10:00:00Z",
                    "Image": "sha256:gone_digest_img",
                    "State": {"Status": "running"},
                    "Config": {"Image": digest_ref, "Labels": {}},
                    "HostConfig": {"NetworkMode": "bridge"}
                }))
            }),
        )
        .route("/images/{id}/json", get(|| async { StatusCode::NOT_FOUND }))
        .route("/containers/{id}/stats", get(|| async { Json(json!({})) }));
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(docker_listener, docker_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", None, None);
    let (containers, listed) = cashpilot_worker::status::collect_heartbeat_containers(&state).await;
    assert!(
        listed,
        "external container pinned by digest with missing image keeps containers_listed=true"
    );
    assert_eq!(containers.len(), 1);
    assert_eq!(containers[0]["slug"], json!("iproyal"));
    assert_eq!(containers[0]["deployed_by"], json!("external"));
    assert_eq!(containers[0]["image"], json!(digest_ref));

    docker_handle.abort();
}

#[tokio::test]
async fn unreadable_restore_unfinished_omits_field_from_heartbeat() {
    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let dir = tempfile::tempdir().unwrap();
    // Directory at .restore_unfinished makes guards::restore_marks return Err.
    std::fs::create_dir(dir.path().join(".restore_unfinished")).unwrap();
    let state = make_worker_state(dir.path(), docker_addr, "", None, None);

    let payload = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    assert!(
        payload["system_info"].get("restore_unfinished").is_none(),
        "unreadable .restore_unfinished must omit restore_unfinished instead of sending []: {}",
        payload["system_info"]
    );

    docker_handle.abort();
}

#[cfg(not(windows))]
#[tokio::test]
async fn heartbeat_ping_500_keeps_outage_and_reports_unlisted_containers() {
    // Docker fails /_ping with HTTP 500 while /containers/json still answers 200.
    let list_calls = Arc::new(AtomicUsize::new(0));
    let list_calls_bg = list_calls.clone();
    let docker_app = Router::new()
        .route(
            "/_ping",
            get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "ping down") }),
        )
        .route(
            "/containers/json",
            get(move || {
                let lc = list_calls_bg.clone();
                async move {
                    lc.fetch_add(1, Ordering::SeqCst);
                    Json(json!([
                        {
                            "Id": "hb_c1",
                            "Names": ["/cashpilot-honeygain"],
                            "Image": "honeygain/honeygain:latest",
                            "State": "running",
                            "Status": "Up 1 hour",
                            "Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain"
                            }
                        }
                    ]))
                }
            }),
        )
        .route("/info", get(|| async { Json(json!({})) }));
    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(docker_listener, docker_app).await;
    });

    // Capture the outbound heartbeat payload sent to the UI server.
    let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = seen.clone();
    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(move |Json(body): Json<Value>| {
            let s = seen_bg.clone();
            async move {
                s.lock().unwrap().push(body);
                Json(json!({"status": "ok"}))
            }
        }),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_addr = ui_listener.local_addr().unwrap();
    let ui_handle = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, ui_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let ui_url = format!("http://127.0.0.1:{}", ui_addr.port());
    let state = make_worker_state(dir.path(), docker_addr, &ui_url, Some("wk-1"), None);
    state.set_docker_unreachable_for(Duration::from_secs(11 * 60));

    let outcome = heartbeat::send_heartbeat(&state).await;
    assert_eq!(outcome, HeartbeatOutcome::Ok);

    // 1. /api/health must stay 503 degraded (outage not cleared by 500 ping or working listing).
    let app = build_worker_router_with_state(state.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "heartbeat with 500 ping must keep /api/health at 503"
    );

    // 2. Heartbeat must not list containers when ping fails and must send containers_listed: false
    //    and docker_available: false so the server never mistakes it for "no containers".
    assert_eq!(
        list_calls.load(Ordering::SeqCst),
        0,
        "must not list containers when ping failed"
    );
    let payloads = seen.lock().unwrap();
    assert_eq!(payloads.len(), 1);
    let body = &payloads[0];
    assert_eq!(body["containers"], json!([]), "{body}");
    assert_eq!(
        body["system_info"]["containers_listed"],
        json!(false),
        "{body}"
    );
    assert_eq!(
        body["system_info"]["docker_available"],
        json!(false),
        "{body}"
    );
    assert!(
        body["system_info"]["docker_unreachable_for"]
            .as_u64()
            .is_some_and(|s| s >= 660),
        "must carry outage duration >= 660s: {body}"
    );

    docker_handle.abort();
    ui_handle.abort();
}

// ---------------------------------------------------------------------------
// Docker going away and coming back is logged once each
// ---------------------------------------------------------------------------

/// A child process runs the worker's looks at Docker, and this test reads what it logged.
#[tokio::test]
async fn docker_going_away_and_coming_back_is_logged_once_each() {
    const CHILD: &str = "CASHPILOT_TEST_DOCKER_LOG_CHILD";
    const GONE: &str = "WARNING: Docker became unreachable";
    const BACK: &str = "WARNING: Docker is reachable again";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "docker_going_away_and_coming_back_is_logged_once_each",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stderr).into_owned();
        assert!(child.status.success(), "{log}");
        let said: Vec<&str> = log
            .lines()
            .filter_map(|line| {
                [GONE, BACK]
                    .into_iter()
                    .find(|text| line.starts_with(text))
                    .or_else(|| line.starts_with("step ").then_some(line))
            })
            .collect();
        assert_eq!(
            said,
            [
                "step start",
                "step ping fails",
                GONE,
                "step ping works",
                BACK,
                "step listing fails",
                GONE,
                "step listing works",
                BACK,
                "step start without Docker",
                "step Docker appears",
                BACK,
            ],
            "{log}"
        );
        return;
    }

    let ping_down = Arc::new(AtomicBool::new(false));
    let down = ping_down.clone();
    let app = Router::new()
        .route(
            "/_ping",
            get(move || {
                let down = down.load(Ordering::SeqCst);
                async move {
                    if down {
                        StatusCode::INTERNAL_SERVER_ERROR.into_response()
                    } else {
                        "OK".into_response()
                    }
                }
            }),
        )
        .route("/containers/json", get(|| async { Json(json!([])) }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let docker = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let dir = tempfile::tempdir().unwrap();
    // As `serve` does before the first look: nothing is known of Docker yet.
    let started = || {
        let state = make_worker_state(dir.path(), addr, "", None, None);
        {
            let mut health = state.health.lock().unwrap();
            health.docker_ping_failed = true;
            health.docker_unreachable_since = Some(std::time::Instant::now());
        }
        state
    };
    let look = async |state: &Arc<WorkerState>| {
        for _ in 0..3 {
            state.observe_docker().await;
        }
    };

    eprintln!("step start");
    let state = started();
    look(&state).await;
    eprintln!("step ping fails");
    ping_down.store(true, Ordering::SeqCst);
    look(&state).await;
    eprintln!("step ping works");
    ping_down.store(false, Ordering::SeqCst);
    look(&state).await;

    // Docker answers the ping and cannot list: still one outage, whatever the pings say.
    eprintln!("step listing fails");
    let failed: Result<(), _> = Err(cashpilot_worker_runtime::DockerError::Timeout);
    for _ in 0..3 {
        state.record_listing_result(&failed);
        state.record_ping_result(&Ok::<_, cashpilot_worker_runtime::DockerError>(()));
    }
    eprintln!("step listing works");
    look(&state).await;

    eprintln!("step start without Docker");
    ping_down.store(true, Ordering::SeqCst);
    let state = started();
    look(&state).await;
    eprintln!("step Docker appears");
    ping_down.store(false, Ordering::SeqCst);
    look(&state).await;
    docker.abort();
}

const TIMED_OUT_CHILD: &str = "CASHPILOT_TEST_TIMED_OUT_CHILD";

/// What the named test logs in a process of its own, or `None` in that process.
fn log_of(name: &str) -> Option<String> {
    if std::env::var_os(TIMED_OUT_CHILD).is_some() {
        return None;
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(TIMED_OUT_CHILD, "1")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&child.stderr).into_owned();
    assert!(child.status.success(), "{log}");
    Some(log)
}

/// An address that takes a connection and never answers. With the paused clock the time
/// limits pass at once.
fn silent_address() -> (std::net::TcpListener, SocketAddr) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr)
}

#[tokio::test(start_paused = true)]
async fn a_fence_check_over_its_limit_says_so() {
    if let Some(log) = log_of("a_fence_check_over_its_limit_says_so") {
        let line = "WARNING: LAN fence check did not finish: timed out after 30s";
        // The caller that runs the check, and the one that waits for the same check.
        assert_eq!(log.lines().filter(|l| *l == line).count(), 2, "{log}");
        return;
    }
    let (_docker, addr) = silent_address();
    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), addr, "", None, None);
    let done = tokio::join!(
        loops::run_fence_reconcile_isolated(state.clone()),
        loops::run_fence_reconcile_isolated(state.clone())
    );
    assert_eq!(done, (false, false));
}

#[tokio::test(start_paused = true)]
async fn a_guard_pass_over_its_limit_says_so() {
    if let Some(log) = log_of("a_guard_pass_over_its_limit_says_so") {
        let line = "WARNING: Fence guard pass did not finish: timed out after 30s";
        assert!(log.lines().any(|l| l == line), "{log}");
        return;
    }
    let (_docker, addr) = silent_address();
    let dir = tempfile::tempdir().unwrap();
    let state = make_worker_state(dir.path(), addr, "", None, None);
    let hour = Duration::from_secs(3600);
    let guard = tokio::spawn(loops::run_docker_guard_loop(state, hour, true));
    tokio::time::sleep(hour / 2).await;
    guard.abort();
}

#[tokio::test(start_paused = true)]
async fn a_heartbeat_that_fails_says_why() {
    if let Some(log) = log_of("a_heartbeat_that_fails_says_why") {
        let lines: Vec<_> = log
            .lines()
            .filter_map(|l| l.strip_prefix("WARNING: Heartbeat to 127.0.0.1 failed: "))
            .collect();
        assert_eq!(lines.len(), 2, "{log}");
        assert!(lines[0].starts_with("timed out"), "{log}");
        // The system's own text stays in the line.
        assert!(lines[1].starts_with("connect error: "), "{log}");
        assert!(lines[1].contains("refused"), "{log}");
        return;
    }
    let (_silent, silent) = silent_address();
    // Nothing listens on port 1, and no test gets it.
    let closed = SocketAddr::from(([127, 0, 0, 1], 1));
    let dir = tempfile::tempdir().unwrap();
    let report = async |addr: SocketAddr| {
        let ui = format!("http://{addr}");
        let state = make_worker_state(dir.path(), addr, &ui, Some("own-key"), None);
        let sent = heartbeat::send_heartbeat(&state).await;
        assert!(matches!(sent, HeartbeatOutcome::Failed));
    };
    report(silent).await;
    // The refusal must come before any time limit, so the clock runs again.
    tokio::time::resume();
    report(closed).await;
}
