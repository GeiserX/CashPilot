//! Integration tests for proxied copies and `/api/proxy-test` through the real
//! Axum worker router against a realistic HTTP Docker Engine stand-in.
//!
//! The stand-in's `/containers/json` list returns ONLY list fields (no inspect-only
//! `HostConfig`, `Mounts`, `State.StartedAt`, or `State.ExitCode`) so every inspect path
//! is exercised as against a real Docker daemon.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_tunnel_spec::{SECRET_DIR, percent_encode_strict, tar::secret_tar};
use cashpilot_worker::{WorkerAuthConfig, WorkerState, build_worker_router_with_state};
use cashpilot_worker_runtime::DockerClient;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

const TEST_API_KEY: &str = "test-worker-key-proxied-0123456789";
const TUNNEL_IMG: &str = "drumsergio/cashpilot-tunnel:3.9.0";

#[derive(Clone, Default)]
struct FakeContainer {
    id: String,
    name: String,
    image: String,
    labels: BTreeMap<String, String>,
    env: Vec<String>,
    host_config: Value,
    status: String,
    started_at: String,
    created: String,
    exit_code: i64,
    network_ips: BTreeMap<String, String>,
    mounts: Vec<Value>,
    secrets: BTreeMap<String, String>,
    ready_payload: Option<String>,
    logs: String,
    create_body: Value,
    /// The seconds the last stop gave it, None while it was never stopped.
    stop_seconds: Option<u64>,
}

#[derive(Default)]
struct FakeDockerState {
    next_id: usize,
    containers: BTreeMap<String, FakeContainer>, // keyed by id
    networks: BTreeMap<String, Value>,           // keyed by name
    images: BTreeMap<String, Value>,
    execs: HashMap<String, (i64, String)>,
    call_log: Vec<String>,
    /// Name and stop seconds of each tunnel a removal took.
    removed_tunnels: Vec<(String, Option<u64>)>,
    // Fault injection knobs
    fail_create_status: Option<(u16, String)>,
    fail_put_archive: Option<(u16, String)>,
    fail_start_status: Option<(u16, String)>,
    fail_remove_contains: Option<String>,
    fail_stop_contains: Option<String>,
    default_ready_json: Option<String>,
    ready_never: bool,
    pull_delay: Option<Duration>,
    tunnel_pull_delay: Option<Duration>,
    pull_progress_interval: Option<Duration>,
    pull_stall_after_first_chunk: Option<Duration>,
    pull_fail_message: Option<String>,
    start_delay: Option<Duration>,
    tunnel_logs: String,
    log_queries: Vec<HashMap<String, String>>,
}

impl FakeDockerState {
    fn new() -> Self {
        Self {
            default_ready_json: Some(r#"{"ip":"8.8.4.4","country":"DE"}"#.to_owned()),
            ..Self::default()
        }
    }

    fn find_by_id_or_name(&self, key: &str) -> Option<&FakeContainer> {
        if let Some(c) = self.containers.get(key) {
            return Some(c);
        }
        let needle = key.trim_start_matches('/');
        self.containers.values().find(|c| c.name == needle)
    }

    fn find_by_id_or_name_mut(&mut self, key: &str) -> Option<&mut FakeContainer> {
        if self.containers.contains_key(key) {
            return self.containers.get_mut(key);
        }
        let needle = key.trim_start_matches('/').to_owned();
        self.containers.values_mut().find(|c| c.name == needle)
    }

    fn list_entry(c: &FakeContainer) -> Value {
        // Real Docker list entry: NO HostConfig, NO Mounts, NO State.StartedAt, NO State.ExitCode.
        json!({
            "Id": c.id,
            "Names": [format!("/{}", c.name)],
            "Image": c.image,
            "Created": chrono::DateTime::parse_from_rfc3339(&c.created)
                .map_or(1_700_000_000, |at| at.timestamp()),
            "State": c.status,
            "Status": c.status,
            "Labels": c.labels,
        })
    }

    fn inspect_entry(c: &FakeContainer) -> Value {
        let mut nets = serde_json::Map::new();
        for (net_name, ip) in &c.network_ips {
            nets.insert(net_name.clone(), json!({"IPAddress": ip}));
        }
        json!({
            "Id": c.id,
            "Name": format!("/{}", c.name),
            "Created": c.created,
            "State": {
                "Status": c.status,
                "Running": c.status == "running",
                "StartedAt": c.started_at,
                "ExitCode": c.exit_code,
            },
            "Config": {
                "Image": c.image,
                "Env": c.env,
                "Labels": c.labels,
            },
            "HostConfig": c.host_config,
            "NetworkSettings": {
                "Networks": nets,
            },
            "Mounts": c.mounts,
        })
    }
}

type SharedDocker = Arc<Mutex<FakeDockerState>>;

fn fake_docker_router(state: SharedDocker) -> Router {
    Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/version",
            get(|| async { Json(json!({"Version": "27.0.0", "ApiVersion": "1.45"})) }),
        )
        .route("/info", get(|| async { Json(json!({"OSType": "linux"})) }))
        .route("/images/create", post(fake_pull_image))
        .route("/images/{*rest}", get(fake_inspect_image))
        .route("/containers/json", get(fake_list_containers))
        .route("/containers/create", post(fake_create_container))
        .route("/containers/{id}/json", get(fake_inspect_container))
        .route("/containers/{id}/start", post(fake_start_container))
        .route("/containers/{id}/stop", post(fake_stop_container))
        .route("/containers/{id}/restart", post(fake_restart_container))
        .route("/containers/{id}/rename", post(fake_rename_container))
        .route(
            "/containers/{id}/archive",
            get(fake_get_archive).put(fake_put_archive),
        )
        .route("/containers/{id}/exec", post(fake_exec_create))
        .route("/containers/{id}/logs", get(fake_logs))
        .route("/containers/{id}", delete(fake_remove_container))
        .route("/exec/{id}/start", post(fake_exec_start))
        .route("/exec/{id}/json", get(fake_exec_inspect))
        .route("/networks", get(fake_list_networks))
        .route("/networks/create", post(fake_create_network))
        .route(
            "/networks/{id}",
            get(fake_inspect_network).delete(fake_remove_network),
        )
        .route("/networks/{id}/connect", post(fake_connect_network))
        .route(
            "/volumes/create",
            post(|Json(body): Json<Value>| async move {
                let name = body
                    .get("Name")
                    .and_then(Value::as_str)
                    .unwrap_or("vol")
                    .to_owned();
                (StatusCode::CREATED, Json(json!({"Name": name}))).into_response()
            }),
        )
        .route(
            "/volumes/{id}",
            get(|Path(id): Path<String>| async move { Json(json!({"Name": id})).into_response() })
                .delete(|| async { StatusCode::NO_CONTENT }),
        )
        .with_state(state)
}

async fn spawn_fake_docker(state: SharedDocker) -> String {
    let app = fake_docker_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("tcp://{addr}")
}

async fn spawn_fake_docker_streaming(state: SharedDocker) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let app = fake_docker_router(state.clone()).layer(axum::middleware::map_response(
        |mut resp: Response| async move {
            resp.headers_mut().insert(
                header::CONNECTION,
                header::HeaderValue::from_static("close"),
            );
            resp
        },
    ));
    let inner_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let inner_addr = inner_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(inner_listener, app).await;
    });

    let outer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let outer_addr = outer_listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = outer_listener.accept().await {
            let st = state.clone();
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(1024);
                let mut tmp = [0u8; 1024];
                loop {
                    let n = match client.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= 16384 {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf);
                let first_line = head.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let target = parts.next().unwrap_or("");

                let stream_cfg = if method == "POST" && target.starts_with("/images/create") {
                    let q = target.split_once('?').map(|(_, q)| q).unwrap_or("");
                    let mut img = String::new();
                    let mut tag = String::new();
                    for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
                        if k == "fromImage" {
                            img = v.into_owned();
                        } else if k == "tag" {
                            tag = v.into_owned();
                        }
                    }
                    let full = if !tag.is_empty() && !img.contains(':') {
                        format!("{img}:{tag}")
                    } else {
                        img.clone()
                    };
                    let mut s = st.lock().unwrap();
                    let interval = s.pull_progress_interval;
                    let stall = s.pull_stall_after_first_chunk;
                    if interval.is_some() || stall.is_some() {
                        s.call_log.push(format!("POST /images/create {full}"));
                        let delay = if full.contains("cashpilot-tunnel") {
                            s.tunnel_pull_delay.or(s.pull_delay)
                        } else {
                            s.pull_delay
                        };
                        Some((img, full, delay, interval, stall))
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some((img, full, delay, interval, stall)) = stream_cfg {
                    let hdr = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    if client.write_all(hdr).await.is_err() || client.flush().await.is_err() {
                        return;
                    }
                    let write_chunk = |line: &str| format!("{:x}\r\n{line}\r\n", line.len());
                    if let Some(stall_dur) = stall {
                        let first = write_chunk("{\"status\":\"Pulling\"}\n");
                        if client.write_all(first.as_bytes()).await.is_err()
                            || client.flush().await.is_err()
                        {
                            return;
                        }
                        tokio::time::sleep(stall_dur).await;
                        let done = write_chunk("{\"status\":\"Pull complete\"}\n");
                        let _ = client.write_all(done.as_bytes()).await;
                        let _ = client.write_all(b"0\r\n\r\n").await;
                        let _ = client.flush().await;
                        return;
                    }
                    if let Some(step) = interval {
                        let total = delay.unwrap_or(Duration::ZERO);
                        let started = std::time::Instant::now();
                        loop {
                            let prog = write_chunk("{\"status\":\"Downloading\"}\n");
                            if client.write_all(prog.as_bytes()).await.is_err()
                                || client.flush().await.is_err()
                            {
                                return;
                            }
                            let elapsed = started.elapsed();
                            if elapsed >= total {
                                break;
                            }
                            tokio::time::sleep(step.min(total - elapsed)).await;
                        }
                        {
                            let mut s = st.lock().unwrap();
                            s.images
                                .insert(full, json!({"Id": "sha256:1111", "Config": {}}));
                            s.images
                                .insert(img, json!({"Id": "sha256:1111", "Config": {}}));
                        }
                        let done = write_chunk("{\"status\":\"Pull complete\"}\n");
                        let _ = client.write_all(done.as_bytes()).await;
                        let _ = client.write_all(b"0\r\n\r\n").await;
                        let _ = client.flush().await;
                        return;
                    }
                }

                if let Ok(mut upstream) = tokio::net::TcpStream::connect(inner_addr).await
                    && upstream.write_all(&buf).await.is_ok()
                {
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                }
            });
        }
    });
    format!("tcp://{outer_addr}")
}

async fn fake_pull_image(
    State(st): State<SharedDocker>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let img = q.get("fromImage").cloned().unwrap_or_default();
    let full = match q.get("tag").filter(|t| !t.is_empty()) {
        Some(tag) if !img.contains(':') => format!("{img}:{tag}"),
        _ => img.clone(),
    };
    let (delay, fail_msg) = {
        let mut s = st.lock().unwrap();
        s.call_log.push(format!("POST /images/create {full}"));
        let delay = if full.contains("cashpilot-tunnel") {
            s.tunnel_pull_delay.or(s.pull_delay)
        } else {
            s.pull_delay
        };
        (delay, s.pull_fail_message.clone())
    };
    if let Some(d) = delay {
        tokio::time::sleep(d).await;
    }
    if let Some(msg) = fail_msg {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"message": msg})),
        )
            .into_response();
    }
    let mut s = st.lock().unwrap();
    s.images
        .insert(full, json!({"Id": "sha256:1111", "Config": {}}));
    s.images
        .insert(img, json!({"Id": "sha256:1111", "Config": {}}));
    (StatusCode::OK, "{\"status\":\"Pull complete\"}\n").into_response()
}

async fn fake_inspect_image(State(st): State<SharedDocker>, Path(rest): Path<String>) -> Response {
    let name = rest.trim_end_matches("/json");
    let s = st.lock().unwrap();
    if let Some(v) = s
        .images
        .get(name)
        .or_else(|| name.strip_suffix(":latest").and_then(|n| s.images.get(n)))
    {
        Json(v.clone()).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "No such image"})),
        )
            .into_response()
    }
}

async fn fake_list_containers(
    State(st): State<SharedDocker>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let s = st.lock().unwrap();
    let label_filters: Vec<String> = q
        .get("filters")
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| v.get("label").and_then(Value::as_array).cloned())
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let out: Vec<Value> = s
        .containers
        .values()
        .filter(|c| {
            label_filters.iter().all(|f| {
                if let Some((k, v)) = f.split_once('=') {
                    c.labels.get(k).map(String::as_str) == Some(v)
                } else {
                    c.labels.contains_key(f)
                }
            })
        })
        .map(FakeDockerState::list_entry)
        .collect();
    Json(Value::Array(out)).into_response()
}

async fn fake_create_container(
    State(st): State<SharedDocker>,
    Query(q): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    let name = q.get("name").cloned().unwrap_or_default();
    let mut s = st.lock().unwrap();
    s.call_log.push(format!("POST /containers/create {name}"));
    if let Some((code, msg)) = s.fail_create_status.clone() {
        return (
            StatusCode::from_u16(code).unwrap_or(StatusCode::CONFLICT),
            Json(json!({"message": msg})),
        )
            .into_response();
    }
    if s.containers.values().any(|c| c.name == name) {
        return (
            StatusCode::CONFLICT,
            Json(json!({"message": format!("Conflict. The container name \"/{name}\" is already in use")})),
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
            Json(json!({"message": "conflicting options: hostname and the network mode"})),
        )
            .into_response();
    }
    s.next_id += 1;
    let id = format!("{:064x}", s.next_id);
    let mut labels = BTreeMap::new();
    if let Some(obj) = body.get("Labels").and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(sv) = v.as_str() {
                labels.insert(k.clone(), sv.to_owned());
            }
        }
    }
    let env = body
        .get("Env")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let image = body
        .get("Image")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let host_config = body.get("HostConfig").cloned().unwrap_or_else(|| json!({}));
    let ready_payload = if s.ready_never {
        None
    } else {
        s.default_ready_json.clone()
    };
    let logs = s.tunnel_logs.clone();
    s.containers.insert(
        id.clone(),
        FakeContainer {
            id: id.clone(),
            name,
            image,
            labels,
            env,
            host_config,
            status: "created".to_owned(),
            started_at: "0001-01-01T00:00:00Z".to_owned(),
            created: "2026-12-23T00:00:00Z".to_owned(),
            exit_code: 0,
            network_ips: BTreeMap::new(),
            mounts: Vec::new(),
            secrets: BTreeMap::new(),
            ready_payload,
            logs,
            create_body: body,
            stop_seconds: None,
        },
    );
    (StatusCode::CREATED, Json(json!({"Id": id}))).into_response()
}

async fn fake_inspect_container(
    State(st): State<SharedDocker>,
    Path(id): Path<String>,
) -> Response {
    let s = st.lock().unwrap();
    match s.find_by_id_or_name(&id) {
        Some(c) => Json(FakeDockerState::inspect_entry(c)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"message": format!("No such container: {id}")})),
        )
            .into_response(),
    }
}

async fn fake_start_container(State(st): State<SharedDocker>, Path(id): Path<String>) -> Response {
    let delay = {
        let mut s = st.lock().unwrap();
        s.call_log.push(format!("POST /containers/{id}/start"));
        if let Some((code, msg)) = s.fail_start_status.clone() {
            return (
                StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                Json(json!({"message": msg})),
            )
                .into_response();
        }
        s.start_delay
    };
    if let Some(d) = delay {
        tokio::time::sleep(d).await;
    }
    let mut s = st.lock().unwrap();
    let Some(c) = s.find_by_id_or_name_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "No such container"})),
        )
            .into_response();
    };
    c.status = "running".to_owned();
    c.started_at = "2026-12-23T12:00:00Z".to_owned();
    StatusCode::NO_CONTENT.into_response()
}

async fn fake_stop_container(
    State(st): State<SharedDocker>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let mut s = st.lock().unwrap();
    s.call_log.push(format!("POST /containers/{id}/stop"));
    let refused = s.fail_stop_contains.clone();
    let Some(c) = s.find_by_id_or_name_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "No such container"})),
        )
            .into_response();
    };
    if refused.is_some_and(|needle| c.name.contains(&needle)) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"message": "the stop timed out"})),
        )
            .into_response();
    }
    c.status = "exited".to_owned();
    c.stop_seconds = query.get("t").and_then(|t| t.parse().ok());
    StatusCode::NO_CONTENT.into_response()
}

async fn fake_restart_container(
    State(st): State<SharedDocker>,
    Path(id): Path<String>,
) -> Response {
    let mut s = st.lock().unwrap();
    s.call_log.push(format!("POST /containers/{id}/restart"));
    let Some(c) = s.find_by_id_or_name_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "No such container"})),
        )
            .into_response();
    };
    c.status = "running".to_owned();
    c.started_at = "2026-12-23T12:01:00Z".to_owned();
    StatusCode::NO_CONTENT.into_response()
}

async fn fake_rename_container(
    State(st): State<SharedDocker>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let new_name = q.get("name").cloned().unwrap_or_default();
    let mut s = st.lock().unwrap();
    s.call_log
        .push(format!("POST /containers/{id}/rename {new_name}"));
    let Some(c) = s.find_by_id_or_name_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "No such container"})),
        )
            .into_response();
    };
    c.name = new_name;
    StatusCode::NO_CONTENT.into_response()
}

async fn fake_remove_container(State(st): State<SharedDocker>, Path(id): Path<String>) -> Response {
    let mut s = st.lock().unwrap();
    s.call_log.push(format!("DELETE /containers/{id}"));
    let target = s
        .find_by_id_or_name(&id)
        .map(|c| (c.id.clone(), c.name.clone()));
    let Some((cid, cname)) = target else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "No such container"})),
        )
            .into_response();
    };
    if let Some(ref needle) = s.fail_remove_contains
        && (cname.contains(needle) || cid.contains(needle))
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"message": "removal refused by daemon"})),
        )
            .into_response();
    }
    if let Some(gone) = s.containers.remove(&cid)
        && gone.labels.get("cashpilot.role").map(String::as_str) == Some("tunnel")
    {
        s.removed_tunnels.push((gone.name, gone.stop_seconds));
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn fake_put_archive(
    State(st): State<SharedDocker>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let mut s = st.lock().unwrap();
    s.call_log.push(format!("PUT /containers/{id}/archive"));
    if let Some((code, msg)) = s.fail_put_archive.clone() {
        return (
            StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Json(json!({"message": msg})),
        )
            .into_response();
    }
    let members = cashpilot_worker::tar::members(&body, false).unwrap_or_default();
    let Some(c) = s.find_by_id_or_name_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "No such container"})),
        )
            .into_response();
    };
    for m in members {
        if m.is_file()
            && let Ok(data) = cashpilot_worker::tar::data(&body, &m)
        {
            c.secrets
                .insert(m.name.clone(), String::from_utf8_lossy(data).into_owned());
        }
    }
    StatusCode::OK.into_response()
}

async fn fake_get_archive(
    State(st): State<SharedDocker>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let path = q.get("path").cloned().unwrap_or_default();
    let file = path.trim_start_matches(SECRET_DIR).trim_start_matches('/');
    let s = st.lock().unwrap();
    let Some(c) = s.find_by_id_or_name(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "No such container"})),
        )
            .into_response();
    };
    let Some(val) = c.secrets.get(file) else {
        return (StatusCode::NOT_FOUND, Json(json!({"message": "not found"}))).into_response();
    };
    let mut map = BTreeMap::new();
    map.insert(file.to_owned(), val.clone());
    let tar = secret_tar(&map, 1_700_000_000);
    (StatusCode::OK, tar).into_response()
}

async fn fake_exec_create(
    State(st): State<SharedDocker>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let mut s = st.lock().unwrap();
    let cmd: Vec<String> = body
        .get("Cmd")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let result = match s.find_by_id_or_name(&id) {
        Some(c) if cmd == ["cat", "/run/ready"] => match &c.ready_payload {
            Some(p) => (0i64, format!("{p}\n")),
            None => (1i64, String::new()),
        },
        _ => (1i64, String::new()),
    };
    s.next_id += 1;
    let eid = format!("exec-{}", s.next_id);
    s.execs.insert(eid.clone(), result);
    (StatusCode::CREATED, Json(json!({"Id": eid}))).into_response()
}

async fn fake_exec_start(State(st): State<SharedDocker>, Path(id): Path<String>) -> Response {
    let s = st.lock().unwrap();
    let out = s.execs.get(&id).map(|(_, o)| o.clone()).unwrap_or_default();
    // Docker multiplexed stream frame: [1, 0, 0, 0, len(4 bytes BE), payload...]
    let mut frame = vec![1u8, 0, 0, 0];
    frame.extend_from_slice(&(out.len() as u32).to_be_bytes());
    frame.extend_from_slice(out.as_bytes());
    (StatusCode::OK, frame).into_response()
}

async fn fake_exec_inspect(State(st): State<SharedDocker>, Path(id): Path<String>) -> Response {
    let s = st.lock().unwrap();
    let code = s.execs.get(&id).map(|(c, _)| *c).unwrap_or(1);
    Json(json!({"Running": false, "ExitCode": code})).into_response()
}

async fn fake_logs(
    State(st): State<SharedDocker>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let mut s = st.lock().unwrap();
    s.log_queries.push(q);
    let out = s
        .find_by_id_or_name(&id)
        .map(|c| c.logs.clone())
        .unwrap_or_default();
    let mut frame = vec![2u8, 0, 0, 0];
    frame.extend_from_slice(&(out.len() as u32).to_be_bytes());
    frame.extend_from_slice(out.as_bytes());
    (StatusCode::OK, frame).into_response()
}

async fn fake_list_networks(State(st): State<SharedDocker>) -> Response {
    let s = st.lock().unwrap();
    Json(Value::Array(s.networks.values().cloned().collect())).into_response()
}

async fn fake_create_network(State(st): State<SharedDocker>, Json(body): Json<Value>) -> Response {
    let mut s = st.lock().unwrap();
    let name = body
        .get("Name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    s.call_log.push(format!("POST /networks/create {name}"));
    let mut net = body.clone();
    net["Id"] = json!(format!("net-{name}"));
    s.networks.insert(name.clone(), net);
    (
        StatusCode::CREATED,
        Json(json!({"Id": format!("net-{name}")})),
    )
        .into_response()
}

async fn fake_inspect_network(State(st): State<SharedDocker>, Path(id): Path<String>) -> Response {
    let s = st.lock().unwrap();
    match s.networks.get(&id) {
        Some(n) => Json(n.clone()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "network not found"})),
        )
            .into_response(),
    }
}

async fn fake_remove_network(State(st): State<SharedDocker>, Path(id): Path<String>) -> Response {
    let mut s = st.lock().unwrap();
    s.call_log.push(format!("DELETE /networks/{id}"));
    s.networks.remove(&id);
    StatusCode::NO_CONTENT.into_response()
}

async fn fake_connect_network(
    State(st): State<SharedDocker>,
    Path(net_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let cid = body
        .get("Container")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut s = st.lock().unwrap();
    s.call_log
        .push(format!("POST /networks/{net_id}/connect {cid}"));
    if let Some(c) = s.find_by_id_or_name_mut(&cid) {
        c.network_ips.insert(net_id, "172.29.0.2".to_owned());
    }
    StatusCode::OK.into_response()
}

async fn make_worker(docker_host: &str, data_dir: &TempDir) -> (Arc<WorkerState>, Router) {
    let client = DockerClient::from_host(docker_host).unwrap();
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(TEST_API_KEY)),
        fleet_key: None,
        key_pending: false,
        worker_name: "box-proxied".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut state = WorkerState::new(auth, client);
    state.data_dir = data_dir.path().to_path_buf();
    state.version = "3.9.0".to_owned();
    state.isolation_env = "off".to_owned();
    state.proxied.ready_timeout = Duration::from_millis(120);
    state.proxied.ready_poll_interval = Duration::from_millis(10);
    state.proxied.tunnel_image_override = Some(TUNNEL_IMG.to_owned());
    let mut dns = HashMap::new();
    dns.insert(
        "proxy.example.test".to_owned(),
        Ok("198.51.100.10".to_owned()),
    );
    dns.insert(
        "vpn.example.test".to_owned(),
        Ok("198.51.100.20".to_owned()),
    );
    dns.insert("bad.example.test".to_owned(), Err("NXDOMAIN".to_owned()));
    *state.proxied.resolver_override.lock().unwrap() = Some(dns);
    *state.proxied.egress_ip_override.lock().unwrap() = Some(Some("203.0.113.5".to_owned()));
    let arc = Arc::new(state);
    let router = build_worker_router_with_state(arc.clone());
    (arc, router)
}

async fn send_json(
    router: &Router,
    method: Method,
    path: &str,
    body: Option<Value>,
    lang: Option<&str>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {TEST_API_KEY}"));
    if let Some(l) = lang {
        req = req.header(header::ACCEPT_LANGUAGE, l);
    }
    let body_bytes = match body {
        Some(v) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            serde_json::to_vec(&v).unwrap()
        }
        None => Vec::new(),
    };
    let resp = router
        .clone()
        .oneshot(req.body(Body::from(body_bytes)).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes).into_owned()));
    (status, json)
}

fn valid_wg_config() -> String {
    let priv_key = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
    let pub_key = "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=";
    format!(
        "[Interface]\nPrivateKey = {priv_key}\nAddress = 10.64.0.2/32\nDNS = 10.64.0.1\n\n[Peer]\nPublicKey = {pub_key}\nEndpoint = vpn.example.test:51820\nAllowedIPs = 0.0.0.0/0\n"
    )
}

#[tokio::test]
async fn proxy_test_all_four_kinds_and_cleanup() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;

    let cases = [
        json!({"kind": "socks5", "host": "proxy.example.test", "port": 1080, "username": "u", "password": "p"}),
        json!({"kind": "http", "host": "proxy.example.test", "port": 8080, "username": "u", "password": "p"}),
        json!({"kind": "tailscale", "auth_key": "tskey-auth-secret", "exit_node": "100.64.0.9"}),
        json!({"kind": "wireguard", "wg_config": valid_wg_config()}),
    ];

    for proxy in cases {
        let (status, body) = send_json(
            &router,
            Method::POST,
            "/api/proxy-test",
            Some(json!({"proxy": proxy})),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body={body}");
        assert_eq!(body["exit_ip"], "8.8.4.4");
        assert_eq!(body["country"], "DE");
        assert!(body["ms"].is_u64());
        // Throwaway sidecar must be removed on success.
        assert!(docker.lock().unwrap().containers.is_empty());
    }
}

#[tokio::test]
async fn proxy_test_refuses_private_exit_ip() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    docker.lock().unwrap().default_ready_json =
        Some(r#"{"ip":"192.168.1.10","country":""}"#.to_owned());
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;

    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxy-test",
        Some(json!({"proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080}})),
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body={body}");
    assert!(docker.lock().unwrap().containers.is_empty());
}

#[tokio::test]
async fn secret_never_leaks_in_create_body_or_errors() {
    let secret = "p@ss/w:o?r#d%20+ñ!";
    let encoded = percent_encode_strict(secret);
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    docker.lock().unwrap().ready_never = true;
    docker.lock().unwrap().tunnel_logs =
        format!("connect failed socks5://user:{encoded}@198.51.100.10:1080 raw={secret}");
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;

    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxy-test",
        Some(json!({
            "proxy": {
                "kind": "socks5",
                "host": "proxy.example.test",
                "port": 1080,
                "username": "user",
                "password": secret,
            }
        })),
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let text = body.to_string();
    assert!(!text.contains(secret), "raw secret leaked in error: {text}");
    assert!(
        !text.contains(&encoded),
        "encoded secret leaked in error: {text}"
    );
    assert!(docker.lock().unwrap().containers.is_empty());
}

#[tokio::test]
async fn deploy_stop_restart_start_remove_and_worker_restart_keeps_held() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;

    let proxy = json!({
        "kind": "socks5",
        "host": "proxy.example.test",
        "port": 1080,
        "username": "u",
        "password": "s3cr3t!@#"
    });
    let earner = json!({
        "image": "honeygain/honeygain:latest",
        "env": {"HONEYGAIN_EMAIL": "a@example.com"},
        "volumes": {"hg_data-p7": {"bind": "/data", "mode": "rw"}}
    });

    // 1. Deploy copy
    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        Some(json!({
            "earner": earner,
            "proxy": proxy,
            "acknowledged": ["account_risk"],
            "expected_container": "none"
        })),
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "deploy failed: {body}");
    assert_eq!(body["status"], "deployed");
    let earner_id = body["container_id"].as_str().unwrap().to_owned();
    let tunnel_id = body["tunnel_id"].as_str().unwrap().to_owned();

    // Verify earner joined container:<tunnel_id>, restart_policy=no, and zero secrets in create JSON.
    {
        let s = docker.lock().unwrap();
        let e = s.containers.get(&earner_id).unwrap();
        assert_eq!(
            e.host_config["NetworkMode"],
            format!("container:{tunnel_id}")
        );
        assert_eq!(e.host_config["RestartPolicy"]["Name"], "no");
        let t_c = s.containers.get(&tunnel_id).unwrap();
        assert_eq!(t_c.name, "cashpilot-tunnel-p7");
        assert!(!t_c.create_body.to_string().contains("s3cr3t"));
        assert!(!e.create_body.to_string().contains("s3cr3t"));
    }

    // 2. Stop copy -> writes .proxied_held and stops earner + shared tunnel
    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxied/honeygain/7/stop",
        None,
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "stop failed: {body}");
    assert_eq!(body["status"], "stopped");
    assert_eq!(body["was_running"], true);
    let held_text = std::fs::read_to_string(dir.path().join(".proxied_held")).unwrap();
    assert_eq!(held_text, "cashpilot-honeygain-p7\n");

    // 3. Simulate worker restart (brand new WorkerState on same data_dir): stays held!
    let (_state2, router2) = make_worker(&host, &dir).await;
    let (status, body) = send_json(
        &router2,
        Method::POST,
        "/api/proxied/honeygain/7/restart",
        Some(json!({"report_stopped": true})),
        Some("en"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "restart of held must refuse: {body}"
    );
    assert_eq!(body["detail"]["error"], "proxied_copy_stopped");

    // 4. Start-checked brings tunnel back up, clears .proxied_held, and starts earner.
    let (status, body) = send_json(
        &router2,
        Method::POST,
        "/api/proxied/honeygain/7/start-checked",
        Some(json!({"proxy": proxy, "expected_container": earner_id})),
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "start failed: {body}");
    assert_eq!(body["status"], "started");
    let held_after = std::fs::read_to_string(dir.path().join(".proxied_held")).unwrap();
    assert!(held_after.trim().is_empty());

    // 5. Restart running copy works.
    let (status, body) = send_json(
        &router2,
        Method::POST,
        "/api/proxied/honeygain/7/restart",
        None,
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "restart failed: {body}");
    assert_eq!(body["restarted"], "cashpilot-honeygain-p7");

    // 6. Remove copy removes earner and empty shared tunnel.
    let (status, body) = send_json(
        &router2,
        Method::DELETE,
        "/api/proxied/honeygain/7",
        None,
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "remove failed: {body}");
    assert!(docker.lock().unwrap().containers.is_empty());
}

#[tokio::test]
async fn isolated_copy_creates_macvlan_gate_and_inner_with_inner_dns() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (state, router) = make_worker(&host, &dir).await;
    let myst_docker = &state.catalog.get("mysterium").unwrap().data()["docker"];
    let myst_img = myst_docker["image"].as_str().unwrap().to_owned();
    let myst_cmd = myst_docker["command"].as_str().unwrap().to_owned();

    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxied/mysterium/9/deploy",
        Some(json!({
            "earner": {
                "image": myst_img,
                "command": myst_cmd,
                "cap_add": ["NET_ADMIN"],
                "devices": ["/dev/net/tun"],
            },
            "proxy": {"kind": "tailscale", "auth_key": "tskey-auth-1", "exit_node": "100.64.0.9"},
            "acknowledged": ["net_admin", "tun_device", "no_inbound"],
            "expected_container": "none"
        })),
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "isolated deploy failed: {body}");
    let tid = body["tunnel_id"].as_str().unwrap();
    let s = docker.lock().unwrap();
    let inner = s.containers.get(tid).unwrap();
    assert_eq!(inner.name, "cashpilot-tunnel-p9-mysterium.own");
    assert_eq!(inner.host_config["Dns"], json!(["1.1.1.1"]));
    assert_eq!(inner.host_config["Devices"], json!([]));
    assert_eq!(inner.secrets.get("role").map(String::as_str), Some("inner"));
    assert_eq!(
        inner.secrets.get("gate_ip").map(String::as_str),
        Some("172.29.0.2")
    );
    let tag = inner.labels.get("cashpilot.gate").unwrap();
    let gate_net = s
        .networks
        .get(&format!("cashpilot-tunnel-gate-{tag}"))
        .unwrap();
    assert_eq!(gate_net["Driver"], "macvlan");
    assert_eq!(gate_net["Internal"], true);
}

#[tokio::test]
async fn routed_deploy_marks_route_and_refuses_foreign_tunnel_name() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    // Plant a foreign container holding the routed tunnel name.
    docker.lock().unwrap().containers.insert(
        "foreign-id".to_owned(),
        FakeContainer {
            id: "foreign-id".to_owned(),
            name: "cashpilot-tunnel-p4-earnapp".to_owned(),
            image: "alpine:3".to_owned(),
            status: "running".to_owned(),
            ..FakeContainer::default()
        },
    );
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;

    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxied/earnapp/4/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080},
            "routed": true,
            "expected_container": "none"
        })),
        Some("en"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "foreign tunnel must refuse: {body}"
    );
    // Foreign container untouched and .routed released.
    assert!(docker.lock().unwrap().containers.contains_key("foreign-id"));
    let routed_map = cashpilot_worker::guards::routed(dir.path()).unwrap();
    assert!(!routed_map.contains_key("earnapp"));

    // Spanish error text matches 3.x i18n catalog word-for-word.
    let (status_es, body_es) = send_json(
        &router,
        Method::POST,
        "/api/proxied/earnapp/4/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080},
            "routed": true,
            "expected_container": "none"
        })),
        Some("es"),
    )
    .await;
    assert_eq!(status_es, StatusCode::CONFLICT);
    assert_ne!(
        body["detail"], body_es["detail"],
        "Spanish error must be translated"
    );
}

#[tokio::test]
async fn client_disconnect_does_not_abort_deploy_and_two_requests_serialize() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    docker.lock().unwrap().start_delay = Some(Duration::from_millis(80));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;

    let payload = json!({
        "earner": {"image": "earnapp/earnapp:latest"},
        "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080},
        "expected_container": "none"
    });

    // Drop the request future once the deploy has entered Docker, simulating client disconnect.
    let r_clone = router.clone();
    let p_clone = payload.clone();
    let fut = tokio::spawn(async move {
        let _ = send_json(
            &r_clone,
            Method::POST,
            "/api/proxied/earnapp/5/deploy",
            Some(p_clone),
            None,
        )
        .await;
    });
    let enter_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < enter_deadline {
        if !docker.lock().unwrap().containers.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    fut.abort();
    // Poll with a bounded deadline for the detached task to finish creating the earner.
    let finish_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut created = false;
    while tokio::time::Instant::now() < finish_deadline {
        if docker
            .lock()
            .unwrap()
            .containers
            .values()
            .any(|c| c.name == "cashpilot-earnapp-p5")
        {
            created = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        created,
        "detached deploy must finish even after client disconnect"
    );
}

#[tokio::test]
async fn stop_not_flushed_reports_durable_false_and_remove_all_reports_docker_failure() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (state, router) = make_worker(&host, &dir).await;

    let (status, _) = send_json(
        &router,
        Method::POST,
        "/api/proxied/earnapp/11/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080},
            "expected_container": "none"
        })),
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Inject folder fsync failure -> stop still succeeds with durable=false and warning_wire.
    *state.proxied.folder_sync_error.lock().unwrap() = Some("EIO simulated".to_owned());
    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxied/earnapp/11/stop",
        None,
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["durable"], false);
    assert_eq!(
        body["warning_wire"]["key"],
        "reason.tunnel.stop_not_durable"
    );
    *state.proxied.folder_sync_error.lock().unwrap() = None;

    // Inject Docker remove failure on DELETE /api/containers/earnapp (remove_all).
    docker.lock().unwrap().fail_remove_contains = Some("cashpilot-earnapp-p11".to_owned());
    let (status, body) = send_json(
        &router,
        Method::DELETE,
        "/api/containers/earnapp",
        None,
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body={body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or("")
            .contains("cashpilot-earnapp-p11")
    );
}

#[tokio::test]
async fn settings_change_on_second_deploy_updates_tunnel_in_place() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;

    let (status, first_body) = send_json(
        &router,
        Method::POST,
        "/api/proxied/earnapp/12/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080},
            "expected_container": "none"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={first_body}");
    let first_tunnel = first_body["tunnel_id"].as_str().unwrap().to_owned();

    // Deploy a second service through proxy 12 with a different port (in-place rewrite).
    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxied/pawns/12/deploy",
        Some(json!({
            "earner": {"image": "iproyal/pawns-cli:latest"},
            "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1081},
            "expected_container": "none"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["tunnel_id"].as_str().unwrap(), first_tunnel);
}

/// Seconds `tunnel/cp-tunnel` gives `tailscale logout` when it is stopped.
fn logout_seconds() -> u64 {
    let script = include_str!("../../../../tunnel/cp-tunnel");
    assert!(script.lines().any(|l| l == "trap leave TERM INT"));
    let leave = script.split_once("\nleave() {").unwrap().1;
    let leave = leave.split_once("\n}").unwrap().0;
    let line = leave.lines().find(|l| l.contains(" logout ")).unwrap();
    let limit = line.trim().strip_prefix("timeout ").unwrap();
    limit.split(' ').next().unwrap().parse().unwrap()
}

/// Killed before its logout, a tunnel's device stays in the tailnet, and the next start of that
/// copy joins under another name.
#[tokio::test]
async fn a_tunnel_gets_time_to_log_out_before_it_is_removed() {
    let logout = logout_seconds();
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (state, router) = make_worker(&host, &dir).await;
    let gone = |case: &str, name: &str| {
        let removed = std::mem::take(&mut docker.lock().unwrap().removed_tunnels);
        assert_eq!(removed.len(), 1, "{case}: {removed:?}");
        assert!(removed[0].0.starts_with(name), "{case}: {removed:?}");
        assert!(
            removed[0].1.is_some_and(|given| given > logout),
            "{case}: {removed:?}, the logout takes up to {logout} s"
        );
    };
    let test_proxy = || {
        let proxy =
            json!({"kind": "tailscale", "auth_key": "tskey-auth-1", "exit_node": "100.64.0.9"});
        send_json(
            &router,
            Method::POST,
            "/api/proxy-test",
            Some(json!({"proxy": proxy})),
            None,
        )
    };

    let (status, body) = test_proxy().await;
    assert_eq!(status, StatusCode::OK, "{body}");
    gone("a proxy test", "cashpilot-tunnel-test-");

    docker.lock().unwrap().ready_never = true;
    let (status, body) = test_proxy().await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    gone("a tunnel with no exit", "cashpilot-tunnel-test-");

    {
        let mut s = docker.lock().unwrap();
        s.ready_never = false;
        s.fail_remove_contains = Some("cashpilot-tunnel-test-".to_owned());
    }
    test_proxy().await;
    {
        let mut s = docker.lock().unwrap();
        s.fail_remove_contains = None;
        assert_eq!(s.containers.len(), 1);
        for left in s.containers.values_mut() {
            left.stop_seconds = None;
        }
    }
    cashpilot_worker::proxy_tunnel::ops::sweep_test_tunnels(&state, 0.0)
        .await
        .unwrap();
    gone("a swept test tunnel", "cashpilot-tunnel-test-");

    let first = deploy_initial_proxied_earnapp(&router).await;
    let copy = first["container_id"].as_str().unwrap();
    assert!(docker.lock().unwrap().removed_tunnels.is_empty());
    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxied/earnapp/12/deploy",
        Some(proxied_deploy_body(copy, 1081)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    gone("the trial of changed settings", "cashpilot-tunnel-test-");

    let (status, body) = send_json(
        &router,
        Method::DELETE,
        "/api/proxied/earnapp/12",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    gone("the last copy of a proxy", "cashpilot-tunnel-p12");
}

/// The server's wait for a removal adds the tunnel's stop, so both sides need the same value.
#[test]
fn the_server_waits_as_long_as_the_worker_gives_a_tunnel() {
    let server = include_str!("../../server/src/worker_proxy.rs");
    let seconds = cashpilot_worker::proxy_tunnel::SIDECAR_STOP_SECONDS;
    let line = format!("const SIDECAR_STOP_SECONDS: u64 = {seconds};");
    assert!(server.lines().any(|l| l == line));
}

#[tokio::test]
async fn proxied_redeploy_keeps_the_used_mark_when_the_old_copy_stays() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;
    let copy_id = || {
        docker
            .lock()
            .unwrap()
            .containers
            .values()
            .find(|c| c.name == "cashpilot-earnapp-p21")
            .map_or_else(|| "none".to_owned(), |c| c.id.clone())
    };
    let deploy = || {
        send_json(
            &router,
            Method::POST,
            "/api/proxied/earnapp/21/deploy",
            Some(json!({
                "earner": {"image": "earnapp/earnapp:latest"},
                "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080},
                "expected_container": copy_id()
            })),
            Some("en"),
        )
    };
    let marks =
        || std::fs::read_to_string(dir.path().join(".recovered_asides")).unwrap_or_default();

    let (status, body) = deploy().await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let first = copy_id();

    // A removal that works leaves no mark behind.
    let (status, body) = deploy().await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let second = copy_id();
    assert_ne!(first, second);
    assert!(!marks().contains(&first), "{}", marks());

    // Docker refuses the removal: the old copy stays, and its mounts must stay blocked.
    docker.lock().unwrap().fail_remove_contains = Some("-replaced".to_owned());
    let (status, body) = deploy().await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert!(docker.lock().unwrap().containers.contains_key(&second));
    assert!(marks().contains(&second), "{}", marks());
}

fn proxied_deploy_body(expected: &str, port: u16) -> Value {
    json!({
        "earner": {"image": "earnapp/earnapp:latest"},
        "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": port},
        "acknowledged": ["account_risk"],
        "expected_container": expected,
    })
}

async fn deploy_initial_proxied_earnapp(router: &Router) -> Value {
    let (st, b) = send_json(
        router,
        Method::POST,
        "/api/proxied/earnapp/12/deploy",
        Some(proxied_deploy_body("none", 1080)),
        Some("en"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "initial deploy failed: {b}");
    b
}

#[tokio::test]
async fn shutdown_mid_pull_proxied_redeploy_returns_503_and_touches_nothing() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (state, router) = make_worker(&host, &dir).await;
    let first = deploy_initial_proxied_earnapp(&router).await;
    let first_cid = first["container_id"].as_str().unwrap().to_owned();

    // Older local image exists; proxy settings change; worker stops mid-pull.
    {
        let mut s = docker.lock().unwrap();
        s.pull_delay = Some(Duration::from_secs(20));
        s.call_log.clear();
    }
    let st_sd = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        st_sd.request_shutdown();
    });
    let (status, body) = tokio::time::timeout(
        Duration::from_secs(5),
        send_json(
            &router,
            Method::POST,
            "/api/proxied/earnapp/12/deploy",
            Some(proxied_deploy_body(&first_cid, 1099)),
            Some("en"),
        ),
    )
    .await
    .expect("redeploy must end promptly on worker shutdown");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body={body}");
    let log = docker.lock().unwrap().call_log.clone();
    assert_eq!(
        log,
        vec!["POST /images/create earnapp/earnapp:latest".to_owned()],
        "worker shutdown during pull must touch nothing on live tunnel or copy: {log:#?}"
    );
}

#[tokio::test]
async fn shutdown_mid_tunnel_pull_returns_503_and_creates_nothing() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (state, router) = make_worker(&host, &dir).await;
    let first = deploy_initial_proxied_earnapp(&router).await;
    let first_cid = first["container_id"].as_str().unwrap().to_owned();
    let _ = send_json(
        &router,
        Method::POST,
        "/api/proxied/earnapp/12/stop",
        None,
        None,
    )
    .await;
    {
        let mut s = docker.lock().unwrap();
        let tid = first["tunnel_id"].as_str().unwrap().to_owned();
        s.containers.remove(&tid);
        s.pull_delay = Some(Duration::from_secs(20));
        s.call_log.clear();
    }
    let st_sd = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        st_sd.request_shutdown();
    });
    let sb = json!({
        "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080},
        "expected_container": first_cid,
    });
    let (status, body) = tokio::time::timeout(
        Duration::from_secs(5),
        send_json(
            &router,
            Method::POST,
            "/api/proxied/earnapp/12/start",
            Some(sb),
            Some("en"),
        ),
    )
    .await
    .expect("start must end promptly on worker shutdown");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body={body}");
    let log = docker.lock().unwrap().call_log.clone();
    assert!(
        log.iter().all(|c| c.starts_with("POST /images/create ")),
        "shutdown during tunnel pull must create no tunnel container: {log:#?}"
    );
}

#[tokio::test]
async fn proxied_deploy_past_deadline_returns_409_and_touches_nothing() {
    for local in [true, false] {
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        let host = spawn_fake_docker(docker.clone()).await;
        let dir = TempDir::new().unwrap();
        let (state, r) = make_worker(&host, &dir).await;
        drop(r);
        let Ok(mut raw) = Arc::try_unwrap(state) else {
            panic!("state shared");
        };
        raw.deploy_deadline = Duration::from_secs(3);
        let router = build_worker_router_with_state(Arc::new(raw));
        let first = deploy_initial_proxied_earnapp(&router).await;
        let first_cid = first["container_id"].as_str().unwrap().to_owned();

        {
            let mut s = docker.lock().unwrap();
            s.pull_delay = Some(Duration::from_secs(9));
            s.call_log.clear();
            if !local {
                s.images.remove("earnapp/earnapp:latest");
                s.images.remove("earnapp/earnapp");
            }
        }
        let (status, body) = send_json(
            &router,
            Method::POST,
            "/api/proxied/earnapp/12/deploy",
            Some(proxied_deploy_body(&first_cid, 1099)),
            Some("en"),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "local={local} body={body}");
        let detail = body["detail"].as_str().unwrap_or("");
        assert!(
            !detail.contains("err.orchestrator.")
                && detail.contains("earnapp/earnapp:latest")
                && detail.contains("ran past its 1-minute limit"),
            "local={local} expected translated deploy_past_deadline with minutes, got: {detail}"
        );
        let log = docker.lock().unwrap().call_log.clone();
        assert_eq!(
            log,
            vec!["POST /images/create earnapp/earnapp:latest".to_owned()],
            "local={local} deadline exceeded must touch nothing on live tunnel or copy: {log:#?}"
        );
    }
}

#[tokio::test]
async fn proxy_test_slow_pull_with_progress_is_not_cut() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker_streaming(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (state, r) = make_worker(&host, &dir).await;
    drop(r);
    let Ok(mut raw) = Arc::try_unwrap(state) else {
        panic!("state shared");
    };
    raw.docker = DockerClient::from_host(&host)
        .unwrap()
        .with_timeout(Duration::from_secs(1));
    let router = build_worker_router_with_state(Arc::new(raw));
    {
        let mut s = docker.lock().unwrap();
        s.images.clear();
        s.pull_delay = Some(Duration::from_millis(1500));
        s.pull_progress_interval = Some(Duration::from_millis(100));
    }
    let t0 = std::time::Instant::now();
    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxy-test",
        Some(json!({"proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080}})),
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert!(
        t0.elapsed() >= Duration::from_millis(1450),
        "proxy-test pull must wait for a slow pull that keeps making progress, elapsed={:?}",
        t0.elapsed()
    );
    assert!(
        docker
            .lock()
            .unwrap()
            .images
            .keys()
            .any(|k| k.contains("cashpilot-tunnel")),
        "proxy-test pull must complete and populate the tunnel image"
    );
}

#[tokio::test]
async fn proxy_test_stalled_pull_hits_idle_timeout_and_uses_local_image() {
    // 1. A pull that stops making progress hits the client's idle read timeout and falls back
    //    to the local tunnel image instead of blocking until shutdown.
    {
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        let host = spawn_fake_docker_streaming(docker.clone()).await;
        let dir = TempDir::new().unwrap();
        let (state, r) = make_worker(&host, &dir).await;
        drop(r);
        let Ok(mut raw) = Arc::try_unwrap(state) else {
            panic!("state shared");
        };
        raw.docker = DockerClient::from_host(&host)
            .unwrap()
            .with_timeout(Duration::from_millis(250));
        let router = build_worker_router_with_state(Arc::new(raw));
        {
            let mut s = docker.lock().unwrap();
            s.images.insert(
                TUNNEL_IMG.to_owned(),
                json!({"Id": "sha256:local-tunnel", "Config": {}}),
            );
            s.pull_stall_after_first_chunk = Some(Duration::from_secs(10));
        }
        let t0 = std::time::Instant::now();
        let (status, body) = tokio::time::timeout(
            Duration::from_secs(3),
            send_json(
                &router,
                Method::POST,
                "/api/proxy-test",
                Some(json!({"proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080}})),
                Some("en"),
            ),
        )
        .await
        .expect("stalled proxy-test pull must hit the idle read timeout instead of hanging");
        assert_eq!(status, StatusCode::OK, "body={body}");
        assert!(
            t0.elapsed() >= Duration::from_millis(200) && t0.elapsed() < Duration::from_secs(3),
            "expected idle timeout followed by local-image start, elapsed={:?}",
            t0.elapsed()
        );
    }

    // 2. Worker shutdown still cancels an in-flight proxy-test pull without waiting for the
    //    idle read timeout.
    {
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        let host = spawn_fake_docker_streaming(docker.clone()).await;
        let dir = TempDir::new().unwrap();
        let (state, r) = make_worker(&host, &dir).await;
        drop(r);
        let Ok(mut raw) = Arc::try_unwrap(state) else {
            panic!("state shared");
        };
        raw.docker = DockerClient::from_host(&host)
            .unwrap()
            .with_timeout(Duration::from_secs(30));
        let state = Arc::new(raw);
        let router = build_worker_router_with_state(state.clone());
        docker.lock().unwrap().pull_stall_after_first_chunk = Some(Duration::from_secs(30));
        let shutdown_state = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            shutdown_state.request_shutdown();
        });
        let (status, body) = tokio::time::timeout(
            Duration::from_secs(3),
            send_json(
                &router,
                Method::POST,
                "/api/proxy-test",
                Some(json!({"proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080}})),
                Some("en"),
            ),
        )
        .await
        .expect("worker shutdown must cancel an in-flight proxy-test pull promptly");
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body={body}");
    }
}

#[tokio::test]
async fn tunnel_image_past_deadline_on_deploy_returns_409() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (state, r) = make_worker(&host, &dir).await;
    drop(r);
    let Ok(mut raw) = Arc::try_unwrap(state) else {
        panic!("state shared");
    };
    raw.deploy_deadline = Duration::from_millis(800);
    let router = build_worker_router_with_state(Arc::new(raw));
    docker.lock().unwrap().pull_delay = Some(Duration::from_millis(550));
    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxied/earnapp/12/deploy",
        Some(proxied_deploy_body("none", 1080)),
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body={body}");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("ran past its"),
        "expected deploy_past_deadline text, got: {detail}"
    );
}

#[tokio::test]
async fn proxied_deploy_joins_shared_pull_and_start_returns_503_on_timeout() {
    // 1. Proxied deploy joins in-flight shared pull (only 1 POST /images/create for earner).
    {
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        let host = spawn_fake_docker(docker.clone()).await;
        let dir = TempDir::new().unwrap();
        let (state, r) = make_worker(&host, &dir).await;
        drop(r);
        let Ok(mut raw) = Arc::try_unwrap(state) else {
            panic!("state shared");
        };
        raw.deploy_deadline = Duration::from_millis(400);
        let router = build_worker_router_with_state(Arc::new(raw));
        docker.lock().unwrap().pull_delay = Some(Duration::from_secs(5));
        let (st1, _) = send_json(
            &router,
            Method::POST,
            "/api/proxied/earnapp/12/deploy",
            Some(proxied_deploy_body("none", 1080)),
            Some("en"),
        )
        .await;
        assert_eq!(st1, StatusCode::CONFLICT);
        let earner_pulls_after_1 = docker
            .lock()
            .unwrap()
            .call_log
            .iter()
            .filter(|l| l.contains("earnapp/earnapp"))
            .count();
        assert_eq!(earner_pulls_after_1, 1);
        // Second try immediately joins the still-running earner pull (never starts a second one).
        let (st2, _) = send_json(
            &router,
            Method::POST,
            "/api/proxied/earnapp/12/deploy",
            Some(proxied_deploy_body("none", 1080)),
            Some("en"),
        )
        .await;
        assert_eq!(st2, StatusCode::CONFLICT);
        let earner_pulls_after_2 = docker
            .lock()
            .unwrap()
            .call_log
            .iter()
            .filter(|l| l.contains("earnapp/earnapp"))
            .count();
        assert_eq!(
            earner_pulls_after_2, 1,
            "proxied deploy must reuse pull_image_shared"
        );
    }

    // 2. Real proxied Start: 503 with err.proxy_tunnel.not_started_tunnel_image_took when no local
    //    tunnel image exists, and joins one pull across retries.
    {
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        let host = spawn_fake_docker(docker.clone()).await;
        let dir = TempDir::new().unwrap();
        let (state, r) = make_worker(&host, &dir).await;
        drop(r);
        let Ok(mut raw) = Arc::try_unwrap(state) else {
            panic!("state shared");
        };
        raw.proxied.replace_pull_timeout = Duration::from_millis(200);
        let router = build_worker_router_with_state(Arc::new(raw));
        let first = deploy_initial_proxied_earnapp(&router).await;
        let first_cid = first["container_id"].as_str().unwrap().to_owned();
        let _ = send_json(
            &router,
            Method::POST,
            "/api/proxied/earnapp/12/stop",
            None,
            None,
        )
        .await;
        {
            let mut s = docker.lock().unwrap();
            let tid = first["tunnel_id"].as_str().unwrap().to_owned();
            s.containers.remove(&tid);
            s.images.clear();
            s.pull_delay = Some(Duration::from_millis(1200));
            s.call_log.clear();
        }
        let sb = json!({
            "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080},
            "expected_container": first_cid,
        });
        for _ in 0..2 {
            let (st, b) = send_json(
                &router,
                Method::POST,
                "/api/proxied/earnapp/12/start",
                Some(sb.clone()),
                Some("en"),
            )
            .await;
            assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "body={b}");
            let detail = b["detail"].as_str().unwrap_or("");
            assert!(
                detail.contains("took longer than 60 seconds to pull"),
                "expected not_started_tunnel_image_took, got: {detail}"
            );
        }
        let tunnel_pulls = docker
            .lock()
            .unwrap()
            .call_log
            .iter()
            .filter(|l| l.starts_with("POST /images/create "))
            .count();
        assert_eq!(
            tunnel_pulls, 1,
            "repeated Starts must join the single tunnel pull"
        );
    }

    // 3. Real proxied Start: even when a local tunnel image exists, a pull past the limit
    //    refuses with 503 and does not start the tunnel (matching 3.x).
    {
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        let host = spawn_fake_docker(docker.clone()).await;
        let dir = TempDir::new().unwrap();
        let (state, r) = make_worker(&host, &dir).await;
        drop(r);
        let Ok(mut raw) = Arc::try_unwrap(state) else {
            panic!("state shared");
        };
        raw.proxied.replace_pull_timeout = Duration::from_millis(150);
        let router = build_worker_router_with_state(Arc::new(raw));
        let first = deploy_initial_proxied_earnapp(&router).await;
        let first_cid = first["container_id"].as_str().unwrap().to_owned();
        let _ = send_json(
            &router,
            Method::POST,
            "/api/proxied/earnapp/12/stop",
            None,
            None,
        )
        .await;
        {
            let mut s = docker.lock().unwrap();
            let tid = first["tunnel_id"].as_str().unwrap().to_owned();
            s.containers.remove(&tid);
            // Keep the local tunnel image in s.images, only slow down the pull.
            s.pull_delay = Some(Duration::from_millis(1200));
            s.call_log.clear();
        }
        let sb = json!({
            "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080},
            "expected_container": first_cid,
        });
        let (st, b) = send_json(
            &router,
            Method::POST,
            "/api/proxied/earnapp/12/start",
            Some(sb),
            Some("en"),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::SERVICE_UNAVAILABLE,
            "start must return 503 on tunnel pull timeout even with local image: {b}"
        );
        let detail = b["detail"].as_str().unwrap_or("");
        assert!(
            detail.contains("took longer than 60 seconds to pull"),
            "expected not_started_tunnel_image_took, got: {detail}"
        );
    }
}

#[tokio::test]
async fn proxied_redeploy_tunnel_pull_past_deadline_stops_with_409_and_only_pulls() {
    for has_local_tunnel_image in [true, false] {
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        let host = spawn_fake_docker(docker.clone()).await;
        let dir = TempDir::new().unwrap();
        let (state, r) = make_worker(&host, &dir).await;
        drop(r);
        let Ok(mut raw) = Arc::try_unwrap(state) else {
            panic!("state shared");
        };
        raw.deploy_deadline = Duration::from_secs(3);
        let router = build_worker_router_with_state(Arc::new(raw));

        let first = deploy_initial_proxied_earnapp(&router).await;
        let first_cid = first["container_id"].as_str().unwrap().to_owned();
        let first_tid = first["tunnel_id"].as_str().unwrap().to_owned();

        {
            let mut s = docker.lock().unwrap();
            s.tunnel_pull_delay = Some(Duration::from_secs(9));
            if !has_local_tunnel_image {
                s.images.retain(|k, _| !k.contains("cashpilot-tunnel"));
            }
            s.call_log.clear();
        }

        let (st, b) = send_json(
            &router,
            Method::POST,
            "/api/proxied/earnapp/12/deploy",
            Some(proxied_deploy_body(&first_cid, 1099)),
            Some("en"),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::CONFLICT,
            "has_local_tunnel_image={has_local_tunnel_image} body={b}"
        );
        let detail = b["detail"].as_str().unwrap_or("");
        assert!(
            detail.contains("ran past its 1-minute limit"),
            "expected translated deploy_past_deadline with minutes, got: {detail}"
        );
        assert!(
            !detail.contains("err.orchestrator."),
            "bare i18n key must not leak: {detail}"
        );

        let s = docker.lock().unwrap();
        assert_eq!(
            s.call_log.len(),
            2,
            "has_local_tunnel_image={has_local_tunnel_image} expected only the two pulls in Docker log, got: {:?}",
            s.call_log
        );
        assert!(
            s.call_log
                .iter()
                .all(|l| l.starts_with("POST /images/create ")),
            "expected only image pulls in Docker log, got: {:?}",
            s.call_log
        );
        let live_tunnel = s.containers.get(&first_tid).expect("live tunnel intact");
        assert_eq!(live_tunnel.status, "running");
        assert!(
            !live_tunnel.secrets.values().any(|v| v.contains("1099")),
            "live tunnel must keep old proxy settings"
        );
        let live_earner = s.containers.get(&first_cid).expect("live earner intact");
        assert_eq!(live_earner.status, "running");
    }
}

#[tokio::test]
async fn ops_and_sidecar_stderr_mask_registry_credentials() {
    let scheme = "https";
    let user = "pulluser";
    let secret_part = "fixture-secret-xyz";
    let host_part = "registry.example";
    let sig_val = "fixture-sig-99";

    if std::env::var("PROXIED_STDERR_CHILD").ok().as_deref() == Some("1") {
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        let host = spawn_fake_docker(docker.clone()).await;
        let dir = TempDir::new().unwrap();
        let (_state, router) = make_worker(&host, &dir).await;
        // First deploy populates local earner + tunnel images.
        let first = deploy_initial_proxied_earnapp(&router).await;
        let first_cid = first["container_id"].as_str().unwrap().to_owned();
        {
            let mut s = docker.lock().unwrap();
            s.pull_fail_message = Some(format!(
                "dial {scheme}://{user}:{secret_part}@{host_part}/v2/ns/img?sig={sig_val}"
            ));
        }
        // Redeploy with changed proxy settings triggers both ops.rs (earner pull) and sidecar.rs (test tunnel pull).
        let _ = send_json(
            &router,
            Method::POST,
            "/api/proxied/earnapp/12/deploy",
            Some(proxied_deploy_body(&first_cid, 1099)),
            Some("en"),
        )
        .await;
        return;
    }

    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .arg("--exact")
        .arg("ops_and_sidecar_stderr_mask_registry_credentials")
        .arg("--nocapture")
        .env("PROXIED_STDERR_CHILD", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "child failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("WARNING: Failed to pull image")
            && stderr.contains("WARNING: Could not pull"),
        "expected both ops.rs and sidecar.rs pull warnings in stderr, got:\n{stderr}"
    );
    assert!(
        stderr.contains("<redacted>@registry.example"),
        "expected redacted userinfo in stderr, got:\n{stderr}"
    );
    assert!(
        !stderr.contains(user) && !stderr.contains(secret_part) && !stderr.contains(sig_val),
        "raw credentials leaked in stderr:\n{stderr}"
    );
}

#[tokio::test]
async fn shutdown_during_tunnel_pull_names_service_for_redeploy_start_and_proxy_test() {
    for what in ["redeploy", "start", "test"] {
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        let host = spawn_fake_docker(docker.clone()).await;
        let dir = TempDir::new().unwrap();
        let (state, router) = make_worker(&host, &dir).await;

        let mut path = "/api/proxy-test".to_owned();
        let mut body =
            json!({"proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080}});
        if what != "test" {
            let first = deploy_initial_proxied_earnapp(&router).await;
            let cid = first["container_id"].as_str().unwrap().to_owned();
            if what == "start" {
                let _ = send_json(
                    &router,
                    Method::POST,
                    "/api/proxied/earnapp/12/stop",
                    None,
                    None,
                )
                .await;
                docker
                    .lock()
                    .unwrap()
                    .containers
                    .remove(first["tunnel_id"].as_str().unwrap());
                body["expected_container"] = json!(cid);
                path = "/api/proxied/earnapp/12/start".into();
            } else {
                body = proxied_deploy_body(&cid, 1099);
                path = "/api/proxied/earnapp/12/deploy".into();
            }
        }
        {
            let mut s = docker.lock().unwrap();
            s.tunnel_pull_delay = Some(Duration::from_secs(12));
            s.call_log.clear();
        }
        let sd = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            sd.request_shutdown();
        });
        let t0 = std::time::Instant::now();
        let (st, b) = send_json(&router, Method::POST, &path, Some(body), Some("en")).await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "what={what} body={b}");
        assert!(
            t0.elapsed() < Duration::from_secs(4),
            "what={what} shutdown must stop pull promptly, took {:?}",
            t0.elapsed()
        );
        let detail = b["detail"].as_str().unwrap_or("");
        match what {
            "redeploy" => assert!(
                detail.contains("earnapp was not deployed")
                    && detail.contains("worker is shutting down"),
                "redeploy detail should name earnapp, got: {detail}"
            ),
            "start" => assert!(
                detail.contains("cashpilot-earnapp-p12 was not started")
                    && detail.contains("worker is shutting down"),
                "start detail should name cashpilot-earnapp-p12 and say not started, got: {detail}"
            ),
            "test" => assert!(
                detail.contains("Proxy test was not started")
                    && detail.contains("worker is shutting down"),
                "proxy-test detail should fit proxy test, got: {detail}"
            ),
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
async fn wireguard_redeploy_keeping_key_stops_on_shutdown_during_pull() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (state, router) = make_worker(&host, &dir).await;

    let wg1 = valid_wg_config();
    let wg2 = wg1.replace("51820", "51821");
    let first_body = json!({
        "earner": {
            "image": "earnapp/earnapp:latest",
            "env": {},
            "volumes": {},
            "ports": {},
        },
        "proxy": {"kind": "wireguard", "wg_config": wg1},
        "expected_container": "none",
    });
    let (st, first) = send_json(
        &router,
        Method::POST,
        "/api/proxied/earnapp/12/deploy",
        Some(first_body),
        Some("en"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "initial wireguard deploy failed: {first}"
    );
    let first_cid = first["container_id"].as_str().unwrap().to_owned();
    let first_tid = first["tunnel_id"].as_str().unwrap().to_owned();

    // Redeploy with the same WireGuard PrivateKey (only Endpoint port changes): no test
    // tunnel runs, so only ops.rs's post-pull shutdown check prevents touching the live tunnel.
    {
        let mut s = docker.lock().unwrap();
        s.pull_delay = Some(Duration::from_secs(5));
        s.call_log.clear();
    }
    let sd = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        sd.request_shutdown();
    });
    let second_body = json!({
        "earner": {
            "image": "earnapp/earnapp:latest",
            "env": {},
            "volumes": {},
            "ports": {},
        },
        "proxy": {"kind": "wireguard", "wg_config": wg2},
        "expected_container": first_cid,
    });
    let (st, body) = send_json(
        &router,
        Method::POST,
        "/api/proxied/earnapp/12/deploy",
        Some(second_body),
        Some("en"),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "body={body}");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("earnapp was not deployed") && detail.contains("worker is shutting down"),
        "unexpected detail: {detail}"
    );
    let s = docker.lock().unwrap();
    assert_eq!(
        s.call_log,
        vec!["POST /images/create earnapp/earnapp:latest".to_owned()],
        "WireGuard redeploy keeping key must send only the earner pull on shutdown: {:?}",
        s.call_log
    );
    let live_tunnel = s.containers.get(&first_tid).expect("live tunnel intact");
    assert_eq!(live_tunnel.status, "running");
    assert!(
        !live_tunnel.secrets.values().any(|v| v.contains("51821")),
        "live WireGuard tunnel must keep old Endpoint port"
    );
}

/// Deploys one copy of honeygain through proxy 7, whose host is `proxy.example.test`.
async fn deploy_honeygain(router: &Router) -> String {
    let (status, body) = send_json(
        router,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080},
            "acknowledged": ["account_risk"],
            "expected_container": "none"
        })),
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["container_id"].as_str().unwrap().to_owned()
}

/// A copy lives inside its tunnel, so nothing it asks for may reach the tunnel or the host.
#[tokio::test]
async fn a_copy_that_asks_for_more_than_its_tunnel_is_refused_before_docker() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;
    let inside =
        "A proxied copy cannot publish ports or choose its network: it lives inside its tunnel";
    let named = "A proxied copy keeps data in named volumes only, never a host folder";
    for (extra, said) in [
        (json!({"ports": {"8080/tcp": 8080}}), inside),
        (json!({"network_mode": "host"}), inside),
        (json!({"network_mode": "container:abc"}), inside),
        (
            json!({"volumes": {"/x": {"bind": "/y", "mode": "rw"}}}),
            named,
        ),
        // The volume of the copy through proxy 8.
        (
            json!({"volumes": {"data-p8": {"bind": "/y", "mode": "rw"}}}),
            "-p7",
        ),
        (
            json!({"instance": 2}),
            "A proxied copy has no instance number",
        ),
        (json!({"cap_add": ["NET_ADMIN"]}), "net_admin"),
        (json!({"cap_add": ["cap_net_raw"]}), "net_raw"),
        (json!({"cap_add": ["CAP_SYS_ADMIN"]}), "SYS_ADMIN"),
        (json!({"cap_add": ["all"]}), "ALL"),
        (json!({"devices": ["/dev/net/tun"]}), "tun_device"),
        (
            json!({"devices": ["/dev/kmsg"]}),
            "A proxied copy gets no host devices but /dev/net/tun",
        ),
    ] {
        let mut earner = json!({"image": "honeygain/honeygain:latest"});
        for (key, value) in extra.as_object().unwrap() {
            earner[key] = value.clone();
        }
        let (status, body) = send_json(
            &router,
            Method::POST,
            "/api/proxied/honeygain/7/deploy",
            Some(json!({
                "earner": earner,
                "proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080},
                "expected_container": "none"
            })),
            Some("en"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{extra}: {body}");
        assert!(body.to_string().contains(said), "{extra}: {body}");
        let s = docker.lock().unwrap();
        assert!(s.call_log.is_empty(), "{extra}: {:?}", s.call_log);
    }
    // The same request with nothing extra works.
    deploy_honeygain(&router).await;
}

/// The old address may belong to someone else by now, and would get the proxy's login.
#[tokio::test]
async fn a_proxy_host_that_no_longer_resolves_stops_a_deploy_and_a_start() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (state, router) = make_worker(&host, &dir).await;
    let earner = deploy_honeygain(&router).await;
    let resolve = |answer: Result<&str, &str>| {
        let answer = answer.map(str::to_owned).map_err(str::to_owned);
        *state.proxied.resolver_override.lock().unwrap() =
            Some(HashMap::from([("proxy.example.test".to_owned(), answer)]));
    };
    let is_up = |id: &str| docker.lock().unwrap().containers[id].status == "running";

    // A redeploy whose proxy has no address leaves the running copy alone.
    resolve(Err("NXDOMAIN"));
    let proxy = json!({"kind": "socks5", "host": "proxy.example.test", "port": 1080});
    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": proxy,
            "acknowledged": ["account_risk"],
            "expected_container": earner
        })),
        Some("en"),
    )
    .await;
    assert!(
        status.is_client_error() || status.is_server_error(),
        "{body}"
    );
    assert!(body.to_string().contains("NXDOMAIN"), "{body}");
    assert!(is_up(&earner), "the copy that worked was stopped");

    let stop = "/api/proxied/honeygain/7/stop";
    let (status, body) = send_json(&router, Method::POST, stop, None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let start = "/api/proxied/honeygain/7/start";
    for sent in [None, Some(json!({"proxy": proxy}))] {
        docker.lock().unwrap().call_log.clear();
        let (status, body) =
            send_json(&router, Method::POST, start, sent.clone(), Some("en")).await;
        assert!(
            status.is_client_error() || status.is_server_error(),
            "{sent:?}: {body}"
        );
        assert!(body.to_string().contains("NXDOMAIN"), "{sent:?}: {body}");
        let s = docker.lock().unwrap();
        let did = |what: &str| s.call_log.iter().any(|call| call.ends_with(what));
        assert!(!did("/start") && !did("/archive"), "{:?}", s.call_log);
    }

    // With a new address the start hands that one to the tunnel.
    resolve(Ok("198.51.100.77"));
    let (status, body) = send_json(&router, Method::POST, start, None, Some("en")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(is_up(&earner));
    let s = docker.lock().unwrap();
    let tunnel = s.find_by_id_or_name("cashpilot-tunnel-p7").unwrap();
    assert_eq!(tunnel.secrets["proxy_ip"], "198.51.100.77");
}

#[tokio::test]
async fn a_tailscale_login_server_that_carries_a_secret_is_refused() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;
    for (server, wanted) in [
        ("https://u:p4ss@hs.example", StatusCode::BAD_REQUEST),
        ("https://hs.example/?k=p4ss", StatusCode::BAD_REQUEST),
        ("https://hs.example/#p4ss", StatusCode::BAD_REQUEST),
        ("https://@hs.example", StatusCode::BAD_REQUEST),
        ("https://hs.example", StatusCode::OK),
    ] {
        let proxy = json!({
            "kind": "tailscale",
            "auth_key": "tskey-example",
            "exit_node": "exit-1",
            "login_server": server
        });
        let (status, body) = send_json(
            &router,
            Method::POST,
            "/api/proxy-test",
            Some(json!({"proxy": proxy})),
            Some("en"),
        )
        .await;
        assert_eq!(status, wanted, "{server}: {body}");
        assert!(!body.to_string().contains("p4ss"), "{body}");
    }
}

/// A proxy can answer the probe with a page instead of an address.
#[tokio::test]
async fn an_answer_that_is_not_an_address_is_no_exit() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    docker.lock().unwrap().default_ready_json = Some(r#"{"ip":"e","country":""}"#.to_owned());
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;
    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/proxy-test",
        Some(json!({"proxy": {"kind": "socks5", "host": "proxy.example.test", "port": 1080}})),
        Some("en"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.get("exit_ip").is_none(), "{body}");
    assert!(docker.lock().unwrap().containers.is_empty());
}

/// The server reads health signals from the filtered logs of a copy, one day back at most.
#[tokio::test]
async fn the_logs_of_a_copy_are_filtered_over_a_window() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;
    let earner = deploy_honeygain(&router).await;
    {
        let mut s = docker.lock().unwrap();
        s.containers.get_mut(&earner).unwrap().logs = "a Error one\nb fine\nc Error two".to_owned();
        s.log_queries.clear();
    }
    let logs = "/api/proxied/honeygain/7/logs";
    let path = format!("{logs}?match=Error&since_hours=48&lines=5000");
    let (status, body) = send_json(&router, Method::GET, &path, None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"logs": "a Error one\nc Error two", "filtered": true})
    );
    let since: f64 = docker.lock().unwrap().log_queries[0]["since"]
        .parse()
        .unwrap();
    let day_ago = chrono::Utc::now().timestamp() as f64 - 24. * 3600.;
    assert!((since - day_ago).abs() < 10., "{since} is not {day_ago}");

    // With no filter the answer does not say that one was applied.
    let (_, body) = send_json(&router, Method::GET, logs, None, None).await;
    assert!(body.get("filtered").is_none(), "{body}");
    assert!(body["logs"].as_str().unwrap().contains("b fine"), "{body}");

    docker.lock().unwrap().log_queries.clear();
    for filter in ["(".to_owned(), "x".repeat(201)] {
        let path = format!("{logs}?match={filter}&since_hours=1");
        let (status, body) = send_json(&router, Method::GET, &path, None, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    assert!(docker.lock().unwrap().log_queries.is_empty());
}

/// A worker that starts without Docker sweeps later, while a proxy test may run.
#[tokio::test]
async fn the_sweep_leaves_a_test_tunnel_of_a_running_test_alone() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let now = chrono::Utc::now();
    for (name, age) in [("old", 3600), ("new", 5)] {
        let labels = [
            ("cashpilot.managed", "true"),
            (cashpilot_tunnel_spec::LABEL_ROLE, "tunnel"),
            (
                cashpilot_tunnel_spec::LABEL_SERVICE,
                cashpilot_tunnel_spec::TEST_SLUG,
            ),
        ];
        let made = FakeContainer {
            id: name.to_owned(),
            name: format!("cashpilot-tunnel-test-{name}"),
            status: "running".to_owned(),
            created: (now - chrono::Duration::seconds(age)).to_rfc3339(),
            labels: labels.map(|(k, v)| (k.to_owned(), v.to_owned())).into(),
            ..FakeContainer::default()
        };
        docker
            .lock()
            .unwrap()
            .containers
            .insert(name.to_owned(), made);
    }
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (state, _router) = make_worker(&host, &dir).await;
    let swept = cashpilot_worker::proxy_tunnel::ops::sweep_test_tunnels(&state, 600.)
        .await
        .unwrap();
    assert_eq!(swept, ["cashpilot-tunnel-test-old"]);
    let s = docker.lock().unwrap();
    assert_eq!(s.containers.keys().collect::<Vec<_>>(), ["new"]);
}

/// A copy of an older worker: honeygain `aaa` through proxy 7, in `bbb`, a tunnel of its own.
fn add_old_pair(docker: &SharedDocker, earner: &str, tunnel: &str) {
    for (id, name, status, role) in [
        ("aaa", "cashpilot-honeygain-p7", earner, None),
        (
            "bbb",
            "cashpilot-tunnel-honeygain-p7",
            tunnel,
            Some("tunnel"),
        ),
    ] {
        let mut labels = BTreeMap::from([
            ("cashpilot.managed".to_owned(), "true".to_owned()),
            ("cashpilot.service".to_owned(), "honeygain".to_owned()),
            ("cashpilot.proxy".to_owned(), "7".to_owned()),
        ]);
        if let Some(role) = role {
            labels.insert("cashpilot.role".to_owned(), role.to_owned());
        }
        let made = FakeContainer {
            id: id.to_owned(),
            name: name.to_owned(),
            status: status.to_owned(),
            created: "2026-12-23T00:00:00Z".to_owned(),
            started_at: "2026-12-23T12:00:00Z".to_owned(),
            labels,
            host_config: match role {
                None => json!({"NetworkMode": "container:bbb"}),
                Some(_) => json!({"RestartPolicy": {"Name": "no"}}),
            },
            ..FakeContainer::default()
        };
        docker
            .lock()
            .unwrap()
            .containers
            .insert(id.to_owned(), made);
    }
}

/// The heartbeat starts a stopped copy again when it finds it beside a ready tunnel. A shared
/// tunnel serves other copies too, so there the copy stops first.
#[tokio::test]
async fn a_stop_takes_the_tunnel_first_and_is_not_undone_when_it_fails_halfway() {
    for refused in [
        None,
        Some("cashpilot-tunnel-honeygain-p7"),
        Some("cashpilot-honeygain-p7"),
    ] {
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        add_old_pair(&docker, "running", "running");
        docker.lock().unwrap().fail_stop_contains = refused.map(str::to_owned);
        let host = spawn_fake_docker(docker.clone()).await;
        let dir = TempDir::new().unwrap();
        let (_state, router) = make_worker(&host, &dir).await;
        let stop = "/api/proxied/honeygain/7/stop";
        let (status, body) = send_json(&router, Method::POST, stop, None, None).await;
        assert_eq!(
            status == StatusCode::OK,
            refused.is_none(),
            "{refused:?}: {body}"
        );
        let s = docker.lock().unwrap();
        if refused.is_none() {
            let stops = ["POST /containers/bbb/stop", "POST /containers/aaa/stop"];
            assert_eq!(s.call_log, stops);
        }
        let held = std::fs::read_to_string(dir.path().join(".proxied_held")).unwrap_or_default();
        assert!(
            held.contains("cashpilot-honeygain-p7"),
            "{refused:?}: the heartbeat would start the copy again"
        );
    }
}

/// A daemon repeats the settings it refuses, and those can hold the login of the proxy.
#[tokio::test]
async fn a_refusal_of_docker_never_shows_the_login_of_the_proxy() {
    let said = "bad mount socks5://u1:s3cr3t-pass@198.51.100.10:1080";
    for wanted in [StatusCode::CONFLICT, StatusCode::INTERNAL_SERVER_ERROR] {
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        docker.lock().unwrap().fail_create_status = Some((wanted.as_u16(), said.to_owned()));
        let host = spawn_fake_docker(docker.clone()).await;
        let dir = TempDir::new().unwrap();
        let (_state, router) = make_worker(&host, &dir).await;
        let proxy = json!({
            "kind": "socks5",
            "host": "proxy.example.test",
            "port": 1080,
            "username": "u1",
            "password": "s3cr3t-pass"
        });
        for (path, sent) in [
            ("/api/proxy-test", json!({"proxy": proxy})),
            (
                "/api/proxied/honeygain/7/deploy",
                json!({
                    "earner": {"image": "honeygain/honeygain:latest"},
                    "proxy": proxy,
                    "acknowledged": ["account_risk"],
                    "expected_container": "none"
                }),
            ),
        ] {
            let (status, body) =
                send_json(&router, Method::POST, path, Some(sent), Some("en")).await;
            assert!(
                status.is_client_error() || status.is_server_error(),
                "{path}: {body}"
            );
            assert!(!body.to_string().contains("s3cr3t-pass"), "{path}: {body}");
            let asked = std::mem::take(&mut docker.lock().unwrap().call_log);
            assert!(
                asked.iter().any(|call| call.contains("/containers/create")),
                "{path} was refused before Docker: {body}"
            );
        }
    }
}

/// The buttons of a service act on its direct container only, and the buttons of a proxied
/// copy only on a container with the labels of that copy.
#[tokio::test]
async fn a_button_never_acts_on_a_container_of_something_else() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;
    let earner = deploy_honeygain(&router).await;
    docker.lock().unwrap().call_log.clear();
    for button in ["stop", "restart", "start"] {
        let path = format!("/api/containers/honeygain/{button}");
        let (status, body) = send_json(&router, Method::POST, &path, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
    }
    // The name of the copy on a container of another service.
    docker
        .lock()
        .unwrap()
        .containers
        .get_mut(&earner)
        .unwrap()
        .labels
        .insert("cashpilot.service".to_owned(), "other".to_owned());
    for button in ["stop", "start"] {
        let path = format!("/api/proxied/honeygain/7/{button}");
        let (status, body) = send_json(&router, Method::POST, &path, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
    }
    let s = docker.lock().unwrap();
    assert!(s.call_log.is_empty(), "{:?}", s.call_log);
}

#[tokio::test]
async fn the_buttons_of_a_copy_wait_for_a_deploy_through_the_same_proxy() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (state, router) = make_worker(&host, &dir).await;
    deploy_honeygain(&router).await;
    for (method, path) in [
        (Method::POST, "/api/proxied/honeygain/7/stop"),
        (Method::POST, "/api/proxied/honeygain/7/start"),
        (Method::DELETE, "/api/proxied/honeygain/7"),
    ] {
        docker.lock().unwrap().call_log.clear();
        let lock = state.proxied.proxy_lock(7);
        let deploy = lock.lock().await;
        let router = router.clone();
        let button =
            tokio::spawn(async move { send_json(&router, method, path, None, None).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!button.is_finished(), "{path} did not wait");
        let calls = docker.lock().unwrap().call_log.clone();
        assert!(calls.is_empty(), "{path}: {calls:?}");
        drop(deploy);
        let (status, body) = button.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
    }
}

/// An older worker's stop left no note, so a copy with its own tunnel that is down was
/// stopped by its owner, and the traffic limit must not start it again.
#[tokio::test]
async fn a_stop_says_whether_a_copy_with_its_own_tunnel_was_running() {
    for (earner, tunnel, was_held, expected) in [
        ("running", "running", false, true),
        ("exited", "running", false, true),
        ("exited", "exited", false, false),
        ("exited", "exited", true, false),
    ] {
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        add_old_pair(&docker, earner, tunnel);
        let host = spawn_fake_docker(docker.clone()).await;
        let dir = TempDir::new().unwrap();
        if was_held {
            let note = dir.path().join(".proxied_held");
            std::fs::write(note, "cashpilot-honeygain-p7\n").unwrap();
        }
        let (_state, router) = make_worker(&host, &dir).await;
        let stop = "/api/proxied/honeygain/7/stop";
        let (status, body) = send_json(&router, Method::POST, stop, None, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["was_running"], expected,
            "{earner} {tunnel} {was_held}: {body}"
        );
    }
}

/// Only the worker itself puts a container into the network of another one.
#[tokio::test]
async fn a_direct_earner_cannot_ask_for_the_network_of_a_container_or_of_the_host() {
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let host = spawn_fake_docker(docker.clone()).await;
    let dir = TempDir::new().unwrap();
    let (_state, router) = make_worker(&host, &dir).await;
    let deploy = "/api/containers/honeygain/deploy";
    for mode in ["container:abc", "host", "other-network"] {
        let sent = json!({"image": "honeygain/honeygain:latest", "network_mode": mode});
        let (status, body) = send_json(&router, Method::POST, deploy, Some(sent), Some("en")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{mode}: {body}");
        let s = docker.lock().unwrap();
        assert!(s.call_log.is_empty(), "{mode}: {:?}", s.call_log);
    }
    let sent = json!({"image": "honeygain/honeygain:latest"});
    let (status, body) = send_json(&router, Method::POST, deploy, Some(sent), Some("en")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let s = docker.lock().unwrap();
    let earner = s.find_by_id_or_name("cashpilot-honeygain").unwrap();
    assert_eq!(
        earner.host_config["RestartPolicy"]["Name"],
        "unless-stopped"
    );
}
