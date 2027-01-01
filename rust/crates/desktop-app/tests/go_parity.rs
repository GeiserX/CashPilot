//! Go-parity tests for all 13 B19a rows (L01–L03, L08–L12, E01, E14, D12, D15, K06)
//! and the five Wave 0 engine traits/fakes, asserting exact CashPilot-Desktop `9aeb83bc`
//! behavior, i18n strings, JSON shapes, and edge cases.

use cashpilot_desktop_app::{
    AppEvent, CatalogEntryMeta, CatalogProvider, ContainerError, ContainerRuntime,
    DEFAULT_LOG_CAP_BYTES, DeploySpec, DesktopApp, DeviceLinkMeta, DirectStart, ERR_STILL_STARTING,
    Engines, FakeCatalogProvider, FakeContainerRuntime, FakeFirewall, FakeKeychain, FakeLanFence,
    FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar, FakeUpstreamProvider,
    FenceStatus, Firewall, FirewallError, FirewallRuleSpec, HeldSlug, IP_QUALITY_LISTS,
    JoinRequest, JoinResult, Keychain, KeychainError, LanFence, MountSpec, PairingEnroller,
    RecordingEventSink, ReminderItem, RemoveOptions, RotatingLogWriter, RuntimeStatus,
    SchedulerProvider, ServiceDefinition, ServiceRegistrar, ServiceScope, ServiceTrigger,
    SlugLocker, StartupOptions, StopNote, UnavailableContainerRuntime, UnavailableLanFence,
    UpstreamProvider, decode_credentials_blob, decrypt_field, encode_credentials_blob, fit_window,
    get_credentials, image_outdated, logical_pixels, open_gate, read_log_tail, save_credentials,
    save_credentials_keeping, shipped_languages,
};
use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey};
use cashpilot_desktop_runtime::keychain::{ACCOUNT_MASTER_KEY, KEYRING_SERVICE, Secret};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn derived_master_key(label: &str) -> MasterKey {
    let digest = Sha256::digest(label.as_bytes());
    MasterKey::from_bytes(&digest).expect("32-byte sha256")
}

fn catalog_meta(
    slug: &str,
    name: &str,
    image: &str,
    collector_type: &str,
    required_credential_keys: Vec<&str>,
    device_link: Option<DeviceLinkMeta>,
) -> CatalogEntryMeta {
    let mut m = CatalogEntryMeta::default();
    m.slug = slug.to_owned();
    m.name = name.to_owned();
    m.image = image.to_owned();
    m.collector_type = collector_type.to_owned();
    m.required_credential_keys = required_credential_keys
        .into_iter()
        .map(str::to_owned)
        .collect();
    m.device_link = device_link;
    m
}

fn deploy_spec(slug: &str, image: &str, instance: u32) -> DeploySpec {
    let mut s = DeploySpec::default();
    s.slug = slug.to_owned();
    s.image = image.to_owned();
    s.instance = instance;
    s
}

struct FakeEngines {
    engines: Engines,
    runtime: Arc<FakeContainerRuntime>,
    lan_fence: Arc<FakeLanFence>,
    keychain: Arc<FakeKeychain>,
    registrar: Arc<FakeServiceRegistrar>,
    firewall: Arc<FakeFirewall>,
    pairing: Arc<FakePairingEnroller>,
    catalog: Arc<FakeCatalogProvider>,
    scheduler: Arc<FakeSchedulerProvider>,
    upstream: Arc<FakeUpstreamProvider>,
}

fn make_engines() -> FakeEngines {
    let runtime = Arc::new(FakeContainerRuntime::default());
    let lan_fence = Arc::new(FakeLanFence::default());
    let keychain = Arc::new(FakeKeychain::default());
    let registrar = Arc::new(FakeServiceRegistrar::default());
    let firewall = Arc::new(FakeFirewall::default());
    let pairing = Arc::new(FakePairingEnroller::default());
    let catalog = Arc::new(FakeCatalogProvider::default());
    let scheduler = Arc::new(FakeSchedulerProvider::default());
    let upstream = Arc::new(FakeUpstreamProvider::default());
    let engines = Engines {
        runtime: Arc::clone(&runtime) as Arc<dyn ContainerRuntime>,
        lan_fence: Arc::clone(&lan_fence) as Arc<dyn LanFence>,
        keychain: Arc::clone(&keychain) as Arc<dyn Keychain>,
        registrar: Arc::clone(&registrar) as Arc<dyn ServiceRegistrar>,
        firewall: Arc::clone(&firewall) as Arc<dyn Firewall>,
        pairing: Arc::clone(&pairing) as Arc<dyn PairingEnroller>,
        catalog: Arc::clone(&catalog) as Arc<dyn CatalogProvider>,
        scheduler: Arc::clone(&scheduler) as Arc<dyn SchedulerProvider>,
        upstream: Arc::clone(&upstream) as Arc<dyn UpstreamProvider>,
    };
    FakeEngines {
        engines,
        runtime,
        lan_fence,
        keychain,
        registrar,
        firewall,
        pairing,
        catalog,
        scheduler,
        upstream,
    }
}

/// Start options for a folder that this version already works with: it has an identity.
fn start_current(dir: impl AsRef<std::path::Path>) -> StartupOptions {
    cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(dir.as_ref(), None).unwrap();
    StartupOptions::new(dir.as_ref())
}

fn started_app(dir: &TempDir) -> (DesktopApp, Arc<RecordingEventSink>) {
    let fe = make_engines();
    let events = Arc::new(RecordingEventSink::new());
    let app = DesktopApp::new(fe.engines, Arc::clone(&events) as Arc<_>);
    let mut opts = StartupOptions::new(dir.path());
    opts.os_locales = vec!["en-US".to_owned()];
    app.startup(opts).expect("startup succeeds");
    (app, events)
}

#[tokio::test]
async fn l01_startup_opens_store_config_logs_and_master_key_scope_is_store() {
    let dir = TempDir::new().unwrap();
    let engines = make_engines().engines;
    let events = Arc::new(RecordingEventSink::new());
    let app = DesktopApp::new(engines, Arc::clone(&events) as Arc<_>);

    assert_eq!(app.ready().unwrap_err(), ERR_STILL_STARTING);

    let mut opts = StartupOptions::new(dir.path());
    opts.hostname = "l01-host".to_owned();
    opts.env
        .insert("CASHPILOT_PROXIED_ONLY".to_owned(), "true".to_owned());
    opts.env
        .insert("CASHPILOT_EARNER_SECRETS".to_owned(), "file".to_owned());
    app.startup(opts).expect("startup succeeds");

    assert!(app.ready().is_ok());
    assert!(dir.path().join("config.json").is_file());
    assert!(
        dir.path()
            .join("data")
            .join("cashpilot-desktop.db")
            .is_file()
    );
    let desktop_log = dir.path().join("logs").join("desktop.log");
    assert!(desktop_log.is_file());
    let log_text = std::fs::read_to_string(&desktop_log).unwrap();
    assert!(log_text.contains("startup: ready"));

    let state = app.get_app_state().await.unwrap();
    assert_eq!(state.config.proxied_only, Some(true));
    assert_eq!(state.config.earner_secrets.as_deref(), Some("file"));
    let refused = app.secret_files().unwrap_err();
    assert!(refused.contains("Not available"), "{refused}");
    assert_eq!(state.hostname, "l01-host");
    assert!(events.events().is_empty());

    // Master-key failure during startup must report scope "store" (matching Go store.Open).
    let dir2 = TempDir::new().unwrap();
    let fe2 = make_engines();
    let (engines2, keychain2) = (fe2.engines, fe2.keychain);
    keychain2.set_get_error(Some(KeychainError::LockedOrDenied("locked".to_owned())));
    let events2 = Arc::new(RecordingEventSink::new());
    let app2 = DesktopApp::new(engines2, Arc::clone(&events2) as Arc<_>);
    let err = app2.startup(StartupOptions::new(dir2.path())).unwrap_err();
    assert!(
        err.starts_with("store: "),
        "expected scope store, got {err}"
    );
    assert!(events2.events().iter().any(|e| matches!(
        e,
        AppEvent::Error { scope, .. } if scope == "store"
    )));
}

/// A setting from the environment goes into config.json only when the folder is new. With
/// data of an earlier version, or a setting that is not saved yet, the takeover copies the
/// folder first; until then the app writes no byte into the data.
#[test]
fn startup_saves_no_carried_setting_before_the_takeover_has_decided() {
    let carried = |dir: &TempDir, name: &str, value: &str| {
        let mut opts = StartupOptions::new(dir.path());
        opts.env.insert(name.to_owned(), value.to_owned());
        let events = Arc::new(RecordingEventSink::new());
        DesktopApp::new(make_engines().engines, events as Arc<_>).startup(opts)
    };
    let old = TempDir::new().unwrap();
    let config = old.path().join("config.json");
    std::fs::write(&config, r#"{"deviceName":"mine"}"#).unwrap();
    let err = carried(&old, "CASHPILOT_PIDS_LIMIT", "77").unwrap_err();
    assert!(err.contains("Open CashPilotClub again"), "{err}");
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        r#"{"deviceName":"mine"}"#
    );
    assert!(!old.path().join("data").exists());
    assert!(!old.path().join(".client_id").exists());

    // The same start fills a new folder, and a later one with another setting waits.
    let new = TempDir::new().unwrap();
    carried(&new, "CASHPILOT_PIDS_LIMIT", "77").unwrap();
    let config = new.path().join("config.json");
    let saved = std::fs::read_to_string(&config).unwrap();
    assert!(saved.contains("77"), "{saved}");
    carried(&new, "CASHPILOT_PIDS_LIMIT", "77").unwrap();
    carried(&new, "CASHPILOT_PROXIED_ONLY", "true").unwrap_err();
    assert_eq!(std::fs::read_to_string(&config).unwrap(), saved);
}

#[test]
fn l02_dom_ready_fits_window_and_uses_real_go_tray_labels() {
    let (fit_small, changed_small) = fit_window(1024, 728);
    assert!(changed_small);
    assert_eq!((fit_small.w, fit_small.h), (1024, 728));
    assert_eq!((fit_small.min_w, fit_small.min_h), (900, 640));

    let (fit_tiny, changed_tiny) = fit_window(800, 600);
    assert!(changed_tiny);
    assert_eq!((fit_tiny.w, fit_tiny.h), (800, 600));
    assert_eq!((fit_tiny.min_w, fit_tiny.min_h), (800, 600));

    let (fit_large, changed_large) = fit_window(1920, 1080);
    assert!(!changed_large);
    assert_eq!((fit_large.w, fit_large.h), (1200, 800));

    let (fit_zero, changed_zero) = fit_window(0, 0);
    assert!(!changed_zero);
    assert_eq!((fit_zero.w, fit_zero.h), (1200, 800));

    assert_eq!(logical_pixels(1080, 144), 720);
    assert_eq!(logical_pixels(800, 0), 800);

    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    app.set_language("es", &[]).unwrap();
    let plan = app.dom_ready(Some((1024, 728)));
    assert!(plan.resize_needed);
    assert!(plan.show);
    assert!(plan.position_primary);
    // Exact Go & tray.rs Spanish labels:
    assert_eq!(plan.tray_show_label, "Mostrar CashPilotClub Desktop");
    assert_eq!(plan.tray_quit_label, "Salir de CashPilotClub Desktop");
}

/// The log names the Secure VM of an earlier version once per start, and only if it is there.
#[test]
fn startup_logs_the_secure_vm_of_an_earlier_version() {
    use cashpilot_desktop_runtime::handover::old_vm::VmHost;
    /// A computer with or without such a VM, whatever the test computer has.
    struct Vm(bool);
    impl VmHost for Vm {
        fn folder_exists(&self, _: &str) -> Result<bool, String> {
            Ok(self.0)
        }
        fn task_exists(&self, _: &str) -> Result<bool, String> {
            Ok(self.0)
        }
        fn is_file(&self, _: &str) -> Result<bool, String> {
            Ok(self.0)
        }
        fn task_program(&self, _: &str) -> Result<Option<String>, String> {
            let program = r"C:\ProgramData\CashPilot\guard\CashPilot-guard.exe";
            Ok(self.0.then(|| program.to_owned()))
        }
    }
    for with_vm in [true, false] {
        let dir = TempDir::new().unwrap();
        let app = DesktopApp::new(
            make_engines().engines,
            Arc::new(RecordingEventSink::new()) as Arc<_>,
        );
        let mut opts = StartupOptions::new(dir.path());
        opts.other_accounts = |_| None;
        opts.vm_host = if with_vm { &Vm(true) } else { &Vm(false) };
        if with_vm {
            opts.other_accounts = |folder| Some(format!("another account, {}", folder.display()));
        }
        app.startup(opts).unwrap();
        let log = std::fs::read_to_string(dir.path().join("logs/desktop.log")).unwrap();
        assert_eq!(
            log.matches("This version cannot manage the Secure VM, and nothing was changed.")
                .count(),
            usize::from(with_vm),
            "{log}"
        );
        let told = log.lines().filter(|line| line.contains("Secure VM"));
        assert_eq!(told.count(), usize::from(with_vm), "{log}");
        let other = format!("startup: another account, {}", dir.path().display());
        assert_eq!(log.matches(&other).count(), usize::from(with_vm), "{log}");
    }
}

#[test]
fn l03_shutdown_drains_hooks_cancels_token_and_is_idempotent() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    let token = app.cancellation_token();
    assert!(!token.is_cancelled());

    let drained = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&drained);
    app.register_shutdown_hook(move || {
        flag.store(true, Ordering::SeqCst);
    });

    app.shutdown().expect("first shutdown ok");
    assert!(token.is_cancelled());
    assert!(drained.load(Ordering::SeqCst));
    assert!(app.ready().is_err());

    let log_text = std::fs::read_to_string(dir.path().join("logs").join("desktop.log")).unwrap();
    assert!(log_text.contains("shutdown: closing desktop store"));

    app.shutdown().expect("idempotent second shutdown ok");
}

#[test]
fn l08_get_language_state_loads_real_translations_and_enforces_os_over_webview() {
    // Case 1: OS locale matches ("de-DE") while webview asks for ("fr-FR") -> OS wins!
    let dir1 = TempDir::new().unwrap();
    let engines1 = make_engines().engines;
    let app1 = DesktopApp::new(engines1, Arc::new(RecordingEventSink::new()));
    let mut opts1 = StartupOptions::new(dir1.path());
    opts1.os_locales = vec!["de-DE".to_owned()];
    app1.startup(opts1).unwrap();

    let st_os = app1.get_language_state(&["fr-FR".to_owned()]).unwrap();
    assert_eq!(st_os.system, "de");
    assert_eq!(st_os.active, "de");
    let de_msgs = st_os
        .messages
        .as_ref()
        .expect("de messages must be populated");
    assert!(!de_msgs.is_empty());
    assert_eq!(
        de_msgs.get("tray.show").map(String::as_str),
        Some("CashPilotClub Desktop anzeigen")
    );

    // Case 2: OS locale unsupported ("xx-YY") -> falls back to webview ("fr-FR") with real fr map.
    let dir2 = TempDir::new().unwrap();
    let engines2 = make_engines().engines;
    let app2 = DesktopApp::new(engines2, Arc::new(RecordingEventSink::new()));
    let mut opts2 = StartupOptions::new(dir2.path());
    opts2.os_locales = vec!["xx-YY".to_owned()];
    app2.startup(opts2).unwrap();

    let st_wv = app2.get_language_state(&["fr-FR".to_owned()]).unwrap();
    let json = serde_json::to_value(&st_wv).unwrap();
    assert_eq!(json["preference"], "");
    assert_eq!(json["system"], "fr");
    assert_eq!(json["active"], "fr");
    assert_eq!(
        json["languages"].as_array().unwrap().len(),
        shipped_languages().len()
    );
    assert_eq!(
        json["messages"]["tray.show"],
        "Afficher CashPilotClub Desktop"
    );

    // Case 3: active == "en" -> messages is null (matching Go LanguageState JSON).
    let st_en = app2.set_language("en", &["fr-FR".to_owned()]).unwrap();
    let json_en = serde_json::to_value(&st_en).unwrap();
    assert_eq!(json_en["active"], "en");
    assert!(json_en["messages"].is_null());
}

#[test]
fn l09_set_language_persists_and_uses_exact_go_unsupported_error() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);

    let err = app.set_language("zz-INVALID", &[]).unwrap_err();
    assert_eq!(
        err,
        "CashPilotClub Desktop has no language with the code zz-INVALID."
    );

    let updated = app.set_language("de", &[]).unwrap();
    assert_eq!(updated.preference, "de");
    assert_eq!(updated.active, "de");
    assert!(updated.messages.as_ref().is_some_and(|m| !m.is_empty()));

    let (cfg, existed) = cashpilot_desktop_runtime::config::load_config(dir.path()).unwrap();
    assert!(existed);
    assert_eq!(cfg.language, "de");

    let reset = app.set_language("", &[]).unwrap();
    assert_eq!(reset.preference, "");
    assert_eq!(reset.active, "en");
}

#[test]
fn l10_get_settings_state_localized_complete_redacting_and_all_required_keys() {
    let dir = TempDir::new().unwrap();
    let engines = make_engines().engines;
    let events = Arc::new(RecordingEventSink::new());
    let app = DesktopApp::new(engines, Arc::clone(&events) as Arc<_>);
    let mut opts = StartupOptions::new(dir.path());
    opts.os_locales = vec!["en-US".to_owned()];
    opts.catalog_meta = vec![
        // Two required keys so mutating `.all` -> `.any` fails!
        catalog_meta(
            "earnapp",
            "EarnApp",
            "earnapp:1",
            "api",
            vec!["account", "region"],
            None,
        ),
        catalog_meta("broken-svc", "Broken", "broken:1", "api", vec![], None),
    ];
    app.startup(opts).unwrap();

    // Save only ONE of two required keys -> must NOT be configured!
    let mut partial = BTreeMap::new();
    partial.insert("account".to_owned(), "pilot-01".to_owned());
    app.save_credentials("earnapp", &partial).unwrap();
    let s_partial = app.get_settings_state().unwrap();
    assert!(
        !s_partial
            .collectors
            .iter()
            .find(|c| c.slug == "earnapp")
            .unwrap()
            .configured
    );

    // Save BOTH required keys -> now configured!
    let mut full = partial;
    full.insert("region".to_owned(), "eu".to_owned());
    app.save_credentials("earnapp", &full).unwrap();

    // Insert corrupt ciphertext for broken-svc -> emits app:error("credentials").
    app.with_store_mut(|st| {
        st.write(|tx| {
            tx.execute(
                "INSERT INTO credentials(slug, value, updated_at) VALUES ('broken-svc', 'not-valid-base64!!!', datetime('now'))",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    })
    .unwrap();

    let settings = app.get_settings_state().unwrap();
    let keys: Vec<&str> = settings
        .environment
        .iter()
        .map(|r| r.key.as_str())
        .collect();
    let shown = |key: &str| settings.environment.iter().find(|r| r.key == key).unwrap();
    assert_eq!(shown("earnerSecrets").value, "env", "nothing is set");
    assert_eq!(app.secret_files(), Ok(false));
    assert!(!keys.contains(&"timezone"));
    assert!(!keys.contains(&"autoUpdate"));
    assert!(!keys.contains(&"CASHPILOT_DATA_DIR"));
    for required_row in [
        "dataDir",
        "upstreamKey",
        "proxiedOnly",
        "earnerSecrets",
        "pidsLimit",
        "tunnelImage",
        "earnfmSupabaseAnonKey",
        "repocketFirebaseKey",
    ] {
        assert!(keys.contains(&required_row), "missing row {required_row}");
    }

    let data_row = settings
        .environment
        .iter()
        .find(|r| r.key == "dataDir")
        .unwrap();
    assert_eq!(data_row.label, "Data Directory");
    assert_eq!(data_row.value, dir.path().display().to_string());
    assert!(data_row.read_only);

    // IP checks lists match all 8 Go ipquality.Lists specs.
    assert_eq!(settings.ip_checks.mode, "local");
    assert_eq!(settings.ip_checks.lists.len(), IP_QUALITY_LISTS.len());

    assert!(
        settings
            .collectors
            .iter()
            .find(|c| c.slug == "earnapp")
            .unwrap()
            .configured
    );
    assert!(
        !settings
            .collectors
            .iter()
            .find(|c| c.slug == "broken-svc")
            .unwrap()
            .configured
    );
    assert!(events.events().iter().any(|e| matches!(
        e,
        AppEvent::Error { scope, .. } if scope == "credentials"
    )));

    // The fleet key is saved, and the row says only that.
    let fleet_row = settings
        .environment
        .iter()
        .find(|r| r.key == "fleetApiKey")
        .unwrap();
    assert_eq!(
        (fleet_row.value.as_str(), fleet_row.saved),
        ("", Some(true))
    );

    // Spanish locale translates Settings labels via go.app.settings.*.
    app.set_language("es", &[]).unwrap();
    let es_settings = app.get_settings_state().unwrap();
    let es_currency = es_settings
        .environment
        .iter()
        .find(|r| r.key == "displayCurrency")
        .unwrap();
    assert_ne!(es_currency.label, "Display Currency");
}

#[tokio::test]
async fn l11_save_settings_matches_go_validation_pairing_and_errors() {
    let dir = TempDir::new().unwrap();
    let fe = make_engines();
    let engines = fe.engines;
    let events = Arc::new(RecordingEventSink::new());
    let app = DesktopApp::new(engines, Arc::clone(&events) as Arc<_>);
    let mut opts = StartupOptions::new(dir.path());
    opts.os_locales = vec!["en-US".to_owned()];
    app.startup(opts).unwrap();

    // Exact Go error messages for invalid values:
    let check_err = |k: &str, v: &str, expected: &str| {
        let mut m = BTreeMap::new();
        m.insert(k.to_owned(), v.to_owned());
        (m, expected.to_owned())
    };
    for (bad, expected) in [
        check_err(
            "displayCurrency",
            "NOPE",
            "unsupported display currency: NOPE",
        ),
        check_err(
            "fleetBindAddress",
            "not-an-ip",
            "invalid fleet bind address \"not-an-ip\"",
        ),
        check_err(
            "fleetPort",
            "70000",
            "fleet API port must be between 1 and 65535",
        ),
        check_err(
            "collectIntervalMinutes",
            "0",
            "collect interval must be a positive number",
        ),
        check_err(
            "isolation",
            "maybe",
            "LAN isolation must be auto, on or off, not \"maybe\"",
        ),
        // Go ipquality.CleanMode rejects BOTH "online" and ""!
        check_err(
            "ipChecks",
            "online",
            "IP checks must be off or local, not \"online\".",
        ),
        check_err("ipChecks", "", "IP checks must be off or local, not \"\"."),
        // Go miners.ParseTargetList rejects bad syntax and public IPs!
        check_err(
            "miners",
            "http://192.168.1.5",
            "LAN miners, entry 1: write axeos://host[:port] or cgminer://host[:port].",
        ),
        check_err(
            "miners",
            "axeos://8.8.8.8",
            "LAN miners: axeos://8.8.8.8 is not a private address, so it is not read.",
        ),
    ] {
        let err = app.save_settings(&bad).await.unwrap_err();
        assert_eq!(err, expected);
    }

    // Pairing rejects cleartext public http URL.
    let mut bad_pair = BTreeMap::new();
    bad_pair.insert(
        "upstreamUrl".to_owned(),
        "http://example.com:8080".to_owned(),
    );
    let pair_err = app.save_settings(&bad_pair).await.unwrap_err();
    assert!(pair_err.starts_with("pairing address: "), "got {pair_err}");

    // Joining with both address and enrolment key calls PairingEnroller; when unavailable,
    // it reports unavailable and touches neither pairing.json nor config.json (P0 #3).
    let mut join_attempt = BTreeMap::new();
    join_attempt.insert(
        "upstreamUrl".to_owned(),
        "https://pilot.example.com/".to_owned(),
    );
    join_attempt.insert("upstreamKey".to_owned(), format!("enrol-{}", "pair-test"));
    let join_err = app.save_settings(&join_attempt).await.unwrap_err();
    assert!(
        join_err.contains("unavailable"),
        "expected unavailable enrolment error, got: {join_err}"
    );
    assert!(
        !dir.path().join("pairing.json").exists(),
        "failed enrolment must not write pairing.json"
    );
    let (cfg_after_fail, _) = cashpilot_desktop_runtime::config::load_config(dir.path()).unwrap();
    assert_ne!(cfg_after_fail.mode, "follower");
    assert!(cfg_after_fail.upstream_url.is_empty());

    // Valid save including miners, ipChecks=off, fleet port change, and isolation=off.
    let mut good = BTreeMap::new();
    good.insert("displayCurrency".to_owned(), "eur".to_owned());
    good.insert("hostnamePrefix".to_owned(), "rig".to_owned());
    good.insert("collectIntervalMinutes".to_owned(), "30".to_owned());
    good.insert("fleetBindAddress".to_owned(), "localhost".to_owned());
    good.insert("fleetPort".to_owned(), "8099".to_owned());
    good.insert("driftWarnings".to_owned(), "off".to_owned());
    good.insert("isolation".to_owned(), "off".to_owned());
    good.insert("ipChecks".to_owned(), "off".to_owned());
    good.insert(
        "miners".to_owned(),
        "axeos://192.168.1.50, cgminer://10.0.0.10:4028".to_owned(),
    );

    let saved = app.save_settings(&good).await.unwrap();
    assert_eq!(saved.config.display_currency, "EUR");
    assert_eq!(saved.config.hostname_prefix, "rig");
    assert_eq!(saved.config.collect_interval_minutes, 30);
    assert_eq!(saved.config.fleet_bind_address, "localhost");
    assert_eq!(saved.config.fleet_port, 8099);
    assert!(saved.config.drift_warnings_off);
    assert_eq!(saved.config.isolation, "off");
    assert_eq!(saved.ip_checks.mode, "off");

    // Exact Go notice string on fleet port/bind change + LanFence reconcile on isolation change.
    assert!(events.events().iter().any(|e| matches!(
        e,
        AppEvent::Notice { scope, message }
            if scope == "fleet-api"
                && message == "Fleet API port/bind change takes effect after restarting the app."
    )));
    assert!(fence_is_due(&app).await);

    // Pre-populate an active follower pairing with a worker identity; re-saving the identical
    // address and enrolment key must be a no-op (same revision, enroller not called).
    let live_rev = "rev-live-0001".to_owned();
    let live_enrol = format!("enrol-{}", "live-worker");
    let live_worker = format!("worker-{}", "id-42");
    let live_pairing = cashpilot_desktop_runtime::config::Pairing {
        revision: live_rev.clone(),
        server_url: "https://pilot.example.com".to_owned(),
        suspended: false,
        alternate: false,
        firewall_program: String::new(),
        remove_firewall: false,
    };
    std::fs::write(
        dir.path().join("pairing.json"),
        serde_json::to_vec_pretty(&live_pairing).unwrap(),
    )
    .unwrap();
    let cred = cashpilot_desktop_runtime::config::PairingCredential {
        revision: live_rev.clone(),
        worker: live_worker,
        enrolment: live_enrol.clone(),
    };
    fe.keychain
        .set(
            KEYRING_SERVICE,
            cashpilot_desktop_runtime::keychain::ACCOUNT_PAIRING,
            &Secret::new(serde_json::to_string(&cred).unwrap()),
        )
        .unwrap();
    let (mut cfg_live, _) = cashpilot_desktop_runtime::config::load_config(dir.path()).unwrap();
    cfg_live.mode = "follower".to_owned();
    cfg_live.upstream_url = "https://pilot.example.com".to_owned();
    cfg_live.pairing_revision = live_rev.clone();
    cashpilot_desktop_runtime::config::save_config(dir.path(), &cfg_live).unwrap();

    let calls_before = fe.pairing.calls().len();
    let mut identical = BTreeMap::new();
    identical.insert(
        "upstreamUrl".to_owned(),
        "https://pilot.example.com".to_owned(),
    );
    identical.insert("upstreamKey".to_owned(), live_enrol);
    let unchanged = app.save_settings(&identical).await.unwrap();
    assert_eq!(unchanged.config.pairing_revision, live_rev);
    assert_eq!(fe.pairing.calls().len(), calls_before);

    // Clearing upstreamUrl leaves pairing, mints a new revision, and returns to lead mode.
    let mut leave = BTreeMap::new();
    leave.insert("upstreamUrl".to_owned(), String::new());
    let left_state = app.save_settings(&leave).await.unwrap();
    assert_eq!(left_state.config.mode, "lead");
    assert!(left_state.config.upstream_url.is_empty());
    assert_ne!(left_state.config.pairing_revision, live_rev);
}

#[tokio::test]
async fn l12_complete_onboarding_persists_first_run_complete_and_survives_restart() {
    let dir = TempDir::new().unwrap();
    let fe1 = make_engines();
    let kc = Arc::clone(&fe1.keychain);
    let app1 = DesktopApp::new(fe1.engines, Arc::new(RecordingEventSink::new()));
    app1.startup(StartupOptions::new(dir.path())).unwrap();
    assert!(
        !app1
            .get_app_state()
            .await
            .unwrap()
            .config
            .first_run_complete
    );

    app1.complete_onboarding().unwrap();
    assert!(
        app1.get_app_state()
            .await
            .unwrap()
            .config
            .first_run_complete
    );
    app1.shutdown().unwrap();

    let (cfg, _) = cashpilot_desktop_runtime::config::load_config(dir.path()).unwrap();
    assert!(cfg.first_run_complete);
    assert_eq!(cfg.mode, "lead");
    assert_eq!(
        cashpilot_desktop_runtime::config::detect_desktop_1x(dir.path(), &cfg),
        None,
        "completed onboarding config must pass detect_desktop_1x"
    );

    // Restart a new DesktopApp on the same directory and verify it starts cleanly as lead.
    let mut fe2 = make_engines();
    fe2.engines.keychain = kc;
    let app2 = DesktopApp::new(fe2.engines, Arc::new(RecordingEventSink::new()));
    app2.startup(StartupOptions::new(dir.path()))
        .expect("second startup after onboarding must succeed");
    let state2 = app2.get_app_state().await.unwrap();
    assert!(state2.config.first_run_complete);
    assert_eq!(state2.config.mode, "lead");
}

/// The window shows its line about the first run only in a folder that never finished it. A
/// folder of an earlier version gets here only after the takeover, with an identity.
#[tokio::test]
async fn a_folder_that_finished_its_setup_keeps_it() {
    for (config, finished) in [
        (None, false),
        (Some(r#"{"firstRunComplete":true,"mode":"lead"}"#), true),
        (
            Some(r#"{"firstRunComplete":true,"mode":"standalone"}"#),
            true,
        ),
    ] {
        let dir = TempDir::new().unwrap();
        if let Some(config) = config {
            std::fs::write(dir.path().join("config.json"), config).unwrap();
        }
        let app = DesktopApp::new(make_engines().engines, Arc::new(RecordingEventSink::new()));
        app.startup(start_current(dir.path())).unwrap();
        let state = app.get_app_state().await.unwrap();
        assert_eq!(state.config.first_run_complete, finished, "{config:?}");
    }
}

#[tokio::test]
async fn e01_get_app_state_go_image_outdated_json_shapes_and_unavailable_engines() {
    // Verify Go catalog.ImageOutdated rules directly:
    // Digest pins are built at run time so the repo-wide image pin scanner
    // (tests/test_image_pins.py) does not read these fixtures as drifted pins.
    let pinned_a = format!("iproyal/pawns-cli:1.0@sha256:{}", "a".repeat(64));
    let pinned_b = format!("iproyal/pawns-cli:1.0@sha256:{}", "b".repeat(64));
    assert!(!image_outdated(
        "iproyal/pawns-cli:1.0",
        "iproyal/pawns-cli:2.0"
    ));
    assert!(image_outdated(
        "oldorg/pawns-cli:1.0",
        "iproyal/pawns-cli:1.0"
    ));
    assert!(image_outdated(&pinned_a, &pinned_b));
    assert!(!image_outdated("iproyal/pawns-cli:1.0", &pinned_b));

    let dir = TempDir::new().unwrap();
    let engines = make_engines().engines;
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    let mut opts = StartupOptions::new(dir.path());
    opts.hostname = "macmini-e01".to_owned();
    opts.catalog_meta = vec![
        catalog_meta(
            "pawns",
            "Pawns.app",
            "iproyal/pawns-cli:2.0",
            "api",
            vec![],
            None,
        ),
        catalog_meta(
            "migrated",
            "Migrated",
            "neworg/app:1.0",
            "api",
            vec![],
            None,
        ),
        catalog_meta(
            "program",
            "Program",
            "example/node:1.0",
            "api",
            vec![],
            None,
        ),
        catalog_meta(
            "custom-pinned",
            "CustomPinned",
            "official/app:1.0",
            "api",
            vec![],
            None,
        ),
    ];
    app.startup(opts).unwrap();

    app.with_store_mut(|st| {
        st.write(|tx| {
            // Tag-only difference -> NOT outdated.
            tx.execute(
                "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
                 VALUES ('pawns', 'cid-1', 'cashpilot-pawns', 'iproyal/pawns-cli:1.0', 'running', 'docker', '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z')",
                [],
            )?;
            // Different repo -> IS outdated.
            tx.execute(
                "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
                 VALUES ('migrated', 'cid-2', 'cashpilot-migrated', 'oldorg/app:1.0', 'running', 'docker', '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z')",
                [],
            )?;
            // A program without Docker has no image to compare -> NOT outdated.
            tx.execute(
                "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
                 VALUES ('program', '', 'program', 'https://example.com/releases/1.0/node.tar.gz', 'running', 'native', '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z')",
                [],
            )?;
            // Custom image matches deployed image -> NOT outdated (kills custom_image mutation!).
            tx.execute(
                "INSERT INTO deployments(slug, container_id, name, image, status, runtime, custom_image, created_at, updated_at)
                 VALUES ('custom-pinned', 'cid-3', 'cashpilot-custom-pinned', 'myfork/app:1.0', 'running', 'docker', 'myfork/app:1.0', '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO earnings(platform, balance, currency, created_at)
                 VALUES ('pawns', 12.5, 'USD', '2026-12-14T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO service_details(slug, detail, updated_at)
                 VALUES ('pawns', '{\"nodes\":1}', '2026-12-14T00:00:00Z')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    })
    .unwrap();

    let state = app.get_app_state().await.unwrap();
    assert_eq!(state.outdated_services, vec!["migrated".to_owned()]);
    assert_eq!(state.currencies.len(), 44);

    // Check Go JSON shapes: EarningsRecord has no `id` and omits empty `error`/`errorKind`.
    let json = serde_json::to_value(&state).unwrap();
    let rec = &json["earnings"][0];
    assert!(rec.get("id").is_none());
    assert!(rec.get("error").is_none());
    assert!(rec.get("errorKind").is_none());

    // FenceStatus uses Go's exact fields (`mode`, `setting`, `state`, `backend`, `error`, `outside`, `inside`, `outsideStopped`, `waiting`).
    let iso = &json["isolation"];
    assert_eq!(iso["mode"], "on");
    assert_eq!(iso["state"], "applied");
    assert!(iso.get("outsideStopped").is_some());
    assert!(iso.get("active").is_none());

    // Honest unavailable stubs used in shipped GUI never fake Docker readiness or active fence.
    let unavail_rt = UnavailableContainerRuntime
        .status(CancellationToken::new())
        .await;
    assert!(!unavail_rt.available);
    assert_eq!(unavail_rt.reason, "not_implemented");
    let unavail_fence = UnavailableLanFence.status(CancellationToken::new()).await;
    assert_eq!(unavail_fence.mode, "");
    assert_eq!(unavail_fence.state, "n/a");
}

#[tokio::test]
async fn tracking_a_balance_without_a_deployment_clears_the_setup_prompt() {
    let dir = TempDir::new().unwrap();
    let fe = make_engines();
    fe.runtime.set_status(RuntimeStatus {
        available: false,
        reason: "not-installed".to_owned(),
        ..RuntimeStatus::default()
    });
    let app = DesktopApp::new(fe.engines, Arc::new(RecordingEventSink::new()));
    let mut opts = StartupOptions::new(dir.path());
    opts.os_locales = vec!["en-US".to_owned()];
    app.set_native_services(vec!["Example".to_owned()]);
    app.startup(opts).unwrap();
    let empty = app.notifications().await.unwrap();
    assert!(empty.iter().any(|n| n.title == "No services deployed"));

    app.with_store_mut(|st| {
        st.write(|tx| {
            tx.execute(
                "INSERT INTO earnings(platform, balance, currency, error, created_at)
                 VALUES ('earnfm', 0, 'USD', 'try again', '2026-12-14T00:00:00Z')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    })
    .unwrap();

    let bell = app.notifications().await.unwrap();
    assert!(bell.iter().any(|n| n.runtime));
    assert!(bell.iter().any(|n| n.title == "earnfm collector"));
    assert_eq!(bell.len(), 2, "{bell:?}");

    app.with_store_mut(|st| {
        st.write(|tx| {
            tx.execute("UPDATE earnings SET error = ''", [])?;
            Ok(())
        })
        .unwrap();
    })
    .unwrap();
    let healthy = app.notifications().await.unwrap();
    assert_eq!(healthy.len(), 1);
    assert!(healthy[0].runtime);
}

#[tokio::test]
async fn e14_notification_bell_go_text_gating_and_joined_suppression() {
    let dir = TempDir::new().unwrap();
    let fe = make_engines();
    let (engines, runtime) = (fe.engines, fe.runtime);
    runtime.set_status(RuntimeStatus {
        available: false,
        native_available: false,
        message: "Docker daemon is stopped".to_owned(),
        ..RuntimeStatus::default()
    });
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    let mut opts = StartupOptions::new(dir.path());
    opts.os_locales = vec!["en-US".to_owned()];
    opts.catalog_meta = vec![catalog_meta(
        "proxyrack",
        "ProxyRack",
        "neworg/pop:1.0",
        "api",
        vec![],
        Some(DeviceLinkMeta {
            id_env: "UUID".to_owned(),
            steps: "Open dashboard and add device.".to_owned(),
            url: "https://peer.proxyrack.com/add/${UUID}".to_owned(),
        }),
    )];
    app.startup(opts).unwrap();

    // Save credentials containing UUID=dev-gave-up so runsDevice("proxyrack", "dev-gave-up") is true.
    let mut creds = BTreeMap::new();
    creds.insert("UUID".to_owned(), "dev-gave-up".to_owned());
    app.save_credentials("proxyrack", &creds).unwrap();

    app.with_store_mut(|st| {
        st.write(|tx| {
            // Different repo -> outdated.
            tx.execute(
                "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
                 VALUES ('proxyrack', 'cid-2', 'cashpilot-proxyrack', 'oldorg/pop:1.0', 'running', 'docker', '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO earnings(platform, balance, currency, error, created_at)
                 VALUES ('proxyrack', 0.0, 'USD', 'http 503 upstream', '2026-12-14T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO pending_device_links(slug, device_id, attempts, first_at, next_at, gave_up)
                 VALUES ('proxyrack', 'dev-gave-up', 8, 1000, 2000, 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    })
    .unwrap();

    let mut unlinked = BTreeMap::new();
    unlinked.insert(
        "proxyrack".to_owned(),
        vec!["dev-unlinked".to_owned(), "dev-gave-up".to_owned()],
    );
    app.set_unlinked_devices(unlinked).unwrap();
    app.set_reminders(vec![
        ReminderItem {
            slug: "proxyrack".to_owned(),
            name: "ProxyRack".to_owned(),
            rule: "claim".to_owned(),
            kind: "deadline".to_owned(),
            action: "claim".to_owned(),
            title: "Claim balance".to_owned(),
            stage: "due".to_owned(),
            due: "2026-12-20".to_owned(),
            closes: "2026-12-21".to_owned(),
            days_left: Some(5),
            ..ReminderItem::default()
        },
        ReminderItem {
            slug: "proxyrack".to_owned(),
            name: "ProxyRack".to_owned(),
            rule: "closing".to_owned(),
            title: "Final day".to_owned(),
            stage: "closing".to_owned(),
            due: "2026-12-14".to_owned(),
            closes: "2026-12-14".to_owned(),
            days_left: None,
            ..ReminderItem::default()
        },
    ])
    .unwrap();

    let bell = app.notifications().await.unwrap();
    // Exact Go titles & messages:
    assert!(
        bell.iter()
            .any(|n| n.runtime && n.title == "Runtime offline")
    );
    assert!(bell.iter().any(|n| n.title == "ProxyRack update available"));
    assert!(bell.iter().any(|n| n.level == "error"
        && n.title == "proxyrack collector"
        && n.message == "http 503 upstream"));
    assert!(bell.iter().any(|n| {
        n.title == "ProxyRack device not on your account"
            && n.message.contains("Open dashboard and add device.")
            && n.message
                .contains("https://peer.proxyrack.com/add/dev-unlinked")
    }));
    assert!(bell.iter().any(|n| {
        n.title == "ProxyRack device not on your account"
            && n.message
                .contains("never accepted the device dev-gave-up after a day of retries")
            && n.message
                .contains("https://peer.proxyrack.com/add/dev-gave-up")
    }));
    assert!(
        bell.iter()
            .any(|n| n.title == "ProxyRack deadline: Claim balance" && n.level == "warning")
    );
    let closing = bell
        .iter()
        .find(|n| n.title == "ProxyRack deadline: Final day")
        .unwrap();
    assert_eq!(closing.level, "error");
    // ReminderItem serializes daysLeft: null when None (matching Go *int).
    let closing_json = serde_json::to_value(closing).unwrap();
    assert!(closing_json["reminder"].get("daysLeft").unwrap().is_null());

    // Once user links dev-gave-up by hand (removed from unlinked), gave-up notice disappears!
    let mut only_unlinked = BTreeMap::new();
    only_unlinked.insert("proxyrack".to_owned(), vec!["dev-unlinked".to_owned()]);
    app.set_unlinked_devices(only_unlinked).unwrap();
    let bell_linked = app.notifications().await.unwrap();
    assert!(
        !bell_linked
            .iter()
            .any(|n| n.message.contains("never accepted the device dev-gave-up"))
    );

    // Enter joined (follower) mode via SaveSettings -> collector errors, unlinked, and
    // deadline reminders MUST be suppressed (kills `if !input.joined` -> `if true` mutation!).
    let mut join = BTreeMap::new();
    join.insert(
        "upstreamUrl".to_owned(),
        "https://hub.example.com".to_owned(),
    );
    app.save_settings(&join).await.unwrap();
    let bell_joined = app.notifications().await.unwrap();
    assert!(!bell_joined.iter().any(|n| n.title == "proxyrack collector"));
    assert!(
        !bell_joined
            .iter()
            .any(|n| n.title == "ProxyRack device not on your account")
    );
    assert!(!bell_joined.iter().any(|n| n.reminder.is_some()));
}

#[tokio::test]
async fn d12_start_failure_emits_app_error_and_replaces_still_starting() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("config.json"), b"{invalid json").unwrap();

    let engines = make_engines().engines;
    let events = Arc::new(RecordingEventSink::new());
    let app = DesktopApp::new(engines, Arc::clone(&events) as Arc<_>);

    let err = app.startup(StartupOptions::new(dir.path())).unwrap_err();
    assert!(err.starts_with("config: "));
    assert_eq!(app.ready().unwrap_err(), err);
    assert_eq!(app.get_app_state().await.unwrap_err(), err);

    let emitted = events.events();
    assert_eq!(emitted.len(), 1);
    assert!(matches!(
        &emitted[0],
        AppEvent::Error { scope, .. } if scope == "config"
    ));
}

#[test]
fn d15_logs_folder_non_fatal_1mib_cap_0600_perms_and_rotation() {
    assert_eq!(DEFAULT_LOG_CAP_BYTES, 1024 * 1024);

    // Non-fatal startup when `<appDir>/logs` cannot be created (e.g. a regular file blocks it).
    let blocked = TempDir::new().unwrap();
    std::fs::write(blocked.path().join("logs"), b"not-a-dir").unwrap();
    let engines = make_engines().engines;
    let app_blocked = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    app_blocked
        .startup(StartupOptions::new(blocked.path()))
        .expect("logs dir failure must not fail startup");
    assert!(app_blocked.log_writer().unwrap().is_none());

    // Normal startup + rotation + 0600 permission check (kills 0644 mutation!).
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    let logs = app.logs_dir().unwrap();
    assert_eq!(logs, dir.path().join("logs"));
    assert!(logs.is_dir());

    let log_path = logs.join("earner.log");
    let mut writer = RotatingLogWriter::new(&log_path, 40);
    // One write per line: a line is one record, so rotation never splits it.
    for i in 0..10 {
        writer
            .write_all(format!("line-{i:02}-payload-bytes\n").as_bytes())
            .unwrap();
    }
    writer.flush().unwrap();
    writer.close().unwrap();

    assert!(log_path.is_file());
    assert!(writer.rotated_path().is_file());
    assert!(std::fs::metadata(&log_path).unwrap().len() <= 40);
    assert!(std::fs::metadata(writer.rotated_path()).unwrap().len() <= 40);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let cur_mode = std::fs::metadata(&log_path).unwrap().permissions().mode() & 0o777;
        let rot_mode = std::fs::metadata(writer.rotated_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(cur_mode, 0o600);
        assert_eq!(rot_mode, 0o600);
    }

    // Each 22-byte line fills a 40-byte generation, so the two files keep the last two
    // lines whole: no fragment of an older line may lead the tail.
    let tail = read_log_tail(&log_path, 3, 4096).unwrap();
    let tail_lines: Vec<&str> = tail.lines().collect();
    assert_eq!(
        tail_lines,
        ["line-08-payload-bytes", "line-09-payload-bytes"]
    );
    assert!(tail_lines.iter().all(|l| l.starts_with("line-")));
}

#[test]
fn k06_decrypts_real_go_9aeb83bc_fixtures_edge_cases_and_save_keeping() {
    let key = derived_master_key(&["b19a", "k06", "fixture", "material"].join("-"));
    let wrong_key = derived_master_key(&["b19a", "k06", "wrong", "material"].join("-"));

    const GO_ENC_EARNAPP: &str = "JIl9TgsDVIrQBjr4Y5RqBzqELRveTYoJvHPRY2WN77+eYDeA/WyP1aUvBhLa/c7pZ3/yvtFesNsSqFtjBpyocyDffROJ3aHarMqYlZNmp9/Z58mfdHDMswrhBkdTmg==";
    const GO_ENC_EMPTY: &str = "Ei3m3JWZFMfo4kefYROXfUw1YD3gizUNQz22UmSE";
    const GO_ENC_FLEET: &str = "4TJHIX7JKXBjwsmtVfZ2AN7Cz6Gpr3Ex5D/IWnVYVvY1SK+KCFdqcTfM";
    const GO_ENC_PROXY: &str =
        "rkoGxpVQOvq1UOdDJ9i3Lr2c8nN8P0RnyuygW9+Ox80nGVsyB3uODg45wM2hGBTnoyu3U3kyBhuN/vuO";
    const GO_ENC_CUSTOM: &str = "Onr8KD46ha3tJzKRSrDUl9UI8X3V7H5mAm1jATU18gKlH9ooR2rHjmCypHauP7YEId29gHSRBV8ofJwhObSxh2Hci+ft5Q==";

    // 1. Real Go envelope decryption for credentials.value and other columns.
    let decoded = decode_credentials_blob(&key, GO_ENC_EARNAPP).unwrap();
    assert_eq!(decoded.get("account").map(String::as_str), Some("pilot-01"));
    assert_eq!(
        decoded.get("region").map(String::as_str),
        Some("eu-central")
    );
    assert_eq!(decoded.get("unicode").map(String::as_str), Some("café-€"));
    assert!(
        decode_credentials_blob(&key, GO_ENC_EMPTY)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        decrypt_field(&key, EncryptedColumn::FleetDevicesApiKeyEnc, GO_ENC_FLEET).unwrap(),
        b"worker-node-42"
    );
    let proxy_val: serde_json::Value = serde_json::from_slice(
        &decrypt_field(&key, EncryptedColumn::ProxiesValue, GO_ENC_PROXY).unwrap(),
    )
    .unwrap();
    assert_eq!(proxy_val["name"], "home-exit");
    let custom_val: serde_json::Value = serde_json::from_slice(
        &decrypt_field(&key, EncryptedColumn::CustomServicesValue, GO_ENC_CUSTOM).unwrap(),
    )
    .unwrap();
    assert_eq!(custom_val["slug"], "my-custom");

    // 2. JSON `null` (Go marshaled nil map) decodes to `{}` (kills null-branch mutation!).
    let enc_null = key.encrypt(b"null").unwrap();
    assert!(decode_credentials_blob(&key, &enc_null).unwrap().is_empty());

    // 3. Leading whitespace in base64 is rejected without trimming (matches Go).
    assert!(decode_credentials_blob(&key, &format!(" {GO_ENC_EMPTY}")).is_err());

    // 4. Wrong key and truncated payload fail cleanly.
    assert!(decode_credentials_blob(&wrong_key, GO_ENC_EARNAPP).is_err());
    assert!(decode_credentials_blob(&key, "AAAA").is_err());

    // 5. End-to-end through DesktopApp + SQLite store:
    let dir = TempDir::new().unwrap();
    let fe = make_engines();
    let (engines, keychain) = (fe.engines, fe.keychain);
    keychain
        .set(
            KEYRING_SERVICE,
            ACCOUNT_MASTER_KEY,
            &Secret::new(key.to_base64()),
        )
        .unwrap();
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    app.startup(StartupOptions::new(dir.path())).unwrap();

    // Blank credentials.value in DB returns PayloadTooShort (kills blank-row mutation!).
    app.with_store_mut(|st| {
        st.write(|tx| {
            tx.execute(
                "INSERT INTO credentials(slug, value, updated_at) VALUES ('blank', '', datetime('now'))",
                [],
            )?;
            tx.execute(
                "INSERT INTO credentials(slug, value, updated_at) VALUES ('earnapp', ?1, datetime('now'))",
                [GO_ENC_EARNAPP],
            )?;
            Ok(())
        })
        .unwrap();
    })
    .unwrap();
    let blank_err = app.get_credentials("blank").unwrap_err().to_string();
    assert!(
        blank_err.contains("encrypted payload too short"),
        "got {blank_err}"
    );
    assert_eq!(app.get_credentials("earnapp").unwrap(), decoded);

    // Wave 1 accessors: decrypt_column + with_store_and_key + save_credentials_keeping.
    assert_eq!(
        app.decrypt_column(EncryptedColumn::FleetDevicesApiKeyEnc, GO_ENC_FLEET)
            .unwrap(),
        b"worker-node-42"
    );
    let mut initial = BTreeMap::new();
    let keep_field = format!("{}_{}", "device", "id");
    let keep_val = format!("dev-{}", "keep-42");
    initial.insert(keep_field.clone(), keep_val.clone());
    initial.insert("region".to_owned(), "us".to_owned());
    app.with_store_and_key_mut(|st, k| {
        save_credentials(st, k, "myst", &initial).unwrap();
        let mut next = BTreeMap::new();
        next.insert("region".to_owned(), "eu".to_owned());
        save_credentials_keeping(st, k, "myst", &next, &keep_field).unwrap();
        let read_back = get_credentials(st, k, "myst").unwrap();
        assert_eq!(read_back.get(&keep_field), Some(&keep_val));
        assert_eq!(read_back.get("region").map(String::as_str), Some("eu"));
        // Round-trip encode_credentials_blob -> decode_credentials_blob.
        let blob = encode_credentials_blob(k, &read_back).unwrap();
        assert_eq!(decode_credentials_blob(k, &blob).unwrap(), read_back);
    })
    .unwrap();
}

#[tokio::test]
async fn engine_traits_async_fakes_and_cancellation() {
    let FakeEngines {
        runtime,
        lan_fence,
        keychain,
        registrar,
        firewall,
        ..
    } = make_engines();
    let cancel = CancellationToken::new();

    // ContainerRuntime async + progress + inspect + stats + pull + digests + networks + cancellation
    let progress_seen = Arc::new(AtomicBool::new(false));
    let p_flag = Arc::clone(&progress_seen);
    let progress_cb = move |_step: &str| {
        p_flag.store(true, Ordering::SeqCst);
    };
    let held_pawns = HeldSlug::mint_for_test("pawns");
    let deployed = runtime
        .deploy(
            &held_pawns,
            &deploy_spec("pawns", "iproyal/pawns-cli:latest", 1),
            open_gate(),
            &progress_cb,
            cancel.clone(),
        )
        .await
        .unwrap();
    assert!(progress_seen.load(Ordering::SeqCst));
    assert_eq!(deployed.name, "cashpilot-pawns");
    assert_eq!(
        runtime
            .inspect("pawns", 1, cancel.clone())
            .await
            .unwrap()
            .slug,
        "pawns"
    );
    assert_eq!(runtime.stats(cancel.clone()).await.unwrap().len(), 1);
    runtime.set_digests("img:1", None, Some("sha256:abc".to_owned()));
    assert_eq!(
        runtime.pull("img:1", cancel.clone()).await.unwrap(),
        "sha256:abc"
    );
    assert_eq!(
        runtime
            .local_digest("img:1", cancel.clone())
            .await
            .unwrap()
            .as_deref(),
        Some("sha256:abc")
    );
    assert_eq!(
        runtime
            .remote_digest("img:1", cancel.clone())
            .await
            .unwrap()
            .as_deref(),
        Some("sha256:abc")
    );
    runtime
        .create_network("cp-net", &BTreeMap::new(), cancel.clone())
        .await
        .unwrap();
    runtime
        .connect_network("cp-net", &deployed.container_id, cancel.clone())
        .await
        .unwrap();
    runtime
        .stop(
            &held_pawns,
            "pawns",
            1,
            10,
            StopNote {
                gated: false,
                mark_stopped: &|_, _| Ok(false),
                container: None,
            },
            cancel.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        runtime
            .inspect("pawns", 1, cancel.clone())
            .await
            .unwrap()
            .status,
        "exited"
    );
    runtime
        .start(&held_pawns, "pawns", 1, open_gate(), cancel.clone())
        .await
        .unwrap();
    assert_eq!(
        runtime
            .inspect("pawns", 1, cancel.clone())
            .await
            .unwrap()
            .status,
        "running"
    );
    runtime
        .restart(&held_pawns, "pawns", 1, open_gate(), 10, cancel.clone())
        .await
        .unwrap();
    runtime.push_log("pawns", 1, "ready");
    assert_eq!(
        runtime.logs("pawns", 1, 10, cancel.clone()).await.unwrap(),
        "ready"
    );
    let plan = runtime
        .plan_removal("pawns", Some(&BTreeMap::new()), cancel.clone())
        .await
        .unwrap();
    runtime
        .remove(
            &held_pawns,
            &plan,
            1,
            RemoveOptions::default(),
            cancel.clone(),
        )
        .await
        .unwrap();

    // Cancelled token returns ContainerError::Cancelled.
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        runtime.list(cancelled.clone()).await.unwrap_err(),
        ContainerError::Cancelled
    );

    let left = ContainerError::VolumesLeft(vec!["volume-a: in use".to_owned()]);
    assert!(matches!(left, ContainerError::VolumesLeft(_)));
    assert!(left.to_string().contains("volume-a: in use"));

    // Keychain sync + NoLogonSession
    keychain.set_get_error(Some(KeychainError::NoLogonSession("1312".to_owned())));
    assert!(matches!(
        keychain.get(KEYRING_SERVICE, "slot-a"),
        Err(KeychainError::NoLogonSession(_))
    ));
    keychain.set_get_error(None);
    let sample = Secret::new(format!("val-{}", "kc-test"));
    keychain.set(KEYRING_SERVICE, "slot-a", &sample).unwrap();
    assert_eq!(
        keychain.get(KEYRING_SERVICE, "slot-a").unwrap().expose(),
        sample.expose()
    );

    // ServiceRegistrar with ServiceDefinition (User + System scopes)
    let def = ServiceDefinition {
        label: "cloud.cashpilot.desktop.helper".to_owned(),
        scope: ServiceScope::User,
        exec_path: "/usr/local/bin/cashpilot".to_owned(),
        args: vec!["--daemon".to_owned()],
        log_dir: None,
        trigger: ServiceTrigger::Login,
    };
    registrar.install(&def, cancel.clone()).await.unwrap();
    let st = registrar.status(&def, cancel.clone()).await.unwrap();
    assert!(st.installed && st.running);
    assert_eq!(st.exec_path, "/usr/local/bin/cashpilot");
    assert_eq!(st.args, vec!["--daemon".to_owned()]);
    registrar.stop(&def, cancel.clone()).await.unwrap();
    registrar.uninstall(&def, cancel.clone()).await.unwrap();

    // Firewall + ElevationCancelled + LanFence
    firewall
        .ensure_rule(
            &FirewallRuleSpec {
                id: "CashPilot.Desktop.ServerCommands".to_owned(),
                display_name: "CashPilot: server commands".to_owned(),
                program: "/bin/cashpilot".to_owned(),
                port: 8086,
                protocol: "TCP".to_owned(),
                direction: "Inbound".to_owned(),
                action: "Allow".to_owned(),
                profile: "Private".to_owned(),
                remote_subnets: vec!["192.168.0.0/16".to_owned()],
                remove_conflicting_blocks: true,
            },
            None,
            cancel.clone(),
        )
        .await
        .unwrap();
    let rule = firewall
        .read_rule("CashPilot.Desktop.ServerCommands", cancel.clone())
        .await
        .unwrap();
    assert!(rule.found && rule.enabled && rule.profile == "Private");
    firewall.set_failure(Some(FirewallError::ElevationCancelled(
        "uac denied".to_owned(),
    )));
    assert!(matches!(
        firewall
            .remove_rule("CashPilot.Desktop.ServerCommands", None, cancel.clone())
            .await,
        Err(FirewallError::ElevationCancelled(_))
    ));

    lan_fence.set_status(FenceStatus {
        mode: "on".to_owned(),
        setting: "auto".to_owned(),
        state: "applied".to_owned(),
        backend: "nft".to_owned(),
        ..FenceStatus::default()
    });
    assert_eq!(
        lan_fence.reconcile(cancel.clone()).await.unwrap().state,
        "applied"
    );
    assert_eq!(lan_fence.enable(cancel.clone()).await.unwrap().mode, "on");
    lan_fence.guard_fence_gated(cancel).await.unwrap();
}

#[tokio::test]
async fn p1_04_atomic_pairing_leave_passes_revision_guard_to_firewall() {
    let dir = TempDir::new().unwrap();
    let mut fe = make_engines();
    let fw = Arc::new(FakeFirewall::new(true));
    fe.engines.firewall = Arc::clone(&fw) as Arc<dyn Firewall>;
    let kc = Arc::clone(&fe.keychain);
    let app = DesktopApp::new(fe.engines, Arc::new(RecordingEventSink::new()));
    app.startup(StartupOptions::new(dir.path())).unwrap();

    // Seed an active follower pairing.
    let old_rev = "rev-fw-0001".to_owned();
    let live_pairing = cashpilot_desktop_runtime::config::Pairing {
        revision: old_rev.clone(),
        server_url: "https://pilot.example.com".to_owned(),
        suspended: false,
        alternate: false,
        firewall_program: "C:\\Program Files\\CashPilot\\cashpilot.exe".to_owned(),
        remove_firewall: false,
    };
    std::fs::write(
        dir.path().join("pairing.json"),
        serde_json::to_vec_pretty(&live_pairing).unwrap(),
    )
    .unwrap();
    let cred = cashpilot_desktop_runtime::config::PairingCredential {
        revision: old_rev.clone(),
        worker: format!("worker-{}", "fw-1"),
        enrolment: format!("enrol-{}", "fw-1"),
    };
    kc.set(
        KEYRING_SERVICE,
        cashpilot_desktop_runtime::keychain::ACCOUNT_PAIRING,
        &Secret::new(serde_json::to_string(&cred).unwrap()),
    )
    .unwrap();
    let (mut cfg, _) = cashpilot_desktop_runtime::config::load_config(dir.path()).unwrap();
    cfg.mode = "follower".to_owned();
    cfg.upstream_url = "https://pilot.example.com".to_owned();
    cfg.pairing_revision = old_rev.clone();
    cashpilot_desktop_runtime::config::save_config(dir.path(), &cfg).unwrap();

    // Leave pairing -> must pass the new revision guard to Firewall::remove_rule.
    let mut leave = BTreeMap::new();
    leave.insert("upstreamUrl".to_owned(), String::new());
    let after = app.save_settings(&leave).await.unwrap();
    assert_eq!(after.config.mode, "lead");
    assert_ne!(after.config.pairing_revision, old_rev);

    let expected_call = format!(
        "remove_rule:CashPilot.Desktop.ServerCommands:rev={}",
        after.config.pairing_revision
    );
    assert!(
        fw.calls().contains(&expected_call),
        "expected {expected_call} in {:?}",
        fw.calls()
    );
}

#[test]
fn p1_05_shutdown_is_terminal_and_blocks_concurrent_startup_publish() {
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;

    // Every wait is bounded, so a deadlock fails the test instead of hanging it, and the
    // keychain pause is released by the test itself, not by `shutdown()` returning.
    struct BlockingKeychain {
        entered: Mutex<Sender<()>>,
        release: Mutex<Receiver<()>>,
        inner: FakeKeychain,
    }

    impl Keychain for BlockingKeychain {
        fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
            if account == ACCOUNT_MASTER_KEY {
                let _ = self.entered.lock().unwrap().send(());
                let _ = self
                    .release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10));
            }
            self.inner.get(service, account)
        }

        fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
            self.inner.set(service, account, value)
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            self.inner.delete(service, account)
        }

        fn is_always_present(&self) -> bool {
            self.inner.is_always_present()
        }

        fn account_lock_path(&self) -> Result<Option<std::path::PathBuf>, String> {
            self.inner.account_lock_path()
        }
    }

    let dir = TempDir::new().unwrap();
    let (entered_tx, entered_rx) = channel();
    let (release_tx, release_rx) = channel();
    let mut fe = make_engines();
    fe.engines.keychain = Arc::new(BlockingKeychain {
        entered: Mutex::new(entered_tx),
        release: Mutex::new(release_rx),
        inner: FakeKeychain::default(),
    });
    let app = Arc::new(DesktopApp::new(
        fe.engines,
        Arc::new(RecordingEventSink::new()),
    ));

    let app_start = Arc::clone(&app);
    let path = dir.path().to_path_buf();
    let (start_tx, start_rx) = channel();
    std::thread::spawn(move || {
        let _ = start_tx.send(app_start.startup(StartupOptions::new(path)));
    });

    // Wait until startup is mid-flight reading the master key, then shut down.
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("startup never reached the master key lookup");
    let (stop_tx, stop_rx) = channel();
    {
        let app = Arc::clone(&app);
        std::thread::spawn(move || {
            let _ = stop_tx.send(app.shutdown());
        });
    }
    let stop_res = stop_rx.recv_timeout(Duration::from_secs(5));
    release_tx.send(()).unwrap();
    stop_res
        .expect("shutdown blocked behind the startup keychain lookup")
        .unwrap();

    let start_res = start_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("startup never returned after release");
    assert!(
        start_res.is_err(),
        "startup completing after shutdown must fail, got {start_res:?}"
    );
    assert_eq!(app.ready().unwrap_err(), "app has stopped");
    // fail_start must not overwrite terminal Stopped state.
    let _ = app.fail_start("config", "late error");
    assert_eq!(app.ready().unwrap_err(), "app has stopped");
}

#[tokio::test]
async fn p1_07_reentrant_store_and_progress_callbacks_do_not_deadlock() {
    let dir = TempDir::new().unwrap();
    let fe = make_engines();
    let runtime = Arc::clone(&fe.runtime);
    // Re-entering DesktopApp::get_credentials inside with_store must return an error, never deadlock.
    // Run on a helper thread with a bounded receive timeout so a regression fails in seconds, not 400s.
    let app = Arc::new(DesktopApp::new(
        fe.engines,
        Arc::new(RecordingEventSink::new()),
    ));
    app.startup(StartupOptions::new(dir.path())).unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let app_reenter = Arc::clone(&app);
    std::thread::spawn(move || {
        let res = app_reenter.with_store(|_| app_reenter.get_credentials("pawns"));
        let _ = tx.send(res);
    });
    let inner_res = rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("re-entrant store access deadlocked instead of returning an error")
        .unwrap();
    assert!(
        inner_res.is_err(),
        "re-entrant store access must return an error instead of deadlocking"
    );

    // Calling runtime.calls() from inside deploy's progress("ready") callback must not
    // deadlock. The deploy and its callback run on a helper thread with its own runtime,
    // and the result arrives through a bounded wait.
    let saw_ready = Arc::new(AtomicBool::new(false));
    let (deploy_tx, deploy_rx) = std::sync::mpsc::channel();
    {
        let runtime = Arc::clone(&runtime);
        let saw_flag = Arc::clone(&saw_ready);
        std::thread::spawn(move || {
            let rt_clone = Arc::clone(&runtime);
            let cb = move |step: &str| {
                let _calls = rt_clone.calls();
                if step == "ready" {
                    saw_flag.store(true, Ordering::SeqCst);
                }
            };
            let held_reentrant = HeldSlug::mint_for_test("reentrant");
            let exec = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            let res = exec.block_on(runtime.deploy(
                &held_reentrant,
                &deploy_spec("reentrant", "example/img:1", 1),
                open_gate(),
                &cb,
                CancellationToken::new(),
            ));
            let _ = deploy_tx.send(res.map(|_| ()));
        });
    }
    deploy_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("deploy progress callback deadlocked")
        .unwrap();
    assert!(saw_ready.load(Ordering::SeqCst));
}

#[test]
fn p1_01_with_store_callback_reading_state_does_not_deadlock_shutdown() {
    let dir = TempDir::new().unwrap();
    let fe = make_engines();
    let app = Arc::new(DesktopApp::new(
        fe.engines,
        Arc::new(RecordingEventSink::new()),
    ));
    app.startup(StartupOptions::new(dir.path())).unwrap();

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (res_a_tx, res_a_rx) = std::sync::mpsc::channel();
    let (res_b_tx, res_b_rx) = std::sync::mpsc::channel();

    let app_a = Arc::clone(&app);
    std::thread::spawn(move || {
        let res = app_a.with_store(|_| {
            let _ = entered_tx.send(());
            std::thread::sleep(std::time::Duration::from_millis(200));
            let _locale = app_a.active_locale();
            let _ready = app_a.ready();
        });
        let _ = res_a_tx.send(res);
    });

    entered_rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("with_store thread never entered callback");

    let app_b = Arc::clone(&app);
    std::thread::spawn(move || {
        let res = app_b.shutdown();
        let _ = res_b_tx.send(res);
    });

    let a_out = res_a_rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("with_store callback deadlocked against concurrent shutdown");
    let b_out = res_b_rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("shutdown deadlocked against concurrent with_store callback");
    assert!(a_out.is_ok(), "with_store callback failed: {a_out:?}");
    assert!(b_out.is_ok(), "shutdown failed: {b_out:?}");
}

#[tokio::test]
async fn p1_08_removal_plan_mirrors_go_rejects_stale_id_and_enforces_critical_consent() {
    let fe = make_engines();
    let rt = fe.runtime;
    let cancel = CancellationToken::new();

    let held_storj = HeldSlug::mint_for_test("storj");
    let mut storj_spec = deploy_spec("storj", "storjlabs/storagenode:latest", 1);
    storj_spec.mounts = vec![
        MountSpec {
            source: "storj-identity".to_owned(),
            target: "/app/identity".to_owned(),
            read_only: false,
            kind: "volume".to_owned(),
        },
        MountSpec {
            source: "/host/logs".to_owned(),
            target: "/var/log".to_owned(),
            read_only: false,
            kind: "bind".to_owned(),
        },
    ];
    let deployed = rt
        .deploy(
            &held_storj,
            &storj_spec,
            open_gate(),
            &|_| {},
            cancel.clone(),
        )
        .await
        .unwrap();

    // Unknown catalog (critical = None) marks every named volume critical and catalog_known = false.
    let unknown_plan = rt
        .plan_removal("storj", None, cancel.clone())
        .await
        .unwrap();
    assert!(!unknown_plan.catalog_known);
    assert_eq!(unknown_plan.container_id, deployed.container_id);
    assert_eq!(unknown_plan.volumes.len(), 1);
    assert!(unknown_plan.has_critical());
    assert_eq!(unknown_plan.binds.len(), 1);

    // Known catalog with matching critical path.
    let mut crit = BTreeMap::new();
    crit.insert(
        "/app/identity".to_owned(),
        "Node identity keypair".to_owned(),
    );
    let plan = rt
        .plan_removal("storj", Some(&crit), cancel.clone())
        .await
        .unwrap();
    assert!(plan.catalog_known);
    assert!(plan.has_critical());
    assert_eq!(plan.volumes[0].holds, "Node identity keypair");

    // Deleting data without allow_critical is refused.
    let mut no_consent = RemoveOptions::default();
    no_consent.delete_data = true;
    no_consent.allow_critical = false;
    let err = rt
        .remove(&held_storj, &plan, 1, no_consent, cancel.clone())
        .await
        .unwrap_err();
    assert!(matches!(err, ContainerError::Conflict(_)));

    // Stale container ID is rejected.
    let mut stale_plan = plan.clone();
    stale_plan.container_id = "fake-stale-id".to_owned();
    let stale_err = rt
        .remove(
            &held_storj,
            &stale_plan,
            1,
            RemoveOptions::default(),
            cancel.clone(),
        )
        .await
        .unwrap_err();
    assert!(matches!(stale_err, ContainerError::Conflict(_)));

    // With explicit allow_critical and matching container ID, removal succeeds.
    let mut allow_opts = RemoveOptions::default();
    allow_opts.delete_data = true;
    allow_opts.allow_critical = true;
    allow_opts.stop_timeout_secs = Some(300);
    allow_opts.container_id = Some(deployed.container_id);
    allow_opts.critical = Some(crit);
    rt.remove(&held_storj, &plan, 1, allow_opts, cancel)
        .await
        .unwrap();
}

/// P2-4: After a successful Leave publish, delete the old pairing keychain slot
/// (and empty new slot), the legacy key files and the shared legacy keychain accounts
/// (Go pairing.go:114-129).
#[tokio::test]
async fn p2_04_leave_deletes_old_keychain_slot_legacy_key_files_and_shared_legacy_entries() {
    use cashpilot_desktop_runtime::config::{DesktopConfig, PAIRING_FILE, Pairing};
    use cashpilot_desktop_runtime::keychain::{
        ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER, ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT,
        KEYRING_SERVICE, Secret,
    };

    let dir = TempDir::new().unwrap();
    let fe = make_engines();
    let keychain = Arc::clone(&fe.keychain);

    // Seed a live follower pairing in slot 0 (alternate = false) with a worker credential
    // plus legacy keychain entries and legacy fallback files.
    let pairing = Pairing {
        revision: "rev-live-1".to_owned(),
        server_url: "https://hub.example.test:8443".to_owned(),
        suspended: false,
        alternate: false,
        firewall_program: String::new(),
        remove_firewall: false,
    };
    std::fs::write(
        dir.path().join(PAIRING_FILE),
        serde_json::to_vec_pretty(&pairing).unwrap(),
    )
    .unwrap();
    let cfg = DesktopConfig {
        mode: "follower".to_owned(),
        upstream_url: pairing.server_url.clone(),
        pairing_revision: pairing.revision.clone(),
        first_run_complete: true,
        ..DesktopConfig::default()
    };
    cashpilot_desktop_runtime::config::save_config(dir.path(), &cfg).unwrap();

    cashpilot_desktop_app::publish_pairing_credential(
        dir.path(),
        keychain.as_ref(),
        false,
        &pairing.revision,
        &format!("wk-{}", "live-val"),
        &format!("en-{}", "live-val"),
    )
    .unwrap();
    keychain
        .set(
            KEYRING_SERVICE,
            ACCOUNT_LEGACY_ENROL,
            &Secret::new(format!("leg-{}", "enrol")),
        )
        .unwrap();
    keychain
        .set(
            KEYRING_SERVICE,
            ACCOUNT_LEGACY_WORKER,
            &Secret::new(format!("leg-{}", "worker")),
        )
        .unwrap();
    let app = DesktopApp::new(fe.engines, Arc::new(RecordingEventSink::new()));
    app.startup(StartupOptions::new(dir.path())).unwrap();

    // Plant legacy files after startup (e.g. from a 1.x downgrade) so Leave must retire them.
    for legacy_file in [
        ".upstream_enrolment_key",
        ".upstream_worker_key",
        ".upstream_worker_key.generation",
    ] {
        std::fs::write(dir.path().join(legacy_file), "legacy").unwrap();
    }

    // Perform Leave by clearing upstreamUrl.
    let mut vals = BTreeMap::new();
    vals.insert("upstreamUrl".to_owned(), String::new());
    app.save_settings(&vals).await.unwrap();

    // The old owned pairing slot, the empty new slot and the legacy files are gone.
    assert!(
        keychain.get(KEYRING_SERVICE, ACCOUNT_PAIRING).is_err(),
        "old pairing slot must be deleted after Leave"
    );
    assert!(
        keychain.get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT).is_err(),
        "empty new pairing slot must not hold a credential after Leave"
    );
    // Go deletes the shared pre-revision accounts on every publication
    // (pairing.go:118-123), so no other data folder can carry them over.
    assert!(
        keychain.get(KEYRING_SERVICE, ACCOUNT_LEGACY_ENROL).is_err(),
        "the shared legacy enrolment entry must be deleted after Leave"
    );
    assert!(
        keychain
            .get(KEYRING_SERVICE, ACCOUNT_LEGACY_WORKER)
            .is_err(),
        "the shared legacy worker entry must be deleted after Leave"
    );
    for legacy_file in [
        ".upstream_enrolment_key",
        ".upstream_worker_key",
        ".upstream_worker_key.generation",
    ] {
        assert!(
            !dir.path().join(legacy_file).exists(),
            "legacy file {legacy_file} must be removed after Leave"
        );
    }
}

/// P2-A: First pairing save must leave an existing `server-commands-firewall.json`
/// byte-identical until B19e ports Go's `retireFirewallPrompt`.
#[tokio::test]
async fn p2_a_first_pairing_save_leaves_firewall_prompt_untouched() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);

    let fw_path = dir.path().join("server-commands-firewall.json");
    let original_bytes =
        br#"{"program":"C:\\Program Files\\CashPilot\\cashpilot.exe","port":8443}"#;
    std::fs::write(&fw_path, original_bytes).unwrap();

    let mut vals = BTreeMap::new();
    vals.insert(
        "upstreamUrl".to_owned(),
        "https://hub.example.test:8443".to_owned(),
    );
    app.save_settings(&vals).await.unwrap();

    let after = std::fs::read(&fw_path).expect("server-commands-firewall.json must not be deleted");
    assert_eq!(
        after.as_slice(),
        original_bytes,
        "server-commands-firewall.json must remain byte-identical on first pairing save"
    );
}

#[tokio::test]
async fn p2_n1_lead_without_worker_keeps_fleet_server_choice_on_publish() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    app.complete_onboarding().unwrap();

    let values = BTreeMap::from([
        ("upstreamKey".to_owned(), String::new()),
        ("fleetServerEnabled".to_owned(), "true".to_owned()),
    ]);
    app.save_settings(&values).await.unwrap();

    let (cfg, _) = cashpilot_desktop_runtime::config::load_config(dir.path()).unwrap();
    assert_eq!(cfg.mode, "lead");
    assert!(!cfg.pairing_revision.is_empty());
    assert!(cfg.fleet_server_enabled);
}

#[tokio::test]
async fn p3_follower_can_enable_fleet_server_when_leaving() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    let join = BTreeMap::from([(
        "upstreamUrl".to_owned(),
        "https://hub.example.test:8443".to_owned(),
    )]);
    let joined = app.save_settings(&join).await.unwrap();
    assert_eq!(joined.config.mode, "follower");

    let leave = BTreeMap::from([
        ("upstreamUrl".to_owned(), String::new()),
        ("fleetServerEnabled".to_owned(), "true".to_owned()),
    ]);
    app.save_settings(&leave).await.unwrap();

    let (cfg, _) = cashpilot_desktop_runtime::config::load_config(dir.path()).unwrap();
    assert_eq!(cfg.mode, "lead");
    assert!(cfg.fleet_server_enabled);
}

/// P3-C: A pairing save that keeps a server or key must retain the new credential
/// in the new keychain slot and clear the old slot.
#[tokio::test]
async fn p3_c_publish_keeps_new_keychain_slot_and_clears_old_slot() {
    use cashpilot_desktop_runtime::config::{
        DesktopConfig, PAIRING_FILE, Pairing, PairingCredential,
    };
    use cashpilot_desktop_runtime::keychain::{
        ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT, KEYRING_SERVICE,
    };

    let dir = TempDir::new().unwrap();
    let fe = make_engines();
    let keychain = Arc::clone(&fe.keychain);

    // Seed an existing pairing in slot 0 (alternate = false).
    let prev_pairing = Pairing {
        revision: "rev-prev-1".to_owned(),
        server_url: "https://old-hub.example.test:8443".to_owned(),
        suspended: false,
        alternate: false,
        firewall_program: String::new(),
        remove_firewall: false,
    };
    std::fs::write(
        dir.path().join(PAIRING_FILE),
        serde_json::to_vec_pretty(&prev_pairing).unwrap(),
    )
    .unwrap();
    let cfg = DesktopConfig {
        mode: "follower".to_owned(),
        upstream_url: prev_pairing.server_url.clone(),
        pairing_revision: prev_pairing.revision.clone(),
        first_run_complete: true,
        ..DesktopConfig::default()
    };
    cashpilot_desktop_runtime::config::save_config(dir.path(), &cfg).unwrap();
    cashpilot_desktop_app::publish_pairing_credential(
        dir.path(),
        keychain.as_ref(),
        false,
        &prev_pairing.revision,
        &format!("wk-{}", "old-slot"),
        "",
    )
    .unwrap();

    let app = DesktopApp::new(fe.engines, Arc::new(RecordingEventSink::new()));
    app.startup(StartupOptions::new(dir.path())).unwrap();

    // Update upstreamUrl (without enrolment key, so publish_pairing_locked runs directly).
    let mut vals = BTreeMap::new();
    vals.insert(
        "upstreamUrl".to_owned(),
        "https://new-hub.example.test:8443".to_owned(),
    );
    app.save_settings(&vals).await.unwrap();

    let saved: Pairing =
        serde_json::from_slice(&std::fs::read(dir.path().join(PAIRING_FILE)).unwrap()).unwrap();
    assert!(
        saved.alternate,
        "next revision should flip to alternate slot"
    );

    let new_secret = keychain
        .get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT)
        .expect("new keychain slot must retain the published credential");
    let new_cred: PairingCredential = serde_json::from_str(new_secret.expose()).unwrap();
    assert_eq!(new_cred.revision, saved.revision);

    assert!(
        keychain.get(KEYRING_SERVICE, ACCOUNT_PAIRING).is_err(),
        "old keychain slot must be cleared after publish"
    );
}

/// P3-E: Publishing a new pairing revision drops `firewall_program` (matching Go `pairing.go:83-88`)
/// while preserving `remove_firewall: true` when the previous revision recorded a program.
#[tokio::test]
async fn p3_e_publish_drops_firewall_program_and_keeps_remove_firewall() {
    use cashpilot_desktop_runtime::config::{DesktopConfig, PAIRING_FILE, Pairing};

    let dir = TempDir::new().unwrap();
    let prev_pairing = Pairing {
        revision: "rev-fw-1".to_owned(),
        server_url: "https://old-hub.example.test:8443".to_owned(),
        suspended: false,
        alternate: false,
        firewall_program: r"C:\Program Files\CashPilot\cashpilot.exe".to_owned(),
        remove_firewall: false,
    };
    std::fs::write(
        dir.path().join(PAIRING_FILE),
        serde_json::to_vec_pretty(&prev_pairing).unwrap(),
    )
    .unwrap();
    let cfg = DesktopConfig {
        mode: "follower".to_owned(),
        upstream_url: prev_pairing.server_url.clone(),
        pairing_revision: prev_pairing.revision.clone(),
        first_run_complete: true,
        ..DesktopConfig::default()
    };
    cashpilot_desktop_runtime::config::save_config(dir.path(), &cfg).unwrap();
    start_current(dir.path());

    let (app, _) = started_app(&dir);
    let mut vals = BTreeMap::new();
    vals.insert(
        "upstreamUrl".to_owned(),
        "https://new-hub.example.test:8443".to_owned(),
    );
    app.save_settings(&vals).await.unwrap();

    let saved: Pairing =
        serde_json::from_slice(&std::fs::read(dir.path().join(PAIRING_FILE)).unwrap()).unwrap();
    assert!(
        saved.firewall_program.is_empty(),
        "new pairing revision must drop firewall_program, got {:?}",
        saved.firewall_program
    );
    assert!(
        saved.remove_firewall,
        "remove_firewall must stay true when previous revision had firewall_program"
    );
}

/// Whether the loop of the LAN fence checks it at once. This takes that away.
async fn fence_is_due(app: &DesktopApp) -> bool {
    let due = app.due().fence.notified();
    let due = tokio::time::timeout(std::time::Duration::ZERO, due);
    due.await.is_ok()
}

#[tokio::test]
async fn p1_09_domain_providers_post_save_hook_and_reconcile() {
    let dir = TempDir::new().unwrap();
    let fe = make_engines();
    fe.catalog.set_entries(vec![catalog_meta(
        "pawns",
        "Pawns",
        "iproyal/pawns-cli:2.0",
        "pawns",
        vec!["email"],
        None,
    )]);
    let events = Arc::new(RecordingEventSink::new());
    let scheduler = Arc::clone(&fe.scheduler);
    let upstream = Arc::clone(&fe.upstream);
    let app = DesktopApp::new(fe.engines, Arc::clone(&events) as Arc<_>);
    app.startup(StartupOptions::new(dir.path())).unwrap();

    let hook_fired = Arc::new(AtomicBool::new(false));
    let hook_flag = Arc::clone(&hook_fired);
    app.register_post_save_hook(move |outcome| {
        if outcome.interval_changed && outcome.isolation_changed {
            hook_flag.store(true, Ordering::SeqCst);
        }
    });

    // CatalogProvider populates collectors in GetSettingsState even when StartupOptions.catalog_meta was empty.
    let settings = app.get_settings_state().unwrap();
    assert_eq!(settings.collectors.len(), 1);
    assert_eq!(settings.collectors[0].slug, "pawns");

    // Saving interval + isolation notifies SchedulerProvider, UpstreamProvider, post_save_hook,
    // and has the loop of the fence check it at once. That says a failure (desktop-start).
    let mut vals = BTreeMap::new();
    vals.insert("collectIntervalMinutes".to_owned(), "25".to_owned());
    vals.insert("isolation".to_owned(), "on".to_owned());
    app.save_settings(&vals).await.unwrap();

    assert!(hook_fired.load(Ordering::SeqCst));
    assert_eq!(scheduler.calls().len(), 1);
    assert!(scheduler.calls()[0].0.interval_changed);
    assert_eq!(scheduler.calls()[0].1, 25);
    assert_eq!(upstream.calls().len(), 1);
    assert!(fence_is_due(&app).await);
}

#[test]
fn p1_10_debug_redacts_env_values_and_secrets_sentinel() {
    let sentinel = format!("SENTINEL-{}-{}", "debug-leak", 99123);

    let mut opts = StartupOptions::new("/tmp/never-used");
    opts.env
        .insert("CASHPILOT_TEST_VAR".to_owned(), sentinel.clone());
    let opts_dbg = format!("{opts:?}");
    assert!(opts_dbg.contains("CASHPILOT_TEST_VAR"));
    assert!(
        !opts_dbg.contains(&sentinel),
        "StartupOptions Debug leaked env value: {opts_dbg}"
    );

    let mut spec = DeploySpec::default();
    spec.slug = "pawns".to_owned();
    spec.env.insert("EARNER_CRED".to_owned(), sentinel.clone());
    let spec_dbg = format!("{spec:?}");
    assert!(spec_dbg.contains("EARNER_CRED"));
    assert!(
        !spec_dbg.contains(&sentinel),
        "DeploySpec Debug leaked env value: {spec_dbg}"
    );

    let mut req = JoinRequest::new("https://pilot.example.com", sentinel.clone());
    req.block = format!("block-{sentinel}");
    let req_dbg = format!("{req:?}");
    assert!(
        !req_dbg.contains(&sentinel),
        "JoinRequest Debug leaked key or block: {req_dbg}"
    );
}

#[tokio::test]
async fn p1_12_startup_uses_verified_master_key_resolver_over_wrong_keychain_entry() {
    let dir = TempDir::new().unwrap();
    let real_key = derived_master_key(&["b19a", "p1", "12", "real", "key"].join("-"));
    let wrong_key = derived_master_key(&["b19a", "p1", "12", "wrong", "key"].join("-"));

    // Seed a SQLite store with a credential encrypted under `real_key`, write `real_key`
    // into `.credential_key`, and plant `wrong_key` in the fake keychain.
    let mut store =
        cashpilot_store_desktop::Store::open_with_accounts(dir.path().join("data")).unwrap();
    let mut creds = BTreeMap::new();
    let val = format!("val-{}", "preserved");
    creds.insert("account".to_owned(), val.clone());
    save_credentials(&mut store, &real_key, "pawns", &creds).unwrap();
    store.close().unwrap();

    std::fs::write(
        dir.path().join(".credential_key"),
        base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            real_key.as_bytes(),
        ),
    )
    .unwrap();

    let fe = make_engines();
    fe.keychain
        .set(
            KEYRING_SERVICE,
            ACCOUNT_MASTER_KEY,
            &Secret::new(base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                wrong_key.as_bytes(),
            )),
        )
        .unwrap();

    // B17c's verified resolver must reject `wrong_key`, select `real_key` from `.credential_key`,
    // and decrypt the stored credential cleanly.
    let app = DesktopApp::new(fe.engines, Arc::new(RecordingEventSink::new()));
    app.startup(start_current(dir.path())).unwrap();
    let got = app.get_credentials("pawns").unwrap();
    assert_eq!(got.get("account"), Some(&val));
}

#[tokio::test]
async fn p1_11_full_fr_locale_map_and_saved_language_overrides_os_on_restart() {
    let fr = cashpilot_desktop_app::i18n::messages_for("fr").expect("fr map");
    let es = cashpilot_desktop_app::i18n::messages_for("es").expect("es map");
    let de = cashpilot_desktop_app::i18n::messages_for("de").expect("de map");
    // 2,835 Go filtered keys + 15 4.0-only Settings keys = 2,850.
    assert!(
        fr.len() >= 2835,
        "expected full Go fr map (>= 2835 keys), got {}",
        fr.len()
    );
    assert!(es.len() >= 2835, "es has {} keys", es.len());
    assert!(de.len() >= 2835, "de has {} keys", de.len());
    assert!(
        fr.contains_key("time.justNow"),
        "full fr map must include frontend key time.justNow"
    );
    assert!(fr.values().all(|v| !v.is_empty()));

    // Saved language ("fr") must win over OS language ("de-DE") after a full restart,
    // and tray labels must match the saved language.
    let dir = TempDir::new().unwrap();
    let fe1 = make_engines();
    let kc = Arc::clone(&fe1.keychain);
    let app1 = DesktopApp::new(fe1.engines, Arc::new(RecordingEventSink::new()));
    let mut opts1 = StartupOptions::new(dir.path());
    opts1.os_locales = vec!["de-DE".to_owned()];
    app1.startup(opts1).unwrap();
    app1.set_language("fr", &[]).unwrap();
    app1.shutdown().unwrap();

    let mut fe2 = make_engines();
    fe2.engines.keychain = kc;
    let app2 = DesktopApp::new(fe2.engines, Arc::new(RecordingEventSink::new()));
    let mut opts2 = StartupOptions::new(dir.path());
    opts2.os_locales = vec!["de-DE".to_owned()];
    app2.startup(opts2).unwrap();

    assert_eq!(app2.active_locale().as_deref(), Some("fr"));
    let plan = app2.dom_ready(Some((1280, 800)));
    assert_eq!(
        (plan.tray_show_label, plan.tray_quit_label),
        cashpilot_desktop_app::tray_labels_for("fr")
    );
}

#[tokio::test]
async fn p2_14_fleet_url_for_ipv6_wildcard_localhost_and_ip_checks_networks_null() {
    use cashpilot_desktop_app::{fleet_url_for, join_host_port};

    assert_eq!(
        fleet_url_for(&join_host_port("::1", 8085), || "192.168.1.50".to_owned()),
        "http://[::1]:8085"
    );
    assert_eq!(
        fleet_url_for(&join_host_port("0.0.0.0", 8085), || {
            "192.168.1.50".to_owned()
        }),
        "http://192.168.1.50:8085"
    );
    assert_eq!(
        fleet_url_for(&join_host_port("0.0.0.0", 8085), String::new),
        "http://127.0.0.1:8085"
    );
    assert_eq!(
        fleet_url_for(&join_host_port("::", 8085), || "10.0.0.9".to_owned()),
        "http://10.0.0.9:8085"
    );
    assert_eq!(
        fleet_url_for(&join_host_port("localhost", 8085), || {
            "192.168.1.50".to_owned()
        }),
        "http://localhost:8085"
    );

    // End-to-end SettingsState with IPv6 bind and `ipChecks.networks == null`.
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    let mut vals = BTreeMap::new();
    vals.insert("fleetBindAddress".to_owned(), "::1".to_owned());
    let state = app.save_settings(&vals).await.unwrap();
    let ui_url = state
        .environment
        .iter()
        .find(|r| r.key == "fleetUiUrl")
        .unwrap();
    assert_eq!(ui_url.value, "http://[::1]:8085");

    let json = serde_json::to_value(&state).unwrap();
    let none = serde_json::json!({ "present": false, "ageSeconds": null, "rows": null });
    assert_eq!(json["ipChecks"]["networks"], none);
}

#[tokio::test]
async fn p2_15_noop_credential_save_and_absent_delete_do_not_move_cutoff() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);

    let cutoff_count = |app: &DesktopApp| -> i64 {
        app.with_store(|st| {
            st.connection()
                .query_row("SELECT COUNT(*) FROM earnings_currency_cutoffs", [], |r| {
                    r.get(0)
                })
                .unwrap()
        })
        .unwrap()
    };

    // Deleting an absent slug and saving an empty map for a new slug must add 0 cutoff rows.
    app.delete_credentials("absent-slug").unwrap();
    app.save_credentials("new-empty-slug", &BTreeMap::new())
        .unwrap();
    assert_eq!(cutoff_count(&app), 0);

    let insert_earning = |app: &DesktopApp| -> i64 {
        app.with_store_mut(|st| {
            st.write(|tx| {
                tx.execute(
                    "INSERT INTO earnings(platform, balance, currency, created_at)
                     VALUES ('pawns', 1.0, 'USD', datetime('now'))",
                    [],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .unwrap()
        })
        .unwrap()
    };
    let after_id = |app: &DesktopApp| -> i64 {
        app.with_store(|st| {
            st.connection()
                .query_row(
                    "SELECT after_id FROM earnings_currency_cutoffs WHERE platform = 'pawns'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .unwrap()
    };

    // Saving a real credential inserts 1 cutoff row at the current last earning (none yet).
    let mut creds = BTreeMap::new();
    creds.insert("user".to_owned(), format!("u-{}", "cutoff-test"));
    app.save_credentials("pawns", &creds).unwrap();
    assert_eq!(cutoff_count(&app), 1);
    assert_eq!(after_id(&app), 0);

    // Deleting an existing non-empty credential moves the cutoff to the newest earning.
    let first = insert_earning(&app);
    app.delete_credentials("pawns").unwrap();
    assert_eq!(cutoff_count(&app), 1);
    assert_eq!(after_id(&app), first);

    // A second delete of the now-absent credential is a no-op and leaves the cutoff alone.
    let second = insert_earning(&app);
    assert!(second > first);
    app.delete_credentials("pawns").unwrap();
    assert_eq!(cutoff_count(&app), 1);
    assert_eq!(after_id(&app), first);
}

#[test]
fn p2_16_device_hostname_uses_gethostname_and_is_non_empty() {
    let h = cashpilot_desktop_app::device_hostname();
    assert!(!h.trim().is_empty());
}

#[test]
fn p2_17_path_escape_encodes_comma_slash_semicolon_and_question() {
    let meta = vec![catalog_meta(
        "pawns",
        "Pawns",
        "iproyal/pawns-cli:1.0",
        "pawns",
        vec![],
        Some(DeviceLinkMeta {
            id_env: "DEV_ID".to_owned(),
            steps: "Open dashboard".to_owned(),
            url: "https://example.com/devices/${DEV_ID}".to_owned(),
        }),
    )];
    let deployments = vec![cashpilot_desktop_app::DeploymentRecord {
        slug: "pawns".to_owned(),
        name: "cashpilot-pawns".to_owned(),
        ..Default::default()
    }];
    let mut unlinked = BTreeMap::new();
    unlinked.insert("pawns".to_owned(), vec!["dev,1/a;b?c".to_owned()]);

    let notices =
        cashpilot_desktop_app::build_notifications(&cashpilot_desktop_app::NotificationInputs {
            locale: "en",
            runtime: &RuntimeStatus {
                available: true,
                ..RuntimeStatus::default()
            },
            joined: false,
            deployments: &deployments,
            outdated_slugs: &[],
            catalog_meta: &meta,
            earnings: &[],
            unlinked_devices: &unlinked,
            running_device_ids: &BTreeMap::new(),
            pending_device_links: &[],
            reminders: &[],
            stalls: &[],
            unsettled: &[],
            told: &[],
        });
    let msg = &notices[0].message;
    assert!(
        msg.contains("https://example.com/devices/dev%2C1%2Fa%3Bb%3Fc"),
        "expected comma/slash/semicolon/question encoded in URL, got: {msg}"
    );
}

#[test]
fn p2_18_i18n_icu_plural_and_select_match_go_vectors_json() {
    let raw = include_str!("../../i18n/tests/desktop_vectors.json");
    let doc: serde_json::Value = serde_json::from_str(raw).unwrap();
    let format_cases = doc["format"].as_array().unwrap();
    assert!(!format_cases.is_empty());
    for case in format_cases {
        let locale = case["locale"].as_str().unwrap();
        let msg = case["msg"].as_str().unwrap();
        let want = case["want"].as_str().unwrap();
        let got = cashpilot_desktop_app::i18n::format(locale, msg, &case["args"]);
        assert_eq!(got, want, "vector failed for locale={locale} msg={msg:?}");
    }

    // Also verify real embedded Go keys that use ICU plural/select.
    let one = cashpilot_desktop_app::i18n::t_params(
        "en",
        "go.app.uninstall.containersRemoved",
        &serde_json::json!({ "n": 1 }),
    );
    let many = cashpilot_desktop_app::i18n::t_params(
        "en",
        "go.app.uninstall.containersRemoved",
        &serde_json::json!({ "n": 3 }),
    );
    assert!(!one.contains("{n,"), "ICU plural was not formatted: {one}");
    assert!(
        !many.contains("{n,"),
        "ICU plural was not formatted: {many}"
    );
    assert_ne!(one, many);
}

#[tokio::test]
async fn p2_19_settings_4_0_rows_localized_in_all_20_locales() {
    let keys = [
        "go.app.settings.isolation.help",
        "go.app.settings.proxiedOnly.label",
        "go.app.settings.proxiedOnly.help",
        "go.app.settings.earnerSecrets.label",
        "go.app.settings.earnerSecrets.help",
        "go.app.settings.pidsLimit.label",
        "go.app.settings.pidsLimit.help",
        "go.app.settings.tunnelImage.label",
        "go.app.settings.tunnelImage.help",
        "go.app.settings.earnfmSupabaseAnonKey.label",
        "go.app.settings.earnfmSupabaseAnonKey.help",
        "go.app.settings.repocketFirebaseKey.label",
        "go.app.settings.repocketFirebaseKey.help",
    ];
    for lang in shipped_languages() {
        // `t` falls back to English, so check each locale's own table first: a missing
        // translation must fail here, not pass through the English text.
        let own = cashpilot_desktop_app::i18n::messages_for(&lang.code);
        for key in keys {
            if let Some(own) = &own {
                let entry = own
                    .get(key)
                    .unwrap_or_else(|| panic!("missing key {key} in locale {}", lang.code));
                assert!(
                    !entry.trim().is_empty(),
                    "empty key {key} in locale {}",
                    lang.code
                );
            }
            let text = cashpilot_desktop_app::i18n::t(&lang.code, key, &[]);
            assert_ne!(text, key, "missing key {key} in locale {}", lang.code);
            assert!(!text.trim().is_empty());
        }
    }

    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    app.set_language("fr", &[]).unwrap();
    let fr_settings = app.get_settings_state().unwrap();
    let row = fr_settings
        .environment
        .iter()
        .find(|r| r.key == "earnerSecrets")
        .unwrap();
    assert_ne!(row.label, "Earner secrets delivery");
    assert_ne!(
        row.help,
        "How earner credentials are delivered to containers (file or env)."
    );
}

#[tokio::test]
async fn freeze_held_slug_and_bound_session_contract() {
    let fe = make_engines();
    let rt = fe.runtime;
    let cancel = CancellationToken::new();
    let locker = SlugLocker::new();

    let (held_pawns, guard_pawns) = locker.try_lock("pawns").unwrap();
    // Double-locking the same slug must fail with Busy (mirrors Go slughold.ErrBusy).
    assert!(matches!(
        locker.try_lock("pawns"),
        Err(ContainerError::Busy(_))
    ));

    // Wrong-slug proof must be rejected on mutating operations with NotHeld.
    let wrong_slug = HeldSlug::mint_for_test("other");
    let err = rt
        .deploy(
            &wrong_slug,
            &deploy_spec("pawns", "iproyal/pawns-cli:latest", 1),
            open_gate(),
            &|_| {},
            cancel.clone(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ContainerError::NotHeld(_)));

    // Valid held-slug proof succeeds for primary + copy 2.
    rt.deploy(
        &held_pawns,
        &deploy_spec("pawns", "iproyal/pawns-cli:latest", 1),
        open_gate(),
        &|_| {},
        cancel.clone(),
    )
    .await
    .unwrap();
    rt.deploy(
        &held_pawns,
        &deploy_spec("pawns", "iproyal/pawns-cli:latest", 2),
        open_gate(),
        &|_| {},
        cancel.clone(),
    )
    .await
    .unwrap();

    // Open one checked session and run copies, remove_copy, remove_all_proxied, and remove through it.
    let session = rt.open_session(cancel.clone()).await.unwrap();
    assert!(!session.session_id().is_empty());
    assert_eq!(
        session.copies("pawns", cancel.clone()).await.unwrap(),
        vec![2]
    );
    session
        .remove_copy(&held_pawns, "pawns", 2, 10, &[], None, cancel.clone())
        .await
        .unwrap();
    assert!(
        session
            .copies("pawns", cancel.clone())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        session
            .remove_all_proxied(&held_pawns, "pawns", None, cancel.clone())
            .await
            .unwrap()
            .is_empty()
    );
    let plan = rt
        .plan_removal("pawns", Some(&BTreeMap::new()), cancel.clone())
        .await
        .unwrap();
    session
        .remove(
            &held_pawns,
            &plan,
            1,
            RemoveOptions::default(),
            cancel.clone(),
        )
        .await
        .unwrap();
    assert!(rt.list(cancel.clone()).await.unwrap().is_empty());

    // Dropping the guard releases the hold; reusing the released token is rejected with NotHeld.
    drop(guard_pawns);
    let released_err = rt
        .deploy(
            &held_pawns,
            &deploy_spec("pawns", "iproyal/pawns-cli:latest", 1),
            open_gate(),
            &|_| {},
            cancel,
        )
        .await
        .unwrap_err();
    assert!(matches!(released_err, ContainerError::NotHeld(_)));
}

#[tokio::test]
async fn freeze_pairing_enroller_block_worker_and_join_result() {
    let enroller = FakePairingEnroller::succeeding();
    let mut expected = JoinResult::default();
    expected.ok = true;
    expected.code = "ok".to_owned();
    expected.server_url = "https://hub.example.test:8443".to_owned();
    expected.server_host = "hub.example.test".to_owned();
    expected.name = "macmini-node".to_owned();
    expected.worker_id = 42;
    expected.hub_was_on = true;
    expected.hub_devices = vec!["nuc-1".to_owned(), "phone-1".to_owned()];
    expected.server_commands_on = true;
    enroller.set_result(Ok(expected.clone()));

    let mut req = JoinRequest::from_block(format!("block-{}", "paste-val"));
    req.url = "https://hub.example.test:8443".to_owned();
    let worker_val = format!("wk-{}", "carryover");
    let got = enroller
        .enrol(&req, None, Some(&worker_val), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(got, expected);
    assert_eq!(
        enroller.calls(),
        vec!["enrol:https://hub.example.test:8443:with-worker".to_owned()]
    );

    let json = serde_json::to_value(&got).unwrap();
    assert_eq!(json["serverUrl"], "https://hub.example.test:8443");
    assert_eq!(json["serverHost"], "hub.example.test");
    assert_eq!(json["workerId"], 42);
    assert_eq!(json["hubWasOn"], true);
    assert_eq!(json["hubDevices"], serde_json::json!(["nuc-1", "phone-1"]));
    assert_eq!(json["serverCommandsOn"], true);
}

#[tokio::test]
async fn p3_fixes_first_slot_registrar_and_per_app_store_guard() {
    use cashpilot_desktop_app::{RegistrarError, UnavailableServiceRegistrar};

    // P3-3: UnavailableServiceRegistrar::status returns Unsupported, not installed: false.
    let def = ServiceDefinition {
        label: "com.cashpilot.helper".to_owned(),
        scope: ServiceScope::User,
        exec_path: "/usr/bin/cashpilot".to_owned(),
        args: Vec::new(),
        trigger: ServiceTrigger::Login,
        log_dir: None,
    };
    let status_err = UnavailableServiceRegistrar
        .status(&def, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(status_err, RegistrarError::Unsupported(_)));

    // P3-2: First publication (no prior pairing.json) uses alternate = true (Go pairing.go:86).
    let dir1 = TempDir::new().unwrap();
    let (app1, _) = started_app(&dir1);
    let mut vals = BTreeMap::new();
    vals.insert(
        "upstreamUrl".to_owned(),
        "https://hub.example.test:8443".to_owned(),
    );
    app1.save_settings(&vals).await.unwrap();
    let pairing: cashpilot_desktop_runtime::config::Pairing = serde_json::from_slice(
        &std::fs::read(
            dir1.path()
                .join(cashpilot_desktop_runtime::config::PAIRING_FILE),
        )
        .expect("pairing.json must exist after first publish"),
    )
    .unwrap();
    assert!(
        pairing.alternate,
        "first publication must use alternate = true matching Go !current.Alternate"
    );

    // P3-5: Holding app1's store lock does not falsely block app2 on the same thread.
    let dir2 = TempDir::new().unwrap();
    let (app2, _) = started_app(&dir2);
    let cross_app = app1.with_store(|_| app2.with_store(|_| 42usize)).unwrap();
    assert_eq!(cross_app, Ok(42));
}

fn started_with_env(dir: &TempDir, raw: &str) -> DesktopApp {
    let app = DesktopApp::new(make_engines().engines, Arc::new(RecordingEventSink::new()));
    let mut opts = StartupOptions::new(dir.path());
    opts.os_locales = vec!["en-US".to_owned()];
    opts.env
        .insert("CASHPILOT_PROXIED_ONLY".to_owned(), raw.to_owned());
    app.startup(opts).expect("startup succeeds");
    app
}

fn set_route(app: &DesktopApp, slug: &str, proxy: i64) {
    app.with_store(|store| {
        store
            .connection()
            .execute(
                "INSERT OR REPLACE INTO routes (slug, proxy_id, created_at) VALUES (?1, ?2, '')",
                rusqlite::params![slug, proxy],
            )
            .unwrap();
    })
    .unwrap();
}

fn refusal(app: &DesktopApp, slug: &str, leaving: Option<i64>) -> Option<&'static str> {
    app.direct_start_allowed(slug, leaving)
        .err()
        .map(|e| e.code)
}

/// While the Secure VM of this computer is this user's, its earners start in it or nowhere. Every
/// other service starts as before.
#[tokio::test]
async fn an_earner_of_the_secure_vm_does_not_start_on_this_computer() {
    use cashpilot_desktop_app::securevm::{LINUX_VM_SLUGS, LINUX_VM_TAKE_OUT_ONLY, LinuxVmRecord};
    use std::sync::Mutex;
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    let root = TempDir::new().unwrap();
    let path = root.path().join("install.json");
    app.set_secure_vm_record(LinuxVmRecord {
        path: path.clone(),
        uid: 1000,
    });
    assert_eq!(refusal(&app, "packetstream", None), None, "there is no VM");
    for (record, kept) in [
        (r#"{"owner_uid":1000,"phase":"installing"}"#, true),
        (r#"{"owner_uid":1000,"phase":"ready"}"#, true),
        (r#"{"owner_uid":1000,"phase":"removing"}"#, true),
        (r#"{"owner_uid":1000,"phase":"removed"}"#, false),
        (r#"{"owner_uid":1001,"phase":"ready"}"#, false),
        // Nobody can say that it is of another user.
        (r#"{"owner_uid":null,"phase":"ready"}"#, true),
        (r#"{"phase":"of a later version"}"#, true),
        ("[]", true),
        ("{", true),
        ("", true),
    ] {
        std::fs::write(&path, record).unwrap();
        for slug in LINUX_VM_SLUGS {
            let code = refusal(&app, slug, None);
            assert_eq!(code, kept.then_some("in_secure_vm"), "{record} {slug}");
        }
        // One that an earlier version put in may be there still, and nobody says that it is not.
        for slug in LINUX_VM_TAKE_OUT_ONLY {
            let code = refusal(&app, slug, None);
            assert_eq!(code, kept.then_some("secure_vm_silent"), "{record} {slug}");
        }
        assert_eq!(refusal(&app, "honeygain", None), None, "{record}");
    }
    // The VM says what it has: one login runs there or here, never in both.
    std::fs::write(&path, r#"{"owner_uid":1000,"phase":"ready"}"#).unwrap();
    let says = Arc::new(Mutex::new(Some(true)));
    let ask = Arc::clone(&says);
    app.set_in_vm(Arc::new(move |_: &str| *ask.lock().unwrap()));
    for slug in LINUX_VM_TAKE_OUT_ONLY {
        for (inside, code) in [
            (Some(true), Some("in_secure_vm")),
            (None, Some("secure_vm_silent")),
            (Some(false), None),
        ] {
            *says.lock().unwrap() = inside;
            assert_eq!(refusal(&app, slug, None), code, "{slug} {inside:?}");
        }
    }
    // One that the VM has on offer stays out of here whatever the VM says.
    assert_eq!(refusal(&app, "packetstream", None), Some("in_secure_vm"));
    // No confirmed way out of a route lets it start here either, and the user reads why.
    set_route(&app, "packetstream", 3);
    let refused = app
        .direct_start_allowed("packetstream", Some(3))
        .unwrap_err();
    assert!(!refused.is_unknown());
    assert!(refused.message.contains("Secure VM"), "{}", refused.message);
    // A folder in its place cannot be read as a file.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(refusal(&app, "packetstream", None), Some("in_secure_vm"));
}

/// Proxy-only is on when the environment or the saved setting says so, and the start check,
/// the settings row and the app state all give that one answer.
#[tokio::test]
async fn proxied_only_is_on_when_the_environment_or_the_setting_says_so() {
    for (env, saved, want) in [
        ("", "false", false),
        ("", "true", true),
        ("on", "false", true),
        ("on", "true", true),
        ("off", "true", true),
        ("off", "false", false),
    ] {
        let dir = TempDir::new().unwrap();
        // Saved first, without the variable: while it is on, "off" is not taken.
        let (app, _) = started_app(&dir);
        app.save_settings(&BTreeMap::from([("proxiedOnly".into(), saved.into())]))
            .await
            .unwrap();
        app.shutdown().unwrap();
        let app = started_with_env(&dir, env);

        let case = format!("env {env:?}, saved {saved}");
        assert_eq!(app.proxied_only(), Ok(want), "{case}");
        let refused = want.then_some("proxied_only");
        assert_eq!(refusal(&app, "pawns", None), refused, "{case}");
        let state = app.get_app_state().await.unwrap();
        assert_eq!(state.route.proxied_only, want, "{case}");
        let settings = app.get_settings_state().unwrap();
        let row = settings
            .environment
            .iter()
            .find(|r| r.key == "proxiedOnly")
            .unwrap();
        assert_eq!(row.value, want.to_string(), "{case}");
        assert_eq!(row.read_only, env == "on", "{case}");
        // The held value is named as what it is, not as one that this page saved.
        let shown = |key: &str| {
            let rows = &settings.environment;
            rows.iter().find(|r| r.key == key).unwrap().source.clone()
        };
        let like = if env == "on" {
            "runtimeProvider"
        } else {
            "pidsLimit"
        };
        assert_eq!(row.source, shown(like), "{case}");
        assert_eq!(
            row.help.contains("CASHPILOT_PROXIED_ONLY"),
            env == "on",
            "{case}"
        );
    }
}

/// While the environment holds proxy-only on, the Settings screen cannot turn it off, and a
/// save of another setting does not store the held value.
#[tokio::test]
async fn a_held_proxied_only_is_neither_turned_off_nor_stored() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    app.save_settings(&BTreeMap::from([("proxiedOnly".into(), "false".into())]))
        .await
        .unwrap();
    app.shutdown().unwrap();
    let app = started_with_env(&dir, "1");

    let err = app
        .save_settings(&BTreeMap::from([("proxiedOnly".into(), "false".into())]))
        .await
        .unwrap_err();
    assert!(err.contains("CASHPILOT_PROXIED_ONLY"), "{err}");

    app.save_settings(&BTreeMap::from([
        ("proxiedOnly".into(), "true".into()),
        ("collectIntervalMinutes".into(), "45".into()),
    ]))
    .await
    .unwrap();
    let saved = app.live_config().unwrap();
    assert_eq!(saved.collect_interval_minutes, 45);
    assert_eq!(saved.proxied_only, Some(false));
    app.shutdown().unwrap();
}

/// A setting or a route that cannot be read allows no direct start, and both are read anew
/// at each call.
#[test]
fn a_direct_start_needs_a_setting_and_a_route_that_can_be_read() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    let config = dir.path().join("config.json");
    let good = std::fs::read(&config).unwrap();
    assert_eq!(refusal(&app, "pawns", None), None);

    std::fs::write(&config, "{ not json").unwrap();
    assert_eq!(refusal(&app, "pawns", None), Some("setting_unknown"));
    std::fs::remove_file(&config).unwrap();
    assert_eq!(refusal(&app, "pawns", None), Some("setting_unknown"));
    std::fs::write(&config, good).unwrap();
    assert_eq!(refusal(&app, "pawns", None), None);
    // Without a service there is no route to read, also for a user who agreed to leave one.
    for leaving in [None, Some(1)] {
        assert_eq!(refusal(&app, "", leaving), Some("route_unknown"));
    }

    app.with_store(|s| s.connection().execute("DROP TABLE routes", []).unwrap())
        .unwrap();
    assert_eq!(refusal(&app, "pawns", None), Some("route_unknown"));
    app.shutdown().unwrap();
    assert_eq!(refusal(&app, "pawns", None), Some("setting_unknown"));
}

/// What another program that has the store open does when the route is read: it saves
/// proxy-only, then lets go of the store.
static OTHER: std::sync::Mutex<Option<(std::path::PathBuf, Vec<u8>, rusqlite::Connection)>> =
    std::sync::Mutex::new(None);

/// The setting is read after the route, whose read can wait for the store.
#[tokio::test]
async fn a_setting_saved_while_the_route_is_read_counts() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    let config = dir.path().join("config.json");
    for on in ["true", "false"] {
        app.save_settings(&BTreeMap::from([("proxiedOnly".into(), on.into())]))
            .await
            .unwrap();
        if on == "true" {
            let held = std::fs::read(&config).unwrap();
            let path = app
                .with_store(|s| {
                    // Without its WAL a read waits for another writer.
                    let db = s.connection();
                    db.pragma_update(None, "journal_mode", "DELETE").unwrap();
                    db.path().unwrap().to_owned()
                })
                .unwrap();
            let other = rusqlite::Connection::open(path).unwrap();
            *OTHER.lock().unwrap() = Some((config.clone(), held, other));
        }
    }
    assert_eq!(refusal(&app, "pawns", None), None);
    app.with_store(|s| {
        let once_busy = |_| {
            let Some((config, held, other)) = OTHER.lock().unwrap().take() else {
                return false;
            };
            std::fs::write(config, held).unwrap();
            other.execute_batch("COMMIT").is_ok()
        };
        s.connection().busy_handler(Some(once_busy)).unwrap();
    })
    .unwrap();
    let locked = OTHER.lock().unwrap().as_ref().map(|(_, _, other)| {
        other.execute_batch("BEGIN EXCLUSIVE").unwrap();
    });
    assert!(locked.is_some());
    assert_eq!(refusal(&app, "pawns", None), Some("proxied_only"));
    assert!(OTHER.lock().unwrap().is_none(), "the read waited");
}

/// Leaving a route covers the proxy the user agreed to leave, not one recorded since, and it
/// never allows what the setting refuses.
#[tokio::test]
async fn leaving_a_route_covers_that_route_only() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    set_route(&app, "pawns", 3);
    assert_eq!(refusal(&app, "pawns", None), Some("route_locked"));
    assert_eq!(refusal(&app, "pawns", Some(3)), None);
    assert_eq!(refusal(&app, "honeygain", None), None);
    set_route(&app, "pawns", 4);
    assert_eq!(refusal(&app, "pawns", Some(3)), Some("route_locked"));

    app.save_settings(&BTreeMap::from([("proxiedOnly".into(), "true".into())]))
        .await
        .unwrap();
    assert_eq!(refusal(&app, "pawns", Some(4)), Some("proxied_only"));
}
