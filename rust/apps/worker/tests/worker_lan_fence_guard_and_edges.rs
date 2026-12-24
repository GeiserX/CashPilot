//! Additional LAN fence, guard, loop ordering, and fault-handling tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, atomic::Ordering};
use std::time::Duration;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state, heartbeat, lan_fence, lifecycle,
    loops,
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};
use tower::ServiceExt;

type SharedMock = Arc<Mutex<MockDocker>>;

#[derive(Default)]
struct MockDocker {
    containers: Vec<Value>,
    networks: Vec<Value>,
    log: Vec<String>,
    seq: usize,
    fence_ok: bool,
    list_500: bool,
    nets_500: bool,
    inspect_500: String,
    rename_500: bool,
    delete_500: String,
    stop_500: String,
    start_500: String,
    start_delay_ms: u64,
    start_delay_prefix: String,
    create_delay_ms: u64,
    create_slow_name: String,
    wait_delay_ms: u64,
    break_on_create: bool,
    break_on_rename: bool,
    exec_outputs: HashMap<String, (i64, String)>,
    last_helper_env: Vec<String>,
    helper_missing_msg: Option<String>,
    pull_hang: bool,
    stop_gone: String,
    start_no_ip: bool,
    docker_down: bool,
    net_create_timeout: bool,
}

fn err_500(msg: &str) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"message": msg})),
    )
        .into_response()
}

fn err_404() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"message": "No such container"})),
    )
        .into_response()
}

fn cname(c: &Value) -> String {
    c["Name"]
        .as_str()
        .unwrap_or("")
        .trim_start_matches('/')
        .to_owned()
}

fn find_mut<'a>(cs: &'a mut [Value], id: &str) -> Option<&'a mut Value> {
    cs.iter_mut().find(|c| c["Id"] == id || cname(c) == id)
}

fn mux_stdout(body: &str) -> Vec<u8> {
    let mut out = vec![1, 0, 0, 0];
    out.extend((body.len() as u32).to_be_bytes());
    out.extend(body.as_bytes());
    out
}

fn docker_summary(c: &Value) -> Value {
    json!({
        "Id": c["Id"],
        "Names": [c["Name"]],
        "Image": c["Config"]["Image"],
        "State": c["State"]["Status"],
        "Labels": c["Config"]["Labels"],
        "HostConfig": { "NetworkMode": c["HostConfig"]["NetworkMode"] },
        "NetworkSettings": { "Networks": c["NetworkSettings"]["Networks"] },
        "Mounts": [],
        "Ports": []
    })
}

async fn serve_mock(m: SharedMock) -> std::net::SocketAddr {
    type Q = Query<HashMap<String, String>>;
    let app = Router::new()
        .route(
            "/_ping",
            get(|State(m): State<SharedMock>| async move {
                if m.lock().unwrap().docker_down {
                    return err_500("docker down");
                }
                "OK".into_response()
            }),
        )
        .route(
            "/version",
            get(|| async {
                Json(json!({
                    "ApiVersion": "1.44",
                    "Platform": { "Name": "Docker Engine - Community" },
                    "Components": []
                }))
            }),
        )
        .route(
            "/networks",
            get(|State(m): State<SharedMock>| async move {
                let g = m.lock().unwrap();
                if g.nets_500 {
                    return err_500("networks busy");
                }
                Json(json!(g.networks)).into_response()
            }),
        )
        .route(
            "/networks/create",
            post(|State(m): State<SharedMock>| async move {
                if m.lock().unwrap().net_create_timeout {
                    std::future::pending::<()>().await;
                }
                (StatusCode::CREATED, Json(json!({"Id": "net-created"}))).into_response()
            }),
        )
        .route(
            "/networks/{id}",
            get(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>| async move {
                    let g = m.lock().unwrap();
                    g.networks
                        .iter()
                        .find(|n| n["Id"] == id.as_str() || n["Name"] == id.as_str())
                        .map(|n| Json(n.clone()).into_response())
                        .unwrap_or_else(err_404)
                },
            ),
        )
        .route(
            "/containers/json",
            get(|State(m): State<SharedMock>, Query(q): Q| async move {
                let g = m.lock().unwrap();
                if g.list_500 {
                    return err_500("containers busy");
                }
                let all = q.get("all").is_some_and(|v| v == "1" || v == "true");
                let f = q.get("filters").cloned().unwrap_or_default();
                let list: Vec<Value> = g
                    .containers
                    .iter()
                    .filter(|c| {
                        let status = c["State"]["Status"].as_str().unwrap_or("");
                        let running = c["State"]["Running"] == true;
                        let status_ok = if f.contains("\"exited\"") {
                            status == "exited"
                        } else if f.contains("\"running\"") {
                            running
                        } else {
                            all || running
                        };
                        status_ok
                            && (!f.contains("cashpilot.managed")
                                || c["Config"]["Labels"]["cashpilot.managed"] == "true")
                            && (!f.contains("cashpilot.role")
                                || !c["Config"]["Labels"]["cashpilot.role"].is_null())
                    })
                    .map(docker_summary)
                    .collect();
                Json(json!(list)).into_response()
            }),
        )
        .route(
            "/containers/create",
            post(
                |State(m): State<SharedMock>, Query(q): Q, Json(b): Json<Value>| async move {
                    let name = q["name"].clone();
                    let delay = {
                        let g = m.lock().unwrap();
                        if name == g.create_slow_name {
                            g.create_delay_ms
                        } else {
                            0
                        }
                    };
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                    let mut g = m.lock().unwrap();
                    if name == "cashpilot-fence"
                        && let Some(msg) = g.helper_missing_msg.take()
                    {
                        g.log.push(format!("create-404 {name}"));
                        return (StatusCode::NOT_FOUND, Json(json!({"message": msg})))
                            .into_response();
                    }
                    g.seq += 1;
                    let id = format!("id{}-{name}", g.seq);
                    g.log.push(format!("create {name}"));
                    if name == "cashpilot-fence" {
                        g.last_helper_env = b["Env"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .map(ToOwned::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default();
                    }
                    let net = b["HostConfig"]["NetworkMode"]
                        .as_str()
                        .unwrap_or("bridge")
                        .to_owned();
                    let mut cfg = b.clone();
                    cfg.as_object_mut().unwrap().remove("HostConfig");
                    g.containers.push(json!({
                        "Id": id,
                        "Name": format!("/{name}"),
                        "Image": "sha256:x",
                        "State": { "Status": "created", "Running": false },
                        "Config": cfg,
                        "HostConfig": b["HostConfig"],
                        "NetworkSettings": { "Networks": { net: { "NetworkID": "net-1", "IPAddress": "" } } },
                        "Mounts": []
                    }));
                    if g.break_on_create && name == "cashpilot-mysterium" {
                        g.fence_ok = false;
                    }
                    (StatusCode::CREATED, Json(json!({"Id": id}))).into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/json",
            get(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>| async move {
                    let mut g = m.lock().unwrap();
                    if !g.inspect_500.is_empty() && id.contains(&g.inspect_500) {
                        return err_500("inspect busy");
                    }
                    find_mut(&mut g.containers, &id)
                        .map(|c| Json(c.clone()).into_response())
                        .unwrap_or_else(err_404)
                },
            ),
        )
        .route(
            "/containers/{id}/start",
            post(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>| async move {
                    let delay = {
                        let mut g = m.lock().unwrap();
                        if !g.start_delay_prefix.is_empty() && id.starts_with(&g.start_delay_prefix)
                        {
                            g.log.push(format!("start-begin {id}"));
                            g.start_delay_ms
                        } else {
                            0
                        }
                    };
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                    let mut g = m.lock().unwrap();
                    if !g.start_500.is_empty() && id.contains(&g.start_500) {
                        g.log.push(format!("start-err {id}"));
                        return err_500("start refused");
                    }
                    let start_no_ip = g.start_no_ip;
                    let Some(c) = find_mut(&mut g.containers, &id) else {
                        return err_404();
                    };
                    c["State"] = json!({"Status": "running", "Running": true, "Error": ""});
                    if let Some(o) = c["NetworkSettings"]["Networks"].as_object_mut() {
                        for v in o.values_mut() {
                            v["IPAddress"] = json!(if start_no_ip { "" } else { "172.18.0.9" });
                        }
                    }
                    let entry = format!("start {} {}", cname(c), c["Id"].as_str().unwrap());
                    g.log.push(entry);
                    StatusCode::NO_CONTENT.into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/stop",
            post(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>| async move {
                    let mut g = m.lock().unwrap();
                    if !g.stop_gone.is_empty() && id.contains(&g.stop_gone) {
                        g.containers.retain(|c| c["Id"] != id.as_str());
                        g.log.push(format!("stop-404 {id}"));
                        return err_404();
                    }
                    if !g.stop_500.is_empty() && id.contains(&g.stop_500) {
                        g.log.push(format!("stop-err {id}"));
                        return err_500("stop refused");
                    }
                    let Some(c) = find_mut(&mut g.containers, &id) else {
                        return err_404();
                    };
                    c["State"] = json!({"Status": "exited", "Running": false});
                    let entry = format!("stop {}", cname(c));
                    g.log.push(entry);
                    StatusCode::NO_CONTENT.into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/restart",
            post(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>| async move {
                    let mut g = m.lock().unwrap();
                    let Some(c) = find_mut(&mut g.containers, &id) else {
                        return err_404();
                    };
                    c["State"] = json!({"Status": "running", "Running": true, "Error": ""});
                    let entry = format!("restart {} {}", cname(c), c["Id"].as_str().unwrap());
                    g.log.push(entry);
                    StatusCode::NO_CONTENT.into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/rename",
            post(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>, Query(q): Q| async move {
                    let mut g = m.lock().unwrap();
                    if g.break_on_rename {
                        g.fence_ok = false;
                    }
                    if g.rename_500 {
                        g.log.push(format!("rename-err {id}"));
                        return err_500("rename refused");
                    }
                    let Some(c) = find_mut(&mut g.containers, &id) else {
                        return err_404();
                    };
                    let entry = format!("rename {} {}", cname(c), q["name"]);
                    c["Name"] = json!(format!("/{}", q["name"]));
                    g.log.push(entry);
                    StatusCode::NO_CONTENT.into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/wait",
            post(|State(m): State<SharedMock>| async move {
                let d = m.lock().unwrap().wait_delay_ms;
                if d > 0 {
                    tokio::time::sleep(Duration::from_millis(d)).await;
                }
                Json(json!({"StatusCode": 0}))
            }),
        )
        .route(
            "/containers/{id}/logs",
            get(
                |State(m): State<SharedMock>, AxumPath(_id): AxumPath<String>| async move {
                    let g = m.lock().unwrap();
                    let ok = g.fence_ok;
                    let payload = json!({
                        "backend": "nft",
                        "ok": ok,
                        "changed": false,
                        "error": if ok { "" } else { "nft failed" },
                        "present": ok,
                        "matches": ok,
                        "counters": { "host": 0 }
                    });
                    mux_stdout(&format!("{payload}\n"))
                },
            ),
        )
        .route(
            "/containers/{id}/exec",
            post(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>| async move {
                    let mut g = m.lock().unwrap();
                    g.seq += 1;
                    let eid = format!("exec-{}-{id}", g.seq);
                    (StatusCode::CREATED, Json(json!({"Id": eid}))).into_response()
                },
            ),
        )
        .route(
            "/exec/{eid}/start",
            post(
                |State(m): State<SharedMock>, AxumPath(eid): AxumPath<String>| async move {
                    let g = m.lock().unwrap();
                    let out = g
                        .exec_outputs
                        .iter()
                        .find(|(k, _)| eid.ends_with(k.as_str()))
                        .map(|(_, (_, s))| s.clone())
                        .unwrap_or_default();
                    mux_stdout(&out)
                },
            ),
        )
        .route(
            "/exec/{eid}/json",
            get(
                |State(m): State<SharedMock>, AxumPath(eid): AxumPath<String>| async move {
                    let g = m.lock().unwrap();
                    let code = g
                        .exec_outputs
                        .iter()
                        .find(|(k, _)| eid.ends_with(k.as_str()))
                        .map(|(_, (c, _))| *c)
                        .unwrap_or(1);
                    Json(json!({"ExitCode": code}))
                },
            ),
        )
        .route(
            "/containers/{id}",
            delete(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>| async move {
                    let mut g = m.lock().unwrap();
                    if !g.delete_500.is_empty() && id.contains(&g.delete_500) {
                        g.log.push(format!("delete-err {id}"));
                        return err_500("delete refused");
                    }
                    let label = find_mut(&mut g.containers, &id)
                        .map(|c| cname(c))
                        .unwrap_or_default();
                    g.log.push(format!("delete {label}"));
                    g.containers
                        .retain(|c| c["Id"] != id.as_str() && cname(c) != id);
                    StatusCode::NO_CONTENT.into_response()
                },
            ),
        )
        .route(
            "/images/create",
            post(|State(m): State<SharedMock>| async move {
                let hang = {
                    let mut g = m.lock().unwrap();
                    g.log.push("pull".into());
                    g.pull_hang
                };
                if hang {
                    std::future::pending::<()>().await;
                }
                "{\"status\":\"ok\"}\n"
            }),
        )
        .route(
            "/images/{*r}",
            get(|AxumPath(r): AxumPath<String>| async move {
                Json(json!({
                    "Id": format!("sha256:{r}"),
                    "Config": { "Entrypoint": ["/bin/myst"], "Cmd": [] }
                }))
            }),
        )
        .route(
            "/volumes/create",
            post(|_b: Bytes| async {
                (StatusCode::CREATED, Json(json!({"Name":"v","Labels":{}})))
            }),
        )
        .route(
            "/volumes/{n}",
            get(|AxumPath(n): AxumPath<String>| async move {
                Json(json!({"Name": n, "Labels": {}}))
            }),
        )
        .with_state(m);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

fn managed_network() -> Value {
    json!({
        "Id": "net-1",
        "Name": "cashpilot-isolated",
        "Driver": "bridge",
        "Options": {
            "com.docker.network.bridge.name": "cp-isolated",
            "com.docker.network.bridge.enable_ip_masquerade": "false",
            "com.docker.network.bridge.enable_icc": "false"
        },
        "Labels": { "cashpilot.isolation": "managed" },
        "IPAM": { "Config": [{ "Subnet": "172.18.0.0/16", "Gateway": "172.18.0.1" }] },
        "Containers": {}
    })
}

fn base_mock() -> MockDocker {
    MockDocker {
        networks: vec![managed_network()],
        fence_ok: true,
        containers: vec![json!({
            "Id": "w1",
            "Name": "/cashpilot-worker",
            "Image": "sha256:w",
            "State": { "Status": "running", "Running": true },
            "Config": { "Image": "drumsergio/cashpilot-worker:test", "Labels": {} },
            "HostConfig": { "NetworkMode": "bridge" },
            "NetworkSettings": { "Networks": {} }
        })],
        ..Default::default()
    }
}

fn myst_body() -> Value {
    let d = cashpilot_worker::catalog::load(None)
        .get("mysterium")
        .unwrap()
        .data()
        .clone();
    json!({
        "image": d.pointer("/docker/image").unwrap(),
        "network_mode": "bridge",
        "env": { "UI_ADDRESS": "127.0.0.1", "UDP_PORTS": "23000:23001" },
        "command": d.pointer("/docker/command").unwrap().as_str().unwrap().replace("${UDP_PORTS}", "23000:23001"),
        "volumes": { "mysterium-data": { "bind": "/var/lib/mysterium-node", "mode": "rw" } },
        "cap_add": ["NET_ADMIN", "SETUID", "SETGID"],
        "ports": { "4449/tcp": ["127.0.0.1", 4449], "23000/udp": 23000, "23001/udp": 23001 }
    })
}

fn myst_container(id: &str, name: &str, running: bool) -> Value {
    let b = myst_body();
    json!({
        "Id": id,
        "Name": format!("/{name}"),
        "Image": "sha256:old",
        "State": { "Status": if running { "running" } else { "exited" }, "Running": running },
        "Config": {
            "Image": b["image"],
            "Env": ["UDP_PORTS=23000:23001"],
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "mysterium",
                "cashpilot.fence_gated": "true"
            }
        },
        "HostConfig": {
            "NetworkMode": "cashpilot-isolated",
            "Privileged": false,
            "CapAdd": ["NET_ADMIN", "SETUID", "SETGID"],
            "RestartPolicy": { "Name": "no" },
            "PortBindings": {
                "4449/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "4449" }],
                "23000/udp": [{ "HostPort": "23000" }],
                "23001/udp": [{ "HostPort": "23001" }]
            }
        },
        "NetworkSettings": {
            "Networks": {
                "cashpilot-isolated": { "NetworkID": "net-1", "IPAddress": "172.18.0.9" }
            }
        },
        "Mounts": []
    })
}

fn failed_start_earner(id: &str, slug: &str, instance: u64) -> Value {
    let name = if instance == 1 {
        format!("cashpilot-{slug}")
    } else {
        format!("cashpilot-{slug}-{instance}")
    };
    json!({
        "Id": id,
        "Name": format!("/{name}"),
        "Image": "sha256:e",
        "State": { "Status": "exited", "Running": false, "Error": "port conflict at boot" },
        "Config": {
            "Image": "honeygain/honeygain",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": slug,
                "cashpilot.instance": instance.to_string()
            }
        },
        "HostConfig": {
            "NetworkMode": "cashpilot-isolated",
            "RestartPolicy": { "Name": "unless-stopped" }
        },
        "NetworkSettings": {
            "Networks": { "cashpilot-isolated": { "NetworkID": "net-1", "IPAddress": "" } }
        },
        "Mounts": []
    })
}

fn running_direct_earner(id: &str, slug: &str) -> Value {
    json!({
        "Id": id,
        "Name": format!("/cashpilot-{slug}"),
        "Image": "sha256:e",
        "State": { "Status": "running", "Running": true },
        "Config": {
            "Image": "honeygain/honeygain",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": slug
            }
        },
        "HostConfig": { "NetworkMode": "bridge" },
        "NetworkSettings": {
            "Networks": { "bridge": { "NetworkID": "b", "IPAddress": "172.17.0.5" } }
        },
        "Mounts": []
    })
}

struct Harness {
    mock: SharedMock,
    state: Arc<WorkerState>,
    dir: tempfile::TempDir,
}

impl Harness {
    async fn new(mock: MockDocker, configure: impl FnOnce(&mut WorkerState)) -> Self {
        let shared = Arc::new(Mutex::new(mock));
        let addr = serve_mock(shared.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let mut st = WorkerState::new(
            WorkerAuthConfig {
                worker_key: Some(Secret::new("k")),
                fleet_key: None,
                key_pending: false,
                worker_name: "t".into(),
                worker_url: "http://127.0.0.1:1".into(),
            },
            DockerClient::new(DockerEndpoint::Tcp {
                host: addr.ip().to_string(),
                port: addr.port(),
            }),
        );
        st.data_dir = dir.path().into();
        st.hostname = "cashpilot-worker".into();
        st.helper_image = Some("drumsergio/cashpilot-worker:test".into());
        configure(&mut st);
        Self {
            mock: shared,
            state: Arc::new(st),
            dir,
        }
    }

    fn log(&self) -> Vec<String> {
        self.mock.lock().unwrap().log.clone()
    }
}

async fn post_api(st: &Arc<WorkerState>, path: &str, body: Value) -> (StatusCode, Value) {
    let resp = build_worker_router_with_state(st.clone())
        .oneshot(
            axum::http::Request::post(path)
                .header("authorization", "Bearer k")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let raw = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&raw).unwrap_or(json!(String::from_utf8_lossy(&raw))),
    )
}

// ---------------------------------------------------------------------------
// Slow failed starts must not block the guard; holds re-checked before start
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slow_failed_starts_do_not_block_guard_when_fence_breaks() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("myst-1", "cashpilot-mysterium", true));
    for i in 1..=4 {
        m.containers
            .push(failed_start_earner(&format!("fail-{i}"), "honeygain", i));
    }
    // Each failed-start retry takes 25s -> 4 retries = 100s total, well past the 30s wait.
    m.start_delay_prefix = "fail-".into();
    m.start_delay_ms = 25_000;
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.egress_detect_off = true;
    })
    .await;

    let loop_task = tokio::spawn(loops::run_docker_guard_loop(
        h.state.clone(),
        Duration::from_millis(200),
        true,
    ));

    // Wait until the first slow failed-start is actually in flight, then break the fence.
    let begin_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < begin_deadline {
        if h.log().iter().any(|l| l == "start-begin fail-1") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        h.log().iter().any(|l| l == "start-begin fail-1"),
        "expected fail-1 start to begin before breaking fence: {:?}",
        h.log()
    );
    h.mock.lock().unwrap().fence_ok = false;

    // Wait up to 35s (the first 30s wait on failed_starts + next 200ms guard pass),
    // far less than the 100s all 4 starts would take if they blocked guard_running.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(36);
    let mut stopped = false;
    while tokio::time::Instant::now() < deadline {
        if h.log().iter().any(|l| l == "stop cashpilot-mysterium") {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    loop_task.abort();
    assert!(
        stopped,
        "guard must stop Mysterium on the next pass while slow failed-starts are still running: {:?}",
        h.log()
    );
}

#[tokio::test]
async fn failed_start_rechecks_hold_before_starting_next_earner() {
    let mut m = base_mock();
    m.containers
        .push(failed_start_earner("fail-1", "honeygain", 1));
    m.containers
        .push(failed_start_earner("fail-2", "honeygain", 2));
    m.start_delay_prefix = "fail-1".into();
    m.start_delay_ms = 300;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let st = h.state.clone();
    let retries = tokio::spawn(async move { loops::start_failed_starts(&st).await });
    // While fail-1 is mid-start, record a fence-guard hold on cashpilot-honeygain-2.
    tokio::time::sleep(Duration::from_millis(80)).await;
    {
        let mut iso = h.state.isolation.lock().unwrap();
        iso.guard = json!({ "cashpilot-honeygain-2": "held by guard" });
    }
    let started = retries.await.unwrap();
    assert!(started.contains(&"cashpilot-honeygain".to_owned()));
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("start cashpilot-honeygain-2")),
        "container held while an earlier restart was waiting must not be started: {:?}",
        h.log()
    );
}

// ---------------------------------------------------------------------------
// Failed guard stop / start reporting
// ---------------------------------------------------------------------------

#[tokio::test]
async fn failed_guard_stop_reports_still_running_and_stops_other_nodes() {
    let mut m = base_mock();
    m.fence_ok = false;
    m.containers
        .push(myst_container("myst-a", "cashpilot-mysterium", true));
    m.containers
        .push(myst_container("myst-b", "cashpilot-mysterium-2", true));
    m.stop_500 = "myst-a".into();
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let held = lan_fence::guard(&h.state).await;
    let msg_a = held.get("cashpilot-mysterium").cloned().unwrap_or_default();
    assert!(
        msg_a.contains("could not be stopped") && msg_a.contains("still running"),
        "expected stop_failed hold text for myst-a, got: {msg_a}"
    );
    {
        let iso = h.state.isolation.lock().unwrap();
        let (_, wired) = iso.held_entry("cashpilot-mysterium").unwrap();
        assert_eq!(wired.unwrap()["code"], "reason.held.stop_failed");
    }
    assert!(
        h.log().iter().any(|l| l == "stop cashpilot-mysterium-2"),
        "failed stop on myst-a must not stop the pass from stopping myst-b: {:?}",
        h.log()
    );
}

#[tokio::test]
async fn failed_guard_start_records_start_failed_hold() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("myst-1", "cashpilot-mysterium", false));
    m.start_500 = "myst-1".into();
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let held = lan_fence::guard(&h.state).await;
    let msg = held.get("cashpilot-mysterium").cloned().unwrap_or_default();
    assert!(
        msg.contains("could not be started"),
        "expected start_failed hold text, got: {msg}"
    );
    let iso = h.state.isolation.lock().unwrap();
    let (_, wired) = iso.held_entry("cashpilot-mysterium").unwrap();
    assert_eq!(wired.unwrap()["code"], "reason.held.start_failed");
}

// ---------------------------------------------------------------------------
// resolve_mode short-circuits on setting "on" and .isolation_on marker
// ---------------------------------------------------------------------------

#[tokio::test]
async fn resolve_mode_short_circuits_on_setting_and_marker_without_docker_reads() {
    // 1. CASHPILOT_ISOLATION=on: failing /networks and /containers/json do not break resolve_mode.
    let mut m = base_mock();
    m.nets_500 = true;
    m.list_500 = true;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    assert_eq!(lan_fence::resolve_mode(&h.state).await.unwrap(), "on");

    // 2. CASHPILOT_ISOLATION=auto with .isolation_on marker: same short-circuit.
    let mut m2 = base_mock();
    m2.nets_500 = true;
    m2.list_500 = true;
    let h2 = Harness::new(m2, |s| s.isolation_env = "auto".into()).await;
    std::fs::write(h2.dir.path().join(".isolation_on"), "on\n").unwrap();
    assert_eq!(lan_fence::resolve_mode(&h2.state).await.unwrap(), "on");
}

// ---------------------------------------------------------------------------
// Proxied-only holds direct earners before egress lookup and fence reconcile
// ---------------------------------------------------------------------------

#[tokio::test]
async fn proxied_only_holds_direct_earners_before_fence_reconcile() {
    let mut m = base_mock();
    m.containers
        .push(running_direct_earner("hg-1", "honeygain"));
    m.create_slow_name = "cashpilot-fence".into();
    m.create_delay_ms = 500;
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.proxied_only = true;
        s.egress_detect_off = true;
    })
    .await;

    let task = tokio::spawn(loops::run_docker_guard_loop(
        h.state.clone(),
        Duration::from_secs(3600),
        true,
    ));
    for _ in 0..200 {
        if h.log().iter().any(|l| l == "create cashpilot-fence") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    task.abort();
    let log = h.log();
    let stop_idx = log
        .iter()
        .position(|l| l == "stop cashpilot-honeygain")
        .expect("direct earner must be stopped");
    let fence_idx = log
        .iter()
        .position(|l| l == "create cashpilot-fence")
        .unwrap_or(usize::MAX);
    assert!(
        stop_idx < fence_idx,
        "direct earner must be stopped before fence helper starts: {log:?}"
    );
}

// ---------------------------------------------------------------------------
// Shutdown identity restore, bounded heartbeat reconcile, inspect error clear
// ---------------------------------------------------------------------------

#[tokio::test]
async fn shutdown_during_redeploy_restores_identity_mismatch_hold() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("old-myst", "cashpilot-mysterium", false));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let id_dir = h.dir.path().join(".fence_gated_identity");
    std::fs::create_dir_all(&id_dir).unwrap();
    let text = "MISMATCH the node came up as 0xaa, expected 0xbb";
    std::fs::write(id_dir.join("cashpilot-mysterium"), text).unwrap();
    h.state.request_shutdown();

    let mut body = myst_body();
    body["expected_container"] = json!("old-myst");
    let (status, val) = post_api(&h.state, "/api/containers/mysterium/deploy", body).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{val}");
    assert_eq!(
        std::fs::read_to_string(id_dir.join("cashpilot-mysterium")).unwrap(),
        text,
        "shutdown abort must restore the identity hold file"
    );
}

#[tokio::test]
async fn heartbeat_reconcile_respects_overlap_flag() {
    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(|| async { Json(json!({"status": "ok", "fleet_exits": ["9.9.9.9"]})) }),
    );
    let ui_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_addr = ui_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(ui_listener, ui_app).await;
    });

    let mut m = base_mock();
    m.wait_delay_ms = 300;
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.ui_url = format!("http://{ui_addr}");
        s.egress_ip_override = Some("8.8.4.4".into());
    })
    .await;
    *h.state.fence.fleet_exits.lock().unwrap() = None;

    // Start an initial reconcile that will be in flight when the heartbeat delivers 9.9.9.9.
    let rec_task = tokio::spawn(loops::run_fence_reconcile_isolated(h.state.clone()));
    tokio::time::sleep(Duration::from_millis(80)).await;
    let _ = heartbeat::send_heartbeat(&h.state).await;
    rec_task.await.unwrap();

    // Wait for the coalesced follow-up pass to finish and deliver 9.9.9.9 to the helper.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if h.state.fence.reconcile_state.load(Ordering::Acquire) == lan_fence::RECONCILE_IDLE
            && h.mock
                .lock()
                .unwrap()
                .last_helper_env
                .iter()
                .any(|e| e.contains("9.9.9.9"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let env = h.mock.lock().unwrap().last_helper_env.clone();
    assert!(
        env.iter().any(|e| e.contains("9.9.9.9")),
        "new fleet exit arriving during an active reconcile must reach the helper afterwards: {env:?}"
    );
}

#[tokio::test]
async fn fleet_exits_arriving_during_start_reconcile_are_applied() {
    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(|| async { Json(json!({"status": "ok", "fleet_exits": ["9.9.9.9"]})) }),
    );
    let ui_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_addr = ui_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(ui_listener, ui_app).await;
    });

    let mut m = base_mock();
    m.wait_delay_ms = 600;
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.ui_url = format!("http://{ui_addr}");
        s.egress_ip_override = Some("8.8.4.4".into());
    })
    .await;
    *h.state.fence.fleet_exits.lock().unwrap() = None;
    let _loops = loops::spawn_background_loops(
        h.state.clone(),
        loops::LoopConfig {
            initial_docker_available: true,
            ..Default::default()
        },
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        if h.mock
            .lock()
            .unwrap()
            .last_helper_env
            .iter()
            .any(|e| e.contains("9.9.9.9"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let known = h.state.fence.fleet_exits.lock().unwrap().clone();
    let env = h.mock.lock().unwrap().last_helper_env.clone();
    assert_eq!(known, Some(vec!["9.9.9.9".to_owned()]));
    assert!(
        env.iter().any(|e| e.contains("9.9.9.9")),
        "fleet exit arriving during startup reconcile must be fenced without waiting 5 minutes: {env:?}"
    );
}

#[tokio::test]
async fn inspect_error_in_guard_skips_only_failed_node_keeps_hold_and_stops_others() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("myst-1", "cashpilot-mysterium", false));
    m.containers
        .push(myst_container("myst-2", "cashpilot-mysterium-2", true));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    lan_fence::mark_failed(&h.state, "cashpilot-mysterium", true);
    let first = lan_fence::guard(&h.state).await;
    let first_reason = first
        .get("cashpilot-mysterium")
        .expect("myst-1 must be held by failed deploy")
        .clone();
    assert!(!first.contains_key("cashpilot-mysterium-2"));

    // Now break the fence AND fail inspect on myst-1 only.
    {
        let mut g = h.mock.lock().unwrap();
        g.fence_ok = false;
        g.inspect_500 = "myst-1".into();
    }
    let second = lan_fence::guard(&h.state).await;
    assert_eq!(
        second.get("cashpilot-mysterium"),
        Some(&first_reason),
        "skipped node must keep its last held reason"
    );
    assert_eq!(
        lan_fence::status_json(&h.state)["guard"]["cashpilot-mysterium"],
        json!(first_reason),
        "status_json must retain the skipped node's last held reason"
    );
    assert!(
        second.contains_key("cashpilot-mysterium-2"),
        "other inspectable nodes must still be checked and held: {second:?}"
    );
    assert!(
        h.log().iter().any(|l| l == "stop cashpilot-mysterium-2"),
        "other inspectable running node must still be stopped when fence breaks: {:?}",
        h.log()
    );
    assert!(
        !h.log().iter().any(|l| l == "stop cashpilot-mysterium"),
        "node whose inspect failed must not be stopped: {:?}",
        h.log()
    );
    assert!(
        h.state.isolation.lock().unwrap().unfenced.is_empty(),
        "unread node must never be judged as unfenced"
    );
    // The rest of the round: a ping, a status read and a managed listing all work, and none of
    // them says anything about the node that could not be read.
    h.state.observe_docker().await;
    cashpilot_worker::read_routes::list_managed_containers_raw(&h.state)
        .await
        .unwrap();
    let unread_since = h.state.health.lock().unwrap().guard_unread_since;
    assert!(unread_since.is_some());
    assert!(
        matches!(
            h.state.health_snapshot().docker,
            cashpilot_health::Docker::Unreachable { .. }
        ),
        "an unread node must stay visible in /api/health"
    );
    // Another failed pass must not start the clock again, or it never gets past the grace time.
    let _ = lan_fence::guard(&h.state).await;
    assert_eq!(
        h.state.health.lock().unwrap().guard_unread_since,
        unread_since
    );
    h.mock.lock().unwrap().inspect_500 = String::new();
    let _ = lan_fence::guard(&h.state).await;
    assert!(matches!(
        h.state.health_snapshot().docker,
        cashpilot_health::Docker::Reachable
    ));
}

#[tokio::test]
async fn guard_stops_restarting_gated_node_when_held() {
    let mut m = base_mock();
    let mut c = myst_container("myst-1", "cashpilot-mysterium", false);
    c["State"] = json!({"Status": "restarting", "Running": false, "Restarting": true});
    c["HostConfig"]["RestartPolicy"] = json!({"Name": "always"});
    m.containers.push(c);
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let held = lan_fence::guard(&h.state).await;
    assert!(
        held.contains_key("cashpilot-mysterium"),
        "restarting node with incompatible restart policy must be held: {held:?}"
    );
    assert!(
        h.log().iter().any(|l| l == "stop cashpilot-mysterium"),
        "guard must stop a restarting gated node so Docker does not keep restarting it: {:?}",
        h.log()
    );
}

// ---------------------------------------------------------------------------
// Coverage for edge paths: rename fail, lock wait, rollback marks, identity,
// overlap, detach, startup egress, guard stop mark, list error hold clear
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rename_failure_keeps_old_gated_node_stopped_without_fence() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("old-myst", "cashpilot-mysterium", true));
    m.exec_outputs.insert(
        "old-myst".into(),
        (
            0,
            r#"{"id":"0x1111111111111111111111111111111111111111"}"#.into(),
        ),
    );
    m.rename_500 = true;
    m.break_on_rename = true;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let mut body = myst_body();
    body["expected_container"] = json!("old-myst");
    let (status, val) = post_api(&h.state, "/api/containers/mysterium/deploy", body).await;
    assert_ne!(status, StatusCode::OK, "{val}");
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("start cashpilot-mysterium")),
        "rename-failure recovery must not start old gated node without a fence: {:?}",
        h.log()
    );
}

#[tokio::test]
async fn gated_start_and_restart_wait_for_gated_lock() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("myst-1", "cashpilot-mysterium", false));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let held_lock = h.state.gated_lock.lock().await;
    let st = h.state.clone();
    let start_task =
        tokio::spawn(async move { lifecycle::start(st, "mysterium".into(), HashMap::new()).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("start cashpilot-mysterium")),
        "gated start must wait while gated_lock is held"
    );
    drop(held_lock);
    let resp = start_task.await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Restart must also wait while gated_lock is held.
    h.mock.lock().unwrap().log.clear();
    let held_lock = h.state.gated_lock.lock().await;
    let st = h.state.clone();
    let restart_task =
        tokio::spawn(
            async move { lifecycle::restart(st, "mysterium".into(), HashMap::new()).await },
        );
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !h.log().iter().any(|l| {
            l.starts_with("restart cashpilot-mysterium")
                || l.starts_with("stop cashpilot-mysterium")
                || l.starts_with("start cashpilot-mysterium")
        }),
        "gated restart must wait while gated_lock is held: {:?}",
        h.log()
    );
    drop(held_lock);
    let resp = restart_task.await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn rollback_marks_failed_when_leftover_cannot_be_removed() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("old-myst", "cashpilot-mysterium", false));
    m.start_500 = "cashpilot-mysterium".into();
    m.delete_500 = "cashpilot-mysterium".into();
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let mut body = myst_body();
    body["expected_container"] = json!("old-myst");
    let (status, _) = post_api(&h.state, "/api/containers/mysterium/deploy", body).await;
    assert_ne!(status, StatusCode::OK);
    let failed = lan_fence::deploy_failed(&h.state).unwrap();
    assert!(
        failed.contains("cashpilot-mysterium"),
        "rollback with unremovable leftover must set failed mark: {failed:?}"
    );
}

#[tokio::test]
async fn non_update_fence_drop_clears_old_failed_mark() {
    let mut m = base_mock();
    m.break_on_create = true;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    lan_fence::mark_failed(&h.state, "cashpilot-mysterium", true);

    let (status, _) = post_api(&h.state, "/api/containers/mysterium/deploy", myst_body()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let failed = lan_fence::deploy_failed(&h.state).unwrap();
    assert!(
        !failed.contains("cashpilot-mysterium"),
        "non-update fence drop must clear stale failed mark so guard can start the new node: {failed:?}"
    );
}

#[tokio::test]
async fn rollback_restores_previous_identity_file_and_hold() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("old-myst", "cashpilot-mysterium", false));
    m.start_500 = "cashpilot-mysterium".into();
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let id_dir = h.dir.path().join(".fence_gated_identity");
    std::fs::create_dir_all(&id_dir).unwrap();
    let orig = "MISMATCH the node came up as 0xaa, expected 0xbb";
    std::fs::write(id_dir.join("cashpilot-mysterium"), orig).unwrap();

    let mut body = myst_body();
    body["expected_container"] = json!("old-myst");
    let (status, _) = post_api(&h.state, "/api/containers/mysterium/deploy", body).await;
    assert_ne!(status, StatusCode::OK);
    assert_eq!(
        std::fs::read_to_string(id_dir.join("cashpilot-mysterium")).unwrap(),
        orig,
        "rollback must restore previous identity record"
    );
}

#[tokio::test]
async fn redeploy_refuses_running_gated_node_when_identity_unreadable() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("old-myst", "cashpilot-mysterium", true));
    // exec returns non-zero (no identity output).
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let mut body = myst_body();
    body["expected_container"] = json!("old-myst");
    let (status, val) = post_api(&h.state, "/api/containers/mysterium/deploy", body).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{val}");
    assert!(
        val.to_string().contains("identity could not be read"),
        "expected unreadable identity refusal, got: {val}"
    );
}

#[tokio::test]
async fn redeploy_remembers_running_node_identity_for_guard_comparison() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("old-myst", "cashpilot-mysterium", true));
    m.exec_outputs.insert(
        "old-myst".into(),
        (
            0,
            r#"{"id":"0x1111111111111111111111111111111111111111"}"#.into(),
        ),
    );
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let mut body = myst_body();
    body["expected_container"] = json!("old-myst");
    let (status, val) = post_api(&h.state, "/api/containers/mysterium/deploy", body).await;
    assert_eq!(status, StatusCode::OK, "{val}");
    let remembered = std::fs::read_to_string(
        h.dir
            .path()
            .join(".fence_gated_identity")
            .join("cashpilot-mysterium"),
    )
    .unwrap();
    assert_eq!(
        remembered.trim(),
        "0x1111111111111111111111111111111111111111"
    );
}

#[tokio::test]
async fn overlap_flag_skips_second_concurrent_reconcile() {
    let mut m = base_mock();
    m.wait_delay_ms = 250;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let st1 = h.state.clone();
    let t1 = tokio::spawn(loops::run_fence_reconcile_isolated(st1));
    tokio::time::sleep(Duration::from_millis(40)).await;
    // Three overlapping requests during one pass must wait for the coalesced follow-up pass
    // they joined and run only ONE extra pass (never four).
    let joined: Vec<_> = (0..3)
        .map(|_| tokio::spawn(loops::run_fence_reconcile_isolated(h.state.clone())))
        .collect();
    t1.await.unwrap();
    for j in joined {
        j.await.unwrap();
    }
    assert_eq!(
        h.state.fence.reconcile_state.load(Ordering::Acquire),
        lan_fence::RECONCILE_IDLE
    );
    assert_eq!(
        h.log()
            .iter()
            .filter(|l| *l == "create cashpilot-fence")
            .count(),
        2,
        "multiple overlapping requests during one pass must coalesce into exactly one follow-up pass"
    );
}

#[tokio::test]
async fn enable_disconnect_still_cleans_up_helper() {
    let mut m = base_mock();
    m.wait_delay_ms = 250;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let st = h.state.clone();
    let req =
        tokio::spawn(async move { post_api(&st, "/api/isolation", json!({"enable": true})).await });
    tokio::time::sleep(Duration::from_millis(60)).await;
    req.abort();
    // Wait for detached enable task to finish and remove cashpilot-fence.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if h.log().iter().any(|l| l == "delete cashpilot-fence") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        h.log().iter().any(|l| l == "delete cashpilot-fence"),
        "detached enable must still remove cashpilot-fence after caller disconnects"
    );
}

#[tokio::test]
async fn gated_start_disconnect_still_cleans_up_helper() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("myst-1", "cashpilot-mysterium", false));
    m.wait_delay_ms = 250;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let st = h.state.clone();
    let req =
        tokio::spawn(async move { lifecycle::start(st, "mysterium".into(), HashMap::new()).await });
    tokio::time::sleep(Duration::from_millis(60)).await;
    req.abort();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if h.log().iter().any(|l| l == "delete cashpilot-fence") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        h.log().iter().any(|l| l == "delete cashpilot-fence"),
        "detached gated start must still remove cashpilot-fence after caller disconnects"
    );
}

#[tokio::test]
async fn startup_looks_up_egress_ip_before_first_reconcile_without_ui_url() {
    let h = Harness::new(base_mock(), |s| {
        s.isolation_env = "on".into();
        s.ui_url.clear();
        s.egress_ip_override = Some("8.8.4.4".into());
    })
    .await;

    let task = tokio::spawn(loops::run_docker_guard_loop(
        h.state.clone(),
        Duration::from_secs(3600),
        true,
    ));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if h.log().iter().any(|l| l == "delete cashpilot-fence") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    task.abort();
    let env = h.mock.lock().unwrap().last_helper_env.clone();
    assert!(
        env.iter().any(|e| e == "FENCE_EGRESS=8.8.4.4"),
        "first reconcile must receive egress IP even with CASHPILOT_UI_URL unset: {env:?}"
    );
}

#[tokio::test]
async fn settle_checks_guard_stopped_since_even_after_fence_recovers() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("old-myst", "cashpilot-mysterium", true));
    m.exec_outputs.insert(
        "old-myst".into(),
        (
            0,
            r#"{"id":"0x1111111111111111111111111111111111111111"}"#.into(),
        ),
    );
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.settle_poll_interval = Duration::from_millis(20);
        s.settle_grace = Duration::from_millis(200);
    })
    .await;

    let st = h.state.clone();
    let mock_ref = h.mock.clone();
    let mut body = myst_body();
    body["expected_container"] = json!("old-myst");
    body["settle_seconds"] = json!(1.0);
    let deploy_task =
        tokio::spawn(async move { post_api(&st, "/api/containers/mysterium/deploy", body).await });
    for _ in 0..500 {
        if mock_ref
            .lock()
            .unwrap()
            .log
            .iter()
            .any(|l| l.starts_with("start cashpilot-mysterium"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Break fence -> guard stops the new node -> IMMEDIATELY restore fence before settle polls!
    mock_ref.lock().unwrap().fence_ok = false;
    let _ = lan_fence::guard(&h.state).await;
    mock_ref.lock().unwrap().fence_ok = true;

    let (status, val) = deploy_task.await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{val}");
    assert_eq!(val["detail"]["error"], "image_update_unverified", "{val}");
    assert!(
        val["detail"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("its guard stopped the container"),
        "settle must still attribute stop to guard even after fence recovers: {val}"
    );
}

#[tokio::test]
async fn guard_clears_previous_holds_when_container_list_fails() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("myst-1", "cashpilot-mysterium", false));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    lan_fence::mark_failed(&h.state, "cashpilot-mysterium", true);
    assert!(!lan_fence::guard(&h.state).await.is_empty());

    h.mock.lock().unwrap().list_500 = true;
    let _ = lan_fence::guard(&h.state).await;
    assert_eq!(lan_fence::status_json(&h.state)["guard"], json!({}));
}

async fn raw_stalling_server(reply: &'static str) -> std::net::SocketAddr {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                if !reply.is_empty() {
                    let _ = sock.write_all(reply.as_bytes()).await;
                }
                tokio::time::sleep(Duration::from_secs(600)).await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn pull_image_times_out_without_headers() {
    let addr = raw_stalling_server("").await;
    let client = DockerClient::new(DockerEndpoint::Tcp {
        host: addr.ip().to_string(),
        port: addr.port(),
    })
    .with_timeout(Duration::from_millis(500));
    let res = tokio::time::timeout(Duration::from_secs(5), client.pull_image("a/b:1")).await;
    assert!(
        matches!(res, Ok(Err(cashpilot_worker_runtime::DockerError::Timeout))),
        "pull_image must time out when response headers never arrive: {res:?}"
    );
}

#[tokio::test]
async fn pull_image_times_out_when_error_body_stalls() {
    let addr = raw_stalling_server("HTTP/1.1 500 Err\r\nContent-Length: 50\r\n\r\n{").await;
    let client = DockerClient::new(DockerEndpoint::Tcp {
        host: addr.ip().to_string(),
        port: addr.port(),
    })
    .with_timeout(Duration::from_millis(500));
    let res = tokio::time::timeout(Duration::from_secs(5), client.pull_image("a/b:1")).await;
    assert!(
        matches!(res, Ok(Err(cashpilot_worker_runtime::DockerError::Timeout))),
        "pull_image must time out when an error response body stalls: {res:?}"
    );
}

#[tokio::test]
async fn pull_image_times_out_when_stream_stalls() {
    let addr = raw_stalling_server("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n").await;
    let client = DockerClient::new(DockerEndpoint::Tcp {
        host: addr.ip().to_string(),
        port: addr.port(),
    })
    .with_timeout(Duration::from_millis(500));
    let res = tokio::time::timeout(Duration::from_secs(5), client.pull_image("a/b:1")).await;
    assert!(
        matches!(res, Ok(Err(cashpilot_worker_runtime::DockerError::Timeout))),
        "pull_image must time out when a 200 stream stalls: {res:?}"
    );
}

#[tokio::test]
async fn missing_helper_image_is_pulled_once_for_docker_and_proxy_404() {
    for missing_msg in [
        "No such image: drumsergio/cashpilot-worker:test",
        "owner policy could not resolve image \"drumsergio/cashpilot-worker:test\" referenced by container",
    ] {
        let mut m = base_mock();
        // Worker container absent -> helper_image falls back to state.helper_image.
        m.containers.clear();
        m.helper_missing_msg = Some(missing_msg.to_owned());
        let h = Harness::new(m, |s| {
            s.isolation_env = "on".into();
            s.egress_detect_off = true;
        })
        .await;
        let _ = lan_fence::reconcile(&h.state).await;
        let log = h.log();
        assert_eq!(
            log.iter().filter(|l| *l == "pull").count(),
            1,
            "missing helper image ({missing_msg}) must be pulled once: {log:?}"
        );
        assert_eq!(
            log.iter()
                .filter(|l| *l == "create cashpilot-fence")
                .count(),
            1,
            "helper container must be created after pulling ({missing_msg}): {log:?}"
        );
        assert_eq!(
            lan_fence::status_json(&h.state)["fence"]["state"],
            "applied",
            "fence must reach applied state after pull+create ({missing_msg})"
        );
    }
}

#[tokio::test]
async fn hung_helper_pull_does_not_block_guard_stopping_gated_node() {
    let mut m = base_mock();
    m.containers.retain(|c| c["Id"] != "w1");
    m.containers
        .push(myst_container("myst-1", "cashpilot-mysterium", true));
    m.fence_ok = false;
    m.pull_hang = true;
    m.helper_missing_msg = Some("No such image: drumsergio/cashpilot-worker:test".into());
    let h = Harness::new(m, |s| {
        s.docker = s.docker.clone().with_timeout(Duration::from_secs(1));
        s.isolation_env = "on".into();
        s.egress_detect_off = true;
    })
    .await;
    let loop_task = tokio::spawn(loops::run_docker_guard_loop(
        h.state.clone(),
        Duration::from_millis(250),
        true,
    ));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut stopped = false;
    while tokio::time::Instant::now() < deadline {
        if h.log().iter().any(|l| l == "stop cashpilot-mysterium") {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    loop_task.abort();
    assert!(
        stopped,
        "running gated node without a fence must be stopped promptly even when helper image pull hangs: {:?}",
        h.log()
    );
}

#[tokio::test]
async fn hold_direct_earners_runs_within_30s_when_guard_hangs() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("myst-1", "cashpilot-mysterium", false));
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.proxied_only = true;
        s.egress_detect_off = true;
    })
    .await;
    let loop_task = tokio::spawn(loops::run_docker_guard_loop(
        h.state.clone(),
        Duration::from_millis(500),
        true,
    ));
    tokio::time::sleep(Duration::from_millis(400)).await;
    // Make the next guard pass hang in the fence helper, then bring up a direct earner.
    h.mock.lock().unwrap().wait_delay_ms = 60_000;
    tokio::time::sleep(Duration::from_millis(600)).await;
    h.mock
        .lock()
        .unwrap()
        .containers
        .push(running_direct_earner("hg-1", "honeygain"));
    let t0 = tokio::time::Instant::now();
    let mut stopped_at = None;
    while t0.elapsed() < Duration::from_secs(34) {
        if h.log().iter().any(|l| l == "stop cashpilot-honeygain") {
            stopped_at = Some(t0.elapsed());
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    loop_task.abort();
    assert!(
        stopped_at.is_some_and(|d| d < Duration::from_secs(33)),
        "direct earner must be held within 30s even while guard hangs; stopped_at={stopped_at:?}, log={:?}",
        h.log()
    );
}

#[tokio::test]
async fn container_gone_during_guard_stop_leaves_no_hold() {
    let mut m = base_mock();
    m.fence_ok = false;
    m.containers
        .push(myst_container("myst-1", "cashpilot-mysterium", true));
    m.stop_gone = "myst-1".into();
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let first = lan_fence::guard(&h.state).await;
    let second = lan_fence::guard(&h.state).await;
    assert!(
        first.is_empty(),
        "container that is already gone during stop must give no hold: {first:?}"
    );
    assert!(second.is_empty(), "second pass must stay empty: {second:?}");
}

#[tokio::test]
async fn inspect_error_in_guard_clears_stale_unfenced_list() {
    let mut m = base_mock();
    let mut old = myst_container("myst-1", "cashpilot-mysterium", true);
    old["HostConfig"]["NetworkMode"] = json!("host");
    m.containers.push(old);
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let _ = lan_fence::guard(&h.state).await;
    assert_eq!(h.state.isolation.lock().unwrap().unfenced.len(), 1);
    h.mock.lock().unwrap().inspect_500 = "myst-1".into();
    let _ = lan_fence::guard(&h.state).await;
    assert_eq!(
        h.state.isolation.lock().unwrap().unfenced.len(),
        0,
        "inspect error in guard must clear stale unfenced list"
    );
}

#[tokio::test]
async fn proxied_only_holds_direct_earners_before_reconcile_after_docker_recovers() {
    let mut m = base_mock();
    m.docker_down = true;
    m.containers
        .push(running_direct_earner("hg-1", "honeygain"));
    m.create_slow_name = "cashpilot-fence".into();
    m.create_delay_ms = 250;
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.proxied_only = true;
        s.egress_detect_off = true;
    })
    .await;

    // Start in monitor-only mode (Docker initially unavailable), then bring Docker back.
    let loop_task = tokio::spawn(loops::run_docker_guard_loop(
        h.state.clone(),
        Duration::from_millis(150),
        false,
    ));
    tokio::time::sleep(Duration::from_millis(80)).await;
    {
        let mut g = h.mock.lock().unwrap();
        // Reset log and re-add the running direct earner so recovery sees it fresh.
        g.log.clear();
        g.containers.retain(|c| c["Id"] != "hg-1");
        g.containers
            .push(running_direct_earner("hg-1", "honeygain"));
        g.docker_down = false;
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if h.log().iter().any(|l| l == "create cashpilot-fence") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    loop_task.abort();
    let log = h.log();
    let stop_pos = log.iter().position(|l| l == "stop cashpilot-honeygain");
    let fence_pos = log.iter().position(|l| l == "create cashpilot-fence");
    assert!(
        stop_pos.is_some() && fence_pos.is_some() && stop_pos < fence_pos,
        "direct earner must be stopped before fence helper starts after Docker recovery: {log:?}"
    );
}

#[tokio::test]
async fn apply_fence_prefixes_bad_subnet_and_docker_timeout() {
    // 1. Bad subnet on managed network -> prefixed with "The LAN fence could not be applied on this host:"
    let mut m = base_mock();
    m.networks = vec![json!({
        "Id": "net-bad",
        "Name": "cashpilot-isolated",
        "Driver": "bridge",
        "Options": {
            "com.docker.network.bridge.name": "cp-isolated",
            "com.docker.network.bridge.enable_ip_masquerade": "false",
            "com.docker.network.bridge.enable_icc": "false"
        },
        "Labels": { "cashpilot.isolation": "managed" },
        "IPAM": { "Config": [] },
        "Containers": {}
    })];
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let err = lan_fence::apply_fence(&h.state).await.unwrap_err();
    assert!(
        err.to_string()
            .starts_with("The LAN fence could not be applied on this host: "),
        "bad subnet error must carry 3.x prefix, got: {err}"
    );

    // 2. Docker timeout during ensure_network -> prefixed with "The LAN fence could not be applied on this host:"
    let mut m2 = base_mock();
    m2.networks.clear();
    m2.net_create_timeout = true;
    let h2 = Harness::new(m2, |s| {
        s.docker = s.docker.clone().with_timeout(Duration::from_millis(300));
        s.isolation_env = "on".into();
    })
    .await;
    let err2 = lan_fence::apply_fence(&h2.state).await.unwrap_err();
    assert!(
        err2.to_string()
            .starts_with("The LAN fence could not be applied on this host: "),
        "Docker timeout error must carry 3.x prefix, got: {err2}"
    );
}

#[tokio::test]
async fn stop_failed_reason_translates_inner_reason_in_active_locale() {
    let translated = cashpilot_worker::i18n::with_locale("es", async {
        let inner =
            cashpilot_worker::state::HeldReason::coded("reason.fence.incomplete", json!({}));
        cashpilot_worker::state::HeldReason::stop_failed(&inner, "HTTP 500")
    })
    .await;
    assert!(
        !translated.text.contains("the LAN fence is not complete"),
        "inner reason must be translated in Spanish, not English: {}",
        translated.text
    );
    assert!(
        !translated.text.contains("could not be stopped"),
        "outer stop_failed reason must be translated in Spanish: {}",
        translated.text
    );
    assert!(translated.text.contains("HTTP 500"), "{}", translated.text);
}

#[tokio::test]
async fn reconcile_drop_guard_is_disarmed_on_normal_exit() {
    let h = Harness::new(base_mock(), |s| s.isolation_env = "on".into()).await;
    let gen_before = *h.state.fence.reconcile_done.borrow();
    assert!(loops::run_fence_reconcile_isolated(h.state.clone()).await);
    h.state
        .drain_background_rounds(tokio::time::Instant::now() + Duration::from_secs(5))
        .await;
    let gen_after = *h.state.fence.reconcile_done.borrow();
    assert_eq!(
        gen_after,
        gen_before + 1,
        "normal reconcile exit must disarm ReconcileStateGuard so reconcile_done increments once"
    );
    assert_eq!(
        h.state.fence.reconcile_state.load(Ordering::Acquire),
        lan_fence::RECONCILE_IDLE
    );
}

#[tokio::test]
async fn guard_stop_not_found_on_other_problem_leaves_no_hold() {
    let mut m = base_mock();
    // Fence is healthy; container is running with a failed-deploy mark so guard stops it
    // via the non-fence `problem` branch.
    m.containers
        .push(myst_container("myst-1", "cashpilot-mysterium", true));
    m.stop_gone = "myst-1".into();
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    lan_fence::mark_failed(&h.state, "cashpilot-mysterium", true);
    let held = lan_fence::guard(&h.state).await;
    assert!(
        held.is_empty(),
        "404 on guard_stop for a non-fence problem must skip the gone container: {held:?}"
    );
    assert!(
        h.state.isolation.lock().unwrap().guard_reasons.is_empty(),
        "guard_reasons must stay empty when stopped container is already gone"
    );
}

#[tokio::test]
async fn guard_stop_not_found_after_unattached_start_leaves_no_hold() {
    let mut m = base_mock();
    m.containers
        .push(myst_container("myst-1", "cashpilot-mysterium", false));
    // Start succeeds, but leaves IPAddress empty on cashpilot-isolated so started_unattached_reason fires.
    m.start_no_ip = true;
    m.stop_gone = "myst-1".into();
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let held = lan_fence::guard(&h.state).await;
    assert!(
        held.is_empty(),
        "404 on guard_stop after unattached start must skip the gone container: {held:?}"
    );
    assert!(
        h.state.isolation.lock().unwrap().guard_reasons.is_empty(),
        "guard_reasons must stay empty when unattached container is already gone"
    );
    assert!(
        !lan_fence::deploy_failed(&h.state)
            .unwrap()
            .contains("cashpilot-mysterium"),
        "gone container must not be marked failed after 404 stop"
    );
}

#[tokio::test]
async fn helper_create_non_image_404_does_not_pull_image() {
    let mut m = base_mock();
    m.containers.clear();
    m.helper_missing_msg = Some("No such network: custom-missing-net".into());
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.egress_detect_off = true;
    })
    .await;
    let _ = lan_fence::reconcile(&h.state).await;
    let log = h.log();
    assert_eq!(
        log.iter().filter(|l| *l == "pull").count(),
        0,
        "non-image 404 on helper create must not trigger pull_image: {log:?}"
    );
    assert_eq!(
        log.iter()
            .filter(|l| *l == "create-404 cashpilot-fence")
            .count(),
        1,
        "helper create must have seen the 404 once: {log:?}"
    );
}
