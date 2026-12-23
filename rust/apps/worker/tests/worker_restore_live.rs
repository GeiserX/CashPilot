//! Live HTTP + fake-Docker and real-Docker integration tests for
//! `POST /api/containers/{slug}/restore` and unfinished-restore `DELETE /api/containers/{slug}`.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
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

const WORKER_KEY: &str = "restore-test-worker-key-0123456789abcdef";
const PASS: &str = "correct horse battery staple";

#[derive(Clone, Default)]
struct FakeDocker {
    inner: Arc<Mutex<FakeDockerInner>>,
    put_barrier: Arc<tokio::sync::Notify>,
    put_entered: Arc<tokio::sync::Notify>,
}

#[derive(Default)]
struct FakeDockerInner {
    containers: HashMap<String, Value>,
    volumes: HashMap<String, Value>,
    volume_archives: HashMap<String, Vec<u8>>,
    calls: Vec<String>,
    fail_list: bool,
    fail_create_volume: bool,
    fail_put_archive: bool,
    fail_start: bool,
    mutate_readback_bytes: bool,
    mutate_readback_mode: bool,
    hold_put_archive: bool,
    next_id: usize,
}

impl FakeDocker {
    fn calls(&self) -> Vec<String> {
        self.inner.lock().unwrap().calls.clone()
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
            get(|| async { JsonResp(StatusCode::OK, json!([])) }),
        )
        .route(
            "/networks/{name}",
            get(|| async {
                JsonResp(StatusCode::NOT_FOUND, json!({"message": "not found"}))
            }),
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
                    let container = json!({
                        "Id": id,
                        "Name": format!("/{name}"),
                        "Image": body.get("Image").cloned().unwrap_or_else(|| json!("sha256:img123")),
                        "State": {"Status": "created", "Running": false},
                        "Config": {
                            "Image": body.get("Image").cloned().unwrap_or_else(|| json!("sha256:img123")),
                            "Labels": body.get("Labels").cloned().unwrap_or_else(|| json!({})),
                            "Cmd": body.get("Cmd").cloned().unwrap_or(Value::Null),
                        },
                        "HostConfig": body.get("HostConfig").cloned().unwrap_or_else(|| json!({})),
                        "NetworkSettings": {"Networks": {"bridge": {"IPAddress": "172.17.0.2"}}},
                        "Mounts": mounts,
                    });
                    st.containers.insert(id.clone(), container);
                    JsonResp(StatusCode::CREATED, json!({"Id": id}))
                },
            ),
        )
        .route(
            "/containers/{id}/json",
            get(
                |AxumState(d): AxumState<FakeDocker>, AxumPath(id): AxumPath<String>| async move {
                    let st = d.inner.lock().unwrap();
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
                    if st.fail_start {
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
                    StatusCode::OK.into_response()
                },
            )
            .get(
                |AxumState(d): AxumState<FakeDocker>,
                 AxumPath(id): AxumPath<String>,
                 Query(q): Query<HashMap<String, String>>| async move {
                    let st = d.inner.lock().unwrap();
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
                        .and_then(Value::as_str);
                    let Some(v) = vol else {
                        return (StatusCode::NOT_FOUND, "no mount").into_response();
                    };
                    let Some(raw) = st.volume_archives.get(v) else {
                        return (StatusCode::NOT_FOUND, "empty").into_response();
                    };
                    let folder = target.trim_end_matches('/').rsplit('/').next().unwrap_or("data");
                    let mut entries = cashpilot_backup::read_entries(raw).unwrap();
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
                    if st.fail_create_volume {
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
                    let st = d.inner.lock().unwrap();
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
                    match st.volumes.remove(&name) {
                        Some(_) => JsonResp(StatusCode::NO_CONTENT, Value::Null),
                        None => JsonResp(StatusCode::NOT_FOUND, json!({"message": "no such volume"})),
                    }
                },
            ),
        )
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

    // Helper container removed, .restore_unfinished mark cleared.
    assert!(
        !inner
            .containers
            .values()
            .any(|c| c["Name"].as_str().unwrap_or("").ends_with(".restore"))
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
    assert!(
        got["detail"]
            .as_str()
            .unwrap()
            .contains("Nothing was restored.")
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

    // 2. Panic AFTER write -> 500 with left: ["proxybase_data"], mark stays on disk, start refuses.
    let docker2 = FakeDocker::default();
    let host2 = start_fake_docker(docker2.clone()).await;
    let dir2 = tempfile::tempdir().unwrap();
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
    let helper_id = guards::id_of(&helper).to_owned();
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
    let _ = AtomicUsize::new(0).load(Ordering::Relaxed);
}
