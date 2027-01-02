//! A service that the user adds from an image: what the window gets about it, and its whole way
//! from the first save to the removal.

mod support;

use cashpilot_desktop_app::state::AppState;
use cashpilot_desktop_earnings::EarningsCatalog;
use cashpilot_desktop_runtime::crypto::{EncryptedColumn, encrypt_column_value};
use cashpilot_desktop_services::lifecycle::RemovalRequest;
use cashpilot_desktop_services::{CustomDefinition, preflight::PreflightReport};
use cashpilot_desktop_start::deploy::Choice;
use serde_json::{Value, json};
use std::path::Path;
use support::docker::FakeDocker;
use support::*;

const ENGINE: &str = "ENGINE-1";
const BOX: &str = "cashpilot-custom-box";

/// What the window's page is checked with, see `wizard_deploy_dom_check.mjs`.
fn known_to_the_page() -> Value {
    let file = include_str!("../../../apps/desktop/frontend/scripts/own_service.json");
    serde_json::from_str(file).unwrap()
}

fn word(what: &str) -> String {
    format!("{what}-{}", "x1".repeat(6))
}

fn definition(name: &str, image: &str) -> CustomDefinition {
    let all = json!({
        "name": name, "image": image, "dataPath": "/data",
        "command": format!("run --as {}", word("command")),
        "env": [
            {"key": "LOGIN", "value": word("secret"), "secret": true},
            {"key": "MODE", "value": word("plain"), "secret": false},
        ],
    });
    serde_json::from_value(all).unwrap()
}

impl Started {
    /// The state of the window, as its command puts it together.
    async fn board(&self) -> AppState {
        let mut state = self.desktop.earnings.get_app_state().await.unwrap();
        self.desktop.fill_dashboard(&mut state).await.unwrap();
        state.services = self.desktop.services.own_services();
        state
    }

    async fn deploy_own(&self, slug: &str) {
        let (deploys, nothing) = (&self.desktop.deploys, Default::default());
        let done = deploys.deploy(slug, &nothing, Choice::default()).await;
        done.unwrap();
    }

    async fn look_before(&self, slug: &str) -> PreflightReport {
        self.desktop.deploys.preflight(slug).await.unwrap()
    }
}

fn row<'a>(state: &'a AppState, slug: &str) -> Option<&'a str> {
    let row = state.deployments.iter().find(|d| d.slug == slug);
    row.map(|d| d.status.as_str())
}

/// Whether the bell has a line about `name`.
fn rings(state: &AppState, name: &str) -> bool {
    state.notifications.iter().any(|n| n.title.contains(name))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_of_the_user_goes_its_whole_way() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    assert_eq!(app.board().await.services, [Value::Null; 0]);

    let deploys = &app.desktop.deploys;
    let mine = definition("Box", "fixture/box:1");
    let slug = deploys.save_custom_service("", &mine).unwrap().slug;
    let state = app.board().await;
    assert_eq!(state.services, [known_to_the_page()]);
    assert_eq!(state.services[0]["slug"], *slug);
    assert_eq!(state.scaling[&slug]["max"], 1, "{:?}", state.scaling);
    assert!(!app.look_before(&slug).await.blocking);

    app.deploy_own(&slug).await;
    let env = docker.envs(BOX).pop().unwrap();
    assert!(env.contains(&format!("LOGIN={}", word("secret"))));
    let state = app.board().await;
    assert_eq!(row(&state, &slug), Some("running"));
    assert_eq!(state.outdated_services, [""; 0]);
    // It has no balance, and that is no fault.
    assert!(!rings(&state, "Box"), "{:?}", state.notifications);
    assert!(state.earnings.is_empty());

    app.desktop.stop_service(&slug).await.unwrap();
    assert_eq!(row(&app.board().await, &slug), Some("exited"));
    app.desktop.start_service(&slug).await.unwrap();
    assert_eq!(row(&app.board().await, &slug), Some("running"));
    assert!(!app.desktop.get_logs(&slug, 5).await.unwrap().is_empty());

    // The window says that another image waits for a new deploy, with the new name.
    let changed = definition("Crate", "fixture/crate:2");
    deploys.save_custom_service(&slug, &changed).unwrap();
    let state = app.board().await;
    assert_eq!(state.services[0]["name"], "Crate");
    assert_eq!(state.services[0]["docker"]["image"], "fixture/crate:2");
    assert_eq!(state.outdated_services, [slug.as_str()]);
    assert!(rings(&state, "Crate"), "{:?}", state.notifications);
    app.deploy_own(&slug).await;
    assert_eq!(app.board().await.outdated_services, [""; 0]);

    assert!(deploys.delete_custom_service(&slug).await.is_err());
    let keep = RemovalRequest::default();
    let gone = app.desktop.remove_service_report(&slug, &keep).await;
    gone.unwrap();
    assert_eq!(app.board().await.services.len(), 1, "it can be deployed");
    deploys.delete_custom_service(&slug).await.unwrap();
    let state = app.board().await;
    assert_eq!(state.services, [Value::Null; 0]);
    let named = app.engines().catalog.entries();
    assert!(named.iter().all(|m| m.slug != slug));
    assert_eq!(app.events.errors(), [""; 0]);
    app.close().await;
}

/// The row of a service as 2.3.0 wrote it, with the fields in the order of its record.
fn write_row(app: &Started, slug: &str, value: &str) {
    app.with_store_and_key_mut(|store, key| {
        let value =
            encrypt_column_value(key, EncryptedColumn::CustomServicesValue, value.as_bytes());
        let value = value.unwrap();
        let sql = "INSERT INTO custom_services (slug, value, deleted, created_at, updated_at)
             VALUES (?1, ?2, 0, '2026-11-02 08:00:00', '2026-11-02 08:00:00')
             ON CONFLICT(slug) DO UPDATE SET value = excluded.value";
        store.connection().execute(sql, [slug, &value]).unwrap();
    })
    .unwrap();
}

fn of_230(name: &str) -> String {
    let (secret, plain) = (word("secret"), word("plain"));
    format!(
        r#"{{"name":"{name}","image":"fixture/box:1","env":[{{"key":"LOGIN","value":"{secret}","secret":true}},{{"key":"MODE","value":"{plain}","secret":false}}],"command":"","dataPath":"/data","memLimit":"512m"}}"#
    )
}

async fn with_rows(docker: &FakeDocker, dir: &Path, rows: &[(&str, String)]) -> Started {
    let first = start(docker, dir, false);
    first.in_order().await;
    for (slug, value) in rows {
        write_row(&first, slug, value);
    }
    first.close().await;
    let app = start(docker, dir, false);
    app.in_order().await;
    app
}

/// One is deployed and one is not, and both can be managed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_services_of_an_earlier_version_can_be_managed() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let runs = json!({"Labels": {"cashpilot.custom": "true"}, "Image": "fixture/box:1"});
    docker.add("cashpilot-custom-old", "custom-old", "running", runs);
    let rows = [("custom-box", of_230("Box")), ("custom-old", of_230("Old"))];
    let app = with_rows(&docker, dir.path(), &rows).await;
    app.desktop.refresh_deployments().await.unwrap();
    let state = app.board().await;
    let old = &state.services[1];
    assert_eq!(state.services[0], known_to_the_page());
    assert_eq!(
        (&old["name"], &old["custom"]),
        (&json!("Old"), &json!(true))
    );
    assert_eq!(row(&state, "custom-old"), Some("running"));
    assert_eq!(row(&state, "custom-box"), None);

    app.desktop.stop_service("custom-old").await.unwrap();
    assert_eq!(row(&app.board().await, "custom-old"), Some("exited"));
    for slug in ["custom-box", "custom-old"] {
        app.deploy_own(slug).await;
        assert_eq!(row(&app.board().await, slug), Some("running"), "{slug}");
    }
    app.close().await;
}

/// One that cannot be read at the start is told once. It is there as soon as it can be read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_that_was_not_loaded_at_the_start_comes_back_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let app = with_rows(&docker, dir.path(), &[("custom-box", "{".to_owned())]).await;
    for _ in 0..3 {
        assert_eq!(app.board().await.services, [Value::Null; 0]);
    }
    let told = app.events.errors();
    let of_it = told.iter().filter(|e| e.contains("custom-box")).count();
    assert_eq!(of_it, 1, "{told:?}");

    write_row(&app, "custom-box", &of_230("Box"));
    assert_eq!(app.board().await.services, [known_to_the_page()]);
    // What was read before stays when the next reading fails, and that is told again.
    write_row(&app, "custom-box", "{");
    assert_eq!(app.board().await.services, [known_to_the_page()]);
    let told = app.events.errors();
    let of_it = told.iter().filter(|e| e.contains("custom-box")).count();
    assert_eq!(of_it, 2, "{told:?}");
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_custom_service_syncs_with_earnings_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let app = start(&docker, dir.path(), false);
    app.in_order().await;

    let saved = app
        .desktop
        .deploys
        .save_custom_service("", &definition("Box", "fixture/box:1"))
        .unwrap();
    let slug = saved.slug;
    let meta = app
        .desktop
        .earnings_catalog
        .get(&slug)
        .expect("saved custom service must be present in earnings catalog");
    assert_eq!(meta.name, "Box");
    assert!(meta.custom);

    // Syncing custom services into earnings_catalog must not open save_credentials for them.
    let secret = word("creds");
    let creds = std::collections::BTreeMap::from([("TOKEN".to_owned(), secret.clone())]);
    let refused = app
        .desktop
        .earnings
        .save_credentials(&slug, &creds)
        .unwrap_err();
    assert!(
        refused.contains(&slug) && !refused.contains(&secret),
        "{refused}"
    );

    app.desktop
        .deploys
        .save_custom_service(&slug, &definition("Crate", "fixture/crate:2"))
        .unwrap();
    assert_eq!(
        app.desktop.earnings_catalog.get(&slug).unwrap().name,
        "Crate"
    );
    app.close().await;

    // After restart, startup hydrates earnings_catalog from custom_services.
    let app = start(&docker, dir.path(), false);
    app.in_order().await;
    let hydrated = app
        .desktop
        .earnings_catalog
        .get(&slug)
        .expect("custom service must hydrate into earnings catalog on startup");
    assert_eq!(hydrated.name, "Crate");
    assert!(hydrated.custom);

    app.desktop
        .deploys
        .delete_custom_service(&slug)
        .await
        .unwrap();
    assert!(
        app.desktop.earnings_catalog.get(&slug).is_none(),
        "deleted custom service must be removed from earnings catalog"
    );

    // Even when reload fails after a soft-delete (e.g. due to a corrupt sibling row),
    // the deleted service must leave earnings_catalog and not return on state refresh.
    let alpha = app
        .desktop
        .deploys
        .save_custom_service("", &definition("Alpha", "fixture/alpha:1"))
        .unwrap()
        .slug;
    let beta = app
        .desktop
        .deploys
        .save_custom_service("", &definition("Beta", "fixture/beta:1"))
        .unwrap()
        .slug;
    assert_eq!(
        app.desktop.earnings_catalog.get(&alpha).unwrap().name,
        "Alpha"
    );
    assert_eq!(
        app.desktop.earnings_catalog.get(&beta).unwrap().name,
        "Beta"
    );

    write_row(&app, &beta, "{");
    assert!(
        app.desktop
            .deploys
            .delete_custom_service(&alpha)
            .await
            .is_err(),
        "reload fails while sibling row is corrupt"
    );
    assert!(
        app.desktop.earnings_catalog.get(&alpha).is_none(),
        "deleted service must be removed from earnings catalog even when reload fails"
    );
    assert_eq!(
        app.desktop.earnings_catalog.get(&beta).unwrap().name,
        "Beta"
    );

    // A subsequent own_services refresh (as state_of runs) must not bring the deleted row back.
    app.desktop.own_services();
    assert!(
        app.desktop.earnings_catalog.get(&alpha).is_none(),
        "state_of refresh must not resurrect a deleted custom service"
    );
    app.close().await;
}
