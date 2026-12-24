//! Integration tests for proxied-copy recovery, watchdog trips, and heartbeat inventory:
//! - watchdog trip detection (exit 86), holding & stopping earner, blocking cap start, owner Start recovery
//! - `recover_moves` for committed moves and undone/created moves
//! - `_settle_replaced` restoring aside when holder gone and retiring aside when committed
//! - `migrate_legacy` moving a legacy per-copy pair into a shared tunnel
//! - heartbeat payload `proxied`, `proxied_listed`, and 5 proxied feature flags
//! - `_start_down_tunnel` restarting down shared tunnel only when copy is unheld

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use cashpilot_config::secrets::Secret;
use cashpilot_tunnel_spec::{
    LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE, ROLE_TUNNEL, earner_name,
    shared_tunnel_name, tunnel_name,
};

const ROLE_EARNER: &str = "earner";
use cashpilot_worker::deploy::REPLACED_SUFFIX;
use cashpilot_worker::heartbeat;
use cashpilot_worker::proxy_tunnel::{
    MOVING_SUFFIX, STAGED_SUFFIX, TRIP_EXIT, legacy, markers, recovery, status,
};
use cashpilot_worker::state::WorkerState;
use cashpilot_worker::{WorkerAuthConfig, build_worker_router_with_state};
use cashpilot_worker_runtime::DockerClient;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

const TOK: &str = "part-c-test-token";

#[derive(Default)]
struct FakeContainer {
    id: String,
    name: String,
    image: String,
    status: String,
    exit_code: i64,
    started_at: String,
    created: String,
    labels: BTreeMap<String, String>,
    env: Vec<String>,
    host_config: Value,
    secret_files: BTreeMap<String, String>,
    ready_json: Option<String>,
    tripped: bool,
}

#[derive(Default)]
struct FakeDockerC {
    seq: u64,
    containers: HashMap<String, FakeContainer>,
    by_name: HashMap<String, String>,
    execs: HashMap<String, (String, String)>,
    stats: HashMap<String, Value>,
}

impl FakeDockerC {
    fn next_id(&mut self) -> String {
        self.seq += 1;
        format!("{:064x}", self.seq)
    }

    fn resolve_id(&self, name_or_id: &str) -> Option<String> {
        if self.containers.contains_key(name_or_id) {
            return Some(name_or_id.to_owned());
        }
        self.by_name.get(name_or_id).cloned()
    }

    fn inspect_json(c: &FakeContainer) -> Value {
        json!({
            "Id": c.id,
            "Name": format!("/{}", c.name),
            "Created": c.created,
            "Image": format!("sha256:{}", c.image),
            "State": {
                "Status": c.status,
                "Running": c.status == "running",
                "ExitCode": c.exit_code,
                "StartedAt": c.started_at,
            },
            "Config": {
                "Image": c.image,
                "Env": c.env,
                "Labels": c.labels,
            },
            "HostConfig": c.host_config,
            "Mounts": [],
            "NetworkSettings": {"Networks": {}}
        })
    }

    fn list_item(c: &FakeContainer) -> Value {
        // Strictly list fields only (no HostConfig, Config, StartedAt, ExitCode).
        json!({
            "Id": c.id,
            "Names": [format!("/{}", c.name)],
            "Image": c.image,
            "State": c.status,
            "Status": c.status,
            "Labels": c.labels,
        })
    }
}

type SharedFake = Arc<Mutex<FakeDockerC>>;

async fn spawn_fake_docker_c(fake: SharedFake) -> DockerClient {
    let app =
        Router::new()
            .route("/_ping", get(|| async { "OK" }))
            .route("/images/create", post(|| async { (StatusCode::OK, "") }))
            .route(
                "/images/{*rest}",
                get(|Path(rest): Path<String>| async move {
                    let img = rest.strip_suffix("/json").unwrap_or(&rest);
                    (
                        StatusCode::OK,
                        axum::Json(json!({"Id": format!("sha256:{img}")})),
                    )
                }),
            )
            .route(
                "/containers/json",
                get(|State(f): State<SharedFake>| async move {
                    let g = f.lock().unwrap();
                    let items: Vec<Value> =
                        g.containers.values().map(FakeDockerC::list_item).collect();
                    axum::Json(Value::Array(items))
                }),
            )
            .route(
                "/containers/create",
                post(
                    |State(f): State<SharedFake>,
                     Query(q): Query<HashMap<String, String>>,
                     axum::Json(body): axum::Json<Value>| async move {
                        let mut g = f.lock().unwrap();
                        let name = q.get("name").cloned().unwrap_or_else(|| "anon".into());
                        if g.by_name.contains_key(&name) {
                            return (
                                StatusCode::CONFLICT,
                                axum::Json(json!({"message": "name in use"})),
                            )
                                .into_response();
                        }
                        let joined = body
                            .pointer("/HostConfig/NetworkMode")
                            .and_then(Value::as_str)
                            .is_some_and(|m| m.starts_with("container:"));
                        if joined
                            && body
                                .get("Hostname")
                                .and_then(Value::as_str)
                                .is_some_and(|h| !h.is_empty())
                        {
                            return (
                                StatusCode::BAD_REQUEST,
                                axum::Json(json!({"message": "conflicting options: hostname and the network mode"})),
                            )
                                .into_response();
                        }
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
                                    .filter_map(|(k, v)| {
                                        v.as_str().map(|s| (k.clone(), s.to_owned()))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let env: Vec<String> = body
                            .get("Env")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let host_config =
                            body.get("HostConfig").cloned().unwrap_or_else(|| json!({}));
                        g.by_name.insert(name.clone(), id.clone());
                        g.containers.insert(
                            id.clone(),
                            FakeContainer {
                                id: id.clone(),
                                name,
                                image,
                                status: "created".into(),
                                exit_code: 0,
                                started_at: "0001-01-01T00:00:00Z".into(),
                                created: "2026-01-01T00:00:00Z".into(),
                                labels,
                                env,
                                host_config,
                                secret_files: BTreeMap::new(),
                                ready_json: None,
                                tripped: false,
                            },
                        );
                        (StatusCode::CREATED, axum::Json(json!({"Id": id}))).into_response()
                    },
                ),
            )
            .route(
                "/containers/{id}/stats",
                get(
                    |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                        let g = f.lock().unwrap();
                        match g.resolve_id(&id).and_then(|cid| g.stats.get(&cid).cloned()) {
                            Some(v) => (StatusCode::OK, axum::Json(v)).into_response(),
                            None => (
                                StatusCode::NOT_FOUND,
                                axum::Json(json!({"message": "no stats"})),
                            )
                                .into_response(),
                        }
                    },
                ),
            )
            .route(
                "/containers/{id}/json",
                get(
                    |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                        let g = f.lock().unwrap();
                        match g.resolve_id(&id).and_then(|cid| g.containers.get(&cid)) {
                            Some(c) => (StatusCode::OK, axum::Json(FakeDockerC::inspect_json(c)))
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
                "/containers/{id}/start",
                post(
                    |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                        let mut g = f.lock().unwrap();
                        let Some(cid) = g.resolve_id(&id) else {
                            return (
                                StatusCode::NOT_FOUND,
                                axum::Json(json!({"message": "No such container"})),
                            )
                                .into_response();
                        };
                        g.seq += 1;
                        let ts = format!(
                            "2026-12-23T19:30:{:02}.{:03}Z",
                            (g.seq / 10) % 60,
                            g.seq % 1000
                        );
                        let c = g.containers.get_mut(&cid).unwrap();
                        c.status = "running".into();
                        c.exit_code = 0;
                        c.started_at = ts;
                        if c.labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL) {
                            c.ready_json =
                                Some(r#"{"ip":"8.8.4.4","country":"US","ms":18}"#.into());
                        }
                        StatusCode::NO_CONTENT.into_response()
                    },
                ),
            )
            .route(
                "/containers/{id}/stop",
                post(
                    |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                        let mut g = f.lock().unwrap();
                        let Some(cid) = g.resolve_id(&id) else {
                            return (
                                StatusCode::NOT_FOUND,
                                axum::Json(json!({"message": "No such container"})),
                            )
                                .into_response();
                        };
                        let c = g.containers.get_mut(&cid).unwrap();
                        c.status = "exited".into();
                        c.ready_json = None;
                        StatusCode::NO_CONTENT.into_response()
                    },
                ),
            )
            .route(
                "/containers/{id}/restart",
                post(
                    |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                        let mut g = f.lock().unwrap();
                        let Some(cid) = g.resolve_id(&id) else {
                            return (
                                StatusCode::NOT_FOUND,
                                axum::Json(json!({"message": "No such container"})),
                            )
                                .into_response();
                        };
                        g.seq += 1;
                        let ts = format!(
                            "2026-12-23T19:30:{:02}.{:03}Z",
                            (g.seq / 10) % 60,
                            g.seq % 1000
                        );
                        let c = g.containers.get_mut(&cid).unwrap();
                        c.status = "running".into();
                        c.started_at = ts;
                        StatusCode::NO_CONTENT.into_response()
                    },
                ),
            )
            .route(
                "/containers/{id}/rename",
                post(
                    |State(f): State<SharedFake>,
                     Path(id): Path<String>,
                     Query(q): Query<HashMap<String, String>>| async move {
                        let mut g = f.lock().unwrap();
                        let Some(cid) = g.resolve_id(&id) else {
                            return (
                                StatusCode::NOT_FOUND,
                                axum::Json(json!({"message": "No such container"})),
                            )
                                .into_response();
                        };
                        let new_name = q.get("name").cloned().unwrap_or_default();
                        if g.by_name
                            .get(&new_name)
                            .is_some_and(|existing| existing != &cid)
                        {
                            return (
                                StatusCode::CONFLICT,
                                axum::Json(json!({"message": "name in use"})),
                            )
                                .into_response();
                        }
                        let old_name = g.containers.get(&cid).unwrap().name.clone();
                        g.by_name.remove(&old_name);
                        g.by_name.insert(new_name.clone(), cid.clone());
                        g.containers.get_mut(&cid).unwrap().name = new_name;
                        StatusCode::NO_CONTENT.into_response()
                    },
                ),
            )
            .route(
                "/containers/{id}",
                delete(
                    |State(f): State<SharedFake>, Path(id): Path<String>| async move {
                        let mut g = f.lock().unwrap();
                        let Some(cid) = g.resolve_id(&id) else {
                            return (
                                StatusCode::NOT_FOUND,
                                axum::Json(json!({"message": "No such container"})),
                            )
                                .into_response();
                        };
                        if let Some(c) = g.containers.remove(&cid) {
                            g.by_name.remove(&c.name);
                        }
                        StatusCode::NO_CONTENT.into_response()
                    },
                ),
            )
            .route(
                "/containers/{id}/archive",
                put(
                    |State(f): State<SharedFake>,
                     Path(id): Path<String>,
                     body: axum::body::Bytes| async move {
                        let mut g = f.lock().unwrap();
                        let Some(cid) = g.resolve_id(&id) else {
                            return (
                                StatusCode::NOT_FOUND,
                                axum::Json(json!({"message": "No such container"})),
                            )
                                .into_response();
                        };
                        let raw = body.as_ref();
                        let mut off = 0usize;
                        let mut files = BTreeMap::new();
                        while off + 512 <= raw.len() {
                            let hdr = &raw[off..off + 512];
                            if hdr.iter().all(|&b| b == 0) {
                                break;
                            }
                            let name_end = hdr[..100].iter().position(|&b| b == 0).unwrap_or(100);
                            let name_str = std::str::from_utf8(&hdr[..name_end]).unwrap_or("");
                            let fname = name_str.rsplit('/').next().unwrap_or("").to_owned();
                            let size_str = std::str::from_utf8(&hdr[124..136])
                                .unwrap_or("0")
                                .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
                            let size = usize::from_str_radix(size_str, 8).unwrap_or(0);
                            let data_start = off + 512;
                            let data_end = (data_start + size).min(raw.len());
                            let content =
                                String::from_utf8_lossy(&raw[data_start..data_end]).into_owned();
                            if !fname.is_empty() {
                                files.insert(fname, content);
                            }
                            off = data_start + size.div_ceil(512) * 512;
                        }
                        let c = g.containers.get_mut(&cid).unwrap();
                        for (k, v) in files {
                            c.secret_files.insert(k, v);
                        }
                        StatusCode::OK.into_response()
                    },
                )
                .get(
                    |State(f): State<SharedFake>,
                     Path(id): Path<String>,
                     Query(q): Query<HashMap<String, String>>| async move {
                        let g = f.lock().unwrap();
                        let Some(cid) = g.resolve_id(&id) else {
                            return (
                                StatusCode::NOT_FOUND,
                                axum::Json(json!({"message": "No such container"})),
                            )
                                .into_response();
                        };
                        let path = q.get("path").cloned().unwrap_or_default();
                        let fname = path.rsplit('/').next().unwrap_or("");
                        let c = g.containers.get(&cid).unwrap();
                        let Some(content) = c.secret_files.get(fname) else {
                            return (
                                StatusCode::NOT_FOUND,
                                axum::Json(json!({"message": "no such file"})),
                            )
                                .into_response();
                        };
                        let mut single = BTreeMap::new();
                        single.insert(fname.to_owned(), content.clone());
                        let tar_bytes = cashpilot_tunnel_spec::tar::secret_tar(&single, 0);
                        (StatusCode::OK, tar_bytes).into_response()
                    },
                ),
            )
            .route(
                "/containers/{id}/exec",
                post(
                    |State(f): State<SharedFake>,
                     Path(id): Path<String>,
                     axum::Json(body): axum::Json<Value>| async move {
                        let mut g = f.lock().unwrap();
                        let Some(cid) = g.resolve_id(&id) else {
                            return (
                                StatusCode::NOT_FOUND,
                                axum::Json(json!({"message": "No such container"})),
                            )
                                .into_response();
                        };
                        let cmd: Vec<String> = body
                            .get("Cmd")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default();
                        g.seq += 1;
                        let exec_id = format!("exec-{}", g.seq);
                        g.execs.insert(exec_id.clone(), (cid, cmd.join(" ")));
                        (StatusCode::CREATED, axum::Json(json!({"Id": exec_id}))).into_response()
                    },
                ),
            )
            .route(
                "/exec/{eid}/start",
                post(
                    |State(f): State<SharedFake>, Path(eid): Path<String>| async move {
                        let g = f.lock().unwrap();
                        let (cid, cmd) = g
                            .execs
                            .get(&eid)
                            .map(|(c, m)| (c.as_str(), m.as_str()))
                            .unwrap_or(("", ""));
                        let out = if cmd == "cat /run/ready" {
                            g.containers
                                .get(cid)
                                .and_then(|c| c.ready_json.clone())
                                .unwrap_or_default()
                        } else {
                            String::new()
                        };
                        let mut frame = Vec::new();
                        if !out.is_empty() {
                            frame.extend_from_slice(&[1, 0, 0, 0]);
                            frame.extend_from_slice(&(out.len() as u32).to_be_bytes());
                            frame.extend_from_slice(out.as_bytes());
                        }
                        (StatusCode::OK, frame).into_response()
                    },
                ),
            )
            .route(
                "/exec/{eid}/json",
                get(
                    |State(f): State<SharedFake>, Path(eid): Path<String>| async move {
                        let g = f.lock().unwrap();
                        let (cid, cmd) = g
                            .execs
                            .get(&eid)
                            .map(|(c, m)| (c.as_str(), m.as_str()))
                            .unwrap_or(("", ""));
                        let code = if cmd == "cat /run/ready" {
                            if g.containers
                                .get(cid)
                                .and_then(|c| c.ready_json.as_ref())
                                .is_some()
                            {
                                0
                            } else {
                                1
                            }
                        } else if cmd == "test -e /run/tripped" {
                            if g.containers.get(cid).is_some_and(|c| c.tripped) {
                                0
                            } else {
                                1
                            }
                        } else {
                            0
                        };
                        axum::Json(json!({"ExitCode": code}))
                    },
                ),
            )
            .route(
                "/volumes/create",
                post(|axum::Json(body): axum::Json<Value>| async move {
                    let name = body
                        .get("Name")
                        .and_then(Value::as_str)
                        .unwrap_or("vol")
                        .to_owned();
                    (StatusCode::CREATED, axum::Json(json!({"Name": name}))).into_response()
                }),
            )
            .route(
                "/volumes/{name}",
                get(|Path(name): Path<String>| async move {
                    axum::Json(json!({"Name": name})).into_response()
                })
                .delete(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/networks/{id}",
                delete(|| async { StatusCode::NO_CONTENT }),
            )
            .with_state(fake);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    DockerClient::from_host(&format!("http://{addr}")).unwrap()
}

struct Harness {
    app: Router,
    state: Arc<WorkerState>,
    fake: SharedFake,
    _dir: tempfile::TempDir,
}

async fn make_harness() -> Harness {
    let fake = Arc::new(Mutex::new(FakeDockerC::default()));
    let docker = spawn_fake_docker_c(fake.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(TOK)),
        fleet_key: None,
        key_pending: false,
        worker_name: "worker-c".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = dir.path().to_path_buf();
    state.version = "3.9.0".to_owned();
    state.isolation_env = "off".to_owned();
    state.proxied.ready_timeout = Duration::from_millis(250);
    state.proxied.ready_poll_interval = Duration::from_millis(20);
    state.proxied.staged_stale_seconds = 0;
    state.proxied.tunnel_image_override = Some("ghcr.io/geiserx/cashpilot-tunnel:v1".into());
    *state.proxied.egress_ip_override.lock().unwrap() = Some(Some("1.1.1.1".into()));
    let state = Arc::new(state);
    let app = build_worker_router_with_state(state.clone());
    Harness {
        app,
        state,
        fake,
        _dir: dir,
    }
}

async fn send(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {TOK}"))
        .header("content-type", "application/json");
    let resp: Response = app
        .clone()
        .oneshot(
            req.body(match body {
                Some(b) => Body::from(b.to_string()),
                None => Body::empty(),
            })
            .unwrap(),
        )
        .await
        .unwrap();
    let st = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (st, val)
}

#[tokio::test]
async fn watchdog_trip_holds_copy_stops_earner_blocks_cap_start_and_allows_owner_start() {
    let h = make_harness().await;
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/60/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let earner_id = body["container_id"].as_str().unwrap().to_owned();
    let tunnel_id = body["tunnel_id"].as_str().unwrap().to_owned();

    // Simulate cp-watch trip (exit 86) on the tunnel while earner is still running.
    {
        let mut g = h.fake.lock().unwrap();
        let t = g.containers.get_mut(&tunnel_id).unwrap();
        t.status = "exited".into();
        t.exit_code = TRIP_EXIT;
        t.ready_json = None;
    }

    // Heartbeat status pass detects exit 86, holds copy, stops earner, reports tripped=true.
    let (list, listed) = status::status_with_inventory(&h.state, false)
        .await
        .unwrap();
    assert!(listed);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["tripped"], true);
    assert_eq!(list[0]["held"], true);
    assert_eq!(
        h.fake.lock().unwrap().containers[&earner_id].status,
        "exited"
    );
    assert!(
        markers::tripped_copies(&h.state.proxied, &h.state.data_dir)
            .unwrap()
            .contains("cashpilot-honeygain-p60")
    );

    // Traffic-cap start (unless_tripped=true) must be refused with 409 tunnel_tripped.
    let (st, cap_err) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/60/start",
        Some(json!({
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "unless_tripped": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{cap_err}");
    assert_eq!(cap_err["detail"]["error"], "tunnel_tripped");

    // Owner Start clears the trip hold and starts both tunnel and earner.
    let (st, ok) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/60/start",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ok}");
    assert_eq!(
        h.fake.lock().unwrap().containers[&tunnel_id].status,
        "running"
    );
    assert_eq!(
        h.fake.lock().unwrap().containers[&earner_id].status,
        "running"
    );
    assert!(
        !markers::held(&h.state.proxied, &h.state.data_dir)
            .unwrap()
            .contains("cashpilot-honeygain-p60")
    );
}

#[tokio::test]
async fn recover_moves_finishes_committed_move_and_undoes_created_move() {
    let h = make_harness().await;
    // 1. Committed move: clone holds canonical name in ready tunnel, original is `-moving`.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/65/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let clone_id = body["container_id"].as_str().unwrap().to_owned();
    let tid = body["tunnel_id"].as_str().unwrap().to_owned();
    let cname = earner_name("honeygain", 65);
    let aside_name = format!("{cname}{MOVING_SUFFIX}");

    let old_id = {
        let mut g = h.fake.lock().unwrap();
        let oid = g.next_id();
        let mut lbls = BTreeMap::new();
        lbls.insert(LABEL_MANAGED.into(), "true".into());
        lbls.insert(LABEL_ROLE.into(), ROLE_EARNER.into());
        lbls.insert(LABEL_SERVICE.into(), "honeygain".into());
        lbls.insert(LABEL_PROXY.into(), "65".into());
        g.by_name.insert(aside_name.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: aside_name.clone(),
                image: "honeygain/honeygain:latest".into(),
                status: "exited".into(),
                started_at: "2026-12-23T18:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: lbls,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        oid
    };
    markers::record_pair(
        &h.state.proxied,
        &h.state.data_dir,
        markers::MOVE_MARKER,
        &cname,
        &old_id,
        &clone_id,
        "committed",
        false,
    )
    .unwrap();

    let done = recovery::recover_moves(&h.state, Some(0.0), None, None).await;
    assert!(done.iter().any(|m| m.contains(&aside_name)), "{done:?}");
    assert!(!h.fake.lock().unwrap().containers.contains_key(&old_id));
    assert!(
        markers::half_done_changes(&h.state.data_dir)
            .unwrap()
            .is_empty()
    );

    // 2. Created move where destination tunnel is gone: undoes move, removes `-next`, restores `-moving`.
    let cname2 = earner_name("earnapp", 66);
    let aside2 = format!("{cname2}{MOVING_SUFFIX}");
    let staged2 = format!("{cname2}{STAGED_SUFFIX}");
    let (old2, clone2) = {
        let mut g = h.fake.lock().unwrap();
        let oid = g.next_id();
        let cid = g.next_id();
        let mut lbls = BTreeMap::new();
        lbls.insert(LABEL_MANAGED.into(), "true".into());
        lbls.insert(LABEL_ROLE.into(), ROLE_EARNER.into());
        lbls.insert(LABEL_SERVICE.into(), "earnapp".into());
        lbls.insert(LABEL_PROXY.into(), "66".into());
        g.by_name.insert(aside2.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: aside2.clone(),
                image: "fazalfarhan01/earnapp:lite".into(),
                status: "exited".into(),
                started_at: "2026-12-23T18:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: lbls.clone(),
                host_config: json!({"NetworkMode": "container:old-tun"}),
                ..Default::default()
            },
        );
        g.by_name.insert(staged2.clone(), cid.clone());
        g.containers.insert(
            cid.clone(),
            FakeContainer {
                id: cid.clone(),
                name: staged2.clone(),
                image: "fazalfarhan01/earnapp:lite".into(),
                status: "created".into(),
                started_at: "0001-01-01T00:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: lbls,
                host_config: json!({"NetworkMode": "container:gone-tun"}),
                ..Default::default()
            },
        );
        (oid, cid)
    };
    markers::record_pair(
        &h.state.proxied,
        &h.state.data_dir,
        markers::MOVE_MARKER,
        &cname2,
        &old2,
        &clone2,
        "created",
        false,
    )
    .unwrap();

    let done2 = recovery::recover_moves(&h.state, Some(0.0), None, None).await;
    assert!(done2.iter().any(|m| m.contains(&cname2)), "{done2:?}");
    let g = h.fake.lock().unwrap();
    assert_eq!(
        g.by_name.get(&cname2).map(String::as_str),
        Some(old2.as_str())
    );
    assert!(!g.containers.contains_key(&clone2));
}

#[tokio::test]
async fn settle_replaced_restores_orphan_aside_and_retires_committed_aside() {
    let h = make_harness().await;
    let cname = earner_name("honeygain", 68);
    let aside_name = format!("{cname}{REPLACED_SUFFIX}");
    let aside_id = {
        let mut g = h.fake.lock().unwrap();
        let aid = g.next_id();
        let mut lbls = BTreeMap::new();
        lbls.insert(LABEL_MANAGED.into(), "true".into());
        lbls.insert(LABEL_ROLE.into(), ROLE_EARNER.into());
        lbls.insert(LABEL_SERVICE.into(), "honeygain".into());
        lbls.insert(LABEL_PROXY.into(), "68".into());
        g.by_name.insert(aside_name.clone(), aid.clone());
        g.containers.insert(
            aid.clone(),
            FakeContainer {
                id: aid.clone(),
                name: aside_name.clone(),
                image: "honeygain/honeygain:latest".into(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: lbls,
                ..Default::default()
            },
        );
        aid
    };

    // No holder exists -> status pass settles and restores aside back to canonical name!
    let _ = status::status_with_inventory(&h.state, false)
        .await
        .unwrap();
    assert_eq!(
        h.fake
            .lock()
            .unwrap()
            .by_name
            .get(&cname)
            .map(String::as_str),
        Some(aside_id.as_str())
    );

    // Part 2: Committed redeploy aside (CREATED_MARKER present, not in KEPT_MARKER, holder not
    // in FAILED_MARKER, holder running in a ready tunnel) -> retired and removed!
    let (tid, holder_id, old_aside_id) = {
        let mut g = h.fake.lock().unwrap();
        g.containers.clear();
        g.by_name.clear();
        let tid = g.next_id();
        let hid = g.next_id();
        let oid = g.next_id();
        let mut t_lbls = BTreeMap::new();
        t_lbls.insert(LABEL_MANAGED.into(), "true".into());
        t_lbls.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        t_lbls.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        t_lbls.insert(LABEL_PROXY.into(), "68".into());
        g.by_name.insert(shared_tunnel_name(68, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(68, None),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: t_lbls,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4","country":"US","ms":12}"#.into()),
                ..Default::default()
            },
        );
        let mut e_lbls = BTreeMap::new();
        e_lbls.insert(LABEL_MANAGED.into(), "true".into());
        e_lbls.insert(LABEL_ROLE.into(), ROLE_EARNER.into());
        e_lbls.insert(LABEL_SERVICE.into(), "honeygain".into());
        e_lbls.insert(LABEL_PROXY.into(), "68".into());
        g.by_name.insert(cname.clone(), hid.clone());
        g.containers.insert(
            hid.clone(),
            FakeContainer {
                id: hid.clone(),
                name: cname.clone(),
                image: "honeygain/honeygain:latest".into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: e_lbls.clone(),
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(aside_name.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: aside_name.clone(),
                image: "honeygain/honeygain:latest".into(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: e_lbls,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        (tid, hid, oid)
    };
    let _ = tid;
    markers::record_created(
        &h.state.proxied,
        &h.state.data_dir,
        &cname,
        &old_aside_id,
        &holder_id,
    )
    .unwrap();
    let _ = status::status_with_inventory(&h.state, false)
        .await
        .unwrap();
    assert!(
        !h.fake
            .lock()
            .unwrap()
            .containers
            .contains_key(&old_aside_id),
        "committed aside must be retired once holder runs in a ready tunnel"
    );
    assert_eq!(
        h.fake
            .lock()
            .unwrap()
            .by_name
            .get(&cname)
            .map(String::as_str),
        Some(holder_id.as_str())
    );
}

#[tokio::test]
async fn migrate_legacy_moves_running_legacy_pair_into_shared_tunnel() {
    let h = make_harness().await;
    let leg_tun_name = tunnel_name("honeygain", 70);
    let ename = earner_name("honeygain", 70);

    let (leg_tid, leg_eid) = {
        let mut g = h.fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();
        let mut t_lbls = BTreeMap::new();
        t_lbls.insert(LABEL_MANAGED.into(), "true".into());
        t_lbls.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        t_lbls.insert(LABEL_SERVICE.into(), "honeygain".into());
        t_lbls.insert(LABEL_PROXY.into(), "70".into());

        let mut secret_files = BTreeMap::new();
        secret_files.insert("kind".into(), "socks5".into());
        secret_files.insert("proxy_host".into(), "1.2.3.4".into());
        secret_files.insert("proxy_ip".into(), "1.2.3.4".into());
        secret_files.insert("proxy_port".into(), "1080".into());
        secret_files.insert("own_ip".into(), "1.1.1.1".into());

        g.by_name.insert(leg_tun_name.clone(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: leg_tun_name.clone(),
                image: "ghcr.io/geiserx/cashpilot-tunnel:v1".into(),
                status: "running".into(),
                started_at: "2026-12-23T18:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: t_lbls,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                secret_files,
                ready_json: Some(r#"{"ip":"8.8.4.4","country":"US","ms":20}"#.into()),
                ..Default::default()
            },
        );

        let mut e_lbls = BTreeMap::new();
        e_lbls.insert(LABEL_MANAGED.into(), "true".into());
        e_lbls.insert(LABEL_ROLE.into(), ROLE_EARNER.into());
        e_lbls.insert(LABEL_SERVICE.into(), "honeygain".into());
        e_lbls.insert(LABEL_PROXY.into(), "70".into());
        g.by_name.insert(ename.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: ename.clone(),
                image: "honeygain/honeygain:latest".into(),
                status: "running".into(),
                started_at: "2026-12-23T18:01:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: e_lbls,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        (tid, eid)
    };
    markers::record_container(&h.state.proxied, &h.state.data_dir, &ename, Some(&leg_eid));

    let moved = legacy::migrate_legacy(&h.state).await;
    assert_eq!(moved, vec![ename.clone()]);
    let g = h.fake.lock().unwrap();
    let shared_name = shared_tunnel_name(70, None);
    let shared_id = g
        .by_name
        .get(&shared_name)
        .expect("shared tunnel created")
        .clone();
    assert!(!g.containers.contains_key(&leg_tid));
    let new_eid = g.by_name.get(&ename).unwrap();
    assert_ne!(new_eid, &leg_eid);
    assert_eq!(
        g.containers[new_eid].host_config["NetworkMode"],
        format!("container:{shared_id}")
    );
}

#[tokio::test]
async fn heartbeat_payload_reports_proxied_inventory_and_feature_flags_and_restarts_down_tunnel() {
    let h = make_harness().await;
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/80/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let tid = body["tunnel_id"].as_str().unwrap().to_owned();

    // 1. Build heartbeat payload -> verify feature flags & proxied inventory.
    let hb = heartbeat::build_heartbeat_payload(&h.state, vec![], true, true, None, None).await;
    let features: Vec<&str> = hb["system_info"]["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for expected in [
        "proxy_tunnel",
        "proxy_wireguard",
        "route_at_deploy",
        "proxied_if_running",
        "proxied_isolation",
    ] {
        assert!(
            features.contains(&expected),
            "missing feature {expected} in {features:?}"
        );
    }
    assert_eq!(hb["system_info"]["proxied_listed"], true);
    let proxied = hb["system_info"]["proxied"].as_array().unwrap();
    assert_eq!(proxied.len(), 1);
    assert_eq!(proxied[0]["slug"], "honeygain");
    assert_eq!(proxied[0]["proxy_id"], 80);
    assert_eq!(proxied[0]["tunnel_shared"], true);
    assert_eq!(proxied[0]["exit_ip"], "8.8.4.4");
    assert_eq!(proxied[0]["held"], false);
    assert_eq!(proxied[0]["tripped"], false);

    // 2. Stop the tunnel (clean exit 0) while copy is unheld -> status pass restarts it!
    {
        let mut g = h.fake.lock().unwrap();
        let t = g.containers.get_mut(&tid).unwrap();
        t.status = "exited".into();
        t.exit_code = 0;
        t.ready_json = None;
    }
    let _ = status::status_with_inventory(&h.state, false)
        .await
        .unwrap();
    for _ in 0..50 {
        if h.fake.lock().unwrap().containers[&tid].status == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(h.fake.lock().unwrap().containers[&tid].status, "running");

    // 3. Stop the copy (marks `.proxied_held`), then stop the tunnel -> status pass does NOT restart it!
    let (st, _) = send(&h.app, Method::POST, "/api/proxied/honeygain/80/stop", None).await;
    assert_eq!(st, StatusCode::OK);
    {
        let mut g = h.fake.lock().unwrap();
        let t = g.containers.get_mut(&tid).unwrap();
        t.status = "exited".into();
        t.exit_code = 0;
        t.ready_json = None;
    }
    let _ = status::status_with_inventory(&h.state, false)
        .await
        .unwrap();
    assert_eq!(h.fake.lock().unwrap().containers[&tid].status, "exited");
}

#[tokio::test]
async fn proxied_status_reports_sidecar_byte_counts_and_identity_digest() {
    let h = make_harness().await;
    let uuid = "sdk-node-0123456789abcdef0123456789abcdef";
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/earnapp/81/deploy",
        Some(json!({
            "earner": {
                "image": "drumsergio/cashpilot-earnapp:1.665.73-r3@sha256:8b18f6814a9a49c0e1d883b008b22214b594c413f1456187eaa15cbf775476b7",
                "env": {"EARNAPP_UUID": uuid}
            },
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let tid = body["tunnel_id"].as_str().unwrap().to_owned();
    let eid = body["container_id"].as_str().unwrap().to_owned();

    // Attach multi-interface network stats to the sidecar container.
    {
        let mut g = h.fake.lock().unwrap();
        g.stats.insert(
            tid.clone(),
            json!({
                "networks": {
                    "eth0": {"rx_bytes": 1200, "tx_bytes": 3400},
                    "tun0": {"rx_bytes": 56, "tx_bytes": 78}
                }
            }),
        );
    }

    // Without collect_stats: byte counts stay null, identity_digest is still present.
    let (rows_no_stats, listed) = status::status_with_inventory(&h.state, false)
        .await
        .unwrap();
    assert!(listed);
    assert_eq!(rows_no_stats.len(), 1);
    assert!(rows_no_stats[0]["net_rx_bytes"].is_null());
    assert!(rows_no_stats[0]["net_tx_bytes"].is_null());

    // Expected keyed HMAC-SHA256 digest matching 3.x orchestrator._identity_entry.
    let svc = h.state.catalog.get("earnapp").unwrap().data();
    let mut env_map = HashMap::new();
    env_map.insert("EARNAPP_UUID".to_owned(), uuid.to_owned());
    let expected_digest = cashpilot_worker::identity::identity_digest(svc, &env_map, TOK).unwrap();
    assert_eq!(
        rows_no_stats[0]["identity_digest"].as_str(),
        Some(expected_digest.as_str())
    );

    // With collect_stats=true: sidecar byte counts are summed across interfaces.
    let (rows_stats, _) = status::status_with_inventory(&h.state, true).await.unwrap();
    assert_eq!(rows_stats[0]["net_rx_bytes"], 1256);
    assert_eq!(rows_stats[0]["net_tx_bytes"], 3478);
    assert_eq!(
        rows_stats[0]["identity_digest"].as_str(),
        Some(expected_digest.as_str())
    );

    // When the earner is recorded as failed, identity_digest is omitted (proxy_tunnel.py:6954).
    std::fs::write(
        h.state.data_dir.join(markers::FAILED_MARKER),
        format!("{eid}\n"),
    )
    .unwrap();
    let (rows_failed, _) = status::status_with_inventory(&h.state, true).await.unwrap();
    assert!(
        rows_failed[0].get("identity_digest").is_none(),
        "failed copy must not report identity_digest: {}",
        rows_failed[0]
    );
}
