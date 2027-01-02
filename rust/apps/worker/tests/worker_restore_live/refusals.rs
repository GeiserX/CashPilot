//! A restore, and the delete of what an unfinished one left, refuse without touching anything,
//! and never show Docker's own words.

use super::*;

const SLUG: &str = "proxybase-xyz";
const HELPER: &str = "cashpilot-proxybase-xyz.restore";
const DAEMON_WORDS: &str = "open /var/lib/docker/daemon-words";

struct TestBox {
    docker: FakeDocker,
    state: Arc<WorkerState>,
    app: Router,
    _dir: tempfile::TempDir,
}

async fn a_box(change: impl FnOnce(&mut WorkerState)) -> TestBox {
    let docker = FakeDocker::default();
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker_with(&host, dir.path(), change).await;
    TestBox {
        docker,
        state,
        app,
        _dir: dir,
    }
}

fn sockguard(reason: &str) -> Value {
    json!({"message": "request denied by sockguard policy", "reason_code": "request_denied",
           "reason": reason})
}

fn daemon_error() -> Value {
    json!({"message": DAEMON_WORDS})
}

impl TestBox {
    async fn restore(&self) -> (StatusCode, Value) {
        let bundle = make_bundle(SLUG, PB_FOLDER, b"key", 0, 0o600);
        let mut body = proxybase_catalog_spec(&self.state);
        body["bundle_b64"] = json!(STANDARD.encode(&bundle));
        body["passphrase"] = json!(PASS);
        let nonce = uuid::Uuid::new_v4().to_string();
        body["approval"] = json!(sign_restore(&self.state, SLUG, &bundle, &nonce));
        let uri = format!("/api/containers/{SLUG}/restore");
        req(&self.app, Method::POST, &uri, Some(body), &[]).await
    }

    /// A restore that wrote its volume and then failed: the helper and the volume stay.
    async fn unfinished(&self) {
        self.docker.inner.lock().unwrap().mutate_readback_bytes = true;
        let (st, got) = self.restore().await;
        assert_eq!(st, StatusCode::CONFLICT, "{got}");
        assert!(self.has_container(HELPER));
        assert!(self.has_volume());
    }

    async fn delete(&self, query: &str, approval: Option<&str>) -> (StatusCode, Value) {
        let uri = format!("/api/containers/{SLUG}?{query}");
        let header = approval.map(|token| (step_up::APPROVAL_HEADER, token));
        let headers: Vec<_> = header.into_iter().collect();
        req(&self.app, Method::DELETE, &uri, None, &headers).await
    }

    /// The set of volumes the owner is asked about.
    async fn critical_set(&self) -> String {
        let (st, got) = self.delete("delete_volumes=true", None).await;
        assert_eq!(st, StatusCode::CONFLICT, "{got}");
        assert_eq!(got["detail"]["error"], "critical_volume", "{got}");
        got["detail"]["critical_set"].as_str().unwrap().to_owned()
    }

    fn has_container(&self, name: &str) -> bool {
        let inner = self.docker.inner.lock().unwrap();
        inner
            .containers
            .values()
            .any(|c| c["Name"].as_str() == Some(&format!("/{name}")))
    }

    fn has_volume(&self) -> bool {
        self.docker
            .inner
            .lock()
            .unwrap()
            .volumes
            .contains_key(PB_VOL)
    }

    fn refuse(&self, method: Method, part: &'static str, status: StatusCode, body: Value) {
        let mut inner = self.docker.inner.lock().unwrap();
        inner.refused = vec![(method, part, status, body)];
    }

    /// The requests that change something on the box.
    fn writes(&self) -> Vec<String> {
        let calls = self.docker.calls().into_iter();
        calls.filter(|c| !c.starts_with("GET ")).collect()
    }

    /// A container of the service that mounts the volume at `target`.
    fn mount_at(&self, target: &str) {
        self.docker.inner.lock().unwrap().containers.insert(
            "service".into(),
            json!({
                "Id": "service",
                "Name": format!("/cashpilot-{SLUG}"),
                "Image": "img",
                "State": {"Status": "running", "Running": true},
                "Config": {"Labels": {"cashpilot.managed": "true", "cashpilot.service": SLUG}},
                "HostConfig": {},
                "NetworkSettings": {"Networks": {}},
                "Mounts": [{"Type": "volume", "Name": PB_VOL, "Destination": target}],
            }),
        );
        self.docker.inner.lock().unwrap().volumes.insert(
            PB_VOL.into(),
            json!({"Name": PB_VOL, "Labels": {"cashpilot.restore": "nonce"},
                   "CreatedAt": "2026-04-01T12:00:00Z"}),
        );
    }
}

/// Each approval has a nonce of its own, so two of them are never one.
fn approval(key: &str, target: &str) -> String {
    step_up::sign(
        key,
        step_up::ACTION_DELETE_CRITICAL,
        target,
        300,
        None,
        &uuid::Uuid::new_v4().to_string(),
    )
    .unwrap()
}

fn confirmed(set: &str) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("delete_volumes", "true")
        .append_pair("allow_delete_critical", "true")
        .append_pair("critical_set", set)
        .finish()
}

#[tokio::test]
async fn an_approval_to_delete_data_counts_for_one_service_one_box_and_one_time() {
    let b = a_box(|_| {}).await;
    b.unfinished().await;
    let set = b.critical_set().await;
    let query = confirmed(&set);
    let mine = step_up::delete_target(SLUG, &b.state.client_id, Some(&set));
    let other_service = step_up::delete_target("mysterium", &b.state.client_id, Some(&set));
    let other_box = step_up::delete_target(SLUG, "another-box", Some(&set));
    let before = b.writes();
    for (label, token) in [
        ("none", None),
        ("junk", Some("junk".to_owned())),
        (
            "another service",
            Some(approval(WORKER_KEY, &other_service)),
        ),
        ("another box", Some(approval(WORKER_KEY, &other_box))),
        (
            "another key",
            Some(approval("the-key-of-another-worker-0123456", &mine)),
        ),
    ] {
        let (st, got) = b.delete(&query, token.as_deref()).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{label}: {got}");
        assert_eq!(got["detail"]["error"], "step_up_rejected", "{label}");
    }
    assert_eq!(b.writes(), before, "nothing was removed");

    // Docker keeps the volume this time, so a second use would find it.
    let inner = &b.docker.inner;
    let volume = PB_VOL.to_owned();
    inner
        .lock()
        .unwrap()
        .fail_delete_volume_names
        .insert(volume);
    let token = approval(WORKER_KEY, &mine);
    let (st, got) = b.delete(&query, Some(&token)).await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["failed_volumes"], json!([PB_VOL]));
    inner.lock().unwrap().fail_delete_volume_names.clear();
    let before = b.writes();
    let (st, got) = b.delete(&query, Some(&token)).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{got}");
    assert_eq!(b.writes(), before);
    assert!(b.has_volume());
}

#[tokio::test]
async fn a_removal_and_a_deploy_of_one_service_never_run_together() {
    let b = a_box(|_| {}).await;
    b.mount_at(PB_TARGET);
    let busy = |deploying: usize, removing: usize| {
        let mut work = b.state.slug_work.lock().unwrap();
        work.deploying.insert(SLUG.into(), deploying);
        work.removing.insert(SLUG.into(), removing);
    };
    busy(1, 0);
    let (st, got) = b.delete("", None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    let text = got["detail"].as_str().unwrap();
    assert!(text.contains("deploy"), "{text}");

    busy(0, 1);
    for action in ["deploy", "start", "restart"] {
        let body = (action == "deploy").then(|| proxybase_catalog_spec(&b.state));
        let uri = format!("/api/containers/{SLUG}/{action}");
        let (st, got) = req(&b.app, Method::POST, &uri, body, &[]).await;
        assert_eq!(st, StatusCode::CONFLICT, "{action}: {got}");
        let text = got["detail"].as_str().unwrap();
        assert!(text.contains("removal"), "{action}: {text}");
    }
    assert!(b.writes().is_empty(), "{:?}", b.writes());

    busy(0, 0);
    let (st, got) = b.delete("", None).await;
    assert_eq!(st, StatusCode::OK, "{got}");
}

#[tokio::test]
async fn nothing_is_removed_while_the_hold_cannot_be_written() {
    let b = a_box(|_| {}).await;
    b.unfinished().await;
    let set = b.critical_set().await;
    // The record is lost, so only the helper still shows the unfinished restore, and a folder
    // is in the place of the file the worker writes first.
    let dir = &b.state.data_dir;
    std::fs::remove_file(dir.join(".restore_unfinished")).unwrap();
    std::fs::create_dir(dir.join(".restore_unfinished.tmp")).unwrap();
    let target = step_up::delete_target(SLUG, &b.state.client_id, Some(&set));
    let before = b.writes();
    let token = approval(WORKER_KEY, &target);
    let (st, got) = b.delete(&confirmed(&set), Some(&token)).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{got}");
    assert_eq!(b.writes(), before);
    assert!(b.has_container(HELPER));
    assert!(b.has_volume());

    std::fs::remove_dir(dir.join(".restore_unfinished.tmp")).unwrap();
    let token = approval(WORKER_KEY, &target);
    let (st, got) = b.delete(&confirmed(&set), Some(&token)).await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert!(!b.has_container(HELPER));
    assert!(!b.has_volume());
}

#[tokio::test]
async fn a_service_that_must_use_a_proxy_is_not_restored_without_one() {
    let only_proxied = a_box(|state| state.proxied_only = true).await;
    let (st, got) = only_proxied.restore().await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{got}");
    let text = got["detail"].as_str().unwrap();
    assert!(text.contains("CASHPILOT_PROXIED_ONLY"), "{text}");
    assert!(only_proxied.writes().is_empty());

    let routed = a_box(|_| {}).await;
    guards::route_mark(&routed.state.data_dir, SLUG, 7).unwrap();
    let (st, got) = routed.restore().await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{got}");
    assert!(routed.writes().is_empty(), "{:?}", routed.writes());
    for b in [&only_proxied, &routed] {
        assert!(guards::restore_marks_set(&b.state).unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_volume_that_cannot_be_checked_counts_as_there() {
    for (status, body, shown) in [
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            daemon_error(),
            "The worker's log has Docker's answer.",
        ),
        (
            StatusCode::FORBIDDEN,
            sockguard("volume inspect is not allowlisted"),
            "volume inspect is not allowlisted",
        ),
    ] {
        let b = a_box(|_| {}).await;
        b.refuse(Method::GET, "/volumes/proxybase-data", status, body);
        let (st, got) = b.restore().await;
        assert_eq!(st, StatusCode::CONFLICT, "{got}");
        assert_eq!(got["restored"], false, "{got}");
        let text = got["detail"].as_str().unwrap();
        assert!(text.contains("could not be checked"), "{text}");
        assert!(text.contains(shown), "{text}");
        assert!(!text.contains(DAEMON_WORDS), "{text}");
        assert!(b.writes().is_empty(), "{:?}", b.writes());
    }
}

#[tokio::test]
async fn an_empty_helper_goes_before_the_next_restore_and_one_that_stays_refuses_it() {
    let b = a_box(|_| {}).await;
    {
        let mut inner = b.docker.inner.lock().unwrap();
        inner.containers.insert(
            "helper".into(),
            json!({
                "Id": "helper",
                "Name": format!("/{HELPER}"),
                "Image": "img",
                "State": {"Status": "created", "Running": false},
                "Config": {"Labels": {"cashpilot.restore": "helper"}},
                "HostConfig": {},
                "NetworkSettings": {"Networks": {}},
                "Mounts": [{"Type": "volume", "Name": "a-volume-that-is-gone", "Destination": "/x"}],
            }),
        );
        inner.fail_delete_container_names.insert(HELPER.into());
    }
    let (st, got) = b.restore().await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["restored"], false, "{got}");
    let text = got["detail"].as_str().unwrap();
    assert!(text.contains(HELPER), "{text}");
    assert!(text.contains("could not be removed"), "{text}");
    assert!(!b.has_volume());
    assert!(!b.has_container("cashpilot-proxybase-xyz"));

    let inner = &b.docker.inner;
    inner.lock().unwrap().fail_delete_container_names.clear();
    let (st, got) = b.restore().await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert!(!b.has_container(HELPER));
    assert!(b.has_container("cashpilot-proxybase-xyz"));
}

#[tokio::test]
async fn a_restore_shows_the_socket_proxys_reason_and_never_dockers_words() {
    for (method, part, refused) in [
        (Method::POST, "/containers/create", StatusCode::FORBIDDEN),
        (Method::PUT, "/archive", StatusCode::CONFLICT),
    ] {
        let b = a_box(|_| {}).await;
        b.refuse(
            method.clone(),
            part,
            StatusCode::INTERNAL_SERVER_ERROR,
            daemon_error(),
        );
        let (st, got) = b.restore().await;
        assert!(!st.is_success(), "{part}: {got}");
        assert!(!got.to_string().contains("daemon-words"), "{part}: {got}");

        let b = a_box(|_| {}).await;
        let reason = "this request is not allowlisted";
        b.refuse(method, part, StatusCode::FORBIDDEN, sockguard(reason));
        let (st, got) = b.restore().await;
        assert_eq!(st, refused, "{part}: {got}");
        let text = got["detail"].as_str().unwrap();
        assert!(text.contains(reason), "{part}: {text}");
    }
}

#[tokio::test]
async fn data_of_an_unfinished_restore_is_critical_wherever_it_is_mounted() {
    let elsewhere = "/a/path/the/catalog/does/not/list";
    let b = a_box(|_| {}).await;
    b.mount_at(elsewhere);
    let record = [format!("{PB_VOL}:nonce")];
    assert!(guards::mark_restore_unfinished(
        &b.state, SLUG, true, &record
    ));
    let (st, got) = b.delete("delete_volumes=true", None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["detail"]["error"], "critical_volume", "{got}");
    assert_eq!(got["detail"]["blocked"][0]["volume"], PB_VOL);
    assert!(b.writes().is_empty());
    assert!(b.has_volume());

    // The same mount without a record is no critical volume.
    let b = a_box(|_| {}).await;
    b.mount_at(elsewhere);
    let (st, got) = b.delete("delete_volumes=true", None).await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["deleted_volumes"], json!([PB_VOL]));
}
