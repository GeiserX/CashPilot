//! A worker joins whichever container starts first: it takes the shared key when the server
//! writes it, and it retries soon while the server is still starting.

use std::{
    net::SocketAddr,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use cashpilot_worker::{BoundWorker, WorkerState, loops};
use serde_json::json;
use tokio::net::TcpListener;

const SHARED: &str = "fixture-shared-key-late";
const ISSUED: &str = "fixture-issued-worker-key";

/// The `Authorization` value of every heartbeat, empty when none was sent. The one report that
/// follows a "starting" one is left out: it comes on purpose, at a moment no test here controls.
type Seen = Arc<Mutex<Vec<String>>>;

async fn spawn_docker() -> SocketAddr {
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route("/containers/json", get(|| async { Json(json!([])) }))
        .route("/networks", get(|| async { Json(json!([])) }))
        .route("/info", get(|| async { Json(json!({})) }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

/// A server that enrols a worker presenting the shared key and refuses everything else. Until
/// `ready` it answers 503 after `delay`, as a proxy does for a server that is still starting.
async fn serve_ui(ready: Arc<AtomicBool>, delay: Duration) -> (SocketAddr, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Seen::default();
    let log = seen.clone();
    let follow_up_due = flag(false);
    let app = Router::new().route(
        "/api/workers/heartbeat",
        post(
            move |headers: HeaderMap, Json(body): Json<serde_json::Value>| async move {
                let sent = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let starting = body["system_info"]["starting"] == true;
                let follow_up = follow_up_due.swap(starting, Ordering::SeqCst) && !starting;
                if !follow_up {
                    log.lock().unwrap().push(sent.clone());
                }
                if !ready.load(Ordering::SeqCst) {
                    tokio::time::sleep(delay).await;
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                if sent == format!("Bearer {SHARED}") {
                    Json(json!({"status": "ok", "worker_id": 1, "worker_key": ISSUED}))
                        .into_response()
                } else if sent == format!("Bearer {ISSUED}") {
                    Json(json!({"status": "ok", "worker_id": 1})).into_response()
                } else {
                    StatusCode::UNAUTHORIZED.into_response()
                }
            },
        ),
    );
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, seen)
}

fn flag(value: bool) -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(value))
}

/// Prepare the worker the way its binary does, in `<root>/data` and `<root>/fleet`.
async fn bind_worker(root: &Path, ui: SocketAddr, extra: &[(&str, &str)]) -> BoundWorker {
    let (data, fleet) = (root.join("data"), root.join("fleet"));
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&fleet).unwrap();
    let ui_url = format!("http://{ui}");
    let docker = format!("tcp://{}", spawn_docker().await);
    let mut pairs = vec![
        ("CASHPILOT_DATA_DIR", data.to_str().unwrap()),
        ("CASHPILOT_FLEET_DIR", fleet.to_str().unwrap()),
        ("CASHPILOT_WORKER_NAME", "first-start"),
        ("CASHPILOT_UI_URL", ui_url.as_str()),
        ("CASHPILOT_EGRESS_DETECT", "off"),
        ("CASHPILOT_ISOLATION", "off"),
        ("DOCKER_HOST", docker.as_str()),
    ];
    pairs.extend_from_slice(extra);
    let env = cashpilot_config::Env::from_pairs(pairs);
    let settings = cashpilot_config::check::worker(&env, "first-start")
        .1
        .expect("valid worker settings");
    cashpilot_worker::bind(&env, settings, [127, 0, 0, 1].into(), 0)
        .await
        .expect("bind")
}

async fn start_worker(root: &Path, ui: SocketAddr, extra: &[(&str, &str)]) -> Arc<WorkerState> {
    let bound = bind_worker(root, ui, extra).await;
    let state = bound.state();
    tokio::spawn(bound.serve(std::future::pending()));
    state
}

async fn eventually(what: &str, limit: Duration, check: impl Fn() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < limit, "not within {limit:?}: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn joined(state: &WorkerState) -> bool {
    state.own_worker_key().is_some_and(|k| k.expose() == ISSUED) && !state.is_key_pending()
}

#[tokio::test]
async fn worker_that_starts_before_the_shared_key_exists_joins_without_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let key_file = dir.path().join("fleet/.fleet_key");
    let (ui, seen) = serve_ui(flag(true), Duration::ZERO).await;
    let state = start_worker(dir.path(), ui, &[]).await;

    eventually("first heartbeat", Duration::from_secs(10), || {
        !seen.lock().unwrap().is_empty()
    })
    .await;
    assert!(state.active_key().is_none());
    assert!(
        !key_file.exists(),
        "the worker must never write the shared key"
    );

    // Created, but not filled yet: still not a key.
    std::fs::write(&key_file, "").unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(state.active_key().is_none());
    assert_eq!(
        *seen.lock().unwrap(),
        [""],
        "waiting must not add heartbeats"
    );

    std::fs::write(&key_file, format!("{SHARED}\n")).unwrap();
    eventually(
        "join after the key appeared",
        Duration::from_secs(10),
        || joined(&state),
    )
    .await;
    assert_eq!(
        *seen.lock().unwrap(),
        [
            String::new(),
            format!("Bearer {SHARED}"),
            format!("Bearer {ISSUED}")
        ]
    );
    // Calls from the server are checked against the same state.
    assert_eq!(state.active_key().unwrap().expose(), ISSUED);
}

fn write_shared_key(root: &Path) {
    std::fs::create_dir_all(root.join("fleet")).unwrap();
    std::fs::write(root.join("fleet/.fleet_key"), SHARED).unwrap();
}

#[tokio::test]
async fn worker_that_starts_before_the_server_is_ready_joins_within_seconds() {
    let dir = tempfile::tempdir().unwrap();
    write_shared_key(dir.path());
    let ready = flag(false);
    let (ui, seen) = serve_ui(ready.clone(), Duration::ZERO).await;
    let state = start_worker(dir.path(), ui, &[]).await;
    eventually("an early second try", Duration::from_secs(10), || {
        seen.lock().unwrap().len() >= 2
    })
    .await;
    assert!(
        state.health.lock().unwrap().consecutive_heartbeat_failures <= 1,
        "quick retries must not count as missed heartbeat intervals"
    );

    ready.store(true, Ordering::SeqCst);
    eventually(
        "join once the server is ready",
        Duration::from_secs(10),
        || joined(&state),
    )
    .await;
}

/// Each try takes 1.5 s here, so the second one ends with the 6 s window. Counting tries instead
/// of time would start a third one at 9 s.
#[tokio::test]
async fn slow_server_does_not_stretch_the_quick_retries() {
    let dir = tempfile::tempdir().unwrap();
    write_shared_key(dir.path());
    let (ui, seen) = serve_ui(flag(false), Duration::from_millis(1500)).await;
    let state = bind_worker(dir.path(), ui, &[]).await.state();
    let running = tokio::spawn(loops::run_heartbeat_loop(
        state.clone(),
        Duration::from_secs(60),
        Duration::from_secs(6),
    ));
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert!((1..=2).contains(&seen.lock().unwrap().len()));
    {
        let health = state.health.lock().unwrap();
        assert!(!health.ui_connected && health.last_error.is_some());
        assert_eq!(
            health.consecutive_heartbeat_failures, 1,
            "the try that waits for the next interval counts"
        );
    }
    state.request_shutdown();
    tokio::time::timeout(Duration::from_secs(2), running)
        .await
        .expect("the loop stops while it waits")
        .unwrap();
}

#[tokio::test]
async fn shutdown_is_quick_while_waiting_for_the_key_or_for_the_server() {
    for with_key in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        if with_key {
            write_shared_key(dir.path());
        }
        let (ui, seen) = serve_ui(flag(false), Duration::ZERO).await;
        let state = bind_worker(dir.path(), ui, &[]).await.state();
        let running = tokio::spawn(loops::run_heartbeat_loop(
            state.clone(),
            Duration::from_secs(60),
            loops::JOIN_WINDOW,
        ));
        eventually("first heartbeat", Duration::from_secs(10), || {
            state.health.lock().unwrap().last_error.is_some()
        })
        .await;
        state.request_shutdown();
        tokio::time::timeout(Duration::from_secs(2), running)
            .await
            .unwrap_or_else(|_| panic!("still waiting, with_key={with_key}"))
            .unwrap();
        assert_eq!(seen.lock().unwrap().len(), 1, "with_key={with_key}");
    }
}

#[tokio::test]
async fn token_explicit_key_and_own_key_never_fall_back_to_the_shared_key_file() {
    type Case = (
        &'static str,
        &'static [(&'static str, &'static str)],
        Option<&'static str>,
        &'static str,
    );
    let cases: [Case; 3] = [
        (
            "enrollment token",
            &[("CASHPILOT_ENROLL_TOKEN", "cpe_fixture_token")],
            None,
            "Bearer cpe_fixture_token",
        ),
        (
            "explicit key",
            &[("CASHPILOT_API_KEY", "fixture-explicit-key")],
            None,
            "Bearer fixture-explicit-key",
        ),
        (
            "own key on disk",
            &[],
            Some("fixture-own-key"),
            "Bearer fixture-own-key",
        ),
    ];
    let mut running = Vec::new();
    for (name, extra, own, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        if let Some(own) = own {
            std::fs::write(dir.path().join("data/.worker_key"), own).unwrap();
        }
        let (ui, seen) = serve_ui(flag(true), Duration::ZERO).await;
        let state = start_worker(dir.path(), ui, extra).await;
        eventually(name, Duration::from_secs(10), || {
            !seen.lock().unwrap().is_empty()
        })
        .await;
        std::fs::write(dir.path().join("fleet/.fleet_key"), SHARED).unwrap();
        running.push((name, expected, dir, seen, state));
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    for (name, expected, _dir, seen, state) in &running {
        assert_eq!(*seen.lock().unwrap(), [*expected], "{name}");
        assert_ne!(
            state.active_key().as_ref().map(|k| k.expose()),
            Some(SHARED),
            "{name}"
        );
    }
}

/// After a machine start the first report goes out before Docker answers. The next one must
/// follow as soon as Docker is there, not a whole interval later.
#[tokio::test]
async fn worker_reports_again_as_soon_as_docker_is_ready() {
    let up = flag(false);
    let answers = up.clone();
    let docker = Router::new()
        .route("/containers/json", get(|| async { Json(json!([])) }))
        .route("/networks", get(|| async { Json(json!([])) }))
        .route("/info", get(|| async { Json(json!({})) }))
        .route(
            "/_ping",
            get(move || async move {
                if answers.load(Ordering::SeqCst) {
                    StatusCode::OK
                } else {
                    StatusCode::SERVICE_UNAVAILABLE
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_host = format!("tcp://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, docker).await });

    let reports = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let log = reports.clone();
    let ui = Router::new().route(
        "/api/workers/heartbeat",
        post(move |Json(body): Json<serde_json::Value>| async move {
            log.lock().unwrap().push(body["system_info"].clone());
            Json(json!({"status": "ok", "worker_id": 1}))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, ui).await });

    let dir = tempfile::tempdir().unwrap();
    let extra = [
        ("DOCKER_HOST", docker_host.as_str()),
        ("CASHPILOT_API_KEY", "fixture-explicit-key"),
    ];
    let state = start_worker(dir.path(), ui_addr, &extra).await;
    eventually("first report", Duration::from_secs(10), || {
        !reports.lock().unwrap().is_empty()
    })
    .await;
    up.store(true, Ordering::SeqCst);
    eventually("report with Docker", Duration::from_secs(10), || {
        reports.lock().unwrap().len() >= 2
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    state.request_shutdown();

    let reports = reports.lock().unwrap();
    assert_eq!(reports.len(), 2, "one extra report, not a stream of them");
    assert_eq!(reports[0]["docker_available"], false);
    assert_eq!(reports[0]["starting"], true);
    assert_eq!(reports[1]["docker_available"], true);
    assert!(reports[1].get("starting").is_none());
}
