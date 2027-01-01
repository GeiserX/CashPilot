//! Refresh when Docker is unavailable or cannot run the services.

mod support;

use cashpilot_desktop_start::deploy::Choice;
use support::docker::FakeDocker;
use support::*;

const EARNER: &str = "cashpilot-earner";

/// A fresh install has no containers to refresh. Docker can come online later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_without_docker_or_deployments_still_works() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    docker.set_down(true);
    for _ in 0..2 {
        assert!(app.desktop.refresh_deployments().await.unwrap().is_empty());
        let state = app.desktop.earnings.get_app_state().await.unwrap();
        assert!(!state.runtime.available);
        assert!(state.deployments.is_empty());
    }
    docker.set_down(false);
    // A working engine that refuses just the list still needs attention.
    docker.refuse("/containers/json");
    assert!(app.desktop.refresh_deployments().await.is_err());
    docker.refuse_nothing();
    docker.add(EARNER, "earner", "running", serde_json::json!({}));
    let rows = app.desktop.refresh_deployments().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].slug, "earner");

    // A container now needs Docker. Report the same explanation as the dashboard.
    docker.set_down(true);
    let state = app.desktop.earnings.get_app_state().await.unwrap();
    let error = app.desktop.refresh_deployments().await.unwrap_err();
    assert!(!error.is_empty());
    assert_eq!(error, state.runtime.message);
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_remembers_a_container_docker_listed_without_a_stored_row() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    docker.add(EARNER, "earner", "running", serde_json::json!({}));
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    // A usage reading proves the combined list has seen this container.
    until("the first Docker reading", || {
        cashpilot_desktop_usage::get_usage(&app, 7, EARNER)
            .unwrap()
            .container
            == EARNER
    })
    .await;
    docker.set_down(true);
    let store = db(dir.path());
    assert_eq!(
        store
            .execute("DELETE FROM deployments WHERE slug = 'earner'", [])
            .unwrap(),
        1
    );
    let state = app.desktop.earnings.get_app_state().await.unwrap();
    assert!(state.deployments.is_empty());
    assert!(!state.runtime.available && !state.runtime.message.is_empty());
    assert_eq!(
        app.desktop.refresh_deployments().await.unwrap_err(),
        state.runtime.message
    );
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_needs_docker_for_a_proxied_copy_without_a_deployment() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    docker.set_down(true);
    let store = db(dir.path());
    store
        .execute_batch(
            "INSERT INTO proxies(id, value, state, created_at, updated_at)
         VALUES(1, 'x', '{}', datetime('now'), datetime('now'));
         INSERT INTO proxied_copies(proxy_id, slug, created_at)
         VALUES(1, 'earner', datetime('now'));",
        )
        .unwrap();
    let status = app.desktop.app.runtime_status().await;
    assert!(!status.available && !status.message.is_empty());
    assert_eq!(
        app.desktop.refresh_deployments().await.unwrap_err(),
        status.message
    );
    assert_eq!(store.execute("DELETE FROM proxied_copies", []).unwrap(), 1);
    assert!(app.desktop.refresh_deployments().await.unwrap().is_empty());
    app.close().await;
}

/// It is not ready for the window, the deploy and the look before it, and nothing that was
/// deployed is given up. After the switch back all is as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_containers_are_no_docker_that_is_ready() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    let deploy = async |slug| {
        let deploys = &app.desktop.deploys;
        deploys
            .deploy(slug, &Default::default(), Choice::default())
            .await
    };
    deploy("earner").await.unwrap();

    docker.set_windows(true);
    let from = docker.requests().len();
    let state = app.desktop.earnings.get_app_state().await.unwrap();
    let runtime = &state.runtime;
    assert!(!runtime.available);
    assert_eq!(runtime.reason, "windows-containers");
    assert!(runtime.message.contains("Switch to Linux containers"));
    let bell = state.notifications.iter().find(|n| n.runtime).unwrap();
    assert_eq!(bell.message, runtime.message);
    let before = app.desktop.deploys.preflight("other").await.unwrap();
    assert!(before.blocking, "{before:?}");
    let refused = deploy("other").await.unwrap_err();
    assert!(refused.starts_with("Docker is not ready"), "{refused}");
    assert!(refused.ends_with("Nothing was deployed."), "{refused}");
    app.desktop.refresh_deployments().await.unwrap();
    assert_eq!(docker.changes(from), [""; 0]);
    assert!(docker.status(EARNER).is_some());

    docker.set_windows(false);
    app.desktop.refresh_deployments().await.unwrap();
    let state = app.desktop.earnings.get_app_state().await.unwrap();
    assert!(state.runtime.available);
    assert_eq!(state.runtime.reason, "running");
    let rows: Vec<_> = state.deployments.iter().map(|d| &*d.slug).collect();
    assert_eq!(rows, ["earner"]);
    deploy("other").await.unwrap();
    app.close().await;
}

/// One that takes the connection and never answers is not one that is not there: what is deployed
/// stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_docker_that_does_not_answer_is_not_one_that_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    let deploys = &app.desktop.deploys;
    let form = Default::default();
    let done = deploys.deploy("earner", &form, Choice::default());
    done.await.unwrap();
    docker.set_down(true);
    let state = app.desktop.earnings.get_app_state().await.unwrap();
    assert!(!state.runtime.available);
    assert_eq!(state.runtime.reason, "unreachable");
    assert!(app.desktop.refresh_deployments().await.is_err());
    let state = app.desktop.earnings.get_app_state().await.unwrap();
    let rows: Vec<_> = state
        .deployments
        .iter()
        .map(|d| (&*d.slug, &*d.status))
        .collect();
    assert_eq!(rows, [("earner", "running")]);
    docker.set_down(false);
    app.close().await;
}
