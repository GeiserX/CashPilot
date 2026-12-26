//! What the user reads when something is refused is in the language of the app. This is a program
//! of its own, because the language counts for the whole program.

use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::i18n::{messages_for, set_current, t};
use cashpilot_desktop_app::*;
use cashpilot_desktop_services::catalog_ops::{
    CustomDefinition, CustomEnv, custom_image_warnings, validate_custom,
};
use cashpilot_desktop_services::compose::{ComposeOptions, generate_compose};
use cashpilot_desktop_services::lifecycle::{DeployOptions, delete_deployment_record};
use cashpilot_desktop_services::{ServiceManager, ServiceRecord};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

const LANGUAGE: &str = "es";
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The program speaks the language while a test holds this. An app that starts sets the language
/// of the whole program to that of its settings, which another test would read.
struct Spoken(#[allow(dead_code)] MutexGuard<'static, ()>);

fn speak() -> Spoken {
    let turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    set_current(LANGUAGE);
    Spoken(turn)
}

/// `got` is the text `key` in the language, and not the English one.
#[track_caller]
fn is(got: &str, key: &str, args: &[(&str, &str)]) {
    let spanish = messages_for(LANGUAGE).unwrap();
    assert!(spanish.contains_key(key), "{key} is not translated");
    assert_eq!(got, t(LANGUAGE, key, args));
    assert_ne!(got, t("en", key, args), "{key}");
}

fn mine() -> CustomDefinition {
    CustomDefinition {
        name: "Mine".to_owned(),
        image: "example/mine:1".to_owned(),
        ..CustomDefinition::default()
    }
}

fn refused(change: impl FnOnce(&mut CustomDefinition)) -> String {
    let mut definition = mine();
    change(&mut definition);
    validate_custom(&definition, None).unwrap_err()
}

fn env(key: &str, value: &str) -> CustomEnv {
    CustomEnv {
        key: key.to_owned(),
        value: value.to_owned(),
        secret: false,
    }
}

#[test]
fn a_wrong_definition_is_refused_in_the_language_of_the_user() {
    let _spoken = speak();
    let custom = |got: &str, key: &str, args: &[(&str, &str)]| {
        is(got, &format!("go.services.custom.{key}"), args);
    };
    custom(&refused(|d| d.name.clear()), "name", &[("max", "60")]);
    let long = refused(|d| d.command = "x".repeat(1025));
    custom(&long, "command", &[("max", "1024")]);
    let path = refused(|d| d.data_path = "/data/../etc".to_owned());
    custom(
        &path,
        "dataPath",
        &[("example", "/data"), ("parent", "'..'")],
    );
    let many = refused(|d| d.env = (0..51).map(|n| env(&format!("A{n}"), "")).collect());
    custom(&many, "envMax", &[("max", "50")]);
    let name = refused(|d| d.env = vec![env("1A", "")]);
    custom(&name, "envName", &[("max", "128")]);
    let gpu = refused(|d| d.env = vec![env("NVIDIA_X", "")]);
    custom(
        &gpu,
        "envGPU",
        &[("prefix", "NVIDIA_"), ("key", "NVIDIA_X")],
    );
    let twice = refused(|d| d.env = vec![env("A", "1"), env("A", "2")]);
    custom(&twice, "envTwice", &[("key", "A")]);
    let value = refused(|d| d.env = vec![env("A", "\0")]);
    custom(&value, "envValue", &[("key", "A")]);
    for limit in ["512", "m", "+64m", "1.5g", "big", "6é"] {
        let format = refused(|d| d.mem_limit = limit.to_owned());
        custom(&format, "memFormat", &[("small", "512m"), ("large", "2g")]);
    }
    for limit in ["31m", "17g", "99999999999999999999999m"] {
        let range = refused(|d| d.mem_limit = limit.to_owned());
        custom(&range, "memRange", &[("min", "32m"), ("max", "16g")]);
    }
    custom(&custom_image_warnings("example/mine")[0], "unpinned", &[]);
}

struct App {
    spoken: Spoken,
    dir: tempfile::TempDir,
    app: Arc<DesktopApp>,
    runtime: Arc<FakeContainerRuntime>,
    services: ServiceManager,
}

fn app() -> App {
    let spoken = speak();
    let dir = tempfile::tempdir().unwrap();
    let files = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let runtime = Arc::new(FakeContainerRuntime::default());
    let engines = Engines {
        runtime: runtime.clone(),
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain: Arc::new(FakeKeychain::default()),
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: Arc::new(FakePairingEnroller::default()),
        catalog: Arc::new(FakeCatalogProvider::default()),
        scheduler: Arc::new(FakeSchedulerProvider::default()),
        upstream: Arc::new(FakeUpstreamProvider::default()),
    };
    let app = Arc::new(DesktopApp::new(
        engines,
        Arc::new(RecordingEventSink::new()),
    ));
    let options = StartupOptions::new(dir.path().join("app"));
    app.startup(options).unwrap();
    let catalog = Arc::new(Catalog::load(&files).unwrap());
    let services = ServiceManager::new(Arc::clone(&app), catalog);
    app.set_language(LANGUAGE, &[]).unwrap();
    App {
        spoken,
        dir,
        app,
        runtime,
        services,
    }
}

#[tokio::test]
async fn a_service_of_the_user_is_kept_in_the_language_of_the_user() {
    let App {
        spoken: _spoken,
        dir: _dir,
        app,
        runtime,
        services,
    } = app();
    let custom = |got: &str, key: &str, args: &[(&str, &str)]| {
        is(got, &format!("go.services.custom.{key}"), args);
    };
    let nobody = [("slug", "custom-nobody")];
    let e = services.save_custom_service("custom-nobody", &mine());
    custom(&e.unwrap_err(), "unknown", &nobody);
    let e = services.delete_custom_service("custom-nobody").await;
    custom(&e.unwrap_err(), "unknown", &nobody);
    let known = [("slug", "honeygain")];
    let e = services.save_custom_service("honeygain", &mine());
    custom(&e.unwrap_err(), "notCustom", &known);
    let e = services.delete_custom_service("honeygain").await;
    custom(&e.unwrap_err(), "notCustom", &known);

    let slug = services.save_custom_service("", &mine()).unwrap().slug;
    let delete = async || services.delete_custom_service(&slug).await.unwrap_err();
    {
        let _held = app.slug_locker().try_lock(slug.clone()).unwrap();
        custom(&delete().await, "deploying", &[]);
    }
    let options = DeployOptions::default();
    let nothing = BTreeMap::new();
    let deployed = services.deploy(&slug, &nothing, options);
    deployed.await.unwrap_or_else(|e| panic!("{}", e.message));
    custom(&delete().await, "stillDeployed", &[]);
    delete_deployment_record(&app, &slug).unwrap();
    custom(&delete().await, "containerExists", &[]);
    runtime.set_failure(Some(ContainerError::Failed("no answer".to_owned())));
    let e = delete().await;
    let (what, why) = e.split_once(": ").unwrap();
    custom(what, "cannotTell", &[]);
    assert!(why.contains("no answer"), "{why}");
}

#[tokio::test]
async fn an_export_is_refused_in_the_language_of_the_user() {
    let App {
        spoken: _spoken,
        dir: _dir,
        services,
        ..
    } = app();
    let nobody = [("slug", "nobody")];
    let e = services.get_service("nobody").unwrap_err();
    is(&e, "go.services.unknownService", &nobody);
    let all = ["nobody".to_owned()];
    let e = services.export_compose(&all, "amd64", None);
    is(&e.await.unwrap_err(), "go.compose.unknownService", &nobody);

    let export = |all: &[ServiceRecord]| {
        let options = ComposeOptions {
            arch: "amd64".to_owned(),
            hostname: "here".to_owned(),
        };
        generate_compose(all, &options, |_| Ok(Vec::new())).unwrap_err()
    };
    is(&export(&[]), "go.compose.chooseOne", &[]);
    let one = services.get_service("honeygain").unwrap();
    let name = [("name", one.name.as_str())];
    let refused = |change: &dyn Fn(&mut ServiceRecord)| {
        let mut service = one.clone();
        change(&mut service);
        export(&[service])
    };
    let retired = refused(&|s| s.status = "dead".to_owned());
    let why = [name[0], ("status", "dead")];
    is(&retired, "go.compose.retired", &why);
    let gated = refused(&|s| s.docker.fence_gated = true);
    is(&gated, "go.compose.fenceGated", &name);
    let ports = services.get_service("mysterium").unwrap().docker;
    let ports = refused(&|s| {
        s.docker.ui_port = ports.ui_port.clone();
        s.docker.udp_port_range = ports.udp_port_range.clone();
    });
    is(&ports, "go.compose.settingsPorts", &name);
    let own = refused(&|s| s.custom = true);
    is(&own, "go.compose.custom", &name);
}
