use axum::body::Body;
use axum::http::{Request, StatusCode};
use cashpilot_desktop_app::{BoxFuture, FakeFirewall};
use cashpilot_desktop_fleet::{
    DeployTargetError, IfaceAddr, NO_CONTAINER, RemovalVolumeInfo, WorkerActionError,
    WorkerApiBackend, WorkerApiContainer, WorkerApiState, WorkerCatalogEntry, WorkerDeployError,
    WorkerRemovalPlan, catalog_image_matches, image_repository, is_private_addr, listen_addrs,
    pick_url_addr, read_last_command, set_server_commands, skipped_interface, source_allowed,
    worker_api_identity, worker_api_router,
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
                image_by_arch: vec![],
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
                image_by_arch: vec![],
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
    let (st, _) = call(
        &app,
        "POST",
        "/api/containers/honeygain/deploy",
        auth,
        Some(json!({
            "image": "honeygain/honeygain:1.0",
            "env": { "NVIDIA_VISIBLE_DEVICES": "all" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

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
    assert!(catalog_image_matches(
        &WorkerCatalogEntry {
            image: "docker.io/honeygain/honeygain:latest".to_owned(),
            ..WorkerCatalogEntry::default()
        },
        "honeygain/honeygain:v2"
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

    // 3. Real TcpListener with ConnectInfo<SocketAddr>: loopback 127.0.0.1 is NOT in private LAN,
    // so connecting over real TCP exercises the ConnectInfo extractor and returns 403.
    let real_app = worker_api_router(Arc::new(WorkerApiState::new(backend.clone(), dir.path())));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            real_app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });
    let resp = reqwest::Client::new()
        .get(format!("http://{local_addr}/api/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 403);
    server.abort();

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
