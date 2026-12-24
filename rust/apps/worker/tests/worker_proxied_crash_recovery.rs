//! Unix-socket crash-recovery, deadlock, watchdog, and fault-injection tests for proxied copies.
//!
//! Uses a Unix domain socket for the fake Docker daemon so test runs never exhaust ephemeral TCP ports.
#![cfg(unix)]

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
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
    earner_name, gate_name, shared_tunnel_name, tunnel_name, with_digest,
};
use cashpilot_worker::{
    WorkerAuthConfig, build_worker_router_with_state,
    deploy::REPLACED_SUFFIX,
    proxy_tunnel::{
        RETIRED_SUFFIX, STAGED_SUFFIX, legacy, markers, move_engine, recovery, sidecar, status,
        watchdog,
    },
    state::WorkerState,
};
use cashpilot_worker_runtime::DockerClient;
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tower::ServiceExt;

const TOK: &str = "crash-recovery-token";
const TUNNEL_IMG: &str = "ghcr.io/geiserx/cashpilot-tunnel:v1";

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
    network_ips: BTreeMap<String, String>,
}

#[derive(Default)]
struct FakeDockerUnix {
    seq: u64,
    containers: BTreeMap<String, FakeContainer>,
    by_name: HashMap<String, String>,
    networks: BTreeMap<String, Value>,
    execs: HashMap<String, (String, String)>,
    bodies: HashMap<String, Value>,
    ops: u64,
    fault_at: u64,
    fault_mode: u8,
    fault_fired: bool,
    oplog: Vec<String>,
    violations: Vec<String>,
    volumes_deleted: Vec<String>,
    fail_inspect_names: HashSet<String>,
    delay_start_ms: u64,
    data_dir: Option<PathBuf>,
    initial_earner_ids: HashSet<String>,
    protected_anon_vols: HashSet<String>,
}

impl FakeDockerUnix {
    fn next_id(&mut self) -> String {
        self.seq += 1;
        format!("{:064x}", self.seq)
    }

    fn stamp(seq: u64) -> String {
        format!(
            "2026-12-23T{:02}:{:02}:{:02}.000Z",
            8 + seq / 3600,
            (seq / 60) % 60,
            seq % 60
        )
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
            "Image": format!("sha256:{}", c.image),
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
                "Networks": c.network_ips.iter().map(|(k, ip)| {
                    (k.clone(), json!({"IPAddress": ip}))
                }).collect::<serde_json::Map<String, Value>>()
            }
        })
    }

    fn list_item(c: &FakeContainer) -> Value {
        json!({
            "Id": c.id,
            "Names": [format!("/{}", c.name)],
            "Image": c.image,
            "Created": 1704067200i64,
            "State": c.status,
            "Labels": c.labels,
        })
    }
}

type SharedFake = Arc<Mutex<FakeDockerUnix>>;
type FaultState = (SharedFake, Arc<AtomicBool>, Arc<tokio::sync::Notify>);

fn check_start_invariants(g: &mut FakeDockerUnix, cid: &str) -> Result<(), String> {
    let c = &g.containers[cid];
    if c.labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL) {
        return Ok(());
    }
    let nm = c.host_config["NetworkMode"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let name = c.name.clone();
    let svc = c.labels.get(LABEL_SERVICE).cloned();
    let pid = c.labels.get(LABEL_PROXY).cloned();
    match nm.strip_prefix("container:") {
        None => g
            .violations
            .push(format!("{name} started outside a tunnel ({nm})")),
        Some(tid) => {
            if g.containers.get(tid).is_none_or(|t| t.status != "running") {
                return Err(format!(
                    "cannot join network of non-running container: {tid}"
                ));
            }
            if g.containers
                .get(tid)
                .is_some_and(|t| t.ready_json.is_none())
            {
                g.violations
                    .push(format!("{name} started in unproven tunnel {tid}"));
            }
        }
    }
    let twins: Vec<String> = g
        .containers
        .values()
        .filter(|o| {
            o.id != cid
                && o.status == "running"
                && o.labels.get(LABEL_ROLE).map(String::as_str) != Some(ROLE_TUNNEL)
                && o.labels.get(LABEL_SERVICE).cloned() == svc
                && o.labels.get(LABEL_PROXY).cloned() == pid
        })
        .map(|o| o.name.clone())
        .collect();
    if !twins.is_empty() {
        g.violations
            .push(format!("{name} started while {twins:?} already running"));
    }
    Ok(())
}

async fn fault_middleware(
    State((f, dead, death_notify)): State<FaultState>,
    req: Request<Body>,
    next: axum::middleware::Next,
) -> Response {
    if dead.load(Ordering::SeqCst) {
        std::future::pending::<()>().await;
    }
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let mut mode = 0u8;
    {
        let mut g = f.lock().unwrap();
        if method != Method::GET && !path.contains("/exec") && !path.starts_with("/images") {
            g.ops += 1;
            g.oplog.push(format!("{method} {path}"));
            if g.fault_at > 0 && g.ops == g.fault_at {
                g.fault_fired = true;
                mode = g.fault_mode;
            }
        }
    }
    match mode {
        0 => next.run(req).await,
        1 => {
            dead.store(true, Ordering::SeqCst);
            death_notify.notify_waiters();
            std::future::pending::<Response>().await
        }
        2 => {
            let _ = next.run(req).await;
            dead.store(true, Ordering::SeqCst);
            death_notify.notify_waiters();
            std::future::pending::<Response>().await
        }
        3 => (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(json!({"message": "injected failure"})),
        )
            .into_response(),
        _ => {
            let _ = next.run(req).await;
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(json!({"message": "injected late failure"})),
            )
                .into_response()
        }
    }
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
        off = data_start + size.div_ceil(512) * 512;
    }
    out
}

async fn spawn_unix_docker_with_notify(
    fake: SharedFake,
    sock_path: PathBuf,
    dead: Arc<AtomicBool>,
    death_notify: Arc<tokio::sync::Notify>,
) -> (DockerClient, tokio::task::JoinHandle<()>) {
    let _ = std::fs::remove_file(&sock_path);
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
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
                let items: Vec<Value> = g.containers.values().map(FakeDockerUnix::list_item).collect();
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
                            axum::Json(json!({"message": "name already in use"})),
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
                                    mounts.push(json!({
                                        "Type": if parts[0].starts_with('/') { "bind" } else { "volume" },
                                        "Name": parts[0],
                                        "Source": parts[0],
                                        "Destination": parts[1],
                                        "RW": rw,
                                    }));
                                }
                            }
                        }
                    }
                    let mut network_ips = BTreeMap::new();
                    if let Some(nm) = host_config.get("NetworkMode").and_then(Value::as_str)
                        && g.networks.contains_key(nm)
                    {
                        network_ips.insert(nm.to_owned(), "172.30.0.2".to_owned());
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
                            network_ips,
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
                if g.fail_inspect_names.contains(&id) {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Json(json!({"message": "inspect failed"})),
                    )
                        .into_response();
                }
                match g.resolve_id(&id).and_then(|cid| g.containers.get(&cid)) {
                    Some(c) => {
                        if g.fail_inspect_names.contains(&c.name) {
                            return (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                axum::Json(json!({"message": "inspect failed"})),
                            )
                                .into_response();
                        }
                        (StatusCode::OK, axum::Json(FakeDockerUnix::inspect_json(c))).into_response()
                    }
                    None => (
                        StatusCode::NOT_FOUND,
                        axum::Json(json!({"message": "No such container"})),
                    )
                        .into_response(),
                }
            }),
        )
        .route(
            "/containers/{id}/start",
            post(|State(f): State<SharedFake>, Path(id): Path<String>| async move {
                let delay = f.lock().unwrap().delay_start_ms;
                if delay > 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                let mut g = f.lock().unwrap();
                let Some(cid) = g.resolve_id(&id) else {
                    return (
                        StatusCode::NOT_FOUND,
                        axum::Json(json!({"message": "No such container"})),
                    )
                        .into_response();
                };
                if let Err(why) = check_start_invariants(&mut g, &cid) {
                    return (StatusCode::CONFLICT, axum::Json(json!({"message": why}))).into_response();
                }
                g.seq += 1;
                let ts = FakeDockerUnix::stamp(g.seq);
                let c = g.containers.get_mut(&cid).unwrap();
                c.status = "running".into();
                c.exit_code = 0;
                c.started_at = ts;
                if c.labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL) {
                    c.ready_json = Some(r#"{"ip":"8.8.4.4","country":"US","ms":15}"#.into());
                }
                StatusCode::NO_CONTENT.into_response()
            }),
        )
        .route(
            "/containers/{id}/stop",
            post(|State(f): State<SharedFake>, Path(id): Path<String>| async move {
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
            }),
        )
        .route(
            "/containers/{id}/restart",
            post(|State(f): State<SharedFake>, Path(id): Path<String>| async move {
                let mut g = f.lock().unwrap();
                let Some(cid) = g.resolve_id(&id) else {
                    return (
                        StatusCode::NOT_FOUND,
                        axum::Json(json!({"message": "No such container"})),
                    )
                        .into_response();
                };
                if let Err(why) = check_start_invariants(&mut g, &cid) {
                    return (StatusCode::CONFLICT, axum::Json(json!({"message": why}))).into_response();
                }
                g.seq += 1;
                let ts = FakeDockerUnix::stamp(g.seq);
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
                        return (
                            StatusCode::NOT_FOUND,
                            axum::Json(json!({"message": "No such container"})),
                        )
                            .into_response();
                    };
                    let new_name = q.get("name").cloned().unwrap_or_default();
                    if g.by_name.get(&new_name).is_some_and(|other| other != &cid) {
                        return (
                            StatusCode::CONFLICT,
                            axum::Json(json!({"message": "name already in use"})),
                        )
                            .into_response();
                    }
                    let old_name = g.containers[&cid].name.clone();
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
                    return (
                        StatusCode::NOT_FOUND,
                        axum::Json(json!({"message": "No such container"})),
                    )
                        .into_response();
                };
                if g.initial_earner_ids.contains(&cid)
                    && let Some(c) = g.containers.get(&cid)
                {
                    let svc = c.labels.get(LABEL_SERVICE).cloned();
                    let pid = c.labels.get(LABEL_PROXY).cloned();
                    let cname = c.name.clone();
                    let canonical = cname
                        .strip_suffix(REPLACED_SUFFIX)
                        .or_else(|| cname.strip_suffix("-moving"))
                        .unwrap_or(&cname)
                        .to_owned();
                    let replacement = g.containers.values().find(|o| {
                        o.id != cid
                            && o.name == canonical
                            && o.labels.get(LABEL_SERVICE).cloned() == svc
                            && o.labels.get(LABEL_PROXY).cloned() == pid
                    });
                    let committed = match (replacement, g.data_dir.as_ref()) {
                        (Some(rep), Some(dd)) => {
                            let created_set = markers::read_names(&markers::marker_path(
                                dd,
                                markers::CREATED_MARKER,
                            ))
                            .unwrap_or_default();
                            let kept_set = markers::read_names(&markers::marker_path(
                                dd,
                                markers::KEPT_MARKER,
                            ))
                            .unwrap_or_default();
                            let by_redeploy = created_set
                                .contains(&markers::created_key(&canonical, &cid, &rep.id))
                                && !kept_set.contains(&cid)
                                && !markers::recorded_failed(dd, &canonical, &rep.id)
                                    .unwrap_or(true);
                            let by_move = markers::move_record(dd, &canonical)
                                .map(|(_, _, clone_id, phase)| {
                                    clone_id == rep.id
                                        && matches!(phase.as_str(), "committed" | "original-removed")
                                })
                                .unwrap_or(false)
                                || rep.status == "running";
                            by_redeploy || by_move
                        }
                        _ => false,
                    };
                    if !committed {
                        g.violations.push(format!(
                            "old copy {cname} ({cid}) deleted while replacement was not committed"
                        ));
                    }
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
                        return (
                            StatusCode::NOT_FOUND,
                            axum::Json(json!({"message": "No such container"})),
                        )
                            .into_response();
                    };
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
                        return (
                            StatusCode::NOT_FOUND,
                            axum::Json(json!({"message": "No such container"})),
                        )
                            .into_response();
                    };
                    let path = q.get("path").cloned().unwrap_or_default();
                    let fname = path.rsplit('/').next().unwrap_or(&path);
                    let c = &g.containers[&cid];
                    match c.secret_files.get(fname) {
                        Some(v) => {
                            let mut map = BTreeMap::new();
                            map.insert(fname.to_owned(), v.clone());
                            (StatusCode::OK, cashpilot_tunnel_spec::tar::secret_tar(&map, 0))
                                .into_response()
                        }
                        None => (
                            StatusCode::NOT_FOUND,
                            axum::Json(json!({"message": "not found"})),
                        )
                            .into_response(),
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
                        return (
                            StatusCode::NOT_FOUND,
                            axum::Json(json!({"message": "No such container"})),
                        )
                            .into_response();
                    };
                    let cmd = body
                        .get("Cmd")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                        .unwrap_or_default();
                    g.seq += 1;
                    let eid = format!("exec-{}", g.seq);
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
            .delete(|State(f): State<SharedFake>, Path(name): Path<String>| async move {
                let mut g = f.lock().unwrap();
                if g.protected_anon_vols.contains(&name) {
                    // Check whether any good replacement container exists; deleting an unnamed
                    // volume while its original copy was never committed is a data-loss violation.
                    let still_mounted_by_only_good = g.containers.values().any(|c| {
                        let mounts_it = c.mounts.iter().any(|m| {
                            m.get("Name").and_then(Value::as_str) == Some(name.as_str())
                        });
                        if !mounts_it {
                            return false;
                        }
                        let svc = c.labels.get(LABEL_SERVICE);
                        let pid = c.labels.get(LABEL_PROXY);
                        !g.containers.values().any(|o| {
                            o.id != c.id
                                && o.labels.get(LABEL_SERVICE) == svc
                                && o.labels.get(LABEL_PROXY) == pid
                                && o.status == "running"
                        })
                    });
                    if still_mounted_by_only_good {
                        g.violations.push(format!(
                            "unnamed volume {name} deleted while its copy was the only good one"
                        ));
                    }
                }
                g.volumes_deleted.push(name);
                StatusCode::NO_CONTENT
            }),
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
                net["Created"] = json!("2026-01-01T00:00:00Z");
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
                    None => (
                        StatusCode::NOT_FOUND,
                        axum::Json(json!({"message": "network not found"})),
                    )
                        .into_response(),
                }
            })
            .delete(|State(f): State<SharedFake>, Path(id): Path<String>| async move {
                let mut g = f.lock().unwrap();
                g.networks.remove(&id);
                g.networks.retain(|_, v| v.get("Id").and_then(Value::as_str) != Some(id.as_str()));
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/networks/{id}/connect",
            post(
                |State(f): State<SharedFake>,
                 Path(id): Path<String>,
                 axum::Json(body): axum::Json<Value>| async move {
                    let mut g = f.lock().unwrap();
                    let net_name = g
                        .networks
                        .iter()
                        .find(|(k, v)| {
                            k.as_str() == id.as_str()
                                || v.get("Id").and_then(Value::as_str) == Some(id.as_str())
                        })
                        .map(|(k, _)| k.clone())
                        .unwrap_or(id);
                    if let Some(cid) = body
                        .get("Container")
                        .and_then(Value::as_str)
                        .and_then(|s| g.resolve_id(s))
                        && let Some(c) = g.containers.get_mut(&cid)
                    {
                        c.network_ips.insert(net_name, "172.30.0.2".to_owned());
                    }
                    StatusCode::OK
                },
            ),
        )
        .layer(axum::middleware::from_fn_with_state(
            (fake.clone(), dead, death_notify),
            fault_middleware,
        ))
        .with_state(fake);

    let listener = UnixListener::bind(&sock_path).unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = DockerClient::from_host(&format!("unix://{}", sock_path.display())).unwrap();
    (client, handle)
}

async fn spawn_unix_docker(
    fake: SharedFake,
    sock_path: PathBuf,
    dead: Arc<AtomicBool>,
) -> (DockerClient, tokio::task::JoinHandle<()>) {
    spawn_unix_docker_with_notify(fake, sock_path, dead, Arc::new(tokio::sync::Notify::new())).await
}

fn make_worker_state(docker: DockerClient, data_dir: PathBuf) -> Arc<WorkerState> {
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(TOK)),
        fleet_key: None,
        key_pending: false,
        worker_name: "worker-crash".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = data_dir;
    state.version = "3.9.0".to_owned();
    state.isolation_env = "off".to_owned();
    state.proxied.ready_timeout = Duration::from_millis(200);
    state.proxied.ready_poll_interval = Duration::from_millis(15);
    state.proxied.staged_stale_seconds = 300;
    state.proxied.tunnel_image_override = Some(TUNNEL_IMG.into());
    *state.proxied.egress_ip_override.lock().unwrap() = Some(Some("1.1.1.1".into()));
    Arc::new(state)
}

async fn send(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {TOK}"))
        .header("content-type", "application/json");
    let raw = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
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
// Heartbeat must never deadlock when finishing a stale `-next` tunnel
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stale_staged_tunnel_heartbeat_finishes_without_deadlock() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
    let dead = Arc::new(AtomicBool::new(false));
    let (docker, srv) = spawn_unix_docker(fake.clone(), dir.path().join("docker.sock"), dead).await;
    let state = make_worker_state(docker, dir.path().to_path_buf());

    // Seed a stale `-next` shared tunnel (>300s old) with a copy inside it.
    let final_name = shared_tunnel_name(12, None);
    let staged_name = format!("{final_name}{STAGED_SUFFIX}");
    let ename = earner_name("honeygain", 12);
    let st_id = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "12".into());
        g.by_name.insert(staged_name.clone(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: staged_name.clone(),
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-01-01T00:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4","country":"US","ms":10}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "12".into());
        g.by_name.insert(ename.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid,
                name: ename,
                image: "honeygain/honeygain:latest".into(),
                status: "running".into(),
                started_at: "2026-01-01T00:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        tid
    };

    // Bounded timeout: a swap_lock deadlock fails fast as a red test instead of hanging.
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        status::status_with_inventory(&state, false),
    )
    .await
    .expect("heartbeat deadlocked on swap_lock while finishing stale staged tunnel");
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(
        fake.lock()
            .unwrap()
            .by_name
            .get(&final_name)
            .map(String::as_str),
        Some(st_id.as_str()),
        "stale staged tunnel must be promoted to final name"
    );
    srv.abort();
}

// ---------------------------------------------------------------------------
// Redeploy settlement: committed_aside, aside_is_copy, require_resolved_deploy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cut_off_redeploy_and_aside_rules_match_3x() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
    let dead = Arc::new(AtomicBool::new(false));
    let (docker, srv) = spawn_unix_docker(fake.clone(), dir.path().join("docker.sock"), dead).await;
    let state = make_worker_state(docker, dir.path().to_path_buf());
    let app = build_worker_router_with_state(state.clone());

    let cname = earner_name("honeygain", 15);
    let aside_name = format!("{cname}{REPLACED_SUFFIX}");
    let anon_vol = "a".repeat(64);
    let (tid, old_id, new_id) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let oid = g.next_id();
        let nid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "15".into());
        g.by_name.insert(shared_tunnel_name(15, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(15, None),
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4","country":"US","ms":10}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "15".into());
        g.by_name.insert(aside_name.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: aside_name.clone(),
                image: "honeygain/honeygain:latest".into(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                mounts: vec![json!({"Type": "volume", "Name": anon_vol, "Destination": "/data"})],
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), nid.clone());
        g.containers.insert(
            nid.clone(),
            FakeContainer {
                id: nid.clone(),
                name: cname.clone(),
                image: "honeygain/honeygain:latest".into(),
                status: "running".into(),
                started_at: "2026-12-23T07:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        (tid, oid, nid)
    };
    let _ = tid;

    // 1. Missing CREATED_MARKER -> require_resolved_deploy returns RecoveryConflict!
    let holder_val = sidecar::get_container(&state, &cname)
        .await
        .unwrap()
        .unwrap();
    let aside_val = sidecar::get_container(&state, &aside_name)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        move_engine::require_resolved_deploy(&state, &holder_val, Some(&aside_val)),
        Err(cashpilot_worker::proxy_tunnel::ProxyError::RecoveryConflict { .. })
    ));
    assert!(!move_engine::aside_is_copy(&state, &holder_val, &aside_val).unwrap());
    assert!(!move_engine::committed_aside(
        &state,
        &holder_val,
        &aside_val
    ));

    // 2. CREATED_MARKER present + KEPT_MARKER present (cut-off redeploy!) -> NOT committed;
    //    settle_replaced restores old copy and NEVER deletes its anonymous volume.
    markers::record_created(&state.proxied, &state.data_dir, &cname, &old_id, &new_id).unwrap();
    markers::set_id(
        &state.proxied,
        &state.data_dir,
        markers::KEPT_MARKER,
        &old_id,
        true,
        true,
    )
    .unwrap();
    assert!(!move_engine::committed_aside(
        &state,
        &holder_val,
        &aside_val
    ));
    assert!(move_engine::aside_is_copy(&state, &holder_val, &aside_val).unwrap());

    // 3. Failed holder WITHOUT KEPT_MARKER -> aside_is_copy is STILL true, committed_aside is false,
    //    and start/deploy do NOT run the failed holder!
    markers::set_id(
        &state.proxied,
        &state.data_dir,
        markers::KEPT_MARKER,
        &old_id,
        false,
        false,
    )
    .unwrap();
    markers::set_id(
        &state.proxied,
        &state.data_dir,
        markers::FAILED_MARKER,
        &new_id,
        true,
        true,
    )
    .unwrap();
    assert!(move_engine::aside_is_copy(&state, &holder_val, &aside_val).unwrap());
    assert!(!move_engine::committed_aside(
        &state,
        &holder_val,
        &aside_val
    ));
    let (st_start, _) = send(&app, Method::POST, "/api/proxied/honeygain/15/start", None).await;
    assert_eq!(st_start, StatusCode::OK);
    // Start settled the failed holder and restored old_id as the canonical copy!
    assert_eq!(
        fake.lock().unwrap().by_name.get(&cname).map(String::as_str),
        Some(old_id.as_str()),
        "failed holder must be replaced by original copy, never started"
    );
    assert!(
        !fake.lock().unwrap().volumes_deleted.contains(&anon_vol),
        "anonymous volume of original copy must never be deleted"
    );

    // 4. Aside being removed (`going`) -> aside_is_copy returns false.
    let removing_aside =
        json!({"Id": old_id, "Name": format!("/{aside_name}"), "State": {"Status": "removing"}});
    assert!(!move_engine::aside_is_copy(&state, &holder_val, &removing_aside).unwrap());

    // 5. Unreadable KEPT_MARKER (with CREATED_MARKER present) -> committed_aside returns false
    //    (fail closed) and aside_is_copy returns Err.
    markers::record_created(&state.proxied, &state.data_dir, &cname, &old_id, &new_id).unwrap();
    let kept_path = markers::marker_path(&state.data_dir, markers::KEPT_MARKER);
    let _ = std::fs::remove_file(&kept_path);
    std::fs::create_dir(&kept_path).unwrap();
    assert!(!move_engine::committed_aside(
        &state,
        &holder_val,
        &aside_val
    ));
    assert!(move_engine::aside_is_copy(&state, &holder_val, &aside_val).is_err());

    srv.abort();
}

// ---------------------------------------------------------------------------
// Backup `.old` tunnel moves copies into current tunnel without overwriting settings
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replace_restarting_backup_tunnel_moves_copies_without_overwriting_newer_settings() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
    let dead = Arc::new(AtomicBool::new(false));
    let (docker, srv) = spawn_unix_docker(fake.clone(), dir.path().join("docker.sock"), dead).await;
    let state = make_worker_state(docker, dir.path().to_path_buf());

    let final_name = shared_tunnel_name(20, None);
    let backup_name = format!("{final_name}{RETIRED_SUFFIX}");
    let ename = earner_name("honeygain", 20);
    let (cur_tid, old_tid, eid) = {
        let mut g = fake.lock().unwrap();
        let cur_tid = g.next_id();
        let old_tid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "20".into());

        let mut new_files = BTreeMap::new();
        new_files.insert("kind".into(), "socks5".into());
        new_files.insert("proxy_host".into(), "5.5.5.5".into());
        new_files.insert("proxy_ip".into(), "5.5.5.5".into());
        new_files.insert("proxy_port".into(), "1080".into());
        let new_files = with_digest(&new_files);

        let mut old_files = BTreeMap::new();
        old_files.insert("kind".into(), "socks5".into());
        old_files.insert("proxy_host".into(), "1.1.1.2".into());
        old_files.insert("proxy_ip".into(), "1.1.1.2".into());
        old_files.insert("proxy_port".into(), "1080".into());
        let old_files = with_digest(&old_files);

        g.by_name.insert(final_name.clone(), cur_tid.clone());
        g.containers.insert(
            cur_tid.clone(),
            FakeContainer {
                id: cur_tid.clone(),
                name: final_name.clone(),
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T07:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl.clone(),
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                secret_files: new_files,
                ready_json: Some(r#"{"ip":"9.9.9.9","country":"US","ms":10}"#.into()),
                ..Default::default()
            },
        );
        g.by_name.insert(backup_name.clone(), old_tid.clone());
        g.containers.insert(
            old_tid.clone(),
            FakeContainer {
                id: old_tid.clone(),
                name: backup_name.clone(),
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "unless-stopped"}}),
                secret_files: old_files,
                ready_json: Some(r#"{"ip":"8.8.4.4","country":"US","ms":10}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "20".into());
        g.by_name.insert(ename.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: ename.clone(),
                image: "honeygain/honeygain:latest".into(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{old_tid}")}),
                ..Default::default()
            },
        );
        (cur_tid, old_tid, eid)
    };
    markers::record_container(&state.proxied, &state.data_dir, &ename, Some(&eid));

    let backup_val = sidecar::get_container(&state, &old_tid)
        .await
        .unwrap()
        .unwrap();
    let (res_tunnel, _) = status::replace_restarting(&state, &backup_val, None, None, None)
        .await
        .expect("backup tunnel migration must succeed");
    assert_eq!(res_tunnel["Id"].as_str(), Some(cur_tid.as_str()));
    let g = fake.lock().unwrap();
    assert_eq!(
        g.containers[&cur_tid]
            .secret_files
            .get("proxy_ip")
            .map(String::as_str),
        Some("5.5.5.5"),
        "newer settings on current tunnel must NEVER be overwritten by backup's old settings"
    );
    assert!(
        !g.containers.contains_key(&old_tid),
        "backup tunnel must be removed after moving copies"
    );
    let new_eid = &g.by_name[&ename];
    assert_eq!(
        g.containers[new_eid].host_config["NetworkMode"],
        format!("container:{cur_tid}")
    );
    assert_eq!(g.containers[new_eid].status, "running");
    srv.abort();
}

// ---------------------------------------------------------------------------
// Heartbeat, gate sweep, watchdog, and resume-work rules
// ---------------------------------------------------------------------------

#[tokio::test]
async fn heartbeat_stops_earner_running_in_unproven_tunnel_run() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
    let dead = Arc::new(AtomicBool::new(false));
    let (docker, srv) = spawn_unix_docker(fake.clone(), dir.path().join("docker.sock"), dead).await;
    let state = make_worker_state(docker, dir.path().to_path_buf());

    let eid = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "31".into());
        g.by_name.insert(shared_tunnel_name(31, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(31, None),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: None,
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "31".into());
        g.by_name.insert(earner_name("honeygain", 31), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: earner_name("honeygain", 31),
                status: "running".into(),
                started_at: "2026-12-23T19:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        eid
    };
    let _ = status::status_with_inventory(&state, false).await.unwrap();
    assert_eq!(
        fake.lock().unwrap().containers[&eid].status,
        "exited",
        "earner running in unproven tunnel run must be stopped"
    );
    srv.abort();
}

#[tokio::test]
async fn heartbeat_removes_failed_first_deploy_earner() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
    let dead = Arc::new(AtomicBool::new(false));
    let (docker, srv) = spawn_unix_docker(fake.clone(), dir.path().join("docker.sock"), dead).await;
    let state = make_worker_state(docker, dir.path().to_path_buf());

    let ename = earner_name("earnapp", 32);
    let eid = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "32".into());
        g.by_name.insert(shared_tunnel_name(32, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(32, None),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "earnapp".into());
        el.insert(LABEL_PROXY.into(), "32".into());
        g.by_name.insert(ename.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: ename.clone(),
                status: "created".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        eid
    };
    markers::record_created(&state.proxied, &state.data_dir, &ename, "none", &eid).unwrap();
    markers::set_id(
        &state.proxied,
        &state.data_dir,
        markers::FAILED_MARKER,
        &eid,
        true,
        true,
    )
    .unwrap();
    let _ = status::status_with_inventory(&state, false).await.unwrap();
    assert!(
        !fake.lock().unwrap().containers.contains_key(&eid),
        "failed first deploy earner must be removed on heartbeat"
    );
    srv.abort();
}

#[tokio::test]
async fn sweep_gates_removes_orphan_gate_and_network_while_keeping_live_gate() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
    let dead = Arc::new(AtomicBool::new(false));
    let (docker, srv) = spawn_unix_docker(fake.clone(), dir.path().join("docker.sock"), dead).await;
    let state = make_worker_state(docker, dir.path().to_path_buf());

    let (live_gid, orphan_gid, orphan_net) = {
        let mut g = fake.lock().unwrap();
        let live_tid = g.next_id();
        let live_gid = g.next_id();
        let orphan_gid = g.next_id();
        let live_tag = "p40-live";
        let orphan_tag = "p41-orphan";
        let net_only_tag = "p42-netonly";

        let mut ltl = BTreeMap::new();
        ltl.insert(LABEL_MANAGED.into(), "true".into());
        ltl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        ltl.insert(LABEL_GATE.into(), live_tag.into());
        g.by_name
            .insert("cashpilot-tunnel-p40".into(), live_tid.clone());
        g.containers.insert(
            live_tid.clone(),
            FakeContainer {
                id: live_tid,
                name: "cashpilot-tunnel-p40".into(),
                status: "running".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: ltl,
                ..Default::default()
            },
        );
        let mut lgl = BTreeMap::new();
        lgl.insert(LABEL_MANAGED.into(), "true".into());
        lgl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        lgl.insert(LABEL_GATE_OF.into(), live_tag.into());
        g.by_name.insert(gate_name(live_tag), live_gid.clone());
        g.containers.insert(
            live_gid.clone(),
            FakeContainer {
                id: live_gid.clone(),
                name: gate_name(live_tag),
                status: "running".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: lgl,
                ..Default::default()
            },
        );

        let mut ogl = BTreeMap::new();
        ogl.insert(LABEL_MANAGED.into(), "true".into());
        ogl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        ogl.insert(LABEL_GATE_OF.into(), orphan_tag.into());
        g.by_name.insert(gate_name(orphan_tag), orphan_gid.clone());
        g.containers.insert(
            orphan_gid.clone(),
            FakeContainer {
                id: orphan_gid.clone(),
                name: gate_name(orphan_tag),
                status: "running".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: ogl,
                ..Default::default()
            },
        );

        let orphan_net = gate_name(net_only_tag);
        g.networks.insert(
            orphan_net.clone(),
            json!({
                "Id": format!("net-{orphan_net}"),
                "Name": orphan_net,
                "Created": "2026-01-01T00:00:00Z",
                "Labels": { LABEL_GATE_OF: net_only_tag }
            }),
        );
        (live_gid, orphan_gid, orphan_net)
    };
    recovery::sweep_gates(&state).await;
    {
        let g = fake.lock().unwrap();
        assert!(
            g.containers.contains_key(&live_gid),
            "live gate must NOT be removed"
        );
        assert!(
            !g.containers.contains_key(&orphan_gid),
            "orphan gate must be removed"
        );
        assert!(
            !g.networks.contains_key(&orphan_net),
            "orphan gate network must be removed"
        );
    }
    srv.abort();
}

#[tokio::test]
async fn unreadable_gate_logs_in_heartbeat_without_holding_copy_and_retries_in_move() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
    let dead = Arc::new(AtomicBool::new(false));
    let (docker, srv) = spawn_unix_docker(fake.clone(), dir.path().join("docker.sock"), dead).await;
    let state = make_worker_state(docker, dir.path().to_path_buf());

    let ename = earner_name("mysterium", 40);
    let (tid, eid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();
        let mut ltl = BTreeMap::new();
        ltl.insert(LABEL_MANAGED.into(), "true".into());
        ltl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        ltl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        ltl.insert(LABEL_PROXY.into(), "40".into());
        ltl.insert(LABEL_GATE.into(), "p40-live".into());
        g.by_name.insert("cashpilot-tunnel-p40".into(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: "cashpilot-tunnel-p40".into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: ltl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "mysterium".into());
        el.insert(LABEL_PROXY.into(), "40".into());
        g.by_name.insert(ename.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: ename.clone(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.fail_inspect_names.insert(gate_name("p40-live"));
        (tid, eid)
    };
    let live_tun = sidecar::get_container(&state, &tid).await.unwrap().unwrap();
    assert!(
        watchdog::tripped(&state, Some(&live_tun)).await.is_err(),
        "unreadable gate must return Err from watchdog::tripped"
    );
    // Heartbeat must log the gate read error and look again on the next beat — never hold/stop a healthy copy.
    let (rows, _) = status::status_with_inventory(&state, false).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["tripped"],
        json!(false),
        "unreadable gate in heartbeat must not mark copy tripped"
    );
    assert_eq!(
        fake.lock().unwrap().containers[&eid].status,
        "running",
        "unreadable gate in heartbeat must not stop a healthy copy"
    );
    assert!(
        !markers::tripped_copies(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&ename),
        "unreadable gate in heartbeat must not record copy as tripped"
    );
    srv.abort();
}

#[tokio::test]
async fn resume_proxied_work_sweeps_leftover_test_tunnels() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
    let dead = Arc::new(AtomicBool::new(false));
    let (docker, srv) = spawn_unix_docker(fake.clone(), dir.path().join("docker.sock"), dead).await;
    let state = make_worker_state(docker, dir.path().to_path_buf());

    let test_tid = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(
            LABEL_SERVICE.into(),
            cashpilot_tunnel_spec::TEST_SLUG.into(),
        );
        g.by_name
            .insert("cashpilot-tunnel-test-abcdef1234".into(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: "cashpilot-tunnel-test-abcdef1234".into(),
                status: "running".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                ..Default::default()
            },
        );
        tid
    };
    status::spawn_resume_proxied_work(state.clone());
    for _ in 0..50 {
        if !fake.lock().unwrap().containers.contains_key(&test_tid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        !fake.lock().unwrap().containers.contains_key(&test_tid),
        "resume work must sweep leftover test tunnels"
    );
    srv.abort();
}

#[tokio::test]
async fn heartbeat_starts_down_tunnel_in_background_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
    let dead = Arc::new(AtomicBool::new(false));
    let (docker, srv) = spawn_unix_docker(fake.clone(), dir.path().join("docker.sock"), dead).await;
    let state = make_worker_state(docker, dir.path().to_path_buf());

    // Warm up one-time process initialization (i18n bundle + status path) before starting the clock.
    let _ = cashpilot_worker::i18n::t("fleet.copy.tripped", json!({}));
    let _ = status::status_with_inventory(&state, false).await.unwrap();

    {
        let mut g = fake.lock().unwrap();
        g.delay_start_ms = 400;
        let tid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "48".into());
        g.by_name.insert(shared_tunnel_name(48, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(48, None),
                status: "exited".into(),
                exit_code: 0,
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "48".into());
        g.by_name.insert(earner_name("honeygain", 48), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid,
                name: earner_name("honeygain", 48),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
    }
    let t0 = std::time::Instant::now();
    let _ = status::status_with_inventory(&state, false).await.unwrap();
    assert!(
        t0.elapsed() < Duration::from_millis(250),
        "heartbeat blocked waiting for slow start_down_tunnel ({:?})",
        t0.elapsed()
    );
    srv.abort();
}

// ---------------------------------------------------------------------------
// Crash & fault sweeps: one test per scenario, baseline-counted ops, every
// fault verified to fire, generous timeout waiting for completion or death.
// ---------------------------------------------------------------------------

async fn run_four_heartbeats(state: &Arc<WorkerState>) -> Vec<Value> {
    let _ = recovery::recover_moves(state, Some(0.0), None, None).await;
    let _ = legacy::migrate_legacy(state).await;
    status::replace_restarting_tunnels(state).await;
    let mut last_rows = Vec::new();
    for _ in 0..4 {
        if let Ok((rows, _)) = status::status_with_inventory(state, false).await {
            last_rows = rows;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    last_rows
}

async fn await_op_or_death<F: std::future::Future>(
    fut: F,
    death_notify: Arc<tokio::sync::Notify>,
    label: &str,
) {
    tokio::time::timeout(Duration::from_secs(15), async move {
        tokio::select! {
            _ = fut => {}
            _ = death_notify.notified() => {}
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{label}: timed out after 15s waiting for op or simulated death"));
}

#[tokio::test]
async fn crash_sweep_redeploy() {
    let run_once = |fault_at: u64, mode: u8| async move {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
        let dead = Arc::new(AtomicBool::new(false));
        let death_notify = Arc::new(tokio::sync::Notify::new());
        let sock = dir.path().join("docker.sock");
        let (docker, srv) = spawn_unix_docker_with_notify(
            fake.clone(),
            sock.clone(),
            dead.clone(),
            death_notify.clone(),
        )
        .await;
        let state = make_worker_state(docker, dir.path().to_path_buf());
        let app = build_worker_router_with_state(state.clone());

        let req_body = json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["account_risk"]
        });
        let (st, b) = send(
            &app,
            Method::POST,
            "/api/proxied/honeygain/7/deploy",
            Some(req_body.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{b}");
        let e1 = b["container_id"].as_str().unwrap().to_owned();
        let anon_vol = "a".repeat(64);
        {
            let mut g = fake.lock().unwrap();
            g.data_dir = Some(dir.path().to_path_buf());
            g.initial_earner_ids.insert(e1.clone());
            g.protected_anon_vols.insert(anon_vol.clone());
            g.containers.get_mut(&e1).unwrap().mounts.push(json!({
                "Type": "volume",
                "Name": anon_vol,
                "Destination": "/data"
            }));
            g.ops = 0;
            g.fault_at = fault_at;
            g.fault_mode = mode;
            g.fault_fired = false;
        }
        let mut redeploy_body = req_body.clone();
        redeploy_body["expected_container"] = json!(e1);
        await_op_or_death(
            send(
                &app,
                Method::POST,
                "/api/proxied/honeygain/7/deploy",
                Some(redeploy_body),
            ),
            death_notify,
            &format!("redeploy mode={mode} fault_at={fault_at}"),
        )
        .await;

        let ops_count = fake.lock().unwrap().ops;
        let fired = fake.lock().unwrap().fault_fired;
        if fault_at > 0 {
            assert!(
                fired,
                "redeploy mode={mode} fault_at={fault_at}: fault never fired (ops={ops_count})"
            );
        }

        srv.abort();
        {
            let mut g = fake.lock().unwrap();
            g.fault_at = 0;
            g.fault_mode = 0;
        }
        let dead2 = Arc::new(AtomicBool::new(false));
        let (docker2, srv2) = spawn_unix_docker(fake.clone(), sock, dead2).await;
        let state2 = make_worker_state(docker2, dir.path().to_path_buf());
        let rows = run_four_heartbeats(&state2).await;

        let g = fake.lock().unwrap();
        assert!(
            g.violations.is_empty(),
            "redeploy sweep mode={mode} fault_at={fault_at} violations={:?}",
            g.violations
        );
        let running_earners: Vec<_> = g
            .containers
            .values()
            .filter(|c| {
                c.labels.get(LABEL_SERVICE).map(String::as_str) == Some("honeygain")
                    && c.status == "running"
            })
            .collect();
        assert!(
            running_earners.len() <= 1,
            "redeploy sweep mode={mode} fault_at={fault_at}: never two running copies"
        );
        if running_earners.len() == 1 {
            // No leftover -replaced, -next, or -moving containers once settled.
            let leftovers: Vec<&String> = g
                .by_name
                .keys()
                .filter(|n| {
                    n.ends_with(REPLACED_SUFFIX)
                        || n.ends_with(STAGED_SUFFIX)
                        || n.ends_with("-moving")
                })
                .collect();
            assert!(
                leftovers.is_empty(),
                "redeploy mode={mode} fault_at={fault_at}: unexpected leftover containers: {leftovers:?}"
            );
            assert!(
                !markers::held(&state2.proxied, dir.path())
                    .unwrap_or_default()
                    .contains("cashpilot-honeygain-p7"),
                "redeploy mode={mode} fault_at={fault_at}: unexpected permanent hold"
            );
        } else {
            let holder_id = g.by_name.get("cashpilot-honeygain-p7").unwrap_or_else(|| {
                panic!(
                    "redeploy mode={mode} fault_at={fault_at}: 0 running and no canonical holder"
                )
            });
            let aside_id = g
                .by_name
                .get("cashpilot-honeygain-p7-replaced")
                .unwrap_or_else(|| {
                    panic!("redeploy mode={mode} fault_at={fault_at}: 0 running and no aside")
                });
            let created_set =
                markers::read_names(&markers::marker_path(dir.path(), markers::CREATED_MARKER))
                    .unwrap_or_default();
            assert!(
                !created_set.contains(&markers::created_key(
                    "cashpilot-honeygain-p7",
                    aside_id,
                    holder_id
                )),
                "redeploy mode={mode} fault_at={fault_at}: both stopped is only allowed when CREATED_MARKER is missing"
            );
            let row = rows
                .iter()
                .find(|r| r["slug"] == "honeygain" && r["proxy_id"] == 7)
                .expect("status row must exist when both copies are stopped");
            assert!(
                row.get("recovery_skipped")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
                "redeploy mode={mode} fault_at={fault_at}: status row must give recovery_skipped reason: {row}"
            );
        }
        srv2.abort();
        ops_count
    };

    let baseline_ops = run_once(0, 0).await;
    assert!(
        baseline_ops > 0,
        "redeploy baseline must perform mutating Docker ops"
    );
    let mut fired_total = 0u64;
    for mode in 1u8..=4 {
        for fault_at in 1..=baseline_ops {
            let _ = run_once(fault_at, mode).await;
            fired_total += 1;
        }
    }
    eprintln!("crash_sweep_redeploy: baseline_ops={baseline_ops} faults_fired={fired_total}");
}

#[tokio::test]
async fn crash_sweep_legacy_into_shared_tunnel() {
    let run_once = |fault_at: u64, mode: u8| async move {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
        let anon_vol = "b".repeat(64);
        let seeded_eid = {
            let mut g = fake.lock().unwrap();
            let tid = g.next_id();
            let eid = g.next_id();
            let mut tl = BTreeMap::new();
            tl.insert(LABEL_MANAGED.into(), "true".into());
            tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
            tl.insert(LABEL_SERVICE.into(), "honeygain".into());
            tl.insert(LABEL_PROXY.into(), "7".into());
            let mut sf = BTreeMap::new();
            sf.insert("kind".into(), "socks5".into());
            sf.insert("proxy_host".into(), "1.2.3.4".into());
            sf.insert("proxy_ip".into(), "1.2.3.4".into());
            sf.insert("proxy_port".into(), "1080".into());
            sf.insert("own_ip".into(), "1.1.1.1".into());
            let sf = with_digest(&sf);
            let lt = tunnel_name("honeygain", 7);
            g.by_name.insert(lt.clone(), tid.clone());
            g.containers.insert(
                tid.clone(),
                FakeContainer {
                    id: tid.clone(),
                    name: lt,
                    image: TUNNEL_IMG.into(),
                    status: "running".into(),
                    started_at: "2026-12-23T19:00:00Z".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: tl,
                    host_config: json!({"RestartPolicy": {"Name": "no"}}),
                    secret_files: sf,
                    ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                    ..Default::default()
                },
            );
            let mut el = BTreeMap::new();
            el.insert(LABEL_MANAGED.into(), "true".into());
            el.insert(LABEL_SERVICE.into(), "honeygain".into());
            el.insert(LABEL_PROXY.into(), "7".into());
            let en = earner_name("honeygain", 7);
            g.by_name.insert(en.clone(), eid.clone());
            g.containers.insert(
                eid.clone(),
                FakeContainer {
                    id: eid.clone(),
                    name: en,
                    image: "honeygain/honeygain:latest".into(),
                    status: "running".into(),
                    started_at: "2026-12-23T07:00:01Z".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el,
                    host_config: json!({"NetworkMode": format!("container:{tid}")}),
                    mounts: vec![json!({
                        "Type": "volume",
                        "Name": anon_vol,
                        "Destination": "/data"
                    })],
                    ..Default::default()
                },
            );
            g.data_dir = Some(dir.path().to_path_buf());
            g.initial_earner_ids.insert(eid.clone());
            g.protected_anon_vols.insert(anon_vol);
            g.fault_at = fault_at;
            g.fault_mode = mode;
            eid
        };
        let dead = Arc::new(AtomicBool::new(false));
        let death_notify = Arc::new(tokio::sync::Notify::new());
        let sock = dir.path().join("docker.sock");
        let (docker, srv) =
            spawn_unix_docker_with_notify(fake.clone(), sock.clone(), dead, death_notify.clone())
                .await;
        let state = make_worker_state(docker, dir.path().to_path_buf());
        markers::record_container(
            &state.proxied,
            &state.data_dir,
            &earner_name("honeygain", 7),
            Some(&seeded_eid),
        );
        await_op_or_death(
            legacy::migrate_legacy(&state),
            death_notify,
            &format!("legacy mode={mode} fault_at={fault_at}"),
        )
        .await;

        let ops_count = fake.lock().unwrap().ops;
        let fired = fake.lock().unwrap().fault_fired;
        if fault_at > 0 {
            assert!(
                fired,
                "legacy mode={mode} fault_at={fault_at}: fault never fired (ops={ops_count})"
            );
        }

        srv.abort();
        {
            let mut g = fake.lock().unwrap();
            g.fault_at = 0;
            g.fault_mode = 0;
        }
        let dead2 = Arc::new(AtomicBool::new(false));
        let (docker2, srv2) = spawn_unix_docker(fake.clone(), sock, dead2).await;
        let state2 = make_worker_state(docker2, dir.path().to_path_buf());
        let rows = run_four_heartbeats(&state2).await;

        let g = fake.lock().unwrap();
        assert!(
            g.violations.is_empty(),
            "legacy sweep mode={mode} fault_at={fault_at} violations={:?}",
            g.violations
        );
        let running: usize = g
            .containers
            .values()
            .filter(|c| {
                c.labels.get(LABEL_SERVICE).map(String::as_str) == Some("honeygain")
                    && !c.labels.contains_key(LABEL_ROLE)
                    && c.status == "running"
            })
            .count();
        assert!(
            running <= 1,
            "legacy sweep mode={mode} fault_at={fault_at}: never two running copies"
        );
        if running == 0 {
            // 3.x (proxy_tunnel.py:6178-6198) holds the moved copy as for a trip when the old
            // legacy tunnel fails to stop, so it stays stopped with held=true, tripped=true.
            let row = rows
                .iter()
                .find(|r| r["slug"] == "honeygain" && r["proxy_id"] == 7)
                .expect("legacy stopped copy must appear in status");
            let held_for_old_tunnel = row.get("held").and_then(Value::as_bool) == Some(true)
                && row.get("tripped").and_then(Value::as_bool) == Some(true);
            let has_recovery_reason = row
                .get("recovery_skipped")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            assert!(
                held_for_old_tunnel || has_recovery_reason,
                "legacy sweep mode={mode} fault_at={fault_at}: stopped without 3.x trip-hold or reason: {row}"
            );
        }
        // Leftover -moving or -replaced containers must never remain; an unrecorded -next is only
        // allowed when the status row reports recovery_skipped.
        for name in g.by_name.keys() {
            assert!(
                !name.ends_with("-moving") && !name.ends_with(REPLACED_SUFFIX),
                "legacy sweep mode={mode} fault_at={fault_at}: leftover container {name}"
            );
        }
        srv2.abort();
        ops_count
    };

    let baseline_ops = run_once(0, 0).await;
    assert!(
        baseline_ops > 0,
        "legacy baseline must perform mutating Docker ops"
    );
    let mut fired_total = 0u64;
    for mode in 1u8..=4 {
        for fault_at in 1..=baseline_ops {
            let _ = run_once(fault_at, mode).await;
            fired_total += 1;
        }
    }
    eprintln!(
        "crash_sweep_legacy_into_shared_tunnel: baseline_ops={baseline_ops} faults_fired={fired_total}"
    );
}

#[tokio::test]
async fn crash_sweep_replace_older_shared_tunnel_two_copies() {
    let run_once = |fault_at: u64, mode: u8| async move {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
        let vol1 = "c".repeat(64);
        let vol2 = "d".repeat(64);
        let (seeded_e1, seeded_e2) = {
            let mut g = fake.lock().unwrap();
            let tid = g.next_id();
            let e1 = g.next_id();
            let e2 = g.next_id();
            let mut tl = BTreeMap::new();
            tl.insert(LABEL_MANAGED.into(), "true".into());
            tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
            tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
            tl.insert(LABEL_PROXY.into(), "7".into());
            let mut sf = BTreeMap::new();
            sf.insert("kind".into(), "socks5".into());
            sf.insert("proxy_host".into(), "1.2.3.4".into());
            sf.insert("proxy_ip".into(), "1.2.3.4".into());
            sf.insert("proxy_port".into(), "1080".into());
            sf.insert("own_ip".into(), "1.1.1.1".into());
            let sf = with_digest(&sf);
            let tname = shared_tunnel_name(7, None);
            g.by_name.insert(tname.clone(), tid.clone());
            g.containers.insert(
                tid.clone(),
                FakeContainer {
                    id: tid.clone(),
                    name: tname,
                    image: TUNNEL_IMG.into(),
                    status: "running".into(),
                    started_at: "2026-12-23T19:00:00Z".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: tl,
                    host_config: json!({"RestartPolicy": {"Name": "unless-stopped"}}),
                    secret_files: sf,
                    ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                    ..Default::default()
                },
            );
            for (slug, eid, vol) in [
                ("honeygain", e1.clone(), vol1.clone()),
                ("earnapp", e2.clone(), vol2.clone()),
            ] {
                let mut el = BTreeMap::new();
                el.insert(LABEL_MANAGED.into(), "true".into());
                el.insert(LABEL_SERVICE.into(), slug.into());
                el.insert(LABEL_PROXY.into(), "7".into());
                let en = earner_name(slug, 7);
                g.by_name.insert(en.clone(), eid.clone());
                g.containers.insert(
                    eid.clone(),
                    FakeContainer {
                        id: eid,
                        name: en,
                        image: format!("{slug}/{slug}:latest"),
                        status: "running".into(),
                        started_at: "2026-12-23T19:00:01Z".into(),
                        created: "2026-01-01T00:00:00Z".into(),
                        labels: el,
                        host_config: json!({"NetworkMode": format!("container:{tid}")}),
                        mounts: vec![json!({
                            "Type": "volume",
                            "Name": vol,
                            "Destination": "/data"
                        })],
                        ..Default::default()
                    },
                );
            }
            g.data_dir = Some(dir.path().to_path_buf());
            g.initial_earner_ids.insert(e1.clone());
            g.initial_earner_ids.insert(e2.clone());
            g.protected_anon_vols.insert(vol1);
            g.protected_anon_vols.insert(vol2);
            g.fault_at = fault_at;
            g.fault_mode = mode;
            (e1, e2)
        };
        let dead = Arc::new(AtomicBool::new(false));
        let death_notify = Arc::new(tokio::sync::Notify::new());
        let sock = dir.path().join("docker.sock");
        let (docker, srv) =
            spawn_unix_docker_with_notify(fake.clone(), sock.clone(), dead, death_notify.clone())
                .await;
        let state = make_worker_state(docker, dir.path().to_path_buf());
        markers::record_container(
            &state.proxied,
            &state.data_dir,
            &earner_name("honeygain", 7),
            Some(&seeded_e1),
        );
        markers::record_container(
            &state.proxied,
            &state.data_dir,
            &earner_name("earnapp", 7),
            Some(&seeded_e2),
        );
        await_op_or_death(
            status::replace_restarting_tunnels(&state),
            death_notify,
            &format!("replace_older mode={mode} fault_at={fault_at}"),
        )
        .await;

        let ops_count = fake.lock().unwrap().ops;
        let fired = fake.lock().unwrap().fault_fired;
        if fault_at > 0 {
            assert!(
                fired,
                "replace_older mode={mode} fault_at={fault_at}: fault never fired (ops={ops_count})"
            );
        }

        srv.abort();
        {
            let mut g = fake.lock().unwrap();
            g.fault_at = 0;
            g.fault_mode = 0;
        }
        let dead2 = Arc::new(AtomicBool::new(false));
        let (docker2, srv2) = spawn_unix_docker(fake.clone(), sock, dead2).await;
        let state2 = make_worker_state(docker2, dir.path().to_path_buf());
        let rows = run_four_heartbeats(&state2).await;

        let g = fake.lock().unwrap();
        assert!(
            g.violations.is_empty(),
            "replace_older sweep mode={mode} fault_at={fault_at} violations={:?}",
            g.violations
        );
        for slug in ["honeygain", "earnapp"] {
            let running: usize = g
                .containers
                .values()
                .filter(|c| {
                    c.labels.get(LABEL_SERVICE).map(String::as_str) == Some(slug)
                        && !c.labels.contains_key(LABEL_ROLE)
                        && c.status == "running"
                })
                .count();
            assert!(
                running <= 1,
                "replace_older mode={mode} fault_at={fault_at}: {slug} has {running} running copies"
            );
            if running == 0 {
                let row = rows
                    .iter()
                    .find(|r| r["slug"] == slug && r["proxy_id"] == 7)
                    .unwrap_or_else(|| {
                        panic!("replace_older mode={mode} fault_at={fault_at}: {slug} stopped with no status row")
                    });
                let has_reason = row
                    .get("recovery_skipped")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
                    || row.get("held").and_then(Value::as_bool) == Some(true)
                    || row.get("tripped").and_then(Value::as_bool) == Some(true);
                assert!(
                    has_reason,
                    "replace_older mode={mode} fault_at={fault_at}: {slug} stopped without reason: {row}"
                );
            }
        }
        // Leftover -moving or -replaced containers must never remain; an unrecorded -next is only
        // allowed when the status row reports recovery_skipped.
        for name in g.by_name.keys() {
            assert!(
                !name.ends_with("-moving") && !name.ends_with(REPLACED_SUFFIX),
                "legacy sweep mode={mode} fault_at={fault_at}: leftover container {name}"
            );
        }
        srv2.abort();
        ops_count
    };

    let baseline_ops = run_once(0, 0).await;
    assert!(
        baseline_ops > 0,
        "replace_older baseline must perform mutating Docker ops"
    );
    let mut fired_total = 0u64;
    for mode in 1u8..=4 {
        for fault_at in 1..=baseline_ops {
            let _ = run_once(fault_at, mode).await;
            fired_total += 1;
        }
    }
    eprintln!(
        "crash_sweep_replace_older_shared_tunnel_two_copies: baseline_ops={baseline_ops} faults_fired={fired_total}"
    );
}

#[tokio::test]
async fn crash_sweep_settings_change_in_place() {
    let run_once = |fault_at: u64, mode: u8| async move {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
        let dead = Arc::new(AtomicBool::new(false));
        let death_notify = Arc::new(tokio::sync::Notify::new());
        let sock = dir.path().join("docker.sock");
        let (docker, srv) = spawn_unix_docker_with_notify(
            fake.clone(),
            sock.clone(),
            dead.clone(),
            death_notify.clone(),
        )
        .await;
        let state = make_worker_state(docker, dir.path().to_path_buf());
        let app = build_worker_router_with_state(state.clone());

        let (st, b) = send(
            &app,
            Method::POST,
            "/api/proxied/honeygain/7/deploy",
            Some(json!({
                "earner": {"image": "honeygain/honeygain:latest"},
                "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
                "acknowledged": ["account_risk"]
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{b}");
        let e1 = b["container_id"].as_str().unwrap().to_owned();
        let anon_vol = "e".repeat(64);
        {
            let mut g = fake.lock().unwrap();
            g.data_dir = Some(dir.path().to_path_buf());
            g.initial_earner_ids.insert(e1.clone());
            g.protected_anon_vols.insert(anon_vol.clone());
            g.containers.get_mut(&e1).unwrap().mounts.push(json!({
                "Type": "volume",
                "Name": anon_vol,
                "Destination": "/data"
            }));
            g.ops = 0;
            g.fault_at = fault_at;
            g.fault_mode = mode;
            g.fault_fired = false;
        }
        let mut baseline_res = None;
        await_op_or_death(
            async {
                baseline_res = Some(
                    send(
                        &app,
                        Method::POST,
                        "/api/proxied/honeygain/7/start",
                        Some(json!({
                            "proxy": {"kind": "socks5", "host": "5.5.5.5", "port": 1080}
                        })),
                    )
                    .await,
                );
            },
            death_notify,
            &format!("settings_in_place mode={mode} fault_at={fault_at}"),
        )
        .await;
        if fault_at == 0 {
            let (st, b) = baseline_res.as_ref().unwrap();
            assert_eq!(
                *st,
                StatusCode::OK,
                "settings_in_place baseline failed: {b}"
            );
        }

        let ops_count = fake.lock().unwrap().ops;
        let fired = fake.lock().unwrap().fault_fired;
        if fault_at > 0 {
            assert!(
                fired,
                "settings_in_place mode={mode} fault_at={fault_at}: fault never fired (ops={ops_count})"
            );
        }

        srv.abort();
        {
            let mut g = fake.lock().unwrap();
            g.fault_at = 0;
            g.fault_mode = 0;
        }
        let dead2 = Arc::new(AtomicBool::new(false));
        let (docker2, srv2) = spawn_unix_docker(fake.clone(), sock, dead2).await;
        let state2 = make_worker_state(docker2, dir.path().to_path_buf());
        let _rows = run_four_heartbeats(&state2).await;

        let g = fake.lock().unwrap();
        assert!(
            g.violations.is_empty(),
            "settings_in_place sweep mode={mode} fault_at={fault_at} violations={:?}",
            g.violations
        );
        let running: usize = g
            .containers
            .values()
            .filter(|c| {
                c.labels.get(LABEL_SERVICE).map(String::as_str) == Some("honeygain")
                    && !c.labels.contains_key(LABEL_ROLE)
                    && c.status == "running"
            })
            .count();
        assert_eq!(
            running, 1,
            "settings_in_place mode={mode} fault_at={fault_at}: earner must recover to running"
        );
        assert!(
            !g.volumes_deleted.contains(&anon_vol),
            "settings_in_place mode={mode} fault_at={fault_at}: unnamed volume must never be deleted"
        );
        for name in g.by_name.keys() {
            assert!(
                !name.ends_with(STAGED_SUFFIX)
                    && !name.ends_with("-moving")
                    && !name.ends_with(REPLACED_SUFFIX),
                "settings_in_place mode={mode} fault_at={fault_at}: leftover container {name}"
            );
        }
        assert!(
            !markers::held(&state2.proxied, dir.path())
                .unwrap_or_default()
                .contains("cashpilot-honeygain-p7"),
            "settings_in_place mode={mode} fault_at={fault_at}: unexpected permanent hold"
        );
        let tid = g
            .by_name
            .get(&shared_tunnel_name(7, None))
            .expect("shared tunnel must exist after settings_in_place");
        let proxy_ip = g.containers[tid]
            .secret_files
            .get("proxy_ip")
            .map(String::as_str);
        assert!(
            matches!(proxy_ip, Some("5.5.5.5") | Some("1.2.3.4")),
            "settings_in_place mode={mode} fault_at={fault_at}: unexpected proxy_ip={proxy_ip:?}"
        );
        if baseline_res
            .as_ref()
            .is_some_and(|(st, _)| *st == StatusCode::OK)
        {
            assert_eq!(
                proxy_ip,
                Some("5.5.5.5"),
                "settings_in_place mode={mode} fault_at={fault_at}: 200 OK must use new proxy 5.5.5.5"
            );
        }
        srv2.abort();
        ops_count
    };

    let baseline_ops = run_once(0, 0).await;
    assert!(
        baseline_ops > 0,
        "settings_in_place baseline must perform mutating Docker ops"
    );
    let mut fired_total = 0u64;
    for mode in 1u8..=4 {
        for fault_at in 1..=baseline_ops {
            let _ = run_once(fault_at, mode).await;
            fired_total += 1;
        }
    }
    eprintln!(
        "crash_sweep_settings_change_in_place: baseline_ops={baseline_ops} faults_fired={fired_total}"
    );
}

#[tokio::test]
async fn crash_sweep_isolated_copy() {
    let run_once = |fault_at: u64, mode: u8| async move {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDockerUnix::default()));
        let dead = Arc::new(AtomicBool::new(false));
        let death_notify = Arc::new(tokio::sync::Notify::new());
        let sock = dir.path().join("docker.sock");
        let (docker, srv) =
            spawn_unix_docker_with_notify(fake.clone(), sock.clone(), dead, death_notify.clone())
                .await;
        let state = make_worker_state(docker, dir.path().to_path_buf());
        let app = build_worker_router_with_state(state.clone());
        let myst_docker = &state.catalog.get("mysterium").unwrap().data()["docker"];
        let myst_img = myst_docker["image"].as_str().unwrap().to_owned();
        let myst_cmd = myst_docker["command"].as_str().unwrap().to_owned();

        {
            let mut g = fake.lock().unwrap();
            g.data_dir = Some(dir.path().to_path_buf());
            g.fault_at = fault_at;
            g.fault_mode = mode;
            g.fault_fired = false;
        }
        let mut baseline_res = None;
        await_op_or_death(
            async {
                baseline_res = Some(
                    send(
                        &app,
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
                    )
                    .await,
                );
            },
            death_notify,
            &format!("isolated mode={mode} fault_at={fault_at}"),
        )
        .await;
        if fault_at == 0 {
            let (st, b) = baseline_res.unwrap();
            assert_eq!(st, StatusCode::OK, "isolated baseline failed: {b}");
        }

        let ops_count = fake.lock().unwrap().ops;
        let fired = fake.lock().unwrap().fault_fired;
        if fault_at > 0 {
            assert!(
                fired,
                "isolated mode={mode} fault_at={fault_at}: fault never fired (ops={ops_count})"
            );
        }

        srv.abort();
        {
            let mut g = fake.lock().unwrap();
            g.fault_at = 0;
            g.fault_mode = 0;
        }
        let dead2 = Arc::new(AtomicBool::new(false));
        let (docker2, srv2) = spawn_unix_docker(fake.clone(), sock, dead2).await;
        let mut state2 = WorkerState::new(
            WorkerAuthConfig {
                worker_key: Some(Secret::new(TOK)),
                fleet_key: None,
                key_pending: false,
                worker_name: "worker-crash".to_owned(),
                worker_url: "http://127.0.0.1:8081".to_owned(),
            },
            docker2,
        );
        state2.data_dir = dir.path().to_path_buf();
        state2.version = "3.9.0".to_owned();
        state2.isolation_env = "off".to_owned();
        state2.proxied.ready_timeout = Duration::from_millis(200);
        state2.proxied.ready_poll_interval = Duration::from_millis(15);
        state2.proxied.staged_stale_seconds = 0;
        state2.proxied.tunnel_image_override = Some(TUNNEL_IMG.into());
        *state2.proxied.egress_ip_override.lock().unwrap() = Some(Some("1.1.1.1".into()));
        let state2 = Arc::new(state2);
        let rows = run_four_heartbeats(&state2).await;

        let g = fake.lock().unwrap();
        assert!(
            g.violations.is_empty(),
            "isolated sweep mode={mode} fault_at={fault_at} violations={:?}",
            g.violations
        );
        let running: usize = g
            .containers
            .values()
            .filter(|c| {
                c.labels.get(LABEL_SERVICE).map(String::as_str) == Some("mysterium")
                    && !c.labels.contains_key(LABEL_ROLE)
                    && c.status == "running"
            })
            .count();
        assert!(
            running <= 1,
            "isolated mode={mode} fault_at={fault_at}: never two running copies"
        );
        if running == 0 {
            let leftover_earners: Vec<_> = g
                .containers
                .values()
                .filter(|c| {
                    c.labels.get(LABEL_SERVICE).map(String::as_str) == Some("mysterium")
                        && !c.labels.contains_key(LABEL_ROLE)
                })
                .collect();
            if !leftover_earners.is_empty() {
                let row = rows
                    .iter()
                    .find(|r| r["slug"] == "mysterium" && r["proxy_id"] == 9)
                    .expect("leftover isolated earner must appear in status");
                assert!(
                    row.get("recovery_skipped")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty()),
                    "isolated mode={mode} fault_at={fault_at}: leftover stopped earner must have recovery_skipped reason (no wrong permanent hold): {row}"
                );
            }
        }
        for name in g.by_name.keys() {
            assert!(
                !name.ends_with(STAGED_SUFFIX)
                    && !name.ends_with("-moving")
                    && !name.ends_with(REPLACED_SUFFIX),
                "isolated mode={mode} fault_at={fault_at}: leftover container {name}"
            );
        }
        // Never an orphan gate container or orphan gate network after recovery.
        let live_gate_tags: HashSet<&str> = g
            .containers
            .values()
            .filter_map(|c| c.labels.get(LABEL_GATE).map(String::as_str))
            .collect();
        for c in g.containers.values() {
            if let Some(tag) = c.labels.get(LABEL_GATE_OF) {
                assert!(
                    live_gate_tags.contains(tag.as_str()),
                    "isolated mode={mode} fault_at={fault_at}: orphan gate container {} (tag={tag})",
                    c.name
                );
            }
        }
        for (net_name, net_val) in &g.networks {
            if let Some(tag) = net_val
                .pointer(&format!("/Labels/{LABEL_GATE_OF}"))
                .and_then(Value::as_str)
            {
                assert!(
                    live_gate_tags.contains(tag),
                    "isolated mode={mode} fault_at={fault_at}: orphan gate network {net_name} (tag={tag})"
                );
            }
        }
        // Leftover -moving or -replaced containers must never remain; an unrecorded -next is only
        // allowed when the status row reports recovery_skipped.
        for name in g.by_name.keys() {
            assert!(
                !name.ends_with("-moving") && !name.ends_with(REPLACED_SUFFIX),
                "legacy sweep mode={mode} fault_at={fault_at}: leftover container {name}"
            );
        }
        srv2.abort();
        ops_count
    };

    let baseline_ops = run_once(0, 0).await;
    assert!(
        baseline_ops > 0,
        "isolated baseline must perform mutating Docker ops"
    );
    let mut fired_total = 0u64;
    for mode in 1u8..=4 {
        for fault_at in 1..=baseline_ops {
            let _ = run_once(fault_at, mode).await;
            fired_total += 1;
        }
    }
    eprintln!("crash_sweep_isolated_copy: baseline_ops={baseline_ops} faults_fired={fired_total}");
}
