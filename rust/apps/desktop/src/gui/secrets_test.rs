//! Nothing the window gets, and no log line, holds a saved secret.
//!
//! Every secret of the app gets a value with [`MARK`] in it. Then the code behind every
//! command of `permissions/local.toml` runs, also with wrong input, and the mark must be
//! in no answer, error, event or log line. The commands themselves need a real window, so
//! this runs what they call. A command without a line here fails the test, and so does a
//! new secret: `every_secret` names each field of the config and each keychain entry.

use super::*;
use cashpilot_desktop_app::{
    ClipboardFailed, Copied, FakeCatalogProvider, FakeContainerRuntime, FakeFirewall, FakeKeychain,
    FakeLanFence, FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar,
    FakeUpstreamProvider, Keychain, KeychainError, RecordingEventSink, SecretClipboard, SecretName,
    check_link,
};
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, CollectorKeys, DesktopConfig, ENV_EARNFM_KEY, ENV_REPOCKET_KEY, PAIRING_FILE,
    Pairing, PairingCredential, save_config,
};
use cashpilot_desktop_runtime::crypto::MasterKey;
use cashpilot_desktop_runtime::helper::{HelperManager, HelperStatus};
use cashpilot_desktop_runtime::keychain as kc;
use cashpilot_desktop_shell::{helper, release};
use cashpilot_desktop_winsetup::{
    FakeHostProbes, FakeRunOnceStore, FakeSetupRunner, HostFactsCache, MemoryJournalStore,
    PROBE_TIMEOUT, snapshot,
};
use serde::Serialize;
use tauri::async_runtime::block_on;

const MARK: &str = "zq7mark";
const REVISION: &str = "rev-1";

/// A value that stands for a secret. It is made here and is no real one.
fn marked(name: &str) -> String {
    format!("{MARK}-{name}")
}

fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    let own = |(k, v): &(&str, &str)| ((*k).to_owned(), (*v).to_owned());
    pairs.iter().map(own).collect()
}

/// Put a marked value in every place that can hold a secret. The master key has a fixed
/// form, so its text comes back to be searched for as it is.
fn every_secret(dir: &Path, keychain: &FakeKeychain) -> String {
    let address = format!(
        "https://attic:{}@hub.example.test:8443/base",
        marked("address")
    );
    let mut cfg = DesktopConfig {
        first_run_complete: true,
        mode: "follower".to_owned(),
        upstream_url: address.clone(),
        upstream_history_pushed_to: address.clone(),
        pairing_revision: REVISION.to_owned(),
        collector_keys: CollectorKeys {
            earnfm_supabase_anon_key: Some(marked("earnfm")),
            repocket_firebase_key: Some(marked("repocket")),
        },
        ..DesktopConfig::default()
    };
    cfg.extra
        .insert("fromANewerVersion".to_owned(), marked("newer").into());
    // Every field by name, without `..`: a new one does not compile until somebody has
    // decided here whether it is a secret. The secret ones are filled above.
    let DesktopConfig {
        upstream_url: _,
        upstream_history_pushed_to: _,
        collector_keys:
            CollectorKeys {
                earnfm_supabase_anon_key: _,
                repocket_firebase_key: _,
            },
        extra: _,
        // Read from an old file and never kept: `a_broken_or_old_file` fills them.
        legacy_fleet_api_key: _,
        raw_fleet_api_key: _,
        // No secrets.
        first_run_complete: _,
        display_currency: _,
        runtime_provider: _,
        hostname_prefix: _,
        collect_interval_minutes: _,
        retention_days: _,
        fleet_bind_address: _,
        fleet_port: _,
        metrics_enabled: _,
        fleet_server_enabled: _,
        miners: _,
        upstream_interval_minutes: _,
        drift_warnings_off: _,
        drift_ignored: _,
        isolation: _,
        isolation_on: _,
        activity_enabled: _,
        ip_checks: _,
        mode: _,
        setup_journal: _,
        language: _,
        server_commands_off: _,
        server_commands_chosen: _,
        pairing_revision: _,
        image_updates: _,
        proxied_only: _,
        earner_secrets: _,
        pids_limit: _,
        tunnel_image: _,
        legacy_timezone: _,
        legacy_auto_update: _,
    } = &cfg;
    save_config(dir, &cfg).unwrap();
    let pairing = Pairing {
        revision: REVISION.to_owned(),
        server_url: address,
        ..Pairing::default()
    };
    std::fs::write(
        dir.join(PAIRING_FILE),
        serde_json::to_vec(&pairing).unwrap(),
    )
    .unwrap();

    let master = MasterKey::generate().unwrap().to_base64();
    let credential = |name: &str| {
        serde_json::to_string(&PairingCredential {
            revision: REVISION.to_owned(),
            worker: marked(&format!("{name}-worker")),
            enrolment: marked(&format!("{name}-enrolment")),
        })
        .unwrap()
    };
    let entries = [
        (kc::ACCOUNT_MASTER_KEY, master.clone()),
        (kc::ACCOUNT_FLEET_KEY, marked("fleet")),
        (kc::ACCOUNT_PAIRING, credential("pairing")),
        (kc::ACCOUNT_PAIRING_ALT, credential("other-pairing")),
        (kc::ACCOUNT_SECUREVM_PASSWORDS, marked("vm")),
        (kc::ACCOUNT_LEGACY_ENROL, marked("old-enrolment")),
        (kc::ACCOUNT_LEGACY_WORKER, marked("old-worker")),
    ];
    let source = include_str!("../../../../crates/desktop-runtime/src/keychain.rs");
    let known = source.matches("\npub const ACCOUNT_").count();
    assert_eq!(
        known,
        entries.len(),
        "a keychain entry has no marked value here"
    );
    for (account, text) in entries {
        keychain
            .set(kc::KEYRING_SERVICE, account, &kc::Secret::new(text))
            .unwrap();
    }
    master
}

fn engines(keychain: Arc<FakeKeychain>) -> Engines {
    Engines {
        runtime: Arc::new(FakeContainerRuntime::default()),
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain,
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: Arc::new(FakePairingEnroller::default()),
        catalog: Arc::new(FakeCatalogProvider::default()),
        scheduler: Arc::new(FakeSchedulerProvider::default()),
        upstream: Arc::new(FakeUpstreamProvider::default()),
    }
}

fn setup_service() -> WinSetupService {
    let facts = Arc::new(HostFactsCache::new(Arc::new(|| {
        snapshot(
            Arc::new(FakeHostProbes::default()),
            "windows",
            PROBE_TIMEOUT,
        )
    })));
    WinSetupService::new(
        "windows",
        "en",
        facts,
        Arc::new(cashpilot_desktop_app::RuntimeStatus::default),
        Arc::new(FakeSetupRunner::new()),
        Arc::new(FakeRunOnceStore::new()),
        Arc::new(MemoryJournalStore::new()),
    )
}

struct FailingHelper;

impl HelperManager for FailingHelper {
    fn status(&self) -> Result<HelperStatus, String> {
        Err("no service manager here".to_owned())
    }
    fn stop(&self) -> Result<(), String> {
        Err("no service manager here".to_owned())
    }
    fn uninstall(&self) -> Result<(), String> {
        Err("no service manager here".to_owned())
    }
    fn install(&self, exec_path: &str, args: &[String]) -> Result<(), String> {
        Err(format!("cannot register {exec_path} {args:?}"))
    }
}

#[derive(Default)]
struct Clip {
    content: Mutex<String>,
    behind: AtomicBool,
}

impl SecretClipboard for Clip {
    fn window_in_front(&self) -> bool {
        !self.behind.load(Ordering::SeqCst)
    }
    fn put(&self, text: &str) -> Result<(Copied, u64), ClipboardFailed> {
        *self.content.lock().unwrap() = text.to_owned();
        Ok((Copied::Copied, 1))
    }
    fn empty(&self, _: Option<u64>) -> Result<(), ClipboardFailed> {
        Err(ClipboardFailed)
    }
    fn last_copy(&self) -> u64 {
        1
    }
}

/// Everything the window or a log could get, with where it came from.
#[derive(Default)]
struct Seen(Vec<(String, String)>);

impl Seen {
    fn add(&mut self, from: &str, what: impl Serialize) {
        self.0
            .push((from.to_owned(), serde_json::to_string(&what).unwrap()));
    }
    fn check(&self, master: &str) {
        for (from, text) in &self.0 {
            // The text itself stays out of the message: CI keeps its logs.
            assert!(!text.contains(MARK), "{from} holds a marked secret");
            assert!(
                master.is_empty() || !text.contains(master),
                "{from} holds the master key"
            );
        }
    }
}

struct Desk {
    app: Arc<DesktopApp>,
    events: Arc<RecordingEventSink>,
    setup: WinSetupService,
    copier: Arc<SecretCopier>,
    clip: Arc<Clip>,
    dir: PathBuf,
}

/// Run what `command` runs, with good and with wrong input.
fn call(command: &str, desk: &Desk, seen: &mut Seen) {
    let (app, setup) = (&desk.app, &desk.setup);
    let at = command;
    match command {
        "demo_accounts" => seen.add(at, block_on(Accounts::default().dispatch(None))),
        "demo_dashboard" => seen.add(at, block_on(demo_dashboard())),
        "refresh_dashboard" => seen.add(at, block_on(refresh_dashboard())),
        "desktop_locale" => seen.add(at, desktop_locale()),
        "desktop_info" => seen.add(at, desktop_info()),
        // Yes or no.
        "take_setup_resume" => {}
        "set_tray_locale" => seen.add(at, tray::labels(&marked("typed")).is_some()),
        // `a_broken_or_old_file` fills these two with the errors of a failed start.
        "takeover_status" => seen.add(at, TakeoverUiStatus::default()),
        "startup_status" => seen.add(at, StartupUiStatus::default()),
        "get_app_state" => {
            seen.add(at, block_on(app.get_app_state()));
            seen.add(at, release::release_notice_at(&desk.dir, "0.0.1"));
        }
        "get_language_state" => seen.add(at, app.get_language_state(&["en".to_owned()])),
        "set_language" => {
            seen.add(at, app.set_language_report_published("es", &[]));
            seen.add(at, app.set_language_report_published("no-such", &[]));
            seen.add(at, app.set_language_report_published("en", &[]));
        }
        "get_settings_state" => seen.add(at, app.get_settings_state()),
        "save_settings" => {
            let typed = marked("typed");
            let with_password = format!("https://me:{typed}@new.example.test");
            let to_metadata = format!("http://me:{typed}@169.254.169.254");
            let in_clear = format!("http://me:{typed}@203.0.113.7");
            for pairs in [
                &[("hostnamePrefix", "attic")][..],
                &[
                    ("earnfmSupabaseAnonKey", &typed),
                    ("repocketFirebaseKey", &typed),
                ],
                &[
                    ("earnfmSupabaseAnonKey", &typed),
                    ("displayCurrency", "nothing"),
                ],
                &[("upstreamKey", &typed)],
                &[("upstreamKey", &typed), ("fleetPort", "-1")],
                &[("upstreamUrl", &with_password), ("upstreamKey", &typed)],
                &[("upstreamUrl", &to_metadata)],
                &[("upstreamUrl", &in_clear)],
                &[("upstreamUrl", "no address"), ("upstreamKey", &typed)],
            ] {
                seen.add(at, block_on(app.save_settings(&values(pairs))));
            }
        }
        "complete_onboarding" => seen.add(at, app.complete_onboarding()),
        "get_notifications" => seen.add(at, block_on(app.notifications())),
        "install_background_helper" => {
            seen.add(
                at,
                helper::install_background_helper(&FailingHelper, "exe", Some(&desk.dir)),
            );
        }
        "remove_background_helper" => {
            seen.add(at, helper::remove_background_helper(&FailingHelper))
        }
        "background_helper_status" => {
            seen.add(at, helper::background_helper_status(&FailingHelper))
        }
        "dismiss_release_notice" => seen.add(at, release::dismiss_release_notice(&desk.dir, "v9")),
        "check_runtime" => seen.add(at, setup.check_runtime_binding()),
        "host_check" => seen.add(at, setup.host_check()),
        "get_runtime_guides" => seen.add(at, setup.get_runtime_guides()),
        "managed_runtime_plan" => seen.add(at, setup.managed_runtime_plan()),
        "run_setup_step" => {
            seen.add(at, setup.run_setup_step("no-such-step", false));
            seen.add(at, setup.run_setup_step("install-wsl", false));
        }
        "restart_now" => seen.add(at, setup.restart_now()),
        "sign_out_now" => seen.add(at, setup.sign_out_now()),
        "start_docker_desktop" => seen.add(at, setup.start_docker_desktop()),
        "docker_desktop_engine_ready" => seen.add(at, setup.docker_desktop_engine_ready()),
        "open_windows_update" => seen.add(at, setup.open_windows_update()),
        "restart_to_firmware" => seen.add(at, setup.restart_to_firmware("no-such-step")),
        "setup_resume" => seen.add(at, setup.setup_resume()),
        "cancel_setup" => seen.add(at, setup.cancel_setup()),
        "copy_secret" => {
            for name in ["fleet-key", "fleet-worker-snippet", "fleet-mobile-snippet"] {
                let name: SecretName = serde_json::from_value(name.into()).unwrap();
                let (copied, _) = desk.copier.copy(name).unwrap();
                seen.add(at, copied);
                // The mark is where it belongs, so the search can find it.
                assert!(desk.clip.content.lock().unwrap().contains(MARK));
            }
            desk.clip.behind.store(true, Ordering::SeqCst);
            seen.add(
                at,
                desk.copier
                    .copy(SecretName::FleetKey)
                    .map(|(copied, _)| copied),
            );
            desk.copier.empty_now();
        }
        // The answer is empty. Only an error text can hold something.
        "open_my_server" => seen.add(at, app.my_server_link().map(drop)),
        "open_link" => {
            for url in ["https://example.com", "file:///etc/hosts"] {
                seen.add(at, check_link("en", url, &[]));
            }
        }
        other => panic!("the command {other} has no line here: does its answer hold a secret?"),
    }
}

fn read_logs(dir: &Path, seen: &mut Seen) {
    let mut lines = 0;
    for file in std::fs::read_dir(cashpilot_desktop_app::logs_dir(dir)).unwrap() {
        let path = file.unwrap().path();
        let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
        lines += text.lines().count();
        seen.add("a log file", text);
    }
    assert!(lines > 0, "no log line was read");
}

fn every_command_without_a_secret() {
    let dir = tempfile::TempDir::new().unwrap();
    let keychain = Arc::new(FakeKeychain::default());
    let master = every_secret(dir.path(), &keychain);
    let events = Arc::new(RecordingEventSink::new());
    let app = Arc::new(DesktopApp::new(engines(keychain.clone()), events.clone()));
    let mut opts = StartupOptions::new(dir.path());
    let env = [
        (ENV_EARNFM_KEY, marked("env-1")),
        (ENV_REPOCKET_KEY, marked("env-2")),
    ];
    opts.env = env
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
    app.startup(opts).unwrap();
    let login = marked("login");
    let logins = values(&[("EMAIL", &login), ("PASSWORD", &login)]);
    app.save_credentials("honeygain", &logins).unwrap();
    assert_eq!(app.get_credentials("honeygain").unwrap(), logins);

    // Each secret row of Settings is known here.
    let settings = app.get_settings_state().unwrap();
    let secret = settings.environment.iter().filter(|row| row.secret);
    assert_eq!(
        secret
            .map(|row| (row.key.as_str(), row.saved))
            .collect::<Vec<_>>(),
        [
            ("fleetApiKey", Some(true)),
            ("upstreamKey", Some(true)),
            ("earnfmSupabaseAnonKey", Some(true)),
            ("repocketFirebaseKey", Some(true)),
        ]
    );

    let clip = Arc::new(Clip::default());
    let desk = Desk {
        copier: Arc::new(SecretCopier::new(app.clone(), clip.clone())),
        app,
        events,
        setup: setup_service(),
        clip,
        dir: dir.path().to_owned(),
    };
    let permission = include_str!("../../permissions/local.toml");
    let allow = permission
        .lines()
        .find_map(|line| line.strip_prefix("commands.allow = "));
    let commands: Vec<String> = serde_json::from_str(allow.unwrap()).unwrap();
    assert!(commands.len() > 30);
    let mut seen = Seen::default();
    for command in &commands {
        call(command, &desk, &mut seen);
    }
    // The same reads while the keychain does not answer.
    let locked = KeychainError::LockedOrDenied("locked".to_owned());
    keychain.set_get_error(Some(locked));
    for command in [
        "get_app_state",
        "get_settings_state",
        "save_settings",
        "get_notifications",
    ] {
        call(command, &desk, &mut seen);
    }
    keychain.set_get_error(None);
    desk.app.emit_error("test", "the events are read");
    let _ = desk.app.shutdown();
    let events = desk.events.events();
    assert!(!events.is_empty());
    seen.add("an event", format!("{events:?}"));
    read_logs(&desk.dir, &mut seen);
    seen.check(&master);
}

/// A start that fails shows its error on the first page.
fn a_broken_or_old_file() {
    let text = marked("file");
    let old = serde_json::json!({ "fleetApiKey": text, "legacyFleetApiKey": text, "mode": "lead" });
    let wrong = serde_json::json!({ "collectorKeys": text, "upstreamUrl": [text] });
    let mut failed = 0;
    let mut seen = Seen::default();
    for (file, content) in [
        (CONFIG_FILE, old.to_string()),
        (CONFIG_FILE, wrong.to_string()),
        (CONFIG_FILE, serde_json::json!(text).to_string()),
        (CONFIG_FILE, text.clone()),
        (
            PAIRING_FILE,
            serde_json::json!({ "revision": REVISION, "suspended": text }).to_string(),
        ),
        (PAIRING_FILE, serde_json::json!(text).to_string()),
    ] {
        let dir = tempfile::TempDir::new().unwrap();
        let keychain = Arc::new(FakeKeychain::default());
        if file == PAIRING_FILE {
            every_secret(dir.path(), &keychain);
        }
        std::fs::write(dir.path().join(file), content).unwrap();
        let events = Arc::new(RecordingEventSink::new());
        let app = DesktopApp::new(engines(keychain), events.clone());
        if let Err(error) = app.startup(StartupOptions::new(dir.path())) {
            failed += 1;
            seen.add(
                "startup_status",
                StartupUiStatus {
                    state: "failed".to_owned(),
                    error: error.clone(),
                },
            );
            seen.add("takeover_status", startup_failure_takeover_status(error));
        }
        seen.add("get_settings_state", app.get_settings_state());
        seen.add(
            "save_settings",
            block_on(app.save_settings(&values(&[("upstreamKey", &text)]))),
        );
        seen.add("get_app_state", block_on(app.get_app_state()));
        seen.add("an event", format!("{:?}", events.events()));
        let _ = app.shutdown();
        read_logs(dir.path(), &mut seen);
    }
    assert!(
        failed >= 3,
        "only {failed} of the broken files stopped the start"
    );
    seen.check("");
}

/// Both run in a process of their own, because its printed lines are searched too.
#[test]
fn no_secret_reaches_the_window_or_a_log() {
    const CHILD: &str = "CASHPILOT_TEST_MARKED_SECRETS";
    if std::env::var_os(CHILD).is_some() {
        every_command_without_a_secret();
        a_broken_or_old_file();
        eprintln!("both parts ran");
        return;
    }
    let name = std::thread::current().name().unwrap().to_owned();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&name, "--exact", "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let printed = [output.stdout, output.stderr].concat();
    let printed = String::from_utf8_lossy(&printed);
    assert!(
        !printed.contains(MARK),
        "a printed line holds a marked secret"
    );
    assert!(
        output.status.success() && printed.contains("both parts ran"),
        "{printed}"
    );
}
