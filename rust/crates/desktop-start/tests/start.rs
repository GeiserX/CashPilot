//! What the start of the app does in Docker, and in which order.

mod support;

use cashpilot_desktop_app::notifications::Notification;
use cashpilot_desktop_app::{DesktopApp, FakeKeychain, Keychain, KeychainError};
use cashpilot_desktop_runtime::keychain::Secret;
use cashpilot_desktop_services::lifecycle::DeployOptions;
use cashpilot_desktop_start::{Desktop, Parts};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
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
    left_by_a_deploy_on(ENGINE, slug, docker, dir);
}

fn left_by_a_deploy_on(engine: &str, slug: &str, docker: &FakeDocker, dir: &std::path::Path) {
    let name = format!("cashpilot-{slug}");
    let aside = format!("{name}-replaced");
    docker.add(&aside, slug, "exited", made_by("attempt-0"));
    let note = json!({
        "service": slug, "old": format!("id-{aside}"), "oldAttempt": "attempt-0",
        "startedAt": "2026-12-25T00:00:00Z", "attempt": "attempt-1",
    });
    write_note(dir, engine, &name, note);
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
        .start(options(dir, proxied_only), &Handle::current(), &a_turn())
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
    app.filtered().await;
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
        .start(options(dir.path(), true), &Handle::current(), &a_turn())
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
        app.filtered().await;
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
        services.deploy("earner", &BTreeMap::new(), opts).await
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

/// Docker does not list its containers, so nobody knows what runs there that may not. Nothing
/// starts until it does, the user reads why, and a stop still goes through.
#[tokio::test]
async fn nothing_starts_until_the_containers_were_listed() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "exited", json!({}));
    docker.add(OTHER, "other", "running", json!({}));
    let first = start(&FakeDocker::new("ANOTHER"), dir.path(), false);
    first.in_order().await;
    first.close().await;
    // Something may not run directly, so the list is needed.
    let route = "INSERT INTO routes (slug, proxy_id, created_at) VALUES ('gated', 1, '')";
    db(dir.path()).execute(route, []).unwrap();
    docker.refuse("GET /containers/json");
    let app = start_quick(&docker, dir.path(), false);
    let services = &app.desktop.services;
    app.bell_with("Docker (").await;
    // More than one round.
    let lists = || {
        let all = docker.requests();
        all.iter()
            .filter(|r| r.contains("GET /containers/json"))
            .count()
    };
    let from = lists();
    until("two more rounds", || lists() > from + 4).await;
    let refused = services.start_service("earner").await.unwrap_err();
    assert!(refused.contains("still starting"), "{refused}");
    assert!(!app.events.changed(), "it was said to be in order");
    services.stop_service("other").await.unwrap();
    assert_eq!(docker.status(OTHER).unwrap(), "exited");

    docker.refuse_nothing();
    app.in_order().await;
    services.start_service("earner").await.unwrap();
    app.close().await;
}

/// One container that may not run cannot be stopped. It does not keep the others down: its own
/// start is refused, the user reads which one it is, and it is stopped as soon as that works.
#[tokio::test]
async fn one_that_cannot_be_stopped_keeps_only_itself_down() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let first = start(&docker, dir.path(), false);
    first.in_order().await;
    first.close().await;
    // The user routed this one, and only that.
    let route = "INSERT INTO routes (slug, proxy_id, created_at) VALUES ('earner', 1, '')";
    db(dir.path()).execute(route, []).unwrap();
    docker.add(EARNER, "earner", "running", json!({}));
    docker.add(OTHER, "other", "exited", json!({}));
    let stop = format!("/containers/id-{EARNER}/stop");
    docker.refuse(&stop);
    let app = start_quick(&docker, dir.path(), false);
    app.in_order().await;
    app.bell_with("Could not finish changing: ").await;
    let bell = app.notifications().await.unwrap();
    let open = |n: &&Notification| n.message.starts_with("Could not finish changing: ");
    let named = bell.iter().find(open).unwrap().message.to_lowercase();
    // The container that Docker did not stop, or the service while another change of it runs.
    assert!(
        named.contains("earner (") && !named.contains("other ("),
        "{named}"
    );
    let services = &app.desktop.services;
    services.start_service("other").await.unwrap();
    assert_eq!(docker.status(OTHER).unwrap(), "running");
    services.start_service("earner").await.unwrap_err();
    services.restart_service("earner").await.unwrap_err();
    assert!(!docker.asked(&format!("/containers/id-{EARNER}/start")));
    assert!(!docker.asked(&format!("/containers/id-{EARNER}/restart")));
    // The stop of the user is sent as well, and says what Docker said.
    let from = docker.requests().len();
    services.stop_service("earner").await.unwrap_err();
    assert!(docker.changes(from).iter().any(|r| r.contains(&stop)));

    docker.refuse_nothing();
    docker.wait_status(EARNER, "exited").await;
    assert_eq!(docker.status(OTHER).unwrap(), "running");
    app.close().await;
}

/// Another Docker comes to the address while the first one is put in order. What belongs to the
/// first one is not done there, and it gets its own hold before anything else.
#[tokio::test]
async fn an_engine_that_changes_during_its_order_is_not_touched() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    left_by_a_deploy(&docker, dir.path());
    docker.add(EARNER, "earner", "running", json!({}));
    // The hold has seen the list, and its first change waits.
    let first = format!("/containers/id-{EARNER}/update");
    docker.hold(&first);
    let mut parts = parts(docker.port, Arc::new(keychain()));
    // Long enough for the work of the first round, so that no loop comes to help.
    parts.round = Duration::from_secs(2);
    let app = with_parts(parts);
    app.desktop
        .start(options(dir.path(), true), &Handle::current(), &a_turn())
        .unwrap();
    docker.arrived(&first).await;
    docker.set_id("ENGINE-2");
    // Only a list of this engine has it.
    docker.add(GATED, "gated", "running", json!({}));
    let from = docker.requests().len();
    docker.let_go(&first);
    app.in_order().await;
    docker.wait_status(GATED, "exited").await;
    docker.wait_for("/rename").await;
    let all = docker.changes(from);
    let stop = place(&all, &format!("/containers/id-{GATED}/stop"));
    assert!(stop < place(&all, "/rename"), "{all:#?}");
    app.close().await;
}

/// The apps, by data folder, whose rounds of the order and of the hold do not come, and whose
/// Docker does not answer the first question of each round of the deploys.
static LATE: Mutex<BTreeMap<PathBuf, FakeDocker>> = Mutex::new(BTreeMap::new());

/// Another Docker comes to the address, and it does not answer yet when a round of the deploys
/// asks which one is there. It answers a moment later, and that round changes nothing on it: its
/// hold comes first.
#[tokio::test]
async fn an_engine_that_answers_late_is_not_touched_before_its_hold() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.round = Duration::from_millis(50);
    parts.each_round = |app, name| {
        let logs = app.logs_dir().unwrap();
        let late = LATE.lock().unwrap().get(logs.parent().unwrap()).cloned();
        match late {
            Some(docker) if name == "deploys" => docker.refuse_next("GET /info"),
            Some(_) => panic!("a fault in the test"),
            None => {}
        }
    };
    let app = with_parts(parts);
    app.desktop
        .start(options(dir.path(), true), &Handle::current(), &a_turn())
        .unwrap();
    app.in_order().await;
    LATE.lock()
        .unwrap()
        .insert(dir.path().into(), docker.clone());
    // A round that began before is over then.
    tokio::time::sleep(Duration::from_millis(300)).await;
    docker.add(EARNER, "earner", "running", json!({}));
    left_by_a_deploy_on("ENGINE-2", "other", &docker, dir.path());
    let from = docker.requests().len();
    docker.set_id("ENGINE-2");
    let asked = || {
        let all = docker.requests();
        all[from..].iter().filter(|r| *r == "GET /info").count()
    };
    until("some rounds", || asked() > 5).await;
    assert_eq!(docker.changes(from), Vec::<String>::new());

    LATE.lock().unwrap().remove(dir.path());
    docker.wait_for("/rename").await;
    let all = docker.changes(from);
    let stop = place(&all, &format!("/containers/id-{EARNER}/stop"));
    assert!(stop < place(&all, "/rename"), "{all:#?}");
    app.close().await;
}

/// There is a note about another Docker, and this one does not list its containers, so nobody
/// knows whether the note is about one of them. The stop of the user is sent all the same, and the
/// user is told. The deploy ended before it renamed the previous container: an undo finds that one
/// by its ID.
#[tokio::test]
async fn a_stop_is_sent_whatever_the_notes_are() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "exited", json!({}));
    docker.add(OTHER, "other", "running", json!({}));
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    let services = &app.desktop.services;
    services.start_service("earner").await.unwrap();
    let note = json!({
        "service": "earner", "old": format!("id-{EARNER}"),
        "startedAt": "2026-12-25T00:00:00Z", "attempt": "attempt-1",
    });
    write_note(dir.path(), "ANOTHER", EARNER, note);
    docker.refuse("GET /containers/json");
    // No note anywhere is about this one, so there is nothing to tell.
    services.stop_service("other").await.unwrap();
    assert_eq!(docker.status(OTHER).unwrap(), "exited");
    let said = app.events.errors().join("\n");
    assert!(!said.contains("could not be noted there"), "{said}");
    services.stop_service("earner").await.unwrap();
    assert_eq!(docker.status(EARNER).unwrap(), "exited");
    let said = app.events.errors().join("\n");
    assert!(said.contains("the stop could not be noted there"), "{said}");
    // A start does not go by what it cannot know.
    services.start_service("earner").await.unwrap_err();
    assert_eq!(docker.status(EARNER).unwrap(), "exited");
    app.close().await;
}

/// A change that the fence asked Docker for goes to its end, and the app closes after it.
#[tokio::test]
async fn closing_waits_for_a_change_of_the_fence() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(GATED, "gated", "exited", gated(json!({})));
    let create = format!("{AFTER}/networks/create");
    docker.hold(&create);
    let app = start(&docker, dir.path(), false);
    docker.arrived(&create).await;
    let closing = async {
        let early = tokio::time::timeout(Duration::from_millis(700), async {
            app.cancellation_token().cancelled().await;
            std::future::pending::<()>().await;
        });
        assert!(early.await.is_err());
        assert!(
            app.with_store(|_| ()).is_ok(),
            "closed before the change ended"
        );
        docker.let_go(&create);
    };
    tokio::join!(app.close(), closing);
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
        .start(options(dir.path(), true), &Handle::current(), &a_turn());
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
        .start(options(dir.path(), false), &Handle::current(), &a_turn())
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
    // Not in the debug text, which writes each `\` of a Windows path twice.
    let bell = app.notifications().await.unwrap();
    assert!(bell.iter().any(|n| n.message.contains(&folder)), "{bell:?}");
    let said = app.events.errors();
    assert!(said.iter().any(|e| e.contains(&folder)), "{said:?}");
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
        "collection",
        "joining",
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

/// Docker can repeat what it was given. What the start and the rounds tell about a deploy that did
/// not finish has no saved login, no secret of a service that the user made, and nothing that the
/// container was started with.
#[tokio::test]
async fn what_became_of_a_deploy_is_told_without_a_login() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let word = |what: &str| format!("{what}-{}", "x1".repeat(6));
    let first = start(&docker, dir.path(), false);
    first.in_order().await;
    let saved = [("TOKEN".to_owned(), word("saved"))];
    first.save_credentials("earner", &saved.into()).unwrap();
    let mine = json!({
        "name": "Mine", "image": "example/mine:1",
        "env": [{"key": "WORD", "value": word("own"), "secret": true}],
    });
    let mine = serde_json::from_value(mine).unwrap();
    let services = &first.desktop.services;
    services.save_custom_service("", &mine).unwrap();
    first.close().await;

    let given = |round: &str| {
        let mut c = made_by("attempt-0");
        c["Env"] = json!([format!("GIVEN={}", word(round)), "LANG=C"]);
        c
    };
    let says = |round: &str| {
        let words = [word("saved"), word("own"), word(round)].join(" ");
        docker.refuse_with(&format!("{round}: C cannot rename {words}"));
    };
    let unfinished = |slug: &str, round: &str| {
        let name = format!("cashpilot-{slug}");
        let aside = format!("{name}-replaced");
        docker.add(&aside, slug, "exited", given(round));
        let note = json!({
            "service": slug, "old": format!("id-{aside}"), "oldAttempt": "attempt-0",
            "startedAt": "2026-12-25T00:00:00Z", "attempt": "attempt-1",
        });
        write_note(dir.path(), ENGINE, &name, note);
    };
    docker.refuse("/rename");
    says("begin");
    unfinished("other", "begin");
    let app = start_quick(&docker, dir.path(), false);
    app.bell_with("begin: C cannot rename REDACTED REDACTED REDACTED")
        .await;
    app.in_order().await;
    says("round");
    unfinished("earner", "round");
    app.bell_with("round: C cannot rename REDACTED REDACTED REDACTED")
        .await;
    let told = format!("{} {}", app.events.said(), app.bell().await);
    assert!(!told.contains(&"x1".repeat(6)), "{told}");
    app.close().await;
}

/// A folder whose database is complete, as the takeover leaves it, with `rows`.
async fn taken_over(docker: &FakeDocker, dir: &std::path::Path, rows: &str) {
    let app = start_quick(docker, dir, false);
    app.in_order().await;
    app.close().await;
    db(dir).execute_batch(rows).unwrap();
}

fn address(ip: &str, seconds_ago: i64) -> String {
    let at = chrono::Utc::now().timestamp() - seconds_ago;
    format!(
        "INSERT INTO activity_dest_raw (container, window_end, dir, proto, ip, port, class)
         VALUES ('c', {at}, 'out', 'tcp', '{ip}', 443, 'public');"
    )
}

fn addresses(dir: &std::path::Path) -> Vec<String> {
    let db = db(dir);
    let mut all = db
        .prepare("SELECT ip FROM activity_dest_raw ORDER BY ip")
        .unwrap();
    let all = all.query_map([], |row| row.get(0)).unwrap();
    all.map(Result::unwrap).collect()
}

fn is_in_a_file(dir: &std::path::Path, text: &str) -> bool {
    ["", "-wal"].iter().any(|end| {
        let file = dir.join(format!("data/cashpilot-desktop.db{end}"));
        let bytes = std::fs::read(file).unwrap_or_default();
        bytes.windows(text.len()).any(|w| w == text.as_bytes())
    })
}

const DAY: i64 = 24 * 60 * 60;

/// As the earlier version did it, whether Activity is on or off.
#[tokio::test]
async fn a_remote_address_of_an_earlier_version_goes_after_a_day() {
    for on in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let docker = FakeDocker::new(ENGINE);
        // Everything else of Activity stays, however old it is.
        let sample = "INSERT INTO activity_samples (container, window_end, status)
            VALUES ('c', 1, 'ok');";
        let old = address("203.0.113.71", DAY + 60) + &address("203.0.113.72", 40 * DAY);
        let young = address("198.51.100.1", DAY - 600) + &address("198.51.100.2", 0);
        let ahead = address("198.51.100.3", -DAY);
        taken_over(&docker, dir, &[sample, &old, &young, &ahead].concat()).await;
        let config = std::fs::read(dir.join("config.json")).unwrap();
        let mut config: Value = serde_json::from_slice(&config).unwrap();
        config["activityEnabled"] = json!(on);
        std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
        assert_eq!(addresses(dir).len(), 5);
        assert!(is_in_a_file(dir, "203.0.113.7"));

        let app = start_quick(&docker, dir, false);
        until("deletion of what is old", || addresses(dir).len() == 3).await;
        let stay = ["198.51.100.1", "198.51.100.2", "198.51.100.3"];
        assert_eq!(addresses(dir), stay);
        until("empty log", || !is_in_a_file(dir, "203.0.113.7")).await;

        // Later, while the app runs.
        let later = address("203.0.113.79", DAY + 1);
        db(dir).execute_batch(&later).unwrap();
        until("deletion of what got old", || addresses(dir) == stay).await;
        until("empty log", || !is_in_a_file(dir, "203.0.113.7")).await;

        let samples = "SELECT COUNT(*) FROM activity_samples";
        let samples: i64 = db(dir).query_row(samples, [], |row| row.get(0)).unwrap();
        assert_eq!(samples, 1);
        assert_eq!(app.events.errors(), Vec::<String>::new());
        app.close().await;
    }
}

/// It is logged only, and the app goes on.
#[tokio::test]
async fn a_database_without_the_table_of_the_addresses_is_no_fault_of_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let app = start_quick(&docker, dir.path(), false);
    app.in_order().await;
    let table = "SELECT sql FROM sqlite_master WHERE name = 'activity_dest_raw'";
    let table: String = db(dir.path())
        .query_row(table, [], |row| row.get(0))
        .unwrap();
    db(dir.path())
        .execute_batch("DROP TABLE activity_dest_raw")
        .unwrap();
    // Some rounds without it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let old = address("203.0.113.71", DAY + 60);
    let again = format!("BEGIN; {table}; {old} COMMIT;");
    db(dir.path()).execute_batch(&again).unwrap();
    until("deletion", || addresses(dir.path()).is_empty()).await;
    assert_eq!(app.events.errors(), Vec::<String>::new());
    app.close().await;
}

/// Another program writes to the database when the first round begins, until the second one does.
#[tokio::test]
async fn addresses_in_a_busy_database_go_in_a_later_round() {
    static BUSY: Mutex<(usize, Vec<usize>, Option<std::sync::mpsc::Sender<()>>)> =
        Mutex::new((0, Vec::new(), None));
    fn busy(app: &Arc<DesktopApp>, name: &'static str) {
        if name != "addresses" {
            return;
        }
        let logs = app.logs_dir().unwrap();
        let dir = logs.parent().unwrap().to_owned();
        let mut busy = BUSY.lock().unwrap();
        busy.0 += 1;
        if busy.0 == 1 {
            let other = db(&dir);
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            let (end, ended) = std::sync::mpsc::channel();
            busy.2 = Some(end);
            std::thread::spawn(move || {
                // Whatever else waits for the database gets it after this time.
                let _ = ended.recv_timeout(Duration::from_secs(10));
                drop(other);
            });
        } else if busy.0 == 2 {
            busy.1.push(addresses(&dir).len());
            busy.2 = None;
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let old = address("203.0.113.71", DAY + 60);
    taken_over(&docker, dir.path(), &old).await;
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.each_round = busy;
    parts.round = Duration::from_millis(50);
    let app = with_parts(parts);
    app.desktop
        .start(options(dir.path(), false), &Handle::current(), &a_turn())
        .unwrap();
    until("deletion", || addresses(dir.path()).is_empty()).await;
    assert_eq!(BUSY.lock().unwrap().1, [1], "the first round had to wait");
    app.close().await;
}

/// The database can be slow. The other loops go on meanwhile, and the app closes only after the
/// round.
#[tokio::test]
async fn closing_waits_for_a_round_of_the_addresses_that_blocks_nothing_else() {
    static ROUND: Mutex<Option<std::sync::mpsc::Receiver<()>>> = Mutex::new(None);
    static IN_ROUND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    fn slow(_: &Arc<DesktopApp>, name: &'static str) {
        if name == "addresses"
            && let Some(end) = ROUND.lock().unwrap().take()
        {
            IN_ROUND.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = end.recv_timeout(Duration::from_secs(8));
        }
    }
    let (end, ended) = std::sync::mpsc::channel();
    *ROUND.lock().unwrap() = Some(ended);
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.each_round = slow;
    let app = with_parts(parts);
    app.desktop
        .start(options(dir.path(), false), &Handle::current(), &a_turn())
        .unwrap();
    until("round", || {
        IN_ROUND.load(std::sync::atomic::Ordering::SeqCst)
    })
    .await;
    // On one thread, this comes only while the round holds none.
    app.in_order().await;
    let mut close = std::pin::pin!(app.close());
    let early = tokio::time::timeout(Duration::from_millis(300), &mut close).await;
    assert!(early.is_err(), "closed during the round");
    end.send(()).expect("the round waits still");
    close.await;
}

/// The loops that began a round, each with its app.
static BEGAN: Mutex<Vec<(usize, &str)>> = Mutex::new(Vec::new());

fn which(app: &Arc<DesktopApp>) -> usize {
    Arc::as_ptr(app) as usize
}

/// Docker takes the connection of a round of `name` and never answers. The app ends at once all
/// the same, so the background helper gives way to the window.
async fn ends_while_a_round_hangs(name: &'static str) {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.round = Duration::from_millis(50);
    parts.each_round = |app, name| BEGAN.lock().unwrap().push((which(app), name));
    let app = with_parts(parts);
    let on = tokio::runtime::Handle::current();
    let opts = options(dir.path(), false);
    app.desktop.start(opts, &on, &a_turn()).unwrap();
    app.in_order().await;
    docker.hang();
    let here = (which(&app.desktop.app), name);
    let rounds = || {
        let all = BEGAN.lock().unwrap();
        all.iter().filter(|round| **round == here).count()
    };
    // The round that runs now can have its answer already, and the next one has none.
    let before = rounds();
    let asked = docker.requests().len();
    until(name, || {
        rounds() > before && docker.requests().len() > asked
    })
    .await;
    let began = Instant::now();
    app.close().await;
    let took = began.elapsed();
    assert!(took < Duration::from_secs(3), "{name}: {took:?}");
    assert_eq!(app.events.errors(), [""; 0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_docker_that_hangs_in_the_order_does_not_hold_up_the_end() {
    ends_while_a_round_hangs("order").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_docker_that_hangs_in_the_deploys_does_not_hold_up_the_end() {
    ends_while_a_round_hangs("deploys").await;
}
