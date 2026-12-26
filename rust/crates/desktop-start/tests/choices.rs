//! What the user decides about a service without a deploy.

mod support;

use cashpilot_desktop_services::{CustomDefinition, CustomEnv, DesktopCatalogProvider};
use std::path::Path;
use std::sync::Arc;
use support::docker::FakeDocker;
use support::*;
use tokio::runtime::Handle;

const EARNER: &str = r#"
name: Earner
slug: earner
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
docker:
  image: example/earner:1
"#;

/// Its image for ARM has a name of its own.
const ONLY: &str = r#"
name: Only
slug: only
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
docker:
  image: example/only:1
  image_by_arch:
    arm64: example/only:arm
"#;

/// An app that runs without Docker.
fn app_yml(slug: &str, category: &str, collector: &str, platforms: &str) -> String {
    format!(
        "name: App {slug}\nslug: {slug}\ncategory: {category}\nstatus: active\n\
         description: An app\nshort_description: An app\nplatforms: {platforms}\n\
         collector:\n  type: {collector}\ndocker:\n  image: \"\"\n"
    )
}

async fn open(docker: &FakeDocker, dir: &Path) -> Started {
    let mut parts = parts(docker.port, Arc::new(keychain()));
    let all = [
        ("earner.yml", EARNER.to_owned()),
        ("only.yml", ONLY.to_owned()),
        ("own.yml", app_yml("own", "bandwidth", "api", "[windows]")),
        // The user runs it, whatever image the entry names.
        (
            "two.yml",
            app_yml("two", "bandwidth", "api", "[macos]")
                .replace("image: \"\"", "image: example/two:1\nmanual_only: true"),
        ),
        (
            "phone.yml",
            app_yml("phone", "bandwidth", "api", "[android]"),
        ),
        ("rig.yml", app_yml("rig", "mining", "manual", "[windows]")),
    ];
    let files = all.iter().map(|(name, yml)| (name.into(), yml.as_bytes()));
    let catalog = cashpilot_catalog::Catalog::load_entries(files, None).unwrap();
    let wrong = catalog.diagnostics();
    assert!(wrong.is_empty(), "{wrong:?}");
    parts.catalog = Arc::new(DesktopCatalogProvider::new(Arc::new(catalog)));
    let app = with_parts(parts);
    app.desktop
        .start(options(dir, false), &Handle::current(), &a_turn())
        .unwrap();
    app.in_order().await;
    app.events.0.lock().unwrap().clear();
    app
}

/// The notices as the window reads them, with the texts that were accepted.
fn accepted(app: &Started) -> Vec<(String, String)> {
    let view = app.get_settings_state().unwrap().config.session_consent;
    let all = view.into_iter().map(|(slug, c)| (slug, c.text_version));
    all.collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_accepted_notice_is_in_the_window_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path()).await;
    let deploys = &app.desktop.deploys;
    deploys.accept_risk("own", "v1").unwrap();
    let all = deploys.accept_risk("two", "v2").unwrap();
    assert_eq!(all.len(), 2);
    let both = [("own", "v1"), ("two", "v2")].map(|(s, v)| (s.to_owned(), v.to_owned()));
    assert_eq!(accepted(&app), both);
    app.close().await;

    let app = open(&docker, dir.path()).await;
    assert_eq!(accepted(&app), both);
    let left = app.desktop.deploys.revoke_risk("own").unwrap();
    assert_eq!(left.into_keys().collect::<Vec<_>>(), ["two"]);
    assert_eq!(accepted(&app), both[1..]);
    app.close().await;
}

/// The notice is about sharing bandwidth from an app on a computer, and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_notice_that_is_about_something_else_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path()).await;
    for (slug, why) in [
        ("earner", "Earner runs in a container"),
        ("rig", "This disclosure applies to bandwidth sharing."),
        ("phone", "App phone runs only on a phone"),
        ("nobody", "unknown service: nobody"),
    ] {
        let refused = app.desktop.deploys.accept_risk(slug, "v1").unwrap_err();
        assert!(refused.starts_with(why), "{slug}: {refused}");
    }
    assert_eq!(accepted(&app), []);
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_window_hears_of_a_service_of_the_user_and_never_gets_its_secret() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path()).await;
    let deploys = &app.desktop.deploys;
    let secret = format!("s1-{}", "q7".repeat(9));
    let mut mine = CustomDefinition {
        name: "Mine".to_owned(),
        image: "example/mine:1".to_owned(),
        env: vec![CustomEnv {
            key: "LOGIN".to_owned(),
            value: secret.clone(),
            secret: true,
        }],
        ..CustomDefinition::default()
    };
    let saved = deploys.save_custom_service("", &mine).unwrap();
    assert!(app.events.changed(), "the window did not hear of it");
    let shown = format!("{saved:?} {:?}", app.desktop.services.list_services());
    assert!(shown.contains(&saved.slug) && !shown.contains(&secret));
    assert!(saved.env[0].is_set);

    // The window sends an empty one back, which keeps it.
    mine.env[0].value.clear();
    mine.name = "Mine too".to_owned();
    let again = deploys.save_custom_service(&saved.slug, &mine).unwrap();
    assert_eq!((&again.slug, again.env[0].is_set), (&saved.slug, true));

    // A definition that is refused is no change.
    app.events.0.lock().unwrap().clear();
    mine.name.clear();
    assert!(deploys.save_custom_service(&saved.slug, &mine).is_err());
    docker.add(
        "cashpilot-custom-mine",
        &saved.slug,
        "running",
        serde_json::json!({}),
    );
    assert!(deploys.delete_custom_service(&saved.slug).await.is_err());
    assert!(!app.events.changed());
    docker.set_down(true);
    let unknown = deploys.delete_custom_service(&saved.slug).await;
    assert!(unknown.is_err(), "nobody knows whether it runs");
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_window_hears_of_a_service_that_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path()).await;
    let deploys = &app.desktop.deploys;
    let mine = CustomDefinition {
        name: "Mine".to_owned(),
        image: "example/mine:1".to_owned(),
        ..CustomDefinition::default()
    };
    let slug = deploys.save_custom_service("", &mine).unwrap().slug;
    app.events.0.lock().unwrap().clear();
    deploys.delete_custom_service(&slug).await.unwrap();
    assert!(app.events.changed(), "the window did not hear of it");
    assert_eq!(app.desktop.services.list_custom_services().unwrap(), []);
    app.close().await;
}

/// The file is for the computer that the user chose, and a service that nobody knows ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_compose_file_has_the_services_that_the_user_chose() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path()).await;
    let file = |slugs: &[&str], arch: &'static str| {
        let slugs: Vec<String> = slugs.iter().map(|s| (*s).to_owned()).collect();
        let deploys = Arc::clone(&app.desktop.deploys);
        async move { deploys.compose_file(&slugs, arch).await }
    };
    let made = file(&["earner"], "").await.unwrap();
    assert!(made.contains("example/earner:1"), "{made}");
    assert!(!made.contains("cashpilot-only"));
    let arm = file(&["earner", "only"], "arm64").await.unwrap();
    assert!(arm.contains("example/only:arm"), "{arm}");
    let intel = file(&["only"], "amd64").await.unwrap();
    assert!(intel.contains("example/only:1"), "{intel}");
    // An app without a container, and one that is not in the catalog.
    for slugs in [&["earner", "own"][..], &["earner", "nobody"]] {
        assert!(file(slugs, "").await.is_err(), "{slugs:?}");
    }
    // Nothing of them is made, looked at or pulled. The start checks the LAN fence meanwhile, and
    // each check writes to Docker.
    for name in ["cashpilot-earner", "cashpilot-only", "example"] {
        assert!(!docker.asked(name), "{name}: {:#?}", docker.requests());
    }
    app.close().await;
}
