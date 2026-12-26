//! What the screens show about the containers beside their rows, and the restart of what is stuck.

mod support;

use cashpilot_desktop_app::state::AppState;
use cashpilot_desktop_services::DesktopCatalogProvider;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use support::docker::FakeDocker;
use support::*;
use tokio::runtime::Handle;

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
    app.desktop.start(opts, &Handle::current()).unwrap();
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
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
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
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!docker.asked(RESTART));
    docker.let_go(FILTER);
    app.desktop.wait_for_checks().await;
    assert_eq!(docker.times(RESTART), 1);
    let errors = recorded(dir.path(), "gated", "restart_error");
    assert_eq!(errors, [""; 0]);
    app.close().await;
}
