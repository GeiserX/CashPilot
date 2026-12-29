//! What the screens show about the containers beside their rows, and the restart of what is stuck.

mod support;

use cashpilot_desktop_app::state::AppState;
use cashpilot_desktop_app::{BoxFuture, DirectStart, FilteredNetwork, RouteError};
use cashpilot_desktop_health::{
    CopyTarget, DirectCopy, DockerHealthAdapter, HealthSignal, RESTART_TIMEOUT, RestartPolicy,
    Restarter, ServiceLookup, WindowCache, check_copies,
};
use cashpilot_desktop_services::DesktopCatalogProvider;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use support::docker::{FakeDocker, uses};
use support::*;
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const ENGINE: &str = "ENGINE-1";

/// The log of the fake Docker has "nftables" in it, so each of these is stuck.
fn service(slug: &str, more: &str, docker: &str) -> (PathBuf, String) {
    let more = format!("status: active\n{more}");
    let status = if more.contains("status: dead") {
        more.replace("status: active\n", "")
    } else {
        more
    };
    let text = format!(
        "name: {slug}\nslug: {slug}\ncategory: bandwidth\n{status}description: d\n\
         short_description: d\ndocker:\n  image: example/earner:1\n{docker}  health_signals:\n\
         \x20   - pattern: \"nftables\"\n      means: \"It hangs.\"\n      window_hours: 1\n\
         \x20     min_matches: 1\n      state: failing\n      restart: true\n"
    );
    (PathBuf::from(format!("{slug}.yml")), text)
}

fn started(docker: &FakeDocker, dir: &Path) -> Started {
    let all = [
        service("earner", "", ""),
        service("volumes", "", "  volumes: [\"data:/data\"]\n"),
        service("gated", "", "  fence_gated: true\n"),
        service("ended", "status: dead\n", ""),
    ];
    let files = all.iter().map(|(p, t)| (p.clone(), t.as_bytes()));
    let catalog = cashpilot_catalog::Catalog::load_entries(files, None).unwrap();
    assert_eq!(
        catalog.diagnostics().len(),
        0,
        "{:?}",
        catalog.diagnostics()
    );
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.catalog = Arc::new(DesktopCatalogProvider::new(Arc::new(catalog)));
    let app = with_parts(parts);
    let mut opts = options(dir, false);
    opts.discontinued.insert("ended".to_owned());
    app.desktop
        .start(opts, &Handle::current(), &a_turn())
        .unwrap();
    app
}

impl Started {
    /// What the window gets.
    async fn board(&self) -> AppState {
        self.desktop.refresh_deployments().await.ok();
        self.board_as_it_is().await
    }

    async fn board_as_it_is(&self) -> AppState {
        let mut state = self.desktop.earnings.get_app_state().await.unwrap();
        self.desktop.fill_dashboard(&mut state).await.unwrap();
        state
    }
}

fn status<'a>(state: &'a AppState, slug: &str) -> &'a str {
    let row = state.deployments.iter().find(|d| d.slug == slug);
    &row.unwrap().status
}

fn copy_2() -> Value {
    json!({"Labels": {"cashpilot.instance": "2"}})
}

#[tokio::test]
async fn the_dashboard_says_what_docker_says_now() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add("cashpilot-earner", "earner", "running", json!({}));
    docker.add("cashpilot-earner-2", "earner", "exited", copy_2());
    let changed = json!({"HostConfig": {"Privileged": true}});
    docker.add("cashpilot-volumes", "volumes", "running", changed);
    let app = started(&docker, dir.path());
    app.in_order().await;
    let state = app.board().await;
    let copies: Vec<_> = (state.copies["earner"].iter())
        .map(|c| (c.instance, c.status.as_str()))
        .collect();
    assert_eq!(copies, [(2, "exited")]);
    assert_eq!(state.copies.len(), 1);
    assert_eq!(state.scaling["earner"], json!({"max": 10, "reason": ""}));
    let one = &state.scaling["volumes"];
    assert_eq!(one["max"], 1);
    assert!(one["reason"].as_str().unwrap().contains("named volume"));
    assert!(!state.drift["volumes"].is_empty());
    assert!(!state.drift.contains_key("earner"), "{:?}", state.drift);
    assert_eq!(state.producer_states["earner"]["slug"], "earner");
    // A stop is an event, so there is a score.
    app.desktop.stop_service("earner").await.unwrap();
    let state = app.board_as_it_is().await;
    assert_eq!(state.health["earner"]["stops"], 1);
    assert_eq!(status(&state, "earner"), "exited");

    // The row is older than the container: the window reads what is now.
    docker.set_status("cashpilot-earner", "restarting");
    let state = app.board().await;
    assert_eq!(status(&state, "earner"), "restarting");
    docker.set_status("cashpilot-earner", "running");
    assert_eq!(status(&app.board_as_it_is().await, "earner"), "running");

    // No answer: the row's "restarting" proves nothing, the copies are those of the last answer,
    // and nothing is said to differ.
    docker.set_down(true);
    let state = app.board_as_it_is().await;
    assert_eq!(status(&state, "earner"), "");
    assert_eq!(status(&state, "volumes"), "running");
    assert_eq!(state.copies["earner"].len(), 1);
    assert!(state.drift.is_empty());
    docker.set_down(false);
    app.close().await;
}

fn figures(row: &impl serde::Serialize) -> (Value, Value) {
    let row = serde_json::to_value(row).unwrap();
    (row["cpuPercent"].clone(), row["memoryMb"].clone())
}

/// The window reads the figures of now for the service and for each copy, in the answer of a
/// refresh and in the state. One that Docker does not give is not known, which is not zero.
#[tokio::test]
async fn the_table_says_what_the_services_use() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add("cashpilot-earner", "earner", "running", json!({}));
    docker.add("cashpilot-earner-2", "earner", "running", copy_2());
    docker.add("cashpilot-volumes", "volumes", "exited", json!({}));
    docker.set_stats("cashpilot-earner", uses(25, 23));
    docker.set_stats("cashpilot-earner-2", uses(50, 11));
    let app = started(&docker, dir.path());
    app.in_order().await;
    let unknown = (Value::Null, Value::Null);

    let rows = app.desktop.refresh_deployments().await.unwrap();
    let row = |slug: &str| rows.iter().find(|r| r.slug == slug).unwrap();
    assert_eq!(figures(row("earner")), (json!(25.0), json!(23.0)));
    assert_eq!(figures(row("volumes")), unknown);
    let state = app.board_as_it_is().await;
    assert_eq!(figures(&state.deployments[0]), (json!(25.0), json!(23.0)));
    assert_eq!(
        figures(&state.copies["earner"][0]),
        (json!(50.0), json!(11.0))
    );

    // Docker has them no more. The rest of the row is there. The look at the logs restarts the
    // service, and while it holds it nothing is noted.
    app.desktop.wait_for_checks().await;
    docker.set_stats("cashpilot-earner", Value::Null);
    docker.set_stats("cashpilot-earner-2", Value::Null);
    let state = app.board().await;
    assert_eq!(status(&state, "earner"), "running");
    assert_eq!(figures(&state.deployments[0]), unknown);
    assert_eq!(figures(&state.copies["earner"][0]), unknown);
    app.close().await;
}

/// Only copy 2 is left. The row is made from its container, and the figures are those of the copy.
#[tokio::test]
async fn the_row_of_a_service_has_no_figures_of_another_copy() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add("cashpilot-earner-2", "earner", "running", copy_2());
    docker.set_stats("cashpilot-earner-2", uses(50, 11));
    let app = started(&docker, dir.path());
    app.in_order().await;

    let rows = app.desktop.refresh_deployments().await.unwrap();
    assert_eq!(rows[0].container_id, "id-cashpilot-earner-2");
    assert_eq!(rows[0].status, "running");
    assert_eq!(figures(&rows[0]), (Value::Null, Value::Null));
    let state = app.board_as_it_is().await;
    assert_eq!(figures(&state.deployments[0]), (Value::Null, Value::Null));
    let copy = figures(&state.copies["earner"][0]);
    assert_eq!(copy, (json!(50.0), json!(11.0)));
    app.close().await;
}

/// A refresh whose read is slow ends after a later one. What it read is from before the service was
/// stopped and started, in the same containers.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_read_does_not_replace_the_figures_of_a_later_one() {
    const FIRST: &str = "/id-cashpilot-earner/stats";
    const SECOND: &str = "/id-cashpilot-earner-2/stats";
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add("cashpilot-earner", "earner", "running", json!({}));
    docker.add("cashpilot-earner-2", "earner", "running", copy_2());
    let use_now = |first, second| {
        docker.set_stats("cashpilot-earner", first);
        docker.set_stats("cashpilot-earner-2", second);
    };
    use_now(uses(25, 23), uses(25, 5));
    let app = started(&docker, dir.path());
    app.in_order().await;
    // The look of the start and the first one for the usage.
    until("the first looks", || docker.times(SECOND) >= 2).await;

    docker.hold(FIRST);
    docker.hold(SECOND);
    let desktop = app.desktop.clone();
    let slow = tokio::spawn(async move { desktop.refresh_deployments().await });
    docker.arrived(FIRST).await;
    docker.arrived(SECOND).await;
    app.desktop.stop_service("earner").await.unwrap();
    app.desktop.start_service("earner").await.unwrap();
    use_now(uses(50, 11), uses(75, 12));
    let shown = async || {
        let state = app.desktop.earnings.get_app_state().await.unwrap();
        let copy = app.desktop.services.usage_of_copy("id-cashpilot-earner-2");
        (figures(&state.deployments[0]), copy)
    };
    let new = ((json!(50.0), json!(11.0)), (Some(75.0), Some(12.0)));
    app.desktop.refresh_deployments().await.unwrap();
    assert_eq!(shown().await, new);
    assert!(!slow.is_finished());

    use_now(uses(25, 23), uses(25, 5));
    docker.let_go(FIRST);
    docker.let_go(SECOND);
    let rows = slow.await.unwrap().unwrap();
    assert_eq!(shown().await, new, "the older read came last");
    assert_eq!(figures(&rows[0]), new.0);
    app.close().await;
}

/// Docker lists the containers and then does not say what they use. The status is saved already,
/// the user can stop the service meanwhile, and the refresh ends well. When the app closes, it
/// does not wait for the figures.
#[tokio::test(flavor = "multi_thread")]
async fn figures_that_do_not_come_hold_up_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add("cashpilot-earner", "earner", "running", json!({}));
    docker.set_stats("cashpilot-earner", uses(25, 23));
    let app = started(&docker, dir.path());
    app.in_order().await;
    // The look of the start and the first one for the usage.
    until("the first looks", || docker.times("/stats") >= 2).await;
    let refresh = || {
        let desktop = app.desktop.clone();
        tokio::spawn(async move { desktop.refresh_deployments().await })
    };

    docker.set_status("cashpilot-earner", "exited");
    app.desktop.refresh_deployments().await.unwrap();
    docker.set_status("cashpilot-earner", "running");
    docker.hold("/stats");
    let held = refresh();
    docker.arrived("/stats").await;
    let saved = "SELECT status FROM deployments WHERE slug = 'earner'";
    let saved: String = db(dir.path()).query_row(saved, [], |r| r.get(0)).unwrap();
    assert_eq!(saved, "running");
    let stop = app.desktop.stop_service("earner");
    let stop = tokio::time::timeout(Duration::from_secs(4), stop).await;
    stop.expect("the stop waits for the figures").unwrap();
    assert!(!held.is_finished());
    docker.let_go("/stats");
    let rows = held.await.unwrap().unwrap();
    assert_eq!(figures(&rows[0]), (Value::Null, Value::Null));
    // Nothing of that look counts for the container that runs again. This reads the rows only: a
    // look at the logs would restart the service and hold it meanwhile.
    app.desktop.start_service("earner").await.unwrap();
    let state = app.desktop.earnings.get_app_state().await.unwrap();
    assert_eq!(status(&state, "earner"), "running");
    assert_eq!(figures(&state.deployments[0]), (Value::Null, Value::Null));

    // A refresh of the same container keeps its figures until the new ones are there.
    app.desktop.refresh_deployments().await.unwrap();
    docker.set_stats("cashpilot-earner", uses(50, 11));
    docker.hold("/stats?stream");
    let next = refresh();
    docker.arrived("/stats?stream").await;
    let state = app.desktop.earnings.get_app_state().await.unwrap();
    assert_eq!(figures(&state.deployments[0]), (json!(25.0), json!(23.0)));
    docker.let_go("/stats?stream");
    let rows = next.await.unwrap().unwrap();
    assert_eq!(figures(&rows[0]), (json!(50.0), json!(11.0)));
    // Another container of the service never has those of the one before.
    docker.renew("cashpilot-earner", "id-newer");
    docker.hold("/stats?stream=");
    let next = refresh();
    docker.arrived("/stats?stream=").await;
    let state = app.desktop.earnings.get_app_state().await.unwrap();
    assert_eq!(status(&state, "earner"), "running");
    assert_eq!(figures(&state.deployments[0]), (Value::Null, Value::Null));
    docker.let_go("/stats?stream=");
    let rows = next.await.unwrap().unwrap();
    assert_eq!(figures(&rows[0]), (json!(50.0), json!(11.0)));

    docker.hold("/stats?stream=false");
    let held = app.closes_during(&docker, "/stats?stream=false", refresh());
    // Less than the time after which it gives up on a container by itself.
    let held = tokio::time::timeout(Duration::from_secs(4), held).await;
    let rows = held.expect("the app waits for the figures").unwrap();
    assert_eq!(rows[0].status, "running");
}

/// The line about the LAN fence names what is behind it now, and not what was there at the last
/// check, which can be five minutes old. Nothing is checked or changed for that.
#[tokio::test(flavor = "multi_thread")]
async fn the_line_about_the_fence_says_what_runs_now() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let app = started(&docker, dir.path());
    app.in_order().await;
    let on = [("isolation".to_owned(), "on".to_owned())];
    app.save_settings(&on.into()).await.unwrap();
    app.filtered().await;
    let inside = async || {
        let line = app.board_as_it_is().await.isolation.unwrap();
        assert_eq!((&*line.mode, &*line.state), ("on", "applied"));
        line.inside
    };
    assert_eq!(inside().await, [""; 0]);

    let services = &app.desktop.services;
    let config = BTreeMap::new();
    let done = services.deploy("earner", &config, Default::default());
    done.await.unwrap();
    let filters = docker.times("/containers/create?name=cashpilot-fence");
    assert_eq!(inside().await, ["earner"], "deploy");
    app.desktop.stop_service("earner").await.unwrap();
    assert_eq!(inside().await, [""; 0], "stop");
    app.desktop.start_service("earner").await.unwrap();
    assert_eq!(inside().await, ["earner"], "start");

    // Without an answer the line stays.
    docker.set_down(true);
    assert_eq!(inside().await, ["earner"], "no answer");
    docker.set_down(false);
    let request = Default::default();
    let gone = app.desktop.remove_service_report("earner", &request);
    gone.await.unwrap();
    assert_eq!(inside().await, [""; 0], "remove");
    let now = docker.times("/containers/create?name=cashpilot-fence");
    assert_eq!(now, filters, "the filter was made again");
    app.close().await;
}

/// The look at the logs restarts what is stuck: the service and its copy, once in six hours. One
/// that runs only behind the LAN fence is not on its network here, and one that its provider ended
/// is the user's to remove.
#[tokio::test]
async fn what_is_stuck_is_restarted_once_and_only_where_that_is_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add("cashpilot-earner", "earner", "running", json!({}));
    docker.add("cashpilot-earner-2", "earner", "running", copy_2());
    docker.add("cashpilot-ended", "ended", "running", json!({}));
    docker.add("cashpilot-gated", "gated", "running", json!({}));
    let app = started(&docker, dir.path());
    app.in_order().await;
    // The guard of the fence stops that one, and looks again in half a minute.
    docker.wait_status("cashpilot-gated", "exited").await;
    docker.set_status("cashpilot-gated", "running");
    app.board().await;
    let restart = |name: &str| format!("/containers/id-{name}/restart");
    docker.wait_for(&restart("cashpilot-earner")).await;
    docker.wait_for(&restart("cashpilot-earner-2")).await;
    app.desktop.wait_for_checks().await;
    let state = app.board().await;
    let hangs = json!(["It hangs."]);
    for slug in ["earner", "ended", "gated"] {
        let report = &state.producer_states[slug];
        assert_eq!(
            (&report["state"], &report["reasons"]),
            (&json!("failing"), &hangs),
            "{slug}"
        );
    }
    app.desktop.wait_for_checks().await;
    let all = docker.requests();
    let restarts: Vec<_> = all.iter().filter(|r| r.contains("/restart")).collect();
    assert_eq!(restarts.len(), 2, "{restarts:#?}");
    let state = app.board().await;
    assert_eq!(state.health["earner"]["crashes"], 0);
    assert!(!state.health.contains_key("ended"), "nothing was tried");
    app.close().await;
}

/// A stop of the user after the look counts more than the restart that the look asks for.
#[tokio::test]
async fn a_restart_does_not_undo_a_stop_of_the_user() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add("cashpilot-earner", "earner", "running", json!({}));
    let app = started(&docker, dir.path());
    app.in_order().await;
    app.desktop.refresh_deployments().await.unwrap();
    docker.hold("&since=");
    let looking = app.board_as_it_is();
    let stop = async {
        docker.arrived("&since=").await;
        app.desktop.stop_service("earner").await.unwrap();
        // Somebody starts it in Docker itself, so only the note of the stop is left.
        docker.set_status("cashpilot-earner", "running");
        docker.let_go("&since=");
    };
    tokio::join!(looking, stop);
    app.desktop.wait_for_checks().await;
    assert!(!docker.asked("/restart"), "{:#?}", docker.requests());
    app.close().await;
}

const GATED: &str = "cashpilot-gated";
const FILTER: &str = "/containers/create?name=cashpilot-fence";
const RESTART: &str = "/containers/id-cashpilot-gated/restart";

/// A stuck service that runs only behind the fence, on the filtered network.
fn add_gated(docker: &FakeDocker) {
    let id = docker.network("cashpilot-isolated");
    let on = json!({
        "HostConfig": {"NetworkMode": "cashpilot-isolated", "RestartPolicy": {"Name": "no"}},
        "Networks": {"bridge": null, "cashpilot-isolated": {"NetworkID": id}},
    });
    docker.add(GATED, "gated", "running", on);
}

/// The rules can be gone since the last check, so the restart has them made again first. When
/// that fails, the container runs on as it is, and the reason is recorded once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_behind_the_fence_makes_its_rules_again() {
    for possible in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new(ENGINE);
        let app = started(&docker, dir.path());
        app.filtered().await;
        add_gated(&docker);
        let before = docker.times(FILTER);
        if !possible {
            docker.refuse_with("the kernel has no table");
            docker.refuse(FILTER);
        }
        app.board().await;
        app.desktop.wait_for_checks().await;
        assert_eq!(docker.times(FILTER), before + 1, "possible: {possible}");
        assert_eq!(docker.times(RESTART), usize::from(possible));
        assert_eq!(docker.status(GATED).as_deref(), Some("running"));
        let errors = recorded(dir.path(), "gated", "restart_error");
        if possible {
            let all = docker.requests();
            let at = |what: &str| all.iter().rposition(|r| r.contains(what)).unwrap();
            assert!(at(FILTER) < at(RESTART), "{all:#?}");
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
async fn no_restart_behind_the_fence_after_it_was_switched_off() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let app = started(&docker, dir.path());
    app.filtered().await;
    add_gated(&docker);
    docker.hold("GET /networks");
    let off = [("isolation".to_owned(), "off".to_owned())];
    app.save_settings(&off.into()).await.unwrap();
    docker.arrived("GET /networks").await;
    app.board().await;
    docker.wait_for("/logs").await;
    // Time in which it would restart.
    tokio::time::sleep(Duration::from_millis(300)).await;
    docker.let_go("GET /networks");
    app.desktop.wait_for_checks().await;
    assert!(!docker.asked(RESTART), "{:#?}", docker.requests());
    let errors = recorded(dir.path(), "gated", "restart_error");
    assert_eq!(errors.len(), 1, "{errors:?}");
    app.close().await;
}

/// Before the first check is over the restart waits for it, and is not refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_behind_the_fence_waits_for_the_first_check() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let first = started(&docker, dir.path());
    first.filtered().await;
    first.close().await;
    add_gated(&docker);
    docker.hold(FILTER);
    let app = started(&docker, dir.path());
    docker.arrived(FILTER).await;
    app.board().await;
    docker.wait_for("/logs").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!docker.asked(RESTART));
    docker.let_go(FILTER);
    app.desktop.wait_for_checks().await;
    assert_eq!(docker.times(RESTART), 1);
    let errors = recorded(dir.path(), "gated", "restart_error");
    assert_eq!(errors, [""; 0]);
    app.close().await;
}

/// The app closes while such a restart waits for the fence. Nothing is wrong with the service, so
/// its history gets no error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_that_waits_for_the_fence_ends_when_the_app_closes() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let app = started(&docker, dir.path());
    app.filtered().await;
    add_gated(&docker);
    docker.hold(FILTER);
    app.board().await;
    let desktop = app.desktop.clone();
    let work = tokio::spawn(async move { desktop.wait_for_checks().await });
    app.closes_during(&docker, FILTER, work).await;
    assert!(!docker.asked(RESTART), "{:#?}", docker.requests());
    let errors = recorded(dir.path(), "gated", "restart_error");
    assert_eq!(errors, [""; 0]);
}

/// Everything may start. It says when it is asked for the network, and answers only if it
/// `answers`.
#[derive(Default)]
struct Slow {
    answers: bool,
    asked: Notify,
}

impl DirectStart for Slow {
    fn direct_start_allowed(&self, _: &str, _: Option<i64>) -> Result<(), RouteError> {
        Ok(())
    }
}

impl RestartPolicy for Slow {
    fn network_for_start<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, Result<Option<FilteredNetwork>, String>> {
        self.asked.notify_one();
        Box::pin(async {
            if !self.answers {
                std::future::pending::<()>().await;
            }
            Ok(None)
        })
    }
    fn still_behind(&self, _: &DirectCopy<'_>, _: &FilteredNetwork) -> Result<(), String> {
        Ok(())
    }
    fn proxied_restart_allowed(&self, _: &str, _: i64) -> Result<(), String> {
        Ok(())
    }
}

/// What restarts the containers of `app`, as `slow` allows it.
fn restarter(app: &Started, docker: &FakeDocker, slow: &Arc<Slow>) -> Arc<DockerHealthAdapter> {
    let engine = parts(docker.port, Arc::new(keychain())).engine;
    let locks = Arc::new(app.slug_locker().clone());
    let here = Some(Arc::clone(&app.desktop.app));
    let health = DockerHealthAdapter::new(Arc::new(engine), locks, None, here);
    Arc::new(health.with_policy(slow.clone()))
}

struct Stuck;

impl ServiceLookup for Stuck {
    fn signals(&self, _: &str) -> Option<Vec<HealthSignal>> {
        Some(vec![HealthSignal {
            pattern: "nftables".to_owned(),
            means: "It hangs.".to_owned(),
            state: "failing".to_owned(),
            window_hours: 1.0,
            min_matches: 1,
            restart: true,
            ..HealthSignal::default()
        }])
    }
}

const TOO_LONG: &str = "the restart took longer than 5 minutes";

/// A restart that takes all of its time while the app runs did fail, and the history says so
/// once. When the app closes meanwhile, nothing is wrong.
#[tokio::test]
async fn a_restart_is_recorded_when_its_time_is_over_and_not_when_the_app_closes() {
    for (copy, closes) in [(1, false), (2, false), (1, true), (2, true)] {
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new(ENGINE);
        docker.add("cashpilot-earner", "earner", "running", json!({}));
        docker.add("cashpilot-earner-2", "earner", "running", copy_2());
        let app = started(&docker, dir.path());
        app.in_order().await;
        let slow = Arc::new(Slow::default());
        let health = restarter(&app, &docker, &slow);
        let looks = WindowCache::new().with_stop(app.cancellation_token());
        if copy == 1 {
            let signals = Stuck.signals("earner").unwrap();
            let by: Option<Arc<dyn Restarter>> = Some(health.clone());
            looks.hits(health, by, "earner", signals, looks.now(), "en");
        } else {
            let copies = [CopyTarget {
                slug: "earner".to_owned(),
                instance: copy,
                state: "running".to_owned(),
                ..CopyTarget::default()
            }];
            let by = Some(health.clone() as _);
            check_copies(&looks, Some(health), by, Some(&Stuck), &copies, "en");
        }
        slow.asked.notified().await;
        if closes {
            tokio::join!(app.close(), looks.wait_all());
        } else {
            // Minutes go by in no time.
            tokio::time::pause();
            tokio::time::advance(RESTART_TIMEOUT).await;
            tokio::time::resume();
            looks.wait_all().await;
        }
        let errors = recorded(dir.path(), "earner", "restart_error");
        let expected = match (closes, copy) {
            (true, _) => vec![],
            (false, 1) => vec![TOO_LONG.to_owned()],
            (false, n) => vec![format!("copy {n}: {TOO_LONG}")],
        };
        assert_eq!(errors, expected, "copy {copy}, closes: {closes}");
        assert!(!docker.asked("/restart"), "copy {copy}, closes: {closes}");
        if !closes {
            app.close().await;
        }
    }
}

/// Its time is over while Docker is asked about the container again, or while something else has
/// the service. The app runs, so nobody reads that it closes. As in Go, a restart that never got
/// the service is not in the history.
#[tokio::test]
async fn a_restart_whose_time_is_over_does_not_say_that_the_app_closes() {
    let look = "GET /containers/id-cashpilot-earner/json";
    for busy in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new(ENGINE);
        docker.add("cashpilot-earner", "earner", "running", json!({}));
        let app = started(&docker, dir.path());
        app.in_order().await;
        let answers = Slow {
            answers: true,
            ..Slow::default()
        };
        let health = restarter(&app, &docker, &Arc::new(answers));
        let other = busy.then(|| app.slug_locker().try_lock("earner").unwrap());
        docker.hold(look);
        let time = CancellationToken::new();
        let now = SystemTime::now();
        let restart = health.restart_stuck("earner", now, "It hangs.", time.clone());
        let over = async {
            if busy {
                tokio::time::sleep(Duration::from_millis(300)).await;
            } else {
                docker.arrived(look).await;
            }
            time.cancel();
        };
        let (said, ()) = tokio::join!(restart, over);
        docker.let_go(look);
        drop(other);
        assert_eq!(said, Err(TOO_LONG.to_owned().into()), "busy: {busy}");
        let errors = recorded(dir.path(), "earner", "restart_error");
        let expected = if busy { vec![] } else { vec![TOO_LONG] };
        assert_eq!(errors, expected, "busy: {busy}");
        app.close().await;
    }
}
