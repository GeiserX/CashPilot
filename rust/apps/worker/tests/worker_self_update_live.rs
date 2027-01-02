//! Live mock-Docker HTTP integration tests for `POST /api/update/self`,
//! porting the 3.x test suites from `tests/test_update_feature.py` and
//! `tests/test_socket_proxy.py`. Never talks to a real Docker daemon or runs
//! the update helper.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path as AxumPath, Query, State as AxumState},
    http::{Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state,
    guards::{DOWNGRADE_LABEL, UPDATER_NAME},
    proxy_tunnel::{
        markers::{self, MOVE_MARKER, PROMOTION_MARKER},
        tunnel_mgr::{downgrade_running, refuse_during_downgrade},
    },
    self_update::{
        Binding, PREFLIGHT_OUT, UPDATER_IMAGE, port_drift, published_from_config,
        published_from_container,
    },
    tar::{FileEntry, write_files},
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint, PROXY_SOCKET_DIR};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

const PROXY_SOCKET: &str = "unix:///run/cashpilot-docker/docker.sock";
const PROXY_VOLUME: &str = "cashpilot-docker-api-owned";

fn make_docker_frame(stream: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.push(stream);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn tar_single_file(name: &str, content: &[u8]) -> Vec<u8> {
    write_files(&[FileEntry {
        name,
        data: content,
        mode: 0o600,
        uid: 0,
        gid: 0,
        mtime: 0,
    }])
}

fn default_auth() -> WorkerAuthConfig {
    WorkerAuthConfig {
        worker_key: Some(Secret::new("fixture-worker-key")),
        fleet_key: Some(Secret::new("fixture-fleet-key")),
        key_pending: false,
        worker_name: "box-1".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    }
}

fn compose_labels() -> Value {
    json!({
        "com.docker.compose.project": "cashpilot",
        "com.docker.compose.service": "cashpilot-worker",
        "com.docker.compose.project.working_dir": "/srv/cashpilot",
        "com.docker.compose.project.config_files": "/srv/cashpilot/docker-compose.yml,/srv/cashpilot/override.yml",
    })
}

fn ui_labels() -> Value {
    json!({
        "com.docker.compose.project": "cashpilot",
        "com.docker.compose.service": "cashpilot-ui",
    })
}

fn fake_container(
    id: &str,
    status: &str,
    labels: Value,
    image: &str,
    port_bindings: Value,
    mounts: Value,
) -> Value {
    json!({
        "Id": id,
        "State": { "Status": status },
        "Config": {
            "Image": image,
            "Labels": labels,
        },
        "HostConfig": {
            "PortBindings": port_bindings,
        },
        "Mounts": mounts,
    })
}

fn worker_container(labels: Value) -> Value {
    fake_container(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "running",
        labels,
        "drumsergio/cashpilot-worker:3.7.0",
        json!({}),
        json!([]),
    )
}

fn ui_bindings(host_ip: &str, host_port: &str) -> Value {
    json!({
        "8080/tcp": [{ "HostIp": host_ip, "HostPort": host_port }]
    })
}

fn ui_port_cfg(host_ip: &str, published: &str) -> Value {
    json!([{
        "target": 8080,
        "published": published,
        "host_ip": host_ip,
        "protocol": "tcp",
    }])
}

fn default_resolved_cfg() -> Value {
    json!({
        "name": "cashpilot",
        "services": {
            "cashpilot-worker": {}
        }
    })
}

fn proxy_ok_cfg() -> Value {
    json!({
        "name": "cashpilot",
        "services": {
            "cashpilot-worker": {
                "security_opt": ["no-new-privileges:true"]
            }
        }
    })
}

#[derive(Clone, Debug)]
struct CreatedCall {
    name: Option<String>,
    body: Value,
}

type InspectHook = Arc<dyn Fn(&str) + Send + Sync>;

struct MockDocker {
    ping_status: StatusCode,
    containers: BTreeMap<String, Value>,
    leftover_checks: Vec<Value>,
    image_present: bool,
    image_inspect_error: Option<(StatusCode, Value)>,
    image_inspect_delay: Option<Duration>,
    image_pull_error: Option<(StatusCode, Value)>,
    image_pull_delay: Option<Duration>,
    preflight_create_error: Option<(StatusCode, Value)>,
    preflight_start_error: Option<(StatusCode, Value)>,
    preflight_wait_code: i64,
    preflight_wait_delay: Option<Duration>,
    preflight_stderr: Vec<u8>,
    preflight_archive: Option<Vec<u8>>,
    updater_create_error: Option<(StatusCode, Value)>,
    updater_create_delay: Option<Duration>,
    updater_start_error: Option<(StatusCode, Value)>,
    updater_start_delay: Option<Duration>,
    updater_created_status: String,
    updater_inspect_error: Option<(StatusCode, Value)>,
    inspect_delays: BTreeMap<String, Duration>,
    inspect_errors: BTreeMap<String, StatusCode>,
    inspect_hook: Option<InspectHook>,
    // Recorded calls:
    events: Vec<String>,
    creates: Vec<CreatedCall>,
    starts: Vec<String>,
    removes: Vec<(String, bool)>,
    logs_queries: Vec<(String, BTreeMap<String, String>)>,
    archive_paths: Vec<(String, String)>,
    image_inspects: Vec<String>,
    image_pulls: Vec<String>,
    list_filters: Vec<Option<String>>,
    next_id: usize,
}

impl Default for MockDocker {
    fn default() -> Self {
        let cfg_bytes = serde_json::to_vec(&default_resolved_cfg()).unwrap();
        let mut containers = BTreeMap::new();
        containers.insert(
            "cashpilot-worker".to_owned(),
            worker_container(compose_labels()),
        );
        Self {
            ping_status: StatusCode::OK,
            containers,
            leftover_checks: Vec::new(),
            image_present: true,
            image_inspect_error: None,
            image_inspect_delay: None,
            image_pull_error: None,
            image_pull_delay: None,
            preflight_create_error: None,
            preflight_start_error: None,
            preflight_wait_code: 0,
            preflight_wait_delay: None,
            preflight_stderr: Vec::new(),
            preflight_archive: Some(tar_single_file("cashpilot-compose-config.json", &cfg_bytes)),
            updater_create_error: None,
            updater_create_delay: None,
            updater_start_error: None,
            updater_start_delay: None,
            updater_created_status: "running".to_owned(),
            updater_inspect_error: None,
            inspect_delays: BTreeMap::new(),
            inspect_errors: BTreeMap::new(),
            inspect_hook: None,
            events: Vec::new(),
            creates: Vec::new(),
            starts: Vec::new(),
            removes: Vec::new(),
            logs_queries: Vec::new(),
            archive_paths: Vec::new(),
            image_inspects: Vec::new(),
            image_pulls: Vec::new(),
            list_filters: Vec::new(),
            next_id: 1,
        }
    }
}

impl MockDocker {
    fn set_resolved_cfg(&mut self, cfg: &Value) {
        let bytes = serde_json::to_vec(cfg).unwrap();
        self.preflight_archive = Some(tar_single_file("cashpilot-compose-config.json", &bytes));
    }

    fn updater_create(&self) -> Option<&CreatedCall> {
        self.creates
            .iter()
            .find(|c| c.name.as_deref() == Some(UPDATER_NAME))
    }

    fn preflight_create(&self) -> Option<&CreatedCall> {
        self.creates.iter().find(|c| c.name.is_none())
    }
}

async fn spawn_mock_docker(mock: Arc<Mutex<MockDocker>>) -> DockerClient {
    let app = Router::new()
        .route("/_ping", get(mock_ping))
        .route("/containers/json", get(mock_list_containers))
        .route("/containers/create", post(mock_create_container))
        .route("/containers/{id}/json", get(mock_inspect_container))
        .route("/containers/{id}/start", post(mock_start_container))
        .route("/containers/{id}/wait", post(mock_wait_container))
        .route("/containers/{id}/logs", get(mock_logs_container))
        .route("/containers/{id}/archive", get(mock_archive_container))
        .route("/containers/{id}", delete(mock_remove_container))
        .route("/images/create", post(mock_pull_image))
        .route("/images/{*rest}", get(mock_inspect_image))
        .with_state(mock);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    DockerClient::new(DockerEndpoint::Tcp {
        host: "127.0.0.1".to_owned(),
        port: addr.port(),
    })
}

async fn mock_ping(AxumState(m): AxumState<Arc<Mutex<MockDocker>>>) -> Response {
    let status = m.lock().unwrap().ping_status;
    if status == StatusCode::OK {
        (StatusCode::OK, "OK").into_response()
    } else {
        (status, Json(json!({"message": "daemon error"}))).into_response()
    }
}

async fn mock_list_containers(
    AxumState(m): AxumState<Arc<Mutex<MockDocker>>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let mut guard = m.lock().unwrap();
    guard.list_filters.push(q.get("filters").cloned());
    guard.events.push("list".to_owned());
    Json(Value::Array(guard.leftover_checks.clone())).into_response()
}

async fn mock_inspect_container(
    AxumState(m): AxumState<Arc<Mutex<MockDocker>>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let (delay, hook) = {
        let guard = m.lock().unwrap();
        (
            guard.inspect_delays.get(&id).copied(),
            guard.inspect_hook.clone(),
        )
    };
    if let Some(h) = hook {
        h(&id);
    }
    if let Some(d) = delay {
        tokio::time::sleep(d).await;
    }
    let guard = m.lock().unwrap();
    if id == UPDATER_NAME
        && let Some((status, ref body)) = guard.updater_inspect_error
    {
        return (status, Json(body.clone())).into_response();
    }
    if let Some(status) = guard.inspect_errors.get(&id) {
        return (*status, Json(json!({"message": "fixture error"}))).into_response();
    }
    if let Some(c) = guard.containers.get(&id) {
        return Json(c.clone()).into_response();
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({"message": format!("No such container: {id}")})),
    )
        .into_response()
}

async fn mock_create_container(
    AxumState(m): AxumState<Arc<Mutex<MockDocker>>>,
    Query(q): Query<BTreeMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    let name = q.get("name").cloned();
    let is_updater = name.as_deref() == Some(UPDATER_NAME);
    let delay = {
        let mut guard = m.lock().unwrap();
        guard.events.push(format!(
            "create:{}",
            name.as_deref().unwrap_or("<preflight>")
        ));
        guard.creates.push(CreatedCall {
            name: name.clone(),
            body: body.clone(),
        });
        if is_updater {
            guard.updater_create_delay
        } else {
            None
        }
    };
    if let Some(d) = delay {
        tokio::time::sleep(d).await;
    }
    let mut guard = m.lock().unwrap();
    if is_updater {
        if let Some((status, ref err)) = guard.updater_create_error {
            return (status, Json(err.clone())).into_response();
        }
        let cid = "u".repeat(64);
        let labels = body.get("Labels").cloned().unwrap_or_else(|| json!({}));
        let status_word = guard.updater_created_status.clone();
        guard.containers.insert(
            UPDATER_NAME.to_owned(),
            fake_container(
                &cid,
                &status_word,
                labels,
                UPDATER_IMAGE,
                json!({}),
                json!([]),
            ),
        );
        return (StatusCode::CREATED, Json(json!({"Id": cid}))).into_response();
    }
    if let Some((status, ref err)) = guard.preflight_create_error {
        return (status, Json(err.clone())).into_response();
    }
    let n = guard.next_id;
    guard.next_id += 1;
    let cid = format!("preflight-{n:054}");
    (StatusCode::CREATED, Json(json!({"Id": cid}))).into_response()
}

async fn mock_start_container(
    AxumState(m): AxumState<Arc<Mutex<MockDocker>>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let is_updater = id.starts_with("uuuu");
    let delay = {
        let mut guard = m.lock().unwrap();
        guard.starts.push(id.clone());
        guard.events.push(format!("start:{id}"));
        if is_updater {
            guard.updater_start_delay
        } else {
            None
        }
    };
    if let Some(d) = delay {
        tokio::time::sleep(d).await;
    }
    let guard = m.lock().unwrap();
    if is_updater {
        if let Some((status, ref err)) = guard.updater_start_error {
            return (status, Json(err.clone())).into_response();
        }
    } else if let Some((status, ref err)) = guard.preflight_start_error {
        return (status, Json(err.clone())).into_response();
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn mock_wait_container(
    AxumState(m): AxumState<Arc<Mutex<MockDocker>>>,
    AxumPath(_id): AxumPath<String>,
) -> Response {
    let (delay, code) = {
        let guard = m.lock().unwrap();
        (guard.preflight_wait_delay, guard.preflight_wait_code)
    };
    if let Some(d) = delay {
        tokio::time::sleep(d).await;
    }
    Json(json!({"StatusCode": code})).into_response()
}

async fn mock_logs_container(
    AxumState(m): AxumState<Arc<Mutex<MockDocker>>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let mut guard = m.lock().unwrap();
    guard.logs_queries.push((id, q));
    let frame = if guard.preflight_stderr.is_empty() {
        Vec::new()
    } else {
        make_docker_frame(2, &guard.preflight_stderr)
    };
    (StatusCode::OK, frame).into_response()
}

async fn mock_archive_container(
    AxumState(m): AxumState<Arc<Mutex<MockDocker>>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let mut guard = m.lock().unwrap();
    let path = q.get("path").cloned().unwrap_or_default();
    guard.archive_paths.push((id, path));
    match &guard.preflight_archive {
        Some(bytes) => (StatusCode::OK, bytes.clone()).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({"message": "not found"}))).into_response(),
    }
}

async fn mock_remove_container(
    AxumState(m): AxumState<Arc<Mutex<MockDocker>>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let force = q.get("force").is_some_and(|v| v == "1" || v == "true");
    let mut guard = m.lock().unwrap();
    guard.removes.push((id.clone(), force));
    guard.events.push(format!("remove:{id}"));
    if guard.containers.remove(&id).is_none() {
        let key_by_id = guard
            .containers
            .iter()
            .find(|(_, v)| v.get("Id").and_then(Value::as_str) == Some(id.as_str()))
            .map(|(k, _)| k.clone());
        if let Some(k) = key_by_id {
            guard.containers.remove(&k);
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn mock_inspect_image(
    AxumState(m): AxumState<Arc<Mutex<MockDocker>>>,
    AxumPath(rest): AxumPath<String>,
) -> Response {
    let image_ref = rest.strip_suffix("/json").unwrap_or(&rest).to_owned();
    let delay = {
        let mut guard = m.lock().unwrap();
        guard.image_inspects.push(image_ref.clone());
        guard.events.push(format!("image_get:{image_ref}"));
        guard.image_inspect_delay
    };
    if let Some(d) = delay {
        tokio::time::sleep(d).await;
    }
    let guard = m.lock().unwrap();
    if let Some((status, ref err)) = guard.image_inspect_error {
        return (status, Json(err.clone())).into_response();
    }
    if guard.image_present {
        return Json(json!({"Id": "sha256:helper"})).into_response();
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({"message": format!("owner policy could not resolve image \"{image_ref}\" referenced by container Image")})),
    )
        .into_response()
}

async fn mock_pull_image(
    AxumState(m): AxumState<Arc<Mutex<MockDocker>>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let from_image = q.get("fromImage").cloned().unwrap_or_default();
    let delay = {
        let mut guard = m.lock().unwrap();
        guard.image_pulls.push(from_image.clone());
        guard.events.push(format!("image_pull:{from_image}"));
        guard.image_pull_delay
    };
    if let Some(d) = delay {
        tokio::time::sleep(d).await;
    }
    let guard = m.lock().unwrap();
    if let Some((status, ref err)) = guard.image_pull_error {
        return (status, Json(err.clone())).into_response();
    }
    (StatusCode::OK, "{\"status\":\"Pull complete\"}\n").into_response()
}

async fn post_update_self(app: &Router, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri("/api/update/self");
    if let Some(tok) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

async fn build_worker(
    mock: Arc<Mutex<MockDocker>>,
    configure: impl FnOnce(&mut WorkerState),
) -> (Arc<WorkerState>, Router) {
    let docker = spawn_mock_docker(mock).await;
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.hostname = "worker-host".to_owned();
    ws.version = "3.7.0".to_owned();
    configure(&mut ws);
    let state = Arc::new(ws);
    let app = build_worker_router_with_state(state.clone());
    (state, app)
}

fn binds_of(call: &CreatedCall) -> Vec<String> {
    call.body
        .pointer("/HostConfig/Binds")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn env_map_of(call: &CreatedCall) -> BTreeMap<String, String> {
    call.body
        .get("Env")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .filter_map(|entry| entry.split_once('='))
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect()
        })
        .unwrap_or_default()
}

// ===========================================================================
// Auth + Upgrade lock
// ===========================================================================

#[tokio::test]
async fn update_self_requires_auth_and_respects_upgrade_lock() {
    let mock = Arc::new(Mutex::new(MockDocker::default()));
    let (_state, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, _) = post_update_self(&app, Some("wrong-key")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Upgrade lock refuses before touching Docker (ping is never even called).
    for mode in ["announce", "typo", "  "] {
        let m = Arc::new(Mutex::new(MockDocker {
            ping_status: StatusCode::INTERNAL_SERVER_ERROR,
            ..MockDocker::default()
        }));
        let (_s, app) = build_worker(m.clone(), |ws| {
            ws.upgrade_mode = Some(mode.to_owned());
        })
        .await;
        let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
        assert_eq!(status, StatusCode::CONFLICT, "mode={mode:?}");
        assert_eq!(body["detail"]["error"], "self_update_unavailable");
        assert!(
            body["detail"]["message"]
                .as_str()
                .unwrap()
                .contains("CASHPILOT_UPGRADE_MODE")
        );
        assert!(m.lock().unwrap().creates.is_empty());
    }

    // "managed" unlocks.
    let m = Arc::new(Mutex::new(MockDocker::default()));
    let (_s, app) = build_worker(m.clone(), |ws| {
        ws.upgrade_mode = Some(" Managed ".to_owned());
    })
    .await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "updating");
}

// ===========================================================================
// TestSpawnSelfUpdate
// ===========================================================================

#[tokio::test]
async fn spawns_the_pinned_helper_with_only_derived_values() {
    let mock = Arc::new(Mutex::new(MockDocker::default()));
    let (_state, app) = build_worker(mock.clone(), |_| {}).await;

    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "updating");
    assert_eq!(body["updater_id"], "uuuuuuuuuuuu");
    assert_eq!(body["working_dir"], "/srv/cashpilot");
    assert_eq!(body["services"], json!(["cashpilot-worker"]));

    let g = mock.lock().unwrap();
    let call = g.updater_create().expect("updater created");
    assert_eq!(call.body["Image"], UPDATER_IMAGE);
    assert!(UPDATER_IMAGE.contains(':') && !UPDATER_IMAGE.ends_with(":latest"));
    let cmd: Vec<&str> = call.body["Cmd"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(&cmd[..2], &["sh", "-c"]);
    let script = cmd[2];
    assert!(script.contains("docker compose config"));
    assert!(script.contains("is not set"));
    assert!(script.contains("docker compose pull cashpilot-worker"));
    assert!(script.contains("docker compose up -d --no-deps cashpilot-worker"));
    let binds = binds_of(call);
    assert_eq!(
        binds,
        vec![
            "/var/run/docker.sock:/var/run/docker.sock:rw",
            "/srv/cashpilot:/srv/cashpilot:rw",
        ]
    );
    assert_eq!(call.body["WorkingDir"], "/srv/cashpilot");
    let env = env_map_of(call);
    assert_eq!(
        env.get("COMPOSE_FILE").map(String::as_str),
        Some("/srv/cashpilot/docker-compose.yml:/srv/cashpilot/override.yml")
    );
    assert_eq!(
        env.get("COMPOSE_PROJECT_NAME").map(String::as_str),
        Some("cashpilot")
    );
    assert_eq!(call.name.as_deref(), Some(UPDATER_NAME));
    assert_eq!(call.body["HostConfig"]["AutoRemove"], json!(true));
    assert_eq!(
        call.body["HostConfig"]["SecurityOpt"],
        json!(["no-new-privileges:true"])
    );
}

#[tokio::test]
async fn preflight_resolves_config_without_socket_and_never_reads_stdout() {
    let mock = Arc::new(Mutex::new(MockDocker::default()));
    let (_state, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);

    let g = mock.lock().unwrap();
    let pre = g.preflight_create().expect("preflight created");
    assert_eq!(pre.body["Image"], UPDATER_IMAGE);
    assert_eq!(
        pre.body["Cmd"],
        json!([
            "docker",
            "compose",
            "config",
            "--format",
            "json",
            "-o",
            PREFLIGHT_OUT,
            "cashpilot-worker",
        ])
    );
    assert_eq!(binds_of(pre), vec!["/srv/cashpilot:/srv/cashpilot:ro"]);
    assert!(pre.name.is_none());
    assert_eq!(env_map_of(pre), env_map_of(g.updater_create().unwrap()));
    assert_eq!(g.archive_paths.len(), 1);
    assert_eq!(g.archive_paths[0].1, PREFLIGHT_OUT);
    assert!(!g.logs_queries.is_empty());
    for (_, q) in &g.logs_queries {
        assert_eq!(q.get("stdout").map(String::as_str), Some("0"));
        assert_eq!(q.get("stderr").map(String::as_str), Some("1"));
    }
    assert!(
        g.removes
            .iter()
            .any(|(id, force)| id.starts_with("preflight-") && *force)
    );
}

#[tokio::test]
async fn leftover_check_containers_are_removed_before_new_check() {
    let m = MockDocker {
        leftover_checks: vec![json!({"Id": "old-check-1"})],
        ..MockDocker::default()
    };
    let mock = Arc::new(Mutex::new(m));
    let (_state, app) = build_worker(mock.clone(), |_| {}).await;

    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    let g = mock.lock().unwrap();
    let remove_pos = g
        .events
        .iter()
        .position(|e| e == "remove:old-check-1")
        .expect("old check removed");
    let create_pos = g
        .events
        .iter()
        .position(|e| e == "create:<preflight>")
        .expect("preflight created");
    assert!(remove_pos < create_pos);
    assert!(
        g.list_filters
            .iter()
            .flatten()
            .any(|f| f.contains("cashpilot.updater=check"))
    );
}

#[tokio::test]
async fn env_file_install_passes_files_and_handles_drift_and_relative_paths() {
    // 1. Valid env files inside and outside working_dir
    let mut labels = compose_labels();
    labels["com.docker.compose.project.environment_file"] =
        json!("/srv/cashpilot/prod.env,/mnt/appdata/cashpilot.env");
    let mut m = MockDocker::default();
    m.containers
        .insert("cashpilot-worker".into(), worker_container(labels));
    let mock = Arc::new(Mutex::new(m));
    let (_state, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    {
        let g = mock.lock().unwrap();
        let pre = g.preflight_create().unwrap();
        let upd = g.updater_create().unwrap();
        for call in [pre, upd] {
            assert_eq!(
                env_map_of(call)
                    .get("COMPOSE_ENV_FILES")
                    .map(String::as_str),
                Some("/srv/cashpilot/prod.env,/mnt/appdata/cashpilot.env")
            );
            let binds = binds_of(call);
            assert!(
                binds.contains(
                    &"/mnt/appdata/cashpilot.env:/mnt/appdata/cashpilot.env:ro".to_owned()
                )
            );
            assert!(!binds.iter().any(|b| b.contains("/srv/cashpilot/prod.env")));
        }
        assert!(binds_of(pre).contains(&"/srv/cashpilot:/srv/cashpilot:ro".to_owned()));
        assert!(binds_of(upd).contains(&"/srv/cashpilot:/srv/cashpilot:rw".to_owned()));
    }

    // 2. Env file install with port drift names the env file
    let mut labels2 = compose_labels();
    labels2["com.docker.compose.project.environment_file"] = json!("/mnt/appdata/cashpilot.env");
    let mut m2 = MockDocker::default();
    m2.containers
        .insert("cashpilot-worker".into(), worker_container(labels2));
    m2.containers.insert(
        "cashpilot-ui".into(),
        fake_container(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "running",
            ui_labels(),
            "drumsergio/cashpilot:3.7.0",
            ui_bindings("127.0.0.1", "8088"),
            json!([]),
        ),
    );
    m2.set_resolved_cfg(&json!({
        "name": "cashpilot",
        "services": {
            "cashpilot-worker": {},
            "cashpilot-ui": { "ports": ui_port_cfg("127.0.0.1", "8080") }
        }
    }));
    let mock2 = Arc::new(Mutex::new(m2));
    let (_s, app2) = build_worker(mock2.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app2, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let msg = body["detail"]["message"].as_str().unwrap();
    assert!(msg.contains("/mnt/appdata/cashpilot.env"), "{msg}");
    assert!(mock2.lock().unwrap().updater_create().is_none());

    // 3. Relative / Windows env file path refused before running anything
    let mut labels3 = compose_labels();
    labels3["com.docker.compose.project.environment_file"] = json!("C:\\cp\\.env");
    let mut m3 = MockDocker::default();
    m3.containers
        .insert("cashpilot-worker".into(), worker_container(labels3));
    let mock3 = Arc::new(Mutex::new(m3));
    let (_s, app3) = build_worker(mock3.clone(), |_| {}).await;
    let (status, _) = post_update_self(&app3, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(mock3.lock().unwrap().creates.is_empty());
}

#[tokio::test]
async fn refuses_non_compose_missing_self_windows_path_missing_service_and_running_updater() {
    // 1. No compose labels
    let mut m = MockDocker::default();
    m.containers
        .insert("cashpilot-worker".into(), worker_container(json!({})));
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("not managed by Docker Compose")
    );
    assert!(mock.lock().unwrap().creates.is_empty());

    // 2. Cannot see own container
    let mut m = MockDocker::default();
    m.containers.clear();
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("cannot identify its own container")
    );
    assert!(mock.lock().unwrap().creates.is_empty());

    // 3. Windows working_dir
    let mut labels = compose_labels();
    labels["com.docker.compose.project.working_dir"] = json!("C:\\Users\\me\\cashpilot");
    let mut m = MockDocker::default();
    m.containers
        .insert("cashpilot-worker".into(), worker_container(labels));
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let msg = body["detail"]["message"].as_str().unwrap();
    assert!(msg.contains("Windows") && msg.contains("docker compose pull"));
    assert!(mock.lock().unwrap().creates.is_empty());

    // 4. Missing com.docker.compose.service
    let mut labels = compose_labels();
    labels
        .as_object_mut()
        .unwrap()
        .remove("com.docker.compose.service");
    let mut m = MockDocker::default();
    m.containers
        .insert("cashpilot-worker".into(), worker_container(labels));
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("scoped")
    );
    assert!(mock.lock().unwrap().creates.is_empty());

    // 5. Running updater refuses before preflight
    let mut m = MockDocker::default();
    m.containers.insert(
        UPDATER_NAME.into(),
        fake_container(
            "old-u",
            "running",
            json!({}),
            UPDATER_IMAGE,
            json!({}),
            json!([]),
        ),
    );
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("already running")
    );
    assert!(mock.lock().unwrap().creates.is_empty());

    // 6. Exited leftover updater is removed by its ID (never by name), then spawns
    let mut m = MockDocker::default();
    m.containers.insert(
        UPDATER_NAME.into(),
        fake_container(
            "old-u",
            "exited",
            json!({}),
            UPDATER_IMAGE,
            json!({}),
            json!([]),
        ),
    );
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    let g = mock.lock().unwrap();
    assert!(g.removes.iter().any(|(id, force)| id == "old-u" && *force));
    assert!(!g.removes.iter().any(|(id, _)| id == UPDATER_NAME));
    assert!(g.updater_create().is_some());
}

#[tokio::test]
async fn racing_409_maps_to_already_running_and_500_maps_to_503() {
    let m = MockDocker {
        updater_create_error: Some((StatusCode::CONFLICT, json!({"message": "Conflict"}))),
        ..MockDocker::default()
    };
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock, |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["detail"]["error"], "self_update_unavailable");
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("already running")
    );

    let m2 = MockDocker {
        preflight_create_error: Some((
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"message": "boom"}),
        )),
        ..MockDocker::default()
    };
    let mock2 = Arc::new(Mutex::new(m2));
    let (_s, app2) = build_worker(mock2, |_| {}).await;
    let (status, body) = post_update_self(&app2, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("refused to start")
    );
}

// ===========================================================================
// TestUpdaterImage
// ===========================================================================

#[tokio::test]
async fn updater_image_present_missing_pull_failures_and_proxy_refusal() {
    // 1. Present image is not pulled again
    let mock = Arc::new(Mutex::new(MockDocker::default()));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    {
        let g = mock.lock().unwrap();
        assert_eq!(g.image_inspects.len(), 1);
        assert!(g.image_pulls.is_empty());
    }

    // 2. Missing image is pulled before preflight
    let m = MockDocker {
        image_present: false,
        ..MockDocker::default()
    };
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    {
        let g = mock.lock().unwrap();
        let get_pos = g
            .events
            .iter()
            .position(|e| e.starts_with("image_get:"))
            .unwrap();
        let pull_pos = g
            .events
            .iter()
            .position(|e| e.starts_with("image_pull:"))
            .unwrap();
        let pre_pos = g
            .events
            .iter()
            .position(|e| e == "create:<preflight>")
            .unwrap();
        assert!(get_pos < pull_pos && pull_pos < pre_pos);
        assert!(g.updater_create().is_some());
    }

    // 3. Failed image check (500) still pulls
    let m = MockDocker {
        image_inspect_error: Some((
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"message": "daemon busy"}),
        )),
        ..MockDocker::default()
    };
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mock.lock().unwrap().image_pulls.len(), 1);

    // 4. Pull refused by daemon -> 503 outage, starts nothing
    let m = MockDocker {
        image_present: false,
        image_pull_error: Some((
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"message": "pull access denied"}),
        )),
        ..MockDocker::default()
    };
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("could not pull the update helper image")
    );
    assert!(mock.lock().unwrap().creates.is_empty());

    // 5. Pull refused by socket proxy (403) -> 409 with reason, starts nothing
    let m = MockDocker {
        image_present: false,
        image_pull_error: Some((
            StatusCode::FORBIDDEN,
            json!({
                "message": "request denied by sockguard policy",
                "reason": "image pull denied: registry docker.io is not allowlisted"
            }),
        )),
        ..MockDocker::default()
    };
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["detail"]["error"], "self_update_unavailable");
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("registry docker.io is not allowlisted")
    );
    assert!(mock.lock().unwrap().creates.is_empty());

    // 6. Stalled pull (client timeout) -> 503 outage, starts nothing
    let m = MockDocker {
        image_present: false,
        image_pull_delay: Some(Duration::from_millis(300)),
        ..MockDocker::default()
    };
    let mock = Arc::new(Mutex::new(m));
    let docker = spawn_mock_docker(mock.clone())
        .await
        .with_timeout(Duration::from_millis(60));
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.hostname = "worker-host".into();
    let app = build_worker_router_with_state(Arc::new(ws));
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("could not pull the update helper image")
    );
    assert!(mock.lock().unwrap().creates.is_empty());
}

// ===========================================================================
// TestPublishedPortsSurviveTheUpdate + TestPortNormalisation
// ===========================================================================

#[tokio::test]
async fn published_ports_drift_missing_service_compose_rejection_and_timeout() {
    // 1. Port set only in shell is refused before recreate
    let mut m = MockDocker::default();
    m.containers.insert(
        "cashpilot-ui".into(),
        fake_container(
            "ui-id",
            "running",
            ui_labels(),
            "drumsergio/cashpilot:3.7.0",
            ui_bindings("127.0.0.1", "8088"),
            json!([]),
        ),
    );
    m.set_resolved_cfg(&json!({
        "name": "cashpilot",
        "services": {
            "cashpilot-worker": {},
            "cashpilot-ui": { "ports": ui_port_cfg("127.0.0.1", "8080") }
        }
    }));
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let msg = body["detail"]["message"].as_str().unwrap();
    assert!(msg.contains("127.0.0.1:8088") && msg.contains("127.0.0.1:8080"));
    assert!(msg.contains("cashpilot-ui") && msg.contains(".env"));
    assert!(msg.contains("docker compose pull && docker compose up -d"));
    assert!(mock.lock().unwrap().updater_create().is_none());

    // 2. Address set only in shell is refused
    let mut m = MockDocker::default();
    m.containers.insert(
        "cashpilot-ui".into(),
        fake_container(
            "ui-id",
            "running",
            ui_labels(),
            "drumsergio/cashpilot:3.7.0",
            ui_bindings("0.0.0.0", "8080"),
            json!([]),
        ),
    );
    m.set_resolved_cfg(&json!({
        "name": "cashpilot",
        "services": {
            "cashpilot-worker": {},
            "cashpilot-ui": { "ports": ui_port_cfg("127.0.0.1", "8080") }
        }
    }));
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(mock.lock().unwrap().updater_create().is_none());

    // 3. Matching non-default port + empty host_ip == 0.0.0.0 succeeds
    let mut m = MockDocker::default();
    m.containers.insert(
        "cashpilot-ui".into(),
        fake_container(
            "ui-id",
            "running",
            ui_labels(),
            "drumsergio/cashpilot:3.7.0",
            ui_bindings("", "8088"),
            json!([]),
        ),
    );
    m.set_resolved_cfg(&json!({
        "name": "cashpilot",
        "services": {
            "cashpilot-worker": {},
            "cashpilot-ui": { "ports": ui_port_cfg("0.0.0.0", "8088") }
        }
    }));
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["services"],
        json!(["cashpilot-worker", "cashpilot-ui"])
    );

    // 4. Service missing from resolved compose file is refused
    let mut m = MockDocker::default();
    m.containers.insert(
        "cashpilot-ui".into(),
        fake_container(
            "ui-id",
            "running",
            ui_labels(),
            "drumsergio/cashpilot:3.7.0",
            ui_bindings("127.0.0.1", "8080"),
            json!([]),
        ),
    );
    m.set_resolved_cfg(&default_resolved_cfg());
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("cashpilot-ui is missing")
    );
    assert!(mock.lock().unwrap().updater_create().is_none());

    // 5. Compose rejecting the file is 409 carrying stderr
    let m = MockDocker {
        preflight_wait_code: 15,
        preflight_stderr: b"yaml: line 3: bad".to_vec(),
        ..MockDocker::default()
    };
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("yaml: line 3: bad")
    );
    assert!(mock.lock().unwrap().updater_create().is_none());

    // 6. Hung preflight is 503 outage and check container is removed
    let m = MockDocker {
        preflight_wait_delay: Some(Duration::from_millis(300)),
        ..MockDocker::default()
    };
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |ws| {
        ws.self_update_preflight_timeout = Duration::from_millis(50);
    })
    .await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body["detail"].as_str().unwrap().contains("did not finish"));
    let g = mock.lock().unwrap();
    assert!(g.updater_create().is_none());
    assert!(
        g.removes
            .iter()
            .any(|(id, force)| id.starts_with("preflight-") && *force)
    );
}

#[test]
fn port_normalisation_matches_3x() {
    let attrs =
        json!({"HostConfig": {"PortBindings": {"8080/tcp": [{"HostIp": "", "HostPort": "8088"}]}}});
    assert_eq!(
        published_from_container(&attrs),
        BTreeSet::from([Binding {
            host_ip: "0.0.0.0".into(),
            published: "8088".into(),
            target: 8080,
            protocol: "tcp".into(),
        }])
    );
    assert!(published_from_container(&json!({"HostConfig": {"PortBindings": null}})).is_empty());
    assert!(published_from_container(&json!({})).is_empty());

    let cfg = json!({
        "services": {
            "svc": {
                "ports": [
                    {"target": 8081, "published": "8081", "host_ip": "[::1]"},
                    {"target": 53, "protocol": "UDP"}
                ]
            }
        }
    });
    assert_eq!(
        published_from_config(&cfg, "svc"),
        Some(BTreeSet::from([
            Binding {
                host_ip: "::1".into(),
                published: "8081".into(),
                target: 8081,
                protocol: "tcp".into(),
            },
            Binding {
                host_ip: "0.0.0.0".into(),
                published: String::new(),
                target: 53,
                protocol: "udp".into(),
            },
        ]))
    );
    assert_eq!(published_from_config(&json!({"services": {}}), "svc"), None);

    let eph_attrs =
        json!({"HostConfig": {"PortBindings": {"53/udp": [{"HostIp": "", "HostPort": ""}]}}});
    let eph_cfg = json!({"services": {"svc": {"ports": [{"target": 53, "protocol": "udp"}]}}});
    assert!(
        port_drift(
            &[("svc".into(), published_from_container(&eph_attrs))],
            &eph_cfg
        )
        .is_empty()
    );
}

// ===========================================================================
// TestNoDowngradeMidChange
// ===========================================================================

#[tokio::test]
async fn downgrade_refused_mid_move_mid_promotion_unreadable_and_busy_proxy() {
    let move_rec = format!(
        "cashpilot-honeygain-p3@{}@{}@started-and-ready\n",
        "a".repeat(64),
        "b".repeat(64)
    );
    let promo_rec = format!(
        "cashpilot-tunnel-p3@{}@{}\n",
        "c".repeat(64),
        "d".repeat(64)
    );

    // 1. Half-done move refuses 3.4.0 and v3.2.1
    for image in [
        "drumsergio/cashpilot-worker:3.4.0",
        "ghcr.io/geiserx/cashpilot-worker:v3.2.1",
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MOVE_MARKER), &move_rec).unwrap();
        let mut m = MockDocker::default();
        m.set_resolved_cfg(&json!({
            "name": "cashpilot",
            "services": { "cashpilot-worker": { "image": image } }
        }));
        let mock = Arc::new(Mutex::new(m));
        let (state, app) = build_worker(mock.clone(), |ws| {
            ws.data_dir = dir.path().to_path_buf();
        })
        .await;
        let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
        assert_eq!(status, StatusCode::CONFLICT, "image={image}");
        let msg = body["detail"]["message"].as_str().unwrap();
        assert!(msg.contains("cashpilot-honeygain-p3") && msg.contains(image));
        assert!(mock.lock().unwrap().updater_create().is_none());
        assert_eq!(downgrade_running(&state).await, Some(false));
    }

    // 2. Half-done promotion refuses 3.3.0
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(PROMOTION_MARKER), &promo_rec).unwrap();
    let mut m = MockDocker::default();
    m.set_resolved_cfg(&json!({
        "name": "cashpilot",
        "services": { "cashpilot-worker": { "image": "drumsergio/cashpilot-worker:3.3.0" } }
    }));
    let mock = Arc::new(Mutex::new(m));
    let (_state, app) = build_worker(mock.clone(), |ws| {
        ws.data_dir = dir.path().to_path_buf();
    })
    .await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("cashpilot-tunnel-p3")
    );
    assert!(mock.lock().unwrap().updater_create().is_none());

    // 3. Unreadable marker (directory in place of file) refuses downgrade
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(MOVE_MARKER)).unwrap();
    let mut m = MockDocker::default();
    m.set_resolved_cfg(&json!({
        "name": "cashpilot",
        "services": { "cashpilot-worker": { "image": "drumsergio/cashpilot-worker:3.4.0" } }
    }));
    let mock = Arc::new(Mutex::new(m));
    let (_state, app) = build_worker(mock.clone(), |ws| {
        ws.data_dir = dir.path().to_path_buf();
    })
    .await;
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(mock.lock().unwrap().updater_create().is_none());

    // 4. Held proxy deploy lock refuses downgrade
    let dir = tempfile::tempdir().unwrap();
    let mut m = MockDocker::default();
    m.set_resolved_cfg(&json!({
        "name": "cashpilot",
        "services": { "cashpilot-worker": { "image": "drumsergio/cashpilot-worker:3.4.0" } }
    }));
    let mock = Arc::new(Mutex::new(m));
    let (state, app) = build_worker(mock.clone(), |ws| {
        ws.data_dir = dir.path().to_path_buf();
    })
    .await;
    let proxy_lock = {
        let mut locks = state.proxied.deploy_locks.lock().unwrap();
        locks
            .entry(3)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    };
    let guard = proxy_lock.lock().await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("cashpilot-tunnel-p3")
    );
    assert!(mock.lock().unwrap().updater_create().is_none());
    drop(guard);

    // 5. Idle proxy lock does not refuse and is given back
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(proxy_lock.try_lock().is_ok());
}

#[tokio::test]
async fn downgrade_hold_lifecycle_series_tags_and_self_update_lock() {
    let move_rec = format!(
        "cashpilot-honeygain-p3@{}@{}@started-and-ready\n",
        "a".repeat(64),
        "b".repeat(64)
    );

    // 1. Clean downgrade to 3.4.0 sets DOWNGRADE_LABEL and holds while updater runs, ends when gone
    let dir = tempfile::tempdir().unwrap();
    let mut m = MockDocker::default();
    m.set_resolved_cfg(&json!({
        "name": "cashpilot",
        "services": { "cashpilot-worker": { "image": "drumsergio/cashpilot-worker:3.4.0" } }
    }));
    let mock = Arc::new(Mutex::new(m));
    let (state, app) = build_worker(mock.clone(), |ws| {
        ws.data_dir = dir.path().to_path_buf();
    })
    .await;
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    {
        let g = mock.lock().unwrap();
        let upd = g.updater_create().unwrap();
        assert_eq!(upd.body["Labels"][DOWNGRADE_LABEL], "true");
    }
    assert_eq!(downgrade_running(&state).await, Some(true));
    // Simulate restart (clear in-memory hold): Docker container still holds!
    *state.proxied.downgrade.lock().unwrap() = None;
    assert_eq!(downgrade_running(&state).await, Some(true));
    // Once updater is gone, hold ends.
    mock.lock().unwrap().containers.remove(UPDATER_NAME);
    assert_eq!(downgrade_running(&state).await, Some(false));

    // 2. 409 on updater create keeps hold; 500 clears hold; 504 (outcome unknown) keeps hold
    for (err_status, expected_held) in [
        (StatusCode::CONFLICT, true),
        (StatusCode::INTERNAL_SERVER_ERROR, false),
        (StatusCode::GATEWAY_TIMEOUT, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut m = MockDocker::default();
        m.set_resolved_cfg(&json!({
            "name": "cashpilot",
            "services": { "cashpilot-worker": { "image": "drumsergio/cashpilot-worker:3.4.0" } }
        }));
        m.updater_create_error = Some((err_status, json!({"message": "err"})));
        let mock = Arc::new(Mutex::new(m));
        let (state, app) = build_worker(mock, |ws| {
            ws.data_dir = dir.path().to_path_buf();
        })
        .await;
        let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
        assert_eq!(
            status,
            if err_status == StatusCode::CONFLICT {
                StatusCode::CONFLICT
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            }
        );
        assert_eq!(
            downgrade_running(&state).await,
            Some(expected_held),
            "err_status={err_status}"
        );
    }

    // 3. Series tag matrix (all 9 cases from 3.x)
    for (tag, running, refused) in [
        ("3", "3.5.0", false),
        ("3.4", "3.4.2", false),
        ("4", "3.4.0", false),
        ("3.5", "unknown", false),
        ("3", "3.4.0", true),
        ("3.4", "3.5.0", true),
        ("3", "unknown", true),
        ("2", "3.5.0", true),
        ("3.3", "3.5.0", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MOVE_MARKER), &move_rec).unwrap();
        let mut m = MockDocker::default();
        m.set_resolved_cfg(&json!({
            "name": "cashpilot",
            "services": {
                "cashpilot-worker": { "image": format!("drumsergio/cashpilot-worker:{tag}") }
            }
        }));
        let mock = Arc::new(Mutex::new(m));
        let (_state, app) = build_worker(mock.clone(), |ws| {
            ws.data_dir = dir.path().to_path_buf();
            ws.version = running.to_owned();
        })
        .await;
        let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
        assert_eq!(
            status == StatusCode::CONFLICT,
            refused,
            "tag={tag} running={running}"
        );
        assert_eq!(mock.lock().unwrap().updater_create().is_some(), !refused);
    }

    // 4. Non-blocking self_update_busy refuses second update, succeeds once released
    let mock = Arc::new(Mutex::new(MockDocker::default()));
    let (state, app) = build_worker(mock.clone(), |_| {}).await;
    assert!(state.try_acquire_self_update());
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("already running")
    );
    assert!(mock.lock().unwrap().creates.is_empty());
    state.release_self_update();
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
}

// ===========================================================================
// Proxied mode (tests/test_socket_proxy.py)
// ===========================================================================

#[tokio::test]
async fn proxied_helper_mounts_filtered_socket_and_legacy_volume() {
    // 1. Current compose file: PROXY_VOLUME + DOCKER_HOST, preflight stays socketless
    let mut m = MockDocker::default();
    m.set_resolved_cfg(&proxy_ok_cfg());
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |ws| {
        ws.docker_proxied = true;
        ws.docker_host = PROXY_SOCKET.into();
        ws.compose_dir_env = "/srv/cashpilot".into();
    })
    .await;
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    {
        let g = mock.lock().unwrap();
        let upd = g.updater_create().unwrap();
        let pre = g.preflight_create().unwrap();
        let upd_binds = binds_of(upd);
        assert!(!upd_binds.iter().any(|b| b.contains("/var/run/docker.sock")));
        assert!(upd_binds.contains(&format!("{PROXY_VOLUME}:{PROXY_SOCKET_DIR}:rw")));
        assert_eq!(
            env_map_of(upd).get("DOCKER_HOST").map(String::as_str),
            Some(PROXY_SOCKET)
        );
        assert!(!env_map_of(pre).contains_key("DOCKER_HOST"));
        assert!(!binds_of(pre).iter().any(|b| b.contains(PROXY_VOLUME)));
    }

    // 2. Mixed-case legacy 3.x compose file with volume named `cashpilot-docker-api`
    let mut m = MockDocker::default();
    m.containers.insert(
        "cashpilot-worker".into(),
        fake_container(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "running",
            compose_labels(),
            "drumsergio/cashpilot-worker:4.0.0",
            json!({}),
            json!([
                {"Type": "volume", "Name": "cashpilot-worker-data", "Destination": "/data"},
                {"Type": "volume", "Name": "cashpilot-docker-api", "Destination": PROXY_SOCKET_DIR}
            ]),
        ),
    );
    m.set_resolved_cfg(&proxy_ok_cfg());
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |ws| {
        ws.docker_proxied = true;
        ws.docker_host = PROXY_SOCKET.into();
        ws.compose_dir_env = "/srv/cashpilot/".into(); // trailing slash accepted
    })
    .await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["working_dir"], "/srv/cashpilot");
    let g = mock.lock().unwrap();
    let upd_binds = binds_of(g.updater_create().unwrap());
    assert!(upd_binds.contains(&format!("cashpilot-docker-api:{PROXY_SOCKET_DIR}:rw")));
    assert!(!upd_binds.iter().any(|b| b.contains(PROXY_VOLUME)));
}

#[tokio::test]
async fn proxied_compose_dir_and_env_file_bind_checks() {
    // 1. Unknown compose dir refused with CASHPILOT_COMPOSE_DIR=/srv/cashpilot
    for compose_dir in ["", "/srv/elsewhere"] {
        let mock = Arc::new(Mutex::new(MockDocker::default()));
        let (_s, app) = build_worker(mock.clone(), |ws| {
            ws.docker_proxied = true;
            ws.docker_host = PROXY_SOCKET.into();
            ws.compose_dir_env = compose_dir.into();
        })
        .await;
        let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            body["detail"]["message"]
                .as_str()
                .unwrap()
                .ends_with("CASHPILOT_COMPOSE_DIR=/srv/cashpilot")
        );
        assert!(mock.lock().unwrap().creates.is_empty());
    }

    // 2. Deployer container path advice
    let mut labels = compose_labels();
    labels["com.docker.compose.project.working_dir"] = json!("/data/compose/12");
    let mut m = MockDocker::default();
    m.containers
        .insert("cashpilot-worker".into(), worker_container(labels));
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |ws| {
        ws.docker_proxied = true;
        ws.docker_host = PROXY_SOCKET.into();
        ws.compose_dir_env = String::new();
    })
    .await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let msg = body["detail"]["message"].as_str().unwrap();
    assert!(
        msg.contains("recorded as /data/compose/12")
            && msg.contains("not on this host")
            && msg.contains("update the stack from your deployer")
    );
    assert!(mock.lock().unwrap().creates.is_empty());

    // 3. Env files outside allowed folders refused, each with its full path
    let mut env_labels = compose_labels();
    env_labels["com.docker.compose.project.environment_file"] = json!("/etc/cashpilot/prod.env");
    for (files, shown) in [
        ("/etc/cashpilot/prod.env", "/etc/cashpilot/prod.env"),
        (
            "/etc/cashpilot/prod.env,/etc/cashpilot/more.env",
            "/etc/cashpilot/prod.env, /etc/cashpilot/more.env",
        ),
    ] {
        let mut labels = env_labels.clone();
        labels["com.docker.compose.project.environment_file"] = json!(files);
        let mut m = MockDocker::default();
        m.containers
            .insert("cashpilot-worker".into(), worker_container(labels));
        let mock = Arc::new(Mutex::new(m));
        let (_s, app) = build_worker(mock.clone(), |ws| {
            ws.docker_proxied = true;
            ws.docker_host = PROXY_SOCKET.into();
            ws.compose_dir_env = "/srv/cashpilot".into();
            ws.proxy_bind_mounts_env = "/srv/other".into();
        })
        .await;
        let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let msg = body["detail"]["message"].as_str().unwrap();
        assert!(msg.contains("CASHPILOT_PROXY_BIND_MOUNTS"), "{msg}");
        assert!(msg.contains(&format!("from {shown}, outside")), "{msg}");
        assert!(mock.lock().unwrap().creates.is_empty());
    }

    // 4. Nearest listed path mounted for env file
    for (bind_mounts, mounted) in [
        ("/etc", "/etc"),
        ("/etc/cashpilot", "/etc/cashpilot"),
        ("/etc/cashpilot/prod.env", "/etc/cashpilot/prod.env"),
        ("/etc,/etc/cashpilot", "/etc/cashpilot"),
    ] {
        let mut m = MockDocker::default();
        m.containers.insert(
            "cashpilot-worker".into(),
            worker_container(env_labels.clone()),
        );
        m.set_resolved_cfg(&proxy_ok_cfg());
        let mock = Arc::new(Mutex::new(m));
        let (_s, app) = build_worker(mock.clone(), |ws| {
            ws.docker_proxied = true;
            ws.docker_host = PROXY_SOCKET.into();
            ws.compose_dir_env = "/srv/cashpilot".into();
            ws.proxy_bind_mounts_env = bind_mounts.into();
        })
        .await;
        let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
        assert_eq!(status, StatusCode::OK, "bind_mounts={bind_mounts}");
        let g = mock.lock().unwrap();
        let upd_binds = binds_of(g.updater_create().unwrap());
        assert!(
            upd_binds.contains(&format!("{mounted}:{mounted}:ro")),
            "bind_mounts={bind_mounts} binds={upd_binds:?}"
        );
    }
}

#[tokio::test]
async fn proxied_compose_refusals_and_helper_proxy_403() {
    let browser_filter = format!(
        "seccomp={}",
        cashpilot_socket_policy::BROWSER_SECCOMP_PROFILE
    );
    let cases: &[(Value, &str)] = &[
        (
            json!({"devices": [{"source": "/dev/dri", "target": "/dev/dri", "permissions": "rwm"}]}),
            "/dev/dri",
        ),
        (json!({"devices": ["/dev/dri:/dev/dri"]}), "/dev/dri"),
        (json!({"gpus": "all"}), "GPU"),
        (
            json!({"deploy": {"resources": {"reservations": {"devices": [{"driver": "nvidia", "capabilities": ["gpu"]}]}}}}),
            "GPU",
        ),
        (
            json!({"volumes": [{"type": "bind", "source": "/mnt/user/appdata/cashpilot", "target": "/data"}]}),
            "/mnt/user",
        ),
        (json!({"privileged": true}), "privileged"),
        (json!({"cap_add": ["SYS_ADMIN"]}), "SYS_ADMIN"),
        (json!({"runtime": "nvidia"}), "nvidia"),
        (json!({"pid": "host"}), "PID namespace"),
        (json!({"ipc": "host"}), "IPC namespace"),
        (json!({"security_opt": []}), "no-new-privileges"),
        (
            json!({"security_opt": ["no-new-privileges:true", "seccomp:unconfined"]}),
            "seccomp:unconfined",
        ),
        // The proxy allows this one for browsers, so this check alone keeps it from the rest.
        (
            json!({"security_opt": ["no-new-privileges:true", browser_filter]}),
            "seccomp:custom",
        ),
    ];

    for (worker_cfg, needle) in cases {
        let mut m = MockDocker::default();
        m.set_resolved_cfg(&json!({
            "name": "cashpilot",
            "services": { "cashpilot-worker": worker_cfg }
        }));
        let mock = Arc::new(Mutex::new(m));
        let (_s, app) = build_worker(mock.clone(), |ws| {
            ws.docker_proxied = true;
            ws.docker_host = PROXY_SOCKET.into();
            ws.compose_dir_env = "/srv/cashpilot".into();
        })
        .await;
        let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
        assert_eq!(status, StatusCode::CONFLICT, "needle={needle}");
        let msg = body["detail"]["message"].as_str().unwrap();
        assert!(
            msg.contains(needle) && msg.contains("cashpilot-worker"),
            "needle={needle} msg={msg}"
        );
        assert!(mock.lock().unwrap().updater_create().is_none());
    }

    // Binding a folder under a listed one is refused (exact path only since sockguard 2.4.10)
    let mut m = MockDocker::default();
    m.set_resolved_cfg(&json!({
        "name": "cashpilot",
        "services": {
            "cashpilot-worker": {
                "volumes": [{"type": "bind", "source": "/srv/data/cashpilot", "target": "/cfg"}],
                "security_opt": ["no-new-privileges:true"]
            }
        }
    }));
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |ws| {
        ws.docker_proxied = true;
        ws.docker_host = PROXY_SOCKET.into();
        ws.compose_dir_env = "/srv/cashpilot".into();
        ws.proxy_bind_mounts_env = "/srv/data".into();
    })
    .await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("/srv/data/cashpilot")
    );
    assert!(mock.lock().unwrap().updater_create().is_none());

    // Allowed proxied config starts
    let mut m = MockDocker::default();
    m.set_resolved_cfg(&json!({
        "name": "cashpilot",
        "services": {
            "cashpilot-worker": {
                "volumes": [
                    {"type": "volume", "source": "cashpilot_worker_data", "target": "/data"},
                    {"type": "bind", "source": "/srv/data/cashpilot", "target": "/cfg"}
                ],
                "devices": ["/dev/net/tun:/dev/net/tun"],
                "cap_add": ["NET_ADMIN"],
                "security_opt": ["no-new-privileges:true"]
            }
        }
    }));
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |ws| {
        ws.docker_proxied = true;
        ws.docker_host = PROXY_SOCKET.into();
        ws.compose_dir_env = "/srv/cashpilot".into();
        ws.proxy_bind_mounts_env = "/srv/data/cashpilot".into();
    })
    .await;
    let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(mock.lock().unwrap().updater_create().is_some());

    // Proxy 403 refusal on helper create says why
    let mut m = MockDocker::default();
    m.set_resolved_cfg(&proxy_ok_cfg());
    m.updater_create_error = Some((
        StatusCode::FORBIDDEN,
        json!({
            "message": "request denied by sockguard policy",
            "reason": "container create denied: bind mount source x"
        }),
    ));
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock, |ws| {
        ws.docker_proxied = true;
        ws.docker_host = PROXY_SOCKET.into();
        ws.compose_dir_env = "/srv/cashpilot".into();
    })
    .await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("The Docker socket proxy refused this")
    );
}

// ===========================================================================
// Review-fix tests (Findings 1-6)
// ===========================================================================

#[tokio::test]
async fn downgrade_hold_while_self_update_lock_is_taken_past_window() {
    let mock = Arc::new(Mutex::new(MockDocker::default()));
    let (state, _app) = build_worker(mock, |_| {}).await;

    // Hold older than DOWNGRADE_START_SECONDS (120 s), not yet started, while self_update_busy is true.
    let expired = std::time::Instant::now()
        .checked_sub(Duration::from_secs(121))
        .unwrap();
    *state.proxied.downgrade.lock().unwrap() = Some((expired, false));
    assert!(state.try_acquire_self_update());
    assert_eq!(downgrade_running(&state).await, Some(true));

    // Once the self-update lock is released and no updater exists in Docker, the expired hold lapses.
    state.release_self_update();
    assert_eq!(downgrade_running(&state).await, Some(false));
}

#[tokio::test]
async fn downgrade_hold_created_updater_age_and_unknown_age() {
    // 1. Updater in "created" state with no Created timestamp holds only during the in-memory start window.
    let mut m = MockDocker::default();
    m.containers.insert(
        UPDATER_NAME.into(),
        fake_container(
            "u-created",
            "created",
            json!({ DOWNGRADE_LABEL: "true" }),
            UPDATER_IMAGE,
            json!({}),
            json!([]),
        ),
    );
    let mock = Arc::new(Mutex::new(m));
    let (state, _app) = build_worker(mock.clone(), |_| {}).await;
    *state.proxied.downgrade.lock().unwrap() = Some((std::time::Instant::now(), false));
    assert_eq!(downgrade_running(&state).await, Some(true));

    let expired = std::time::Instant::now()
        .checked_sub(Duration::from_secs(121))
        .unwrap();
    *state.proxied.downgrade.lock().unwrap() = Some((expired, false));
    assert_eq!(downgrade_running(&state).await, Some(false));
    *state.proxied.downgrade.lock().unwrap() = None;
    assert_eq!(downgrade_running(&state).await, Some(false));

    // 2. After restart (downgrade = None), a "created" updater holds iff Docker's Created is within 120 s.
    for (age_secs, expected_held) in [(5i64, true), (600i64, false)] {
        let made = chrono::Utc::now() - chrono::Duration::seconds(age_secs);
        let mut container = fake_container(
            "u-created-age",
            "created",
            json!({ DOWNGRADE_LABEL: "true" }),
            UPDATER_IMAGE,
            json!({}),
            json!([]),
        );
        container["Created"] = json!(made.to_rfc3339());
        mock.lock()
            .unwrap()
            .containers
            .insert(UPDATER_NAME.into(), container);
        *state.proxied.downgrade.lock().unwrap() = None;
        assert_eq!(
            downgrade_running(&state).await,
            Some(expected_held),
            "age_secs={age_secs}"
        );
    }
}

#[tokio::test]
async fn downgrade_hold_unreadable_docker_state_and_marker_lock_rules() {
    // 1. Docker cannot answer about the updater:
    //    ours == true -> Some(true) ("is being updated"); ours == false -> None ("did not answer").
    for (ours, needle) in [(true, "is being updated"), (false, "did not answer")] {
        let m = MockDocker {
            updater_inspect_error: Some((
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"message": "docker did not answer"}),
            )),
            ..MockDocker::default()
        };
        let mock = Arc::new(Mutex::new(m));
        let (state, _app) = build_worker(mock, |_| {}).await;
        if ours {
            let expired = std::time::Instant::now()
                .checked_sub(Duration::from_secs(121))
                .unwrap();
            *state.proxied.downgrade.lock().unwrap() = Some((expired, true));
        }
        assert_eq!(
            downgrade_running(&state).await,
            if ours { Some(true) } else { None },
            "ours={ours}"
        );
        let err = refuse_during_downgrade(&state, "cashpilot-tunnel-p3")
            .await
            .unwrap_err();
        assert!(err.to_string().contains(needle), "ours={ours} err={err}");
    }

    // 2. Docker is asked outside held_lock, and a hold set meanwhile still refuses record_pair.
    let dir = tempfile::tempdir().unwrap();
    let mock = Arc::new(Mutex::new(MockDocker::default()));
    let (state, _app) = build_worker(mock.clone(), |ws| {
        ws.data_dir = dir.path().to_path_buf();
    })
    .await;
    let asked_under_lock = Arc::new(Mutex::new(Vec::new()));
    {
        let st = state.clone();
        let asked = asked_under_lock.clone();
        mock.lock().unwrap().inspect_hook = Some(Arc::new(move |id| {
            if id == UPDATER_NAME {
                let locked = st.proxied.held_lock.try_lock().is_err();
                asked.lock().unwrap().push(locked);
                *st.proxied.downgrade.lock().unwrap() = Some((std::time::Instant::now(), false));
            }
        }));
    }
    assert_eq!(downgrade_running(&state).await, Some(false));
    assert_eq!(*asked_under_lock.lock().unwrap(), vec![false]);
    let err = markers::record_pair(
        &state.proxied,
        &state.data_dir,
        PROMOTION_MARKER,
        "cashpilot-tunnel-p3",
        &"a".repeat(64),
        &"b".repeat(64),
        "",
        true,
    )
    .unwrap_err();
    assert!(err.to_string().contains("older version"), "{err}");

    // 3. Recovery writing an already-recorded promotion again is never refused, while a new one is.
    let dir2 = tempfile::tempdir().unwrap();
    let existing_promo = format!(
        "cashpilot-tunnel-p3@{}@{}\n",
        "c".repeat(64),
        "d".repeat(64)
    );
    std::fs::write(dir2.path().join(PROMOTION_MARKER), &existing_promo).unwrap();
    let (state2, _app2) = build_worker(Arc::new(Mutex::new(MockDocker::default())), |ws| {
        ws.data_dir = dir2.path().to_path_buf();
    })
    .await;
    *state2.proxied.downgrade.lock().unwrap() = Some((std::time::Instant::now(), false));
    markers::record_pair(
        &state2.proxied,
        &state2.data_dir,
        PROMOTION_MARKER,
        "cashpilot-tunnel-p3",
        &"e".repeat(64),
        &"f".repeat(64),
        "",
        true,
    )
    .expect("re-recording an existing promotion must succeed");
    assert!(
        markers::record_pair(
            &state2.proxied,
            &state2.data_dir,
            PROMOTION_MARKER,
            "cashpilot-tunnel-p4",
            &"e".repeat(64),
            &"f".repeat(64),
            "",
            true,
        )
        .is_err()
    );

    // 4. A move's later phases (check_downgrade = false) are never refused.
    for phase in ["renamed", "started-and-ready", "original-removed"] {
        markers::record_pair(
            &state2.proxied,
            &state2.data_dir,
            MOVE_MARKER,
            "cashpilot-m1-p3",
            &"a".repeat(64),
            &"b".repeat(64),
            phase,
            false,
        )
        .expect("later move phase must succeed");
    }
    assert!(
        markers::half_done_changes(&state2.data_dir)
            .unwrap()
            .contains(&"cashpilot-m1-p3".to_owned())
    );
}

#[tokio::test]
async fn self_update_redacts_credentials_in_worker_logs() {
    if std::env::var_os("CP_SELF_UPDATE_REDACT_CHILD").is_some() {
        let m = MockDocker {
            image_present: false,
            image_pull_error: Some((
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                    "message": "pull failed: https://user:fixture-pw@mirror.example/v2?token=fixture-tok"
                }),
            )),
            ..MockDocker::default()
        };
        let (_s, app) = build_worker(Arc::new(Mutex::new(m)), |_| {}).await;
        let (status, _) = post_update_self(&app, Some("fixture-worker-key")).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        return;
    }

    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .arg("--exact")
        .arg("self_update_redacts_credentials_in_worker_logs")
        .arg("--nocapture")
        .env("CP_SELF_UPDATE_REDACT_CHILD", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "child failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("https://<redacted>@mirror.example/v2?<redacted>"),
        "expected redacted URL in stderr, got: {stderr}"
    );
    assert!(
        !stderr.contains("fixture-pw"),
        "password leaked in stderr: {stderr}"
    );
    assert!(
        !stderr.contains("fixture-tok"),
        "token leaked in stderr: {stderr}"
    );
}

#[tokio::test]
async fn lookup_timeout_on_self_or_ui_returns_503_and_creates_nothing() {
    // 1. Hostname lookup times out: must return 503 and NOT fall back to cashpilot-worker.
    let mut m = MockDocker::default();
    m.inspect_delays
        .insert("worker-host".to_owned(), Duration::from_millis(300));
    let mock = Arc::new(Mutex::new(m));
    let docker = spawn_mock_docker(mock.clone())
        .await
        .with_timeout(Duration::from_millis(60));
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.hostname = "worker-host".to_owned();
    let app = build_worker_router_with_state(Arc::new(ws));
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("Docker socket not available")
    );
    assert!(mock.lock().unwrap().creates.is_empty());

    // 2. Dashboard lookup times out: must return 503 and NOT update worker only.
    let mut m2 = MockDocker::default();
    m2.containers
        .insert("worker-host".to_owned(), worker_container(compose_labels()));
    m2.inspect_delays
        .insert("cashpilot-ui".to_owned(), Duration::from_millis(300));
    let mock2 = Arc::new(Mutex::new(m2));
    let docker2 = spawn_mock_docker(mock2.clone())
        .await
        .with_timeout(Duration::from_millis(60));
    let mut ws2 = WorkerState::new(default_auth(), docker2);
    ws2.hostname = "worker-host".to_owned();
    let app2 = build_worker_router_with_state(Arc::new(ws2));
    let (status, body) = post_update_self(&app2, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("Docker socket not available")
    );
    assert!(mock2.lock().unwrap().creates.is_empty());
}

#[tokio::test]
async fn whole_create_bodies_match_literals_raw_and_proxied_with_odd_names() {
    let odd_dir = "/srv/cash'pilot dir";
    let odd_svc = "my worker's$svc";
    let quoted_svc = "'my worker'\"'\"'s$svc'";
    let expected_script = format!(
        "if ! w=$(docker compose config 2>&1 >/dev/null); then \
         echo \"refusing to update: docker compose rejected the configuration:\"; echo \"$w\"; exit 1; fi; \
         if [ -n \"$w\" ] && echo \"$w\" | grep -qi \"is not set\"; then \
         echo \"refusing to update: the compose file references variables that are not set here:\"; echo \"$w\"; exit 1; fi; \
         docker compose pull {quoted_svc} && docker compose up -d --no-deps {quoted_svc}"
    );
    let pinned_image =
        "docker:27.5.1-cli@sha256:851f91d241214e7c6db86513b270d58776379aacc5eb9c4a87e5b47115e3065c";
    let odd_labels = json!({
        "com.docker.compose.project": "cashpilot",
        "com.docker.compose.service": odd_svc,
        "com.docker.compose.project.working_dir": odd_dir,
        "com.docker.compose.project.config_files": format!("{odd_dir}/docker-compose.yml"),
    });
    let resolved = json!({
        "name": "cashpilot",
        "services": {
            odd_svc: { "security_opt": ["no-new-privileges:true"] }
        }
    });

    // 1. Raw socket mode: whole create body of check and helper must match literal.
    let mut m_raw = MockDocker::default();
    m_raw.containers.insert(
        "cashpilot-worker".into(),
        worker_container(odd_labels.clone()),
    );
    m_raw.set_resolved_cfg(&resolved);
    let mock_raw = Arc::new(Mutex::new(m_raw));
    let (_s, app_raw) = build_worker(mock_raw.clone(), |_| {}).await;
    let (status, _) = post_update_self(&app_raw, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    {
        let g = mock_raw.lock().unwrap();
        assert_eq!(g.creates.len(), 2);
        assert_eq!(
            g.preflight_create().unwrap().body,
            json!({
                "Image": pinned_image,
                "Cmd": [
                    "docker", "compose", "config", "--format", "json",
                    "-o", "/tmp/cashpilot-compose-config.json", odd_svc
                ],
                "WorkingDir": odd_dir,
                "Env": [
                    format!("COMPOSE_FILE={odd_dir}/docker-compose.yml"),
                    "COMPOSE_PROJECT_NAME=cashpilot",
                ],
                "Labels": { "cashpilot.updater": "check" },
                "HostConfig": {
                    "Binds": [format!("{odd_dir}:{odd_dir}:ro")],
                    "SecurityOpt": ["no-new-privileges:true"],
                }
            })
        );
        assert_eq!(
            g.updater_create().unwrap().body,
            json!({
                "Image": pinned_image,
                "Cmd": ["sh", "-c", expected_script],
                "WorkingDir": odd_dir,
                "Env": [
                    format!("COMPOSE_FILE={odd_dir}/docker-compose.yml"),
                    "COMPOSE_PROJECT_NAME=cashpilot",
                ],
                "Labels": { "cashpilot.updater": "true" },
                "HostConfig": {
                    "Binds": [
                        "/var/run/docker.sock:/var/run/docker.sock:rw",
                        format!("{odd_dir}:{odd_dir}:rw"),
                    ],
                    "SecurityOpt": ["no-new-privileges:true"],
                    "AutoRemove": true,
                }
            })
        );
    }

    // 2. Proxied mode: whole create body of check and helper must match literal.
    let mut m_proxy = MockDocker::default();
    m_proxy
        .containers
        .insert("cashpilot-worker".into(), worker_container(odd_labels));
    m_proxy.set_resolved_cfg(&resolved);
    let mock_proxy = Arc::new(Mutex::new(m_proxy));
    let (_s, app_proxy) = build_worker(mock_proxy.clone(), |ws| {
        ws.docker_proxied = true;
        ws.docker_host = PROXY_SOCKET.into();
        ws.compose_dir_env = odd_dir.into();
    })
    .await;
    let (status, _) = post_update_self(&app_proxy, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    {
        let g = mock_proxy.lock().unwrap();
        assert_eq!(g.creates.len(), 2);
        assert_eq!(
            g.preflight_create().unwrap().body,
            json!({
                "Image": pinned_image,
                "Cmd": [
                    "docker", "compose", "config", "--format", "json",
                    "-o", "/tmp/cashpilot-compose-config.json", odd_svc
                ],
                "WorkingDir": odd_dir,
                "Env": [
                    format!("COMPOSE_FILE={odd_dir}/docker-compose.yml"),
                    "COMPOSE_PROJECT_NAME=cashpilot",
                ],
                "Labels": { "cashpilot.updater": "check" },
                "HostConfig": {
                    "Binds": [format!("{odd_dir}:{odd_dir}:ro")],
                    "SecurityOpt": ["no-new-privileges:true"],
                }
            })
        );
        assert_eq!(
            g.updater_create().unwrap().body,
            json!({
                "Image": pinned_image,
                "Cmd": ["sh", "-c", expected_script],
                "WorkingDir": odd_dir,
                "Env": [
                    format!("COMPOSE_FILE={odd_dir}/docker-compose.yml"),
                    "COMPOSE_PROJECT_NAME=cashpilot",
                    format!("DOCKER_HOST={PROXY_SOCKET}"),
                ],
                "Labels": { "cashpilot.updater": "true" },
                "HostConfig": {
                    "Binds": [
                        format!("{PROXY_VOLUME}:{PROXY_SOCKET_DIR}:rw"),
                        format!("{odd_dir}:{odd_dir}:rw"),
                    ],
                    "SecurityOpt": ["no-new-privileges:true"],
                    "AutoRemove": true,
                }
            })
        );
    }
}

#[tokio::test]
async fn other_project_or_missing_project_dashboard_is_not_updated() {
    // 1. Dashboard in another Compose project is not included in scope.
    let mut m = MockDocker::default();
    m.containers.insert(
        "cashpilot-ui".into(),
        fake_container(
            "ui-other",
            "running",
            json!({
                "com.docker.compose.project": "other-project",
                "com.docker.compose.service": "cashpilot-ui",
            }),
            "drumsergio/cashpilot:3.7.0",
            ui_bindings("127.0.0.1", "9999"),
            json!([]),
        ),
    );
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["services"], json!(["cashpilot-worker"]));

    // 2. Missing com.docker.compose.project on both worker and UI never matches (Finding 6).
    let mut worker_no_proj = compose_labels();
    worker_no_proj
        .as_object_mut()
        .unwrap()
        .remove("com.docker.compose.project");
    let mut m2 = MockDocker::default();
    m2.containers
        .insert("cashpilot-worker".into(), worker_container(worker_no_proj));
    m2.containers.insert(
        "cashpilot-ui".into(),
        fake_container(
            "ui-no-proj",
            "running",
            json!({ "com.docker.compose.service": "cashpilot-ui" }),
            "drumsergio/cashpilot:3.7.0",
            ui_bindings("127.0.0.1", "9999"),
            json!([]),
        ),
    );
    let mock2 = Arc::new(Mutex::new(m2));
    let (_s, app2) = build_worker(mock2.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app2, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["services"], json!(["cashpilot-worker"]));
}

#[tokio::test]
async fn two_workers_updates_the_one_matching_hostname() {
    let mut m = MockDocker::default();
    m.containers.insert(
        "worker-host".into(),
        worker_container(json!({
            "com.docker.compose.project": "proj-a",
            "com.docker.compose.service": "worker-a",
            "com.docker.compose.project.working_dir": "/srv/host-a",
        })),
    );
    m.containers.insert(
        "cashpilot-worker".into(),
        worker_container(json!({
            "com.docker.compose.project": "proj-b",
            "com.docker.compose.service": "worker-b",
            "com.docker.compose.project.working_dir": "/srv/host-b",
        })),
    );
    m.set_resolved_cfg(&json!({
        "name": "proj-a",
        "services": { "worker-a": {} }
    }));
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["working_dir"], "/srv/host-a");
    assert_eq!(body["services"], json!(["worker-a"]));
}

#[tokio::test]
async fn updater_lookup_500_creates_nothing() {
    let m = MockDocker {
        updater_inspect_error: Some((
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"message": "daemon error"}),
        )),
        ..MockDocker::default()
    };
    let mock = Arc::new(Mutex::new(m));
    let (_s, app) = build_worker(mock.clone(), |_| {}).await;
    let (status, body) = post_update_self(&app, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("refused to start")
    );
    assert!(mock.lock().unwrap().creates.is_empty());
}

#[tokio::test]
async fn failed_start_cleans_up_check_and_helper_and_unknown_start_keeps_hold() {
    // 1. Preflight container that fails to start is removed with force=true.
    let m1 = MockDocker {
        preflight_start_error: Some((
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"message": "start failed"}),
        )),
        ..MockDocker::default()
    };
    let mock1 = Arc::new(Mutex::new(m1));
    let (_s, app1) = build_worker(mock1.clone(), |_| {}).await;
    let (status, _) = post_update_self(&app1, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    {
        let g = mock1.lock().unwrap();
        assert!(
            g.removes
                .iter()
                .any(|(id, force)| id.starts_with("preflight-") && *force)
        );
        assert!(g.updater_create().is_none());
    }

    // 2. Helper that fails to start with 500 is removed with force=true and clears downgrade hold.
    let dir2 = tempfile::tempdir().unwrap();
    let mut m2 = MockDocker {
        updater_start_error: Some((
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"message": "start failed"}),
        )),
        ..MockDocker::default()
    };
    m2.set_resolved_cfg(&json!({
        "name": "cashpilot",
        "services": { "cashpilot-worker": { "image": "drumsergio/cashpilot-worker:3.4.0" } }
    }));
    let mock2 = Arc::new(Mutex::new(m2));
    let (state2, app2) = build_worker(mock2.clone(), |ws| {
        ws.data_dir = dir2.path().to_path_buf();
    })
    .await;
    let (status, _) = post_update_self(&app2, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    {
        let g = mock2.lock().unwrap();
        assert!(
            g.removes
                .iter()
                .any(|(id, force)| id.starts_with("uuuu") && *force)
        );
    }
    assert_eq!(downgrade_running(&state2).await, Some(false));

    // 3. Helper whose start returns 504 (outcome unknown) keeps downgrade hold and is NOT removed.
    let dir3 = tempfile::tempdir().unwrap();
    let mut m3 = MockDocker {
        updater_start_error: Some((
            StatusCode::GATEWAY_TIMEOUT,
            json!({"message": "gateway timeout"}),
        )),
        ..MockDocker::default()
    };
    m3.set_resolved_cfg(&json!({
        "name": "cashpilot",
        "services": { "cashpilot-worker": { "image": "drumsergio/cashpilot-worker:3.4.0" } }
    }));
    let mock3 = Arc::new(Mutex::new(m3));
    let (state3, app3) = build_worker(mock3.clone(), |ws| {
        ws.data_dir = dir3.path().to_path_buf();
    })
    .await;
    let (status, _) = post_update_self(&app3, Some("fixture-worker-key")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    {
        let mut g = mock3.lock().unwrap();
        assert!(
            !g.removes.iter().any(|(id, _)| id.starts_with("uuuu")),
            "unknown-outcome helper must not be removed"
        );
        // Remove the fake helper from Docker so downgrade_running can only
        // return Some(true) from the in-memory hold.
        g.containers.remove(UPDATER_NAME);
    }
    assert_eq!(downgrade_running(&state3).await, Some(true));
}

#[tokio::test]
async fn a_docker_error_while_looking_up_a_container_creates_nothing() {
    // (container, answer, whether the update goes on)
    for (name, status, goes_on) in [
        ("worker-host", StatusCode::INTERNAL_SERVER_ERROR, false),
        ("cashpilot-ui", StatusCode::INTERNAL_SERVER_ERROR, false),
        ("cashpilot-ui", StatusCode::BAD_GATEWAY, false),
        // The socket proxy hides containers that are not CashPilot's.
        ("cashpilot-ui", StatusCode::FORBIDDEN, true),
    ] {
        let mut m = MockDocker::default();
        m.inspect_errors.insert(name.to_owned(), status);
        let mock = Arc::new(Mutex::new(m));
        let (_state, app) = build_worker(mock.clone(), |_| {}).await;
        let (code, body) = post_update_self(&app, Some("fixture-worker-key")).await;
        if goes_on {
            assert_eq!(code, StatusCode::OK, "{name} {status}: {body}");
            assert_eq!(body["services"], json!(["cashpilot-worker"]));
        } else {
            assert_eq!(
                code,
                StatusCode::SERVICE_UNAVAILABLE,
                "{name} {status}: {body}"
            );
            assert!(mock.lock().unwrap().creates.is_empty(), "{name} {status}");
        }
    }
}

#[tokio::test]
async fn the_helper_gets_the_docker_socket_that_the_worker_uses() {
    let rootless = "/run/user/1000/docker.sock";
    let usual = "/var/run/docker.sock";
    for (docker_host, host_config, mounts, expected) in [
        // Rootless Docker, mounted at the usual path (short and long Compose syntax).
        (
            "",
            json!({"Binds": [format!("{rootless}:{usual}:rw")]}),
            json!([]),
            rootless,
        ),
        (
            "unix:///var/run/docker.sock",
            json!({"Mounts": [{"Type": "bind", "Source": rootless, "Target": "/run/docker.sock"}]}),
            json!([]),
            rootless,
        ),
        // Mounted at its own path, with DOCKER_HOST pointing there.
        (
            "unix:///run/user/1000/docker.sock",
            json!({"Binds": [format!("{rootless}:{rootless}")]}),
            json!([]),
            rootless,
        ),
        // Only the folder is mounted, and the deepest mount wins.
        (
            "unix:///sockets/docker.sock",
            json!({"Binds": ["/srv:/", "/run/user/1000:/sockets/", "/data:/data"]}),
            json!([]),
            rootless,
        ),
        // Seen only in the resolved mounts.
        (
            "",
            json!({}),
            json!([{"Type": "bind", "Source": rootless, "Destination": usual}]),
            rootless,
        ),
        // A TCP address, no mount, a volume or a similar name: the usual path.
        ("tcp://socket-proxy:2375", json!({}), json!([]), usual),
        // A TCP address with a socket mount that the worker does not use.
        (
            "tcp://socket-proxy:2375",
            json!({"Binds": [format!("{rootless}:{usual}"), "/host/run:/run".to_owned()]}),
            json!([]),
            usual,
        ),
        (
            "",
            json!({"Binds": ["/x/docker.sock:/var/run/docker.sock.old"]}),
            json!([]),
            usual,
        ),
        (
            "",
            json!({"Binds": ["docker-socket:/var/run"]}),
            json!([]),
            usual,
        ),
    ] {
        let mut me = worker_container(compose_labels());
        for (key, value) in host_config.as_object().unwrap() {
            me["HostConfig"][key] = value.clone();
        }
        me["Mounts"] = mounts;
        let mut m = MockDocker::default();
        m.containers.insert("cashpilot-worker".to_owned(), me);
        let mock = Arc::new(Mutex::new(m));
        let (_state, app) = build_worker(mock.clone(), |ws| {
            ws.docker_host = docker_host.to_owned();
        })
        .await;
        let (code, body) = post_update_self(&app, Some("fixture-worker-key")).await;
        assert_eq!(code, StatusCode::OK, "{docker_host} {host_config}: {body}");
        let guard = mock.lock().unwrap();
        let helper = guard.updater_create().expect("updater created");
        assert_eq!(
            binds_of(helper)[0],
            format!("{expected}:/var/run/docker.sock:rw"),
            "{docker_host} {host_config}"
        );
    }
}
