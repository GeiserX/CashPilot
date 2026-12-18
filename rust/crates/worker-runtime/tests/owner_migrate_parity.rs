use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::Path as AxumPath,
    http::StatusCode,
    routing::{delete, get, post},
};
use cashpilot_config::{Env, WorkerSettings};
use cashpilot_socket_policy::{digest, write_digest_file};
use cashpilot_store_worker::WorkerStore;
use cashpilot_worker_runtime::{
    DockerClient, FENCE_LABEL, Migrator, OWNER, OWNER_LABEL, PolicyVerification, RECREATED_LABEL,
    State, WorkerRuntime, create_body, parse_compose_volume_pairs, validate_docker_host,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

#[derive(Default)]
struct FakeDocker {
    containers: BTreeMap<String, Value>,
    volumes: BTreeMap<String, Value>,
    networks: BTreeMap<String, Value>,
    stopped: Vec<String>,
    removed_containers: Vec<String>,
    created_containers: Vec<String>,
    started_containers: Vec<String>,
}

async fn spawn_fake_docker(state: Arc<Mutex<FakeDocker>>) -> String {
    let s1 = Arc::clone(&state);
    let s2 = Arc::clone(&state);
    let s3 = Arc::clone(&state);
    let s4 = Arc::clone(&state);
    let s5 = Arc::clone(&state);
    let s6 = Arc::clone(&state);
    let s7 = Arc::clone(&state);
    let s8 = Arc::clone(&state);
    let s9 = Arc::clone(&state);
    let s10 = Arc::clone(&state);
    let s11 = Arc::clone(&state);
    let s12 = Arc::clone(&state);
    let s13 = Arc::clone(&state);
    let s14 = Arc::clone(&state);
    let s15 = Arc::clone(&state);

    let router = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/containers/json",
            get(move || {
                let s = Arc::clone(&s1);
                async move {
                    let list: Vec<Value> = s.lock().unwrap().containers.values().cloned().collect();
                    Json(Value::Array(list))
                }
            }),
        )
        .route(
            "/containers/{id}/json",
            get(move |AxumPath(id): AxumPath<String>| {
                let s = Arc::clone(&s2);
                async move {
                    match s.lock().unwrap().containers.get(&id).cloned() {
                        Some(v) => (StatusCode::OK, Json(v)),
                        None => (StatusCode::NOT_FOUND, Json(json!({"message": "not found"}))),
                    }
                }
            }),
        )
        .route(
            "/containers/{id}/stop",
            post(move |AxumPath(id): AxumPath<String>| {
                let s = Arc::clone(&s3);
                async move {
                    s.lock().unwrap().stopped.push(id);
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/containers/{id}",
            delete(move |AxumPath(id): AxumPath<String>| {
                let s = Arc::clone(&s4);
                async move {
                    let mut g = s.lock().unwrap();
                    g.containers.remove(&id);
                    g.removed_containers.push(id);
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/containers/create",
            post(move |Json(body): Json<Value>| {
                let s = Arc::clone(&s5);
                async move {
                    let mut g = s.lock().unwrap();
                    let new_id = format!("new-cid-{}", g.created_containers.len() + 1);
                    g.created_containers.push(new_id.clone());
                    let mut c = body.clone();
                    c["Id"] = json!(new_id);
                    g.containers.insert(new_id.clone(), c);
                    (StatusCode::CREATED, Json(json!({"Id": new_id})))
                }
            }),
        )
        .route(
            "/containers/{id}/start",
            post(move |AxumPath(id): AxumPath<String>| {
                let s = Arc::clone(&s6);
                async move {
                    s.lock().unwrap().started_containers.push(id);
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/volumes",
            get(move || {
                let s = Arc::clone(&s7);
                async move {
                    let vols: Vec<Value> = s.lock().unwrap().volumes.values().cloned().collect();
                    Json(json!({"Volumes": vols}))
                }
            }),
        )
        .route(
            "/volumes/{name}",
            get(move |AxumPath(name): AxumPath<String>| {
                let s = Arc::clone(&s8);
                async move {
                    match s.lock().unwrap().volumes.get(&name).cloned() {
                        Some(v) => (StatusCode::OK, Json(v)),
                        None => (StatusCode::NOT_FOUND, Json(json!({"message": "not found"}))),
                    }
                }
            })
            .delete(move |AxumPath(name): AxumPath<String>| {
                let s = Arc::clone(&s9);
                async move {
                    s.lock().unwrap().volumes.remove(&name);
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/volumes/create",
            post(move |Json(body): Json<Value>| {
                let s = Arc::clone(&s10);
                async move {
                    let name = body["Name"].as_str().unwrap().to_owned();
                    s.lock().unwrap().volumes.insert(name, body.clone());
                    (StatusCode::CREATED, Json(body))
                }
            }),
        )
        .route(
            "/networks",
            get(move || {
                let s = Arc::clone(&s11);
                async move {
                    let nets: Vec<Value> = s.lock().unwrap().networks.values().cloned().collect();
                    Json(Value::Array(nets))
                }
            }),
        )
        .route(
            "/networks/{name}",
            get(move |AxumPath(name): AxumPath<String>| {
                let s = Arc::clone(&s12);
                async move {
                    match s.lock().unwrap().networks.get(&name).cloned() {
                        Some(v) => (StatusCode::OK, Json(v)),
                        None => (StatusCode::NOT_FOUND, Json(json!({"message": "not found"}))),
                    }
                }
            })
            .delete(move |AxumPath(name): AxumPath<String>| {
                let s = Arc::clone(&s13);
                async move {
                    s.lock().unwrap().networks.remove(&name);
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/networks/create",
            post(move |Json(body): Json<Value>| {
                let s = Arc::clone(&s14);
                async move {
                    let name = body["Name"].as_str().unwrap().to_owned();
                    s.lock().unwrap().networks.insert(name.clone(), body);
                    (
                        StatusCode::CREATED,
                        Json(json!({"Id": format!("net-{name}")})),
                    )
                }
            }),
        )
        .route(
            "/networks/{name}/connect",
            post(move || async { StatusCode::OK }),
        )
        .route(
            "/networks/{name}/disconnect",
            post(move |AxumPath(_name): AxumPath<String>| {
                let _ = Arc::clone(&s15);
                async move { StatusCode::OK }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

#[test]
fn validate_docker_host_refuses_non_unix_without_leaking_credentials() {
    assert_eq!(
        validate_docker_host(None).unwrap(),
        "unix:///var/run/docker.sock"
    );
    assert_eq!(
        validate_docker_host(Some("unix:///run/docker.sock")).unwrap(),
        "unix:///run/docker.sock"
    );
    let err = validate_docker_host(Some("tcp://user:supersecret@10.0.0.5:2375")).unwrap_err();
    let msg = err.to_string();
    assert!(!msg.contains("supersecret"), "leaked secret: {msg}");
    assert!(msg.contains("Unix socket"));
    assert_eq!(
        parse_compose_volume_pairs("old_data=new_data, bad, a=b"),
        vec![
            ("old_data".into(), "new_data".into()),
            ("a".into(), "b".into())
        ]
    );
}

#[test]
fn create_body_preserves_image_labels_mounts_and_strips_namespace_hostname() {
    let info = json!({
        "Id": "0123456789abcdef1234",
        "Name": "/cashpilot-mysterium",
        "Image": "sha256:deadbeef",
        "Config": {
            "Image": "",
            "Hostname": "old-host",
            "Domainname": "local",
            "MacAddress": "02:42:ac:11:00:02",
            "Labels": {"cashpilot.deployed-by": "direct"}
        },
        "HostConfig": {
            "NetworkMode": "container:tunnel-1",
            "Binds": []
        },
        "Mounts": [
            {"Type": "volume", "Name": "myst-vol", "Destination": "/var/lib/mysterium", "RW": true}
        ]
    });
    let body = create_body(&info, None);
    assert_eq!(body["Image"], "sha256:deadbeef");
    assert!(body.get("Hostname").is_none());
    assert!(body.get("Domainname").is_none());
    assert!(body.get("MacAddress").is_none());
    assert_eq!(body["Labels"][OWNER_LABEL], OWNER);
    assert_eq!(body["Labels"][RECREATED_LABEL], "0123456789abcdef1234");
    assert_eq!(
        body["HostConfig"]["Binds"],
        json!(["myst-vol:/var/lib/mysterium"])
    );
}

#[tokio::test]
async fn migrator_relabels_pre_3_0_volumes_networks_and_helpers() {
    let mut fake = FakeDocker::default();
    fake.containers.insert(
        "earner-1".into(),
        json!({
            "Id": "earner-1",
            "Name": "/cashpilot-mysterium",
            "State": "running",
            "Image": "sha256:img1",
            "Labels": {OWNER_LABEL: "direct"},
            "Config": {"Image": "mysteriumnetwork/myst:latest", "Labels": {OWNER_LABEL: "direct"}},
            "HostConfig": {"NetworkMode": "cashpilot-isolated"},
            "Mounts": [{"Type": "volume", "Name": "myst-data", "Destination": "/var/lib/myst", "RW": true}],
            "NetworkSettings": {"Networks": {"cashpilot-isolated": {}}}
        }),
    );
    fake.containers.insert(
        "stale-probe".into(),
        json!({
            "Id": "stale-probe",
            "Name": "/cashpilot-probe-old",
            "State": "exited",
            "Labels": {"cashpilot.probe": "1"}
        }),
    );
    fake.volumes.insert(
        "myst-data".into(),
        json!({"Name": "myst-data", "Labels": {}, "CreatedAt": "2025-01-01T00:00:00Z"}),
    );
    fake.networks.insert(
        "cashpilot-isolated".into(),
        json!({
            "Name": "cashpilot-isolated",
            "Driver": "bridge",
            "Internal": false,
            "Labels": {FENCE_LABEL: "1"},
            "Containers": {"earner-1": {}}
        }),
    );

    let shared = Arc::new(Mutex::new(fake));
    let url = spawn_fake_docker(Arc::clone(&shared)).await;
    let client = DockerClient::from_host(&url).unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let migrator = Migrator::new(client, State::new(state_dir.path()), "self-id");

    // Matrix row 21: inspect_needed detects the pre-3.0 unlabelled volume and network.
    let needed = migrator.inspect_needed().await.unwrap();
    assert!(needed.needs_migration());
    assert_eq!(needed.unlabelled_volumes, vec!["myst-data"]);
    assert_eq!(needed.unlabelled_networks, vec!["cashpilot-isolated"]);

    // Run full migration.
    let report = migrator.run(&[]).await.unwrap();
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(report.removed_helpers, vec!["stale-probe"]);
    assert_eq!(report.migrated_networks, vec!["cashpilot-isolated"]);
    assert_eq!(report.migrated_volumes, vec!["myst-data"]);

    // Verify relabelled volume, backup volume, relabelled network, and restarted earner.
    let g = shared.lock().unwrap();
    assert_eq!(g.volumes["myst-data"]["Labels"][OWNER_LABEL], OWNER);
    assert!(g.volumes.contains_key("myst-data-pre-isolation"));
    assert_eq!(
        g.networks["cashpilot-isolated"]["Labels"][OWNER_LABEL],
        OWNER
    );
    assert_eq!(g.started_containers.len(), 1);
}

#[tokio::test]
async fn worker_runtime_keeps_store_lock_and_verifies_socket_policy_digest() {
    let shared = Arc::new(Mutex::new(FakeDocker::default()));
    let url = spawn_fake_docker(shared).await;
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", data_dir.to_str().unwrap())]);
    let settings = WorkerSettings::read(&env, "box1").into_result().unwrap();
    let rt = WorkerRuntime::start(settings, &url).unwrap();

    // While WorkerRuntime is alive, a second WorkerStore::open on the same data_dir must refuse.
    assert!(
        WorkerStore::open(&data_dir, "test-box", false).is_err(),
        "second WorkerStore::open succeeded while WorkerRuntime was alive"
    );

    // Socket policy digest verification.
    let digest_file = dir.path().join("policy.digest");
    assert!(matches!(
        rt.verify_policy_digest_file(&digest_file).unwrap(),
        PolicyVerification::Missing { .. }
    ));
    write_digest_file(&digest_file, &digest().unwrap()).unwrap();
    assert!(matches!(
        rt.verify_policy_digest_file(&digest_file).unwrap(),
        PolicyVerification::Matched { .. }
    ));

    // Drop runtime -> lock released -> reopen succeeds.
    drop(rt);
    assert!(WorkerStore::open(&data_dir, "test-box", false).is_ok());
}
