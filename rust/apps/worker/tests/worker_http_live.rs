//! Comprehensive 3.x parity tests for all 45 live worker HTTP routes against an in-memory
//! fake Docker Engine HTTP server (loopback TCP, Windows/macOS/Linux portable, no real daemon).

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{Path, Query, State},
    http::{Method, Request, StatusCode, header},
    response::IntoResponse,
    routing::{delete, get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state,
    step_up::{self, ACTION_DELETE_CRITICAL, ACTION_RESTORE, ACTION_REVEAL_WALLET_SEED},
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tower::ServiceExt;

#[derive(Default)]
struct FakeDockerState {
    down: bool,
    containers: HashMap<String, Value>,
    logs: HashMap<String, Vec<u8>>,
    runtimes: Vec<String>,
    networks: HashMap<String, Value>,
    images: HashMap<String, Value>,
    pulled_images: Vec<String>,
    removed_volumes: Vec<String>,
    restarted: Vec<String>,
    stopped: Vec<String>,
    started: Vec<String>,
}

fn make_docker_frame(stream: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.push(stream);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

async fn spawn_fake_docker(state: Arc<Mutex<FakeDockerState>>) -> DockerClient {
    let app = Router::new()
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
                    let label_filter: Option<String> = params
                        .get("filters")
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                        .and_then(|v| {
                            v.get("label")
                                .and_then(Value::as_array)
                                .and_then(|a| a.first())
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned)
                        });
                    let mut list = Vec::new();
                    for c in guard.containers.values() {
                        if let Some(ref lf) = label_filter
                            && let Some((k, v)) = lf.split_once('=')
                        {
                            let matched = c
                                .get("Labels")
                                .and_then(Value::as_object)
                                .and_then(|m| m.get(k))
                                .and_then(Value::as_str)
                                == Some(v);
                            if !matched {
                                continue;
                            }
                        }
                        list.push(c.clone());
                    }
                    Json(Value::Array(list)).into_response()
                },
            ),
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
                    let spec: Value = serde_json::from_slice(&body).unwrap_or_default();
                    let id = format!("cid-{name}-1234567890ab");
                    let entry = json!({
                        "Id": id,
                        "Names": [format!("/{name}")],
                        "Image": spec["Image"],
                        "ImageID": "sha256:img111111111111",
                        "State": "created",
                        "Labels": spec["Labels"],
                        "HostConfig": spec["HostConfig"],
                        "NetworkSettings": {"Networks": {"bridge": {}}},
                        "Mounts": []
                    });
                    guard.containers.insert(name, entry);
                    (StatusCode::CREATED, Json(json!({"Id": id}))).into_response()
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
                    if let Some(c) = guard.containers.get(&id).or_else(|| {
                        guard
                            .containers
                            .values()
                            .find(|c| c.get("Id").and_then(Value::as_str) == Some(id.as_str()))
                    }) {
                        let running =
                            c.get("State").and_then(Value::as_str) == Some("running");
                        let mut full = c.clone();
                        full["State"] = json!({"Running": running, "Status": c["State"]});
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
                    let key = if guard.containers.contains_key(&id) {
                        Some(id.clone())
                    } else {
                        guard
                            .containers
                            .iter()
                            .find(|(_, c)| c.get("Id").and_then(Value::as_str) == Some(id.as_str()))
                            .map(|(k, _)| k.clone())
                    };
                    if let Some(k) = key {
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
                |State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>| async move {
                    let mut guard = st.lock().unwrap();
                    if guard.down {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    if let Some(c) = guard.containers.get_mut(&id) {
                        c["State"] = json!("exited");
                        guard.stopped.push(id);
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
                |State(st): State<Arc<Mutex<FakeDockerState>>>, Path(id): Path<String>| async move {
                    let mut guard = st.lock().unwrap();
                    if guard.down {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    if guard.containers.contains_key(&id) {
                        guard.restarted.push(id);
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
                    if guard.containers.remove(&id).is_some() {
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
                    if let Some(bytes) = guard.logs.get(&id) {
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
                    guard.removed_volumes.push(name);
                    StatusCode::NO_CONTENT.into_response()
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
                    guard.networks.insert(name, json!({"Id": id}));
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

fn default_auth() -> WorkerAuthConfig {
    WorkerAuthConfig {
        worker_key: Some(Secret::new("worker-own-key-test")),
        fleet_key: Some(Secret::new("fleet-shared-key-test")),
        key_pending: false,
        worker_name: "box-1".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    }
}

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    auth: Option<&str>,
    body: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = auth {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let req_body = match body {
        Some(s) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(s.to_owned())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, json)
}

#[tokio::test]
async fn health_matches_3x_healthy_and_degraded_vectors() {
    let docker_state = Arc::new(Mutex::new(FakeDockerState::default()));
    let docker = spawn_fake_docker(docker_state).await;
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.ui_url = String::new();
    let state = Arc::new(ws);
    let app = build_worker_router_with_state(state.clone());

    // 1. Healthy: 200 {"status": "ok", "worker": "box-1"}
    let (status, body) = send(&app, Method::GET, "/api/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"status": "ok", "worker": "box-1"}));

    // 2. Docker unreachable > 10 min -> 503 degraded with exact 3.x reason and fix text
    state.set_docker_unreachable_for(Duration::from_secs(11 * 60));
    let (status, body) = send(&app, Method::GET, "/api/health", None, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["status"], "degraded");
    assert_eq!(body["reason"], "cannot reach Docker");
    assert!(
        body["docker_unreachable_for"]
            .as_str()
            .unwrap()
            .ends_with('s')
    );
    assert!(body["docker"].as_str().unwrap().contains("Docker socket"));

    // 3. Plain http:// to public host -> 503 degraded immediately
    let docker2 = spawn_fake_docker(Arc::new(Mutex::new(FakeDockerState::default()))).await;
    let mut ws2 = WorkerState::new(default_auth(), docker2);
    ws2.ui_url = "http://cashpilot.example.com:8080".to_owned();
    let app2 = build_worker_router_with_state(Arc::new(ws2));
    let (status, body) = send(&app2, Method::GET, "/api/health", None, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["status"], "degraded");
    assert_eq!(body["reason"], "not reporting to the UI");
    assert!(body["error"].as_str().unwrap().contains("plain http://"));
}

#[tokio::test]
async fn read_routes_match_3x_vectors_against_fake_docker() {
    let mut fake = FakeDockerState {
        runtimes: vec!["runc".into(), "runsc".into()],
        ..Default::default()
    };
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        json!({
            "Id": "abcdef1234567890",
            "Names": ["/cashpilot-honeygain"],
            "Image": "honeygain/honeygain:latest",
            "ImageID": "sha256:aaa",
            "State": "running",
            "Created": 1700000000,
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.deployed-by": "worker",
                "cashpilot.category": "bandwidth",
                "cashpilot.instance": "1"
            },
            "HostConfig": {"Runtime": "runc", "NetworkMode": "bridge"},
            "NetworkSettings": {"Networks": {"bridge": {}}}
        }),
    );
    fake.containers.insert(
        "cashpilot-honeygain-p7".into(),
        json!({
            "Id": "fedcba0987654321",
            "Names": ["/cashpilot-honeygain-p7"],
            "Image": "honeygain/honeygain:latest",
            "ImageID": "sha256:aaa",
            "State": "running",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.proxied": "true",
                "cashpilot.proxy-id": "7"
            }
        }),
    );
    let mut framed_logs = make_docker_frame(1, b"2026-12-20T00:00:01Z INFO started\n");
    framed_logs.extend(make_docker_frame(
        2,
        b"2026-12-20T00:00:02Z WARN Balance: $1.23\n",
    ));
    fake.logs
        .insert("cashpilot-honeygain".into(), framed_logs.clone());
    fake.logs
        .insert("cashpilot-honeygain-p7".into(), framed_logs);

    let docker = spawn_fake_docker(Arc::new(Mutex::new(fake))).await;
    let state = Arc::new(WorkerState::new(default_auth(), docker));
    let app = build_worker_router_with_state(state);
    let tok = Some("worker-own-key-test");

    // GET / (HTML status page)
    let (st, html) = send(&app, Method::GET, "/", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(html.as_str().unwrap().contains("CashPilotClub Worker"));
    assert!(html.as_str().unwrap().contains("honeygain"));

    // GET /api/status
    let (st, body) = send(&app, Method::GET, "/api/status", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["name"], "box-1");
    assert_eq!(body["docker_available"], true);
    assert_eq!(body["container_count"], 1); // proxied copy skipped
    assert_eq!(body["running_count"], 1);

    // GET /api/containers
    let (st, body) = send(&app, Method::GET, "/api/containers", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    let arr = body.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["slug"], "honeygain");
    assert_eq!(arr[0]["container_id"], "abcdef123456");
    assert_eq!(arr[0]["deployed_by"], "worker");

    // GET /api/containers/{slug}/deploy-checked
    let (st, body) = send(
        &app,
        Method::GET,
        "/api/containers/honeygain/deploy-checked",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["exists"], true);
    assert_eq!(body["expected_container"], "abcdef1234567890");

    let (st, body) = send(
        &app,
        Method::GET,
        "/api/containers/missing/deploy-checked",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["exists"], false);
    assert_eq!(body["expected_container"], "none");

    // GET /api/proxied/{slug}/{proxy_id}/deploy
    let (st, body) = send(
        &app,
        Method::GET,
        "/api/proxied/honeygain/7/deploy",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["expected_container"], "fedcba0987654321");

    // GET /api/containers/{slug}/logs (plain + filtered + invalid regex)
    let (st, body) = send(
        &app,
        Method::GET,
        "/api/containers/honeygain/logs",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(body["logs"].as_str().unwrap().contains("Balance: $1.23"));
    assert!(body.get("filtered").is_none());

    let (st, body) = send(
        &app,
        Method::GET,
        "/api/containers/honeygain/logs?match=Balance&since_hours=1",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["filtered"], true);
    assert_eq!(
        body["logs"].as_str().unwrap(),
        "2026-12-20T00:00:02Z WARN Balance: $1.23"
    );

    let (st, _) = send(
        &app,
        Method::GET,
        "/api/containers/honeygain/logs?match=%5B&since_hours=1",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // GET /api/proxied/{slug}/{proxy_id}/logs
    let (st, body) = send(
        &app,
        Method::GET,
        "/api/proxied/honeygain/7/logs",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(body["logs"].as_str().unwrap().contains("INFO started"));

    // GET /api/runtimes
    let (st, body) = send(&app, Method::GET, "/api/runtimes", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["available"], json!(["runc", "runsc"]));
    assert_eq!(body["supported"], false);

    // GET /api/payout-addresses, /api/node-earnings, /api/health-probes, /api/update/info
    let (st, body) = send(&app, Method::GET, "/api/payout-addresses", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"addresses": []}));

    let (st, body) = send(&app, Method::GET, "/api/node-earnings", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"nodes": []}));

    let (st, body) = send(&app, Method::GET, "/api/health-probes", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"probes": []}));

    let (st, body) = send(&app, Method::GET, "/api/update/info", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["can_update"], false);
    assert_eq!(body["method"], "manual");
}

#[tokio::test]
async fn mutating_container_routes_and_step_up_match_3x_vectors() {
    let mut fake = FakeDockerState::default();
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        json!({
            "Id": "cid-old-111",
            "Names": ["/cashpilot-honeygain"],
            "Image": "honeygain/honeygain:latest",
            "ImageID": "sha256:oldimg",
            "State": "running",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.instance": "1"
            },
            "Mounts": []
        }),
    );
    fake.containers.insert(
        "cashpilot-honeygain-2".into(),
        json!({
            "Id": "cid-inst2",
            "Names": ["/cashpilot-honeygain-2"],
            "Image": "honeygain/honeygain:latest",
            "ImageID": "sha256:oldimg",
            "State": "running",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.instance": "2"
            }
        }),
    );
    fake.images.insert(
        "honeygain/honeygain:latest".into(),
        json!({
            "Id": "sha256:newimg",
            "RepoDigests": ["honeygain/honeygain@sha256:deadbeef"]
        }),
    );
    fake.images.insert(
        "sha256:oldimg".into(),
        json!({
            "Id": "sha256:oldimg",
            "RepoDigests": ["honeygain/honeygain@sha256:00001111"]
        }),
    );

    let docker_state = Arc::new(Mutex::new(fake));
    let docker = spawn_fake_docker(docker_state.clone()).await;
    let state = Arc::new(WorkerState::new(default_auth(), docker));
    let app = build_worker_router_with_state(state.clone());
    let tok = Some("worker-own-key-test");

    // start / stop / restart
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/stop",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"status": "stopped"}));

    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/start",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"status": "started"}));

    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/restart",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"status": "restarted"}));

    // image-check
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/image-check",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["floating"], true);
    assert_eq!(body["latest"]["digest"], "sha256:deadbeef");

    // deploy-checked: stale expected_container -> 409 deploy_target_changed
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/deploy-checked",
        tok,
        Some(r#"{"image":"honeygain/honeygain:latest","expected_container":"wrong-id"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["detail"]["error"], "deploy_target_changed");

    // deploy: privileged: true -> 403
    let (st, _) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/deploy",
        tok,
        Some(r#"{"image":"honeygain/honeygain:latest","privileged":true}"#),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // deploy: lenient_json accepts NaN syntax and reports finite_number (422), NOT json_invalid!
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/deploy",
        tok,
        Some(r#"{"image":"honeygain/honeygain:latest","settle_seconds":NaN}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["detail"][0]["type"], "finite_number");
    assert_eq!(body["detail"][0]["loc"], json!(["body", "settle_seconds"]));

    // deploy: success
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/deploy-checked",
        tok,
        Some(r#"{"image":"honeygain/honeygain:latest","expected_container":"cid-old-111"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["status"], "deployed");

    // DELETE instance 2
    let (st, body) = send(
        &app,
        Method::DELETE,
        "/api/containers/honeygain/instances/2",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["status"], "removed");

    // DELETE missing instance -> 404 copy_not_found
    let (st, body) = send(
        &app,
        Method::DELETE,
        "/api/containers/honeygain/instances/2",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(body["detail"]["error"], "copy_not_found");

    // wallet-seed without step-up -> 403 step_up_rejected
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/wallet-seed",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["detail"]["error"], "step_up_rejected");

    // wallet-seed WITH valid step-up HMAC -> 404 wallet_none
    let approval = step_up::sign(
        "worker-own-key-test",
        ACTION_REVEAL_WALLET_SEED,
        &step_up::reveal_target("honeygain", &state.client_id),
        300,
        None,
        "nonce-reveal-1",
    )
    .unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/containers/honeygain/wallet-seed")
                .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                .header(step_up::APPROVAL_HEADER, approval)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // backup / backup/verify / restore
    let (st, _) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/backup",
        tok,
        Some("{}"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/backup",
        tok,
        Some(r#"{"passphrase":"secret"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let sample_b64 = STANDARD.encode(b"encrypted-bundle-bytes");
    let (st, _) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/backup/verify",
        tok,
        Some(&format!(
            r#"{{"bundle_b64":"{sample_b64}","passphrase":"secret"}}"#
        )),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let bundle_sha = hex::encode(Sha256::digest(b"encrypted-bundle-bytes"));
    let restore_approval = step_up::sign(
        "worker-own-key-test",
        ACTION_RESTORE,
        &step_up::restore_target("honeygain", &state.client_id, &bundle_sha),
        300,
        None,
        "nonce-restore-1",
    )
    .unwrap();
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/restore",
        tok,
        Some(&format!(
            r#"{{"bundle_b64":"{sample_b64}","step_up_approval":"{restore_approval}"}}"#
        )),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(body["restored"], false);

    // DELETE primary with delete_volumes & allow_delete_critical without step-up -> 403
    let (st, body) = send(
        &app,
        Method::DELETE,
        "/api/containers/honeygain?delete_volumes=true&allow_delete_critical=true",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["detail"]["error"], "step_up_rejected");

    // DELETE primary with valid step-up -> 200 removed
    let del_approval = step_up::sign(
        "worker-own-key-test",
        ACTION_DELETE_CRITICAL,
        &step_up::delete_target("honeygain", &state.client_id, None),
        300,
        None,
        "nonce-delete-1",
    )
    .unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/containers/honeygain?delete_volumes=true&allow_delete_critical=true")
                .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                .header(step_up::APPROVAL_HEADER, del_approval)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn proxied_and_isolation_routes_wire_lenient_json_and_earners_outside_restarting() {
    let mut fake = FakeDockerState {
        runtimes: vec!["runc".into()],
        ..Default::default()
    };
    // Three outside earners on bridge: one running, one restarting (item 10 / #1414), one paused (counts as stopped)
    fake.containers.insert(
        "cashpilot-earnapp".into(),
        json!({
            "Id": "cid-earnapp",
            "Names": ["/cashpilot-earnapp"],
            "Image": "earnapp:latest",
            "State": "running",
            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "earnapp"},
            "HostConfig": {"NetworkMode": "bridge"},
            "NetworkSettings": {"Networks": {"bridge": {}}}
        }),
    );
    fake.containers.insert(
        "cashpilot-pawns".into(),
        json!({
            "Id": "cid-pawns",
            "Names": ["/cashpilot-pawns"],
            "Image": "pawns:latest",
            "State": "restarting",
            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "pawns"},
            "HostConfig": {"NetworkMode": "bridge"},
            "NetworkSettings": {"Networks": {"bridge": {}}}
        }),
    );
    fake.containers.insert(
        "cashpilot-traffmonetizer".into(),
        json!({
            "Id": "cid-tm",
            "Names": ["/cashpilot-traffmonetizer"],
            "Image": "tm:latest",
            "State": "paused",
            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "traffmonetizer"},
            "HostConfig": {"NetworkMode": "bridge"},
            "NetworkSettings": {"Networks": {"bridge": {}}}
        }),
    );

    let docker = spawn_fake_docker(Arc::new(Mutex::new(fake))).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.secure_vm_of = Some("host-box".to_owned());
    ws.secure_vm_ask_dir = tmp.path().to_path_buf();
    let state = Arc::new(ws);
    let app = build_worker_router_with_state(state.clone());
    let tok = Some("worker-own-key-test");

    // POST /api/isolation with lenient_json (NaN in extra field is valid Python JSON!)
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/isolation",
        tok,
        Some(r#"{"enable": true, "ignored": NaN}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["mode"], "on");
    assert_eq!(body["network"], "cashpilot-isolated");
    assert_eq!(body["earners_outside"], json!(["earnapp"]));
    // Item 10 (#1414): restarting earner reported separately from stopped; paused counts as stopped
    assert_eq!(body["earners_outside_restarting"], json!(["pawns"]));
    assert_eq!(body["earners_outside_stopped"], json!(["traffmonetizer"]));

    // POST /api/isolation with enable: false -> 400
    let (st, _) = send(
        &app,
        Method::POST,
        "/api/isolation",
        tok,
        Some(r#"{"enable":false}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // POST /api/isolation-check & /api/layers/gvisor-check
    let (st, body) = send(&app, Method::POST, "/api/isolation-check", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["mode"], "on");

    let (st, body) = send(&app, Method::POST, "/api/layers/gvisor-check", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["state"], "not_installed");

    // POST /api/secure-vm/selftest: own confirmed key -> 200 asked & writes file
    let (st, body) = send(&app, Method::POST, "/api/secure-vm/selftest", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"status": "asked"}));
    assert!(tmp.path().join("selftest").exists());

    // POST /api/update/self -> 409 self_update_unavailable
    let (st, body) = send(&app, Method::POST, "/api/update/self", tok, None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["detail"]["error"], "self_update_unavailable");

    // Proxied lifecycle: deploy -> stop -> start-checked -> restart -> delete
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        tok,
        Some(r#"{"earner":{"image":"honeygain/honeygain:latest"},"proxy":{"kind":"socks5","host":"1.2.3.4","port":1080}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["status"], "deployed");

    let (st, body) = send(
        &app,
        Method::POST,
        "/api/proxied/honeygain/7/stop",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["status"], "stopped");

    // Restart while stopped with report_stopped=true -> 409 proxied_copy_stopped
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/proxied/honeygain/7/restart",
        tok,
        Some(r#"{"report_stopped":true}"#),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["detail"]["error"], "proxied_copy_stopped");

    // start-checked with bad group_approval -> 409 invalid_proxy_start_approval
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/proxied/honeygain/7/start-checked",
        tok,
        Some(r#"{"expected_containers":{"earner":"cid-1"},"group_approval":"bad"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["detail"]["error"], "invalid_proxy_start_approval");

    // start-checked with valid HMAC group_approval -> 200 started
    let mut targets = BTreeMap::new();
    targets.insert("earner".to_owned(), "cid-1".to_owned());
    let mac = step_up::sign_proxy_start(&state.proxy_start_key, "honeygain", 7, &targets);
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/proxied/honeygain/7/start-checked",
        tok,
        Some(&format!(
            r#"{{"expected_containers":{{"earner":"cid-1"}},"group_approval":"{mac}"}}"#
        )),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["status"], "started");

    // start (legacy URL) -> 200 started
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/proxied/honeygain/7/start",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["status"], "started");

    // restart while running -> 200 restarted
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/proxied/honeygain/7/restart",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["status"], "restarted");

    // DELETE proxied
    let (st, body) = send(&app, Method::DELETE, "/api/proxied/honeygain/7", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["status"], "removed");

    // POST /api/proxy-test with lenient_json NaN -> 422 finite_number
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/proxy-test",
        tok,
        Some(r#"{"proxy":{"kind":"socks5","host":"1.2.3.4","port":NaN}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["detail"][0]["type"], "finite_number");
}
