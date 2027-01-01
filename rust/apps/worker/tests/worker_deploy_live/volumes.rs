//! Named volumes: each copy of a service owns its own, and a volume this worker may not use
//! stops a redeploy before the running container is touched.

use super::*;

const SLUG: &str = "traffmonetizer";
const HOME: &str = "/var/lib/tm";

struct TestBox {
    docker: Arc<Mutex<FakeDockerState>>,
    router: Router,
    _dir: tempfile::TempDir,
    _server: tokio::task::JoinHandle<()>,
}

async fn worker(fake: FakeDockerState) -> TestBox {
    let dir = tempfile::tempdir().unwrap();
    let docker = Arc::new(Mutex::new(fake));
    let (client, server) = spawn_fake_docker(docker.clone()).await;
    let mut state = Arc::try_unwrap(make_worker_state(client, dir.path()))
        .ok()
        .unwrap();
    state.allowed_volume_roots_env = "/storage/cashpilot".into();
    TestBox {
        router: build_worker_router_with_state(Arc::new(state)),
        docker,
        _dir: dir,
        _server: server,
    }
}

/// Copies 1, 2, ... of the service, each on the named volume given for it.
fn copies(volumes: &[&str]) -> FakeDockerState {
    let mut fake = FakeDockerState::new();
    for (i, volume) in volumes.iter().enumerate() {
        let n = i + 1;
        let (id, name) = match n {
            1 => ("copy-1".to_owned(), format!("cashpilot-{SLUG}")),
            _ => (format!("copy-{n}"), format!("cashpilot-{SLUG}-{n}")),
        };
        let mounts = json!([{"Type": "volume", "Name": volume, "Destination": HOME, "RW": true}]);
        fake.add_container(&id, &name, SLUG, "running", mounts);
        if n > 1 {
            let copy = fake.containers.get_mut(&id).unwrap();
            copy["Labels"]["cashpilot.instance"] = json!(n.to_string());
            copy["Config"]["Labels"]["cashpilot.instance"] = json!(n.to_string());
        }
        fake.volumes
            .insert((*volume).to_owned(), json!({"Name": volume}));
    }
    fake
}

impl TestBox {
    async fn send(&self, method: &str, path: &str) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
            .body(Body::empty())
            .unwrap();
        let answer = self.router.clone().oneshot(request).await.unwrap();
        let status = answer.status();
        let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn remove(&self, rest: &str) -> Value {
        let path = format!("/api/containers/{SLUG}{rest}");
        let (status, body) = self.send("DELETE", &path).await;
        assert_eq!(status, StatusCode::OK, "{rest}: {body}");
        body
    }

    fn left(&self) -> (Vec<String>, Vec<String>) {
        let fake = self.docker.lock().unwrap();
        (
            fake.containers.keys().cloned().collect(),
            fake.volumes.keys().cloned().collect(),
        )
    }

    fn calls(&self) -> Vec<String> {
        let fake = self.docker.lock().unwrap();
        let calls = fake.calls.iter();
        calls
            .map(|(method, path)| format!("{method} {path}"))
            .collect()
    }
}

const OWN: [&str; 3] = [
    "traffmonetizer-data",
    "traffmonetizer-data-2",
    "traffmonetizer-data-3",
];

#[tokio::test]
async fn removing_one_copy_takes_its_own_volume_and_no_other() {
    let b = worker(copies(&OWN)).await;
    let body = b.remove("/instances/2").await;
    assert_eq!(body["deleted_volumes"], json!([OWN[1]]));
    assert!(body.get("failed_volumes").is_none(), "{body}");
    let (containers, volumes) = b.left();
    assert_eq!(containers, ["copy-1", "copy-3"]);
    assert_eq!(volumes, [OWN[0], OWN[2]]);
}

#[tokio::test]
async fn removing_a_copy_that_sits_on_another_copys_volume_deletes_no_volume() {
    for volume in [OWN[0], OWN[2], "someone-elses-data"] {
        let b = worker(copies(&[OWN[0], volume])).await;
        let body = b.remove("/instances/2").await;
        assert!(body.get("deleted_volumes").is_none(), "{volume}: {body}");
        let (containers, volumes) = b.left();
        assert_eq!(containers, ["copy-1"]);
        assert!(volumes.contains(&volume.to_owned()), "{volume}");
        assert!(!b.calls().iter().any(|c| c.starts_with("DELETE /volumes/")));
    }
}

#[tokio::test]
async fn a_copys_volume_docker_keeps_is_reported_and_one_already_gone_counts_as_deleted() {
    let mut fake = copies(&OWN[..2]);
    let fault = format!("remove_volume:{}", OWN[1]);
    fake.faults.insert(fault, (409, "volume is in use".into()));
    let b = worker(fake).await;
    let body = b.remove("/instances/2").await;
    assert_eq!(body["failed_volumes"], json!([OWN[1]]));
    assert!(body.get("deleted_volumes").is_none(), "{body}");
    assert_eq!(b.left().1, OWN[..2]);

    let mut fake = copies(&OWN[..2]);
    fake.volumes.remove(OWN[1]);
    let b = worker(fake).await;
    let body = b.remove("/instances/2").await;
    assert_eq!(body["deleted_volumes"], json!([OWN[1]]));
    assert!(body.get("failed_volumes").is_none(), "{body}");
}

#[tokio::test]
async fn removing_the_service_keeps_every_copys_data_unless_asked_to_delete_it() {
    let b = worker(copies(&OWN)).await;
    let body = b.remove("").await;
    assert_eq!(body["deleted_volumes"], json!([]), "{body}");
    assert_eq!(b.left(), (vec![], OWN.map(str::to_owned).to_vec()));

    let b = worker(copies(&OWN)).await;
    let body = b.remove("?delete_volumes=true").await;
    assert_eq!(body["deleted_volumes"], json!(OWN), "{body}");
    assert_eq!(b.left(), (vec![], vec![]));
}

#[tokio::test]
async fn a_volume_docker_keeps_does_not_stop_the_next_copy_from_going() {
    let mut fake = copies(&OWN);
    let fault = format!("remove_volume:{}", OWN[1]);
    fake.faults.insert(fault, (500, "slow disk".into()));
    let b = worker(fake).await;
    let body = b.remove("?delete_volumes=true").await;
    assert_eq!(body["failed_volumes"], json!([OWN[1]]), "{body}");
    assert_eq!(body["deleted_volumes"], json!([OWN[0], OWN[2]]), "{body}");
    assert_eq!(b.left(), (vec![], vec![OWN[1].to_owned()]));
}

async fn deploy_copy(volumes: Value) -> (TestBox, StatusCode, Value) {
    let mut fake = copies(&OWN[..1]);
    fake.images
        .insert("demo:1".into(), json!({"Id": "sha256:demo", "Config": {}}));
    let b = worker(fake).await;
    let path = format!("/api/containers/{SLUG}/deploy-checked");
    let spec = json!({"image": "demo:1", "instance": 2, "expected_container": "none",
        "volumes": volumes});
    let (status, body) = post_deploy(&b.router, &path, spec).await;
    (b, status, body)
}

#[tokio::test]
async fn a_second_copy_is_created_only_on_exactly_its_own_volume() {
    // A trailing slash is the same folder.
    for target in [HOME.to_owned(), format!("{HOME}/")] {
        let (b, status, body) = deploy_copy(json!({OWN[1]: {"bind": target, "mode": "rw"}})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let fake = b.docker.lock().unwrap();
        let created = &fake.create_bodies[&format!("cashpilot-{SLUG}-2")];
        let binds = created["HostConfig"]["Binds"].to_string();
        assert!(binds.contains(&format!("{}:{HOME}", OWN[1])), "{binds}");
    }
    let bind = |target: &str| json!({"bind": target, "mode": "rw"});
    for volumes in [
        json!({OWN[0]: bind(HOME)}),
        json!({OWN[2]: bind(HOME)}),
        json!({"someone-elses-data": bind(HOME)}),
        json!({OWN[1]: bind("/elsewhere")}),
        json!({OWN[1]: bind(HOME), "extra": bind("/extra")}),
        json!({"/storage/tm": bind(HOME)}),
    ] {
        let (b, status, body) = deploy_copy(volumes.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{volumes}: {body}");
        assert!(
            body["detail"].as_str().unwrap().contains("volumes"),
            "{body}"
        );
        assert!(b.calls().iter().all(|c| c.starts_with("GET ")), "{volumes}");
    }
}

const NOT_OURS: &str = "request denied by sockguard: owner policy denied access to volume";

async fn redeploy(
    volume: Option<&str>,
    fault: Option<(&str, u16, &str)>,
) -> (TestBox, u16, String) {
    let mut fake = FakeDockerState::new();
    fake.add_container(
        "old",
        "cashpilot-honeygain",
        "honeygain",
        "running",
        json!([{"Type": "volume", "Name": "node-data", "Destination": "/data", "RW": true}]),
    );
    if let Some(name) = volume {
        fake.volumes.insert(name.into(), json!({"Name": name}));
    }
    if let Some((step, code, text)) = fault {
        fake.faults.insert(step.into(), (code, text.into()));
    }
    let b = worker(fake).await;
    let spec = json!({"image": "honeygain/honeygain:latest", "expected_container": "old",
        "volumes": {"node-data": {"bind": "/data", "mode": "rw"},
                    "/storage/cashpilot": {"bind": "/host", "mode": "rw"}}});
    let path = "/api/containers/honeygain/deploy-checked";
    let (status, body) = post_deploy(&b.router, path, spec).await;
    (b, status.as_u16(), body.to_string())
}

fn at(calls: &[String], call: &str) -> Option<usize> {
    calls.iter().position(|c| c.starts_with(call))
}

#[tokio::test]
async fn a_missing_volume_is_made_before_the_container_and_an_existing_one_is_left_alone() {
    let create = "POST /containers/create?name=cashpilot-honeygain";
    let (b, status, body) = redeploy(None, None).await;
    assert_eq!(status, 200, "{body}");
    let calls = b.calls();
    let made: Vec<_> = calls
        .iter()
        .filter(|c| c.contains("/volumes/create"))
        .collect();
    assert_eq!(
        made,
        ["POST /volumes/create:node-data"],
        "the host folder is no volume"
    );
    assert!(at(&calls, "POST /volumes/create") < at(&calls, create));

    let (b, status, body) = redeploy(Some("node-data"), None).await;
    assert_eq!(status, 200, "{body}");
    let calls = b.calls();
    assert!(at(&calls, "POST /volumes/create").is_none() && at(&calls, create).is_some());
}

#[tokio::test]
async fn a_volume_of_someone_else_stops_the_redeploy_before_the_service_is_touched() {
    let fault = Some(("inspect_volume", 403, NOT_OURS));
    let (b, status, body) = redeploy(Some("node-data"), fault).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("was not made by this worker"), "{body}");
    assert!(
        body.contains("cashpilot-migrate") && body.contains("node-data"),
        "{body}"
    );
    untouched(&b);

    // Any other Docker error keeps its own words.
    let fault = Some(("inspect_volume", 500, "daemon broke"));
    let (b, status, body) = redeploy(Some("node-data"), fault).await;
    assert!(status >= 400, "{body}");
    assert!(!body.contains("was not made by this worker"), "{body}");
    untouched(&b);
}

/// The running service was not stopped, renamed or removed, and nothing was created.
fn untouched(b: &TestBox) {
    let calls = b.calls();
    let touched = [
        "/stop",
        "/rename",
        "/containers/create",
        "DELETE /containers",
    ];
    assert!(
        !calls.iter().any(|c| touched.iter().any(|t| c.contains(t))),
        "{calls:?}"
    );
    assert_eq!(
        b.docker.lock().unwrap().containers["old"]["State"]["Status"],
        "running"
    );
}

#[tokio::test]
async fn an_older_proxy_that_refuses_to_make_a_volume_leaves_that_to_docker() {
    let refused = "request denied by sockguard: the CashPilot worker does not use this call";
    let (b, status, body) = redeploy(None, Some(("create_volume", 403, refused))).await;
    assert_eq!(status, 200, "{body}");
    assert!(
        b.docker
            .lock()
            .unwrap()
            .create_bodies
            .contains_key("cashpilot-honeygain")
    );

    // A volume Docker itself cannot make stops it.
    let (b, status, body) = redeploy(None, Some(("create_volume", 500, "disk full"))).await;
    assert!(status >= 400, "{body}");
    untouched(&b);
}

#[tokio::test]
async fn the_dashboard_on_this_server_is_reported_as_updated_by_hand_only_when_hidden() {
    let refused = "request denied by sockguard: owner policy denied access to container";
    for (fault, says) in [
        (Some((403, refused)), json!(true)),
        (Some((500, "daemon broke")), json!(false)),
        (None, Value::Null),
    ] {
        let mut fake = FakeDockerState::new();
        if let Some((code, text)) = fault {
            fake.faults
                .insert("inspect_dashboard".into(), (code, text.into()));
        }
        let b = worker(fake).await;
        let (status, info) = b.send("GET", "/api/update/info").await;
        assert_eq!(status, StatusCode::OK, "{info}");
        assert_eq!(info["ui_by_hand"], says, "{info}");
        assert_eq!(info["ui_image"], "");
    }
}
