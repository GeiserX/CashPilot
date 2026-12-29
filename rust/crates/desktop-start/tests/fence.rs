//! What makes a container goes by what the LAN fence is now, not by its last check: right after
//! the start there was none, and after a change of the setting it is of the old one. The container
//! is on the filtered network, or nothing is made.

mod support;

use cashpilot_desktop_services::{DeployFailure, DeployOptions, Deployed};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use support::docker::FakeDocker;
use support::*;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

const ENGINE: &str = "ENGINE-1";
const EARNER: &str = "cashpilot-earner";
const COPY: &str = "cashpilot-earner-2";
const CREATE: &str = "/containers/create?name=cashpilot-earner";
const GATED: &str = "cashpilot-gated";
/// The container that puts the filter of the fence in place.
const FILTER: &str = "/containers/create?name=cashpilot-fence";
const ISOLATED: [&str; 1] = ["cashpilot-isolated"];

type Done = JoinHandle<Result<Deployed, DeployFailure>>;

async fn set(app: &Started, isolation: &str) {
    let setting = [("isolation".to_owned(), isolation.to_owned())];
    app.save_settings(&setting.into()).await.unwrap();
}

/// Save the setting in one life of the app, so that the next one starts with it.
async fn saved(dir: &Path, isolation: &str) {
    let app = start(&FakeDocker::new("ANOTHER"), dir, false);
    app.in_order().await;
    set(&app, isolation).await;
    app.close().await;
}

/// Two copies, so that both ways to make a container are seen.
fn deploy(app: &Started) -> Done {
    let services = Arc::clone(&app.desktop.services);
    tokio::spawn(async move {
        let opts = DeployOptions {
            instances: Some(2),
            ..DeployOptions::default()
        };
        services.deploy("earner", &BTreeMap::new(), opts).await
    })
}

async fn waits(docker: &FakeDocker, done: &mut Done, what: &str) {
    let early = tokio::time::timeout(Duration::from_millis(700), done).await;
    assert!(early.is_err(), "{what}: it did not wait: {early:?}");
    assert!(!docker.asked(CREATE), "{what}");
}

/// Before its first round is over, the app cannot check the fence yet. It makes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_before_the_first_round_is_refused() {
    for isolation in ["auto", "on"] {
        let dir = tempfile::tempdir().unwrap();
        saved(dir.path(), isolation).await;
        let docker = FakeDocker::new(ENGINE);
        let mut parts = parts(docker.port, Arc::new(keychain()));
        parts.each_round = |_, name| assert_ne!(name, "order", "a fault in the test");
        let app = with_parts(parts);
        let on = Handle::current();
        app.desktop
            .start(options(dir.path(), false), &on, &a_turn())
            .unwrap();
        app.bell_with("because of a fault").await;
        let said = deploy(&app).await.unwrap().expect_err(isolation).message;
        assert!(said.contains("still starting"), "{isolation}: {said}");
        assert!(!docker.asked(CREATE), "{isolation}");
        app.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_waits_for_the_first_check() {
    for isolation in ["auto", "on"] {
        let dir = tempfile::tempdir().unwrap();
        saved(dir.path(), isolation).await;
        let docker = FakeDocker::new(ENGINE);
        docker.hold(FILTER);
        let app = start(&docker, dir.path(), false);
        docker.arrived(FILTER).await;
        let mut done = deploy(&app);
        waits(&docker, &mut done, isolation).await;
        docker.let_go(FILTER);
        done.await.unwrap().expect(isolation);
        assert_eq!(docker.networks(EARNER), ISOLATED, "{isolation}");
        assert_eq!(docker.networks(COPY), ISOLATED, "{isolation}");
        app.close().await;
    }
}

/// The last check says "off", and the setting does not any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_goes_by_the_setting_that_was_just_saved() {
    for isolation in ["auto", "on"] {
        let dir = tempfile::tempdir().unwrap();
        saved(dir.path(), "off").await;
        let docker = FakeDocker::new(ENGINE);
        let app = start(&docker, dir.path(), false);
        let cancel = app.cancellation_token();
        app.in_order().await;
        let fence = &app.engines().lan_fence;
        assert_eq!(fence.reconcile(cancel).await.unwrap().mode, "off");
        docker.hold(FILTER);
        set(&app, isolation).await;
        docker.arrived(FILTER).await;
        let mut done = deploy(&app);
        waits(&docker, &mut done, isolation).await;
        docker.let_go(FILTER);
        done.await.unwrap().expect(isolation);
        assert_eq!(docker.networks(EARNER), ISOLATED, "{isolation}");
        app.close().await;
    }
}

/// Docker takes the question and gives no answer. The deploy ends by itself, says why, and made
/// nothing.
#[tokio::test]
async fn a_deploy_makes_nothing_while_docker_does_not_answer() {
    for isolation in ["auto", "on"] {
        let dir = tempfile::tempdir().unwrap();
        saved(dir.path(), isolation).await;
        let docker = FakeDocker::new(ENGINE);
        for _ in 0..9 {
            docker.hold(FILTER);
        }
        let app = start(&docker, dir.path(), false);
        docker.arrived(FILTER).await;
        let mut done = deploy(&app);
        waits(&docker, &mut done, isolation).await;
        // Hours go by in no time.
        tokio::time::pause();
        for _ in 0..40 {
            if done.is_finished() {
                break;
            }
            tokio::time::advance(Duration::from_secs(20)).await;
            tokio::time::resume();
            tokio::time::sleep(Duration::from_millis(50)).await;
            tokio::time::pause();
        }
        tokio::time::resume();
        assert!(done.is_finished(), "{isolation}: it waits without an end");
        let failed = done.await.unwrap().expect_err(isolation).message;
        assert!(failed.contains("LAN fence"), "{isolation}: {failed}");
        assert!(!docker.asked(CREATE), "{isolation}");
        docker.let_go(FILTER);
        app.close().await;
    }
}

/// The user starts a service that runs only behind the fence, before the first check is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_waits_for_the_first_check() {
    for isolation in ["auto", "on"] {
        let dir = tempfile::tempdir().unwrap();
        saved(dir.path(), isolation).await;
        let docker = FakeDocker::new(ENGINE);
        docker.add(
            GATED,
            "gated",
            "exited",
            json!({
                "HostConfig": {"NetworkMode": "cashpilot-isolated", "RestartPolicy": {"Name": "no"}},
                "Networks": {"bridge": null, "cashpilot-isolated": {"NetworkID": "net-gone"}},
            }),
        );
        docker.hold(FILTER);
        let app = start(&docker, dir.path(), false);
        docker.arrived(FILTER).await;
        let services = Arc::clone(&app.desktop.services);
        let mut started = tokio::spawn(async move { services.start_service("gated").await });
        let early = tokio::time::timeout(Duration::from_millis(700), &mut started).await;
        assert!(early.is_err(), "{isolation}: it did not wait: {early:?}");
        assert_eq!(docker.status(GATED).as_deref(), Some("exited"));
        docker.let_go(FILTER);
        assert_eq!(started.await.unwrap(), Ok(()), "{isolation}");
        assert_eq!(docker.status(GATED).as_deref(), Some("running"));
        app.close().await;
    }
}

/// The user reads what stops the fence, once, and nothing was touched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_deploy_says_what_stops_the_fence() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    deploy(&app).await.unwrap().unwrap();
    let before = docker.id(EARNER);
    docker.refuse_with("the kernel has no table");
    docker.refuse(FILTER);
    let said = deploy(&app).await.unwrap().unwrap_err().message;
    assert_eq!(said.matches("the kernel has no table").count(), 1, "{said}");
    assert_eq!(said.matches("could not be applied").count(), 1, "{said}");
    assert!(said.contains("was not touched"), "{said}");
    assert_eq!(docker.id(EARNER), before);
    assert_eq!(docker.status(EARNER).as_deref(), Some("running"));
    docker.refuse_nothing();
    app.close().await;
}

const START: &str = "/containers/id-cashpilot-gated/start";

/// Docker itself could not start it, and it was made when Docker still had to.
fn add_failed(docker: &FakeDocker) {
    let id = docker.network("cashpilot-isolated");
    let failed = json!({
        "Error": "port taken",
        "HostConfig": {"NetworkMode": "cashpilot-isolated"},
        "Networks": {"bridge": null, "cashpilot-isolated": {"NetworkID": id}},
    });
    docker.add(GATED, "gated", "exited", failed);
}

/// Another try of a failed start has the rules made again first. Without them it starts nothing,
/// and the reason is recorded once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_start_is_tried_again_only_with_new_rules() {
    for possible in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new(ENGINE);
        let app = start(&docker, dir.path(), false);
        app.filtered().await;
        add_failed(&docker);
        let before = docker.times(FILTER);
        if !possible {
            docker.refuse_with("the kernel has no table");
            docker.refuse(FILTER);
        }
        app.desktop.retry_failed_starts().await;
        assert_eq!(docker.times(FILTER), before + 1, "possible: {possible}");
        assert_eq!(docker.times(START), usize::from(possible));
        let now = if possible { "running" } else { "exited" };
        assert_eq!(docker.status(GATED).as_deref(), Some(now));
        let errors = recorded(dir.path(), "gated", "start_error");
        if possible {
            assert_eq!(errors, [""; 0]);
        } else {
            assert_eq!(errors.len(), 1, "{errors:?}");
            let told = errors[0].matches("the kernel has no table").count();
            assert_eq!(told, 1, "{errors:?}");
        }
        docker.refuse_nothing();
        app.close().await;
    }
}

/// Isolation was just switched off, and the check for that is still running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_start_is_not_tried_again_after_the_switch_off() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let app = start(&docker, dir.path(), false);
    app.filtered().await;
    add_failed(&docker);
    docker.hold("GET /networks");
    set(&app, "off").await;
    docker.arrived("GET /networks").await;
    let retry = async {
        app.desktop.retry_failed_starts().await;
    };
    let check = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        docker.let_go("GET /networks");
    };
    tokio::join!(retry, check);
    assert!(!docker.asked(START), "{:#?}", docker.requests());
    let errors = recorded(dir.path(), "gated", "start_error");
    assert_eq!(errors.len(), 1, "{errors:?}");
    app.close().await;
}

/// Before the first check is over the other try waits for it, and is not refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_start_waits_for_the_first_check() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let first = start(&docker, dir.path(), false);
    first.filtered().await;
    first.close().await;
    add_failed(&docker);
    docker.hold("GET /networks");
    let app = start(&docker, dir.path(), false);
    docker.arrived("GET /networks").await;
    let retry = async {
        app.desktop.retry_failed_starts().await;
    };
    let check = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!docker.asked(START));
        docker.let_go("GET /networks");
    };
    tokio::join!(retry, check);
    assert_eq!(docker.times(START), 1);
    let errors = recorded(dir.path(), "gated", "start_error");
    assert_eq!(errors, [""; 0]);
    app.close().await;
}

/// The app closes while a start waits for Docker, for the first look at its container, or for the
/// fence, which refused nothing: who asked reads that the app closes, and the history gets no
/// error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_that_waits_ends_when_the_app_closes() {
    let look = "GET /containers/cashpilot-gated/json";
    let all = [
        (true, "GET /_ping"),
        (true, look),
        (true, FILTER),
        (false, FILTER),
    ];
    for (by_user, what) in all {
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new(ENGINE);
        let app = start(&docker, dir.path(), false);
        app.filtered().await;
        add_failed(&docker);
        docker.hold(what);
        let desktop = app.desktop.clone();
        let work = tokio::spawn(async move {
            if by_user {
                return desktop.start_service("gated").await;
            }
            desktop.retry_failed_starts().await;
            Err(closing())
        });
        let said = app.closes_during(&docker, what, work).await;
        assert_eq!(said, Err(closing()), "by the user: {by_user}, {what}");
        assert_eq!(docker.times(START), 0, "by the user: {by_user}, {what}");
        let errors = recorded(dir.path(), "gated", "start_error");
        assert_eq!(errors, [""; 0], "by the user: {by_user}, {what}");
    }
}
