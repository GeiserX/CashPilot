//! Live HTTP + fake-Docker and real-Docker integration tests for
//! `POST /api/containers/{slug}/restore` and unfinished-restore `DELETE /api/containers/{slug}`.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    extract::{Path as AxumPath, Query, State as AxumState},
    http::{Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cashpilot_backup::{ArchiveEntry, SealTarget, seal};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state, guards, restore, step_up,
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tower::ServiceExt;

#[path = "worker_restore_live/unconfirmed_volumes.rs"]
mod unconfirmed_volumes;

const WORKER_KEY: &str = "restore-test-worker-key-0123456789abcdef";
const PASS: &str = "correct horse battery staple";

#[derive(Clone, Default)]
struct FakeDocker {
    inner: Arc<Mutex<FakeDockerInner>>,
    put_barrier: Arc<tokio::sync::Notify>,
    put_entered: Arc<tokio::sync::Notify>,
    vol_create_entered: Arc<tokio::sync::Notify>,
}

#[derive(Default)]
struct FakeDockerInner {
    containers: HashMap<String, Value>,
    volumes: HashMap<String, Value>,
    volume_archives: HashMap<String, Vec<u8>>,
    networks: HashMap<String, Value>,
    calls: Vec<String>,
    fail_list: bool,
    fail_create_volume: bool,
    fail_create_volume_once: HashSet<String>,
    fail_delete_volume_names: HashSet<String>,
    fail_inspect_volume_names: HashSet<String>,
    fail_create_helper: bool,
    fail_delete_container_names: HashSet<String>,
    fail_create_container_504: bool,
    create_container_then_504: bool,
    fail_put_archive: bool,
    fail_start: bool,
    fail_start_names: HashSet<String>,
    real_nets: bool,
    mutate_readback_bytes: bool,
    mutate_readback_mode: bool,
    hold_put_archive: bool,
    created_container_status: Option<String>,
    /// Container name, and which of its inspects by id fails (1 = the first).
    fail_inspect_of: Option<(String, u32)>,
    mark_container_running_on_get_archive: bool,
    check_mark_on_first_volume_create: Option<PathBuf>,
    mark_existed_before_first_volume_create: Option<bool>,
    check_failed_mark_on_container_create: Option<PathBuf>,
    failed_mark_existed_before_container_create: Option<bool>,
    check_failed_mark_on_helper_create: Option<PathBuf>,
    failed_mark_existed_on_helper_create: Option<bool>,
    remove_unfinished_mark_on_put_archive: Option<PathBuf>,
    swap_nonce_on_container_create: Option<(String, String)>,
    swap_nonce_on_helper_create: Option<(String, String)>,
    swap_volume_nonce_after_get: Option<(String, usize, String)>,
    swap_volume_created_at_after_get: Option<(String, usize, String)>,
    volume_get_counts: HashMap<String, usize>,
    #[cfg(unix)]
    make_data_dir_readonly_on_get_archive: Option<PathBuf>,
    fence_read_confirmed: bool,
    /// Requests Docker refuses: the method, a part of the path, the status and the answer.
    refused: Vec<(Method, &'static str, StatusCode, Value)>,
    next_id: usize,
}

impl FakeDocker {
    fn calls(&self) -> Vec<String> {
        self.inner.lock().unwrap().calls.clone()
    }
}

/// Answers the requests in `refused` before the fake Docker sees them.
async fn refuse(
    AxumState(d): AxumState<FakeDocker>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let answer = {
        let st = d.inner.lock().unwrap();
        let (method, path) = (request.method(), request.uri().path());
        st.refused
            .iter()
            .find(|(m, part, _, _)| m == method && path.contains(part))
            .map(|(_, _, status, body)| JsonResp(*status, body.clone()))
    };
    match answer {
        Some(answer) => answer.into_response(),
        None => next.run(request).await,
    }
}

fn encode_tar(entries: &[ArchiveEntry]) -> Vec<u8> {
    // Build a valid tar by using cashpilot_backup::split_archives on a single-mount ustar tar.
    let mut raw = Vec::new();
    for e in entries {
        let mut block = [0u8; 512];
        let name_b = e.name.as_bytes();
        block[..name_b.len().min(100)].copy_from_slice(&name_b[..name_b.len().min(100)]);
        block[100..108].copy_from_slice(format!("{:07o}\0", e.mode).as_bytes());
        block[108..116].copy_from_slice(format!("{:07o}\0", e.uid).as_bytes());
        block[116..124].copy_from_slice(format!("{:07o}\0", e.gid).as_bytes());
        block[124..136].copy_from_slice(format!("{:011o}\0", e.data.len()).as_bytes());
        block[136..148].copy_from_slice(format!("{:011o}\0", e.mtime).as_bytes());
        block[156] = e.kind as u8;
        let link_b = e.linkname.as_bytes();
        block[157..157 + link_b.len().min(100)].copy_from_slice(&link_b[..link_b.len().min(100)]);
        block[257..263].copy_from_slice(b"ustar\0");
        block[263..265].copy_from_slice(b"00");
        block[148..156].copy_from_slice(b"        ");
        let sum: u32 = block.iter().map(|&b| u32::from(b)).sum();
        block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        raw.extend_from_slice(&block);
        raw.extend_from_slice(&e.data);
        let rem = e.data.len() % 512;
        if rem != 0 {
            raw.resize(raw.len() + (512 - rem), 0);
        }
    }
    raw.extend_from_slice(&[0u8; 1024]);
    raw
}

fn make_bundle(slug: &str, folder: &str, file_bytes: &[u8], uid: i64, mode: i64) -> Vec<u8> {
    let tar = encode_tar(&[
        ArchiveEntry {
            name: format!("{folder}/"),
            kind: '5',
            mode: 0o700,
            uid,
            gid: uid,
            mtime: 1_700_000_000,
            linkname: String::new(),
            data: Vec::new(),
        },
        ArchiveEntry {
            name: format!("{folder}/identity.key"),
            kind: '0',
            mode,
            uid,
            gid: uid,
            mtime: 1_700_000_000,
            linkname: String::new(),
            data: file_bytes.to_vec(),
        },
    ]);
    let mut meta = Map::new();
    meta.insert("slug".into(), json!(slug));
    seal(&tar, SealTarget::Passphrase(PASS), meta).unwrap()
}

const PB_VOL: &str = "proxybase-data";
const PB_TARGET: &str = "/home/proxybase/.proxybase";
const PB_FOLDER: &str = ".proxybase";

fn proxybase_catalog_spec(state: &WorkerState) -> Value {
    let dc = guards::docker_conf(state, "proxybase-xyz").unwrap();
    let image = dc["image"].as_str().unwrap().to_owned();
    let command = dc["command"].as_str().unwrap().to_owned();
    let mut env = Map::new();
    if let Some(vars) = dc["env"].as_array() {
        for v in vars {
            if let Some(k) = v["key"].as_str() {
                env.insert(k.to_owned(), json!("https://api.proxybase.xyz"));
            }
        }
    }
    json!({
        "image": image,
        "command": command,
        "env": env,
        "volumes": {
            PB_VOL: { "bind": PB_TARGET, "mode": "rw" }
        },
        "ports": {},
    })
}

async fn start_fake_docker(docker: FakeDocker) -> String {
    let app = Router::new()
        .route("/_ping", get(|| async { (StatusCode::OK, "OK") }))
        .route(
            "/version",
            get(|| async { JsonResp(StatusCode::OK, json!({"Version": "27.0.0"})) }),
        )
        .route("/images/create", post(|| async { (StatusCode::OK, "{}\n") }))
        .route(
            "/images/{*rest}",
            get(|| async {
                JsonResp(
                    StatusCode::OK,
                    json!({"Id": "sha256:img123", "Config": {"Entrypoint": ["/bin/app"]}}),
                )
            }),
        )
        .route(
            "/networks",
            get(|AxumState(d): AxumState<FakeDocker>| async move {
                let st = d.inner.lock().unwrap();
                let list: Vec<Value> = st.networks.values().cloned().collect();
                JsonResp(StatusCode::OK, Value::Array(list))
            }),
        )
        .route(
            "/networks/create",
            post(
                |AxumState(d): AxumState<FakeDocker>, axum::Json(body): axum::Json<Value>| async move {
                    let mut st = d.inner.lock().unwrap();
                    let name = body["Name"].as_str().unwrap_or("cashpilot-isolated").to_owned();
                    let net = json!({
                        "Name": name,
                        "Id": format!("net-{name}"),
                        "Driver": body.get("Driver").cloned().unwrap_or_else(|| json!("bridge")),
                        "Labels": body.get("Labels").cloned().unwrap_or_else(|| json!({})),
                        "Options": body.get("Options").cloned().unwrap_or_else(|| json!({})),
                        "IPAM": {
                            "Config": [{
                                "Subnet": "172.30.0.0/24",
                                "Gateway": "172.30.0.1"
                            }]
                        }
                    });
                    st.networks.insert(name.clone(), net);
                    JsonResp(StatusCode::CREATED, json!({"Id": format!("net-{name}")}))
                },
            ),
        )
        .route(
            "/networks/{name}",
            get(
                |AxumState(d): AxumState<FakeDocker>, AxumPath(name): AxumPath<String>| async move {
                    let st = d.inner.lock().unwrap();
                    let found = st
                        .networks
                        .get(&name)
                        .or_else(|| {
                            st.networks.values().find(|v| {
                                v.get("Id").and_then(Value::as_str) == Some(name.as_str())
                            })
                        })
                        .cloned();
                    match found {
                        Some(v) => JsonResp(StatusCode::OK, v),
                        None => JsonResp(StatusCode::NOT_FOUND, json!({"message": "not found"})),
                    }
                },
            ),
        )
        .route(
            "/containers/json",
            get(
                |AxumState(d): AxumState<FakeDocker>,
                 Query(q): Query<HashMap<String, String>>| async move {
                    let mut st = d.inner.lock().unwrap();
                    st.calls.push("GET /containers/json".into());
                    if st.fail_list {
                        return JsonResp(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            json!({"message": "daemon list error"}),
                        );
                    }
                    let label_filter: Vec<String> = q
                        .get("filters")
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .and_then(|v| v.get("label").and_then(Value::as_array).cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                        .collect();
                    let list: Vec<Value> = st
                        .containers
                        .values()
                        .filter(|c| {
                            let labels = c
                                .pointer("/Config/Labels")
                                .and_then(Value::as_object);
                            label_filter.iter().all(|f| {
                                if let Some((k, v)) = f.split_once('=') {
                                    labels
                                        .and_then(|m| m.get(k))
                                        .and_then(Value::as_str)
                                        == Some(v)
                                } else {
                                    labels.is_some_and(|m| m.contains_key(f))
                                }
                            })
                        })
                        .map(|c| {
                            json!({
                                "Id": c["Id"],
                                "Names": [format!("/{}", c["Name"].as_str().unwrap_or("").trim_start_matches('/'))],
                                "Image": c["Image"],
                                "State": c["State"]["Status"],
                                "Labels": c["Config"]["Labels"],
                                "HostConfig": c["HostConfig"],
                                "NetworkSettings": c["NetworkSettings"],
                            })
                        })
                        .collect();
                    JsonResp(StatusCode::OK, Value::Array(list))
                },
            ),
        )
        .route(
            "/containers/create",
            post(
                |AxumState(d): AxumState<FakeDocker>,
                 Query(q): Query<HashMap<String, String>>,
                 axum::Json(body): axum::Json<Value>| async move {
                    let mut st = d.inner.lock().unwrap();
                    let name = q.get("name").cloned().unwrap_or_else(|| "anon".into());
                    st.calls.push(format!("POST /containers/create?name={name}"));
                    if name.ends_with(".restore") && st.fail_create_helper {
                        return JsonResp(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            json!({"message": "helper create failed"}),
                        );
                    }
                    if !name.ends_with(".restore") {
                        if let Some(ref p) = st.check_failed_mark_on_container_create {
                            st.failed_mark_existed_before_container_create =
                                Some(p.join(".fence_gated_failed").is_file());
                        }
                        if st.fail_create_container_504 {
                            return JsonResp(
                                StatusCode::GATEWAY_TIMEOUT,
                                json!({"message": "gateway timeout"}),
                            );
                        }
                    }
                    if st.containers.values().any(|c| {
                        c["Name"].as_str().unwrap_or("").trim_start_matches('/') == name
                    }) {
                        return JsonResp(
                            StatusCode::CONFLICT,
                            json!({"message": format!("Conflict. The container name \"/{name}\" is already in use")}),
                        );
                    }
                    st.next_id += 1;
                    let id = format!("cid-{:012}", st.next_id);
                    let mut mounts = Vec::new();
                    if let Some(ms) = body.pointer("/HostConfig/Mounts").and_then(Value::as_array) {
                        for m in ms {
                            if m.get("Type").and_then(Value::as_str) == Some("volume") {
                                mounts.push(json!({
                                    "Type": "volume",
                                    "Name": m["Source"],
                                    "Destination": m["Target"],
                                }));
                            }
                        }
                    }
                    if let Some(binds) = body.pointer("/HostConfig/Binds").and_then(Value::as_array)
                    {
                        for b in binds {
                            if let Some(s) = b.as_str() {
                                let parts: Vec<&str> = s.split(':').collect();
                                if parts.len() >= 2 && !parts[0].starts_with('/') {
                                    mounts.push(json!({
                                        "Type": "volume",
                                        "Name": parts[0],
                                        "Destination": parts[1],
                                    }));
                                }
                            }
                        }
                    }
                    let status = if !name.ends_with(".restore") {
                        st.created_container_status
                            .clone()
                            .unwrap_or_else(|| "created".into())
                    } else {
                        "created".into()
                    };
                    let running = status == "running";
                    let net_key = if st.real_nets {
                        body.pointer("/HostConfig/NetworkMode")
                            .and_then(Value::as_str)
                            .unwrap_or("bridge")
                    } else {
                        "bridge"
                    };
                    let container = json!({
                        "Id": id,
                        "Name": format!("/{name}"),
                        "Image": body.get("Image").cloned().unwrap_or_else(|| json!("sha256:img123")),
                        "State": {"Status": status, "Running": running},
                        "Config": {
                            "Image": body.get("Image").cloned().unwrap_or_else(|| json!("sha256:img123")),
                            "Labels": body.get("Labels").cloned().unwrap_or_else(|| json!({})),
                            "Cmd": body.get("Cmd").cloned().unwrap_or(Value::Null),
                        },
                        "HostConfig": body.get("HostConfig").cloned().unwrap_or_else(|| json!({})),
                        "NetworkSettings": {"Networks": {net_key: {"IPAddress": "172.17.0.2"}}},
                        "Mounts": mounts,
                    });
                    st.containers.insert(id.clone(), container);
                    if !name.ends_with(".restore") && st.create_container_then_504 {
                        return JsonResp(
                            StatusCode::GATEWAY_TIMEOUT,
                            json!({"message": "gateway timeout after create"}),
                        );
                    }
                    if !name.ends_with(".restore") {
                        if let Some((vol_name, new_nonce)) =
                            st.swap_nonce_on_container_create.clone()
                            && let Some(v) = st.volumes.get_mut(&vol_name)
                        {
                            v["Labels"]["cashpilot.restore"] = json!(new_nonce);
                        }
                    } else {
                        if let Some(ref p) = st.check_failed_mark_on_helper_create {
                            st.failed_mark_existed_on_helper_create = Some(
                                std::fs::read_to_string(p.join(".fence_gated_failed"))
                                    .map(|t| !t.trim().is_empty())
                                    .unwrap_or(false),
                            );
                        }
                        if let Some((vol_name, new_nonce)) = st.swap_nonce_on_helper_create.clone()
                            && let Some(v) = st.volumes.get_mut(&vol_name)
                        {
                            v["Labels"]["cashpilot.restore"] = json!(new_nonce);
                        }
                    }
                    JsonResp(StatusCode::CREATED, json!({"Id": id}))
                },
            ),
        )
        .route(
            "/containers/{id}/json",
            get(
                |AxumState(d): AxumState<FakeDocker>, AxumPath(id): AxumPath<String>| async move {
                    let mut st = d.inner.lock().unwrap();
                    let name = st
                        .containers
                        .get(&id)
                        .and_then(|c| c["Name"].as_str())
                        .map(|n| n.trim_start_matches('/').to_owned());
                    if let Some((wanted, left)) = st.fail_inspect_of.as_mut()
                        && name.as_deref() == Some(wanted.as_str())
                        && *left > 0
                    {
                        *left -= 1;
                    }
                    if st.fail_inspect_of.as_ref().is_some_and(|(_, left)| *left == 0) {
                        st.fail_inspect_of = None;
                        return JsonResp(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            json!({"message": "inspect failed"}),
                        );
                    }
                    let found = st.containers.get(&id).or_else(|| {
                        st.containers.values().find(|c| {
                            c["Name"].as_str().unwrap_or("").trim_start_matches('/') == id
                        })
                    });
                    match found {
                        Some(c) => JsonResp(StatusCode::OK, c.clone()),
                        None => {
                            JsonResp(StatusCode::NOT_FOUND, json!({"message": "No such container"}))
                        }
                    }
                },
            ),
        )
        .route(
            "/containers/{id}/start",
            post(
                |AxumState(d): AxumState<FakeDocker>, AxumPath(id): AxumPath<String>| async move {
                    let mut st = d.inner.lock().unwrap();
                    st.calls.push(format!("POST /containers/{id}/start"));
                    let cname = st
                        .containers
                        .get(&id)
                        .and_then(|c| c["Name"].as_str())
                        .unwrap_or("")
                        .trim_start_matches('/')
                        .to_owned();
                    if st.fail_start || st.fail_start_names.contains(&cname) {
                        return JsonResp(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            json!({"message": "start failed"}),
                        );
                    }
                    if let Some(c) = st.containers.get_mut(&id) {
                        c["State"] = json!({"Status": "running", "Running": true});
                        JsonResp(StatusCode::NO_CONTENT, Value::Null)
                    } else {
                        JsonResp(StatusCode::NOT_FOUND, json!({"message": "No such container"}))
                    }
                },
            ),
        )
        .route(
            "/containers/{id}/stop",
            post(
                |AxumState(d): AxumState<FakeDocker>, AxumPath(id): AxumPath<String>| async move {
                    let mut st = d.inner.lock().unwrap();
                    st.calls.push(format!("POST /containers/{id}/stop"));
                    if let Some(c) = st.containers.get_mut(&id) {
                        c["State"] = json!({"Status": "exited", "Running": false});
                        JsonResp(StatusCode::NO_CONTENT, Value::Null)
                    } else {
                        JsonResp(StatusCode::NOT_FOUND, json!({"message": "No such container"}))
                    }
                },
            ),
        )
        .route(
            "/containers/{id}/wait",
            post(|| async { JsonResp(StatusCode::OK, json!({"StatusCode": 0})) }),
        )
        .route(
            "/containers/{id}/logs",
            get(
                |AxumState(d): AxumState<FakeDocker>, AxumPath(id): AxumPath<String>| async move {
                    let st = d.inner.lock().unwrap();
                    let cmd = st
                        .containers
                        .get(&id)
                        .and_then(|c| c.pointer("/Config/Cmd"))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let is_read = cmd.iter().any(|v| v.as_str() == Some("read"));
                    let ok = if is_read {
                        st.fence_read_confirmed
                    } else {
                        true
                    };
                    let payload = json!({
                        "ok": ok,
                        "backend": "nftables",
                        "present": ok,
                        "matches": ok,
                        "error": ""
                    })
                    .to_string()
                        + "\n";
                    let pb = payload.as_bytes();
                    let mut frame = Vec::with_capacity(8 + pb.len());
                    frame.extend_from_slice(&[1, 0, 0, 0]);
                    frame.extend_from_slice(&(pb.len() as u32).to_be_bytes());
                    frame.extend_from_slice(pb);
                    (StatusCode::OK, frame).into_response()
                },
            ),
        )
        .route(
            "/containers/{id}",
            delete(
                |AxumState(d): AxumState<FakeDocker>, AxumPath(id): AxumPath<String>| async move {
                    let mut st = d.inner.lock().unwrap();
                    st.calls.push(format!("DELETE /containers/{id}"));
                    let key = if st.containers.contains_key(&id) {
                        Some(id)
                    } else {
                        st.containers
                            .iter()
                            .find(|(_, c)| {
                                c["Name"].as_str().unwrap_or("").trim_start_matches('/') == id
                            })
                            .map(|(k, _)| k.clone())
                    };
                    match key {
                        Some(k) => {
                            let cname = st
                                .containers
                                .get(&k)
                                .and_then(|c| c["Name"].as_str())
                                .unwrap_or("")
                                .trim_start_matches('/')
                                .to_owned();
                            if st.fail_delete_container_names.contains(&cname) {
                                return JsonResp(
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    json!({"message": format!("failed to remove {cname}")}),
                                );
                            }
                            st.containers.remove(&k);
                            JsonResp(StatusCode::NO_CONTENT, Value::Null)
                        }
                        None => {
                            JsonResp(StatusCode::NOT_FOUND, json!({"message": "No such container"}))
                        }
                    }
                },
            ),
        )
        .route(
            "/containers/{id}/archive",
            put(
                |AxumState(d): AxumState<FakeDocker>,
                 AxumPath(id): AxumPath<String>,
                 Query(q): Query<HashMap<String, String>>,
                 body: axum::body::Bytes| async move {
                    let hold = {
                        let mut st = d.inner.lock().unwrap();
                        let path = q.get("path").cloned().unwrap_or_default();
                        st.calls.push(format!("PUT /containers/{id}/archive?path={path}"));
                        st.hold_put_archive
                    };
                    if hold {
                        d.put_entered.notify_one();
                        d.put_barrier.notified().await;
                    }
                    let mut st = d.inner.lock().unwrap();
                    if st.fail_put_archive {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "put_archive failed")
                            .into_response();
                    }
                    let vol = st
                        .containers
                        .get(&id)
                        .and_then(|c| c.get("Mounts"))
                        .and_then(Value::as_array)
                        .and_then(|ms| ms.first())
                        .and_then(|m| m.get("Name"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    if let Some(v) = vol {
                        st.volume_archives.insert(v, body.to_vec());
                    }
                    if let Some(dir) = st.remove_unfinished_mark_on_put_archive.take() {
                        let _ = std::fs::remove_file(dir.join(".restore_unfinished"));
                    }
                    StatusCode::OK.into_response()
                },
            )
            .get(
                |AxumState(d): AxumState<FakeDocker>,
                 AxumPath(id): AxumPath<String>,
                 Query(q): Query<HashMap<String, String>>| async move {
                    let mut st = d.inner.lock().unwrap();
                    let target = q.get("path").cloned().unwrap_or_default();
                    let vol = st
                        .containers
                        .get(&id)
                        .and_then(|c| c.get("Mounts"))
                        .and_then(Value::as_array)
                        .and_then(|ms| {
                            ms.iter().find(|m| {
                                m.get("Destination").and_then(Value::as_str) == Some(target.as_str())
                            })
                        })
                        .and_then(|m| m.get("Name"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    let Some(v) = vol else {
                        return (StatusCode::NOT_FOUND, "no mount").into_response();
                    };
                    let Some(raw) = st.volume_archives.get(&v).cloned() else {
                        return (StatusCode::NOT_FOUND, "empty").into_response();
                    };
                    let folder = target.trim_end_matches('/').rsplit('/').next().unwrap_or("data");
                    let mut entries = cashpilot_backup::read_entries(&raw).unwrap();
                    for e in &mut entries {
                        let rest = e.name.split_once('/').map(|(_, r)| r).unwrap_or("");
                        e.name = if rest.is_empty() {
                            format!("{folder}/")
                        } else {
                            format!("{folder}/{rest}")
                        };
                        if st.mutate_readback_bytes && e.kind == '0' {
                            e.data = b"CORRUPTED".to_vec();
                        }
                        if st.mutate_readback_mode && e.kind == '0' {
                            e.mode = 0o644;
                        }
                    }
                    if st.mark_container_running_on_get_archive
                        && let Some(c) = st.containers.get_mut(&id)
                    {
                        c["State"] = json!({"Status": "running", "Running": true});
                    }
                    #[cfg(unix)]
                    if let Some(dir) = st.make_data_dir_readonly_on_get_archive.take() {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(
                            &dir,
                            std::fs::Permissions::from_mode(0o500),
                        );
                    }
                    let rebuilt = encode_tar(&entries);
                    (StatusCode::OK, rebuilt).into_response()
                },
            ),
        )
        .route(
            "/volumes/create",
            post(
                |AxumState(d): AxumState<FakeDocker>, axum::Json(body): axum::Json<Value>| async move {
                    let mut st = d.inner.lock().unwrap();
                    let name = body["Name"].as_str().unwrap_or("").to_owned();
                    st.calls.push(format!("POST /volumes/create?name={name}"));
                    d.vol_create_entered.notify_waiters();
                    if st.mark_existed_before_first_volume_create.is_none()
                        && let Some(ref p) = st.check_mark_on_first_volume_create
                    {
                        st.mark_existed_before_first_volume_create =
                            Some(p.join(".restore_unfinished").is_file());
                    }
                    if st.fail_create_volume || st.fail_create_volume_once.remove(&name) {
                        return JsonResp(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            json!({"message": "volume create failed"}),
                        );
                    }
                    if let Some(existing) = st.volumes.get(&name) {
                        return JsonResp(StatusCode::CREATED, existing.clone());
                    }
                    let vol = json!({
                        "Name": name,
                        "Labels": body.get("Labels").cloned().unwrap_or_else(|| json!({})),
                        "CreatedAt": "2026-04-01T12:00:00Z",
                    });
                    st.volumes.insert(name, vol.clone());
                    JsonResp(StatusCode::CREATED, vol)
                },
            ),
        )
        .route(
            "/volumes/{name}",
            get(
                |AxumState(d): AxumState<FakeDocker>, AxumPath(name): AxumPath<String>| async move {
                    let mut st = d.inner.lock().unwrap();
                    if st.fail_inspect_volume_names.contains(&name) {
                        return JsonResp(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            json!({"message": format!("cannot read volume {name}")}),
                        );
                    }
                    let count = st.volume_get_counts.entry(name.clone()).or_insert(0);
                    *count += 1;
                    let c = *count;
                    if let Some((ref target_vol, after_n, ref new_nonce)) =
                        st.swap_volume_nonce_after_get.clone()
                        && target_vol == &name
                        && c >= after_n
                        && let Some(v) = st.volumes.get_mut(&name)
                    {
                        v["Labels"]["cashpilot.restore"] = json!(new_nonce);
                    }
                    if let Some((ref target_vol, after_n, ref new_created)) =
                        st.swap_volume_created_at_after_get.clone()
                        && target_vol == &name
                        && c >= after_n
                        && let Some(v) = st.volumes.get_mut(&name)
                    {
                        v["CreatedAt"] = json!(new_created);
                    }
                    match st.volumes.get(&name) {
                        Some(v) => JsonResp(StatusCode::OK, v.clone()),
                        None => JsonResp(StatusCode::NOT_FOUND, json!({"message": "no such volume"})),
                    }
                },
            )
            .delete(
                |AxumState(d): AxumState<FakeDocker>, AxumPath(name): AxumPath<String>| async move {
                    let mut st = d.inner.lock().unwrap();
                    st.calls.push(format!("DELETE /volumes/{name}"));
                    if st.fail_delete_volume_names.contains(&name) {
                        return JsonResp(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            json!({"message": format!("volume {name} in use")}),
                        );
                    }
                    match st.volumes.remove(&name) {
                        Some(_) => JsonResp(StatusCode::NO_CONTENT, Value::Null),
                        None => JsonResp(StatusCode::NOT_FOUND, json!({"message": "no such volume"})),
                    }
                },
            ),
        )
        .layer(axum::middleware::from_fn_with_state(
            docker.clone(),
            refuse,
        ))
        .with_state(docker);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("tcp://{addr}")
}

struct JsonResp(StatusCode, Value);
impl IntoResponse for JsonResp {
    fn into_response(self) -> Response {
        if self.0 == StatusCode::NO_CONTENT {
            return StatusCode::NO_CONTENT.into_response();
        }
        (self.0, axum::Json(self.1)).into_response()
    }
}

async fn make_worker(docker_host: &str, data_dir: &std::path::Path) -> (Arc<WorkerState>, Router) {
    make_worker_with(docker_host, data_dir, |_| {}).await
}

async fn make_worker_with(
    docker_host: &str,
    data_dir: &std::path::Path,
    change: impl FnOnce(&mut WorkerState),
) -> (Arc<WorkerState>, Router) {
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(WORKER_KEY)),
        fleet_key: None,
        key_pending: false,
        worker_name: "test-worker".into(),
        worker_url: "http://127.0.0.1:8081".into(),
    };
    let docker = DockerClient::new(DockerEndpoint::parse(docker_host).unwrap());
    let mut state = WorkerState::new(auth, docker);
    state.docker_host = docker_host.to_owned();
    state.data_dir = data_dir.to_path_buf();
    state.client_id = "worker-test-id".into();
    state.isolation_env = "off".into();
    change(&mut state);
    let state = Arc::new(state);
    let app = build_worker_router_with_state(state.clone());
    (state, app)
}

fn sign_restore(state: &WorkerState, slug: &str, bundle: &[u8], nonce: &str) -> String {
    let digest = hex::encode(Sha256::digest(bundle));
    let target = step_up::restore_target(slug, &state.client_id, &digest);
    step_up::sign(
        WORKER_KEY,
        step_up::ACTION_RESTORE,
        &target,
        300,
        None,
        nonce,
    )
    .unwrap()
}

async fn req(
    app: &Router,
    method: Method,
    path: &str,
    body: Option<Value>,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {WORKER_KEY}"));
    for (k, v) in extra_headers {
        b = b.header(*k, *v);
    }
    let req = match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
    (st, val)
}

#[tokio::test]
async fn good_restore_preserves_bytes_owner_mode_and_clears_marks() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let payload_bytes = b"node-private-key-material-0123456789";
    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, payload_bytes, 1000, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-good-1");

    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["status"], "restored");
    assert_eq!(got["started"], true);
    assert_eq!(got["files"], 1);
    assert_eq!(got["targets"], json!([PB_TARGET]));
    assert_eq!(got["bundle_sha256"], hex::encode(Sha256::digest(&bundle)));
    assert!(got["container_id"].as_str().is_some_and(|s| !s.is_empty()));
    let state_id = got["state_id"].as_str().expect("state_id must be text");
    assert!(!state_id.is_empty());
    assert!(
        !state_id.contains(':') && !state_id.contains(' '),
        "state_id must not contain ':' or spaces: {state_id}"
    );

    // Verify restored bytes, uid, gid and mode in the volume archive.
    let inner = docker.inner.lock().unwrap();
    let written = inner.volume_archives.get(PB_VOL).unwrap();
    let entries = cashpilot_backup::read_entries(written).unwrap();
    let root = entries.iter().find(|e| e.name == "volume/").unwrap();
    assert_eq!(root.mode, 0o700);
    assert_eq!(root.uid, 1000);
    let key = entries
        .iter()
        .find(|e| e.name == "volume/identity.key")
        .unwrap();
    assert_eq!(key.data, payload_bytes);
    assert_eq!(key.mode, 0o600);
    assert_eq!(key.uid, 1000);
    assert_eq!(key.gid, 1000);

    // Helper container removed, .restore_unfinished mark cleared, restart policy is unless-stopped.
    assert!(
        !inner
            .containers
            .values()
            .any(|c| c["Name"].as_str().unwrap_or("").ends_with(".restore"))
    );
    let main_c = inner
        .containers
        .values()
        .find(|c| c["Name"].as_str() == Some("/cashpilot-proxybase-xyz"))
        .expect("main container must exist");
    assert_eq!(
        main_c
            .pointer("/HostConfig/RestartPolicy/Name")
            .and_then(Value::as_str),
        Some("unless-stopped"),
        "non-gated container must keep restart policy unless-stopped: {main_c}"
    );
    assert!(guards::restore_marks_set(&state).unwrap().is_empty());
}

#[tokio::test]
async fn wrong_passphrase_wrong_service_existing_container_existing_volume_and_body_cap() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    // 1. Body over MAX_RESTORE_BODY via Content-Length -> 413 unread.
    let over = (cashpilot_worker::state_backup::MAX_RESTORE_BODY + 1).to_string();
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(json!({})),
        &[("content-length", &over)],
    )
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE, "{got}");
    assert_eq!(
        got["detail"],
        "The restore request is larger than any backup can be"
    );

    // 2. Wrong passphrase -> 400, passphrase never echoed.
    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"secret", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-bad-pw");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!("super-secret-wrong-passphrase");
    body["approval"] = json!(approval);
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{got}");
    assert!(!got.to_string().contains("super-secret-wrong-passphrase"));
    assert_eq!(
        got["detail"],
        "Could not decrypt this bundle. Either the passphrase or key is wrong, or the file has been altered. There is no recovery path — that is the point of the design. Nothing was restored."
    );

    // 3. Bundle for another service -> 400.
    let other_bundle = make_bundle("mysterium", "mysterium-node", b"secret", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &other_bundle, "n-other-svc");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&other_bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{got}");
    assert_eq!(
        got["detail"],
        "This is a backup of 'mysterium', not of proxybase-xyz. Nothing was restored."
    );

    // 4. Existing volume holding another identity -> 409 restored: false.
    docker.inner.lock().unwrap().volumes.insert(
        PB_VOL.into(),
        json!({"Name": PB_VOL, "Labels": {}, "CreatedAt": "2026-01-01T00:00:00Z"}),
    );
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-vol-exists");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["restored"], false);
    assert_eq!(
        got["detail"],
        "Nothing was restored. The volume proxybase-data already exists on this box. A restore never writes into an existing volume: if it holds nothing you need, remove it, then restore."
    );
    docker.inner.lock().unwrap().volumes.remove(PB_VOL);

    // 5. Service already running here -> 409 restored: false.
    docker.inner.lock().unwrap().containers.insert(
        "existing-1".into(),
        json!({
            "Id": "existing-1",
            "Name": "/cashpilot-proxybase-xyz",
            "Image": "img",
            "State": {"Status": "running", "Running": true},
            "Config": {"Labels": {"cashpilot.managed": "true", "cashpilot.service": "proxybase-xyz"}},
            "HostConfig": {},
            "NetworkSettings": {"Networks": {}},
            "Mounts": [],
        }),
    );
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-running");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["restored"], false);
    assert_eq!(
        got["detail"],
        "Nothing was restored. proxybase-xyz already has a container on this box (cashpilot-proxybase-xyz). A restore only creates a new one: back the running one up, remove it from the dashboard and say yes to deleting its data, then restore."
    );
}

#[tokio::test]
async fn manifest_mismatch_leaves_mark_and_helper_and_blocks_every_start_path_across_restart() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().mutate_readback_bytes = true;
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"valid-key", 1000, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-mismatch");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["left"], json!([PB_VOL]));
    assert!(
        got.get("restored").is_none(),
        "left must not carry restored:false: {got}"
    );
    assert!(
        got["detail"]
            .as_str()
            .unwrap()
            .contains("identity.key: different content"),
        "{got}"
    );

    // Mark is on disk and helper container is present.
    assert!(dir.path().join(".restore_unfinished").is_file());
    assert!(
        docker
            .inner
            .lock()
            .unwrap()
            .containers
            .values()
            .any(|c| c["Name"].as_str() == Some("/cashpilot-proxybase-xyz.restore"))
    );

    // Simulate worker restart (new WorkerState reading the same data_dir).
    let (state2, app2) = make_worker(&host, dir.path()).await;
    assert!(
        guards::restore_marks_set(&state2)
            .unwrap()
            .contains("proxybase-xyz")
    );

    // Every start path must refuse: start, restart, deploy, backup, and no-volume DELETE.
    let (st, got) = req(
        &app2,
        Method::POST,
        "/api/containers/proxybase-xyz/start",
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "start: {got}");
    let (st, got) = req(
        &app2,
        Method::POST,
        "/api/containers/proxybase-xyz/restart",
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "restart: {got}");
    let (st, got) = req(
        &app2,
        Method::POST,
        "/api/containers/proxybase-xyz/deploy",
        Some(proxybase_catalog_spec(&state2)),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "deploy: {got}");
    let (st, got) = req(
        &app2,
        Method::POST,
        "/api/containers/proxybase-xyz/backup",
        Some(json!({"passphrase": PASS})),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "backup: {got}");
    let (st, got) = req(
        &app2,
        Method::DELETE,
        "/api/containers/proxybase-xyz",
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "delete without volumes: {got}");
    assert_eq!(got["detail"]["error"], "restore_unfinished");

    // Unreadable mark (directory instead of file) -> 503 on start.
    let dir_bad = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir_bad.path().join(".restore_unfinished")).unwrap();
    let (_, app_bad) = make_worker(&host, dir_bad.path()).await;
    let (st, got) = req(
        &app_bad,
        Method::POST,
        "/api/containers/proxybase-xyz/start",
        None,
        &[],
    )
    .await;
    assert_eq!(
        st,
        StatusCode::SERVICE_UNAVAILABLE,
        "unreadable mark: {got}"
    );
}

#[tokio::test]
async fn owner_or_mode_mismatch_on_readback_undoes_restore() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().mutate_readback_mode = true;
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"valid-key", 1000, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-mode");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["left"], json!([PB_VOL]));
    assert!(
        got["detail"]
            .as_str()
            .unwrap()
            .contains("owner or permissions differ"),
        "{got}"
    );
}

#[tokio::test]
async fn docker_errors_at_each_step_report_restored_false_or_left() {
    for step in ["list", "create_volume", "put_archive", "start"] {
        let docker = FakeDocker::default();
        {
            let mut inner = docker.inner.lock().unwrap();
            match step {
                "list" => inner.fail_list = true,
                "create_volume" => inner.fail_create_volume = true,
                "put_archive" => inner.fail_put_archive = true,
                "start" => inner.fail_start = true,
                _ => {}
            }
        }
        let host = start_fake_docker(docker.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let (state, app) = make_worker(&host, dir.path()).await;
        let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"key", 0, 0o600);
        let approval = sign_restore(&state, "proxybase-xyz", &bundle, &format!("n-err-{step}"));
        let mut body = proxybase_catalog_spec(&state);
        body["bundle_b64"] = json!(STANDARD.encode(&bundle));
        body["passphrase"] = json!(PASS);
        body["approval"] = json!(approval);

        let (st, got) = req(
            &app,
            Method::POST,
            "/api/containers/proxybase-xyz/restore",
            Some(body),
            &[],
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "step {step}: {got}");
        if matches!(step, "list" | "create_volume") {
            assert_eq!(got["restored"], false, "step {step}: {got}");
            assert!(
                guards::restore_marks_set(&state).unwrap().is_empty(),
                "step {step}"
            );
        } else {
            assert_eq!(got["left"], json!([PB_VOL]), "step {step}: {got}");
            assert!(
                guards::restore_marks_set(&state)
                    .unwrap()
                    .contains("proxybase-xyz"),
                "step {step}"
            );
        }
    }
}

#[tokio::test]
async fn concurrent_restores_refuse_second_and_client_disconnect_still_completes() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().hold_put_archive = true;
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"key-disconnect", 0, 0o600);
    let approval1 = sign_restore(&state, "proxybase-xyz", &bundle, "n-conc-1");
    let mut body1 = proxybase_catalog_spec(&state);
    body1["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body1["passphrase"] = json!(PASS);
    body1["approval"] = json!(approval1);

    let app_first = app.clone();
    let first_task = tokio::spawn(async move {
        req(
            &app_first,
            Method::POST,
            "/api/containers/proxybase-xyz/restore",
            Some(body1),
            &[],
        )
        .await
    });

    // Wait until the first restore is mid-write inside put_archive (bounded so failures never hang).
    tokio::time::timeout(Duration::from_secs(60), docker.put_entered.notified())
        .await
        .expect("first restore should reach put_archive");

    // Second restore at the same time -> 409 another restore is running.
    let approval2 = sign_restore(&state, "proxybase-xyz", &bundle, "n-conc-2");
    let mut body2 = proxybase_catalog_spec(&state);
    body2["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body2["passphrase"] = json!(PASS);
    body2["approval"] = json!(approval2);
    let (st2, got2) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body2),
        &[],
    )
    .await;
    assert_eq!(st2, StatusCode::CONFLICT, "{got2}");
    assert_eq!(got2["restored"], false);
    assert!(
        got2["detail"]
            .as_str()
            .unwrap()
            .contains("another restore is running on this box"),
        "{got2}"
    );

    // Abort the first client future (simulating client disconnect mid-write).
    first_task.abort();
    let _ = first_task.await;

    // Release put_archive and drain the detached restore task: it must still finish cleanly.
    docker.put_barrier.notify_one();
    let stuck = state.drain_cleanup_tasks(Duration::from_secs(5)).await;
    assert!(
        stuck.is_empty(),
        "detached restore did not finish: {stuck:?}"
    );
    assert!(guards::restore_marks_set(&state).unwrap().is_empty());
    assert!(
        docker
            .inner
            .lock()
            .unwrap()
            .containers
            .values()
            .any(|c| c["Name"].as_str() == Some("/cashpilot-proxybase-xyz")
                && c["State"]["Status"].as_str() == Some("running")),
        "detached restore should have started the container after client disconnected"
    );
}

#[tokio::test]
async fn unfinished_restore_delete_with_right_nonce_wrong_nonce_and_foreign_volume() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().mutate_readback_bytes = true;
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    // 0. only_if_restore_unfinished when nothing is unfinished -> 409 restore_cleared.
    let (st, got) = req(
        &app,
        Method::DELETE,
        "/api/containers/proxybase-xyz?delete_volumes=true&only_if_restore_unfinished=true",
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["detail"]["error"], "restore_cleared");

    // Create a failed restore leaving mark + helper + volume with nonce.
    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"key", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-del-1");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);
    let (st, _) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // 1. DELETE with delete_volumes=true without allow_delete_critical -> 409 critical_volume with critical_set.
    let (st, got) = req(
        &app,
        Method::DELETE,
        "/api/containers/proxybase-xyz?delete_volumes=true&only_if_restore_unfinished=true",
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["detail"]["error"], "critical_volume");
    let cset = got["detail"]["critical_set"].as_str().unwrap().to_owned();

    // 2. Right nonce + approved critical_set -> deletes helper + volume and clears mark.
    let del_target = step_up::delete_target("proxybase-xyz", &state.client_id, Some(&cset));
    let del_tok = step_up::sign(
        WORKER_KEY,
        step_up::ACTION_DELETE_CRITICAL,
        &del_target,
        300,
        None,
        "del-ok-1",
    )
    .unwrap();
    let encoded_cset: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("delete_volumes", "true")
        .append_pair("allow_delete_critical", "true")
        .append_pair("only_if_restore_unfinished", "true")
        .append_pair("critical_set", &cset)
        .finish();
    let (st, got) = req(
        &app,
        Method::DELETE,
        &format!("/api/containers/proxybase-xyz?{encoded_cset}"),
        None,
        &[(step_up::APPROVAL_HEADER, &del_tok)],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["deleted_volumes"], json!([PB_VOL]));
    assert_eq!(got["failed_volumes"], json!([]));
    assert_eq!(got["replaced_volumes"], json!([]));
    assert!(guards::restore_marks_set(&state).unwrap().is_empty());

    // 3. Wrong nonce (volume swapped by another client): volume is KEPT and reported in replaced_volumes.
    guards::mark_restore_unfinished(
        &state,
        "proxybase-xyz",
        true,
        &[format!("{PB_VOL}:expected-nonce")],
    );
    docker.inner.lock().unwrap().volumes.insert(
        PB_VOL.into(),
        json!({
            "Name": PB_VOL,
            "Labels": {"cashpilot.restore": "someone-elses-nonce"},
            "CreatedAt": "2026-04-01T12:00:00Z",
        }),
    );
    let del_target2 = step_up::delete_target("proxybase-xyz", &state.client_id, Some(""));
    let del_tok2 = step_up::sign(
        WORKER_KEY,
        step_up::ACTION_DELETE_CRITICAL,
        &del_target2,
        300,
        None,
        "del-wrong-nonce",
    )
    .unwrap();
    let (st, got) = req(
        &app,
        Method::DELETE,
        "/api/containers/proxybase-xyz?delete_volumes=true&allow_delete_critical=true&only_if_restore_unfinished=true&critical_set=",
        None,
        &[(step_up::APPROVAL_HEADER, &del_tok2)],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["deleted_volumes"], json!([]));
    assert_eq!(got["replaced_volumes"], json!([PB_VOL]));
    assert_eq!(got["failed_volumes"], json!([PB_VOL]));
    assert!(
        docker.inner.lock().unwrap().volumes.contains_key(PB_VOL),
        "foreign volume with wrong nonce must survive DELETE"
    );

    // 4. Container mounting a volume of someone else under only_if_restore_unfinished -> 409 restore_cleared, nothing removed.
    guards::mark_restore_unfinished(
        &state,
        "proxybase-xyz",
        true,
        &[format!("{PB_VOL}:expected-nonce")],
    );
    docker.inner.lock().unwrap().containers.insert(
        "foreign-c".into(),
        json!({
            "Id": "foreign-c",
            "Name": "/cashpilot-proxybase-xyz",
            "Image": "img",
            "State": {"Status": "running", "Running": true},
            "Config": {"Labels": {"cashpilot.managed": "true", "cashpilot.service": "proxybase-xyz"}},
            "HostConfig": {},
            "NetworkSettings": {"Networks": {}},
            "Mounts": [{"Type": "volume", "Name": PB_VOL, "Destination": PB_TARGET}],
        }),
    );
    let (st, got) = req(
        &app,
        Method::DELETE,
        "/api/containers/proxybase-xyz?delete_volumes=true&only_if_restore_unfinished=true",
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["detail"]["error"], "restore_cleared");
    assert!(
        docker
            .inner
            .lock()
            .unwrap()
            .containers
            .contains_key("foreign-c")
    );
}

#[tokio::test]
async fn error_messages_match_3x_word_for_word_in_english_and_spanish() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (_state, app) = make_worker(&host, dir.path()).await;

    // 1. Missing fields (400) — English vs Spanish
    let (st_en, en) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(json!({})),
        &[("accept-language", "en")],
    )
    .await;
    let (st_es, es) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(json!({})),
        &[("accept-language", "es")],
    )
    .await;
    assert_eq!(st_en, StatusCode::BAD_REQUEST);
    assert_eq!(st_es, StatusCode::BAD_REQUEST);
    assert_eq!(
        en["detail"],
        "A restore needs the file, its passphrase and the approval"
    );
    assert_eq!(
        es["detail"],
        "Una restauración necesita el archivo, su frase de contraseña y la aprobación"
    );

    // 2. Host-folder service storj (409) — English vs Spanish
    let storj_body = json!({
        "bundle_b64": "YWJj",
        "passphrase": PASS,
        "approval": "dummy",
        "image": "storjlabs/storagenode:latest",
    });
    let (st_en, en) = req(
        &app,
        Method::POST,
        "/api/containers/storj/restore",
        Some(storj_body.clone()),
        &[("accept-language", "en")],
    )
    .await;
    let (st_es, es) = req(
        &app,
        Method::POST,
        "/api/containers/storj/restore",
        Some(storj_body),
        &[("accept-language", "es")],
    )
    .await;
    assert_eq!(st_en, StatusCode::CONFLICT);
    assert_eq!(st_es, StatusCode::CONFLICT);
    assert_eq!(
        en["detail"],
        "storj cannot be restored from the dashboard: it keeps its state in a host folder, or none. Use the command line steps in the backup guide."
    );
    assert_eq!(
        es["detail"],
        "storj no se puede restaurar desde el panel: guarda sus datos en una carpeta del host, o no guarda datos. Sigue los pasos de línea de comandos de la guía de copias de seguridad."
    );

    // 3. only_if_restore_unfinished when none exists (409 restore_cleared) — English vs Spanish
    let (st_en, en) = req(
        &app,
        Method::DELETE,
        "/api/containers/proxybase-xyz?only_if_restore_unfinished=true",
        None,
        &[("accept-language", "en")],
    )
    .await;
    let (st_es, es) = req(
        &app,
        Method::DELETE,
        "/api/containers/proxybase-xyz?only_if_restore_unfinished=true",
        None,
        &[("accept-language", "es")],
    )
    .await;
    assert_eq!(st_en, StatusCode::CONFLICT);
    assert_eq!(st_es, StatusCode::CONFLICT);
    assert_eq!(
        en["detail"]["message"],
        "No restore of proxybase-xyz that did not finish is on this box now, so nothing was removed. Open the service again to see what runs there."
    );
    assert_eq!(
        es["detail"]["message"],
        "Ahora no hay en este equipo ninguna restauración sin terminar de proxybase-xyz, así que no se quitó nada. Vuelve a abrir el servicio para ver qué se ejecuta ahí."
    );
}

#[tokio::test]
async fn panic_before_write_answers_restored_false_and_panic_after_write_answers_left_with_mark() {
    // 1. Panic BEFORE Docker is touched -> 500 with restored: false, no mark left on disk.
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;
    *state.restore_fault.lock().unwrap() = Some(restore::RestoreFault::PanicBeforeWrite);

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"panic-before-bytes", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-panic-before");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{got}");
    assert_eq!(
        got["restored"], false,
        "panic before write must mark restored:false: {got}"
    );
    assert!(got.get("left").is_none(), "{got}");
    assert!(guards::restore_marks_set(&state).unwrap().is_empty());

    // 2. Panic AFTER write -> 500 with left: ["proxybase-data"], mark rewritten on disk, start refuses.
    let docker2 = FakeDocker::default();
    let host2 = start_fake_docker(docker2.clone()).await;
    let dir2 = tempfile::tempdir().unwrap();
    docker2
        .inner
        .lock()
        .unwrap()
        .remove_unfinished_mark_on_put_archive = Some(dir2.path().to_path_buf());
    let (state2, app2) = make_worker(&host2, dir2.path()).await;
    *state2.restore_fault.lock().unwrap() = Some(restore::RestoreFault::PanicAfterWrite);

    let approval2 = sign_restore(&state2, "proxybase-xyz", &bundle, "n-panic-after");
    let mut body2 = proxybase_catalog_spec(&state2);
    body2["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body2["passphrase"] = json!(PASS);
    body2["approval"] = json!(approval2);

    let (st, got) = req(
        &app2,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body2),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{got}");
    assert_eq!(
        got["left"],
        json!([PB_VOL]),
        "panic after write must report left: {got}"
    );
    assert!(got.get("restored").is_none(), "{got}");
    assert!(
        got["detail"]
            .as_str()
            .unwrap()
            .contains("stays on this box, so proxybase-xyz stays held"),
        "post-write panic detail must mention kept volumes: {got}"
    );
    assert!(
        guards::restore_marks_set(&state2)
            .unwrap()
            .contains("proxybase-xyz"),
        "unfinished mark must remain on disk after panic"
    );
    // Start must refuse while the unfinished mark is on disk.
    let (st_start, got_start) = req(
        &app2,
        Method::POST,
        "/api/containers/proxybase-xyz/start",
        None,
        &[],
    )
    .await;
    assert_eq!(st_start, StatusCode::CONFLICT, "{got_start}");

    // 3. Panic AFTER start -> 500 with left, and does NOT leave an unfinished mark on disk.
    let docker3 = FakeDocker::default();
    let host3 = start_fake_docker(docker3.clone()).await;
    let dir3 = tempfile::tempdir().unwrap();
    let (state3, app3) = make_worker(&host3, dir3.path()).await;
    *state3.restore_fault.lock().unwrap() = Some(restore::RestoreFault::PanicAfterStart);

    let approval3 = sign_restore(&state3, "proxybase-xyz", &bundle, "n-panic-after-start");
    let mut body3 = proxybase_catalog_spec(&state3);
    body3["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body3["passphrase"] = json!(PASS);
    body3["approval"] = json!(approval3);

    let (st, got) = req(
        &app3,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body3),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{got}");
    assert_eq!(got["left"], json!([PB_VOL]), "{got}");
    assert!(got.get("restored").is_none(), "{got}");
    assert!(
        !got["detail"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .contains("undone"),
        "panic after start must never say undone: {got}"
    );
    assert!(
        guards::restore_marks_set(&state3).unwrap().is_empty(),
        "panic after start must not mark a running node as unfinished"
    );
}

#[tokio::test]
async fn replaced_container_running_refuses_restore_and_unsplittable_command_refuses_before_docker()
{
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"key-bytes", 0, 0o600);

    // 1. Unsplittable command is refused BEFORE spending approval and BEFORE touching Docker.
    let approval_unspent = sign_restore(&state, "proxybase-xyz", &bundle, "n-bad-cmd");
    let mut bad_cmd_body = proxybase_catalog_spec(&state);
    bad_cmd_body["command"] = json!("proxybase-cli \"unterminated");
    bad_cmd_body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    bad_cmd_body["passphrase"] = json!(PASS);
    bad_cmd_body["approval"] = json!(approval_unspent);
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(bad_cmd_body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{got}");
    assert!(
        docker.calls().is_empty(),
        "Docker must not be touched: {:?}",
        docker.calls()
    );
    // Approval was NOT spent.
    let digest = hex::encode(Sha256::digest(&bundle));
    assert!(
        step_up::check(
            &state.step_up_nonces,
            Some(WORKER_KEY),
            Some(approval_unspent.as_str()),
            step_up::ACTION_RESTORE,
            &step_up::restore_target("proxybase-xyz", &state.client_id, &digest),
            None,
        )
        .is_ok()
    );

    // 2. Running <name>-replaced container (even without service label) refuses restore with restored:false
    //    and never takes its volumes or creates anything.
    docker.inner.lock().unwrap().containers.insert(
        "replaced-1".into(),
        json!({
            "Id": "replaced-1",
            "Name": "/cashpilot-proxybase-xyz-replaced",
            "Image": "img",
            "State": {"Status": "running", "Running": true},
            "Config": {"Labels": {}},
            "HostConfig": {},
            "NetworkSettings": {"Networks": {}},
            "Mounts": [{"Type": "volume", "Name": "old_identity_vol", "Destination": PB_TARGET}],
        }),
    );
    let approval2 = sign_restore(&state, "proxybase-xyz", &bundle, "n-replaced-running");
    let mut body2 = proxybase_catalog_spec(&state);
    body2["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body2["passphrase"] = json!(PASS);
    body2["approval"] = json!(approval2);
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body2),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["restored"], false);
    assert!(
        got["detail"]
            .as_str()
            .unwrap()
            .contains("cashpilot-proxybase-xyz-replaced"),
        "{got}"
    );
    assert!(
        !docker
            .calls()
            .iter()
            .any(|c| c.starts_with("POST /volumes/create")
                || c.starts_with("POST /containers/create")),
        "restore must not create volumes or containers when -replaced exists: {:?}",
        docker.calls()
    );
}

#[tokio::test]
async fn live_docker_helper_write_readback_and_cleanup_leaves_zero_leftovers() {
    if std::env::var("CASHPILOT_LIVE_DOCKER").ok().as_deref() != Some("1") {
        eprintln!(
            "SKIPPED live_docker_helper_write_readback_and_cleanup_leaves_zero_leftovers (set CASHPILOT_LIVE_DOCKER=1 to run)"
        );
        return;
    }
    let docker_host = std::env::var("DOCKER_HOST")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unix:///var/run/docker.sock".to_owned());
    let endpoint = DockerEndpoint::parse(&docker_host).unwrap();
    let docker = DockerClient::new(endpoint);
    let before_containers: BTreeMap<String, String> = docker
        .list_containers(true)
        .await
        .unwrap()
        .into_iter()
        .map(|c| (guards::id_of(&c).to_owned(), guards::name_of(&c)))
        .collect();
    let before_volumes: Vec<String> = docker
        .list_volumes()
        .await
        .unwrap()
        .into_iter()
        .filter_map(|v| v.get("Name").and_then(Value::as_str).map(ToOwned::to_owned))
        .collect();

    let suffix = format!(
        "cp-s4-restore-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    let vol_name = format!("{suffix}-vol");
    let helper_name = format!("{suffix}.restore");
    let svc_name = format!("{suffix}-svc");
    let image = "alpine:3.20";
    let dir = tempfile::tempdir().unwrap();
    let (state, _app) = make_worker(&docker_host, dir.path()).await;

    let nonce = "live-nonce-0123456789abcdef";
    let created = docker
        .create_volume(&vol_name, &json!({ guards::LABEL_RESTORE: nonce }))
        .await
        .unwrap();
    assert_eq!(restore::volume_restore_nonce(&created), Some(nonce));

    // Create helper (never started) and write relative archive into /run/cashpilot-secret.
    let helper = restore::create_restore_helper(
        &state,
        image,
        &helper_name,
        std::slice::from_ref(&vol_name),
    )
    .await
    .unwrap();
    let helper_id = helper;
    let orig_tar = encode_tar(&[
        ArchiveEntry {
            name: "data/".into(),
            kind: '5',
            mode: 0o700,
            uid: 1000,
            gid: 1000,
            mtime: 1_700_000_000,
            linkname: String::new(),
            data: Vec::new(),
        },
        ArchiveEntry {
            name: "data/wallet.key".into(),
            kind: '0',
            mode: 0o600,
            uid: 1000,
            gid: 1000,
            mtime: 1_700_000_000,
            linkname: String::new(),
            data: b"live-docker-wallet-bytes".to_vec(),
        },
    ]);
    let expected =
        cashpilot_backup::tree_manifest(&orig_tar, cashpilot_backup::MAX_ARCHIVE_BYTES).unwrap();
    let rel = cashpilot_backup::relative_archive(&orig_tar, restore::RESTORE_ROOT).unwrap();
    docker
        .put_archive(
            &helper_id,
            restore::RESTORE_WRITE_DIR,
            bytes::Bytes::from(rel),
        )
        .await
        .unwrap();

    // Create never-started service container mounting the same volume at /data and read back.
    let svc_id = docker
        .create_container(
            &svc_name,
            &json!({
                "Image": image,
                "Cmd": ["true"],
                "HostConfig": {
                    "NetworkMode": "none",
                    "Mounts": [{"Type": "volume", "Source": vol_name, "Target": "/data"}],
                }
            }),
        )
        .await
        .unwrap();
    let readback = docker
        .get_archive(
            &svc_id,
            "/data",
            cashpilot_worker::state_backup::MAX_BACKUP_BYTES,
        )
        .await
        .unwrap();
    let found =
        cashpilot_backup::tree_manifest(&readback, cashpilot_backup::MAX_ARCHIVE_BYTES).unwrap();
    let diffs = cashpilot_backup::manifest_differences(&expected, &found);
    assert!(diffs.is_empty(), "live Docker readback mismatch: {diffs:?}");

    // Clean up throwaway containers and volume.
    docker.remove_container(&helper_id, true).await.unwrap();
    docker.remove_container(&svc_id, true).await.unwrap();
    docker.remove_volume_forced(&vol_name).await.unwrap();

    let after_containers: BTreeMap<String, String> = docker
        .list_containers(true)
        .await
        .unwrap()
        .into_iter()
        .map(|c| (guards::id_of(&c).to_owned(), guards::name_of(&c)))
        .collect();
    let after_volumes: Vec<String> = docker
        .list_volumes()
        .await
        .unwrap()
        .into_iter()
        .filter_map(|v| v.get("Name").and_then(Value::as_str).map(ToOwned::to_owned))
        .collect();
    assert_eq!(before_containers.len(), after_containers.len());
    assert_eq!(before_volumes.len(), after_volumes.len());
}

fn mysterium_catalog_spec(state: &WorkerState) -> Value {
    let dc = guards::docker_conf(state, "mysterium").unwrap();
    let image = dc["image"].as_str().unwrap().to_owned();
    let command = dc["command"]
        .as_str()
        .unwrap()
        .replace("${UDP_PORTS}", "23000:23029");
    json!({
        "image": image,
        "command": command,
        "env": {
            "UI_ADDRESS": "127.0.0.1",
            "UDP_PORTS": "23000:23029"
        },
        "volumes": {
            "mysterium-data": { "bind": "/var/lib/mysterium-node", "mode": "rw" }
        },
        "ports": {}
    })
}

fn anyone_catalog_spec(state: &WorkerState) -> Value {
    let dc = guards::docker_conf(state, "anyone-protocol").unwrap();
    let image = dc["image"].as_str().unwrap().to_owned();
    json!({
        "image": image,
        "command": "",
        "env": {},
        "volumes": {
            "anon-data": { "bind": "/var/lib/anon", "mode": "rw" },
            "anon-config": { "bind": "/etc/anon", "mode": "rw" },
            "anon-run": { "bind": "/run/anon", "mode": "rw" }
        },
        "ports": { "9001/tcp": 9001 }
    })
}

fn encode_raw_tar_header(
    name: &str,
    typeflag: u8,
    size: u64,
    linkname: &str,
    data: &[u8],
) -> Vec<u8> {
    let mut block = [0u8; 512];
    let nb = name.as_bytes();
    block[..nb.len().min(100)].copy_from_slice(&nb[..nb.len().min(100)]);
    block[100..108].copy_from_slice(b"0000600\0");
    block[108..116].copy_from_slice(b"0000000\0");
    block[116..124].copy_from_slice(b"0000000\0");
    block[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
    block[136..148].copy_from_slice(format!("{:011o}\0", 1_700_000_000u64).as_bytes());
    block[156] = typeflag;
    let lb = linkname.as_bytes();
    block[157..157 + lb.len().min(100)].copy_from_slice(&lb[..lb.len().min(100)]);
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    block[148..156].copy_from_slice(b"        ");
    let sum: u32 = block.iter().map(|&b| u32::from(b)).sum();
    block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut out = Vec::from(block);
    out.extend_from_slice(data);
    let rem = data.len() % 512;
    if rem != 0 {
        out.resize(out.len() + (512 - rem), 0);
    }
    out
}

#[tokio::test]
async fn fence_gated_restore_refuses_without_operator_network_and_keeps_approval_valid() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("mysterium", "mysterium-node", b"myst-key", 0, 0o600);
    let approval = sign_restore(&state, "mysterium", &bundle, "n-myst-refuse");
    let mut body = mysterium_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/mysterium/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["restored"], false, "{got}");
    assert!(
        got["detail"].as_str().unwrap().contains("LAN fence"),
        "expected fence refusal text: {got}"
    );
    assert!(
        docker.calls().is_empty(),
        "Docker must not be touched: {:?}",
        docker.calls()
    );
    assert!(docker.inner.lock().unwrap().volumes.is_empty());
    assert!(docker.inner.lock().unwrap().containers.is_empty());
    assert!(guards::restore_marks_set(&state).unwrap().is_empty());

    // Approval must still be valid (unspent).
    let digest = hex::encode(Sha256::digest(&bundle));
    assert!(
        step_up::check(
            &state.step_up_nonces,
            Some(WORKER_KEY),
            Some(approval.as_str()),
            step_up::ACTION_RESTORE,
            &step_up::restore_target("mysterium", &state.client_id, &digest),
            None,
        )
        .is_ok(),
        "approval must remain unspent after fence refusal"
    );
}

#[tokio::test]
async fn fence_gated_restore_with_operator_network_sets_failed_mark_and_restart_no() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().networks.insert(
        "op-net".into(),
        json!({"Name": "op-net", "Id": "net-op-net", "Driver": "bridge"}),
    );
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    {
        let mut inner = docker.inner.lock().unwrap();
        inner.check_failed_mark_on_container_create = Some(dir.path().to_path_buf());
        inner.check_failed_mark_on_helper_create = Some(dir.path().to_path_buf());
        inner.real_nets = true;
        // Seed an outside managed container on bridge so refresh_outside_earners populates it.
        inner.containers.insert(
            "outside-hg".into(),
            json!({
                "Id": "outside-hg",
                "Name": "/cashpilot-honeygain",
                "Image": "honeygain/honeygain",
                "State": {"Status": "running", "Running": true},
                "Config": {
                    "Image": "honeygain/honeygain",
                    "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}
                },
                "HostConfig": {"NetworkMode": "bridge"},
                "NetworkSettings": {"Networks": {"bridge": {"IPAddress": "172.17.0.9"}}},
                "Mounts": []
            }),
        );
    }

    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(WORKER_KEY)),
        fleet_key: None,
        key_pending: false,
        worker_name: "test-worker".into(),
        worker_url: "http://127.0.0.1:8081".into(),
    };
    let client = DockerClient::new(DockerEndpoint::parse(&host).unwrap());
    let mut state = WorkerState::new(auth, client);
    state.docker_host = host.clone();
    state.data_dir = dir.path().to_path_buf();
    state.client_id = "worker-test-id".into();
    state.isolation_env = "off".into();
    state.container_network = Some("op-net".into());
    {
        let mut iso = state.isolation.lock().unwrap();
        iso.mode = Some("operator".into());
        iso.network = Some("op-net".into());
    }
    let state = Arc::new(state);
    let app = build_worker_router_with_state(state.clone());

    let bundle = make_bundle("mysterium", "mysterium-node", b"myst-key-op", 0, 0o600);
    let approval = sign_restore(&state, "mysterium", &bundle, "n-myst-opnet");
    let mut body = mysterium_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/mysterium/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["status"], "restored");

    let inner = docker.inner.lock().unwrap();
    assert_eq!(
        inner.failed_mark_existed_before_container_create,
        Some(true),
        "fence-gated restore must write .fence_gated_failed before creating the container"
    );
    assert_eq!(
        inner.failed_mark_existed_on_helper_create,
        Some(true),
        "create-only deploy must not clear .fence_gated_failed before backup verification"
    );
    assert!(
        !state.isolation.lock().unwrap().earners_outside.is_empty(),
        "successful restore must refresh earners_outside"
    );
    let container = inner
        .containers
        .values()
        .find(|c| c["Name"].as_str() == Some("/cashpilot-mysterium"))
        .expect("mysterium container must exist");
    assert_eq!(
        container
            .pointer("/HostConfig/RestartPolicy/Name")
            .and_then(Value::as_str),
        Some("no"),
        "fence-gated container must use restart policy 'no': {container}"
    );
    assert!(
        cashpilot_worker::lan_fence::deploy_failed(&state)
            .unwrap()
            .is_empty(),
        "failed mark must be cleared after verified restore"
    );
}

#[tokio::test]
async fn fence_gated_restore_with_isolation_on_and_unconfirmed_fence_leaves_created_for_guard() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    docker
        .inner
        .lock()
        .unwrap()
        .check_failed_mark_on_container_create = Some(dir.path().to_path_buf());

    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(WORKER_KEY)),
        fleet_key: None,
        key_pending: false,
        worker_name: "test-worker".into(),
        worker_url: "http://127.0.0.1:8081".into(),
    };
    let client = DockerClient::new(DockerEndpoint::parse(&host).unwrap());
    let mut state = WorkerState::new(auth, client);
    state.docker_host = host.clone();
    state.data_dir = dir.path().to_path_buf();
    state.client_id = "worker-test-id".into();
    state.isolation_env = "on".into();
    state.helper_image = Some("cashpilot-worker:test".into());
    let state = Arc::new(state);
    // Pre-seed a stale mismatch identity hold; restore must clear it in memory and on disk.
    cashpilot_worker::lan_fence::remember_identity(
        &state,
        "cashpilot-mysterium",
        Some("MISMATCH old-id"),
    );
    let app = build_worker_router_with_state(state.clone());

    let bundle = make_bundle("mysterium", "mysterium-node", b"myst-key-iso-on", 0, 0o600);
    let approval = sign_restore(&state, "mysterium", &bundle, "n-myst-iso-on");
    let mut body = mysterium_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/mysterium/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["status"], "restored");
    assert_eq!(
        got["started"], false,
        "unconfirmed fence must leave restored gated container created for guard: {got}"
    );
    let cid = got["container_id"].as_str().unwrap();
    assert!(
        !docker
            .calls()
            .iter()
            .any(|c| c == &format!("POST /containers/{cid}/start")),
        "service container must not be started when fence is not confirmed: {:?}",
        docker.calls()
    );
    let inner = docker.inner.lock().unwrap();
    assert_eq!(
        inner.failed_mark_existed_before_container_create,
        Some(true),
        "failed mark must be on disk before creating the gated container"
    );
    let c = inner
        .containers
        .values()
        .find(|c| c["Name"].as_str() == Some("/cashpilot-mysterium"))
        .expect("mysterium container must exist");
    assert_eq!(c["State"]["Status"], "created");
    assert_eq!(
        c.pointer("/HostConfig/RestartPolicy/Name")
            .and_then(Value::as_str),
        Some("no")
    );
    let written = inner.volume_archives.get("mysterium-data").unwrap();
    let entries = cashpilot_backup::read_entries(written).unwrap();
    assert_eq!(
        entries
            .iter()
            .find(|e| e.name == "volume/identity.key")
            .unwrap()
            .data,
        b"myst-key-iso-on"
    );
    assert!(guards::restore_marks_set(&state).unwrap().is_empty());
    assert!(
        cashpilot_worker::lan_fence::deploy_failed(&state)
            .unwrap()
            .is_empty()
    );
    let (id_snap, held_snap) =
        cashpilot_worker::lan_fence::identity_snapshot(&state, "cashpilot-mysterium");
    assert!(id_snap.is_none());
    assert!(held_snap.is_none());
}

#[tokio::test]
async fn lan_fence_guard_holds_gated_container_when_restore_mark_is_only_in_memory() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().networks.insert(
        "op-net".into(),
        json!({"Name": "op-net", "Id": "net-op-net", "Driver": "bridge"}),
    );
    docker.inner.lock().unwrap().containers.insert(
        "myst-cid-1".into(),
        json!({
            "Id": "myst-cid-1",
            "Name": "/cashpilot-mysterium",
            "Image": "mysteriumnetwork/myst:1.42.0-alpine",
            "State": {"Status": "running", "Running": true},
            "Config": {
                "Image": "mysteriumnetwork/myst:1.42.0-alpine",
                "Labels": {
                    "cashpilot.managed": "true",
                    "cashpilot.service": "mysterium"
                }
            },
            "HostConfig": {
                "NetworkMode": "op-net",
                "RestartPolicy": {"Name": "no"}
            },
            "NetworkSettings": {
                "Networks": {"op-net": {"IPAddress": "172.30.0.2"}}
            },
            "Mounts": []
        }),
    );
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();

    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(WORKER_KEY)),
        fleet_key: None,
        key_pending: false,
        worker_name: "test-worker".into(),
        worker_url: "http://127.0.0.1:8081".into(),
    };
    let client = DockerClient::new(DockerEndpoint::parse(&host).unwrap());
    let mut state = WorkerState::new(auth, client);
    state.docker_host = host.clone();
    state.data_dir = dir.path().to_path_buf();
    state.client_id = "worker-test-id".into();
    state.container_network = Some("op-net".into());
    // Hold exists ONLY in memory (as when .restore_unfinished could not be written to disk).
    state
        .restore_mark_unwritten
        .lock()
        .unwrap()
        .insert("mysterium".into(), true);
    let state = Arc::new(state);

    let held = cashpilot_worker::lan_fence::guard(&state).await;
    assert!(
        held.get("cashpilot-mysterium")
            .is_some_and(|reason| reason.contains("restore")),
        "guard must hold gated container specifically for the in-memory restore mark: {held:?}"
    );
    assert_eq!(
        docker
            .inner
            .lock()
            .unwrap()
            .containers
            .get("myst-cid-1")
            .unwrap()["State"]["Status"],
        "exited",
        "guard must stop running gated container held by in-memory restore mark"
    );
}

#[tokio::test]
async fn helper_removal_error_undoes_restore_and_records_left_volume() {
    let docker = FakeDocker::default();
    docker
        .inner
        .lock()
        .unwrap()
        .fail_delete_container_names
        .insert("cashpilot-proxybase-xyz.restore".into());
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"wallet-key", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-helper-rm");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(
        got["left"],
        json!(["cashpilot-proxybase-xyz.restore", PB_VOL]),
        "{got}"
    );
    assert!(got.get("restored").is_none(), "{got}");
    assert!(
        guards::restore_marks_set(&state)
            .unwrap()
            .contains("proxybase-xyz"),
        "unfinished mark must stay on disk when helper removal fails"
    );
    let (st_start, _) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/start",
        None,
        &[],
    )
    .await;
    assert_eq!(st_start, StatusCode::CONFLICT);
}

#[tokio::test]
async fn empty_unfinished_record_keeps_hold_on_delete_with_volumes() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().volumes.insert(
        PB_VOL.into(),
        json!({"Name": PB_VOL, "Labels": {}, "CreatedAt": "2026-04-01T12:00:00Z"}),
    );
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".restore_unfinished"), "proxybase-xyz\n").unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let (st, got) = req(
        &app,
        Method::DELETE,
        "/api/containers/proxybase-xyz?delete_volumes=true&only_if_restore_unfinished=true",
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["deleted_volumes"], json!([]));
    assert!(
        guards::restore_marks_set(&state)
            .unwrap()
            .contains("proxybase-xyz"),
        "empty unfinished record must keep the hold when no volume was confirmed"
    );
    let (st_deploy, got_deploy) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/deploy",
        Some(proxybase_catalog_spec(&state)),
        &[],
    )
    .await;
    assert_eq!(st_deploy, StatusCode::CONFLICT, "{got_deploy}");
}

#[tokio::test]
async fn extra_non_critical_volume_create_error_undoes_restore() {
    let docker = FakeDocker::default();
    docker
        .inner
        .lock()
        .unwrap()
        .fail_create_volume_once
        .insert("anon-config".into());
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("anyone-protocol", "anon", b"relay-key", 0, 0o600);
    let approval = sign_restore(&state, "anyone-protocol", &bundle, "n-anon-vol");
    let mut body = anyone_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/anyone-protocol/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["restored"], false, "{got}");
    assert!(
        !docker
            .calls()
            .iter()
            .any(|c| c == "POST /volumes/create?name=anon-run"),
        "restore must stop before creating anon-run when anon-config creation fails: {:?}",
        docker.calls()
    );
    assert!(
        guards::restore_marks_set(&state)
            .unwrap()
            .contains("anyone-protocol"),
        "unfinished mark must stay when created critical volume stays on disk"
    );
    assert!(
        docker
            .inner
            .lock()
            .unwrap()
            .volumes
            .contains_key("anon-data"),
        "created critical volume stays on disk for explicit user removal"
    );
}

#[tokio::test]
async fn unreadable_restore_mark_answers_conflict_with_nothing_restored() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".restore_unfinished")).unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"key", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-unreadable-mark");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["restored"], false, "{got}");
    assert!(
        got["detail"]
            .as_str()
            .unwrap()
            .starts_with("Nothing was restored."),
        "{got}"
    );
    assert!(
        !docker
            .calls()
            .iter()
            .any(|c| c.starts_with("POST") || c.starts_with("PUT") || c.starts_with("DELETE")),
        "unreadable mark must not mutate Docker: {:?}",
        docker.calls()
    );
}

#[tokio::test]
async fn create_unknown_outcome_fails_immediately_without_waiting_for_start() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().fail_create_container_504 = true;
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"key", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-504-create");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let started = std::time::Instant::now();
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert!(
        elapsed < Duration::from_secs(60),
        "create-only unknown outcome must not wait 120s for start: took {elapsed:?}"
    );
}

#[tokio::test]
async fn approval_checks_refuse_missing_invalid_wrong_bundle_wrong_service_and_reused() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"approval-key", 0, 0o600);
    let other_bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"other-bytes", 0, 0o600);

    // Missing approval -> 400.
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!("");
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{got}");

    // Junk approval, wrong bundle digest, wrong service -> 403 step_up_rejected.
    let wrong_bundle_tok = sign_restore(&state, "proxybase-xyz", &other_bundle, "n-wrong-b");
    let wrong_svc_tok = sign_restore(&state, "mysterium", &bundle, "n-wrong-s");
    for (label, tok) in [
        ("junk", "not-a-valid-token".to_owned()),
        ("wrong-bundle", wrong_bundle_tok),
        ("wrong-service", wrong_svc_tok),
    ] {
        let mut body = proxybase_catalog_spec(&state);
        body["bundle_b64"] = json!(STANDARD.encode(&bundle));
        body["passphrase"] = json!(PASS);
        body["approval"] = json!(tok);
        let (st, got) = req(
            &app,
            Method::POST,
            "/api/containers/proxybase-xyz/restore",
            Some(body),
            &[],
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{label}: {got}");
        assert_eq!(got["detail"]["error"], "step_up_rejected", "{label}: {got}");
    }
    assert!(
        docker.calls().is_empty(),
        "refused approvals must not touch Docker"
    );

    // Valid approval used once succeeds; reusing it gives 403 step_up_rejected.
    let reuse_tok = sign_restore(&state, "proxybase-xyz", &bundle, "n-reuse-once");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(reuse_tok);
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body.clone()),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{got}");

    let calls_before_reuse = docker.calls().len();
    let (st2, got2) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st2, StatusCode::FORBIDDEN, "{got2}");
    assert_eq!(got2["detail"]["error"], "step_up_rejected", "{got2}");
    assert_eq!(docker.calls().len(), calls_before_reuse);
}

#[tokio::test]
async fn unfinished_mark_is_written_before_first_docker_volume_create() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    docker
        .inner
        .lock()
        .unwrap()
        .check_mark_on_first_volume_create = Some(dir.path().to_path_buf());
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"mark-order", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-mark-first");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(
        docker
            .inner
            .lock()
            .unwrap()
            .mark_existed_before_first_volume_create,
        Some(true),
        ".restore_unfinished must exist on disk before the first Docker volume creation"
    );
}

#[tokio::test]
async fn volume_nonce_swap_after_container_create_stops_before_helper() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().swap_nonce_on_container_create =
        Some((PB_VOL.into(), "foreign-nonce-1".into()));
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"nonce-1", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-swap-after-create");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["restored"], false, "{got}");
    assert!(
        !docker
            .calls()
            .iter()
            .any(|c| c == "POST /containers/create?name=cashpilot-proxybase-xyz.restore"),
        "helper must not be created when volume nonce changed after container create: {:?}",
        docker.calls()
    );
}

#[tokio::test]
async fn volume_nonce_swap_before_archive_write_stops_before_put_archive() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().swap_nonce_on_helper_create =
        Some((PB_VOL.into(), "foreign-nonce-2".into()));
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"nonce-2", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-swap-before-write");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["left"], json!([PB_VOL]), "{got}");
    assert!(got.get("restored").is_none(), "{got}");
    assert!(
        !docker
            .calls()
            .iter()
            .any(|c| c.starts_with("PUT /containers/")),
        "put_archive must not run when volume nonce changed right before write: {:?}",
        docker.calls()
    );
}

#[tokio::test]
async fn container_not_in_created_state_after_create_undoes_restore() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().created_container_status = Some("running".into());
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"not-created", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-not-created");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert!(
        !docker
            .calls()
            .iter()
            .any(|c| c.starts_with("PUT /containers/")),
        "must undo before writing when container is not in created state"
    );
}

#[tokio::test]
async fn container_that_cannot_be_inspected_after_create_is_removed_again() {
    // The first inspect is the deploy's own, the second one is the restore's.
    for nth in [1, 2] {
        let docker = FakeDocker::default();
        docker.inner.lock().unwrap().fail_inspect_of =
            Some(("cashpilot-proxybase-xyz".into(), nth));
        let host = start_fake_docker(docker.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let (state, app) = make_worker(&host, dir.path()).await;

        let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"no-inspect", 0, 0o600);
        let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-no-inspect");
        let mut body = proxybase_catalog_spec(&state);
        body["bundle_b64"] = json!(STANDARD.encode(&bundle));
        body["passphrase"] = json!(PASS);
        body["approval"] = json!(approval);

        let (st, got) = req(
            &app,
            Method::POST,
            "/api/containers/proxybase-xyz/restore",
            Some(body),
            &[],
        )
        .await;
        assert_ne!(st, StatusCode::OK, "inspect {nth}: {got}");
        let inner = docker.inner.lock().unwrap();
        assert!(
            inner.fail_inspect_of.is_none(),
            "inspect {nth} must have failed"
        );
        assert!(
            inner.containers.is_empty(),
            "inspect {nth}: {:?}",
            inner.containers
        );
    }
}

#[tokio::test]
async fn container_already_running_before_start_undoes_restore() {
    let docker = FakeDocker::default();
    docker
        .inner
        .lock()
        .unwrap()
        .mark_container_running_on_get_archive = true;
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"already-started", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-already-started");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["left"], json!([PB_VOL]), "{got}");
    assert!(
        !docker.calls().iter().any(|c| c.ends_with("/start")),
        "start must not be called when container already ran before finish"
    );
}

#[tokio::test]
async fn running_restore_blocks_other_claims_and_is_excluded_from_heartbeat() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().hold_put_archive = true;
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"running-claims", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-running-claims");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let app_first = app.clone();
    let first = tokio::spawn(async move {
        req(
            &app_first,
            Method::POST,
            "/api/containers/proxybase-xyz/restore",
            Some(body),
            &[],
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(60), docker.put_entered.notified())
        .await
        .expect("restore should reach put_archive");

    // Running restore is seen by start, backup, and DELETE claims.
    let (st_start, got_start) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/start",
        None,
        &[],
    )
    .await;
    assert_eq!(st_start, StatusCode::CONFLICT, "start: {got_start}");
    let (st_bak, got_bak) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/backup",
        Some(json!({"passphrase": PASS})),
        &[],
    )
    .await;
    assert_eq!(st_bak, StatusCode::CONFLICT, "backup: {got_bak}");
    let (st_del, got_del) = req(
        &app,
        Method::DELETE,
        "/api/containers/proxybase-xyz?delete_volumes=true",
        None,
        &[],
    )
    .await;
    assert_eq!(st_del, StatusCode::CONFLICT, "delete: {got_del}");
    assert!(
        got_del["detail"]
            .as_str()
            .is_some_and(|s| s.contains("restore")),
        "delete during running restore must be refused by claim_removal: {got_del}"
    );

    // Heartbeat must exclude a slug that is currently restoring.
    let hb = cashpilot_worker::heartbeat::build_heartbeat_payload(
        &state,
        vec![],
        true,
        true,
        None,
        None,
    )
    .await;
    assert_eq!(
        hb["system_info"]["restore_unfinished"],
        json!([]),
        "running restore must not appear in heartbeat restore_unfinished: {hb}"
    );

    docker.put_barrier.notify_one();
    let (st_ok, got_ok) = first.await.unwrap();
    assert_eq!(st_ok, StatusCode::OK, "{got_ok}");
}

#[tokio::test]
async fn restore_refuses_when_deploy_removal_or_operation_claim_is_active() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"claim-busy", 0, 0o600);
    for (idx, which) in ["deploying", "removing", "operating"].iter().enumerate() {
        {
            let mut work = state.slug_work.lock().unwrap();
            match *which {
                "deploying" => {
                    work.deploying.insert("proxybase-xyz".into(), 1);
                }
                "removing" => {
                    work.removing.insert("proxybase-xyz".into(), 1);
                }
                "operating" => {
                    work.operating.insert("proxybase-xyz".into(), 1);
                }
                _ => unreachable!(),
            }
        }
        let approval = sign_restore(&state, "proxybase-xyz", &bundle, &format!("n-busy-{idx}"));
        let mut body = proxybase_catalog_spec(&state);
        body["bundle_b64"] = json!(STANDARD.encode(&bundle));
        body["passphrase"] = json!(PASS);
        body["approval"] = json!(approval);

        let (st, got) = req(
            &app,
            Method::POST,
            "/api/containers/proxybase-xyz/restore",
            Some(body),
            &[],
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{which}: {got}");
        assert_eq!(got["restored"], false, "{which}: {got}");

        let mut work = state.slug_work.lock().unwrap();
        work.deploying.clear();
        work.removing.clear();
        work.operating.clear();
    }
    assert!(
        docker.calls().is_empty(),
        "active slug claim must refuse before touching Docker: {:?}",
        docker.calls()
    );
}

#[tokio::test]
async fn delete_checks_nonce_and_created_at_immediately_before_removing_volume() {
    // 1. Nonce swapped between review and DELETE removal.
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().volumes.insert(
        PB_VOL.into(),
        json!({
            "Name": PB_VOL,
            "Labels": {"cashpilot.restore": "nonce-ok"},
            "CreatedAt": "2026-04-01T12:00:00Z",
        }),
    );
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;
    guards::mark_restore_unfinished(
        &state,
        "proxybase-xyz",
        true,
        &[format!("{PB_VOL}:nonce-ok")],
    );

    let (st, got) = req(
        &app,
        Method::DELETE,
        "/api/containers/proxybase-xyz?delete_volumes=true&only_if_restore_unfinished=true",
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    let cset = got["detail"]["critical_set"].as_str().unwrap().to_owned();
    // Reset counter so next DELETE passes restore_owned + critical_set check (GETs 1 & 2)
    // and only sees the swapped nonce right before remove_volume (GET 3).
    {
        let mut inner = docker.inner.lock().unwrap();
        inner.volume_get_counts.clear();
        inner.swap_volume_nonce_after_get = Some((PB_VOL.into(), 3, "nonce-swapped".into()));
    }
    let del_target = step_up::delete_target("proxybase-xyz", &state.client_id, Some(&cset));
    let del_tok = step_up::sign(
        WORKER_KEY,
        step_up::ACTION_DELETE_CRITICAL,
        &del_target,
        300,
        None,
        "del-swap-nonce",
    )
    .unwrap();
    let qs: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("delete_volumes", "true")
        .append_pair("allow_delete_critical", "true")
        .append_pair("only_if_restore_unfinished", "true")
        .append_pair("critical_set", &cset)
        .finish();
    let (st, got) = req(
        &app,
        Method::DELETE,
        &format!("/api/containers/proxybase-xyz?{qs}"),
        None,
        &[(step_up::APPROVAL_HEADER, &del_tok)],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["deleted_volumes"], json!([]));
    assert_eq!(got["replaced_volumes"], json!([PB_VOL]));
    assert!(docker.inner.lock().unwrap().volumes.contains_key(PB_VOL));

    // 2. CreatedAt changed (same nonce) between review and DELETE removal.
    let docker2 = FakeDocker::default();
    docker2.inner.lock().unwrap().volumes.insert(
        PB_VOL.into(),
        json!({
            "Name": PB_VOL,
            "Labels": {"cashpilot.restore": "nonce-ok"},
            "CreatedAt": "2026-04-01T12:00:00Z",
        }),
    );
    docker2
        .inner
        .lock()
        .unwrap()
        .swap_volume_created_at_after_get = Some((PB_VOL.into(), 3, "2026-04-01T13:00:00Z".into()));
    let host2 = start_fake_docker(docker2.clone()).await;
    let dir2 = tempfile::tempdir().unwrap();
    let (state2, app2) = make_worker(&host2, dir2.path()).await;
    guards::mark_restore_unfinished(
        &state2,
        "proxybase-xyz",
        true,
        &[format!("{PB_VOL}:nonce-ok")],
    );
    let del_target2 = step_up::delete_target("proxybase-xyz", &state2.client_id, Some(&cset));
    let del_tok2 = step_up::sign(
        WORKER_KEY,
        step_up::ACTION_DELETE_CRITICAL,
        &del_target2,
        300,
        None,
        "del-swap-created",
    )
    .unwrap();
    let (st2, got2) = req(
        &app2,
        Method::DELETE,
        &format!("/api/containers/proxybase-xyz?{qs}"),
        None,
        &[(step_up::APPROVAL_HEADER, &del_tok2)],
    )
    .await;
    assert_eq!(st2, StatusCode::OK, "{got2}");
    assert_eq!(got2["deleted_volumes"], json!([]));
    assert_eq!(got2["replaced_volumes"], json!([PB_VOL]));
    assert!(docker2.inner.lock().unwrap().volumes.contains_key(PB_VOL));
}

#[tokio::test]
async fn delete_volume_failure_puts_helper_back_and_keeps_unfinished_mark() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().mutate_readback_bytes = true;
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"key-del-fail", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-del-fail-setup");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);
    let (st, _) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, got) = req(
        &app,
        Method::DELETE,
        "/api/containers/proxybase-xyz?delete_volumes=true&only_if_restore_unfinished=true",
        None,
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    let cset = got["detail"]["critical_set"].as_str().unwrap().to_owned();

    // Now make DELETE /volumes/proxybase-data fail with 500.
    docker
        .inner
        .lock()
        .unwrap()
        .fail_delete_volume_names
        .insert(PB_VOL.into());
    let del_target = step_up::delete_target("proxybase-xyz", &state.client_id, Some(&cset));
    let del_tok = step_up::sign(
        WORKER_KEY,
        step_up::ACTION_DELETE_CRITICAL,
        &del_target,
        300,
        None,
        "del-fail-vol",
    )
    .unwrap();
    let qs: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("delete_volumes", "true")
        .append_pair("allow_delete_critical", "true")
        .append_pair("only_if_restore_unfinished", "true")
        .append_pair("critical_set", &cset)
        .finish();
    let (st, got) = req(
        &app,
        Method::DELETE,
        &format!("/api/containers/proxybase-xyz?{qs}"),
        None,
        &[(step_up::APPROVAL_HEADER, &del_tok)],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["deleted_volumes"], json!([]));
    assert_eq!(got["failed_volumes"], json!([PB_VOL]));
    assert!(
        docker
            .inner
            .lock()
            .unwrap()
            .containers
            .values()
            .any(|c| c["Name"].as_str() == Some("/cashpilot-proxybase-xyz.restore")),
        "helper must be put back when volume deletion fails"
    );
    assert!(
        guards::restore_marks_set(&state)
            .unwrap()
            .contains("proxybase-xyz"),
        "unfinished mark must stay on disk when a volume remains"
    );
}

#[tokio::test]
async fn wrong_volume_name_at_critical_target_refuses_before_approval_and_docker() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"wrong-vol", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-wrong-vol");
    let mut body = proxybase_catalog_spec(&state);
    body["volumes"] = json!({
        "not-the-catalog-volume": { "bind": PB_TARGET, "mode": "rw" }
    });
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{got}");
    assert!(
        docker.calls().is_empty(),
        "wrong critical volume name must refuse before touching Docker: {:?}",
        docker.calls()
    );
    let digest = hex::encode(Sha256::digest(&bundle));
    assert!(
        step_up::check(
            &state.step_up_nonces,
            Some(WORKER_KEY),
            Some(approval.as_str()),
            step_up::ACTION_RESTORE,
            &step_up::restore_target("proxybase-xyz", &state.client_id, &digest),
            None,
        )
        .is_ok(),
        "approval must not be spent when critical volume name is wrong"
    );
}

#[tokio::test]
async fn recipient_key_sealed_bundle_is_refused_with_exact_message() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let (_priv_key, pub_key) = cashpilot_backup::generate_recipient_keypair().unwrap();
    let tar = encode_tar(&[ArchiveEntry {
        name: format!("{PB_FOLDER}/identity.key"),
        kind: '0',
        mode: 0o600,
        uid: 0,
        gid: 0,
        mtime: 1_700_000_000,
        linkname: String::new(),
        data: b"key-sealed".to_vec(),
    }]);
    let mut meta = Map::new();
    meta.insert("slug".into(), json!("proxybase-xyz"));
    let bundle = seal(&tar, SealTarget::RecipientPublicKeyHex(&pub_key), meta).unwrap();
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-recipient");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{got}");
    assert_eq!(
        got["detail"],
        "This file is sealed to a key, not a passphrase. Its private key never goes through the dashboard: restore it with the command line steps in the backup guide. Nothing was restored."
    );
    assert!(
        docker.calls().is_empty(),
        "recipient-key bundle must refuse before touching Docker: {:?}",
        docker.calls()
    );
}

#[tokio::test]
async fn failed_container_removal_during_undo_reports_container_in_left() {
    let docker = FakeDocker::default();
    {
        let mut inner = docker.inner.lock().unwrap();
        inner.fail_put_archive = true;
        inner
            .fail_delete_container_names
            .insert("cashpilot-proxybase-xyz".into());
    }
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"left-container", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-left-c");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    let left: Vec<String> = got["left"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
        .collect();
    assert!(
        left.contains(&"cashpilot-proxybase-xyz".to_owned()),
        "left must include the container that could not be removed: {got}"
    );
    assert!(left.contains(&PB_VOL.to_owned()), "{got}");

    // 2. Container created in Docker before create call returned 504 (unknown outcome):
    //    create-only roll_back must NOT remove a container it cannot prove is its own;
    //    no DELETE is sent, and container_present reports it in left.
    let docker2 = FakeDocker::default();
    docker2.inner.lock().unwrap().create_container_then_504 = true;
    let host2 = start_fake_docker(docker2.clone()).await;
    let dir2 = tempfile::tempdir().unwrap();
    let (state2, app2) = make_worker(&host2, dir2.path()).await;

    let approval2 = sign_restore(&state2, "proxybase-xyz", &bundle, "n-left-c-504");
    let mut body2 = proxybase_catalog_spec(&state2);
    body2["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body2["passphrase"] = json!(PASS);
    body2["approval"] = json!(approval2);

    let (st2, got2) = req(
        &app2,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body2),
        &[],
    )
    .await;
    assert_eq!(st2, StatusCode::CONFLICT, "{got2}");
    assert!(
        !docker2
            .calls()
            .iter()
            .any(|c| c.starts_with("DELETE /containers/")),
        "create-only unknown outcome must not send DELETE /containers: {:?}",
        docker2.calls()
    );
    let left2: Vec<String> = got2["left"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
        .collect();
    assert!(
        left2.contains(&"cashpilot-proxybase-xyz".to_owned()),
        "left must include container found under its name after unknown create outcome: {got2}"
    );
}

#[tokio::test]
async fn folder_with_nonzero_declared_size_does_not_drop_following_identity_key() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    // Folder header declares size 1024 (no data blocks follow), then identity.key and extra.txt.
    let mut raw_tar = encode_raw_tar_header(".proxybase/", b'5', 1024, "", &[]);
    raw_tar.extend_from_slice(&encode_raw_tar_header(
        ".proxybase/identity.key",
        b'0',
        11,
        "",
        b"secret-key!",
    ));
    raw_tar.extend_from_slice(&encode_raw_tar_header(
        ".proxybase/extra.txt",
        b'0',
        5,
        "",
        b"hello",
    ));
    raw_tar.extend_from_slice(&[0u8; 1024]);

    let mut meta = Map::new();
    meta.insert("slug".into(), json!("proxybase-xyz"));
    let bundle = seal(&raw_tar, SealTarget::Passphrase(PASS), meta).unwrap();
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-dir-size");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{got}");
    let inner = docker.inner.lock().unwrap();
    let written = inner.volume_archives.get(PB_VOL).unwrap();
    let entries = cashpilot_backup::read_entries(written).unwrap();
    let key = entries
        .iter()
        .find(|e| e.name == "volume/identity.key")
        .expect("200 restored must never omit identity.key");
    assert_eq!(key.data, b"secret-key!");
}

#[cfg(unix)]
#[tokio::test]
async fn unwritable_restore_mark_before_start_undoes_restore() {
    use std::os::unix::fs::PermissionsExt;

    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    docker
        .inner
        .lock()
        .unwrap()
        .make_data_dir_readonly_on_get_archive = Some(dir.path().to_path_buf());
    let (state, app) = make_worker(&host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"ro-mark", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-ro-mark");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    let _ = std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700));
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["left"], json!([PB_VOL]), "{got}");
    assert!(
        !docker.calls().iter().any(|c| c.ends_with("/start")),
        "container must not be started when unfinished mark cannot be cleared"
    );
}

#[tokio::test]
async fn unsafe_archives_refused_with_exact_messages_and_zero_docker_calls() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;

    let end = [0u8; 1024];
    let mut dup = encode_raw_tar_header(".proxybase/a", b'0', 1, "", b"x");
    dup.extend_from_slice(&encode_raw_tar_header(".proxybase/a", b'0', 1, "", b"y"));
    dup.extend_from_slice(&end);

    let mut abs = encode_raw_tar_header("/etc/passwd", b'0', 3, "", b"abc");
    abs.extend_from_slice(&end);

    let mut dotdot = encode_raw_tar_header(".proxybase/../escape", b'0', 3, "", b"abc");
    dotdot.extend_from_slice(&end);

    let mut hl = encode_raw_tar_header(".proxybase/hl", b'1', 0, "../outside", &[]);
    hl.extend_from_slice(&end);

    let mut sl = encode_raw_tar_header(".proxybase/sl", b'2', 0, "../outside", &[]);
    sl.extend_from_slice(&end);

    let mut sparse = encode_raw_tar_header(".proxybase/sp", b'S', 0, "", &[]);
    sparse.extend_from_slice(&end);

    let mut huge = encode_raw_tar_header(".proxybase/huge", b'0', 257 * 1024 * 1024, "", b"tiny");
    huge.extend_from_slice(&end);

    let mut apostrophe = encode_raw_tar_header(".proxybase/it's/../escape", b'0', 3, "", b"abc");
    apostrophe.extend_from_slice(&end);

    let neg_uid = {
        let mut block = [0u8; 512];
        let nb = b".proxybase/neg";
        block[..nb.len()].copy_from_slice(nb);
        block[100..108].copy_from_slice(b"0000600\0");
        block[108..116].fill(0xff); // GNU base-256 uid = -1
        block[116..124].copy_from_slice(b"0000000\0");
        block[124..136].copy_from_slice(b"00000000003\0");
        block[136..148].copy_from_slice(format!("{:011o}\0", 1_700_000_000u64).as_bytes());
        block[156] = b'0';
        block[257..263].copy_from_slice(b"ustar\0");
        block[263..265].copy_from_slice(b"00");
        block[148..156].copy_from_slice(b"        ");
        let sum: u32 = block.iter().map(|&b| u32::from(b)).sum();
        block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let mut out = Vec::from(block);
        out.extend_from_slice(b"abc");
        out.resize(out.len() + 509, 0);
        out.extend_from_slice(&end);
        out
    };

    let cases: [(&str, Vec<u8>, &str); 9] = [
        (
            "absolute",
            abs,
            "The backup holds an unsafe entry and was not restored: '/etc/passwd' is an absolute path. Nothing was restored.",
        ),
        (
            "dotdot",
            dotdot,
            "The backup holds an unsafe entry and was not restored: '.proxybase/../escape' leaves its folder. Nothing was restored.",
        ),
        (
            "hardlink",
            hl,
            "The backup holds an unsafe entry and was not restored: '.proxybase/hl' links to '../outside', outside its folder. Nothing was restored.",
        ),
        (
            "symlink",
            sl,
            "The backup holds an unsafe entry and was not restored: '.proxybase/sl' links to '../outside', outside its folder. Nothing was restored.",
        ),
        (
            "duplicate",
            dup,
            "The backup holds an unsafe entry and was not restored: '.proxybase/a' appears twice (each path may appear once). Nothing was restored.",
        ),
        (
            "sparse",
            sparse,
            "The backup holds an unsafe entry and was not restored: '.proxybase/sp' is a sparse file (refused: a few bytes in the file unpack to gigabytes). Nothing was restored.",
        ),
        (
            "claimed-huge",
            huge,
            "The backup unpacks to more than 256 MB and was not restored (size cap). No export is that large. Nothing was restored.",
        ),
        (
            "apostrophe-quotes",
            apostrophe,
            "The backup holds an unsafe entry and was not restored: \".proxybase/it's/../escape\" leaves its folder. Nothing was restored.",
        ),
        (
            "negative-uid",
            neg_uid,
            "The backup holds an unsafe entry and was not restored: '.proxybase/neg' has a negative owner id. Nothing was restored.",
        ),
    ];

    for (label, raw_tar, expected_detail) in cases {
        let mut meta = Map::new();
        meta.insert("slug".into(), json!("proxybase-xyz"));
        let bundle = seal(&raw_tar, SealTarget::Passphrase(PASS), meta).unwrap();
        let approval = sign_restore(&state, "proxybase-xyz", &bundle, &format!("n-arc-{label}"));
        let mut body = proxybase_catalog_spec(&state);
        body["bundle_b64"] = json!(STANDARD.encode(&bundle));
        body["passphrase"] = json!(PASS);
        body["approval"] = json!(approval);

        let (st, got) = req(
            &app,
            Method::POST,
            "/api/containers/proxybase-xyz/restore",
            Some(body),
            &[],
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{label}: {got}");
        assert_eq!(got["detail"], expected_detail, "{label}: {got}");
    }
    assert!(
        docker.calls().is_empty(),
        "unsafe archives must never reach Docker: {:?}",
        docker.calls()
    );
}

fn make_gated_worker(
    host: &str,
    dir: &std::path::Path,
    isolation: &str,
    op_net: Option<&str>,
) -> (Arc<WorkerState>, Router) {
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(WORKER_KEY)),
        fleet_key: None,
        key_pending: false,
        worker_name: "test-worker".into(),
        worker_url: "http://127.0.0.1:8081".into(),
    };
    let mut state = WorkerState::new(
        auth,
        DockerClient::new(DockerEndpoint::parse(host).unwrap()),
    );
    state.docker_host = host.into();
    state.data_dir = dir.to_path_buf();
    state.client_id = "worker-test-id".into();
    state.isolation_env = isolation.into();
    state.helper_image = Some("cashpilot-worker:test".into());
    state.container_network = op_net.map(Into::into);
    let state = Arc::new(state);
    let app = build_worker_router_with_state(state.clone());
    (state, app)
}

fn mysterium_restore_body(state: &WorkerState, nonce: &str) -> (Vec<u8>, Value) {
    let bundle = make_bundle("mysterium", "mysterium-node", b"myst-key-full", 0, 0o600);
    let mut body = mysterium_catalog_spec(state);
    let mut ports = Map::new();
    ports.insert("4449/tcp".into(), json!(["127.0.0.1", 4449]));
    for p in 23000..=23029 {
        ports.insert(format!("{p}/udp"), json!(p));
    }
    body["ports"] = Value::Object(ports);
    body["cap_add"] = json!(["NET_ADMIN"]);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(sign_restore(state, "mysterium", &bundle, nonce));
    (bundle, body)
}

fn mysterium_status(docker: &FakeDocker) -> String {
    docker
        .inner
        .lock()
        .unwrap()
        .containers
        .values()
        .find(|c| c["Name"] == "/cashpilot-mysterium")
        .and_then(|c| c["State"]["Status"].as_str())
        .unwrap_or("none")
        .to_owned()
}

#[tokio::test]
async fn panic_after_marks_cleared_does_not_say_undone_or_rewrite_unfinished_mark() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().real_nets = true;
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_gated_worker(&host, dir.path(), "on", None);
    *state.restore_fault.lock().unwrap() = Some(restore::RestoreFault::PanicAfterMarksCleared);

    let (_bundle, body) = mysterium_restore_body(&state, "n-panic-cleared");
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/mysterium/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{got}");
    assert_eq!(got["detail"], "Internal server error", "{got}");
    assert_eq!(got["left"], json!(["mysterium-data"]), "{got}");
    assert!(
        guards::restore_marks_set(&state).unwrap().is_empty(),
        "panic after marks cleared must not rewrite .restore_unfinished"
    );
    assert_eq!(mysterium_status(&docker), "created");

    // Once the fence is confirmed, the guard starts the verified container.
    docker.inner.lock().unwrap().fence_read_confirmed = true;
    let held = cashpilot_worker::lan_fence::guard(&state).await;
    assert!(
        held.is_empty(),
        "guard should start the verified node: {held:?}"
    );
    assert_eq!(mysterium_status(&docker), "running");
}

#[tokio::test]
async fn fence_gated_restore_when_docker_unreachable_answers_503_and_keeps_approval() {
    // Bind and immediately drop a TCP listener to obtain a guaranteed-refused local port.
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap();
    drop(dead);
    let dead_host = format!("tcp://{dead_addr}");
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_gated_worker(&dead_host, dir.path(), "on", None);

    let (bundle, body) = mysterium_restore_body(&state, "n-docker-down");
    let approval = body["approval"].as_str().unwrap().to_owned();
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/mysterium/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{got}");
    assert_eq!(got["restored"], false, "{got}");
    assert!(
        got["detail"]
            .as_str()
            .unwrap()
            .starts_with("Nothing was restored"),
        "expected nothing_restored_2 text: {got}"
    );
    // Approval must remain valid (unspent).
    let digest = hex::encode(Sha256::digest(&bundle));
    assert!(
        step_up::check(
            &state.step_up_nonces,
            Some(WORKER_KEY),
            Some(approval.as_str()),
            step_up::ACTION_RESTORE,
            &step_up::restore_target("mysterium", &state.client_id, &digest),
            None,
        )
        .is_ok(),
        "approval must remain unspent when Docker is unreachable"
    );

    // Spec deviation in mode off still returns 403 before mode check.
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir2 = tempfile::tempdir().unwrap();
    let (state2, app2) = make_gated_worker(&host, dir2.path(), "off", None);
    let (_b2, mut bad_spec) = mysterium_restore_body(&state2, "n-dev-off");
    bad_spec["env"]["EXTRA_UNKNOWN"] = json!("1");
    let (st2, got2) = req(
        &app2,
        Method::POST,
        "/api/containers/mysterium/restore",
        Some(bad_spec),
        &[],
    )
    .await;
    assert_eq!(st2, StatusCode::FORBIDDEN, "{got2}");
}

#[tokio::test]
async fn fence_gated_restore_waits_for_fence_then_guard_starts_across_restart() {
    for restart in [false, true] {
        let docker = FakeDocker::default();
        docker.inner.lock().unwrap().real_nets = true;
        let host = start_fake_docker(docker.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        // Pre-seed failed, stopped, and identity-mismatch marks on disk and in memory.
        std::fs::write(
            dir.path().join(".fence_gated_failed"),
            "cashpilot-mysterium\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join(".fence_gated_stopped"),
            "cashpilot-mysterium\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join(".fence_gated_identity")).unwrap();
        std::fs::write(
            dir.path().join(".fence_gated_identity/cashpilot-mysterium"),
            "MISMATCH old",
        )
        .unwrap();

        let (mut state, app) = make_gated_worker(&host, dir.path(), "on", None);
        cashpilot_worker::lan_fence::remember_identity(
            &state,
            "cashpilot-mysterium",
            Some("MISMATCH old"),
        );
        let (_bundle, body) = mysterium_restore_body(&state, &format!("n-wait-{restart}"));
        let (st, got) = req(
            &app,
            Method::POST,
            "/api/containers/mysterium/restore",
            Some(body),
            &[],
        )
        .await;
        assert_eq!(st, StatusCode::OK, "restart={restart}: {got}");
        assert_eq!(got["started"], false, "restart={restart}: {got}");
        assert_eq!(mysterium_status(&docker), "created");

        // While fence is bad, guard holds and start refuses.
        let held1 = cashpilot_worker::lan_fence::guard(&state).await;
        assert!(held1.contains_key("cashpilot-mysterium"), "{held1:?}");
        assert_eq!(mysterium_status(&docker), "created");
        let (st_start, _) = req(
            &app,
            Method::POST,
            "/api/containers/mysterium/start",
            None,
            &[],
        )
        .await;
        assert_eq!(st_start, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(mysterium_status(&docker), "created");

        if restart {
            state = make_gated_worker(&host, dir.path(), "on", None).0;
        }
        docker.inner.lock().unwrap().fence_read_confirmed = true;
        let _ = cashpilot_worker::lan_fence::guard(&state).await;
        assert_eq!(
            mysterium_status(&docker),
            "running",
            "guard must start restored node once fence is confirmed (restart={restart})"
        );
        let held_after = cashpilot_worker::lan_fence::guard(&state).await;
        assert!(held_after.is_empty(), "{held_after:?}");
        assert_eq!(mysterium_status(&docker), "running");
    }
}

#[tokio::test]
async fn fence_gated_restore_start_error_after_clear_restores_failed_and_unfinished_marks() {
    for op in [None, Some("op-net")] {
        let docker = FakeDocker::default();
        {
            let mut inner = docker.inner.lock().unwrap();
            inner.real_nets = true;
            inner.fence_read_confirmed = true;
            inner.fail_start_names.insert("cashpilot-mysterium".into());
            inner.networks.insert(
                "op-net".into(),
                json!({"Name": "op-net", "Id": "net-op-net", "Driver": "bridge"}),
            );
        }
        let host = start_fake_docker(docker.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let (state, app) =
            make_gated_worker(&host, dir.path(), if op.is_some() { "" } else { "on" }, op);
        let (_bundle, body) = mysterium_restore_body(&state, "n-start-err");
        let (st, got) = req(
            &app,
            Method::POST,
            "/api/containers/mysterium/restore",
            Some(body),
            &[],
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "op={op:?}: {got}");
        assert!(
            got["left"]
                .as_array()
                .unwrap()
                .contains(&json!("mysterium-data")),
            "{got}"
        );
        assert!(
            cashpilot_worker::lan_fence::deploy_failed(&state)
                .unwrap()
                .contains("cashpilot-mysterium"),
            "failed mark must be restored after start error undo (op={op:?})"
        );
        assert!(
            guards::restore_marks_set(&state)
                .unwrap()
                .contains("mysterium"),
            "unfinished mark must be restored after start error undo (op={op:?})"
        );
        assert!(
            !docker
                .calls()
                .iter()
                .any(|c| c.starts_with("DELETE /volumes")),
            "undo must never delete restored volume"
        );
    }
}

#[tokio::test]
async fn fence_gated_restore_waits_for_gated_lock() {
    let docker = FakeDocker::default();
    {
        let mut inner = docker.inner.lock().unwrap();
        inner.hold_put_archive = true;
        inner.networks.insert(
            "op-net".into(),
            json!({"Name": "op-net", "Id": "net-op-net", "Driver": "bridge"}),
        );
    }
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_gated_worker(&host, dir.path(), "off", Some("op-net"));

    let (_bundle, body) = mysterium_restore_body(&state, "n-gated-lock");
    let app_clone = app.clone();
    let task = tokio::spawn(async move {
        req(
            &app_clone,
            Method::POST,
            "/api/containers/mysterium/restore",
            Some(body),
            &[],
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(60), docker.put_entered.notified())
        .await
        .expect("gated restore should reach put_archive");
    assert!(
        state.gated_lock.try_lock().is_err(),
        "gated restore must hold gated_lock while restore_locked is running"
    );
    docker.put_barrier.notify_one();
    let (st, got) = task.await.unwrap();
    assert_eq!(st, StatusCode::OK, "{got}");
    assert!(
        state.gated_lock.try_lock().is_ok(),
        "gated_lock must be released after restore completes"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn fence_gated_restore_refuses_when_failed_mark_file_is_read_only() {
    use std::os::unix::fs::PermissionsExt;

    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().networks.insert(
        "op-net".into(),
        json!({"Name": "op-net", "Id": "net-op-net", "Driver": "bridge"}),
    );
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let failed_path = dir.path().join(".fence_gated_failed");
    std::fs::write(&failed_path, "").unwrap();
    std::fs::set_permissions(&failed_path, std::fs::Permissions::from_mode(0o444)).unwrap();

    let (state, app) = make_gated_worker(&host, dir.path(), "off", Some("op-net"));
    let (_bundle, body) = mysterium_restore_body(&state, "n-ro-failed");
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/mysterium/restore",
        Some(body),
        &[],
    )
    .await;
    let _ = std::fs::set_permissions(&failed_path, std::fs::Permissions::from_mode(0o644));
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["restored"], false, "{got}");
    assert!(
        !docker
            .calls()
            .iter()
            .any(|c| c.starts_with("POST /volumes/create")
                || c.starts_with("POST /containers/create")),
        "restore must refuse before creating volumes or containers if failed mark is not on disk"
    );
}

#[tokio::test]
async fn fence_gated_restore_refuses_503_when_failed_marks_unreadable() {
    let docker = FakeDocker::default();
    docker.inner.lock().unwrap().networks.insert(
        "op-net".into(),
        json!({"Name": "op-net", "Id": "net-op-net", "Driver": "bridge"}),
    );
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".fence_gated_failed"), [0xffu8, 0xfe]).unwrap();

    let (state, app) = make_gated_worker(&host, dir.path(), "off", Some("op-net"));
    let (_bundle, body) = mysterium_restore_body(&state, "n-bad-failed");
    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/mysterium/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{got}");
    assert_eq!(got["restored"], false, "{got}");
    assert!(
        !docker
            .calls()
            .iter()
            .any(|c| c.starts_with("POST /volumes/create")
                || c.starts_with("POST /containers/create")),
        "unreadable failed marks must refuse before mutating Docker"
    );
}

#[tokio::test]
async fn lost_docker_reply_during_put_archive_returns_500_with_left() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let docker = FakeDocker::default();
    let backend_host = start_fake_docker(docker.clone()).await;
    let backend_addr = backend_host.strip_prefix("tcp://").unwrap().to_owned();

    // Minimal TCP proxy that drops the connection cleanly on PUT /containers/.../archive
    // and forwards every other Docker call transparently.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let b_addr = backend_addr.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let Ok(n) = client.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let head = String::from_utf8_lossy(&buf[..n]);
                if head.starts_with("PUT /containers/") && head.contains("/archive") {
                    drop(client);
                    return;
                }
                let Ok(mut upstream) = tokio::net::TcpStream::connect(&b_addr).await else {
                    return;
                };
                let _ = upstream.write_all(&buf[..n]).await;
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            });
        }
    });

    let proxy_host = format!("tcp://{proxy_addr}");
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&proxy_host, dir.path()).await;

    let bundle = make_bundle("proxybase-xyz", PB_FOLDER, b"lost-reply-key", 0, 0o600);
    let approval = sign_restore(&state, "proxybase-xyz", &bundle, "n-lost-reply");
    let mut body = proxybase_catalog_spec(&state);
    body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    body["passphrase"] = json!(PASS);
    body["approval"] = json!(approval);

    let (st, got) = req(
        &app,
        Method::POST,
        "/api/containers/proxybase-xyz/restore",
        Some(body),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{got}");
    assert_eq!(got["left"], json!([PB_VOL]), "{got}");
    assert!(
        got["detail"]
            .as_str()
            .unwrap()
            .starts_with("The restore failed and was undone."),
        "{got}"
    );
}

#[tokio::test]
async fn restore_checks_live_worker_key_issued_after_startup() {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let fleet_key = ["fleet", "shared", "restore", "key"].join("-");
    let rotated_key = ["worker", "rotated", "after", "start"].join("-");

    let auth = WorkerAuthConfig {
        worker_key: None,
        fleet_key: Some(Secret::new(fleet_key.clone())),
        key_pending: false,
        worker_name: "test-worker".into(),
        worker_url: "http://127.0.0.1:8081".into(),
    };
    let client = DockerClient::new(DockerEndpoint::parse(&host).unwrap());
    let mut state = WorkerState::new(auth, client);
    state.docker_host = host;
    state.data_dir = dir.path().to_path_buf();
    state.client_id = "worker-test-id".into();
    state.isolation_env = "off".into();
    let state = Arc::new(state);
    let app = build_worker_router_with_state(state.clone());

    // Issue and confirm the worker's own key AFTER startup.
    assert!(state.adopt_worker_key(&rotated_key).unwrap());
    state.confirm_worker_key(&rotated_key);

    let bundle = make_bundle(
        "proxybase-xyz",
        PB_FOLDER,
        b"rotated-key-material",
        1000,
        0o600,
    );
    let digest = hex::encode(Sha256::digest(&bundle));
    let target = step_up::restore_target("proxybase-xyz", &state.client_id, &digest);

    // A step-up approval signed with the old fleet key must be rejected by api_restore.
    let bad_approval = step_up::sign(
        &fleet_key,
        step_up::ACTION_RESTORE,
        &target,
        300,
        None,
        "n-fleet-wrong",
    )
    .unwrap();
    let mut bad_body = proxybase_catalog_spec(&state);
    bad_body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    bad_body["passphrase"] = json!(PASS);
    bad_body["approval"] = json!(bad_approval);
    let bad_req = Request::builder()
        .method(Method::POST)
        .uri("/api/containers/proxybase-xyz/restore")
        .header(header::AUTHORIZATION, format!("Bearer {rotated_key}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&bad_body).unwrap()))
        .unwrap();
    let bad_resp = app.clone().oneshot(bad_req).await.unwrap();
    assert_eq!(bad_resp.status(), StatusCode::FORBIDDEN);
    let bad_bytes = axum::body::to_bytes(bad_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let bad_json: Value = serde_json::from_slice(&bad_bytes).unwrap();
    assert_eq!(
        bad_json["detail"]["error"], "step_up_rejected",
        "{bad_json}"
    );

    // A step-up approval signed with the live key issued after startup must succeed.
    let good_approval = step_up::sign(
        &rotated_key,
        step_up::ACTION_RESTORE,
        &target,
        300,
        None,
        "n-rotated-ok",
    )
    .unwrap();
    let mut good_body = proxybase_catalog_spec(&state);
    good_body["bundle_b64"] = json!(STANDARD.encode(&bundle));
    good_body["passphrase"] = json!(PASS);
    good_body["approval"] = json!(good_approval);
    let good_req = Request::builder()
        .method(Method::POST)
        .uri("/api/containers/proxybase-xyz/restore")
        .header(header::AUTHORIZATION, format!("Bearer {rotated_key}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&good_body).unwrap()))
        .unwrap();
    let good_resp = app.clone().oneshot(good_req).await.unwrap();
    let good_st = good_resp.status();
    let good_bytes = axum::body::to_bytes(good_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let good_json: Value = serde_json::from_slice(&good_bytes).unwrap();
    assert_eq!(good_st, StatusCode::OK, "{good_json}");
    assert_eq!(good_json["status"], "restored", "{good_json}");
}

#[path = "worker_restore_live/refusals.rs"]
mod refusals;
