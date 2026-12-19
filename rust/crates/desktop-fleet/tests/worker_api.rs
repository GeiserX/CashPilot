use axum::body::Body;
use axum::http::{Request, StatusCode};
use cashpilot_desktop_app::{BoxFuture, FakeFirewall};
use cashpilot_desktop_fleet::{
    DeployTargetError, IfaceAddr, NO_CONTAINER, RemovalVolumeInfo, WorkerActionError,
    WorkerApiBackend, WorkerApiContainer, WorkerApiState, WorkerCatalogEntry, WorkerDeployError,
    WorkerRemovalPlan, catalog_image_matches, catalog_image_matches_on, image_repository,
    is_private_addr, listen_addrs, pick_url_addr, read_last_command, set_server_commands,
    skipped_interface, source_allowed, worker_api_identity, worker_api_router,
};
use cashpilot_desktop_runtime::config::{CONFIG_FILE, DesktopConfig};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

struct FakeWorkerBackend {
    wanted: Mutex<bool>,
    worker_key: Mutex<String>,
    deployed: Mutex<Vec<String>>,
    containers: Mutex<Vec<WorkerApiContainer>>,
    catalog: BTreeMap<String, WorkerCatalogEntry>,
    target: Mutex<String>,
    removal_plan: Mutex<WorkerRemovalPlan>,
}

impl FakeWorkerBackend {
    fn new(key: &str) -> Self {
        let mut catalog = BTreeMap::new();
        catalog.insert(
            "honeygain".to_owned(),
            WorkerCatalogEntry {
                slug: "honeygain".to_owned(),
                name: "Honeygain".to_owned(),
                custom: false,
                manual_only: false,
                wallet_managed: false,
                image: "docker.io/honeygain/honeygain:latest".to_owned(),
                image_by_arch: Default::default(),
            },
        );
        catalog.insert(
            "wallet-coin".to_owned(),
            WorkerCatalogEntry {
                slug: "wallet-coin".to_owned(),
                name: "WalletCoin".to_owned(),
                custom: false,
                manual_only: false,
                wallet_managed: true,
                image: "wallet/coin:1".to_owned(),
                image_by_arch: Default::default(),
            },
        );
        Self {
            wanted: Mutex::new(true),
            worker_key: Mutex::new(key.to_owned()),
            deployed: Mutex::new(vec!["honeygain".to_owned()]),
            containers: Mutex::new(vec![WorkerApiContainer {
                slug: "honeygain".to_owned(),
                name: "cp-honeygain".to_owned(),
                status: "running".to_owned(),
                container_id: "1234567890ab".to_owned(),
                image: "honeygain/honeygain:latest".to_owned(),
                instance: 1,
            }]),
            catalog,
            target: Mutex::new("1234567890abcdef1234567890abcdef".to_owned()),
            removal_plan: Mutex::new(WorkerRemovalPlan {
                catalog_known: true,
                volumes: vec![RemovalVolumeInfo {
                    source: "hg_data".to_owned(),
                    target: "/data".to_owned(),
                    holds: "device identity".to_owned(),
                    critical: true,
                }],
            }),
        }
    }
}

impl WorkerApiBackend for FakeWorkerBackend {
    fn worker_name(&self) -> String {
        "mac-mini".to_owned()
    }
    fn client_id(&self) -> String {
        "uuid-1234".to_owned()
    }
    fn docker_available(&self) -> bool {
        true
    }
    fn ui_connected(&self) -> bool {
        true
    }
    fn proxied_only(&self) -> bool {
        false
    }
    fn worker_api_wanted(&self) -> bool {
        *self.wanted.lock().unwrap()
    }
    fn current_worker_key(&self) -> String {
        self.worker_key.lock().unwrap().clone()
    }
    fn catalog_entry(&self, slug: &str) -> Option<WorkerCatalogEntry> {
        self.catalog.get(slug).cloned()
    }
    fn is_deployed(&self, slug: &str) -> bool {
        self.deployed.lock().unwrap().iter().any(|s| s == slug)
    }
    fn list_containers(&self) -> BoxFuture<'_, Result<Vec<WorkerApiContainer>, String>> {
        Box::pin(async move { Ok(self.containers.lock().unwrap().clone()) })
    }
    fn deploy_target<'a>(
        &'a self,
        _slug: &'a str,
    ) -> BoxFuture<'a, Result<String, DeployTargetError>> {
        Box::pin(async move { Ok(self.target.lock().unwrap().clone()) })
    }
    fn deploy<'a>(
        &'a self,
        _slug: &'a str,
        _env: &'a BTreeMap<String, String>,
        expected_container: Option<&'a str>,
    ) -> BoxFuture<'a, Result<String, WorkerDeployError>> {
        Box::pin(async move {
            let current = self.target.lock().unwrap().clone();
            if let Some(exp) = expected_container
                && exp != current
            {
                return Err(WorkerDeployError::TargetChanged {
                    actual: current,
                    message: "container changed before deploy".to_owned(),
                });
            }
            Ok("fedcba9876543210fedcba9876543210".to_owned())
        })
    }
    fn action<'a>(
        &'a self,
        _slug: &'a str,
        _action: &'a str,
        _instance: i32,
    ) -> BoxFuture<'a, Result<(), WorkerActionError>> {
        Box::pin(async { Ok(()) })
    }
    fn plan_removal<'a>(
        &'a self,
        _slug: &'a str,
    ) -> BoxFuture<'a, Result<WorkerRemovalPlan, String>> {
        Box::pin(async move { Ok(self.removal_plan.lock().unwrap().clone()) })
    }
    fn remove<'a>(
        &'a self,
        slug: &'a str,
        _delete_volumes: bool,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.deployed.lock().unwrap().retain(|s| s != slug);
            Ok(())
        })
    }
    fn logs<'a>(
        &'a self,
        slug: &'a str,
        instance: i32,
        lines: usize,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move { Ok(format!("{slug}#{instance} last {lines} lines")) })
    }
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    auth: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(a) = auth {
        b = b.header("authorization", a);
    }
    let req = if let Some(v) = body {
        b.header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

/// F15–F23: Exercise all 9 worker API routes, auth/source guards, checked deploy target
/// mismatch, NVIDIA_ env refusal, remote wallet deploy refusal, critical-volume guard, and logs.
#[tokio::test]
async fn f15_through_f23_worker_api_routes_and_guards() {
    let dir = TempDir::new().unwrap();
    let backend = Arc::new(FakeWorkerBackend::new("my-worker-key-42"));
    let state = Arc::new(
        WorkerApiState::new(backend.clone(), dir.path()).with_test_remote_addr("192.168.1.5:4321"),
    );
    let app = worker_api_router(state);
    let auth = Some("Bearer my-worker-key-42");

    // F15: GET /api/health returns unauthenticated identity digest.
    let (st, body) = call(&app, "GET", "/api/health", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["id"], worker_api_identity("my-worker-key-42"));

    // Public source is rejected with 403 even on /api/health.
    let public_app = worker_api_router(Arc::new(
        WorkerApiState::new(backend.clone(), dir.path()).with_test_remote_addr("8.8.8.8:1234"),
    ));
    let (st, _) = call(&public_app, "GET", "/api/health", None, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Wrong key -> 401 on /api/status.
    let (st, _) = call(&app, "GET", "/api/status", Some("Bearer wrong"), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // F16: GET /api/status.
    let (st, body) = call(&app, "GET", "/api/status", auth, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["name"], "mac-mini");
    assert_eq!(body["running_count"], 1);

    // F17: GET /api/containers.
    let (st, body) = call(&app, "GET", "/api/containers", auth, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 1);

    // F18: POST /api/containers/{slug}/deploy refuses NVIDIA_ env vars, unknown image, wallet deploy.
    // The pinned image, so the NVIDIA check itself is what refuses.
    let (st, body) = call(
        &app,
        "POST",
        "/api/containers/honeygain/deploy",
        auth,
        Some(json!({
            "image": "honeygain/honeygain:latest",
            "env": { "NVIDIA_VISIBLE_DEVICES": "all" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body.to_string()
            .contains("sets the NVIDIA_ variables itself; refused: NVIDIA_VISIBLE_DEVICES"),
        "{body}"
    );

    // Another tag of the catalog repository is refused before the backend is called:
    // the backend runs only the catalog image.
    let (st, body) = call(
        &app,
        "POST",
        "/api/containers/honeygain/deploy",
        auth,
        Some(json!({ "image": "honeygain/honeygain:1.0", "env": {} })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert!(body.to_string().contains("catalog pins"), "{body}");

    let (st, _) = call(
        &app,
        "POST",
        "/api/containers/wallet-coin/deploy",
        auth,
        Some(json!({ "image": "wallet/coin:1" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, body) = call(
        &app,
        "POST",
        "/api/containers/honeygain/deploy",
        auth,
        Some(json!({ "image": "honeygain/honeygain:latest", "env": {} })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["status"], "deployed");
    assert_eq!(body["container_id"], "fedcba987654");
    assert_eq!(read_last_command(dir.path()).unwrap().detail, "deployed");

    // F19: GET /api/containers/{slug}/deploy-checked.
    let (st, body) = call(
        &app,
        "GET",
        "/api/containers/honeygain/deploy-checked",
        auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["exists"], true);
    assert_eq!(
        body["expected_container"],
        "1234567890abcdef1234567890abcdef"
    );

    // F20: POST /api/containers/{slug}/deploy-checked rejects JSON null, detects target change,
    // and succeeds with matching expected_container.
    let (st, _) = call(
        &app,
        "POST",
        "/api/containers/honeygain/deploy-checked",
        auth,
        Some(json!({ "image": "honeygain/honeygain:latest", "expected_container": null })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let (st, body) = call(
        &app,
        "POST",
        "/api/containers/honeygain/deploy-checked",
        auth,
        Some(json!({ "image": "honeygain/honeygain:latest", "expected_container": NO_CONTAINER })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["detail"]["error"], "deploy_target_changed");

    let (st, body) = call(
        &app,
        "POST",
        "/api/containers/honeygain/deploy-checked",
        auth,
        Some(json!({
            "image": "honeygain/honeygain:latest",
            "expected_container": "1234567890abcdef1234567890abcdef"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["container_id"], "fedcba9876543210fedcba9876543210");

    // F21: POST /api/containers/{slug}/{action}.
    let (st, body) = call(
        &app,
        "POST",
        "/api/containers/honeygain/restart?instance=1",
        auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["status"], "restarted");

    // F23: GET /api/containers/{slug}/logs caps lines at 1000.
    let (st, body) = call(
        &app,
        "GET",
        "/api/containers/honeygain/logs?lines=5000",
        auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["logs"], "honeygain#1 last 1000 lines");

    // F22: DELETE /api/containers/{slug} refuses allow_delete_critical and critical volumes,
    // then succeeds without delete_volumes.
    let (st, body) = call(
        &app,
        "DELETE",
        "/api/containers/honeygain?allow_delete_critical=true",
        auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["detail"]["error"], "step_up_rejected");

    let (st, body) = call(
        &app,
        "DELETE",
        "/api/containers/honeygain?delete_volumes=true",
        auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["detail"]["error"], "critical_volume");

    let (st, body) = call(&app, "DELETE", "/api/containers/honeygain", auth, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["status"], "removed");
}

/// F08: SetServerCommands persists serverCommandsOff and serverCommandsChosen, refusing when not joined.
#[tokio::test]
async fn f08_set_server_commands_toggles_and_refuses_when_lead() {
    let dir = TempDir::new().unwrap();
    let fw = FakeFirewall::new(false);

    // Lead mode -> refused.
    let lead_cfg = DesktopConfig {
        mode: "lead".to_owned(),
        ..DesktopConfig::default()
    };
    fs::write(
        dir.path().join(CONFIG_FILE),
        serde_json::to_vec(&lead_cfg).unwrap(),
    )
    .unwrap();
    assert!(
        set_server_commands(
            dir.path(),
            dir.path(),
            &fw,
            "/app/cp",
            true,
            true,
            "http://192.168.1.10:8086",
            false,
            CancellationToken::new(),
        )
        .await
        .is_err()
    );

    // Follower mode -> toggles off then on.
    let follower_cfg = DesktopConfig {
        mode: "follower".to_owned(),
        upstream_url: "https://hub.example:8443".to_owned(),
        ..DesktopConfig::default()
    };
    fs::write(
        dir.path().join(CONFIG_FILE),
        serde_json::to_vec(&follower_cfg).unwrap(),
    )
    .unwrap();

    let off = set_server_commands(
        dir.path(),
        dir.path(),
        &fw,
        "/app/cp",
        false,
        true,
        "http://192.168.1.10:8086",
        false,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(!off.on);
    assert!(!off.listening);
    assert_eq!(off.server, "hub.example:8443");

    let on = set_server_commands(
        dir.path(),
        dir.path(),
        &fw,
        "/app/cp",
        true,
        true,
        "http://192.168.1.10:8086",
        false,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(on.on);
    assert!(on.listening);
    assert_eq!(on.url, "http://192.168.1.10:8086");
}

/// Network filtering bug-shaped test: IPv4-mapped IPv6 addresses must be unmapped,
/// Docker/VM bridges skipped, and Hyper-V External switches preserved.
#[test]
fn worker_net_private_and_interface_filtering() {
    assert!(is_private_addr("10.0.0.5".parse().unwrap()));
    assert!(is_private_addr("100.64.1.2".parse().unwrap()));
    assert!(is_private_addr("::ffff:192.168.1.1".parse().unwrap()));
    assert!(!is_private_addr("::ffff:8.8.8.8".parse().unwrap()));
    assert!(!source_allowed("127.0.0.1:8086"));
    assert!(source_allowed("192.168.1.2:8086"));

    assert!(skipped_interface("docker0"));
    assert!(skipped_interface("vEthernet (WSL (Hyper-V firewall))"));
    assert!(skipped_interface("vEthernet (cashpilot-vm)"));
    assert!(!skipped_interface("vEthernet (External)"));

    let addrs = listen_addrs(&[
        IfaceAddr {
            iface: "docker0".to_owned(),
            up: true,
            loopback: false,
            addr: "172.17.0.1".parse().unwrap(),
        },
        IfaceAddr {
            iface: "eth0".to_owned(),
            up: true,
            loopback: false,
            addr: "192.168.1.20".parse().unwrap(),
        },
        IfaceAddr {
            iface: "tailscale0".to_owned(),
            up: true,
            loopback: false,
            addr: "100.100.10.5".parse().unwrap(),
        },
    ]);
    assert_eq!(
        addrs,
        vec![
            "100.100.10.5".parse::<IpAddr>().unwrap(),
            "192.168.1.20".parse::<IpAddr>().unwrap()
        ]
    );
    // Prefers RFC1918 LAN IPv4 over Tailscale when route_addr is unknown.
    assert_eq!(
        pick_url_addr(&addrs, None),
        Some("192.168.1.20".parse().unwrap())
    );
    assert_eq!(
        image_repository("docker.io/library/nginx:1.25@sha256:abc"),
        "nginx"
    );
    let entry = WorkerCatalogEntry {
        image: "docker.io/honeygain/honeygain:latest".to_owned(),
        image_by_arch: [(
            "arm".to_owned(),
            "honeygain/honeygain:arm@sha256:abc".to_owned(),
        )]
        .into(),
        ..WorkerCatalogEntry::default()
    };
    // The exact image this machine runs, however it is written, is accepted: the
    // default image on x86-64 and ARM64, the arm pin on 32-bit ARM.
    for machine in ["x86_64", "aarch64"] {
        for same in [
            "honeygain/honeygain:latest",
            "honeygain/honeygain",
            "index.docker.io/HoneyGain/honeygain:latest",
        ] {
            assert!(
                catalog_image_matches_on(&entry, same, machine),
                "{machine} {same}"
            );
        }
    }
    assert!(catalog_image_matches_on(
        &entry,
        "docker.io/honeygain/honeygain:arm@sha256:abc",
        "armv7l"
    ));
    // Another architecture's pin is refused: the backend runs this machine's image.
    assert!(!catalog_image_matches_on(
        &entry,
        "docker.io/honeygain/honeygain:arm@sha256:abc",
        "x86_64"
    ));
    assert!(!catalog_image_matches_on(
        &entry,
        "honeygain/honeygain:latest",
        "armv7l"
    ));
    // Another tag or digest of the same repository is refused: the backend would run
    // the catalog image and answer `deployed` for an image it never received.
    for machine in ["x86_64", "armv7l"] {
        for other in [
            "honeygain/honeygain:v2",
            "honeygain/honeygain:latest@sha256:abc",
            "honeygain/honeygain:arm@sha256:def",
            "honeygain/honeygain:arm",
            "honeygain/other:latest",
            "",
        ] {
            assert!(
                !catalog_image_matches_on(&entry, other, machine),
                "{machine} {other}"
            );
        }
    }
    // This machine's own architecture, as the route checks it.
    assert!(catalog_image_matches(
        &entry,
        &cashpilot_desktop_fleet::worker_catalog_image(&entry, std::env::consts::ARCH)
    ));
}

/// M1, m2, m3 & m6: Source guard fails closed when ConnectInfo is absent, rejects public
/// and IPv4-mapped public IPs on EVERY worker API route, serves through a real TcpListener
/// with ConnectInfo, accepts null fields in deploy body, and returns 404 on POST /logs.
#[tokio::test]
async fn m1_m3_m6_source_guard_fail_closed_every_route_and_real_tcp() {
    let dir = TempDir::new().unwrap();
    let backend = Arc::new(FakeWorkerBackend::new("guard-key-99"));
    let auth = Some("Bearer guard-key-99");

    let routes: &[(&str, &str)] = &[
        ("GET", "/api/health"),
        ("GET", "/api/status"),
        ("GET", "/api/containers"),
        ("POST", "/api/containers/honeygain/deploy"),
        ("GET", "/api/containers/honeygain/deploy-checked"),
        ("POST", "/api/containers/honeygain/deploy-checked"),
        ("POST", "/api/containers/honeygain/stop"),
        ("DELETE", "/api/containers/honeygain"),
        ("GET", "/api/containers/honeygain/logs"),
    ];

    // 1. Missing ConnectInfo (no test_remote_addr) MUST fail closed with 403 on every route.
    let no_ci_app = worker_api_router(Arc::new(WorkerApiState::new(backend.clone(), dir.path())));
    for &(method, uri) in routes {
        let (st, _) = call(&no_ci_app, method, uri, auth, None).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "missing ConnectInfo must return 403 on {method} {uri}"
        );
    }

    // 2. Public IP and IPv4-mapped public IP MUST fail with 403 on every route.
    for remote in ["1.1.1.1:50000", "[::ffff:1.1.1.1]:50000"] {
        let pub_app = worker_api_router(Arc::new(
            WorkerApiState::new(backend.clone(), dir.path()).with_test_remote_addr(remote),
        ));
        for &(method, uri) in routes {
            let (st, _) = call(&pub_app, method, uri, auth, None).await;
            assert_eq!(
                st,
                StatusCode::FORBIDDEN,
                "public source {remote} must return 403 on {method} {uri}"
            );
        }
    }

    // 3. Real TCP through the production serving path (Go-style server with
    // ConnectInfo<SocketAddr>). The state's fallback peer is an allowed LAN address,
    // so the 403 proves the real loopback peer was used: a request served without
    // peer information would take the fallback and get 200.
    let real_app = worker_api_router(Arc::new(
        WorkerApiState::new(backend.clone(), dir.path()).with_test_remote_addr("192.168.1.5:4321"),
    ));
    let (st, _) = call(&real_app, "GET", "/api/health", None, None).await;
    assert_eq!(st, StatusCode::OK, "control: the fallback peer is allowed");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_addr = listener.local_addr().unwrap();
    let serving = CancellationToken::new();
    let server = tokio::spawn(cashpilot_desktop_fleet::serve_go_style(
        listener,
        real_app,
        cashpilot_desktop_fleet::WORKER_API_TIMEOUTS,
        serving.clone(),
    ));
    let resp = cashpilot_desktop_fleet::protocol::http_client_builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{local_addr}/api/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 403);
    serving.cancel();
    let _ = server.await;

    // 4. m3: POST /api/containers/honeygain/logs -> 404 {"detail":"Not Found"}, and
    // deploy accepts explicit null env/image, and wallet refusal uses Go's exact wording.
    let lan_app = worker_api_router(Arc::new(
        WorkerApiState::new(backend.clone(), dir.path()).with_test_remote_addr("192.168.1.5:4321"),
    ));
    let (st, body) = call(
        &lan_app,
        "POST",
        "/api/containers/honeygain/logs",
        auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(body["detail"], "Not Found");

    let (st, _) = call(
        &lan_app,
        "POST",
        "/api/containers/honeygain/deploy",
        auth,
        Some(json!({ "image": "honeygain/honeygain:latest", "env": null })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, body) = call(
        &lan_app,
        "POST",
        "/api/containers/wallet-coin/deploy",
        auth,
        Some(json!({ "image": "wallet/coin:1" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("keeps its wallet seed phrase in a file on the machine that runs it")
    );
}

// ---------------------------------------------------------------------------------
// m-b: the listener follows Go `syncWorkerAPI` (worker_api.go:164-283). Expected texts
// come from Go's i18n (tests/vectors/go_worker_api_sync.json, generated by
// tests/vectors/gen/zz_b19e_r3b_vectors_test.go on CashPilot-Desktop 25918aa).
// ---------------------------------------------------------------------------------

mod listener_sync {
    use super::FakeWorkerBackend;
    use cashpilot_desktop_app::FakeKeychain;
    use cashpilot_desktop_fleet::{
        PairingStore, WORKER_API_TIMEOUTS, WorkerApiBindFn, WorkerApiListener, WorkerApiState,
        WorkerApiSyncContext, miner_addr_allowed, worker_api_identity,
    };
    use cashpilot_desktop_runtime::config::{Pairing, PairingCredential};
    use serde_json::Value;
    use std::net::{IpAddr, SocketAddr};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn vectors() -> Value {
        serde_json::from_str(include_str!("vectors/go_worker_api_sync.json")).unwrap()
    }

    fn go_text(locale: &str, which: &str) -> String {
        vectors()["texts"][locale][which]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// A private LAN address of this machine (the health probe only answers private
    /// sources, so loopback cannot stand in for it).
    /// `None` on a host without one (an IPv6-only or loopback-only CI runner): the socket
    /// tests then skip with that reason.
    fn lan_ip() -> Option<IpAddr> {
        if_addrs::get_if_addrs()
            .unwrap()
            .into_iter()
            .map(|i| i.ip())
            .find(|ip| ip.is_ipv4() && !ip.is_loopback() && miner_addr_allowed(*ip))
    }

    /// A port reserved on `ip` until the listener binds it: the socket stays open, and
    /// the returned bind function hands that same socket to the first bind of `ip:port`.
    /// No other test or process can take the port in between.
    fn reserved_port(ip: IpAddr) -> (u16, Arc<WorkerApiBindFn>) {
        let sock = std::net::TcpListener::bind((ip, 0)).unwrap();
        sock.set_nonblocking(true).unwrap();
        let port = sock.local_addr().unwrap().port();
        let slot = Mutex::new(Some(sock));
        let bind: Arc<WorkerApiBindFn> = Arc::new(move |addr: SocketAddr| {
            let reserved = slot
                .lock()
                .unwrap()
                .take_if(|s| s.local_addr().ok() == Some(addr));
            if let Some(s) = reserved {
                return Ok(s);
            }
            let l = std::net::TcpListener::bind(addr)?;
            l.set_nonblocking(true)?;
            Ok(l)
        });
        (port, bind)
    }

    fn joined(store: &PairingStore<'_>, key: &str) -> Pairing {
        store
            .publish_pairing(
                "",
                "https://hub.example",
                false,
                PairingCredential {
                    revision: String::new(),
                    worker: key.to_owned(),
                    enrolment: "enr".to_owned(),
                },
            )
            .unwrap()
    }

    fn state(dir: &TempDir, key: &str) -> Arc<WorkerApiState> {
        Arc::new(WorkerApiState::new(
            Arc::new(FakeWorkerBackend::new(key)),
            dir.path(),
        ))
    }

    fn ctx<'a>(
        store: &'a PairingStore<'a>,
        wanted: &'a (dyn Fn() -> bool + Send + Sync),
        firewall: Option<&'a (dyn Fn(&Pairing) -> String + Send + Sync)>,
        locale: &'a str,
    ) -> WorkerApiSyncContext<'a> {
        WorkerApiSyncContext {
            store,
            wanted,
            firewall_status: firewall,
            window: false,
            locale,
        }
    }

    /// A bind that records the addresses asked for and listens on loopback instead (Go
    /// `fakeListen`, worker_api_test.go:252-262).
    fn fake_bind(
        asked: Arc<Mutex<Vec<SocketAddr>>>,
    ) -> Arc<cashpilot_desktop_fleet::WorkerApiBindFn> {
        Arc::new(move |sock| {
            asked.lock().unwrap().push(sock);
            let l = std::net::TcpListener::bind("127.0.0.1:0")?;
            l.set_nonblocking(true)?;
            Ok(l)
        })
    }

    /// Go worker_api.go:189-199: with nothing to listen on, the state names why, in the
    /// user's language; nothing wanted means no problem at all.
    #[tokio::test]
    async fn mb_problem_texts_follow_go() {
        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        joined(&store, "wk-1");
        let st = state(&dir, "wk-1");
        let on = || true;
        let off = || false;
        let unknown = |_: &Pairing| "unknown".to_owned();
        let missing = |_: &Pairing| "missing".to_owned();
        let mut l = WorkerApiListener::new(8086);

        for locale in ["en", "es", "de"] {
            l.sync_with_addrs(&ctx(&store, &on, None, locale), &[], Arc::clone(&st))
                .await;
            assert_eq!(l.problem(), go_text(locale, "noAddress"));
            l.sync_with_addrs(
                &ctx(&store, &on, Some(&unknown), locale),
                &[],
                Arc::clone(&st),
            )
            .await;
            assert_eq!(l.problem(), go_text(locale, "firewallUnknown"));
            let ip: IpAddr = "192.168.1.30".parse().unwrap();
            l.sync_with_addrs(
                &ctx(&store, &on, Some(&missing), locale),
                &[ip],
                Arc::clone(&st),
            )
            .await;
            assert_eq!(l.problem(), go_text(locale, "firewallWaiting"));
            assert!(l.bound_addrs().is_empty(), "no listener before the rule");
        }
        l.sync_with_addrs(&ctx(&store, &off, None, "en"), &[], Arc::clone(&st))
            .await;
        assert_eq!(l.problem(), "");
        assert!(!l.listening());
    }

    /// Go worker_api.go:203-229: every bind runs inside UpdatePairing(p.Revision). A
    /// pairing replaced after the sync read it, or a switch turned off, stops the sync
    /// before it binds, and the sync leaves the earlier state as it was.
    #[tokio::test]
    async fn mb_bind_runs_under_the_pairing_it_read() {
        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        let first = joined(&store, "wk-1");
        let st = state(&dir, "wk-1");
        let asked = Arc::new(Mutex::new(Vec::new()));
        let mut l = WorkerApiListener::new(8086).with_bind_fn(fake_bind(Arc::clone(&asked)));
        let on = || true;
        l.sync_with_addrs(&ctx(&store, &on, None, "en"), &[], Arc::clone(&st))
            .await;
        let before = l.problem().to_owned();
        assert_eq!(before, go_text("en", "noAddress"));
        let ip: IpAddr = "192.168.1.30".parse().unwrap();

        // The window republishes the pairing between the sync's read and its bind.
        let calls = AtomicUsize::new(0);
        let republish = || {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                store
                    .publish_pairing(
                        &first.revision,
                        "https://other.example",
                        false,
                        PairingCredential {
                            revision: String::new(),
                            worker: "wk-2".to_owned(),
                            enrolment: "enr".to_owned(),
                        },
                    )
                    .unwrap();
            }
            true
        };
        l.sync_with_addrs(&ctx(&store, &republish, None, "en"), &[ip], Arc::clone(&st))
            .await;
        assert!(
            asked.lock().unwrap().is_empty(),
            "bound for a replaced pairing"
        );
        assert!(l.bound_addrs().is_empty());
        assert_eq!(
            l.problem(),
            before,
            "an aborted sync keeps the earlier state"
        );

        // The switch turns off between the read and the bind.
        let calls = AtomicUsize::new(0);
        let turns_off = || calls.fetch_add(1, Ordering::SeqCst) == 0;
        l.sync_with_addrs(&ctx(&store, &turns_off, None, "en"), &[ip], Arc::clone(&st))
            .await;
        assert!(
            asked.lock().unwrap().is_empty(),
            "bound after the switch turned off"
        );

        // Unchanged: it binds, on exactly the address asked for.
        l.sync_with_addrs(&ctx(&store, &on, None, "en"), &[ip], Arc::clone(&st))
            .await;
        assert_eq!(*asked.lock().unwrap(), vec![SocketAddr::new(ip, 8086)]);
        assert_eq!(l.bound_addrs(), vec![ip]);
        assert_eq!(l.problem(), "");
        assert_eq!(
            l.worker_api_url(None).as_deref(),
            Some("http://192.168.1.30:8086")
        );
    }

    /// Go worker_api.go:223-226,296-316: a port the other CashPilot process of this
    /// computer serves (same key, so the same health identity) is served "elsewhere":
    /// listening, advertised, and no problem.
    #[tokio::test(flavor = "multi_thread")]
    async fn mb_port_the_other_process_serves_is_elsewhere() {
        let Some(ip) = lan_ip() else {
            eprintln!(
                "this host has no private IPv4 address on any interface (IPv6-only or loopback-only); skipped"
            );
            return;
        };
        let (port, bind) = reserved_port(ip);
        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        joined(&store, "wk-1");
        let on = || true;
        let mut helper = WorkerApiListener::new(port).with_bind_fn(bind);
        helper
            .sync_with_addrs(&ctx(&store, &on, None, "en"), &[ip], state(&dir, "wk-1"))
            .await;
        assert_eq!(helper.bound_addrs(), vec![ip], "{}", helper.problem());

        let mut window = WorkerApiListener::new(port);
        window
            .sync_with_addrs(&ctx(&store, &on, None, "en"), &[ip], state(&dir, "wk-1"))
            .await;
        assert!(window.bound_addrs().is_empty());
        assert_eq!(window.elsewhere_addrs(), vec![ip]);
        assert!(window.listening());
        assert_eq!(window.problem(), "");
        assert_eq!(
            window.worker_api_url(None),
            Some(format!("http://{ip}:{port}"))
        );
    }

    /// Server Commands turned off while the probe of the other process ran: the sync
    /// reports nothing served, here or elsewhere, as a sync with the switch off does.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_switch_turned_off_during_the_probe_publishes_nothing() {
        let Some(ip) = lan_ip() else {
            eprintln!(
                "this host has no private IPv4 address on any interface (IPv6-only or loopback-only); skipped"
            );
            return;
        };
        let (port, bind) = reserved_port(ip);
        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        joined(&store, "wk-1");
        let on = || true;
        let mut helper = WorkerApiListener::new(port).with_bind_fn(bind);
        helper
            .sync_with_addrs(&ctx(&store, &on, None, "en"), &[ip], state(&dir, "wk-1"))
            .await;
        assert_eq!(helper.bound_addrs(), vec![ip], "{}", helper.problem());

        // On for the read and the bind attempt, off once the probe answered.
        let calls = AtomicUsize::new(0);
        let off_after_probe = || calls.fetch_add(1, Ordering::SeqCst) < 2;
        let mut window = WorkerApiListener::new(port);
        window
            .sync_with_addrs(
                &ctx(&store, &off_after_probe, None, "en"),
                &[ip],
                state(&dir, "wk-1"),
            )
            .await;
        assert!(
            calls.load(Ordering::SeqCst) >= 3,
            "the switch was not read after the probe"
        );
        assert!(
            window.elsewhere_addrs().is_empty(),
            "the probe result was published"
        );
        assert!(!window.listening());
        assert_eq!(window.problem(), "");
        helper.shutdown().await;
    }

    /// `stop` does not wait, but it keeps the stopped loops, so the next `shutdown`
    /// waits for them and only then reports the address free.
    #[tokio::test]
    async fn stop_keeps_the_loops_for_the_next_shutdown() {
        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        joined(&store, "wk-1");
        let on = || true;
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let (port, bind) = reserved_port(ip);
        let mut l = WorkerApiListener::new(port).with_bind_fn(bind);
        l.sync_with_addrs(&ctx(&store, &on, None, "en"), &[ip], state(&dir, "wk-1"))
            .await;
        assert_eq!(l.bound_addrs(), vec![ip], "{}", l.problem());
        l.stop();
        assert!(!l.listening());
        assert_eq!(l.closing_count(), 1, "stop dropped the loop's handle");
        l.shutdown().await;
        assert_eq!(l.closing_count(), 0);
        let again = std::net::TcpListener::bind((ip, port));
        assert!(
            again.is_ok(),
            "the address was still bound after shutdown: {again:?}"
        );
    }

    /// The probe of the other process answers for the pairing read before it. When the
    /// pairing is replaced while the probe runs, that answer is about the old pairing:
    /// the window must not show the port as served elsewhere.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_probe_answer_for_a_replaced_pairing_is_dropped() {
        use std::io::{Read, Write};
        let Some(ip) = lan_ip() else {
            eprintln!(
                "this host has no private IPv4 address on any interface (IPv6-only or loopback-only); skipped"
            );
            return;
        };
        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        let first = joined(&store, "wk-1");
        let other = std::net::TcpListener::bind((ip, 0)).unwrap();
        let port = other.local_addr().unwrap().port();
        let path = dir.path().to_path_buf();
        let id = worker_api_identity("wk-1");
        let server = std::thread::spawn(move || {
            let (mut sock, _) = other.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).unwrap();
            // The window replaces the pairing while the probe waits for its answer.
            let kc = FakeKeychain::new(true);
            PairingStore::new(&path, &kc)
                .publish_pairing(
                    &first.revision,
                    "https://other.example",
                    false,
                    PairingCredential {
                        revision: String::new(),
                        worker: "wk-2".to_owned(),
                        enrolment: "enr".to_owned(),
                    },
                )
                .unwrap();
            let body = format!(r#"{{"id":"{id}"}}"#);
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(reply.as_bytes()).unwrap();
        });
        let on = || true;
        let mut window = WorkerApiListener::new(port);
        window
            .sync_with_addrs(&ctx(&store, &on, None, "en"), &[ip], state(&dir, "wk-1"))
            .await;
        server.join().unwrap();
        assert!(
            window.elsewhere_addrs().is_empty(),
            "the old pairing's answer was kept"
        );
        assert!(!window.listening());
    }

    /// Go worker_api.go:226-234: a port another program holds is a failure, reported
    /// with Go's listen error; the server's commands never go there.
    #[tokio::test(flavor = "multi_thread")]
    async fn mb_port_another_program_holds_is_a_failure() {
        let Some(ip) = lan_ip() else {
            eprintln!(
                "this host has no private IPv4 address on any interface (IPv6-only or loopback-only); skipped"
            );
            return;
        };
        let other = std::net::TcpListener::bind((ip, 0)).unwrap();
        let port = other.local_addr().unwrap().port();
        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        joined(&store, "wk-1");
        let on = || true;
        let mut l = WorkerApiListener::new(port);
        l.sync_with_addrs(&ctx(&store, &on, None, "en"), &[ip], state(&dir, "wk-1"))
            .await;
        assert!(!l.listening());
        assert!(l.worker_api_url(None).is_none());
        if cfg!(unix) {
            // Go's text, with this test's address and port in place of the vector's.
            let v = vectors();
            let go_err = format!(
                "listen tcp {ip}:{port}: {}",
                v["addr_in_use_tail"].as_str().unwrap()
            );
            let expected = go_text("en", "listenFailed")
                .replace(v["listen_error"].as_str().unwrap(), &go_err)
                .replace("8086", &port.to_string());
            assert_eq!(l.problem(), expected);
        } else {
            assert!(!l.problem().is_empty());
        }
        drop(other);
    }

    /// Go's listen error text (worker_api.go:228 puts it in listenFailed's {error}).
    #[cfg(unix)]
    #[test]
    fn mb_listen_error_matches_go() {
        use cashpilot_desktop_fleet::go_listen_error;
        let v = vectors();
        let sock: SocketAddr = "192.168.1.5:8086".parse().unwrap();
        let err = std::io::Error::from_raw_os_error(libc_eaddrinuse());
        assert_eq!(
            go_listen_error(sock, &err),
            v["listen_error"].as_str().unwrap()
        );
    }

    #[cfg(unix)]
    fn libc_eaddrinuse() -> i32 {
        // EADDRINUSE: 48 on macOS and the BSDs, 98 on Linux.
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let err = std::net::TcpListener::bind(held.local_addr().unwrap()).unwrap_err();
        err.raw_os_error().unwrap()
    }

    /// Go worker_api.go:263-270: the worker API serves with ReadHeaderTimeout 5 s,
    /// ReadTimeout 30 s, no write timeout and IdleTimeout 60 s; a half-sent request head
    /// is cut off at 5 s.
    #[tokio::test(flavor = "multi_thread")]
    async fn mb_listener_cuts_a_stalled_request_head_at_5s() {
        assert_eq!(WORKER_API_TIMEOUTS.read_header, Duration::from_secs(5));
        assert_eq!(WORKER_API_TIMEOUTS.read, Duration::from_secs(30));
        assert_eq!(WORKER_API_TIMEOUTS.write, None);
        assert_eq!(WORKER_API_TIMEOUTS.idle, Duration::from_secs(60));
        let Some(ip) = lan_ip() else {
            eprintln!(
                "this host has no private IPv4 address on any interface (IPv6-only or loopback-only); skipped"
            );
            return;
        };
        let (port, bind) = reserved_port(ip);
        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        joined(&store, "wk-1");
        let on = || true;
        let mut l = WorkerApiListener::new(port).with_bind_fn(bind);
        l.sync_with_addrs(&ctx(&store, &on, None, "en"), &[ip], state(&dir, "wk-1"))
            .await;
        assert_eq!(l.bound_addrs(), vec![ip], "{}", l.problem());
        let mut s = tokio::net::TcpStream::connect((ip, port)).await.unwrap();
        s.write_all(b"GET /api/health HTTP/1.1\r\n").await.unwrap();
        let started = Instant::now();
        let mut buf = [0u8; 64];
        let r = tokio::time::timeout(Duration::from_secs(9), s.read(&mut buf)).await;
        assert!(r.is_ok(), "connection still open after 9 s");
        let took = started.elapsed();
        assert!(
            took >= Duration::from_millis(4500) && took < Duration::from_millis(6500),
            "{took:?}"
        );
    }
    /// A shutdown dropped before its accept loops returned keeps their handles, so the
    /// next shutdown still waits for them and the address is free when it returns.
    #[tokio::test]
    async fn a_cancelled_shutdown_still_frees_the_address_on_the_next() {
        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        joined(&store, "wk-1");
        let on = || true;
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let (port, bind) = reserved_port(ip);
        let mut l = WorkerApiListener::new(port).with_bind_fn(bind);
        l.sync_with_addrs(&ctx(&store, &on, None, "en"), &[ip], state(&dir, "wk-1"))
            .await;
        assert_eq!(l.bound_addrs(), vec![ip], "{}", l.problem());
        // Poll the shutdown once and drop it. On this one-thread runtime the accept
        // loop has not run since it was told to stop, so its socket is still open.
        tokio::select! {
            biased;
            _ = l.shutdown() => panic!("the accept loop returned before it could run"),
            _ = std::future::ready(()) => {}
        }
        l.shutdown().await;
        // A socket still listening would accept this connection from its backlog.
        let connect = std::net::TcpStream::connect_timeout(
            &SocketAddr::new(ip, port),
            Duration::from_secs(1),
        );
        assert!(
            connect.is_err(),
            "the listener still accepted connections after the second shutdown"
        );
        let again = std::net::TcpListener::bind((ip, port));
        assert!(
            again.is_ok(),
            "the address was still bound after the second shutdown: {again:?}"
        );
    }

    /// Go `closeWorkerListeners` closes each listener before it returns, so the same
    /// address binds again at once (a sync that moves the listener, or a restart).
    #[tokio::test]
    async fn shutdown_frees_the_address_before_it_returns() {
        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        joined(&store, "wk-1");
        let on = || true;
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let (port, bind) = reserved_port(ip);
        let mut l = WorkerApiListener::new(port).with_bind_fn(bind);
        l.sync_with_addrs(&ctx(&store, &on, None, "en"), &[ip], state(&dir, "wk-1"))
            .await;
        assert_eq!(l.bound_addrs(), vec![ip], "{}", l.problem());
        l.shutdown().await;
        assert!(!l.listening());
        let again = std::net::TcpListener::bind((ip, port));
        assert!(
            again.is_ok(),
            "the address was still bound after shutdown: {again:?}"
        );
    }
}
