//! Integration tests for tunnel replacement, settings updates, and copy moves:
//! - in-place settings change (`_prove`, `_in_place`, secret redaction of old+new, earner preservation)
//! - WireGuard same-key proof skip and rollback on failed start
//! - `_carry_own_ip`
//! - single-copy upgrade with `_keep_aside` and `_restore_retired` on deploy failure
//! - multi-copy tunnel replacement with `StartTargetsChanged` (`confirm_proxy_start_targets` + HMAC)
//! - `_refuse_unmovable` before creating a replacement tunnel
//! - `_recover_tunnel_promotion` and downgrade holds (`hold_changes_for_downgrade` / `downgrade_started`)

use std::collections::{BTreeMap, HashMap, HashSet};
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
    LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE, ROLE_TUNNEL, SHARED_SLUG, earner_name,
    shared_tunnel_name,
};
use cashpilot_worker::proxy_tunnel::{
    RETIRED_SUFFIX, STAGED_SUFFIX, markers, move_engine, tunnel_mgr,
};
use cashpilot_worker::state::WorkerState;
use cashpilot_worker::step_up;
use cashpilot_worker::{WorkerAuthConfig, build_worker_router_with_state};
use cashpilot_worker_runtime::DockerClient;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

const TOK: &str = "moves-test-token";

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
    mounts: Vec<Value>,
    secret_files: BTreeMap<String, String>,
    ready_json: Option<String>,
    tripped: bool,
}

#[derive(Default)]
struct FakeDockerB {
    seq: u64,
    containers: HashMap<String, FakeContainer>,
    by_name: HashMap<String, String>,
    created_names: Vec<String>,
    started_ids: Vec<String>,
    removed_names: Vec<String>,
    /// If true, any `cashpilot-tunnel-test-*` container fails readiness.
    fail_test_tunnel: bool,
    /// Container names whose next `start` fails with 500.
    fail_next_start: HashSet<String>,
    /// Container names whose `ready_json` should be withheld on next start (then restored).
    fail_next_ready: HashSet<String>,
    /// Default exit JSON returned by `/run/ready`.
    default_exit: Option<String>,
    /// Exec ID -> (container_id, cmd).
    execs: HashMap<String, (String, String)>,
    /// Container ID whose GET /archive returns 500 (unreadable).
    fail_archive_id: Option<String>,
}

impl FakeDockerB {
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
            "Mounts": c.mounts,
            "NetworkSettings": {
                "Networks": {},
            }
        })
    }

    fn list_item(c: &FakeContainer) -> Value {
        // Strictly list fields only (no HostConfig, Mounts, Config, StartedAt).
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

type SharedFake = Arc<Mutex<FakeDockerB>>;

async fn spawn_fake_docker_b(fake: SharedFake) -> DockerClient {
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route("/images/create", post(|| async { (StatusCode::OK, "") }))
        .route(
            "/images/{*rest}",
            get(|Path(rest): Path<String>| async move {
                let img = rest.strip_suffix("/json").unwrap_or(&rest);
                (StatusCode::OK, axum::Json(json!({"Id": format!("sha256:{img}")})))
            }),
        )
        .route(
            "/containers/json",
            get(|State(f): State<SharedFake>| async move {
                let g = f.lock().unwrap();
                let items: Vec<Value> = g.containers.values().map(FakeDockerB::list_item).collect();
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
                    g.created_names.push(name.clone());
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
                    Some(c) => (StatusCode::OK, axum::Json(FakeDockerB::inspect_json(c))).into_response(),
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
                let is_test = cname.starts_with("cashpilot-tunnel-test-");
                let fail_test = g.fail_test_tunnel && is_test;
                let fail_ready = g.fail_next_ready.remove(&cname);
                let default_exit = g.default_exit.clone().unwrap_or_else(|| {
                    r#"{"ip":"8.8.4.4","country":"US","ms":21}"#.to_owned()
                });
                let c = g.containers.get_mut(&cid).unwrap();
                c.status = "running".into();
                c.exit_code = 0;
                c.started_at = ts;
                if c.labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL) {
                    c.ready_json = if fail_test || fail_ready {
                        None
                    } else {
                        Some(default_exit)
                    };
                }
                g.started_ids.push(cid);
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
                g.started_ids.push(cid);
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
                    if g.by_name.get(&new_name).is_some_and(|existing| existing != &cid) {
                        return (StatusCode::CONFLICT, axum::Json(json!({"message": "name in use"}))).into_response();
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
                if let Some(c) = g.containers.remove(&cid) {
                    g.by_name.remove(&c.name);
                    g.removed_names.push(c.name);
                }
                StatusCode::NO_CONTENT.into_response()
            }),
        )
        .route(
            "/containers/{id}/archive",
            put(
                |State(f): State<SharedFake>,
                 Path(id): Path<String>,
                 body: axum::body::Bytes| async move {
                    let mut g = f.lock().unwrap();
                    let Some(cid) = g.resolve_id(&id) else {
                        return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "No such container"}))).into_response();
                    };
                    let mut files = BTreeMap::new();
                    let raw = body.as_ref();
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
                            files.insert(fname, content);
                        }
                        let blocks = size.div_ceil(512);
                        off = data_start + blocks * 512;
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
                    if g.fail_archive_id.as_deref() == Some(id.as_str()) {
                        return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"message": "archive read failed"}))).into_response();
                    }
                    let Some(cid) = g.resolve_id(&id) else {
                        return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "No such container"}))).into_response();
                    };
                    let path = q.get("path").cloned().unwrap_or_default();
                    let fname = path.rsplit('/').next().unwrap_or("");
                    let c = g.containers.get(&cid).unwrap();
                    let Some(content) = c.secret_files.get(fname) else {
                        return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "no such file"}))).into_response();
                    };
                    let mut single = BTreeMap::new();
                    single.insert(fname.to_owned(), content.clone());
                    let tar_bytes = cashpilot_tunnel_spec::tar::secret_tar(&single, 0);
                    (StatusCode::OK, tar_bytes).into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/logs",
            get(|State(f): State<SharedFake>, Path(id): Path<String>| async move {
                let g = f.lock().unwrap();
                let Some(cid) = g.resolve_id(&id) else {
                    return (StatusCode::NOT_FOUND, "").into_response();
                };
                let c = g.containers.get(&cid).unwrap();
                // Echo proxy_auth in tunnel logs so tests can verify redaction of old & new secrets!
                let auth = c.secret_files.get("proxy_auth").cloned().unwrap_or_default();
                let line = format!("tunnel failed auth={auth}\n");
                let mut frame = Vec::new();
                frame.extend_from_slice(&[1, 0, 0, 0]);
                frame.extend_from_slice(&(line.len() as u32).to_be_bytes());
                frame.extend_from_slice(line.as_bytes());
                (StatusCode::OK, frame).into_response()
            }),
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
            post(|State(f): State<SharedFake>, Path(eid): Path<String>| async move {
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
            }),
        )
        .route(
            "/exec/{eid}/json",
            get(|State(f): State<SharedFake>, Path(eid): Path<String>| async move {
                let g = f.lock().unwrap();
                let (cid, cmd) = g
                    .execs
                    .get(&eid)
                    .map(|(c, m)| (c.as_str(), m.as_str()))
                    .unwrap_or(("", ""));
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
        .route("/networks/{id}", delete(|| async { StatusCode::NO_CONTENT }))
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
        worker_name: "worker-b".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    }
}

async fn make_harness(fake: FakeDockerB) -> Harness {
    let fake = Arc::new(Mutex::new(fake));
    let docker = spawn_fake_docker_b(fake.clone()).await;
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
    if let Some(b) = body {
        req = req.header("content-type", "application/json");
        let resp: Response = app
            .clone()
            .oneshot(req.body(Body::from(b.to_string())).unwrap())
            .await
            .unwrap();
        let st = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (st, val)
    } else {
        let resp: Response = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let st = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (st, val)
    }
}

#[tokio::test]
async fn in_place_settings_change_proves_first_and_preserves_earner_container_id() {
    let h = make_harness(FakeDockerB::default()).await;
    // 1. Deploy honeygain on proxy 10 with old-secret-pw.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/10/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080, "username": "u1", "password": "old-secret-pw"},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let earner_id = body["container_id"].as_str().unwrap().to_owned();
    let tunnel_id = body["tunnel_id"].as_str().unwrap().to_owned();

    // 2. Try changing settings while throwaway proof fails -> running tunnel & earner untouched, secrets redacted.
    h.fake.lock().unwrap().fail_test_tunnel = true;
    let (st, err_body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/10/start",
        Some(json!({
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080, "username": "u2", "password": "new-secret-pw"}
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{err_body}");
    let err_txt = err_body.to_string();
    assert!(
        !err_txt.contains("old-secret-pw"),
        "old secret leaked: {err_txt}"
    );
    assert!(
        !err_txt.contains("new-secret-pw"),
        "new secret leaked: {err_txt}"
    );
    {
        let g = h.fake.lock().unwrap();
        // Original tunnel & earner still running with original IDs and old settings.
        assert_eq!(g.containers[&tunnel_id].status, "running");
        assert_eq!(g.containers[&earner_id].status, "running");
        assert!(g.containers[&tunnel_id].secret_files["proxy_auth"].contains("old-secret-pw"));
        // Throwaway test tunnel was cleaned up.
        assert!(
            !g.by_name
                .keys()
                .any(|n| n.starts_with("cashpilot-tunnel-test-"))
        );
    }

    // 3. Now let proof succeed -> in-place rewrite keeps BOTH tunnel_id and earner_id!
    h.fake.lock().unwrap().fail_test_tunnel = false;
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/10/start",
        Some(json!({
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080, "username": "u2", "password": "new-secret-pw"}
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let g = h.fake.lock().unwrap();
    assert_eq!(
        g.by_name.get("cashpilot-tunnel-p10").map(String::as_str),
        Some(tunnel_id.as_str())
    );
    assert_eq!(
        g.by_name.get("cashpilot-honeygain-p10").map(String::as_str),
        Some(earner_id.as_str())
    );
    assert!(g.containers[&tunnel_id].secret_files["proxy_auth"].contains("new-secret-pw"));
    assert!(
        g.created_names
            .iter()
            .any(|n| n.starts_with("cashpilot-tunnel-test-"))
    );
    assert!(
        !g.by_name
            .keys()
            .any(|n| n.starts_with("cashpilot-tunnel-test-"))
    );
}

#[tokio::test]
async fn in_place_same_wireguard_key_skips_proof_and_restores_previous_on_failure() {
    let h = make_harness(FakeDockerB::default()).await;
    let wg1 = "[Interface]\nPrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAddress = 10.64.0.2/32\nDNS = 1.1.1.1\n\n[Peer]\nPublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA=\nEndpoint = 8.8.8.8:51820\nAllowedIPs = 0.0.0.0/0\n";
    let wg2 = "[Interface]\nPrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAddress = 10.64.0.2/32\nDNS = 9.9.9.9\n\n[Peer]\nPublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA=\nEndpoint = 8.8.4.4:51820\nAllowedIPs = 0.0.0.0/0\n";

    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/12/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "wireguard", "wg_config": wg1},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let tunnel_id = body["tunnel_id"].as_str().unwrap().to_owned();

    // Force the in-place restart with wg2 to fail readiness once, then succeed on rollback!
    h.fake
        .lock()
        .unwrap()
        .fail_next_ready
        .insert("cashpilot-tunnel-p12".into());
    let (st, err_body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/12/start",
        Some(json!({"proxy": {"kind": "wireguard", "wg_config": wg2}})),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{err_body}");
    let g = h.fake.lock().unwrap();
    // Same WG key skipped the throwaway test tunnel completely!
    assert!(
        !g.created_names
            .iter()
            .any(|n| n.starts_with("cashpilot-tunnel-test-"))
    );
    // Previous wg1 endpoint (8.8.8.8) was restored and tunnel is running again.
    assert_eq!(g.containers[&tunnel_id].status, "running");
    assert_eq!(g.containers[&tunnel_id].secret_files["proxy_ip"], "8.8.8.8");
}

#[tokio::test]
async fn carry_own_ip_preserves_recorded_address_and_refuses_unreadable_on_replace() {
    let h = make_harness(FakeDockerB::default()).await;
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/15/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let tid = body["tunnel_id"].as_str().unwrap().to_owned();
    let cur = h.state.docker.inspect_container(&tid).await.unwrap();

    // Empty own_ip in new files carries recorded 1.1.1.1.
    let mut files = BTreeMap::new();
    files.insert("own_ip".into(), String::new());
    let carried = tunnel_mgr::carry_own_ip(&h.state, &cur, files, true, false)
        .await
        .unwrap();
    assert_eq!(carried.get("own_ip").map(String::as_str), Some("1.1.1.1"));

    // Unreadable own_ip on replace refuses instead of dropping leak guard.
    h.fake.lock().unwrap().fail_archive_id = Some(tid.clone());
    let mut files2 = BTreeMap::new();
    files2.insert("own_ip".into(), String::new());
    let err = tunnel_mgr::carry_own_ip(&h.state, &cur, files2, true, false)
        .await
        .unwrap_err();
    assert!(
        err.message().contains("cashpilot-tunnel-p15"),
        "{}",
        err.message()
    );
}

#[tokio::test]
async fn single_copy_upgrade_keeps_aside_and_restores_retired_on_failed_deploy() {
    let fake = Arc::new(Mutex::new(FakeDockerB::default()));
    let docker = spawn_fake_docker_b(fake.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let make_app = |img: &str| {
        let mut st = WorkerState::new(test_auth(), docker.clone());
        st.data_dir = dir.path().to_path_buf();
        st.version = "3.9.0".to_owned();
        st.isolation_env = "off".to_owned();
        st.proxied.ready_timeout = Duration::from_millis(250);
        st.proxied.ready_poll_interval = Duration::from_millis(20);
        st.proxied.tunnel_image_override = Some(img.to_owned());
        *st.proxied.egress_ip_override.lock().unwrap() = Some(Some("1.1.1.1".into()));
        build_worker_router_with_state(Arc::new(st))
    };

    let app_v1 = make_app("ghcr.io/geiserx/cashpilot-tunnel:v1");
    let (st, body) = send(
        &app_v1,
        Method::POST,
        "/api/proxied/honeygain/20/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let t1_id = body["tunnel_id"].as_str().unwrap().to_owned();
    let e1_id = body["container_id"].as_str().unwrap().to_owned();

    // Upgrade to v2, but fail the new earner's start -> old tunnel must be restored to final name!
    fake.lock()
        .unwrap()
        .fail_next_start
        .insert("cashpilot-honeygain-p20".into());
    let app_v2 = make_app("ghcr.io/geiserx/cashpilot-tunnel:v2");
    let (st, err_body) = send(
        &app_v2,
        Method::POST,
        "/api/proxied/honeygain/20/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "expected_container": e1_id,
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_ne!(st, StatusCode::OK, "{err_body}");
    {
        let g = fake.lock().unwrap();
        assert_eq!(
            g.by_name.get("cashpilot-tunnel-p20").map(String::as_str),
            Some(t1_id.as_str())
        );
        assert!(
            !g.by_name
                .contains_key(&format!("cashpilot-tunnel-p20{RETIRED_SUFFIX}"))
        );
        assert_eq!(
            g.by_name.get("cashpilot-honeygain-p20").map(String::as_str),
            Some(e1_id.as_str())
        );
    }

    // Now let v2 deploy succeed -> new tunnel takes final name and retired v1 tunnel is dropped.
    let (st, body2) = send(
        &app_v2,
        Method::POST,
        "/api/proxied/honeygain/20/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "expected_container": e1_id,
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body2}");
    let t2_id = body2["tunnel_id"].as_str().unwrap().to_owned();
    assert_ne!(t2_id, t1_id);
    let g = fake.lock().unwrap();
    assert_eq!(
        g.by_name.get("cashpilot-tunnel-p20").map(String::as_str),
        Some(t2_id.as_str())
    );
    assert!(!g.containers.contains_key(&t1_id));
}

#[tokio::test]
async fn multi_copy_replacement_requires_group_approval_and_moves_copies() {
    let h = make_harness(FakeDockerB::default()).await;
    // Deploy honeygain and earnapp into shared tunnel p30.
    let (st1, b1) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/30/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st1, StatusCode::OK, "{b1}");
    let hg_id = b1["container_id"].as_str().unwrap().to_owned();
    let t_old_id = b1["tunnel_id"].as_str().unwrap().to_owned();

    let (st2, b2) = send(
        &h.app,
        Method::POST,
        "/api/proxied/earnapp/30/deploy",
        Some(json!({
            "earner": {"image": "fazalfarhan01/earnapp:lite"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::OK, "{b2}");
    let ea_id = b2["container_id"].as_str().unwrap().to_owned();

    // Mark the existing tunnel as an older worker's tunnel (RestartPolicy=unless-stopped).
    {
        let mut g = h.fake.lock().unwrap();
        g.containers.get_mut(&t_old_id).unwrap().host_config["RestartPolicy"] =
            json!({"Name": "unless-stopped"});
        // A copy takes nothing of this over: only a browser may have the browser's filter.
        let filter = cashpilot_socket_policy::BROWSER_SECCOMP_PROFILE;
        for earner in [&hg_id, &ea_id] {
            g.containers.get_mut(earner).unwrap().host_config["SecurityOpt"] =
                json!(["no-new-privileges:true", format!("seccomp={filter}")]);
        }
    }

    // Start-checked with only honeygain approved -> 409 confirm_proxy_start_targets with HMAC!
    let mut single = BTreeMap::new();
    single.insert("honeygain".to_owned(), hg_id.clone());
    let single_mac = step_up::sign_proxy_start(&h.state.proxy_start_key, "honeygain", 30, &single);
    let (st, conflict) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/30/start-checked",
        Some(json!({
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "expected_containers": single,
            "group_approval": single_mac
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["detail"]["error"], "confirm_proxy_start_targets");
    assert_eq!(
        conflict["detail"]["expected_containers"]["honeygain"],
        hg_id
    );
    assert_eq!(conflict["detail"]["expected_containers"]["earnapp"], ea_id);
    let group_mac = conflict["detail"]["group_approval"]
        .as_str()
        .unwrap()
        .to_owned();

    // Retry with the returned group_approval and both expected_containers -> succeeds and moves both!
    let (st, ok_body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/30/start-checked",
        Some(json!({
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "expected_containers": {"honeygain": hg_id, "earnapp": ea_id},
            "group_approval": group_mac
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ok_body}");

    let g = h.fake.lock().unwrap();
    let new_tid = g.by_name.get("cashpilot-tunnel-p30").unwrap().clone();
    assert_ne!(new_tid, t_old_id);
    assert!(!g.containers.contains_key(&t_old_id));
    assert_eq!(
        g.containers[&new_tid].host_config["RestartPolicy"]["Name"],
        "no"
    );

    for slug in ["honeygain", "earnapp"] {
        let cname = earner_name(slug, 30);
        let new_eid = g.by_name.get(&cname).unwrap();
        let c = &g.containers[new_eid];
        assert_eq!(c.host_config["NetworkMode"], format!("container:{new_tid}"));
        assert_eq!(c.host_config["CapDrop"], json!(["ALL"]));
        assert_eq!(
            c.host_config["SecurityOpt"],
            json!(["no-new-privileges:true"])
        );
        assert_eq!(c.host_config["RestartPolicy"]["Name"], "no");
        assert!(c.env.iter().any(|e| e == "NVIDIA_VISIBLE_DEVICES=void"));
    }
    assert!(
        markers::half_done_changes(&h.state.data_dir)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn refuse_unmovable_blocks_forbidden_cap_before_creating_tunnel() {
    let h = make_harness(FakeDockerB::default()).await;
    let member = json!({
        "Id": "m1",
        "Name": "/cashpilot-honeygain-p40",
        "Config": {"Labels": {LABEL_SERVICE: "honeygain"}},
        "HostConfig": {"CapAdd": ["SYS_ADMIN"]},
    });
    let err = move_engine::refuse_unmovable(&h.state, &member, false).unwrap_err();
    assert!(err.message().contains("SYS_ADMIN"), "{}", err.message());

    let member_dev = json!({
        "Id": "m2",
        "Name": "/cashpilot-honeygain-p40",
        "Config": {"Labels": {LABEL_SERVICE: "honeygain"}},
        "HostConfig": {"Devices": [{"PathOnHost": "/dev/sda"}]},
    });
    let err2 = move_engine::refuse_unmovable(&h.state, &member_dev, true).unwrap_err();
    assert!(
        err2.message().contains("cashpilot-honeygain-p40"),
        "{}",
        err2.message()
    );
}

#[tokio::test]
async fn recover_tunnel_promotion_and_downgrade_hold() {
    let h = make_harness(FakeDockerB::default()).await;
    let final_name = shared_tunnel_name(50, None);
    let staged_name = format!("{final_name}{STAGED_SUFFIX}");

    // Seed old tunnel (final_name) and ready staged tunnel (staged_name) + PROMOTION_MARKER.
    let (old_id, staged_id) = {
        let mut g = h.fake.lock().unwrap();
        let oid = g.next_id();
        let sid = g.next_id();
        let mut lbls = BTreeMap::new();
        lbls.insert(LABEL_MANAGED.into(), "true".into());
        lbls.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        lbls.insert(LABEL_PROXY.into(), "50".into());
        lbls.insert(LABEL_SERVICE.into(), SHARED_SLUG.into());
        g.by_name.insert(final_name.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: final_name.clone(),
                image: "ghcr.io/geiserx/cashpilot-tunnel:v1".into(),
                status: "running".into(),
                started_at: "2026-12-23T18:00:00Z".into(),
                created: "2026-12-23T18:00:00Z".into(),
                labels: lbls.clone(),
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        g.by_name.insert(staged_name.clone(), sid.clone());
        g.containers.insert(
            sid.clone(),
            FakeContainer {
                id: sid.clone(),
                name: staged_name.clone(),
                image: "ghcr.io/geiserx/cashpilot-tunnel:v2".into(),
                status: "running".into(),
                started_at: "2026-12-23T18:05:00Z".into(),
                created: "2026-12-23T18:05:00Z".into(),
                labels: lbls,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        (oid, sid)
    };

    markers::record_pair(
        &h.state.proxied,
        &h.state.data_dir,
        markers::PROMOTION_MARKER,
        &final_name,
        &old_id,
        &staged_id,
        "",
        false,
    )
    .unwrap();

    // While PROMOTION_MARKER is present, hold_changes_for_downgrade reports it and does NOT hold.
    let pending = tunnel_mgr::hold_changes_for_downgrade(&h.state)
        .await
        .unwrap();
    assert_eq!(pending, vec![final_name.clone()]);

    // Recovering promotion finishes the rename and clears PROMOTION_MARKER.
    let recovered = tunnel_mgr::recover_tunnel_promotion(&h.state, 50, None, &final_name)
        .await
        .unwrap();
    assert!(recovered);
    assert_eq!(
        h.fake
            .lock()
            .unwrap()
            .by_name
            .get(&final_name)
            .map(String::as_str),
        Some(staged_id.as_str())
    );
    assert!(!markers::promotion_pending(&h.state.data_dir, &final_name));

    // Now hold_changes_for_downgrade succeeds and blocks new moves until released.
    let pending2 = tunnel_mgr::hold_changes_for_downgrade(&h.state)
        .await
        .unwrap();
    assert!(pending2.is_empty());
    assert!(
        tunnel_mgr::refuse_during_downgrade(&h.state, &final_name)
            .await
            .is_err()
    );
    tunnel_mgr::downgrade_started(&h.state, Some(false));
    assert!(
        tunnel_mgr::refuse_during_downgrade(&h.state, &final_name)
            .await
            .is_ok()
    );
}
