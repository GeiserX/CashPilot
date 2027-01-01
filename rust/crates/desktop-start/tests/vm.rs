//! What the Secure VM on Linux asks the app.

mod support;

use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::securevm::{
    LINUX_VM_SLUGS, LINUX_VM_TAKE_OUT_ONLY, LinuxVmRecord, SecureVmTerms, linux_vm_terms,
};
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
terms:
  url: "https://rack.example/terms"
  checked: "2026-12-31"
  vm: unstated
  vm_quote: "Any device."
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
    open_with(docker, dir, RACK)
}

fn open_with(docker: &FakeDocker, dir: &Path, rack: &str) -> Started {
    let mut parts = parts(docker.port, Arc::new(keychain()));
    let gone = RACK
        .replace("Rack", "Gone")
        .replace("proxyrack", "packetstream")
        .replace("status: active", "status: dead");
    let other = RACK
        .replace("Rack", "Other")
        .replace("proxyrack", "honeygain");
    let files = [
        ("rack.yml".into(), rack.as_bytes()),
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

/// A provider goes into the VM only after a person read its terms and found a clause that covers it:
/// the catalog says which page, on which day and which clause. A service that left the list has none.
#[test]
fn every_earner_of_the_vm_has_terms_that_let_it_in() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let catalog = cashpilot_catalog::Catalog::load(&root).unwrap();
    for slug in LINUX_VM_SLUGS {
        let service = catalog.get(slug).expect(slug);
        assert!(service.visible(), "{slug} has ended");
        let terms = &service.data()["terms"];
        assert!(linux_vm_terms(slug, terms).is_some(), "{slug}: {terms}");
        let read = terms["checked"].as_str().unwrap_or_default();
        let day = read.parse::<chrono::NaiveDate>();
        assert!(day.is_ok(), "{slug} has no day");
        assert!(!LINUX_VM_TAKE_OUT_ONLY.contains(slug), "{slug} is in both");
    }
    for slug in LINUX_VM_TAKE_OUT_ONLY {
        if let Some(service) = catalog.get(slug) {
            let terms = &service.data()["terms"];
            assert_eq!(linux_vm_terms(slug, terms), None, "{slug}");
        }
    }
}

/// The four rows of the rule. What the terms do not let in is not on offer, and a start of it is
/// refused with the reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_terms_of_the_provider_decide_what_is_on_offer() {
    let quote = "  vm_quote: \"Any device.\"\n";
    let silent = SecureVmTerms {
        slug: "proxyrack".to_owned(),
        quote: "Any device.".to_owned(),
        url: "https://rack.example/terms".to_owned(),
    };
    for (vm, quoted, offer) in [
        ("allowed", true, Some(None)),
        ("unstated", true, Some(Some(silent))),
        ("unstated", false, None),
        ("ambiguous", true, None),
        ("refused", true, None),
        // No quote, no permission.
        ("allowed", false, None),
    ] {
        let mut rack = RACK.replace("vm: unstated", &format!("vm: {vm}"));
        if !quoted {
            rack = rack.replace(quote, "");
        }
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new("ENGINE-1");
        let app = open_with(&docker, dir.path(), &rack);
        app.in_order().await;
        let listed = app.desktop.vm_earners().into_iter().map(|e| e.terms);
        assert_eq!(
            listed.collect::<Vec<_>>(),
            Vec::from_iter(offer.clone()),
            "{vm} {quoted}"
        );
        // Without a saved login the start of one on offer stops at the next question.
        let why = match offer {
            Some(_) => "go.linuxvm.saveSettings",
            None => "go.linuxvm.termsUnclear",
        };
        let refused = app.desktop.vm_deploy("proxyrack", "client-1").err();
        assert_eq!(refused, Some(say(why, &[])), "{vm} {quoted}");
        app.close().await;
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
        terms: Some(SecureVmTerms {
            slug: "proxyrack".to_owned(),
            quote: "Any device.".to_owned(),
            url: "https://rack.example/terms".to_owned(),
        }),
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
    app.save_credentials("packetstream", &login(&key)).unwrap();
    assert!(refused("packetstream").contains("no longer available"));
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
