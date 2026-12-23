//! Disposable Docker Engine for worker HTTP tests. Only binds an ephemeral loopback port.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{Request, StatusCode},
    response::IntoResponse,
    routing::{delete, get, post},
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};
use tokio::net::TcpListener;

#[derive(Default)]
pub(super) struct FakeDockerState {
    pub(super) down: bool,
    pub(super) requests: Vec<String>,
    pub(super) replies: HashMap<String, (StatusCode, Vec<u8>)>,
    pub(super) containers: HashMap<String, Value>,
    pub(super) logs: HashMap<String, Vec<u8>>,
    pub(super) runtime_logs: HashMap<String, Vec<u8>>,
    pub(super) runtimes: Vec<String>,
    pub(super) networks: HashMap<String, Value>,
    pub(super) images: HashMap<String, Value>,
    pub(super) pulled_images: Vec<String>,
    pub(super) removed_volumes: Vec<String>,
    pub(super) restarted: Vec<String>,
    pub(super) stopped: Vec<String>,
    pub(super) started: Vec<String>,
    /// Containers removed, by name.
    pub(super) removed: Vec<String>,
    /// Every `/containers/create` call: the body with the requested `name`.
    pub(super) created: Vec<Value>,
    /// `t` of every stop and restart, by container name.
    pub(super) stop_timeouts: Vec<(String, String)>,
    /// Named volumes Docker knows (`GET /volumes/{name}`).
    pub(super) volumes: HashMap<String, Value>,
    /// Every image pull fails, as an unreachable registry makes it.
    pub(super) pull_fails: bool,
    /// Optional `Warnings` returned in `/containers/create` replies.
    pub(super) create_warnings: Vec<String>,
}

/// The container a Docker path names: by name, or by full id.
fn resolve(guard: &FakeDockerState, id: &str) -> Option<String> {
    if guard.containers.contains_key(id) {
        return Some(id.to_owned());
    }
    guard
        .containers
        .iter()
        .find(|(_, c)| c.get("Id").and_then(Value::as_str) == Some(id))
        .map(|(k, _)| k.clone())
}

/// Docker's label filter: every `key=value` and bare `key` must match.
fn labels_match(c: &Value, filters: &[String]) -> bool {
    let labels = c.get("Labels").and_then(Value::as_object);
    filters.iter().all(|f| match f.split_once('=') {
        Some((k, v)) => labels.and_then(|m| m.get(k)).and_then(Value::as_str) == Some(v),
        None => labels.is_some_and(|m| m.contains_key(f.as_str())),
    })
}

pub(super) async fn spawn_fake_docker(state: Arc<Mutex<FakeDockerState>>) -> DockerClient {
    let app = Router::new()
        .route("/version", get(|| async { Json(json!({"Platform":{"Name":"Docker Engine"}})) }))
        .route(
            "/_ping",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>| async move {
                if st.lock().unwrap().down {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                }
                (StatusCode::OK, "OK").into_response()
            }),
        )
        .route(
            "/info",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>| async move {
                let guard = st.lock().unwrap();
                if guard.down {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                }
                let mut rt_map = serde_json::Map::new();
                for r in &guard.runtimes {
                    rt_map.insert(r.clone(), json!({"path": r}));
                }
                Json(json!({"Runtimes": Value::Object(rt_map)})).into_response()
            }),
        )
        .route(
            "/containers/json",
            get(
                |State(st): State<Arc<Mutex<FakeDockerState>>>,
                 Query(params): Query<HashMap<String, String>>| async move {
                    let guard = st.lock().unwrap();
                    if guard.down {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    let label_filters: Vec<String> = params
                        .get("filters")
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                        .and_then(|v| {
                            v.get("label").and_then(Value::as_array).map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .map(ToOwned::to_owned)
                                    .collect()
                            })
                        })
                        .unwrap_or_default();
                    let mut list = Vec::new();
                    for c in guard.containers.values() {
                        if labels_match(c, &label_filters) {
                            list.push(c.clone());
                        }
                    }
                    Json(Value::Array(list)).into_response()
                },
            ),
        )
        .route(
            "/networks",
            get(|State(st): State<Arc<Mutex<FakeDockerState>>>| async move {
                if st.lock().unwrap().down {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                }
                Json(json!([])).into_response()
            }),
        )
        .route(
            "/containers/create",
            post(
                |State(st): State<Arc<Mutex<FakeDockerState>>>,
                 Query(params): Query<HashMap<String, String>>,
                 body: Bytes| async move {
                    let mut guard = st.lock().unwrap();
                    if guard.down {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    let name = params
                        .get("name")
                        .cloned()
                        .unwrap_or_else(|| "unnamed".to_owned());
                    if guard.containers.contains_key(&name) {
                        return (
                            StatusCode::CONFLICT,
                            Json(json!({"message": format!("Conflict. The container name /{name} is already in use")})),
                        )
                            .into_response();
                    }
                    let spec: Value = serde_json::from_slice(&body).unwrap_or_default();
                    let mut recorded = spec.clone();
                    recorded["name"] = json!(name);
                    guard.created.push(recorded);
                    let id = if name.starts_with("cashpilot-gvisor-probe-") {
                        "a".repeat(64)
                    } else {
                        format!("cid-{name}-1234567890ab")
                    };
                    let entry = json!({
                        "Id": id,
                        "Names": [format!("/{name}")],
                        "Image": spec["Image"],
                        "ImageID": "sha256:img111111111111",
                        "State": "created",
                        "Labels": spec["Labels"],
                        "Config": {"Labels":spec["Labels"]},
                        "Name":format!("/{name}"),
                        "HostConfig": spec["HostConfig"],
                        "NetworkSettings": {"Networks": {"bridge": {}}},
                        "Mounts": []
                    });
                    guard.containers.insert(name, entry);
                    if guard.create_warnings.is_empty() {
                        (StatusCode::CREATED, Json(json!({"Id": id}))).into_response()
                    } else {
                        (
                            StatusCode::CREATED,
                            Json(json!({"Id": id, "Warnings": guard.create_warnings})),
                        )
                            .into_response()
                    }
                },
            ),
        )
        .route(
            "/containers/{id}/json",
            get(
                |State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>| async move {
                    let guard = st.lock().unwrap();
                    if guard.down {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    if let Some((status, body)) = guard.replies.get(&format!("GET /containers/{id}/json")) {
                        return (*status, body.clone()).into_response();
                    }
                    if let Some(c) = resolve(&guard, &id).and_then(|k| guard.containers.get(&k)) {
                        let running =
                            c.get("State").and_then(Value::as_str) == Some("running");
                        let mut full = c.clone();
                        full["State"] = json!({"Running": running, "Status": c["State"]});
                        if full.get("Config").and_then(|cfg| cfg.get("Image")).is_none() {
                            let img = c.get("Image").cloned().unwrap_or(Value::Null);
                            let labels = c.get("Labels").cloned().unwrap_or_else(|| json!({}));
                            match full.get_mut("Config").and_then(Value::as_object_mut) {
                                Some(cfg) => {
                                    cfg.insert("Image".into(), img);
                                    cfg.entry("Labels").or_insert(labels);
                                }
                                None => {
                                    full["Config"] = json!({"Image": img, "Labels": labels});
                                }
                            }
                        }
                        return Json(full).into_response();
                    }
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"message": "No such container"})),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/start",
            post(
                |State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>| async move {
                    let mut guard = st.lock().unwrap();
                    if guard.down {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    if let Some(k) = resolve(&guard, &id) {
                        if let Some(c) = guard.containers.get_mut(&k) {
                            c["State"] = json!("running");
                        }
                        guard.started.push(k);
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"message": "No such container"})),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/stop",
            post(
                |State(st): State<Arc<Mutex<FakeDockerState>>>,
                 Path(id): Path<String>,
                 Query(params): Query<HashMap<String, String>>| async move {
                    let mut guard = st.lock().unwrap();
                    if guard.down {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    if let Some(k) = resolve(&guard, &id) {
                        if let Some(c) = guard.containers.get_mut(&k) {
                            c["State"] = json!("exited");
                        }
                        let t = params.get("t").cloned().unwrap_or_default();
                        guard.stop_timeouts.push((k.clone(), t));
                        guard.stopped.push(k);
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"message": "No such container"})),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/restart",
            post(
                |State(st): State<Arc<Mutex<FakeDockerState>>>,
                 Path(id): Path<String>,
                 Query(params): Query<HashMap<String, String>>| async move {
                    let mut guard = st.lock().unwrap();
                    if guard.down {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    if let Some(k) = resolve(&guard, &id) {
                        let t = params.get("t").cloned().unwrap_or_default();
                        guard.stop_timeouts.push((k.clone(), t));
                        guard.restarted.push(k);
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"message": "No such container"})),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/containers/{id}",
            delete(
                |State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>| async move {
                    let mut guard = st.lock().unwrap();
                    if guard.down {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    if let Some(k) = resolve(&guard, &id) {
                        guard.containers.remove(&k);
                        guard.removed.push(k);
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"message": "No such container"})),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/logs",
            get(
                |State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>| async move {
                    let guard = st.lock().unwrap();
                    if guard.down {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    if let Some(bytes) = resolve(&guard, &id).and_then(|k| {
                        guard.containers[&k]["HostConfig"]["Runtime"].as_str()
                            .and_then(|runtime|guard.runtime_logs.get(runtime)).or_else(||guard.logs.get(&k))
                    }) {
                        return (StatusCode::OK, bytes.clone()).into_response();
                    }
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"message": "No such container"})),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/volumes/{name}",
            delete(
                |State(st): State<Arc<Mutex<FakeDockerState>>>, Path(name): Path<String>| async move {
                    let mut guard = st.lock().unwrap();
                    if guard.volumes.remove(&name).is_none() {
                        return (
                            StatusCode::NOT_FOUND,
                            Json(json!({"message": "no such volume"})),
                        )
                            .into_response();
                    }
                    guard.removed_volumes.push(name);
                    StatusCode::NO_CONTENT.into_response()
                },
            )
            .get(
                |State(st): State<Arc<Mutex<FakeDockerState>>>, Path(name): Path<String>| async move {
                    let guard = st.lock().unwrap();
                    match guard.volumes.get(&name) {
                        Some(v) => Json(v.clone()).into_response(),
                        None => (
                            StatusCode::NOT_FOUND,
                            Json(json!({"message": "no such volume"})),
                        )
                            .into_response(),
                    }
                },
            ),
        )
        .route(
            "/networks/{name}",
            get(
                |State(st): State<Arc<Mutex<FakeDockerState>>>, Path(name): Path<String>| async move {
                    let guard = st.lock().unwrap();
                    if guard.down {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    if let Some(n) = guard.networks.get(&name) {
                        return Json(n.clone()).into_response();
                    }
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"message": "network not found"})),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/networks/create",
            post(
                |State(st): State<Arc<Mutex<FakeDockerState>>>, body: Bytes| async move {
                    let mut guard = st.lock().unwrap();
                    let val: Value = serde_json::from_slice(&body).unwrap_or_default();
                    let name = val["Name"].as_str().unwrap_or("net").to_owned();
                    let id = format!("net-{name}-id");
                    guard.networks.insert(
                        name.clone(),
                        json!({"Id": id, "Name": name, "Labels": val.get("Labels").cloned().unwrap_or_else(|| json!({}))}),
                    );
                    (StatusCode::CREATED, Json(json!({"Id": id}))).into_response()
                },
            ),
        )
        .route(
            "/images/create",
            post(
                |State(st): State<Arc<Mutex<FakeDockerState>>>,
                 Query(params): Query<HashMap<String, String>>| async move {
                    let mut guard = st.lock().unwrap();
                    if guard.pull_fails {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"message": "pull access denied"})),
                        )
                            .into_response();
                    }
                    let from = params.get("fromImage").cloned().unwrap_or_default();
                    let tag = params.get("tag").cloned();
                    let full = match tag {
                        Some(t) => format!("{from}:{t}"),
                        None => from,
                    };
                    guard.pulled_images.push(full);
                    (StatusCode::OK, "{\"status\":\"Pull complete\"}\n").into_response()
                },
            ),
        )
        .route(
            "/images/{*rest}",
            get(
                |State(st): State<Arc<Mutex<FakeDockerState>>>, Path(rest): Path<String>| async move {
                    let guard = st.lock().unwrap();
                    let key = rest.strip_suffix("/json").unwrap_or(&rest);
                    if let Some(img) = guard.images.get(key) {
                        return Json(img.clone()).into_response();
                    }
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"message": "No such image"})),
                    )
                        .into_response()
                },
            ),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            |State(st): State<Arc<Mutex<FakeDockerState>>>, req: Request<Body>, next: axum::middleware::Next| async move {
                let reply = {
                    let mut guard = st.lock().unwrap();
                    guard.requests.push(format!("{} {}", req.method(), req.uri()));
                    guard.replies.get(&format!("{} {}", req.method(), req.uri().path())).cloned()
                };
                if let Some(reply) = reply {
                    return reply.into_response();
                }
                next.run(req).await
            },
        ))
        .with_state(state);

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
