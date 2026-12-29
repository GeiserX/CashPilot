//! What the user does with the containers of this computer.

mod support;

use cashpilot_desktop_app::AppEvent;
use cashpilot_desktop_services::lifecycle::RemovalRequest;
use serde_json::{Value, json};
use std::path::Path;
use support::docker::FakeDocker;
use support::*;
use tokio::runtime::Handle;

const ENGINE: &str = "ENGINE-1";
const EARNER: &str = "cashpilot-earner";
const COPY: &str = "cashpilot-earner-2";
const OTHER: &str = "cashpilot-other";

fn second() -> Value {
    json!({"Labels": {"cashpilot.instance": "2"}})
}

/// The status of the service in the database, and how often each event was noted.
fn row(dir: &Path, slug: &str) -> Option<String> {
    let status = "SELECT status FROM deployments WHERE slug = ?1";
    db(dir).query_row(status, [slug], |r| r.get(0)).ok()
}

impl Started {
    /// Forget what was told until now.
    fn quiet(&self) {
        self.events.0.lock().unwrap().clear();
    }

    /// The scope and the text of each error since then.
    fn told(&self) -> Vec<(String, String)> {
        let all = self.events.0.lock().unwrap();
        let errors = all.iter().filter_map(|e| match e {
            AppEvent::Error { scope, error } => Some((scope.clone(), error.clone())),
            _ => None,
        });
        errors.collect()
    }
}

/// Each command reaches its own container and no other one, the row says what is now, and the
/// screens read again.
#[tokio::test]
async fn a_command_reaches_its_container_and_the_screens() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", json!({}));
    docker.add(COPY, "earner", "running", second());
    docker.add(OTHER, "other", "running", json!({}));
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    let d = &app.desktop;
    for (step, first, copy) in [
        ("stop", "exited", "running"),
        ("stop copy", "exited", "exited"),
        ("start", "running", "exited"),
        ("start copy", "running", "running"),
        ("restart", "running", "running"),
    ] {
        app.quiet();
        let from = docker.requests().len();
        let done = match step {
            "stop" => d.stop_service("earner").await,
            "stop copy" => d.stop_service_copy("earner", 2).await,
            "start" => d.start_service("earner").await,
            "start copy" => d.start_service_copy("earner", 2).await,
            _ => d.restart_service("earner").await,
        };
        done.unwrap();
        assert_eq!(docker.status(EARNER).unwrap(), first, "{step}");
        assert_eq!(docker.status(COPY).unwrap(), copy, "{step}");
        assert_eq!(docker.status(OTHER).unwrap(), "running", "{step}");
        assert!(app.events.changed(), "{step}");
        assert_eq!(app.told(), [], "{step}");
        assert_eq!(row(dir.path(), "earner").unwrap(), first, "{step}");
        let what = if step == "restart" { "/restart" } else { "/st" };
        let changes = docker.changes(from);
        assert!(changes.iter().any(|c| c.contains(what)), "{changes:#?}");
    }
    assert!(d.stop_service_copy("earner", 1).await.is_err());
    assert_eq!(docker.status(EARNER).unwrap(), "running");
    // The fake Docker writes the same line for every container.
    assert!(
        d.services
            .get_logs("earner", 5)
            .await
            .unwrap()
            .contains("nftables")
    );
    assert!(docker.asked("tail=5"));
    d.services.get_copy_logs("earner", 2, 5).await.unwrap();
    assert_eq!(d.services.container_cli().await, "docker");
    docker.set_status(OTHER, "exited");
    let rows = d.refresh_deployments().await.unwrap();
    let other = rows.iter().find(|r| r.slug == "other").unwrap();
    assert_eq!(other.status, "exited");
    docker.set_down(true);
    assert_eq!(d.services.container_cli().await, "");
    d.refresh_deployments().await.unwrap_err();
    assert_eq!(row(dir.path(), "other").unwrap(), "exited");
    docker.set_down(false);
    app.close().await;
}

/// The user reads why, and the screens show what is there now.
#[tokio::test]
async fn a_command_that_fails_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", json!({}));
    docker.add(OTHER, "other", "exited", json!({}));
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    let d = &app.desktop;
    docker.refuse("/stop");
    docker.refuse("/start");
    docker.refuse("/restart");
    docker.refuse("DELETE /containers/");
    for step in ["stop", "restart", "start", "remove"] {
        app.quiet();
        let done = match step {
            "stop" => d.stop_service("earner").await,
            "restart" => d.restart_service("earner").await,
            "start" => d.start_service("other").await,
            _ => {
                let keep = RemovalRequest::default();
                d.remove_service_report("other", &keep).await.map(drop)
            }
        };
        let e = done.unwrap_err();
        assert!(
            app.told().contains(&(step.to_owned(), e)),
            "{step}: {:?}",
            app.told()
        );
        assert!(app.events.changed(), "{step}");
    }
    assert_eq!(docker.status(EARNER).unwrap(), "running");
    assert_eq!(row(dir.path(), "earner").unwrap(), "running");
    assert!(row(dir.path(), "other").is_some(), "it is still there");
    app.close().await;
}

/// Docker can repeat a login, and nobody reads it from there.
#[tokio::test]
async fn a_login_in_the_answer_of_docker_is_not_told() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", json!({}));
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    let login = [("TOKEN".to_owned(), "refused by the test".to_owned())];
    app.save_credentials("earner", &login.into()).unwrap();
    docker.refuse("/stop");
    app.quiet();
    let e = app.desktop.stop_service("earner").await.unwrap_err();
    assert!(e.contains("REDACTED"), "{e}");
    let told = app.told();
    assert!(told.contains(&("stop".to_owned(), e)), "{told:?}");
    let told = format!("{told:?}");
    assert!(!told.contains("refused by the test"), "{told}");
    docker.refuse_nothing();
    app.close().await;
}

/// What the plan names goes, and nothing else does.
#[tokio::test]
async fn remove_takes_what_the_user_confirmed() {
    for (deletes, left) in [(false, vec!["data", "foreign"]), (true, vec!["foreign"])] {
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new(ENGINE);
        let data = json!({"Mounts": [
            {"Type": "volume", "Name": "data", "Source": "", "Destination": "/data", "RW": true},
        ]});
        docker.add(EARNER, "earner", "running", data);
        docker.add(OTHER, "other", "running", json!({}));
        docker.add_volume("data");
        docker.add_volume("foreign");
        let app = start(&docker, dir.path(), false);
        app.in_order().await;
        let plan = app.desktop.plan_service_removal("earner").await.unwrap();
        let mut asked = RemovalRequest {
            delete_data: deletes,
            allow_critical: false,
            confirmed: "of another plan".to_owned(),
            check_volumes: Some(vec!["data".to_owned()]),
        };
        let remove = || app.desktop.remove_service_report("earner", &asked);
        remove().await.unwrap_err();
        assert_eq!(docker.status(EARNER).unwrap(), "running");
        assert_eq!(docker.volumes(), ["data", "foreign"]);
        asked.confirmed = plan.fingerprint;
        let done = app.desktop.remove_service_report("earner", &asked).await;
        let done = done.unwrap();
        assert!(done.checked);
        assert_eq!(done.volumes_present.len(), usize::from(!deletes));
        assert_eq!(docker.volumes(), left);
        assert_eq!(docker.status(EARNER), None);
        assert_eq!(docker.status(OTHER).unwrap(), "running");
        assert_eq!(row(dir.path(), "earner"), None);
        app.close().await;
    }
}

/// Docker carries out a stop that was sent. The app waits for it when it closes, and records it.
#[tokio::test]
async fn a_stop_of_the_user_is_recorded_while_the_app_closes() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", json!({}));
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    let stop = format!("/containers/id-{EARNER}/stop");
    docker.hold(&stop);
    let desktop = app.desktop.clone();
    let stopped = tokio::spawn(async move { desktop.stop_service("earner").await });
    docker.arrived(&stop).await;
    let release = async {
        app.cancellation_token().cancelled().await;
        docker.let_go(&stop);
    };
    tokio::join!(app.close(), release);
    stopped.await.unwrap().unwrap();
    assert_eq!(docker.status(EARNER).unwrap(), "exited");
    assert_eq!(row(dir.path(), "earner").unwrap(), "exited");
}

/// A step of an unfinished deploy that failed is tried again after some minutes, or as soon as the
/// user did something with the service.
#[tokio::test]
async fn a_failed_step_is_tried_again_after_the_user_did_something() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let aside = format!("{OTHER}-replaced");
    docker.add(&aside, "other", "exited", made_by("attempt-0"));
    docker.add(EARNER, "earner", "running", json!({}));
    let note = json!({
        "service": "other", "old": format!("id-{aside}"), "oldAttempt": "attempt-0",
        "startedAt": "2026-12-25T00:00:00Z", "attempt": "attempt-1",
    });
    write_note(dir.path(), ENGINE, OTHER, note);
    docker.refuse("/rename");
    let app = start_quick(&docker, dir.path(), false);
    app.in_order().await;
    let tries = || {
        let all = docker.requests();
        all.iter().filter(|r| r.contains("/rename")).count()
    };
    // The start of the app tried it, then the first round.
    until("the second try", || tries() >= 2).await;
    // Rounds without another try. A service that has nothing to do with it changes nothing.
    app.desktop.stop_service("earner").await.unwrap();
    let rounds = docker.requests().len();
    until("more rounds", || docker.requests().len() > rounds + 30).await;
    let before = tries();
    // The start tries it one time itself, and then a round does. Not a stop: that one changes the
    // note, and a changed note is tried again anyway.
    app.desktop.start_service("other").await.unwrap_err();
    let rounds = docker.requests().len();
    until("more rounds", || docker.requests().len() > rounds + 30).await;
    assert_eq!(tries(), before + 2);
    docker.refuse_nothing();
    app.desktop.start_service("other").await.unwrap();
    docker.wait_status(OTHER, "running").await;
    assert_eq!(before, 2);
    app.close().await;
}

/// The provider ended it, so it cannot be deployed behind the filter. It is left as it is, and the
/// answer names it among those that can still reach the network of the user.
#[tokio::test]
async fn isolation_leaves_a_discontinued_service_alone() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", json!({}));
    docker.add(OTHER, "other", "running", json!({}));
    let app = put_together(docker.port);
    let mut opts = options(dir.path(), false);
    opts.discontinued.insert("other".to_owned());
    app.desktop
        .start(opts, &Handle::current(), &a_turn())
        .unwrap();
    app.in_order().await;
    let done = app.desktop.enable_isolation().await.unwrap();
    assert_eq!(done.moved, ["earner"]);
    assert_eq!(done.failed.keys().collect::<Vec<_>>(), ["other"]);
    assert!(done.failed["other"].contains("has been discontinued"));
    assert_eq!(docker.id(OTHER).unwrap(), format!("id-{OTHER}"));
    assert_eq!(docker.status(OTHER).unwrap(), "running");
    app.close().await;
}
