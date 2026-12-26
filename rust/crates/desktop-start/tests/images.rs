//! The look for new images: once a day, and when the user asks.

mod support;

use cashpilot_desktop_earnings::RecordingEarningsEvents;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use support::docker::FakeDocker;
use support::*;

const ENGINE: &str = "ENGINE-1";
const ASKS: &str = "POST /images/create";

/// The date of the last look of the day.
fn last_run(dir: &Path) -> String {
    let saved = std::fs::read_to_string(dir.join("config.json")).unwrap();
    let saved: Value = serde_json::from_str(&saved).unwrap();
    let last = &saved["imageUpdates"]["lastRun"];
    last.as_str().unwrap_or_default().to_owned()
}

fn looks(docker: &FakeDocker) -> usize {
    let all = docker.requests();
    all.iter().filter(|r| r.starts_with(ASKS)).count()
}

/// A Docker that does not answer at that hour costs a round, not the day, and the day has one look.
#[tokio::test]
async fn the_look_of_the_day_waits_for_docker_and_comes_once() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add("cashpilot-earner", "earner", "running", json!({}));
    let app = start_quick(&docker, dir.path(), false);
    let told = Arc::new(RecordingEarningsEvents::default());
    app.desktop.earnings.set_events(told.clone());
    app.in_order().await;
    app.desktop.refresh_deployments().await.unwrap();
    let services = &app.desktop.services;
    let none = Default::default();
    services.save_image_updates("notify", 0, &none).unwrap();
    docker.wait_for(ASKS).await;
    until("the day is noted", || !last_run(dir.path()).is_empty()).await;
    let events = || {
        let all = told.events();
        let of_images = all
            .iter()
            .filter(|(name, _)| name == "imageupdates:changed");
        of_images.count()
    };
    until("the event", || events() > 0).await;
    let rounds = docker.requests().len();
    until("more rounds", || docker.requests().len() > rounds + 30).await;
    assert_eq!((looks(&docker), events()), (1, 1));
    app.close().await;

    // The next day, and Docker is not there.
    let file = dir.path().join("config.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    saved["imageUpdates"]["lastRun"] = json!("2026-12-24");
    std::fs::write(&file, saved.to_string()).unwrap();
    docker.set_down(true);
    let app = start_quick(&docker, dir.path(), false);
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert_eq!(last_run(dir.path()), "2026-12-24");
    docker.set_down(false);
    until("the look", || looks(&docker) == 2).await;
    until("the day is noted", || last_run(dir.path()) != "2026-12-24").await;
    app.close().await;
}

/// Nobody reads that a look began while another one goes on. It does not count as the day's.
#[tokio::test]
async fn the_user_looks_now_and_only_once_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add("cashpilot-earner", "earner", "running", json!({}));
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    app.desktop.refresh_deployments().await.unwrap();
    let services = &app.desktop.services;
    let none = Default::default();
    services.save_image_updates("notify", 0, &none).unwrap();
    docker.hold(ASKS);
    let look = tokio::spawn(app.desktop.check_images().unwrap());
    docker.arrived(ASKS).await;
    assert!(services.get_image_updates().unwrap().running);
    let second = app.desktop.check_images().err().unwrap();
    assert!(second.contains("already running"), "{second}");
    docker.let_go(ASKS);
    look.await.unwrap().unwrap();
    assert!(!services.get_image_updates().unwrap().running);
    assert_eq!(last_run(dir.path()), "");
    app.close().await;
}

/// "Notify only": the bell says that a new build is out, the container stays as it is, and the
/// bell is quiet again when a later look finds the service in order.
#[tokio::test]
async fn the_bell_says_that_a_new_build_is_out() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let old = json!({"Build": "sha256:old"});
    docker.add("cashpilot-earner", "earner", "running", old);
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    app.desktop.refresh_deployments().await.unwrap();
    let services = &app.desktop.services;
    let none = Default::default();
    services.save_image_updates("notify", 0, &none).unwrap();
    let asked = docker.requests().len();
    let bell = async |level: &str| {
        let state = app.desktop.app.get_app_state().await.unwrap();
        let all = app.desktop.app.notifications().await.unwrap();
        assert_eq!(all, state.notifications);
        let about = all.into_iter().filter(|n| n.title.contains("a new build"));
        about.filter(|n| n.level == level).count()
    };
    assert_eq!(bell("info").await, 0);
    for _ in 0..2 {
        app.desktop.check_images().unwrap().await.unwrap();
        assert_eq!(bell("info").await, 1);
    }
    let changes = docker.changes(asked);
    assert!(changes.iter().all(|c| c.starts_with(ASKS)), "{changes:?}");
    assert_eq!(
        docker.id("cashpilot-earner").unwrap(),
        "id-cashpilot-earner"
    );

    let pulled = changes[0].split("fromImage=").nth(1).unwrap();
    docker.set_build(pulled, "sha256:old");
    app.desktop.check_images().unwrap().await.unwrap();
    assert_eq!(bell("info").await, 0);
    app.close().await;
}

/// The app closes while an update waits for what Docker is, for the list of the containers, or for
/// the fence. The new build did not fail, so no row says that, and the next look tries it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_update_that_waits_ends_when_the_app_closes() {
    let fence = "/containers/create?name=cashpilot-fence";
    for what in ["GET /version", "GET /containers/json", fence] {
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new(ENGINE);
        let app = start(&docker, dir.path(), false);
        app.filtered().await;
        let services = &app.desktop.services;
        let values = Default::default();
        let done = services.deploy("earner", &values, Default::default());
        done.await.unwrap();
        let before = docker.id("cashpilot-earner");
        let none = Default::default();
        services.save_image_updates("auto", 0, &none).unwrap();
        // A new build is out.
        docker.set_build("example/earner:1", "sha256:new");
        // The other two are held only after the pull: before it, others ask for them too.
        let first = if what == "GET /version" { what } else { ASKS };
        docker.hold(first);
        let look = tokio::spawn(app.desktop.check_images().unwrap());
        docker.arrived(first).await;
        if first == ASKS {
            docker.hold(what);
            docker.let_go(ASKS);
        }
        app.closes_during(&docker, what, look).await.unwrap();
        assert_eq!(docker.id("cashpilot-earner"), before, "{what}");
        let rows = "SELECT count(*) FROM image_updates";
        let rows: i64 = db(dir.path()).query_row(rows, [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 0, "{what}");
    }
}
