//! Integration tests for joined worker behaviors: fence reconcile wait,
//! guard inspect health outage, device-link one-copy limit, live worker-key
//! auth on restore, monitor-only proxied-only startup hold, shutdown cleanup
//! drain, and restore of a proxied service.
#![cfg(unix)]

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    extract::{Path, Query, State},
    http::{Method, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{
    WorkerAuthConfig, build_worker_router_with_state, deploy::DeploySpec, guards, lan_fence, loops,
    restore, state::WorkerState,
};
use cashpilot_worker_runtime::{DockerClient, MANAGED_LABEL};
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tower::ServiceExt;

const TOK: &str = "joined-reg-token";

#[derive(Default, Clone)]
struct FakeContainer {
    id: String,
    name: String,
    image: String,
    status: String,
    labels: BTreeMap<String, String>,
    host_config: Value,
    mounts: Vec<Value>,
}

#[derive(Default)]
struct FakeDocker {
    seq: u64,
    containers: BTreeMap<String, FakeContainer>,
    by_name: HashMap<String, String>,
    volumes: BTreeMap<String, Value>,
    create_bodies: HashMap<String, Value>,
    list_delay: Option<Duration>,
    list_calls: Arc<AtomicUsize>,
    fail_inspect_ids: Vec<String>,
    stopped_ids: Vec<String>,
    unpaused_ids: Vec<String>,
    pause_archive_delay: Option<Duration>,
    paused_tx: Option<tokio::sync::oneshot::Sender<()>>,
    put_archive_files: HashMap<String, Vec<u8>>,
    ping_500: bool,
}

impl FakeDocker {
    fn next_id(&mut self) -> String {
        self.seq += 1;
        format!("{:064x}", self.seq)
    }

    fn resolve(&self, id_or_name: &str) -> Option<String> {
        let key = id_or_name.trim_start_matches('/');
        if self.containers.contains_key(key) {
            return Some(key.to_owned());
        }
        self.by_name.get(key).cloned()
    }

    fn inspect_json(c: &FakeContainer) -> Value {
        json!({
            "Id": c.id,
            "Name": format!("/{}", c.name),
            "Created": "2026-01-01T00:00:00Z",
            "Image": format!("sha256:{}", c.image),
            "Config": {
                "Image": c.image,
                "Env": [],
                "Labels": c.labels,
            },
            "HostConfig": c.host_config,
            "Mounts": c.mounts,
            "State": {
                "Status": c.status,
                "Running": c.status == "running",
                "Restarting": false,
                "Paused": c.status == "paused",
                "ExitCode": 0,
            },
            "NetworkSettings": {
                "Networks": {}
            }
        })
    }

    fn list_item(c: &FakeContainer) -> Value {
        json!({
            "Id": c.id,
            "Names": [format!("/{}", c.name)],
            "Image": c.image,
            "State": c.status,
            "Labels": c.labels,
            "HostConfig": c.host_config,
            "Mounts": c.mounts,
        })
    }
}

type SharedFake = Arc<Mutex<FakeDocker>>;

async fn spawn_fake_docker(
    fake: SharedFake,
    sock: PathBuf,
) -> (DockerClient, tokio::task::JoinHandle<()>) {
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).unwrap();
    let app = Router::new()
        .route(
            "/_ping",
            get(|State(f): State<SharedFake>| async move {
                if f.lock().unwrap().ping_500 {
                    (StatusCode::INTERNAL_SERVER_ERROR, "ping failed")
                } else {
                    (StatusCode::OK, "OK")
                }
            }),
        )
        .route(
            "/version",
            get(|| async { axum::Json(json!({"Version": "27.0.0"})) }),
        )
        .route(
            "/info",
            get(|| async { axum::Json(json!({"Runtimes": {"runc": {}}})) }),
        )
        .route(
            "/containers/json",
            get(
                |State(f): State<SharedFake>, Query(q): Query<HashMap<String, String>>| async move {
                    let (delay, counter) = {
                        let g = f.lock().unwrap();
                        (g.list_delay, g.list_calls.clone())
                    };
                    if let Some(d) = delay {
                        tokio::time::sleep(d).await;
                    }
                    counter.fetch_add(1, Ordering::SeqCst);
                    let required_labels: Vec<String> = q
                        .get("filters")
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                        .and_then(|v| v.get("label").and_then(Value::as_array).cloned())
                        .map(|arr| {
                            arr.into_iter()
                                .filter_map(|x| x.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    let g = f.lock().unwrap();
                    let items: Vec<Value> = g
                        .containers
                        .values()
                        .filter(|c| {
                            required_labels.iter().all(|req| {
                                if let Some((k, v)) = req.split_once('=') {
                                    c.labels.get(k).map(String::as_str) == Some(v)
                                } else {
                                    c.labels.contains_key(req)
                                }
                            })
                        })
                        .map(FakeDocker::list_item)
                        .collect();
                    (StatusCode::OK, axum::Json(Value::Array(items)))
                },
            ),
        )
        .route(
            "/containers/{id}/json",
            get(
                |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                    let g = f.lock().unwrap();
                    let resolved = g.resolve(&id);
                    if g.fail_inspect_ids.contains(&id)
                        || resolved
                            .as_ref()
                            .is_some_and(|cid| g.fail_inspect_ids.contains(cid))
                    {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            axum::Json(json!({"message": "inspect error"})),
                        )
                            .into_response();
                    }
                    match resolved.and_then(|cid| g.containers.get(&cid)) {
                        Some(c) => (StatusCode::OK, axum::Json(FakeDocker::inspect_json(c)))
                            .into_response(),
                        None => (
                            StatusCode::NOT_FOUND,
                            axum::Json(json!({"message": "No such container"})),
                        )
                            .into_response(),
                    }
                },
            ),
        )
        .route(
            "/containers/create",
            post(
                |State(f): State<SharedFake>,
                 Query(q): Query<HashMap<String, String>>,
                 axum::Json(body): axum::Json<Value>| async move {
                    let mut g = f.lock().unwrap();
                    let name = q.get("name").cloned().unwrap_or_default();
                    let id = g.next_id();
                    let image = body
                        .get("Image")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let labels: BTreeMap<String, String> = body
                        .get("Labels")
                        .and_then(Value::as_object)
                        .map(|m| {
                            m.iter()
                                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                                .collect()
                        })
                        .unwrap_or_default();
                    let host_config = body.get("HostConfig").cloned().unwrap_or_else(|| json!({}));
                    let mut mounts = Vec::new();
                    if let Some(binds) = host_config.get("Binds").and_then(Value::as_array) {
                        for b in binds.iter().filter_map(Value::as_str) {
                            let parts: Vec<&str> = b.split(':').collect();
                            if parts.len() >= 2 {
                                mounts.push(json!({
                                    "Type": if parts[0].starts_with('/') { "bind" } else { "volume" },
                                    "Name": parts[0],
                                    "Source": parts[0],
                                    "Destination": parts[1],
                                    "RW": parts.get(2).copied().unwrap_or("rw") != "ro",
                                }));
                            }
                        }
                    }
                    g.create_bodies.insert(name.clone(), body);
                    g.by_name.insert(name.clone(), id.clone());
                    g.containers.insert(
                        id.clone(),
                        FakeContainer {
                            id: id.clone(),
                            name,
                            image,
                            status: "created".into(),
                            labels,
                            host_config,
                            mounts,
                        },
                    );
                    (StatusCode::CREATED, axum::Json(json!({"Id": id}))).into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/start",
            post(
                |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                    let mut g = f.lock().unwrap();
                    if let Some(cid) = g.resolve(&id)
                        && let Some(c) = g.containers.get_mut(&cid)
                    {
                        c.status = "running".into();
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    StatusCode::NOT_FOUND.into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/stop",
            post(
                |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                    let mut g = f.lock().unwrap();
                    if let Some(cid) = g.resolve(&id) {
                        g.stopped_ids.push(cid.clone());
                        if let Some(c) = g.containers.get_mut(&cid) {
                            c.status = "exited".into();
                        }
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    StatusCode::NOT_FOUND.into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/pause",
            post(
                |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                    let mut g = f.lock().unwrap();
                    if let Some(cid) = g.resolve(&id) {
                        if let Some(c) = g.containers.get_mut(&cid) {
                            c.status = "paused".into();
                        }
                        if let Some(tx) = g.paused_tx.take() {
                            let _ = tx.send(());
                        }
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    StatusCode::NOT_FOUND.into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/unpause",
            post(
                |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                    let delay = f.lock().unwrap().pause_archive_delay;
                    if let Some(d) = delay {
                        tokio::time::sleep(d).await;
                    }
                    let mut g = f.lock().unwrap();
                    if let Some(cid) = g.resolve(&id) {
                        g.unpaused_ids.push(cid.clone());
                        if let Some(c) = g.containers.get_mut(&cid) {
                            c.status = "running".into();
                        }
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    StatusCode::NOT_FOUND.into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/archive",
            get(
                |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                    let (delay, raw) = {
                        let g = f.lock().unwrap();
                        let cid = g.resolve(&id).unwrap_or_default();
                        let data = g
                            .put_archive_files
                            .values()
                            .next()
                            .cloned()
                            .unwrap_or_else(|| {
                                // Empty valid tar archive
                                vec![0u8; 1024]
                            });
                        let _ = cid;
                        (g.pause_archive_delay, data)
                    };
                    if let Some(d) = delay {
                        tokio::time::sleep(d).await;
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .body(Body::from(raw))
                        .unwrap()
                },
            )
            .put(
                |State(f): State<SharedFake>, Path(id): Path<String>, body: axum::body::Bytes| async move {
                    let mut g = f.lock().unwrap();
                    let cid = g.resolve(&id).unwrap_or(id);
                    g.put_archive_files.insert(cid, body.to_vec());
                    StatusCode::OK.into_response()
                },
            ),
        )
        .route(
            "/containers/{id}",
            delete(
                |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                    let mut g = f.lock().unwrap();
                    if let Some(cid) = g.resolve(&id)
                        && let Some(c) = g.containers.remove(&cid)
                    {
                        g.by_name.remove(&c.name);
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    StatusCode::NOT_FOUND.into_response()
                },
            ),
        )
        .route(
            "/images/create",
            post(|| async { (StatusCode::OK, "{\"status\":\"ok\"}\n") }),
        )
        .route(
            "/images/{*rest}",
            get(|| async {
                axum::Json(json!({
                    "Id": "sha256:img-test",
                    "Config": {"Env": [], "Entrypoint": null, "Cmd": null}
                }))
            }),
        )
        .route(
            "/volumes/create",
            post(
                |State(f): State<SharedFake>, axum::Json(body): axum::Json<Value>| async move {
                    let mut g = f.lock().unwrap();
                    let name = body
                        .get("Name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let labels = body.get("Labels").cloned().unwrap_or_else(|| json!({}));
                    let vol = json!({
                        "Name": name,
                        "Driver": "local",
                        "Labels": labels,
                        "CreatedAt": "2026-12-23T00:00:00Z",
                    });
                    g.volumes.insert(name, vol.clone());
                    (StatusCode::CREATED, axum::Json(vol))
                },
            ),
        )
        .route(
            "/volumes/{name}",
            get(
                |State(f): State<SharedFake>, Path(name): Path<String>| async move {
                    let g = f.lock().unwrap();
                    match g.volumes.get(&name) {
                        Some(v) => (StatusCode::OK, axum::Json(v.clone())).into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                },
            )
            .delete(
                |State(f): State<SharedFake>, Path(name): Path<String>| async move {
                    let mut g = f.lock().unwrap();
                    if g.volumes.remove(&name).is_some() {
                        StatusCode::NO_CONTENT
                    } else {
                        StatusCode::NOT_FOUND
                    }
                },
            ),
        )
        .route("/networks", get(|| async { axum::Json(json!([])) }))
        .route(
            "/networks/{id}",
            get(|| async {
                (
                    StatusCode::NOT_FOUND,
                    axum::Json(json!({"message": "not found"})),
                )
            }),
        )
        .with_state(fake);

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = DockerClient::from_host(&format!("unix://{}", sock.display())).unwrap();
    (client, handle)
}

fn make_state(docker: DockerClient, data_dir: PathBuf) -> Arc<WorkerState> {
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(TOK)),
        fleet_key: None,
        key_pending: false,
        worker_name: "worker-joined".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = data_dir;
    state.version = "3.9.0".to_owned();
    state.isolation_env = "off".to_owned();
    Arc::new(state)
}

async fn send_with_key(
    app: &Router,
    method: Method,
    uri: &str,
    key: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json");
    let raw = match body {
        Some(b) => Body::from(b.to_string()),
        None => Body::empty(),
    };
    let resp = app.clone().oneshot(req.body(raw).unwrap()).await.unwrap();
    let st = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (st, val)
}

// ---------------------------------------------------------------------------
// Point a: joined fence reconcile waits for the pass that covers it
// ---------------------------------------------------------------------------
#[tokio::test]
async fn joined_fence_reconcile_waits_for_its_pass_before_returning() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    fake.lock().unwrap().list_delay = Some(Duration::from_millis(120));
    let list_calls = fake.lock().unwrap().list_calls.clone();
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    // Start first reconcile pass (takes ~120ms in list_containers).
    let s1 = state.clone();
    let first = tokio::spawn(async move { loops::run_fence_reconcile_isolated(s1).await });

    // Wait until reconcile_state enters RECONCILE_RUNNING.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while state.fence.reconcile_state.load(Ordering::Acquire) == lan_fence::RECONCILE_IDLE {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Second caller joins the running pass: it must wait until the follow-up pass finishes,
    // not return immediately while pass 1 is still running.
    let joined_ok = loops::run_fence_reconcile_isolated(state.clone()).await;
    assert!(joined_ok, "joined reconcile must succeed within timeout");
    assert!(
        list_calls.load(Ordering::SeqCst) >= 2,
        "joined reconcile returned before its follow-up pass ran (list_calls={})",
        list_calls.load(Ordering::SeqCst)
    );
    assert!(first.await.unwrap());
    srv.abort();
}

// ---------------------------------------------------------------------------
// Point b: guard inspect error opens outage and list does not reset outage clock
// ---------------------------------------------------------------------------
#[tokio::test]
async fn guard_inspect_error_opens_health_outage_without_resetting_clock_on_list() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let cid = {
        let mut g = fake.lock().unwrap();
        let cid = g.next_id();
        let mut labels = BTreeMap::new();
        labels.insert(MANAGED_LABEL.into(), "true".into());
        labels.insert("cashpilot.service".into(), "mysterium".into());
        g.by_name.insert("cashpilot-mysterium".into(), cid.clone());
        g.containers.insert(
            cid.clone(),
            FakeContainer {
                id: cid.clone(),
                name: "cashpilot-mysterium".into(),
                image: "mysteriumnetwork/myst:latest".into(),
                status: "running".into(),
                labels,
                host_config: json!({"NetworkMode": "cashpilot-isolated"}),
                mounts: vec![],
            },
        );
        g.fail_inspect_ids.push(cid.clone());
        cid
    };
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let mut state = make_state(docker, dir.path().to_path_buf());
    Arc::get_mut(&mut state).unwrap().isolation_env = "on".into();

    // 1. Inspect error on a gated container must open the guard's own outage.
    let _ = lan_fence::guard(&state).await;
    let first_failed_at = state
        .health
        .lock()
        .unwrap()
        .guard_unread_since
        .expect("inspect error in guard must record outage start timestamp");

    // 2. Backdate the outage clock past the 600s grace window, then run guard again:
    //    list_containers succeeds, inspect_container still fails -> outage clock MUST NOT reset!
    let old_start = first_failed_at
        .checked_sub(Duration::from_secs(605))
        .unwrap_or(first_failed_at);
    state.health.lock().unwrap().guard_unread_since = Some(old_start);
    let _ = lan_fence::guard(&state).await;
    state.observe_docker().await;
    let after_second = state
        .health
        .lock()
        .unwrap()
        .guard_unread_since
        .expect("outage must remain open after second inspect failure");
    assert_eq!(
        after_second, old_start,
        "successful list_containers before a failed inspect must not reset the outage clock"
    );
    assert!(matches!(
        state.health_snapshot().docker,
        cashpilot_health::Docker::Unreachable { .. }
    ));

    // 3. Once inspect succeeds, the outage clears.
    fake.lock().unwrap().fail_inspect_ids.retain(|x| x != &cid);
    let _ = lan_fence::guard(&state).await;
    assert!(
        state.health.lock().unwrap().guard_unread_since.is_none(),
        "outage must clear once both list and inspect succeed"
    );
    srv.abort();
}

// ---------------------------------------------------------------------------
// Point c: device_link_limit_reason refuses second copy unless checked replace
// ---------------------------------------------------------------------------
#[tokio::test]
async fn deploy_refuses_second_copy_of_device_link_service_except_checked_replace() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let app = build_worker_router_with_state(state);

    // Deploying instance 2 of earnapp (which has device_link.id_env = EARNAPP_UUID) must be refused with 400.
    let (st, body) = send_with_key(
        &app,
        Method::POST,
        "/api/containers/earnapp/deploy",
        TOK,
        Some(json!({
            "image": "fazalfarhan01/earnapp:lite",
            "instance": 2,
            "env": {"EARNAPP_UUID": "sdk-node-0123456789abcdef0123456789abcdef"}
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "second copy of device-link service must return 400: {body}"
    );
    let detail = body.get("detail").and_then(Value::as_str).unwrap_or("");
    assert!(
        detail.contains("knows each device by its"),
        "expected device_link_limit_reason message, got: {body}"
    );

    // Checked deploy with a concrete expected_container (replacing an existing legacy slot)
    // is NOT refused by device_link_limit_reason (proceeds to target check -> 409 TargetChanged).
    let (st_rep, body_rep) = send_with_key(
        &app,
        Method::POST,
        "/api/containers/earnapp/deploy-checked",
        TOK,
        Some(json!({
            "image": "fazalfarhan01/earnapp:lite",
            "instance": 2,
            "expected_container": "a".repeat(64),
            "env": {"EARNAPP_UUID": "sdk-node-0123456789abcdef0123456789abcdef"}
        })),
    )
    .await;
    assert_ne!(
        st_rep,
        StatusCode::BAD_REQUEST,
        "checked replace of existing instance 2 must bypass device_link_limit_reason: {body_rep}"
    );
    srv.abort();
}

// ---------------------------------------------------------------------------
// Point d1: restore checks the worker's live rotated own key after startup
// ---------------------------------------------------------------------------
#[tokio::test]
async fn restore_enforces_live_rotated_worker_key_after_startup() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let auth = WorkerAuthConfig {
        worker_key: None,
        fleet_key: Some(Secret::new("fleet-shared-key")),
        key_pending: false,
        worker_name: "worker-rot".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = dir.path().to_path_buf();
    state.version = "3.9.0".to_owned();
    let state = Arc::new(state);
    let app = build_worker_router_with_state(state.clone());

    // Issue and confirm the worker's own key AFTER startup.
    assert!(state.adopt_worker_key("enrolled-live-worker-key").unwrap());
    state.confirm_worker_key("enrolled-live-worker-key");

    // Fleet key must be rejected with 401 on /restore once the live own key is active.
    let (st_fleet, _) = send_with_key(
        &app,
        Method::POST,
        "/api/containers/earnapp/restore",
        "fleet-shared-key",
        Some(json!({})),
    )
    .await;
    assert_eq!(st_fleet, StatusCode::UNAUTHORIZED);

    // Newly issued live key must pass auth (reaching body validation -> 400, not 401).
    let (st_new, _) = send_with_key(
        &app,
        Method::POST,
        "/api/containers/earnapp/restore",
        "enrolled-live-worker-key",
        Some(json!({})),
    )
    .await;
    assert_eq!(st_new, StatusCode::BAD_REQUEST);
    srv.abort();
}

// ---------------------------------------------------------------------------
// Point d2: monitor-only start on a proxied-only host holds direct earners
// ---------------------------------------------------------------------------
#[tokio::test]
async fn monitor_only_start_on_proxied_only_host_holds_direct_earners() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let cid = {
        let mut g = fake.lock().unwrap();
        let cid = g.next_id();
        let mut labels = BTreeMap::new();
        labels.insert(MANAGED_LABEL.into(), "true".into());
        labels.insert("cashpilot.service".into(), "earnapp".into());
        g.by_name.insert("cashpilot-earnapp".into(), cid.clone());
        g.containers.insert(
            cid.clone(),
            FakeContainer {
                id: cid.clone(),
                name: "cashpilot-earnapp".into(),
                image: "fazalfarhan01/earnapp:lite".into(),
                status: "running".into(),
                labels,
                host_config: json!({"NetworkMode": "bridge"}),
                mounts: vec![],
            },
        );
        cid
    };
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let mut state = make_state(docker, dir.path().to_path_buf());
    Arc::get_mut(&mut state).unwrap().proxied_only = true;

    let s_bg = state.clone();
    let loop_task = tokio::spawn(async move {
        loops::run_docker_guard_loop(s_bg, Duration::from_secs(60), false).await;
    });

    // Wait until the direct earner is stopped on monitor-only startup.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if fake.lock().unwrap().stopped_ids.contains(&cid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    state.request_shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(2), loop_task).await;
    assert!(
        fake.lock().unwrap().stopped_ids.contains(&cid),
        "monitor-only startup on a proxied-only host must hold direct earners"
    );
    srv.abort();
}

#[tokio::test]
async fn monitor_only_start_with_failed_ping_on_proxied_only_host_holds_direct_earners() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let cid = {
        let mut g = fake.lock().unwrap();
        g.ping_500 = true;
        let cid = g.next_id();
        let mut labels = BTreeMap::new();
        labels.insert(MANAGED_LABEL.into(), "true".into());
        labels.insert("cashpilot.service".into(), "earnapp".into());
        g.by_name.insert("cashpilot-earnapp".into(), cid.clone());
        g.containers.insert(
            cid.clone(),
            FakeContainer {
                id: cid.clone(),
                name: "cashpilot-earnapp".into(),
                image: "fazalfarhan01/earnapp:lite".into(),
                status: "running".into(),
                labels,
                host_config: json!({"NetworkMode": "bridge"}),
                mounts: vec![],
            },
        );
        cid
    };
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let mut state = make_state(docker, dir.path().to_path_buf());
    Arc::get_mut(&mut state).unwrap().proxied_only = true;

    let s_bg = state.clone();
    let loop_task = tokio::spawn(async move {
        loops::run_docker_guard_loop(s_bg, Duration::from_secs(60), false).await;
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if fake.lock().unwrap().stopped_ids.contains(&cid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    state.request_shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(2), loop_task).await;
    assert!(
        fake.lock().unwrap().stopped_ids.contains(&cid),
        "monitor-only startup on a proxied-only host must hold direct earners even when /_ping fails"
    );
    srv.abort();
}

// ---------------------------------------------------------------------------
// Point d3: `cashpilot-worker serve` waits for active cleanup tasks on SIGTERM
// ---------------------------------------------------------------------------
/// Ends the process when a test fails or returns early.
struct ChildGuard(std::process::Child);

impl std::ops::Deref for ChildGuard {
    type Target = std::process::Child;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn pick_free_port() -> u16 {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    probe.local_addr().unwrap().port()
}

fn worker_log_tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(40);
    lines[start..].join("\n")
}

fn is_addr_in_use_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("address already in use")
        || lower.contains("addrinuse")
        || lower.contains("os error 48")
        || lower.contains("os error 98")
        || lower.contains("os error 10048")
}

async fn spawn_worker_serve_for_test(
    sock: &std::path::Path,
    data_dir: &std::path::Path,
    log_path: &std::path::Path,
    mut next_port: impl FnMut() -> u16,
) -> (ChildGuard, u16) {
    const MAX_ATTEMPTS: usize = 5;
    for attempt in 1..=MAX_ATTEMPTS {
        let port = next_port();
        let log_file = std::fs::File::create(log_path).unwrap();
        let log_err = log_file.try_clone().unwrap();
        let child = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-worker"))
            .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
            .env("DOCKER_HOST", format!("unix://{}", sock.display()))
            .env("CASHPILOT_DATA_DIR", data_dir)
            .env("CASHPILOT_ISOLATION", "off")
            .stdout(std::process::Stdio::from(log_file))
            .stderr(std::process::Stdio::from(log_err))
            .spawn()
            .expect("spawn cashpilot-worker serve");
        let mut child = ChildGuard(child);

        // Only the log of our own child proves that it is ready: another process can hold the port.
        let ready_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut exited_status = None;
        loop {
            let log_text = std::fs::read_to_string(log_path).unwrap_or_default();
            if log_text.contains("cashpilot-worker ready") {
                return (child, port);
            }
            if let Some(status) = child.try_wait().unwrap() {
                exited_status = Some(status);
                break;
            }
            if tokio::time::Instant::now() >= ready_deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let log_text = std::fs::read_to_string(log_path).unwrap_or_default();
        if let Some(status) = exited_status {
            if is_addr_in_use_text(&log_text) && attempt < MAX_ATTEMPTS {
                continue;
            }
            panic!(
                "cashpilot-worker serve exited early ({status}) on attempt {attempt} (port {port}); worker.log tail:\n{}",
                worker_log_tail(&log_text)
            );
        }
        panic!(
            "cashpilot-worker serve did not become ready on port {port}; worker.log tail:\n{}",
            worker_log_tail(&log_text)
        );
    }
    panic!("cashpilot-worker serve could not bind a free port after {MAX_ATTEMPTS} attempts");
}

#[tokio::test]
async fn worker_serve_helper_gives_up_a_port_that_another_process_took() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("docker.sock");
    let (_docker, srv) =
        spawn_fake_docker(Arc::new(Mutex::new(FakeDocker::default())), sock.clone()).await;
    std::fs::write(dir.path().join(".worker_key"), TOK).unwrap();

    // The listener takes connections and never answers.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken_port = taken.local_addr().unwrap().port();
    let mut first = Some(taken_port);
    let mut attempts = 0usize;
    let (mut child, port) = tokio::time::timeout(
        Duration::from_secs(30),
        spawn_worker_serve_for_test(&sock, dir.path(), &dir.path().join("worker.log"), || {
            attempts += 1;
            first.take().unwrap_or_else(pick_free_port)
        }),
    )
    .await
    .expect("a silent listener on the port must not block the helper");
    assert_ne!(port, taken_port);
    assert_eq!(attempts, 2, "must retry once after address-in-use");
    assert!(
        child.try_wait().unwrap().is_none(),
        "the returned worker must be running"
    );
    srv.abort();
}

#[tokio::test]
async fn serve_shutdown_waits_for_active_cleanup_task_before_exiting() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (paused_tx, paused_rx) = tokio::sync::oneshot::channel::<()>();
    let cid = {
        let mut g = fake.lock().unwrap();
        let cid = g.next_id();
        let mut labels = BTreeMap::new();
        labels.insert(MANAGED_LABEL.into(), "true".into());
        labels.insert("cashpilot.service".into(), "mysterium".into());
        g.by_name.insert("cashpilot-mysterium".into(), cid.clone());
        g.containers.insert(
            cid.clone(),
            FakeContainer {
                id: cid.clone(),
                name: "cashpilot-mysterium".into(),
                image: "mysteriumnetwork/myst:latest".into(),
                status: "running".into(),
                labels,
                host_config: json!({"NetworkMode": "bridge"}),
                mounts: vec![json!({
                    "Type": "volume",
                    "Name": "mysterium-data",
                    "Source": "mysterium-data",
                    "Destination": "/var/lib/mysterium-node",
                    "RW": true,
                })],
            },
        );
        g.pause_archive_delay = Some(Duration::from_secs(6));
        g.paused_tx = Some(paused_tx);
        cid
    };
    let sock = dir.path().join("docker.sock");
    let (_docker, srv) = spawn_fake_docker(fake.clone(), sock.clone()).await;

    std::fs::write(dir.path().join(".worker_key"), TOK).unwrap();
    let log_path = dir.path().join("worker.log");
    let (mut child, port) =
        spawn_worker_serve_for_test(&sock, dir.path(), &log_path, pick_free_port).await;

    // Trigger a backup that pauses cashpilot-mysterium and holds the archive read for 6s.
    let backup_task = tokio::spawn(async move {
        if let Ok(mut stream) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let body = r#"{"passphrase":"test-backup-passphrase-1234"}"#;
            let req = format!(
                "POST /api/containers/mysterium/backup HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOK}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(req.as_bytes()).await;
            let mut resp = Vec::new();
            let _ = stream.read_to_end(&mut resp).await;
        }
    });

    // Wait until the fake Docker sees the container paused, then abort the client connection
    // so the HTTP handler finishes immediately and only the detached cleanup task remains.
    tokio::time::timeout(Duration::from_secs(5), paused_rx)
        .await
        .expect("backup did not pause container in time")
        .unwrap();
    backup_task.abort();
    let _ = backup_task.await;
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Send SIGTERM to the worker while the detached cleanup task (unpause) is still pending.
    let term_sent = std::time::Instant::now();
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();

    let status = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("worker serve did not exit after SIGTERM");
    let shutdown_elapsed = term_sent.elapsed();
    assert!(
        status.success(),
        "worker serve must exit cleanly on SIGTERM"
    );
    assert!(
        shutdown_elapsed >= Duration::from_secs(5),
        "worker serve exited in {shutdown_elapsed:?} before the 6s unpause cleanup finished"
    );
    assert!(
        fake.lock().unwrap().unpaused_ids.contains(&cid),
        "worker serve must wait for drain_cleanup_tasks to unpause the container before exiting"
    );
    srv.abort();
}

// ---------------------------------------------------------------------------
// Point e: restore of a proxied service uses `container:` network and RestartPolicy "no"
// ---------------------------------------------------------------------------
#[tokio::test]
async fn restore_through_proxy_uses_container_network_and_no_restart_policy() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let tunnel_id = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(MANAGED_LABEL.into(), "true".into());
        tl.insert("cashpilot.role".into(), "tunnel".into());
        tl.insert("cashpilot.proxy".into(), "7".into());
        g.by_name.insert("cashpilot-tunnel-p7".into(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: "cashpilot-tunnel-p7".into(),
                image: "drumsergio/cashpilot-tunnel:3.9.0".into(),
                status: "running".into(),
                labels: tl,
                host_config: json!({}),
                mounts: vec![],
            },
        );
        tid
    };
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let mut state = make_state(docker, dir.path().to_path_buf());
    // Set isolation=on with no fence helper: a proxied restore joins container:<tunnel_id>,
    // so it must not require the LAN fence and must set RestartPolicy "no" + omit Hostname.
    Arc::get_mut(&mut state).unwrap().isolation_env = "on".into();
    guards::route_mark(dir.path(), "mysterium", 7).unwrap();

    // Build a valid tar archive for mysterium's critical folder (`myst-node`).
    let mut tar_buf = Vec::new();
    {
        let mut header = [0u8; 512];
        let name = b"myst-node/keystore.json";
        header[..name.len()].copy_from_slice(name);
        header[100..108].copy_from_slice(b"0000600\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let payload = b"{\"k\":1}";
        let size_oct = format!("{:011o}\0", payload.len());
        header[124..136].copy_from_slice(size_oct.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let csum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        let csum_str = format!("{csum:06o}\0 ");
        header[148..156].copy_from_slice(csum_str.as_bytes());
        tar_buf.extend_from_slice(&header);
        tar_buf.extend_from_slice(payload);
        let pad = 512 - (payload.len() % 512);
        tar_buf.extend(std::iter::repeat_n(0u8, pad));
        tar_buf.extend(std::iter::repeat_n(0u8, 1024));
    }

    let targets = restore::restore_targets(&state, "mysterium").unwrap();
    let folder = targets
        .keys()
        .next()
        .unwrap()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned();
    let mut archives = BTreeMap::new();
    archives.insert(folder, tar_buf);

    let mut vols: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (bind, vol) in targets {
        let mut entry = BTreeMap::new();
        entry.insert("bind".to_owned(), bind);
        entry.insert("mode".to_owned(), "rw".to_owned());
        vols.insert(vol, entry);
    }
    let spec = DeploySpec {
        image: "mysteriumnetwork/myst:latest".into(),
        env: BTreeMap::new(),
        ports: BTreeMap::new(),
        volumes: vols,
        network_mode: Some(format!("container:{tunnel_id}")),
        cap_add: Vec::new(),
        devices: Vec::new(),
        command: None,
        hostname: None,
        labels: BTreeMap::new(),
        resources: Default::default(),
        category: "bandwidth".into(),
        runtime: None,
        runtime_choice: None,
        moved_mounts: Vec::new(),
        instance: 1,
        expected_container: None,
        expected_container_explicit: false,
        replace_existing: false,
        approval: None,
        route_approval: None,
        wallet_seed: None,
        settle_seconds: 0.0,
        expect_image: String::new(),
        only_if_running: false,
    };

    let out = restore::restore_state(state.clone(), "mysterium".into(), archives, spec)
        .await
        .expect("proxied restore must succeed without requiring LAN fence");
    assert_eq!(
        out["started"],
        json!(true),
        "proxied restore must start: {out}"
    );

    let g = fake.lock().unwrap();
    let created = g
        .create_bodies
        .get("cashpilot-mysterium")
        .expect("restored container create body must be recorded");
    assert_eq!(
        created
            .pointer("/HostConfig/NetworkMode")
            .and_then(Value::as_str),
        Some(format!("container:{tunnel_id}").as_str()),
        "restored proxied container must use container:<tunnel_id>"
    );
    assert_eq!(
        created
            .pointer("/HostConfig/RestartPolicy/Name")
            .and_then(Value::as_str),
        Some("no"),
        "restored proxied container must use RestartPolicy no"
    );
    assert!(
        created.get("Hostname").is_none(),
        "restored proxied container must omit Hostname when joined"
    );
    srv.abort();
}

#[tokio::test]
async fn shutdown_wakes_a_caller_that_joined_a_running_reconcile() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    fake.lock().unwrap().list_delay = Some(Duration::from_millis(300));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let first = tokio::spawn(loops::run_fence_reconcile_isolated(state.clone()));
    let joined = tokio::spawn(loops::run_fence_reconcile_isolated(state.clone()));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while state.fence.reconcile_state.load(Ordering::Acquire) != lan_fence::RECONCILE_RUNNING_AGAIN
    {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    state.request_shutdown();
    let covered = tokio::time::timeout(Duration::from_secs(5), joined)
        .await
        .expect("the joined caller must not wait for its 30 s limit")
        .unwrap();
    assert!(!covered, "no pass covered the joined caller");
    first.await.unwrap();
    srv.abort();
}

#[tokio::test]
async fn proxied_background_work_ends_with_the_worker() {
    use cashpilot_worker::proxy_tunnel::status;
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    fake.lock().unwrap().list_delay = Some(Duration::from_secs(3));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    status::spawn_resume_proxied_work(state.clone());
    status::replace_soon(state.clone());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        Arc::strong_count(&state) >= 3,
        "both tasks must still wait for Docker"
    );
    state.request_shutdown();
    state
        .drain_background_rounds(tokio::time::Instant::now() + Duration::from_millis(50))
        .await;
    assert_eq!(Arc::strong_count(&state), 1, "a task outlived the shutdown");

    // Nothing new starts once the worker stops.
    status::spawn_resume_proxied_work(state.clone());
    status::replace_soon(state.clone());
    assert_eq!(Arc::strong_count(&state), 1);
    srv.abort();
}
