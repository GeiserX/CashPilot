//! Go-parity tests for all 13 B19a rows (L01–L03, L08–L12, E01, E14, D12, D15, K06)
//! and the four Wave 0 engine traits/fakes, compared against CashPilot-Desktop `9aeb83bc`.

use cashpilot_desktop_app::{
    AppEvent, CatalogEntryMeta, ContainerRuntime, DeploySpec, DesktopApp, ERR_STILL_STARTING,
    Engines, FakeContainerRuntime, FakeFirewall, FakeKeychain, FakeServiceRegistrar, FenceState,
    Firewall, FirewallRuleSpec, Keychain, RecordingEventSink, ReminderItem, RemoveOptions,
    RotatingLogWriter, RuntimeStatus, ServiceRegistrar, StartupOptions, decode_credentials_blob,
    decrypt_field, fit_window, get_credentials, logical_pixels, read_log_tail, save_credentials,
    shipped_languages,
};
use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey};
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_MASTER_KEY, KEYRING_SERVICE, KeychainError, Secret,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;

fn derived_master_key(label: &str) -> MasterKey {
    let digest = Sha256::digest(label.as_bytes());
    MasterKey::from_bytes(&digest).expect("32-byte sha256")
}

fn make_engines() -> (
    Engines,
    Arc<FakeContainerRuntime>,
    Arc<FakeKeychain>,
    Arc<FakeServiceRegistrar>,
    Arc<FakeFirewall>,
) {
    let runtime = Arc::new(FakeContainerRuntime::default());
    let keychain = Arc::new(FakeKeychain::default());
    let registrar = Arc::new(FakeServiceRegistrar::default());
    let firewall = Arc::new(FakeFirewall::default());
    let engines = Engines {
        runtime: Arc::clone(&runtime) as Arc<dyn ContainerRuntime>,
        keychain: Arc::clone(&keychain) as Arc<dyn Keychain>,
        registrar: Arc::clone(&registrar) as Arc<dyn ServiceRegistrar>,
        firewall: Arc::clone(&firewall) as Arc<dyn Firewall>,
    };
    (engines, runtime, keychain, registrar, firewall)
}

fn started_app(dir: &TempDir) -> (DesktopApp, Arc<RecordingEventSink>) {
    let (engines, _, _, _, _) = make_engines();
    let events = Arc::new(RecordingEventSink::new());
    let app = DesktopApp::new(engines, Arc::clone(&events) as Arc<_>);
    let mut opts = StartupOptions::new(dir.path());
    opts.os_locales = vec!["en-US".to_owned()];
    opts.hostname = "macmini-test".to_owned();
    app.startup(opts).expect("startup succeeds");
    (app, events)
}

#[test]
fn l01_startup_opens_store_config_logs_and_carries_env() {
    let dir = TempDir::new().unwrap();
    let (engines, _, _, _, _) = make_engines();
    let events = Arc::new(RecordingEventSink::new());
    let app = DesktopApp::new(engines, Arc::clone(&events) as Arc<_>);

    // Before startup completes, ready() returns exact Go errStillStarting text.
    assert_eq!(app.ready().unwrap_err(), ERR_STILL_STARTING);

    let mut opts = StartupOptions::new(dir.path());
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
    assert!(dir.path().join("logs").is_dir());

    let state = app.get_app_state().unwrap();
    assert_eq!(state.config.proxied_only, Some(true));
    assert_eq!(state.config.earner_secrets.as_deref(), Some("file"));
    assert!(events.events().is_empty());
}

#[test]
fn l02_dom_ready_fits_window_and_logical_pixels_match_go() {
    // Matches Go window_fit_test.go cases.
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
    assert_eq!(plan.tray_show_label, "Mostrar CashPilotClub");
    assert_eq!(plan.tray_quit_label, "Salir");
}

#[test]
fn l03_shutdown_drains_hooks_before_closing_store_and_is_idempotent() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);

    let drained = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&drained);
    app.register_shutdown_hook(move || {
        flag.store(true, Ordering::SeqCst);
    });

    app.shutdown().expect("first shutdown ok");
    assert!(drained.load(Ordering::SeqCst));
    assert!(app.ready().is_err());

    // Second shutdown is a clean no-op.
    app.shutdown().expect("idempotent second shutdown ok");
}

#[test]
fn l08_get_language_state_matches_go_json_and_precedence() {
    let dir = TempDir::new().unwrap();
    let (engines, _, _, _, _) = make_engines();
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    let mut opts = StartupOptions::new(dir.path());
    opts.os_locales = vec!["xx-YY".to_owned()]; // unsupported OS locale -> falls back to webview
    app.startup(opts).unwrap();

    let st = app.get_language_state(&["fr-FR".to_owned()]).unwrap();
    let json = serde_json::to_value(&st).unwrap();
    assert_eq!(json["preference"], "");
    assert_eq!(json["system"], "fr");
    assert_eq!(json["active"], "fr");
    assert_eq!(
        json["languages"].as_array().unwrap().len(),
        shipped_languages().len()
    );
    assert!(json["messages"].is_object());

    // When active is "en", messages is null (matching Go LanguageState JSON).
    let st_en = app.set_language("en", &["fr-FR".to_owned()]).unwrap();
    let json_en = serde_json::to_value(&st_en).unwrap();
    assert_eq!(json_en["active"], "en");
    assert!(json_en["messages"].is_null());
}

#[test]
fn l09_set_language_persists_validates_and_updates_active() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);

    assert!(app.set_language("zz-INVALID", &[]).is_err());

    let updated = app.set_language("de", &[]).unwrap();
    assert_eq!(updated.preference, "de");
    assert_eq!(updated.active, "de");

    // Saved preference survives config reload.
    let (cfg, existed) = cashpilot_desktop_runtime::config::load_config(dir.path()).unwrap();
    assert!(existed);
    assert_eq!(cfg.language, "de");

    // Empty string resets to system locale.
    let reset = app.set_language("", &[]).unwrap();
    assert_eq!(reset.preference, "");
    assert_eq!(reset.active, "en");
}

#[test]
fn l10_get_settings_state_plain_labels_drops_dead_and_checks_collectors() {
    let dir = TempDir::new().unwrap();
    let (engines, _, _, _, _) = make_engines();
    let events = Arc::new(RecordingEventSink::new());
    let app = DesktopApp::new(engines, Arc::clone(&events) as Arc<_>);
    let mut opts = StartupOptions::new(dir.path());
    opts.catalog_meta = vec![
        CatalogEntryMeta {
            slug: "earnapp".to_owned(),
            name: "EarnApp".to_owned(),
            image: "earnapp:1".to_owned(),
            collector_type: "api".to_owned(),
            manual_only: false,
            required_credential_keys: vec!["account".to_owned()],
        },
        CatalogEntryMeta {
            slug: "broken-svc".to_owned(),
            name: "Broken".to_owned(),
            image: "broken:1".to_owned(),
            collector_type: "api".to_owned(),
            manual_only: false,
            required_credential_keys: vec![],
        },
    ];
    app.startup(opts).unwrap();

    // Save valid credentials for earnapp.
    let mut creds = BTreeMap::new();
    creds.insert("account".to_owned(), "pilot-01".to_owned());
    app.save_credentials("earnapp", &creds).unwrap();

    // Insert corrupt ciphertext for broken-svc to verify L10 emits app:error("credentials")
    // without failing GetSettingsState (Go app.go:1438-1444).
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
    assert!(!keys.contains(&"timezone"));
    assert!(!keys.contains(&"autoUpdate"));
    assert!(!keys.contains(&"CASHPILOT_DATA_DIR"));
    assert!(keys.contains(&"dataDir"));

    let data_row = settings
        .environment
        .iter()
        .find(|r| r.key == "dataDir")
        .unwrap();
    assert_eq!(data_row.label, "Data folder");
    assert_eq!(data_row.value, dir.path().display().to_string());
    assert!(data_row.read_only);

    let earnapp_row = settings
        .collectors
        .iter()
        .find(|c| c.slug == "earnapp")
        .unwrap();
    assert!(earnapp_row.configured);

    let broken_row = settings
        .collectors
        .iter()
        .find(|c| c.slug == "broken-svc")
        .unwrap();
    assert!(!broken_row.configured);

    assert!(events.events().iter().any(|e| matches!(
        e,
        AppEvent::Error { scope, .. } if scope == "credentials"
    )));
}

#[test]
fn l11_save_settings_validates_persists_and_emits_fleet_restart_notice() {
    let dir = TempDir::new().unwrap();
    let (engines, _, _, _, firewall) = make_engines();
    let events = Arc::new(RecordingEventSink::new());
    let app = DesktopApp::new(engines, Arc::clone(&events) as Arc<_>);
    app.startup(StartupOptions::new(dir.path())).unwrap();

    // Reject invalid currency, bind address, port, interval, isolation, ipChecks.
    for (k, v) in [
        ("displayCurrency", "NOPE"),
        ("fleetBindAddress", "not-an-ip"),
        ("fleetPort", "70000"),
        ("collectIntervalMinutes", "0"),
        ("isolation", "maybe"),
        ("ipChecks", "bogus"),
    ] {
        let mut bad = BTreeMap::new();
        bad.insert(k.to_owned(), v.to_owned());
        assert!(
            app.save_settings(&bad).is_err(),
            "expected error for {k}={v}"
        );
    }

    let mut good = BTreeMap::new();
    good.insert("displayCurrency".to_owned(), "eur".to_owned());
    good.insert("hostnamePrefix".to_owned(), "rig".to_owned());
    good.insert("collectIntervalMinutes".to_owned(), "30".to_owned());
    good.insert("fleetServerEnabled".to_owned(), "true".to_owned());
    good.insert("fleetBindAddress".to_owned(), "localhost".to_owned());
    good.insert("fleetPort".to_owned(), "8099".to_owned());
    good.insert("driftWarnings".to_owned(), "off".to_owned());
    good.insert("isolation".to_owned(), "off".to_owned());
    good.insert("ipChecks".to_owned(), "online".to_owned());

    let saved = app.save_settings(&good).unwrap();
    assert_eq!(saved.config.display_currency, "EUR");
    assert_eq!(saved.config.hostname_prefix, "rig");
    assert_eq!(saved.config.collect_interval_minutes, 30);
    assert!(saved.config.fleet_server_enabled);
    assert_eq!(saved.config.fleet_bind_address, "localhost");
    assert_eq!(saved.config.fleet_port, 8099);
    assert!(saved.config.drift_warnings_off);
    assert_eq!(saved.config.isolation, "off");
    assert_eq!(saved.ip_checks.mode, "online");

    // Fleet port/bind change emitted app:notice("fleet-api") and isolation change reconciled fence.
    assert!(events.events().iter().any(|e| matches!(
        e,
        AppEvent::Notice { scope, .. } if scope == "fleet-api"
    )));
    assert!(firewall.calls().contains(&"reconcile_fence".to_owned()));
}

#[test]
fn l12_complete_onboarding_persists_first_run_complete() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    assert!(!app.get_app_state().unwrap().config.first_run_complete);

    app.complete_onboarding().unwrap();
    assert!(app.get_app_state().unwrap().config.first_run_complete);

    let (cfg, _) = cashpilot_desktop_runtime::config::load_config(dir.path()).unwrap();
    assert!(cfg.first_run_complete);
}

#[test]
fn e01_get_app_state_matches_go_json_shape_and_db_rows() {
    let dir = TempDir::new().unwrap();
    let (engines, _, _, _, _) = make_engines();
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    let mut opts = StartupOptions::new(dir.path());
    opts.hostname = "macmini-e01".to_owned();
    opts.catalog_meta = vec![CatalogEntryMeta {
        slug: "pawns".to_owned(),
        name: "Pawns.app".to_owned(),
        image: "iproyal/pawns-cli:2.0".to_owned(),
        collector_type: "api".to_owned(),
        manual_only: false,
        required_credential_keys: vec![],
    }];
    app.startup(opts).unwrap();

    app.with_store_mut(|st| {
        st.write(|tx| {
            tx.execute(
                "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
                 VALUES ('pawns', 'cid-1', 'cashpilot-pawns', 'iproyal/pawns-cli:1.0', 'running', 'docker', '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z')",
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

    let state = app.get_app_state().unwrap();
    let json = serde_json::to_value(&state).unwrap();

    for field in [
        "config",
        "runtime",
        "services",
        "deployments",
        "outdatedServices",
        "earnings",
        "guides",
        "notifications",
        "currencies",
        "summary",
        "health",
        "producerStates",
        "serviceDetails",
        "hostname",
        "isolation",
        "route",
        "reminders",
    ] {
        assert!(json.get(field).is_some(), "missing AppState field {field}");
    }
    assert_eq!(state.hostname, "macmini-e01");
    assert_eq!(state.deployments.len(), 1);
    assert_eq!(state.outdated_services, vec!["pawns".to_owned()]);
    assert_eq!(state.earnings.len(), 1);
    assert_eq!(
        state.service_details.get("pawns").map(String::as_str),
        Some("{\"nodes\":1}")
    );
    assert_eq!(state.currencies.len(), 44);
}

#[test]
fn e14_notification_bell_covers_all_six_categories_and_joined_suppression() {
    let dir = TempDir::new().unwrap();
    let (engines, runtime, _, _, _) = make_engines();
    runtime.set_status(RuntimeStatus {
        available: false,
        native_available: false,
        message: "Docker daemon is stopped".to_owned(),
        ..RuntimeStatus::default()
    });
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    let mut opts = StartupOptions::new(dir.path());
    opts.catalog_meta = vec![CatalogEntryMeta {
        slug: "proxyrack".to_owned(),
        name: "ProxyRack".to_owned(),
        image: "proxyrack/pop:2.0".to_owned(),
        collector_type: "api".to_owned(),
        manual_only: false,
        required_credential_keys: vec![],
    }];
    app.startup(opts).unwrap();

    app.with_store_mut(|st| {
        st.write(|tx| {
            tx.execute(
                "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
                 VALUES ('proxyrack', 'cid-2', 'cashpilot-proxyrack', 'proxyrack/pop:1.0', 'running', 'docker', '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z')",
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
            title: "Claim balance".to_owned(),
            stage: "due".to_owned(),
            due: "2026-12-20".to_owned(),
            closes: "2026-12-21".to_owned(),
            days_left: Some(5),
        },
        ReminderItem {
            slug: "proxyrack".to_owned(),
            name: "ProxyRack".to_owned(),
            rule: "overdue-claim".to_owned(),
            title: "Final day".to_owned(),
            stage: "closing".to_owned(),
            due: "2026-12-14".to_owned(),
            closes: "2026-12-14".to_owned(),
            days_left: Some(0),
        },
    ])
    .unwrap();

    let bell = app.notifications().unwrap();
    // 1. runtime, 2. outdated, 3. collector error, 4. unlinked (dev-gave-up filtered out),
    // 5. device link given up, 6. two deadlines.
    assert!(bell.iter().any(|n| n.runtime && n.level == "warning"));
    assert!(bell.iter().any(|n| n.title.contains("Update available")));
    assert!(
        bell.iter()
            .any(|n| n.level == "error" && n.message == "http 503 upstream")
    );
    assert!(bell.iter().any(|n| n.title.contains("device not linked")
        && n.message.contains("dev-unlinked")
        && !n.message.contains("dev-gave-up")));
    assert!(bell.iter().any(|n| n.title.contains("could not link device") && n.message.contains("dev-gave-up")));
    assert!(
        bell.iter()
            .any(|n| n.reminder.is_some() && n.level == "warning")
    );
    assert!(
        bell.iter()
            .any(|n| n.reminder.is_some() && n.level == "error")
    );
}

#[test]
fn d12_start_failure_emits_app_error_and_replaces_still_starting() {
    let dir = TempDir::new().unwrap();
    // Write invalid config.json to trigger a fatal startup failure in scope "config".
    std::fs::write(dir.path().join("config.json"), b"{invalid json").unwrap();

    let (engines, _, _, _, _) = make_engines();
    let events = Arc::new(RecordingEventSink::new());
    let app = DesktopApp::new(engines, Arc::clone(&events) as Arc<_>);

    let err = app.startup(StartupOptions::new(dir.path())).unwrap_err();
    assert!(err.starts_with("config: "));
    // ready() now returns the fatal startup error instead of "app is still starting".
    assert_eq!(app.ready().unwrap_err(), err);
    assert_eq!(app.get_app_state().unwrap_err(), err);

    let emitted = events.events();
    assert_eq!(emitted.len(), 1);
    assert!(matches!(
        &emitted[0],
        AppEvent::Error { scope, .. } if scope == "config"
    ));
}

#[test]
fn d15_logs_folder_and_two_generation_rotation() {
    let dir = TempDir::new().unwrap();
    let (app, _) = started_app(&dir);
    let logs = app.logs_dir().unwrap();
    assert_eq!(logs, dir.path().join("logs"));
    assert!(logs.is_dir());

    let log_path = logs.join("earner.log");
    let mut writer = RotatingLogWriter::new(&log_path, 40);
    for i in 0..10 {
        writeln!(writer, "line-{i:02}-payload-bytes").unwrap();
    }
    writer.flush().unwrap();
    writer.close().unwrap();

    // Two generations exist and total size stays bounded (~2 * cap).
    assert!(log_path.is_file());
    assert!(writer.rotated_path().is_file());
    let cur_len = std::fs::metadata(&log_path).unwrap().len();
    let rot_len = std::fs::metadata(writer.rotated_path()).unwrap().len();
    assert!(cur_len <= 40);
    assert!(rot_len <= 40);

    let tail = read_log_tail(&log_path, 3, 4096).unwrap();
    let tail_lines: Vec<&str> = tail.lines().collect();
    assert_eq!(tail_lines.len(), 3);
    assert!(tail_lines[2].starts_with("line-09"));
}

#[test]
fn k06_decrypts_real_go_9aeb83bc_envelope_fixtures_and_round_trips() {
    // Ciphertexts generated directly by CashPilot-Desktop 9aeb83bc `internal/store/store.go`
    // (`SaveCredentials` and `encrypt`) using SHA-256("b19a-k06-fixture-material").
    let key = derived_master_key("b19a-k06-fixture-material");
    let wrong_key = derived_master_key("b19a-k06-wrong-material");

    const GO_ENC_EARNAPP: &str = "JIl9TgsDVIrQBjr4Y5RqBzqELRveTYoJvHPRY2WN77+eYDeA/WyP1aUvBhLa/c7pZ3/yvtFesNsSqFtjBpyocyDffROJ3aHarMqYlZNmp9/Z58mfdHDMswrhBkdTmg==";
    const GO_ENC_EMPTY: &str = "Ei3m3JWZFMfo4kefYROXfUw1YD3gizUNQz22UmSE";
    const GO_ENC_FLEET: &str = "4TJHIX7JKXBjwsmtVfZ2AN7Cz6Gpr3Ex5D/IWnVYVvY1SK+KCFdqcTfM";
    const GO_ENC_PROXY: &str =
        "rkoGxpVQOvq1UOdDJ9i3Lr2c8nN8P0RnyuygW9+Ox80nGVsyB3uODg45wM2hGBTnoyu3U3kyBhuN/vuO";
    const GO_ENC_CUSTOM: &str = "Onr8KD46ha3tJzKRSrDUl9UI8X3V7H5mAm1jATU18gKlH9ooR2rHjmCypHauP7YEId29gHSRBV8ofJwhObSxh2Hci+ft5Q==";

    // 1. Direct Go envelope decryption for credentials.value.
    let decoded = decode_credentials_blob(&key, GO_ENC_EARNAPP).unwrap();
    assert_eq!(decoded.get("account").map(String::as_str), Some("pilot-01"));
    assert_eq!(
        decoded.get("region").map(String::as_str),
        Some("eu-central")
    );
    assert_eq!(decoded.get("unicode").map(String::as_str), Some("café-€"));

    let empty = decode_credentials_blob(&key, GO_ENC_EMPTY).unwrap();
    assert!(empty.is_empty());

    // 2. Other encrypted columns using the same Go envelope.
    let fleet_plain =
        decrypt_field(&key, EncryptedColumn::FleetDevicesApiKeyEnc, GO_ENC_FLEET).unwrap();
    assert_eq!(fleet_plain, b"worker-node-42");

    let proxy_plain = decrypt_field(&key, EncryptedColumn::ProxiesValue, GO_ENC_PROXY).unwrap();
    let proxy_val: serde_json::Value = serde_json::from_slice(&proxy_plain).unwrap();
    assert_eq!(proxy_val["name"], "home-exit");
    assert_eq!(proxy_val["port"], 1080);

    let custom_plain =
        decrypt_field(&key, EncryptedColumn::CustomServicesValue, GO_ENC_CUSTOM).unwrap();
    let custom_val: serde_json::Value = serde_json::from_slice(&custom_plain).unwrap();
    assert_eq!(custom_val["slug"], "my-custom");
    assert_eq!(custom_val["image"], "alpine:3.20");

    // 3. Wrong key and truncated payload must fail cleanly.
    assert!(decode_credentials_blob(&wrong_key, GO_ENC_EARNAPP).is_err());
    assert!(decode_credentials_blob(&key, "AAAA").is_err());

    // 4. End-to-end through DesktopApp + SQLite store (Go-encrypted row read by Rust,
    //    plus Rust save_credentials -> get_credentials + earnings_currency_cutoffs update).
    let dir = TempDir::new().unwrap();
    let (engines, _, keychain, _, _) = make_engines();
    keychain
        .set(
            KEYRING_SERVICE,
            ACCOUNT_MASTER_KEY,
            &Secret::new(key.to_base64()),
        )
        .unwrap();
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    app.startup(StartupOptions::new(dir.path())).unwrap();

    app.with_store_mut(|st| {
        st.write(|tx| {
            tx.execute(
                "INSERT INTO credentials(slug, value, updated_at) VALUES ('earnapp', ?1, datetime('now'))",
                [GO_ENC_EARNAPP],
            )?;
            Ok(())
        })
        .unwrap();
    })
    .unwrap();

    let from_db = app.get_credentials("earnapp").unwrap();
    assert_eq!(from_db, decoded);

    // Round-trip save + read with runtime-derived test field/value.
    let mut updated = BTreeMap::new();
    let dyn_field = format!("{}_{}", "auth", "id");
    let dyn_val = format!("val-{}", "k06-roundtrip");
    updated.insert(dyn_field.clone(), dyn_val.clone());
    app.with_store_mut(|st| {
        save_credentials(st, &key, "myst", &updated).unwrap();
        let read_back = get_credentials(st, &key, "myst").unwrap();
        assert_eq!(read_back.get(&dyn_field), Some(&dyn_val));
        let cutoff: i64 = st
            .connection()
            .query_row(
                "SELECT after_id FROM earnings_currency_cutoffs WHERE platform = 'myst'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cutoff, 0);
    })
    .unwrap();
}

#[test]
fn engine_traits_fakes_round_trip() {
    let (_, runtime, keychain, registrar, firewall) = make_engines();

    // ContainerRuntime fake
    let deployed = runtime
        .deploy(&DeploySpec {
            slug: "pawns".to_owned(),
            image: "iproyal/pawns-cli:latest".to_owned(),
            instance: 1,
            ..DeploySpec::default()
        })
        .unwrap();
    assert_eq!(deployed.name, "cashpilot-pawns");
    assert_eq!(runtime.list().unwrap().len(), 1);
    runtime.stop("pawns", 1, 10).unwrap();
    runtime.start("pawns", 1).unwrap();
    runtime.restart("pawns", 1, 10).unwrap();
    runtime.push_log("pawns", 1, "ready");
    assert_eq!(runtime.logs("pawns", 1, 10).unwrap(), "ready");
    runtime
        .remove("pawns", 1, RemoveOptions::default())
        .unwrap();
    assert!(runtime.list().unwrap().is_empty());

    // Keychain fake
    let sample = Secret::new(format!("val-{}", "kc-test"));
    keychain.set(KEYRING_SERVICE, "slot-a", &sample).unwrap();
    assert_eq!(
        keychain.get(KEYRING_SERVICE, "slot-a").unwrap().expose(),
        sample.expose()
    );
    keychain.delete(KEYRING_SERVICE, "slot-a").unwrap();
    assert_eq!(
        keychain.get(KEYRING_SERVICE, "slot-a").unwrap_err(),
        KeychainError::NotFound
    );

    // ServiceRegistrar fake
    assert!(!registrar.status().unwrap().installed);
    registrar
        .install("/usr/local/bin/cashpilot", &["--daemon".to_owned()])
        .unwrap();
    assert!(registrar.status().unwrap().running);
    registrar.stop().unwrap();
    assert!(!registrar.status().unwrap().running);
    registrar.uninstall().unwrap();
    assert!(!registrar.status().unwrap().installed);

    // Firewall fake
    firewall
        .ensure_rule(&FirewallRuleSpec {
            id: "CashPilot.Desktop.ServerCommands".to_owned(),
            display_name: "CashPilot: server commands".to_owned(),
            program: "/bin/cashpilot".to_owned(),
            port: 8086,
            remote_subnets: vec!["192.168.0.0/16".to_owned()],
        })
        .unwrap();
    assert!(
        firewall
            .read_rule("CashPilot.Desktop.ServerCommands", 8086, &[])
            .unwrap()
            .found
    );
    firewall
        .remove_rule("CashPilot.Desktop.ServerCommands")
        .unwrap();
    assert!(
        !firewall
            .read_rule("CashPilot.Desktop.ServerCommands", 8086, &[])
            .unwrap()
            .found
    );
    firewall.set_fence(FenceState {
        mode: "on".to_owned(),
        active: true,
        outside: vec![],
        reason: String::new(),
    });
    assert!(firewall.reconcile_fence().unwrap().active);
}
