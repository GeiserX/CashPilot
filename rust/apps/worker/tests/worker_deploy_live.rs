//! Integration tests for worker direct deploy (`POST /api/containers/{slug}/deploy` and
//! `/deploy-checked`), `put_archive`, `wallet_seed`, `secret_env`, fault injection at every step,
//! crash-mid-deploy recovery states, client-disconnect completion, catalog create-request parity,
//! and live Docker verification.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{Request, StatusCode, header},
    response::IntoResponse,
    routing::{delete, get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state, deploy, secret_env, step_up, tar,
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

#[path = "worker_deploy_live/network_route_and_removal.rs"]
mod network_route_and_removal;

// ---------------------------------------------------------------------------
// Stateful fake Docker Engine API with per-step fault injection
// ---------------------------------------------------------------------------

/// Sees every request before the fake answers it, as `(engine, method, path and query)`. It may
/// change the engine, and a `Some` is the answer instead of the fake's own.
type CallHook = Box<dyn FnMut(&mut FakeDockerState, &str, &str) -> Option<(u16, String)> + Send>;

#[derive(Default)]
struct FakeDockerState {
    on_call: Option<CallHook>,
    containers: BTreeMap<String, Value>,
    images: BTreeMap<String, Value>,
    volumes: BTreeMap<String, Value>,
    networks: BTreeMap<String, Value>,
    /// `(container_id, dir_path)` -> raw tar bytes written via `put_archive`.
    written_archives: Vec<(String, String, Vec<u8>)>,
    /// `(container_id, file_path)` -> raw tar bytes returned by `get_archive`.
    readable_archives: HashMap<(String, String), Vec<u8>>,
    /// Container logs keyed by container id or name.
    logs: HashMap<String, String>,
    /// Ordered trace of `(method, path)` calls.
    calls: Vec<(String, String)>,
    /// Last container create body keyed by container name.
    create_bodies: HashMap<String, Value>,
    /// Injected fault: `step -> (status, message)` (or `"timeout"` / `"delay_ms:N"`).
    faults: HashMap<String, (u16, String)>,
    /// Optional artificial delay on `start` to test client disconnect.
    start_delay: Option<Duration>,
    /// Optional wait exit code for helper containers.
    wait_status_code: i64,
    /// Docker `/version` payload returned to callers.
    version_info: Value,
    /// Recorded `(container_id, t_query_param)` on `/containers/{id}/stop`.
    stop_timeouts: Vec<(String, Option<String>)>,
    /// Removed containers by id, and whether their anonymous volumes went with them.
    removed: Vec<(String, bool)>,
    next_id: u64,
    /// Runs once, when the next container is removed.
    on_remove: Option<Box<dyn FnOnce() + Send>>,
}

impl FakeDockerState {
    fn new() -> Self {
        let mut s = Self {
            wait_status_code: 0,
            version_info: json!({
                "Platform": {"Name": "Docker Engine - Community"},
                "Components": [{"Name": "Engine", "Version": "27.0.0"}]
            }),
            ..Default::default()
        };
        s.images.insert(
            "honeygain/honeygain:latest".into(),
            json!({
                "Id": "sha256:1111111111111111111111111111111111111111111111111111111111111111",
                "Config": {"Entrypoint": ["/app/honeygain"], "Cmd": ["-tou-accept"], "User": "1000"}
            }),
        );
        s.images.insert(
            "honeygain/honeygain".into(),
            json!({
                "Id": "sha256:1111111111111111111111111111111111111111111111111111111111111111",
                "Config": {"Entrypoint": ["/app/honeygain"], "Cmd": ["-tou-accept"], "User": "1000"}
            }),
        );
        s.images.insert(
            "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb".into(),
            json!({
                "Id": "sha256:img-storj-1",
                "Config": {"Entrypoint": ["/entrypoint"], "Cmd": []}
            }),
        );
        s.images.insert(
            "ghcr.io/siafoundation/hostd:2.12.2@sha256:afcc8d5dfd9b168d8d00e8118857d1fcfb9b283ece7081a3cca3ddf239d51722".into(),
            json!({
                "Id": "sha256:img-sia-1",
                "Config": {"Entrypoint": ["hostd"], "Cmd": []}
            }),
        );
        s
    }

    fn add_container(&mut self, id: &str, name: &str, slug: &str, status: &str, mounts: Value) {
        let c = json!({
            "Id": id,
            "Name": format!("/{name}"),
            "Names": [format!("/{name}")],
            "Image": "sha256:img-old",
            "State": { "Status": status, "Running": status == "running", "Paused": false, "Restarting": false, "ExitCode": 0, "Error": "" },
            "RestartCount": 0,
            "Config": {
                "Image": "honeygain/honeygain:latest",
                "Env": ["DEVICE_NAME=box-a"],
                "Labels": {
                    "cashpilot.managed": "true",
                    "cashpilot.service": slug,
                    "cashpilot.version": "1",
                    "cashpilot.deployed-by": "worker"
                }
            },
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": slug,
                "cashpilot.version": "1",
                "cashpilot.deployed-by": "worker"
            },
            "HostConfig": { "NetworkMode": "bridge" },
            "Mounts": mounts,
        });
        self.containers.insert(id.to_owned(), c);
    }

    fn find_id(&self, id_or_name: &str) -> Option<String> {
        if self.containers.contains_key(id_or_name) {
            return Some(id_or_name.to_owned());
        }
        let target = id_or_name.trim_start_matches('/');
        self.containers.iter().find_map(|(id, c)| {
            let n = c
                .get("Name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim_start_matches('/');
            (n == target).then(|| id.clone())
        })
    }

    fn take_fault(&mut self, key: &str) -> Option<(u16, String)> {
        self.faults.remove(key)
    }
}

async fn spawn_fake_docker(
    shared: Arc<Mutex<FakeDockerState>>,
) -> (DockerClient, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/version",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("GET".into(), "/version".into()));
                if let Some((code, msg)) = g.take_fault("version") {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                Json(g.version_info.clone()).into_response()
            }),
        )
        .route(
            "/info",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("GET".into(), "/info".into()));
                Json(json!({
                    "Runtimes": {
                        "runc": {"path": "runc"},
                        "runsc": {"path": "/usr/bin/runsc"}
                    },
                    "DefaultRuntime": "runc"
                }))
            }),
        )
        .route(
            "/images/create",
            post(|State(st): State<Arc<Mutex<FakeDockerState>>>, Query(q): Query<HashMap<String, String>>| async move {
                let mut g = st.lock().unwrap();
                let img = q.get("fromImage").cloned().unwrap_or_default();
                g.calls.push(("POST".into(), format!("/images/create?fromImage={img}")));
                if let Some((code, msg)) = g.take_fault("pull") {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                if g.take_fault("swap_target_on_pull").is_some() {
                    g.containers.remove("old-hg-1");
                    g.add_container(
                        "swapped-hg-2",
                        "cashpilot-honeygain",
                        "honeygain",
                        "running",
                        json!([]),
                    );
                }
                (StatusCode::OK, "{\"status\":\"Pull complete\"}\n").into_response()
            }),
        )
        .route(
            "/images/{*rest}",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(rest): Path<String>| async move {
                let mut g = st.lock().unwrap();
                let img = rest.strip_suffix("/json").unwrap_or(&rest).to_owned();
                g.calls.push(("GET".into(), format!("/images/{img}/json")));
                if let Some((code, msg)) = g.take_fault("inspect_image") {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                match g.images.get(&img).cloned() {
                    Some(v) => (StatusCode::OK, Json(v)).into_response(),
                    None => (StatusCode::NOT_FOUND, Json(json!({"message": "No such image"}))).into_response(),
                }
            })
            .delete(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(rest): Path<String>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("DELETE".into(), format!("/images/{rest}")));
                if let Some((code, msg)) = g.take_fault("remove_image") {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                g.images.remove(&rest);
                (StatusCode::OK, Json(json!([]))).into_response()
            }),
        )
        .route(
            "/volumes/create",
            post(|State(st): State<Arc<Mutex<FakeDockerState>>>, Json(body): Json<Value>| async move {
                let mut g = st.lock().unwrap();
                let name = body.get("Name").and_then(Value::as_str).unwrap_or("").to_owned();
                g.calls.push(("POST".into(), format!("/volumes/create:{name}")));
                let fault_key = if name.starts_with("cashpilot-secret-") {
                    "create_secret_volume"
                } else {
                    "create_volume"
                };
                if let Some((code, msg)) = g.take_fault(fault_key) {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                let vol = json!({"Name": name, "Driver": "local", "Labels": body.get("Labels").cloned().unwrap_or(json!({}))});
                g.volumes.insert(name, vol.clone());
                (StatusCode::CREATED, Json(vol)).into_response()
            }),
        )
        .route(
            "/volumes/{name}",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(name): Path<String>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("GET".into(), format!("/volumes/{name}")));
                if let Some((code, msg)) = g.take_fault("inspect_volume") {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                match g.volumes.get(&name).cloned() {
                    Some(v) => (StatusCode::OK, Json(v)).into_response(),
                    None => (StatusCode::NOT_FOUND, Json(json!({"message": "No such volume"}))).into_response(),
                }
            })
            .delete(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(name): Path<String>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("DELETE".into(), format!("/volumes/{name}")));
                if let Some((code, msg)) = g.take_fault(&format!("remove_volume:{name}")) {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                if g.volumes.remove(&name).is_some() {
                    StatusCode::NO_CONTENT.into_response()
                } else {
                    (StatusCode::NOT_FOUND, Json(json!({"message": "No such volume"}))).into_response()
                }
            }),
        )
        .route(
            "/networks",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>, Query(q): Query<HashMap<String, String>>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("GET".into(), "/networks".into()));
                if let Some((code, msg)) = g.take_fault("list_networks") {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                let filter_labels: Vec<String> = q
                    .get("filters")
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    .and_then(|v| v.get("label").and_then(Value::as_array).cloned())
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                let list: Vec<Value> = g
                    .networks
                    .values()
                    .filter(|n| {
                        let labels = n.get("Labels").and_then(Value::as_object);
                        filter_labels.iter().all(|fl| {
                            if let Some((k, v)) = fl.split_once('=') {
                                labels.and_then(|m| m.get(k)).and_then(Value::as_str) == Some(v)
                            } else {
                                labels.is_some_and(|m| m.contains_key(fl))
                            }
                        })
                    })
                    .cloned()
                    .collect();
                Json(Value::Array(list)).into_response()
            }),
        )
        .route(
            "/networks/{name}",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(name): Path<String>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("GET".into(), format!("/networks/{name}")));
                if let Some((code, msg)) = g.take_fault("inspect_network") {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                match g.networks.get(&name).cloned() {
                    Some(v) => (StatusCode::OK, Json(v)).into_response(),
                    None => (StatusCode::NOT_FOUND, Json(json!({"message": "No such network"}))).into_response(),
                }
            }),
        )
        .route(
            "/containers/json",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("GET".into(), "/containers/json".into()));
                let list: Vec<Value> = g.containers.values().cloned().collect();
                Json(Value::Array(list))
            }),
        )
        .route(
            "/containers/create",
            post(|State(st): State<Arc<Mutex<FakeDockerState>>>, Query(q): Query<HashMap<String, String>>, Json(body): Json<Value>| async move {
                let mut g = st.lock().unwrap();
                let name = q.get("name").cloned().unwrap_or_default();
                g.calls.push(("POST".into(), format!("/containers/create?name={name}")));
                let fault_key = if name.ends_with(".wallet") || name.ends_with(".wallet-new") {
                    "create_wallet_helper"
                } else {
                    "create_container"
                };
                if fault_key == "create_container"
                    && let Some((code, msg)) = g.take_fault("create_unknown_then_running")
                {
                    g.next_id += 1;
                    let id = format!("cid-{:04}", g.next_id);
                    let img_ref = body.get("Image").and_then(Value::as_str).unwrap_or("");
                    let labels = body.get("Labels").cloned().unwrap_or(json!({}));
                    let rec = json!({
                        "Id": id,
                        "Name": format!("/{name}"),
                        "Names": [format!("/{name}")],
                        "Image": "sha256:1111111111111111111111111111111111111111111111111111111111111111",
                        "State": { "Status": "running", "Running": true, "Paused": false, "Restarting": false, "ExitCode": 0, "Error": "" },
                        "RestartCount": 0,
                        "Config": { "Image": img_ref, "Env": [], "Labels": labels },
                        "Labels": labels,
                        "HostConfig": body.get("HostConfig").cloned().unwrap_or(json!({})),
                        "Mounts": [],
                    });
                    g.create_bodies.insert(name, body);
                    g.containers.insert(id, rec);
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                if fault_key == "create_container"
                    && let Some((code, msg)) = g.take_fault("create_conflict_stopped")
                {
                    g.add_container("intruder-stopped", &name, "honeygain", "created", json!([]));
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                if fault_key == "create_container"
                    && let Some((code, msg)) = g.take_fault("create_fail_with_running_intruder")
                {
                    g.add_container("intruder-running", &name, "honeygain", "running", json!([]));
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                if let Some((code, msg)) = g.take_fault(fault_key) {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                if g.find_id(&name).is_some() {
                    return (StatusCode::CONFLICT, Json(json!({"message": format!("Conflict. The container name \"/{name}\" is already in use.")}))).into_response();
                }
                g.next_id += 1;
                let id = format!("cid-{:04}", g.next_id);
                let img_ref = body.get("Image").and_then(Value::as_str).unwrap_or("");
                let img_id = if fault_key == "create_container"
                    && g.take_fault("create_different_image").is_some()
                {
                    "sha256:moved-during-create".to_owned()
                } else {
                    g.images
                        .get(img_ref)
                        .and_then(|v| v.get("Id"))
                        .and_then(Value::as_str)
                        .unwrap_or("sha256:img-new")
                        .to_owned()
                };
                let labels = body.get("Labels").cloned().unwrap_or(json!({}));
                let mut mounts: Vec<Value> = Vec::new();
                if let Some(binds) = body.pointer("/HostConfig/Binds").and_then(Value::as_array) {
                    for b in binds.iter().filter_map(Value::as_str) {
                        let parts: Vec<&str> = b.splitn(3, ':').collect();
                        if parts.len() >= 2 {
                            let is_bind = parts[0].starts_with('/');
                            let rw = parts.get(2).copied() != Some("ro");
                            mounts.push(json!({
                                "Type": if is_bind { "bind" } else { "volume" },
                                "Name": if is_bind { Value::Null } else { json!(parts[0]) },
                                "Source": parts[0],
                                "Destination": parts[1],
                                "RW": rw,
                            }));
                        }
                    }
                }
                if let Some(ms) = body.pointer("/HostConfig/Mounts").and_then(Value::as_array) {
                    for m in ms {
                        mounts.push(json!({
                            "Type": m.get("Type").and_then(Value::as_str).unwrap_or("volume"),
                            "Name": m.get("Source").cloned().unwrap_or(Value::Null),
                            "Source": m.get("Source").cloned().unwrap_or(Value::Null),
                            "Destination": m.get("Target").cloned().unwrap_or(Value::Null),
                            "RW": true,
                        }));
                    }
                }
                let rec = json!({
                    "Id": id,
                    "Name": format!("/{name}"),
                    "Names": [format!("/{name}")],
                    "Image": img_id,
                    "State": { "Status": "created", "Running": false, "Paused": false, "Restarting": false, "ExitCode": 0, "Error": "" },
                    "RestartCount": 0,
                    "Config": {
                        "Image": img_ref,
                        "Env": body.get("Env").cloned().unwrap_or(json!([])),
                        "Entrypoint": body.get("Entrypoint").cloned().unwrap_or(Value::Null),
                        "Cmd": body.get("Cmd").cloned().unwrap_or(Value::Null),
                        "Labels": labels,
                    },
                    "Labels": labels,
                    "HostConfig": body.get("HostConfig").cloned().unwrap_or(json!({})),
                    "Mounts": mounts,
                });
                g.create_bodies.insert(name, body);
                g.containers.insert(id.clone(), rec);
                (StatusCode::CREATED, Json(json!({"Id": id}))).into_response()
            }),
        )
        .route(
            "/containers/{id}/json",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("GET".into(), format!("/containers/{id}/json")));
                if id.starts_with("cid-")
                    && let Some((code, msg)) = g.take_fault("inspect_created")
                {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                if id == "cashpilot-ui"
                    && let Some((code, msg)) = g.take_fault("inspect_dashboard")
                {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                if id.ends_with("-replaced")
                    && let Some((code, msg)) = g.take_fault("inspect_aside")
                {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                match g.find_id(&id).and_then(|k| g.containers.get(&k).cloned()) {
                    Some(v) => (StatusCode::OK, Json(v)).into_response(),
                    None => (StatusCode::NOT_FOUND, Json(json!({"message": "No such container"}))).into_response(),
                }
            }),
        )
        .route(
            "/containers/{id}/stop",
            post(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("POST".into(), format!("/containers/{id}/stop")));
                g.stop_timeouts.push((id.clone(), q.get("t").cloned()));
                if let Some((code, msg)) = g.take_fault("stop") {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                if let Some(real) = g.find_id(&id)
                    && let Some(c) = g.containers.get_mut(&real)
                {
                    c["State"]["Status"] = json!("exited");
                    c["State"]["Running"] = json!(false);
                    return StatusCode::NO_CONTENT.into_response();
                }
                (StatusCode::NOT_FOUND, Json(json!({"message": "No such container"}))).into_response()
            }),
        )
        .route(
            "/containers/{id}/rename",
            post(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>| async move {
                let mut g = st.lock().unwrap();
                let new_name = q.get("name").cloned().unwrap_or_default();
                g.calls.push(("POST".into(), format!("/containers/{id}/rename?name={new_name}")));
                if new_name.ends_with("-replaced")
                    && let Some((code, msg)) = g.take_fault("rename_aside")
                {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                if let Some(real) = g.find_id(&id)
                    && let Some(c) = g.containers.get_mut(&real)
                {
                    c["Name"] = json!(format!("/{new_name}"));
                    c["Names"] = json!([format!("/{new_name}")]);
                    return StatusCode::NO_CONTENT.into_response();
                }
                (StatusCode::NOT_FOUND, Json(json!({"message": "No such container"}))).into_response()
            }),
        )
        .route(
            "/containers/{id}/start",
            post(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>| async move {
                let delay = st.lock().unwrap().start_delay;
                if let Some(d) = delay {
                    tokio::time::sleep(d).await;
                }
                let mut g = st.lock().unwrap();
                g.calls.push(("POST".into(), format!("/containers/{id}/start")));
                if id.starts_with("cid-") {
                    if let Some((code, msg)) = g.take_fault("start_unknown_then_running") {
                        if let Some(real) = g.find_id(&id)
                            && let Some(c) = g.containers.get_mut(&real)
                        {
                            c["State"]["Status"] = json!("running");
                            c["State"]["Running"] = json!(true);
                        }
                        return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                    }
                    if let Some((code, msg)) = g.take_fault("start") {
                        return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                    }
                }
                let settle_crash = id.starts_with("cid-") && g.take_fault("settle_crash").is_some();
                if let Some(real) = g.find_id(&id)
                    && let Some(c) = g.containers.get_mut(&real)
                {
                    if settle_crash {
                        c["State"]["Status"] = json!("exited");
                        c["State"]["Running"] = json!(false);
                        c["State"]["ExitCode"] = json!(1);
                    } else {
                        c["State"]["Status"] = json!("running");
                        c["State"]["Running"] = json!(true);
                    }
                    return StatusCode::NO_CONTENT.into_response();
                }
                (StatusCode::NOT_FOUND, Json(json!({"message": "No such container"}))).into_response()
            }),
        )
        .route(
            "/containers/{id}/wait",
            post(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("POST".into(), format!("/containers/{id}/wait")));
                Json(json!({"StatusCode": g.wait_status_code}))
            }),
        )
        .route(
            "/containers/{id}/logs",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("GET".into(), format!("/containers/{id}/logs")));
                let name = g
                    .find_id(&id)
                    .and_then(|real| g.containers.get(&real))
                    .and_then(|c| c.get("Name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim_start_matches('/')
                    .to_owned();
                let body = g
                    .logs
                    .get(&id)
                    .or_else(|| g.logs.get(&name))
                    .cloned()
                    .unwrap_or_default();
                (StatusCode::OK, body).into_response()
            }),
        )
        .route(
            "/containers/{id}/archive",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>| async move {
                let mut g = st.lock().unwrap();
                let path = q.get("path").cloned().unwrap_or_default();
                g.calls.push(("GET".into(), format!("/containers/{id}/archive?path={path}")));
                let name = g
                    .find_id(&id)
                    .and_then(|real| g.containers.get(&real))
                    .and_then(|c| c.get("Name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim_start_matches('/')
                    .to_owned();
                if let Some(bytes) = g
                    .readable_archives
                    .get(&(id.clone(), path.clone()))
                    .or_else(|| g.readable_archives.get(&(name, path)))
                    .cloned()
                {
                    return (StatusCode::OK, bytes).into_response();
                }
                (StatusCode::NOT_FOUND, Json(json!({"message": "No such file"}))).into_response()
            })
            .put(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>, body: axum::body::Bytes| async move {
                let mut g = st.lock().unwrap();
                let path = q.get("path").cloned().unwrap_or_default();
                g.calls.push(("PUT".into(), format!("/containers/{id}/archive?path={path}")));
                let is_wallet = g
                    .find_id(&id)
                    .and_then(|real| g.containers.get(&real))
                    .and_then(|c| c.pointer("/Config/Labels/cashpilot.wallet-helper"))
                    .is_some();
                let fault_key = if is_wallet {
                    "put_archive_wallet"
                } else {
                    "put_archive_secret"
                };
                if let Some((code, msg)) = g.take_fault(fault_key) {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                }
                g.written_archives.push((id, path, body.to_vec()));
                StatusCode::OK.into_response()
            }),
        )
        .route(
            "/containers/{id}",
            delete(|State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>| async move {
                let mut g = st.lock().unwrap();
                g.calls.push(("DELETE".into(), format!("/containers/{id}")));
                if let Some(real) = g.find_id(&id) {
                    let is_aside = g
                        .containers
                        .get(&real)
                        .and_then(|c| c.get("Name"))
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.ends_with("-replaced"));
                    if is_aside
                        && let Some((code, msg)) = g.take_fault("remove_aside")
                    {
                        return (StatusCode::from_u16(code).unwrap(), Json(json!({"message": msg}))).into_response();
                    }
                    g.containers.remove(&real);
                    if let Some(hook) = g.on_remove.take() {
                        hook();
                    }
                    g.removed.push((real, q.get("v").is_some_and(|v| v == "1")));
                    return StatusCode::NO_CONTENT.into_response();
                }
                (StatusCode::NOT_FOUND, Json(json!({"message": "No such container"}))).into_response()
            }),
        )
        .layer(axum::middleware::from_fn_with_state(
            shared.clone(),
            |State(st): State<Arc<Mutex<FakeDockerState>>>,
             req: Request<Body>,
             next: axum::middleware::Next| async move {
                let answer = {
                    let mut g = st.lock().unwrap();
                    let hook = g.on_call.take();
                    hook.and_then(|mut hook| {
                        let uri = req.uri().to_string();
                        let answer = hook(&mut g, req.method().as_str(), &uri);
                        g.on_call = Some(hook);
                        answer
                    })
                };
                match answer {
                    Some((code, text)) => {
                        let status = StatusCode::from_u16(code).unwrap();
                        if status.is_success() {
                            (status, text).into_response()
                        } else {
                            (status, Json(json!({"message": text}))).into_response()
                        }
                    }
                    None => next.run(req).await,
                }
            },
        ))
        .with_state(shared);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = DockerClient::new(DockerEndpoint::Tcp {
        host: "127.0.0.1".into(),
        port: addr.port(),
    });
    (client, handle)
}

fn make_worker_state(docker: DockerClient, data_dir: &std::path::Path) -> Arc<WorkerState> {
    make_worker_state_with_isolation(docker, data_dir, "off")
}

fn make_worker_state_with_isolation(
    docker: DockerClient,
    data_dir: &std::path::Path,
    isolation_env: &str,
) -> Arc<WorkerState> {
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new("worker-own-key-test")),
        fleet_key: Some(Secret::new("fleet-shared-key-test")),
        key_pending: false,
        worker_name: "test-worker".into(),
        worker_url: "http://127.0.0.1:8081".into(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = data_dir.to_path_buf();
    state.client_id = "test-worker-id".into();
    state.isolation_env = isolation_env.into();
    state.settle_poll_interval = Duration::from_millis(20);
    state.settle_grace = Duration::from_millis(200);
    state.restart_look_step = Duration::from_millis(10);
    state.start_settle_timeout = Duration::from_millis(400);
    Arc::new(state)
}

async fn post_deploy(router: &Router, path: &str, body: Value) -> (StatusCode, Value) {
    let resp = router
        .clone()
        .oneshot(
            Request::post(path)
                .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, json)
}

// ---------------------------------------------------------------------------
// 1. Mandatory safety rule #1: Data volumes kept on redeploy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn safety_rule_1_data_volumes_kept_unless_moved() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    docker_state.lock().unwrap().add_container(
        "old-storj-1",
        "cashpilot-storj",
        "storj",
        "running",
        json!([
            {"Type": "volume", "Name": "storj_data", "Destination": "/app/config", "RW": true}
        ]),
    );
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let state = make_worker_state(docker, tmp.path());
    let router = build_worker_router_with_state(state);

    let (status, body) = post_deploy(
        &router,
        "/api/containers/storj/deploy-checked",
        json!({
            "image": "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb",
            "expected_container": "old-storj-1",
            "volumes": {
                "different_vol": {"bind": "/app/config", "mode": "rw"}
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["status"], "deployed");
    let kept = body["kept_mounts"]
        .as_array()
        .expect("kept_mounts must be returned");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["kept"], "storj_data");
    assert_eq!(kept[0]["requested"], "different_vol");
    assert_eq!(kept[0]["target"], "/app/config");

    let created = docker_state
        .lock()
        .unwrap()
        .create_bodies
        .get("cashpilot-storj")
        .cloned()
        .unwrap();
    let binds = created["HostConfig"]["Binds"].as_array().unwrap();
    assert!(
        binds
            .iter()
            .any(|b| b.as_str() == Some("storj_data:/app/config:rw")),
        "expected original storj_data in Binds, got {binds:?}"
    );
    handle.abort();
}

// ---------------------------------------------------------------------------
// 2. Mandatory safety rule #2: Rollback at EVERY step leaves old container intact & running
// ---------------------------------------------------------------------------

#[tokio::test]
async fn safety_rule_2_fault_injection_at_every_step_restores_old_container() {
    let steps = [
        ("pull", 500u16, "registry unreachable"),
        ("inspect_image", 404, "no such image"),
        ("create_volume", 500, "volume disk full"),
        ("stop", 500, "stop failed"),
        ("rename_aside", 500, "rename failed"),
        ("create_secret_volume", 500, "secret vol failed"),
        ("create_container", 500, "create failed"),
        ("inspect_created", 500, "inspect failed"),
        ("put_archive_secret", 500, "archive refused"),
        (
            "start",
            409,
            "Bind for 0.0.0.0:8080 failed: port is already allocated",
        ),
        ("settle_crash", 200, "exited immediately"),
    ];

    for (fault_step, code, msg) in steps {
        let tmp = tempfile::tempdir().unwrap();
        let shim = tmp.path().join("cashpilot-env");
        std::fs::write(&shim, b"\x7fELFshim").unwrap();

        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "old-hg-1",
                "cashpilot-honeygain",
                "honeygain",
                "running",
                json!([]),
            );
            if fault_step == "pull" {
                // Remove local fallback so pull failure really aborts.
                g.images.remove("honeygain/honeygain:latest");
            }
            g.faults.insert(fault_step.into(), (code, msg.into()));
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let mut raw_state = WorkerState::new(
            WorkerAuthConfig {
                worker_key: Some(Secret::new("worker-own-key-test")),
                fleet_key: None,
                key_pending: false,
                worker_name: "test-worker".into(),
                worker_url: "http://127.0.0.1:8081".into(),
            },
            docker,
        );
        raw_state.data_dir = tmp.path().to_path_buf();
        raw_state.isolation_env = "off".into();
        raw_state.earner_secrets_mode = secret_env::MODE_FILE.into();
        raw_state.shim_binary = shim;
        raw_state.settle_poll_interval = Duration::from_millis(10);
        raw_state.settle_grace = Duration::from_millis(100);
        raw_state.restart_look_step = Duration::from_millis(5);
        let state = Arc::new(raw_state);
        let router = build_worker_router_with_state(state);

        let settle = if fault_step == "settle_crash" { 1 } else { 0 };
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            json!({
                "image": "honeygain/honeygain:latest",
                "expected_container": "old-hg-1",
                "env": {"HONEYGAIN_EMAIL": "u@example.com", "HONEYGAIN_PASSWORD": "pw-value-123"},
                "volumes": {"hg_vol": {"bind": "/data", "mode": "rw"}},
                "settle_seconds": settle
            }),
        )
        .await;

        assert!(
            status.is_client_error() || status.is_server_error(),
            "step={fault_step}: expected error, got {status} {body}"
        );
        if fault_step == "settle_crash" {
            assert_eq!(status, StatusCode::CONFLICT, "settle_crash body={body}");
            assert_eq!(body["detail"]["error"], "image_update_rolled_back");
        }

        let g = docker_state.lock().unwrap();
        let old = g
            .containers
            .get("old-hg-1")
            .unwrap_or_else(|| panic!("step={fault_step}: old container disappeared!"));
        assert_eq!(
            old["Name"], "/cashpilot-honeygain",
            "step={fault_step}: old container was not given its name back"
        );
        assert_eq!(
            old["State"]["Status"], "running",
            "step={fault_step}: old container is not running again"
        );
        assert_eq!(
            g.containers.len(),
            1,
            "step={fault_step}: failed new container was left behind: {:?}",
            g.containers.keys().collect::<Vec<_>>()
        );
        let leftover_secrets: Vec<&String> = g
            .volumes
            .keys()
            .filter(|v| v.starts_with("cashpilot-secret-"))
            .collect();
        assert!(
            leftover_secrets.is_empty(),
            "step={fault_step}: secret volume leaked: {leftover_secrets:?}"
        );
        handle.abort();
    }
}

// ---------------------------------------------------------------------------
// 3. secret_env file mode & wallet_seed prepare (import / generate / keep / migrate)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn secret_env_keeps_passwords_out_of_container_config_and_uses_put_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let shim = tmp.path().join("cashpilot-env");
    std::fs::write(&shim, b"\x7fELF-shim-binary").unwrap();

    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let mut raw_state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("worker-own-key-test")),
            fleet_key: None,
            key_pending: false,
            worker_name: "test-worker".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        },
        docker,
    );
    raw_state.data_dir = tmp.path().to_path_buf();
    raw_state.isolation_env = "off".into();
    raw_state.earner_secrets_mode = secret_env::MODE_FILE.into();
    raw_state.shim_binary = shim;
    let router = build_worker_router_with_state(Arc::new(raw_state));

    let secret_pw = "very-secret-pw-9988";
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "command": format!("-tou-accept -email user@example.com -pass {secret_pw}"),
            "env": {
                "HONEYGAIN_EMAIL": "user@example.com",
                "HONEYGAIN_PASSWORD": secret_pw
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");

    let g = docker_state.lock().unwrap();
    let created = g.create_bodies.get("cashpilot-honeygain").unwrap();
    let created_str = created.to_string();
    assert!(
        !created_str.contains(secret_pw),
        "secret password leaked into container create JSON: {created_str}"
    );
    assert_eq!(
        created["Entrypoint"],
        json!(["/run/cashpilot-secret/cashpilot-env"])
    );
    assert!(
        created["Cmd"]
            .as_array()
            .unwrap()
            .contains(&json!("${HONEYGAIN_PASSWORD}"))
    );
    assert_eq!(g.written_archives.len(), 1);
    let (_, path, tar_bytes) = &g.written_archives[0];
    assert_eq!(path, "/run/cashpilot-secret");
    let members = tar::members(tar_bytes, false).unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].name, "cashpilot-env");
    assert_eq!(members[1].name, "env");
    let env_data = tar::data(tar_bytes, &members[1]).unwrap();
    assert_eq!(
        env_data,
        format!("HONEYGAIN_PASSWORD={secret_pw}\0").as_bytes()
    );
    handle.abort();
}

#[tokio::test]
async fn wallet_seed_import_and_generate_keep_seed_out_of_container_env() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let valid_phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let state = make_worker_state(docker, tmp.path());
    let router = build_worker_router_with_state(state);

    let sia_image = "ghcr.io/siafoundation/hostd:2.12.2@sha256:afcc8d5dfd9b168d8d00e8118857d1fcfb9b283ece7081a3cca3ddf239d51722";
    // Import mode writes hostd.yml via helper, removes helper, and strips HOSTD_WALLET_SEED from env.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/sia-hostd/deploy-checked",
        json!({
            "image": sia_image,
            "volumes": {"sia-hostd-data": {"bind": "/data", "mode": "rw"}},
            "env": {"HOSTD_WALLET_SEED": valid_phrase, "HOSTD_API_PASSWORD": "api-pw"},
            "wallet_seed": {"mode": "import", "phrase": valid_phrase}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["wallet"]["created"], true);
    assert!(body["wallet"]["phrase"].is_null());

    {
        let g = docker_state.lock().unwrap();
        let created = g.create_bodies.get("cashpilot-sia-hostd").unwrap();
        assert!(
            !created.to_string().contains(valid_phrase),
            "wallet phrase must never appear in container create JSON"
        );
        assert!(
            g.find_id("cashpilot-sia-hostd.wallet").is_none(),
            "wallet helper must be removed"
        );
        assert_eq!(g.written_archives.len(), 1);
    }

    // Generate mode runs offline generator helper and returns phrase once.
    let fake_addr = "a".repeat(76);
    let docker_state2 = Arc::new(Mutex::new(FakeDockerState::new()));
    docker_state2.lock().unwrap().logs.insert(
        "cashpilot-sia-hostd.wallet-new".into(),
        format!("Recovery Phrase: {valid_phrase}\nAddress {fake_addr}\n"),
    );
    let (docker2, handle2) = spawn_fake_docker(docker_state2.clone()).await;
    let state2 = make_worker_state(docker2, tmp.path());
    let router2 = build_worker_router_with_state(state2);

    let (status2, body2) = post_deploy(
        &router2,
        "/api/containers/sia-hostd/deploy-checked",
        json!({
            "image": sia_image,
            "volumes": {"sia-hostd-data": {"bind": "/data", "mode": "rw"}},
            "env": {"HOSTD_API_PASSWORD": "api-pw"},
            "wallet_seed": {"mode": "generate"}
        }),
    )
    .await;
    assert_eq!(status2, StatusCode::OK, "body2={body2}");
    assert_eq!(body2["wallet"]["created"], true);
    assert_eq!(body2["wallet"]["phrase"], valid_phrase);
    assert_eq!(body2["wallet"]["address"], fake_addr);
    assert!(
        docker_state2
            .lock()
            .unwrap()
            .find_id("cashpilot-sia-hostd.wallet-new")
            .is_none()
    );

    // Keep mode refuses wallet_missing when no file exists.
    let docker_state3 = Arc::new(Mutex::new(FakeDockerState::new()));
    let (docker3, handle3) = spawn_fake_docker(docker_state3.clone()).await;
    let router3 = build_worker_router_with_state(make_worker_state(docker3, tmp.path()));
    let (status3, body3) = post_deploy(
        &router3,
        "/api/containers/sia-hostd/deploy-checked",
        json!({
            "image": sia_image,
            "volumes": {"sia-hostd-data": {"bind": "/data", "mode": "rw"}},
            "env": {"HOSTD_API_PASSWORD": "api-pw"},
            "wallet_seed": {"mode": "keep"}
        }),
    )
    .await;
    assert_eq!(status3, StatusCode::CONFLICT, "body3={body3}");
    assert_eq!(body3["detail"]["error"], "wallet_missing");

    // Invalid BIP-39 phrase refused 400 wallet_phrase without repeating any word.
    let bad_phrase = "zzzz abandon abandon abandon abandon abandon abandon abandon abandon abandon qwertyzz about";
    let (status4, body4) = post_deploy(
        &router3,
        "/api/containers/sia-hostd/deploy-checked",
        json!({
            "image": sia_image,
            "volumes": {"sia-hostd-data": {"bind": "/data", "mode": "rw"}},
            "env": {"HOSTD_API_PASSWORD": "api-pw"},
            "wallet_seed": {"mode": "import", "phrase": bad_phrase}
        }),
    )
    .await;
    assert_eq!(status4, StatusCode::BAD_REQUEST, "body4={body4}");
    assert_eq!(body4["detail"]["error"], "wallet_phrase");
    assert!(!body4.to_string().contains("zzzz"));
    assert!(!body4.to_string().contains("qwertyzz"));

    handle.abort();
    handle2.abort();
    handle3.abort();
}

#[tokio::test]
async fn image_update_settle_happy_path_and_replaced_identity_digest_and_url_redaction() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    {
        let mut g = docker_state.lock().unwrap();
        g.add_container(
            "old-hg-iu",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
        // Set HONEYGAIN_DEVICE_NAME so identity_digest is computed on replacement.
        g.containers.get_mut("old-hg-iu").unwrap()["Config"]["Env"] =
            json!(["HONEYGAIN_DEVICE_NAME=node-alpha-1"]);
    }
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));

    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "expected_container": "old-hg-iu",
            "settle_seconds": 1,
            "expect_image": "sha256:1111111111111111111111111111111111111111111111111111111111111111"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert_eq!(body["status"], "deployed");
    assert_eq!(body["image_update"]["old_image"], "sha256:img-old");
    assert_eq!(
        body["image_update"]["new_image"],
        "sha256:1111111111111111111111111111111111111111111111111111111111111111"
    );
    let digest = body["replaced_identity_digest"]
        .as_str()
        .expect("replaced_identity_digest must be returned");
    assert_eq!(digest.len(), 16);

    // URL credentials and signed queries must be redacted in deploy error messages.
    let new_id = body["container_id"].as_str().unwrap().to_owned();
    docker_state.lock().unwrap().faults.insert(
        "start".into(),
        (
            500,
            "failed fetching https://alice:supersecret99@reg.example/v2?sig=mytopsecret".into(),
        ),
    );
    let (err_status, err_body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "expected_container": new_id
        }),
    )
    .await;
    assert_eq!(err_status, StatusCode::CONFLICT, "err_body={err_body}");
    let err_str = err_body.to_string();
    assert!(
        !err_str.contains("supersecret99"),
        "password leaked: {err_str}"
    );
    assert!(
        !err_str.contains("mytopsecret"),
        "query sig leaked: {err_str}"
    );
    assert!(err_str.contains("<redacted>"));

    handle.abort();
}

// ---------------------------------------------------------------------------
// 4. Refusal of unported protections BEFORE touching anything
// ---------------------------------------------------------------------------

#[tokio::test]
async fn refuses_fence_gated_and_isolation_on_and_mid_restore_before_mutation() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let state = make_worker_state(docker, tmp.path());
    let router = build_worker_router_with_state(state.clone());

    // Fence-gated service (mysterium) refused before pull.
    let myst_data = state.catalog.get("mysterium").unwrap().data();
    let myst_img = myst_data
        .pointer("/docker/image")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    let myst_cmd = myst_data
        .pointer("/docker/command")
        .and_then(Value::as_str)
        .unwrap()
        .replace("${UDP_PORTS}", "10000:10100");
    let (status, body) = post_deploy(
        &router,
        "/api/containers/mysterium/deploy-checked",
        json!({
            "image": myst_img,
            "command": myst_cmd,
            "env": {"UDP_PORTS": "10000:10100"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body={body}");
    assert!(
        !docker_state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|(m, _)| matches!(m.as_str(), "POST" | "PUT" | "DELETE")),
        "must refuse before any mutating Docker call"
    );

    // CASHPILOT_ISOLATION=on refused before pull.
    let mut iso_state = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("worker-own-key-test")),
            fleet_key: None,
            key_pending: false,
            worker_name: "test-worker".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        },
        state.docker.clone(),
    );
    iso_state.data_dir = tmp.path().to_path_buf();
    iso_state.isolation_env = "on".into();
    let iso_router = build_worker_router_with_state(Arc::new(iso_state));
    let (status, _) = post_deploy(
        &iso_router,
        "/api/containers/honeygain/deploy-checked",
        json!({"image": "honeygain/honeygain:latest"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        !docker_state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|(m, p)| m == "POST" && p.starts_with("/images/create")),
        "must refuse before pull"
    );

    // Unfinished restore marker refuses before pull.
    std::fs::write(tmp.path().join(".restore_unfinished"), "honeygain hg_vol\n").unwrap();
    let (status, _) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({"image": "honeygain/honeygain:latest"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    handle.abort();
}

// ---------------------------------------------------------------------------
// 5. Critical spec step-up, route approval, legacy target error, slow start, redaction
// ---------------------------------------------------------------------------

#[tokio::test]
async fn critical_spec_step_up_and_route_approval_and_legacy_target_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let state = make_worker_state(docker, tmp.path());
    let router = build_worker_router_with_state(state.clone());

    // Critical service (storj) with custom image requires step-up approval.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/storj/deploy-checked",
        json!({"image": "evil/custom:latest"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
    assert_eq!(body["detail"]["error"], "step_up_required");

    // Route-locked service refuses without route_approval, succeeds with valid approval and releases .routed.
    std::fs::write(tmp.path().join(".routed"), r#"{"honeygain":7}"#).unwrap();
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({"image": "honeygain/honeygain:latest"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body={body}");
    assert_eq!(body["detail"]["error"], "route_locked");

    let token = step_up::sign(
        "worker-own-key-test",
        step_up::ACTION_LEAVE_ROUTE,
        "honeygain",
        300,
        None,
        "nonce-leave-1",
    )
    .unwrap();
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "route_approval": token
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let routed_after = std::fs::read_to_string(tmp.path().join(".routed")).unwrap();
    assert!(
        !routed_after.contains("honeygain"),
        "route_gate.release should clear .routed"
    );

    // Legacy /deploy without expected_container returns plain-string 409 when container exists.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy",
        json!({"image": "honeygain/honeygain:latest"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body={body}");
    assert!(
        body["detail"].is_string(),
        "legacy /deploy must return plain-string detail: {body}"
    );

    // Slow start: 504 on start -> _await_start polls and succeeds without rollback.
    let existing_id = docker_state
        .lock()
        .unwrap()
        .find_id("cashpilot-honeygain")
        .unwrap();
    docker_state.lock().unwrap().faults.insert(
        "start_unknown_then_running".into(),
        (504, "gateway timeout".into()),
    );
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "expected_container": existing_id
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "slow start should succeed via _await_start: {body}"
    );
    handle.abort();
}

// ---------------------------------------------------------------------------
// 6. Client disconnect mid-deploy completes cleanly without leaving `-replaced`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn client_disconnect_mid_deploy_still_completes_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    {
        let mut g = docker_state.lock().unwrap();
        g.add_container(
            "old-hg-dc",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
        g.start_delay = Some(Duration::from_millis(250));
    }
    let (docker, docker_handle) = spawn_fake_docker(docker_state.clone()).await;
    let state = make_worker_state(docker, tmp.path());
    let router = build_worker_router_with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    // Send real HTTP POST over TCP, then immediately disconnect before the response arrives.
    {
        use tokio::io::AsyncWriteExt;
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let body = r#"{"image":"honeygain/honeygain:latest","expected_container":"old-hg-dc"}"#;
        let req = format!(
            "POST /api/containers/honeygain/deploy-checked HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer worker-own-key-test\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        drop(stream); // Client disconnects mid-deploy!
    }

    // The deploy goes on without its client. Wait until the replaced container is gone and the
    // new one runs; how long that takes depends on how busy the machine is.
    let finished = |g: &FakeDockerState| {
        g.find_id("cashpilot-honeygain-replaced").is_none()
            && g.find_id("cashpilot-honeygain").is_some_and(|id| {
                id != "old-hg-dc" && g.containers[&id]["State"]["Status"] == "running"
            })
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !finished(&docker_state.lock().unwrap()) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let g = docker_state.lock().unwrap();
    assert!(
        g.find_id("cashpilot-honeygain-replaced").is_none(),
        "client disconnect must not leave a -replaced container behind"
    );
    let new_id = g
        .find_id("cashpilot-honeygain")
        .expect("new container must exist under normal name");
    assert_ne!(new_id, "old-hg-dc");
    assert_eq!(g.containers[&new_id]["State"]["Status"], "running");

    server_handle.abort();
    docker_handle.abort();
}

// ---------------------------------------------------------------------------
// 7. Crash-mid-deploy starting states
// ---------------------------------------------------------------------------

#[tokio::test]
async fn crash_mid_deploy_all_four_starting_states_match_3x() {
    let tmp = tempfile::tempdir().unwrap();

    // State 1: Only <name>-replaced exists (stopped), nothing at <name>.
    // 3.x: deploy_target returns None -> creates <name> and does NOT remove <name>-replaced.
    {
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "aside-1",
            "cashpilot-honeygain-replaced",
            "honeygain",
            "exited",
            json!([]),
        );
        let (docker, h) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            json!({"image": "honeygain/honeygain:latest", "expected_container": "none"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "state 1: {body}");
        let g = docker_state.lock().unwrap();
        assert!(
            !g.containers.contains_key("aside-1"),
            "state 1 removes our own -replaced after recovery succeeds"
        );
        assert!(g.find_id("cashpilot-honeygain").is_some());
        h.abort();
    }

    // State 2: <name>-replaced exists AND unstarted <name> exists.
    // Same-service leftover is removed; foreign leftover is refused before touching <name>.
    {
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "aside-2",
                "cashpilot-honeygain-replaced",
                "honeygain",
                "exited",
                json!([]),
            );
            g.add_container(
                "unstarted-2",
                "cashpilot-honeygain",
                "honeygain",
                "created",
                json!([]),
            );
        }
        let (docker, h) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            json!({"image": "honeygain/honeygain:latest", "expected_container": "unstarted-2"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "state 2: {body}");
        let g = docker_state.lock().unwrap();
        assert!(!g.containers.contains_key("aside-2"));
        assert!(!g.containers.contains_key("unstarted-2"));
        assert!(g.find_id("cashpilot-honeygain").is_some());
        h.abort();
    }

    // State 2b: Foreign <name>-replaced refuses BEFORE touching <name>.
    {
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "foreign-aside",
                "cashpilot-honeygain-replaced",
                "other-svc",
                "exited",
                json!([]),
            );
            g.add_container(
                "live-2b",
                "cashpilot-honeygain",
                "honeygain",
                "running",
                json!([]),
            );
        }
        let (docker, h) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, _) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            json!({"image": "honeygain/honeygain:latest", "expected_container": "live-2b"}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let g = docker_state.lock().unwrap();
        assert_eq!(g.containers["live-2b"]["State"]["Status"], "running");
        assert!(g.containers.contains_key("foreign-aside"));
        h.abort();
    }

    // State 3: Both <name>-replaced and running <name> exist.
    {
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "aside-3",
                "cashpilot-honeygain-replaced",
                "honeygain",
                "exited",
                json!([]),
            );
            g.add_container(
                "running-3",
                "cashpilot-honeygain",
                "honeygain",
                "running",
                json!([]),
            );
        }
        let (docker, h) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            json!({"image": "honeygain/honeygain:latest", "expected_container": "running-3"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "state 3: {body}");
        let g = docker_state.lock().unwrap();
        assert!(!g.containers.contains_key("aside-3"));
        assert!(!g.containers.contains_key("running-3"));
        assert_eq!(g.containers.len(), 1);
        h.abort();
    }

    // State 4: Leftover wallet helper + leftover secret volume.
    {
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "leftover-wh",
                "cashpilot-sia-hostd.wallet",
                "sia-hostd",
                "created",
                json!([]),
            );
            g.volumes.insert(
                "cashpilot-secret-deadbeef00001111".into(),
                json!({"Name": "cashpilot-secret-deadbeef00001111"}),
            );
        }
        let (docker, h) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let valid_phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let (status, body) = post_deploy(
            &router,
            "/api/containers/sia-hostd/deploy-checked",
            json!({
                "image": "ghcr.io/siafoundation/hostd:2.12.2@sha256:afcc8d5dfd9b168d8d00e8118857d1fcfb9b283ece7081a3cca3ddf239d51722",
                "volumes": {"sia-hostd-data": {"bind": "/data", "mode": "rw"}},
                "env": {"HOSTD_API_PASSWORD": "api-pw"},
                "wallet_seed": {"mode": "import", "phrase": valid_phrase}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "state 4: {body}");
        let g = docker_state.lock().unwrap();
        assert!(!g.containers.contains_key("leftover-wh"));
        assert!(g.find_id("cashpilot-sia-hostd").is_some());
        h.abort();
    }
}

// ---------------------------------------------------------------------------
// 8. Catalog create-request comparison for EVERY service in the bundled catalog
// ---------------------------------------------------------------------------

#[test]
fn create_request_matches_3x_hardening_for_every_catalog_service() {
    let catalog = cashpilot_worker::state::bundled_catalog();
    assert!(
        !catalog.services().is_empty(),
        "bundled catalog must not be empty"
    );

    for svc in catalog.services() {
        let slug = svc.slug();
        let docker_conf = svc.data().get("docker").unwrap_or(&Value::Null);
        let Some(image) = docker_conf.get("image").and_then(Value::as_str) else {
            continue;
        };
        let mut env = BTreeMap::new();
        let gpu_grant = cashpilot_worker::gpu::spec_of(Some(svc.data()));
        if let Some((k, v)) = cashpilot_worker::gpu::env_for(gpu_grant.as_ref()) {
            env.insert(k.to_owned(), v.to_owned());
        }
        let mut ports = BTreeMap::new();
        ports.insert("8080/tcp".into(), vec![deploy::PortSpec::Port(8080)]);
        let net_mode = docker_conf.get("network_mode").and_then(Value::as_str);
        let cap_add: Vec<String> = docker_conf
            .get("cap_add")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let stop_timeout_secs = docker_conf
            .get("stop_timeout")
            .and_then(Value::as_u64)
            .filter(|&v| v > 0)
            .unwrap_or(30);
        let init = docker_conf.get("init").and_then(Value::as_bool) != Some(false);
        let mut labels = BTreeMap::new();
        labels.insert("cashpilot.managed".into(), "true".into());
        labels.insert("cashpilot.service".into(), slug.to_owned());
        labels.insert("cashpilot.version".into(), "1".into());
        labels.insert("cashpilot.deployed-by".into(), "worker".into());

        let payload = deploy::build_create_payload(
            image,
            &format!("cashpilot-{slug}"),
            &env,
            &ports,
            &[],
            net_mode,
            None,
            None,
            &cap_add,
            &[],
            &[],
            None,
            None,
            None,
            &labels,
            &deploy::ResourcesSpec::default(),
            docker_conf.get("runtime").and_then(Value::as_str),
            init,
            stop_timeout_secs,
            512,
            None,
        );

        assert_eq!(payload["HostConfig"]["CapDrop"], json!(["ALL"]), "{slug}");
        assert_eq!(
            payload["HostConfig"]["SecurityOpt"],
            json!(["no-new-privileges:true"]),
            "{slug}"
        );
        assert_eq!(payload["HostConfig"]["Privileged"], json!(false), "{slug}");
        assert_eq!(payload["HostConfig"]["PidsLimit"], json!(512), "{slug}");
        assert_eq!(payload["StopTimeout"], json!(stop_timeout_secs), "{slug}");
        assert_eq!(payload["HostConfig"]["Init"], json!(init), "{slug}");
        if net_mode == Some("host") {
            assert!(
                payload.get("ExposedPorts").is_none(),
                "{slug}: host network must not expose ports"
            );
        }
        let has_void = payload["Env"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e.as_str() == Some("NVIDIA_VISIBLE_DEVICES=void"));
        let is_nvidia = gpu_grant.as_ref().is_some_and(|g| g.vendor == "nvidia");
        assert_eq!(
            has_void, !is_nvidia,
            "{slug}: NVIDIA_VISIBLE_DEVICES=void mismatch"
        );
    }
}

// ---------------------------------------------------------------------------
// 9. Real-Docker end-to-end test (CASHPILOT_LIVE_DOCKER=1, cp-live-deploy- names)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn live_docker_deploy_replace_and_put_archive() {
    if std::env::var("CASHPILOT_LIVE_DOCKER").ok().as_deref() != Some("1") {
        eprintln!(
            "SKIPPED live_docker_deploy_replace_and_put_archive: set CASHPILOT_LIVE_DOCKER=1 to run against a local Docker daemon"
        );
        return;
    }
    let docker = DockerClient::from_host(
        std::env::var("DOCKER_HOST")
            .as_deref()
            .unwrap_or("unix:///var/run/docker.sock"),
    )
    .expect("valid DOCKER_HOST");
    docker
        .ping()
        .await
        .expect("live Docker daemon must answer ping");

    let tmp = tempfile::tempdir().unwrap();
    let state = make_worker_state(docker.clone(), tmp.path());
    let router = build_worker_router_with_state(state);
    let slug = "cp-live-deploy-smoke";
    let cname = format!("cashpilot-{slug}");
    let _ = docker.remove_container(&cname, true).await;
    let _ = docker
        .remove_container(&format!("{cname}-replaced"), true)
        .await;

    // Deploy busybox/alpine sleeping container via real worker HTTP route.
    let (status, body) = post_deploy(
        &router,
        &format!("/api/containers/{slug}/deploy-checked"),
        json!({
            "image": "alpine:3.20",
            "command": "sleep 60",
            "expected_container": "none"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "live deploy failed: {body}");
    let cid1 = body["container_id"].as_str().unwrap().to_owned();

    // Verify put_archive works against the real container.
    let archive = tar::write_files(&[tar::FileEntry {
        name: "probe.txt",
        data: b"live-deploy-ok",
        mode: 0o600,
        uid: 0,
        gid: 0,
        mtime: 1_700_000_000,
    }]);
    docker
        .put_archive(&cid1, "/tmp", axum::body::Bytes::from(archive))
        .await
        .expect("put_archive on real Docker");
    let got = docker
        .get_archive(&cid1, "/tmp/probe.txt", 1024 * 1024)
        .await
        .expect("get_archive on real Docker");
    let members = tar::members(&got, false).unwrap();
    assert_eq!(tar::data(&got, &members[0]).unwrap(), b"live-deploy-ok");

    // Replace running container with expected_container = cid1.
    let (status2, body2) = post_deploy(
        &router,
        &format!("/api/containers/{slug}/deploy-checked"),
        json!({
            "image": "alpine:3.20",
            "command": "sleep 60",
            "expected_container": cid1
        }),
    )
    .await;
    assert_eq!(status2, StatusCode::OK, "live replace failed: {body2}");
    let cid2 = body2["container_id"].as_str().unwrap().to_owned();
    assert_ne!(cid1, cid2);

    // Clean up our test container.
    let _ = docker.remove_container(&cid2, true).await;
    let _ = docker.remove_container(&cname, true).await;
    let _ = docker
        .remove_container(&format!("{cname}-replaced"), true)
        .await;
}

// ---------------------------------------------------------------------------
// 12. LAN isolation mode gate matches 3.x lan_fence.resolve_mode
// ---------------------------------------------------------------------------

#[tokio::test]
async fn isolation_mode_gate_matches_3x_lan_fence() {
    let body_req = json!({
        "image": "honeygain/honeygain:latest",
        "expected_container": "none"
    });

    // 1. Fresh box (auto, no containers, no marker, no isolated network) -> refused before pull.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let state = make_worker_state_with_isolation(docker, tmp.path(), "auto");
        let router = build_worker_router_with_state(state);
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            body_req.clone(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "fresh box must be refused: {body}"
        );
        let g = docker_state.lock().unwrap();
        assert!(g.create_bodies.is_empty(), "must not create on fresh box");
        assert!(
            !g.calls.iter().any(|(_, p)| p.starts_with("/images/create")),
            "must not pull on fresh box: {:?}",
            g.calls
        );
        handle.abort();
    }

    // 2. .isolation_on marker present -> refused even when a bridge container exists.
    {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(".isolation_on"), "1\n").unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "old-p2p",
            "cashpilot-pawns",
            "pawns",
            "running",
            json!([]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let state = make_worker_state_with_isolation(docker, tmp.path(), "auto");
        let router = build_worker_router_with_state(state);
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            body_req.clone(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            ".isolation_on must refuse: {body}"
        );
        assert!(docker_state.lock().unwrap().create_bodies.is_empty());
        handle.abort();
    }

    // 3. Managed cashpilot-isolated network present -> refused even when a bridge container exists.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container("old-p2p", "cashpilot-pawns", "pawns", "running", json!([]));
            g.networks.insert(
                "cashpilot-isolated".into(),
                json!({
                    "Id": "cashpilot-isolated",
                    "Name": "cashpilot-isolated",
                    "Driver": "bridge",
                    "Labels": {"cashpilot.isolation": "managed"}
                }),
            );
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let state = make_worker_state_with_isolation(docker, tmp.path(), "auto");
        let router = build_worker_router_with_state(state);
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            body_req.clone(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "managed isolated net must refuse: {body}"
        );
        assert!(docker_state.lock().unwrap().create_bodies.is_empty());
        handle.abort();
    }

    // 4. Container bound to removed cashpilot-isolated network -> refused even with a bridge earner.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container("old-p2p", "cashpilot-pawns", "pawns", "running", json!([]));
            g.add_container(
                "old-iso",
                "cashpilot-earnapp",
                "earnapp",
                "exited",
                json!([]),
            );
            if let Some(c) = g.containers.get_mut("old-iso") {
                c["HostConfig"]["NetworkMode"] = json!("cashpilot-isolated");
                c["NetworkSettings"] = json!({"Networks": {"cashpilot-isolated": {}}});
            }
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let state = make_worker_state_with_isolation(docker, tmp.path(), "auto");
        let router = build_worker_router_with_state(state);
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            body_req.clone(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "removed isolated net binding must refuse: {body}"
        );
        assert!(docker_state.lock().unwrap().create_bodies.is_empty());
        handle.abort();
    }

    // 5. Legacy box (existing managed container on default bridge, no isolation state) -> allowed.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "old-p2p",
            "cashpilot-pawns",
            "pawns",
            "running",
            json!([]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let state = make_worker_state_with_isolation(docker, tmp.path(), "auto");
        let router = build_worker_router_with_state(state);
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            body_req.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "legacy box should deploy: {body}");
        assert_eq!(body["status"], "deployed");
        handle.abort();
    }

    // 6. Operator network configured -> allowed and attaches to operator network.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().networks.insert(
            "op-earners".into(),
            json!({"Name": "op-earners", "Driver": "bridge", "Options": {}}),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let mut state =
            Arc::try_unwrap(make_worker_state_with_isolation(docker, tmp.path(), "auto"))
                .ok()
                .unwrap();
        state.container_network = Some("op-earners".into());
        let router = build_worker_router_with_state(Arc::new(state));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            body_req.clone(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "operator network should deploy: {body}"
        );
        let created = docker_state
            .lock()
            .unwrap()
            .create_bodies
            .get("cashpilot-honeygain")
            .cloned()
            .unwrap();
        assert_eq!(created["HostConfig"]["NetworkMode"], "op-earners");
        handle.abort();
    }

    // 7. CASHPILOT_ISOLATION=off on fresh box -> allowed.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let state = make_worker_state_with_isolation(docker, tmp.path(), "off");
        let router = build_worker_router_with_state(state);
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            body_req.clone(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "isolation=off should deploy: {body}"
        );
        handle.abort();
    }

    // 8. Docker error during isolation check -> fails closed, nothing pulled or created.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state
            .lock()
            .unwrap()
            .faults
            .insert("version".into(), (500, "daemon busy".into()));
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let state = make_worker_state_with_isolation(docker, tmp.path(), "auto");
        let router = build_worker_router_with_state(state);
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            body_req,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "docker error must fail closed: {body}"
        );
        assert!(docker_state.lock().unwrap().create_bodies.is_empty());
        handle.abort();
    }
}

// ---------------------------------------------------------------------------
// 13. Data & identity edge cases: unknown create, 409 rollback, aside error, crash-aside mounts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn create_unknown_waits_by_name_for_plain_deploy_and_refuses_for_image_update() {
    // Plain deploy: 502 on create where Docker actually started the container -> awaits by name and succeeds.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().faults.insert(
            "create_unknown_then_running".into(),
            (502, "bad gateway".into()),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            json!({"image": "honeygain/honeygain:latest", "expected_container": "none"}),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "plain deploy should await by name: {body}"
        );
        assert_eq!(body["status"], "deployed");
        handle.abort();
    }

    // Image update (expect_image + settle_seconds): 502 on create must NOT wait by name; rolls back to old.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "old-hg-iu",
                "cashpilot-honeygain",
                "honeygain",
                "running",
                json!([]),
            );
            g.faults.insert(
                "create_unknown_then_running".into(),
                (502, "bad gateway".into()),
            );
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            json!({
                "image": "honeygain/honeygain:latest",
                "expected_container": "old-hg-iu",
                "expect_image": "sha256:1111111111111111111111111111111111111111111111111111111111111111",
                "settle_seconds": 1
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "image update must not accept unknown create: {body}"
        );
        handle.abort();
    }
}

#[tokio::test]
async fn rollback_never_removes_existing_container_on_409_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    {
        let mut g = docker_state.lock().unwrap();
        g.add_container(
            "old-hg",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
        g.faults.insert(
            "create_conflict_stopped".into(),
            (
                409,
                "Conflict. The container name \"/cashpilot-honeygain\" is already in use.".into(),
            ),
        );
    }
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({"image": "honeygain/honeygain:latest", "expected_container": "old-hg"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body={body}");
    let g = docker_state.lock().unwrap();
    assert!(
        g.containers.contains_key("intruder-stopped"),
        "rollback must NEVER delete a stopped container that caused 409 conflict"
    );
    assert!(
        g.containers.contains_key("old-hg"),
        "old container must remain kept as -replaced when name is taken"
    );
    handle.abort();
}

#[tokio::test]
async fn leftover_aside_inspect_error_refuses_before_stop() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    {
        let mut g = docker_state.lock().unwrap();
        g.add_container(
            "old-hg",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
        g.faults
            .insert("inspect_aside".into(), (500, "daemon read error".into()));
    }
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({"image": "honeygain/honeygain:latest", "expected_container": "old-hg"}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "aside inspect error must refuse: {body}"
    );
    let g = docker_state.lock().unwrap();
    assert_eq!(g.containers["old-hg"]["State"]["Status"], "running");
    assert!(
        !g.calls.iter().any(|(_, p)| p.ends_with("/stop")),
        "must not stop running container when aside inspect fails: {:?}",
        g.calls
    );
    handle.abort();
}

#[tokio::test]
async fn crash_between_rename_and_create_recovers_mounts_from_same_service_aside() {
    let storj_img = "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb";

    // A. Same-service managed -replaced exists, normal name absent -> keeps storj_data mount!
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "aside-storj",
            "cashpilot-storj-replaced",
            "storj",
            "exited",
            json!([
                {"Type": "volume", "Name": "storj_data", "Destination": "/app/config", "RW": true}
            ]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"new_empty_vol": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body={body}");
        assert_eq!(body["kept_mounts"][0]["kept"], "storj_data");
        let created = docker_state
            .lock()
            .unwrap()
            .create_bodies
            .get("cashpilot-storj")
            .cloned()
            .unwrap();
        let binds = created["HostConfig"]["Binds"].as_array().unwrap();
        assert!(
            binds
                .iter()
                .any(|b| b.as_str() == Some("storj_data:/app/config:rw")),
            "expected recovered storj_data in Binds, got {binds:?}"
        );
        handle.abort();
    }

    // B. Foreign -replaced exists (different service) -> does NOT inherit its mounts.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "foreign-aside",
            "cashpilot-storj-replaced",
            "pawns",
            "exited",
            json!([
                {"Type": "volume", "Name": "pawns_vol", "Destination": "/app/config", "RW": true}
            ]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"storj_fresh": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body={body}");
        assert!(body.get("kept_mounts").is_none());
        let created = docker_state
            .lock()
            .unwrap()
            .create_bodies
            .get("cashpilot-storj")
            .cloned()
            .unwrap();
        let binds = created["HostConfig"]["Binds"].as_array().unwrap();
        assert!(
            binds
                .iter()
                .any(|b| b.as_str() == Some("storj_fresh:/app/config:rw")),
            "foreign aside must not override requested mount: {binds:?}"
        );
        handle.abort();
    }

    // C. Inspecting -replaced returns non-404 error -> refuses before creating anything.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state
            .lock()
            .unwrap()
            .faults
            .insert("inspect_aside".into(), (500, "daemon read error".into()));
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"storj_fresh": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "aside inspect error must refuse: {body}"
        );
        assert!(docker_state.lock().unwrap().create_bodies.is_empty());
        handle.abort();
    }
}

#[tokio::test]
async fn step_up_deploy_target_escapes_non_ascii_like_python() {
    let mut env = BTreeMap::new();
    env.insert("OWNER_NAME".to_owned(), "Mu\u{00f1}oz".to_owned());
    let target =
        step_up::deploy_target("storj", "evil/custom:latest", None, &env, &BTreeMap::new());
    assert_eq!(
        target,
        "storj|evil/custom:latest|0dcbcbde7da54dd6cecf175c6d289ec5c9cbd3df2d633cef16c9cf2fd25019e3"
    );

    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    docker_state.lock().unwrap().images.insert(
        "evil/custom:latest".into(),
        json!({"Id": "sha256:img-custom-1", "Config": {"Entrypoint": ["/bin/sh"], "Cmd": []}}),
    );
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let token = step_up::sign(
        "worker-own-key-test",
        step_up::ACTION_CUSTOM_IMAGE,
        &target,
        300,
        None,
        "nonce-non-ascii-1",
    )
    .unwrap();
    let (status, body) = post_deploy(
        &router,
        "/api/containers/storj/deploy-checked",
        json!({
            "image": "evil/custom:latest",
            "env": {"OWNER_NAME": "Mu\u{00f1}oz"},
            "approval": token
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "non-ASCII step-up must be accepted: {body}"
    );
    handle.abort();
}

#[tokio::test]
async fn volume_allowlist_compose_dir_and_proxy_bind_checks_match_3x() {
    let storj_img = "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb";

    // 1. CASHPILOT_ALLOWED_VOLUME_ROOTS opens /mnt/user/storj (and subdirs), never /mnt/user or /etc/shadow.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let mut st = Arc::try_unwrap(make_worker_state(docker, tmp.path()))
            .ok()
            .unwrap();
        st.allowed_volume_roots_env = "/mnt/user/storj:/mnt/user:/etc/shadow".into();
        let router = build_worker_router_with_state(Arc::new(st));

        // Allowed opt-in directory succeeds.
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "volumes": {"/mnt/user/storj/data": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "allowlisted dir should succeed: {body}"
        );

        // Shallow root /mnt/user was rejected by the depth gate -> still 403.
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "volumes": {"/mnt/user/other": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "/mnt/user must stay refused: {body}"
        );

        // System root /etc/shadow was rejected by NEVER_ALLOWLISTABLE -> still 403.
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "volumes": {"/etc/shadow": {"bind": "/app/config", "mode": "ro"}}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "/etc/shadow must stay refused: {body}"
        );
        handle.abort();
    }

    // 2. CASHPILOT_COMPOSE_DIR refuses the compose dir, child, parent, and every other spelling,
    //    however the setting itself is written. A folder next to it stays open.
    for compose_dir in ["/srv/cashpilot", "/srv/cashpilot/", "/srv/./cashpilot"] {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let mut st = Arc::try_unwrap(make_worker_state(docker, tmp.path()))
            .ok()
            .unwrap();
        st.compose_dir_env = compose_dir.into();
        st.allowed_volume_roots_env = "/srv/cashpilot/data:/srv/cashpilot-data/storj".into();
        let router = build_worker_router_with_state(Arc::new(st));

        for bad in [
            "/srv/cashpilot",
            "/srv/cashpilot/data",
            "/srv/./cashpilot",
            "/srv",
            "/srv/",
            "//srv",
            "//srv/cashpilot",
            "///srv/cashpilot/.env",
            "/Srv/CashPilot",
        ] {
            let (status, body) = post_deploy(
                &router,
                "/api/containers/storj/deploy-checked",
                json!({
                    "image": storj_img,
                    "volumes": {bad: {"bind": "/app/config", "mode": "rw"}}
                }),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "compose dir overlap {bad} must be 403: {body}"
            );
            assert!(
                body["detail"]
                    .as_str()
                    .unwrap_or("")
                    .contains("CASHPILOT_COMPOSE_DIR"),
                "expected compose dir message for {bad}: {body}"
            );
        }
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "volumes": {"/srv/cashpilot-data/storj": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "a folder next to it: {body}");
        handle.abort();
    }

    // 3. docker_proxied + CASHPILOT_PROXY_BIND_MOUNTS: exact path OK, subdir 403, kept unlisted 409 before stop.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let mut st = Arc::try_unwrap(make_worker_state(docker, tmp.path()))
            .ok()
            .unwrap();
        st.docker_proxied = true;
        st.proxy_bind_mounts_env = "/mnt/user/storj".into();
        let router = build_worker_router_with_state(Arc::new(st));

        // Subdir under listed path -> 403 refused before pull.
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "volumes": {"/mnt/user/storj/sub": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "subdir under proxy bind must be 403: {body}"
        );

        // Exact listed path with trailing slash -> allowed and sent plain without trailing slash.
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "volumes": {"/mnt/user/storj/": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "exact proxy bind should succeed: {body}"
        );
        let created = docker_state
            .lock()
            .unwrap()
            .create_bodies
            .get("cashpilot-storj")
            .cloned()
            .unwrap();
        let binds = created["HostConfig"]["Binds"].as_array().unwrap();
        assert!(
            binds
                .iter()
                .any(|b| b.as_str() == Some("/mnt/user/storj:/app/config:rw")),
            "trailing slash must be stripped for proxy: {binds:?}"
        );

        // Kept live mount outside proxy bind list -> 409 before stopping the running container.
        {
            let mut g = docker_state.lock().unwrap();
            g.containers.clear();
            g.calls.clear();
            g.add_container(
                "old-storj-proxied",
                "cashpilot-storj",
                "storj",
                "running",
                json!([
                    {"Type": "bind", "Source": "/mnt/user/unlisted-old", "Destination": "/app/config", "RW": true}
                ]),
            );
        }
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "old-storj-proxied",
                "volumes": {"/mnt/user/storj": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "kept mount outside proxy roots must be refused 409: {body}"
        );
        let g = docker_state.lock().unwrap();
        assert_eq!(
            g.containers["old-storj-proxied"]["State"]["Status"],
            "running"
        );
        assert!(
            !g.calls.iter().any(|(_, p)| p.ends_with("/stop")),
            "must refuse before stopping old container: {:?}",
            g.calls
        );
        handle.abort();
    }
}

#[tokio::test]
async fn serial_devices_for_onocoy_match_3x_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let state = make_worker_state(docker, tmp.path());
    let onocoy_img = state
        .catalog
        .get("onocoy")
        .unwrap()
        .data()
        .pointer("/docker/image")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    docker_state.lock().unwrap().images.insert(
        onocoy_img.clone(),
        json!({"Id": "sha256:img-onocoy-1", "Config": {"Entrypoint": ["/bin/sh"], "Cmd": []}}),
    );
    let router = build_worker_router_with_state(state);

    // 1. Valid onocoy serial receiver (/dev/ttyUSB0:/dev/ttyUSB0:rw + SERIAL_DEVICE=/dev/ttyUSB0) -> 200 OK.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/onocoy/deploy-checked",
        json!({
            "image": onocoy_img,
            "env": {"SERIAL_DEVICE": "/dev/ttyUSB0"},
            "devices": ["/dev/ttyUSB0:/dev/ttyUSB0:rw"]
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "valid onocoy serial deploy failed: {body}"
    );
    let created = docker_state
        .lock()
        .unwrap()
        .create_bodies
        .get("cashpilot-onocoy")
        .cloned()
        .unwrap();
    assert_eq!(
        created["HostConfig"]["Devices"],
        json!([{"PathOnHost": "/dev/ttyUSB0", "PathInContainer": "/dev/ttyUSB0", "CgroupPermissions": "rw"}])
    );

    // 2. Mismatched SERIAL_DEVICE -> 403 blocked_devices.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/onocoy/deploy-checked",
        json!({
            "image": onocoy_img,
            "env": {"SERIAL_DEVICE": "/dev/ttyUSB1"},
            "devices": ["/dev/ttyUSB0:/dev/ttyUSB0:rw"]
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "mismatched SERIAL_DEVICE must be 403: {body}"
    );

    // 3. mknod permission (`rwm`) or bare mapping refused -> 403.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/onocoy/deploy-checked",
        json!({
            "image": onocoy_img,
            "env": {"SERIAL_DEVICE": "/dev/ttyUSB0"},
            "devices": ["/dev/ttyUSB0:/dev/ttyUSB0:rwm"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "rwm must be 403: {body}");

    // 4. Two serial receivers -> 403.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/onocoy/deploy-checked",
        json!({
            "image": onocoy_img,
            "env": {"SERIAL_DEVICE": "/dev/ttyUSB0"},
            "devices": ["/dev/ttyUSB0:/dev/ttyUSB0:rw", "/dev/ttyACM0:/dev/ttyACM0:rw"]
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "two serial devices must be 403: {body}"
    );

    // 5. Second copy (instance 2) with serial receiver -> 400.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/onocoy/deploy-checked",
        json!({
            "image": onocoy_img,
            "instance": 2,
            "env": {"SERIAL_DEVICE": "/dev/ttyUSB0"},
            "devices": ["/dev/ttyUSB0:/dev/ttyUSB0:rw"]
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "instance 2 with serial must be 400: {body}"
    );

    // 6. Non-serial service (honeygain) asking for /dev/ttyUSB0 -> 403.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "devices": ["/dev/ttyUSB0:/dev/ttyUSB0:rw"]
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "honeygain serial device must be 403: {body}"
    );
    handle.abort();
}

#[tokio::test]
async fn catalog_image_digest_without_tag_and_gpu_proxy_policy_and_wsl2() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let state = make_worker_state(docker, tmp.path());

    // 1. Digest-only ref (omitted tag) matches pinned catalog image; trailing ':' is refused.
    let storj_pin = state
        .catalog
        .get("storj")
        .unwrap()
        .data()
        .pointer("/docker/image")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    let (before_at, digest_part) = storj_pin.split_once('@').unwrap();
    let repo_only = before_at.rsplit_once(':').map_or(before_at, |(r, _)| r);
    let untagged_digest = format!("{repo_only}@{digest_part}");
    let trailing_colon = format!("{repo_only}:@{digest_part}");
    assert!(
        deploy::catalog_image_matches(&state, "storj", &untagged_digest),
        "digest without tag should match catalog pin: {untagged_digest}"
    );
    assert!(
        !deploy::catalog_image_matches(&state, "storj", &trailing_colon),
        "trailing colon before @ must be refused: {trailing_colon}"
    );

    // 2. GPU service (kryptex-ergo) with digest-only ref is recognized as catalog image,
    //    and refused 409 when socket proxy runs an outdated policy.
    let gpu_pin = state
        .catalog
        .get("kryptex-ergo")
        .unwrap()
        .data()
        .pointer("/docker/image")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    let (g_before, g_digest) = gpu_pin.split_once('@').unwrap();
    let g_repo = g_before.rsplit_once(':').map_or(g_before, |(r, _)| r);
    let gpu_untagged = format!("{g_repo}@{g_digest}");
    assert!(deploy::catalog_image_matches(
        &state,
        "kryptex-ergo",
        &gpu_untagged
    ));

    let mut proxied_st = Arc::try_unwrap(state).ok().unwrap();
    proxied_st.docker_proxied = true;
    proxied_st.proxy_digest_path = tmp.path().join("missing-proxy-digest");
    let router = build_worker_router_with_state(Arc::new(proxied_st));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/kryptex-ergo/deploy-checked",
        json!({"image": gpu_untagged}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "GPU deploy behind outdated proxy policy must refuse 409: {body}"
    );
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or("")
            .contains("cashpilot-socket-proxy"),
        "expected proxy policy fix text: {body}"
    );

    // 3. WSL2 osrelease detection returns true for Microsoft kernels and false for standard Linux.
    let wsl_file = tmp.path().join("osrelease-wsl");
    std::fs::write(&wsl_file, "5.15.146.1-microsoft-standard-WSL2\n").unwrap();
    assert!(cashpilot_worker::gpu::is_wsl_release(&wsl_file));
    let linux_file = tmp.path().join("osrelease-linux");
    std::fs::write(&linux_file, "6.8.0-45-generic\n").unwrap();
    assert!(!cashpilot_worker::gpu::is_wsl_release(&linux_file));
    handle.abort();
}

#[tokio::test]
async fn accept_language_translates_deploy_and_non_deploy_worker_responses() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));

    // 1. Deploy validation refusal in Spanish (`Accept-Language: es`).
    let resp = router
        .clone()
        .oneshot(
            Request::post("/api/containers/honeygain/deploy-checked")
                .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT_LANGUAGE, "es")
                .body(Body::from(
                    json!({
                        "image": "honeygain/honeygain:latest",
                        "devices": ["/dev/sda"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        body["detail"], "Dispositivos bloqueados: /dev/sda",
        "expected Spanish deploy refusal, got: {body}"
    );

    // 2. Spawned deploy-task refusal carries Accept-Language into the spawned task.
    let resp = router
        .clone()
        .oneshot(
            Request::post("/api/containers/honeygain/deploy-checked")
                .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT_LANGUAGE, "es")
                .body(Body::from(
                    json!({
                        "image": "missing/repo:nonexistent",
                        "expected_container": "none"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    let detail_str = body["detail"].as_str().unwrap_or("");
    assert!(
        !detail_str.contains("is not available on this worker"),
        "expected Spanish message from spawned deploy task, got: {body}"
    );

    // 3. Non-deploy worker error (DELETE /api/containers/missing) in Spanish.
    let resp = router
        .clone()
        .oneshot(
            Request::delete("/api/containers/missing")
                .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                .header(header::ACCEPT_LANGUAGE, "es")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_ne!(
        body["detail"], "Container not found",
        "expected Spanish non-deploy 404, got: {body}"
    );
    handle.abort();
}

#[tokio::test]
async fn deploy_ports_debug_redaction_overrides_shlex_and_messages() {
    // DeploySpec Debug redacts env, command, approval, route_approval, wallet_seed.
    {
        let marker = "SUPER_SECRET_MARKER_9911";
        let mut env = BTreeMap::new();
        env.insert("PASSWORD".into(), marker.into());
        let spec = deploy::DeploySpec {
            image: "honeygain/honeygain:latest".into(),
            env,
            ports: BTreeMap::new(),
            volumes: BTreeMap::new(),
            network_mode: None,
            cap_add: Vec::new(),
            devices: Vec::new(),
            command: Some(format!("-pass {marker}")),
            hostname: None,
            labels: BTreeMap::new(),
            resources: deploy::ResourcesSpec::default(),
            category: "bandwidth".into(),
            runtime: None,
            runtime_choice: None,
            moved_mounts: Vec::new(),
            instance: 1,
            expected_container: None,
            expected_container_explicit: false,
            replace_existing: false,
            approval: Some(marker.into()),
            route_approval: Some(marker.into()),
            wallet_seed: Some(json!({"phrase": marker})),
            settle_seconds: 0.0,
            expect_image: String::new(),
            only_if_running: false,
        };
        let dbg = format!("{spec:?}");
        assert!(
            !dbg.contains(marker),
            "DeploySpec Debug leaked marker secret: {dbg}"
        );
    }

    // shlex_split double-quote escapes, non-ASCII whitespace, and backslash-newline match Python shlex.split.
    assert_eq!(
        secret_env::shlex_split(r#""a\$b" "a\`b" "a\"b" "a\\b""#),
        Some(vec![
            r"a\$b".to_owned(),
            r"a\`b".to_owned(),
            r#"a"b"#.to_owned(),
            r"a\b".to_owned(),
        ])
    );
    assert_eq!(
        secret_env::shlex_split("a\\\nb c\u{00a0}d e\x0bf g\u{3000}h"),
        Some(vec![
            "a\nb".to_owned(),
            "c\u{00a0}d".to_owned(),
            "e\x0bf".to_owned(),
            "g\u{3000}h".to_owned(),
        ])
    );

    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker.clone(), tmp.path()));

    // List of port bindings per container port + invalid port numbers rejected.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "ports": {"8080/tcp": [["127.0.0.1", 8080], ["192.0.2.5", 8081]]}
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "multi-binding ports should deploy: {body}"
    );
    let created = docker_state
        .lock()
        .unwrap()
        .create_bodies
        .get("cashpilot-honeygain")
        .cloned()
        .unwrap();
    assert_eq!(
        created["HostConfig"]["PortBindings"]["8080/tcp"],
        json!([
            {"HostIp": "127.0.0.1", "HostPort": "8080"},
            {"HostIp": "192.0.2.5", "HostPort": "8081"}
        ])
    );

    for bad_port in [json!(0), json!(70000), json!(-1)] {
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            json!({
                "image": "honeygain/honeygain:latest",
                "ports": {"8080/tcp": bad_port}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "invalid port {bad_port} must be 400: {body}"
        );
    }

    // Unclosed quote in command refused instead of splitting on spaces.
    docker_state.lock().unwrap().containers.clear();
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "command": "-tou-accept \"unclosed"
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "unclosed command must be 400: {body}"
    );

    // Exact 3.x DeployTargetChanged message.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "expected_container": "wrong-id"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body["detail"]["message"],
        "The container on this worker no longer matches the deploy request. Review the current container and use Redeploy to confirm a replacement."
    );

    // Routed copy beside direct deploy (with leave-route approval) returns translated 409 naming proxy & container.
    {
        std::fs::write(tmp.path().join(".routed"), r#"{"honeygain":7}"#).unwrap();
        let mut g = docker_state.lock().unwrap();
        g.containers.clear();
        g.add_container(
            "routed-hg",
            "cashpilot-honeygain-p7",
            "honeygain",
            "running",
            json!([]),
        );
        if let Some(c) = g.containers.get_mut("routed-hg") {
            c["Config"]["Labels"]["cashpilot.proxy"] = json!("7");
            c["Labels"]["cashpilot.proxy"] = json!("7");
        }
    }
    let leave_tok = step_up::sign(
        "worker-own-key-test",
        step_up::ACTION_LEAVE_ROUTE,
        "honeygain",
        300,
        None,
        "nonce-leave-routed-check",
    )
    .unwrap();
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({"image": "honeygain/honeygain:latest", "route_approval": leave_tok}),
    )
    .await;
    let _ = std::fs::remove_file(tmp.path().join(".routed"));
    assert_eq!(status, StatusCode::CONFLICT, "routed copy refusal: {body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or("")
            .contains("cashpilot-honeygain-p7"),
        "expected translated routed-copy message with container name: {body}"
    );

    // Proxy runtime refusal returns 409 (not 403) with translated text.
    {
        docker_state.lock().unwrap().containers.clear();
        let mut st = Arc::try_unwrap(make_worker_state(docker.clone(), tmp.path()))
            .ok()
            .unwrap();
        st.docker_proxied = true;
        st.container_runtime = Some("kata".into());
        let p_router = build_worker_router_with_state(Arc::new(st));
        let (status, body) = post_deploy(
            &p_router,
            "/api/containers/honeygain/deploy-checked",
            json!({"image": "honeygain/honeygain:latest"}),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "proxy runtime refusal must be 409: {body}"
        );
    }

    // Malformed CASHPILOT_CONTAINER_RUNTIME_OVERRIDES refused at deploy time.
    {
        let mut st = Arc::try_unwrap(make_worker_state(docker, tmp.path()))
            .ok()
            .unwrap();
        st.container_runtime_overrides_raw = "honeygain-without-equals".into();
        let o_router = build_worker_router_with_state(Arc::new(st));
        let (status, body) = post_deploy(
            &o_router,
            "/api/containers/honeygain/deploy-checked",
            json!({"image": "honeygain/honeygain:latest"}),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "malformed override must be 409: {body}"
        );
        assert!(
            body["detail"]
                .as_str()
                .unwrap_or("")
                .contains("CASHPILOT_CONTAINER_RUNTIME_OVERRIDES"),
            "expected override error text: {body}"
        );
    }

    handle.abort();
}

// ---------------------------------------------------------------------------
// 14. Twelve safety-guard HTTP-route tests (every deploy invariant proved via HTTP)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn guard_1_moved_mounts_honored() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    docker_state.lock().unwrap().add_container(
        "old-storj-mv",
        "cashpilot-storj",
        "storj",
        "running",
        json!([
            {"Type": "volume", "Name": "storj_old", "Destination": "/app/config", "RW": true}
        ]),
    );
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/storj/deploy-checked",
        json!({
            "image": "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb",
            "expected_container": "old-storj-mv",
            "moved_mounts": ["/app/config"],
            "volumes": {"storj_new": {"bind": "/app/config", "mode": "rw"}}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert!(
        body.get("kept_mounts").is_none(),
        "moved mount must not be reported kept: {body}"
    );
    let created = docker_state
        .lock()
        .unwrap()
        .create_bodies
        .get("cashpilot-storj")
        .cloned()
        .unwrap();
    let binds = created["HostConfig"]["Binds"].as_array().unwrap();
    assert!(
        binds
            .iter()
            .any(|b| b.as_str() == Some("storj_new:/app/config:rw")),
        "expected moved volume storj_new in Binds, got {binds:?}"
    );
    handle.abort();
}

#[tokio::test]
async fn guard_2_read_only_mount_stays_read_only() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    docker_state.lock().unwrap().add_container(
        "old-storj-ro",
        "cashpilot-storj",
        "storj",
        "running",
        json!([
            {"Type": "volume", "Name": "storj_ro", "Destination": "/app/config", "RW": false}
        ]),
    );
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/storj/deploy-checked",
        json!({
            "image": "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb",
            "expected_container": "old-storj-ro",
            "volumes": {"storj_ro": {"bind": "/app/config", "mode": "rw"}}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let created = docker_state
        .lock()
        .unwrap()
        .create_bodies
        .get("cashpilot-storj")
        .cloned()
        .unwrap();
    let binds = created["HostConfig"]["Binds"].as_array().unwrap();
    assert!(
        binds
            .iter()
            .any(|b| b.as_str() == Some("storj_ro:/app/config:ro")),
        "read-only mount must stay ro, got {binds:?}"
    );
    assert_eq!(body["kept_mounts"][0]["kept"], "storj_ro (read-only)");
    handle.abort();
}

#[tokio::test]
async fn guard_3_critical_mount_of_other_service_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    docker_state.lock().unwrap().add_container(
        "live-storj",
        "cashpilot-storj",
        "storj",
        "running",
        json!([
            {"Type": "volume", "Name": "storj_identity_vol", "Destination": "/app/identity", "RW": true}
        ]),
    );
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "volumes": {"storj_identity_vol": {"bind": "/data", "mode": "rw"}}
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "critical mount must be refused 403: {body}"
    );
    assert_eq!(body["detail"]["error"], "critical_volume_mount");
    assert!(docker_state.lock().unwrap().create_bodies.is_empty());
    handle.abort();
}

#[tokio::test]
async fn guard_4_second_target_check_after_pull_catches_container_swap() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    {
        let mut g = docker_state.lock().unwrap();
        g.add_container(
            "old-hg-1",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
        g.faults
            .insert("swap_target_on_pull".into(), (200, String::new()));
    }
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "expected_container": "old-hg-1"
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "swap during pull must return 409: {body}"
    );
    assert_eq!(body["detail"]["error"], "deploy_target_changed");
    assert_eq!(body["detail"]["current_container"], "swapped-hg-2");
    assert!(
        !docker_state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|(_, p)| p.ends_with("/stop")),
        "must not stop the swapped container"
    );
    handle.abort();
}

#[tokio::test]
async fn guard_5_caller_proxy_and_role_labels_stripped() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "labels": {
                "cashpilot.proxy": "99",
                "cashpilot.role": "tunnel",
                "cashpilot.browser": "default",
                "custom.note": "keep-me"
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let created = docker_state
        .lock()
        .unwrap()
        .create_bodies
        .get("cashpilot-honeygain")
        .cloned()
        .unwrap();
    let labels = created["Labels"].as_object().unwrap();
    assert!(
        !labels.contains_key("cashpilot.proxy"),
        "proxy label must be stripped: {labels:?}"
    );
    assert!(
        !labels.contains_key("cashpilot.role"),
        "role label must be stripped: {labels:?}"
    );
    assert!(
        !labels.contains_key("cashpilot.browser"),
        "browser label must be stripped: {labels:?}"
    );
    assert_eq!(
        labels.get("custom.note").and_then(Value::as_str),
        Some("keep-me")
    );
    handle.abort();
}

/// The socket proxy allows the browser's system call filter to any container. A request cannot
/// bring it to an earner, from the catalog or custom, on a first deploy or on a replacement.
#[tokio::test]
async fn a_deploy_request_brings_no_system_call_filter() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let filter = json!([format!(
        "seccomp={}",
        cashpilot_socket_policy::BROWSER_SECCOMP_PROFILE
    )]);
    let mut there = "none".to_owned();
    for slug in ["honeygain", "honeygain", "custom-mine"] {
        if slug == "custom-mine" {
            there = "none".to_owned();
        }
        let (status, body) = post_deploy(
            &router,
            &format!("/api/containers/{slug}/deploy"),
            json!({
                "image": "honeygain/honeygain:latest",
                "expected_container": there,
                "security_opt": filter,
                "SecurityOpt": filter,
                "HostConfig": {"SecurityOpt": filter},
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{slug}: {body}");
        there = body["container_id"].as_str().unwrap().to_owned();
        let created = docker_state
            .lock()
            .unwrap()
            .create_bodies
            .remove(&format!("cashpilot-{slug}"))
            .unwrap();
        assert_eq!(
            created["HostConfig"]["SecurityOpt"],
            json!(["no-new-privileges:true"]),
            "{slug}"
        );
    }
    handle.abort();
}

#[tokio::test]
async fn guard_6_rollback_never_removes_foreign_running_container() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    {
        let mut g = docker_state.lock().unwrap();
        g.add_container(
            "old-hg-rb",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
        g.faults.insert(
            "create_fail_with_running_intruder".into(),
            (500, "create failed after concurrent deploy".into()),
        );
    }
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "expected_container": "old-hg-rb"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body={body}");
    let g = docker_state.lock().unwrap();
    assert!(
        g.containers.contains_key("intruder-running"),
        "rollback must never delete a running container we did not create"
    );
    assert!(g.containers.contains_key("old-hg-rb"));
    handle.abort();
}

#[tokio::test]
async fn guard_7_deploy_deadline_enforced() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let mut st = Arc::try_unwrap(make_worker_state(docker, tmp.path()))
        .ok()
        .unwrap();
    st.deploy_deadline = Duration::ZERO;
    let router = build_worker_router_with_state(Arc::new(st));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({"image": "honeygain/honeygain:latest"}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "expired deadline must return 409: {body}"
    );
    assert!(docker_state.lock().unwrap().create_bodies.is_empty());
    handle.abort();
}

#[tokio::test]
async fn guard_8_container_of_another_service_or_copy_refused_on_replace() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    docker_state.lock().unwrap().add_container(
        "wrong-owner",
        "cashpilot-honeygain",
        "pawns",
        "running",
        json!([]),
    );
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "expected_container": "wrong-owner"
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "wrong-service container must be refused 409: {body}"
    );
    let g = docker_state.lock().unwrap();
    assert_eq!(g.containers["wrong-owner"]["State"]["Status"], "running");
    assert!(!g.calls.iter().any(|(_, p)| p.ends_with("/stop")));
    handle.abort();
}

#[tokio::test]
async fn guard_9_expect_image_mismatch_refused_after_pull_and_after_create() {
    // 9a. Mismatch after pull -> refused before stop.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "old-hg-ei",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            json!({
                "image": "honeygain/honeygain:latest",
                "expected_container": "old-hg-ei",
                "settle_seconds": 1,
                "expect_image": "sha256:2222222222222222222222222222222222222222222222222222222222222222"
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "expect_image mismatch after pull must refuse 409: {body}"
        );
        assert!(
            !docker_state
                .lock()
                .unwrap()
                .calls
                .iter()
                .any(|(_, p)| p.ends_with("/stop"))
        );
        handle.abort();
    }

    // 9b. Mismatch after create -> refused and old container restored.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "old-hg-ei2",
                "cashpilot-honeygain",
                "honeygain",
                "running",
                json!([]),
            );
            g.faults
                .insert("create_different_image".into(), (200, String::new()));
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            json!({
                "image": "honeygain/honeygain:latest",
                "expected_container": "old-hg-ei2",
                "settle_seconds": 1,
                "expect_image": "sha256:1111111111111111111111111111111111111111111111111111111111111111"
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "expect_image mismatch after create must refuse 409: {body}"
        );
        let g = docker_state.lock().unwrap();
        assert_eq!(
            g.find_id("cashpilot-honeygain").as_deref(),
            Some("old-hg-ei2")
        );
        assert_eq!(g.containers["old-hg-ei2"]["State"]["Status"], "running");
        handle.abort();
    }
}

#[tokio::test]
async fn guard_10_wallet_import_over_existing_different_wallet_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let existing_phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let different_phrase =
        "legal winner thank year wave sausage worth useful legal winner thank yellow";
    let existing_yaml = format!("recoveryPhrase: \"{existing_phrase}\"\n");
    let existing_tar = tar::write_files(&[tar::FileEntry {
        name: "hostd.yml",
        data: existing_yaml.as_bytes(),
        mode: 0o600,
        uid: 0,
        gid: 0,
        mtime: 1_700_000_000,
    }]);
    docker_state.lock().unwrap().readable_archives.insert(
        (
            "cashpilot-sia-hostd.wallet".into(),
            "/run/cashpilot-secret/wallet/hostd.yml".into(),
        ),
        existing_tar,
    );
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/sia-hostd/deploy-checked",
        json!({
            "image": "ghcr.io/siafoundation/hostd:2.12.2@sha256:afcc8d5dfd9b168d8d00e8118857d1fcfb9b283ece7081a3cca3ddf239d51722",
            "volumes": {"sia_data": {"bind": "/data", "mode": "rw"}},
            "wallet_seed": {"mode": "import", "phrase": different_phrase}
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "import over different existing wallet must refuse 409: {body}"
    );
    assert_eq!(body["detail"]["error"], "wallet_exists");
    assert!(
        !docker_state
            .lock()
            .unwrap()
            .create_bodies
            .contains_key("cashpilot-sia-hostd")
    );
    handle.abort();
}

/// The config file of a node keeps its settings, their text and its comments when it gets a
/// wallet. It then belongs to root, which the node runs as, and only root can read it.
#[tokio::test]
async fn a_wallet_leaves_the_other_settings_of_the_node_as_they_are() {
    for (mode, mode_after) in [
        (Some(0o644), 0o600),
        (Some(0o600), 0o600),
        (Some(0o400), 0o400),
        // The node could not read these before.
        (Some(0o200), 0o600),
        (Some(0o040), 0o400),
        (Some(0o000), 0o400),
        // There is no file yet.
        (None, 0o600),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        let phrase = format!("{}about", "abandon ".repeat(11));
        let before = mode.map_or("", |_| "# My node\nname: attic  # the old laptop\n\nstorage:\n  mode: 0644\n  volumes:\n  - /storage\nautoOpen: yes\n");
        if let Some(mode) = mode {
            docker_state.lock().unwrap().readable_archives.insert(
                (
                    "cashpilot-sia-hostd.wallet".into(),
                    "/run/cashpilot-secret/wallet/hostd.yml".into(),
                ),
                tar::write_files(&[tar::FileEntry {
                    name: "hostd.yml",
                    data: before.as_bytes(),
                    mode,
                    uid: 1000,
                    gid: 1001,
                    mtime: 1_700_000_000,
                }]),
            );
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
        &router,
        "/api/containers/sia-hostd/deploy-checked",
        json!({
            "image": "ghcr.io/siafoundation/hostd:2.12.2@sha256:afcc8d5dfd9b168d8d00e8118857d1fcfb9b283ece7081a3cca3ddf239d51722",
            "volumes": {"sia-hostd-data": {"bind": "/data", "mode": "rw"}},
            "env": {},
            "wallet_seed": {"mode": "import", "phrase": phrase}
        }),
    )
    .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["wallet"]["created"], true);
        let g = docker_state.lock().unwrap();
        assert_eq!(g.written_archives.len(), 1);
        let (_, folder, archive) = &g.written_archives[0];
        assert_eq!(folder, "/run/cashpilot-secret");
        let members = tar::members(archive, false).unwrap();
        let [file] = &members[..] else {
            panic!("{members:?}");
        };
        assert_eq!(file.name, "wallet/hostd.yml");
        assert_eq!(
            (file.mode, file.uid, file.gid),
            (mode_after, 0, 0),
            "{mode:?}"
        );
        assert_eq!(
            String::from_utf8_lossy(tar::data(archive, file).unwrap()),
            format!("{before}recoveryPhrase: {phrase}\n")
        );
        drop(g);
        handle.abort();
    }
}

/// One deploy with a new wallet of an image that Docker describes with `config`, or not at all with
/// `fault`. `None`: it is done and the wallet is in its file. Otherwise the refusal, and then
/// nothing was written and there is no container.
async fn new_wallet(config: Option<Value>, fault: Option<u16>) -> Option<(StatusCode, Value)> {
    const IMAGE: &str = "ghcr.io/siafoundation/hostd:2.12.2@sha256:afcc8d5dfd9b168d8d00e8118857d1fcfb9b283ece7081a3cca3ddf239d51722";
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    {
        let mut g = docker_state.lock().unwrap();
        let image = g.images.get_mut(IMAGE).unwrap().as_object_mut().unwrap();
        image.remove("Config");
        if let Some(config) = config {
            image.insert("Config".to_owned(), config);
        }
        if let Some(code) = fault {
            g.faults
                .insert("inspect_image".into(), (code, "no answer".into()));
        }
    }
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/sia-hostd/deploy-checked",
        json!({
            "image": IMAGE,
            "volumes": {"sia-hostd-data": {"bind": "/data", "mode": "rw"}},
            "env": {},
            "wallet_seed": {"mode": "import", "phrase": format!("{}about", "abandon ".repeat(11))}
        }),
    )
    .await;
    let g = docker_state.lock().unwrap();
    let there = (
        !g.written_archives.is_empty(),
        g.find_id("cashpilot-sia-hostd").is_some(),
    );
    let done = status == StatusCode::OK;
    assert_eq!(there, (done, done), "{body}");
    drop(g);
    handle.abort();
    (!done).then_some((status, body))
}

/// The container of the worker runs as the user of its image. Only root can read the file with a
/// new wallet.
#[tokio::test]
async fn only_a_node_that_runs_as_root_gets_a_new_wallet() {
    for user in ["root", "0", "0:0", "0:1000", ""] {
        assert_eq!(new_wallet(Some(json!({"User": user})), None).await, None);
    }
    // Docker 29 leaves the name out when it is empty.
    assert_eq!(new_wallet(Some(json!({})), None).await, None);
    for user in ["1000", "1000:1000", "hostd"] {
        let (status, body) = new_wallet(Some(json!({"User": user})), None).await.unwrap();
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["detail"]["error"], "wallet_write");
        assert!(
            body.to_string().contains(cashpilot_wallet_seed::NOT_ROOT),
            "{body}"
        );
    }
}

#[tokio::test]
async fn an_image_that_cannot_be_read_gets_no_new_wallet() {
    // Docker answers without the part that names the user, or with a user that is no text.
    for config in [None, Some(Value::Null), Some(json!({"User": 0}))] {
        let (_, body) = new_wallet(config, None).await.unwrap();
        assert!(
            body.to_string().contains(cashpilot_wallet_seed::NOT_ROOT),
            "{body}"
        );
    }
    // The image is not there, or Docker does not answer: the deploy stops before that.
    for code in [404, 500] {
        let (_, body) = new_wallet(Some(json!({})), Some(code)).await.unwrap();
        let text = body.to_string();
        assert!(text.contains("is not available on this worker"), "{body}");
        assert!(!text.contains(cashpilot_wallet_seed::NOT_ROOT), "{body}");
    }
}

#[tokio::test]
async fn guard_11_stop_timeout_uses_catalog_value_for_storj() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    docker_state.lock().unwrap().add_container(
        "old-storj-to",
        "cashpilot-storj",
        "storj",
        "running",
        json!([]),
    );
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/storj/deploy-checked",
        json!({
            "image": "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb",
            "expected_container": "old-storj-to"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    let g = docker_state.lock().unwrap();
    assert!(
        g.stop_timeouts
            .iter()
            .any(|(id, t)| id == "old-storj-to" && t.as_deref() == Some("300")),
        "expected storj stop timeout 300s, got {:?}",
        g.stop_timeouts
    );
    handle.abort();
}

#[tokio::test]
async fn guard_12_image_update_refuses_to_start_stopped_container() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    docker_state.lock().unwrap().add_container(
        "stopped-hg",
        "cashpilot-honeygain",
        "honeygain",
        "exited",
        json!([]),
    );
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "expected_container": "stopped-hg",
            "settle_seconds": 1,
            "expect_image": "sha256:1111111111111111111111111111111111111111111111111111111111111111"
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "image update on stopped container must refuse 409: {body}"
    );
    let g = docker_state.lock().unwrap();
    assert_eq!(g.containers["stopped-hg"]["State"]["Status"], "exited");
    assert!(g.create_bodies.is_empty());
    handle.abort();
}

#[tokio::test]
async fn unclosed_command_quote_keeps_running_earner_running_for_env_and_file_secrets() {
    for mode in [secret_env::MODE_ENV_VALUE, secret_env::MODE_FILE] {
        let tmp = tempfile::tempdir().unwrap();
        let shim = tmp.path().join("cashpilot-env");
        std::fs::write(&shim, b"\x7fELF-shim").unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "running-hg",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let mut st = Arc::try_unwrap(make_worker_state(docker, tmp.path()))
            .ok()
            .unwrap();
        st.earner_secrets_mode = mode.into();
        st.shim_binary = shim;
        let router = build_worker_router_with_state(Arc::new(st));

        let resp = router
            .clone()
            .oneshot(
                Request::post("/api/containers/honeygain/deploy-checked")
                    .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ACCEPT_LANGUAGE, "es")
                    .body(Body::from(
                        json!({
                            "image": "honeygain/honeygain:latest",
                            "expected_container": "running-hg",
                            "command": "-pass it's",
                            "env": {"HONEYGAIN_PASSWORD": "pw"}
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "mode={mode}");
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            body["detail"]
                .as_str()
                .unwrap_or("")
                .starts_with("Docker rechaz"),
            "expected translated Spanish error for mode={mode}, got: {body}"
        );
        let g = docker_state.lock().unwrap();
        assert_eq!(
            g.containers["running-hg"]["State"]["Status"], "running",
            "running earner must stay running for mode={mode}"
        );
        assert!(
            !g.calls.iter().any(|(_, p)| p.ends_with("/stop")),
            "must refuse before stopping for mode={mode}: {:?}",
            g.calls
        );
        handle.abort();
    }
}

#[tokio::test]
async fn active_or_unreadable_replaced_aside_refuses_before_create() {
    let storj_img = "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb";
    for (label, status_str, restarting, paused) in [
        ("running", "running", false, false),
        ("paused", "paused", false, true),
        ("restarting", "restarting", true, false),
        ("unreadable", "", false, false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "aside-active",
                "cashpilot-storj-replaced",
                "storj",
                status_str,
                json!([
                    {"Type": "volume", "Name": "old_identity", "Destination": "/app/config", "RW": true}
                ]),
            );
            if let Some(c) = g.containers.get_mut("aside-active") {
                c["State"]["Restarting"] = json!(restarting);
                c["State"]["Paused"] = json!(paused);
            }
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"new_identity": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "active/unreadable -replaced ({label}) must refuse 409: {body}"
        );
        let msg = body["detail"].as_str().unwrap_or("");
        assert!(
            msg.contains("cashpilot-storj-replaced") && msg.contains("Stop or remove"),
            "refusal ({label}) must tell owner what to do: {body}"
        );
        assert!(
            docker_state.lock().unwrap().create_bodies.is_empty(),
            "must not create a second container when -replaced is {label}"
        );
        handle.abort();
    }
}

#[tokio::test]
async fn recovery_removes_used_aside_and_failed_removal_never_reuses_volumes() {
    let storj_img = "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb";

    // A. Successful recovery removes our own -replaced AFTER the new container starts,
    //    so removing the service and deploying fresh gets fresh_vol (not old_identity).
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "aside-rec-1",
            "cashpilot-storj-replaced",
            "storj",
            "exited",
            json!([
                {"Type": "volume", "Name": "old_identity", "Destination": "/app/config", "RW": true}
            ]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"fresh_vol": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "recovery deploy: {body}");
        assert_eq!(body["kept_mounts"][0]["kept"], "old_identity");
        {
            let g = docker_state.lock().unwrap();
            assert!(
                !g.containers.contains_key("aside-rec-1"),
                "used -replaced must be removed after recovery succeeds"
            );
            let start_idx = g
                .calls
                .iter()
                .position(|(m, p)| m == "POST" && p.ends_with("/start"))
                .expect("start must happen");
            let del_idx = g
                .calls
                .iter()
                .position(|(m, p)| m == "DELETE" && p.contains("aside-rec-1"))
                .expect("aside removal must happen");
            assert!(
                del_idx > start_idx,
                "aside must only be removed AFTER new container starts"
            );
        }

        // Simulate user removing the service, then deploying fresh.
        docker_state.lock().unwrap().containers.clear();
        let (status2, body2) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"fresh_vol": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status2,
            StatusCode::OK,
            "fresh deploy after remove: {body2}"
        );
        assert!(body2.get("kept_mounts").is_none());
        let created = docker_state
            .lock()
            .unwrap()
            .create_bodies
            .get("cashpilot-storj")
            .cloned()
            .unwrap();
        let binds = created["HostConfig"]["Binds"].as_array().unwrap();
        assert!(
            binds
                .iter()
                .any(|b| b.as_str() == Some("fresh_vol:/app/config:rw")),
            "fresh deploy after remove must use fresh_vol, got {binds:?}"
        );
        handle.abort();
    }

    // B. If removal of -replaced fails after recovery, the deploy still succeeds, logs it,
    //    and a later fresh deploy after removing the service does NOT reuse the old volumes.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "aside-stuck",
                "cashpilot-storj-replaced",
                "storj",
                "exited",
                json!([
                    {"Type": "volume", "Name": "old_identity", "Destination": "/app/config", "RW": true}
                ]),
            );
            g.faults
                .insert("remove_aside".into(), (500, "device busy".into()));
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"fresh_vol": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "recovery with failed aside delete: {body}"
        );
        assert_eq!(body["kept_mounts"][0]["kept"], "old_identity");
        // aside-stuck is still in Docker because DELETE returned 500.
        assert!(
            docker_state
                .lock()
                .unwrap()
                .containers
                .contains_key("aside-stuck")
        );

        // User removes the active container (leaving only aside-stuck), then deploys fresh.
        {
            let mut g = docker_state.lock().unwrap();
            let active_id = g.find_id("cashpilot-storj").unwrap();
            g.containers.remove(&active_id);
        }
        let (status2, body2) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"fresh_vol": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status2,
            StatusCode::OK,
            "fresh deploy after stuck aside: {body2}"
        );
        assert!(
            body2.get("kept_mounts").is_none(),
            "already-recovered stuck -replaced must NOT re-inject old volumes: {body2}"
        );
        let created = docker_state
            .lock()
            .unwrap()
            .create_bodies
            .get("cashpilot-storj")
            .cloned()
            .unwrap();
        let binds = created["HostConfig"]["Binds"].as_array().unwrap();
        assert!(
            binds
                .iter()
                .any(|b| b.as_str() == Some("fresh_vol:/app/config:rw")),
            "expected fresh_vol, got {binds:?}"
        );
        handle.abort();
    }
}

// ---------------------------------------------------------------------------
// 15. Additional fence, recovery, serial, override, shutdown, locale, and GPU checks
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fence_gate_network_errors_on_with_legacy_and_podman() {
    let req = json!({"image": "honeygain/honeygain:latest", "expected_container": "none"});

    // Network list error fails closed before pull.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container("old-p2p", "cashpilot-pawns", "pawns", "running", json!([]));
            g.faults
                .insert("list_networks".into(), (500, "net list failed".into()));
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state_with_isolation(
            docker,
            tmp.path(),
            "auto",
        ));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            req.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "net list err: {body}");
        assert!(docker_state.lock().unwrap().create_bodies.is_empty());
        handle.abort();
    }

    // Network inspect error fails closed before pull.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container("old-p2p", "cashpilot-pawns", "pawns", "running", json!([]));
            g.faults
                .insert("inspect_network".into(), (500, "net read failed".into()));
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state_with_isolation(
            docker,
            tmp.path(),
            "auto",
        ));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            req.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "net inspect err: {body}");
        assert!(docker_state.lock().unwrap().create_bodies.is_empty());
        handle.abort();
    }

    // CASHPILOT_ISOLATION=on refuses even when an old unfenced earner exists.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "old-p2p",
            "cashpilot-pawns",
            "pawns",
            "running",
            json!([]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state_with_isolation(
            docker,
            tmp.path(),
            "on",
        ));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            req.clone(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "isolation=on with legacy earner: {body}"
        );
        assert!(docker_state.lock().unwrap().create_bodies.is_empty());
        handle.abort();
    }

    // Podman with CASHPILOT_ISOLATION=on refuses; Podman with auto allows.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().version_info = json!({
            "Platform": {"Name": "Podman Engine"},
            "Components": [{"Name": "Podman Engine", "Version": "5.0.0"}]
        });
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router_on = build_worker_router_with_state(make_worker_state_with_isolation(
            docker.clone(),
            tmp.path(),
            "on",
        ));
        let (status, body) = post_deploy(
            &router_on,
            "/api/containers/honeygain/deploy-checked",
            req.clone(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "podman+on must refuse: {body}"
        );
        assert!(body["detail"].as_str().unwrap_or("").contains("Podman"));

        let router_auto = build_worker_router_with_state(make_worker_state_with_isolation(
            docker,
            tmp.path(),
            "auto",
        ));
        let (status2, body2) = post_deploy(
            &router_auto,
            "/api/containers/honeygain/deploy-checked",
            req,
        )
        .await;
        assert_eq!(
            status2,
            StatusCode::OK,
            "podman+auto should deploy: {body2}"
        );
        handle.abort();
    }
}

#[tokio::test]
async fn recovery_and_ownership_copy_proxy_unmanaged_moved_and_critical_checks() {
    let storj_img = "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb";

    // Container of same service but another copy (instance 2) refused on replace of copy 1.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "copy-2",
                "cashpilot-honeygain",
                "honeygain",
                "running",
                json!([]),
            );
            if let Some(c) = g.containers.get_mut("copy-2") {
                c["Config"]["Labels"]["cashpilot.instance"] = json!("2");
                c["Labels"]["cashpilot.instance"] = json!("2");
            }
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            json!({
                "image": "honeygain/honeygain:latest",
                "expected_container": "copy-2",
                "instance": 1
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "other copy must be refused 409: {body}"
        );
        assert!(
            !docker_state
                .lock()
                .unwrap()
                .calls
                .iter()
                .any(|(_, p)| p.ends_with("/stop"))
        );
        handle.abort();
    }

    // Other copy, proxied copy, and unmanaged -replaced are never recovered.
    for (case, mutate) in [
        ("other_copy", "instance"),
        ("proxied_copy", "proxy"),
        ("unmanaged", "unmanaged"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "aside-skip",
                "cashpilot-storj-replaced",
                "storj",
                "exited",
                json!([
                    {"Type": "volume", "Name": "other_vol", "Destination": "/app/config", "RW": true}
                ]),
            );
            if let Some(c) = g.containers.get_mut("aside-skip") {
                match mutate {
                    "instance" => {
                        c["Config"]["Labels"]["cashpilot.instance"] = json!("2");
                        c["Labels"]["cashpilot.instance"] = json!("2");
                    }
                    "proxy" => {
                        c["Config"]["Labels"]["cashpilot.proxy"] = json!("7");
                        c["Labels"]["cashpilot.proxy"] = json!("7");
                    }
                    "unmanaged" => {
                        c["Config"]["Labels"]
                            .as_object_mut()
                            .unwrap()
                            .remove("cashpilot.managed");
                        c["Labels"]
                            .as_object_mut()
                            .unwrap()
                            .remove("cashpilot.managed");
                    }
                    _ => {}
                }
            }
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"fresh_vol": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "case={case}: {body}");
        assert!(
            body.get("kept_mounts").is_none(),
            "case={case} must not recover aside: {body}"
        );
        let created = docker_state
            .lock()
            .unwrap()
            .create_bodies
            .get("cashpilot-storj")
            .cloned()
            .unwrap();
        let binds = created["HostConfig"]["Binds"].as_array().unwrap();
        assert!(
            binds
                .iter()
                .any(|b| b.as_str() == Some("fresh_vol:/app/config:rw")),
            "case={case} expected fresh_vol, got {binds:?}"
        );
        handle.abort();
    }

    // moved_mounts honored during crash recovery.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "aside-mv",
            "cashpilot-storj-replaced",
            "storj",
            "exited",
            json!([
                {"Type": "volume", "Name": "old_storj", "Destination": "/app/config", "RW": true}
            ]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "moved_mounts": ["/app/config"],
                "volumes": {"moved_storj": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "moved recovery: {body}");
        assert!(
            body.get("kept_mounts").is_none(),
            "moved_mounts must not report kept"
        );
        let created = docker_state
            .lock()
            .unwrap()
            .create_bodies
            .get("cashpilot-storj")
            .cloned()
            .unwrap();
        let binds = created["HostConfig"]["Binds"].as_array().unwrap();
        assert!(
            binds
                .iter()
                .any(|b| b.as_str() == Some("moved_storj:/app/config:rw"))
        );
        handle.abort();
    }

    // Critical-mount check runs on volumes recovered from -replaced.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "live-sia",
                "cashpilot-sia-hostd",
                "sia-hostd",
                "running",
                json!([
                    {"Type": "volume", "Name": "sia_wallet_vol", "Destination": "/data", "RW": true}
                ]),
            );
            g.add_container(
                "aside-storj-crit",
                "cashpilot-storj-replaced",
                "storj",
                "exited",
                json!([
                    {"Type": "volume", "Name": "sia_wallet_vol", "Destination": "/app/config", "RW": true}
                ]),
            );
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"storj_ok": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "critical mount on recovery must refuse 403: {body}"
        );
        assert_eq!(body["detail"]["error"], "critical_volume_mount");
        handle.abort();
    }
}

#[tokio::test]
async fn serial_override_shutdown_locale_gpu_and_trailing_slash_checks() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let state = make_worker_state(docker.clone(), tmp.path());
    let onocoy_img = state
        .catalog
        .get("onocoy")
        .unwrap()
        .data()
        .pointer("/docker/image")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    let router = build_worker_router_with_state(state.clone());

    // Serial device remapped to different path inside container refused 403.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/onocoy/deploy-checked",
        json!({
            "image": onocoy_img,
            "env": {"SERIAL_DEVICE": "/dev/ttyUSB0"},
            "devices": ["/dev/ttyUSB0:/dev/ttyUSB1:rw"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "remap must be 403: {body}");

    // Two serial devices hits the >1 serial guard directly (names the extra device, not SERIAL_DEVICE).
    let (status, body) = post_deploy(
        &router,
        "/api/containers/onocoy/deploy-checked",
        json!({
            "image": onocoy_img,
            "env": {"SERIAL_DEVICE": "/dev/ttyUSB0"},
            "devices": ["/dev/ttyUSB0:/dev/ttyUSB0:rw", "/dev/ttyACM0:/dev/ttyACM0:rw"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "two serial devices: {body}");
    assert_eq!(
        body["detail"], "Blocked devices: /dev/ttyUSB0:/dev/ttyUSB0:rw",
        "must hit the >1 serial device guard directly: {body}"
    );

    // Non-serial service with matching SERIAL_DEVICE still refused 403.
    let (status, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy-checked",
        json!({
            "image": "honeygain/honeygain:latest",
            "env": {"SERIAL_DEVICE": "/dev/ttyUSB0"},
            "devices": ["/dev/ttyUSB0:/dev/ttyUSB0:rw"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "non-serial service: {body}");

    // Empty runtime in CASHPILOT_CONTAINER_RUNTIME_OVERRIDES refused 409.
    {
        let mut st = Arc::try_unwrap(make_worker_state(docker.clone(), tmp.path()))
            .ok()
            .unwrap();
        st.container_runtime_overrides_raw = "honeygain=".into();
        let r = build_worker_router_with_state(Arc::new(st));
        let (status, body) = post_deploy(
            &r,
            "/api/containers/honeygain/deploy-checked",
            json!({"image": "honeygain/honeygain:latest"}),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "empty runtime override: {body}"
        );
    }

    // Deploy registered as cleanup task AND is_shutting_down() aborts before stopping old container.
    {
        let ds2 = Arc::new(Mutex::new(FakeDockerState::new()));
        ds2.lock().unwrap().start_delay = Some(Duration::from_millis(120));
        let (d2, h2) = spawn_fake_docker(ds2).await;
        let st2 = make_worker_state(d2, tmp.path());
        let r2 = build_worker_router_with_state(st2.clone());
        let deploy_fut = tokio::spawn(async move {
            post_deploy(
                &r2,
                "/api/containers/honeygain/deploy-checked",
                json!({"image": "honeygain/honeygain:latest"}),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        let in_flight = st2.drain_cleanup_tasks(Duration::from_millis(10)).await;
        assert!(
            in_flight.iter().any(|s| s == "deploy:honeygain"),
            "in-flight deploy must be registered as a cleanup task: {in_flight:?}"
        );
        let stuck = st2.drain_cleanup_tasks(Duration::from_secs(2)).await;
        assert!(
            stuck.is_empty(),
            "deploy task must finish cleanly during drain: {stuck:?}"
        );
        let (st_code, _) = deploy_fut.await.unwrap();
        assert_eq!(st_code, StatusCode::OK);
        h2.abort();

        let ds3 = Arc::new(Mutex::new(FakeDockerState::new()));
        ds3.lock().unwrap().add_container(
            "run-sd",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
        let (d3, h3) = spawn_fake_docker(ds3.clone()).await;
        let st3 = make_worker_state(d3, tmp.path());
        st3.request_shutdown();
        let r3 = build_worker_router_with_state(st3);
        let (status, body) = post_deploy(
            &r3,
            "/api/containers/honeygain/deploy-checked",
            json!({"image": "honeygain/honeygain:latest", "expected_container": "run-sd"}),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "shutdown before stop: {body}"
        );
        assert!(
            !ds3.lock()
                .unwrap()
                .calls
                .iter()
                .any(|(_, p)| p.ends_with("/stop"))
        );
        h3.abort();
    }

    // Backup task propagates Accept-Language (Spanish) and last cp-lang cookie wins.
    {
        let resp = router
            .clone()
            .oneshot(
                Request::post("/api/containers/storj/backup")
                    .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ACCEPT_LANGUAGE, "es")
                    .body(Body::from(
                        json!({"passphrase": "test-passphrase-1234"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_ne!(
            body["detail"], "Container for storj not found",
            "backup must translate error in Spanish: {body}"
        );

        let mut hdrs = axum::http::HeaderMap::new();
        hdrs.insert(header::COOKIE, "cp-lang=fr; cp-lang=es".parse().unwrap());
        assert_eq!(cashpilot_worker::i18n::resolve_from_headers(&hdrs), "es");
    }

    // Unraid GPU proxy policy text when worker container has no compose project label.
    {
        let gpu_pin = state
            .catalog
            .get("kryptex-ergo")
            .unwrap()
            .data()
            .pointer("/docker/image")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        let ds_u = Arc::new(Mutex::new(FakeDockerState::new()));
        ds_u.lock().unwrap().add_container(
            "worker-self-unraid",
            "unraid-worker-host",
            "worker",
            "running",
            json!([]),
        );
        let (d_u, h_u) = spawn_fake_docker(ds_u).await;
        let mut st_u = Arc::try_unwrap(make_worker_state(d_u, tmp.path()))
            .ok()
            .unwrap();
        st_u.docker_proxied = true;
        st_u.hostname = "unraid-worker-host".into();
        st_u.proxy_digest_path = tmp.path().join("missing-digest-unraid");
        let r_u = build_worker_router_with_state(Arc::new(st_u));
        let (status, body) = post_deploy(
            &r_u,
            "/api/containers/kryptex-ergo/deploy-checked",
            json!({"image": gpu_pin}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "Unraid GPU policy: {body}");
        assert!(
            body["detail"]
                .as_str()
                .unwrap_or("")
                .contains("unraid-community-applications"),
            "expected Unraid proxy policy fix text: {body}"
        );
        h_u.abort();
    }

    // WSL2 host_gpus_with_osrelease returns inconclusive with exact 3.x reason on Linux.
    {
        let wsl_file = tmp.path().join("osrelease-wsl-check");
        std::fs::write(&wsl_file, "5.15.146.1-microsoft-standard-WSL2\n").unwrap();
        let gpus = cashpilot_worker::gpu::host_gpus_with_osrelease(
            tmp.path(),
            "unix:///var/run/docker.sock",
            &wsl_file,
        );
        assert!(!gpus.conclusive);
        if cfg!(target_os = "linux") {
            assert_eq!(
                gpus.reason.as_deref(),
                Some("this is WSL, where a GPU is not on the PCI bus CashPilotClub reads")
            );
        }
    }

    // Trailing slash difference on bind mount is NOT reported as a kept_mounts change.
    {
        let ds_t = Arc::new(Mutex::new(FakeDockerState::new()));
        let storj_img = "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb";
        ds_t.lock().unwrap().add_container(
            "old-storj-slash",
            "cashpilot-storj",
            "storj",
            "running",
            json!([
                {"Type": "bind", "Source": "/mnt/user/storj", "Destination": "/app/config", "RW": true}
            ]),
        );
        let (d_t, h_t) = spawn_fake_docker(ds_t).await;
        let mut st_t = Arc::try_unwrap(make_worker_state(d_t, tmp.path()))
            .ok()
            .unwrap();
        st_t.allowed_volume_roots_env = "/mnt/user/storj".into();
        let r_t = build_worker_router_with_state(Arc::new(st_t));
        let (status, body) = post_deploy(
            &r_t,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "old-storj-slash",
                "volumes": {"/mnt/user/storj/": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "trailing slash bind redeploy: {body}"
        );
        assert!(
            body.get("kept_mounts").is_none(),
            "trailing slash alone must not report kept_mounts: {body}"
        );
        h_t.abort();
    }

    handle.abort();
}

#[tokio::test]
async fn recovered_asides_mark_lifecycle_active_refusal_concurrency_and_nits() {
    let storj_img = "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb";

    // 1. Normal replace where removal returns 500 -> service removed -> fresh deploy gets fresh_vol,
    //    and a normal replace where removal succeeds leaves .recovered_asides empty.
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        {
            let mut g = docker_state.lock().unwrap();
            g.add_container(
                "old-storj-norm",
                "cashpilot-storj",
                "storj",
                "running",
                json!([
                    {"Type": "volume", "Name": "old_identity", "Destination": "/app/config", "RW": true}
                ]),
            );
            g.faults.insert(
                "remove_aside".into(),
                (500, "busy on normal replace".into()),
            );
        }
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "old-storj-norm",
                "volumes": {"old_identity": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "normal replace with 500 rm: {body}");
        let mark_text = std::fs::read_to_string(tmp.path().join(".recovered_asides")).unwrap();
        assert!(
            mark_text.lines().any(|l| l.trim() == "old-storj-norm"),
            "failed removal must keep id in .recovered_asides: {mark_text:?}"
        );

        // User removes the active container (leaving old-storj-norm as -replaced), then deploys fresh.
        {
            let mut g = docker_state.lock().unwrap();
            let active = g.find_id("cashpilot-storj").unwrap();
            g.containers.remove(&active);
        }
        let (status2, body2) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"fresh_vol": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status2,
            StatusCode::OK,
            "fresh deploy after normal replace 500: {body2}"
        );
        assert!(
            body2.get("kept_mounts").is_none(),
            "must NOT take old_identity after normal replace removal failure: {body2}"
        );
        let created = docker_state
            .lock()
            .unwrap()
            .create_bodies
            .get("cashpilot-storj")
            .cloned()
            .unwrap();
        let binds = created["HostConfig"]["Binds"].as_array().unwrap();
        assert!(
            binds
                .iter()
                .any(|b| b.as_str() == Some("fresh_vol:/app/config:rw")),
            "expected fresh_vol, got {binds:?}"
        );

        // Now do a clean replace whose removal succeeds: .recovered_asides must not retain the new old id.
        let cur_id = docker_state
            .lock()
            .unwrap()
            .find_id("cashpilot-storj")
            .unwrap();
        let (status3, body3) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": cur_id,
                "volumes": {"fresh_vol": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(status3, StatusCode::OK, "good replace: {body3}");
        let mark_after = std::fs::read_to_string(tmp.path().join(".recovered_asides")).unwrap();
        assert!(
            !mark_after.lines().any(|l| l.trim() == cur_id),
            "good removal must remove id from .recovered_asides: {mark_after:?}"
        );
        handle.abort();
    }

    // 2. Clean recovery leaves .recovered_asides empty (no leftover id).
    {
        let tmp = tempfile::tempdir().unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "aside-clean-rm",
            "cashpilot-storj-replaced",
            "storj",
            "exited",
            json!([
                {"Type": "volume", "Name": "old_identity", "Destination": "/app/config", "RW": true}
            ]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"fresh_vol": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "clean recovery: {body}");
        let mark_text =
            std::fs::read_to_string(tmp.path().join(".recovered_asides")).unwrap_or_default();
        assert!(
            mark_text.trim().is_empty(),
            "good recovery removal must leave .recovered_asides empty: {mark_text:?}"
        );
        handle.abort();
    }

    // 3. Simulated kill between start and removal (mark already on disk) -> fresh deploy gets fresh_vol.
    {
        let tmp = tempfile::tempdir().unwrap();
        deploy::mark_aside_recovered(tmp.path(), "aside-killed-mid-rm").unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "aside-killed-mid-rm",
            "cashpilot-storj-replaced",
            "storj",
            "exited",
            json!([
                {"Type": "volume", "Name": "old_identity", "Destination": "/app/config", "RW": true}
            ]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/storj/deploy-checked",
            json!({
                "image": storj_img,
                "expected_container": "none",
                "volumes": {"fresh_vol": {"bind": "/app/config", "mode": "rw"}}
            }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "after kill between start and rm: {body}"
        );
        assert!(body.get("kept_mounts").is_none());
        handle.abort();
    }

    // 4. Marked -replaced that is later started (running) STILL refuses 409 (translated in Spanish)
    //    so two containers on old_identity can never run together.
    {
        let tmp = tempfile::tempdir().unwrap();
        deploy::mark_aside_recovered(tmp.path(), "aside-marked-running").unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "aside-marked-running",
            "cashpilot-storj-replaced",
            "storj",
            "running",
            json!([
                {"Type": "volume", "Name": "old_identity", "Destination": "/app/config", "RW": true}
            ]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
        let resp = router
            .clone()
            .oneshot(
                Request::post("/api/containers/storj/deploy-checked")
                    .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ACCEPT_LANGUAGE, "es")
                    .body(Body::from(
                        json!({
                            "image": storj_img,
                            "expected_container": "none",
                            "volumes": {"old_identity": {"bind": "/app/config", "mode": "rw"}}
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            body["detail"]
                .as_str()
                .unwrap_or("")
                .contains("no se despleg"),
            "expected translated Spanish 409 for active marked -replaced: {body}"
        );
        assert!(docker_state.lock().unwrap().create_bodies.is_empty());
        handle.abort();
    }

    // 5. Concurrent mark writes from multiple threads lose zero IDs, and unwritable path does not fail deploy.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut handles = Vec::new();
        for i in 0..8 {
            let dir = tmp.path().to_path_buf();
            handles.push(std::thread::spawn(move || {
                deploy::mark_aside_recovered(&dir, &format!("cid-concurrent-{i}")).unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let raw = std::fs::read_to_string(tmp.path().join(".recovered_asides")).unwrap();
        for i in 0..8 {
            assert!(
                raw.lines()
                    .any(|l| l.trim() == format!("cid-concurrent-{i}")),
                "lost concurrent id cid-concurrent-{i} in {raw:?}"
            );
        }

        // Unwritable .recovered_asides (directory at file path) logs warning without failing deploy.
        let tmp_ro = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp_ro.path().join(".recovered_asides")).unwrap();
        let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
        docker_state.lock().unwrap().add_container(
            "old-hg-ro-mark",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
        let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
        let router = build_worker_router_with_state(make_worker_state(docker, tmp_ro.path()));
        let (status, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy-checked",
            json!({"image": "honeygain/honeygain:latest", "expected_container": "old-hg-ro-mark"}),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "unwritable mark must not fail deploy: {body}"
        );
        handle.abort();
    }

    // 6. Shutdown timeout message for deploy tasks does not say backup cleanup / PAUSED,
    //    and Unraid proxy policy fallback inspects `cashpilot-worker` when hostname misses.
    {
        let msg = cashpilot_worker::state::format_shutdown_timeout(
            "deploy:honeygain",
            Duration::from_secs(120),
        );
        assert!(
            msg.contains("waiting for deploy:honeygain to finish"),
            "{msg}"
        );
        assert!(
            !msg.contains("PAUSED") && !msg.contains("backup cleanup"),
            "{msg}"
        );

        let tmp = tempfile::tempdir().unwrap();
        let ds_u = Arc::new(Mutex::new(FakeDockerState::new()));
        ds_u.lock().unwrap().add_container(
            "worker-by-name",
            "cashpilot-worker",
            "worker",
            "running",
            json!([]),
        );
        let (d_u, h_u) = spawn_fake_docker(ds_u).await;
        let mut st_u = Arc::try_unwrap(make_worker_state(d_u, tmp.path()))
            .ok()
            .unwrap();
        let gpu_pin = st_u
            .catalog
            .get("kryptex-ergo")
            .unwrap()
            .data()
            .pointer("/docker/image")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();
        st_u.docker_proxied = true;
        st_u.hostname = "custom-unraid-hostname-not-in-docker".into();
        st_u.proxy_digest_path = tmp.path().join("missing-digest-unraid-2");
        let r_u = build_worker_router_with_state(Arc::new(st_u));
        let (status, body) = post_deploy(
            &r_u,
            "/api/containers/kryptex-ergo/deploy-checked",
            json!({"image": gpu_pin}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "Unraid fallback: {body}");
        assert!(
            body["detail"]
                .as_str()
                .unwrap_or("")
                .contains("unraid-community-applications"),
            "Unraid fallback to cashpilot-worker failed: {body}"
        );
        h_u.abort();
    }

    // 7. Translated 503 on shutdown before stop (Accept-Language: es).
    {
        let tmp = tempfile::tempdir().unwrap();
        let ds = Arc::new(Mutex::new(FakeDockerState::new()));
        ds.lock().unwrap().add_container(
            "run-es-sd",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
        let (d, h) = spawn_fake_docker(ds).await;
        let st = make_worker_state(d, tmp.path());
        st.request_shutdown();
        let r = build_worker_router_with_state(st);
        let resp = r
            .oneshot(
                Request::post("/api/containers/honeygain/deploy-checked")
                    .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ACCEPT_LANGUAGE, "es")
                    .body(Body::from(
                        json!({"image": "honeygain/honeygain:latest", "expected_container": "run-es-sd"})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            body["detail"]
                .as_str()
                .unwrap_or("")
                .contains("no se despleg"),
            "expected translated Spanish 503 on shutdown: {body}"
        );
        h.abort();
    }
}

#[tokio::test]
async fn unreadable_recovered_asides_refuses_mount_recovery() {
    let storj_img = "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb";
    let tmp = tempfile::tempdir().unwrap();
    // Directory at .recovered_asides causes read_to_string to fail with a non-NotFound error.
    std::fs::create_dir(tmp.path().join(".recovered_asides")).unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    docker_state.lock().unwrap().add_container(
        "aside-unreadable-journal",
        "cashpilot-storj-replaced",
        "storj",
        "exited",
        json!([
            {"Type": "volume", "Name": "old_identity", "Destination": "/app/config", "RW": true}
        ]),
    );
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/storj/deploy-checked",
        json!({
            "image": storj_img,
            "expected_container": "none",
            "volumes": {"fresh_vol": {"bind": "/app/config", "mode": "rw"}}
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "unreadable .recovered_asides must refuse mount recovery: {body}"
    );
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or("")
            .contains(".recovered_asides"),
        "refusal must explain .recovered_asides failure: {body}"
    );
    assert!(
        docker_state.lock().unwrap().create_bodies.is_empty(),
        "must not create a container when recovery journal cannot be read"
    );
    handle.abort();
}

#[tokio::test]
async fn failed_recovered_asides_write_and_removal_blocks_mount_reuse() {
    let storj_img = "storjlabs/storagenode:latest@sha256:c7ac8eaae9f072f0f32b77d1437968191ed277b7095d33211a72e1ca598f04bb";
    let tmp = tempfile::tempdir().unwrap();
    // Directory at .recovered_asides makes mark_aside_recovered fail while Docker removal also fails.
    std::fs::create_dir(tmp.path().join(".recovered_asides")).unwrap();
    let docker_state = Arc::new(Mutex::new(FakeDockerState::new()));
    {
        let mut g = docker_state.lock().unwrap();
        g.add_container(
            "old-storj-unpersisted",
            "cashpilot-storj",
            "storj",
            "running",
            json!([
                {"Type": "volume", "Name": "old_identity", "Destination": "/app/config", "RW": true}
            ]),
        );
        g.faults
            .insert("remove_aside".into(), (500, "rm failed".into()));
    }
    let (docker, handle) = spawn_fake_docker(docker_state.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(docker, tmp.path()));
    let (status, body) = post_deploy(
        &router,
        "/api/containers/storj/deploy-checked",
        json!({
            "image": storj_img,
            "expected_container": "old-storj-unpersisted",
            "volumes": {"old_identity": {"bind": "/app/config", "mode": "rw"}}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "replacement itself started: {body}");

    // Now the primary is removed and .recovered_asides becomes clean/absent again.
    {
        let mut g = docker_state.lock().unwrap();
        let active = g.find_id("cashpilot-storj").unwrap();
        g.containers.remove(&active);
    }
    std::fs::remove_dir(tmp.path().join(".recovered_asides")).unwrap();

    // A fresh deploy must NOT recover old_identity from the already-consumed aside.
    let (status2, body2) = post_deploy(
        &router,
        "/api/containers/storj/deploy-checked",
        json!({
            "image": storj_img,
            "expected_container": "none",
            "volumes": {"fresh_vol": {"bind": "/app/config", "mode": "rw"}}
        }),
    )
    .await;
    assert_eq!(status2, StatusCode::OK, "fresh deploy: {body2}");
    assert!(
        body2.get("kept_mounts").is_none(),
        "must NOT reuse old_identity after unpersisted consumed-aside write + rm failure: {body2}"
    );
    handle.abort();
}

#[path = "worker_deploy_live/custom_containers.rs"]
mod custom_containers;
#[path = "worker_deploy_live/host_rights.rs"]
mod host_rights;
#[path = "worker_deploy_live/image_update_trial.rs"]
mod image_update_trial;
#[path = "worker_deploy_live/init_image_refused.rs"]
mod init_image_refused;
#[path = "worker_deploy_live/volumes.rs"]
mod volumes;

/// What a program prints is its log, so the test above runs again in a program of its own.
#[test]
fn no_log_line_of_the_worker_holds_the_wallet_phrase() {
    let run = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "wallet_seed_import_and_generate_keep_seed_out_of_container_env",
            "--nocapture",
        ])
        .output()
        .unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(log.contains("1 passed"), "{log}");
    // The refused wallets did reach the log, so it is the right one.
    assert!(log.contains("Deploy of sia-hostd refused"), "{log}");
    assert!(!log.contains("abandon abandon"));
}
