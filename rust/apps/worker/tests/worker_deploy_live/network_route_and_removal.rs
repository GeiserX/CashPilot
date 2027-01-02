//! What a direct deploy gets on the isolated bridge, when it is refused its route, and how a
//! removal names a proxied copy that was deployed while it ran.

use super::*;

const DEPLOY: &str = "/api/containers/honeygain/deploy-checked";

struct TestBox {
    docker: Arc<Mutex<FakeDockerState>>,
    state: Arc<WorkerState>,
    router: Router,
    dir: tempfile::TempDir,
    _server: tokio::task::JoinHandle<()>,
}

async fn worker(running: bool, configure: impl FnOnce(&mut WorkerState)) -> TestBox {
    let dir = tempfile::tempdir().unwrap();
    let mut fake = FakeDockerState::new();
    fake.networks.insert(
        "earners".into(),
        json!({"Name": "earners", "Driver": "bridge", "Options": {}}),
    );
    if running {
        fake.add_container(
            "old-hg",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
    }
    let docker = Arc::new(Mutex::new(fake));
    let (client, server) = spawn_fake_docker(docker.clone()).await;
    let mut state = Arc::try_unwrap(make_worker_state(client, dir.path()))
        .ok()
        .unwrap();
    configure(&mut state);
    let state = Arc::new(state);
    TestBox {
        router: build_worker_router_with_state(state.clone()),
        docker,
        state,
        dir,
        _server: server,
    }
}

impl TestBox {
    /// Nothing was pulled, created, stopped, renamed or removed.
    fn untouched(&self) -> bool {
        self.docker
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|(method, _)| method == "GET")
    }

    async fn remove(&self) -> Value {
        let resp = self
            .router
            .clone()
            .oneshot(
                Request::delete("/api/containers/honeygain")
                    .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
}

fn honeygain() -> Value {
    json!({"image": "honeygain/honeygain:latest"})
}

fn list(servers: &[&str]) -> Result<Option<Vec<String>>, ()> {
    Ok(Some(servers.iter().map(ToString::to_string).collect()))
}

#[tokio::test]
async fn only_an_earner_on_the_isolated_bridge_gets_the_resolvers() {
    for (network, setting, wanted) in [
        (
            Some("earners"),
            list(&["1.1.1.1", "9.9.9.9"]),
            json!(["1.1.1.1", "9.9.9.9"]),
        ),
        (
            Some("earners"),
            list(&["9.9.9.9", "2620:fe::fe"]),
            json!(["9.9.9.9", "2620:fe::fe"]),
        ),
        // An empty setting keeps the daemon's own list.
        (Some("earners"), Ok(None), Value::Null),
        // Without an isolated bridge nothing is set, and a bad value breaks nothing.
        (None, list(&["1.1.1.1"]), Value::Null),
        (None, Err(()), Value::Null),
    ] {
        let case = format!("{network:?} {setting:?}");
        let b = worker(false, |s| {
            s.container_network = network.map(ToOwned::to_owned);
            s.container_dns = setting;
        })
        .await;
        let (status, body) = post_deploy(&b.router, DEPLOY, honeygain()).await;
        assert_eq!(status, StatusCode::OK, "{case}: {body}");
        let fake = b.docker.lock().unwrap();
        let host = &fake.create_bodies["cashpilot-honeygain"]["HostConfig"];
        assert_eq!(host["Dns"], wanted, "{case}");
    }
}

#[tokio::test]
async fn a_resolver_setting_that_is_no_address_is_refused_before_the_old_container_is_touched() {
    for setting in [Err(()), list(&["1.1.1.1", "dns.quad9.net"])] {
        let b = worker(true, |s| {
            s.container_network = Some("earners".into());
            s.container_dns = setting;
        })
        .await;
        let mut spec = honeygain();
        spec["expected_container"] = json!("old-hg");
        let (status, body) = post_deploy(&b.router, DEPLOY, spec).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(
            body["detail"]
                .as_str()
                .unwrap()
                .starts_with("CASHPILOT_CONTAINER_DNS has "),
            "{body}"
        );
        assert!(b.untouched(), "{:?}", b.docker.lock().unwrap().calls);
    }
}

#[tokio::test]
async fn an_unreadable_route_file_refuses_a_direct_deploy() {
    for damaged in ["{", "[]", r#"{"honeygain": "x"}"#] {
        let b = worker(false, |_| {}).await;
        std::fs::write(b.dir.path().join(".routed"), damaged).unwrap();
        let (status, body) = post_deploy(&b.router, DEPLOY, honeygain()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{damaged}: {body}");
        assert_eq!(body["detail"]["error"], "route_unknown", "{damaged}");
        assert!(b.untouched(), "{damaged}");
    }
}

#[tokio::test]
async fn a_worker_that_runs_only_proxied_services_refuses_even_an_approved_direct_deploy() {
    let b = worker(false, |s| s.proxied_only = true).await;
    let approval = step_up::sign(
        "worker-own-key-test",
        step_up::ACTION_LEAVE_ROUTE,
        "honeygain",
        300,
        None,
        "nonce-proxied-only",
    )
    .unwrap();
    for spec in [
        honeygain(),
        json!({"image": "honeygain/honeygain:latest", "route_approval": approval}),
    ] {
        let (status, body) = post_deploy(&b.router, DEPLOY, spec).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["detail"]["error"], "proxied_only");
    }
    assert!(b.untouched());
}

/// The server drops the records of the copies it is told are gone. A copy deployed while the
/// service was being removed is still there, so the answer has to name it.
#[tokio::test]
async fn a_removal_names_the_copy_that_was_deployed_while_it_ran() {
    let key = || ("honeygain".to_owned(), 3);
    let named = "A deploy of honeygain through proxy 3 ran during this removal on this worker";

    // It runs before, during and after the removal.
    let b = worker(true, |_| {}).await;
    b.state.copy_deploys.lock().unwrap().insert(key(), 1);
    assert_eq!(b.remove().await["proxied_error"], named);

    // It ends while the removal runs.
    let b = worker(true, |_| {}).await;
    b.state.copy_deploys.lock().unwrap().insert(key(), 1);
    let state = b.state.clone();
    b.docker.lock().unwrap().on_remove = Some(Box::new(move || {
        state.copy_deploys.lock().unwrap().clear();
    }));
    assert_eq!(b.remove().await["proxied_error"], named);

    // It starts while the removal runs and is still at work at its end.
    let b = worker(true, |_| {}).await;
    let state = b.state.clone();
    b.docker.lock().unwrap().on_remove = Some(Box::new(move || {
        state
            .copy_deploys
            .lock()
            .unwrap()
            .insert(("honeygain".to_owned(), 3), 1);
    }));
    assert_eq!(b.remove().await["proxied_error"], named);

    // It starts and ends while the removal runs: only the count of starts shows it.
    let b = worker(true, |_| {}).await;
    b.state.copy_starts.lock().unwrap().insert(key(), 4);
    let state = b.state.clone();
    b.docker.lock().unwrap().on_remove = Some(Box::new(move || {
        state
            .copy_starts
            .lock()
            .unwrap()
            .insert(("honeygain".to_owned(), 3), 5);
    }));
    assert_eq!(b.remove().await["proxied_error"], named);

    // A deploy of another service, and one from before, name nothing.
    let b = worker(true, |_| {}).await;
    b.state.copy_starts.lock().unwrap().insert(key(), 4);
    b.state
        .copy_deploys
        .lock()
        .unwrap()
        .insert(("earnfm".to_owned(), 3), 1);
    assert_eq!(b.remove().await.get("proxied_error"), None);
}
