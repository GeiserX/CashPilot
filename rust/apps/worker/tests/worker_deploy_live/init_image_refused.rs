//! An image that starts systemd is refused while the running container still earns: under the
//! capabilities every deploy gets it exits at once and Docker restarts it forever.
use super::*;

struct Bench {
    engine: Arc<Mutex<FakeDockerState>>,
    router: Router,
    server: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// A box with one running Honeygain, where the pulled image has `config`.
async fn with_image(config: Value, tune: impl FnOnce(&mut WorkerState)) -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let engine = Arc::new(Mutex::new(FakeDockerState::new()));
    {
        let mut g = engine.lock().unwrap();
        g.add_container(
            "old-hg",
            "cashpilot-honeygain",
            "honeygain",
            "running",
            json!([]),
        );
        g.images.insert(
            "honeygain/honeygain:latest".into(),
            json!({"Id": "sha256:new", "Config": config}),
        );
    }
    let (docker, server) = spawn_fake_docker(engine.clone()).await;
    let mut state = Arc::try_unwrap(make_worker_state(docker, dir.path()))
        .ok()
        .unwrap();
    tune(&mut state);
    Bench {
        engine,
        router: build_worker_router_with_state(Arc::new(state)),
        server,
        _dir: dir,
    }
}

impl Bench {
    async fn deploy(&self, command: Option<&str>) -> (StatusCode, Value) {
        let mut spec = json!({
            "image": "honeygain/honeygain:latest",
            "expected_container": "old-hg",
            "volumes": {"hg_vol": {"bind": "/data", "mode": "rw"}},
        });
        if let Some(command) = command {
            spec["command"] = json!(command);
        }
        post_deploy(
            &self.router,
            "/api/containers/honeygain/deploy-checked",
            spec,
        )
        .await
    }

    fn untouched(&self, case: &str) {
        let g = self.engine.lock().unwrap();
        assert!(
            !g.calls.iter().any(|(m, p)| {
                m == "DELETE"
                    || p.ends_with("/stop")
                    || p.contains("/rename")
                    || p.contains("/create?name")
            }),
            "{case}: {:?}",
            g.calls
        );
        assert_eq!(g.containers["old-hg"]["State"]["Status"], "running");
    }
}

#[tokio::test]
async fn the_main_process_decides_whether_an_image_is_refused() {
    let refused = [
        (json!({"Cmd": ["/sbin/init"]}), None),
        (json!({"Cmd": ["/usr/sbin/init"]}), None),
        (json!({"Cmd": ["/lib/systemd/systemd"]}), None),
        (json!({"Cmd": ["/usr/lib/systemd/systemd"]}), None),
        (json!({"Cmd": ["systemd"]}), None),
        // The entrypoint runs first, whatever the command says.
        (json!({"Entrypoint": ["/sbin/init"], "Cmd": ["bash"]}), None),
        (json!({"Entrypoint": ["/sbin/init"]}), Some("earnapp run")),
        (json!({"Cmd": ["bash"]}), Some("/sbin/init")),
    ];
    for (config, command) in refused {
        let case = format!("{config} {command:?}");
        let b = with_image(config, |_| {}).await;
        let (status, body) = b.deploy(command).await;
        assert_eq!(status, StatusCode::CONFLICT, "{case}: {body}");
        let text = body["detail"].as_str().unwrap();
        assert!(
            text.contains("init system") && text.contains("':lite'"),
            "{case}: {text}"
        );
        b.untouched(&case);
    }

    let allowed = [
        (
            json!({"Entrypoint": ["entrypoint"], "Cmd": ["/sbin/init"]}),
            None,
        ),
        (json!({"Cmd": ["/sbin/init"]}), Some("earnapp run")),
        (json!({"Entrypoint": ["entrypoint"], "Cmd": null}), None),
        (json!({}), None),
    ];
    for (config, command) in allowed {
        let case = format!("{config} {command:?}");
        let b = with_image(config, |_| {}).await;
        let (status, body) = b.deploy(command).await;
        assert_eq!(status, StatusCode::OK, "{case}: {body}");
    }
}

/// The catalog's entrypoint replaces the image's, so it is the one that decides.
#[tokio::test]
async fn a_catalog_entrypoint_is_the_main_process() {
    for (entrypoint, want) in [
        (json!(["/run.sh"]), StatusCode::OK),
        (json!(["/sbin/init"]), StatusCode::CONFLICT),
    ] {
        let image_runs = if want == StatusCode::OK {
            "/sbin/init"
        } else {
            "/app/honeygain"
        };
        let b = with_image(json!({"Entrypoint": [image_runs]}), |state| {
            let mut entry = state.catalog.get("honeygain").unwrap().data().clone();
            entry.as_object_mut().unwrap().remove("rating");
            entry["docker"]["entrypoint"] = entrypoint.clone();
            let source = entry.to_string();
            let catalog = cashpilot_catalog::Catalog::load_entries(
                [("bandwidth/honeygain.yml".into(), source.as_bytes())],
                None,
            )
            .unwrap();
            assert!(catalog.get("honeygain").is_some(), "the entry was refused");
            state.catalog = Arc::new(catalog);
        })
        .await;
        let (status, body) = b.deploy(None).await;
        assert_eq!(status, want, "{entrypoint}: {body}");
    }
}

#[tokio::test]
async fn the_image_is_there_before_the_running_container_goes() {
    let good = || json!({"Entrypoint": ["entrypoint"]});

    let b = with_image(good(), |_| {}).await;
    assert_eq!(b.deploy(None).await.0, StatusCode::OK);
    {
        let g = b.engine.lock().unwrap();
        let at = |part: &str| g.calls.iter().position(|(_, p)| p.contains(part)).unwrap();
        assert!(at("/images/create") < at("/containers/old-hg/stop"));
    }

    // The registry is down, but the box has a copy.
    let b = with_image(good(), |_| {}).await;
    b.engine
        .lock()
        .unwrap()
        .faults
        .insert("pull".into(), (500, "registry down".into()));
    let (status, body) = b.deploy(None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // No copy either, and then a copy Docker cannot describe.
    for gone in [true, false] {
        let b = with_image(good(), |_| {}).await;
        {
            let mut g = b.engine.lock().unwrap();
            if gone {
                g.images.remove("honeygain/honeygain:latest");
                g.faults
                    .insert("pull".into(), (500, "registry down".into()));
            } else {
                g.faults
                    .insert("inspect_image".into(), (500, "inspect failed".into()));
            }
        }
        let (status, body) = b.deploy(None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let text = body["detail"].as_str().unwrap();
        assert!(text.contains("honeygain/honeygain:latest"), "{text}");
        assert!(!gone || text.contains("registry down"), "{text}");
        b.untouched("no image");
    }
}

/// Past its deadline a deploy creates nothing, so the dashboard's hold on its IDs outlasts it.
#[tokio::test]
async fn a_deploy_past_its_deadline_creates_nothing_and_keeps_the_old_container() {
    for (slow, deadline) in [("/images/create", 300), ("/volumes/create", 1500)] {
        let b = with_image(json!({"Entrypoint": ["entrypoint"]}), |state| {
            assert_eq!(state.deploy_deadline, Duration::from_secs(3600));
            state.deploy_deadline = Duration::from_millis(deadline);
        })
        .await;
        b.engine.lock().unwrap().on_call = Some(Box::new(move |_, _, uri| {
            if uri.starts_with(slow) {
                std::thread::sleep(Duration::from_millis(deadline + 300));
            }
            None
        }));
        let (status, body) = b.deploy(None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{slow}: {body}");
        assert!(
            body["detail"].as_str().unwrap().contains("abandoned"),
            "{slow}: {body}"
        );
        let g = b.engine.lock().unwrap();
        assert!(g.create_bodies.is_empty(), "{slow}");
        assert_eq!(
            g.find_id("cashpilot-honeygain").as_deref(),
            Some("old-hg"),
            "{slow}"
        );
        assert_eq!(
            g.containers["old-hg"]["State"]["Status"], "running",
            "{slow}"
        );
    }
}
