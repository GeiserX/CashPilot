//! Integration tests for pre-4.0 worker features:
//! - Part 1: GPU reporting (Gap 8)
//! - Part 2: LAN miners (Gap 2)
//! - Part 3: Activity sampling & probe mode (Gap 3)

use std::{fs, net::SocketAddr, path::Path, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::Body,
    http::{Request, StatusCode, header},
    routing::get,
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, gpu,
    heartbeat::{self, HeartbeatOutcome},
    loops::{self, LoopConfig},
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

const TEST_FLEET_KEY: &str = "fixture-fleet-key-0123456789abcdef";
const TEST_ADMIN_KEY: &str = "fixture-admin-key-0123456789abcdef";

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
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

fn make_worker_state(data_dir: &Path, docker_addr: SocketAddr, ui_url: &str) -> WorkerState {
    let docker = DockerClient::new(DockerEndpoint::Tcp {
        host: docker_addr.ip().to_string(),
        port: docker_addr.port(),
    });
    let auth = WorkerAuthConfig {
        worker_key: None,
        fleet_key: Some(Secret::new(TEST_FLEET_KEY)),
        key_pending: false,
        worker_name: "gpu-box".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = data_dir.to_path_buf();
    state.client_id = "cid-gpu-box".to_owned();
    state.ui_url = ui_url.to_owned();
    state.egress_detect_off = true;
    state
}

/// PCI folder names use `_` for `:`, which Windows does not allow.
fn write_sysfs_pci(sysfs: &Path, slot: &str, class: &str, vendor: &str) {
    let dir = sysfs.join("bus/pci/devices").join(slot);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("class"), format!("{class}\n")).unwrap();
    fs::write(dir.join("vendor"), format!("{vendor}\n")).unwrap();
}

fn write_sysfs_render(sysfs: &Path, node: &str, vendor: &str) {
    let dir = sysfs.join("class/drm").join(node).join("device");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("vendor"), format!("{vendor}\n")).unwrap();
}

// ---------------------------------------------------------------------------
// Part 1: GPU reporting (Gap 8)
// ---------------------------------------------------------------------------

#[test]
fn gpu_presence_conclusive_sysfs_matches_3x_schema() {
    let tmp = tempfile::tempdir().unwrap();
    let sysfs = tmp.path().join("sys");
    let osrel = tmp.path().join("osrelease");
    fs::write(&osrel, "6.8.0-generic\n").unwrap();

    // NVIDIA (1 PCI, 1 render node), AMD (2 PCI, 2 render nodes, KFD present),
    // Intel (1 PCI, 0 render nodes), plus BMC (ASPEED 0x1a03, ignored) and NIC (0x020000, ignored).
    write_sysfs_pci(&sysfs, "0000_01_00.0", "0x030000", "0x10de");
    write_sysfs_pci(&sysfs, "0000_02_00.0", "0x030200", "0x1002");
    write_sysfs_pci(&sysfs, "0000_03_00.0", "0x030000", "0x1002");
    write_sysfs_pci(&sysfs, "0000_04_00.0", "0x030000", "0x8086");
    write_sysfs_pci(&sysfs, "0000_05_00.0", "0x030000", "0x1a03");
    write_sysfs_pci(&sysfs, "0000_06_00.0", "0x020000", "0x8086");
    write_sysfs_render(&sysfs, "renderD130", "0x1002");
    write_sysfs_render(&sysfs, "renderD129", "0x1002");
    write_sysfs_render(&sysfs, "renderD128", "0x10de");
    fs::create_dir_all(sysfs.join("class/kfd/kfd")).unwrap();
    fs::create_dir_all(sysfs.join("module/nvidia")).unwrap();

    let got = gpu::gpu_presence_with(
        &sysfs,
        "unix:///var/run/docker.sock",
        &osrel,
        "Linux",
        &tmp.path().join("no-dri"),
        &tmp.path().join("no-dockerenv"),
        || panic!("nvidia-smi must not run when sysfs is conclusive"),
    );

    assert_eq!(
        got,
        json!({
            "available": true,
            "devices": [
                "NVIDIA GPU (1 render node)",
                "AMD GPU (2 render nodes)",
                "Intel GPU"
            ],
            "detected_by": "sysfs",
            "vendors": {
                "nvidia": {"pci": 1, "render_nodes": ["/dev/dri/renderD128"]},
                "amd": {"pci": 2, "render_nodes": ["/dev/dri/renderD129", "/dev/dri/renderD130"], "kfd": true},
                "intel": {"pci": 1, "render_nodes": []},
            }
        })
    );
}

#[test]
fn gpu_presence_conclusive_no_gpu_and_fallbacks_match_3x() {
    let tmp = tempfile::tempdir().unwrap();
    let osrel = tmp.path().join("osrelease");
    fs::write(&osrel, "6.8.0-generic\n").unwrap();

    // 1. Conclusive sysfs with no GPUs.
    let empty_sysfs = tmp.path().join("sys-empty");
    fs::create_dir_all(empty_sysfs.join("bus/pci/devices")).unwrap();
    let none = gpu::gpu_presence_with(
        &empty_sysfs,
        "",
        &osrel,
        "Linux",
        &tmp.path().join("no-dri"),
        &tmp.path().join("no-dockerenv"),
        || None,
    );
    assert_eq!(
        none,
        json!({
            "available": false,
            "devices": [],
            "detected_by": null,
            "vendors": {},
            "reason": "sysfs lists no NVIDIA, AMD or Intel GPU on this machine"
        })
    );

    // 2. Remote DOCKER_HOST skips local fallbacks and reports inconclusive.
    let remote = gpu::gpu_presence_with(
        &empty_sysfs,
        "tcp://192.168.1.50:2375",
        &osrel,
        "Linux",
        &tmp.path().join("no-dri"),
        &tmp.path().join("no-dockerenv"),
        || panic!("nvidia-smi must not run for remote DOCKER_HOST"),
    );
    assert_eq!(remote["available"], Value::Null);
    assert_eq!(remote["devices"], json!([]));
    assert_eq!(remote["detected_by"], Value::Null);
    assert!(remote.get("vendors").is_none());
    assert!(
        remote["reason"]
            .as_str()
            .unwrap()
            .contains("network endpoint")
    );

    // 3. Inconclusive sysfs -> nvidia-smi fallback.
    let missing_sysfs = tmp.path().join("sys-missing");
    let smi = gpu::gpu_presence_with(
        &missing_sysfs,
        "unix:///var/run/docker.sock",
        &osrel,
        "Linux",
        &tmp.path().join("no-dri"),
        &tmp.path().join("no-dockerenv"),
        || Some(vec!["NVIDIA GeForce RTX 4090".to_owned()]),
    );
    assert_eq!(
        smi,
        json!({
            "available": true,
            "devices": ["NVIDIA GeForce RTX 4090"],
            "detected_by": "nvidia-smi"
        })
    );

    // 4. Inconclusive sysfs + no nvidia-smi -> /dev/dri renderD* fallback.
    let dri = tmp.path().join("dri");
    fs::create_dir_all(&dri).unwrap();
    fs::write(dri.join("renderD128"), "").unwrap();
    fs::write(dri.join("renderD129"), "").unwrap();
    fs::write(dri.join("card0"), "").unwrap();
    let drm = gpu::gpu_presence_with(
        &missing_sysfs,
        "unix:///var/run/docker.sock",
        &osrel,
        "Linux",
        &dri,
        &tmp.path().join("no-dockerenv"),
        || None,
    );
    assert_eq!(
        drm,
        json!({
            "available": true,
            "devices": ["DRM render node (2)"],
            "detected_by": "drm"
        })
    );

    // 5. Non-Linux without fallbacks.
    let mac = gpu::gpu_presence_with(
        &missing_sysfs,
        "unix:///var/run/docker.sock",
        &osrel,
        "Darwin",
        &tmp.path().join("no-dri"),
        &tmp.path().join("no-dockerenv"),
        || None,
    );
    assert_eq!(
        mac,
        json!({
            "available": null,
            "devices": [],
            "detected_by": null,
            "reason": "GPU detection is not implemented for Darwin; this says nothing about whether one exists"
        })
    );

    // 6. Linux inside container (/.dockerenv) without sysfs/fallbacks.
    let dockerenv = tmp.path().join(".dockerenv");
    fs::write(&dockerenv, "").unwrap();
    let container = gpu::gpu_presence_with(
        &missing_sysfs,
        "unix:///var/run/docker.sock",
        &osrel,
        "Linux",
        &tmp.path().join("no-dri"),
        &dockerenv,
        || None,
    );
    assert_eq!(
        container,
        json!({
            "available": null,
            "devices": [],
            "detected_by": null,
            "reason": "no GPU is visible from inside this container; the host may still have one that was not passed through"
        })
    );
}

#[tokio::test]
async fn gpu_heartbeat_loop_accepted_by_real_server_compose_and_preflight() {
    let server_dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(server_dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("fixture-secret-key-0123456789abcdef"),
        bearer: BearerKeys {
            readonly: None,
            admin: Some(Secret::new(TEST_ADMIN_KEY)),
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
    let ui_app = routers.ui.clone();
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
                "nvidia": {"path": "nvidia-container-runtime"}
            }
        }),
    )
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let sysfs = tmp.path().join("sys");
    let osrel = tmp.path().join("osrelease");
    fs::write(&osrel, "6.8.0-generic\n").unwrap();
    write_sysfs_pci(&sysfs, "0000_01_00.0", "0x030000", "0x10de");
    write_sysfs_pci(&sysfs, "0000_02_00.0", "0x030000", "0x1002");
    write_sysfs_render(&sysfs, "renderD128", "0x10de");
    write_sysfs_render(&sysfs, "renderD129", "0x1002");
    fs::create_dir_all(sysfs.join("class/kfd/kfd")).unwrap();

    let worker_dir = tmp.path().join("worker");
    fs::create_dir_all(&worker_dir).unwrap();
    let mut st = make_worker_state(&worker_dir, docker_addr, &format!("http://{server_addr}"));
    st.docker_host = "unix:///var/run/docker.sock".to_owned();
    st.gpu_sysfs_root = sysfs.clone();
    st.gpu_osrelease_path = osrel.clone();
    st.gpu_os_override = Some("Linux".to_owned());
    let state = Arc::new(st);

    // Run the real worker background loops and wait for the heartbeat to land.
    let handles = loops::spawn_background_loops(
        state.clone(),
        LoopConfig {
            heartbeat_interval: Duration::from_secs(60),
            guard_interval: Duration::from_secs(60),
            fence_interval: Duration::from_secs(60),
            initial_docker_available: true,
        },
    );
    let mut stored_info: Option<String> = None;
    for _ in 0..40 {
        stored_info = store
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT system_info FROM workers WHERE client_id = 'cid-gpu-box'",
                    [],
                    |row| row.get(0),
                )
            })
            .ok();
        if stored_info.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    state.request_shutdown();
    handles.shutdown(Duration::from_secs(5)).await;

    let si: Value = serde_json::from_str(&stored_info.expect("worker row stored")).unwrap();
    assert_eq!(si["gpu"]["available"], json!(true));
    assert_eq!(si["gpu"]["detected_by"], json!("sysfs"));
    assert_eq!(si["gpu"]["nvidia_toolkit"], json!(true));
    assert_eq!(si["gpu"]["default_runtime"], json!("runc"));
    assert_eq!(
        si["gpu"]["vendors"]["nvidia"],
        json!({"pci": 1, "render_nodes": ["/dev/dri/renderD128"]})
    );
    assert_eq!(
        si["gpu"]["vendors"]["amd"],
        json!({"pci": 1, "render_nodes": ["/dev/dri/renderD129"], "kfd": true})
    );

    let worker_id: i64 = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT id FROM workers WHERE client_id = 'cid-gpu-box'",
                [],
                |row| row.get(0),
            )
        })
        .unwrap();

    // Real server preflight accepts the worker's NVIDIA GPU + toolkit (no "check it yourself").
    let pf_resp = routers
        .ui
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/services/kryptex-ergo/preflight?worker_id={worker_id}"
            ))
            .header(header::AUTHORIZATION, format!("Bearer {TEST_ADMIN_KEY}"))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pf_resp.status(), StatusCode::OK);
    let pf_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(pf_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let findings = pf_body["findings"].as_array().unwrap();
    assert!(
        !findings.iter().any(|f| {
            let msg = f["message"].as_str().unwrap_or("");
            msg.contains("check it yourself")
                || msg.contains("check whether")
                || msg.contains("no NVIDIA GPU")
                || msg.contains("Container Toolkit is missing")
        }),
        "preflight must accept worker's conclusive NVIDIA GPU + toolkit: {pf_body}"
    );

    // Real server compose export accepts the worker's GPU report.
    let cmp_resp = routers
        .ui
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/compose/kryptex-ergo?arch=amd64&worker_id={worker_id}"
            ))
            .header(header::AUTHORIZATION, format!("Bearer {TEST_ADMIN_KEY}"))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cmp_resp.status(), StatusCode::OK);

    // Now send a heartbeat from a worker that conclusively has NO GPUs and verify
    // preflight refuses with will_earn_nothing instead of check_these.
    let empty_sysfs = tmp.path().join("sys-none");
    fs::create_dir_all(empty_sysfs.join("bus/pci/devices")).unwrap();
    let mut no_gpu_st =
        make_worker_state(&worker_dir, docker_addr, &format!("http://{server_addr}"));
    no_gpu_st.client_id = "cid-no-gpu-box".to_owned();
    no_gpu_st.docker_host = "unix:///var/run/docker.sock".to_owned();
    no_gpu_st.gpu_sysfs_root = empty_sysfs;
    no_gpu_st.gpu_osrelease_path = osrel;
    no_gpu_st.gpu_os_override = Some("Linux".to_owned());
    let no_gpu_state = Arc::new(no_gpu_st);
    assert_eq!(
        heartbeat::send_heartbeat(&no_gpu_state).await,
        HeartbeatOutcome::Enrolled
    );
    let no_gpu_id: i64 = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT id FROM workers WHERE client_id = 'cid-no-gpu-box'",
                [],
                |row| row.get(0),
            )
        })
        .unwrap();
    let pf_none = routers
        .ui
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/services/kryptex-ergo/preflight?worker_id={no_gpu_id}"
            ))
            .header(header::AUTHORIZATION, format!("Bearer {TEST_ADMIN_KEY}"))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pf_none.status(), StatusCode::OK);
    let pf_none_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(pf_none.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(pf_none_body["verdict"], json!("will_earn_nothing"));
    assert!(
        pf_none_body["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["verdict"] == "will_earn_nothing"
                && f["message"]
                    .as_str()
                    .unwrap_or("")
                    .contains("has no NVIDIA GPU")),
        "preflight must report conclusive missing NVIDIA GPU: {pf_none_body}"
    );

    server_handle.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// Part 2: LAN miners (Gap 2)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn miners_configured_advertises_miner_read_and_miners_in_heartbeat() {
    let tmp = tempfile::tempdir().unwrap();
    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let env = cashpilot_config::Env::from_pairs([
        ("CASHPILOT_DATA_DIR", tmp.path().to_str().unwrap()),
        ("CASHPILOT_API_KEY", TEST_FLEET_KEY),
        ("CASHPILOT_WORKER_NAME", "miner-box"),
        ("CASHPILOT_MINERS", "axeos://10.0.0.5,axeos://8.8.8.8"),
        ("CASHPILOT_EGRESS_DETECT", "off"),
        ("DOCKER_HOST", &format!("tcp://{docker_addr}")),
    ]);
    let (_, settings) = cashpilot_config::check::worker(&env, "miner-box");
    let bound = cashpilot_worker::bind(
        &env,
        settings.unwrap(),
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        0,
    )
    .await
    .unwrap();
    let state = bound.state();
    let payload = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    let features: Vec<&str> = payload["system_info"]["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        features.contains(&"miner_read"),
        "heartbeat must advertise miner_read when CASHPILOT_MINERS is set: {features:?}"
    );
    assert!(
        payload["system_info"]["miners"].is_object(),
        "heartbeat must include system_info.miners when CASHPILOT_MINERS is set"
    );
    assert_eq!(
        payload["system_info"]["miners"]["errors"],
        json!(["axeos://8.8.8.8: address not allowed"])
    );
    docker_handle.abort();
}

#[test]
fn miners_parse_targets_parsers_and_sanitize_match_3x() {
    use cashpilot_worker::miner_read;

    let (targets, errors) = miner_read::parse_targets(
        " axeos://192.168.1.50, cgminer://10.0.0.7:4028, axeos://[fd25::aa]:8080,\
         axeos://[::ffff:192.168.1.50]:80,cgminer://unit.local. ",
    );
    assert!(errors.is_empty());
    let summary: Vec<(&str, u16)> = targets.iter().map(|t| (t.host.as_str(), t.port)).collect();
    assert_eq!(
        summary,
        vec![
            ("192.168.1.50", 80),
            ("10.0.0.7", 4028),
            ("fd25::aa", 8080),
            ("unit.local.", 4028),
        ]
    );
    assert_eq!(targets[2].url, "axeos://[fd25::aa]:8080");

    // Malformed URLs never leak passwords; >64 entries rejected.
    for bad in [
        "192.168.1.50",
        "http://192.168.1.50",
        "axeos://name:fixture-secret@10.0.0.1",
        "axeos://10.0.0.1/",
        "axeos://10.0.0.1?",
        "axeos://10.0.0.1#",
        "axeos://10.0.0.1:0",
        "axeos://10.0.0.1:65536",
        "axeos://[fd00::1]junk:80",
        "axeos://unit.local..",
        "axeos://10.0.0.1\n:80",
        "axeos://10.0.\t0.1",
    ] {
        let (t, e) = miner_read::parse_targets(bad);
        assert!(t.is_empty(), "expected no targets for {bad:?}");
        assert!(!e.is_empty(), "expected error for {bad:?}");
        assert!(!e.join(" ").contains("fixture-secret"));
    }
    let too_many = vec!["axeos://10.0.0.1"; 65].join(",");
    let (t, e) = miner_read::parse_targets(&too_many);
    assert!(t.is_empty());
    assert_eq!(e, vec!["CASHPILOT_MINERS accepts up to 64 entries"]);

    // Out-of-scope literal addresses never become targets.
    for host in [
        "127.0.0.1",
        "0.0.0.0",
        "169.254.169.254",
        "100.64.1.1",
        "8.8.8.8",
        "224.0.0.1",
        "[::1]",
        "[fe80::1]",
        "[fd00:ec2::254]",
        "[::ffff:8.8.8.8]",
    ] {
        let raw = format!("axeos://{host}");
        let (t, e) = miner_read::parse_targets(&raw);
        assert!(t.is_empty());
        assert_eq!(e, vec![format!("{raw}: address not allowed")]);
    }

    // AxeOS parser (prefers 1m rate + active fallback pool).
    let axe_in = json!({
        "hashRate": 1000,
        "hashRate_1m": 950,
        "hashRate_1h": 900,
        "power": 17.5,
        "temp": 59.875,
        "vrTemp": 71.5,
        "bestDiff": 483000,
        "bestSessionDiff": "1.2M",
        "uptimeSeconds": 4,
        "version": "v2.12",
        "ASICModel": "BM1368",
        "stratumURL": "primary.example",
        "stratumPort": 3333,
        "isUsingFallbackStratum": 1,
        "fallbackStratumURL": "backup.example",
        "fallbackStratumPort": 4444,
        "fallbackStratumUser": "fixture"
    });
    let axe = miner_read::parse_axeos(axe_in.as_object().unwrap());
    assert_eq!(axe["hashrate_ghs"], json!(950));
    assert_eq!(axe["hashrate_avg_ghs"], json!(900));
    assert_eq!(axe["watts"], json!(17.5));
    assert_eq!(axe["best_session_diff"], json!(1_200_000.0));
    assert_eq!(axe["pool_url"], json!("stratum+tcp://backup.example:4444"));
    assert_eq!(axe["pool_user"], json!("fixture"));

    // CGMiner parser (Antminer + load-balanced pools).
    let cg_summary = json!({
        "SUMMARY": [{"GHS 5s": 110566.89, "GHS av": 111834.85, "Best Share": 12904207043_i64, "Elapsed": 50474}],
        "STATUS": [{"Description": "cgminer 4.11"}]
    });
    let cg_pools_lb = json!({
        "POOLS": [
            {"URL": "stratum+tcp://first.example:700", "Stratum Active": true, "User": "first"},
            {"URL": "stratum+tcp://second.example:700", "Stratum Active": true, "User": "second"}
        ]
    });
    let cg = miner_read::parse_cgminer(
        cg_summary.as_object().unwrap(),
        Some(cg_pools_lb.as_object().unwrap()),
    );
    assert_eq!(cg["hashrate_ghs"], json!(110566.89));
    assert_eq!(cg["pool_url"], Value::Null);
    assert_eq!(cg["pool_user"], Value::Null);

    // Sanitize drops private fields, enforces bounds, zeroes failed-read figures, caps at 64.
    let mut bad_row = json!({
        "target": "axeos://10.0.0.4",
        "protocol": "axeos",
        "ok": true,
        "read_at": "2026-11-25T12:00:00Z",
        "temp_c": 55,
        "ssid": "fixture-wifi",
        "watts": -5,
        "firmware": "bad\nversion",
        "pool_url": "stratum+tcp://POOL.example:4444/path?secret=fixture",
        "uptime_s": 0
    });
    let row = miner_read::sanitize_row(bad_row.as_object().unwrap()).unwrap();
    assert!(row.get("ssid").is_none());
    assert_eq!(row["watts"], Value::Null);
    assert_eq!(row["firmware"], Value::Null);
    assert_eq!(row["pool_url"], json!("stratum+tcp://pool.example:4444"));
    assert_eq!(row["uptime_s"], json!(0));

    bad_row["ok"] = json!(false);
    bad_row["error"] = json!("timed out");
    let failed = miner_read::sanitize_row(bad_row.as_object().unwrap()).unwrap();
    assert_eq!(failed["ok"], json!(false));
    assert_eq!(failed["error"], json!("timed out"));
    assert_eq!(failed["temp_c"], Value::Null);
}

#[tokio::test]
async fn miners_http_tcp_limits_redirects_dns_pinning_and_real_server_storage() {
    use cashpilot_worker::miner_read::{self, MinerReader};
    use std::net::IpAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // 1. Fake AxeOS HTTP server: normal, 401, 302 redirect, >256 KiB, invalid JSON, slow hang.
    let axe_app = Router::new().route(
        "/api/system/info",
        get(|| async {
            Json(json!({
                "hashRate_1m": 512.5,
                "power": 15.0,
                "temp": 60.0,
                "ASICModel": "BM1368",
                "version": "v2.12",
                "stratumURL": "pool.example",
                "stratumPort": 3333,
                "stratumUser": "worker1",
                "ssid": "must-never-appear"
            }))
        }),
    );
    let axe_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let axe_addr = axe_listener.local_addr().unwrap();
    let axe_handle = tokio::spawn(async move {
        let _ = axum::serve(axe_listener, axe_app).await;
    });

    let redir_app = Router::new().route(
        "/api/system/info",
        get(|| async {
            (
                StatusCode::FOUND,
                [(header::LOCATION, "http://169.254.169.254/latest/meta-data/")],
                "",
            )
        }),
    );
    let redir_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redir_addr = redir_listener.local_addr().unwrap();
    let redir_handle = tokio::spawn(async move {
        let _ = axum::serve(redir_listener, redir_app).await;
    });

    let huge_app = Router::new().route(
        "/api/system/info",
        get(|| async { "x".repeat(miner_read::MAX_BYTES + 1024) }),
    );
    let huge_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let huge_addr = huge_listener.local_addr().unwrap();
    let huge_handle = tokio::spawn(async move {
        let _ = axum::serve(huge_listener, huge_app).await;
    });

    let hang_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hang_addr = hang_listener.local_addr().unwrap();
    let hang_handle = tokio::spawn(async move {
        while let Ok((_sock, _)) = hang_listener.accept().await {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });

    // 2. Fake CGMiner TCP server (responds to summary and pools with NUL terminator).
    let cg_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cg_addr = cg_listener.local_addr().unwrap();
    let cg_handle = tokio::spawn(async move {
        while let Ok((mut sock, _)) = cg_listener.accept().await {
            let mut buf = [0u8; 256];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let resp = if req.contains("pools") {
                r#"{"POOLS":[{"URL":"stratum+tcp://solo.example:3333","Stratum Active":true,"User":"cguser"}]}"#
            } else {
                r#"{"SUMMARY":[{"GHS 5s":98000.0,"GHS av":97500.0,"Power":3100,"Temperature":68,"Elapsed":1200}],"STATUS":[{"Description":"cgminer 4.11"}]}"#
            };
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.write_all(b"\0").await;
        }
    });

    // Map private test IPs to our local test servers while keeping addr_allowed strict.
    let connect_override = Arc::new(move |ip: IpAddr, _port: u16| -> SocketAddr {
        match ip.to_string().as_str() {
            "10.0.0.10" => axe_addr,
            "10.0.0.11" => cg_addr,
            "10.0.0.12" => redir_addr,
            "10.0.0.13" => huge_addr,
            "10.0.0.14" => hang_addr,
            _ => hang_addr,
        }
    });

    let resolver: miner_read::MinerResolver = Arc::new(|host: &str, _port: u16| {
        let host = host.to_owned();
        Box::pin(async move {
            match host.as_str() {
                "mixed.local" => Ok(vec![
                    "10.0.0.10".parse().unwrap(),
                    "8.8.8.8".parse().unwrap(),
                ]),
                "alias.local" => Ok(vec!["10.0.0.10".parse().unwrap()]),
                _ => Err("nxdomain".to_owned()),
            }
        })
    });

    let reader = Arc::new(
        MinerReader::new()
            .unwrap()
            .with_connect_override(connect_override)
            .with_resolver(resolver)
            .with_timeouts(Duration::from_millis(250), Duration::from_millis(400)),
    );

    // Verify all limit/security cases directly.
    let (targets, errs) = miner_read::parse_targets(
        "axeos://alias.local,axeos://10.0.0.10,cgminer://10.0.0.11,axeos://10.0.0.12,axeos://10.0.0.13,axeos://10.0.0.14,axeos://mixed.local,axeos://8.8.8.8",
    );
    assert_eq!(errs, vec!["axeos://8.8.8.8: address not allowed"]);
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let snap = reader.read_all(&targets, rx).await;
    let devs = snap["devices"].as_array().unwrap();
    // alias.local and 10.0.0.10 deduplicate to 1 row; total 6 devices.
    assert_eq!(devs.len(), 6, "devices: {devs:?}");
    assert_eq!(devs[0]["target"], json!("axeos://alias.local"));
    assert_eq!(devs[0]["ok"], json!(true));
    assert_eq!(devs[0]["hashrate_ghs"], json!(512.5));
    assert!(devs[0].get("ssid").is_none());
    assert_eq!(devs[1]["target"], json!("cgminer://10.0.0.11"));
    assert_eq!(devs[1]["ok"], json!(true));
    assert_eq!(devs[1]["hashrate_ghs"], json!(98000.0));
    assert_eq!(
        devs[1]["pool_url"],
        json!("stratum+tcp://solo.example:3333")
    );
    assert_eq!(devs[2]["error"], json!("HTTP 302"));
    assert_eq!(devs[3]["error"], json!("too large"));
    assert_eq!(devs[4]["error"], json!("timed out"));
    assert_eq!(devs[5]["error"], json!("address not allowed"));

    // Now run the REAL worker background loops against a REAL cashpilot_server and prove:
    // 1) A slow/hanging miner never delays the heartbeat.
    // 2) The heartbeat's system_info.miners is stored by the real server.
    let server_dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(server_dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("fixture-secret-key-0123456789abcdef"),
        bearer: BearerKeys {
            readonly: None,
            admin: Some(Secret::new(TEST_ADMIN_KEY)),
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
    let ui_app = routers.ui.clone();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(
            server_listener,
            ui_app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let worker_dir = tempfile::tempdir().unwrap();
    let mut st = make_worker_state(
        worker_dir.path(),
        docker_addr,
        &format!("http://{server_addr}"),
    );
    st.client_id = "cid-miner-box".to_owned();
    st.miner_targets = targets;
    st.miner_errors = errs;
    st.miner_reader = reader;
    st.miner_interval = Duration::from_millis(100);
    let state = Arc::new(st);

    let started = std::time::Instant::now();
    let handles = loops::spawn_background_loops(
        state.clone(),
        LoopConfig {
            heartbeat_interval: Duration::from_millis(150),
            guard_interval: Duration::from_secs(60),
            fence_interval: Duration::from_secs(60),
            initial_docker_available: true,
        },
    );

    // Wait for a heartbeat that carries the completed miner snapshot in real SQLite.
    let mut stored_miners: Option<Value> = None;
    let mut first_hb_elapsed = None;
    for _ in 0..60 {
        if let Ok(raw) = store.with_connection(|conn| {
            conn.query_row(
                "SELECT system_info FROM workers WHERE client_id = 'cid-miner-box'",
                [],
                |row| row.get::<_, String>(0),
            )
        }) {
            if first_hb_elapsed.is_none() {
                first_hb_elapsed = Some(started.elapsed());
            }
            let si: Value = serde_json::from_str(&raw).unwrap();
            if si["miners"]["devices"]
                .as_array()
                .is_some_and(|d| d.len() == 6)
            {
                stored_miners = Some(si["miners"].clone());
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    state.request_shutdown();
    handles.shutdown(Duration::from_secs(5)).await;

    assert!(
        first_hb_elapsed.expect("heartbeat landed") < Duration::from_secs(2),
        "slow miner must never delay heartbeat"
    );
    let miners = stored_miners.expect("real server stored system_info.miners");
    assert_eq!(
        miners["errors"],
        json!(["axeos://8.8.8.8: address not allowed"])
    );
    assert_eq!(miners["devices"].as_array().unwrap().len(), 6);
    assert_eq!(miners["devices"][0]["hashrate_ghs"], json!(512.5));
    assert_eq!(miners["devices"][1]["hashrate_ghs"], json!(98000.0));

    axe_handle.abort();
    redir_handle.abort();
    huge_handle.abort();
    hang_handle.abort();
    cg_handle.abort();
    server_handle.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// Part 3: Activity sampling & probe mode (Gap 3)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn activity_feature_advertised_when_docker_ok_and_off_by_default() {
    let tmp = tempfile::tempdir().unwrap();
    let (docker_addr, docker_handle) = spawn_mock_docker(vec![], json!({})).await;
    let state = Arc::new(make_worker_state(tmp.path(), docker_addr, ""));
    let payload = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    let features: Vec<&str> = payload["system_info"]["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        features.contains(&"activity"),
        "heartbeat must advertise activity when docker_ok=true: {features:?}"
    );
    assert!(
        payload.get("activity").is_none(),
        "activity payload must be omitted when Activity is off"
    );
    docker_handle.abort();
}

#[test]
fn activity_procnet_parse_summarise_classify_and_diag_match_3x() {
    use cashpilot_worker::procnet::{self, NetContext};

    // hex_ip: IPv4 (192.168.1.10 in little-endian host order = 0A01A8C0), IPv4-mapped IPv6, pure IPv6.
    let v4_hex = if cfg!(target_endian = "little") {
        "0A01A8C0"
    } else {
        "C0A8010A"
    };
    assert_eq!(procnet::hex_ip(v4_hex).unwrap(), "192.168.1.10");
    let v4_pub_hex = if cfg!(target_endian = "little") {
        "096433C6"
    } else {
        "C6336409"
    };
    assert_eq!(procnet::hex_ip(v4_pub_hex).unwrap(), "198.51.100.9");
    let v4_lo_hex = if cfg!(target_endian = "little") {
        "0100007F"
    } else {
        "7F000001"
    };
    assert_eq!(procnet::hex_ip(v4_lo_hex).unwrap(), "127.0.0.1");

    // parse_sockets + summarise
    let tcp_text = format!(
        "  sl  local_address rem_address   st tx_queue rx_queue\n\
           0: 00000000:1F90 00000000:0000 0A 00000000:00000000\n\
           1: {v4_hex}:C000 {v4_pub_hex}:01BB 01 00000000:00000000\n\
           2: {v4_hex}:1F90 {v4_pub_hex}:D000 01 00000000:00000000\n\
           3: {v4_lo_hex}:C001 {v4_lo_hex}:0035 01 00000000:00000000\n\
           4: bad_line\n"
    );
    let (socks, bad) = procnet::parse_sockets(&tcp_text, "tcp");
    assert_eq!(bad, 1);
    assert_eq!(socks.len(), 4);
    let summary = procnet::summarise(&[socks], 40, 20);
    assert_eq!(summary["listen_ports"], json!([8080]));
    assert_eq!(summary["est_max"], json!(2));
    assert_eq!(summary["remotes_total"], json!(2));
    assert_eq!(
        summary["out"],
        json!([["tcp", "198.51.100.9", 443, 1, {"est": 1}]])
    );
    assert_eq!(summary["in"], json!([["198.51.100.9", 8080, 1]]));

    // parse_snmp + snmp6 UDP addition
    let snmp_text = "Tcp: RtoAlgorithm RtoMin RtoMax MaxConn ActiveOpens PassiveOpens AttemptFails EstabResets CurrEstab\n\
                     Tcp: 1 200 120000 -1 100 5 2 1 3\n\
                     Udp: InDatagrams NoPorts InErrors OutDatagrams\n\
                     Udp: 10 0 0 20\n";
    let snmp6_text = "Udp6InDatagrams 7\nUdp6OutDatagrams 13\n";
    let snmp = procnet::parse_snmp(snmp_text, Some(snmp6_text)).unwrap();
    assert_eq!(snmp["tcp"]["ActiveOpens"], json!(100));
    assert_eq!(snmp["udp"]["InDatagrams"], json!(17));
    assert_eq!(snmp["udp"]["OutDatagrams"], json!(33));

    // classify precedence
    let ctx = NetContext {
        gateways: vec!["172.18.0.1".to_owned()],
        dns: vec!["1.1.1.1".to_owned()],
        subnets: vec![
            ("172.18.0.5/16".to_owned(), "bridge".to_owned()),
            ("192.168.50.5/24".to_owned(), "macvlan".to_owned()),
        ],
        peers: Some(vec!["172.18.0.5".to_owned(), "172.18.0.6".to_owned()]),
    };
    assert_eq!(
        procnet::classify("127.0.0.11", Some(53), Some(&ctx)),
        "infra"
    );
    assert_eq!(
        procnet::classify("169.254.169.254", Some(80), Some(&ctx)),
        "metadata"
    );
    assert_eq!(
        procnet::classify("192.168.1.1", Some(53), Some(&ctx)),
        "infra"
    );
    assert_eq!(
        procnet::classify("172.18.0.1", Some(8080), Some(&ctx)),
        "docker_host"
    );
    assert_eq!(
        procnet::classify("172.18.0.6", Some(443), Some(&ctx)),
        "peer"
    );
    assert_eq!(
        procnet::classify("172.18.0.99", Some(443), Some(&ctx)),
        "docker_peer"
    );
    assert_eq!(
        procnet::classify("192.168.50.20", Some(22), Some(&ctx)),
        "lan"
    );
    assert_eq!(
        procnet::classify("100.64.0.5", Some(443), Some(&ctx)),
        "tailnet"
    );
    assert_eq!(
        procnet::classify("169.254.1.2", Some(80), Some(&ctx)),
        "link_local"
    );
    assert_eq!(
        procnet::classify("224.0.0.251", Some(5353), Some(&ctx)),
        "multicast"
    );
    assert_eq!(
        procnet::classify("198.51.100.9", Some(443), Some(&ctx)),
        "public"
    );

    // Synthetic netlink sock_diag message with INET_DIAG_CGROUP_ID + NLMSG_DONE (NLM_F_DUMP_INTR).
    let mut msg = Vec::new();
    let rta_len: u16 = 12;
    let body_len = 72 + 12;
    let nl_len = (16 + body_len) as u32;
    msg.extend_from_slice(&nl_len.to_ne_bytes());
    msg.extend_from_slice(&procnet::SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    msg.extend_from_slice(&0u16.to_ne_bytes());
    msg.extend_from_slice(&1u32.to_ne_bytes());
    msg.extend_from_slice(&0u32.to_ne_bytes());
    let mut diag_body = vec![0u8; 72];
    diag_body[0] = procnet::AF_INET_NUM;
    diag_body[1] = 1; // TCP_ESTABLISHED
    diag_body[4..6].copy_from_slice(&40000u16.to_be_bytes());
    diag_body[6..8].copy_from_slice(&443u16.to_be_bytes());
    diag_body[8..12].copy_from_slice(&[10, 0, 0, 2]);
    diag_body[24..28].copy_from_slice(&[198, 51, 100, 9]);
    msg.extend_from_slice(&diag_body);
    msg.extend_from_slice(&rta_len.to_ne_bytes());
    msg.extend_from_slice(&procnet::INET_DIAG_CGROUP_ID.to_ne_bytes());
    msg.extend_from_slice(&4242u64.to_ne_bytes());
    // NLMSG_DONE with NLM_F_DUMP_INTR
    msg.extend_from_slice(&20u32.to_ne_bytes());
    msg.extend_from_slice(&procnet::NLMSG_DONE.to_ne_bytes());
    msg.extend_from_slice(&procnet::NLM_F_DUMP_INTR.to_ne_bytes());
    msg.extend_from_slice(&1u32.to_ne_bytes());
    msg.extend_from_slice(&0u32.to_ne_bytes());
    msg.extend_from_slice(&0i32.to_ne_bytes());

    let (parsed, done, err, interrupted) = procnet::parse_diag(&msg, "tcp");
    assert!(done);
    assert_eq!(err, 0);
    assert!(interrupted);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].rip, "198.51.100.9");
    assert_eq!(parsed[0].rport, 443);
    assert_eq!(parsed[0].cgroup, Some(4242));

    // cgroup_ids: v1 (no cgroup.controllers) vs v2 with container dir.
    let tmp = tempfile::tempdir().unwrap();
    let (_, reason_v1) = procnet::cgroup_ids(&"a".repeat(64), tmp.path(), 6, 5000);
    assert_eq!(reason_v1, "cgroup_v1");
    fs::write(tmp.path().join("cgroup.controllers"), "cpu memory\n").unwrap();
    let cid = "a".repeat(64);
    fs::create_dir_all(tmp.path().join(format!("system.slice/docker-{cid}.scope"))).unwrap();
    let (ids, reason_ok) = procnet::cgroup_ids(&cid, tmp.path(), 6, 5000);
    // A cgroup is found by its inode, which only Unix has.
    if cfg!(unix) {
        assert_eq!(reason_ok, "");
        assert_eq!(ids.len(), 1);
    } else {
        assert_eq!(reason_ok, "cgroup_missing");
        assert!(ids.is_empty());
    }
}

#[test]
fn activity_probe_rights_sweep_safety_reply_machine_and_socket_policy() {
    use cashpilot_socket_policy::{Profile, policy};
    use cashpilot_worker::activity;

    // 1. Probe container gets exact 3.x least-privilege floor, not one right more.
    let cid = "worker-one";
    let owner = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    let body = activity::probe_create_body("sha256:workerimg", owner, cid, false);
    assert_eq!(body["User"], json!("65534:65534"));
    assert_eq!(
        body["Entrypoint"],
        json!(["/app/cashpilot-worker", "activity-probe"])
    );
    assert_eq!(
        body["HostConfig"]["NetworkMode"],
        json!(format!("container:{owner}"))
    );
    assert_eq!(body["HostConfig"]["ReadonlyRootfs"], json!(true));
    assert_eq!(body["HostConfig"]["CapDrop"], json!(["ALL"]));
    assert!(body["HostConfig"].get("CapAdd").is_none());
    assert_eq!(
        body["HostConfig"]["SecurityOpt"],
        json!(["no-new-privileges:true"])
    );
    assert_eq!(body["HostConfig"]["Privileged"], json!(false));
    assert_eq!(body["HostConfig"]["PidsLimit"], json!(32));
    assert_eq!(body["HostConfig"]["Memory"], json!(48 * 1024 * 1024));
    assert_eq!(body["HostConfig"]["Tmpfs"], json!({"/data": "size=64k"}));
    assert_eq!(
        body["HostConfig"]["LogConfig"],
        json!({"Type": "json-file", "Config": {"max-size": "1m"}})
    );
    assert!(body["HostConfig"].get("CgroupnsMode").is_none());
    assert_eq!(
        body["Labels"][activity::PROBE_LABEL],
        json!(activity::PROBE_KIND)
    );
    assert_eq!(body["Labels"][activity::WORKER_LABEL], json!(cid));

    let host_body = activity::probe_create_body("sha256:workerimg", owner, cid, true);
    assert_eq!(host_body["HostConfig"]["NetworkMode"], json!("host"));
    assert_eq!(host_body["HostConfig"]["CgroupnsMode"], json!("host"));

    // 2. Socket proxy policy allows every Activity probe API call and keeps host_cgroupns off.
    let pol = policy(Profile::Default).unwrap();
    for required in [
        "allow_privileged: false",
        "allow_host_network: true",
        "allow_host_cgroupns: false",
        "require_no_new_privileges: true",
        "allow_force: true",
        "allow_remove_volumes: true",
        r#"{match: {method: POST, path: "/containers/create"}, action: allow}"#,
        r#"{match: {method: POST, path: "/containers/*/start"}, action: allow}"#,
        r#"{match: {method: POST, path: "/containers/*/wait"}, action: allow}"#,
        r#"{match: {method: GET, path: "/containers/*/logs"}, action: allow}"#,
        r#"{match: {method: DELETE, path: "/containers/*"}, action: allow}"#,
    ] {
        assert!(pol.contains(required), "socket policy missing {required:?}");
    }

    // 3. Sweep safety: only containers with BOTH label and cashpilot-activity-probe- name prefix.
    let now = 2_000_000_000.0;
    let our_running = json!({
        "Name": "/cashpilot-activity-probe-12345678-aaaaaaaaaaaa",
        "Config": {"Labels": {"cashpilot.probe": "activity", "cashpilot.probe.worker": cid}},
        "State": {"Status": "running"}
    });
    assert!(activity::is_removable_probe(&our_running, cid, now));

    let legacy_3x_exited = json!({
        "Name": "/cashpilot-activity-probe-00000000-bbbbbbbbbbbb",
        "Config": {"Labels": {"cashpilot.probe": "activity"}},
        "State": {"Status": "exited"}
    });
    assert!(activity::is_removable_probe(&legacy_3x_exited, cid, now));

    let wrong_name = json!({
        "Name": "/cashpilot-honeygain",
        "Config": {"Labels": {"cashpilot.probe": "activity", "cashpilot.probe.worker": cid}},
        "State": {"Status": "exited"}
    });
    assert!(!activity::is_removable_probe(&wrong_name, cid, now));

    let wrong_label = json!({
        "Name": "/cashpilot-activity-probe-12345678-cccccccccccc",
        "Config": {"Labels": {}},
        "State": {"Status": "exited"}
    });
    assert!(!activity::is_removable_probe(&wrong_label, cid, now));

    let other_worker_running = json!({
        "Name": "/cashpilot-activity-probe-deadbeef-dddddddddddd",
        "Config": {"Labels": {"cashpilot.probe": "activity", "cashpilot.probe.worker": "other-worker"}},
        "State": {"Status": "running"}
    });
    assert!(!activity::is_removable_probe(
        &other_worker_running,
        cid,
        now
    ));

    // 4. Reply state machine: stored:false retries, 3 missing replies disable.
    let docker = DockerClient::new(DockerEndpoint::Tcp {
        host: "127.0.0.1".to_owned(),
        port: 9,
    });
    let state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: "w".to_owned(),
            worker_url: String::new(),
        },
        docker,
    );
    assert!(!state.activity.is_enabled());
    activity::apply_activity_reply(&state, &json!({"activity": {"enabled": true}}), None);
    assert!(state.activity.is_enabled());
    {
        let mut st = state.activity.state.lock().unwrap();
        st.seq = 1;
        st.pending = Some(json!({"v": 1, "window_end": 300, "samples": []}));
    }
    // Server did not store it -> pending stays for retry.
    activity::apply_activity_reply(
        &state,
        &json!({"activity": {"enabled": true, "stored": false}}),
        Some(1),
    );
    assert!(state.activity.pending_for_heartbeat().1.is_some());
    // Server stored it -> pending cleared.
    activity::apply_activity_reply(
        &state,
        &json!({"activity": {"enabled": true, "stored": true}}),
        Some(1),
    );
    assert!(state.activity.pending_for_heartbeat().1.is_none());
    // Missing key twice -> still enabled; third time -> disabled.
    activity::apply_activity_reply(&state, &json!({}), None);
    assert!(state.activity.is_enabled());
    activity::apply_activity_reply(&state, &json!({}), None);
    assert!(state.activity.is_enabled());
    activity::apply_activity_reply(&state, &json!({}), None);
    assert!(!state.activity.is_enabled());
}

#[tokio::test]
async fn activity_real_worker_loops_to_real_server_end_to_end() {
    use axum::extract::{Path as AxPath, Query};
    use axum::routing::{delete, post};
    use std::collections::HashMap;
    use std::sync::Mutex;

    // Fake Docker API tracking probes, legacy 3.x leftovers, and one running earner.
    #[derive(Default)]
    struct FakeActivityDocker {
        containers: HashMap<String, Value>,
        created_probes: Vec<String>,
        removed: Vec<String>,
    }
    let earner_id = "e".repeat(64);
    let legacy_id = "f".repeat(64);
    let self_id = "9".repeat(64);
    let mut init = FakeActivityDocker::default();
    init.containers.insert(
        "cashpilot-worker".to_owned(),
        json!({
            "Id": self_id,
            "Name": "/cashpilot-worker",
            "Image": "sha256:worker-image",
            "Config": {"Labels": {}},
            "HostConfig": {"NetworkMode": "bridge", "Runtime": "runc"},
            "State": {"Status": "running"}
        }),
    );
    init.containers.insert(
        "cashpilot-honeygain".to_owned(),
        json!({
            "Id": earner_id,
            "Name": "/cashpilot-honeygain",
            "Image": "honeygain/honeygain:latest",
            "Config": {"Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}},
            "HostConfig": {"NetworkMode": "bridge", "Runtime": "runc"},
            "NetworkSettings": {"Networks": {"cp": {"NetworkID": "net1", "Gateway": "172.18.0.1", "IPAddress": "172.18.0.5", "IPPrefixLen": 16}}},
            "State": {"Status": "running"}
        }),
    );
    init.containers.insert(
        legacy_id.clone(),
        json!({
            "Id": legacy_id,
            "Name": "/cashpilot-activity-probe-old3x-111111111111",
            "Config": {"Labels": {"cashpilot.probe": "activity"}},
            "State": {"Status": "exited"}
        }),
    );
    let fake = Arc::new(Mutex::new(init));

    let f_list = fake.clone();
    let f_insp = fake.clone();
    let f_create = fake.clone();
    let f_del = fake.clone();
    let probe_stdout = json!({
        "v": 1,
        "netns": "net:[4026532000]",
        "snmp_start": null,
        "snmp_end": {
            "tcp": {"ActiveOpens": 120, "PassiveOpens": 2, "AttemptFails": 1, "EstabResets": 0, "CurrEstab": 2},
            "udp": {"InDatagrams": 10, "OutDatagrams": 15}
        },
        "summary": {
            "est_max": 2,
            "syn_sent_max": 0,
            "udp_bound": 0,
            "listen_ports": [],
            "remotes_total": 1,
            "truncated": false,
            "out": [["tcp", "198.51.100.9", 443, 5, {"est": 5}]],
            "in": []
        },
        "files": {"tcp": true},
        "malformed": 0,
        "snapshots": 5
    })
    .to_string();
    let probe_logs_frame = {
        let mut frame = vec![1u8, 0, 0, 0];
        frame.extend_from_slice(&(probe_stdout.len() as u32).to_be_bytes());
        frame.extend_from_slice(probe_stdout.as_bytes());
        frame
    };

    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/info",
            get(|| async {
                Json(json!({
                    "DefaultRuntime": "runc",
                    "Runtimes": {"runc": {"path": "runc"}}
                }))
            }),
        )
        .route(
            "/containers/json",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let f = f_list.clone();
                async move {
                    let guard = f.lock().unwrap();
                    let filter_probe = q
                        .get("filters")
                        .is_some_and(|s| s.contains("cashpilot.probe=activity"));
                    let list: Vec<Value> = guard
                        .containers
                        .values()
                        .filter(|c| {
                            if filter_probe {
                                c.pointer("/Config/Labels/cashpilot.probe")
                                    == Some(&json!("activity"))
                            } else {
                                true
                            }
                        })
                        .map(|c| {
                            json!({
                                "Id": c["Id"],
                                "Names": [c["Name"]],
                                "Image": c.get("Image").cloned().unwrap_or(json!("img")),
                                "Labels": c.pointer("/Config/Labels").cloned().unwrap_or(json!({})),
                                "State": c.pointer("/State/Status").cloned().unwrap_or(json!("running")),
                                "Status": "Up 1 minute"
                            })
                        })
                        .collect();
                    Json(list)
                }
            }),
        )
        .route(
            "/containers/{id}/json",
            get(move |AxPath(id): AxPath<String>| {
                let f = f_insp.clone();
                async move {
                    let guard = f.lock().unwrap();
                    if let Some(c) = guard.containers.get(&id).or_else(|| {
                        guard.containers.values().find(|c| {
                            c["Id"].as_str() == Some(id.as_str())
                                || c["Name"].as_str().map(|n| n.trim_start_matches('/'))
                                    == Some(id.as_str())
                        })
                    }) {
                        (StatusCode::OK, Json(c.clone()))
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({"message": "not found"})))
                    }
                }
            }),
        )
        .route(
            "/containers/create",
            post(
                move |Query(q): Query<HashMap<String, String>>, Json(body): Json<Value>| {
                    let f = f_create.clone();
                    async move {
                        let name = q.get("name").cloned().unwrap_or_else(|| "probe".to_owned());
                        let mut guard = f.lock().unwrap();
                        let pid = format!("probe-{:04}", guard.created_probes.len() + 1);
                        guard.created_probes.push(name.clone());
                        guard.containers.insert(
                            pid.clone(),
                            json!({
                                "Id": pid,
                                "Name": format!("/{name}"),
                                "Config": {"Labels": body["Labels"]},
                                "State": {"Status": "exited"}
                            }),
                        );
                        (StatusCode::CREATED, Json(json!({"Id": pid})))
                    }
                },
            ),
        )
        .route(
            "/containers/{id}/start",
            post(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/containers/{id}/wait",
            post(|| async { Json(json!({"StatusCode": 0})) }),
        )
        .route(
            "/containers/{id}/logs",
            get(move || {
                let bytes = probe_logs_frame.clone();
                async move { bytes }
            }),
        )
        .route(
            "/containers/{id}",
            delete(move |AxPath(id): AxPath<String>| {
                let f = f_del.clone();
                async move {
                    let mut guard = f.lock().unwrap();
                    guard.removed.push(id.clone());
                    guard.containers.retain(|k, v| {
                        k != &id
                            && v["Id"].as_str() != Some(id.as_str())
                            && v["Name"].as_str().map(|n| n.trim_start_matches('/'))
                                != Some(id.as_str())
                    });
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/networks/{id}",
            get(|| async { Json(json!({"Driver": "bridge", "Containers": {}})) }),
        );

    let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = docker_listener.local_addr().unwrap();
    let docker_handle = tokio::spawn(async move {
        let _ = axum::serve(docker_listener, docker_app).await;
    });

    // Real cashpilot_server with real SQLite ServerStore.
    let server_dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(server_dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("fixture-secret-key-0123456789abcdef"),
        bearer: BearerKeys {
            readonly: None,
            admin: Some(Secret::new(TEST_ADMIN_KEY)),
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
    let ui_app = routers.ui.clone();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(
            server_listener,
            ui_app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let worker_dir = tempfile::tempdir().unwrap();
    let mut st = make_worker_state(
        worker_dir.path(),
        docker_addr,
        &format!("http://{server_addr}"),
    );
    st.client_id = "cid-activity-box".to_owned();
    st.hostname = "cashpilot-worker".to_owned();
    st.activity.interval_override = Some(Duration::from_millis(80));
    *st.status_cache.lock().unwrap() = Some((
        std::time::Instant::now(),
        vec![json!({"name": "cashpilot-honeygain", "status": "running"})],
    ));
    let state = Arc::new(st);

    let handles = loops::spawn_background_loops(
        state.clone(),
        LoopConfig {
            heartbeat_interval: Duration::from_millis(120),
            guard_interval: Duration::from_secs(60),
            fence_interval: Duration::from_secs(60),
            initial_docker_available: true,
        },
    );

    // Phase 1: Wait for worker registration while Activity is OFF.
    let mut wid: Option<i64> = None;
    for _ in 0..40 {
        wid = store
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT id FROM workers WHERE client_id = 'cid-activity-box'",
                    [],
                    |r| r.get(0),
                )
            })
            .ok();
        if wid.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let wid = wid.expect("worker registered in server DB");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Legacy 3.x probe must have been swept, and ZERO new probes started while Activity is OFF.
    {
        let guard = fake.lock().unwrap();
        assert!(
            guard.removed.contains(&legacy_id),
            "legacy 3.x probe must be swept at startup: {:?}",
            guard.removed
        );
        assert!(
            guard.created_probes.is_empty(),
            "no probe may run while Activity is off: {:?}",
            guard.created_probes
        );
    }

    // Phase 2: Owner switches Activity ON for this worker in the real server DB.
    store
        .with_connection_mut(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO config (key, value) VALUES (?1, '1')",
                [format!("worker_{wid}_activity")],
            )
        })
        .unwrap();

    // Wait for real worker loops to probe, send activity in heartbeat, and real server to store it.
    let mut stored_samples: i64 = 0;
    for _ in 0..60 {
        stored_samples = store
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM activity_samples WHERE worker_id = ?1 AND container = 'cashpilot-honeygain'",
                    [wid],
                    |r| r.get(0),
                )
            })
            .unwrap_or(0);
        if stored_samples > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        stored_samples > 0,
        "real server must store activity_samples sent by real worker loops"
    );

    // Phase 3: Owner switches Activity OFF; worker turns off and cleanly shuts down with 0 probes left.
    store
        .with_connection_mut(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO config (key, value) VALUES (?1, '0')",
                [format!("worker_{wid}_activity")],
            )
        })
        .unwrap();
    for _ in 0..40 {
        if !state.activity.is_enabled() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!state.activity.is_enabled());

    state.request_shutdown();
    handles.shutdown(Duration::from_secs(5)).await;

    // Zero probe containers remain on the fake Docker host after shutdown.
    let remaining_probes: Vec<String> = fake
        .lock()
        .unwrap()
        .containers
        .values()
        .filter(|c| c.pointer("/Config/Labels/cashpilot.probe") == Some(&json!("activity")))
        .filter_map(|c| c["Name"].as_str().map(ToOwned::to_owned))
        .collect();
    assert!(
        remaining_probes.is_empty(),
        "no activity probe may survive shutdown: {remaining_probes:?}"
    );

    server_handle.abort();
    docker_handle.abort();
}
