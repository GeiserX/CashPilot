//! What one image check makes of the worker's answers: what it installs, what it holds, and what
//! it leaves to the owner. The worker is a local stub; its own trial is tested in the worker.
use super::*;
use axum::{body::Bytes, http::Uri};
use cashpilot_store_server::OpenOptions;

const SLUG: &str = "honeygain";

struct Stub {
    answer: Value,
    deploy: (u16, Value),
    /// The slugs checked and the deploy bodies, in order.
    checks: Vec<String>,
    deploys: Vec<Value>,
    during_check: Option<Box<dyn FnOnce() + Send>>,
}

struct Fleet {
    state: ActionState,
    stub: Arc<Mutex<Stub>>,
    _dir: tempfile::TempDir,
}

fn catalog_image(slug: &str) -> Value {
    load_catalog().get(slug).unwrap().data()["docker"]["image"].clone()
}

/// The box runs `running`, and the tag names `latest`.
fn answer(running: &str, latest: &str) -> Value {
    json!({
        "floating": true,
        "ref": catalog_image(SLUG),
        "latest": {"id": latest, "digest": format!("digest-{latest}")},
        "containers": [{"instance": 1, "container_id": "a".repeat(64), "status": "running",
            "image_id": running, "digest": format!("digest-{running}")}],
    })
}

fn installed(build: &str, kept: &str) -> (u16, Value) {
    (
        200,
        json!({"container_id": "b".repeat(64), "image_update": {"new_image": build, "old_kept": kept}}),
    )
}

fn undone(code: &str) -> (u16, Value) {
    (
        409,
        json!({"detail": {"error": code, "message": "the reason"}}),
    )
}

impl Fleet {
    async fn new(mode: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let store = Arc::new(store);
        let stub = Arc::new(Mutex::new(Stub {
            answer: answer("old", "new"),
            deploy: installed("new", ""),
            checks: vec![],
            deploys: vec![],
            during_check: None,
        }));
        // Worker URLs reject loopback. No packet is sent to find the box's own address.
        let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        socket.connect("192.0.2.1:9").unwrap();
        let listener = tokio::net::TcpListener::bind((socket.local_addr().unwrap().ip(), 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let served = stub.clone();
        let app = Router::new().fallback(move |method: Method, uri: Uri, bytes: Bytes| {
            let served = served.clone();
            async move {
                let mut stub = served.lock().unwrap();
                let path = uri.path();
                let (code, body) = if let Some(path) = path.strip_suffix("/image-check") {
                    stub.checks.push(path.rsplit('/').next().unwrap().into());
                    if let Some(hook) = stub.during_check.take() {
                        hook();
                    }
                    (200, stub.answer.clone())
                } else if path.ends_with("/deploy-checked") && method == Method::GET {
                    (200, json!({"expected_container": "a".repeat(64)}))
                } else if path.ends_with("/deploy-checked") {
                    stub.deploys.push(serde_json::from_slice(&bytes).unwrap());
                    stub.deploy.clone()
                } else {
                    (404, json!({"detail": "Not Found"}))
                };
                (StatusCode::from_u16(code).unwrap(), Json(body))
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let encrypt = |text: &str| store.fernet().encrypt_value(text).unwrap();
        let spec = encrypt(
            &json!({"env": {"HONEYGAIN_EMAIL": "owner@example.org", "HONEYGAIN_PASSWORD": "fixture"}})
                .to_string(),
        );
        let key = encrypt("fixture-worker-key");
        let listed = json!([{"slug": SLUG, "deployed_by": "worker",
            "container_id": "a".repeat(12), "shape": {}}]);
        store.with_connection(|c| {
            c.execute(
                "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, system_info, containers, api_key_enc, key_confirmed)
                 VALUES (1, 'Box', ?1, 'box-id', 'online', datetime('now'), ?2, ?3, ?4, 1)",
                params![url, r#"{"docker_available":true,"features":["image_updates"]}"#, listed.to_string(), key],
            )
            .unwrap();
            c.execute(
                "INSERT INTO deployment_specs (worker_id, slug, spec_encrypted) VALUES (1, ?1, ?2)",
                params![SLUG, spec],
            )
            .unwrap();
        });
        let auth = AuthState::new(
            store.clone(),
            Secret::new("fixture-secret-key"),
            Default::default(),
            0.0,
            cashpilot_server_auth::SecureCookiePolicy::Never,
            false,
        )
        .unwrap();
        let fleet = Self {
            state: ActionState::new(Arc::new(auth), None),
            stub,
            _dir: dir,
        };
        fleet.choose(json!({"mode": mode}));
        fleet
    }

    fn choose(&self, settings: Value) {
        self.state
            .store
            .set_config("image_updates", &settings.to_string())
            .unwrap();
    }

    fn sql(&self, sql: &str) {
        self.state
            .store
            .with_connection(|c| c.execute_batch(sql).unwrap());
    }

    /// From now on no history row can be written, until [`Self::database_answers`].
    fn database_is_busy(&self) {
        self.sql("CREATE TRIGGER busy BEFORE INSERT ON image_updates BEGIN SELECT RAISE(ABORT,'busy'); END;");
    }

    fn database_answers(&self) {
        self.sql("DROP TRIGGER busy;");
    }

    fn worker_says(&self, answer: Value, deploy: (u16, Value)) {
        let mut stub = self.stub.lock().unwrap();
        stub.answer = answer;
        stub.deploy = deploy;
    }

    async fn check(&self) -> &'static str {
        check(&self.state, 1, SLUG).await.unwrap_or("error")
    }

    fn deploys(&self) -> usize {
        self.stub.lock().unwrap().deploys.len()
    }

    /// `(result, new image, detail)` of every row, oldest first.
    fn history(&self) -> Vec<(String, String, String)> {
        self.state.store.with_connection(|c| {
            c.prepare("SELECT result, new_image, detail FROM image_updates ORDER BY id")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        })
    }

    fn results(&self) -> Vec<String> {
        self.history().into_iter().map(|row| row.0).collect()
    }
}

#[tokio::test]
async fn off_pinned_and_unchanged_images_change_nothing() {
    let f = Fleet::new("off").await;
    assert_eq!(f.check().await, "off");
    assert!(f.stub.lock().unwrap().checks.is_empty(), "Off asks nobody");

    f.choose(json!({"mode": "auto"}));
    let mut pinned = answer("old", "new");
    pinned["floating"] = json!(false);
    let mut nameless = answer("old", "");
    nameless["latest"]["id"] = Value::Null;
    let mut empty = answer("old", "new");
    empty["containers"] = json!([]);
    for (said, want) in [
        (pinned, "pinned"),
        (nameless, "unknown"),
        (empty, "unknown"),
        (answer("new", "new"), "current"),
    ] {
        f.worker_says(said, installed("new", ""));
        assert_eq!(f.check().await, want);
    }
    assert_eq!(f.deploys(), 0);
    assert!(f.history().is_empty());
}

#[tokio::test]
async fn notify_announces_each_build_once() {
    let f = Fleet::new("notify").await;
    assert_eq!(f.check().await, "available");
    assert_eq!(f.check().await, "available");
    assert_eq!(f.results(), ["available"]);
    // Another build, and then the tag goes back to the first one.
    for build in ["newer", "new"] {
        f.worker_says(answer("old", build), installed(build, ""));
        assert_eq!(f.check().await, "available");
    }
    let builds: Vec<_> = f.history().into_iter().map(|row| row.1).collect();
    assert_eq!(builds, ["new", "newer", "new"]);
    assert_eq!(f.deploys(), 0, "Notify installs nothing");
}

#[tokio::test]
async fn auto_installs_only_the_build_it_checked() {
    let f = Fleet::new("auto").await;
    f.worker_says(answer("old", "new"), installed("new", "it is in use"));
    assert_eq!(f.check().await, "updated");
    {
        let stub = f.stub.lock().unwrap();
        assert_eq!(stub.deploys.len(), 1);
        let sent = &stub.deploys[0];
        assert_eq!(sent["expect_image"], "new");
        assert_eq!(sent["settle_seconds"], 120);
        assert_eq!(sent["expected_container"], "a".repeat(64));
    }
    assert_eq!(
        f.history(),
        [(
            "updated".into(),
            "new".into(),
            "The old image stays on disk: it is in use.".into()
        )]
    );
    let old: String = f.state.store.with_connection(|c| {
        c.query_row("SELECT old_image FROM image_updates", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(old, "old");
}

/// A build seen to fail on this box is never tried there again. One nobody judged is.
#[tokio::test]
async fn each_end_of_an_undone_update_is_held_or_tried_again() {
    for (code, outcome, row, named, held) in [
        (
            "image_update_rolled_back",
            "rolled_back",
            "rolled_back",
            "new",
            true,
        ),
        (
            "image_update_restore_failed",
            "restore_failed",
            "restore_failed",
            "new",
            true,
        ),
        // The owner is needed, but nobody judged the build: the row names none.
        (
            "image_update_restore_failed_unverified",
            "restore_failed",
            "restore_failed",
            "",
            false,
        ),
        (
            "image_update_unverified",
            "unverified",
            "failed",
            "new",
            false,
        ),
        ("image_update_unsupported", "failed", "failed", "new", false),
    ] {
        let f = Fleet::new("auto").await;
        f.worker_says(answer("old", "new"), undone(code));
        assert_eq!(f.check().await, outcome, "{code}");
        assert_eq!(
            f.history(),
            [(row.into(), named.into(), "the reason".into())],
            "{code}"
        );

        f.worker_says(answer("old", "new"), installed("new", ""));
        if held {
            for _ in 0..3 {
                assert_eq!(f.check().await, "held", "{code}");
            }
            assert_eq!(f.deploys(), 1, "{code}");
            // A newer build is tried.
            f.worker_says(answer("old", "newer"), installed("newer", ""));
        }
        assert_eq!(f.check().await, "updated", "{code}");
        assert_eq!(f.deploys(), 2, "{code}");
    }
}

#[tokio::test]
async fn a_hold_survives_a_database_that_does_not_answer() {
    let f = Fleet::new("auto").await;
    f.database_is_busy();
    f.worker_says(answer("old", "new"), undone("image_update_rolled_back"));
    assert_eq!(f.check().await, "rolled_back");
    assert_eq!(f.check().await, "held");
    assert_eq!(f.deploys(), 1);
    assert!(f.history().is_empty());
    // The row is written at the next check, whatever the tag names by then.
    f.database_answers();
    f.worker_says(answer("old", "old"), installed("old", ""));
    assert_eq!(f.check().await, "current");
    assert_eq!(f.results(), ["rolled_back"]);
    f.worker_says(answer("old", "new"), installed("new", ""));
    assert_eq!(f.check().await, "held");
}

#[tokio::test]
async fn rows_that_wait_are_written_in_their_order() {
    let f = Fleet::new("auto").await;
    f.database_is_busy();
    f.worker_says(answer("old", "new"), undone("image_update_unverified"));
    assert_eq!(f.check().await, "unverified");
    // Nobody judged it, so the waiting row holds nothing: the build is tried again.
    f.worker_says(
        answer("old", "new"),
        undone("image_update_restore_failed_unverified"),
    );
    assert_eq!(f.check().await, "restore_failed");
    f.worker_says(answer("old", "new"), installed("new", ""));
    assert_eq!(f.check().await, "updated");
    // A notice waits behind them: written first, it would hide them.
    f.choose(json!({"mode": "notify"}));
    f.worker_says(answer("new", "newer"), installed("newer", ""));
    assert_eq!(f.check().await, "deferred");
    assert!(f.history().is_empty());
    f.database_answers();
    assert_eq!(f.check().await, "available");
    assert_eq!(
        f.results(),
        ["failed", "restore_failed", "updated", "available"]
    );
}

#[tokio::test]
async fn an_app_an_update_left_down_waits_for_its_owner() {
    let mut stopped = answer("old", "new");
    stopped["containers"][0]["status"] = json!("exited");
    // Started by hand, but under the name the update set aside.
    let mut aside = answer("old", "new");
    aside["containers"][0]["set_aside"] = json!(true);

    for (mode, after) in [("notify", "available"), ("auto", "updated")] {
        for waiting in [&stopped, &aside] {
            let f = Fleet::new(mode).await;
            f.sql("INSERT INTO image_updates (worker_id, slug, result, new_image) VALUES (1, 'honeygain', 'restore_failed', '')");
            f.worker_says(waiting.clone(), installed("new", ""));
            assert_eq!(f.check().await, "needs_owner", "{mode}");
            assert_eq!(
                f.results(),
                ["restore_failed"],
                "nothing is written over it"
            );
            assert_eq!(f.deploys(), 0);
            // The owner started it.
            f.worker_says(answer("old", "new"), installed("new", ""));
            assert_eq!(f.check().await, after, "{mode}");
        }
    }

    // A failure that could not be written yet counts the same.
    let f = Fleet::new("auto").await;
    f.database_is_busy();
    f.worker_says(
        answer("old", "new"),
        undone("image_update_restore_failed_unverified"),
    );
    assert_eq!(f.check().await, "restore_failed");
    f.worker_says(stopped, installed("new", ""));
    assert_eq!(f.check().await, "needs_owner");
    assert_eq!(f.deploys(), 1);
}

#[tokio::test]
async fn an_update_never_starts_or_guesses_a_copy() {
    let mut stopped = answer("old", "new");
    stopped["containers"][0]["status"] = json!("exited");
    let mut aside = answer("old", "new");
    aside["containers"][0]["set_aside"] = json!(true);
    let mut two = answer("old", "new");
    let mut second = two["containers"][0].clone();
    second["instance"] = json!(2);
    two["containers"].as_array_mut().unwrap().push(second);
    let mut other = answer("old", "new");
    other["ref"] = json!("someone/else:latest");

    for (said, why) in [
        (stopped, "not every copy of it is running"),
        (aside, "set-aside name"),
        (two, "2 copies"),
        (other, "it runs someone/else:latest"),
    ] {
        let f = Fleet::new("auto").await;
        f.worker_says(said, installed("new", ""));
        assert_eq!(f.check().await, "skipped", "{why}");
        assert_eq!(f.check().await, "skipped", "{why}");
        let history = f.history();
        assert_eq!(history.len(), 1, "said once: {history:?}");
        assert!(history[0].2.contains(why), "{history:?}");
        assert_eq!(f.deploys(), 0, "{why}");
    }
}

#[tokio::test]
async fn a_choice_saved_during_the_check_decides() {
    for (mode, want, rows) in [("off", "off", 0), ("notify", "available", 1)] {
        let f = Fleet::new("auto").await;
        let store = f.state.store.clone();
        f.stub.lock().unwrap().during_check = Some(Box::new(move || {
            let choice = json!({"mode": "auto", "services": {SLUG: mode}});
            store
                .set_config("image_updates", &choice.to_string())
                .unwrap();
        }));
        assert_eq!(f.check().await, want);
        assert_eq!(f.deploys(), 0, "{mode}");
        assert_eq!(f.history().len(), rows, "{mode}");
    }
}

#[tokio::test]
async fn an_update_the_worker_made_counts_when_the_records_after_it_fail() {
    let f = Fleet::new("auto").await;
    f.sql(
        "CREATE TRIGGER no_spec_i BEFORE INSERT ON deployment_specs BEGIN SELECT RAISE(ABORT,'busy'); END;
         CREATE TRIGGER no_spec_u BEFORE UPDATE ON deployment_specs BEGIN SELECT RAISE(ABORT,'busy'); END;",
    );
    assert_eq!(f.check().await, "updated");
    assert_eq!(f.results(), ["updated"]);
}

#[tokio::test]
async fn a_worker_that_cannot_run_the_trial_gets_no_update() {
    let f = Fleet::new("auto").await;
    f.sql(r#"UPDATE workers SET system_info = '{"docker_available":true,"features":[]}'"#);
    assert_eq!(f.check().await, "failed");
    assert_eq!(f.deploys(), 0);
    let history = f.history();
    assert!(history[0].2.contains("too old"), "{history:?}");
}

/// An older worker does not clean the registry's error, so the dashboard does.
#[tokio::test]
async fn a_registry_login_never_reaches_the_history() {
    let f = Fleet::new("auto").await;
    f.worker_says(
        answer("old", "new"),
        (
            409,
            json!({"detail": {"error": "image_update_rolled_back",
                "message": "pull from HTTPS://me:hunter2@registry.example/x?sig=abc&cred=k3y failed"}}),
        ),
    );
    assert_eq!(f.check().await, "rolled_back");
    let detail = &f.history()[0].2;
    assert!(detail.contains("failed"), "{detail}");
    for secret in ["hunter2", "abc", "k3y"] {
        assert!(!detail.contains(secret), "{detail}");
    }
}

#[test]
fn the_dashboard_waits_out_the_trial_and_the_clean_stop() {
    let plain = direct_deploy_timeout("storj", None);
    assert_eq!(plain, crate::worker_proxy::deploy_timeout("storj"));
    // 120 s, 30 s of grace, and the 300 s storj may take to stop.
    assert_eq!(
        direct_deploy_timeout("storj", Some(120)),
        plain + Duration::from_secs(120 + 30 + 300)
    );
}

#[tokio::test]
async fn a_box_pauses_for_a_minute_after_it_changed_an_app() {
    let f = Fleet::new("auto").await;
    f.choose(json!({"mode": "auto", "services": {"storj": "notify"}}));
    let listed = json!([
        {"slug": SLUG, "deployed_by": "worker", "container_id": "a".repeat(12), "shape": {}},
        {"slug": "storj", "deployed_by": "worker", "container_id": "a".repeat(12), "shape": {}},
    ]);
    f.state.store.with_connection(|c| {
        c.execute("UPDATE workers SET containers=?", [listed.to_string()])
            .unwrap()
    });
    let state = f.state.clone();
    let run = tokio::spawn(async move { check_all(&state, true).await.is_ok() });
    let wait = |n: usize| {
        let f = &f;
        async move {
            tokio::time::timeout(Duration::from_secs(20), async {
                while f.history().len() < n {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap()
        }
    };
    wait(1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(f.stub.lock().unwrap().checks, [SLUG], "it pauses first");
    let pass = async |seconds: u64| {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::time::resume();
    };
    pass(50).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(f.stub.lock().unwrap().checks, [SLUG], "for a whole minute");
    pass(11).await;
    wait(2).await;
    assert_eq!(f.results(), ["updated", "available"]);
    assert!(run.await.unwrap());
}

fn bell(f: &Fleet, outcome: Option<&'static str>) -> Vec<String> {
    let outcomes = outcome
        .map(|o| (format!("1|{SLUG}"), o))
        .into_iter()
        .collect();
    refresh(&f.state, outcomes);
    f.state
        .images
        .alerts()
        .iter()
        .map(|a| text(&a["error"]).to_owned())
        .collect()
}

#[tokio::test]
async fn a_bell_entry_goes_once_a_check_answers_it() {
    let f = Fleet::new("auto").await;
    f.sql("INSERT INTO image_updates (worker_id, slug, result, new_image) VALUES (1, 'honeygain', 'available', 'new')");
    assert_eq!(bell(&f, None).len(), 1);
    // The box runs the newest build again, also after a restart of the dashboard.
    assert!(bell(&f, Some("current")).is_empty());
    assert!(bell(&f, None).is_empty());
    // A notice that could not be written opens nothing. The same build seen again does.
    assert!(bell(&f, Some("deferred")).is_empty());
    assert_eq!(bell(&f, Some("available")).len(), 1);
    assert_eq!(bell(&f, None).len(), 1);

    f.sql("INSERT INTO image_updates (worker_id, slug, result, new_image, detail) VALUES (1, 'honeygain', 'rolled_back', 'new', 'undone')");
    assert_eq!(bell(&f, Some("off")), ["On Box: undone"]);
    assert_eq!(bell(&f, None).len(), 1);
    assert!(bell(&f, Some("held")).is_empty());
    assert!(bell(&f, None).is_empty());

    for (image, says) in [
        ("", "An update on Box left the old container stopped."),
        (
            "new",
            "A new build failed on Box, and the old container did not start again.",
        ),
    ] {
        f.sql(&format!("INSERT INTO image_updates (worker_id, slug, result, new_image) VALUES (1, 'honeygain', 'restore_failed', '{image}')"));
        let entries = bell(&f, None);
        assert!(entries[0].starts_with(says), "{entries:?}");
        assert!(entries[0].contains("dashboard"), "{entries:?}");
    }
}

#[tokio::test]
async fn a_long_history_keeps_holds_and_the_newest_row_of_each_app() {
    let f = Fleet::new("auto").await;
    f.sql(
        "INSERT INTO image_updates (worker_id, slug, result, new_image) VALUES
           (1, 'honeygain', 'rolled_back', 'bad'), (1, 'honeygain', 'restore_failed', 'worse'),
           (1, 'honeygain', 'updated', 'older'), (1, 'honeygain', 'updated', 'newest'),
           (1, 'storj', 'available', 'x');
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1100)
         INSERT INTO image_updates (worker_id, slug, result, new_image)
           SELECT 1, 'busy', 'updated', i FROM n;",
    );
    let row = Event {
        wid: 1,
        slug: "busy".into(),
        result: "updated",
        old: String::new(),
        new: "last".into(),
        old_digest: String::new(),
        new_digest: String::new(),
        detail: "x".repeat(2000),
    };
    row.write(&f.state.store).unwrap();
    let history = f.history();
    let of_others: Vec<_> = history
        .iter()
        .filter(|(_, image, _)| ["bad", "worse", "older", "newest", "x"].contains(&image.as_str()))
        .map(|row| row.1.as_str())
        .collect();
    assert_eq!(of_others, ["bad", "worse", "newest", "x"]);
    assert_eq!(history.len(), 1000 + 4);
    assert_eq!(history.last().unwrap().2.len(), 1000);

    // Insert and prune are one step: a prune that fails takes the row back.
    f.sql("CREATE TRIGGER stuck BEFORE DELETE ON image_updates BEGIN SELECT RAISE(ABORT,'busy'); END;");
    assert!(row.write(&f.state.store).is_err());
    assert_eq!(f.history().len(), 1000 + 4);
}

/// An edit to a custom service waits for the owner's redeploy, so an update must not bring it in.
#[tokio::test]
async fn an_update_never_brings_in_an_edit_of_a_custom_service() {
    let f = Fleet::new("auto").await;
    let id = "a".repeat(64);
    let own = crate::action_routes::deployment::device_hostname_for(Some("box-id"), 1);
    let blocker = |definition: Value, recorded: Value, mounts: Value, live: &str| {
        let image = "example/mine:latest";
        let mut definition = definition;
        definition["name"] = json!("Mine");
        definition["image"] = json!(image);
        let mut recorded = recorded;
        recorded["image"] = json!(image);
        if recorded.get("env").is_none() {
            recorded["env"] = json!({});
        }
        let keys: Vec<_> = recorded["env"].as_object().unwrap().keys().collect();
        let listed = json!([{"slug": "custom-mine", "deployed_by": "worker",
            "container_id": &id[..12], "shape": {"image": image, "mounts": mounts, "env_keys": keys}}]);
        let encrypt = |v: &Value| {
            f.state
                .store
                .fernet()
                .encrypt_value(&v.to_string())
                .unwrap()
        };
        f.state.store.with_connection(|c| {
            c.execute("DELETE FROM custom_services", []).unwrap();
            c.execute("DELETE FROM deployment_specs", []).unwrap();
            c.execute(
                "INSERT INTO custom_services (slug, definition_encrypted) VALUES ('custom-mine', ?)",
                [encrypt(&definition)],
            )
            .unwrap();
            c.execute(
                "INSERT INTO deployment_specs (worker_id, slug, spec_encrypted) VALUES (1, 'custom-mine', ?)",
                [encrypt(&recorded)],
            )
            .unwrap();
            c.execute("UPDATE workers SET containers=?", [listed.to_string()])
                .unwrap();
        });
        let said = json!({"ref": image, "containers": [{"container_id": live}]});
        drift::blocker(&f.state, 1, "custom-mine", &said)
            .unwrap_or_else(|e| panic!("the blocker answered {}", e.status))
    };
    let env = |value: &str| json!([{"key": "NAME", "value": value}]);

    let same = json!({"command": "run --fast", "data_path": "/data"});
    for (case, definition, recorded, mounts) in [
        (
            "unchanged",
            same.clone(),
            json!({"command": "run --fast"}),
            json!(["/data"]),
        ),
        (
            "the same value",
            json!({"env": env("a")}),
            json!({"env": {"NAME": "a"}}),
            json!([]),
        ),
        (
            "this box's own name",
            json!({"env": env("box-{hostname}")}),
            json!({"env": {"NAME": format!("box-{own}")}}),
            json!([]),
        ),
        (
            "the old shared name, which a redeploy keeps",
            json!({"env": env("box-{hostname}")}),
            json!({"env": {"NAME": format!("box-{}", deployment::raw_hostname_prefix())}}),
            json!([]),
        ),
    ] {
        assert_eq!(blocker(definition, recorded, mounts, &id), None, "{case}");
    }

    let secret = "new-value";
    for (definition, recorded, mounts, why) in [
        (
            json!({"command": "run --slow"}),
            json!({"command": "run --fast"}),
            json!([]),
            "older command",
        ),
        (
            json!({"data_path": "/data"}),
            json!({}),
            json!([]),
            "no mount at /data",
        ),
        (json!({}), json!({"instances": 2}), json!([]), "2 copies"),
        (
            json!({"env": env(secret)}),
            json!({"env": {"NAME": "old-value"}}),
            json!([]),
            "not deployed yet",
        ),
        (
            json!({"env": env("node-{hostname}")}),
            json!({"env": {"NAME": format!("box-{own}")}}),
            json!([]),
            "not deployed yet",
        ),
        (
            json!({}),
            json!({"hostname": "node-a"}),
            json!([]),
            "own hostname",
        ),
        (
            json!({"data_path": "/data"}),
            json!({}),
            json!(["/data", "/var/lib/mine"]),
            "/var/lib/mine outside its data path",
        ),
    ] {
        let said = blocker(definition, recorded, mounts, &id).expect(why);
        assert!(said.contains(why), "{said}");
        assert!(
            !said.contains(secret) && !said.contains("old-value"),
            "{said}"
        );
    }
    let said = blocker(json!({}), json!({}), json!([]), &"f".repeat(64)).unwrap();
    assert!(
        said.contains("does not describe the container that runs now"),
        "{said}"
    );
}
