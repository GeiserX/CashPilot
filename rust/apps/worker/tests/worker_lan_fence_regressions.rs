//! Regression and fault-injection tests for the LAN fence, fence guard,
//! rollback gating, swallowed Docker errors, and isolation check.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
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
    WorkerAuthConfig, WorkerState, build_worker_router_with_state, lan_fence, loops, read_routes,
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
    apply_ok: Option<bool>,
    apply_repairs: bool,
    break_on_create: bool,
    stop_304: bool,
    start_no_ip: bool,
    ping_500: bool,
    is_podman: bool,
    list_500: bool,
    list_500_after: Option<usize>,
    list_calls: usize,
    nets_500: bool,
    net_inspect_500: bool,
    inspect_500: String,
    net_create_500: String,
    disconnect_500: bool,
    create_delay_ms: u64,
    create_slow_name: String,
    wait_delay_ms: u64,
    helper_exit_code: i64,
    discover_reply: Value,
    test_reply: Value,
    read_seq: Vec<Value>,
    exec_outputs: HashMap<String, (i64, String)>,
    archive_files: HashMap<(String, String), Vec<u8>>,
    last_helper_env: Vec<String>,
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

/// Real Docker `/containers/json` summary: State string, HostConfig with NetworkMode only, no Config.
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

fn tar_single_file(name: &str, content: &[u8]) -> Vec<u8> {
    let mut header = [0u8; 512];
    let name_bytes = name.as_bytes();
    header[..name_bytes.len()].copy_from_slice(name_bytes);
    header[100..108].copy_from_slice(b"0000600\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    let size_oct = format!("{:011o}\0", content.len());
    header[124..136].copy_from_slice(size_oct.as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].copy_from_slice(b"        ");
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    let cksum = format!("{sum:06o}\0 ");
    header[148..156].copy_from_slice(cksum.as_bytes());

    let mut out = Vec::with_capacity(1024 + content.len() + 1024);
    out.extend_from_slice(&header);
    out.extend_from_slice(content);
    let rem = content.len() % 512;
    if rem != 0 {
        out.extend(std::iter::repeat_n(0u8, 512 - rem));
    }
    out.extend(std::iter::repeat_n(0u8, 1024));
    out
}

async fn serve_mock(m: SharedMock) -> std::net::SocketAddr {
    type Q = Query<HashMap<String, String>>;
    let app = Router::new()
        .route(
            "/_ping",
            get(|State(m): State<SharedMock>| async move {
                if m.lock().unwrap().ping_500 {
                    return err_500("daemon down");
                }
                "OK".into_response()
            }),
        )
        .route(
            "/version",
            get(|State(m): State<SharedMock>| async move {
                let platform = if m.lock().unwrap().is_podman {
                    "Podman Engine"
                } else {
                    "Docker Engine - Community"
                };
                Json(json!({
                    "ApiVersion": "1.44",
                    "Platform": { "Name": platform },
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
            post(
                |State(m): State<SharedMock>, Json(b): Json<Value>| async move {
                    let mut g = m.lock().unwrap();
                    if !g.net_create_500.is_empty() {
                        let e = g.net_create_500.clone();
                        return err_500(&e);
                    }
                    g.seq += 1;
                    let id = format!("net-new-{}", g.seq);
                    let mut b2 = b.clone();
                    b2["Id"] = json!(id);
                    b2["IPAM"] =
                        json!({"Config":[{"Subnet":"172.18.0.0/16","Gateway":"172.18.0.1"}]});
                    b2["Containers"] = json!({});
                    g.networks.push(b2);
                    g.log.push("net-create".into());
                    (StatusCode::CREATED, Json(json!({"Id": id}))).into_response()
                },
            ),
        )
        .route(
            "/networks/{id}",
            get(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>| async move {
                    let g = m.lock().unwrap();
                    if g.net_inspect_500 {
                        return err_500("network inspect busy");
                    }
                    g.networks
                        .iter()
                        .find(|n| n["Id"] == id.as_str() || n["Name"] == id.as_str())
                        .map(|n| Json(n.clone()).into_response())
                        .unwrap_or_else(err_404)
                },
            )
            .delete(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>| async move {
                    let mut g = m.lock().unwrap();
                    g.log.push(format!("net-delete {id}"));
                    g.networks.retain(|n| n["Id"] != id.as_str());
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .route(
            "/networks/{id}/connect",
            post(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>| async move {
                    m.lock().unwrap().log.push(format!("net-connect {id}"));
                    StatusCode::OK
                },
            ),
        )
        .route(
            "/networks/{id}/disconnect",
            post(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>| async move {
                    let mut g = m.lock().unwrap();
                    g.log.push(format!("net-disconnect {id}"));
                    if g.disconnect_500 {
                        return err_500("disconnect refused");
                    }
                    StatusCode::OK.into_response()
                },
            ),
        )
        .route(
            "/containers/json",
            get(|State(m): State<SharedMock>, Query(q): Q| async move {
                let mut g = m.lock().unwrap();
                g.list_calls += 1;
                if g.list_500
                    || g.list_500_after
                        .is_some_and(|after| g.list_calls > after)
                {
                    return err_500("containers busy");
                }
                let all = q.get("all").is_some_and(|v| v == "1" || v == "true");
                let f = q.get("filters").cloned().unwrap_or_default();
                let list: Vec<Value> = g
                    .containers
                    .iter()
                    .filter(|c| {
                        (all || c["State"]["Running"] == true)
                            && (!f.contains("cashpilot.managed")
                                || c["Config"]["Labels"]["cashpilot.managed"] == "true")
                            && (!f.contains("cashpilot.role")
                                || !c["Config"]["Labels"]["cashpilot.role"].is_null())
                            && (!f.contains("cashpilot.proxy")
                                || !c["Config"]["Labels"]["cashpilot.proxy"].is_null())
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
                    if g.containers.iter().any(|c| cname(c) == name) {
                        return (
                            StatusCode::CONFLICT,
                            Json(json!({"message": format!("Conflict. The container name \"/{name}\" is already in use")})),
                        )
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
                    let mut g = m.lock().unwrap();
                    let no_ip = g.start_no_ip;
                    let Some(c) = find_mut(&mut g.containers, &id) else {
                        return err_404();
                    };
                    c["State"] = json!({"Status": "running", "Running": true});
                    if !no_ip
                        && let Some(o) = c["NetworkSettings"]["Networks"].as_object_mut()
                    {
                        for v in o.values_mut() {
                            v["IPAddress"] = json!("172.18.0.9");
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
                    let Some(c) = find_mut(&mut g.containers, &id) else {
                        return err_404();
                    };
                    c["State"] = json!({"Status": "exited", "Running": false});
                    let entry = format!("stop {}", cname(c));
                    g.log.push(entry);
                    if g.stop_304 {
                        StatusCode::NOT_MODIFIED.into_response()
                    } else {
                        StatusCode::NO_CONTENT.into_response()
                    }
                },
            ),
        )
        .route(
            "/containers/{id}/rename",
            post(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>, Query(q): Q| async move {
                    let mut g = m.lock().unwrap();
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
                let (d, code) = {
                    let g = m.lock().unwrap();
                    (g.wait_delay_ms, g.helper_exit_code)
                };
                if d > 0 {
                    tokio::time::sleep(Duration::from_millis(d)).await;
                }
                Json(json!({"StatusCode": code}))
            }),
        )
        .route(
            "/containers/{id}/logs",
            get(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>| async move {
                    let mut g = m.lock().unwrap();
                    let cmd = find_mut(&mut g.containers, &id)
                        .map(|c| c["Config"]["Cmd"].to_string())
                        .unwrap_or_default();
                    let payload = if id.contains("cashpilot-fence") {
                        let is_apply = cmd.contains("apply");
                        if is_apply && g.apply_repairs {
                            g.fence_ok = true;
                        }
                        if !is_apply && !g.read_seq.is_empty() {
                            g.read_seq.remove(0)
                        } else {
                            let ok = if is_apply {
                                g.apply_ok.unwrap_or(g.fence_ok)
                            } else {
                                g.fence_ok
                            };
                            json!({
                                "backend": "nft",
                                "ok": ok,
                                "changed": false,
                                "error": if ok { "" } else { "nft failed" },
                                "present": ok,
                                "matches": ok,
                                "counters": { "host": 0 }
                            })
                        }
                    } else if cmd.contains("discover") {
                        g.discover_reply.clone()
                    } else if !g.test_reply.is_null() {
                        g.test_reply.clone()
                    } else {
                        let env_targets = find_mut(&mut g.containers, &id)
                            .and_then(|c| c["Config"]["Env"].as_array())
                            .and_then(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .find_map(|s| s.strip_prefix("PROBE_TARGETS="))
                            })
                            .and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok())
                            .unwrap_or_default();
                        let results: Vec<bool> = env_targets
                            .iter()
                            .map(|t| t["group"].as_str() == Some("internet"))
                            .collect();
                        json!({"results": results})
                    };
                    mux_stdout(&format!("{payload}\n"))
                },
            ),
        )
        .route(
            "/containers/{id}/archive",
            get(
                |State(m): State<SharedMock>, AxumPath(id): AxumPath<String>, Query(q): Q| async move {
                    let path = q.get("path").cloned().unwrap_or_default();
                    let g = m.lock().unwrap();
                    if let Some(bytes) = g.archive_files.get(&(id, path)) {
                        (StatusCode::OK, bytes.clone()).into_response()
                    } else {
                        err_404()
                    }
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
                    let label = find_mut(&mut g.containers, &id)
                        .map(|c| cname(c))
                        .unwrap_or_default();
                    g.log.push(format!("delete {label}"));
                    g.containers
                        .retain(|c| c["Id"] != id.as_str() && cname(c) != id);
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .route("/images/create", post(|| async { "{\"status\":\"ok\"}\n" }))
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
            post(|_b: Bytes| async { (StatusCode::CREATED, Json(json!({"Name":"v","Labels":{}}))) }),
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

fn mysterium_deploy_body() -> Value {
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

fn old_mysterium(running: bool) -> Value {
    let b = mysterium_deploy_body();
    json!({
        "Id": "old-myst",
        "Name": "/cashpilot-mysterium",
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

fn earner_container(cap_net_admin: bool, net: &str) -> Value {
    json!({
        "Id": "e1",
        "Name": "/cashpilot-honeygain",
        "Image": "sha256:h",
        "State": { "Status": "running", "Running": true },
        "Config": {
            "Image": "honeygain/honeygain",
            "Labels": { "cashpilot.managed": "true", "cashpilot.service": "honeygain" }
        },
        "HostConfig": {
            "NetworkMode": net,
            "Privileged": false,
            "CapAdd": if cap_net_admin { json!(["NET_ADMIN"]) } else { Value::Null }
        },
        "NetworkSettings": {
            "Networks": { net: { "NetworkID": "b", "IPAddress": "172.17.0.5" } }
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

fn replace_mysterium_body() -> Value {
    let mut b = mysterium_deploy_body();
    b["expected_container"] = json!("old-myst");
    b
}

const MYST_DEPLOY: &str = "/api/containers/mysterium/deploy";

// ---------------------------------------------------------------------------
// 1. Rollback gating, gated_lock, failed marks, identity, settle
// ---------------------------------------------------------------------------

#[tokio::test]
async fn deploy_over_old_gated_node_succeeds_behind_confirmed_fence() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    m.exec_outputs.insert(
        "old-myst".into(),
        (
            0,
            r#"{"id":"0x1111111111111111111111111111111111111111"}"#.into(),
        ),
    );
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let (status, val) = post_api(&h.state, MYST_DEPLOY, replace_mysterium_body()).await;
    assert_eq!(status, StatusCode::OK, "{val}");
}

#[tokio::test]
async fn rollback_keeps_old_gated_node_stopped_when_fence_drops_during_image_update() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    m.exec_outputs.insert(
        "old-myst".into(),
        (
            0,
            r#"{"id":"0x1111111111111111111111111111111111111111"}"#.into(),
        ),
    );
    m.break_on_create = true;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let mut body = replace_mysterium_body();
    body["settle_seconds"] = json!(1.0);
    let (status, val) = post_api(&h.state, MYST_DEPLOY, body).await;
    assert_ne!(status, StatusCode::OK, "{val}");
    assert!(
        !h.log()
            .iter()
            .any(|l| l.contains("start") && l.contains("old-myst")),
        "old gated node must never start without a confirmed fence: {:?}",
        h.log()
    );
    assert!(
        val.to_string()
            .contains("is kept stopped until the LAN fence is complete again"),
        "expected truthful rollback message, got {val}"
    );
}

#[tokio::test]
async fn non_update_fence_drop_between_create_and_start_keeps_new_node_stopped() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    m.exec_outputs.insert(
        "old-myst".into(),
        (
            0,
            r#"{"id":"0x1111111111111111111111111111111111111111"}"#.into(),
        ),
    );
    m.break_on_create = true;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let (status, val) = post_api(&h.state, MYST_DEPLOY, replace_mysterium_body()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{val}");
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("start cashpilot-mysterium")),
        "neither old nor new gated node may start when fence drops: {:?}",
        h.log()
    );
    assert!(
        h.mock
            .lock()
            .unwrap()
            .containers
            .iter()
            .any(|c| cname(c) == "cashpilot-mysterium" && c["Id"] != "old-myst"),
        "newly created gated container should stay stopped for the guard"
    );
}

#[tokio::test]
async fn deploy_holds_gated_lock_while_running() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    m.exec_outputs.insert(
        "old-myst".into(),
        (
            0,
            r#"{"id":"0x1111111111111111111111111111111111111111"}"#.into(),
        ),
    );
    m.create_slow_name = "cashpilot-mysterium".into();
    m.create_delay_ms = 500;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let st = h.state.clone();
    let task =
        tokio::spawn(async move { post_api(&st, MYST_DEPLOY, replace_mysterium_body()).await });
    for _ in 0..400 {
        if h.log().iter().any(|l| l.starts_with("rename")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let held = h.state.gated_lock.try_lock().is_err();
    let _ = task.await;
    assert!(
        held,
        "deploy must hold gated_lock while replacing a gated node"
    );
}

#[tokio::test]
async fn guard_does_not_start_half_made_node_during_deploy() {
    let mut m = base_mock();
    m.create_slow_name = "cashpilot-fence".into();
    m.create_delay_ms = 250;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let st = h.state.clone();
    let task =
        tokio::spawn(async move { post_api(&st, MYST_DEPLOY, mysterium_deploy_body()).await });
    for _ in 0..1000 {
        if h.log().iter().any(|l| l == "create cashpilot-mysterium") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let _ = lan_fence::guard(&h.state).await;
    let (status, val) = task.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{val}");
    assert_eq!(
        h.log()
            .iter()
            .filter(|l| l.starts_with("start cashpilot-mysterium"))
            .count(),
        1,
        "guard and deploy must not both start the node"
    );
}

#[tokio::test]
async fn good_deploy_clears_failed_mark() {
    let h = Harness::new(base_mock(), |s| s.isolation_env = "on".into()).await;
    lan_fence::mark_failed(&h.state, "cashpilot-mysterium", true);
    let (status, val) = post_api(&h.state, MYST_DEPLOY, mysterium_deploy_body()).await;
    assert_eq!(status, StatusCode::OK, "{val}");
    let held = lan_fence::guard(&h.state).await;
    assert!(
        held.is_empty(),
        "good deploy must clear failed mark: {held:?}"
    );
}

#[tokio::test]
async fn redeploy_over_stopped_node_lifts_identity_mismatch_hold() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(false));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let id_dir = h.dir.path().join(".fence_gated_identity");
    std::fs::create_dir_all(&id_dir).unwrap();
    std::fs::write(
        id_dir.join("cashpilot-mysterium"),
        "MISMATCH the node came up as 0xaa, expected 0xbb",
    )
    .unwrap();
    let (status, val) = post_api(&h.state, MYST_DEPLOY, replace_mysterium_body()).await;
    assert_eq!(status, StatusCode::OK, "{val}");
    let held = lan_fence::guard(&h.state).await;
    assert!(
        held.is_empty(),
        "redeploy must lift identity mismatch hold: {held:?}"
    );
}

#[tokio::test]
async fn deploy_with_list_of_ports_passes_both_ports_to_gated_node() {
    let h = Harness::new(base_mock(), |s| s.isolation_env = "on".into()).await;
    let mut body = mysterium_deploy_body();
    body["ports"] = json!({
        "4449/tcp": [["127.0.0.1", 4449], ["127.0.0.1", 14449]],
        "23000/udp": 23000,
        "23001/udp": 23001
    });
    let (status, val) = post_api(&h.state, MYST_DEPLOY, body).await;
    assert_eq!(status, StatusCode::OK, "{val}");
    let created = h
        .mock
        .lock()
        .unwrap()
        .containers
        .iter()
        .find(|c| cname(c) == "cashpilot-mysterium")
        .cloned()
        .unwrap();
    let bindings = created["HostConfig"]["PortBindings"]["4449/tcp"]
        .as_array()
        .unwrap();
    assert_eq!(bindings.len(), 2, "both port bindings must be preserved");
}

// ---------------------------------------------------------------------------
// 2. Swallowed Docker errors & status code preservation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_error_must_not_turn_legacy_mode_into_on() {
    let mut m = base_mock();
    m.networks.clear();
    m.containers.push(earner_container(false, "bridge"));
    let h = Harness::new(m, |_| {}).await;
    assert_eq!(lan_fence::resolve_mode(&h.state).await.unwrap(), "legacy");
    h.mock.lock().unwrap().list_500 = true;
    let during = lan_fence::resolve_mode(&h.state).await;
    assert!(during.is_err(), "list error must fail resolve_mode");
    h.mock.lock().unwrap().list_500 = false;
    assert_eq!(lan_fence::resolve_mode(&h.state).await.unwrap(), "legacy");
    assert!(!h.dir.path().join(".isolation_on").exists());
}

#[tokio::test]
async fn network_list_error_must_not_delete_own_network() {
    let h = Harness::new(base_mock(), |s| s.isolation_env = "on".into()).await;
    h.mock.lock().unwrap().nets_500 = true;
    let res = lan_fence::apply_fence(&h.state).await;
    assert!(res.is_err());
    assert!(
        !h.log().iter().any(|l| l.starts_with("net-delete")),
        "transient /networks error must never delete cashpilot-isolated: {:?}",
        h.log()
    );
}

#[tokio::test]
async fn network_create_api_error_reason_reaches_caller_as_409() {
    let mut m = base_mock();
    m.networks.clear();
    m.net_create_500 = "all predefined address pools have been fully subnetted".into();
    let h = Harness::new(m, |_| {}).await;
    let (status, val) = post_api(&h.state, "/api/isolation", json!({"enable": true})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{val}");
    assert!(
        val.to_string().contains("address pools"),
        "expected real Docker error in detail, got {val}"
    );
}

#[tokio::test]
async fn inspect_error_aborts_guard_without_stopping_healthy_node() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    assert!(lan_fence::guard(&h.state).await.is_empty());
    h.mock.lock().unwrap().inspect_500 = "old-myst".into();
    let _ = lan_fence::guard(&h.state).await;
    assert!(
        !h.log().iter().any(|l| l.starts_with("stop")),
        "inspect error must abort guard pass without stopping healthy node: {:?}",
        h.log()
    );
}

#[tokio::test]
async fn reconcile_container_list_error_records_fence_failed() {
    let mut m = base_mock();
    // 1st list is resolve_mode, 2nd is reattach, 3rd is reconcile's post-apply listing.
    m.list_500_after = Some(2);
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let status = lan_fence::reconcile(&h.state).await;
    assert_eq!(status["fence"]["state"], "failed", "{status}");
}

#[tokio::test]
async fn guard_clears_previous_holds_when_docker_fails() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(false));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    lan_fence::mark_failed(&h.state, "cashpilot-mysterium", true);
    assert!(!lan_fence::guard(&h.state).await.is_empty());
    assert!(
        lan_fence::status_json(&h.state)["guard"]
            .as_object()
            .is_some_and(|g| !g.is_empty())
    );
    h.mock.lock().unwrap().ping_500 = true;
    let _ = lan_fence::guard(&h.state).await;
    assert_eq!(lan_fence::status_json(&h.state)["guard"], json!({}));
}

#[tokio::test]
async fn reattach_skips_connect_when_disconnect_fails() {
    let mut m = base_mock();
    let mut stale = earner_container(false, "cashpilot-isolated");
    stale["State"] = json!({"Status": "exited", "Running": false});
    stale["NetworkSettings"]["Networks"]["cashpilot-isolated"]["NetworkID"] = json!("stale-net-id");
    m.containers.push(stale);
    m.disconnect_500 = true;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let _ = lan_fence::apply_fence(&h.state).await.unwrap();
    assert!(h.log().iter().any(|l| l.starts_with("net-disconnect")));
    assert!(
        !h.log().iter().any(|l| l.starts_with("net-connect")),
        "connect must not run after disconnect fails: {:?}",
        h.log()
    );
}

// ---------------------------------------------------------------------------
// 3. Detached reconcile, isolation_check inspect, IPv6, fleet_exits, helper_image, tunnels
// ---------------------------------------------------------------------------

#[tokio::test]
async fn null_fleet_exits_reply_does_not_mark_exits_complete() {
    let h = Harness::new(base_mock(), |_| {}).await;
    *h.state.fence.fleet_exits.lock().unwrap() = None;
    lan_fence::apply_fleet_exits_reply(&h.state, &json!({"fleet_exits": null}));
    let exits = lan_fence::exit_env(&h.state).await;
    assert!(
        !exits.complete,
        "null fleet_exits must leave complete=false"
    );
}

#[tokio::test]
async fn slow_reconcile_completes_in_background_after_30s_wait() {
    let mut m = base_mock();
    m.create_slow_name = "cashpilot-fence".into();
    m.create_delay_ms = 14_000;
    m.wait_delay_ms = 18_000;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let loop_task = tokio::spawn(loops::run_docker_guard_loop(
        h.state.clone(),
        Duration::from_secs(3600),
        true,
    ));
    tokio::time::sleep(Duration::from_secs(34)).await;
    loop_task.abort();
    assert_eq!(
        lan_fence::status_json(&h.state)["fence"]["state"],
        "applied",
        "detached reconcile must finish even past 30s wait"
    );
}

#[tokio::test]
async fn isolation_check_inspects_containers_and_sees_host_net_admin() {
    let mut m = base_mock();
    m.containers.push(earner_container(true, "host"));
    m.discover_reply = json!({"candidates": [], "resolvers": [], "addresses_left_out": []});
    m.test_reply = json!({"results": []});
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let (status, val) = post_api(&h.state, "/api/isolation-check", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{val}");
    assert!(
        val["findings"].to_string().contains("NET_ADMIN"),
        "expected NET_ADMIN finding from inspected container: {val}"
    );
}

// Only macOS gives its loopback interface a link-local address (`fe80::1%lo0`).
#[cfg(target_os = "macos")]
#[test]
fn link_local_ipv6_probe_connects_by_interface_name() {
    let listener = std::net::TcpListener::bind("[fe80::1%1]:0").expect("bind [fe80::1%1]:0");
    let port = listener.local_addr().unwrap().port();
    let scoped = "fe80::1%lo0";
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-worker"))
        .args(["isolation-probe", "test"])
        .env(
            "PROBE_TARGETS",
            json!([{"group": "host", "host": scoped, "port": port, "label": "ll"}]).to_string(),
        )
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("true"),
        "scoped link-local probe {scoped}:{port} should connect: {text}"
    );
}

#[tokio::test]
async fn helper_image_falls_back_to_published_worker_image() {
    let mut m = base_mock();
    m.containers.clear();
    let h = Harness::new(m, |s| {
        s.helper_image = None;
        s.isolation_env = "on".into();
        s.version = "4.0.0".into();
    })
    .await;
    let res = lan_fence::apply_fence(&h.state).await;
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(
        lan_fence::helper_image(&h.state, false).await,
        None,
        "fallback=false must still return None without own container or CASHPILOT_HELPER_IMAGE"
    );
}

#[tokio::test]
async fn tunnel_env_reads_secret_files_for_socks5_wireguard_and_tailscale() {
    let mut m = base_mock();
    let mk_tunnel = |id: &str, name: &str, ip: &str| {
        json!({
            "Id": id,
            "Name": format!("/{name}"),
            "Image": "sha256:t",
            "State": { "Status": "running", "Running": true },
            "Config": {
                "Image": "cashpilot-tunnel",
                "Labels": {
                    "cashpilot.managed": "true",
                    "cashpilot.role": "tunnel"
                }
            },
            "HostConfig": { "NetworkMode": "cashpilot-isolated" },
            "NetworkSettings": {
                "Networks": {
                    "cashpilot-isolated": { "NetworkID": "net-1", "IPAddress": ip }
                }
            }
        })
    };
    m.containers
        .push(mk_tunnel("t-socks", "cashpilot-tunnel-p1", "172.18.0.20"));
    m.containers
        .push(mk_tunnel("t-wg", "cashpilot-tunnel-p2", "172.18.0.21"));
    m.containers
        .push(mk_tunnel("t-ts", "cashpilot-tunnel-p3", "172.18.0.22"));
    m.archive_files.insert(
        ("t-socks".into(), "/run/cashpilot-secret/kind".into()),
        tar_single_file("kind", b"socks5\n"),
    );
    m.archive_files.insert(
        ("t-socks".into(), "/run/cashpilot-secret/proxy_ip".into()),
        tar_single_file("proxy_ip", b"198.51.100.10\n"),
    );
    m.archive_files.insert(
        ("t-socks".into(), "/run/cashpilot-secret/proxy_port".into()),
        tar_single_file("proxy_port", b"1080\n"),
    );
    m.archive_files.insert(
        ("t-wg".into(), "/run/cashpilot-secret/kind".into()),
        tar_single_file("kind", b"wireguard\n"),
    );
    m.archive_files.insert(
        ("t-wg".into(), "/run/cashpilot-secret/proxy_ip".into()),
        tar_single_file("proxy_ip", b"198.51.100.20\n"),
    );
    m.archive_files.insert(
        ("t-wg".into(), "/run/cashpilot-secret/proxy_port".into()),
        tar_single_file("proxy_port", b"51820\n"),
    );
    m.archive_files.insert(
        ("t-ts".into(), "/run/cashpilot-secret/kind".into()),
        tar_single_file("kind", b"tailscale\n"),
    );
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    lan_fence::apply_fence(&h.state).await.unwrap();
    let env = h.mock.lock().unwrap().last_helper_env.clone();
    let tunnels = env
        .iter()
        .find_map(|e| e.strip_prefix("FENCE_TUNNELS="))
        .unwrap_or("");
    assert_eq!(
        tunnels,
        "172.18.0.20:tcp:198.51.100.10:1080,172.18.0.21:udp:198.51.100.20:51820,172.18.0.22:udp"
    );
}

// ---------------------------------------------------------------------------
// 4. Fence apply, attachment, cleanup, counter proof, restore hold, and off-mode
// ---------------------------------------------------------------------------

#[tokio::test]
async fn failed_fence_apply_records_state_failed_not_applied() {
    let mut m = base_mock();
    m.apply_ok = Some(false);
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let res = lan_fence::apply_fence(&h.state).await;
    assert!(res.is_err());
    assert_eq!(lan_fence::status_json(&h.state)["fence"]["state"], "failed");
}

#[tokio::test]
async fn started_gated_node_without_network_address_is_refused() {
    let mut m = base_mock();
    m.start_no_ip = true;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let (status, val) = post_api(&h.state, MYST_DEPLOY, mysterium_deploy_body()).await;
    assert_ne!(
        status,
        StatusCode::OK,
        "unattached gated node must fail: {val}"
    );
    assert!(
        val.to_string().contains("cashpilot-isolated"),
        "expected network attachment error, got {val}"
    );
}

#[tokio::test]
async fn fence_helper_container_is_removed_on_success_and_failure() {
    let h = Harness::new(base_mock(), |s| s.isolation_env = "on".into()).await;
    lan_fence::apply_fence(&h.state).await.unwrap();
    assert!(
        h.log().iter().any(|l| l == "delete cashpilot-fence"),
        "helper must be deleted after success"
    );
    assert!(
        !h.mock
            .lock()
            .unwrap()
            .containers
            .iter()
            .any(|c| cname(c) == "cashpilot-fence")
    );

    h.mock.lock().unwrap().helper_exit_code = 1;
    let _ = lan_fence::apply_fence(&h.state).await;
    assert_eq!(
        h.log()
            .iter()
            .filter(|l| *l == "delete cashpilot-fence")
            .count(),
        2,
        "helper must also be deleted after non-zero exit"
    );
}

#[tokio::test]
async fn isolation_check_unchanged_fence_counter_is_not_proof() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    m.discover_reply = json!({
        "candidates": [
            {"group": "host", "host": "192.168.1.1", "port": 22, "label": "host", "ok": true}
        ],
        "resolvers": [],
        "addresses_left_out": []
    });
    // Leave test_reply as Null so the mock matches PROBE_TARGETS length (internet=true, others=false).
    // Both before and after fence reads report identical counter host=0 (no hit!).
    m.read_seq = vec![
        json!({"backend": "nft", "ok": true, "changed": false, "error": "", "present": true, "matches": true, "counters": {"host": 0}}),
        json!({"backend": "nft", "ok": true, "changed": false, "error": "", "present": true, "matches": true, "counters": {"host": 0}}),
    ];
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let (status, val) = post_api(&h.state, "/api/isolation-check", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{val}");
    assert_eq!(val["status"], "exposed", "{val}");
    assert!(
        val["findings"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|f| f["kind"] == "fence_not_hit")),
        "unchanged counter must emit fence_not_hit finding: {val}"
    );
    assert!(
        val["fence"]["ranges"]
            .as_array()
            .is_some_and(|arr| arr.iter().all(|r| r["proven"] == false)),
        "unchanged counter must never mark ranges proven: {val}"
    );
}

#[tokio::test]
async fn managed_network_with_bad_options_is_refused_before_apply() {
    let mut m = base_mock();
    m.networks[0]["Options"]["com.docker.network.bridge.enable_icc"] = json!("true");
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let err = lan_fence::apply_fence(&h.state).await.unwrap_err();
    assert!(
        err.to_string().contains("enable_icc") || err.to_string().contains("container"),
        "expected option mismatch refusal, got {err}"
    );
}

#[tokio::test]
async fn guard_holds_and_stops_gated_container_during_unfinished_restore() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    std::fs::write(h.dir.path().join(".restore_unfinished"), "mysterium\n").unwrap();
    let held = lan_fence::guard(&h.state).await;
    assert!(
        held.contains_key("cashpilot-mysterium"),
        "guard must hold container during unfinished restore"
    );
    assert!(
        h.log().iter().any(|l| l == "stop cashpilot-mysterium"),
        "guard must stop running container during unfinished restore"
    );
    // Structured held_reason must appear alongside held in /api/containers listing.
    let rows = read_routes::list_managed_containers(&h.state)
        .await
        .unwrap();
    let myst = rows
        .iter()
        .find(|r| r["name"] == "cashpilot-mysterium")
        .unwrap();
    assert!(myst["held"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(
        myst["held_reason"]["code"],
        "reason.held.restore_unfinished"
    );
}

#[tokio::test]
async fn reconcile_in_off_mode_reduces_fence_with_filter_zero() {
    let h = Harness::new(base_mock(), |s| s.isolation_env = "off".into()).await;
    let status = lan_fence::reconcile(&h.state).await;
    assert_eq!(status["mode"], "off");
    assert_eq!(status["fence"]["state"], "reduced", "{status}");
    let env = h.mock.lock().unwrap().last_helper_env.clone();
    assert!(
        env.iter().any(|e| e == "FENCE_FILTER=0"),
        "off mode must reduce fence with FENCE_FILTER=0: {env:?}"
    );
}

#[tokio::test]
async fn guard_never_starts_user_stopped_gated_container() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(false));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    std::fs::write(
        h.dir.path().join(".fence_gated_stopped"),
        "cashpilot-mysterium\n",
    )
    .unwrap();
    let _ = lan_fence::guard(&h.state).await;
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("start cashpilot-mysterium")),
        "guard must not start a user-stopped gated container"
    );
}

#[tokio::test]
async fn gated_start_block_reason_tracks_fence_state() {
    let mut m = base_mock();
    m.fence_ok = false;
    let myst = old_mysterium(false);
    m.containers.push(myst.clone());
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    assert!(
        lan_fence::gated_start_block_reason(&h.state, &myst, "mysterium")
            .await
            .is_some()
    );
    h.mock.lock().unwrap().fence_ok = true;
    assert!(
        lan_fence::gated_start_block_reason(&h.state, &myst, "mysterium")
            .await
            .is_none()
    );
}

#[tokio::test]
async fn guard_skips_start_while_gated_lock_held_but_still_stops_when_fence_breaks() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(false));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let lock = h.state.gated_lock.lock().await;
    let _ = lan_fence::guard(&h.state).await;
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("start cashpilot-mysterium")),
        "guard must not start an exited node while gated_lock is held"
    );
    // Even while gated_lock is held, a running node must still be stopped if the fence breaks.
    h.mock.lock().unwrap().containers[1]["State"] = json!({"Status": "running", "Running": true});
    h.mock.lock().unwrap().fence_ok = false;
    let _ = lan_fence::guard(&h.state).await;
    drop(lock);
    assert!(
        h.log().iter().any(|l| l == "stop cashpilot-mysterium"),
        "guard must still stop a running gated node when the fence breaks during a deploy"
    );
}

#[tokio::test]
async fn settle_marks_guard_stop_during_image_update_as_unverified_fence_failure() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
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
    let mut body = replace_mysterium_body();
    body["settle_seconds"] = json!(1.0);
    let deploy_task = tokio::spawn(async move { post_api(&st, MYST_DEPLOY, body).await });
    // Wait until the new container starts, then break the fence and run guard so it stops the new node.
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
    mock_ref.lock().unwrap().fence_ok = false;
    let _ = lan_fence::guard(&h.state).await;
    let (status, val) = deploy_task.await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{val}");
    assert_eq!(val["detail"]["error"], "image_update_unverified", "{val}");
    assert!(
        val["detail"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("while the LAN fence was not complete"),
        "expected fence failure attribution, got {val}"
    );
}

// ---------------------------------------------------------------------------
// 5. Deploy fence gate edge cases (network list/read errors, on+old earner, Podman)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn deploy_refuses_on_network_list_error() {
    let mut m = base_mock();
    m.nets_500 = true;
    let h = Harness::new(m, |_| {}).await;
    let (status, val) = post_api(&h.state, MYST_DEPLOY, mysterium_deploy_body()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{val}");
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("create cashpilot-mysterium")),
        "must refuse before creating container"
    );
}

#[tokio::test]
async fn deploy_refuses_on_network_read_error() {
    let mut m = base_mock();
    m.net_inspect_500 = true;
    let h = Harness::new(m, |_| {}).await;
    let (status, val) = post_api(&h.state, MYST_DEPLOY, mysterium_deploy_body()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{val}");
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("create cashpilot-mysterium")),
        "must refuse before creating container"
    );
}

#[tokio::test]
async fn deploy_with_isolation_on_and_old_bridge_earner_fences_new_deploy() {
    let mut m = base_mock();
    m.networks.clear();
    m.containers.push(earner_container(false, "bridge"));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let (status, val) = post_api(&h.state, MYST_DEPLOY, mysterium_deploy_body()).await;
    assert_eq!(status, StatusCode::OK, "{val}");
    assert!(
        h.log().iter().any(|l| l == "net-create"),
        "isolation=on must create cashpilot-isolated even with an old bridge earner"
    );
    let created = h
        .mock
        .lock()
        .unwrap()
        .containers
        .iter()
        .find(|c| cname(c) == "cashpilot-mysterium")
        .cloned()
        .unwrap();
    assert_eq!(created["HostConfig"]["NetworkMode"], "cashpilot-isolated");
}

#[tokio::test]
async fn deploy_with_podman_and_isolation_on_refuses_before_creating() {
    let mut m = base_mock();
    m.is_podman = true;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let (status, val) = post_api(&h.state, MYST_DEPLOY, mysterium_deploy_body()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{val}");
    assert!(
        val.to_string().contains("Podman"),
        "expected Podman refusal, got {val}"
    );
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("create cashpilot-mysterium")),
        "must refuse before creating container"
    );
}

// A Windows `Instant` counts from boot, so a fresh CI machine cannot go back ten minutes.
#[cfg(not(windows))]
#[tokio::test]
async fn fence_managed_listing_outage_shows_in_health_and_clears_on_recovery() {
    let h = Harness::new(base_mock(), |s| s.isolation_env = "on".into()).await;
    // Initial ping succeeds: healthy.
    let (s0, before) = health(h.state.clone()).await;
    assert_eq!(s0, StatusCode::OK, "{before}");
    assert_eq!(before["status"], "ok", "{before}");

    // Fence listing fails while /_ping still answers 200 OK -> Managed listing outage opens
    // and shows as degraded / 503 in /api/health once past the grace window.
    h.mock.lock().unwrap().list_500 = true;
    let _ = lan_fence::guard(&h.state).await;
    {
        let mut tracker = h.state.health.lock().unwrap();
        assert_eq!(
            tracker.docker_listing_failed,
            Some(cashpilot_worker::state::ListingOutageScope::Managed),
            "fence listing failure must open Managed listing outage"
        );
        assert!(tracker.docker_unreachable_since.is_some());
        // Age the recorded outage past the health grace window to verify /api/health flips to 503.
        let Some(aged) = std::time::Instant::now().checked_sub(Duration::from_secs(605)) else {
            return;
        };
        tracker.docker_unreachable_since = Some(aged);
    }
    let (s1, during) = health(h.state.clone()).await;
    assert_eq!(
        s1,
        StatusCode::SERVICE_UNAVAILABLE,
        "fence managed-listing outage must show in /api/health: {during}"
    );

    // Docker listing recovers -> fence pass clears the Managed outage and /api/health returns 200 ok.
    h.mock.lock().unwrap().list_500 = false;
    let _ = lan_fence::guard(&h.state).await;
    let (s2, after) = health(h.state.clone()).await;
    assert_eq!(
        s2,
        StatusCode::OK,
        "fence managed-listing recovery must clear /api/health outage: {after}"
    );
    assert_eq!(after["status"], "ok", "{after}");

    // An open Status-scoped listing outage must NOT be cleared by a Managed-scoped fence listing.
    h.state
        .record_listing_result::<()>(&Err(cashpilot_worker_runtime::DockerError::Connect(
            "status down".into(),
        )));
    if let Some(aged) = std::time::Instant::now().checked_sub(Duration::from_secs(605)) {
        h.state.health.lock().unwrap().docker_unreachable_since = Some(aged);
    }
    let _ = lan_fence::guard(&h.state).await;
    let (s3, still_down) = health(h.state.clone()).await;
    assert_eq!(
        s3,
        StatusCode::SERVICE_UNAVAILABLE,
        "Managed listing must not clear an open Status outage: {still_down}"
    );
}

#[tokio::test]
async fn gated_start_times_out_when_gated_lock_held_past_start_wait() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(false));
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.start_wait = Duration::from_millis(120);
    })
    .await;
    let _held = h.state.gated_lock.lock().await;
    let (status, val) = tokio::time::timeout(
        Duration::from_secs(2),
        post_api(&h.state, "/api/containers/mysterium/start", json!({})),
    )
    .await
    .expect("start must time out on gated_lock within start_wait");
    assert_eq!(status, StatusCode::CONFLICT, "{val}");
    assert_eq!(
        val["detail"], "mysterium was not started: the LAN fence could not be read (timed out)",
        "{val}"
    );
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("start cashpilot-mysterium")),
        "timed-out start must never start earner: {:?}",
        h.log()
    );
}

#[tokio::test]
async fn gated_start_times_out_when_fence_helper_lock_held_past_start_wait() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(false));
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.start_wait = Duration::from_millis(120);
    })
    .await;
    let _held = h.state.fence.helper_lock.lock().await;
    let (status, val) = tokio::time::timeout(
        Duration::from_secs(2),
        post_api(&h.state, "/api/containers/mysterium/start", json!({})),
    )
    .await
    .expect("start must time out on fence.helper_lock within start_wait");
    assert_eq!(status, StatusCode::CONFLICT, "{val}");
    assert_eq!(
        val["detail"], "mysterium was not started: the LAN fence could not be read (timed out)",
        "{val}"
    );
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("start cashpilot-mysterium")),
        "timed-out start must never start earner: {:?}",
        h.log()
    );
}

#[tokio::test]
async fn gated_start_times_out_when_fence_helper_stalls_and_cleans_up_without_starting() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(false));
    m.wait_delay_ms = 2_000;
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.start_wait = Duration::from_secs(1);
        s.fence.helper_timeout = Duration::from_millis(150);
    })
    .await;
    std::fs::write(
        h.dir.path().join(".fence_gated_stopped"),
        "cashpilot-mysterium\n",
    )
    .unwrap();
    let (status, val) = tokio::time::timeout(
        Duration::from_secs(2),
        post_api(&h.state, "/api/containers/mysterium/start", json!({})),
    )
    .await
    .expect("start must time out on slow fence helper within helper_timeout");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{val}");
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("start cashpilot-mysterium")),
        "timed-out start must never start earner without its fence: {:?}",
        h.log()
    );
    assert!(
        !h.mock
            .lock()
            .unwrap()
            .containers
            .iter()
            .any(|c| cname(c) == "cashpilot-fence"),
        "timed-out start must clean up fence helper container"
    );
    assert!(
        lan_fence::user_stopped(h.dir.path()).contains("cashpilot-mysterium"),
        "timed-out start must not clear .fence_gated_stopped"
    );
}

#[tokio::test]
async fn gated_start_succeeds_on_slow_box_after_owner_stop() {
    // 20 s scaled to 1 s: create 0.6 s + run 0.6 s = 1.2 s > 1 s lock-wait limit,
    // while each helper phase stays within helper_timeout (2 s).
    let mut m = base_mock();
    m.containers.push(old_mysterium(false));
    m.create_slow_name = "cashpilot-fence".into();
    m.create_delay_ms = 600;
    m.wait_delay_ms = 600;
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.start_wait = Duration::from_secs(1);
        s.fence.helper_timeout = Duration::from_secs(2);
    })
    .await;
    std::fs::write(
        h.dir.path().join(".fence_gated_stopped"),
        "cashpilot-mysterium\n",
    )
    .unwrap();
    let (status, val) = tokio::time::timeout(
        Duration::from_secs(5),
        post_api(&h.state, "/api/containers/mysterium/start", json!({})),
    )
    .await
    .expect("slow-box start must complete");
    assert_eq!(status, StatusCode::OK, "{val}");
    assert_eq!(val["status"], "started", "{val}");
    assert!(
        h.log()
            .iter()
            .any(|l| l.starts_with("start cashpilot-mysterium")),
        "slow-box start after owner stop must start earner: {:?}",
        h.log()
    );
    assert!(
        !lan_fence::user_stopped(h.dir.path()).contains("cashpilot-mysterium"),
        "successful start must clear .fence_gated_stopped"
    );
}

#[tokio::test]
async fn gated_start_shares_one_wait_budget_across_service_and_gated_locks() {
    const START_WAIT: Duration = Duration::from_secs(2);
    let mut m = base_mock();
    m.containers.push(old_mysterium(false));
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.start_wait = START_WAIT;
    })
    .await;
    let route = cashpilot_worker::guards::route_lock(&h.state, "mysterium");
    let route_guard = route.clone().lock_owned().await;
    // The gated lock stays taken until the start has answered.
    let _gated = h.state.gated_lock.lock().await;
    let idle = Arc::strong_count(&route);
    let st_bg = h.state.clone();
    let start = tokio::spawn(async move {
        post_api(&st_bg, "/api/containers/mysterium/start", json!({})).await
    });
    // The start takes its own handle on the service lock right after it has set its deadline.
    tokio::time::timeout(Duration::from_secs(20), async {
        while Arc::strong_count(&route) == idle {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("start must reach the service lock");
    tokio::time::sleep(START_WAIT / 2).await;
    drop(route_guard);
    let released = std::time::Instant::now();
    let (status, val) = tokio::time::timeout(Duration::from_secs(20), start)
        .await
        .expect("start must honor one shared start_wait budget")
        .unwrap();
    // With a new budget for the gated lock, the answer could not come before START_WAIT.
    assert!(
        released.elapsed() < START_WAIT,
        "the gated lock got a budget of its own: {:?}",
        released.elapsed()
    );
    assert_eq!(status, StatusCode::CONFLICT, "{val}");
    assert_eq!(
        val["detail"], "mysterium was not started: the LAN fence could not be read (timed out)",
        "{val}"
    );
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("start cashpilot-mysterium")),
        "timed-out start must never start earner: {:?}",
        h.log()
    );
}

#[cfg(not(windows))]
#[tokio::test]
async fn guard_ping_500_preserves_outage_in_health() {
    let mut m = base_mock();
    m.ping_500 = true;
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.ui_url = String::new();
    })
    .await;
    h.state
        .set_docker_unreachable_for(Duration::from_secs(11 * 60));
    let _ = lan_fence::guard(&h.state).await;
    let resp = build_worker_router_with_state(h.state.clone())
        .oneshot(
            axum::http::Request::get("/api/health")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "guard ping 500 must preserve aged outage in /api/health"
    );
}

async fn health(st: Arc<WorkerState>) -> (StatusCode, Value) {
    let resp = build_worker_router_with_state(st)
        .oneshot(
            axum::http::Request::get("/api/health")
                .header("authorization", "Bearer k")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let raw = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice::<Value>(&raw).unwrap())
}

#[tokio::test]
async fn ping_outage_ages_through_working_docker_answers_until_a_ping_works() {
    let mut m = base_mock();
    m.ping_500 = true;
    let h = Harness::new(m, |s| s.ui_url = String::new()).await;
    // One round of the guard loop, then every kind of answer that ends other outages.
    let round = || async {
        h.state.observe_docker().await;
        let _ = lan_fence::guard(&h.state).await;
        let _ = loops::start_failed_starts(&h.state).await;
        let listed = cashpilot_worker::read_routes::list_managed_containers(&h.state).await;
        assert!(listed.is_ok(), "Docker still lists");
        let (_, listed) = cashpilot_worker::status::collect_heartbeat_containers(&h.state).await;
        assert!(listed, "Docker still lists");
        h.state.record_docker_result(&Ok(()));
    };
    round().await;
    let first = h.state.health.lock().unwrap().docker_unreachable_since;
    assert!(first.is_some(), "the failed ping must open an outage");
    round().await;
    round().await;
    assert_eq!(
        h.state.health.lock().unwrap().docker_unreachable_since,
        first,
        "a working answer must not restart the clock of a ping outage"
    );

    h.state
        .set_docker_unreachable_for(Duration::from_secs(11 * 60));
    round().await;
    let (status, during) = health(h.state.clone()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{during}");

    // A listing outage that comes and goes leaves the ping outage open.
    h.state
        .record_listing_result::<()>(&Err(cashpilot_worker_runtime::DockerError::Timeout));
    h.state.record_listing_result(&Ok(()));
    let (status, during) = health(h.state.clone()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{during}");

    h.mock.lock().unwrap().ping_500 = false;
    h.state.observe_docker().await;
    let (status, after) = health(h.state.clone()).await;
    assert_eq!(status, StatusCode::OK, "{after}");
}

#[tokio::test]
async fn failed_start_retry_respects_start_wait_when_gated_lock_held() {
    let mut m = base_mock();
    let mut myst = old_mysterium(false);
    myst["State"]["Status"] = json!("exited");
    myst["State"]["Error"] = json!("port already allocated");
    myst["HostConfig"]["RestartPolicy"] = json!({"Name": "unless-stopped"});
    m.containers.push(myst);
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        s.start_wait = Duration::from_millis(120);
    })
    .await;
    let _held = h.state.gated_lock.lock().await;
    let started =
        tokio::time::timeout(Duration::from_secs(2), loops::start_failed_starts(&h.state))
            .await
            .expect("start_failed_starts must time out on gated_lock within start_wait");
    assert!(started.is_empty(), "must not start while gated_lock held");
    assert!(
        !h.log()
            .iter()
            .any(|l| l.starts_with("start cashpilot-mysterium")),
        "timed-out retry must not start earner"
    );
}

#[tokio::test]
async fn only_if_running_stop_304_refuses_replacement_and_restores_identity() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    m.exec_outputs.insert(
        "old-myst".into(),
        (
            0,
            r#"{"id":"0x1111111111111111111111111111111111111111"}"#.into(),
        ),
    );
    m.stop_304 = true;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let id_dir = h.dir.path().join(".fence_gated_identity");
    std::fs::create_dir_all(&id_dir).unwrap();
    let id_path = id_dir.join("cashpilot-mysterium");
    let before_record = "MISMATCH previous hold";
    std::fs::write(&id_path, before_record).unwrap();
    h.state.fence.mismatch_held.lock().unwrap().insert(
        "cashpilot-mysterium".into(),
        cashpilot_worker::state::HeldReason {
            text: "held before deploy".into(),
            wire: None,
        },
    );

    let before_mysterium: Vec<(String, String)> = h
        .mock
        .lock()
        .unwrap()
        .containers
        .iter()
        .filter(|c| cname(c).contains("mysterium"))
        .map(|c| (cname(c), c["Id"].as_str().unwrap_or("").to_owned()))
        .collect();
    assert_eq!(
        before_mysterium,
        vec![("cashpilot-mysterium".to_owned(), "old-myst".to_owned())]
    );

    let mut body = replace_mysterium_body();
    body["only_if_running"] = json!(true);
    let (status, val) = post_api(&h.state, MYST_DEPLOY, body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{val}");
    assert_eq!(val["detail"]["error"], "container_stopped", "{val}");

    // The earner container was neither renamed nor replaced/started (ignore firewall helper entries).
    assert!(
        !h.log().iter().any(|l| {
            (l.starts_with("rename ") || l.starts_with("create ") || l.starts_with("start "))
                && l.contains("cashpilot-mysterium")
        }),
        "304 already-stopped must abort before move_aside/create/start of cashpilot-mysterium: {:?}",
        h.log()
    );
    let after_mysterium: Vec<(String, String)> = h
        .mock
        .lock()
        .unwrap()
        .containers
        .iter()
        .filter(|c| cname(c).contains("mysterium"))
        .map(|c| (cname(c), c["Id"].as_str().unwrap_or("").to_owned()))
        .collect();
    assert_eq!(
        after_mysterium, before_mysterium,
        "exactly one mysterium container must remain with the same name and id"
    );

    // Identity file and mismatch_held state changed during preparation must be restored.
    assert_eq!(
        std::fs::read_to_string(&id_path).unwrap(),
        before_record,
        "identity snapshot on disk must be restored after 304 stop refusal"
    );
    let held = h
        .state
        .fence
        .mismatch_held
        .lock()
        .unwrap()
        .get("cashpilot-mysterium")
        .map(|r| r.text.clone());
    assert_eq!(
        held.as_deref(),
        Some("held before deploy"),
        "mismatch_held entry cleared during preparation must be restored"
    );
}

#[tokio::test]
async fn image_update_stop_304_refuses_replacement_and_restores_identity() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    m.exec_outputs.insert(
        "old-myst".into(),
        (
            0,
            r#"{"id":"0x1111111111111111111111111111111111111111"}"#.into(),
        ),
    );
    m.stop_304 = true;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;

    let id_dir = h.dir.path().join(".fence_gated_identity");
    std::fs::create_dir_all(&id_dir).unwrap();
    let id_path = id_dir.join("cashpilot-mysterium");
    let before_record = "MISMATCH previous hold";
    std::fs::write(&id_path, before_record).unwrap();
    h.state.fence.mismatch_held.lock().unwrap().insert(
        "cashpilot-mysterium".into(),
        cashpilot_worker::state::HeldReason {
            text: "held before deploy".into(),
            wire: None,
        },
    );

    let before_mysterium: Vec<(String, String)> = h
        .mock
        .lock()
        .unwrap()
        .containers
        .iter()
        .filter(|c| cname(c).contains("mysterium"))
        .map(|c| (cname(c), c["Id"].as_str().unwrap_or("").to_owned()))
        .collect();
    assert_eq!(
        before_mysterium,
        vec![("cashpilot-mysterium".to_owned(), "old-myst".to_owned())]
    );

    // Image update sets settle_seconds > 0 without only_if_running.
    let mut body = replace_mysterium_body();
    body["settle_seconds"] = json!(1.0);
    let (status, val) = post_api(&h.state, MYST_DEPLOY, body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{val}");
    assert_eq!(
        val["detail"],
        "cashpilot-mysterium was stopped after the check, and an update would start it. Nothing changed.",
        "{val}"
    );

    // Old container was neither renamed nor removed; nothing was created or started for mysterium.
    assert!(
        !h.log().iter().any(|l| {
            (l.starts_with("rename ")
                || l.starts_with("create ")
                || l.starts_with("start ")
                || l.starts_with("delete "))
                && l.contains("cashpilot-mysterium")
        }),
        "304 already-stopped on image update must not rename/remove/create/start cashpilot-mysterium: {:?}",
        h.log()
    );
    let after_mysterium: Vec<(String, String)> = h
        .mock
        .lock()
        .unwrap()
        .containers
        .iter()
        .filter(|c| cname(c).contains("mysterium"))
        .map(|c| (cname(c), c["Id"].as_str().unwrap_or("").to_owned()))
        .collect();
    assert_eq!(
        after_mysterium, before_mysterium,
        "exactly one mysterium container must remain with the same name and id"
    );

    // Identity record and mismatch_held state changed during preparation must be restored.
    assert_eq!(
        std::fs::read_to_string(&id_path).unwrap(),
        before_record,
        "identity snapshot on disk must be restored after 304 stop refusal on image update"
    );
    let held = h
        .state
        .fence
        .mismatch_held
        .lock()
        .unwrap()
        .get("cashpilot-mysterium")
        .map(|r| r.text.clone());
    assert_eq!(
        held.as_deref(),
        Some("held before deploy"),
        "mismatch_held entry cleared during preparation must be restored"
    );
}
