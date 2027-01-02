//! Safety, invariant, and fault-injection tests for proxied copies and tunnel management.
//!
//! Enforces:
//! - Real Docker `Hostname` + `container:` refusal (joined containers omit `Hostname`)
//! - Critical-service step-up approval on proxied deploys
//! - Settling `-replaced` asides before deploy or start, and rollback marker preservation
//! - `CASHPILOT_EARNER_SECRETS=file` mode on proxied deploys
//! - Never starting an earner without a proven, ready, non-self-restarting tunnel (and live gate)
//! - Shared tunnel preservation on list errors and single-copy stop
//! - Routed deploy exclusivity (no second proxy, no direct copy, route released on deadline)
//! - Expected container checks, deadlines, volume ownership, foreign gate networks, full-tunnel WireGuard

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::Body,
    extract::{Path, Query, State},
    http::{Method, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use cashpilot_config::secrets::Secret;
use cashpilot_tunnel_spec::{
    LABEL_GATE, LABEL_GATE_OF, LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE, ROLE_TUNNEL,
    gate_name,
};
use cashpilot_worker::{
    WorkerAuthConfig, build_worker_router_with_state,
    proxy_tunnel::{gate, ops, sidecar, tunnel_mgr},
    state::WorkerState,
};
use cashpilot_worker_runtime::DockerClient;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

const TOK: &str = "safety-test-token";

#[derive(Default, Clone)]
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
    mounts: Vec<Value>,
    secret_files: BTreeMap<String, String>,
    ready_json: Option<String>,
    tripped: bool,
}

#[derive(Default)]
struct FakeDocker {
    seq: u64,
    containers: BTreeMap<String, FakeContainer>,
    by_name: HashMap<String, String>,
    networks: BTreeMap<String, Value>,
    bodies: HashMap<String, Value>,
    execs: HashMap<String, (String, String)>,
    fail_next_start: HashSet<String>,
    fail_next_ready: HashSet<String>,
    fail_stop: HashSet<String>,
    fail_remove: HashSet<String>,
    fail_rename_to: HashSet<String>,
    fail_list: bool,
    fail_list_after_create: Option<String>,
    fail_put_after_ready: Option<String>,
    ready_failed: bool,
    restart_tunnel_on_earner_start: Option<(String, String)>,
    default_exit: Option<String>,
}

impl FakeDocker {
    fn next_id(&mut self) -> String {
        self.seq += 1;
        format!("{:064x}", self.seq)
    }

    fn resolve_id(&self, id_or_name: &str) -> Option<String> {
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
            "Created": c.created,
            "Config": {
                "Image": c.image,
                "Env": c.env,
                "Labels": c.labels,
            },
            "HostConfig": c.host_config,
            "Mounts": c.mounts,
            "State": {
                "Status": c.status,
                "Running": c.status == "running",
                "Restarting": c.status == "restarting",
                "ExitCode": c.exit_code,
                "StartedAt": c.started_at,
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
        })
    }
}

type SharedFake = Arc<Mutex<FakeDocker>>;

fn make_tar_bytes(files: &BTreeMap<String, String>) -> Vec<u8> {
    cashpilot_tunnel_spec::tar::secret_tar(files, 0)
}

fn parse_tar_bytes(raw: &[u8]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut off = 0usize;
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
        let content = String::from_utf8_lossy(&raw[data_start..data_end]).into_owned();
        if !fname.is_empty() {
            out.insert(fname, content);
        }
        let blocks = size.div_ceil(512);
        off = data_start + blocks * 512;
    }
    out
}

async fn spawn_fake_docker(fake: SharedFake) -> DockerClient {
    let app = Router::new()
        .route("/images/create", post(|| async { (StatusCode::OK, "") }))
        .route(
            "/images/{*rest}",
            get(|Path(rest): Path<String>| async move {
                let img = rest.trim_end_matches("/json");
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "Id": format!("sha256:{img}"),
                        "Config": {"Entrypoint": ["/bin/earner"]}
                    })),
                )
            }),
        )
        .route(
            "/containers/json",
            get(|State(f): State<SharedFake>| async move {
                let g = f.lock().unwrap();
                if g.fail_list {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Json(json!({"message": "list failed"})),
                    );
                }
                let items: Vec<Value> = g.containers.values().map(FakeDocker::list_item).collect();
                (StatusCode::OK, axum::Json(Value::Array(items)))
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
                            axum::Json(json!({"message": format!("Conflict: name /{name} is already in use")})),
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
                    g.bodies.insert(name.clone(), body.clone());
                    if g.fail_list_after_create.as_deref() == Some(name.as_str()) {
                        g.fail_list = true;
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
                                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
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
                    let host_config = body.get("HostConfig").cloned().unwrap_or_else(|| json!({}));
                    let mut mounts = Vec::new();
                    if let Some(binds) = host_config.get("Binds").and_then(Value::as_array) {
                        for b in binds {
                            if let Some(spec) = b.as_str() {
                                let parts: Vec<&str> = spec.split(':').collect();
                                if parts.len() >= 2 {
                                    let rw = parts.get(2).copied().unwrap_or("rw") != "ro";
                                    if parts[0].starts_with('/') {
                                        mounts.push(json!({
                                            "Type": "bind",
                                            "Source": parts[0],
                                            "Destination": parts[1],
                                            "RW": rw,
                                        }));
                                    } else {
                                        mounts.push(json!({
                                            "Type": "volume",
                                            "Name": parts[0],
                                            "Destination": parts[1],
                                            "RW": rw,
                                        }));
                                    }
                                }
                            }
                        }
                    }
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
                            mounts,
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
            "/containers/{id}/json",
            get(|State(f): State<SharedFake>, Path(id): Path<String>| async move {
                let g = f.lock().unwrap();
                match g.resolve_id(&id).and_then(|cid| g.containers.get(&cid)) {
                    Some(c) => (StatusCode::OK, axum::Json(FakeDocker::inspect_json(c))).into_response(),
                    None => (StatusCode::NOT_FOUND, axum::Json(json!({"message": "No such container"}))).into_response(),
                }
            }),
        )
        .route(
            "/containers/{id}/start",
            post(|State(f): State<SharedFake>, Path(id): Path<String>| async move {
                let mut g = f.lock().unwrap();
                let Some(cid) = g.resolve_id(&id) else {
                    return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "No such container"}))).into_response();
                };
                let cname = g.containers.get(&cid).unwrap().name.clone();
                if g.fail_next_start.remove(&cname) {
                    return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"message": "start failed"}))).into_response();
                }
                g.seq += 1;
                let ts = format!("2026-12-23T19:00:{:02}.{:03}Z", (g.seq / 10) % 60, g.seq % 1000);
                let fail_ready = g.fail_next_ready.remove(&cname);
                if fail_ready {
                    g.ready_failed = true;
                }
                let default_exit = g
                    .default_exit
                    .clone()
                    .unwrap_or_else(|| r#"{"ip":"8.8.4.4","country":"US","ms":21}"#.to_owned());
                let c = g.containers.get_mut(&cid).unwrap();
                c.status = "running".into();
                c.exit_code = 0;
                c.started_at = ts.clone();
                if c.labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL) {
                    c.ready_json = if fail_ready { None } else { Some(default_exit) };
                }
                if let Some((earner_target, tunnel_target)) = g.restart_tunnel_on_earner_start.clone()
                    && cname == earner_target
                    && let Some(tid) = g.resolve_id(&tunnel_target)
                    && let Some(tc) = g.containers.get_mut(&tid)
                {
                    tc.started_at = "2026-12-23T19:59:59.999Z".into();
                }
                StatusCode::NO_CONTENT.into_response()
            }),
        )
        .route(
            "/containers/{id}/stop",
            post(|State(f): State<SharedFake>, Path(id): Path<String>| async move {
                let mut g = f.lock().unwrap();
                let Some(cid) = g.resolve_id(&id) else {
                    return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "No such container"}))).into_response();
                };
                let nm = g.containers[&cid].name.clone();
                if g.fail_stop.contains(&nm) {
                    return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"message": "cannot stop"}))).into_response();
                }
                let c = g.containers.get_mut(&cid).unwrap();
                c.status = "exited".into();
                c.ready_json = None;
                StatusCode::NO_CONTENT.into_response()
            }),
        )
        .route(
            "/containers/{id}/restart",
            post(|State(f): State<SharedFake>, Path(id): Path<String>| async move {
                let mut g = f.lock().unwrap();
                let Some(cid) = g.resolve_id(&id) else {
                    return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "No such container"}))).into_response();
                };
                g.seq += 1;
                let ts = format!("2026-12-23T19:00:{:02}.{:03}Z", (g.seq / 10) % 60, g.seq % 1000);
                let c = g.containers.get_mut(&cid).unwrap();
                c.status = "running".into();
                c.started_at = ts;
                StatusCode::NO_CONTENT.into_response()
            }),
        )
        .route(
            "/containers/{id}/rename",
            post(
                |State(f): State<SharedFake>,
                 Path(id): Path<String>,
                 Query(q): Query<HashMap<String, String>>| async move {
                    let mut g = f.lock().unwrap();
                    let Some(cid) = g.resolve_id(&id) else {
                        return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "No such container"}))).into_response();
                    };
                    let new_name = q.get("name").cloned().unwrap_or_default();
                    if g.fail_rename_to.contains(&new_name) {
                        return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"message": "rename refused"}))).into_response();
                    }
                    if g.by_name.get(&new_name).is_some_and(|other| other != &cid) {
                        return (StatusCode::CONFLICT, axum::Json(json!({"message": "name already in use"}))).into_response();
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
            delete(|State(f): State<SharedFake>, Path(id): Path<String>| async move {
                let mut g = f.lock().unwrap();
                let Some(cid) = g.resolve_id(&id) else {
                    return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "No such container"}))).into_response();
                };
                let nm = g.containers[&cid].name.clone();
                if g.fail_remove.contains(&nm) || g.fail_remove.contains(&cid) {
                    return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"message": "remove refused"}))).into_response();
                }
                if let Some(c) = g.containers.remove(&cid) {
                    g.by_name.remove(&c.name);
                }
                StatusCode::NO_CONTENT.into_response()
            }),
        )
        .route(
            "/containers/{id}/archive",
            put(
                |State(f): State<SharedFake>, Path(id): Path<String>, body: axum::body::Bytes| async move {
                    let mut g = f.lock().unwrap();
                    let Some(cid) = g.resolve_id(&id) else {
                        return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "No such container"}))).into_response();
                    };
                    if g.ready_failed && g.fail_put_after_ready.as_deref() == Some(cid.as_str()) {
                        return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"message": "put refused"}))).into_response();
                    }
                    let files = parse_tar_bytes(&body);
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
                        return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "No such container"}))).into_response();
                    };
                    let path = q.get("path").cloned().unwrap_or_default();
                    let fname = path.rsplit('/').next().unwrap_or(&path);
                    let c = g.containers.get(&cid).unwrap();
                    match c.secret_files.get(fname) {
                        Some(v) => {
                            let mut map = BTreeMap::new();
                            map.insert(fname.to_owned(), v.clone());
                            (StatusCode::OK, make_tar_bytes(&map)).into_response()
                        }
                        None => (StatusCode::NOT_FOUND, axum::Json(json!({"message": "not found"}))).into_response(),
                    }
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
                        return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "No such container"}))).into_response();
                    };
                    let cmd = body
                        .get("Cmd")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                        .unwrap_or_default();
                    let eid = format!("exec-{}", g.seq + 1);
                    g.seq += 1;
                    g.execs.insert(eid.clone(), (cid, cmd));
                    (StatusCode::CREATED, axum::Json(json!({"Id": eid}))).into_response()
                },
            ),
        )
        .route(
            "/exec/{eid}/start",
            post(|State(f): State<SharedFake>, Path(eid): Path<String>| async move {
                let g = f.lock().unwrap();
                let Some((cid, cmd)) = g.execs.get(&eid) else {
                    return (StatusCode::OK, Vec::new());
                };
                let mut text = String::new();
                if cmd == "cat /run/ready"
                    && let Some(c) = g.containers.get(cid)
                    && let Some(ref ready) = c.ready_json
                {
                    text = ready.clone();
                }
                let mut frame = Vec::new();
                if !text.is_empty() {
                    frame.extend_from_slice(&[1, 0, 0, 0]);
                    frame.extend_from_slice(&(text.len() as u32).to_be_bytes());
                    frame.extend_from_slice(text.as_bytes());
                }
                (StatusCode::OK, frame)
            }),
        )
        .route(
            "/exec/{eid}/json",
            get(|State(f): State<SharedFake>, Path(eid): Path<String>| async move {
                let g = f.lock().unwrap();
                let Some((cid, cmd)) = g.execs.get(&eid) else {
                    return axum::Json(json!({"ExitCode": 1}));
                };
                let code = if cmd == "cat /run/ready" {
                    if g.containers.get(cid).and_then(|c| c.ready_json.as_ref()).is_some() {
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
            }),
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
            "/networks",
            get(|State(f): State<SharedFake>| async move {
                let g = f.lock().unwrap();
                axum::Json(Value::Array(g.networks.values().cloned().collect()))
            }),
        )
        .route(
            "/networks/create",
            post(|State(f): State<SharedFake>, axum::Json(body): axum::Json<Value>| async move {
                let mut g = f.lock().unwrap();
                let name = body
                    .get("Name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let mut net = body.clone();
                net["Id"] = json!(format!("net-{name}"));
                g.networks.insert(name.clone(), net);
                (StatusCode::CREATED, axum::Json(json!({"Id": format!("net-{name}")})))
            }),
        )
        .route(
            "/networks/{id}",
            get(|State(f): State<SharedFake>, Path(id): Path<String>| async move {
                let g = f.lock().unwrap();
                match g.networks.get(&id) {
                    Some(n) => (StatusCode::OK, axum::Json(n.clone())).into_response(),
                    None => (StatusCode::NOT_FOUND, axum::Json(json!({"message": "network not found"}))).into_response(),
                }
            })
            .delete(|State(f): State<SharedFake>, Path(id): Path<String>| async move {
                let mut g = f.lock().unwrap();
                g.networks.remove(&id);
                StatusCode::NO_CONTENT
            }),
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

fn test_auth() -> WorkerAuthConfig {
    WorkerAuthConfig {
        worker_key: Some(Secret::new(TOK)),
        fleet_key: None,
        key_pending: false,
        worker_name: "worker-safety".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    }
}

async fn make_harness(fake: FakeDocker) -> Harness {
    let fake = Arc::new(Mutex::new(fake));
    let docker = spawn_fake_docker(fake.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = WorkerState::new(test_auth(), docker);
    state.data_dir = dir.path().to_path_buf();
    state.version = "3.9.0".to_owned();
    state.isolation_env = "off".to_owned();
    state.proxied.ready_timeout = Duration::from_millis(250);
    state.proxied.ready_poll_interval = Duration::from_millis(20);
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
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {TOK}"))
        .header("content-type", "application/json");
    let raw_body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let resp: Response = app
        .clone()
        .oneshot(req.body(raw_body).unwrap())
        .await
        .unwrap();
    let st = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (st, val)
}

const SOCKS5_PROXY: &str = r#"{"kind":"socks5","host":"1.2.3.4","port":1080}"#;

async fn deploy_copy(
    h: &Harness,
    slug: &str,
    pid: i64,
    expected: Option<&str>,
) -> (StatusCode, Value) {
    let img = match slug {
        "honeygain" => "honeygain/honeygain:latest",
        _ => "fazalfarhan01/earnapp:lite",
    };
    let mut body = json!({
        "earner": {"image": img},
        "proxy": serde_json::from_str::<Value>(SOCKS5_PROXY).unwrap(),
        "acknowledged": ["account_risk"],
    });
    if let Some(e) = expected {
        body["expected_container"] = json!(e);
    }
    send(
        &h.app,
        Method::POST,
        &format!("/api/proxied/{slug}/{pid}/deploy"),
        Some(body),
    )
    .await
}

fn cid_of(h: &Harness, name: &str) -> Option<String> {
    h.fake.lock().unwrap().by_name.get(name).cloned()
}

fn read_marker(h: &Harness, name: &str) -> String {
    std::fs::read_to_string(h.state.data_dir.join(name)).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Blocker & Major regression tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn joined_container_omits_hostname_for_real_docker() {
    let h = make_harness(FakeDocker::default()).await;
    let (st, b) = deploy_copy(&h, "honeygain", 7, None).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    let body = h
        .fake
        .lock()
        .unwrap()
        .bodies
        .get("cashpilot-honeygain-p7")
        .cloned()
        .unwrap();
    assert!(
        body.get("Hostname").is_none(),
        "Hostname set on joined container: {body}"
    );
}

#[tokio::test]
async fn redeploy_refuses_when_old_earner_does_not_stop() {
    let h = make_harness(FakeDocker::default()).await;
    let (_, b) = deploy_copy(&h, "honeygain", 7, None).await;
    let e1 = b["container_id"].as_str().unwrap().to_owned();
    {
        let mut g = h.fake.lock().unwrap();
        g.fail_stop.insert("cashpilot-honeygain-p7".into());
        g.fail_remove
            .insert("cashpilot-honeygain-p7-replaced".into());
    }
    let (st, b) = deploy_copy(&h, "honeygain", 7, Some(&e1)).await;
    let g = h.fake.lock().unwrap();
    let up: Vec<_> = g
        .containers
        .values()
        .filter(|c| c.name.contains("honeygain") && c.status == "running")
        .map(|c| c.name.clone())
        .collect();
    assert_eq!(
        (st != StatusCode::OK, up.len()),
        (true, 1),
        "{st} {b} running={up:?}"
    );
}

#[tokio::test]
async fn critical_service_proxied_deploy_requires_step_up_approval() {
    let h = make_harness(FakeDocker::default()).await;
    let img = h.state.catalog.get("mysterium").unwrap().data()["docker"]["image"]
        .as_str()
        .unwrap()
        .to_owned();
    let earner = json!({
        "image": img,
        "command": "service --agreed-terms-and-conditions --evil=1 noop",
        "cap_add": ["NET_ADMIN"],
        "devices": ["/dev/net/tun"],
    });
    let (st, b) = send(
        &h.app,
        Method::POST,
        "/api/proxied/mysterium/7/deploy",
        Some(json!({
            "earner": earner,
            "proxy": {
                "kind": "wireguard",
                "wg_config": "[Interface]\nPrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAddress = 10.64.0.2/32\nDNS = 1.1.1.1\n\n[Peer]\nPublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA=\nEndpoint = 8.8.8.8:51820\nAllowedIPs = 0.0.0.0/0\n"
            },
            "acknowledged": ["account_risk", "net_admin", "tun_device", "no_inbound"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{b}");
    assert_eq!(b["detail"]["error"], "step_up_required", "{st} {b}");
}

#[tokio::test]
async fn original_earner_survives_two_failed_redeploys() {
    let h = make_harness(FakeDocker::default()).await;
    let n = "cashpilot-honeygain-p7";
    let (_, b) = deploy_copy(&h, "honeygain", 7, None).await;
    let e1 = b["container_id"].as_str().unwrap().to_owned();
    {
        let mut g = h.fake.lock().unwrap();
        g.fail_next_start.insert(n.into());
        g.fail_remove.insert(n.into());
    }
    let r2 = deploy_copy(&h, "honeygain", 7, Some(&e1)).await;
    assert!(
        h.fake.lock().unwrap().containers.contains_key(&e1),
        "gone after 2"
    );
    let kept = read_marker(&h, ".proxied_kept");
    let bad = cid_of(&h, n).unwrap();
    assert_ne!(bad, e1);
    {
        let mut g = h.fake.lock().unwrap();
        g.fail_remove.clear();
        g.fail_next_start.insert(n.into());
    }
    let r3 = deploy_copy(&h, "honeygain", 7, Some(&bad)).await;
    assert!(
        h.fake.lock().unwrap().containers.contains_key(&e1),
        "original deleted; kept after r2={kept:?} r2={r2:?} r3={r3:?}"
    );
}

#[tokio::test]
async fn failed_redeploy_keeps_kept_marker_while_original_is_aside() {
    let h = make_harness(FakeDocker::default()).await;
    let n = "cashpilot-honeygain-p7";
    let (_, b) = deploy_copy(&h, "honeygain", 7, None).await;
    let e1 = b["container_id"].as_str().unwrap().to_owned();
    {
        let mut g = h.fake.lock().unwrap();
        g.fail_next_start.insert(n.into());
        g.fail_rename_to.insert(n.into());
    }
    let r2 = deploy_copy(&h, "honeygain", 7, Some(&e1)).await;
    h.fake.lock().unwrap().fail_rename_to.clear();
    assert!(
        read_marker(&h, ".proxied_kept").contains(&e1),
        "KEPT cleared while original is aside {r2:?}"
    );
}

#[tokio::test]
async fn secret_file_mode_keeps_earner_password_out_of_create_body() {
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let docker = spawn_fake_docker(fake.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut st = WorkerState::new(test_auth(), docker);
    st.data_dir = dir.path().to_path_buf();
    st.isolation_env = "off".into();
    st.earner_secrets_mode = "file".into();
    st.shim_binary = dir.path().join("shim");
    std::fs::write(&st.shim_binary, b"x").unwrap();
    st.proxied.ready_timeout = Duration::from_millis(250);
    st.proxied.ready_poll_interval = Duration::from_millis(20);
    st.proxied.tunnel_image_override = Some("ghcr.io/geiserx/cashpilot-tunnel:v1".into());
    *st.proxied.egress_ip_override.lock().unwrap() = Some(Some("1.1.1.1".into()));
    let app = build_worker_router_with_state(Arc::new(st));
    let r = send(
        &app,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        Some(json!({
            "earner": {
                "image": "honeygain/honeygain:latest",
                "env": {"HONEYGAIN_PASSWORD": "hunter2-secret"}
            },
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(r.0, StatusCode::OK, "{r:?}");
    let g = fake.lock().unwrap();
    let body = g
        .bodies
        .get("cashpilot-honeygain-p7")
        .map(Value::to_string)
        .unwrap_or_default();
    assert!(!body.is_empty(), "{r:?}");
    assert!(
        !body.contains("hunter2-secret"),
        "password leaked into create body"
    );
}

#[tokio::test]
async fn container_list_error_never_removes_shared_tunnel() {
    let h = make_harness(FakeDocker::default()).await;
    deploy_copy(&h, "honeygain", 7, None).await;
    {
        let mut g = h.fake.lock().unwrap();
        g.fail_list_after_create = Some("cashpilot-earnapp-p7".into());
        g.fail_next_start.insert("cashpilot-earnapp-p7".into());
    }
    let r = deploy_copy(&h, "earnapp", 7, None).await;
    assert_ne!(r.0, StatusCode::OK);
    assert!(
        cid_of(&h, "cashpilot-tunnel-p7").is_some(),
        "shared tunnel removed under honeygain; {r:?}"
    );
}

#[tokio::test]
async fn remove_all_preserves_hold_when_replaced_half_survives() {
    let h = make_harness(FakeDocker::default()).await;
    deploy_copy(&h, "honeygain", 7, None).await;
    send(&h.app, Method::POST, "/api/proxied/honeygain/7/stop", None).await;
    {
        let mut g = h.fake.lock().unwrap();
        let e = g.by_name["cashpilot-honeygain-p7"].clone();
        let nid = g.next_id();
        let c = &g.containers[&e];
        let n = "cashpilot-honeygain-p7-replaced".to_string();
        let nc = FakeContainer {
            id: nid.clone(),
            name: n.clone(),
            image: c.image.clone(),
            status: "exited".into(),
            labels: c.labels.clone(),
            host_config: c.host_config.clone(),
            ..Default::default()
        };
        g.containers.insert(nid.clone(), nc);
        g.by_name.insert(n.clone(), nid);
        g.fail_remove.insert(n);
    }
    let r = send(&h.app, Method::DELETE, "/api/containers/honeygain", None).await;
    assert!(cid_of(&h, "cashpilot-honeygain-p7-replaced").is_some());
    assert!(
        read_marker(&h, ".proxied_held").contains("cashpilot-honeygain-p7"),
        "hold cleared; {r:?}"
    );
}

#[tokio::test]
async fn start_without_settings_holds_other_copies_after_watchdog_trip() {
    let h = make_harness(FakeDocker::default()).await;
    deploy_copy(&h, "honeygain", 7, None).await;
    deploy_copy(&h, "earnapp", 7, None).await;
    {
        let mut g = h.fake.lock().unwrap();
        for n in [
            "cashpilot-tunnel-p7",
            "cashpilot-honeygain-p7",
            "cashpilot-earnapp-p7",
        ] {
            let i = g.by_name[n].clone();
            let c = g.containers.get_mut(&i).unwrap();
            c.status = "exited".into();
            if n.contains("tunnel") {
                c.exit_code = 86;
            }
        }
    }
    let r = send(&h.app, Method::POST, "/api/proxied/honeygain/7/start", None).await;
    assert_eq!(r.0, StatusCode::OK, "{r:?}");
    assert!(
        read_marker(&h, ".proxied_held").contains("cashpilot-earnapp-p7"),
        "earnapp not held: {r:?}"
    );
}

#[tokio::test]
async fn redeploy_over_unfinished_first_deploy_clears_stale_new_marker() {
    let h = make_harness(FakeDocker::default()).await;
    let (_, b) = deploy_copy(&h, "honeygain", 7, None).await;
    let e1 = b["container_id"].as_str().unwrap().to_owned();
    std::fs::write(
        h.state.data_dir.join(".proxied_new"),
        "cashpilot-honeygain-p7\n",
    )
    .unwrap();
    let r2 = deploy_copy(&h, "honeygain", 7, Some(&e1)).await;
    assert_eq!(r2.0, StatusCode::OK, "{r2:?}");
    let r = send(&h.app, Method::POST, "/api/proxied/honeygain/7/start", None).await;
    assert_eq!(
        r.0,
        StatusCode::OK,
        "new={:?} {r:?}",
        read_marker(&h, ".proxied_new")
    );
}

#[tokio::test]
async fn running_downgrade_updater_blocks_tunnel_changes() {
    let h = make_harness(FakeDocker::default()).await;
    {
        let mut g = h.fake.lock().unwrap();
        let i = g.next_id();
        let mut l = BTreeMap::new();
        l.insert(
            "cashpilot.updater.downgrade".to_string(),
            "true".to_string(),
        );
        g.by_name.insert("cashpilot-updater".into(), i.clone());
        g.containers.insert(
            i.clone(),
            FakeContainer {
                id: i,
                name: "cashpilot-updater".into(),
                status: "running".into(),
                labels: l,
                host_config: json!({}),
                ..Default::default()
            },
        );
    }
    assert!(
        tunnel_mgr::refuse_during_downgrade(&h.state, "cashpilot-tunnel-p7")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn in_place_rollback_refuses_to_restart_when_old_settings_not_restored() {
    let h = make_harness(FakeDocker::default()).await;
    deploy_copy(&h, "honeygain", 7, None).await;
    let t = cid_of(&h, "cashpilot-tunnel-p7").unwrap();
    {
        let mut g = h.fake.lock().unwrap();
        g.fail_next_ready.insert("cashpilot-tunnel-p7".into());
        g.fail_put_after_ready = Some(t.clone());
    }
    let r = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/7/start",
        Some(json!({"proxy": {"kind": "socks5", "host": "5.6.7.8", "port": 1080}})),
    )
    .await;
    assert_ne!(r.0, StatusCode::OK);
    let g = h.fake.lock().unwrap();
    let c = &g.containers[&t];
    assert_ne!(
        c.status, "running",
        "tunnel restarted with refused settings after {r:?}"
    );
}

#[tokio::test]
async fn redeploy_removes_old_legacy_tunnel_after_commit() {
    let h = make_harness(FakeDocker::default()).await;
    let legacy = cashpilot_tunnel_spec::tunnel_name("honeygain", 7);
    let e1 = {
        let mut g = h.fake.lock().unwrap();
        let t = g.next_id();
        let e = g.next_id();
        let mut l = BTreeMap::new();
        l.insert(LABEL_MANAGED.into(), "true".into());
        l.insert(LABEL_PROXY.into(), "7".into());
        l.insert(LABEL_SERVICE.into(), "honeygain".into());
        let mut tl = l.clone();
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        g.by_name.insert(legacy.clone(), t.clone());
        g.containers.insert(
            t.clone(),
            FakeContainer {
                id: t.clone(),
                name: legacy.clone(),
                status: "running".into(),
                started_at: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "unless-stopped"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        g.by_name.insert("cashpilot-honeygain-p7".into(), e.clone());
        g.containers.insert(
            e.clone(),
            FakeContainer {
                id: e.clone(),
                name: "cashpilot-honeygain-p7".into(),
                status: "running".into(),
                labels: l,
                host_config: json!({"NetworkMode": format!("container:{t}")}),
                ..Default::default()
            },
        );
        e
    };
    let r = deploy_copy(&h, "honeygain", 7, Some(&e1)).await;
    assert_eq!(r.0, StatusCode::OK, "{r:?}");
    assert!(cid_of(&h, &legacy).is_none(), "legacy tunnel still exists");
}

#[tokio::test]
async fn failed_first_deploy_keeps_created_record_when_container_remains() {
    let h = make_harness(FakeDocker::default()).await;
    let n = "cashpilot-honeygain-p7";
    {
        let mut g = h.fake.lock().unwrap();
        g.fail_next_start.insert(n.into());
        g.fail_remove.insert(n.into());
    }
    let r = deploy_copy(&h, "honeygain", 7, None).await;
    assert_ne!(r.0, StatusCode::OK);
    assert!(cid_of(&h, n).is_some());
    assert!(
        !read_marker(&h, ".proxied_created").trim().is_empty(),
        "CREATED cleared though failed container remains"
    );
}

// ---------------------------------------------------------------------------
// Core tunnel-proof & isolation invariant tests (all 14 uncovered breaks)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn earner_never_starts_in_unready_tunnel() {
    let h = make_harness(FakeDocker::default()).await;
    let (_, b) = deploy_copy(&h, "honeygain", 7, None).await;
    let eid = b["container_id"].as_str().unwrap().to_owned();
    let tid = b["tunnel_id"].as_str().unwrap().to_owned();
    {
        let mut g = h.fake.lock().unwrap();
        g.containers.get_mut(&eid).unwrap().status = "exited".into();
        g.containers.get_mut(&tid).unwrap().ready_json = None;
    }
    let earner = sidecar::get_container(&h.state, &eid)
        .await
        .unwrap()
        .unwrap();
    let tunnel = sidecar::get_container(&h.state, &tid)
        .await
        .unwrap()
        .unwrap();
    let started = sidecar::start_in_ready_run(&h.state, &earner, &tunnel, "honeygain", false)
        .await
        .unwrap();
    assert!(!started, "earner must not start when tunnel is not ready");
    assert_eq!(h.fake.lock().unwrap().containers[&eid].status, "exited");
}

#[tokio::test]
async fn earner_stopped_when_tunnel_restarts_during_start() {
    let h = make_harness(FakeDocker::default()).await;
    let (_, b) = deploy_copy(&h, "honeygain", 7, None).await;
    let eid = b["container_id"].as_str().unwrap().to_owned();
    let tid = b["tunnel_id"].as_str().unwrap().to_owned();
    {
        let mut g = h.fake.lock().unwrap();
        g.containers.get_mut(&eid).unwrap().status = "exited".into();
        g.restart_tunnel_on_earner_start = Some(("cashpilot-honeygain-p7".into(), tid.clone()));
    }
    let earner = sidecar::get_container(&h.state, &eid)
        .await
        .unwrap()
        .unwrap();
    let tunnel = sidecar::get_container(&h.state, &tid)
        .await
        .unwrap()
        .unwrap();
    let ok = sidecar::start_in_ready_run(&h.state, &earner, &tunnel, "honeygain", false)
        .await
        .unwrap();
    assert!(!ok, "start must fail when tunnel restarted mid-start");
    assert_eq!(
        h.fake.lock().unwrap().containers[&eid].status,
        "exited",
        "earner must be stopped after tunnel restart"
    );
}

#[tokio::test]
async fn isolated_earner_refuses_start_when_gate_is_down() {
    let h = make_harness(FakeDocker::default()).await;
    let (tid, eid) = {
        let mut g = h.fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();
        let gid = g.next_id();
        let tag = "p9-mysterium";
        let gname = gate_name(tag);
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_PROXY.into(), "9".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_GATE.into(), tag.into());
        g.by_name
            .insert("cashpilot-tunnel-p9-mysterium.own".into(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: "cashpilot-tunnel-p9-mysterium.own".into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:01Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}, "Dns": ["1.1.1.1"]}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut gl = BTreeMap::new();
        gl.insert(LABEL_MANAGED.into(), "true".into());
        gl.insert(LABEL_GATE_OF.into(), tag.into());
        g.by_name.insert(gname.clone(), gid.clone());
        g.containers.insert(
            gid.clone(),
            FakeContainer {
                id: gid,
                name: gname,
                status: "exited".into(),
                labels: gl,
                host_config: json!({}),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_PROXY.into(), "9".into());
        el.insert(LABEL_SERVICE.into(), "mysterium".into());
        g.by_name
            .insert("cashpilot-mysterium-p9".into(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: "cashpilot-mysterium-p9".into(),
                status: "exited".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        (tid, eid)
    };
    let earner = sidecar::get_container(&h.state, &eid)
        .await
        .unwrap()
        .unwrap();
    let tunnel = sidecar::get_container(&h.state, &tid)
        .await
        .unwrap()
        .unwrap();
    assert!(
        sidecar::read_exit(&h.state, &tunnel, true).await.is_none(),
        "isolated tunnel must not read ready when gate is stopped"
    );
    let ok = sidecar::start_in_ready_run(&h.state, &earner, &tunnel, "mysterium", false)
        .await
        .unwrap();
    assert!(!ok, "isolated earner must not start while gate is down");
    assert_eq!(h.fake.lock().unwrap().containers[&eid].status, "exited");
}

#[tokio::test]
async fn earner_refuses_start_in_self_restarting_tunnel() {
    let h = make_harness(FakeDocker::default()).await;
    let (_, b) = deploy_copy(&h, "honeygain", 7, None).await;
    let eid = b["container_id"].as_str().unwrap().to_owned();
    let tid = b["tunnel_id"].as_str().unwrap().to_owned();
    {
        let mut g = h.fake.lock().unwrap();
        g.containers.get_mut(&eid).unwrap().status = "exited".into();
        g.containers.get_mut(&tid).unwrap().host_config =
            json!({"RestartPolicy": {"Name": "unless-stopped"}});
    }
    let earner = sidecar::get_container(&h.state, &eid)
        .await
        .unwrap()
        .unwrap();
    let tunnel = sidecar::get_container(&h.state, &tid)
        .await
        .unwrap()
        .unwrap();
    let ok = sidecar::start_in_ready_run(&h.state, &earner, &tunnel, "honeygain", false)
        .await
        .unwrap();
    assert!(
        !ok,
        "earner must not start in a tunnel that Docker restarts by itself"
    );
    assert_eq!(h.fake.lock().unwrap().containers[&eid].status, "exited");
}

#[tokio::test]
async fn stopping_one_copy_keeps_shared_tunnel_running_for_other_copies() {
    let h = make_harness(FakeDocker::default()).await;
    deploy_copy(&h, "honeygain", 7, None).await;
    deploy_copy(&h, "earnapp", 7, None).await;
    let (st, b) = send(&h.app, Method::POST, "/api/proxied/honeygain/7/stop", None).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    let g = h.fake.lock().unwrap();
    let tid = &g.by_name["cashpilot-tunnel-p7"];
    let eid_hg = &g.by_name["cashpilot-honeygain-p7"];
    let eid_ea = &g.by_name["cashpilot-earnapp-p7"];
    assert_eq!(g.containers[eid_hg].status, "exited");
    assert_eq!(
        g.containers[tid].status, "running",
        "shared tunnel stopped while earnapp still runs"
    );
    assert_eq!(g.containers[eid_ea].status, "running");
}

#[tokio::test]
async fn in_place_settings_change_preserves_recorded_own_ip() {
    let h = make_harness(FakeDocker::default()).await;
    deploy_copy(&h, "honeygain", 7, None).await;
    let tid = cid_of(&h, "cashpilot-tunnel-p7").unwrap();
    assert_eq!(
        h.fake.lock().unwrap().containers[&tid]
            .secret_files
            .get("own_ip")
            .map(String::as_str),
        Some("1.1.1.1")
    );
    // Clear live egress override so second deploy has own_ip=None and must carry recorded own_ip.
    *h.state.proxied.egress_ip_override.lock().unwrap() = Some(None);
    let (st, b) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/7/start",
        Some(json!({"proxy": {"kind": "socks5", "host": "9.9.9.9", "port": 1080}})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(
        h.fake.lock().unwrap().containers[&tid]
            .secret_files
            .get("own_ip")
            .map(String::as_str),
        Some("1.1.1.1"),
        "recorded own_ip was lost on settings change"
    );
}

#[tokio::test]
async fn deploy_refuses_when_expected_container_does_not_match() {
    let h = make_harness(FakeDocker::default()).await;
    let (_, b) = deploy_copy(&h, "honeygain", 7, None).await;
    let e1 = b["container_id"].as_str().unwrap().to_owned();
    let (st, body) = deploy_copy(&h, "honeygain", 7, Some("0000000000000000")).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"]["error"], "deploy_target_changed", "{body}");
    assert_eq!(body["detail"]["current_container"], e1);
}

#[tokio::test]
async fn deploy_refuses_when_deadline_already_expired() {
    let h = make_harness(FakeDocker::default()).await;
    let earner = json!({"image": "honeygain/honeygain:latest"})
        .as_object()
        .unwrap()
        .clone();
    let proxy = serde_json::from_str::<Value>(SOCKS5_PROXY)
        .unwrap()
        .as_object()
        .unwrap()
        .clone();
    let expired = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let res = ops::deploy(
        &h.state,
        "honeygain",
        7,
        &earner,
        &proxy,
        Some("1.1.1.1"),
        false,
        Some("none"),
        expired,
    )
    .await;
    assert!(res.is_err(), "expired deadline must refuse deploy");
    assert!(cid_of(&h, "cashpilot-honeygain-p7").is_none());

    // Routed deploy must also release the route mark when deadline is already expired.
    let routed_res = ops::deploy_routed(
        &h.state,
        "honeygain",
        7,
        &earner,
        &proxy,
        Some("1.1.1.1"),
        false,
        expired,
        Some("none"),
    )
    .await;
    assert!(
        routed_res.is_err(),
        "expired deadline must refuse routed deploy"
    );
    let routes = cashpilot_worker::guards::routed(&h.state.data_dir).unwrap();
    assert!(
        !routes.contains_key("honeygain"),
        "route mark leaked after deadline expiry"
    );
}

#[tokio::test]
async fn isolated_gate_refuses_foreign_network_with_gate_name() {
    let h = make_harness(FakeDocker::default()).await;
    let net_name = gate_name("p9-mysterium");
    h.fake.lock().unwrap().networks.insert(
        net_name.clone(),
        json!({
            "Id": "net-foreign",
            "Name": net_name,
            "Internal": true,
            "Labels": {}
        }),
    );
    let res = gate::gate_network(&h.state, "p9-mysterium").await;
    assert!(
        res.is_err(),
        "foreign network with gate name must be refused"
    );
}

#[tokio::test]
async fn proxied_deploy_refuses_volume_owned_by_another_proxy() {
    let h = make_harness(FakeDocker::default()).await;
    let (st, b) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        Some(json!({
            "earner": {
                "image": "honeygain/honeygain:latest",
                "volumes": {"hg_data-p8": {"bind": "/data", "mode": "rw"}}
            },
            "proxy": serde_json::from_str::<Value>(SOCKS5_PROXY).unwrap(),
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{b}");
}

#[tokio::test]
async fn routed_deploy_refuses_same_service_through_second_proxy() {
    let h = make_harness(FakeDocker::default()).await;
    let body = json!({
        "earner": {"image": "honeygain/honeygain:latest"},
        "proxy": serde_json::from_str::<Value>(SOCKS5_PROXY).unwrap(),
        "acknowledged": ["account_risk"],
        "routed": true
    });
    let (st1, b1) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        Some(body.clone()),
    )
    .await;
    assert_eq!(st1, StatusCode::OK, "{b1}");
    let (st2, b2) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/8/deploy",
        Some(body),
    )
    .await;
    assert_eq!(st2, StatusCode::CONFLICT, "{b2}");
    let detail2 = b2.get("detail").and_then(Value::as_str).unwrap_or("");
    assert!(
        detail2.contains("another proxy") || detail2.contains("cashpilot-honeygain-p7"),
        "expected second-proxy refusal (not direct-copy refusal), got: {b2}"
    );
}

#[tokio::test]
async fn routed_deploy_refuses_when_direct_copy_already_runs() {
    let h = make_harness(FakeDocker::default()).await;
    {
        let mut g = h.fake.lock().unwrap();
        let id = g.next_id();
        let mut labels = BTreeMap::new();
        labels.insert(LABEL_MANAGED.into(), "true".into());
        labels.insert(LABEL_SERVICE.into(), "honeygain".into());
        g.by_name.insert("cashpilot-honeygain".into(), id.clone());
        g.containers.insert(
            id.clone(),
            FakeContainer {
                id,
                name: "cashpilot-honeygain".into(),
                image: "honeygain/honeygain:latest".into(),
                status: "running".into(),
                labels,
                host_config: json!({}),
                ..Default::default()
            },
        );
    }
    let (st, b) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": serde_json::from_str::<Value>(SOCKS5_PROXY).unwrap(),
            "acknowledged": ["account_risk"],
            "routed": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{b}");
}

#[tokio::test]
async fn wireguard_config_without_full_tunnel_allowed_ips_is_refused() {
    let h = make_harness(FakeDocker::default()).await;
    let pub_key = format!("{}A=", "B".repeat(42));
    let partial_wg = format!(
        "[Interface]\nPrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAddress = 10.64.0.2/32\nDNS = 1.1.1.1\n\n[Peer]\nPublicKey = {pub_key}\nEndpoint = 8.8.8.8:51820\nAllowedIPs = 10.0.0.0/8\n"
    );
    let (st, b) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "wireguard", "wg_config": partial_wg},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{b}");
    let detail = b.get("detail").and_then(Value::as_str).unwrap_or("");
    assert!(
        detail.contains("AllowedIPs") || detail.contains("0.0.0.0/0"),
        "expected AllowedIPs full-tunnel refusal, got: {b}"
    );
}

#[tokio::test]
async fn routed_wallet_service_accepts_catalog_image_and_signed_custom_image() {
    use cashpilot_worker::step_up;

    let h = make_harness(FakeDocker::default()).await;
    let docker_conf = h.state.catalog.get("proxybase-xyz").unwrap().data()["docker"].clone();
    let catalog_image = docker_conf["image"].as_str().unwrap().to_owned();
    let cmd = docker_conf.get("command").and_then(Value::as_str);

    // 1. Custom image without approval is refused (403 step_up_required) for both routed and copy.
    for routed in [true, false] {
        let (st, b) = send(
            &h.app,
            Method::POST,
            "/api/proxied/proxybase-xyz/7/deploy",
            Some(json!({
                "earner": {"image": "attacker/proxybase:1", "command": cmd, "env": {}},
                "proxy": serde_json::from_str::<Value>(SOCKS5_PROXY).unwrap(),
                "routed": routed
            })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "routed={routed}: {b}");
        assert_eq!(
            b["detail"]["error"], "step_up_required",
            "routed={routed}: {b}"
        );
    }

    // 2. Catalog image needs no approval for both routed=true and routed=false.
    for (pid, routed) in [(7, false), (8, true)] {
        let h2 = make_harness(FakeDocker::default()).await;
        let (st, b) = send(
            &h2.app,
            Method::POST,
            &format!("/api/proxied/proxybase-xyz/{pid}/deploy"),
            Some(json!({
                "earner": {"image": catalog_image, "command": cmd, "env": {}},
                "proxy": serde_json::from_str::<Value>(SOCKS5_PROXY).unwrap(),
                "routed": routed
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "catalog image routed={routed}: {b}");
    }

    // 3. Custom image succeeds when carrying a valid owner-signed ACTION_CUSTOM_IMAGE approval.
    let h3 = make_harness(FakeDocker::default()).await;
    let target = step_up::deploy_target(
        "proxybase-xyz",
        "custom/proxybase:1",
        cmd,
        &BTreeMap::new(),
        &BTreeMap::new(),
    );
    let approval = step_up::sign(
        TOK,
        step_up::ACTION_CUSTOM_IMAGE,
        &target,
        300,
        None,
        "nonce-routed-wallet-ok",
    )
    .unwrap();
    let (st, b) = send(
        &h3.app,
        Method::POST,
        "/api/proxied/proxybase-xyz/9/deploy",
        Some(json!({
            "earner": {"image": "custom/proxybase:1", "command": cmd, "env": {}, "approval": approval},
            "proxy": serde_json::from_str::<Value>(SOCKS5_PROXY).unwrap(),
            "routed": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "approved custom wallet image: {b}");
}
