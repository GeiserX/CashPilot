//! What the start of the app does in Docker, and in which order.

mod support;

use cashpilot_desktop_app::{DesktopApp, FakeKeychain, Keychain, KeychainError};
use cashpilot_desktop_runtime::keychain::Secret;
use cashpilot_desktop_services::lifecycle::DeployOptions;
use cashpilot_desktop_start::{Desktop, Parts};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use support::docker::{AFTER, FakeDocker};
use support::*;
use tokio::runtime::Handle;

const ENGINE: &str = "ENGINE-1";
const EARNER: &str = "cashpilot-earner";
const OTHER: &str = "cashpilot-other";
const GATED: &str = "cashpilot-gated";

/// A container that a deploy set aside, and that no new one followed.
fn left_by_a_deploy(docker: &FakeDocker, dir: &std::path::Path) {
    left_by_a_deploy_of("other", docker, dir);
}

fn left_by_a_deploy_of(slug: &str, docker: &FakeDocker, dir: &std::path::Path) {
    let name = format!("cashpilot-{slug}");
    let aside = format!("{name}-replaced");
    docker.add(&aside, slug, "exited", made_by("attempt-0"));
    let note = json!({
        "service": slug, "old": format!("id-{aside}"), "oldAttempt": "attempt-0",
        "startedAt": "2026-12-25T00:00:00Z", "attempt": "attempt-1",
    });
    write_note(dir, ENGINE, &name, note);
}

fn place(all: &[String], what: &str) -> usize {
    let at = all.iter().position(|r| r.contains(what));
    at.unwrap_or_else(|| panic!("no {what} in {all:#?}"))
}

/// A gated service that Docker does not run, as after a restart of the computer.
fn gated(more: Value) -> Value {
    let mut c = json!({
        "HostConfig": {"NetworkMode": "cashpilot-isolated", "RestartPolicy": {"Name": "no"}},
        "Networks": {"bridge": null, "cashpilot-isolated": {"NetworkID": "net-gone"}},
    });
    for (k, v) in more.as_object().unwrap() {
        c[k] = v.clone();
    }
    c
}

/// With only proxies allowed, a direct container stops before anything else is done, and one that
/// Docker lists only later stops too.
#[tokio::test]
async fn what_may_not_run_is_stopped_before_a_deploy_is_settled() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", json!({}));
    left_by_a_deploy(&docker, dir.path());
    let app = start_quick(&docker, dir.path(), true);
    app.in_order().await;
    let all = docker.changes(0);
    let policy = place(&all, &format!("/containers/id-{EARNER}/update"));
    let stop = place(&all, &format!("/containers/id-{EARNER}/stop"));
    let settled = place(&all, "/rename");
    assert!(policy < stop && stop < settled, "{all:#?}");
    // It may not run either, but it has its name back.
    let now = docker.names();
    assert_eq!(now[OTHER], "exited", "{now:?}");
    assert!(!docker.asked("/start"), "{all:#?}");

    docker.add(
        "cashpilot-earner-2",
        "earner",
        "running",
        json!({"Labels": {"cashpilot.instance": "2"}}),
    );
    docker.wait_status("cashpilot-earner-2", "exited").await;
    app.close().await;
}

/// Docker starts later than the app.
#[tokio::test]
async fn a_docker_that_comes_later_is_put_in_order_too() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", json!({}));
    left_by_a_deploy(&docker, dir.path());
    docker.set_down(true);
    let app = start_quick(&docker, dir.path(), true);
    app.bell_with("Docker (").await;
    let early = app.desktop.services.start_service("other").await;
    assert!(early.is_err());
    docker.set_down(false);
    docker.wait_status(EARNER, "exited").await;
    docker.wait_status(OTHER, "exited").await;
    app.in_order().await;
    app.close().await;
}

/// How often a fault still comes, for the test that started the app with this data folder.
static FAULTS: Mutex<BTreeMap<PathBuf, (&str, usize)>> = Mutex::new(BTreeMap::new());

/// Start the app with a fault in the first `times` rounds of `one`.
fn start_with_fault(
    docker: &FakeDocker,
    dir: &std::path::Path,
    proxied_only: bool,
    (one, times): (&'static str, usize),
) -> Started {
    FAULTS.lock().unwrap().insert(dir.into(), (one, times));
    fn fault(app: &Arc<DesktopApp>, name: &'static str) {
        let logs = app.logs_dir().unwrap();
        let left = match FAULTS.lock().unwrap().get_mut(logs.parent().unwrap()) {
            Some((one, left)) if *one == name && *left > 0 => {
                *left -= 1;
                true
            }
            _ => false,
        };
        assert!(!left, "a fault in the test");
    }
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.each_round = fault;
    parts.round = Duration::from_millis(50);
    let app = with_parts(parts);
    app.desktop
        .start(options(dir, proxied_only), &Handle::current())
        .unwrap();
    app
}

const FAULT: &str = "A check of the containers stopped because of a fault";

/// The hold goes on after a fault in it, and the user knows. More of the same are one entry.
#[tokio::test]
async fn the_hold_goes_on_after_a_fault() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let app = start_with_fault(&docker, dir.path(), true, ("hold", 3));
    app.in_order().await;
    app.bell_with(FAULT).await;
    // The hold comes to it when all the faults are over.
    docker.hold("/stop");
    docker.add(EARNER, "earner", "running", json!({}));
    docker.arrived("/stop").await;
    assert_eq!(docker.status(EARNER).unwrap(), "running");
    docker.let_go("/stop");
    docker.wait_status(EARNER, "exited").await;
    let bell = app.bell().await;
    assert_eq!(bell.matches(FAULT).count(), 1, "{bell}");
    // Nothing is still counted or locked.
    app.desktop.services.stop_service("earner").await.unwrap();
    app.close().await;
}

/// The loops that wait for the first round still begin when that one had a fault.
#[tokio::test]
async fn a_fault_in_the_first_round_keeps_no_loop_down() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(GATED, "gated", "exited", gated(json!({})));
    left_by_a_deploy(&docker, dir.path());
    let app = start_with_fault(&docker, dir.path(), false, ("order", 1));
    app.bell_with(FAULT).await;
    docker.wait_status(OTHER, "running").await;
    let fence = || app.engines().lan_fence.filtered_network().is_some();
    until("the filter", fence).await;
    // A deploy that the other process did not finish is settled in a later round.
    left_by_a_deploy_of("earner", &docker, dir.path());
    docker.wait_status(EARNER, "running").await;
    app.close().await;
}

/// A fault while the app closes is not told and holds nothing up.
#[tokio::test]
async fn a_fault_while_the_app_closes_ends_quietly() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.round = Duration::from_millis(50);
    parts.each_round = |app, name| {
        if name == "hold" {
            app.cancel();
            panic!("a fault in the test");
        }
    };
    let app = with_parts(parts);
    app.desktop
        .start(options(dir.path(), true), &Handle::current())
        .unwrap();
    let closing = app.cancellation_token();
    until("the close", || closing.is_cancelled()).await;
    // Time in which the loop could still say something.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let began = std::time::Instant::now();
    app.close().await;
    assert!(began.elapsed() < Duration::from_secs(5));
    assert!(!app.events.said().contains(FAULT), "{}", app.events.said());
}

/// The recovery of a deploy can take a minute, and the hold does not wait for it.
#[tokio::test]
async fn the_hold_does_not_wait_for_a_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", json!({}));
    left_by_a_deploy(&docker, dir.path());
    docker.hold("/rename");
    let app = start(&docker, dir.path(), false);
    docker.arrived("/rename").await;
    assert_eq!(docker.status(EARNER).unwrap(), "running");
    let on = BTreeMap::from([("proxiedOnly".to_owned(), "true".to_owned())]);
    app.save_settings(&on).await.unwrap();
    docker.wait_status(EARNER, "exited").await;
    assert!(!app.events.changed(), "the recovery was over");
    docker.let_go("/rename");
    app.in_order().await;
    app.close().await;
}

/// What the user stopped stays stopped, by the list of Go 2.x and by a stop that nobody could
/// tell the fence about. One that nobody stopped starts, and that shows that this test can fail.
#[tokio::test]
async fn a_stop_of_the_user_is_known_at_the_start() {
    for how in ["nobody", "the list", "a note"] {
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new(ENGINE);
        docker.add(GATED, "gated", "exited", gated(json!({})));
        let data = dir.path().join("data");
        // The app takes a folder that has data without its mark for one of an older version.
        let first = start(&FakeDocker::new("ANOTHER"), dir.path(), false);
        first.in_order().await;
        first.close().await;
        match how {
            "the list" => {
                std::fs::write(data.join("fence_gated_stopped"), format!("{GATED}\n")).unwrap();
            }
            "a note" => {
                let stops = notes(dir.path(), "direct_holds/stops", ENGINE);
                std::fs::create_dir_all(&stops).unwrap();
                std::fs::write(stops.join(format!("id-{GATED}")), "").unwrap();
            }
            _ => {}
        }
        let app = start(&docker, dir.path(), false);
        let checked = || {
            let status = app.engines().lan_fence.filtered_network();
            status.is_some()
        };
        until("the filter", checked).await;
        // It is over when this one has the fence.
        let cancel = app.cancellation_token();
        app.engines().lan_fence.reconcile(cancel).await.unwrap();
        let starts = docker.asked(&format!("/containers/id-{GATED}/start"));
        assert_eq!(starts, how == "nobody", "{how}: {:#?}", docker.changes(0));
        app.close().await;
    }
}

/// The guard of the fence starts nothing that a deploy left half made.
#[tokio::test]
async fn a_container_of_an_unfinished_deploy_is_not_started() {
    for unfinished in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new(ENGINE);
        docker.add(
            GATED,
            "gated",
            "created",
            gated(json!({
                "Labels": {"cashpilot.attempt": "attempt-1"},
            })),
        );
        // The recovery cannot remove it.
        docker.refuse("DELETE /containers/id-");
        if unfinished {
            let note = json!({
                "service": "gated", "old": "", "startedAt": "", "attempt": "attempt-1",
            });
            write_note(dir.path(), ENGINE, GATED, note);
        }
        let app = start(&docker, dir.path(), false);
        app.in_order().await;
        let cancel = app.cancellation_token();
        app.engines().lan_fence.reconcile(cancel).await.unwrap();
        let starts = docker.asked(&format!("/containers/id-{GATED}/start"));
        assert_eq!(starts, !unfinished, "{:#?}", docker.changes(0));
        app.close().await;
    }
}

/// A stop that Docker carries out while the app closes is recorded.
#[tokio::test]
async fn a_stop_while_the_app_closes_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", json!({}));
    let stop = format!("/containers/id-{EARNER}/stop");
    docker.hold(&stop);
    let app = start(&docker, dir.path(), true);
    docker.arrived(&stop).await;
    let close = async {
        let release = async {
            app.cancellation_token().cancelled().await;
            docker.let_go(&stop);
        };
        tokio::join!(app.close(), release);
    };
    close.await;
    let count = "SELECT count(*) FROM runtime_events WHERE slug = 'earner' AND event = 'stopped'";
    let stops: i64 = db(dir.path()).query_row(count, [], |r| r.get(0)).unwrap();
    assert_eq!(stops, 1);
}

/// The app closes in the middle of a deploy: the version from before runs again, and only then
/// the app ends.
#[tokio::test]
async fn closing_during_a_deploy_leaves_the_version_from_before() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", made_by("attempt-0"));
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    let create = format!("{AFTER}/containers/create?name={EARNER}");
    docker.hold(&create);
    let services = Arc::clone(&app.desktop.services);
    let deploy = tokio::spawn(async move {
        let opts = DeployOptions::default();
        services
            .deploy_service("earner", &BTreeMap::new(), opts)
            .await
    });
    docker.arrived(&create).await;
    let release = async {
        app.cancellation_token().cancelled().await;
        docker.let_go(&create);
    };
    tokio::join!(app.close(), release);
    let now = docker.names();
    assert_eq!(
        docker.id(EARNER).unwrap(),
        format!("id-{EARNER}"),
        "{now:?}"
    );
    assert_eq!(now[EARNER], "running", "{now:?}");
    assert!(deploy.await.unwrap().is_err());
}

/// Another Docker answers at the same address: nothing starts there before it is in order.
#[tokio::test]
async fn another_docker_at_the_address_is_put_in_order_first() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "exited", json!({}));
    let app = start_quick(&docker, dir.path(), false);
    app.in_order().await;
    app.desktop.services.start_service("earner").await.unwrap();
    app.desktop.services.stop_service("earner").await.unwrap();
    docker.hold("/containers/json");
    docker.set_id("ENGINE-2");
    let from = docker.requests().len();
    let refused = app
        .desktop
        .services
        .start_service("earner")
        .await
        .unwrap_err();
    assert!(refused.contains("still starting"), "{refused}");
    assert_eq!(docker.changes(from), Vec::<String>::new());
    app.events.0.lock().unwrap().clear();
    docker.let_go("/containers/json");
    app.in_order().await;
    app.desktop.services.start_service("earner").await.unwrap();
    app.close().await;
}

/// Data that the app may not open: no question of the window changes anything in Docker, and
/// nothing is written beside that data.
#[tokio::test]
async fn a_start_that_is_refused_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", json!({}));
    docker.add(GATED, "gated", "running", gated(json!({})));
    std::fs::write(dir.path().join("config.json"), "not the settings").unwrap();
    let app = put_together(docker.port);
    let refused = app
        .desktop
        .start(options(dir.path(), true), &Handle::current());
    assert!(refused.is_err());
    let cancel = app.cancellation_token();
    let engines = app.engines();
    let _ = engines.runtime.status(cancel.clone()).await;
    let _ = engines.lan_fence.status(cancel.clone()).await;
    let _ = engines.lan_fence.reconcile(cancel.clone()).await;
    let _ = app.desktop.services.hold_direct().await;
    let _ = app.desktop.services.refresh_deployments().await;
    assert!(app.desktop.services.stop_service("earner").await.is_err());
    assert_eq!(docker.changes(0), Vec::<String>::new());
    let data = dir.path().join("data");
    assert!(!data.join("image_update_settling").exists());
    assert!(!data.join("direct_holds").exists());
}

/// The answer of Docker cannot be read, and that is the first one of this start: the deploy that did
/// not finish is not forgotten.
#[tokio::test]
async fn a_deploy_is_told_when_docker_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    left_by_a_deploy(&docker, dir.path());
    docker.add("odd", "earner", "exited", json!({"Labels": {"odd": 5}}));
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    let bell = app.bell().await;
    assert!(
        bell.contains(&format!("The last deploy of {OTHER} is not finished")),
        "{bell}"
    );
    assert_eq!(docker.names()[&format!("{OTHER}-replaced")], "exited");
    app.close().await;
}

type Hook = Arc<dyn Fn() + Send + Sync>;

/// A keychain that tells when the start of the app reads it, which is before the app is ready.
struct Asked(FakeKeychain, Hook);

impl Keychain for Asked {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        (self.1)();
        self.0.get(service, account)
    }
    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        self.0.set(service, account, value)
    }
    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        self.0.delete(service, account)
    }
    fn is_always_present(&self) -> bool {
        self.0.is_always_present()
    }
    fn account_lock_path(&self) -> Result<Option<PathBuf>, String> {
        self.0.account_lock_path()
    }
}

/// A save right after the start can have the fence checked, so what the user stopped is known
/// before the app is ready.
#[tokio::test]
async fn what_the_user_stopped_is_known_before_the_app_is_ready() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let slot: Arc<Mutex<Weak<cashpilot_desktop_app::DesktopApp>>> = Arc::default();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let hook: Hook = {
        let (slot, seen) = (Arc::clone(&slot), Arc::clone(&seen));
        let file = dir.path().join("data/fence_gated_stopped");
        Arc::new(move || {
            let app = slot.lock().unwrap().upgrade().unwrap();
            let noted = app.engines().lan_fence.mark_stopped(GATED, true);
            let known = std::fs::read_to_string(&file).unwrap_or_default();
            let known = known.lines().any(|l| l == GATED);
            seen.lock()
                .unwrap()
                .push((app.ready().is_ok(), noted.is_ok(), known));
        })
    };
    let events = Arc::new(Events::default());
    let parts: Parts = parts(docker.port, Arc::new(Asked(keychain(), hook)));
    let desktop = Desktop::new(parts, events);
    *slot.lock().unwrap() = Arc::downgrade(&desktop.app);
    desktop
        .start(options(dir.path(), false), &Handle::current())
        .unwrap();
    assert_eq!(seen.lock().unwrap()[0], (false, true, true));
    let app = Arc::clone(&desktop.app);
    tokio::task::spawn_blocking(move || app.shutdown())
        .await
        .unwrap()
        .unwrap();
}

/// The notes about deploys cannot be read: the user reads which folder it is, and it stays in the
/// bell.
#[tokio::test]
async fn a_folder_of_notes_that_cannot_be_read_is_told_in_the_bell() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let notes: PathBuf = notes(dir.path(), "image_update_settling", ENGINE);
    std::fs::create_dir_all(notes.parent().unwrap()).unwrap();
    // A file where the folder belongs.
    std::fs::write(&notes, "").unwrap();
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    let folder = notes.display().to_string();
    let bell = app.bell().await;
    let shown = |text: &str| text.contains(&folder) || text.contains(&format!("{folder:?}"));
    assert!(shown(&bell), "{bell}");
    assert!(shown(&app.events.said()));
    app.close().await;
}

/// The product has the real parts, and names what is still a stand-in.
#[test]
fn the_product_has_the_real_parts() {
    let desktop = Desktop::new(Parts::product(), Arc::new(Events::default()));
    let engines = desktop.app.engines();
    let open = cashpilot_desktop_app::not_ready::not_ready(engines);
    for part in [
        "runtime",
        "isolation",
        "outdatedServices",
        "retryingDevices",
    ] {
        assert!(
            !open.iter().any(|name| name == part),
            "{part} is a stand-in"
        );
    }
    let catalog = desktop.services.catalog_provider().list_visible();
    assert!(catalog.len() > 20, "{}", catalog.len());
}

/// The services that the user made are in the catalog of a started app.
#[tokio::test]
async fn the_users_own_services_are_there_after_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let first = start(&docker, dir.path(), false);
    let mine = json!({"name": "Mine", "image": "example/mine:1"});
    let mine = serde_json::from_value(mine).unwrap();
    let made = first
        .desktop
        .services
        .save_custom_service("", &mine)
        .unwrap();
    first.close().await;
    let again = start(&docker, dir.path(), false);
    let all = again.engines().catalog.entries();
    assert!(all.iter().any(|m| m.slug == made.slug), "{all:?}");
    again.close().await;
}
