//! What the Secure VM on Linux asks the app.

mod support;

use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::securevm::{LINUX_VM_SLUGS, LINUX_VM_TAKE_OUT_ONLY, LinuxVmRecord};
use cashpilot_desktop_services::DesktopCatalogProvider;
use cashpilot_desktop_start::deploy::Choice;
use cashpilot_desktop_start::vm::VmEarner;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use support::docker::FakeDocker;
use support::*;
use tokio::runtime::Handle;

const RACK: &str = r#"
name: Rack
slug: proxyrack
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
docker:
  image: example/rack:1
  command: "--key ${API_KEY}"
  env:
    - key: API_KEY
      label: API Key
      required: true
      secret: true
    - key: DEVICE
      label: Device
      required: true
      secret: false
      default: "cashpilot-{hostname}"
"#;

fn open(docker: &FakeDocker, dir: &Path) -> Started {
    let mut parts = parts(docker.port, Arc::new(keychain()));
    let gone = RACK
        .replace("Rack", "Gone")
        .replace("proxyrack", "traffmonetizer")
        .replace("status: active", "status: dead");
    let other = RACK
        .replace("Rack", "Other")
        .replace("proxyrack", "honeygain");
    let files = [
        ("rack.yml".into(), RACK.as_bytes()),
        ("gone.yml".into(), gone.as_bytes()),
        ("other.yml".into(), other.as_bytes()),
    ];
    let catalog = cashpilot_catalog::Catalog::load_entries(files, None).unwrap();
    parts.catalog = Arc::new(DesktopCatalogProvider::new(Arc::new(catalog)));
    let app = with_parts(parts);
    app.desktop
        .start(options(dir, false), &Handle::current(), &a_turn())
        .unwrap();
    app
}

/// A provider goes into the VM only after a person read its terms and found no ban: the catalog says
/// which page, on which day, and `allowed`. "Ambiguous" and "refused" keep it out.
#[test]
fn every_earner_of_the_vm_has_terms_that_allow_it() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let catalog = cashpilot_catalog::Catalog::load(&root).unwrap();
    for slug in LINUX_VM_SLUGS {
        let terms = &catalog.get(slug).expect(slug).data()["terms"];
        assert_eq!(terms["vm"], "allowed", "{slug}");
        let url = terms["url"].as_str().unwrap_or_default();
        assert!(url.starts_with("https://"), "{slug} has no link");
        let read = terms["checked"].as_str().unwrap_or_default();
        let day = read.parse::<chrono::NaiveDate>();
        assert!(day.is_ok(), "{slug} has no day");
        assert!(!LINUX_VM_TAKE_OUT_ONLY.contains(slug), "{slug} is in both");
    }
}

fn login(key: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("API_KEY".to_owned(), key.to_owned())])
}

/// Only what can go in and is on offer is listed, and a copy on this computer is found in the
/// records of the app and in Docker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_earners_and_their_copies_on_this_computer_are_known() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path());
    app.in_order().await;
    let earner = |here| VmEarner {
        slug: "proxyrack".to_owned(),
        name: "Rack".to_owned(),
        here,
    };
    assert_eq!(app.desktop.vm_earners(), [earner(false)]);
    assert_eq!(app.desktop.copies_here().await.unwrap(), BTreeSet::new());

    let typed = login(&format!("fixture-{}", 7));
    let deploys = &app.desktop.deploys;
    let done = deploys.deploy("proxyrack", &typed, Choice::default());
    done.await.unwrap();
    assert_eq!(app.desktop.vm_earners(), [earner(true)]);
    let here = BTreeSet::from(["proxyrack".to_owned()]);
    assert_eq!(app.desktop.copies_here().await.unwrap(), here);
    // With Docker off the copy comes back with it, so it still counts.
    docker.set_down(true);
    assert_eq!(app.desktop.copies_here().await.unwrap(), here);
    app.close().await;
}

/// The deploy has the saved login and names of the VM, and never allows to replace a container.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_deploy_for_the_vm_comes_from_what_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path());
    app.in_order().await;
    let deploy = |slug: &str| app.desktop.vm_deploy(slug, "client-1");
    let refused = |slug: &str| deploy(slug).err().unwrap();
    assert_eq!(refused("proxyrack"), say("go.linuxvm.saveSettings", &[]));
    assert_eq!(refused("honeygain"), say("go.linuxvm.notAllowed", &[]));
    assert_eq!(refused("nobody"), say("go.linuxvm.notAllowed", &[]));
    assert_eq!(refused("proxylite"), say("go.linuxvm.termsUnclear", &[]));

    let key = format!("fixture-{}", 7);
    app.save_credentials("proxyrack", &login(&key)).unwrap();
    app.save_credentials("traffmonetizer", &login(&key))
        .unwrap();
    assert!(refused("traffmonetizer").contains("no longer available"));
    let made = deploy("proxyrack").unwrap();
    assert_eq!(made.hide, std::slice::from_ref(&key));
    let body: Value = serde_json::from_slice(&made.body).unwrap();
    assert_eq!(body["image"], "example/rack:1");
    assert_eq!(body["env"]["API_KEY"], key);
    assert_eq!(body["command"], format!("--key {key}"));
    assert_eq!(body["expected_container"], "none");
    assert_eq!(body["replace_existing"], Value::Null);
    let device = body["env"]["DEVICE"].as_str().unwrap();
    assert!(device.starts_with("cashpilot-") && !device.contains('{'));
    app.close().await;
}

/// While the VM is this user's, a deploy on this computer is refused before Docker is changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_earner_of_the_vm_is_not_deployed_on_this_computer() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path());
    app.in_order().await;
    let path = dir.path().join("install.json");
    std::fs::write(&path, r#"{"owner_uid":1000,"phase":"ready"}"#).unwrap();
    app.set_secure_vm_record(LinuxVmRecord { path, uid: 1000 });
    let typed = login(&format!("fixture-{}", 7));
    let deploys = &app.desktop.deploys;
    let refused = deploys.deploy("proxyrack", &typed, Choice::default());
    let refused = refused.await.unwrap_err();
    assert!(refused.contains("Secure VM"), "{refused}");
    assert!(!docker.asked("/containers/create?name=cashpilot-proxyrack"));
    app.close().await;
}
