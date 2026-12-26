//! Regression tests for worker runtime selection, shared image pulls, and log redaction.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{Request, StatusCode, header},
    response::IntoResponse,
    routing::{delete, get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{WorkerAuthConfig, WorkerState, build_worker_router_with_state};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

const BITPING_IMAGE: &str = "bitping/bitpingd:26.10.9-1@sha256:2fe266df07a8c9044ec2461381a9b14dd4f382d1ea5e429da2b19ce532798f83";

struct FakeDocker {
    runtimes: Value,
    fail_info: bool,
    images: BTreeMap<String, Value>,
    containers: BTreeMap<String, Value>,
    create_bodies: HashMap<String, Value>,
    pull_delay: Option<Duration>,
    pull_release: Option<Arc<tokio::sync::Notify>>,
    pull_adds_image: Option<(String, Value)>,
    pull_count: usize,
    next_id: u64,
}

impl FakeDocker {
    fn new(runtimes: Value) -> Self {
        let mut images = BTreeMap::new();
        images.insert(
            "honeygain/honeygain:latest".into(),
            json!({
                "Id": "sha256:1111111111111111111111111111111111111111111111111111111111111111",
                "Config": {"Entrypoint": ["/app/honeygain"], "Cmd": ["-tou-accept"], "User": "1000"}
            }),
        );
        images.insert(
            BITPING_IMAGE.into(),
            json!({
                "Id": "sha256:2222222222222222222222222222222222222222222222222222222222222222",
                "Config": {"Entrypoint": ["/app/bitpingd"], "Cmd": []}
            }),
        );
        Self {
            runtimes,
            fail_info: false,
            images,
            containers: BTreeMap::new(),
            create_bodies: HashMap::new(),
            pull_delay: None,
            pull_release: None,
            pull_adds_image: None,
            pull_count: 0,
            next_id: 0,
        }
    }

    fn find_id(&self, id_or_name: &str) -> Option<String> {
        if self.containers.contains_key(id_or_name) {
            return Some(id_or_name.to_owned());
        }
        let target = format!("/{}", id_or_name.trim_start_matches('/'));
        self.containers
            .iter()
            .find(|(_, c)| c.get("Name").and_then(Value::as_str) == Some(target.as_str()))
            .map(|(k, _)| k.clone())
    }
}

async fn spawn_fake_docker(
    st: Arc<Mutex<FakeDocker>>,
) -> (DockerClient, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/version",
            get(|| async {
                Json(json!({
                    "Platform": {"Name": "Docker Engine - Community"},
                    "Components": [{"Name": "Engine", "Version": "27.0.0"}]
                }))
            }),
        )
        .route(
            "/info",
            get(|State(st): State<Arc<Mutex<FakeDocker>>>| async move {
                let g = st.lock().unwrap();
                if g.fail_info {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"message": "daemon down"})),
                    )
                        .into_response();
                }
                Json(json!({
                    "Runtimes": g.runtimes,
                    "DefaultRuntime": "runc"
                }))
                .into_response()
            }),
        )
        .route(
            "/images/create",
            post(|State(st): State<Arc<Mutex<FakeDocker>>>| async move {
                let (delay, release) = {
                    let mut g = st.lock().unwrap();
                    g.pull_count += 1;
                    (g.pull_delay, g.pull_release.clone())
                };
                if let Some(d) = delay {
                    tokio::time::sleep(d).await;
                }
                if let Some(notify) = release {
                    notify.notified().await;
                }
                {
                    let mut g = st.lock().unwrap();
                    if let Some((img, spec)) = g.pull_adds_image.clone() {
                        g.images.insert(img, spec);
                    }
                }
                (StatusCode::OK, "{\"status\":\"Pull complete\"}\n")
            }),
        )
        .route(
            "/images/{*rest}",
            get(
                |State(st): State<Arc<Mutex<FakeDocker>>>, Path(rest): Path<String>| async move {
                    let g = st.lock().unwrap();
                    let img = rest.strip_suffix("/json").unwrap_or(&rest);
                    match g.images.get(img) {
                        Some(v) => (StatusCode::OK, Json(v.clone())).into_response(),
                        None => (
                            StatusCode::NOT_FOUND,
                            Json(json!({"message": format!("No such image: {img}")})),
                        )
                            .into_response(),
                    }
                },
            ),
        )
        .route(
            "/containers/json",
            get(|State(st): State<Arc<Mutex<FakeDocker>>>| async move {
                let g = st.lock().unwrap();
                let list: Vec<Value> = g.containers.values().cloned().collect();
                Json(list)
            }),
        )
        .route(
            "/containers/create",
            post(
                |State(st): State<Arc<Mutex<FakeDocker>>>,
                 Query(q): Query<HashMap<String, String>>,
                 Json(body): Json<Value>| async move {
                    let mut g = st.lock().unwrap();
                    let name = q.get("name").cloned().unwrap_or_else(|| "unnamed".into());
                    g.next_id += 1;
                    let id = format!("cid-{}", g.next_id);
                    let img_ref = body
                        .get("Image")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let img_id = g
                        .images
                        .get(&img_ref)
                        .and_then(|v| v.get("Id"))
                        .and_then(Value::as_str)
                        .unwrap_or("sha256:unknown")
                        .to_owned();
                    let labels = body.get("Labels").cloned().unwrap_or_else(|| json!({}));
                    let rec = json!({
                        "Id": id,
                        "Name": format!("/{name}"),
                        "Names": [format!("/{name}")],
                        "Image": img_id,
                        "State": {"Status": "created", "Running": false, "Paused": false, "Restarting": false, "ExitCode": 0, "Error": ""},
                        "RestartCount": 0,
                        "Config": {
                            "Image": img_ref,
                            "Env": body.get("Env").cloned().unwrap_or(json!([])),
                            "Labels": labels,
                        },
                        "Labels": labels,
                        "HostConfig": body.get("HostConfig").cloned().unwrap_or(json!({})),
                        "Mounts": [],
                    });
                    g.create_bodies.insert(name, body);
                    g.containers.insert(id.clone(), rec);
                    (StatusCode::CREATED, Json(json!({"Id": id}))).into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/json",
            get(
                |State(st): State<Arc<Mutex<FakeDocker>>>, Path(id): Path<String>| async move {
                    let g = st.lock().unwrap();
                    match g.find_id(&id).and_then(|k| g.containers.get(&k).cloned()) {
                        Some(v) => (StatusCode::OK, Json(v)).into_response(),
                        None => (
                            StatusCode::NOT_FOUND,
                            Json(json!({"message": "No such container"})),
                        )
                            .into_response(),
                    }
                },
            ),
        )
        .route(
            "/containers/{id}/start",
            post(
                |State(st): State<Arc<Mutex<FakeDocker>>>, Path(id): Path<String>| async move {
                    let mut g = st.lock().unwrap();
                    if let Some(real) = g.find_id(&id)
                        && let Some(c) = g.containers.get_mut(&real)
                    {
                        c["State"]["Status"] = json!("running");
                        c["State"]["Running"] = json!(true);
                    }
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .route(
            "/containers/{id}/stop",
            post(
                |State(st): State<Arc<Mutex<FakeDocker>>>, Path(id): Path<String>| async move {
                    let mut g = st.lock().unwrap();
                    if let Some(real) = g.find_id(&id)
                        && let Some(c) = g.containers.get_mut(&real)
                    {
                        c["State"]["Status"] = json!("exited");
                        c["State"]["Running"] = json!(false);
                    }
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .route(
            "/containers/{id}",
            delete(
                |State(st): State<Arc<Mutex<FakeDocker>>>, Path(id): Path<String>| async move {
                    let mut g = st.lock().unwrap();
                    if let Some(real) = g.find_id(&id) {
                        g.containers.remove(&real);
                    }
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(st);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = DockerClient::new(DockerEndpoint::Tcp {
        host: addr.ip().to_string(),
        port: addr.port(),
    });
    (client, handle)
}

fn make_worker_state(docker: DockerClient, data_dir: &std::path::Path) -> Arc<WorkerState> {
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new("worker-own-key-test")),
        fleet_key: Some(Secret::new("fleet-shared-key-test")),
        key_pending: false,
        worker_name: "test-worker".into(),
        worker_url: "http://127.0.0.1:8081".into(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = data_dir.to_path_buf();
    state.client_id = "test-worker-id".into();
    state.isolation_env = "off".into();
    state.settle_poll_interval = Duration::from_millis(20);
    state.settle_grace = Duration::from_millis(200);
    state.restart_look_step = Duration::from_millis(10);
    state.start_settle_timeout = Duration::from_millis(400);
    Arc::new(state)
}

async fn post_json(router: &Router, path: &str, body: Value) -> (StatusCode, Value) {
    let resp = router
        .clone()
        .oneshot(
            Request::post(path)
                .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, json)
}

#[tokio::test]
async fn gvisor_picks_hostnet_over_plain_runsc() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDocker::new(json!({
        "runc": {"path": "runc"},
        "runsc": {"path": "/usr/bin/runsc"},
        "runsc-hostnet": {"path": "/usr/bin/runsc", "runtimeArgs": ["--network=host"]}
    }))));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));

    let (status, body) = post_json(
        &router,
        "/api/containers/honeygain/deploy",
        json!({
            "image": "honeygain/honeygain:latest",
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let created = docker_state
        .lock()
        .unwrap()
        .create_bodies
        .get("cashpilot-honeygain")
        .cloned()
        .unwrap();
    assert_eq!(created["HostConfig"]["Runtime"], "runsc-hostnet");
    handle.abort();
}

#[tokio::test]
async fn gvisor_refuses_plain_runsc_only() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDocker::new(json!({
        "runc": {"path": "runc"},
        "runsc": {"path": "/usr/bin/runsc"}
    }))));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));

    let (status, body) = post_json(
        &router,
        "/api/containers/honeygain/deploy",
        json!({
            "image": "honeygain/honeygain:latest",
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body={body}");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("runsc-hostnet") && detail.contains("Honeygain"),
        "expected err.layers.no_gvisor for Honeygain, got: {detail}"
    );
    handle.abort();
}

#[tokio::test]
async fn gvisor_prefers_non_raw_when_not_needed_and_picks_raw_when_needed() {
    let tmp = tempfile::tempdir().unwrap();
    // Name the raw runtime so it sorts alphabetically BEFORE the non-raw runtime.
    let docker_state = Arc::new(Mutex::new(FakeDocker::new(json!({
        "runc": {"path": "runc"},
        "runsc-a-raw": {"path": "/usr/bin/runsc", "runtimeArgs": ["--network=host", "--net-raw"]},
        "runsc-z-hostnet": {"path": "/usr/bin/runsc", "runtimeArgs": ["--network=host"]}
    }))));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));

    let (status, body) = post_json(
        &router,
        "/api/containers/honeygain/deploy",
        json!({
            "image": "honeygain/honeygain:latest",
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let created_hg = docker_state
        .lock()
        .unwrap()
        .create_bodies
        .get("cashpilot-honeygain")
        .cloned()
        .unwrap();
    assert_eq!(created_hg["HostConfig"]["Runtime"], "runsc-z-hostnet");

    let (status, body) = post_json(
        &router,
        "/api/containers/bitping/deploy",
        json!({
            "image": BITPING_IMAGE,
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let created_bp = docker_state
        .lock()
        .unwrap()
        .create_bodies
        .get("cashpilot-bitping")
        .cloned()
        .unwrap();
    assert_eq!(created_bp["HostConfig"]["Runtime"], "runsc-a-raw");
    handle.abort();
}

#[tokio::test]
async fn gvisor_refuses_raw_needed_without_net_raw_runtime() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDocker::new(json!({
        "runc": {"path": "runc"},
        "runsc-hostnet": {"path": "/usr/bin/runsc", "runtimeArgs": ["--network=host"]}
    }))));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));

    let (status, body) = post_json(
        &router,
        "/api/containers/bitping/deploy",
        json!({
            "image": BITPING_IMAGE,
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body={body}");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("runsc-hostnet-raw") && detail.contains("Bitping"),
        "expected err.layers.no_gvisor_raw for Bitping, got: {detail}"
    );
    handle.abort();
}

#[tokio::test]
async fn deploy_deadline_default_is_3600s() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDocker::new(
        json!({"runc": {"path": "runc"}}),
    )));
    let (docker, handle) = spawn_fake_docker(docker_state).await;
    let state = make_worker_state(docker, tmp.path());
    assert_eq!(state.deploy_deadline, Duration::from_secs(3600));
    handle.abort();
}

#[tokio::test]
async fn slow_deploy_pull_continues_in_background_and_second_try_joins() {
    let tmp = tempfile::tempdir().unwrap();
    let mut fake = FakeDocker::new(json!({"runc": {"path": "runc"}}));
    let hg_spec = fake.images.remove("honeygain/honeygain:latest").unwrap();
    let release = Arc::new(tokio::sync::Notify::new());
    fake.pull_release = Some(release.clone());
    fake.pull_adds_image = Some(("honeygain/honeygain:latest".into(), hg_spec));
    let docker_state = Arc::new(Mutex::new(fake));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;

    let mut state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("worker-own-key-test")),
            fleet_key: Some(Secret::new("fleet-shared-key-test")),
            key_pending: false,
            worker_name: "test-worker".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        },
        docker,
    );
    state.data_dir = tmp.path().to_path_buf();
    state.client_id = "test-worker-id".into();
    state.isolation_env = "off".into();
    state.deploy_deadline = Duration::from_secs(2);
    state.settle_poll_interval = Duration::from_millis(10);
    state.settle_grace = Duration::from_millis(40);
    state.restart_look_step = Duration::from_millis(10);
    state.start_settle_timeout = Duration::from_millis(200);
    let router = build_worker_router_with_state(Arc::new(state));

    // First deploy times out at 2s while the pull is still held on the notify gate.
    let (status1, body1) = post_json(
        &router,
        "/api/containers/honeygain/deploy",
        json!({"image": "honeygain/honeygain:latest"}),
    )
    .await;
    assert_eq!(status1, StatusCode::CONFLICT, "body1={body1}");
    assert!(
        body1["detail"]
            .as_str()
            .unwrap_or("")
            .contains("1-minute limit"),
        "expected computed minutes in 409 detail, got: {body1}"
    );

    // Second deploy joins the still-running pull, then we release the gate so it finishes.
    let release_bg = release.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        release_bg.notify_waiters();
    });
    let (status2, body2) = post_json(
        &router,
        "/api/containers/honeygain/deploy",
        json!({"image": "honeygain/honeygain:latest"}),
    )
    .await;
    assert_eq!(status2, StatusCode::OK, "body2={body2}");
    assert_eq!(
        docker_state.lock().unwrap().pull_count,
        1,
        "second try must join the first background pull, never start a second one"
    );
    handle.abort();
}

#[tokio::test]
async fn shared_pull_survives_dropped_caller_and_cancels_on_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let mut fake = FakeDocker::new(json!({"runc": {"path": "runc"}}));
    fake.pull_delay = Some(Duration::from_millis(300));
    let docker_state = Arc::new(Mutex::new(fake));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let state = make_worker_state(docker, tmp.path());

    // Drop the caller future before the pull finishes; the background pull continues.
    let st_caller = state.clone();
    let caller = tokio::spawn(async move {
        let _ = st_caller
            .pull_image_shared("example/slow:1", Duration::from_secs(5))
            .await;
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    caller.abort();
    let _ = caller.await;

    // Joining the still-running pull succeeds without starting a second pull.
    state
        .pull_image_shared("example/slow:1", Duration::from_secs(2))
        .await
        .expect("joining background pull after dropped caller must succeed");
    assert_eq!(docker_state.lock().unwrap().pull_count, 1);

    // Shutdown cancels an in-flight background pull cleanly.
    docker_state.lock().unwrap().pull_delay = Some(Duration::from_secs(30));
    let st_sd = state.clone();
    let pull_task = tokio::spawn(async move {
        st_sd
            .pull_image_shared("example/hang:1", Duration::from_secs(30))
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    state.request_shutdown();
    let err = tokio::time::timeout(Duration::from_secs(2), pull_task)
        .await
        .expect("shutdown must cancel in-flight pull promptly")
        .unwrap()
        .expect_err("cancelled pull must return error");
    assert!(
        err.to_string().contains("shutting down"),
        "unexpected shutdown error: {err}"
    );
    handle.abort();
}

#[tokio::test]
async fn tunnel_pull_timeout_refuses_with_or_without_local_copy() {
    use cashpilot_worker::proxy_tunnel::{ProxyError, sidecar};
    use std::time::Instant;

    let tmp = tempfile::tempdir().unwrap();
    let mut fake = FakeDocker::new(json!({"runc": {"path": "runc"}}));
    fake.pull_delay = Some(Duration::from_millis(400));
    let docker_state = Arc::new(Mutex::new(fake));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let mut state_raw = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("worker-own-key-test")),
            fleet_key: Some(Secret::new("fleet-shared-key-test")),
            key_pending: false,
            worker_name: "test-worker".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        },
        docker,
    );
    state_raw.data_dir = tmp.path().to_path_buf();
    state_raw.client_id = "test-worker-id".into();
    state_raw.isolation_env = "off".into();
    state_raw.proxied.tunnel_image_override = Some("example/tunnel:1".into());
    state_raw.proxied.replace_pull_timeout = Duration::from_millis(120);
    let state = Arc::new(state_raw);

    // 1. No local copy + timeout -> TunnelPullTimeout (which ops::start maps to 503
    //    err.proxy_tunnel.not_started_tunnel_image_took).
    let res = sidecar::start_sidecar(
        &state,
        "cashpilot-tunnel-1",
        "shared",
        Some(1),
        None,
        None,
        None,
        None,
        Some(BTreeMap::new()),
        None,
        Some(Instant::now() + Duration::from_millis(120)),
        false,
    )
    .await;
    assert!(
        matches!(res, Err(ProxyError::TunnelPullTimeout { ref image, .. }) if image == "example/tunnel:1"),
        "expected TunnelPullTimeout when no local copy exists, got: {res:?}"
    );
    // Verify the 503 mapping produced by ops::start (`err.proxy_tunnel.not_started_tunnel_image_took`).
    let resp = ProxyError::tunnel_status(
        StatusCode::SERVICE_UNAVAILABLE,
        cashpilot_worker::i18n::t(
            "err.proxy_tunnel.not_started_tunnel_image_took",
            json!({"slug": "cashpilot-honeygain-p1", "replace_pull_seconds": 60}),
        ),
    )
    .into_response(&[], false);
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body_json: Value = serde_json::from_slice(&body_bytes).unwrap();
    assert!(
        body_json["detail"]
            .as_str()
            .unwrap_or("")
            .contains("took longer than 60 seconds to pull"),
        "unexpected 503 detail: {body_json}"
    );
    // Joining the still-running pull finishes it with pull_count == 1.
    state
        .pull_image_shared("example/tunnel:1", Duration::from_secs(2))
        .await
        .expect("second try must join the in-flight tunnel pull");
    assert_eq!(docker_state.lock().unwrap().pull_count, 1);

    // 2. Local copy present + timeout -> still returns TunnelPullTimeout (matching 3.x).
    docker_state.lock().unwrap().images.insert(
        "example/tunnel:2".into(),
        json!({"Id": "sha256:local-tunnel", "Config": {}}),
    );
    let mut state2 = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("worker-own-key-test")),
            fleet_key: Some(Secret::new("fleet-shared-key-test")),
            key_pending: false,
            worker_name: "test-worker".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        },
        state.docker.clone(),
    );
    state2.data_dir = tmp.path().to_path_buf();
    state2.client_id = "test-worker-id".into();
    state2.isolation_env = "off".into();
    state2.proxied.tunnel_image_override = Some("example/tunnel:2".into());
    let res2 = sidecar::start_sidecar(
        &state2,
        "cashpilot-tunnel-2",
        "shared",
        Some(2),
        None,
        None,
        None,
        None,
        Some(BTreeMap::new()),
        None,
        Some(Instant::now() + Duration::from_millis(80)),
        false,
    )
    .await;
    assert!(
        matches!(res2, Err(ProxyError::TunnelPullTimeout { ref image, .. }) if image == "example/tunnel:2"),
        "expected TunnelPullTimeout even when local copy exists, got: {res2:?}"
    );
    handle.abort();
}

#[test]
fn worker_pull_error_logs_mask_registry_urls_and_logins() {
    use cashpilot_worker::{proxy_tunnel, self_update};
    use cashpilot_worker_runtime::DockerError;

    let scheme = "https";
    let account = "reguser";
    let token = "fixture-secret-val";
    let host = "registry.example";
    let raw_err = DockerError::Connect(format!(
        "pull failed from {scheme}://{account}:{token}@{host}/v2/ns/img/manifests/latest?sig=fixture-sig"
    ));

    let lines = [
        proxy_tunnel::ops::format_pull_warning("ns/img:latest", &raw_err),
        proxy_tunnel::sidecar::format_pull_warning("ns/tunnel:1", &raw_err),
        self_update::format_pull_warning("ns/updater:1", &raw_err),
    ];
    for line in &lines {
        assert!(
            !line.contains(account) && !line.contains(token) && !line.contains("fixture-sig"),
            "pull warning leaked credentials or query params: {line}"
        );
        assert!(
            line.contains("<redacted>@registry.example"),
            "pull warning did not redact userinfo: {line}"
        );
    }
}

#[tokio::test]
async fn explicit_and_env_runtimes_use_daemon_facts_and_refusal_sentence() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeDocker::new(json!({
        "runc": {"path": "runc"},
        "runsc-fake": {"path": "/usr/bin/runc"},
        "custom-gv": {"path": "/usr/bin/runsc", "runtimeArgs": ["--network=host"]}
    }));
    let docker_state = Arc::new(Mutex::new(fake));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;

    // 1. Requested runtime named `runsc-fake` backed by `runc` must be refused for choice=gvisor
    //    with the 3.x sentence.
    let router = build_worker_router_with_state(make_worker_state(docker.clone(), tmp.path()));
    let (st, body) = post_json(
        &router,
        "/api/containers/honeygain/deploy",
        json!({
            "image": "honeygain/honeygain:latest",
            "runtime": "runsc-fake",
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "body={body}");
    assert_eq!(
        body["detail"],
        "Honeygain cannot run under gVisor here: the deploy names the 'runsc-fake' runtime. The running container was not touched."
    );

    // 2. Requested runtime named `custom-gv` backed by `runsc` must be accepted for choice=gvisor.
    let (st, body) = post_json(
        &router,
        "/api/containers/honeygain/deploy",
        json!({
            "image": "honeygain/honeygain:latest",
            "runtime": "custom-gv",
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body={body}");

    // 3. Env runtime pinned to `runsc-fake` (not gVisor) must be refused for choice=gvisor with 3.x sentence.
    docker_state.lock().unwrap().containers.clear();
    let mut env_state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("worker-own-key-test")),
            fleet_key: Some(Secret::new("fleet-shared-key-test")),
            key_pending: false,
            worker_name: "test-worker".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        },
        docker.clone(),
    );
    env_state.data_dir = tmp.path().to_path_buf();
    env_state.client_id = "test-worker-id".into();
    env_state.isolation_env = "off".into();
    env_state.container_runtime = Some("runsc-fake".into());
    let env_router = build_worker_router_with_state(Arc::new(env_state));
    let (st, body) = post_json(
        &env_router,
        "/api/containers/honeygain/deploy",
        json!({
            "image": "honeygain/honeygain:latest",
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "body={body}");
    assert_eq!(
        body["detail"],
        "Honeygain cannot run under gVisor here: CASHPILOT_CONTAINER_RUNTIME on this worker is runsc-fake. Change or remove it to choose here. The running container was not touched."
    );

    // 4. Catalog-required runtime (`runsc-fake`, backed by `runc` in daemon facts) must be
    //    refused for choice=gvisor with the 3.x sentence.
    let hg_yml = include_str!("../../../../services/bandwidth/honeygain.yml").replacen(
        "  privileged: false",
        "  privileged: false\n  runtime: runsc-fake",
        1,
    );
    let custom_cat = cashpilot_catalog::Catalog::load_entries(
        [(
            std::path::PathBuf::from("bandwidth/honeygain.yml"),
            hg_yml.as_bytes(),
        )],
        Some(include_bytes!("../../../../services/_ratings.yml").as_slice()),
    )
    .unwrap();
    let mut cat_state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("worker-own-key-test")),
            fleet_key: Some(Secret::new("fleet-shared-key-test")),
            key_pending: false,
            worker_name: "test-worker".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        },
        docker.clone(),
    );
    cat_state.data_dir = tmp.path().to_path_buf();
    cat_state.client_id = "test-worker-id".into();
    cat_state.isolation_env = "off".into();
    cat_state.catalog = Arc::new(custom_cat);
    let cat_router = build_worker_router_with_state(Arc::new(cat_state));
    let (st, body) = post_json(
        &cat_router,
        "/api/containers/honeygain/deploy",
        json!({
            "image": "honeygain/honeygain:latest",
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "body={body}");
    assert_eq!(
        body["detail"],
        "Honeygain cannot run under gVisor here: its catalog entry requires the 'runsc-fake' runtime. The running container was not touched."
    );

    // 5. Per-service CASHPILOT_CONTAINER_RUNTIME_OVERRIDES refusal text.
    let mut ov_state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("worker-own-key-test")),
            fleet_key: Some(Secret::new("fleet-shared-key-test")),
            key_pending: false,
            worker_name: "test-worker".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        },
        docker.clone(),
    );
    ov_state.data_dir = tmp.path().to_path_buf();
    ov_state.client_id = "test-worker-id".into();
    ov_state.isolation_env = "off".into();
    ov_state
        .container_runtime_overrides
        .insert("honeygain".into(), "runsc-fake".into());
    let ov_router = build_worker_router_with_state(Arc::new(ov_state));
    let (st, body) = post_json(
        &ov_router,
        "/api/containers/honeygain/deploy",
        json!({
            "image": "honeygain/honeygain:latest",
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "body={body}");
    assert_eq!(
        body["detail"],
        "Honeygain cannot run under gVisor here: CASHPILOT_CONTAINER_RUNTIME_OVERRIDES on this worker sets honeygain=runsc-fake. Change or remove it to choose here. The running container was not touched."
    );

    // 6. Unknown env runtime formats available runtimes as a Python list or "none reported".
    let mut unk_state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("worker-own-key-test")),
            fleet_key: Some(Secret::new("fleet-shared-key-test")),
            key_pending: false,
            worker_name: "test-worker".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        },
        docker.clone(),
    );
    unk_state.data_dir = tmp.path().to_path_buf();
    unk_state.client_id = "test-worker-id".into();
    unk_state.isolation_env = "off".into();
    unk_state.container_runtime = Some("missing-rt".into());
    let unk_router = build_worker_router_with_state(Arc::new(unk_state));
    let (st, body) = post_json(
        &unk_router,
        "/api/containers/honeygain/deploy",
        json!({"image": "honeygain/honeygain:latest"}),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "body={body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or("")
            .contains("Available: ['custom-gv', 'runc', 'runsc-fake']"),
        "expected Python-formatted runtime list, got: {body}"
    );
    docker_state.lock().unwrap().runtimes = json!({});
    let (st, body) = post_json(
        &unk_router,
        "/api/containers/honeygain/deploy",
        json!({"image": "honeygain/honeygain:latest"}),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "body={body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or("")
            .contains("Available: none reported"),
        "expected 'none reported' when daemon reports no runtimes, got: {body}"
    );
    handle.abort();
}

#[tokio::test]
async fn empty_runtime_args_falls_back_to_args() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDocker::new(json!({
        "runc": {"path": "runc"},
        "runsc-hostnet": {
            "path": "/usr/bin/runsc",
            "runtimeArgs": [],
            "args": ["--network=host"]
        }
    }))));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_json(
        &router,
        "/api/containers/honeygain/deploy",
        json!({
            "image": "honeygain/honeygain:latest",
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let created = docker_state
        .lock()
        .unwrap()
        .create_bodies
        .get("cashpilot-honeygain")
        .cloned()
        .unwrap();
    assert_eq!(created["HostConfig"]["Runtime"], "runsc-hostnet");
    handle.abort();
}

#[tokio::test]
async fn gvisor_proxy_allowlist_and_no_daemon_text() {
    let tmp = tempfile::tempdir().unwrap();
    // 1. Behind socket proxy, an unlisted hostnet gVisor runtime must be refused.
    let docker_state = Arc::new(Mutex::new(FakeDocker::new(json!({
        "runc": {"path": "runc"},
        "runsc-custom-hostnet": {"path": "/usr/bin/runsc", "runtimeArgs": ["--network=host"]}
    }))));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let mut state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("worker-own-key-test")),
            fleet_key: Some(Secret::new("fleet-shared-key-test")),
            key_pending: false,
            worker_name: "test-worker".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        },
        docker,
    );
    state.data_dir = tmp.path().to_path_buf();
    state.client_id = "test-worker-id".into();
    state.isolation_env = "off".into();
    state.docker_proxied = true;
    let router = build_worker_router_with_state(Arc::new(state));
    let (status, body) = post_json(
        &router,
        "/api/containers/honeygain/deploy",
        json!({
            "image": "honeygain/honeygain:latest",
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body={body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or("")
            .contains("runsc-hostnet"),
        "body={body}"
    );

    // 2. When Docker /info does not answer, return err.layers.no_daemon wrapped in not_touched.
    docker_state.lock().unwrap().fail_info = true;
    let (status, body) = post_json(
        &router,
        "/api/containers/honeygain/deploy",
        json!({
            "image": "honeygain/honeygain:latest",
            "runtime_choice": "gvisor"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body={body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or("")
            .contains("Docker daemon is not answering"),
        "expected err.layers.no_daemon, got: {body}"
    );
    handle.abort();
}

#[tokio::test]
async fn shared_pull_starts_new_pull_after_join_window() {
    let tmp = tempfile::tempdir().unwrap();
    let mut fake = FakeDocker::new(json!({"runc": {"path": "runc"}}));
    fake.pull_delay = Some(Duration::from_millis(500));
    let docker_state = Arc::new(Mutex::new(fake));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;

    let mut state_raw = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("worker-own-key-test")),
            fleet_key: Some(Secret::new("fleet-shared-key-test")),
            key_pending: false,
            worker_name: "test-worker".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        },
        docker,
    );
    state_raw.data_dir = tmp.path().to_path_buf();
    state_raw.client_id = "test-worker-id".into();
    state_raw.pull_join_window = Duration::from_millis(80);
    let state = Arc::new(state_raw);

    // First pull starts and times out at 40ms while the 500ms stream stays open.
    let err = state
        .pull_image_shared("example/stuck:1", Duration::from_millis(40))
        .await
        .expect_err("first try must time out");
    assert!(matches!(
        err,
        cashpilot_worker_runtime::DockerError::Timeout
    ));
    assert_eq!(docker_state.lock().unwrap().pull_count, 1);

    // Wait past the join window (80ms); a second try must start a fresh pull.
    tokio::time::sleep(Duration::from_millis(100)).await;
    state
        .pull_image_shared("example/stuck:1", Duration::from_secs(2))
        .await
        .expect("fresh pull after join window must succeed");
    assert_eq!(
        docker_state.lock().unwrap().pull_count,
        2,
        "after pull_join_window elapses, a new pull must start instead of joining the stuck one"
    );
    handle.abort();
}

#[tokio::test]
async fn direct_deploy_shutdown_during_pull_returns_503_and_creates_nothing() {
    for has_local_image in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let mut fake = FakeDocker::new(json!({"runc": {"path": "runc"}}));
        if !has_local_image {
            fake.images.remove("honeygain/honeygain:latest");
        }
        fake.pull_delay = Some(Duration::from_secs(10));
        let docker_state = Arc::new(Mutex::new(fake));
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;

        let mut state_raw = WorkerState::new(
            WorkerAuthConfig {
                worker_key: Some(Secret::new("worker-own-key-test")),
                fleet_key: Some(Secret::new("fleet-shared-key-test")),
                key_pending: false,
                worker_name: "test-worker".into(),
                worker_url: "http://127.0.0.1:8081".into(),
            },
            docker,
        );
        state_raw.data_dir = tmp.path().to_path_buf();
        state_raw.client_id = "test-worker-id".into();
        state_raw.isolation_env = "off".into();
        let state = Arc::new(state_raw);
        let router = build_worker_router_with_state(state.clone());

        let sd = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            sd.request_shutdown();
        });

        let (status, body) = post_json(
            &router,
            "/api/containers/honeygain/deploy",
            json!({"image": "honeygain/honeygain:latest"}),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "has_local_image={has_local_image} body={body}"
        );
        let detail = body["detail"].as_str().unwrap_or("");
        assert!(
            detail.contains("honeygain") && detail.contains("worker is shutting down"),
            "has_local_image={has_local_image} unexpected detail: {detail}"
        );
        assert!(
            docker_state.lock().unwrap().containers.is_empty(),
            "has_local_image={has_local_image} shutdown during first deploy pull must create no container"
        );
        handle.abort();
    }
}
