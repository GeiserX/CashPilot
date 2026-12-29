//! What is wrong in the form of a deploy, in the language of the user. The language is one for the
//! whole process, so this test is alone in its program.

mod support;

use cashpilot_desktop_app::i18n::set_current;
use cashpilot_desktop_services::DesktopCatalogProvider;
use cashpilot_desktop_start::deploy::Choice;
use std::collections::BTreeMap;
use std::sync::Arc;
use support::docker::FakeDocker;
use support::*;
use tokio::runtime::Handle;

const NODE: &str = r#"
name: Node
slug: node
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
docker:
  image: example/node:1
  env:
    - key: EMAIL
      label: Account email
      required: true
      secret: false
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_form_is_explained_in_the_language_of_the_user() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let mut parts = parts(docker.port, Arc::new(keychain()));
    let files = [("node.yml".into(), NODE.as_bytes())];
    let catalog = cashpilot_catalog::Catalog::load_entries(files, None).unwrap();
    parts.catalog = Arc::new(DesktopCatalogProvider::new(Arc::new(catalog)));
    let app = with_parts(parts);
    app.desktop
        .start(options(dir.path(), false), &Handle::current(), &a_turn())
        .unwrap();
    app.in_order().await;
    app.events.0.lock().unwrap().clear();

    set_current("de");
    let deploys = &app.desktop.deploys;
    let nothing = BTreeMap::new();
    let empty = deploys.deploy("node", &nothing, Choice::default());
    let empty = empty.await.unwrap_err();
    assert_eq!(empty, "Pflichtfeld fehlt: Account email");
    let typed = BTreeMap::from([("EMAIL".to_owned(), "a@example.com".to_owned())]);
    let choice = Choice {
        image: Some("Not An Image".to_owned()),
        ..Choice::default()
    };
    let image = deploys.deploy("node", &typed, choice).await.unwrap_err();
    assert!(image.contains("keine gültige Image-Referenz"), "{image}");
    assert_eq!(app.events.errors(), [empty, image]);
    set_current("en");
    app.close().await;
}
