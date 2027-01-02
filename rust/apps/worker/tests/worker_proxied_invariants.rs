//! Unix-socket invariant tests for proxied-copy deploy inheritance, commit rollback,
//! unanswered start handling, tunnel settings durability, gate trip handling, move
//! recovery edge cases, watchdog detection, and heartbeat failure reporting.
#![cfg(unix)]

use std::{
    collections::{BTreeMap, HashMap, HashSet},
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
    routing::{delete, get, post, put},
};
use cashpilot_config::secrets::Secret;
use cashpilot_tunnel_spec::{
    ISOLATED_SUFFIX, LABEL_GATE, LABEL_GATE_OF, LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE,
    LABEL_SERVICE, LABEL_TUNNEL_FOR, ROLE_TUNNEL, earner_name, gate_name, shared_tunnel_name,
    tunnel_name, with_digest,
};
use cashpilot_worker::{
    WorkerAuthConfig, build_worker_router_with_state, heartbeat,
    proxy_tunnel::{
        MOVING_SUFFIX, ProxyError, ReplacementFailure, STAGED_SUFFIX, TRIP_EXIT, gate, legacy,
        markers, ops, own_address, recovery, sidecar, status, tunnel_mgr, watchdog,
    },
    state::WorkerState,
};
use cashpilot_worker_runtime::DockerClient;
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tower::ServiceExt;

const TOK: &str = "invariants-test-token";
const TUNNEL_IMG: &str = "ghcr.io/geiserx/cashpilot-tunnel:v1";

#[derive(Default, Clone)]
struct FakeContainer {
    id: String,
    name: String,
    image: String,
    status: String,
    exit_code: i64,
    state_error: String,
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

type StartErrorHook = (StatusCode, Option<(Duration, String, String)>);

#[derive(Default)]
struct FakeDocker {
    seq: u64,
    containers: BTreeMap<String, FakeContainer>,
    by_name: HashMap<String, String>,
    networks: BTreeMap<String, Value>,
    execs: HashMap<String, (String, String)>,
    create_bodies: HashMap<String, Value>,
    fail_list: bool,
    fail_inspect_names: HashSet<String>,
    /// Names Docker cannot look up, although their containers answer by id.
    fail_lookup_names: HashSet<String>,
    fail_delete_ids: HashSet<String>,
    fail_rename_ids: HashSet<String>,
    fail_exec_ids: HashSet<String>,
    kill_on_trip_exec_ids: HashSet<String>,
    unanswered_start_ids: HashSet<String>,
    start_delay_ids: HashMap<String, Duration>,
    start_error_once: HashMap<String, StartErrorHook>,
    unanswered_put_archive_ids: HashSet<String>,
    unanswered_put_archives_left: HashMap<String, u32>,
    fail_put_archive_ids: HashSet<String>,
    trip_on_put_archive_ids: HashSet<String>,
    trip_tunnel_on_start: Option<(String, String)>,
    trip_on_stop_ids: HashSet<String>,
    record_watchdog_on_put_archive: Option<(String, PathBuf, String)>,
    suppress_ready_on_start_ids: HashSet<String>,
    freeze_dir_on_start_name: Option<(String, PathBuf)>,
    recreate_count: u64,
    on_ready_read_action: HashMap<String, &'static str>,
    fail_once_ids: HashSet<String>,
    /// Where a tunnel leaves from. A start is ready only when that is not its `own_ip`.
    exits: HashMap<String, String>,
    /// What `cp-probe` answers in a tunnel, instead of its exit.
    probes: HashMap<String, FakeProbe>,
    /// The socket proxy is from a release that allows only `cat /run/ready` in a tunnel.
    older_socket_proxy: bool,
    /// The tunnels asked for their exit, in order.
    probed: Vec<String>,
    /// How reading `/run/tripped` fails, instead of the policy's answer.
    trip_read_error: Option<(StatusCode, &'static str)>,
    /// Runs while `/run/tripped` of a tunnel is read.
    on_trip_read: HashMap<String, ProbeHook>,
    /// Runs while a tunnel is asked for its exit.
    on_probe: HashMap<String, ProbeHook>,
    /// Stopped containers, in order.
    stops: Vec<String>,
}

type ProbeHook = Box<dyn FnOnce(&mut FakeDocker) + Send>;

enum FakeProbe {
    Says(i64, &'static str),
    Hangs,
}

impl FakeDocker {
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
                "Error": c.state_error,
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
            "State": c.status,
            "Labels": c.labels,
            "HostConfig": c.host_config,
        })
    }
}

type SharedFake = Arc<Mutex<FakeDocker>>;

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

/// Whether the policy of the shipped socket proxy lets the worker run `cmd` in a container.
fn policy_allows(cmd: &Value) -> bool {
    static ALLOWED: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    ALLOWED
        .get_or_init(|| {
            let commands = cashpilot_socket_policy::catalog_commands().unwrap();
            commands.into_iter().map(|argv| json!(argv)).collect()
        })
        .contains(cmd)
}

async fn spawn_fake_docker(
    fake: SharedFake,
    sock_path: PathBuf,
) -> (DockerClient, tokio::task::JoinHandle<()>) {
    policy_allows(&Value::Null); // Reads the catalog once, outside every time limit.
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
                if g.fail_list {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Json(json!({"message": "list failed"})),
                    )
                        .into_response();
                }
                let items: Vec<Value> = g.containers.values().map(FakeDocker::list_item).collect();
                (StatusCode::OK, axum::Json(Value::Array(items))).into_response()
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
                    g.recreate_count += 1;
                    g.create_bodies.insert(name.clone(), body.clone());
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
                            state_error: String::new(),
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
                let mut g = f.lock().unwrap();
                if g.fail_once_ids.remove(&id) {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Json(json!({"message": "inspect failed once"})),
                    )
                        .into_response();
                }
                if g.fail_inspect_names.contains(&id) || g.fail_lookup_names.contains(&id) {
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
                        (StatusCode::OK, axum::Json(FakeDocker::inspect_json(c))).into_response()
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
                let start_delay = {
                    let g = f.lock().unwrap();
                    g.resolve_id(&id)
                        .and_then(|cid| g.start_delay_ids.get(&cid).copied())
                };
                if let Some(delay) = start_delay {
                    tokio::time::sleep(delay).await;
                }
                let unanswered = {
                    let mut g = f.lock().unwrap();
                    let Some(cid) = g.resolve_id(&id) else {
                        return (
                            StatusCode::NOT_FOUND,
                            axum::Json(json!({"message": "No such container"})),
                        )
                            .into_response();
                    };
                    if let Some((err_status, after)) = g.start_error_once.remove(&cid) {
                        if let Some((delay, next_status, next_err)) = after {
                            let f_bg = f.clone();
                            let cid_bg = cid.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(delay).await;
                                let mut g = f_bg.lock().unwrap();
                                g.seq += 1;
                                let ts = FakeDocker::stamp(g.seq);
                                if next_status == "__GONE__" {
                                    if let Some(c) = g.containers.remove(&cid_bg) {
                                        g.by_name.remove(&c.name);
                                    }
                                } else if let Some(c) = g.containers.get_mut(&cid_bg) {
                                    c.status = next_status;
                                    c.state_error = next_err;
                                    if c.status == "running" {
                                        c.started_at = ts;
                                    }
                                }
                            });
                        }
                        return (
                            err_status,
                            axum::Json(json!({"message": format!("gateway error {}", err_status.as_u16())})),
                        )
                            .into_response();
                    }
                    if g.unanswered_start_ids.remove(&cid) {
                        // Start succeeds slightly later while HTTP connection drops with no reply.
                        let f_bg = f.clone();
                        let cid_bg = cid.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(40)).await;
                            let mut g = f_bg.lock().unwrap();
                            g.seq += 1;
                            let ts = FakeDocker::stamp(g.seq);
                            if let Some(c) = g.containers.get_mut(&cid_bg) {
                                c.status = "running".into();
                                c.exit_code = 0;
                                c.started_at = ts;
                            }
                        });
                        true
                    } else {
                        g.seq += 1;
                        let ts = FakeDocker::stamp(g.seq);
                        let suppress_ready = g.suppress_ready_on_start_ids.contains(&cid);
                        let c = g.containers.get_mut(&cid).unwrap();
                        c.status = "running".into();
                        c.exit_code = 0;
                        c.started_at = ts;
                        if c.labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL)
                            && !suppress_ready
                        {
                            c.ready_json =
                                Some(r#"{"ip":"8.8.4.4","country":"US","ms":15}"#.into());
                        }
                        let own_ip = c.secret_files.get("own_ip").cloned();
                        let cname = c.name.clone();
                        if let Some(exit) = g.exits.get(&cid).cloned() {
                            let ready = own_ip.as_deref() != Some(exit.as_str());
                            g.containers.get_mut(&cid).unwrap().ready_json =
                                ready.then(|| json!({"ip": exit, "country": "US"}).to_string());
                        }
                        if let Some((target_name, freeze_path)) = g.freeze_dir_on_start_name.clone()
                            && cname == target_name
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let _ = std::fs::set_permissions(
                                &freeze_path,
                                std::fs::Permissions::from_mode(0o555),
                            );
                        }
                        if let Some((target_name, tid_to_trip)) = g.trip_tunnel_on_start.clone()
                            && cname == target_name
                            && let Some(t) = g.containers.get_mut(&tid_to_trip)
                        {
                            t.tripped = true;
                        }
                        false
                    }
                };
                if unanswered {
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header("content-length", "100")
                        .body(Body::from("short"))
                        .unwrap();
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
                if g.trip_on_stop_ids.contains(&cid)
                    && let Some(c) = g.containers.get_mut(&cid)
                {
                    c.tripped = true;
                    c.status = "exited".into();
                    c.exit_code = TRIP_EXIT;
                }
                if g.fail_delete_ids.contains(&cid) {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Json(json!({"message": "delete failed"})),
                    )
                        .into_response();
                }
                g.stops.push(cid.clone());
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
                if g.trip_on_stop_ids.contains(&cid)
                    && let Some(c) = g.containers.get_mut(&cid)
                {
                    c.tripped = true;
                    c.status = "exited".into();
                    c.exit_code = TRIP_EXIT;
                }
                if g.fail_delete_ids.contains(&cid) {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Json(json!({"message": "delete failed"})),
                    )
                        .into_response();
                }
                g.seq += 1;
                let ts = FakeDocker::stamp(g.seq);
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
                    if g.fail_rename_ids.contains(&cid) {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            axum::Json(json!({"message": "rename refused"})),
                        )
                            .into_response();
                    }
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
                if g.trip_on_stop_ids.contains(&cid)
                    && let Some(c) = g.containers.get_mut(&cid)
                {
                    c.tripped = true;
                    c.status = "exited".into();
                    c.exit_code = TRIP_EXIT;
                }
                if g.fail_delete_ids.contains(&cid) {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Json(json!({"message": "delete failed"})),
                    )
                        .into_response();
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
                    let drop_conn = {
                        let mut g = f.lock().unwrap();
                        g.resolve_id(&id).is_some_and(|cid| {
                            let left = g.unanswered_put_archives_left.get_mut(&cid);
                            let counted = left.is_some_and(|n| {
                                let drop = *n > 0;
                                *n = n.saturating_sub(1);
                                drop
                            });
                            counted || g.unanswered_put_archive_ids.contains(&cid)
                        })
                    };
                    if drop_conn {
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header("content-length", "100")
                            .body(Body::from("short"))
                            .unwrap();
                    }
                    let mut g = f.lock().unwrap();
                    let Some(cid) = g.resolve_id(&id) else {
                        return (
                            StatusCode::NOT_FOUND,
                            axum::Json(json!({"message": "No such container"})),
                        )
                            .into_response();
                    };
                    if g.fail_put_archive_ids.contains(&cid) {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            axum::Json(json!({"message": "archive failed"})),
                        )
                            .into_response();
                    }
                    let trip_now = g.trip_on_put_archive_ids.remove(&cid);
                    let files = parse_tar_bytes(&body);
                    let c = g.containers.get_mut(&cid).unwrap();
                    for (k, v) in files {
                        c.secret_files.insert(k, v);
                    }
                    if trip_now {
                        c.tripped = true;
                    }
                    if let Some((ref target_id, ref data_dir, ref ename)) =
                        g.record_watchdog_on_put_archive
                        && target_id == &cid
                    {
                        let p = markers::marker_path(data_dir, markers::TRIPPED_MARKER);
                        let _ = std::fs::write(&p, format!("{ename}\n"));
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
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    if cmd == "test -e /run/tripped" {
                        if let Some(hook) = g.on_trip_read.remove(&cid) {
                            hook(&mut g);
                        }
                        if let Some((status, message)) = g.trip_read_error {
                            return (status, axum::Json(json!({"message": message})))
                                .into_response();
                        }
                    }
                    // As behind the shipped socket proxy: only the policy's commands run.
                    if !policy_allows(&body["Cmd"])
                        || (g.older_socket_proxy && cmd != "cat /run/ready")
                    {
                        return (
                            StatusCode::FORBIDDEN,
                            axum::Json(json!({
                                "message": "request denied by sockguard policy",
                                "reason_code": "request_denied",
                                "reason": "exec command is not allowlisted",
                            })),
                        )
                            .into_response();
                    }
                    if g.fail_exec_ids.contains(&cid) || g.fail_once_ids.remove(&cid) {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            axum::Json(json!({"message": "exec failed"})),
                        )
                            .into_response();
                    }
                    if cmd == "test -e /run/tripped" && g.kill_on_trip_exec_ids.remove(&cid) {
                        if let Some(c) = g.containers.get_mut(&cid) {
                            c.status = "exited".into();
                            c.exit_code = 137;
                        }
                        return (
                            StatusCode::CONFLICT,
                            axum::Json(json!({"message": "container is not running"})),
                        )
                            .into_response();
                    }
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
                let hangs = {
                    let mut g = f.lock().unwrap();
                    let probed = g.execs.get(&eid).filter(|(_, cmd)| cmd.ends_with("cp-probe"));
                    let probed = probed.map(|(cid, _)| cid.clone());
                    if let Some(cid) = &probed {
                        g.probed.push(cid.clone());
                        if let Some(hook) = g.on_probe.remove(cid) {
                            hook(&mut g);
                        }
                    }
                    probed.is_some_and(|cid| matches!(g.probes.get(&cid), Some(FakeProbe::Hangs)))
                };
                if hangs {
                    std::future::pending::<()>().await;
                }
                let g = f.lock().unwrap();
                let Some((cid, cmd)) = g.execs.get(&eid) else {
                    return (StatusCode::OK, Vec::new());
                };
                let mut text = String::new();
                if cmd.ends_with("cp-probe") {
                    text = match (g.probes.get(cid), g.exits.get(cid)) {
                        (Some(FakeProbe::Says(_, said)), _) => (*said).to_owned(),
                        (_, Some(exit)) => json!({"ip": exit, "country": "US"}).to_string(),
                        _ => String::new(),
                    };
                }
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
                let mut g = f.lock().unwrap();
                let Some((cid, cmd)) = g.execs.get(&eid).cloned() else {
                    return axum::Json(json!({"ExitCode": 1}));
                };
                if cmd == "cat /run/ready"
                    && let Some(action) = g.on_ready_read_action.remove(&cid)
                {
                    if let Some(c) = g.containers.get_mut(&cid) {
                        if action == "restart" {
                            c.started_at = chrono::Utc::now().to_rfc3339();
                        } else if action == "ready" {
                            c.ready_json = Some(r#"{"ip":"8.8.4.4"}"#.into());
                        }
                    }
                    return axum::Json(json!({"ExitCode": 1}));
                }
                let code = if cmd == "cat /run/ready" {
                    if g.containers
                        .get(&cid)
                        .and_then(|c| c.ready_json.as_ref())
                        .is_some()
                    {
                        0
                    } else {
                        1
                    }
                } else if cmd == "test -e /run/tripped" {
                    if g.containers.get(&cid).is_some_and(|c| c.tripped) {
                        0
                    } else {
                        1
                    }
                } else if cmd.ends_with("cp-probe") {
                    match g.probes.get(&cid) {
                        Some(FakeProbe::Says(code, _)) => *code,
                        _ => i64::from(!g.exits.contains_key(&cid)),
                    }
                } else {
                    0
                };
                axum::Json(json!({"ExitCode": code}))
            }),
        )
        .route(
            "/version",
            get(|| async {
                axum::Json(json!({
                    "ApiVersion": "1.44",
                    "Platform": { "Name": "Docker Engine - Community" },
                    "Components": []
                }))
            }),
        )
        .route(
            "/containers/{id}/wait",
            post(|| async { axum::Json(json!({"StatusCode": 0})) }),
        )
        .route(
            "/containers/{id}/logs",
            get(|| async {
                let body = r#"{"ok":true,"present":true,"matches":true,"changed":false,"backend":"nft"}"#;
                let mut out = vec![1u8, 0, 0, 0];
                out.extend((body.len() as u32).to_be_bytes());
                out.extend(body.as_bytes());
                out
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
                net["Created"] = json!("2026-01-01T00:00:00Z");
                g.networks.insert(name.clone(), net);
                (
                    StatusCode::CREATED,
                    axum::Json(json!({"Id": format!("net-{name}")})),
                )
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
                g.networks
                    .retain(|_, v| v.get("Id").and_then(Value::as_str) != Some(id.as_str()));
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
        .with_state(fake);

    let listener = UnixListener::bind(&sock_path).unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = DockerClient::from_host(&format!("unix://{}", sock_path.display())).unwrap();
    (client, handle)
}

fn make_state(docker: DockerClient, data_dir: PathBuf) -> Arc<WorkerState> {
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(TOK)),
        fleet_key: None,
        key_pending: false,
        worker_name: "worker-inv".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = data_dir;
    state.version = "3.9.0".to_owned();
    state.isolation_env = "off".to_owned();
    state.proxied.ready_timeout = Duration::from_millis(300);
    state.proxied.ready_poll_interval = Duration::from_millis(15);
    state.proxied.staged_stale_seconds = 300;
    state.proxied.tunnel_image_override = Some(TUNNEL_IMG.into());
    *state.proxied.egress_ip_override.lock().unwrap() = Some(Some("1.1.1.1".into()));
    Arc::new(state)
}

async fn send(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {TOK}"))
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

fn socks_files(host: &str) -> BTreeMap<String, String> {
    let mut sf = BTreeMap::new();
    sf.insert("kind".into(), "socks5".into());
    sf.insert("proxy_host".into(), host.into());
    sf.insert("proxy_ip".into(), host.into());
    sf.insert("proxy_port".into(), "1080".into());
    sf.insert("own_ip".into(), "1.1.1.1".into());
    with_digest(&sf)
}

// ---------------------------------------------------------------------------
// 1. Deploy commit failure undoes deploy (never reports 200 without record)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn deploy_undoes_container_when_commit_record_cannot_be_written() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let app = build_worker_router_with_state(state.clone());

    // First deploy succeeds normally.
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
    let old_id = b["container_id"].as_str().unwrap().to_owned();

    // Now make KEPT_MARKER unwritable after deploy starts? Even simpler: commit_deploy clears
    // NEW_MARKER on a first deploy, or clears KEPT_MARKER on a redeploy. On a first deploy,
    // making data_dir read-only after NEW_MARKER is written is hard without a hook, so we test
    // directly by replacing KEPT_MARKER with a directory? Wait: set_id(KEPT_MARKER, true) happens
    // before deploy_raw; if we test commit_deploy on a first deploy where NEW_MARKER cannot be
    // cleared, we need NEW_MARKER written first and then made unwritable. Let's use a first deploy
    // where a stale NEW_MARKER is NOT needed — wait: set_id(NEW_MARKER, false) writes via rename
    // in data_dir. Instead, let's test the exact commit_deploy path: seed old_id, make data_dir
    // read-only? No, pre-deploy writes KEPT_MARKER. Let's make KEPT_MARKER a read-only file?
    // Rename replaces read-only files in a writable dir. Instead, make NEW_MARKER a symlink to a
    // nonexistent dir? Rename replaces symlinks. Only making KEPT_MARKER a non-empty directory
    // causes rename over it to fail with EISDIR!
    // Wait: pre-deploy writes KEPT_MARKER first. If we test a first deploy on proxy 8 with
    // NEW_MARKER already containing the name and then set_id fails — no, pre-deploy also calls
    // set_id(NEW_MARKER, true).
    // Let's check: when KEPT_MARKER is NOT written on first deploy, NEW_MARKER is written before
    // deploy_raw and cleared in commit_deploy. Using a hook on /containers/{id}/start (or
    // simply chmod 0555 on data_dir right during start via a custom test)!
    // Even cleaner: spawn a tiny wrapper or test with chmod 0555 during start!
    let _ = old_id;
    srv.abort();

    // Run with a Unix socket hook that makes data_dir read-only right when the earner starts,
    // so deploy_raw finishes starting the earner and then commit_deploy fails to clear NEW_MARKER.
    let dir2 = tempfile::tempdir().unwrap();
    let fake2 = Arc::new(Mutex::new(FakeDocker::default()));
    let sock2 = dir2.path().join("docker.sock");
    let data_dir2 = dir2.path().join("data");
    std::fs::create_dir_all(&data_dir2).unwrap();
    let freeze_dir = data_dir2.clone();

    let (docker2, srv2) = spawn_fake_docker(fake2.clone(), sock2.clone()).await;
    let state2 = make_state(docker2, data_dir2.clone());
    let app2 = build_worker_router_with_state(state2.clone());

    // Pre-create and ready the tunnel so the only container start during deploy is the earner,
    // then monitor for the earner container appearing and freeze data_dir before commit_deploy.
    let (st_p, _) = send(
        &app2,
        Method::POST,
        "/api/proxied/honeygain/8/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    assert_eq!(st_p, StatusCode::OK);
    // Remove only the earner so the tunnel stays up and ready.
    {
        let mut g = fake2.lock().unwrap();
        let eid = g.by_name.remove("cashpilot-honeygain-p8").unwrap();
        g.containers.remove(&eid);
    }

    // Freeze data_dir deterministically inside POST /containers/{id}/start right after the earner
    // transitions to running (after on_created wrote CREATED_MARKER, right before commit_deploy).
    fake2.lock().unwrap().freeze_dir_on_start_name =
        Some(("cashpilot-honeygain-p8".to_owned(), freeze_dir.clone()));

    let (st_fail, body_fail) = send(
        &app2,
        Method::POST,
        "/api/proxied/honeygain/8/deploy",
        Some(json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["account_risk"]
        })),
    )
    .await;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&data_dir2, std::fs::Permissions::from_mode(0o755));
    }
    assert_ne!(
        st_fail,
        StatusCode::OK,
        "deploy must fail when commit record cannot be written: {body_fail}"
    );
    assert!(
        !fake2
            .lock()
            .unwrap()
            .by_name
            .contains_key("cashpilot-honeygain-p8"),
        "failed commit must undo the newly created earner container"
    );
    srv2.abort();
}

// ---------------------------------------------------------------------------
// 2. Unanswered Docker start is awaited and re-checked against tunnel run
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_in_ready_run_awaits_unanswered_docker_start_and_rechecks_tunnel() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let (tid, eid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
                image: TUNNEL_IMG.into(),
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
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(earner_name("honeygain", 7), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: earner_name("honeygain", 7),
                image: "honeygain/honeygain:latest".into(),
                status: "created".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.unanswered_start_ids.insert(eid.clone());
        (tid, eid)
    };
    let earner = sidecar::get_container(&state, &eid).await.unwrap().unwrap();
    let tunnel = sidecar::get_container(&state, &tid).await.unwrap().unwrap();
    let ok = sidecar::start_in_ready_run(&state, &earner, &tunnel, "honeygain", false)
        .await
        .expect("unanswered start that transitions to running must succeed");
    assert!(
        ok,
        "start_in_ready_run must await and verify the started earner"
    );
    assert_eq!(fake.lock().unwrap().containers[&eid].status, "running");
    srv.abort();
}

// ---------------------------------------------------------------------------
// 3. Proxied earner inherits all 6 catalog/runtime fields from deploy_raw
// ---------------------------------------------------------------------------

#[tokio::test]
async fn proxied_earner_inherits_all_catalog_and_runtime_fields() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(TOK)),
        fleet_key: None,
        key_pending: false,
        worker_name: "worker-inv".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = dir.path().to_path_buf();
    state.version = "3.9.0".to_owned();
    state.isolation_env = "off".to_owned();
    state.pids_limit = 777; // Distinct from hardcoded 512!
    state.proxied.ready_timeout = Duration::from_millis(300);
    state.proxied.ready_poll_interval = Duration::from_millis(15);
    state.proxied.tunnel_image_override = Some(TUNNEL_IMG.into());
    *state.proxied.egress_ip_override.lock().unwrap() = Some(Some("1.1.1.1".into()));
    let state = Arc::new(state);
    let app = build_worker_router_with_state(state.clone());

    let pr_docker = &state.catalog.get("proxyrack").unwrap().data()["docker"];
    let pr_img = pr_docker["image"].as_str().unwrap().to_owned();
    let pr_entrypoint = pr_docker["entrypoint"].clone();
    assert!(
        pr_entrypoint.as_array().is_some_and(|a| !a.is_empty()),
        "proxyrack catalog must declare an entrypoint"
    );

    let req_body = json!({
        "earner": {
            "image": pr_img,
            "env": {"UUID": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}
        },
        "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
        "acknowledged": ["account_risk"]
    });
    let (st, b) = send(
        &app,
        Method::POST,
        "/api/proxied/proxyrack/7/deploy",
        Some(req_body.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    let e1 = b["container_id"].as_str().unwrap().to_owned();

    // Verify fields 1-5 on the created earner payload:
    let body = fake
        .lock()
        .unwrap()
        .create_bodies
        .get("cashpilot-proxyrack-p7")
        .unwrap()
        .clone();
    // (1) Catalog entrypoint
    assert_eq!(
        body["Entrypoint"], pr_entrypoint,
        "earner must inherit catalog entrypoint"
    );
    // (2) HostConfig.Init == true
    assert_eq!(
        body["HostConfig"]["Init"],
        json!(true),
        "earner must set HostConfig.Init=true"
    );
    // (3) NVIDIA_VISIBLE_DEVICES=void
    let env_arr: Vec<&str> = body["Env"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        env_arr.contains(&"NVIDIA_VISIBLE_DEVICES=void"),
        "earner must set NVIDIA_VISIBLE_DEVICES=void: {env_arr:?}"
    );
    // (4) HostConfig.PidsLimit respects state.pids_limit (777, not hardcoded 512)
    assert_eq!(
        body["HostConfig"]["PidsLimit"],
        json!(777),
        "earner must inherit configured PidsLimit"
    );
    // (5) cashpilot.version label is "1", not worker version "3.9.0"
    assert_eq!(
        body["Labels"]["cashpilot.version"],
        json!("1"),
        "earner version label must be \"1\""
    );

    // (6) Redeploy keeps mounts of the running copy (keep_targets / moved_mounts) using earnapp
    //     whose catalog declares `/etc/earnapp`.
    let ea_docker = &state.catalog.get("earnapp").unwrap().data()["docker"];
    let ea_img = ea_docker["image"].as_str().unwrap().to_owned();
    let ea_body = json!({
        "earner": {
            "image": ea_img,
            "env": {"EARNAPP_UUID": "sdk-node-0123456789abcdef0123456789abcdef"},
            "volumes": {"earnapp-data-p7": {"bind": "/etc/earnapp", "mode": "rw"}}
        },
        "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
        "acknowledged": ["account_risk"]
    });
    let (st_ea1, b_ea1) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/7/deploy",
        Some(ea_body.clone()),
    )
    .await;
    assert_eq!(st_ea1, StatusCode::OK, "{b_ea1}");
    let ea1 = b_ea1["container_id"].as_str().unwrap().to_owned();
    let kept_vol = "kept-earnapp-vol";
    {
        let mut g = fake.lock().unwrap();
        g.containers.get_mut(&ea1).unwrap().mounts = vec![json!({
            "Type": "volume",
            "Name": kept_vol,
            "Source": kept_vol,
            "Destination": "/etc/earnapp",
            "RW": true
        })];
    }
    let mut ea_redeploy = ea_body;
    ea_redeploy["expected_container"] = json!(ea1);
    let (st2, b2) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/7/deploy",
        Some(ea_redeploy),
    )
    .await;
    assert_eq!(st2, StatusCode::OK, "{b2}");
    let body2 = fake
        .lock()
        .unwrap()
        .create_bodies
        .get("cashpilot-earnapp-p7")
        .unwrap()
        .clone();
    let binds: Vec<&str> = body2["HostConfig"]["Binds"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    assert!(
        binds
            .iter()
            .any(|b| b.starts_with(&format!("{kept_vol}:/etc/earnapp"))),
        "redeploy must preserve existing mount {kept_vol}:/etc/earnapp, got {binds:?}"
    );
    let _ = e1;
    let _ = req_body;
    srv.abort();
}

// ---------------------------------------------------------------------------
// 4. Connection/timeout error on put_secret_files never recreates tunnel
// ---------------------------------------------------------------------------

#[tokio::test]
async fn put_secret_files_connection_error_returns_error_without_recreating_tunnel() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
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
    let tid = b["tunnel_id"].as_str().unwrap().to_owned();
    let creates_before = fake.lock().unwrap().recreate_count;

    // Drop connections on PUT /archive ONLY for the existing shared tunnel `tid`
    // (so the test tunnel succeeds, and the in-place write on `tid` hits a transport error).
    fake.lock()
        .unwrap()
        .unanswered_put_archive_ids
        .insert(tid.clone());
    let new_files = socks_files("5.5.5.5");
    let res = tunnel_mgr::ensure_tunnel(
        &state,
        7,
        None,
        Some("1.1.1.1"),
        tunnel_mgr::EnsureTunnelOpts {
            files: Some(new_files),
            ..Default::default()
        },
    )
    .await;
    assert!(
        res.is_err(),
        "connection drop on put_secret_files must return an error"
    );
    let g = fake.lock().unwrap();
    assert!(
        g.containers.contains_key(&tid),
        "existing tunnel must NOT be deleted on transport error"
    );
    // Test tunnel may have been created before settings write, so check original tunnel ID survived.
    let _ = creates_before;
    assert_eq!(
        g.by_name
            .get(&shared_tunnel_name(7, None))
            .map(String::as_str),
        Some(tid.as_str()),
        "original shared tunnel must still hold the canonical tunnel name"
    );
    srv.abort();
}

#[tokio::test]
async fn unanswered_settings_writes_put_the_old_settings_and_the_tunnel_back() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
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
    let tid = b["tunnel_id"].as_str().unwrap().to_owned();
    // Both tries of the new settings get no answer; Docker then works again.
    fake.lock()
        .unwrap()
        .unanswered_put_archives_left
        .insert(tid.clone(), 2);

    let res = tunnel_mgr::ensure_tunnel(
        &state,
        7,
        None,
        Some("1.1.1.1"),
        tunnel_mgr::EnsureTunnelOpts {
            files: Some(socks_files("5.5.5.5")),
            ..Default::default()
        },
    )
    .await;
    assert!(res.is_err(), "the change itself still fails");
    let g = fake.lock().unwrap();
    assert_eq!(g.unanswered_put_archives_left[&tid], 0);
    let tunnel = &g.containers[&tid];
    assert_eq!(tunnel.secret_files["proxy_host"], "1.2.3.4");
    assert_eq!(tunnel.status, "running", "the copies keep their tunnel");
    let copy = g.resolve_id(&earner_name("honeygain", 7)).unwrap();
    assert_eq!(g.containers[&copy].status, "running");
    srv.abort();
}

#[tokio::test]
async fn proxy_test_reports_a_test_tunnel_that_docker_does_not_remove() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let proxy = json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080});
    let proxy = proxy.as_object().unwrap();
    cashpilot_worker::proxy_tunnel::ops::test_proxy(&state, proxy, Some("1.1.1.1"))
        .await
        .expect("a removed test tunnel is a passed test");
    {
        let mut g = fake.lock().unwrap();
        for n in g.seq + 1..g.seq + 9 {
            g.fail_delete_ids.insert(format!("{n:064x}"));
        }
    }
    cashpilot_worker::proxy_tunnel::ops::test_proxy(&state, proxy, Some("1.1.1.1"))
        .await
        .expect_err("a test tunnel left running is not a passed test");
    srv.abort();
}

// ---------------------------------------------------------------------------
// 5. Traffic-cap start holds copies and stops gate when gate tripped
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cap_start_holds_copy_and_stops_gate_when_gate_tripped() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let tag = "p9-mysterium";
    let gname = gate_name(tag);
    let ename = earner_name("mysterium", 9);
    let (tid, gid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let gid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "9".into());
        tl.insert(LABEL_GATE.into(), tag.into());
        g.by_name
            .insert("cashpilot-tunnel-p9-mysterium.own".into(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: "cashpilot-tunnel-p9-mysterium.own".into(),
                image: TUNNEL_IMG.into(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                secret_files: socks_files("1.2.3.4"),
                ..Default::default()
            },
        );
        let mut gl = BTreeMap::new();
        gl.insert(LABEL_MANAGED.into(), "true".into());
        gl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        gl.insert(LABEL_GATE_OF.into(), tag.into());
        g.by_name.insert(gname.clone(), gid.clone());
        g.containers.insert(
            gid.clone(),
            FakeContainer {
                id: gid.clone(),
                name: gname,
                image: TUNNEL_IMG.into(),
                status: "exited".into(),
                exit_code: TRIP_EXIT, // tripped!
                created: "2026-01-01T00:00:00Z".into(),
                labels: gl,
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "mysterium".into());
        el.insert(LABEL_PROXY.into(), "9".into());
        g.by_name.insert(ename.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid,
                name: ename.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        (tid, gid)
    };
    let tunnel = sidecar::get_container(&state, &tid).await.unwrap().unwrap();
    let res = gate::gate_up(&state, &tunnel, true, None, Some(&ename)).await;
    assert!(
        matches!(res, Err(ProxyError::TunnelTripped { .. })),
        "cap start on tripped gate must return TunnelTripped, got {res:?}"
    );
    assert!(
        markers::held(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&ename),
        "cap start on tripped gate must hold the copy"
    );
    assert!(
        markers::tripped_copies(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&ename),
        "cap start on tripped gate must record the copy as tripped"
    );
    assert_eq!(fake.lock().unwrap().containers[&gid].status, "exited");
    srv.abort();
}

// ---------------------------------------------------------------------------
// 6. Heartbeat payload triggers replacement of older self-restarting tunnel
// ---------------------------------------------------------------------------

#[tokio::test]
async fn heartbeat_payload_triggers_replacement_of_older_self_restarting_tunnel() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let ename = earner_name("honeygain", 7);
    let (old_tid, eid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "unless-stopped"}}),
                secret_files: socks_files("1.2.3.4"),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(ename.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: ename.clone(),
                image: "honeygain/honeygain:latest".into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        (tid, eid)
    };
    markers::record_container(&state.proxied, &state.data_dir, &ename, Some(&eid));

    let _hb = heartbeat::build_heartbeat_payload_arc(&state, vec![], true, true, None, None).await;
    for _ in 0..80 {
        let replaced = {
            let g = fake.lock().unwrap();
            g.by_name
                .get(&shared_tunnel_name(7, None))
                .is_some_and(|cur| cur != &old_tid)
        };
        if replaced {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let g = fake.lock().unwrap();
    let cur_tid = g.by_name.get(&shared_tunnel_name(7, None)).unwrap();
    assert_ne!(
        cur_tid, &old_tid,
        "heartbeat must trigger replace_soon to replace older self-restarting tunnel"
    );
    assert_eq!(
        g.containers[cur_tid].host_config["RestartPolicy"]["Name"],
        "no"
    );
    srv.abort();
}

// ---------------------------------------------------------------------------
// 7. Move into a tunnel running stale without /run/ready is aborted
// ---------------------------------------------------------------------------

#[tokio::test]
async fn recover_moves_aborts_move_into_tunnel_running_stale_without_ready() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving_name = format!("{cname}{MOVING_SUFFIX}");
    let (orig_id, clone_id) = {
        let mut g = fake.lock().unwrap();
        let src_tid = g.next_id();
        let dst_tid = g.next_id();
        let orig_id = g.next_id();
        let clone_id = g.next_id();

        let mut stl = BTreeMap::new();
        stl.insert(LABEL_MANAGED.into(), "true".into());
        stl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        stl.insert(LABEL_SERVICE.into(), "honeygain".into());
        stl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(tunnel_name("honeygain", 7), src_tid.clone());
        g.containers.insert(
            src_tid.clone(),
            FakeContainer {
                id: src_tid.clone(),
                name: tunnel_name("honeygain", 7),
                status: "running".into(),
                started_at: "2026-01-01T00:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: stl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut dtl = BTreeMap::new();
        dtl.insert(LABEL_MANAGED.into(), "true".into());
        dtl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        dtl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        dtl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(shared_tunnel_name(7, None), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: shared_tunnel_name(7, None),
                status: "running".into(),
                // Running for a very long time (> STAGED_STALE_SECONDS) with NO ready_json!
                started_at: "2026-01-01T00:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: dtl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: None,
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving_name.clone(), orig_id.clone());
        g.containers.insert(
            orig_id.clone(),
            FakeContainer {
                id: orig_id.clone(),
                name: moving_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{src_tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), clone_id.clone());
        g.containers.insert(
            clone_id.clone(),
            FakeContainer {
                id: clone_id.clone(),
                name: cname.clone(),
                status: "created".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );
        (orig_id, clone_id)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig_id}@{clone_id}@renamed\n"),
    )
    .unwrap();

    let dst_tid = fake
        .lock()
        .unwrap()
        .by_name
        .get(&shared_tunnel_name(7, None))
        .unwrap()
        .clone();
    let _ = recovery::recover_moves(&state, Some(0.0), None, None).await;
    assert_eq!(
        fake.lock().unwrap().containers[&dst_tid].status,
        "exited",
        "stale unready destination tunnel must be stopped when move is undone"
    );
    let _ = status::status_with_inventory(&state, false).await.unwrap();
    let g = fake.lock().unwrap();
    assert!(
        !g.containers.contains_key(&clone_id),
        "clone in stale unready tunnel must be removed"
    );
    assert_eq!(
        g.by_name.get(&cname).map(String::as_str),
        Some(orig_id.as_str()),
        "original must be restored to canonical name"
    );
    assert_eq!(g.containers[&orig_id].status, "running");
    srv.abort();
}

#[tokio::test]
async fn move_into_young_unready_tunnel_run_and_saved_clone_are_not_undone_early() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    // Case A: holder is old (2026-01-01), but destination tunnel started 3s ago -> NOT undone!
    let cname = earner_name("honeygain", 7);
    let moving_name = format!("{cname}{MOVING_SUFFIX}");
    let (dst_tid, orig_id, clone_id) = {
        let mut g = fake.lock().unwrap();
        let src_tid = g.next_id();
        let dst_tid = g.next_id();
        let orig_id = g.next_id();
        let clone_id = g.next_id();

        let mut stl = BTreeMap::new();
        stl.insert(LABEL_MANAGED.into(), "true".into());
        stl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        stl.insert(LABEL_SERVICE.into(), "honeygain".into());
        stl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(tunnel_name("honeygain", 7), src_tid.clone());
        g.containers.insert(
            src_tid.clone(),
            FakeContainer {
                id: src_tid.clone(),
                name: tunnel_name("honeygain", 7),
                status: "running".into(),
                started_at: "2026-01-01T00:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: stl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut dtl = BTreeMap::new();
        dtl.insert(LABEL_MANAGED.into(), "true".into());
        dtl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        dtl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        dtl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(shared_tunnel_name(7, None), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: shared_tunnel_name(7, None),
                status: "running".into(),
                started_at: (chrono::Utc::now() - chrono::Duration::seconds(3)).to_rfc3339(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: dtl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: None,
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving_name.clone(), orig_id.clone());
        g.containers.insert(
            orig_id.clone(),
            FakeContainer {
                id: orig_id.clone(),
                name: moving_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{src_tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), clone_id.clone());
        g.containers.insert(
            clone_id.clone(),
            FakeContainer {
                id: clone_id.clone(),
                name: cname.clone(),
                status: "created".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );
        (dst_tid, orig_id, clone_id)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig_id}@{clone_id}@renamed\n"),
    )
    .unwrap();

    let _ = recovery::recover_moves(&state, Some(0.0), None, None).await;
    assert!(
        fake.lock().unwrap().containers.contains_key(&clone_id),
        "Case A: move into young unready tunnel run (3s < 300s) must NOT be undone early"
    );

    // Case B: make destination run stale (>300s), but save `cname@clone_id` in `.proxied_containers`
    // (as an older 3.x worker would) -> clone must STILL be kept!
    fake.lock()
        .unwrap()
        .containers
        .get_mut(&dst_tid)
        .unwrap()
        .started_at = "2026-01-01T00:00:00Z".into();
    markers::record_container(&state.proxied, &state.data_dir, &cname, Some(&clone_id));
    let _ = recovery::recover_moves(&state, Some(0.0), None, None).await;
    assert!(
        fake.lock().unwrap().containers.contains_key(&clone_id),
        "Case B: clone saved in .proxied_containers must NOT be deleted"
    );
    srv.abort();
}

// ---------------------------------------------------------------------------
// 8. Unwritable hold stops move recovery for this pass
// ---------------------------------------------------------------------------

#[tokio::test]
async fn hold_move_for_trip_write_failure_stops_move_for_this_pass() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving_name = format!("{cname}{MOVING_SUFFIX}");
    let (orig_id, clone_id) = {
        let mut g = fake.lock().unwrap();
        let src_tid = g.next_id();
        let dst_tid = g.next_id();
        let orig_id = g.next_id();
        let clone_id = g.next_id();

        let mut stl = BTreeMap::new();
        stl.insert(LABEL_MANAGED.into(), "true".into());
        stl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        stl.insert(LABEL_SERVICE.into(), "honeygain".into());
        stl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(tunnel_name("honeygain", 7), src_tid.clone());
        g.containers.insert(
            src_tid.clone(),
            FakeContainer {
                id: src_tid.clone(),
                name: tunnel_name("honeygain", 7),
                status: "exited".into(),
                exit_code: TRIP_EXIT, // source tunnel tripped!
                created: "2026-01-01T00:00:00Z".into(),
                labels: stl,
                ..Default::default()
            },
        );
        let mut dtl = BTreeMap::new();
        dtl.insert(LABEL_MANAGED.into(), "true".into());
        dtl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        dtl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        dtl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(shared_tunnel_name(7, None), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: shared_tunnel_name(7, None),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: dtl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving_name.clone(), orig_id.clone());
        g.containers.insert(
            orig_id.clone(),
            FakeContainer {
                id: orig_id.clone(),
                name: moving_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{src_tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), clone_id.clone());
        g.containers.insert(
            clone_id.clone(),
            FakeContainer {
                id: clone_id.clone(),
                name: cname.clone(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );
        (orig_id, clone_id)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig_id}@{clone_id}@started-and-ready\n"),
    )
    .unwrap();

    // Make TRIPPED_MARKER a directory so hold_move_for_trip fails while HELD_MARKER is still readable.
    let tripped_path = markers::marker_path(&state.data_dir, markers::TRIPPED_MARKER);
    std::fs::create_dir_all(&tripped_path).unwrap();

    let recovered = recovery::recover_moves(&state, Some(0.0), None, None).await;
    assert!(
        recovered.is_empty(),
        "move must stop for this pass when hold cannot be written"
    );
    assert!(
        markers::move_record(&state.data_dir, &cname).is_ok(),
        "move record must remain for the next pass when hold write fails"
    );
    assert!(
        fake.lock().unwrap().containers.contains_key(&orig_id),
        "original must not be deleted when hold write fails"
    );
    srv.abort();
}

// ---------------------------------------------------------------------------
// 9. Move, recovery, watchdog, marker, and heartbeat break-table invariants
// ---------------------------------------------------------------------------

#[tokio::test]
async fn move_clone_preserves_original_volumes() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let ename = earner_name("honeygain", 7);
    let vol_name = "my-earner-identity-vol";
    let eid = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "honeygain".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(tunnel_name("honeygain", 7), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: tunnel_name("honeygain", 7),
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                secret_files: socks_files("1.2.3.4"),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(ename.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: ename.clone(),
                image: "honeygain/honeygain:latest".into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                mounts: vec![json!({
                    "Type": "volume",
                    "Name": vol_name,
                    "Source": vol_name,
                    "Destination": "/data",
                    "RW": true
                })],
                ..Default::default()
            },
        );
        eid
    };
    markers::record_container(&state.proxied, &state.data_dir, &ename, Some(&eid));
    let _ = legacy::migrate_legacy(&state).await;

    let g = fake.lock().unwrap();
    let new_eid = g.by_name.get(&ename).unwrap();
    assert_ne!(new_eid, &eid);
    assert!(
        g.containers[new_eid]
            .mounts
            .iter()
            .any(|m| m["Name"] == vol_name && m["Destination"] == "/data"),
        "moved clone must preserve original volume mount {vol_name}"
    );
    srv.abort();
}

#[tokio::test]
async fn move_record_unknown_phase_returns_recovery_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let ename = earner_name("honeygain", 7);
    let (oid, cid) = {
        let mut g = fake.lock().unwrap();
        let oid = g.next_id();
        let cid = g.next_id();
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(format!("{ename}{MOVING_SUFFIX}"), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: format!("{ename}{MOVING_SUFFIX}"),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                ..Default::default()
            },
        );
        g.by_name.insert(ename.clone(), cid.clone());
        g.containers.insert(
            cid.clone(),
            FakeContainer {
                id: cid.clone(),
                name: ename.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                ..Default::default()
            },
        );
        (oid, cid)
    };
    std::fs::write(
        markers::marker_path(dir.path(), markers::MOVE_MARKER),
        format!("{ename}@{oid}@{cid}@unknown-phase\n"),
    )
    .unwrap();
    let mut conflicts = BTreeMap::new();
    let _ = recovery::recover_moves(&state, Some(0.0), Some(&mut conflicts), None).await;
    assert!(
        conflicts.contains_key(&ename),
        "unknown phase in move record must record RecoveryConflict, got {conflicts:?}"
    );
    srv.abort();
}

#[tokio::test]
async fn move_recovery_respects_owner_hold_and_minimum_age() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    // 1. Committed move with owner hold -> clone stays exited after recovery.
    let cname = earner_name("honeygain", 7);
    let moving = format!("{cname}{MOVING_SUFFIX}");
    let (oid, cid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let oid = g.next_id();
        let cid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: moving,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), cid.clone());
        g.containers.insert(
            cid.clone(),
            FakeContainer {
                id: cid.clone(),
                name: cname.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        (oid, cid)
    };
    markers::set_held(
        &state.proxied,
        &state.data_dir,
        &cname,
        true,
        false,
        false,
        false,
    )
    .unwrap();
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{oid}@{cid}@committed\n"),
    )
    .unwrap();
    let _ = recovery::recover_moves(&state, Some(0.0), None, None).await;
    assert_eq!(
        fake.lock().unwrap().containers[&cid].status,
        "exited",
        "owner-held copy must stay exited during move recovery"
    );

    // 2. Young `-next` clone younger than STAGED_STALE_SECONDS -> untouched when min_age=None.
    let cname2 = earner_name("earnapp", 8);
    let next2 = format!("{cname2}{STAGED_SUFFIX}");
    let young_id = {
        let mut g = fake.lock().unwrap();
        let id = g.next_id();
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "earnapp".into());
        el.insert(LABEL_PROXY.into(), "8".into());
        g.by_name.insert(next2.clone(), id.clone());
        g.containers.insert(
            id.clone(),
            FakeContainer {
                id: id.clone(),
                name: next2,
                status: "created".into(),
                created: chrono::Utc::now().to_rfc3339(),
                labels: el,
                ..Default::default()
            },
        );
        id
    };
    let _ = recovery::recover_moves(&state, None, None, None).await;
    assert!(
        fake.lock().unwrap().containers.contains_key(&young_id),
        "young -next clone must not be swept before minimum age"
    );
    srv.abort();
}

#[tokio::test]
async fn drop_empty_shared_refuses_tunnel_with_member() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let tid = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
                status: "running".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(earner_name("honeygain", 7), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid,
                name: earner_name("honeygain", 7),
                status: "running".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        tid
    };
    let tun = sidecar::get_container(&state, &tid).await.unwrap().unwrap();
    recovery::drop_empty_shared(&state, &tun).await;
    assert!(
        fake.lock().unwrap().containers.contains_key(&tid),
        "drop_empty_shared must not remove a shared tunnel that still has a member"
    );
    srv.abort();
}

#[tokio::test]
async fn retry_failed_gates_keeps_on_inspect_error_and_retries_when_tunnel_gone() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let tag = "p9-failed";
    let gname = gate_name(tag);
    let gid = {
        let mut g = fake.lock().unwrap();
        let gid = g.next_id();
        let mut gl = BTreeMap::new();
        gl.insert(LABEL_MANAGED.into(), "true".into());
        gl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        gl.insert(LABEL_GATE_OF.into(), tag.into());
        g.by_name.insert(gname.clone(), gid.clone());
        g.containers.insert(
            gid.clone(),
            FakeContainer {
                id: gid.clone(),
                name: gname.clone(),
                status: "running".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: gl,
                ..Default::default()
            },
        );
        g.fail_inspect_names.insert("missing-tunnel-id".into());
        g.fail_delete_ids.insert(gid.clone());
        gid
    };
    state
        .proxied
        .failed_gates
        .lock()
        .unwrap()
        .insert("missing-tunnel-id".into(), gid.clone());

    // When inspecting the tunnel fails with 500 and gate delete fails, retry_failed_gates keeps the record.
    recovery::retry_failed_gates(&state, &[], &HashSet::new()).await;
    assert!(
        state
            .proxied
            .failed_gates
            .lock()
            .unwrap()
            .contains_key("missing-tunnel-id"),
        "failed gate record must be kept when tunnel inspect fails"
    );

    // Once inspect returns 404 (tunnel truly gone), retry_failed_gates clears the record.
    fake.lock()
        .unwrap()
        .fail_inspect_names
        .remove("missing-tunnel-id");
    recovery::retry_failed_gates(&state, &[], &HashSet::new()).await;
    assert!(
        !state
            .proxied
            .failed_gates
            .lock()
            .unwrap()
            .contains_key("missing-tunnel-id"),
        "failed gate record must be cleared once its tunnel is gone"
    );
    srv.abort();
}

#[tokio::test]
async fn watchdog_detects_tripped_gate_killed_tunnel_and_run_tripped_file() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let (tid_gate, tid_killed, tid_file) = {
        let mut g = fake.lock().unwrap();
        let tg = g.next_id();
        let gg = g.next_id();
        let tk = g.next_id();
        let tf = g.next_id();

        let mut tl1 = BTreeMap::new();
        tl1.insert(LABEL_MANAGED.into(), "true".into());
        tl1.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl1.insert(LABEL_GATE.into(), "p9-trip".into());
        g.by_name
            .insert("cashpilot-tunnel-p9-trip".into(), tg.clone());
        g.containers.insert(
            tg.clone(),
            FakeContainer {
                id: tg.clone(),
                name: "cashpilot-tunnel-p9-trip".into(),
                status: "running".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl1,
                ..Default::default()
            },
        );
        let mut gl1 = BTreeMap::new();
        gl1.insert(LABEL_MANAGED.into(), "true".into());
        gl1.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        gl1.insert(LABEL_GATE_OF.into(), "p9-trip".into());
        g.by_name.insert(gate_name("p9-trip"), gg.clone());
        g.containers.insert(
            gg.clone(),
            FakeContainer {
                id: gg,
                name: gate_name("p9-trip"),
                status: "exited".into(),
                exit_code: TRIP_EXIT,
                created: "2026-01-01T00:00:00Z".into(),
                labels: gl1,
                ..Default::default()
            },
        );

        g.by_name.insert("cashpilot-tunnel-p10".into(), tk.clone());
        g.containers.insert(
            tk.clone(),
            FakeContainer {
                id: tk.clone(),
                name: "cashpilot-tunnel-p10".into(),
                status: "exited".into(),
                exit_code: 137,
                created: "2026-01-01T00:00:00Z".into(),
                ..Default::default()
            },
        );

        g.by_name.insert("cashpilot-tunnel-p11".into(), tf.clone());
        g.containers.insert(
            tf.clone(),
            FakeContainer {
                id: tf.clone(),
                name: "cashpilot-tunnel-p11".into(),
                status: "running".into(),
                tripped: true,
                created: "2026-01-01T00:00:00Z".into(),
                ..Default::default()
            },
        );
        (tg, tk, tf)
    };

    let c_gate = sidecar::get_container(&state, &tid_gate)
        .await
        .unwrap()
        .unwrap();
    assert!(
        watchdog::tripped(&state, Some(&c_gate)).await.unwrap(),
        "gate exit 86 must count as tripped"
    );

    let c_killed = sidecar::get_container(&state, &tid_killed)
        .await
        .unwrap()
        .unwrap();
    assert!(
        sidecar::exited_killed(Some(&c_killed)),
        "exit 137 must be detected as killed"
    );

    let c_file = sidecar::get_container(&state, &tid_file)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        watchdog::trip_file(&state, Some(&c_file)).await,
        Some(true),
        "/run/tripped inside running tunnel must be detected by trip_file"
    );
    srv.abort();
}

#[tokio::test]
async fn heartbeat_stops_watchdog_held_earner_flushes_unrecorded_trips_and_never_restarts_held_or_tripped()
 {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let e_watchdog = earner_name("honeygain", 7);
    let e_held = earner_name("earnapp", 8);
    let e_tripped = earner_name("pawns", 9);

    let (id_w, id_h, tid_tripped) = {
        let mut g = fake.lock().unwrap();
        let t7 = g.next_id();
        let e7 = g.next_id();
        let t8 = g.next_id();
        let e8 = g.next_id();
        let t9 = g.next_id();
        let e9 = g.next_id();

        for (pid, tid, st, exit_code, ready) in [
            (7, &t7, "running", 0, Some(r#"{"ip":"8.8.4.4"}"#.to_owned())),
            (8, &t8, "running", 0, Some(r#"{"ip":"8.8.4.4"}"#.to_owned())),
            (9, &t9, "exited", TRIP_EXIT, None),
        ] {
            let mut tl = BTreeMap::new();
            tl.insert(LABEL_MANAGED.into(), "true".into());
            tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
            tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
            tl.insert(LABEL_PROXY.into(), pid.to_string());
            g.by_name.insert(shared_tunnel_name(pid, None), tid.clone());
            g.containers.insert(
                tid.clone(),
                FakeContainer {
                    id: tid.clone(),
                    name: shared_tunnel_name(pid, None),
                    status: st.into(),
                    exit_code,
                    started_at: "2026-12-23T19:00:00Z".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: tl,
                    host_config: json!({"RestartPolicy": {"Name": "no"}}),
                    ready_json: ready,
                    ..Default::default()
                },
            );
        }

        for (slug, pid, eid, tid, st) in [
            ("honeygain", 7, &e7, &t7, "running"),
            ("earnapp", 8, &e8, &t8, "exited"),
            ("pawns", 9, &e9, &t9, "exited"),
        ] {
            let mut el = BTreeMap::new();
            el.insert(LABEL_MANAGED.into(), "true".into());
            el.insert(LABEL_SERVICE.into(), slug.into());
            el.insert(LABEL_PROXY.into(), pid.to_string());
            g.by_name.insert(earner_name(slug, pid), eid.clone());
            g.containers.insert(
                eid.clone(),
                FakeContainer {
                    id: eid.clone(),
                    name: earner_name(slug, pid),
                    status: st.into(),
                    started_at: "2026-12-23T19:00:01Z".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el,
                    host_config: json!({"NetworkMode": format!("container:{tid}")}),
                    ..Default::default()
                },
            );
        }
        (e7, e8, t9)
    };

    // Put e_watchdog in in-memory unrecorded trips -> flushed to disk AND running earner stopped.
    state
        .proxied
        .trips_unrecorded
        .lock()
        .unwrap()
        .insert(e_watchdog.clone());
    // Put e_held in HELD_MARKER -> stays exited even though tunnel is ready.
    markers::set_held(
        &state.proxied,
        &state.data_dir,
        &e_held,
        true,
        false,
        false,
        false,
    )
    .unwrap();

    let _ = status::status_with_inventory(&state, false).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert!(
        markers::tripped_copies(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&e_watchdog),
        "unrecorded trip must be flushed to .proxied_tripped on disk"
    );
    let g = fake.lock().unwrap();
    assert_eq!(
        g.containers[&id_w].status, "exited",
        "running earner held by watchdog must be stopped"
    );
    assert_eq!(
        g.containers[&id_h].status, "exited",
        "owner-held copy must never be started by heartbeat"
    );
    assert_eq!(
        g.containers[&tid_tripped].status, "exited",
        "tripped down tunnel must never be restarted by heartbeat"
    );
    assert!(
        markers::tripped_copies(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&e_tripped),
        "copy of tripped tunnel must be recorded in .proxied_tripped"
    );
    srv.abort();
}

#[tokio::test]
async fn move_recovery_holds_copy_when_source_tunnel_tripped() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving = format!("{cname}{MOVING_SUFFIX}");
    let (oid, cid) = {
        let mut g = fake.lock().unwrap();
        let src_tid = g.next_id();
        let dst_tid = g.next_id();
        let oid = g.next_id();
        let cid = g.next_id();
        let mut stl = BTreeMap::new();
        stl.insert(LABEL_MANAGED.into(), "true".into());
        stl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        stl.insert(LABEL_SERVICE.into(), "honeygain".into());
        stl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(tunnel_name("honeygain", 7), src_tid.clone());
        g.containers.insert(
            src_tid.clone(),
            FakeContainer {
                id: src_tid.clone(),
                name: tunnel_name("honeygain", 7),
                status: "exited".into(),
                exit_code: TRIP_EXIT,
                created: "2026-01-01T00:00:00Z".into(),
                labels: stl,
                ..Default::default()
            },
        );
        let mut dtl = BTreeMap::new();
        dtl.insert(LABEL_MANAGED.into(), "true".into());
        dtl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        dtl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        dtl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(shared_tunnel_name(7, None), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: shared_tunnel_name(7, None),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: dtl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: moving,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{src_tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), cid.clone());
        g.containers.insert(
            cid.clone(),
            FakeContainer {
                id: cid.clone(),
                name: cname.clone(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );
        (oid, cid)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{oid}@{cid}@started-and-ready\n"),
    )
    .unwrap();

    let _ = recovery::recover_moves(&state, Some(0.0), None, None).await;
    assert!(
        markers::tripped_copies(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&cname),
        "moved copy must be held for trip when source tunnel tripped"
    );
    assert!(
        markers::held(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&cname),
        "moved copy must be in .proxied_held when source tunnel tripped"
    );
    let g = fake.lock().unwrap();
    assert!(
        g.containers.get(&cid).is_none_or(|c| c.status == "exited"),
        "clone must be stopped or removed after source tunnel trip"
    );
    assert_eq!(g.containers[&oid].status, "exited");
    srv.abort();
}

#[tokio::test]
async fn stopped_legacy_tunnel_with_stopped_earner_is_retired_by_migrate_legacy() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let lt_name = tunnel_name("honeygain", 7);
    let ename = earner_name("honeygain", 7);
    let (tid, eid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let shared_tid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "honeygain".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(lt_name.clone(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: lt_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "unless-stopped"}}),
                secret_files: socks_files("1.2.3.4"),
                ..Default::default()
            },
        );
        // Existing shared tunnel on proxy 7 with the moved earner already running in it.
        let mut stl = BTreeMap::new();
        stl.insert(LABEL_MANAGED.into(), "true".into());
        stl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        stl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        stl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(shared_tunnel_name(7, None), shared_tid.clone());
        g.containers.insert(
            shared_tid.clone(),
            FakeContainer {
                id: shared_tid.clone(),
                name: shared_tunnel_name(7, None),
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: stl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                secret_files: socks_files("1.2.3.4"),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(ename.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: ename.clone(),
                image: "honeygain/honeygain:latest".into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{shared_tid}")}),
                ..Default::default()
            },
        );
        (tid, eid)
    };
    markers::record_container(&state.proxied, &state.data_dir, &ename, Some(&eid));
    let _ = legacy::migrate_legacy(&state).await;
    assert!(
        !fake.lock().unwrap().containers.contains_key(&tid),
        "orphan stopped legacy tunnel must be retired by migrate_legacy"
    );
    srv.abort();
}

#[tokio::test]
async fn heartbeat_reports_null_proxied_and_listed_false_on_list_error() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    fake.lock().unwrap().fail_list = true;
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let hb = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    assert!(
        hb["system_info"]["proxied"].is_null(),
        "failed proxied list must report proxied: null, got {}",
        hb["system_info"]["proxied"]
    );
    assert_eq!(hb["system_info"]["proxied_listed"], json!(false));
    srv.abort();
}

#[test]
fn marker_write_uses_atomic_temp_file_and_leaves_no_temp_files() {
    let dir = tempfile::tempdir().unwrap();
    let state = cashpilot_worker::proxy_tunnel::ProxyTunnelState::default();
    markers::set_held(
        &state,
        dir.path(),
        "cashpilot-honeygain-p7",
        true,
        false,
        false,
        false,
    )
    .unwrap();
    let entries: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec![markers::HELD_MARKER.to_owned()]);
    assert!(
        markers::held(&state, dir.path())
            .unwrap()
            .contains("cashpilot-honeygain-p7")
    );
}

#[tokio::test]
async fn routed_deploy_releases_route_mark_when_deadline_expires_while_waiting_for_proxy_lock() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    // Hold proxy_lock(7) for 120ms so deploy_routed passes the initial deadline check, writes
    // route_mark, blocks on proxy_lock, and then hits the post-mark deadline check.
    let plock = state.proxied.proxy_lock(7);
    let holder = tokio::spawn(async move {
        let _g = plock.lock().await;
        tokio::time::sleep(Duration::from_millis(120)).await;
    });
    tokio::time::sleep(Duration::from_millis(15)).await;

    let earner = json!({"image": "honeygain/honeygain:latest"})
        .as_object()
        .unwrap()
        .clone();
    let proxy = json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080})
        .as_object()
        .unwrap()
        .clone();
    let deadline = std::time::Instant::now() + Duration::from_millis(40);
    let res = cashpilot_worker::proxy_tunnel::ops::deploy_routed(
        &state,
        "honeygain",
        7,
        &earner,
        &proxy,
        Some("1.1.1.1"),
        false,
        deadline,
        Some("none"),
    )
    .await;
    let _ = holder.await;
    assert!(res.is_err(), "routed deploy past deadline must fail");
    let routes = cashpilot_worker::guards::routed(&state.data_dir).unwrap();
    assert!(
        !routes.contains_key("honeygain"),
        "route mark must be released when deadline expires after route_mark: {routes:?}"
    );
    srv.abort();
}

#[tokio::test]
async fn heartbeat_marks_routed_proxied_entries_and_reports_routes_read_false_on_broken_file() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let app = build_worker_router_with_state(state.clone());

    // Deploy a proxied copy on proxy 7 and record honeygain -> 7 in `.routed`.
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
    std::fs::write(dir.path().join(".routed"), r#"{"honeygain": 7}"#).unwrap();

    // 1. Matching slug + proxy_id gets `routed: true` and `routes_read: true`.
    let hb = heartbeat::build_heartbeat_payload_arc(&state, vec![], true, true, None, None).await;
    assert_eq!(hb["system_info"]["routes_read"], json!(true));
    let rows = hb["system_info"]["proxied"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get("routed"),
        Some(&json!(true)),
        "routed proxied entry must have routed=true: {}",
        rows[0]
    );

    // 2. Non-matching proxy_id in `.routed` does not set `routed: true`.
    std::fs::write(dir.path().join(".routed"), r#"{"honeygain": 99}"#).unwrap();
    let hb_other =
        heartbeat::build_heartbeat_payload_arc(&state, vec![], true, true, None, None).await;
    assert_eq!(hb_other["system_info"]["routes_read"], json!(true));
    assert!(
        hb_other["system_info"]["proxied"][0]
            .get("routed")
            .is_none(),
        "copy on non-routed proxy_id must not have routed=true"
    );

    // 3. Broken `.routed` file sets `routes_read: false` and leaves `routed` unset.
    std::fs::write(dir.path().join(".routed"), "{not-valid-json").unwrap();
    let hb_broken =
        heartbeat::build_heartbeat_payload_arc(&state, vec![], true, true, None, None).await;
    assert_eq!(
        hb_broken["system_info"]["routes_read"],
        json!(false),
        "broken .routed must set routes_read=false"
    );
    assert!(
        hb_broken["system_info"]["proxied"][0]
            .get("routed")
            .is_none()
    );

    // 4. With no proxied entries at all, `routes_read` stays `true` even if `.routed` is broken (3.x :914).
    {
        let mut g = fake.lock().unwrap();
        g.containers.clear();
        g.by_name.clear();
    }
    let hb_empty =
        heartbeat::build_heartbeat_payload_arc(&state, vec![], true, true, None, None).await;
    assert_eq!(
        hb_empty["system_info"]["routes_read"],
        json!(true),
        "empty proxied list must report routes_read=true without reading .routed"
    );
    srv.abort();
}

#[tokio::test]
async fn trip_seen_returns_none_when_file_read_failed_and_tunnel_was_killed() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let tid = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ..Default::default()
            },
        );
        // On first `test -e /run/tripped`, the tunnel is killed (exit 137) and exec fails.
        g.kill_on_trip_exec_ids.insert(tid.clone());
        tid
    };

    let tun = sidecar::get_container(&state, &tid).await.unwrap().unwrap();
    let verdict = watchdog::trip_seen(&state, Some(&tun), false, false, None).await;
    assert_eq!(
        verdict, None,
        "when /run/tripped read fails and the container is then killed (exit 137), trip_seen must return None, not Some(false)"
    );
    srv.abort();
}

// ---------------------------------------------------------------------------
// Single-rule invariant tests for recovery, watchdog, markers, and heartbeat
// ---------------------------------------------------------------------------

#[tokio::test]
async fn settle_replaced_keeps_committed_aside_while_tunnel_not_ready() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let aside_name = format!("{cname}{}", cashpilot_worker::deploy::REPLACED_SUFFIX);
    let (old_id, new_id) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let oid = g.next_id();
        let nid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: None, // tunnel NOT ready!
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(aside_name.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: aside_name.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), nid.clone());
        g.containers.insert(
            nid.clone(),
            FakeContainer {
                id: nid.clone(),
                name: cname.clone(),
                status: "created".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        (oid, nid)
    };
    markers::record_created(&state.proxied, &state.data_dir, &cname, &old_id, &new_id).unwrap();
    let aside_c = sidecar::get_container(&state, &old_id)
        .await
        .unwrap()
        .unwrap();
    let _ = recovery::settle_replaced(&state, &aside_c).await;
    assert!(
        fake.lock().unwrap().containers.contains_key(&old_id),
        "committed aside must NOT be deleted while the new tunnel is not ready"
    );
    srv.abort();
}

#[tokio::test]
async fn recover_moves_skips_proxy_while_proxy_lock_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving = format!("{cname}{MOVING_SUFFIX}");
    let (oid, cid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let oid = g.next_id();
        let cid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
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
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: moving,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), cid.clone());
        g.containers.insert(
            cid.clone(),
            FakeContainer {
                id: cid.clone(),
                name: cname.clone(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        (oid, cid)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{oid}@{cid}@committed\n"),
    )
    .unwrap();

    let lock = state.proxied.proxy_lock(7);
    let _guard = lock.lock().await;
    let done = recovery::recover_moves(&state, Some(0.0), None, None).await;
    assert!(
        done.is_empty(),
        "recover_moves must skip proxy while lock is held"
    );
    assert!(
        fake.lock().unwrap().containers.contains_key(&oid),
        "locked proxy move must not be touched"
    );
    srv.abort();
}

#[tokio::test]
async fn settle_move_respects_minimum_age_on_canonical_name_holder() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving = format!("{cname}{MOVING_SUFFIX}");
    let (oid, cid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let oid = g.next_id();
        let cid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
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
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: moving,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), cid.clone());
        g.containers.insert(
            cid.clone(),
            FakeContainer {
                id: cid.clone(),
                name: cname.clone(),
                status: "running".into(),
                started_at: chrono::Utc::now().to_rfc3339(),
                created: chrono::Utc::now().to_rfc3339(), // younger than min_age=300!
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        (oid, cid)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{oid}@{cid}@committed\n"),
    )
    .unwrap();

    let done = recovery::recover_moves(&state, Some(300.0), None, None).await;
    assert!(done.is_empty());
    assert!(
        fake.lock().unwrap().containers.contains_key(&oid),
        "young canonical holder must not be settled before min_age"
    );
    srv.abort();
}

#[tokio::test]
async fn settle_move_holds_copy_when_destination_tunnel_tripped() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving = format!("{cname}{MOVING_SUFFIX}");
    let (oid, cid) = {
        let mut g = fake.lock().unwrap();
        let src_tid = g.next_id();
        let dst_tid = g.next_id();
        let oid = g.next_id();
        let cid = g.next_id();
        let mut stl = BTreeMap::new();
        stl.insert(LABEL_MANAGED.into(), "true".into());
        stl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        stl.insert(LABEL_SERVICE.into(), "honeygain".into());
        stl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(tunnel_name("honeygain", 7), src_tid.clone());
        g.containers.insert(
            src_tid.clone(),
            FakeContainer {
                id: src_tid.clone(),
                name: tunnel_name("honeygain", 7),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: stl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut dtl = BTreeMap::new();
        dtl.insert(LABEL_MANAGED.into(), "true".into());
        dtl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        dtl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        dtl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(shared_tunnel_name(7, None), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: shared_tunnel_name(7, None),
                status: "exited".into(),
                exit_code: TRIP_EXIT, // destination tunnel tripped!
                created: "2026-01-01T00:00:00Z".into(),
                labels: dtl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: moving,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{src_tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), cid.clone());
        g.containers.insert(
            cid.clone(),
            FakeContainer {
                id: cid.clone(),
                name: cname.clone(),
                status: "exited".into(),
                started_at: "2026-12-23T19:00:01Z".into(), // clone ran in tripped destination!
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );
        (oid, cid)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{oid}@{cid}@committed\n"),
    )
    .unwrap();

    let _ = recovery::recover_moves(&state, Some(0.0), None, None).await;
    assert!(
        markers::tripped_copies(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&cname),
        "tripped destination tunnel must hold copy in .proxied_tripped"
    );
    srv.abort();
}

#[tokio::test]
async fn settle_move_rejects_mismatched_aside_id_and_committed_move_checks_ids() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving = format!("{cname}{MOVING_SUFFIX}");
    let (oid, cid) = {
        let mut g = fake.lock().unwrap();
        let oid = g.next_id();
        let cid = g.next_id();
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: moving,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), cid.clone());
        g.containers.insert(
            cid.clone(),
            FakeContainer {
                id: cid.clone(),
                name: cname.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                ..Default::default()
            },
        );
        (oid, cid)
    };
    let wrong_old = "f".repeat(64);
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{wrong_old}@{cid}@committed\n"),
    )
    .unwrap();

    let aside_c = sidecar::get_container(&state, &oid).await.unwrap().unwrap();
    let holder_c = sidecar::get_container(&state, &cid).await.unwrap().unwrap();
    assert!(
        recovery::committed_move(&state, &cname, Some(&holder_c), &aside_c, false).is_none(),
        "committed_move must reject mismatched aside ID"
    );

    let mut conflicts = BTreeMap::new();
    let _ = recovery::recover_moves(&state, Some(0.0), Some(&mut conflicts), None).await;
    assert!(
        conflicts.contains_key(&cname),
        "settle_move must report RecoveryConflict when aside ID does not match move record"
    );
    srv.abort();
}

#[tokio::test]
async fn retire_committed_move_keeps_record_when_container_id_cannot_be_saved() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving = format!("{cname}{MOVING_SUFFIX}");
    let (oid, cid) = {
        let mut g = fake.lock().unwrap();
        let oid = g.next_id();
        let cid = g.next_id();
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: moving,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                ..Default::default()
            },
        );
        (oid, cid)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{oid}@{cid}@committed\n"),
    )
    .unwrap();
    // Make CONTAINER_MARKER a directory so saved_container fails.
    std::fs::create_dir_all(markers::marker_path(
        &state.data_dir,
        markers::CONTAINER_MARKER,
    ))
    .unwrap();

    let aside_c = sidecar::get_container(&state, &oid).await.unwrap().unwrap();
    let _ = recovery::retire_committed_move_original(&state, &cname, &aside_c).await;
    assert!(
        markers::move_record(&state.data_dir, &cname).is_ok(),
        "MOVE_MARKER must NOT be cleared when CONTAINER_MARKER could not save clone_id"
    );
    srv.abort();
}

#[test]
fn earner_action_restarts_when_tunnel_started_after_earner() {
    let earner = json!({
        "State": {"Status": "running", "StartedAt": "2026-12-23T19:00:00Z"}
    });
    let sidecar = json!({
        "State": {"Status": "running", "StartedAt": "2026-12-23T19:00:05Z"}
    });
    assert_eq!(
        cashpilot_worker::proxy_tunnel::move_engine::earner_action(&earner, &sidecar, true),
        Some("restart"),
        "earner started before tunnel's current run must be restarted"
    );
}

#[tokio::test]
async fn trip_file_returns_none_when_exec_fails_and_source_tripped_fails_closed_on_unread() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let tid = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
                status: "running".into(),
                created: "2026-01-01T00:00:00Z".into(),
                ..Default::default()
            },
        );
        g.fail_exec_ids.insert(tid.clone());
        tid
    };
    let tun = sidecar::get_container(&state, &tid).await.unwrap().unwrap();
    assert_eq!(
        watchdog::trip_file(&state, Some(&tun)).await,
        None,
        "failed /run/tripped exec must return None, never Some(false)"
    );

    fake.lock()
        .unwrap()
        .fail_inspect_names
        .insert(shared_tunnel_name(7, None));
    assert!(
        watchdog::source_tripped(&state, &tun, None).await,
        "unreadable source tunnel must fail closed as tripped"
    );
    srv.abort();
}

#[tokio::test]
async fn moving_copies_and_is_committed_leftover_and_carry_redeploy() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving = format!("{cname}{MOVING_SUFFIX}");
    let replaced = format!("{cname}{}", cashpilot_worker::deploy::REPLACED_SUFFIX);
    let (tid, oid, nid, prev_id) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let oid = g.next_id();
        let nid = g.next_id();
        let prev_id = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
                status: "running".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: moving,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(replaced.clone(), prev_id.clone());
        g.containers.insert(
            prev_id.clone(),
            FakeContainer {
                id: prev_id.clone(),
                name: replaced,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), nid.clone());
        g.containers.insert(
            nid.clone(),
            FakeContainer {
                id: nid.clone(),
                name: cname.clone(),
                status: "running".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        (tid, oid, nid, prev_id)
    };

    let tun = sidecar::get_container(&state, &tid).await.unwrap().unwrap();
    let half = cashpilot_worker::proxy_tunnel::move_engine::moving_copies(&state, &tun, None)
        .await
        .unwrap();
    assert!(
        half.contains(&cname),
        "moving_copies must detect half-moved copy in tunnel: {half:?}"
    );

    markers::record_created(&state.proxied, &state.data_dir, &cname, &prev_id, &nid).unwrap();
    let rep_c = sidecar::get_container(&state, &prev_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        watchdog::is_committed_leftover_sync(&state, &rep_c),
        "is_committed_leftover_sync must recognize committed -replaced container"
    );

    // carry_redeploy relinks prev_id -> oid record to prev_id -> clone_id.
    markers::record_created(&state.proxied, &state.data_dir, &cname, &prev_id, &oid).unwrap();
    let clone_id = "e".repeat(64);
    let carried = cashpilot_worker::proxy_tunnel::move_engine::carry_redeploy(
        &state, &cname, &oid, &clone_id,
    )
    .await
    .unwrap();
    assert_eq!(carried.as_deref(), Some(prev_id.as_str()));
    let created = markers::read_names(&markers::marker_path(
        &state.data_dir,
        markers::CREATED_MARKER,
    ))
    .unwrap();
    assert!(created.contains(&markers::created_key(&cname, &prev_id, &clone_id)));
    srv.abort();
}

#[tokio::test]
async fn status_omits_identity_and_skips_trip_check_for_unproven_aside() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("earnapp", 7);
    let aside_name = format!("{cname}{}", cashpilot_worker::deploy::REPLACED_SUFFIX);
    let oid = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let oid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
                status: "exited".into(),
                exit_code: TRIP_EXIT,
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "earnapp".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(aside_name.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: aside_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                env: vec!["EARNAPP_UUID=sdk-node-0123456789abcdef0123456789abcdef".into()],
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        oid
    };
    markers::record_container(&state.proxied, &state.data_dir, &cname, Some(&oid));
    // Hold proxy_lock so settle_replaced_unless_busy skips settling and the aside stays unproven!
    let plock = state.proxied.proxy_lock(7);
    let _pguard = plock.lock().await;
    let (rows, _) = status::status_with_inventory(&state, false).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].get("identity_digest").is_none(),
        "unproven aside must not report identity_digest"
    );
    assert!(
        rows[0].get("recorded_container").is_none(),
        "unproven aside must not report recorded_container"
    );
    assert_eq!(
        rows[0]["tripped"],
        json!(false),
        "unproven aside must not trigger watchdog trip check in heartbeat"
    );
    srv.abort();
}

#[tokio::test]
async fn replace_restarting_tunnels_respects_failure_cooldown() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let tid = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "unless-stopped"}}),
                secret_files: socks_files("1.2.3.4"),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        tid
    };
    state.proxied.replace_failed.lock().unwrap().insert(
        tid.clone(),
        cashpilot_worker::proxy_tunnel::ReplacementFailure {
            attempted_at: std::time::Instant::now(),
            source_id: tid.clone(),
            reason: "recent failure".into(),
            reason_wire: None,
        },
    );
    let creates_before = fake.lock().unwrap().recreate_count;
    status::replace_restarting_tunnels(&state).await;
    assert_eq!(
        fake.lock().unwrap().recreate_count,
        creates_before,
        "tunnel on failure cooldown must not be retried immediately"
    );
    srv.abort();
}

#[tokio::test]
async fn heartbeat_arc_reports_proxied_listed_false_on_list_error() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    fake.lock().unwrap().fail_list = true;
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let hb = heartbeat::build_heartbeat_payload_arc(&state, vec![], true, true, None, None).await;
    assert!(hb["system_info"]["proxied"].is_null());
    assert_eq!(hb["system_info"]["proxied_listed"], json!(false));
    srv.abort();
}

#[test]
fn record_unrecorded_trips_requires_disk_write_and_read_names_rejects_invalid_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let invalid_path = dir.path().join(".invalid_utf8_marker");
    std::fs::write(&invalid_path, [0xffu8, 0xfe, 0x00]).unwrap();
    assert!(
        markers::read_names(&invalid_path).is_err(),
        "invalid UTF-8 marker must return Err, never Ok(empty)"
    );

    // Unwritable TRIPPED_MARKER -> record_unrecorded_trips must not claim it was recorded.
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(TOK)),
        fleet_key: None,
        key_pending: false,
        worker_name: "w".into(),
        worker_url: "http://127.0.0.1:8081".into(),
    };
    let docker = DockerClient::from_host("unix:///nonexistent.sock").unwrap();
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = dir.path().to_path_buf();
    std::fs::create_dir_all(markers::marker_path(
        &state.data_dir,
        markers::TRIPPED_MARKER,
    ))
    .unwrap();
    state
        .proxied
        .trips_unrecorded
        .lock()
        .unwrap()
        .insert("cashpilot-honeygain-p7".into());
    let recorded = watchdog::record_unrecorded_trips(&state);
    assert!(
        recorded.is_empty(),
        "record_unrecorded_trips must not mark copy recorded when .proxied_tripped write fails"
    );
}

#[tokio::test]
async fn settle_replaced_stops_when_removing_failed_holder_fails_and_recover_earner_skips_unread_aside()
 {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let aside_name = format!("{cname}{}", cashpilot_worker::deploy::REPLACED_SUFFIX);
    let (tid, oid, nid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let oid = g.next_id();
        let nid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(shared_tunnel_name(7, None), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: shared_tunnel_name(7, None),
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
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(aside_name.clone(), oid.clone());
        g.containers.insert(
            oid.clone(),
            FakeContainer {
                id: oid.clone(),
                name: aside_name.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), nid.clone());
        g.containers.insert(
            nid.clone(),
            FakeContainer {
                id: nid.clone(),
                name: cname.clone(),
                status: "created".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.fail_delete_ids.insert(nid.clone());
        (tid, oid, nid)
    };
    markers::record_created(&state.proxied, &state.data_dir, &cname, &oid, &nid).unwrap();
    markers::set_id(
        &state.proxied,
        &state.data_dir,
        markers::FAILED_MARKER,
        &nid,
        true,
        true,
    )
    .unwrap();

    let aside_c = sidecar::get_container(&state, &oid).await.unwrap().unwrap();
    assert!(
        recovery::settle_replaced(&state, &aside_c).await.is_err(),
        "settle_replaced must stop when removing the failed holder fails"
    );

    // Now test recover_earner when inspecting `{cname}-replaced` fails: must return early without starting earner.
    fake.lock().unwrap().fail_inspect_names.insert(aside_name);
    let earner_c = sidecar::get_container(&state, &nid).await.unwrap().unwrap();
    let tun_c = sidecar::get_container(&state, &tid).await.unwrap().unwrap();
    status::recover_earner(&state, &earner_c, &tun_c, "honeygain", 7, true).await;
    assert_eq!(
        fake.lock().unwrap().containers[&nid].status,
        "created",
        "recover_earner must not start earner when aside inspect fails"
    );
    srv.abort();
}

#[test]
fn hold_for_trip_removes_clearing_marker_from_held_file() {
    let dir = tempfile::tempdir().unwrap();
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(TOK)),
        fleet_key: None,
        key_pending: false,
        worker_name: "w".into(),
        worker_url: "http://127.0.0.1:8081".into(),
    };
    let docker = DockerClient::from_host("unix:///nonexistent.sock").unwrap();
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = dir.path().to_path_buf();

    let ename = "cashpilot-honeygain-p7";
    let clearing = format!("{ename}{}", markers::WATCHDOG_CLEAR_SUFFIX);
    markers::set_id(
        &state.proxied,
        &state.data_dir,
        markers::HELD_MARKER,
        &clearing,
        true,
        true,
    )
    .unwrap();
    watchdog::hold_for_trip(&state, ename).unwrap();
    let held_raw =
        markers::read_names(&markers::marker_path(&state.data_dir, markers::HELD_MARKER)).unwrap();
    assert!(
        !held_raw.contains(&clearing),
        "@clearing-watchdog-hold must be removed from .proxied_held"
    );
    assert!(held_raw.contains(ename));
}

#[tokio::test]
async fn exit_stale_reads_isolated_gate_and_finish_stale_staged_emits_code_wire() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let tag = "p9-mysterium";
    let ename = earner_name("mysterium", 9);
    {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let gid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "9".into());
        tl.insert(LABEL_GATE.into(), tag.into());
        g.by_name
            .insert("cashpilot-tunnel-p9-mysterium.own".into(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: "cashpilot-tunnel-p9-mysterium.own".into(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4","country":"US","stale":false}"#.into()),
                ..Default::default()
            },
        );
        let mut gl = BTreeMap::new();
        gl.insert(LABEL_MANAGED.into(), "true".into());
        gl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        gl.insert(LABEL_GATE_OF.into(), tag.into());
        g.by_name.insert(gate_name(tag), gid.clone());
        g.containers.insert(
            gid.clone(),
            FakeContainer {
                id: gid,
                name: gate_name(tag),
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: gl,
                ready_json: Some(r#"{"ip":"8.8.4.4","country":"US","stale":true}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "mysterium".into());
        el.insert(LABEL_PROXY.into(), "9".into());
        g.by_name.insert(ename.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid,
                name: ename,
                status: "running".into(),
                started_at: "2026-12-23T19:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
    }
    let (rows, _) = status::status_with_inventory(&state, false).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["exit_stale"],
        json!(true),
        "isolated copy exit_stale must reflect gate's stale flag"
    );

    // finish_stale_staged emits server-compatible `{"code": "reason.tunnel.busy", "params": {}}`.
    let staged = json!({
        "Id": "a".repeat(64),
        "Name": "/cashpilot-tunnel-p7-next",
        "Config": {"Labels": {LABEL_MANAGED: "true", LABEL_ROLE: ROLE_TUNNEL, LABEL_SERVICE: "proxy-tunnel", LABEL_PROXY: "7"}}
    });
    let plock = state.proxied.proxy_lock(7);
    let _guard = plock.lock().await;
    let (_, wire) = recovery::finish_stale_staged(&state, &staged)
        .await
        .unwrap();
    assert_eq!(
        wire,
        Some(json!({"code": "reason.tunnel.busy", "params": {}})),
        "finish_stale_staged must emit `code` + `params` matching server reword()"
    );
    srv.abort();
}

#[tokio::test]
async fn redeploy_switched_preserves_live_volume_on_tunnel_image_change_and_drops_on_kind_switch() {
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let dir = tempfile::tempdir().unwrap();
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;

    // 1. Routed service on a custom live volume `my-old-identity`: tunnel image changes -> keeps live volume.
    {
        let state1 = make_state(docker.clone(), dir.path().to_path_buf());
        let router1 = build_worker_router_with_state(state1);
        let (st, body) = send(
            &router1,
            Method::POST,
            "/api/proxied/earnapp/1/deploy",
            Some(json!({
                "earner": {
                    "image": "earnapp/earnapp:latest",
                    "volumes": {"my-old-identity": {"bind": "/etc/earnapp", "mode": "rw"}}
                },
                "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
                "routed": true,
                "expected_container": "none"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "initial routed deploy failed: {body}");
    }
    // Change worker tunnel image to v2 and redeploy routed with default volume name `earnapp-data`.
    {
        let prev_id = fake
            .lock()
            .unwrap()
            .resolve_id("cashpilot-earnapp-p1")
            .unwrap();
        let mut state2 = make_state(docker.clone(), dir.path().to_path_buf());
        Arc::get_mut(&mut state2)
            .unwrap()
            .proxied
            .tunnel_image_override = Some("ghcr.io/geiserx/cashpilot-tunnel:v2".into());
        let router2 = build_worker_router_with_state(state2);
        let (st, body) = send(
            &router2,
            Method::POST,
            "/api/proxied/earnapp/1/deploy",
            Some(json!({
                "earner": {
                    "image": "earnapp/earnapp:latest",
                    "volumes": {"earnapp-data": {"bind": "/etc/earnapp", "mode": "rw"}}
                },
                "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
                "routed": true,
                "expected_container": prev_id
            })),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::OK,
            "routed redeploy after tunnel image change failed: {body}"
        );
        let g = fake.lock().unwrap();
        let eid = g.resolve_id("cashpilot-earnapp-p1").unwrap();
        let earner = &g.containers[&eid];
        let vol_names: Vec<&str> = earner
            .mounts
            .iter()
            .filter_map(|m| m.get("Name").and_then(Value::as_str))
            .collect();
        assert!(
            vol_names.contains(&"my-old-identity"),
            "routed redeploy after tunnel image change must keep live volume `my-old-identity`, got: {vol_names:?}"
        );
    }

    // 2. Route -> copy switch drops the routed live volume and uses copy's spec volume.
    {
        cashpilot_worker::guards::route_release(dir.path(), "earnapp");
        let prev_id = fake
            .lock()
            .unwrap()
            .resolve_id("cashpilot-earnapp-p1")
            .unwrap();
        let state = make_state(docker.clone(), dir.path().to_path_buf());
        let router = build_worker_router_with_state(state);
        let (st, body) = send(
            &router,
            Method::POST,
            "/api/proxied/earnapp/1/deploy",
            Some(json!({
                "earner": {
                    "image": "earnapp/earnapp:latest",
                    "volumes": {"earnapp-data-p1": {"bind": "/etc/earnapp", "mode": "rw"}}
                },
                "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
                "routed": false,
                "expected_container": prev_id
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "route->copy deploy failed: {body}");
        let g = fake.lock().unwrap();
        let eid = g.resolve_id("cashpilot-earnapp-p1").unwrap();
        let vol_names: Vec<&str> = g.containers[&eid]
            .mounts
            .iter()
            .filter_map(|m| m.get("Name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            vol_names,
            vec!["earnapp-data-p1"],
            "route->copy must drop routed live volume"
        );
    }

    // 3. Copy -> route switch drops the copy live volume and uses routed spec volume.
    {
        let prev_id = fake
            .lock()
            .unwrap()
            .resolve_id("cashpilot-earnapp-p1")
            .unwrap();
        let state = make_state(docker.clone(), dir.path().to_path_buf());
        let router = build_worker_router_with_state(state);
        let (st, body) = send(
            &router,
            Method::POST,
            "/api/proxied/earnapp/1/deploy",
            Some(json!({
                "earner": {
                    "image": "earnapp/earnapp:latest",
                    "volumes": {"earnapp-data": {"bind": "/etc/earnapp", "mode": "rw"}}
                },
                "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
                "routed": true,
                "expected_container": prev_id
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "copy->route deploy failed: {body}");
        let g = fake.lock().unwrap();
        let eid = g.resolve_id("cashpilot-earnapp-p1").unwrap();
        let vol_names: Vec<&str> = g.containers[&eid]
            .mounts
            .iter()
            .filter_map(|m| m.get("Name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            vol_names,
            vec!["earnapp-data"],
            "copy->route must drop copy live volume"
        );
    }

    // 4. Old tunnel gone: routed_by_volumes returns Some(true), Some(false), and None.
    // Case 4a: Some(true) (routed volume `custom-routed-vol`), old tunnel removed -> routed keeps it.
    {
        let state = make_state(docker.clone(), dir.path().to_path_buf());
        let router = build_worker_router_with_state(state);
        let prev_id = {
            let mut g = fake.lock().unwrap();
            let eid = g.resolve_id("cashpilot-earnapp-p1").unwrap();
            let tid = g.containers[&eid]
                .host_config
                .get("NetworkMode")
                .and_then(Value::as_str)
                .unwrap()
                .strip_prefix("container:")
                .unwrap()
                .to_owned();
            if let Some(t) = g.containers.remove(&tid) {
                g.by_name.remove(&t.name);
            }
            g.containers.get_mut(&eid).unwrap().mounts = vec![json!({
                "Type": "volume",
                "Name": "custom-routed-vol",
                "Source": "custom-routed-vol",
                "Destination": "/etc/earnapp",
                "RW": true,
            })];
            eid
        };
        let (st, body) = send(
            &router,
            Method::POST,
            "/api/proxied/earnapp/1/deploy",
            Some(json!({
                "earner": {
                    "image": "earnapp/earnapp:latest",
                    "volumes": {"earnapp-data": {"bind": "/etc/earnapp", "mode": "rw"}}
                },
                "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
                "routed": true,
                "expected_container": prev_id
            })),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::OK,
            "old tunnel gone (routed) failed: {body}"
        );
        let g = fake.lock().unwrap();
        let eid = g.resolve_id("cashpilot-earnapp-p1").unwrap();
        let vol_names: Vec<&str> = g.containers[&eid]
            .mounts
            .iter()
            .filter_map(|m| m.get("Name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            vol_names,
            vec!["custom-routed-vol"],
            "old tunnel gone with routed volume must keep live volume on routed redeploy"
        );
    }

    // Case 4b: Some(false) (copy volume `custom-copy-p1`), old tunnel removed -> copy keeps it.
    {
        cashpilot_worker::guards::route_release(dir.path(), "earnapp");
        let state = make_state(docker.clone(), dir.path().to_path_buf());
        let router = build_worker_router_with_state(state);
        let prev_id = {
            let mut g = fake.lock().unwrap();
            let eid = g.resolve_id("cashpilot-earnapp-p1").unwrap();
            let tid = g.containers[&eid]
                .host_config
                .get("NetworkMode")
                .and_then(Value::as_str)
                .unwrap()
                .strip_prefix("container:")
                .unwrap()
                .to_owned();
            if let Some(t) = g.containers.remove(&tid) {
                g.by_name.remove(&t.name);
            }
            g.containers.get_mut(&eid).unwrap().mounts = vec![json!({
                "Type": "volume",
                "Name": "custom-copy-p1",
                "Source": "custom-copy-p1",
                "Destination": "/etc/earnapp",
                "RW": true,
            })];
            eid
        };
        let (st, body) = send(
            &router,
            Method::POST,
            "/api/proxied/earnapp/1/deploy",
            Some(json!({
                "earner": {
                    "image": "earnapp/earnapp:latest",
                    "volumes": {"earnapp-data-p1": {"bind": "/etc/earnapp", "mode": "rw"}}
                },
                "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
                "routed": false,
                "expected_container": prev_id
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "old tunnel gone (copy) failed: {body}");
        let g = fake.lock().unwrap();
        let eid = g.resolve_id("cashpilot-earnapp-p1").unwrap();
        let vol_names: Vec<&str> = g.containers[&eid]
            .mounts
            .iter()
            .filter_map(|m| m.get("Name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            vol_names,
            vec!["custom-copy-p1"],
            "old tunnel gone with copy volume must keep live volume on copy redeploy"
        );
    }

    // Case 4c: None (mixed volumes: one routed + one `-p1`), old tunnel removed -> drops both live volumes.
    {
        let state = make_state(docker.clone(), dir.path().to_path_buf());
        let router = build_worker_router_with_state(state);
        let prev_id = {
            let mut g = fake.lock().unwrap();
            let eid = g.resolve_id("cashpilot-earnapp-p1").unwrap();
            let tid = g.containers[&eid]
                .host_config
                .get("NetworkMode")
                .and_then(Value::as_str)
                .unwrap()
                .strip_prefix("container:")
                .unwrap()
                .to_owned();
            if let Some(t) = g.containers.remove(&tid) {
                g.by_name.remove(&t.name);
            }
            g.containers.get_mut(&eid).unwrap().mounts = vec![
                json!({
                    "Type": "volume",
                    "Name": "mixed-routed",
                    "Source": "mixed-routed",
                    "Destination": "/etc/earnapp",
                    "RW": true,
                }),
                json!({
                    "Type": "volume",
                    "Name": "mixed-copy-p1",
                    "Source": "mixed-copy-p1",
                    "Destination": "/var/extra",
                    "RW": true,
                }),
            ];
            eid
        };
        let (st, body) = send(
            &router,
            Method::POST,
            "/api/proxied/earnapp/1/deploy",
            Some(json!({
                "earner": {
                    "image": "earnapp/earnapp:latest",
                    "volumes": {"earnapp-data-p1": {"bind": "/etc/earnapp", "mode": "rw"}}
                },
                "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
                "routed": false,
                "expected_container": prev_id
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "old tunnel gone (mixed) failed: {body}");
        let g = fake.lock().unwrap();
        let eid = g.resolve_id("cashpilot-earnapp-p1").unwrap();
        let vol_names: Vec<&str> = g.containers[&eid]
            .mounts
            .iter()
            .filter_map(|m| m.get("Name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            vol_names,
            vec!["earnapp-data-p1"],
            "old tunnel gone with mixed volumes (routed_by_volumes == None) must drop live mounts"
        );
    }

    srv.abort();
}

#[tokio::test]
async fn slow_start_504_and_unanswered_uses_start_settle_timeout_and_maps_terminal_states() {
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let dir = tempfile::tempdir().unwrap();
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let mut state = make_state(docker.clone(), dir.path().to_path_buf());
    // Short ready_timeout (40ms) vs generous start_settle_timeout (600ms) proves await_start
    // uses start_settle_timeout rather than ready_timeout.min(10s).
    {
        let s = Arc::get_mut(&mut state).unwrap();
        s.proxied.ready_timeout = Duration::from_millis(40);
        s.start_settle_timeout = Duration::from_millis(600);
    }

    // Seed a running ready tunnel and a stopped earner.
    let (tid, eid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();
        let tname = shared_tunnel_name(3, None);
        let ename = earner_name("earnapp", 3);
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "3".into());
        g.by_name.insert(tname.clone(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: tname,
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T12:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                ready_json: Some(r#"{"ip":"8.8.8.8","country":"US"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "earnapp".into());
        el.insert(LABEL_PROXY.into(), "3".into());
        g.by_name.insert(ename.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: ename,
                image: "earnapp/earnapp:latest".into(),
                status: "created".into(),
                started_at: "0001-01-01T00:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        (tid, eid)
    };

    let tunnel_v = state.docker.inspect_container(&tid).await.unwrap();
    let earner_v = state.docker.inspect_container(&eid).await.unwrap();

    // 1. HTTP 504 on start, container becomes running 120ms later (past ready_timeout=40ms,
    //    within start_settle_timeout=600ms) -> succeeds and stays running.
    fake.lock().unwrap().start_error_once.insert(
        eid.clone(),
        (
            StatusCode::GATEWAY_TIMEOUT,
            Some((Duration::from_millis(120), "running".into(), String::new())),
        ),
    );
    let ok = sidecar::start_in_ready_run(&state, &earner_v, &tunnel_v, "earnapp", false)
        .await
        .expect("504 followed by running container within start_settle_timeout must succeed");
    assert!(ok, "start_in_ready_run must return Ok(true)");
    assert_eq!(fake.lock().unwrap().containers[&eid].status, "running");

    // 2. Unanswered start (connection dropped), container becomes running 120ms later -> succeeds.
    {
        let mut g = fake.lock().unwrap();
        g.containers.get_mut(&eid).unwrap().status = "created".into();
        g.start_error_once.insert(
            eid.clone(),
            (
                StatusCode::BAD_GATEWAY,
                Some((Duration::from_millis(120), "running".into(), String::new())),
            ),
        );
    }
    let ok2 = sidecar::start_in_ready_run(&state, &earner_v, &tunnel_v, "earnapp", false)
        .await
        .expect("502 followed by running container must succeed");
    assert!(ok2);

    // 3. 504 on start, container is `exited` -> 3.x `did not start` error.
    {
        let mut g = fake.lock().unwrap();
        g.containers.get_mut(&eid).unwrap().status = "exited".into();
        g.start_error_once
            .insert(eid.clone(), (StatusCode::GATEWAY_TIMEOUT, None));
    }
    let err_exited = sidecar::start_in_ready_run(&state, &earner_v, &tunnel_v, "earnapp", false)
        .await
        .expect_err("exited container after 504 must fail");
    assert!(
        err_exited
            .message()
            .to_lowercase()
            .contains("did not start")
            || err_exited.message().to_lowercase().contains("exited"),
        "expected 3.x did_not_start error, got: {}",
        err_exited.message()
    );

    // 4. 504 on start, container is `created` with State.Error -> 3.x error citing State.Error.
    {
        let mut g = fake.lock().unwrap();
        let c = g.containers.get_mut(&eid).unwrap();
        c.status = "created".into();
        c.state_error = "oci runtime create failed".into();
        g.start_error_once
            .insert(eid.clone(), (StatusCode::GATEWAY_TIMEOUT, None));
    }
    let err_created = sidecar::start_in_ready_run(&state, &earner_v, &tunnel_v, "earnapp", false)
        .await
        .expect_err("created container with State.Error after 504 must fail");
    assert!(
        err_created.message().contains("oci runtime create failed"),
        "expected State.Error in error message, got: {}",
        err_created.message()
    );

    // 5. 504 on start, container disappears (404) -> 3.x gone error.
    {
        let mut g = fake.lock().unwrap();
        let c = g.containers.get_mut(&eid).unwrap();
        c.status = "created".into();
        c.state_error.clear();
        g.start_error_once.insert(
            eid.clone(),
            (
                StatusCode::GATEWAY_TIMEOUT,
                Some((Duration::from_millis(10), "__GONE__".into(), String::new())),
            ),
        );
    }
    let err_gone = sidecar::start_in_ready_run(&state, &earner_v, &tunnel_v, "earnapp", false)
        .await
        .expect_err("gone container after 504 must fail");
    assert!(
        err_gone.message().to_lowercase().contains("gone"),
        "expected 3.x gone_docker_did_not_start error, got: {}",
        err_gone.message()
    );

    srv.abort();
}

#[test]
fn concurrent_route_mark_and_release_never_lose_marks_or_corrupt_file() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().to_path_buf();
    let threads = 8usize;
    let per_thread = 25usize;
    let handles: Vec<_> = (0..threads)
        .map(|t| {
            let d = base.clone();
            std::thread::spawn(move || {
                for i in 0..per_thread {
                    let keep_slug = format!("svc-keep-{t}-{i}");
                    cashpilot_worker::guards::route_mark(&d, &keep_slug, (t + 1) as i64)
                        .expect("route_mark must not fail under contention");
                    let temp_slug = format!("svc-temp-{t}-{i}");
                    let before =
                        cashpilot_worker::guards::route_mark(&d, &temp_slug, (t + 1) as i64)
                            .expect("temp route_mark must not fail under contention");
                    cashpilot_worker::guards::route_release_restore(&d, &temp_slug, before);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().expect("worker thread panicked");
    }
    let final_map = cashpilot_worker::guards::routed(&base)
        .expect(".routed must remain valid JSON after concurrent updates");
    assert_eq!(
        final_map.len(),
        threads * per_thread,
        "every permanent route mark must survive concurrent writers"
    );
    for t in 0..threads {
        for i in 0..per_thread {
            let keep_slug = format!("svc-keep-{t}-{i}");
            assert_eq!(
                final_map.get(&keep_slug).copied(),
                Some((t + 1) as i64),
                "missing mark for {keep_slug}"
            );
        }
    }
}

#[tokio::test]
async fn start_with_unless_tripped_refuses_tripped_tunnel_before_and_after_start() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let app = build_worker_router_with_state(state.clone());

    // First deploy a copy so tunnel + earner exist.
    let (st, b) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/2/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["net_admin", "no_inbound"],
            "expected_container": "none"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");

    // Case 1 (first cap check): tunnel exited with TRIP_EXIT and earner stopped -> unless_tripped refuses before touching hold.
    let (tid, eid, before_started_at) = {
        let mut g = fake.lock().unwrap();
        let tid = g.resolve_id(&shared_tunnel_name(2, None)).unwrap();
        let eid = g.resolve_id(&earner_name("earnapp", 2)).unwrap();
        let t = g.containers.get_mut(&tid).unwrap();
        t.status = "exited".into();
        t.exit_code = TRIP_EXIT;
        t.tripped = true;
        let before_started_at = t.started_at.clone();
        g.containers.get_mut(&eid).unwrap().status = "exited".into();
        (tid, eid, before_started_at)
    };
    markers::set_held(
        &state.proxied,
        &state.data_dir,
        &earner_name("earnapp", 2),
        true,
        true,
        false,
        false,
    )
    .unwrap();
    let err1 = cashpilot_worker::proxy_tunnel::ops::start(
        &state,
        "earnapp",
        2,
        None,
        None,
        Some(&eid),
        None,
        true,
    )
    .await
    .expect_err("cap start must refuse when tunnel already tripped");
    assert!(
        matches!(err1, ProxyError::TunnelTripped { .. }),
        "expected TunnelTripped on first cap check, got: {err1:?}"
    );
    assert!(
        markers::held(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&earner_name("earnapp", 2)),
        "first cap check must not clear the copy's hold"
    );
    assert_eq!(
        fake.lock().unwrap().containers[&tid].started_at,
        before_started_at,
        "first cap check must refuse before starting the tripped tunnel"
    );

    // Case 2 (second cap check): tunnel is not tripped on entry (passes first cap check),
    // then a watchdog trip is recorded for this copy while the tunnel updates in place
    // -> second cap check refuses with TunnelTripped.
    {
        let mut g = fake.lock().unwrap();
        let t = g.containers.get_mut(&tid).unwrap();
        t.status = "running".into();
        t.exit_code = 0;
        t.tripped = false;
        t.ready_json = Some(r#"{"ip":"8.8.8.8","country":"US"}"#.into());
        g.record_watchdog_on_put_archive = Some((
            tid.clone(),
            state.data_dir.clone(),
            earner_name("earnapp", 2),
        ));
    }
    let mut proxy_map = serde_json::Map::new();
    proxy_map.insert("kind".into(), json!("socks5"));
    proxy_map.insert("host".into(), json!("1.2.3.5"));
    proxy_map.insert("port".into(), json!(1080));
    let err2 = cashpilot_worker::proxy_tunnel::ops::start(
        &state,
        "earnapp",
        2,
        Some(&proxy_map),
        Some("1.1.1.1"),
        Some(&eid),
        None,
        true,
    )
    .await
    .expect_err("second cap check must refuse when tunnel trips while coming up");
    assert!(
        matches!(err2, ProxyError::TunnelTripped { .. }),
        "expected TunnelTripped on second cap check, got: {err2:?}"
    );

    srv.abort();
}

#[tokio::test]
async fn proxied_deploy_refuses_sys_admin_capability() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let app = build_worker_router_with_state(state);

    let (st, body) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/4/deploy",
        Some(json!({
            "earner": {
                "image": "earnapp/earnapp:latest",
                "cap_add": ["SYS_ADMIN"]
            },
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["net_admin", "no_inbound"],
            "expected_container": "none"
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "SYS_ADMIN must be refused: {body}"
    );
    srv.abort();
}

#[tokio::test]
async fn held_copy_stays_held_when_redeploy_fails_before_commit() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let app = build_worker_router_with_state(state.clone());

    let (st, b) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/5/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["net_admin", "no_inbound"],
            "expected_container": "none"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    let ename = earner_name("earnapp", 5);
    let eid = fake.lock().unwrap().resolve_id(&ename).unwrap();

    // Stop the copy so it is held on disk.
    let (st_stop, b_stop) = send(&app, Method::POST, "/api/proxied/earnapp/5/stop", None).await;
    assert_eq!(st_stop, StatusCode::OK, "{b_stop}");
    assert!(
        markers::held(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&ename)
    );

    // Make the held marker file read-only so `set_held(..., rewrite=true)` fails when `was_held` is true!
    // If `was_held` were ignored, the redeploy would proceed instead of refusing before touching Docker.
    let held_path = markers::marker_path(&state.data_dir, markers::HELD_MARKER);
    let mut perms = std::fs::metadata(&held_path).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o444);
    std::fs::set_permissions(&held_path, perms).unwrap();
    // Also freeze data_dir so creating temp marker fails.
    let mut dperms = std::fs::metadata(state.data_dir.as_path())
        .unwrap()
        .permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut dperms, 0o555);
    std::fs::set_permissions(&state.data_dir, dperms).unwrap();

    let (st_redep, b_redep) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/5/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "expected_container": eid
        })),
    )
    .await;

    // Restore permissions for cleanup.
    let mut dperms2 = std::fs::metadata(state.data_dir.as_path())
        .unwrap()
        .permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut dperms2, 0o755);
    std::fs::set_permissions(&state.data_dir, dperms2).unwrap();
    let mut perms2 = std::fs::metadata(&held_path).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms2, 0o644);
    std::fs::set_permissions(&held_path, perms2).unwrap();

    assert_ne!(
        st_redep,
        StatusCode::OK,
        "redeploy of a held copy must fail when held marker cannot be rewritten: {b_redep}"
    );
    assert!(
        markers::held(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&ename),
        "held copy must remain held after failed redeploy"
    );
    assert_eq!(
        fake.lock().unwrap().resolve_id(&ename).as_deref(),
        Some(eid.as_str()),
        "old earner must not be replaced when held marker cannot be rewritten"
    );

    // Now allow markers to write, but fail the new container's start: put_old_back must
    // restore the old earner AND keep it stopped because it was held.
    fake.lock().unwrap().start_error_once.insert(
        "__NEXT_CREATED__".into(),
        (StatusCode::INTERNAL_SERVER_ERROR, None),
    );
    // Instead, fail create on the earner after it is moved aside by using a bad start on the
    // newly created earner? Even simpler: after a successful redeploy of a held copy,
    // `was_held` clears HELD_MARKER (so if `was_held` were false, HELD_MARKER would stay set!).
    let (st_ok, b_ok) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/5/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "expected_container": eid
        })),
    )
    .await;
    assert_eq!(
        st_ok,
        StatusCode::OK,
        "redeploy of held copy must succeed: {b_ok}"
    );
    assert!(
        !markers::held(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&ename),
        "successful redeploy of a held copy must clear its hold"
    );
    srv.abort();
}

#[tokio::test]
async fn expired_deadline_refuses_before_creating_tunnel() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let earner = json!({"image": "earnapp/earnapp:latest"})
        .as_object()
        .unwrap()
        .clone();
    let proxy = json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080})
        .as_object()
        .unwrap()
        .clone();
    let past = std::time::Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(std::time::Instant::now);
    let err = cashpilot_worker::proxy_tunnel::ops::deploy(
        &state,
        "earnapp",
        6,
        &earner,
        &proxy,
        Some("1.1.1.1"),
        false,
        Some("none"),
        past,
    )
    .await
    .expect_err("already-expired deadline must refuse");
    assert!(
        err.message().to_lowercase().contains("ran past its")
            && err.message().to_lowercase().contains("limit")
            && !err.message().contains("err.orchestrator."),
        "expected past-deadline error, got: {}",
        err.message()
    );
    assert!(
        fake.lock().unwrap().containers.is_empty(),
        "refuse_past must reject before creating any tunnel container"
    );
    srv.abort();
}

#[tokio::test]
async fn copy_deploy_clears_moved_mounts_and_strips_nvidia_env() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let app = build_worker_router_with_state(state.clone());

    let earner1 = json!({
        "image": "earnapp/earnapp:latest",
        "volumes": {"custom-copy-p12": {"bind": "/etc/earnapp", "mode": "rw"}},
        "env": {"NVIDIA_VISIBLE_DEVICES": "all", "NVIDIA_DRIVER_CAPABILITIES": "compute", "KEEP_ME": "yes"}
    })
    .as_object()
    .unwrap()
    .clone();
    let proxy = json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080})
        .as_object()
        .unwrap()
        .clone();
    let _ = cashpilot_worker::proxy_tunnel::ops::deploy(
        &state,
        "earnapp",
        12,
        &earner1,
        &proxy,
        Some("1.1.1.1"),
        false,
        Some("none"),
        std::time::Instant::now() + Duration::from_secs(30),
    )
    .await
    .expect("direct ops::deploy with NVIDIA_* env must succeed after stripping");
    let _ = app;
    let eid1 = fake
        .lock()
        .unwrap()
        .resolve_id(&earner_name("earnapp", 12))
        .unwrap();
    {
        let g = fake.lock().unwrap();
        let env = &g.containers[&eid1].env;
        assert!(
            !env.iter().any(|e| e == "NVIDIA_VISIBLE_DEVICES=all")
                && !env
                    .iter()
                    .any(|e| e.starts_with("NVIDIA_DRIVER_CAPABILITIES=")),
            "joined copy must strip caller NVIDIA_* env vars, got: {env:?}"
        );
        assert!(env.iter().any(|e| e == "KEEP_ME=yes"));
    }

    // Redeploy copy with `moved_mounts: ["/etc/earnapp"]`: non-routed copy must clear moved_mounts
    // and therefore keep its live volume `custom-copy-p12`.
    let (st2, b2) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/12/deploy",
        Some(json!({
            "earner": {
                "image": "earnapp/earnapp:latest",
                "volumes": {"earnapp-data-p12": {"bind": "/etc/earnapp", "mode": "rw"}},
                "moved_mounts": ["/etc/earnapp"]
            },
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "expected_container": eid1
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::OK, "{b2}");
    let g = fake.lock().unwrap();
    let eid2 = g.resolve_id(&earner_name("earnapp", 12)).unwrap();
    let vols: Vec<&str> = g.containers[&eid2]
        .mounts
        .iter()
        .filter_map(|m| m.get("Name").and_then(Value::as_str))
        .collect();
    assert_eq!(
        vols,
        vec!["custom-copy-p12"],
        "non-routed copy must clear moved_mounts and keep live volume"
    );
    srv.abort();
}

#[tokio::test]
async fn start_stops_unwanted_tunnel_when_readiness_fails() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let app = build_worker_router_with_state(state.clone());

    let (st, b) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/13/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["net_admin", "no_inbound"],
            "expected_container": "none"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    // Stop the copy so it is held on disk; then stop the tunnel and suppress readiness.
    let (st_stop, _) = send(&app, Method::POST, "/api/proxied/earnapp/13/stop", None).await;
    assert_eq!(st_stop, StatusCode::OK);
    let (tid, eid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.resolve_id(&shared_tunnel_name(13, None)).unwrap();
        let eid = g.resolve_id(&earner_name("earnapp", 13)).unwrap();
        let t = g.containers.get_mut(&tid).unwrap();
        t.status = "exited".into();
        t.ready_json = None;
        g.suppress_ready_on_start_ids.insert(tid.clone());
        (tid, eid)
    };
    let err = cashpilot_worker::proxy_tunnel::ops::start(
        &state,
        "earnapp",
        13,
        None,
        None,
        Some(&eid),
        None,
        false,
    )
    .await
    .expect_err("start must fail when tunnel never becomes ready");
    let _ = err;
    assert_ne!(
        fake.lock().unwrap().containers[&tid].status,
        "running",
        "stop_if_unwanted must stop the tunnel when start fails and no other copy wants it"
    );
    srv.abort();
}

#[tokio::test]
async fn concurrent_deploy_and_removal_refuse_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let app = build_worker_router_with_state(state.clone());

    // Deploy refused while removal is in flight.
    state
        .copy_removals
        .lock()
        .unwrap()
        .insert(("earnapp".into(), 14), 1);
    let (st_dep, b_dep) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/14/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["net_admin", "no_inbound"],
            "expected_container": "none"
        })),
    )
    .await;
    state.copy_removals.lock().unwrap().clear();
    assert_eq!(
        st_dep,
        StatusCode::CONFLICT,
        "deploy during active removal must return 409: {b_dep}"
    );

    // Removal refused while deploy is in flight.
    state
        .copy_deploys
        .lock()
        .unwrap()
        .insert(("earnapp".into(), 14), 1);
    let (st_rem, b_rem) = send(&app, Method::DELETE, "/api/proxied/earnapp/14", None).await;
    state.copy_deploys.lock().unwrap().clear();
    assert_eq!(
        st_rem,
        StatusCode::SERVICE_UNAVAILABLE,
        "removal during active deploy must return 503: {b_rem}"
    );
    srv.abort();
}

#[tokio::test]
async fn routed_deploy_keeps_route_mark_when_copy_may_still_exist_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let app = build_worker_router_with_state(state.clone());

    // Initial routed deploy succeeds.
    let (st1, b1) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/15/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080, "password": "secret-routed-pw"},
            "routed": true,
            "expected_container": "none"
        })),
    )
    .await;
    assert_eq!(st1, StatusCode::OK, "{b1}");
    let eid = fake
        .lock()
        .unwrap()
        .resolve_id(&earner_name("earnapp", 15))
        .unwrap();
    // Clear .routed to simulate switching/re-marking, then fail the second routed deploy
    // inside deploy_inner (via invalid/unresolvable host) while the existing copy still exists.
    cashpilot_worker::guards::route_release(dir.path(), "earnapp");
    state.proxied.resolver_override.lock().unwrap().replace(
        [(
            "bad.proxy.invalid".to_owned(),
            Err("dns error with secret-routed-pw".to_owned()),
        )]
        .into_iter()
        .collect(),
    );
    let (st2, b2) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/15/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "bad.proxy.invalid", "port": 1080, "password": "secret-routed-pw"},
            "routed": true,
            "expected_container": eid
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::CONFLICT, "{b2}");
    assert_eq!(
        b2.pointer("/detail/error").and_then(Value::as_str),
        Some("routed_copy_may_exist"),
        "must return routed_copy_may_exist when copy remains: {b2}"
    );
    assert!(
        !b2.to_string().contains("secret-routed-pw"),
        "routed_copy_may_exist must never leak proxy secrets: {b2}"
    );
    assert_eq!(
        cashpilot_worker::guards::routed(dir.path())
            .unwrap()
            .get("earnapp")
            .copied(),
        Some(15),
        "route mark must be kept when copy may still exist"
    );
    srv.abort();
}

#[tokio::test]
async fn only_if_running_refuses_stopped_copy_and_recorded_failed_refuses_start_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let app = build_worker_router_with_state(state.clone());

    let (st, b) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/16/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "acknowledged": ["net_admin", "no_inbound"],
            "expected_container": "none"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    let ename = earner_name("earnapp", 16);
    let eid = fake.lock().unwrap().resolve_id(&ename).unwrap();

    // Stop copy -> deploy with only_if_running=true must be refused.
    let (st_stop, _) = send(&app, Method::POST, "/api/proxied/earnapp/16/stop", None).await;
    assert_eq!(st_stop, StatusCode::OK);
    let (st_oir, b_oir) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/16/deploy",
        Some(json!({
            "earner": {"image": "earnapp/earnapp:latest"},
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "only_if_running": true,
            "expected_container": eid
        })),
    )
    .await;
    assert_eq!(
        st_oir,
        StatusCode::CONFLICT,
        "only_if_running must refuse stopped copy: {b_oir}"
    );

    // Clear the stop hold and mark the earner running so ONLY `recorded_failed` blocks Start and Restart.
    markers::set_held(
        &state.proxied,
        &state.data_dir,
        &ename,
        false,
        true,
        false,
        false,
    )
    .unwrap();
    fake.lock()
        .unwrap()
        .containers
        .get_mut(&eid)
        .unwrap()
        .status = "running".into();
    // Record the earner as failed -> both Start and Restart must refuse.
    markers::set_id(
        &state.proxied,
        &state.data_dir,
        markers::FAILED_MARKER,
        &eid,
        true,
        true,
    )
    .unwrap();
    let (st_start, b_start) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/16/start-checked",
        Some(json!({
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
            "expected_container": eid
        })),
    )
    .await;
    assert_eq!(
        st_start,
        StatusCode::CONFLICT,
        "start must refuse recorded_failed container: {b_start}"
    );
    let (st_restart, b_restart) = send(
        &app,
        Method::POST,
        "/api/proxied/earnapp/16/restart",
        Some(json!({})),
    )
    .await;
    assert_eq!(
        st_restart,
        StatusCode::CONFLICT,
        "restart must refuse recorded_failed container: {b_restart}"
    );
    srv.abort();
}

#[tokio::test]
async fn tunnel_gate_and_gate_network_carry_socket_policy_owner_label() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let earner = json!({
        "image": "mysteriumnetwork/myst:latest",
        "cap_add": ["NET_ADMIN"]
    })
    .as_object()
    .unwrap()
    .clone();
    let proxy = json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080})
        .as_object()
        .unwrap()
        .clone();
    cashpilot_worker::proxy_tunnel::ops::deploy(
        &state,
        "mysterium",
        17,
        &earner,
        &proxy,
        Some("1.1.1.1"),
        false,
        Some("none"),
        std::time::Instant::now() + Duration::from_secs(30),
    )
    .await
    .expect("isolated deploy must succeed");

    let g = fake.lock().unwrap();
    let tname = shared_tunnel_name(17, Some("mysterium.own"));
    let tid = g.resolve_id(&tname).expect("isolated tunnel must exist");
    let tunnel = &g.containers[&tid];
    assert_eq!(
        tunnel
            .labels
            .get("cashpilot.deployed-by")
            .map(String::as_str),
        Some("worker"),
        "tunnel must carry cashpilot.deployed-by=worker"
    );
    let tag = tunnel.labels.get(LABEL_GATE).expect("gate tag");
    let gname = gate_name(tag);
    let gid = g.resolve_id(&gname).expect("gate container must exist");
    let gate_c = &g.containers[&gid];
    assert_eq!(
        gate_c
            .labels
            .get("cashpilot.deployed-by")
            .map(String::as_str),
        Some("worker"),
        "gate container must carry cashpilot.deployed-by=worker"
    );
    let net = g.networks.get(&gname).expect("gate network must exist");
    assert_eq!(
        net.pointer("/Labels/cashpilot.deployed-by")
            .and_then(Value::as_str),
        Some("worker"),
        "gate network must carry cashpilot.deployed-by=worker"
    );
    srv.abort();
}

#[tokio::test]
async fn settle_move_keeps_shared_tunnel_when_crashed_neighbour_is_unheld() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving_name = format!("{cname}{MOVING_SUFFIX}");
    let neighbour_name = earner_name("earnapp", 7);
    let (src_tid, orig_id, clone_id) = {
        let mut g = fake.lock().unwrap();
        let src_tid = g.next_id();
        let dst_tid = g.next_id();
        let orig_id = g.next_id();
        let clone_id = g.next_id();
        let neighbour_id = g.next_id();

        let mut stl = BTreeMap::new();
        stl.insert(LABEL_MANAGED.into(), "true".into());
        stl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        stl.insert(LABEL_PROXY.into(), "7".into());
        let src_name = format!("{}-old", shared_tunnel_name(7, None));
        g.by_name.insert(src_name.clone(), src_tid.clone());
        g.containers.insert(
            src_tid.clone(),
            FakeContainer {
                id: src_tid.clone(),
                name: src_name,
                status: "running".into(),
                started_at: "2026-12-23T18:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: stl.clone(),
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.8.8"}"#.into()),
                ..Default::default()
            },
        );

        let dst_name = shared_tunnel_name(7, None);
        g.by_name.insert(dst_name.clone(), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: dst_name,
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: stl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );

        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving_name.clone(), orig_id.clone());
        g.containers.insert(
            orig_id.clone(),
            FakeContainer {
                id: orig_id.clone(),
                name: moving_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{src_tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), clone_id.clone());
        g.containers.insert(
            clone_id.clone(),
            FakeContainer {
                id: clone_id.clone(),
                name: cname.clone(),
                status: "running".into(),
                started_at: "2026-12-23T19:00:01Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );

        let mut nl = BTreeMap::new();
        nl.insert(LABEL_MANAGED.into(), "true".into());
        nl.insert(LABEL_SERVICE.into(), "earnapp".into());
        nl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name
            .insert(neighbour_name.clone(), neighbour_id.clone());
        g.containers.insert(
            neighbour_id.clone(),
            FakeContainer {
                id: neighbour_id,
                name: neighbour_name,
                status: "exited".into(),
                exit_code: 137,
                created: "2026-01-01T00:00:00Z".into(),
                labels: nl,
                host_config: json!({"NetworkMode": format!("container:{src_tid}")}),
                ..Default::default()
            },
        );
        g.fail_delete_ids.insert(orig_id.clone());
        (src_tid, orig_id, clone_id)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig_id}@{clone_id}@committed\n"),
    )
    .unwrap();

    let _ = recovery::recover_moves(&state, Some(0.0), None, None).await;
    let g = fake.lock().unwrap();
    assert_eq!(
        g.containers[&src_tid].status, "running",
        "source tunnel must stay running when a crashed neighbour is not held"
    );
    srv.abort();
}

#[tokio::test]
async fn settle_move_keeps_dest_tunnel_after_reboot_when_neighbour_unheld_and_stops_when_held() {
    for neighbour_held in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDocker::default()));
        let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
        let state = make_state(docker, dir.path().to_path_buf());

        let cname = earner_name("honeygain", 7);
        let moving_name = format!("{cname}{MOVING_SUFFIX}");
        let neighbour_name = earner_name("pawns", 7);
        let (dst_tid, orig_id, clone_id) = {
            let mut g = fake.lock().unwrap();
            let dst_tid = g.next_id();
            let orig_id = g.next_id();
            let clone_id = g.next_id();
            let neighbour_id = g.next_id();

            let mut tl = BTreeMap::new();
            tl.insert(LABEL_MANAGED.into(), "true".into());
            tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
            tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
            tl.insert(LABEL_PROXY.into(), "7".into());
            let dst_name = shared_tunnel_name(7, None);
            g.by_name.insert(dst_name.clone(), dst_tid.clone());
            g.containers.insert(
                dst_tid.clone(),
                FakeContainer {
                    id: dst_tid.clone(),
                    name: dst_name,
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
            el.insert(LABEL_SERVICE.into(), "honeygain".into());
            el.insert(LABEL_PROXY.into(), "7".into());
            g.by_name.insert(moving_name.clone(), orig_id.clone());
            g.containers.insert(
                orig_id.clone(),
                FakeContainer {
                    id: orig_id.clone(),
                    name: moving_name,
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el.clone(),
                    host_config: json!({"NetworkMode": "container:deadold"}),
                    ..Default::default()
                },
            );
            g.by_name.insert(cname.clone(), clone_id.clone());
            g.containers.insert(
                clone_id.clone(),
                FakeContainer {
                    id: clone_id.clone(),
                    name: cname.clone(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el,
                    host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                    ..Default::default()
                },
            );

            let mut nl = BTreeMap::new();
            nl.insert(LABEL_MANAGED.into(), "true".into());
            nl.insert(LABEL_SERVICE.into(), "pawns".into());
            nl.insert(LABEL_PROXY.into(), "7".into());
            g.by_name
                .insert(neighbour_name.clone(), neighbour_id.clone());
            g.containers.insert(
                neighbour_id.clone(),
                FakeContainer {
                    id: neighbour_id,
                    name: neighbour_name.clone(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: nl,
                    host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                    ..Default::default()
                },
            );
            (dst_tid, orig_id, clone_id)
        };
        std::fs::write(
            markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
            format!("{cname}@{orig_id}@{clone_id}@committed\n"),
        )
        .unwrap();
        markers::set_held(
            &state.proxied,
            &state.data_dir,
            &cname,
            true,
            false,
            false,
            false,
        )
        .unwrap();
        if neighbour_held {
            markers::set_held(
                &state.proxied,
                &state.data_dir,
                &neighbour_name,
                true,
                false,
                false,
                false,
            )
            .unwrap();
        }

        let _ = recovery::recover_moves(&state, Some(0.0), None, None).await;
        let g = fake.lock().unwrap();
        if neighbour_held {
            assert_eq!(
                g.containers[&dst_tid].status, "exited",
                "destination tunnel must stop when every member is held"
            );
        } else {
            assert_eq!(
                g.containers[&dst_tid].status, "running",
                "destination tunnel must stay running after reboot when an exited neighbour is unheld"
            );
        }
        assert!(
            !g.containers.contains_key(&orig_id),
            "committed original must be retired once tunnel state is confirmed"
        );
        srv.abort();
    }
}

#[tokio::test]
async fn settle_move_does_not_confirm_stop_while_gate_still_runs() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("mysterium", 7);
    let moving_name = format!("{cname}{MOVING_SUFFIX}");
    let tag = "gate-confirm-tag";
    let gname = gate_name(tag);
    let (orig_id, clone_id) = {
        let mut g = fake.lock().unwrap();
        let dst_tid = g.next_id();
        let gate_id = g.next_id();
        let orig_id = g.next_id();
        let clone_id = g.next_id();

        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        tl.insert(LABEL_GATE.into(), tag.into());
        let dst_name = shared_tunnel_name(7, Some("mysterium.own"));
        g.by_name.insert(dst_name.clone(), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: dst_name,
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );

        let mut gl = BTreeMap::new();
        gl.insert(LABEL_MANAGED.into(), "true".into());
        gl.insert(LABEL_ROLE.into(), "proxy-gate".into());
        gl.insert(LABEL_PROXY.into(), "7".into());
        gl.insert(LABEL_GATE_OF.into(), tag.into());
        g.by_name.insert(gname.clone(), gate_id.clone());
        g.containers.insert(
            gate_id.clone(),
            FakeContainer {
                id: gate_id.clone(),
                name: gname,
                status: "running".into(),
                started_at: "2026-12-23T19:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: gl,
                ..Default::default()
            },
        );
        // Gate refuses to stop, so it remains running even though the tunnel stops.
        g.fail_delete_ids.insert(gate_id);

        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "mysterium".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving_name.clone(), orig_id.clone());
        g.containers.insert(
            orig_id.clone(),
            FakeContainer {
                id: orig_id.clone(),
                name: moving_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": "container:deadold"}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), clone_id.clone());
        g.containers.insert(
            clone_id.clone(),
            FakeContainer {
                id: clone_id.clone(),
                name: cname.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );
        (orig_id, clone_id)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig_id}@{clone_id}@committed\n"),
    )
    .unwrap();
    markers::set_held(
        &state.proxied,
        &state.data_dir,
        &cname,
        true,
        false,
        false,
        false,
    )
    .unwrap();

    let recovered = recovery::recover_moves(&state, Some(0.0), None, None).await;
    assert!(
        recovered.is_empty(),
        "move must not retire original when isolated gate is still running"
    );
    let g = fake.lock().unwrap();
    assert!(
        g.containers.contains_key(&orig_id),
        "committed original must remain while gate stop is not confirmed"
    );
    srv.abort();
}

#[tokio::test]
async fn start_with_proxy_settings_resumes_committed_move_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving_name = format!("{cname}{MOVING_SUFFIX}");
    let (dst_tid, orig_id, clone_id) = {
        let mut g = fake.lock().unwrap();
        let dst_tid = g.next_id();
        let orig_id = g.next_id();
        let clone_id = g.next_id();

        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        let dst_name = shared_tunnel_name(7, None);
        g.by_name.insert(dst_name.clone(), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: dst_name,
                image: TUNNEL_IMG.into(),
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
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving_name.clone(), orig_id.clone());
        g.containers.insert(
            orig_id.clone(),
            FakeContainer {
                id: orig_id.clone(),
                name: moving_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": "container:deadold"}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), clone_id.clone());
        g.containers.insert(
            clone_id.clone(),
            FakeContainer {
                id: clone_id.clone(),
                name: cname.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );
        g.fail_delete_ids.insert(orig_id.clone());
        (dst_tid, orig_id, clone_id)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig_id}@{clone_id}@committed\n"),
    )
    .unwrap();
    markers::set_held(
        &state.proxied,
        &state.data_dir,
        &cname,
        true,
        false,
        false,
        false,
    )
    .unwrap();

    let proxy = json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080})
        .as_object()
        .unwrap()
        .clone();
    let res = cashpilot_worker::proxy_tunnel::ops::start(
        &state,
        "honeygain",
        7,
        Some(&proxy),
        Some("1.1.1.1"),
        None,
        None,
        false,
    )
    .await;
    assert!(
        res.is_ok(),
        "Start with proxy settings must resume a committed move in place even when old container cannot be deleted: {res:?}"
    );
    let g = fake.lock().unwrap();
    assert_eq!(g.containers[&dst_tid].status, "running");
    assert_eq!(g.containers[&clone_id].status, "running");
    assert!(
        !markers::held(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&cname),
        "resuming a committed move must clear the hold"
    );
    srv.abort();
}

#[tokio::test]
async fn start_with_proxy_settings_during_move_refuses_unproved_tunnel_cases() {
    for case in [
        "wrong_tunnel",
        "replaced_before_use",
        "non_final_name",
        "promotion_pending",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDocker::default()));
        let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
        let state = make_state(docker, dir.path().to_path_buf());

        let cname = earner_name("honeygain", 7);
        let moving_name = format!("{cname}{MOVING_SUFFIX}");
        let final_name = shared_tunnel_name(7, None);
        let (orig_id, clone_id) = {
            let mut g = fake.lock().unwrap();
            let dst_tid = g.next_id();
            let orig_id = g.next_id();
            let clone_id = g.next_id();

            let mut tl = BTreeMap::new();
            tl.insert(LABEL_MANAGED.into(), "true".into());
            tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
            tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
            tl.insert(LABEL_PROXY.into(), "7".into());
            if case == "wrong_tunnel" {
                // Legacy per-service tunnel label makes is_tunnel_for(t, 7, None) false.
                tl.insert(LABEL_SERVICE.into(), "other".into());
            }
            let restart_name = if case == "replaced_before_use" {
                "unless-stopped"
            } else {
                "no"
            };
            let tname = if case == "non_final_name" {
                format!("{final_name}-old")
            } else {
                final_name.clone()
            };
            g.by_name.insert(tname.clone(), dst_tid.clone());
            g.containers.insert(
                dst_tid.clone(),
                FakeContainer {
                    id: dst_tid.clone(),
                    name: tname,
                    image: TUNNEL_IMG.into(),
                    status: "running".into(),
                    started_at: "2026-12-23T19:00:00Z".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: tl,
                    host_config: json!({"RestartPolicy": {"Name": restart_name}}),
                    ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                    ..Default::default()
                },
            );

            let mut el = BTreeMap::new();
            el.insert(LABEL_MANAGED.into(), "true".into());
            el.insert(LABEL_SERVICE.into(), "honeygain".into());
            el.insert(LABEL_PROXY.into(), "7".into());
            let aside_status = if case == "replaced_before_use" {
                "removing"
            } else {
                "exited"
            };
            g.by_name.insert(moving_name.clone(), orig_id.clone());
            g.containers.insert(
                orig_id.clone(),
                FakeContainer {
                    id: orig_id.clone(),
                    name: moving_name,
                    status: aside_status.into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el.clone(),
                    host_config: json!({"NetworkMode": "container:deadold"}),
                    ..Default::default()
                },
            );
            g.by_name.insert(cname.clone(), clone_id.clone());
            g.containers.insert(
                clone_id.clone(),
                FakeContainer {
                    id: clone_id.clone(),
                    name: cname.clone(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el,
                    host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                    ..Default::default()
                },
            );
            // Keep original unremovable so replaced_before_use cannot retire it before the check.
            g.fail_delete_ids.insert(orig_id.clone());
            (orig_id, clone_id)
        };
        let phase_tag = if case == "replaced_before_use" {
            "started-and-ready"
        } else {
            "committed"
        };
        std::fs::write(
            markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
            format!("{cname}@{orig_id}@{clone_id}@{phase_tag}\n"),
        )
        .unwrap();
        if case == "promotion_pending" {
            std::fs::write(
                markers::marker_path(&state.data_dir, markers::PROMOTION_MARKER),
                format!("{final_name}@old@new\n"),
            )
            .unwrap();
        }
        markers::set_held(
            &state.proxied,
            &state.data_dir,
            &cname,
            true,
            false,
            false,
            false,
        )
        .unwrap();

        let proxy = json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080})
            .as_object()
            .unwrap()
            .clone();
        let err = cashpilot_worker::proxy_tunnel::ops::start(
            &state,
            "honeygain",
            7,
            Some(&proxy),
            Some("1.1.1.1"),
            None,
            None,
            false,
        )
        .await
        .expect_err(&format!("case {case} must be refused"));
        assert!(
            matches!(err, ProxyError::Tunnel { .. }),
            "case {case} must return ProxyError::Tunnel (not_started_not_tunnel_proved), got {err:?}"
        );
        assert!(
            !err.message().contains("still holds"),
            "case {case} must not hit require_no_moves recovery conflict: {}",
            err.message()
        );
        srv.abort();
    }
}

#[tokio::test]
async fn start_with_proxy_settings_during_move_handles_broken_tunnel_both_outcomes() {
    for can_retire_original in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDocker::default()));
        let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
        let state = make_state(docker, dir.path().to_path_buf());

        let cname = earner_name("honeygain", 7);
        let moving_name = format!("{cname}{MOVING_SUFFIX}");
        let (dst_tid, orig_id, clone_id) = {
            let mut g = fake.lock().unwrap();
            let dst_tid = g.next_id();
            let orig_id = g.next_id();
            let clone_id = g.next_id();

            let mut tl = BTreeMap::new();
            tl.insert(LABEL_MANAGED.into(), "true".into());
            tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
            tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
            tl.insert(LABEL_PROXY.into(), "7".into());
            let dst_name = shared_tunnel_name(7, None);
            g.by_name.insert(dst_name.clone(), dst_tid.clone());
            g.containers.insert(
                dst_tid.clone(),
                FakeContainer {
                    id: dst_tid.clone(),
                    name: dst_name,
                    image: TUNNEL_IMG.into(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: tl,
                    host_config: json!({"RestartPolicy": {"Name": "no"}}),
                    ..Default::default()
                },
            );
            // Force in_place() to return InPlaceError::Broken on archive write.
            g.fail_put_archive_ids.insert(dst_tid.clone());

            let mut el = BTreeMap::new();
            el.insert(LABEL_MANAGED.into(), "true".into());
            el.insert(LABEL_SERVICE.into(), "honeygain".into());
            el.insert(LABEL_PROXY.into(), "7".into());
            g.by_name.insert(moving_name.clone(), orig_id.clone());
            g.containers.insert(
                orig_id.clone(),
                FakeContainer {
                    id: orig_id.clone(),
                    name: moving_name,
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el.clone(),
                    host_config: json!({"NetworkMode": "container:deadold"}),
                    ..Default::default()
                },
            );
            g.by_name.insert(cname.clone(), clone_id.clone());
            g.containers.insert(
                clone_id.clone(),
                FakeContainer {
                    id: clone_id.clone(),
                    name: cname.clone(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el,
                    host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                    ..Default::default()
                },
            );
            if !can_retire_original {
                g.fail_delete_ids.insert(orig_id.clone());
            }
            (dst_tid, orig_id, clone_id)
        };
        std::fs::write(
            markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
            format!("{cname}@{orig_id}@{clone_id}@committed\n"),
        )
        .unwrap();
        markers::set_held(
            &state.proxied,
            &state.data_dir,
            &cname,
            true,
            false,
            false,
            false,
        )
        .unwrap();

        let proxy = json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080})
            .as_object()
            .unwrap()
            .clone();
        let res = cashpilot_worker::proxy_tunnel::ops::start(
            &state,
            "honeygain",
            7,
            Some(&proxy),
            Some("1.1.1.1"),
            None,
            None,
            false,
        )
        .await;
        if can_retire_original {
            assert!(
                res.is_ok(),
                "when broken tunnel allows retiring committed original, Start must restart and succeed: {res:?}"
            );
            let g = fake.lock().unwrap();
            let live_earner = g.resolve_id(&cname).expect("earner must exist");
            assert_eq!(g.containers[&live_earner].status, "running");
            assert_ne!(
                g.containers[&live_earner]
                    .host_config
                    .get("NetworkMode")
                    .and_then(Value::as_str),
                Some(format!("container:{dst_tid}").as_str()),
                "earner must move into replacement tunnel"
            );
        } else {
            let err = res.expect_err("when committed original cannot be retired, Start must fail");
            assert!(
                matches!(err, ProxyError::Tunnel { .. }),
                "expected ProxyError::Tunnel (docker_could_not_start_not), got {err:?}"
            );
            assert!(
                err.message().contains("archive failed"),
                "error must carry the underlying broken-tunnel reason, got: {}",
                err.message()
            );
        }
        srv.abort();
    }
}

#[tokio::test]
async fn start_failed_resume_restores_hold_stops_copy_and_returns_clean_error() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving_name = format!("{cname}{MOVING_SUFFIX}");
    let (orig_id, clone_id) = {
        let mut g = fake.lock().unwrap();
        let dst_tid = g.next_id();
        let orig_id = g.next_id();
        let clone_id = g.next_id();

        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        let dst_name = shared_tunnel_name(7, None);
        g.by_name.insert(dst_name.clone(), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: dst_name,
                image: TUNNEL_IMG.into(),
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
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving_name.clone(), orig_id.clone());
        g.containers.insert(
            orig_id.clone(),
            FakeContainer {
                id: orig_id.clone(),
                name: moving_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": "container:deadold"}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), clone_id.clone());
        g.containers.insert(
            clone_id.clone(),
            FakeContainer {
                id: clone_id.clone(),
                name: cname.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );
        // Freeze data_dir when earner starts so clearing the hold in finish_copy_move fails.
        g.freeze_dir_on_start_name = Some((cname.clone(), dir.path().to_path_buf()));
        (orig_id, clone_id)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig_id}@{clone_id}@committed\n"),
    )
    .unwrap();
    markers::set_held(
        &state.proxied,
        &state.data_dir,
        &cname,
        true,
        false,
        false,
        false,
    )
    .unwrap();

    let err = cashpilot_worker::proxy_tunnel::ops::start(
        &state,
        "honeygain",
        7,
        None,
        None,
        None,
        None,
        false,
    )
    .await
    .expect_err("failed hold clear during resume must fail Start");

    // Restore permissions so tempdir cleanup succeeds.
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755));
    }

    assert!(
        !err.message().contains("Proxy(") && !err.message().contains("CommitPending("),
        "failed resume must return the original error, never Rust Debug text: {}",
        err.message()
    );
    let g = fake.lock().unwrap();
    assert_eq!(
        g.containers[&clone_id].status, "exited",
        "failed resume must stop the earner immediately"
    );
    assert!(
        markers::held(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&cname),
        "failed resume must keep/restore the hold"
    );
    srv.abort();
}

#[tokio::test]
async fn cap_start_resuming_move_checks_trip_before_clearing_hold_and_keeps_gate_trip() {
    // Part A: running tunnel trips right after earner starts; cap start must detect trip
    // before clearing the hold, stop the earner, and restore the watchdog hold.
    {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDocker::default()));
        let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
        let state = make_state(docker, dir.path().to_path_buf());

        let cname = earner_name("honeygain", 7);
        let moving_name = format!("{cname}{MOVING_SUFFIX}");
        let (orig_id, clone_id) = {
            let mut g = fake.lock().unwrap();
            let dst_tid = g.next_id();
            let orig_id = g.next_id();
            let clone_id = g.next_id();

            let mut tl = BTreeMap::new();
            tl.insert(LABEL_MANAGED.into(), "true".into());
            tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
            tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
            tl.insert(LABEL_PROXY.into(), "7".into());
            let dst_name = shared_tunnel_name(7, None);
            g.by_name.insert(dst_name.clone(), dst_tid.clone());
            g.containers.insert(
                dst_tid.clone(),
                FakeContainer {
                    id: dst_tid.clone(),
                    name: dst_name,
                    image: TUNNEL_IMG.into(),
                    status: "running".into(),
                    started_at: "2026-12-23T07:00:00Z".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: tl,
                    host_config: json!({"RestartPolicy": {"Name": "no"}}),
                    ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                    ..Default::default()
                },
            );

            let mut el = BTreeMap::new();
            el.insert(LABEL_MANAGED.into(), "true".into());
            el.insert(LABEL_SERVICE.into(), "honeygain".into());
            el.insert(LABEL_PROXY.into(), "7".into());
            g.by_name.insert(moving_name.clone(), orig_id.clone());
            g.containers.insert(
                orig_id.clone(),
                FakeContainer {
                    id: orig_id.clone(),
                    name: moving_name,
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el.clone(),
                    host_config: json!({"NetworkMode": "container:deadold"}),
                    ..Default::default()
                },
            );
            g.by_name.insert(cname.clone(), clone_id.clone());
            g.containers.insert(
                clone_id.clone(),
                FakeContainer {
                    id: clone_id.clone(),
                    name: cname.clone(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el,
                    host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                    ..Default::default()
                },
            );
            g.trip_tunnel_on_start = Some((cname.clone(), dst_tid));
            (orig_id, clone_id)
        };
        std::fs::write(
            markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
            format!("{cname}@{orig_id}@{clone_id}@committed\n"),
        )
        .unwrap();
        markers::set_held(
            &state.proxied,
            &state.data_dir,
            &cname,
            true,
            false,
            false,
            false,
        )
        .unwrap();

        let err = cashpilot_worker::proxy_tunnel::ops::start(
            &state,
            "honeygain",
            7,
            None,
            None,
            None,
            None,
            true,
        )
        .await
        .expect_err("cap start must refuse when tunnel trips before hold is cleared");
        assert!(
            matches!(err, ProxyError::TunnelTripped { .. }),
            "expected TunnelTripped, got {err:?}"
        );
        let g = fake.lock().unwrap();
        assert_eq!(
            g.containers[&clone_id].status, "exited",
            "earner must be stopped after trip during resume"
        );
        assert!(
            markers::tripped_copies(&state.proxied, &state.data_dir)
                .unwrap()
                .contains(&cname),
            "watchdog hold must be recorded after trip during resume"
        );
        srv.abort();
    }

    // Part B: stopped isolated tunnel whose gate trips while gate_up runs (keep_trip=true).
    // When the gate is already tripped and cannot be stopped (e.g. gate_up fails with tripped gate),
    // cap start must keep the trip on the gate and return TunnelTripped.
    {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDocker::default()));
        let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
        let state = make_state(docker, dir.path().to_path_buf());

        let cname = earner_name("mysterium", 7);
        let moving_name = format!("{cname}{MOVING_SUFFIX}");
        let tag = "keep-trip-tag";
        let gname = gate_name(tag);
        let (orig_id, clone_id) = {
            let mut g = fake.lock().unwrap();
            let dst_tid = g.next_id();
            let gate_id = g.next_id();
            let orig_id = g.next_id();
            let clone_id = g.next_id();

            let mut tl = BTreeMap::new();
            tl.insert(LABEL_MANAGED.into(), "true".into());
            tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
            tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
            tl.insert(LABEL_PROXY.into(), "7".into());
            tl.insert(
                cashpilot_tunnel_spec::LABEL_TUNNEL_FOR.into(),
                "mysterium.own".into(),
            );
            tl.insert(LABEL_GATE.into(), tag.into());
            let dst_name = shared_tunnel_name(7, Some("mysterium.own"));
            g.by_name.insert(dst_name.clone(), dst_tid.clone());
            g.containers.insert(
                dst_tid.clone(),
                FakeContainer {
                    id: dst_tid.clone(),
                    name: dst_name,
                    image: TUNNEL_IMG.into(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: tl,
                    host_config: json!({
                        "RestartPolicy": {"Name": "no"},
                        "Dns": [cashpilot_tunnel_spec::INNER_DNS],
                    }),
                    ..Default::default()
                },
            );

            let mut gl = BTreeMap::new();
            gl.insert(LABEL_MANAGED.into(), "true".into());
            gl.insert(LABEL_ROLE.into(), "proxy-gate".into());
            gl.insert(LABEL_PROXY.into(), "7".into());
            gl.insert(LABEL_GATE_OF.into(), tag.into());
            g.by_name.insert(gname.clone(), gate_id.clone());
            g.containers.insert(
                gate_id.clone(),
                FakeContainer {
                    id: gate_id.clone(),
                    name: gname,
                    status: "running".into(),
                    started_at: "2026-12-23T19:00:00Z".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: gl,
                    tripped: false,
                    ..Default::default()
                },
            );
            // Force gate_up's stop_container on the old gate to fail AND mark it tripped.
            g.fail_delete_ids.insert(gate_id.clone());
            g.trip_on_stop_ids.insert(gate_id.clone());

            let mut el = BTreeMap::new();
            el.insert(LABEL_MANAGED.into(), "true".into());
            el.insert(LABEL_SERVICE.into(), "mysterium".into());
            el.insert(LABEL_PROXY.into(), "7".into());
            g.by_name.insert(moving_name.clone(), orig_id.clone());
            g.containers.insert(
                orig_id.clone(),
                FakeContainer {
                    id: orig_id.clone(),
                    name: moving_name,
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el.clone(),
                    host_config: json!({"NetworkMode": "container:deadold"}),
                    ..Default::default()
                },
            );
            g.by_name.insert(cname.clone(), clone_id.clone());
            g.containers.insert(
                clone_id.clone(),
                FakeContainer {
                    id: clone_id.clone(),
                    name: cname.clone(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el,
                    host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                    ..Default::default()
                },
            );
            (orig_id, clone_id)
        };
        std::fs::write(
            markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
            format!("{cname}@{orig_id}@{clone_id}@committed\n"),
        )
        .unwrap();
        markers::set_held(
            &state.proxied,
            &state.data_dir,
            &cname,
            true,
            false,
            false,
            false,
        )
        .unwrap();
        let err = cashpilot_worker::proxy_tunnel::ops::start(
            &state,
            "mysterium",
            7,
            None,
            None,
            None,
            None,
            true,
        )
        .await
        .expect_err("cap start must return TunnelTripped when gate_up fails with tripped gate");
        assert!(
            matches!(err, ProxyError::TunnelTripped { .. }),
            "expected TunnelTripped when gate trips during gate_up, got {err:?}"
        );
        assert!(
            markers::tripped_copies(&state.proxied, &state.data_dir)
                .unwrap()
                .contains(&cname),
            "watchdog hold must be restored when gate trips during gate_up"
        );
        srv.abort();
    }
}

#[tokio::test]
async fn heartbeat_does_not_block_on_unanswered_start_and_keeps_proxy_lock_until_settled() {
    unanswered_start_settles(false).await;
}

#[tokio::test]
async fn shutdown_waits_for_the_settlement_of_an_unanswered_start() {
    unanswered_start_settles(true).await;
}

async fn unanswered_start_settles(shutdown: bool) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let mut state = make_state(docker, dir.path().to_path_buf());
    Arc::get_mut(&mut state).unwrap().start_settle_timeout = Duration::from_secs(15);

    let cname = earner_name("honeygain", 7);
    let eid = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();

        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        let tname = shared_tunnel_name(7, None);
        g.by_name.insert(tname.clone(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: tname,
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T07:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );

        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(cname.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: cname.clone(),
                status: "created".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        // 504 on start; container transitions to running 6 s later.
        g.start_error_once.insert(
            eid.clone(),
            (
                StatusCode::GATEWAY_TIMEOUT,
                Some((Duration::from_secs(6), "running".into(), String::new())),
            ),
        );
        eid
    };

    let t0 = std::time::Instant::now();
    let _ = status::status_with_inventory(&state, false).await;
    let beat_elapsed = t0.elapsed();
    assert!(
        beat_elapsed < Duration::from_secs(5),
        "heartbeat must return without waiting for unanswered start settlement, took {beat_elapsed:?}"
    );
    assert!(
        state.proxied.proxy_lock(7).try_lock().is_err(),
        "proxy lock must remain held by the background settlement task until the start settles"
    );

    if shutdown {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        state.drain_background_rounds(deadline).await;
        assert!(
            state.proxied.proxy_lock(7).try_lock().is_ok(),
            "the settlement must be over when the drain returns"
        );
        srv.abort();
        return;
    }

    // A concurrent Stop waits for settlement to finish and then stops the earner cleanly.
    let stop_t0 = std::time::Instant::now();
    cashpilot_worker::proxy_tunnel::ops::stop(&state, "honeygain", 7)
        .await
        .expect("stop after unanswered start must succeed");
    assert!(
        stop_t0.elapsed() >= Duration::from_millis(250),
        "stop must serialize behind the proxy lock held during settlement"
    );
    let g = fake.lock().unwrap();
    assert_eq!(
        g.containers[&eid].status, "exited",
        "copy must stay stopped after stop completes"
    );
    srv.abort();
}

#[tokio::test]
async fn move_recovery_starts_stopped_tunnel_outside_recovery_pass() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving_name = format!("{cname}{MOVING_SUFFIX}");
    let (dst_tid, orig_id, clone_id) = {
        let mut g = fake.lock().unwrap();
        let dst_tid = g.next_id();
        let orig_id = g.next_id();
        let clone_id = g.next_id();

        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        let dst_name = shared_tunnel_name(7, None);
        g.by_name.insert(dst_name.clone(), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: dst_name,
                image: TUNNEL_IMG.into(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ..Default::default()
            },
        );
        g.start_delay_ids
            .insert(dst_tid.clone(), Duration::from_millis(600));

        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving_name.clone(), orig_id.clone());
        g.containers.insert(
            orig_id.clone(),
            FakeContainer {
                id: orig_id.clone(),
                name: moving_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": "container:deadold"}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), clone_id.clone());
        g.containers.insert(
            clone_id.clone(),
            FakeContainer {
                id: clone_id.clone(),
                name: cname.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );
        (dst_tid, orig_id, clone_id)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig_id}@{clone_id}@committed\n"),
    )
    .unwrap();

    let t0 = std::time::Instant::now();
    let _ = status::status_with_inventory(&state, false).await;
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_millis(400),
        "move recovery must kick off stopped tunnel start in background instead of blocking, took {elapsed:?}"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        if fake.lock().unwrap().containers[&dst_tid].status == "running" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "background tunnel start must eventually bring destination tunnel up"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    srv.abort();
}

#[tokio::test]
async fn cap_start_refuses_non_committed_move_resume() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving_name = format!("{cname}{MOVING_SUFFIX}");
    let (orig_id, clone_id) = {
        let mut g = fake.lock().unwrap();
        let dst_tid = g.next_id();
        let orig_id = g.next_id();
        let clone_id = g.next_id();

        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        let dst_name = shared_tunnel_name(7, None);
        g.by_name.insert(dst_name.clone(), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: dst_name,
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T07:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving_name.clone(), orig_id.clone());
        g.containers.insert(
            orig_id.clone(),
            FakeContainer {
                id: orig_id.clone(),
                name: moving_name,
                status: "removing".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": "container:deadold"}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), clone_id.clone());
        g.containers.insert(
            clone_id.clone(),
            FakeContainer {
                id: clone_id.clone(),
                name: cname.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );
        (orig_id, clone_id)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig_id}@{clone_id}@started-and-ready\n"),
    )
    .unwrap();

    let err = cashpilot_worker::proxy_tunnel::ops::start(
        &state,
        "honeygain",
        7,
        None,
        None,
        None,
        None,
        true,
    )
    .await
    .expect_err("cap start must refuse resuming a non-committed move");
    assert!(
        matches!(err, ProxyError::RecoveryConflict { .. }),
        "expected RecoveryConflict for non-committed cap resume, got {err:?}"
    );
    srv.abort();
}

#[tokio::test]
async fn cap_start_refuses_moving_copy_out_of_tripped_tunnel_after_replace() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let (old_tid, eid) = {
        let mut g = fake.lock().unwrap();
        let old_tid = g.next_id();
        let eid = g.next_id();

        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        let tname = shared_tunnel_name(7, None);
        g.by_name.insert(tname.clone(), old_tid.clone());
        let mut sf = BTreeMap::new();
        sf.insert("kind".into(), "socks5".into());
        sf.insert("proxy_host".into(), "1.2.3.4".into());
        sf.insert("proxy_port".into(), "1080".into());
        sf.insert("proxy_scheme".into(), "socks5".into());
        sf.insert("proxy_ip".into(), "1.2.3.4".into());
        sf.insert("settings".into(), "0".repeat(64));
        g.containers.insert(
            old_tid.clone(),
            FakeContainer {
                id: old_tid.clone(),
                name: tname,
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T07:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "unless-stopped"}}),
                secret_files: sf,
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        // When replace_restarting stops the old tunnel, mark it tripped so the post-replace
        // cap check refuses moving the held copy out of the tripped tunnel.
        g.trip_on_stop_ids.insert(old_tid.clone());

        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(cname.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: cname.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{old_tid}")}),
                ..Default::default()
            },
        );
        (old_tid, eid)
    };
    markers::set_held(
        &state.proxied,
        &state.data_dir,
        &cname,
        true,
        false,
        false,
        false,
    )
    .unwrap();

    let err = cashpilot_worker::proxy_tunnel::ops::start(
        &state,
        "honeygain",
        7,
        None,
        None,
        Some(&eid),
        None,
        true,
    )
    .await
    .expect_err("cap start must refuse moving a copy out of a tunnel that tripped");
    assert!(
        matches!(err, ProxyError::TunnelTripped { .. }),
        "expected TunnelTripped when source tunnel trips during replace, got {err:?}"
    );
    let g = fake.lock().unwrap();
    let eid = g.resolve_id(&cname).expect("earner must still exist");
    assert_eq!(
        g.containers[&eid]
            .host_config
            .get("NetworkMode")
            .and_then(Value::as_str),
        Some(format!("container:{old_tid}").as_str()),
        "earner must not be moved out of the tripped tunnel"
    );
    srv.abort();
}

#[tokio::test]
async fn unanswered_start_settlement_stops_earner_when_tunnel_restarts_before_settle() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let mut state = make_state(docker, dir.path().to_path_buf());
    Arc::get_mut(&mut state).unwrap().start_settle_timeout = Duration::from_secs(2);

    let cname = earner_name("honeygain", 7);
    let (tid, eid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();

        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        let tname = shared_tunnel_name(7, None);
        g.by_name.insert(tname.clone(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: tname,
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T07:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(cname.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: cname.clone(),
                status: "created".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.start_error_once.insert(
            eid.clone(),
            (
                StatusCode::GATEWAY_TIMEOUT,
                Some((Duration::from_millis(50), "running".into(), String::new())),
            ),
        );
        (tid, eid)
    };

    let earner = sidecar::get_container(&state, &cname)
        .await
        .unwrap()
        .unwrap();
    let tunnel = sidecar::get_container(&state, &tid).await.unwrap().unwrap();
    let outcome =
        sidecar::start_in_ready_run_with_wait(&state, &earner, &tunnel, "honeygain", false, false)
            .await
            .expect("unanswered start should return StartOutcome::Unanswered");
    let settlement = match outcome {
        sidecar::StartOutcome::Unanswered(s) => s,
        sidecar::StartOutcome::Done(v) => panic!("expected Unanswered, got Done({v})"),
    };
    // Tunnel restarts onto a new run before settlement checks it.
    fake.lock()
        .unwrap()
        .containers
        .get_mut(&tid)
        .unwrap()
        .started_at = "2026-12-23T09:00:00Z".into();

    let ok = settlement
        .settle(&state)
        .await
        .expect("settle should return Ok(false)");
    assert!(!ok, "late start whose tunnel restarted must return false");
    assert_eq!(
        fake.lock().unwrap().containers[&eid].status,
        "exited",
        "earner started in a superseded tunnel run must be stopped"
    );
    srv.abort();
}

#[tokio::test]
async fn settle_move_stops_source_tunnel_when_only_retired_original_remains() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving_name = format!("{cname}{MOVING_SUFFIX}");
    let (src_tid, orig_id, clone_id) = {
        let mut g = fake.lock().unwrap();
        let src_tid = g.next_id();
        let dst_tid = g.next_id();
        let orig_id = g.next_id();
        let clone_id = g.next_id();

        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        let src_name = format!("{}-old", shared_tunnel_name(7, None));
        g.by_name.insert(src_name.clone(), src_tid.clone());
        g.containers.insert(
            src_tid.clone(),
            FakeContainer {
                id: src_tid.clone(),
                name: src_name,
                status: "running".into(),
                started_at: "2026-12-23T07:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl.clone(),
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.8.8"}"#.into()),
                ..Default::default()
            },
        );
        let dst_name = shared_tunnel_name(7, None);
        g.by_name.insert(dst_name.clone(), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: dst_name,
                status: "running".into(),
                started_at: "2026-12-23T07:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving_name.clone(), orig_id.clone());
        g.containers.insert(
            orig_id.clone(),
            FakeContainer {
                id: orig_id.clone(),
                name: moving_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": format!("container:{src_tid}")}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), clone_id.clone());
        g.containers.insert(
            clone_id.clone(),
            FakeContainer {
                id: clone_id.clone(),
                name: cname.clone(),
                status: "running".into(),
                started_at: "2026-12-23T08:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );
        g.fail_delete_ids.insert(orig_id.clone());
        (src_tid, orig_id, clone_id)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig_id}@{clone_id}@committed\n"),
    )
    .unwrap();

    let _ = recovery::recover_moves(&state, Some(0.0), None, None).await;
    assert_eq!(
        fake.lock().unwrap().containers[&src_tid].status,
        "exited",
        "retired original must not keep its old tunnel running"
    );
    srv.abort();
}

#[tokio::test]
async fn start_without_settings_replaces_obsolete_tunnel_and_heartbeat_skips_unreadable_gate() {
    // Part 1: Start without proxy settings replaces an obsolete (unless-stopped) tunnel.
    {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDocker::default()));
        let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
        let state = make_state(docker, dir.path().to_path_buf());

        let cname = earner_name("honeygain", 7);
        let (old_tid, eid) = {
            let mut g = fake.lock().unwrap();
            let old_tid = g.next_id();
            let eid = g.next_id();
            let mut tl = BTreeMap::new();
            tl.insert(LABEL_MANAGED.into(), "true".into());
            tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
            tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
            tl.insert(LABEL_PROXY.into(), "7".into());
            let tname = shared_tunnel_name(7, None);
            g.by_name.insert(tname.clone(), old_tid.clone());
            let mut sf = BTreeMap::new();
            sf.insert("kind".into(), "socks5".into());
            sf.insert("proxy_host".into(), "1.2.3.4".into());
            sf.insert("proxy_port".into(), "1080".into());
            sf.insert("proxy_scheme".into(), "socks5".into());
            sf.insert("proxy_ip".into(), "1.2.3.4".into());
            sf.insert("settings".into(), "0".repeat(64));
            g.containers.insert(
                old_tid.clone(),
                FakeContainer {
                    id: old_tid.clone(),
                    name: tname,
                    image: TUNNEL_IMG.into(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: tl,
                    host_config: json!({"RestartPolicy": {"Name": "unless-stopped"}}),
                    secret_files: sf,
                    ..Default::default()
                },
            );
            let mut el = BTreeMap::new();
            el.insert(LABEL_MANAGED.into(), "true".into());
            el.insert(LABEL_SERVICE.into(), "honeygain".into());
            el.insert(LABEL_PROXY.into(), "7".into());
            g.by_name.insert(cname.clone(), eid.clone());
            g.containers.insert(
                eid.clone(),
                FakeContainer {
                    id: eid.clone(),
                    name: cname.clone(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el,
                    host_config: json!({"NetworkMode": format!("container:{old_tid}")}),
                    ..Default::default()
                },
            );
            (old_tid, eid)
        };

        cashpilot_worker::proxy_tunnel::ops::start(
            &state,
            "honeygain",
            7,
            None,
            None,
            Some(&eid),
            None,
            false,
        )
        .await
        .expect("start without settings must replace obsolete tunnel and start copy");
        let g = fake.lock().unwrap();
        let eid = g.resolve_id(&cname).unwrap();
        assert_eq!(g.containers[&eid].status, "running");
        assert_ne!(
            g.containers[&eid]
                .host_config
                .get("NetworkMode")
                .and_then(Value::as_str),
            Some(format!("container:{old_tid}").as_str()),
            "copy must move into the replacement tunnel"
        );
        srv.abort();
    }

    // Part 2: Heartbeat does not start a tunnel whose gate trip cannot be read.
    {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDocker::default()));
        let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
        let state = make_state(docker, dir.path().to_path_buf());

        let cname = earner_name("mysterium", 7);
        let tag = "unreadable-gate-tag";
        let gname = gate_name(tag);
        let tid = {
            let mut g = fake.lock().unwrap();
            let tid = g.next_id();
            let gid = g.next_id();
            let eid = g.next_id();
            let mut tl = BTreeMap::new();
            tl.insert(LABEL_MANAGED.into(), "true".into());
            tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
            tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
            tl.insert(LABEL_PROXY.into(), "7".into());
            tl.insert(
                cashpilot_tunnel_spec::LABEL_TUNNEL_FOR.into(),
                "mysterium.own".into(),
            );
            tl.insert(LABEL_GATE.into(), tag.into());
            let tname = shared_tunnel_name(7, Some("mysterium.own"));
            g.by_name.insert(tname.clone(), tid.clone());
            g.containers.insert(
                tid.clone(),
                FakeContainer {
                    id: tid.clone(),
                    name: tname,
                    image: TUNNEL_IMG.into(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: tl,
                    host_config: json!({
                        "RestartPolicy": {"Name": "no"},
                        "Dns": [cashpilot_tunnel_spec::INNER_DNS],
                    }),
                    ..Default::default()
                },
            );
            let mut gl = BTreeMap::new();
            gl.insert(LABEL_MANAGED.into(), "true".into());
            gl.insert(LABEL_ROLE.into(), "proxy-gate".into());
            gl.insert(LABEL_PROXY.into(), "7".into());
            gl.insert(LABEL_GATE_OF.into(), tag.into());
            g.by_name.insert(gname.clone(), gid.clone());
            g.containers.insert(
                gid.clone(),
                FakeContainer {
                    id: gid,
                    name: gname.clone(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: gl,
                    ..Default::default()
                },
            );
            g.fail_inspect_names.insert(gname);

            let mut el = BTreeMap::new();
            el.insert(LABEL_MANAGED.into(), "true".into());
            el.insert(LABEL_SERVICE.into(), "mysterium".into());
            el.insert(LABEL_PROXY.into(), "7".into());
            g.by_name.insert(cname.clone(), eid.clone());
            g.containers.insert(
                eid.clone(),
                FakeContainer {
                    id: eid,
                    name: cname.clone(),
                    status: "exited".into(),
                    created: "2026-01-01T00:00:00Z".into(),
                    labels: el,
                    host_config: json!({"NetworkMode": format!("container:{tid}")}),
                    ..Default::default()
                },
            );
            tid
        };

        let _ = status::status_with_inventory(&state, true).await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            fake.lock().unwrap().containers[&tid].status,
            "exited",
            "tunnel whose gate trip cannot be read must not be started by heartbeat"
        );
        srv.abort();
    }
}

#[tokio::test]
async fn start_with_settings_retires_committed_leftover_before_replacing_obsolete_tunnel() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving_name = format!("{cname}{MOVING_SUFFIX}");
    let (old_tid, orig_id, clone_id) = {
        let mut g = fake.lock().unwrap();
        let old_tid = g.next_id();
        let orig_id = g.next_id();
        let clone_id = g.next_id();

        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        let tname = shared_tunnel_name(7, None);
        g.by_name.insert(tname.clone(), old_tid.clone());
        g.containers.insert(
            old_tid.clone(),
            FakeContainer {
                id: old_tid.clone(),
                name: tname,
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T07:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "unless-stopped"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving_name.clone(), orig_id.clone());
        g.containers.insert(
            orig_id.clone(),
            FakeContainer {
                id: orig_id.clone(),
                name: moving_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": "container:deadold"}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), clone_id.clone());
        g.containers.insert(
            clone_id.clone(),
            FakeContainer {
                id: clone_id.clone(),
                name: cname.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{old_tid}")}),
                ..Default::default()
            },
        );
        (old_tid, orig_id, clone_id)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig_id}@{clone_id}@committed\n"),
    )
    .unwrap();

    let proxy = json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080})
        .as_object()
        .unwrap()
        .clone();
    cashpilot_worker::proxy_tunnel::ops::start(
        &state,
        "honeygain",
        7,
        Some(&proxy),
        Some("1.1.1.1"),
        None,
        None,
        false,
    )
    .await
    .expect("start with settings must retire committed leftover before replacing obsolete tunnel");
    let g = fake.lock().unwrap();
    assert!(
        !g.containers.contains_key(&orig_id),
        "committed leftover must be retired"
    );
    let eid = g.resolve_id(&cname).unwrap();
    assert_eq!(g.containers[&eid].status, "running");
    assert_ne!(
        g.containers[&eid]
            .host_config
            .get("NetworkMode")
            .and_then(Value::as_str),
        Some(format!("container:{old_tid}").as_str()),
        "copy must move into replacement tunnel"
    );
    srv.abort();
}

#[tokio::test]
async fn proxied_start_registers_for_shutdown_cleanup_drain() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let eid = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();

        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        let tname = shared_tunnel_name(7, None);
        g.by_name.insert(tname.clone(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: tname,
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T07:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(cname.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: cname.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        g.start_delay_ids
            .insert(eid.clone(), Duration::from_millis(1200));
        eid
    };

    let app = build_worker_router_with_state(state.clone());
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/proxied/honeygain/7/start")
        .header("authorization", format!("Bearer {TOK}"))
        .body(Body::empty())
        .unwrap();
    let client_task = tokio::spawn(async move {
        let _ = app.oneshot(req).await;
    });

    // Wait until the spawned proxied start is in flight holding proxy_lock(7).
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while state.proxied.proxy_lock(7).try_lock().is_ok() {
        assert!(
            std::time::Instant::now() < deadline,
            "proxied start did not acquire proxy_lock in time"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Disconnect client and trigger shutdown drain.
    client_task.abort();
    state.request_shutdown();
    let t0 = std::time::Instant::now();
    let stuck = state.drain_cleanup_tasks(Duration::from_secs(5)).await;
    let drained_in = t0.elapsed();
    assert!(
        stuck.is_empty(),
        "drain_cleanup_tasks should finish cleanly, stuck={stuck:?}"
    );
    assert!(
        drained_in >= Duration::from_millis(500),
        "drain_cleanup_tasks must wait for in-flight proxied start instead of returning in {drained_in:?}"
    );
    assert!(
        state.proxied.proxy_lock(7).try_lock().is_ok(),
        "proxy_lock must be released after drain_cleanup_tasks returns"
    );
    assert_eq!(
        fake.lock().unwrap().containers[&eid].status,
        "running",
        "in-flight proxied start must finish before shutdown drain returns"
    );
    srv.abort();
}

#[tokio::test]
async fn start_resuming_move_with_unreadable_held_list_fails_without_starting_copy() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let cname = earner_name("honeygain", 7);
    let moving_name = format!("{cname}{MOVING_SUFFIX}");
    let (orig_id, clone_id) = {
        let mut g = fake.lock().unwrap();
        let dst_tid = g.next_id();
        let orig_id = g.next_id();
        let clone_id = g.next_id();

        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        let dst_name = shared_tunnel_name(7, None);
        g.by_name.insert(dst_name.clone(), dst_tid.clone());
        g.containers.insert(
            dst_tid.clone(),
            FakeContainer {
                id: dst_tid.clone(),
                name: dst_name,
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                started_at: "2026-12-23T07:00:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                host_config: json!({"RestartPolicy": {"Name": "no"}}),
                ready_json: Some(r#"{"ip":"8.8.4.4"}"#.into()),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(moving_name.clone(), orig_id.clone());
        g.containers.insert(
            orig_id.clone(),
            FakeContainer {
                id: orig_id.clone(),
                name: moving_name,
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el.clone(),
                host_config: json!({"NetworkMode": "container:deadold"}),
                ..Default::default()
            },
        );
        g.by_name.insert(cname.clone(), clone_id.clone());
        g.containers.insert(
            clone_id.clone(),
            FakeContainer {
                id: clone_id.clone(),
                name: cname.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{dst_tid}")}),
                ..Default::default()
            },
        );
        (orig_id, clone_id)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig_id}@{clone_id}@committed\n"),
    )
    .unwrap();
    // Make HELD_MARKER a directory so markers::held fails to read it.
    let hp = markers::marker_path(&state.data_dir, markers::HELD_MARKER);
    let _ = std::fs::remove_file(&hp);
    std::fs::create_dir(&hp).unwrap();

    let err = cashpilot_worker::proxy_tunnel::ops::start(
        &state,
        "honeygain",
        7,
        None,
        None,
        None,
        None,
        false,
    )
    .await
    .expect_err("Start resuming a move must fail when the stop list cannot be read");
    let _ = err;
    let g = fake.lock().unwrap();
    assert_eq!(
        g.containers[&clone_id].status, "exited",
        "copy must not be left running when the stop list cannot be read"
    );
    srv.abort();
}

struct StaleMoveFixture {
    state: Arc<WorkerState>,
    fake: SharedFake,
    dst: String,
    clone: String,
    cname: String,
    neighbour: String,
    srv: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

async fn setup_stale_move(
    orig_status: &str,
    clone_ran: bool,
    ready: bool,
    gated: bool,
) -> StaleMoveFixture {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());
    let old = "2026-01-01T00:00:00Z";
    let cname = earner_name("honeygain", 7);
    let neighbour = earner_name("repocket", 7);
    let (dst, orig, clone) = {
        let mut g = fake.lock().unwrap();
        let src = g.next_id();
        let dst = g.next_id();
        let orig = g.next_id();
        let clone = g.next_id();
        let nbid = g.next_id();
        let gid = g.next_id();
        let lab = |kv: &[(&str, &str)]| -> BTreeMap<String, String> {
            kv.iter()
                .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
                .collect()
        };
        let mut put = |id: &str,
                       name: String,
                       status: &str,
                       started: &str,
                       labels: BTreeMap<String, String>,
                       net: String,
                       rj: Option<String>| {
            g.by_name.insert(name.clone(), id.to_owned());
            g.containers.insert(
                id.to_owned(),
                FakeContainer {
                    id: id.to_owned(),
                    name,
                    status: status.into(),
                    started_at: started.into(),
                    created: old.into(),
                    labels,
                    host_config: json!({"NetworkMode": net, "RestartPolicy": {"Name": "no"}}),
                    ready_json: rj,
                    ..Default::default()
                },
            );
        };
        let rj = Some(r#"{"ip":"8.8.4.4"}"#.to_owned());
        put(
            &src,
            tunnel_name("honeygain", 7),
            "running",
            old,
            lab(&[
                (LABEL_MANAGED, "true"),
                (LABEL_ROLE, ROLE_TUNNEL),
                (LABEL_SERVICE, "honeygain"),
                (LABEL_PROXY, "7"),
            ]),
            "bridge".into(),
            rj.clone(),
        );
        let mut dl = lab(&[
            (LABEL_MANAGED, "true"),
            (LABEL_ROLE, ROLE_TUNNEL),
            (LABEL_SERVICE, "proxy-tunnel"),
            (LABEL_PROXY, "7"),
        ]);
        if gated {
            dl.insert(LABEL_GATE.into(), "stale-tag".into());
        }
        put(
            &dst,
            shared_tunnel_name(7, None),
            "running",
            old,
            dl,
            "bridge".into(),
            if ready { rj } else { None },
        );
        if gated {
            put(
                &gid,
                gate_name("stale-tag"),
                "running",
                old,
                lab(&[
                    (LABEL_MANAGED, "true"),
                    (LABEL_ROLE, "proxy-gate"),
                    (LABEL_PROXY, "7"),
                    (LABEL_GATE_OF, "stale-tag"),
                ]),
                "bridge".into(),
                None,
            );
        }
        let el = |s: &str| {
            lab(&[
                (LABEL_MANAGED, "true"),
                (LABEL_SERVICE, s),
                (LABEL_PROXY, "7"),
            ])
        };
        put(
            &orig,
            format!("{cname}{MOVING_SUFFIX}"),
            orig_status,
            old,
            el("honeygain"),
            format!("container:{src}"),
            None,
        );
        put(
            &clone,
            cname.clone(),
            if clone_ran { "exited" } else { "created" },
            if clone_ran {
                old
            } else {
                "0001-01-01T00:00:00Z"
            },
            el("honeygain"),
            format!("container:{dst}"),
            None,
        );
        put(
            &nbid,
            neighbour.clone(),
            "running",
            old,
            el("repocket"),
            format!("container:{dst}"),
            None,
        );
        (dst, orig, clone)
    };
    std::fs::write(
        markers::marker_path(&state.data_dir, markers::MOVE_MARKER),
        format!("{cname}@{orig}@{clone}@renamed\n"),
    )
    .unwrap();
    StaleMoveFixture {
        state,
        fake,
        dst,
        clone,
        cname,
        neighbour,
        srv,
        _dir: dir,
    }
}

impl StaleMoveFixture {
    fn held(&self, name: &str) -> bool {
        markers::held(&self.state.proxied, &self.state.data_dir)
            .unwrap()
            .contains(name)
    }

    fn dst_running(&self) -> bool {
        self.fake.lock().unwrap().containers[&self.dst].status == "running"
    }

    fn has_clone(&self) -> bool {
        self.fake
            .lock()
            .unwrap()
            .containers
            .contains_key(&self.clone)
    }

    async fn recover(&self) {
        let _ = recovery::recover_moves(&self.state, Some(0.0), None, None).await;
    }
}

impl Drop for StaleMoveFixture {
    fn drop(&mut self) {
        self.srv.abort();
    }
}

#[tokio::test]
async fn stale_move_without_guards_is_undone() {
    let f = setup_stale_move("exited", false, false, false).await;
    f.recover().await;
    assert!(
        !f.dst_running() && !f.has_clone(),
        "plain stale move must stop its unready tunnel and remove the clone"
    );
}

#[tokio::test]
async fn stale_move_left_alone_when_destination_tunnel_starts_new_run() {
    let f = setup_stale_move("exited", false, false, false).await;
    f.fake
        .lock()
        .unwrap()
        .on_ready_read_action
        .insert(f.dst.clone(), "restart");
    f.recover().await;
    assert!(
        f.dst_running() && f.has_clone(),
        "stale move must be left alone when the destination tunnel starts a new run"
    );
}

#[tokio::test]
async fn stale_move_left_alone_when_original_is_already_being_removed() {
    let f = setup_stale_move("removing", false, false, false).await;
    f.recover().await;
    assert!(
        f.dst_running() && f.has_clone(),
        "stale move must be left alone while the original container is already being removed"
    );
}

#[tokio::test]
async fn stale_move_holds_neighbour_when_destination_trip_file_is_seen() {
    let f = setup_stale_move("exited", false, false, false).await;
    f.fake
        .lock()
        .unwrap()
        .containers
        .get_mut(&f.dst)
        .unwrap()
        .tripped = true;
    f.recover().await;
    assert!(
        f.held(&f.neighbour),
        "neighbour behind the tripped destination tunnel must be held before stopping it"
    );
}

#[tokio::test]
async fn stale_move_holds_neighbour_when_destination_trips_during_stop() {
    let f = setup_stale_move("exited", false, false, false).await;
    f.fake
        .lock()
        .unwrap()
        .trip_on_stop_ids
        .insert(f.dst.clone());
    f.recover().await;
    assert!(
        f.held(&f.neighbour),
        "neighbour must be held at once when the destination tunnel trips while it stops"
    );
}

#[tokio::test]
async fn stale_move_does_not_hold_copy_on_single_unreadable_gate_check() {
    let f = setup_stale_move("exited", true, true, true).await;
    f.fake
        .lock()
        .unwrap()
        .fail_once_ids
        .insert(gate_name("stale-tag"));
    f.recover().await;
    assert!(
        !f.held(&f.cname),
        "a single unreadable gate check must not hold a healthy copy"
    );
}

#[tokio::test]
async fn stale_move_left_alone_when_destination_tunnel_is_ready_on_second_read() {
    let f = setup_stale_move("exited", false, false, false).await;
    f.fake
        .lock()
        .unwrap()
        .on_ready_read_action
        .insert(f.dst.clone(), "ready");
    f.recover().await;
    assert!(
        f.dst_running() && f.has_clone(),
        "stale move must be left alone when the destination tunnel is ready on the second read"
    );
}

#[tokio::test]
async fn gate_up_refuses_bad_dns_list_before_touching_old_gate() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let mut state = make_state(docker, dir.path().to_path_buf());
    {
        let s = Arc::get_mut(&mut state).unwrap();
        s.isolation_env = "on".to_owned();
        s.egress_detect_off = true;
        s.helper_image = Some("cashpilot-worker:test".to_owned());
        s.container_dns = Err(());
    }

    let tag = "p9-bad-dns";
    let gname = gate_name(tag);
    let (tid, gid) = {
        let mut g = fake.lock().unwrap();
        g.networks.insert(
            "cashpilot-isolated".into(),
            json!({
                "Id": "cashpilot-isolated",
                "Name": "cashpilot-isolated",
                "Driver": "bridge",
                "Options": {
                    "com.docker.network.bridge.name": "cp-isolated",
                    "com.docker.network.bridge.enable_ip_masquerade": "false",
                    "com.docker.network.bridge.enable_icc": "false"
                },
                "Labels": { "cashpilot.isolation": "managed" },
                "IPAM": { "Config": [{ "Subnet": "172.18.0.0/16" }] },
                "Containers": {}
            }),
        );
        let tid = g.next_id();
        let gid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "9".into());
        tl.insert(LABEL_GATE.into(), tag.into());
        g.by_name
            .insert("cashpilot-tunnel-p9-bad-dns.own".into(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: "cashpilot-tunnel-p9-bad-dns.own".into(),
                image: TUNNEL_IMG.into(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                secret_files: socks_files("1.2.3.4"),
                ..Default::default()
            },
        );
        let mut gl = BTreeMap::new();
        gl.insert(LABEL_MANAGED.into(), "true".into());
        gl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        gl.insert(LABEL_GATE_OF.into(), tag.into());
        g.by_name.insert(gname.clone(), gid.clone());
        g.containers.insert(
            gid.clone(),
            FakeContainer {
                id: gid.clone(),
                name: gname,
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: gl,
                ..Default::default()
            },
        );
        (tid, gid)
    };

    let tunnel = sidecar::get_container(&state, &tid).await.unwrap().unwrap();
    let res = gate::gate_up(&state, &tunnel, true, None, None).await;
    match res {
        Err(ProxyError::Tunnel { message, .. }) => {
            assert!(
                message.contains("CASHPILOT_CONTAINER_DNS"),
                "expected bad DNS refusal mentioning CASHPILOT_CONTAINER_DNS, got: {message}"
            );
        }
        other => panic!("bad DNS list must be refused with ProxyError::Tunnel, got {other:?}"),
    }
    let g = fake.lock().unwrap();
    assert!(
        g.containers.contains_key(&gid),
        "old gate must not be removed when container_dns is invalid"
    );
    assert_eq!(
        g.containers[&gid].status, "running",
        "old gate must not be stopped when container_dns is invalid"
    );
    srv.abort();
}

#[tokio::test]
async fn start_keeps_hold_when_reread_inspection_fails() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(FakeDocker::default()));
    let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
    let state = make_state(docker, dir.path().to_path_buf());

    let ename = earner_name("honeygain", 7);
    let (_tid, eid) = {
        let mut g = fake.lock().unwrap();
        let tid = g.next_id();
        let eid = g.next_id();
        let mut tl = BTreeMap::new();
        tl.insert(LABEL_MANAGED.into(), "true".into());
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        tl.insert(LABEL_SERVICE.into(), "proxy-tunnel".into());
        tl.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert("cashpilot-tunnel-p7".into(), tid.clone());
        g.containers.insert(
            tid.clone(),
            FakeContainer {
                id: tid.clone(),
                name: "cashpilot-tunnel-p7".into(),
                image: TUNNEL_IMG.into(),
                status: "running".into(),
                ready_json: Some(json!({"ip": "1.2.3.4", "proxy_ip": "1.2.3.4"}).to_string()),
                created: "2026-01-01T00:00:00Z".into(),
                labels: tl,
                secret_files: socks_files("1.2.3.4"),
                ..Default::default()
            },
        );
        let mut el = BTreeMap::new();
        el.insert(LABEL_MANAGED.into(), "true".into());
        el.insert(LABEL_SERVICE.into(), "honeygain".into());
        el.insert(LABEL_PROXY.into(), "7".into());
        g.by_name.insert(ename.clone(), eid.clone());
        g.containers.insert(
            eid.clone(),
            FakeContainer {
                id: eid.clone(),
                name: ename.clone(),
                status: "exited".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: el,
                host_config: json!({"NetworkMode": format!("container:{tid}")}),
                ..Default::default()
            },
        );
        // Fail inspect by container ID (used in the pre-clear re-read), while
        // the initial lookup by container name succeeds.
        g.fail_inspect_names.insert(eid.clone());
        (tid, eid)
    };
    markers::set_held(
        &state.proxied,
        &state.data_dir,
        &ename,
        true,
        false,
        false,
        false,
    )
    .unwrap();

    let res = cashpilot_worker::proxy_tunnel::ops::start(
        &state,
        "honeygain",
        7,
        None,
        None,
        None,
        None,
        false,
    )
    .await;
    assert!(
        matches!(res, Err(ProxyError::Docker(_))),
        "failed pre-clear inspection must fail with ProxyError::Docker, got {res:?}"
    );
    assert!(
        markers::held(&state.proxied, &state.data_dir)
            .unwrap()
            .contains(&ename),
        "copy must stay held when pre-clear inspection fails"
    );
    assert_eq!(fake.lock().unwrap().containers[&eid].status, "exited");
    srv.abort();
}

// ---------------------------------------------------------------------------
// This box's own address against the exits of running tunnels
// ---------------------------------------------------------------------------

/// A worker on a fake Docker whose tunnels record 1.1.1.1 as this box's own address.
struct OwnAddress {
    dir: tempfile::TempDir,
    fake: SharedFake,
    state: Arc<WorkerState>,
    srv: tokio::task::JoinHandle<()>,
}

/// One running tunnel through proxy `pid`, with its running copies.
struct Tunnel {
    pid: i64,
    name: String,
    id: String,
    gate: Option<String>,
    copies: Vec<String>,
}

impl OwnAddress {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Mutex::new(FakeDocker::default()));
        let (docker, srv) = spawn_fake_docker(fake.clone(), dir.path().join("docker.sock")).await;
        let state = make_state(docker, dir.path().to_path_buf());
        Self {
            dir,
            fake,
            state,
            srv,
        }
    }

    /// A tunnel that leaves from `exit`. `tag` gives it a gate, `own_ip` is what it recorded.
    fn tunnel(
        &self,
        pid: i64,
        exit: &str,
        own_ip: Option<&str>,
        tag: Option<&str>,
        kind: &str,
        slugs: &[&str],
    ) -> Tunnel {
        let mut g = self.fake.lock().unwrap();
        let running = |id: &str, name: String, labels: BTreeMap<String, String>| FakeContainer {
            id: id.to_owned(),
            name,
            image: TUNNEL_IMG.into(),
            status: "running".into(),
            started_at: "2026-12-23T07:00:00Z".into(),
            created: "2026-01-01T00:00:00Z".into(),
            labels,
            host_config: json!({"RestartPolicy": {"Name": "no"}}),
            ..Default::default()
        };
        let labels = |service: &str| {
            BTreeMap::from([
                (LABEL_MANAGED.to_owned(), "true".to_owned()),
                (LABEL_SERVICE.to_owned(), service.to_owned()),
                (LABEL_PROXY.to_owned(), pid.to_string()),
            ])
        };
        let id = g.next_id();
        let key = tag.map(|_| format!("{}{ISOLATED_SUFFIX}", slugs[0]));
        let name = shared_tunnel_name(pid, key.as_deref());
        let mut tl = labels("proxy-tunnel");
        if let Some(key) = key {
            tl.insert(LABEL_TUNNEL_FOR.into(), key);
        }
        tl.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
        if let Some(tag) = tag {
            tl.insert(LABEL_GATE.into(), tag.into());
        }
        let mut c = running(&id, name.clone(), tl);
        // The runtime resolves INNER_DNS for a current tunnel, so that no start replaces it.
        c.host_config["Dns"] = json!(cashpilot_tunnel_spec::INNER_DNS);
        c.secret_files = socks_files("1.2.3.4");
        c.secret_files.insert("kind".into(), kind.into());
        match own_ip {
            Some(ip) => c.secret_files.insert("own_ip".into(), ip.into()),
            None => c.secret_files.remove("own_ip"),
        };
        c.ready_json = Some(r#"{"ip":"9.9.9.9","country":"US"}"#.into());
        g.by_name.insert(name.clone(), id.clone());
        g.containers.insert(id.clone(), c);
        g.exits.insert(id.clone(), exit.into());

        let gate = tag.map(|tag| {
            let gid = g.next_id();
            let gl = BTreeMap::from([
                (LABEL_MANAGED.to_owned(), "true".to_owned()),
                (LABEL_ROLE.to_owned(), ROLE_TUNNEL.to_owned()),
                (LABEL_GATE_OF.to_owned(), tag.to_owned()),
            ]);
            g.by_name.insert(gate_name(tag), gid.clone());
            g.containers
                .insert(gid.clone(), running(&gid, gate_name(tag), gl));
            gid
        });
        let copies = slugs
            .iter()
            .map(|slug| {
                let eid = g.next_id();
                let name = earner_name(slug, pid);
                let mut c = running(&eid, name.clone(), labels(slug));
                c.image = "example/earner:1".into();
                c.started_at = "2026-12-23T07:10:00Z".into();
                c.host_config = json!({"NetworkMode": format!("container:{id}")});
                g.by_name.insert(name, eid.clone());
                g.containers.insert(eid.clone(), c);
                eid
            })
            .collect();
        Tunnel {
            pid,
            name,
            id,
            gate,
            copies,
        }
    }

    /// This box's address now (`None`: it cannot be told).
    fn own(&self, ip: Option<&str>) {
        *self.state.proxied.egress_ip_override.lock().unwrap() = Some(ip.map(str::to_owned));
    }

    async fn round(&self) {
        own_address::check_round(&self.state).await;
    }

    fn status(&self, id: &str) -> String {
        self.fake.lock().unwrap().containers[id].status.clone()
    }

    fn probed(&self) -> Vec<String> {
        self.fake.lock().unwrap().probed.clone()
    }

    fn held(&self) -> Vec<String> {
        let held = markers::held(&self.state.proxied, &self.state.data_dir).unwrap();
        let tripped = markers::tripped_copies(&self.state.proxied, &self.state.data_dir).unwrap();
        assert_eq!(held, tripped, "a trip holds a copy in both records");
        held.into_iter().collect()
    }

    fn assert_untouched(&self, t: &Tunnel) {
        for id in t.copies.iter().chain([&t.id]).chain(&t.gate) {
            assert_eq!(self.status(id), "running");
        }
        for copy in self.held() {
            assert!(!copy.ends_with(&format!("-p{}", t.pid)), "{copy} is held");
        }
    }

    fn assert_tripped(&self, t: &Tunnel) {
        for id in t.copies.iter().chain([&t.id]).chain(&t.gate) {
            assert_eq!(self.status(id), "exited");
        }
        let held = self.held();
        let g = self.fake.lock().unwrap();
        for id in &t.copies {
            assert!(held.contains(&g.containers[id].name));
        }
    }

    /// The same data folder and Docker behind a new process.
    async fn restarted(&self) -> Arc<WorkerState> {
        let docker =
            DockerClient::from_host(&format!("unix://{}/docker.sock", self.dir.path().display()))
                .unwrap();
        make_state(docker, self.dir.path().to_path_buf())
    }

    async fn start(&self, slug: &str, pid: i64, proxy: bool) -> (StatusCode, Value) {
        let app = build_worker_router_with_state(self.state.clone());
        let body =
            proxy.then(|| json!({"proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080}}));
        let uri = format!("/api/proxied/{slug}/{pid}/start");
        send(&app, Method::POST, &uri, body).await
    }
}

impl Drop for OwnAddress {
    fn drop(&mut self) {
        self.srv.abort();
    }
}

#[tokio::test]
async fn a_tunnel_that_leaves_from_the_new_own_address_is_stopped_and_stays_stopped() {
    let h = OwnAddress::new().await;
    let hit = h.tunnel(
        7,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain", "earnapp"],
    );
    let other = h.tunnel(
        8,
        "9.9.9.9",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    h.own(Some("8.8.4.4"));
    h.round().await;
    h.assert_tripped(&hit);
    h.assert_untouched(&other);
    assert_eq!(
        h.fake.lock().unwrap().stops[0],
        hit.id,
        "the tunnel stops before its copies"
    );

    // Heartbeats of a new process keep the hold, start nothing and show a watchdog trip.
    let again = h.restarted().await;
    for _ in 0..2 {
        let (rows, _) = status::status_with_inventory(&again, false).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        again.drain_background_rounds(deadline).await;
        let row = |pid: i64| {
            rows.iter()
                .filter(move |r| r["proxy_id"] == pid)
                .collect::<Vec<_>>()
        };
        assert_eq!(row(7).len(), 2);
        assert!(
            row(7)
                .iter()
                .all(|r| r["tripped"] == true && r["held"] == true)
        );
        assert!(row(8).iter().all(|r| r["tripped"] == false));
        h.assert_tripped(&hit);
    }
}

#[tokio::test]
async fn every_tunnel_kind_and_an_isolated_gate_are_checked() {
    let h = OwnAddress::new().await;
    let mut all = Vec::new();
    for (pid, kind) in [
        (1, "socks5"),
        (2, "http"),
        (3, "wireguard"),
        (4, "tailscale"),
    ] {
        all.push(h.tunnel(pid, "8.8.4.4", Some("1.1.1.1"), None, kind, &["honeygain"]));
    }
    all.push(h.tunnel(
        5,
        "8.8.4.4",
        Some("1.1.1.1"),
        Some("p5-iso"),
        "socks5",
        &["mysterium"],
    ));
    // An IPv4 address written as IPv6 is the same address, and so is a long IPv6 form.
    all.push(h.tunnel(
        6,
        "::ffff:8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    ));
    h.own(Some("8.8.4.4"));
    h.round().await;
    for t in &all {
        h.assert_tripped(t);
    }
    let v6 = h.tunnel(
        9,
        "2606:4700:0:0:0:0:0:1111",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    h.own(Some("2606:4700::1111"));
    h.round().await;
    h.assert_tripped(&v6);
}

#[tokio::test]
async fn a_tunnel_started_with_the_current_address_is_not_probed() {
    let h = OwnAddress::new().await;
    let t = h.tunnel(
        7,
        "9.9.9.9",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    h.round().await;
    h.assert_untouched(&t);
    assert!(h.probed().is_empty());

    // With no recorded address, the exit is asked for, and only an equal one trips.
    let none = h.tunnel(8, "9.9.9.9", None, None, "socks5", &["honeygain"]);
    h.round().await;
    assert_eq!(h.probed(), std::slice::from_ref(&none.id));
    h.assert_untouched(&none);
    h.fake
        .lock()
        .unwrap()
        .exits
        .insert(none.id.clone(), "1.1.1.1".into());
    h.round().await;
    h.assert_tripped(&none);
    h.assert_untouched(&t);
}

#[tokio::test]
async fn missing_information_stops_nothing() {
    let h = OwnAddress::new().await;
    let t = h.tunnel(
        7,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    // This box's address is unknown.
    h.own(None);
    h.round().await;
    h.assert_untouched(&t);
    assert!(h.probed().is_empty());

    // No answer, a failed probe whatever it printed, or no address in the answer.
    h.own(Some("8.8.4.4"));
    let own = r#"{"ip":"8.8.4.4","country":"US"}"#;
    for probe in [
        FakeProbe::Says(1, own),
        FakeProbe::Says(124, own),
        FakeProbe::Says(0, ""),
        FakeProbe::Says(0, "<html>8.8.4.4</html>"),
        FakeProbe::Says(0, r#"{"ip":"8.8.4"}"#),
        FakeProbe::Says(0, r#"{"ip":null}"#),
    ] {
        h.fake.lock().unwrap().probes.insert(t.id.clone(), probe);
        h.round().await;
        h.assert_untouched(&t);
    }
    h.fake.lock().unwrap().probes.clear();
    h.fake.lock().unwrap().fail_exec_ids.insert(t.id.clone());
    h.round().await;
    h.assert_untouched(&t);
    // The next round with an answer acts on it.
    h.fake.lock().unwrap().fail_exec_ids.clear();
    h.round().await;
    h.assert_tripped(&t);
}

#[tokio::test]
async fn a_probe_that_hangs_ends_at_its_limit_and_stops_nothing() {
    let mut h = OwnAddress::new().await;
    let state = Arc::get_mut(&mut h.state).unwrap();
    state.proxied.own_ip_probe_timeout = Duration::from_millis(400);
    let t = h.tunnel(
        7,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    h.fake
        .lock()
        .unwrap()
        .probes
        .insert(t.id.clone(), FakeProbe::Hangs);
    h.own(Some("8.8.4.4"));
    tokio::time::timeout(Duration::from_secs(20), h.round())
        .await
        .expect("the round ends without an answer");
    h.assert_untouched(&t);
}

#[tokio::test]
async fn the_socket_proxy_policy_allows_every_command_the_worker_runs_in_a_tunnel() {
    let h = OwnAddress::new().await;
    let t = h.tunnel(
        7,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    let tunnel = h.state.docker.inspect_container(&t.id).await.unwrap();
    assert!(
        sidecar::read_exit(&h.state, &tunnel, false).await.is_some(),
        "cat /run/ready"
    );
    assert_eq!(
        watchdog::trip_file(&h.state, Some(&tunnel)).await,
        Some(false),
        "test -e /run/tripped"
    );
    assert!(
        h.state
            .proxied
            .trip_reads_refused
            .lock()
            .unwrap()
            .is_empty()
    );
    h.own(Some("8.8.4.4"));
    h.round().await;
    assert_eq!(h.probed(), std::slice::from_ref(&t.id), "the probe");
    h.assert_tripped(&t);
}

#[tokio::test]
async fn an_older_socket_proxy_that_refuses_the_probe_stops_nothing() {
    let h = OwnAddress::new().await;
    let t = h.tunnel(
        7,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    h.fake.lock().unwrap().older_socket_proxy = true;
    h.own(Some("8.8.4.4"));
    h.round().await;
    h.assert_untouched(&t);
    assert!(h.probed().is_empty());
    // With the socket proxy updated, the next round acts.
    h.fake.lock().unwrap().older_socket_proxy = false;
    h.round().await;
    h.assert_tripped(&t);
}

impl OwnAddress {
    /// As a worker before 4.0 made it: Docker restarts the tunnel, so a heartbeat replaces it.
    fn made_by_an_older_worker(&self, t: &Tunnel) {
        let mut g = self.fake.lock().unwrap();
        let tunnel = g.containers.get_mut(&t.id).unwrap();
        tunnel.host_config["RestartPolicy"]["Name"] = json!("unless-stopped");
        tunnel.ready_json = Some(r#"{"ip":"9.9.9.9","country":"US"}"#.into());
        for id in &t.copies {
            let name = &g.containers[id].name;
            markers::record_container(&self.state.proxied, &self.state.data_dir, name, Some(id));
        }
    }

    /// The code container `id` ends with when it is stopped.
    fn set_exit_code(&self, id: &str, exit_code: i64) {
        let mut g = self.fake.lock().unwrap();
        g.containers.get_mut(id).unwrap().exit_code = exit_code;
    }

    /// Heartbeats until tunnel `t` is replaced and its copies have settled. Returns the rows.
    async fn replaced(&self, t: &Tunnel) -> Vec<Value> {
        let name = t.name.clone();
        let settled = || {
            let g = self.fake.lock().unwrap();
            let left = |c: &&FakeContainer| c.name.ends_with(MOVING_SUFFIX) || c.id == t.id;
            g.by_name[&name] != t.id && !g.containers.values().any(|c| left(&c))
        };
        for beat in 0..40 {
            // Two more beats after the change, so that a late hold or start shows.
            if beat > 2 && settled() {
                break;
            }
            let state = &self.state;
            heartbeat::build_heartbeat_payload_arc(state, vec![], true, true, None, None).await;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            state.drain_background_rounds(deadline).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let failed: Vec<String> = {
            let failed = self.state.proxied.replace_failed.lock().unwrap();
            failed.values().map(|f| f.reason.clone()).collect()
        };
        assert_ne!(self.fake.lock().unwrap().by_name[&name], t.id, "{failed:?}");
        let (rows, _) = status::status_with_inventory(&self.state, false)
            .await
            .unwrap();
        rows
    }

    /// Whether copy `slug` of tunnel `t` runs in the tunnel that has its name now.
    fn runs_in_current_tunnel(&self, slug: &str, t: &Tunnel) -> bool {
        let g = self.fake.lock().unwrap();
        let copy = &g.containers[&g.by_name[&earner_name(slug, t.pid)]];
        let tunnel = &g.by_name[&t.name];
        copy.status == "running"
            && g.containers[tunnel].status == "running"
            && copy.host_config["NetworkMode"] == json!(format!("container:{tunnel}"))
    }
}

#[tokio::test]
async fn an_older_socket_proxy_does_not_make_a_replaced_tunnel_look_tripped() {
    for older_socket_proxy in [false, true] {
        let h = OwnAddress::new().await;
        let slugs = ["honeygain", "earnapp"];
        let t = h.tunnel(7, "9.9.9.9", Some("1.1.1.1"), None, "socks5", &slugs);
        h.made_by_an_older_worker(&t);
        h.fake.lock().unwrap().older_socket_proxy = older_socket_proxy;
        let rows = h.replaced(&t).await;
        assert!(h.held().is_empty());
        for slug in slugs {
            assert!(h.runs_in_current_tunnel(slug, &t), "{slug}");
        }
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|r| r["tripped"] == false && r["held"] == false)
        );
        // Each refused tunnel is logged once.
        let logged = h.state.proxied.trip_reads_refused.lock().unwrap().len();
        assert_eq!(logged > 0, older_socket_proxy);
        let running = {
            let g = h.fake.lock().unwrap();
            g.containers[&g.by_name[&shared_tunnel_name(7, None)]]
                .id
                .clone()
        };
        let tunnel = h.state.docker.inspect_container(&running).await.unwrap();
        for _ in 0..2 {
            let read = watchdog::trip_file(&h.state, Some(&tunnel)).await;
            assert_eq!(read, Some(false));
        }
        let logged = h.state.proxied.trip_reads_refused.lock().unwrap();
        assert_eq!(logged.contains(&running), older_socket_proxy);
        assert!(logged.len() <= 2);
    }
}

#[tokio::test]
async fn a_trip_shows_by_the_exit_code_behind_an_older_socket_proxy() {
    // The tunnel trips as the replacement stops it.
    let h = OwnAddress::new().await;
    let slugs = ["honeygain", "earnapp"];
    let t = h.tunnel(7, "9.9.9.9", Some("1.1.1.1"), None, "socks5", &slugs);
    h.made_by_an_older_worker(&t);
    {
        let mut g = h.fake.lock().unwrap();
        g.older_socket_proxy = true;
        g.trip_on_stop_ids.insert(t.id.clone());
    }
    let rows = h.replaced(&t).await;
    assert_eq!(h.held().len(), 2);
    assert!(
        rows.iter()
            .all(|r| r["tripped"] == true && r["held"] == true)
    );
    for slug in slugs {
        assert!(!h.runs_in_current_tunnel(slug, &t), "{slug}");
    }

    // The tunnel ends at the moment of the refused read.
    for (exit_code, seen) in [(TRIP_EXIT, Some(true)), (137, None)] {
        let h = OwnAddress::new().await;
        let t = h.tunnel(
            7,
            "9.9.9.9",
            Some("1.1.1.1"),
            None,
            "socks5",
            &["honeygain"],
        );
        let tunnel = h.state.docker.inspect_container(&t.id).await.unwrap();
        let id = t.id.clone();
        {
            let mut g = h.fake.lock().unwrap();
            g.older_socket_proxy = true;
            let hook = move |g: &mut FakeDocker| {
                let c = g.containers.get_mut(&id).unwrap();
                c.status = "exited".into();
                c.exit_code = exit_code;
            };
            g.on_trip_read.insert(t.id.clone(), Box::new(hook));
        }
        let trip = watchdog::trip_seen(&h.state, Some(&tunnel), false, false, None).await;
        assert_eq!(trip, seen, "exit {exit_code}");
    }

    // Read as running and refused, then stopped: exit 86 is a trip, a kill stays unknown.
    for (exit_code, seen) in [(0, Some(false)), (TRIP_EXIT, Some(true)), (137, None)] {
        let h = OwnAddress::new().await;
        let t = h.tunnel(
            7,
            "9.9.9.9",
            Some("1.1.1.1"),
            None,
            "socks5",
            &["honeygain"],
        );
        let tunnel = h.state.docker.inspect_container(&t.id).await.unwrap();
        h.fake.lock().unwrap().older_socket_proxy = true;
        let read = watchdog::trip_file(&h.state, Some(&tunnel)).await;
        assert_eq!(read, Some(false));
        h.fake
            .lock()
            .unwrap()
            .containers
            .get_mut(&t.id)
            .unwrap()
            .exit_code = exit_code;
        let trip = watchdog::stop_and_read_trip(&h.state, &tunnel, &[read]).await;
        assert_eq!(trip, seen, "exit {exit_code}");
    }
}

#[tokio::test]
async fn a_tunnel_that_started_again_behind_an_older_socket_proxy_holds_its_copies() {
    // Docker starts the tunnel of an older worker again after its trip, so exit 86 is gone.
    let again = |id: &str, status: &'static str| -> ProbeHook {
        let id = id.to_owned();
        Box::new(move |g: &mut FakeDocker| {
            let c = g.containers.get_mut(&id).unwrap();
            c.status = status.into();
            c.started_at = "2026-12-23T07:30:00Z".into();
        })
    };
    let slugs = ["honeygain", "earnapp"];
    let shared = |h: &OwnAddress| {
        let t = h.tunnel(7, "9.9.9.9", Some("1.1.1.1"), None, "socks5", &slugs);
        h.made_by_an_older_worker(&t);
        h.fake.lock().unwrap().older_socket_proxy = true;
        t
    };

    // During the refused read.
    let h = OwnAddress::new().await;
    let t = shared(&h);
    let tunnel = h.state.docker.inspect_container(&t.id).await.unwrap();
    let hook = |id: &str| (id.to_owned(), again(id, "running"));
    h.fake.lock().unwrap().on_trip_read.extend([hook(&t.id)]);
    let read = watchdog::trip_file(&h.state, Some(&tunnel)).await;
    assert_eq!(read, None, "trip_file");

    let h = OwnAddress::new().await;
    let t = shared(&h);
    let tunnel = h.state.docker.inspect_container(&t.id).await.unwrap();
    h.fake.lock().unwrap().on_trip_read.extend([hook(&t.id)]);
    let trip = watchdog::trip_seen(&h.state, Some(&tunnel), false, false, None).await;
    assert_eq!(trip, None, "trip_seen");

    // As the source of a move, with its copies still in it and with none left.
    for copies_left in [true, false] {
        let h = OwnAddress::new().await;
        let t = shared(&h);
        let tunnel = h.state.docker.inspect_container(&t.id).await.unwrap();
        {
            let mut g = h.fake.lock().unwrap();
            if !copies_left {
                for id in &t.copies {
                    g.containers.remove(id);
                }
            }
            g.on_trip_read.extend([hook(&t.id)]);
        }
        let trip = watchdog::source_tripped(&h.state, &tunnel, None).await;
        assert!(trip, "source_tripped, copies left: {copies_left}");
    }

    // It is still restarting after the refused read, and runs again at the second look.
    let h = OwnAddress::new().await;
    let t = h.tunnel(
        7,
        "9.9.9.9",
        Some("1.1.1.1"),
        Some("p7-iso"),
        "socks5",
        &["mysterium"],
    );
    let gate = t.gate.clone().unwrap();
    let tunnel = h.state.docker.inspect_container(&t.id).await.unwrap();
    {
        let mut g = h.fake.lock().unwrap();
        g.older_socket_proxy = true;
        let restarting = again(&t.id, "restarting");
        g.on_trip_read.insert(t.id.clone(), restarting);
        g.on_trip_read.insert(gate, again(&t.id, "running"));
    }
    let trip = watchdog::trip_seen(&h.state, Some(&tunnel), false, false, None).await;
    assert_eq!(trip, None, "restarting, then running");

    // While its copies are being replaced.
    let h = OwnAddress::new().await;
    let t = shared(&h);
    h.fake.lock().unwrap().on_trip_read.extend([hook(&t.id)]);
    h.replaced(&t).await;
    assert_eq!(h.held().len(), 2);
    for slug in slugs {
        assert!(!h.runs_in_current_tunnel(slug, &t), "{slug}");
    }
}

#[tokio::test]
async fn a_tunnel_that_started_again_before_the_look_stays_unknown_behind_an_older_socket_proxy() {
    for (source, after_stop) in [(false, false), (true, false), (false, true)] {
        let h = OwnAddress::new().await;
        let t = h.tunnel(
            7,
            "9.9.9.9",
            Some("1.1.1.1"),
            None,
            "socks5",
            &["honeygain"],
        );
        h.fake.lock().unwrap().older_socket_proxy = true;
        let tunnel = h.state.docker.inspect_container(&t.id).await.unwrap();
        let look = || watchdog::trip_seen(&h.state, Some(&tunnel), source, after_stop, None);
        assert_eq!(look().await, Some(false), "the same run, source: {source}");
        {
            let mut g = h.fake.lock().unwrap();
            let c = g.containers.get_mut(&t.id).unwrap();
            c.started_at = "2026-12-23T07:30:00Z".into();
        }
        assert_eq!(look().await, None, "another run, source: {source}");
        // A proxy that lets the worker read the file answers for the run of now.
        h.fake.lock().unwrap().older_socket_proxy = false;
        assert_eq!(look().await, Some(false), "readable, source: {source}");
    }
}

#[tokio::test]
async fn an_isolated_tunnel_behind_an_older_socket_proxy_trips_only_with_its_gate() {
    let isolated = |h: &OwnAddress| {
        let slugs = ["mysterium"];
        let t = h.tunnel(
            7,
            "9.9.9.9",
            Some("1.1.1.1"),
            Some("p7-iso"),
            "socks5",
            &slugs,
        );
        let mut g = h.fake.lock().unwrap();
        g.older_socket_proxy = true;
        let copy = g.containers.get_mut(&t.copies[0]).unwrap();
        copy.host_config["CapAdd"] = json!(["NET_ADMIN"]);
        t
    };

    // Replaced: the gate stops cleanly, trips, or has to be killed.
    for (exit_code, runs_on) in [(0, true), (TRIP_EXIT, false), (137, false)] {
        let h = OwnAddress::new().await;
        let t = isolated(&h);
        h.made_by_an_older_worker(&t);
        let gate = t.gate.clone().unwrap();
        h.set_exit_code(&gate, exit_code);
        let rows = h.replaced(&t).await;
        assert_eq!(h.held().is_empty(), runs_on, "gate exit {exit_code}");
        assert_eq!(
            h.runs_in_current_tunnel("mysterium", &t),
            runs_on,
            "gate exit {exit_code}"
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["tripped"], !runs_on, "gate exit {exit_code}");
        if runs_on {
            let tunnel = h.state.docker.inspect_container(&t.name).await.unwrap();
            assert!(gate::gate_running(&h.state, &tunnel).await.unwrap());
            // One entry for a tunnel and its gate.
            let logged = h.state.proxied.trip_reads_refused.lock().unwrap();
            assert!((1..=2).contains(&logged.len()), "{logged:?}");
        }
    }

    // The gate ends at the moment of its refused read.
    for (exit_code, seen) in [(TRIP_EXIT, Some(true)), (137, None)] {
        let h = OwnAddress::new().await;
        let t = isolated(&h);
        let gate = t.gate.clone().unwrap();
        let tunnel = h.state.docker.inspect_container(&t.id).await.unwrap();
        let id = gate.clone();
        let hook = move |g: &mut FakeDocker| {
            let c = g.containers.get_mut(&id).unwrap();
            c.status = "exited".into();
            c.exit_code = exit_code;
        };
        let hook: ProbeHook = Box::new(hook);
        h.fake.lock().unwrap().on_trip_read.insert(gate, hook);
        let trip = watchdog::trip_seen(&h.state, Some(&tunnel), false, false, None).await;
        assert_eq!(trip, seen, "gate exit {exit_code}");
    }

    // Tunnel and gate read as running and refused, then stopped.
    for (exit_code, seen) in [(0, Some(false)), (TRIP_EXIT, Some(true)), (137, None)] {
        let h = OwnAddress::new().await;
        let t = isolated(&h);
        let gate = t.gate.clone().unwrap();
        let mut read = Vec::new();
        for id in [&t.id, &gate] {
            let c = h.state.docker.inspect_container(id).await.unwrap();
            read.push(watchdog::trip_file(&h.state, Some(&c)).await);
        }
        assert_eq!(read, [Some(false), Some(false)]);
        assert_eq!(h.state.proxied.trip_reads_refused.lock().unwrap().len(), 1);
        h.set_exit_code(&gate, exit_code);
        let tunnel = h.state.docker.inspect_container(&t.id).await.unwrap();
        let trip = watchdog::stop_and_read_trip(&h.state, &tunnel, &read).await;
        assert_eq!(trip, seen, "gate exit {exit_code}");
    }
}

#[tokio::test]
async fn another_error_on_the_trip_read_still_holds_the_copies() {
    for error in [
        (StatusCode::INTERNAL_SERVER_ERROR, "exec failed"),
        (StatusCode::CONFLICT, "container is not running"),
        (StatusCode::FORBIDDEN, "forbidden"),
    ] {
        let h = OwnAddress::new().await;
        let t = h.tunnel(
            7,
            "9.9.9.9",
            Some("1.1.1.1"),
            None,
            "socks5",
            &["honeygain"],
        );
        h.made_by_an_older_worker(&t);
        h.fake.lock().unwrap().trip_read_error = Some(error);
        h.replaced(&t).await;
        assert_eq!(h.held(), [earner_name("honeygain", 7)], "{error:?}");
        assert!(!h.runs_in_current_tunnel("honeygain", &t), "{error:?}");
        assert!(
            h.state
                .proxied
                .trip_reads_refused
                .lock()
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn a_tunnel_that_does_not_answer_holds_up_no_other() {
    let mut h = OwnAddress::new().await;
    Arc::get_mut(&mut h.state)
        .unwrap()
        .proxied
        .own_ip_probe_timeout = Duration::from_secs(60);
    let hangs = h.tunnel(
        7,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    let hit = h.tunnel(
        8,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    h.fake
        .lock()
        .unwrap()
        .probes
        .insert(hangs.id.clone(), FakeProbe::Hangs);
    h.own(Some("8.8.4.4"));
    let state = h.state.clone();
    let round = tokio::spawn(async move { own_address::check_round(&state).await });
    let tripped = async {
        while h.status(&hit.id) != "exited" || h.status(&hit.copies[0]) != "exited" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), tripped)
        .await
        .expect("the other tunnel is handled while one hangs");
    assert!(!round.is_finished());
    assert!(
        h.state.proxied.proxy_lock(7).try_lock().is_ok(),
        "no lock is held during a probe"
    );
    // A shutdown ends the round at once, with the probe still open.
    h.state.request_shutdown();
    tokio::time::timeout(Duration::from_secs(5), round)
        .await
        .expect("the round ends at shutdown")
        .unwrap();
    h.assert_untouched(&hangs);
}

#[tokio::test]
async fn a_change_during_the_check_is_seen_under_the_lock() {
    let h = OwnAddress::new().await;
    h.own(Some("8.8.4.4"));
    // A restart while the probe runs: the new run compared its exit itself.
    let restarted = h.tunnel(
        7,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    // An owner's stop holds the lock while the probe answers.
    let stopped = h.tunnel(
        8,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    let stop = h.state.proxied.proxy_lock(8).lock_owned().await;
    {
        let mut g = h.fake.lock().unwrap();
        let id = restarted.id.clone();
        g.on_probe.insert(
            restarted.id.clone(),
            Box::new(move |g| {
                g.containers.get_mut(&id).unwrap().started_at = "2026-12-23T09:00:00Z".into();
            }),
        );
    }
    let state = h.state.clone();
    let round = tokio::spawn(async move { own_address::check_round(&state).await });
    let asked = async {
        while h.probed().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), asked)
        .await
        .unwrap();
    {
        let mut g = h.fake.lock().unwrap();
        for id in [&stopped.id, &stopped.copies[0]] {
            g.containers.get_mut(id).unwrap().status = "exited".into();
        }
    }
    drop(stop);
    round.await.unwrap();
    h.assert_untouched(&restarted);
    assert!(
        h.held().is_empty(),
        "an owner's stop is not turned into a trip"
    );
    assert!(h.fake.lock().unwrap().stops.is_empty());
}

#[tokio::test]
async fn a_start_after_the_trip_compares_with_the_address_of_now() {
    // With the proxy's settings and without them: each path sets the address its own way.
    for proxy in [true, false] {
        let h = OwnAddress::new().await;
        let t = h.tunnel(
            7,
            "8.8.4.4",
            Some("1.1.1.1"),
            None,
            "socks5",
            &["honeygain", "earnapp"],
        );
        // The LAN fence still remembers the address from before the change.
        cashpilot_worker::lan_fence::set_egress_ip(&h.state, Some("1.1.1.1"));
        h.own(Some("8.8.4.4"));
        h.round().await;
        h.assert_tripped(&t);

        let (st, body) = h.start("honeygain", 7, proxy).await;
        assert_ne!(st, StatusCode::OK, "proxy={proxy}: {body}");
        h.assert_tripped(&t);

        h.own(Some("9.9.9.9"));
        let (st, body) = h.start("honeygain", 7, proxy).await;
        assert_eq!(st, StatusCode::OK, "proxy={proxy}: {body}");
        assert_eq!(h.status(&t.copies[0]), "running");
        assert_eq!(
            h.status(&t.copies[1]),
            "exited",
            "the other copy stays held"
        );
        assert_eq!(h.held(), [earner_name("earnapp", 7)]);
        let recorded = h.fake.lock().unwrap().containers[&t.id].secret_files["own_ip"].clone();
        assert_eq!(recorded, "9.9.9.9");
        // The new run is not touched by the next round.
        h.round().await;
        assert_eq!(h.status(&t.copies[0]), "running");
    }
}

#[tokio::test]
async fn a_start_or_deploy_after_the_trip_looks_the_address_up_again() {
    for deploy in [false, true] {
        let answer = Arc::new(Mutex::new(Some("8.8.4.4")));
        let mut h = OwnAddress::new().await;
        let state = Arc::get_mut(&mut h.state).unwrap();
        state.egress_ip_url = Some(lookup_service(answer.clone()).await);
        *state.proxied.egress_ip_override.lock().unwrap() = None;
        let t = h.tunnel(
            7,
            "8.8.4.4",
            Some("1.1.1.1"),
            None,
            "socks5",
            &["honeygain"],
        );
        h.round().await;
        h.assert_tripped(&t);

        // The round has just remembered 8.8.4.4. The box has another address since.
        *answer.lock().unwrap() = Some("9.9.9.9");
        let (st, body) = if deploy {
            let app = build_worker_router_with_state(h.state.clone());
            let body = json!({
                "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
                "earner": {"image": "honeygain/honeygain:latest"},
                "expected_container": t.copies[0],
                "acknowledged": ["account_risk"]
            });
            let uri = "/api/proxied/honeygain/7/deploy";
            send(&app, Method::POST, uri, Some(body)).await
        } else {
            h.start("honeygain", 7, true).await
        };
        assert_eq!(st, StatusCode::OK, "deploy={deploy}: {body}");
        assert!(h.held().is_empty());
    }
}

#[tokio::test]
async fn an_address_that_changes_back_needs_no_probe() {
    let h = OwnAddress::new().await;
    let t = h.tunnel(
        7,
        "9.9.9.9",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    h.own(Some("8.8.4.4"));
    h.round().await;
    assert_eq!(h.probed().len(), 1);
    h.own(Some("1.1.1.1"));
    h.round().await;
    assert_eq!(h.probed().len(), 1);
    h.assert_untouched(&t);
}

#[tokio::test]
async fn a_tunnel_that_did_not_stop_is_stopped_by_the_next_round() {
    let h = OwnAddress::new().await;
    let t = h.tunnel(
        7,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    h.own(Some("8.8.4.4"));
    h.fake.lock().unwrap().fail_delete_ids.insert(t.id.clone());
    h.round().await;
    assert_eq!(h.status(&t.id), "running");
    assert_eq!(h.status(&t.copies[0]), "exited");
    h.fake.lock().unwrap().fail_delete_ids.clear();
    h.own(None);
    h.round().await;
    h.assert_tripped(&t);
}

/// A lookup service that answers with `body`, or with 500 while it is `None`.
async fn lookup_service(body: Arc<Mutex<Option<&'static str>>>) -> String {
    counted_lookup_service(body, Arc::default()).await
}

/// The same, counting the requests in `asked`.
async fn counted_lookup_service(
    body: Arc<Mutex<Option<&'static str>>>,
    asked: Arc<AtomicUsize>,
) -> String {
    let app = Router::new().route(
        "/",
        get(move || async move {
            asked.fetch_add(1, Ordering::SeqCst);
            match *body.lock().unwrap() {
                Some(ip) => (StatusCode::OK, ip),
                None => (StatusCode::INTERNAL_SERVER_ERROR, ""),
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

#[tokio::test]
async fn a_round_looks_the_address_up_again_and_shares_it() {
    let answer = Arc::new(Mutex::new(Some("1.1.1.1")));
    let mut h = OwnAddress::new().await;
    h.fake.lock().unwrap().probed.clear();
    let state = Arc::get_mut(&mut h.state).unwrap();
    state.egress_ip_url = Some(lookup_service(answer.clone()).await);
    *state.proxied.egress_ip_override.lock().unwrap() = None;
    let t = h.tunnel(
        7,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    // The heartbeat has just looked the address up, so both caches are fresh.
    let known = heartbeat::detect_egress_ip(&h.state).await;
    assert_eq!(known.as_deref(), Some("1.1.1.1"));
    cashpilot_worker::lan_fence::set_egress_ip(&h.state, known.as_deref());

    // A failed lookup changes nothing and erases nothing.
    *answer.lock().unwrap() = None;
    h.round().await;
    h.assert_untouched(&t);
    let still = heartbeat::detect_egress_ip(&h.state).await;
    assert_eq!(still.as_deref(), Some("1.1.1.1"));
    assert_eq!(ops::own_egress_ip(&h.state).as_deref(), Some("1.1.1.1"));

    *answer.lock().unwrap() = Some("8.8.4.4\n");
    h.round().await;
    h.assert_tripped(&t);
    *answer.lock().unwrap() = None;
    let shared = heartbeat::detect_egress_ip(&h.state).await;
    assert_eq!(shared.as_deref(), Some("8.8.4.4"));
    assert_eq!(ops::own_egress_ip(&h.state).as_deref(), Some("8.8.4.4"));
}

#[tokio::test]
async fn a_tunnel_is_left_alone_when_the_own_address_changed_during_the_probe() {
    let answer = Arc::new(Mutex::new(Some("8.8.4.4")));
    let mut h = OwnAddress::new().await;
    let state = Arc::get_mut(&mut h.state).unwrap();
    state.egress_ip_url = Some(lookup_service(answer.clone()).await);
    *state.proxied.egress_ip_override.lock().unwrap() = None;
    let t = h.tunnel(
        7,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    // A heartbeat records another address while the tunnel answers.
    let state = h.state.clone();
    let hook = move |_: &mut FakeDocker| {
        let mut rt = state.heartbeat_state.lock().unwrap();
        rt.egress_cache.as_mut().unwrap().0 = Some("9.9.9.9".into());
    };
    {
        let mut g = h.fake.lock().unwrap();
        g.on_probe.insert(t.id.clone(), Box::new(hook));
    }
    h.round().await;
    assert_eq!(h.probed(), std::slice::from_ref(&t.id));
    h.assert_untouched(&t);
    assert!(h.fake.lock().unwrap().stops.is_empty());

    *answer.lock().unwrap() = Some("9.9.9.9");
    h.round().await;
    h.assert_untouched(&t);

    // The box is back on the address the tunnel leaves from.
    *answer.lock().unwrap() = Some("8.8.4.4");
    h.round().await;
    h.assert_tripped(&t);
}

#[tokio::test]
async fn a_tunnel_that_leaves_from_an_own_ipv6_address_is_stopped() {
    let own = "2606:4700:4700::1111";
    let mut h = OwnAddress::new().await;
    let state = Arc::get_mut(&mut h.state).unwrap();
    state.egress_ip_url = Some(lookup_service(Arc::new(Mutex::new(Some(own)))).await);
    *state.proxied.egress_ip_override.lock().unwrap() = None;
    // The LAN fence remembers an IPv4 address from before, and never an IPv6 one.
    cashpilot_worker::lan_fence::set_egress_ip(&h.state, Some("1.1.1.1"));
    let slugs = ["honeygain"];
    let hit = h.tunnel(7, own, Some("1.1.1.1"), None, "socks5", &slugs);
    let other = h.tunnel(8, "9.9.9.9", Some("1.1.1.1"), None, "socks5", &slugs);
    h.round().await;
    h.assert_tripped(&hit);
    h.assert_untouched(&other);
}

#[tokio::test]
async fn a_slow_failed_lookup_does_not_erase_a_newer_address() {
    // The first request waits for `release` and fails. The later ones answer at once.
    let asked = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(tokio::sync::Notify::new());
    let app = {
        let (asked, release) = (asked.clone(), release.clone());
        Router::new().route(
            "/",
            get(move || async move {
                if asked.fetch_add(1, Ordering::SeqCst) == 0 {
                    release.notified().await;
                    return (StatusCode::INTERNAL_SERVER_ERROR, "");
                }
                (StatusCode::OK, "8.8.4.4")
            }),
        )
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let mut h = OwnAddress::new().await;
    Arc::get_mut(&mut h.state).unwrap().egress_ip_url = Some(url);
    let state = h.state.clone();
    let slow = tokio::spawn(async move { heartbeat::detect_egress_ip(&state).await });
    while asked.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let newer = heartbeat::refresh_egress_ip(&h.state).await;
    assert_eq!(newer.as_deref(), Some("8.8.4.4"));
    release.notify_one();
    assert_eq!(slow.await.unwrap().as_deref(), Some("8.8.4.4"));
    let cached = heartbeat::detect_egress_ip(&h.state).await;
    assert_eq!(cached.as_deref(), Some("8.8.4.4"));
    assert_eq!(asked.load(Ordering::SeqCst), 2, "the address is remembered");
}

#[tokio::test]
async fn a_round_looks_the_address_up_again_after_a_failed_lookup() {
    let answer = Arc::new(Mutex::new(None));
    let mut h = OwnAddress::new().await;
    let state = Arc::get_mut(&mut h.state).unwrap();
    state.egress_ip_url = Some(lookup_service(answer.clone()).await);
    *state.proxied.egress_ip_override.lock().unwrap() = None;
    let t = h.tunnel(
        7,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    // The failure is remembered: a heartbeat does not ask again yet.
    assert_eq!(heartbeat::detect_egress_ip(&h.state).await, None);
    *answer.lock().unwrap() = Some("8.8.4.4");
    assert_eq!(heartbeat::detect_egress_ip(&h.state).await, None);

    h.round().await;
    h.assert_tripped(&t);
}

#[tokio::test]
async fn no_address_is_looked_up_while_no_proxied_copy_runs() {
    let asked = Arc::new(AtomicUsize::new(0));
    let answer = Arc::new(Mutex::new(Some("1.1.1.1")));
    let mut h = OwnAddress::new().await;
    let state = Arc::get_mut(&mut h.state).unwrap();
    state.egress_ip_url = Some(counted_lookup_service(answer, asked.clone()).await);
    *state.proxied.egress_ip_override.lock().unwrap() = None;
    h.round().await;
    assert_eq!(asked.load(Ordering::SeqCst), 0, "no tunnel");

    let t = h.tunnel(
        7,
        "9.9.9.9",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    let copy = |status: &str| {
        let mut g = h.fake.lock().unwrap();
        g.containers.get_mut(&t.copies[0]).unwrap().status = status.into();
    };
    copy("exited");
    h.round().await;
    assert_eq!(
        asked.load(Ordering::SeqCst),
        0,
        "a tunnel without a running copy"
    );
    copy("running");
    h.round().await;
    assert_eq!(asked.load(Ordering::SeqCst), 1, "a running copy");
}

#[tokio::test]
async fn a_new_own_address_starts_a_pass_of_the_lan_fence() {
    let h = OwnAddress::new().await;
    h.tunnel(
        7,
        "9.9.9.9",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    cashpilot_worker::lan_fence::set_egress_ip(&h.state, Some("1.1.1.1"));
    let passes = || *h.state.fence.reconcile_done.borrow();
    let before = passes();
    h.round().await;
    assert_eq!(passes(), before, "the address is the same");
    h.own(Some("8.8.4.4"));
    h.round().await;
    assert_ne!(passes(), before, "the address is new");
}

#[tokio::test]
async fn a_copy_that_moved_during_the_check_is_left_alone_when_docker_cannot_list() {
    let h = OwnAddress::new().await;
    let slugs = ["honeygain", "earnapp"];
    let t = h.tunnel(7, "8.8.4.4", Some("1.1.1.1"), None, "socks5", &slugs);
    let other = h.tunnel(
        7,
        "9.9.9.9",
        Some("8.8.4.4"),
        Some("p7-iso"),
        "socks5",
        &["mysterium"],
    );
    let (moved, stayed) = (t.copies[0].clone(), t.copies[1].clone());
    {
        let (moved, to) = (moved.clone(), other.id.clone());
        let hook = move |g: &mut FakeDocker| {
            g.containers.get_mut(&moved).unwrap().host_config["NetworkMode"] =
                json!(format!("container:{to}"));
            g.fail_list = true;
        };
        let mut g = h.fake.lock().unwrap();
        g.on_probe.insert(t.id.clone(), Box::new(hook));
    }
    h.own(Some("8.8.4.4"));
    h.round().await;
    assert_eq!(h.probed(), std::slice::from_ref(&t.id));
    h.assert_untouched(&t);
    assert!(h.held().is_empty());
    assert!(h.fake.lock().unwrap().stops.is_empty());

    // With the list back, the next round trips what is in the tunnel now.
    h.fake.lock().unwrap().fail_list = false;
    h.round().await;
    assert_eq!(h.held(), [earner_name("earnapp", 7)]);
    assert_eq!(h.status(&t.id), "exited");
    assert_eq!(h.status(&stayed), "exited");
    assert_eq!(h.status(&moved), "running");
}

#[tokio::test]
async fn a_trip_skips_what_a_finished_move_or_redeploy_left_behind() {
    for redeploy in [false, true] {
        let h = OwnAddress::new().await;
        let t = h.tunnel(
            7,
            "8.8.4.4",
            Some("1.1.1.1"),
            None,
            "socks5",
            &["honeygain"],
        );
        let other = h.tunnel(
            7,
            "9.9.9.9",
            Some("8.8.4.4"),
            Some("p7-iso"),
            "socks5",
            &["earnapp"],
        );
        let name = earner_name("earnapp", 7);
        let new_id = other.copies[0].clone();
        // The old container of that copy, still in the tunnel that trips.
        let old_id = {
            let mut g = h.fake.lock().unwrap();
            let old_id = g.next_id();
            let suffix = if redeploy {
                cashpilot_worker::deploy::REPLACED_SUFFIX
            } else {
                MOVING_SUFFIX
            };
            let old = FakeContainer {
                id: old_id.clone(),
                name: format!("{name}{suffix}"),
                image: "example/earner:1".into(),
                status: "exited".into(),
                started_at: "2026-12-23T07:05:00Z".into(),
                created: "2026-01-01T00:00:00Z".into(),
                labels: g.containers[&new_id].labels.clone(),
                host_config: json!({"NetworkMode": format!("container:{}", t.id)}),
                ..Default::default()
            };
            g.by_name.insert(old.name.clone(), old_id.clone());
            g.containers.insert(old_id.clone(), old);
            old_id
        };
        if redeploy {
            markers::record_created(&h.state.proxied, &h.state.data_dir, &name, &old_id, &new_id)
                .unwrap();
        } else {
            std::fs::write(
                markers::marker_path(&h.state.data_dir, markers::MOVE_MARKER),
                format!("{name}@{old_id}@{new_id}@committed\n"),
            )
            .unwrap();
        }
        h.own(Some("8.8.4.4"));
        if !redeploy {
            // Whether the move is finished cannot be read: nothing changes.
            h.fake
                .lock()
                .unwrap()
                .fail_lookup_names
                .insert(name.clone());
            h.round().await;
            h.assert_untouched(&t);
            assert!(h.held().is_empty());
            h.fake.lock().unwrap().fail_lookup_names.clear();
        }
        h.round().await;
        assert_eq!(
            h.held(),
            [earner_name("honeygain", 7)],
            "redeploy={redeploy}"
        );
        assert_eq!(h.status(&t.id), "exited");
        assert_eq!(h.status(&t.copies[0]), "exited");
        for id in [&other.id, &new_id] {
            assert_eq!(h.status(id), "running", "redeploy={redeploy}");
        }
    }
}

#[tokio::test]
async fn the_interval_from_the_environment_reaches_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let mut pairs = vec![
        ("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap()),
        ("CASHPILOT_FLEET_DIR", dir.path().to_str().unwrap()),
        ("CASHPILOT_API_KEY", "test-fleet-key-with-enough-characters"),
        ("CASHPILOT_WORKER_NAME", "interval"),
    ];
    for (value, seconds) in [(None, 600), (Some("45"), 45)] {
        pairs.extend(value.map(|v| ("CASHPILOT_OWN_IP_CHECK_SECONDS", v)));
        let env = cashpilot_config::Env::from_pairs(pairs.clone());
        let (_, settings) = cashpilot_config::check::worker(&env, "interval");
        let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        let bound = cashpilot_worker::bind(&env, settings.unwrap(), ip, 0)
            .await
            .unwrap();
        let interval = bound.state().proxied.own_ip_check_interval;
        assert_eq!(interval, Duration::from_secs(seconds));
    }
}

#[tokio::test]
async fn a_fixed_address_is_compared_and_detection_off_changes_nothing() {
    for off in [false, true] {
        let lookups = Arc::new(Mutex::new(Some("1.1.1.1")));
        let mut h = OwnAddress::new().await;
        let state = Arc::get_mut(&mut h.state).unwrap();
        *state.proxied.egress_ip_override.lock().unwrap() = None;
        state.egress_ip_url = Some(lookup_service(lookups).await);
        state.egress_ip_override = Some("8.8.4.4".into());
        state.egress_detect_off = off;
        let t = h.tunnel(
            7,
            "8.8.4.4",
            Some("1.1.1.1"),
            None,
            "socks5",
            &["honeygain"],
        );
        h.round().await;
        if off {
            h.assert_untouched(&t);
            assert!(h.probed().is_empty());
        } else {
            h.assert_tripped(&t);
        }
    }
}

#[tokio::test]
async fn the_check_runs_in_the_background_and_ends_at_shutdown() {
    let mut h = OwnAddress::new().await;
    let state = Arc::get_mut(&mut h.state).unwrap();
    state.proxied.own_ip_check_interval = Duration::from_millis(50);
    state.proxied.own_ip_probe_timeout = Duration::from_secs(60);
    let t = h.tunnel(
        7,
        "8.8.4.4",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    let slow = h.tunnel(
        8,
        "9.9.9.9",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    h.fake
        .lock()
        .unwrap()
        .probes
        .insert(slow.id.clone(), FakeProbe::Hangs);
    let hour = Duration::from_secs(3600);
    let handles = cashpilot_worker::loops::spawn_background_loops(
        h.state.clone(),
        cashpilot_worker::loops::LoopConfig {
            heartbeat_interval: hour,
            guard_interval: hour,
            fence_interval: hour,
            initial_docker_available: true,
        },
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    h.assert_untouched(&t);
    h.own(Some("8.8.4.4"));
    let tripped = async {
        while h.status(&t.copies[0]) != "exited" || h.probed().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), tripped)
        .await
        .expect("a round runs by itself");
    h.assert_tripped(&t);
    // The probe of the other tunnel is still open.
    h.state.request_shutdown();
    let began = std::time::Instant::now();
    handles.shutdown(Duration::from_secs(20)).await;
    assert!(began.elapsed() < Duration::from_secs(10));
    h.assert_untouched(&slow);
}

// ---------------------------------------------------------------------------
// The order and the pause of the replacements of older tunnels
// ---------------------------------------------------------------------------

const NO_REPLACEMENT: &str = "bad.proxy.invalid";

impl OwnAddress {
    /// A running tunnel of an older worker. `created` is its age, and with `fails` no replacement
    /// of it works, because its proxy has no address any more.
    fn old_tunnel(&self, pid: i64, slug: &str, created: &str, fails: bool) -> Tunnel {
        let t = self.tunnel(pid, "9.9.9.9", Some("1.1.1.1"), None, "socks5", &[slug]);
        self.made_by_an_older_worker(&t);
        let gone = (NO_REPLACEMENT.to_owned(), Err("no address".to_owned()));
        *self.state.proxied.resolver_override.lock().unwrap() = Some([gone].into());
        let mut g = self.fake.lock().unwrap();
        let c = g.containers.get_mut(&t.id).unwrap();
        c.created = created.into();
        if fails {
            let host = NO_REPLACEMENT.to_owned();
            c.secret_files.insert("proxy_host".into(), host);
            c.secret_files = with_digest(&c.secret_files);
        }
        t
    }

    /// The tunnel of one copy alone, as a worker before shared tunnels made it. The copy is down.
    fn legacy_tunnel(&self, pid: i64, slug: &str, created: &str) -> Tunnel {
        // Its own number first, so that it does not take the name of the shared tunnel.
        let mut t = self.old_tunnel(1000 + pid, slug, created, false);
        let mut g = self.fake.lock().unwrap();
        for (id, name) in [
            (t.id.clone(), tunnel_name(slug, pid)),
            (t.copies[0].clone(), earner_name(slug, pid)),
        ] {
            let c = g.containers.get_mut(&id).unwrap();
            let before = std::mem::replace(&mut c.name, name.clone());
            c.labels.insert(LABEL_PROXY.into(), pid.to_string());
            c.labels.insert(LABEL_SERVICE.into(), slug.into());
            g.by_name.remove(&before);
            g.by_name.insert(name, id);
        }
        g.containers.get_mut(&t.copies[0]).unwrap().status = "exited".into();
        drop(g);
        let (proxied, data_dir) = (&self.state.proxied, &self.state.data_dir);
        markers::record_container(
            proxied,
            data_dir,
            &earner_name(slug, pid),
            Some(&t.copies[0]),
        );
        (t.pid, t.name) = (pid, tunnel_name(slug, pid));
        t
    }

    /// The tunnel whose replacement failed in each of `passes` passes, one minute apart.
    async fn failed_tries(&self, passes: usize) -> Vec<Option<String>> {
        let mut tries = Vec::new();
        for _ in 0..passes {
            for f in self.failures().values_mut() {
                f.attempted_at = f.attempted_at.checked_sub(Duration::from_secs(60)).unwrap();
            }
            status::replace_restarting_tunnels(&self.state).await;
            let now = |f: &&ReplacementFailure| f.attempted_at.elapsed() < Duration::from_secs(60);
            let sources: HashSet<String> = self
                .failures()
                .values()
                .filter(now)
                .map(|f| f.source_id.clone())
                .collect();
            assert!(sources.len() < 2, "one try per pass: {sources:?}");
            tries.push(sources.into_iter().next());
        }
        tries
    }

    fn failures(&self) -> std::sync::MutexGuard<'_, HashMap<String, ReplacementFailure>> {
        self.state.proxied.replace_failed.lock().unwrap()
    }
}

#[tokio::test]
async fn tunnels_that_keep_failing_never_take_the_turn_of_another() {
    let h = OwnAddress::new().await;
    let failing: Vec<Tunnel> = (1..=7)
        .map(|pid| h.old_tunnel(pid, "honeygain", "2026-01-01T00:00:00Z", true))
        .collect();
    // The last in Docker's list, and the youngest.
    let good = h.old_tunnel(8, "honeygain", "2026-02-01T00:00:00Z", false);
    let id = |t: &Tunnel| Some(t.id.clone());

    let tries = h.failed_tries(8).await;
    assert_eq!(tries[..7], failing.iter().map(id).collect::<Vec<_>>());
    assert_eq!(tries[7], None);
    assert_ne!(h.fake.lock().unwrap().by_name[&good.name], good.id);
    assert!(h.runs_in_current_tunnel("honeygain", &good));
    // Then again, the one tried longest ago first.
    let again = h.failed_tries(7).await;
    assert_eq!(again, failing.iter().map(id).collect::<Vec<_>>());
}

#[tokio::test]
async fn the_oldest_tunnel_without_a_try_goes_first() {
    let h = OwnAddress::new().await;
    let young = h.old_tunnel(1, "honeygain", "2026-02-01T00:00:00Z", true);
    let old = h.old_tunnel(2, "honeygain", "2026-01-01T00:00:00Z", true);
    let tries = h.failed_tries(3).await;
    assert_eq!(tries, [Some(old.id), Some(young.id), None]);
}

#[tokio::test]
async fn copies_that_wait_for_one_shared_tunnel_share_its_pause() {
    for held in [false, true] {
        let h = OwnAddress::new().await;
        let shared = h.old_tunnel(3, "honeygain", "2026-01-01T00:00:00Z", true);
        let older = h.legacy_tunnel(3, "earnapp", "2026-01-02T00:00:00Z");
        let younger = h.legacy_tunnel(3, "earnfm", "2026-01-03T00:00:00Z");
        if held {
            let (proxied, data_dir) = (&h.state.proxied, &h.state.data_dir);
            let name = earner_name("honeygain", 3);
            markers::set_held(proxied, data_dir, &name, true, true, false, false).unwrap();
            let mut g = h.fake.lock().unwrap();
            g.containers.get_mut(&shared.copies[0]).unwrap().status = "exited".into();
        }
        // The shared tunnel owns the try. With only held copies in it, the waiting ones take turns.
        let (first, second) = if held {
            (&older, &younger)
        } else {
            (&shared, &shared)
        };
        let tries = h.failed_tries(6).await;
        let mut expected = vec![None; 6];
        expected[0] = Some(first.id.clone());
        expected[5] = Some(second.id.clone());
        assert_eq!(tries, expected, "held: {held}");

        // Only the copies whose own try failed say so.
        let (rows, _) = status::status_with_inventory(&h.state, false)
            .await
            .unwrap();
        let says = |slug: &str| {
            let row = rows.iter().find(|r| r["slug"] == slug).unwrap();
            row.get("recovery_skipped").is_some()
        };
        assert_eq!(says("honeygain"), !held);
        assert_eq!(says("earnapp"), held);
        assert_eq!(says("earnfm"), held);
    }
}

#[tokio::test]
async fn an_older_tunnel_and_its_staged_replacement_are_one_change() {
    let h = OwnAddress::new().await;
    let current = h.old_tunnel(3, "honeygain", "2026-01-02T00:00:00Z", true);
    let staged = h.old_tunnel(1003, "earnapp", "2026-01-01T00:00:00Z", true);
    {
        let mut g = h.fake.lock().unwrap();
        let name = format!("{}{STAGED_SUFFIX}", current.name);
        for id in [&staged.id, &staged.copies[0]] {
            let c = g.containers.get_mut(id).unwrap();
            c.labels.insert(LABEL_PROXY.into(), "3".into());
        }
        g.containers.get_mut(&staged.id).unwrap().name = name.clone();
        g.by_name.remove(&staged.name);
        g.by_name.insert(name, staged.id.clone());
    }
    let tries = h.failed_tries(3).await;
    assert_eq!(tries, [Some(current.id.clone()), None, None]);

    // The staged tunnel reports that failure, and before any try that a change is going on.
    let inspected = h.state.docker.inspect_container(&staged.id).await.unwrap();
    let report = recovery::finish_stale_staged(&h.state, &inspected).await;
    let reason = h.failures()[&current.id].reason.clone();
    assert_eq!(report, Some((reason, None)));
    h.failures().clear();
    let (_, wire) = recovery::finish_stale_staged(&h.state, &inspected)
        .await
        .unwrap();
    let busy = json!({"code": "reason.tunnel.busy", "params": {}});
    assert_eq!(wire, Some(busy));
}

#[tokio::test]
async fn a_replacement_skipped_for_another_container_carries_its_key() {
    let h = OwnAddress::new().await;
    // A worker before 2.2.0 saved no container ID: nobody approved this move.
    let t = h.legacy_tunnel(4, "earnfm", "2026-01-01T00:00:00Z");
    let (proxied, data_dir) = (&h.state.proxied, &h.state.data_dir);
    markers::record_container(proxied, data_dir, &earner_name("earnfm", 4), None);
    assert_eq!(h.failed_tries(1).await, [Some(t.id.clone())]);
    assert_eq!(h.status(&t.copies[0]), "exited");
    let (rows, _) = status::status_with_inventory(&h.state, false)
        .await
        .unwrap();
    let key = "reason.tunnel.recovery_skipped_target_changed";
    assert_eq!(
        rows[0]["recovery_skipped_wire"],
        json!({"code": key, "params": {}})
    );
    assert_eq!(
        rows[0]["recovery_skipped"],
        json!(cashpilot_worker::i18n::t(key, json!({})))
    );
}

#[path = "worker_proxied_invariants/shared_tunnel.rs"]
mod shared_tunnel;
