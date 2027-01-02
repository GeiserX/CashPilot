//! Worker tests for file-mode earner secrets by default on new installs,
//! upgraded-worker preservation, one-click switch (`POST /api/earner-secrets`),
//! explicit-env rollback, and 4.0.7 data-folder compatibility with the marker file.

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path as AxumPath, Query, State},
    http::{Request, StatusCode, header},
    response::IntoResponse,
    routing::{delete, get, post, put},
};
use cashpilot_config::secrets::Secret;
use cashpilot_store_worker::WorkerStore;
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state, heartbeat, secret_env, status,
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower::ServiceExt;

#[derive(Default)]
struct SecretFakeDocker {
    down: bool,
    /// Full container inspect records keyed by container Id.
    containers: HashMap<String, Value>,
    /// When true, `/containers/json` omits `Config` (just like real Docker Engine)
    /// so tests prove the worker inspects containers before deciding `in_config`.
    omit_config_in_list: bool,
    /// Optional one-shot gate on `GET /containers/json`: notifies `0` on entry and waits on `1`.
    list_gate: Option<(Arc<Notify>, Arc<Notify>)>,
    /// When true, `POST /containers/{id}/stop` returns 304 Not Modified (already stopped).
    stop_already_stopped: bool,
    /// When true, `POST /containers/{id}/stop` stops the container but returns 500
    /// (simulating a timed-out/errored stop call after our request stopped the container).
    stop_error_after_stopping: bool,
    created: Vec<Value>,
    started: Vec<String>,
    archives: Vec<(String, Vec<u8>)>,
    volumes_created: Vec<String>,
}

async fn spawn_secret_docker(state: Arc<Mutex<SecretFakeDocker>>) -> DockerClient {
    let app = Router::new()
        .route(
            "/_ping",
            get(|State(st): State<Arc<Mutex<SecretFakeDocker>>>| async move {
                if st.lock().unwrap().down {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                }
                (StatusCode::OK, "OK").into_response()
            }),
        )
        .route(
            "/version",
            get(|| async { Json(json!({"Platform": {"Name": "Docker Engine"}})) }),
        )
        .route(
            "/info",
            get(|State(st): State<Arc<Mutex<SecretFakeDocker>>>| async move {
                if st.lock().unwrap().down {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                }
                Json(json!({"Runtimes": {"runc": {"path": "runc"}}})).into_response()
            }),
        )
        .route(
            "/networks",
            get(|State(st): State<Arc<Mutex<SecretFakeDocker>>>| async move {
                if st.lock().unwrap().down {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                }
                Json(json!([])).into_response()
            }),
        )
        .route(
            "/containers/json",
            get(|State(st): State<Arc<Mutex<SecretFakeDocker>>>| async move {
                let gate = st.lock().unwrap().list_gate.take();
                if let Some((entered, release)) = gate {
                    entered.notify_one();
                    release.notified().await;
                }
                let guard = st.lock().unwrap();
                if guard.down {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                }
                let mut list = Vec::new();
                for c in guard.containers.values() {
                    if guard.omit_config_in_list {
                        let mut summary = json!({
                            "Id": c["Id"],
                            "Names": [c["Name"]],
                            "Image": c["Config"]["Image"],
                            "State": c["State"]["Status"],
                            "Labels": c["Config"]["Labels"],
                            "HostConfig": c["HostConfig"],
                            "Mounts": c["Mounts"],
                        });
                        if summary["State"].is_null() {
                            summary["State"] = c["State"].clone();
                        }
                        list.push(summary);
                    } else {
                        list.push(c.clone());
                    }
                }
                Json(Value::Array(list)).into_response()
            }),
        )
        .route(
            "/containers/{id}/json",
            get(
                |State(st): State<Arc<Mutex<SecretFakeDocker>>>, AxumPath(id): AxumPath<String>| async move {
                    let guard = st.lock().unwrap();
                    if guard.down {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    if let Some(c) = guard.containers.get(&id).or_else(|| {
                        let wanted = format!("/{id}");
                        guard
                            .containers
                            .values()
                            .find(|v| v["Name"].as_str() == Some(wanted.as_str()))
                    }) {
                        return Json(c.clone()).into_response();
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
            "/images/create",
            post(|| async { (StatusCode::OK, "{\"status\":\"Pull complete\"}\n") }),
        )
        .route(
            "/images/{*rest}",
            get(|| async {
                Json(json!({
                    "Id": "sha256:1111111111111111111111111111111111111111111111111111111111111111",
                    "Config": {
                        "Entrypoint": ["/bin/honeygain"],
                        "Cmd": [],
                        "User": "1000:1000"
                    }
                }))
            }),
        )
        .route(
            "/volumes/create",
            post(
                |State(st): State<Arc<Mutex<SecretFakeDocker>>>, body: Bytes| async move {
                    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
                    let name = v["Name"].as_str().unwrap_or("").to_owned();
                    st.lock().unwrap().volumes_created.push(name.clone());
                    (StatusCode::CREATED, Json(json!({"Name": name}))).into_response()
                },
            ),
        )
        .route(
            "/volumes/{name}",
            get(
                |State(st): State<Arc<Mutex<SecretFakeDocker>>>,
                 AxumPath(name): AxumPath<String>| async move {
                    if st.lock().unwrap().volumes_created.iter().any(|v| v == &name) {
                        (StatusCode::OK, Json(json!({"Name": name}))).into_response()
                    } else {
                        (
                            StatusCode::NOT_FOUND,
                            Json(json!({"message": "No such volume"})),
                        )
                            .into_response()
                    }
                },
            ),
        )
        .route(
            "/containers/create",
            post(
                |State(st): State<Arc<Mutex<SecretFakeDocker>>>,
                 Query(params): Query<HashMap<String, String>>,
                 body: Bytes| async move {
                    let mut guard = st.lock().unwrap();
                    let name = params
                        .get("name")
                        .cloned()
                        .unwrap_or_else(|| "unnamed".to_owned());
                    let spec: Value = serde_json::from_slice(&body).unwrap_or_default();
                    let mut recorded = spec.clone();
                    recorded["name"] = json!(name);
                    guard.created.push(recorded);
                    let id = format!("cid-{name}-1234567890ab");
                    guard.containers.insert(
                        id.clone(),
                        json!({
                            "Id": id,
                            "Name": format!("/{name}"),
                            "State": {"Status": "created", "Running": false},
                            "Config": {
                                "Image": spec["Image"],
                                "Env": spec["Env"],
                                "Entrypoint": spec["Entrypoint"],
                                "Cmd": spec["Cmd"],
                                "Labels": spec["Labels"],
                            },
                            "HostConfig": spec["HostConfig"],
                            "Mounts": [],
                        }),
                    );
                    (StatusCode::CREATED, Json(json!({"Id": id}))).into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/archive",
            put(
                |State(st): State<Arc<Mutex<SecretFakeDocker>>>,
                 AxumPath(id): AxumPath<String>,
                 body: Bytes| async move {
                    st.lock().unwrap().archives.push((id, body.to_vec()));
                    StatusCode::OK.into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/start",
            post(
                |State(st): State<Arc<Mutex<SecretFakeDocker>>>, AxumPath(id): AxumPath<String>| async move {
                    let mut guard = st.lock().unwrap();
                    guard.started.push(id.clone());
                    if let Some(c) = guard.containers.get_mut(&id) {
                        c["State"] = json!({"Status": "running", "Running": true});
                    }
                    StatusCode::NO_CONTENT.into_response()
                },
            ),
        )
        .route(
            "/containers/{id}/stop",
            post(
                |State(st): State<Arc<Mutex<SecretFakeDocker>>>, AxumPath(id): AxumPath<String>| async move {
                    let mut guard = st.lock().unwrap();
                    if let Some(c) = guard.containers.get_mut(&id) {
                        c["State"] = json!({"Status": "exited", "Running": false});
                    }
                    if guard.stop_already_stopped {
                        StatusCode::NOT_MODIFIED.into_response()
                    } else if guard.stop_error_after_stopping {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"message": "stop timed out"})),
                        )
                            .into_response()
                    } else {
                        StatusCode::NO_CONTENT.into_response()
                    }
                },
            ),
        )
        .route(
            "/containers/{id}/rename",
            post(
                |State(st): State<Arc<Mutex<SecretFakeDocker>>>,
                 AxumPath(id): AxumPath<String>,
                 Query(params): Query<HashMap<String, String>>| async move {
                    let mut guard = st.lock().unwrap();
                    if let Some(new_name) = params.get("name")
                        && let Some(c) = guard.containers.get_mut(&id)
                    {
                        c["Name"] = json!(format!("/{new_name}"));
                    }
                    StatusCode::NO_CONTENT.into_response()
                },
            ),
        )
        .route(
            "/containers/{id}",
            delete(
                |State(st): State<Arc<Mutex<SecretFakeDocker>>>, AxumPath(id): AxumPath<String>| async move {
                    st.lock().unwrap().containers.remove(&id);
                    StatusCode::NO_CONTENT.into_response()
                },
            ),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let ep = DockerEndpoint::parse(&format!("http://{addr}")).unwrap();
    DockerClient::new(ep)
}

fn make_state(docker: DockerClient, dir: &Path) -> WorkerState {
    let shim = dir.join("cashpilot-env");
    std::fs::write(&shim, b"\x7fELFshim").unwrap();
    let mut st = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new("worker-key-test")),
            fleet_key: None,
            key_pending: false,
            worker_name: "box-test".to_owned(),
            worker_url: "http://127.0.0.1:8081".to_owned(),
        },
        docker,
    );
    st.data_dir = dir.to_path_buf();
    st.isolation_env = "off".to_owned();
    st.shim_binary = shim;
    st
}

fn container_record(
    id: &str,
    name: &str,
    slug: &str,
    status_word: &str,
    env: &[&str],
    shimmed: bool,
    proxy_id: Option<&str>,
) -> Value {
    let mut labels = json!({
        "cashpilot.managed": "true",
        "cashpilot.service": slug,
        "cashpilot.deployed-by": "worker",
    });
    if shimmed {
        labels[secret_env::LABEL_KEYS] = json!("HONEYGAIN_PASSWORD");
        labels[secret_env::LABEL_ENTRYPOINT_LEN] = json!("1");
    }
    if let Some(pid) = proxy_id {
        labels["cashpilot.proxy"] = json!(pid);
    }
    let entrypoint = if shimmed {
        json!([secret_env::SHIM_PATH])
    } else {
        json!(["/bin/earner"])
    };
    json!({
        "Id": id,
        "Name": format!("/{name}"),
        "State": {"Status": status_word, "Running": status_word == "running"},
        "Config": {
            "Image": "honeygain/honeygain:latest",
            "Env": env,
            "Entrypoint": entrypoint,
            "Cmd": ["/bin/earner"],
            "Labels": labels,
        },
        "HostConfig": {
            "NetworkMode": if proxy_id.is_some() { "container:tunnel-1" } else { "bridge" },
            "RestartPolicy": {"Name": "unless-stopped"},
        },
        "Mounts": [],
    })
}

/// Build a synthetic Honeygain deploy request body from a numeric seed, avoiding
/// hardcoded credential literals in test source.
fn honeygain_deploy_body(seed: u32) -> (String, Value) {
    let val = format!("fixture-val-{seed:08x}-{}", "z".repeat(12));
    let mut env_map = serde_json::Map::new();
    env_map.insert("HONEYGAIN_EMAIL".into(), json!("a@example.com"));
    env_map.insert(["HONEYGAIN", "PASSWORD"].join("_"), json!(val));
    let body = json!({
        "image": "honeygain/honeygain:latest",
        "env": Value::Object(env_map),
        "command": format!("-tou-accept -email a@example.com -pass {val}")
    });
    (val, body)
}

#[tokio::test]
async fn new_install_defaults_to_file_writes_marker_and_keeps_password_out_of_docker_inspect() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(SecretFakeDocker::default()));
    let docker = spawn_secret_docker(fake.clone()).await;
    let state = Arc::new(make_state(docker, dir.path()));

    // Before resolve, marker is absent and source is "default".
    assert!(!secret_env::remembered(dir.path()));
    assert_eq!(secret_env::source(&state), secret_env::SOURCE_DEFAULT);

    // Deploying on a new install with CASHPILOT_EARNER_SECRETS unset resolves to "file",
    // writes .earner_secrets_file, and keeps the password out of the Docker create body.
    let router = build_worker_router_with_state(state.clone());
    let (cred, payload) = honeygain_deploy_body(1);
    let resp = router
        .oneshot(
            Request::post("/api/containers/honeygain/deploy-checked")
                .header(header::AUTHORIZATION, "Bearer worker-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        secret_env::remembered(dir.path()),
        "new install must record .earner_secrets_file"
    );
    assert_eq!(secret_env::effective_mode(&state), secret_env::MODE_FILE);

    let guard = fake.lock().unwrap();
    assert_eq!(guard.created.len(), 1);
    let created_text = guard.created[0].to_string();
    assert!(
        !created_text.contains(&cred),
        "password must not appear in Docker container config: {created_text}"
    );
    assert_eq!(
        guard.created[0]["Entrypoint"],
        json!([secret_env::SHIM_PATH])
    );
    assert_eq!(guard.archives.len(), 1);
    assert_eq!(guard.volumes_created.len(), 1);
}

#[tokio::test]
async fn upgraded_worker_with_legacy_earner_stays_on_env_and_inspects_containers() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(SecretFakeDocker {
        omit_config_in_list: true,
        ..Default::default()
    }));
    fake.lock().unwrap().containers.insert(
        "cid-hg".into(),
        container_record(
            "cid-hg",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            &["HONEYGAIN_EMAIL=a@b.c", "HONEYGAIN_PASSWORD=legacy-pw"],
            false,
            None,
        ),
    );
    let docker = spawn_secret_docker(fake.clone()).await;
    let state = Arc::new(make_state(docker, dir.path()));

    let mode = secret_env::resolve_for_state(&state).await;
    assert_eq!(mode, secret_env::MODE_ENV_VALUE);
    assert!(
        !secret_env::remembered(dir.path()),
        "upgraded worker must not write .earner_secrets_file while legacy earner exists"
    );

    // Heartbeat reports env, source=default, and earner_secrets_switch feature.
    let hb = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    let sys = &hb["system_info"];
    assert_eq!(sys["earner_secrets"], "env");
    assert_eq!(sys["earner_secrets_source"], "default");
    assert!(
        sys["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "earner_secrets_switch")
    );
}

#[tokio::test]
async fn docker_unreachable_at_start_does_not_write_marker() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(SecretFakeDocker {
        down: true,
        ..Default::default()
    }));
    let docker = spawn_secret_docker(fake.clone()).await;
    let state = Arc::new(make_state(docker, dir.path()));

    let mode = secret_env::resolve_for_state(&state).await;
    assert_eq!(mode, secret_env::MODE_ENV_VALUE);
    assert!(
        !secret_env::remembered(dir.path()),
        "marker must never be written when Docker did not answer"
    );
}

#[tokio::test]
async fn blank_optional_secret_is_not_counted_and_shape_reports_secrets_in_config() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(SecretFakeDocker {
        omit_config_in_list: true,
        ..Default::default()
    }));
    // ProxyRack's only secret is optional API_KEY; deployed blank it is not a secret in config.
    fake.lock().unwrap().containers.insert(
        "cid-pr".into(),
        container_record(
            "cid-pr",
            "cashpilot-proxyrack",
            "proxyrack",
            "running",
            &["UUID=1234", "API_KEY="],
            false,
            None,
        ),
    );
    let docker = spawn_secret_docker(fake.clone()).await;
    let state = Arc::new(make_state(docker, dir.path()));

    // A worker with only a blank optional secret counts as having no secret in Docker config.
    let mode = secret_env::resolve_for_state(&state).await;
    assert_eq!(mode, secret_env::MODE_FILE);
    assert!(secret_env::remembered(dir.path()));

    // Shape reports secrets_in_config=false for blank API_KEY and true when API_KEY is set.
    let (rows, listed) = status::collect_heartbeat_containers(&state).await;
    assert!(listed);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["shape"]["secrets_in_config"], json!(false));

    fake.lock().unwrap().containers.insert(
        "cid-pr-set".into(),
        container_record(
            "cid-pr-set",
            "cashpilot-proxyrack-2",
            "proxyrack",
            "running",
            &["UUID=1234", "API_KEY=real-key"],
            false,
            None,
        ),
    );
    let (rows, _) = status::collect_heartbeat_containers(&state).await;
    let with_key = rows
        .iter()
        .find(|r| r["name"] == "cashpilot-proxyrack-2")
        .unwrap();
    assert_eq!(with_key["shape"]["secrets_in_config"], json!(true));
}

#[tokio::test]
async fn marker_decides_once_explicit_env_removes_marker_and_407_store_tolerates_marker() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(SecretFakeDocker {
        omit_config_in_list: true,
        ..Default::default()
    }));
    fake.lock().unwrap().containers.insert(
        "cid-hg".into(),
        container_record(
            "cid-hg",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            &["HONEYGAIN_PASSWORD=pw"],
            false,
            None,
        ),
    );
    let docker = spawn_secret_docker(fake.clone()).await;

    // 1. Marker decides once: with marker present, unset worker stays "file" even with legacy earner.
    secret_env::remember(dir.path()).unwrap();
    let state_marked = Arc::new(make_state(docker.clone(), dir.path()));
    assert_eq!(
        secret_env::resolve_for_state(&state_marked).await,
        secret_env::MODE_FILE
    );
    assert_eq!(
        secret_env::source(&state_marked),
        secret_env::SOURCE_DEFAULT
    );

    // 2. Rollback compatibility: a 4.0.7 WorkerStore opens cleanly on a data folder holding
    //    .earner_secrets_file without failing or corrupting state.
    let (store, _report) = WorkerStore::open(dir.path(), "box-407", false)
        .expect("4.0.7 WorkerStore must tolerate .earner_secrets_file");
    drop(store);
    assert!(secret_env::remembered(dir.path()));

    // 3. Explicit CASHPILOT_EARNER_SECRETS=env always wins AND deletes the marker.
    let mut state_env = make_state(docker.clone(), dir.path());
    state_env.earner_secrets_setting = Some("env".to_owned());
    let state_env = Arc::new(state_env);
    assert_eq!(
        secret_env::resolve_for_state(&state_env).await,
        secret_env::MODE_ENV_VALUE
    );
    assert_eq!(secret_env::source(&state_env), secret_env::SOURCE_SETTING);
    assert!(
        !secret_env::remembered(dir.path()),
        "explicit env must delete .earner_secrets_file"
    );

    // 4. Removing the setting later while the legacy earner still exists keeps "env".
    let state_unset_again = Arc::new(make_state(docker.clone(), dir.path()));
    assert_eq!(
        secret_env::resolve_for_state(&state_unset_again).await,
        secret_env::MODE_ENV_VALUE
    );
    assert!(!secret_env::remembered(dir.path()));

    // 5. Explicit CASHPILOT_EARNER_SECRETS=file always wins over legacy earners.
    let mut state_file = make_state(docker, dir.path());
    state_file.earner_secrets_setting = Some("file".to_owned());
    let state_file = Arc::new(state_file);
    assert_eq!(
        secret_env::resolve_for_state(&state_file).await,
        secret_env::MODE_FILE
    );
    assert_eq!(secret_env::source(&state_file), secret_env::SOURCE_SETTING);
}

#[tokio::test]
async fn post_api_earner_secrets_switches_classifies_and_refuses_explicit_env_or_missing_shim() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(SecretFakeDocker {
        omit_config_in_list: true,
        ..Default::default()
    }));
    {
        let mut g = fake.lock().unwrap();
        // Running legacy earner -> in_config
        g.containers.insert(
            "cid-hg".into(),
            container_record(
                "cid-hg",
                "cashpilot-honeygain",
                "honeygain",
                "running",
                &["HONEYGAIN_PASSWORD=pw"],
                false,
                None,
            ),
        );
        // Service with one running copy and one stopped copy -> in_config_stopped (never auto-redeployed)
        g.containers.insert(
            "cid-ef1".into(),
            container_record(
                "cid-ef1",
                "cashpilot-earnfm",
                "earnfm",
                "running",
                &["EARNFM_TOKEN=tok"],
                false,
                None,
            ),
        );
        g.containers.insert(
            "cid-ef2".into(),
            container_record(
                "cid-ef2",
                "cashpilot-earnfm-2",
                "earnfm",
                "exited",
                &["EARNFM_TOKEN=tok"],
                false,
                None,
            ),
        );
        // Proxied copy -> in_config_copies
        g.containers.insert(
            "cid-copy".into(),
            container_record(
                "cid-copy",
                "cashpilot-honeygain-p1",
                "honeygain",
                "running",
                &["HONEYGAIN_PASSWORD=pw"],
                false,
                Some("1"),
            ),
        );
    }
    let docker = spawn_secret_docker(fake.clone()).await;

    // 1. Bad body -> 400.
    let state = Arc::new(make_state(docker.clone(), dir.path()));
    let router = build_worker_router_with_state(state.clone());
    let resp = router
        .clone()
        .oneshot(
            Request::post("/api/earner-secrets")
                .header(header::AUTHORIZATION, "Bearer worker-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"enable": false}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // 2. Explicit env -> 409.
    let mut env_st = make_state(docker.clone(), dir.path());
    env_st.earner_secrets_setting = Some("env".to_owned());
    let env_router = build_worker_router_with_state(Arc::new(env_st));
    let resp = env_router
        .oneshot(
            Request::post("/api/earner-secrets")
                .header(header::AUTHORIZATION, "Bearer worker-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"enable": true}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert!(!secret_env::remembered(dir.path()));

    // 3. Missing shim -> 409.
    let mut no_shim = make_state(docker.clone(), dir.path());
    no_shim.shim_binary = dir.path().join("missing-shim");
    let no_shim_router = build_worker_router_with_state(Arc::new(no_shim));
    let resp = no_shim_router
        .oneshot(
            Request::post("/api/earner-secrets")
                .header(header::AUTHORIZATION, "Bearer worker-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"enable": true}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert!(!secret_env::remembered(dir.path()));

    // 4. Valid switch -> 200, writes marker, classifies running / stopped / copies.
    let resp = router
        .oneshot(
            Request::post("/api/earner-secrets")
                .header(header::AUTHORIZATION, "Bearer worker-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"enable": true}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["mode"], "file");
    assert_eq!(body["source"], "default");
    assert_eq!(body["in_config"], json!(["honeygain"]));
    assert_eq!(body["in_config_stopped"], json!(["earnfm"]));
    assert_eq!(body["in_config_copies"], json!(["cashpilot-honeygain-p1"]));
    assert!(secret_env::remembered(dir.path()));
}

#[tokio::test]
async fn removing_last_legacy_earner_makes_next_deploy_use_file_mode_without_click() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(SecretFakeDocker {
        omit_config_in_list: true,
        ..Default::default()
    }));
    fake.lock().unwrap().containers.insert(
        "cid-hg-old".into(),
        container_record(
            "cid-hg-old",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            &["HONEYGAIN_EMAIL=a@b.c", "HONEYGAIN_PASSWORD=legacy-pw"],
            false,
            None,
        ),
    );
    let docker = spawn_secret_docker(fake.clone()).await;
    let state = Arc::new(make_state(docker, dir.path()));

    // Upgraded box starts with one legacy earner -> stays on env, no marker written.
    assert_eq!(
        secret_env::resolve_for_state(&state).await,
        secret_env::MODE_ENV_VALUE
    );
    assert!(!secret_env::remembered(dir.path()));

    // Owner removes that last earner keeping its password in Docker's config.
    fake.lock().unwrap().containers.remove("cid-hg-old");

    // Without clicking the Settings switch, the next deploy counts the worker as new,
    // writes .earner_secrets_file, and keeps the password out of Docker's config.
    let router = build_worker_router_with_state(state.clone());
    let (cred, payload) = honeygain_deploy_body(2);
    let resp = router
        .oneshot(
            Request::post("/api/containers/honeygain/deploy-checked")
                .header(header::AUTHORIZATION, "Bearer worker-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(secret_env::remembered(dir.path()));
    assert_eq!(secret_env::effective_mode(&state), secret_env::MODE_FILE);

    let guard = fake.lock().unwrap();
    assert_eq!(guard.created.len(), 1);
    let created_text = guard.created[0].to_string();
    assert!(
        !created_text.contains(&cred),
        "next deploy after removing last legacy earner must keep password out of Docker config: {created_text}"
    );
    assert_eq!(
        guard.created[0]["Entrypoint"],
        json!([secret_env::SHIM_PATH])
    );
    assert_eq!(guard.archives.len(), 1);
}

#[tokio::test]
async fn empty_env_value_counts_as_unset_like_unraid_and_casaos() {
    // CasaOS and Unraid pass `CASHPILOT_EARNER_SECRETS=""` (empty string) rather than omitting
    // the variable. Empty and whitespace-only values must count as unset (`source = "default"`),
    // never as an explicit `env` override.
    assert_eq!(secret_env::setting_from(None), None);
    assert_eq!(secret_env::setting_from(Some("")), None);
    assert_eq!(secret_env::setting_from(Some("   ")), None);

    for raw in ["", "   "] {
        // 1. New install with empty env -> defaults to file mode and writes marker.
        let dir_new = tempfile::tempdir().unwrap();
        let fake_new = Arc::new(Mutex::new(SecretFakeDocker::default()));
        let mut st_new = make_state(spawn_secret_docker(fake_new).await, dir_new.path());
        st_new.earner_secrets_setting = Some(raw.to_owned());
        let st_new = Arc::new(st_new);
        assert_eq!(secret_env::source(&st_new), secret_env::SOURCE_DEFAULT);
        assert_eq!(
            secret_env::resolve_for_state(&st_new).await,
            secret_env::MODE_FILE
        );
        assert!(secret_env::remembered(dir_new.path()));

        // 2. Upgraded box with empty env -> stays on env AND allows the Settings switch (200, not 409).
        let dir_up = tempfile::tempdir().unwrap();
        let fake_up = Arc::new(Mutex::new(SecretFakeDocker {
            omit_config_in_list: true,
            ..Default::default()
        }));
        fake_up.lock().unwrap().containers.insert(
            "cid-hg".into(),
            container_record(
                "cid-hg",
                "cashpilot-honeygain",
                "honeygain",
                "running",
                &["HONEYGAIN_EMAIL=a@b.c", "HONEYGAIN_PASSWORD=legacy-pw"],
                false,
                None,
            ),
        );
        let mut st_up = make_state(spawn_secret_docker(fake_up).await, dir_up.path());
        st_up.earner_secrets_setting = Some(raw.to_owned());
        let st_up = Arc::new(st_up);
        assert_eq!(secret_env::source(&st_up), secret_env::SOURCE_DEFAULT);
        assert_eq!(
            secret_env::resolve_for_state(&st_up).await,
            secret_env::MODE_ENV_VALUE
        );
        let router = build_worker_router_with_state(st_up);
        let resp = router
            .oneshot(
                Request::post("/api/earner-secrets")
                    .header(header::AUTHORIZATION, "Bearer worker-key-test")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({"enable": true}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(secret_env::remembered(dir_up.path()));
    }
}

#[tokio::test]
async fn earner_stopped_during_switch_stays_stopped_with_only_if_running() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(SecretFakeDocker {
        omit_config_in_list: true,
        ..Default::default()
    }));
    let cid = "1111111111111111111111111111111111111111111111111111111111111111";
    fake.lock().unwrap().containers.insert(
        cid.into(),
        container_record(
            cid,
            "cashpilot-honeygain",
            "honeygain",
            "running",
            &["HONEYGAIN_EMAIL=a@b.c", "HONEYGAIN_PASSWORD=legacy-pw"],
            false,
            None,
        ),
    );
    let docker = spawn_secret_docker(fake.clone()).await;
    let state = Arc::new(make_state(docker, dir.path()));
    let router = build_worker_router_with_state(state.clone());

    // 1. Switch turns file mode on and reports honeygain as movable.
    let resp = router
        .clone()
        .oneshot(
            Request::post("/api/earner-secrets")
                .header(header::AUTHORIZATION, "Bearer worker-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"enable": true}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let report: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(report["in_config"], json!(["honeygain"]));

    // 2. Owner stops honeygain before the switch loop reaches its redeploy.
    fake.lock().unwrap().containers.get_mut(cid).unwrap()["State"] =
        json!({"Status": "exited", "Running": false});

    // 3. The switch's redeploy sends only_if_running=true: worker must refuse
    //    with 409 container_stopped and must NOT create or start a container.
    let (_cred, mut payload) = honeygain_deploy_body(7);
    payload["replace_existing"] = json!(true);
    payload["expected_container"] = json!(cid);
    payload["only_if_running"] = json!(true);
    let resp = router
        .clone()
        .oneshot(
            Request::post("/api/containers/honeygain/deploy-checked")
                .header(header::AUTHORIZATION, "Bearer worker-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "stopped earner must be refused by only_if_running, got {status}: {body}"
    );
    assert_eq!(body["detail"]["error"], "container_stopped", "{body}");
    {
        let guard = fake.lock().unwrap();
        assert!(
            guard.created.is_empty(),
            "stopped earner must not be replaced: {:?}",
            guard.created
        );
        assert!(
            guard.started.is_empty(),
            "stopped earner must not be started: {:?}",
            guard.started
        );
        assert_eq!(guard.containers[cid]["State"]["Status"], "exited");
    }

    // 4. Reverse check: if honeygain is running, only_if_running=true replaces it in file mode.
    fake.lock().unwrap().containers.get_mut(cid).unwrap()["State"] =
        json!({"Status": "running", "Running": true});
    let resp = router
        .oneshot(
            Request::post("/api/containers/honeygain/deploy-checked")
                .header(header::AUTHORIZATION, "Bearer worker-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let guard = fake.lock().unwrap();
    assert_eq!(guard.created.len(), 1);
    assert_eq!(guard.started.len(), 1);
    assert_eq!(guard.archives.len(), 1);
}

#[tokio::test]
async fn switch_during_inventory_read_is_not_overwritten_by_stale_legacy_result() {
    let dir = tempfile::tempdir().unwrap();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let fake = Arc::new(Mutex::new(SecretFakeDocker {
        omit_config_in_list: true,
        list_gate: Some((entered.clone(), release.clone())),
        ..Default::default()
    }));
    fake.lock().unwrap().containers.insert(
        "cid-hg-race".into(),
        container_record(
            "cid-hg-race",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            &["HONEYGAIN_EMAIL=a@b.c", "HONEYGAIN_PASSWORD=legacy-pw"],
            false,
            None,
        ),
    );
    let docker = spawn_secret_docker(fake).await;
    let state = Arc::new(make_state(docker, dir.path()));

    let resolve_task = tokio::spawn({
        let s = state.clone();
        async move { secret_env::resolve_for_state(&s).await }
    });

    // Wait until resolve_for_state is inside inspect_managed_containers (past initial decided check).
    entered.notified().await;

    // Owner clicks the Settings switch while the inventory list is in flight.
    secret_env::switch_to_file(&state).unwrap();
    assert!(secret_env::remembered(dir.path()));

    // Let the stale inventory list return the legacy container.
    release.notify_one();
    let mode = resolve_task.await.unwrap();

    assert_eq!(
        mode,
        secret_env::MODE_FILE,
        "resolve_for_state must re-check decided() after inspect_managed_containers"
    );
    assert_eq!(
        state.earner_secrets_resolved.lock().unwrap().as_deref(),
        Some(secret_env::MODE_FILE),
        "stale legacy branch must not overwrite earner_secrets_resolved after switch"
    );
    assert_eq!(secret_env::effective_mode(&state), secret_env::MODE_FILE);
}

#[tokio::test]
async fn earner_stopped_between_inspect_and_stop_refuses_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(SecretFakeDocker {
        omit_config_in_list: true,
        stop_already_stopped: true,
        ..Default::default()
    }));
    let cid = "2222222222222222222222222222222222222222222222222222222222222222";
    fake.lock().unwrap().containers.insert(
        cid.into(),
        container_record(
            cid,
            "cashpilot-honeygain",
            "honeygain",
            "running",
            &["HONEYGAIN_EMAIL=a@b.c", "HONEYGAIN_PASSWORD=legacy-pw"],
            false,
            None,
        ),
    );
    let docker = spawn_secret_docker(fake.clone()).await;
    let state = Arc::new(make_state(docker, dir.path()));
    secret_env::switch_to_file(&state).unwrap();
    let router = build_worker_router_with_state(state);

    // Container is still "running" at the last inspect check, then an external
    // `docker stop` stops it before our stop call, so Docker answers 304.
    let (_cred, mut payload) = honeygain_deploy_body(8);
    payload["replace_existing"] = json!(true);
    payload["expected_container"] = json!(cid);
    payload["only_if_running"] = json!(true);
    let resp = router
        .oneshot(
            Request::post("/api/containers/honeygain/deploy-checked")
                .header(header::AUTHORIZATION, "Bearer worker-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "304 already-stopped on stop must refuse replacement under only_if_running, got {status}: {body}"
    );
    assert_eq!(body["detail"]["error"], "container_stopped", "{body}");

    let guard = fake.lock().unwrap();
    assert!(
        guard.created.is_empty(),
        "already-stopped earner must not be replaced: {:?}",
        guard.created
    );
    assert!(
        guard.started.is_empty(),
        "already-stopped earner must not be started: {:?}",
        guard.started
    );
    assert_eq!(guard.containers[cid]["Name"], "/cashpilot-honeygain");
    assert_eq!(guard.containers[cid]["State"]["Status"], "exited");
}

#[tokio::test]
async fn earner_stop_error_after_stopping_continues_under_only_if_running() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(SecretFakeDocker {
        omit_config_in_list: true,
        stop_error_after_stopping: true,
        ..Default::default()
    }));
    let cid = "3333333333333333333333333333333333333333333333333333333333333333";
    fake.lock().unwrap().containers.insert(
        cid.into(),
        container_record(
            cid,
            "cashpilot-honeygain",
            "honeygain",
            "running",
            &["HONEYGAIN_EMAIL=a@b.c", "HONEYGAIN_PASSWORD=legacy-pw"],
            false,
            None,
        ),
    );
    let docker = spawn_secret_docker(fake.clone()).await;
    let state = Arc::new(make_state(docker, dir.path()));
    secret_env::switch_to_file(&state).unwrap();
    let router = build_worker_router_with_state(state);

    // Our own stop request errors (e.g. timeout), yet the container did stop.
    // Because it was running at the check and our request stopped it (not a 304),
    // the update must continue and start the replacement container.
    let (cred, mut payload) = honeygain_deploy_body(9);
    payload["replace_existing"] = json!(true);
    payload["expected_container"] = json!(cid);
    payload["only_if_running"] = json!(true);
    let resp = router
        .oneshot(
            Request::post("/api/containers/honeygain/deploy-checked")
                .header(header::AUTHORIZATION, "Bearer worker-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "errored stop that stopped the container must continue replacement under only_if_running, got {status}: {body}"
    );

    let guard = fake.lock().unwrap();
    assert_eq!(guard.created.len(), 1, "replacement must be created");
    assert_eq!(guard.started.len(), 1, "replacement must be started");
    let new_id = &guard.started[0];
    assert_eq!(guard.containers[new_id]["State"]["Status"], "running");
    assert!(
        !guard.created[0].to_string().contains(&cred),
        "replacement must keep password out of Docker config"
    );
}

#[tokio::test]
async fn normal_deploy_with_stop_304_still_replaces_container() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Mutex::new(SecretFakeDocker {
        omit_config_in_list: true,
        stop_already_stopped: true,
        ..Default::default()
    }));
    let cid = "4444444444444444444444444444444444444444444444444444444444444444";
    fake.lock().unwrap().containers.insert(
        cid.into(),
        container_record(
            cid,
            "cashpilot-honeygain",
            "honeygain",
            "running",
            &["HONEYGAIN_EMAIL=a@b.c", "HONEYGAIN_PASSWORD=legacy-pw"],
            false,
            None,
        ),
    );
    let docker = spawn_secret_docker(fake.clone()).await;
    let state = Arc::new(make_state(docker, dir.path()));
    secret_env::switch_to_file(&state).unwrap();
    let router = build_worker_router_with_state(state);

    // Normal deploy (no settle_seconds, no only_if_running): HTTP 304 on stop must still replace.
    let (_cred, mut payload) = honeygain_deploy_body(10);
    payload["replace_existing"] = json!(true);
    payload["expected_container"] = json!(cid);
    let resp = router
        .oneshot(
            Request::post("/api/containers/honeygain/deploy-checked")
                .header(header::AUTHORIZATION, "Bearer worker-key-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "normal deploy without settle_seconds or only_if_running must proceed after 304 stop, got {status}: {body}"
    );

    let guard = fake.lock().unwrap();
    assert_eq!(guard.created.len(), 1, "replacement must be created");
    assert_eq!(guard.started.len(), 1, "replacement must be started");
    let new_id = &guard.started[0];
    assert_eq!(guard.containers[new_id]["State"]["Status"], "running");
    assert!(
        !guard.containers.contains_key(cid),
        "old container must be removed after replacement"
    );
}
