//! Worker backstop tests closing the remaining `tests/test_custom_services.py` gaps:
//! - Custom slugs refuse devices, privileged, docker.sock, and /etc mounts (403).
//! - Custom slugs accept their named data volume and apply full container hardening.
//! - Worker refuses to replace another copy of the same service (`instance=3` when deploying `2`).

use super::*;

#[tokio::test]
async fn custom_slug_refuses_privileged_devices_and_host_mounts_and_hardens_named_volume() {
    let dir = tempfile::tempdir().unwrap();
    let mut fake = FakeDockerState::new();
    fake.networks.insert(
        "cashpilot-iso".into(),
        json!({"Name": "cashpilot-iso", "Driver": "bridge", "Options": {}}),
    );
    fake.images.insert(
        "x/y:1".into(),
        json!({"Id": "sha256:xy1", "Config": {"Entrypoint": ["/node"], "Cmd": null}}),
    );
    let docker = Arc::new(Mutex::new(fake));
    let (client, _server) = spawn_fake_docker(docker.clone()).await;
    let mut state = Arc::try_unwrap(make_worker_state(client, dir.path()))
        .ok()
        .unwrap();
    state.container_network = Some("cashpilot-iso".into());
    let router = build_worker_router_with_state(Arc::new(state));

    for forbidden in [
        json!({"image": "x/y:1", "cap_add": ["NET_ADMIN"]}),
        json!({"image": "x/y:1", "devices": ["/dev/net/tun"]}),
        json!({"image": "x/y:1", "network_mode": "host"}),
        json!({"image": "x/y:1", "network_mode": "container:abc"}),
        json!({"image": "x/y:1", "privileged": true}),
        json!({"image": "x/y:1", "volumes": {"/var/run/docker.sock": {"bind": "/var/run/docker.sock", "mode": "rw"}}}),
        json!({"image": "x/y:1", "volumes": {"/etc": {"bind": "/host-etc", "mode": "ro"}}}),
    ] {
        let (st, body) = post_deploy(
            &router,
            "/api/containers/custom-x/deploy",
            forbidden.clone(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "spec={forbidden}: {body}");
    }
    assert!(
        docker.lock().unwrap().create_bodies.is_empty(),
        "refused custom specs must never create a container"
    );

    // Control: named volume with custom label succeeds with full hardening.
    let (st, body) = post_deploy(
        &router,
        "/api/containers/custom-x/deploy",
        json!({
            "image": "x/y:1",
            "volumes": {"cashpilot-custom-x-data": {"bind": "/data", "mode": "rw"}},
            "labels": {"cashpilot.custom": "true"},
            "resources": {"mem_limit": "512m"}
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");

    let created = docker.lock().unwrap().create_bodies["cashpilot-custom-x"].clone();
    let host = &created["HostConfig"];
    assert_eq!(host["CapDrop"], json!(["ALL"]));
    assert!(host["CapAdd"].is_null());
    assert!(host["Devices"].is_null());
    assert_eq!(host["SecurityOpt"], json!(["no-new-privileges:true"]));
    assert_eq!(host["Privileged"], false);
    assert!(host["PidsLimit"].as_i64().unwrap_or(0) > 0);
    assert_eq!(host["NetworkMode"], "cashpilot-iso");
    assert_eq!(host["Memory"], 512 * 1024 * 1024);
    assert!(created.get("Entrypoint").is_none() || created["Entrypoint"].is_null());
    assert_eq!(created["Labels"]["cashpilot.custom"], "true");
    assert_eq!(created["Labels"]["cashpilot.service"], "custom-x");
}

#[tokio::test]
async fn deploy_refuses_to_replace_another_copy_of_the_same_service() {
    let dir = tempfile::tempdir().unwrap();
    let mut fake = FakeDockerState::new();
    fake.images.insert(
        "x/y:1".into(),
        json!({"Id": "sha256:xy1", "Config": {"Entrypoint": ["/node"], "Cmd": null}}),
    );
    // Container named cashpilot-foo-2 is actually labeled copy 3 of foo.
    fake.add_container("other-copy", "cashpilot-foo-2", "foo", "running", json!([]));
    if let Some(c) = fake.containers.get_mut("other-copy") {
        c["Labels"]["cashpilot.instance"] = json!("3");
        c["Config"]["Labels"]["cashpilot.instance"] = json!("3");
    }
    let docker = Arc::new(Mutex::new(fake));
    let (client, _server) = spawn_fake_docker(docker.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(client, dir.path()));

    let (st, body) = post_deploy(
        &router,
        "/api/containers/foo/deploy-checked",
        json!({
            "image": "x/y:1",
            "instance": 2,
            "expected_container": "other-copy"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert!(
        docker.lock().unwrap().containers.contains_key("other-copy"),
        "other copy must remain untouched"
    );
    assert!(docker.lock().unwrap().create_bodies.is_empty());
}
