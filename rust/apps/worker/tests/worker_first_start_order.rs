//! A worker joins whichever container starts first: it takes the shared key when the server
//! writes it, and it retries soon while the server is still starting.

use std::{
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use cashpilot_worker::WorkerState;
use serde_json::json;
use tokio::net::TcpListener;

const SHARED: &str = "fixture-shared-key-late";
const ISSUED: &str = "fixture-issued-worker-key";

/// The `Authorization` value of every heartbeat, empty when none was sent.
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

/// A server that enrols a worker presenting the shared key and refuses everything else.
fn serve_ui(listener: TcpListener) -> Seen {
    let seen = Seen::default();
    let log = seen.clone();
    let app = Router::new().route(
        "/api/workers/heartbeat",
        post(move |headers: HeaderMap| async move {
            let sent = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            log.lock().unwrap().push(sent.clone());
            if sent == format!("Bearer {SHARED}") {
                Json(json!({"status": "ok", "worker_id": 1, "worker_key": ISSUED})).into_response()
            } else if sent == format!("Bearer {ISSUED}") {
                Json(json!({"status": "ok", "worker_id": 1})).into_response()
            } else {
                StatusCode::UNAUTHORIZED.into_response()
            }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await });
    seen
}

/// Start the worker the way its binary does, in `<root>/data` and `<root>/fleet`.
async fn start_worker(root: &Path, ui: SocketAddr, extra: &[(&str, &str)]) -> Arc<WorkerState> {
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
    let bound = cashpilot_worker::bind(&env, settings, [127, 0, 0, 1].into(), 0)
        .await
        .expect("bind");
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
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui = listener.local_addr().unwrap();
    let seen = serve_ui(listener);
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

#[tokio::test]
async fn worker_that_starts_before_the_server_listens_joins_within_seconds() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("fleet")).unwrap();
    std::fs::write(dir.path().join("fleet/.fleet_key"), SHARED).unwrap();
    // Reserve a port and release it: connections are refused until the server listens there.
    let ui = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let state = start_worker(dir.path(), ui, &[]).await;
    eventually("a refused heartbeat", Duration::from_secs(10), || {
        state.health.lock().unwrap().last_error.is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(
        state.health.lock().unwrap().consecutive_heartbeat_failures <= 1,
        "quick retries must not count as missed heartbeat intervals"
    );

    serve_ui(TcpListener::bind(ui).await.unwrap());
    eventually(
        "join once the server listens",
        Duration::from_secs(10),
        || joined(&state),
    )
    .await;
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
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ui = listener.local_addr().unwrap();
        let seen = serve_ui(listener);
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
