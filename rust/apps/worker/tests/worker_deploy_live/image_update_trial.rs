//! The trial after an automatic image update: the new build is watched before the old container
//! goes, a bad build is undone, and the answer says what the dashboard may hold.
//!
//! Production watches for 120 s with 30 s of grace. Here the trial is 1 s, the shortest the
//! route takes, and the grace is shorter still.
use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

use cashpilot_catalog::Catalog;

use super::*;

const OLD: &str = "old-hg";
/// What the owner typed in the form.
const TYPED: &str = "typed by the owner";
/// The first container the fake makes.
const NEW: &str = "cid-0001";
const NAME: &str = "cashpilot-honeygain";
const BUILD: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";

const ROLLED_BACK: &str = "image_update_rolled_back";
const UNVERIFIED: &str = "image_update_unverified";
const RESTORE_FAILED: &str = "image_update_restore_failed";
const RESTORE_FAILED_UNVERIFIED: &str = "image_update_restore_failed_unverified";

struct Trial {
    engine: Arc<Mutex<FakeDockerState>>,
    router: Router,
    server: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for Trial {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Trial {
    /// A running Honeygain whose catalog entry declares `signals`.
    async fn new(signals: Value, tune: impl FnOnce(&mut WorkerState)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let engine = Arc::new(Mutex::new(FakeDockerState::new()));
        engine
            .lock()
            .unwrap()
            .add_container(OLD, NAME, "honeygain", "running", json!([]));
        let (docker, server) = spawn_fake_docker(engine.clone()).await;
        let mut state = Arc::try_unwrap(make_worker_state(docker, dir.path()))
            .ok()
            .unwrap();
        let mut entry = state.catalog.get("honeygain").unwrap().data().clone();
        entry.as_object_mut().unwrap().remove("rating");
        entry["docker"]["health_signals"] = signals;
        // JSON is YAML too.
        let source = entry.to_string();
        let catalog = Catalog::load_entries(
            [(PathBuf::from("bandwidth/honeygain.yml"), source.as_bytes())],
            None,
        )
        .unwrap();
        assert!(catalog.get("honeygain").is_some(), "the entry was refused");
        state.catalog = Arc::new(catalog);
        tune(&mut state);
        Self {
            engine,
            router: build_worker_router_with_state(Arc::new(state)),
            server,
            _dir: dir,
        }
    }

    fn hook(
        &self,
        hook: impl FnMut(&mut FakeDockerState, &str, &str) -> Option<(u16, String)> + Send + 'static,
    ) {
        self.engine.lock().unwrap().on_call = Some(Box::new(hook));
    }

    /// `look` runs before each look at the started new container, with the time since the first.
    fn on_look(
        &self,
        mut look: impl FnMut(&mut FakeDockerState, Duration) -> Option<(u16, String)> + Send + 'static,
    ) {
        let mut first = None;
        self.hook(move |g, method, uri| {
            if method != "GET" || uri != format!("/containers/{NEW}/json") || !started(g, NEW) {
                return None;
            }
            let first = *first.get_or_insert_with(Instant::now);
            look(g, first.elapsed())
        });
    }

    async fn update(&self) -> (StatusCode, Value) {
        post_deploy(
            &self.router,
            "/api/containers/honeygain/deploy-checked",
            json!({
                "image": "honeygain/honeygain:latest",
                "expected_container": OLD,
                "settle_seconds": 1,
                "expect_image": BUILD,
            }),
        )
        .await
    }

    /// The update was undone with `code`, its message says `why`, and the old one runs again.
    async fn undone(&self, code: &str, why: &str, case: &str) {
        let (status, body) = self.update().await;
        assert_eq!(status, StatusCode::CONFLICT, "{case}: {body}");
        assert_eq!(body["detail"]["error"], code, "{case}: {body}");
        let message = body["detail"]["message"].as_str().unwrap();
        assert!(message.contains(why), "{case}: {message}");
        self.old_is_back(case);
    }

    fn old_is_back(&self, case: &str) {
        let g = self.engine.lock().unwrap();
        assert_eq!(g.find_id(NAME).as_deref(), Some(OLD), "{case}");
        assert_eq!(g.containers[OLD]["State"]["Status"], "running", "{case}");
        assert_eq!(g.containers.len(), 1, "{case}: the new one was left behind");
        assert!(
            !g.calls
                .iter()
                .any(|(m, p)| m == "DELETE" && p.starts_with("/images/")),
            "{case}: an undone update deletes no image"
        );
    }

    async fn passes(&self, case: &str) -> Value {
        let (status, body) = self.update().await;
        assert_eq!(status, StatusCode::OK, "{case}: {body}");
        let g = self.engine.lock().unwrap();
        assert_eq!(g.find_id(NAME).as_deref(), Some(NEW), "{case}");
        assert!(!g.containers.contains_key(OLD), "{case}: the old one stays");
        body
    }
}

fn started(g: &FakeDockerState, id: &str) -> bool {
    g.calls
        .contains(&("POST".into(), format!("/containers/{id}/start")))
}

fn refused(text: &str) -> Option<(u16, String)> {
    Some((500, text.to_owned()))
}

fn grace(millis: u64) -> impl FnOnce(&mut WorkerState) {
    move |state| state.settle_grace = Duration::from_millis(millis)
}

#[tokio::test]
async fn production_watches_every_5_s_with_30_s_of_grace() {
    let docker = DockerClient::new(DockerEndpoint::Tcp {
        host: "127.0.0.1".into(),
        port: 1,
    });
    let auth = WorkerAuthConfig {
        worker_key: None,
        fleet_key: None,
        key_pending: false,
        worker_name: "w".into(),
        worker_url: "http://127.0.0.1:8081".into(),
    };
    let state = WorkerState::new(auth, docker);
    assert_eq!(state.settle_poll_interval, Duration::from_secs(5));
    assert_eq!(state.settle_grace, Duration::from_secs(30));
    assert_eq!(state.restart_look_step, Duration::from_millis(2500));
}

#[tokio::test]
async fn a_build_that_does_not_stay_healthy_is_undone_and_named_as_bad() {
    type Break = fn(&mut FakeDockerState);
    let cases: [(&str, &str, Break); 5] = [
        ("stopped", "stopped (exit code 3)", |g| {
            g.containers.get_mut(NEW).unwrap()["State"] =
                json!({"Status": "exited", "Running": false, "ExitCode": 3})
        }),
        ("restarted", "restarted by Docker (2x)", |g| {
            g.containers.get_mut(NEW).unwrap()["RestartCount"] = json!(2)
        }),
        ("unhealthy", "unhealthy", |g| {
            g.containers.get_mut(NEW).unwrap()["State"]["Health"] = json!({"Status": "unhealthy"})
        }),
        ("removed", "is gone", |g| {
            g.containers.remove(NEW);
        }),
        ("starting", "had not passed its own health check", |g| {
            g.containers.get_mut(NEW).unwrap()["State"]["Health"] = json!({"Status": "starting"})
        }),
    ];
    for (case, why, break_it) in cases {
        let t = Trial::new(json!([]), grace(1000)).await;
        t.on_look(move |g, _| {
            break_it(g);
            None
        });
        t.undone(ROLLED_BACK, why, case).await;
    }
}

#[tokio::test]
async fn a_build_docker_cannot_describe_is_undone_but_not_called_bad() {
    // A backup pauses a container while it reads its volumes: that is no stop of the build.
    let paused = Trial::new(json!([]), |_| {}).await;
    paused.on_look(|g, _| {
        let state = &mut g.containers.get_mut(NEW).unwrap()["State"];
        state["Status"] = json!("paused");
        state["Paused"] = json!(true);
        None
    });
    paused
        .undone(UNVERIFIED, "did not describe", "paused")
        .await;

    let silent = Trial::new(json!([]), |_| {}).await;
    silent.on_look(|_, _| refused("server error"));
    silent
        .undone(UNVERIFIED, "did not describe", "silent")
        .await;

    // One look without an answer is looked at again.
    let blip = Trial::new(json!([]), grace(5000)).await;
    let mut looks = 0;
    blip.on_look(move |_, at| {
        looks += 1;
        (looks == 1 || at >= Duration::from_secs(1) && looks % 2 == 0)
            .then(|| (500, "server error".to_owned()))
    });
    blip.passes("one look without an answer").await;
}

#[tokio::test]
async fn a_health_check_has_the_grace_to_pass_and_no_longer() {
    let turns_healthy_at = |millis: u64| {
        move |g: &mut FakeDockerState, at: Duration| {
            let healthy = at >= Duration::from_millis(millis);
            g.containers.get_mut(NEW).unwrap()["State"]["Health"] =
                json!({"Status": if healthy { "healthy" } else { "starting" }});
            None
        }
    };
    let in_time = Trial::new(json!([]), grace(10_000)).await;
    in_time.on_look(turns_healthy_at(1300));
    in_time.passes("healthy in the grace").await;

    let too_late = Trial::new(json!([]), grace(200)).await;
    too_late.on_look(turns_healthy_at(1900));
    let (status, body) = too_late.update().await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    too_late.old_is_back("healthy after the grace");
}

/// The last look must also end within the grace: a container can stop while Docker takes its time.
#[tokio::test]
async fn a_look_docker_answers_after_the_grace_does_not_pass() {
    let t = Trial::new(json!([]), |state| {
        // The looks fall at 0, 0.4, 0.8 and 1.2 s. The trial ends at 1 s, the grace at 1.5 s.
        state.settle_poll_interval = Duration::from_millis(400);
        state.settle_grace = Duration::from_millis(500);
    })
    .await;
    t.on_look(|_, at| {
        if at >= Duration::from_millis(1050) {
            std::thread::sleep(Duration::from_millis(700));
        }
        None
    });
    t.undone(UNVERIFIED, "did not describe", "a slow last look")
        .await;
}

#[tokio::test]
async fn a_known_failure_in_the_log_undoes_the_update_unless_something_excuses_it() {
    let line = "update server cannot be reached\n";
    let signal = json!([{"pattern": "CANNOT be reached", "unless": "connected to server",
        "means": "It cannot start."}]);
    let long = format!("{line}{}", "ordinary line\n".repeat(6000));

    for (case, log) in [("plain", line), ("far back in a long log", long.as_str())] {
        let t = Trial::new(signal.clone(), |_| {}).await;
        t.engine.lock().unwrap().logs.insert(NEW.into(), log.into());
        let reads = Arc::new(Mutex::new(Vec::new()));
        let seen = reads.clone();
        t.hook(move |_, _, uri| {
            if uri.contains("/logs?") {
                seen.lock().unwrap().push(uri.to_owned());
            }
            None
        });
        t.undone(
            ROLLED_BACK,
            "logged a known failure (It cannot start.)",
            case,
        )
        .await;
        // The old build's hour is cut to a length, the new build's trial is read in full.
        let reads = reads.lock().unwrap();
        assert!(
            reads
                .iter()
                .any(|r| r.contains(OLD) && r.contains("tail=5000")),
            "{reads:?}"
        );
        assert!(
            reads
                .iter()
                .any(|r| r.contains(NEW) && !r.contains("tail=") && r.contains("since=")),
            "{reads:?}"
        );
    }

    let excused = [
        (
            "its unless line",
            signal.clone(),
            "",
            format!("{line}connected to server\n"),
        ),
        (
            "an idle signal",
            json!([{"pattern": "cannot be reached", "state": "idle"}]),
            "",
            line.to_owned(),
        ),
        // A fault of the box shows in every build, so the new one is not blamed for it.
        (
            "the old build logged it too",
            signal.clone(),
            line,
            line.to_owned(),
        ),
        // A rule with a broken excuse cannot tell, so it fires nowhere.
        (
            "an unless nobody can read",
            json!([{"pattern": "cannot be reached", "unless": "("}]),
            "",
            line.to_owned(),
        ),
    ];
    for (case, signals, old_log, new_log) in excused {
        let t = Trial::new(signals, |_| {}).await;
        {
            let mut g = t.engine.lock().unwrap();
            g.logs.insert(OLD.into(), old_log.to_owned());
            g.logs.insert(NEW.into(), new_log);
        }
        t.passes(case).await;
    }
}

#[tokio::test]
async fn a_log_nobody_could_read_never_holds_a_build() {
    let signal = json!([{"pattern": "cannot be reached", "means": "It cannot start."}]);
    for (unreadable, why) in [
        (OLD, "could not be read to compare"),
        (NEW, "did not describe"),
    ] {
        let t = Trial::new(signal.clone(), |_| {}).await;
        t.engine
            .lock()
            .unwrap()
            .logs
            .insert(NEW.into(), "update server cannot be reached\n".into());
        t.hook(move |_, _, uri| {
            uri.starts_with(&format!("/containers/{unreadable}/logs"))
                .then(|| (500, "log read failed".to_owned()))
        });
        t.undone(UNVERIFIED, why, unreadable).await;
    }
}

#[tokio::test]
async fn the_log_is_judged_once_the_trial_is_over() {
    let signal = json!([{"pattern": "cannot be reached", "unless": "connected to server"}]);
    let log = |g: &FakeDockerState, uri: &str| {
        uri.starts_with(&format!("/containers/{NEW}/logs")) && started(g, NEW)
    };

    // The excuse is written later than the failure, but within the trial.
    let t = Trial::new(signal.clone(), |_| {}).await;
    let mut first = None;
    t.hook(move |g, _, uri| {
        if started(g, NEW) {
            first.get_or_insert_with(Instant::now);
        }
        log(g, uri).then(|| {
            let later = first.unwrap().elapsed() >= Duration::from_millis(600);
            let excuse = if later { "connected to server\n" } else { "" };
            (200, format!("update server cannot be reached\n{excuse}"))
        })
    });
    t.passes("an excuse in time").await;

    // A container that stops while Docker sends its log has stopped.
    let t = Trial::new(signal, |_| {}).await;
    t.hook(move |g, _, uri| {
        log(g, uri).then(|| {
            g.containers.get_mut(NEW).unwrap()["State"] =
                json!({"Status": "exited", "Running": false, "ExitCode": 3});
            (200, "starting\n".to_owned())
        })
    });
    t.undone(ROLLED_BACK, "exit code 3", "a stop during the log")
        .await;
}

#[tokio::test]
async fn an_undone_build_gets_a_clean_stop_before_it_is_removed() {
    let t = Trial::new(json!([]), |_| {}).await;
    t.on_look(|g, _| {
        g.containers.get_mut(NEW).unwrap()["State"]["Health"] = json!({"Status": "unhealthy"});
        None
    });
    t.undone(ROLLED_BACK, "unhealthy", "clean stop").await;
    let g = t.engine.lock().unwrap();
    assert!(
        g.stop_timeouts.contains(&(NEW.into(), Some("30".into()))),
        "{:?}",
        g.stop_timeouts
    );
    let at = |method: &str, path: String| {
        g.calls
            .iter()
            .position(|(m, p)| m == method && *p == path)
            .unwrap()
    };
    assert!(
        at("POST", format!("/containers/{NEW}/stop")) < at("DELETE", format!("/containers/{NEW}"))
    );
}

#[tokio::test]
async fn the_old_container_is_back_only_once_it_stays_up() {
    /// Changes the old container before the numbered look after its start, or answers it.
    type Look = fn(&mut Value, usize) -> Option<(u16, String)>;
    let cases: [(&str, bool, Look); 8] = [
        ("it stays up", true, |_, _| None),
        ("one look without an answer", true, |_, n| {
            (n == 2).then(|| (500, "busy".into()))
        }),
        ("it stopped again", false, |c, n| {
            if n == 3 {
                c["State"]["Status"] = json!("exited");
            }
            None
        }),
        ("Docker is restarting it", false, |c, _| {
            c["State"]["Restarting"] = json!(true);
            None
        }),
        ("Docker restarted it once", false, |c, n| {
            c["RestartCount"] = json!(usize::from(n > 1));
            None
        }),
        ("restarting at first, then up", false, |c, n| {
            c["State"]["Restarting"] = json!(n == 1);
            c["RestartCount"] = json!(1);
            None
        }),
        ("gone later", false, |_, n| {
            (n > 2).then(|| (404, "No such container".into()))
        }),
        ("no look is answered", false, |_, _| refused("server error")),
    ];
    for (case, restored, look) in cases {
        let t = Trial::new(json!([]), |_| {}).await;
        t.engine
            .lock()
            .unwrap()
            .faults
            .insert("settle_crash".into(), (200, String::new()));
        let looks = Arc::new(AtomicUsize::new(0));
        let count = looks.clone();
        t.hook(move |g, method, uri| {
            if method != "GET" || uri != format!("/containers/{OLD}/json") || !started(g, OLD) {
                return None;
            }
            let n = count.fetch_add(1, Ordering::SeqCst) + 1;
            look(g.containers.get_mut(OLD).unwrap(), n)
        });
        let (status, body) = t.update().await;
        assert_eq!(status, StatusCode::CONFLICT, "{case}: {body}");
        assert!(looks.load(Ordering::SeqCst) > 0, "{case}");
        let code = if restored {
            ROLLED_BACK
        } else {
            RESTORE_FAILED
        };
        assert_eq!(body["detail"]["error"], code, "{case}: {body}");
    }
}

/// The owner is needed when the app is down, whoever is to blame for it.
#[tokio::test]
async fn an_old_container_that_does_not_come_back_needs_the_owner() {
    fn old_does_not_start(method: &str, uri: &str) -> bool {
        method == "POST" && uri == format!("/containers/{OLD}/start")
    }

    // The new build was seen to fail: it is held too.
    let t = Trial::new(json!([]), |_| {}).await;
    t.engine
        .lock()
        .unwrap()
        .faults
        .insert("settle_crash".into(), (200, String::new()));
    t.hook(|_, m, uri| old_does_not_start(m, uri).then(|| (500, "no".into())));
    let (_, body) = t.update().await;
    assert_eq!(body["detail"]["error"], RESTORE_FAILED, "{body}");
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("could not be started again"),
        "{body}"
    );

    // Nobody saw the new build run: nothing is held, and the owner is told all the same. The
    // passwords the refused container was given go with it.
    for (step, old_starts) in [
        ("create", false),
        ("create", true),
        ("rename", false),
        ("rename", true),
    ] {
        let t = Trial::new(json!([]), |state| {
            let shim = state.data_dir.join("cashpilot-env");
            std::fs::write(&shim, b"\x7fELFshim").unwrap();
            state.shim_binary = shim;
            state.earner_secrets_mode = secret_env::MODE_FILE.into();
        })
        .await;
        t.hook(move |_, m, uri| {
            let broken = match step {
                "create" => uri.starts_with("/containers/create"),
                _ => uri.ends_with("-replaced") && uri.contains("/rename?"),
            };
            (broken || !old_starts && old_does_not_start(m, uri))
                .then(|| (500, "server error".into()))
        });
        let (status, body) = post_deploy(
            &t.router,
            "/api/containers/honeygain/deploy-checked",
            json!({
                "image": "honeygain/honeygain:latest",
                "expected_container": OLD,
                "env": {"HONEYGAIN_EMAIL": "u@example.com", "HONEYGAIN_PASSWORD": TYPED},
                "settle_seconds": 1,
            }),
        )
        .await;
        let case = format!("{step}, old starts: {old_starts}: {body}");
        assert!(!status.is_success(), "{case}");
        if old_starts {
            assert_ne!(body["detail"]["error"], RESTORE_FAILED_UNVERIFIED, "{case}");
            t.old_is_back(&case);
        } else {
            assert_eq!(body["detail"]["error"], RESTORE_FAILED_UNVERIFIED, "{case}");
        }
        let g = t.engine.lock().unwrap();
        assert!(!started(&g, NEW), "{case}");
        assert!(
            !g.volumes.keys().any(|v| v.starts_with("cashpilot-secret-")),
            "{case}"
        );
    }
}

#[tokio::test]
async fn an_old_container_left_under_its_set_aside_name_needs_the_owner() {
    let t = Trial::new(json!([]), |_| {}).await;
    // Docker renames it and then reports an error, and refuses the rename back.
    t.hook(|g, _, uri| {
        uri.contains("/rename?").then(|| {
            g.containers.get_mut(OLD).unwrap()["Name"] = json!(format!("/{NAME}-replaced"));
            (500, "timed out".to_owned())
        })
    });
    let (_, body) = t.update().await;
    assert_eq!(body["detail"]["error"], RESTORE_FAILED_UNVERIFIED, "{body}");
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("could not be given back its name"),
        "{body}"
    );
    let g = t.engine.lock().unwrap();
    assert!(started(&g, OLD), "it runs, under the wrong name");
    assert!(g.create_bodies.is_empty());
}

#[tokio::test]
async fn a_good_build_takes_the_old_image_with_it_or_says_why_it_stays() {
    for (answer, kept) in [
        (None, ""),
        (
            Some((403, "denied by policy")),
            "the Docker socket proxy does not let CashPilotClub delete images",
        ),
        (
            Some((409, "image is  being used by\ncontainer abc")),
            "image is being used by container abc",
        ),
    ] {
        let t = Trial::new(json!([]), |_| {}).await;
        if let Some((code, text)) = answer {
            t.engine
                .lock()
                .unwrap()
                .faults
                .insert("remove_image".into(), (code, text.into()));
        }
        let body = t.passes(kept).await;
        assert_eq!(
            body["image_update"],
            json!({"old_image": "sha256:img-old", "new_image": BUILD, "old_kept": kept})
        );
        assert!(
            t.engine
                .lock()
                .unwrap()
                .calls
                .contains(&("DELETE".into(), "/images/sha256:img-old".into()))
        );
    }
}

#[tokio::test]
async fn a_deploy_by_hand_has_no_trial_and_deletes_no_image() {
    let t = Trial::new(json!([]), |_| {}).await;
    t.engine
        .lock()
        .unwrap()
        .faults
        .insert("settle_crash".into(), (200, String::new()));
    let (status, body) = post_deploy(
        &t.router,
        "/api/containers/honeygain/deploy-checked",
        json!({"image": "honeygain/honeygain:latest", "expected_container": OLD}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.get("image_update").is_none_or(Value::is_null),
        "{body}"
    );
    let g = t.engine.lock().unwrap();
    assert!(!g.containers.contains_key(OLD));
    assert!(
        !g.calls
            .iter()
            .any(|(m, p)| m == "DELETE" && p.starts_with("/images/"))
    );
}
