//! Regression tests for worker locks, routing file serialization, compose-dir
//! symlink protection, start/retry serialization, non-blocking HTTP startup,
//! spawned locale propagation, and shutdown draining of detached loop rounds.

#[path = "common/mod.rs"]
mod common;

use std::{
    collections::HashMap,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{Method, Request, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state, guards, lifecycle,
    loops::{self, LoopConfig},
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use common::{FakeDockerState, spawn_fake_docker};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

fn default_auth() -> WorkerAuthConfig {
    WorkerAuthConfig {
        worker_key: Some(Secret::new("worker-own-key-test".to_owned())),
        fleet_key: Some(Secret::new("fleet-shared-key-test".to_owned())),
        key_pending: false,
        worker_name: "box-1".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    }
}

async fn send_with_lang(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    lang: Option<&str>,
    body: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = token {
        builder = builder.header("Authorization", format!("Bearer {tok}"));
    }
    if let Some(l) = lang {
        builder = builder.header("Accept-Language", l);
    }
    let req = if let Some(b) = body {
        builder
            .header("Content-Type", "application/json")
            .body(Body::from(b.to_owned()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

// ---------------------------------------------------------------------------
// Item 1: guards::route_release serializes concurrent read-modify-write
// ---------------------------------------------------------------------------

#[test]
fn route_release_serializes_concurrent_updates() {
    let tmp = tempfile::tempdir().unwrap();
    let routed_path = tmp.path().join(".routed");
    for round in 0..10 {
        let mut map = serde_json::Map::new();
        for i in 0..24 {
            map.insert(format!("slug-{i:02}"), json!(i + 1));
        }
        std::fs::write(&routed_path, serde_json::to_vec(&map).unwrap()).unwrap();

        let barrier = Arc::new(Barrier::new(24));
        let mut handles = Vec::with_capacity(24);
        for i in 0..24 {
            let dir = tmp.path().to_path_buf();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                guards::route_release(&dir, &format!("slug-{i:02}"));
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let raw = std::fs::read_to_string(&routed_path).unwrap();
        let parsed: HashMap<String, i64> = serde_json::from_str(&raw).unwrap_or_else(|e| {
            panic!("round {round}: .routed corrupted ({e}): {raw:?}");
        });
        assert!(
            parsed.is_empty(),
            "round {round}: lost updates left stale slugs in .routed: {parsed:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Item 3: compose folder check must apply to resolved symlink paths BEFORE
// allowed_volume_roots match
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn compose_dir_symlink_bypass_refused_before_allowed_root() {
    let tmp = tempfile::tempdir().unwrap();
    let allowed_root = tmp.path().join("allowed");
    let compose_dir = allowed_root.join("compose");
    std::fs::create_dir_all(&compose_dir).unwrap();
    let link_path = allowed_root.join("alias");
    std::os::unix::fs::symlink(&compose_dir, &link_path).unwrap();

    let fake = FakeDockerState::default();
    let docker = spawn_fake_docker(Arc::new(Mutex::new(fake))).await;
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.data_dir = tmp.path().to_path_buf();
    ws.compose_dir_env = compose_dir.to_string_lossy().into_owned();
    ws.allowed_volume_roots_env = allowed_root.to_string_lossy().into_owned();
    let app = build_worker_router_with_state(Arc::new(ws));

    let body_json = json!({
        "image": "honeygain/honeygain:latest",
        "volumes": {
            link_path.to_string_lossy().to_string(): {"bind": "/data", "mode": "rw"}
        }
    });
    let (st, body) = send_with_lang(
        &app,
        Method::POST,
        "/api/containers/honeygain/deploy",
        Some("worker-own-key-test"),
        None,
        Some(&body_json.to_string()),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "symlink into compose dir must be refused even under allowed_volume_roots: {body}"
    );
    let detail = body["detail"].to_string();
    assert!(
        detail.contains("CASHPILOT_COMPOSE_DIR") || detail.contains("compose"),
        "expected compose folder refusal, got: {body}"
    );
}

// ---------------------------------------------------------------------------
// Item 4a: lifecycle::start acquires route_lock first (bounded wait + 409 busy)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_waits_for_route_lock_before_starting() {
    let mut fake = FakeDockerState::default();
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        json!({
            "Id": "cid-hg-1",
            "Name": "/cashpilot-honeygain",
            "Names": ["/cashpilot-honeygain"],
            "State": {"Status": "exited", "Running": false},
            "HostConfig": {"NetworkMode": "bridge"},
            "Config": {"Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.instance": "1"
            }},
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.instance": "1"
            }
        }),
    );
    let docker_state = Arc::new(Mutex::new(fake));
    let docker = spawn_fake_docker(docker_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.data_dir = tmp.path().to_path_buf();
    let state = Arc::new(ws);

    let rlock = guards::route_lock(&state, "honeygain");
    let guard = rlock.lock_owned().await;

    let state_task = state.clone();
    let start_task = tokio::spawn(async move {
        lifecycle::start(state_task, "honeygain".to_owned(), HashMap::new()).await
    });

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        docker_state.lock().unwrap().started.is_empty(),
        "start must block on route_lock while deploy holds it"
    );

    drop(guard);
    let resp = tokio::time::timeout(Duration::from_secs(5), start_task)
        .await
        .expect("start did not finish after route_lock released")
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        docker_state.lock().unwrap().started,
        vec!["cashpilot-honeygain".to_owned()]
    );
}

/// A deploy holds the lock while it tries the new container. A stop or a restart in that time
/// would act on a container the deploy is about to replace or undo.
#[tokio::test]
async fn stop_and_restart_wait_for_a_running_deploy() {
    for action in ["stop", "restart"] {
        let mut fake = FakeDockerState::default();
        let labels = json!({
            "cashpilot.managed": "true",
            "cashpilot.service": "honeygain",
            "cashpilot.instance": "1"
        });
        fake.containers.insert(
            "cashpilot-honeygain".into(),
            json!({
                "Id": "cid-hg-1",
                "Name": "/cashpilot-honeygain",
                "Names": ["/cashpilot-honeygain"],
                "State": {"Status": "running", "Running": true},
                "HostConfig": {"NetworkMode": "bridge"},
                "Config": {"Labels": labels},
                "Labels": labels
            }),
        );
        let docker_state = Arc::new(Mutex::new(fake));
        let docker = spawn_fake_docker(docker_state.clone()).await;
        let tmp = tempfile::tempdir().unwrap();
        let mut ws = WorkerState::new(default_auth(), docker);
        ws.data_dir = tmp.path().to_path_buf();
        let state = Arc::new(ws);
        let deploy = guards::route_lock(&state, "honeygain").lock_owned().await;

        let task_state = state.clone();
        let task = tokio::spawn(async move {
            let slug = "honeygain".to_owned();
            if action == "stop" {
                lifecycle::stop(task_state, slug, HashMap::new()).await
            } else {
                lifecycle::restart(task_state, slug, HashMap::new()).await
            }
        });
        tokio::time::sleep(Duration::from_millis(120)).await;
        let touched = || {
            let docker = docker_state.lock().unwrap();
            [docker.stopped.clone(), docker.restarted.clone()].concat()
        };
        assert!(touched().is_empty(), "{action} did not wait for the deploy");

        drop(deploy);
        let resp = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the wait ends with the deploy")
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{action}");
        assert_eq!(touched(), ["cashpilot-honeygain"], "{action}");
        // The wait outlasts a whole image update: its 120 s trial, and two clean stops.
        assert!(
            guards::stop_wait(&state, "honeygain")
                > Duration::from_secs(120 + 2 * guards::stop_timeout(&state, "honeygain"))
        );
    }
}

#[tokio::test]
async fn start_answers_before_the_dashboard_gives_up() {
    let docker = spawn_fake_docker(Arc::new(Mutex::new(FakeDockerState::default()))).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.data_dir = tmp.path().to_path_buf();
    assert!(ws.start_wait < Duration::from_secs(30));
    ws.start_wait = Duration::from_millis(50);
    let state = Arc::new(ws);
    let _deploy = guards::route_lock(&state, "honeygain").lock_owned().await;
    let resp = tokio::time::timeout(
        Duration::from_secs(5),
        lifecycle::start(state.clone(), "honeygain".to_owned(), HashMap::new()),
    )
    .await
    .expect("start must not wait as long as a stop");
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let body = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap();
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("not restarted"), "{text}");
}

// ---------------------------------------------------------------------------
// Item 4b: retry loop skips when route_lock is taken and revalidates ID &
// failed state under the lock
// ---------------------------------------------------------------------------

#[tokio::test]
async fn failed_start_retry_skips_immediately_when_route_lock_held() {
    let mut fake = FakeDockerState::default();
    let container_json = json!({
        "Id": "cid-failed-1",
        "Name": "/cashpilot-honeygain",
        "Names": ["/cashpilot-honeygain"],
        "State": {"Status": "exited", "Running": false, "Error": "gofer filestore"},
        "HostConfig": {"NetworkMode": "bridge", "RestartPolicy": {"Name": "unless-stopped"}},
        "Config": {"Labels": {
            "cashpilot.managed": "true",
            "cashpilot.service": "honeygain",
            "cashpilot.instance": "1"
        }},
        "Labels": {
            "cashpilot.managed": "true",
            "cashpilot.service": "honeygain",
            "cashpilot.instance": "1"
        }
    });
    fake.containers
        .insert("cashpilot-honeygain".into(), container_json.clone());
    // Preserve State.Error on inspect (common::FakeDockerState overwrites State).
    let raw_inspect = serde_json::to_vec(&container_json).unwrap();
    fake.replies.insert(
        "GET /containers/cid-failed-1/json".into(),
        (StatusCode::OK, raw_inspect.clone()),
    );
    fake.replies.insert(
        "GET /containers/cashpilot-honeygain/json".into(),
        (StatusCode::OK, raw_inspect),
    );
    let docker_state = Arc::new(Mutex::new(fake));
    let docker = spawn_fake_docker(docker_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.data_dir = tmp.path().to_path_buf();
    let state = Arc::new(ws);

    let rlock = guards::route_lock(&state, "honeygain");
    let _guard = rlock.lock_owned().await;

    let started = tokio::time::timeout(
        Duration::from_millis(500),
        loops::start_failed_starts(&state),
    )
    .await
    .expect("retry loop must not wait on route_lock");
    assert!(
        started.is_empty(),
        "retry loop must skip container when route_lock is held: {started:?}"
    );
    assert!(docker_state.lock().unwrap().started.is_empty());
}

/// Runs one retry round against a Docker whose second look at the container differs from the
/// first: a new container, or the same one without its start error.
async fn retry_after_change(replaced: bool) {
    // Fake Docker that returns cid-old on first list+inspect, then swaps the canonical
    // container to cid-new before start_failed_starts resolves it under route_lock.
    struct SwapFake {
        inspects: AtomicUsize,
        started: Mutex<Vec<String>>,
        replaced: bool,
    }
    let st = Arc::new(SwapFake {
        inspects: AtomicUsize::new(0),
        started: Mutex::new(Vec::new()),
        replaced,
    });
    let app = Router::new()
        .route(
            "/containers/json",
            get(|State(st): State<Arc<SwapFake>>| async move {
                let n = st.inspects.load(Ordering::SeqCst);
                let id = if n == 0 || !st.replaced { "cid-old" } else { "cid-new" };
                Json(json!([{
                    "Id": id,
                    "Names": ["/cashpilot-honeygain"],
                    "State": "exited",
                    "Labels": {
                        "cashpilot.managed": "true",
                        "cashpilot.service": "honeygain",
                        "cashpilot.instance": "1"
                    }
                }]))
            }),
        )
        .route(
            "/containers/{id}/json",
            get(
                |State(st): State<Arc<SwapFake>>,
                 axum::extract::Path(id): axum::extract::Path<String>| async move {
                    let count = st.inspects.fetch_add(1, Ordering::SeqCst);
                    if count == 0 && id == "cid-old" {
                        return Json(json!({
                            "Id": "cid-old",
                            "Name": "/cashpilot-honeygain",
                            "State": {"Status": "exited", "Error": "gofer filestore"},
                            "HostConfig": {"NetworkMode": "bridge", "RestartPolicy": {"Name": "unless-stopped"}},
                            "Config": {"Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain",
                                "cashpilot.instance": "1"
                            }}
                        }))
                        .into_response();
                    }
                    let now = if st.replaced { "cid-new" } else { "cid-old" };
                    if id == "cashpilot-honeygain" || id == now {
                        return Json(json!({
                            "Id": now,
                            "Name": "/cashpilot-honeygain",
                            "State": {"Status": if st.replaced { "created" } else { "exited" }, "Error": ""},
                            "HostConfig": {"NetworkMode": "bridge", "RestartPolicy": {"Name": "unless-stopped"}},
                            "Config": {"Labels": {
                                "cashpilot.managed": "true",
                                "cashpilot.service": "honeygain",
                                "cashpilot.instance": "1"
                            }}
                        }))
                        .into_response();
                    }
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"message": "No such container"})),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/start",
            post(
                |State(st): State<Arc<SwapFake>>,
                 axum::extract::Path(id): axum::extract::Path<String>| async move {
                    st.started.lock().unwrap().push(id);
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(st.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let docker = DockerClient::new(DockerEndpoint::Tcp {
        host: "127.0.0.1".to_owned(),
        port: addr.port(),
    });
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.data_dir = tmp.path().to_path_buf();
    let state = Arc::new(ws);

    let started = loops::start_failed_starts(&state).await;
    assert!(
        started.is_empty(),
        "retry must start only what it checked: {started:?}"
    );
    assert!(
        st.started.lock().unwrap().is_empty(),
        "docker start must not be called: {:?}",
        st.started.lock().unwrap()
    );
}

#[tokio::test]
async fn failed_start_retry_refuses_to_start_replaced_container() {
    retry_after_change(true).await;
}

#[tokio::test]
async fn failed_start_retry_leaves_a_container_that_no_longer_failed() {
    retry_after_change(false).await;
}

// ---------------------------------------------------------------------------
// Item 7: spawned start and restart preserve request locale
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_and_restart_preserve_request_locale() {
    let mut fake = FakeDockerState::default();
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        json!({
            "Id": "cid-hg-loc",
            "Name": "/cashpilot-honeygain",
            "Names": ["/cashpilot-honeygain"],
            "State": {"Status": "exited", "Running": false},
            "HostConfig": {"NetworkMode": "bridge"},
            "Config": {"Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.instance": "1"
            }},
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.instance": "1"
            }
        }),
    );
    let docker = spawn_fake_docker(Arc::new(Mutex::new(fake))).await;
    let tmp = tempfile::tempdir().unwrap();
    // Mark honeygain as routed so start and restart return translated route_locked refusal.
    std::fs::write(tmp.path().join(".routed"), r#"{"honeygain": 1}"#).unwrap();

    let mut ws = WorkerState::new(default_auth(), docker);
    ws.data_dir = tmp.path().to_path_buf();
    let app = build_worker_router_with_state(Arc::new(ws));

    for path in [
        "/api/containers/honeygain/start",
        "/api/containers/honeygain/restart",
    ] {
        let (st_en, body_en) = send_with_lang(
            &app,
            Method::POST,
            path,
            Some("worker-own-key-test"),
            Some("en"),
            None,
        )
        .await;
        let (st_es, body_es) = send_with_lang(
            &app,
            Method::POST,
            path,
            Some("worker-own-key-test"),
            Some("es"),
            None,
        )
        .await;
        assert_eq!(st_en, StatusCode::FORBIDDEN);
        assert_eq!(st_es, StatusCode::FORBIDDEN);
        let msg_en = body_en["detail"]["message"].as_str().unwrap_or("");
        let msg_es = body_es["detail"]["message"].as_str().unwrap_or("");
        assert!(
            !msg_en.is_empty(),
            "{path}: missing English message: {body_en}"
        );
        assert!(
            !msg_es.is_empty(),
            "{path}: missing Spanish message: {body_es}"
        );
        assert_ne!(
            msg_en, msg_es,
            "{path}: expected Spanish translation to differ from English: en={body_en} es={body_es}"
        );
    }
}

// ---------------------------------------------------------------------------
// Item 8: LoopHandles::shutdown waits for in-flight detached rounds
// ---------------------------------------------------------------------------

#[tokio::test]
async fn loop_handles_shutdown_waits_for_in_flight_detached_round() {
    let entered = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let entered_c = entered.clone();
    let finished_c = finished.clone();

    let app = Router::new()
        .route("/_ping", get(|| async { (StatusCode::OK, "OK") }))
        .route(
            "/containers/json",
            get(move || {
                let entered = entered_c.clone();
                let finished = finished_c.clone();
                async move {
                    if !entered.swap(true, Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        finished.store(true, Ordering::SeqCst);
                    }
                    Json(json!([]))
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let docker = DockerClient::new(DockerEndpoint::Tcp {
        host: "127.0.0.1".to_owned(),
        port: addr.port(),
    });
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.data_dir = tmp.path().to_path_buf();
    ws.isolation_env = "off".to_owned();
    ws.egress_detect_off = true;
    ws.ui_url = String::new();
    let state = Arc::new(ws);

    let handles = loops::spawn_background_loops(
        state.clone(),
        LoopConfig {
            heartbeat_interval: Duration::from_secs(60),
            guard_interval: Duration::from_secs(60),
            fence_interval: Duration::from_secs(60),
            initial_docker_available: true,
        },
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !entered.load(Ordering::SeqCst) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "detached round never entered Docker call"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    state.request_shutdown();
    // Bound shutdown to 100ms while the detached round is blocked for 250ms:
    // LoopHandles::shutdown must also abort/reap tracked in-flight rounds so no
    // detached task outlives shutdown or keeps Arc<WorkerState> alive.
    handles.shutdown(Duration::from_millis(100)).await;

    // Wait briefly for aborted task drop; with untracked detached rounds, strong_count
    // stays > 1 until the 250ms sleep finishes.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        Arc::strong_count(&state),
        1,
        "LoopHandles::shutdown left a detached round holding WorkerState alive (finished={})",
        finished.load(Ordering::SeqCst)
    );
}

#[tokio::test]
async fn proxied_start_answers_before_the_dashboard_gives_up() {
    let docker = spawn_fake_docker(Arc::new(Mutex::new(FakeDockerState::default()))).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.data_dir = tmp.path().to_path_buf();
    ws.start_wait = Duration::from_millis(50);
    let state = Arc::new(ws);
    let _deploy = guards::route_lock(&state, "honeygain").lock_owned().await;
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        cashpilot_worker::proxy_tunnel::ops::start(
            &state,
            "honeygain",
            3,
            None,
            None,
            None,
            None,
            false,
        ),
    )
    .await
    .expect("a proxied start must not wait without a limit")
    .expect_err("a busy service must refuse the start");
    assert!(err.message().contains("not restarted"), "{err:?}");
}

/// While a redeploy waits out a slow start, the old node sits aside and the new one is starting.
/// A Stop that looked the node up before the lock would stop the one the redeploy removes.
#[tokio::test]
async fn a_stop_looks_the_node_up_only_once_a_redeploy_lets_go() {
    for (slug, waits) in [("mysterium", true), ("honeygain", false)] {
        let node = |id: &str| {
            let labels = json!({"cashpilot.managed": "true", "cashpilot.service": slug});
            json!({
                "Id": id,
                "Name": format!("/cashpilot-{slug}"),
                "Names": [format!("/cashpilot-{slug}")],
                "State": "running",
                "HostConfig": {"NetworkMode": "bridge"},
                "Config": {"Labels": labels},
                "Labels": labels,
            })
        };
        let name = format!("cashpilot-{slug}");
        let mut fake = FakeDockerState::default();
        fake.containers.insert(name.clone(), node("old-node"));
        let fake = Arc::new(Mutex::new(fake));
        let docker = spawn_fake_docker(fake.clone()).await;
        let tmp = tempfile::tempdir().unwrap();
        let mut ws = WorkerState::new(default_auth(), docker);
        ws.data_dir = tmp.path().to_path_buf();
        let state = Arc::new(ws);

        let redeploy = state.gated_lock.lock().await;
        let stop = tokio::spawn(lifecycle::stop(
            state.clone(),
            slug.to_owned(),
            HashMap::new(),
        ));
        if waits {
            tokio::time::sleep(Duration::from_millis(150)).await;
            let asked = fake.lock().unwrap().requests.clone();
            assert!(asked.is_empty(), "looked up during the redeploy: {asked:?}");
            fake.lock()
                .unwrap()
                .containers
                .insert(name, node("new-node"));
            drop(redeploy);
        }
        // A service without the fence takes no such lock.
        let answer = tokio::time::timeout(Duration::from_secs(5), stop).await;
        let answer = answer.expect("the stop did not finish").unwrap();
        assert_eq!(answer.status(), StatusCode::OK, "{slug}");
        let asked = fake.lock().unwrap().requests.clone();
        let stopped = if waits { "new-node" } else { "old-node" };
        assert!(
            asked
                .iter()
                .any(|r| r.starts_with(&format!("POST /containers/{stopped}/stop"))),
            "{slug}: {asked:?}"
        );
    }
}
