//! Nothing the window gets, and no log line, holds a saved secret.
//!
//! Every secret of the app gets a value with [`MARK`] in it. Then the code behind every
//! command of `permissions/local.toml` runs, also with wrong input, and the mark must be
//! in no answer, error, event or log line, also not in capitals, percent-encoded or cut
//! short. Only the whole value and its first and last four characters are searched, so a
//! piece from the middle of a secret is not found. For the master key it is eight.
//! The commands themselves need a real window, so this runs what they call. A secret that a
//! command's own few lines in `gui.rs` or `system.rs` add is not found here. A command without a line here fails the test, and so does a
//! new secret: `every_secret` names each field of the config and each keychain entry.

use super::*;
use crate::money::Money;
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_desktop_app::{
    AppEvent, BoxFuture, CatalogEntryMeta, ClipboardFailed, Copied, DeviceLinkMeta, Engines,
    FakeCatalogProvider, FakeContainerRuntime, FakeFirewall, FakeKeychain, FakeLanFence,
    FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar, FakeUpstreamProvider,
    Keychain, KeychainError, NotCopied, RecordingEventSink, SecretClipboard, SecretName,
    check_link,
};
use cashpilot_desktop_backup::host::{Dialogs, OpenDialog, SaveDialog};
use cashpilot_desktop_backup::importers::{self, ImportApplyRequest, ImportFile, ImportRequest};
use cashpilot_desktop_backup::income;
use cashpilot_desktop_earnings::{
    Collected, CollectorRegistry, EarningsApp, EarningsDeps, EarningsEvents, EarningsLink,
    Exchange, LiveCollectorRegistry, LiveEarningsCatalog, ProviderError, RateSource, SystemClock,
};
use cashpilot_desktop_runtime::client_id::ClientIdentity;
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, CollectorKeys, DesktopConfig, ENV_EARNFM_KEY, ENV_REPOCKET_KEY, PAIRING_FILE,
    Pairing, PairingCredential, save_config,
};
use cashpilot_desktop_runtime::crypto::MasterKey;
use cashpilot_desktop_runtime::helper::{HelperManager, HelperStatus};
use cashpilot_desktop_runtime::keychain as kc;
use cashpilot_desktop_shell::{helper, release};
use cashpilot_desktop_start::earnings::{self, Providers};
use cashpilot_desktop_winsetup::{
    FakeHostProbes, FakeRunOnceStore, FakeSetupRunner, HostFactsCache, MemoryJournalStore,
    PROBE_TIMEOUT, snapshot,
};
use serde::Serialize;
use tauri::async_runtime::block_on;

/// Every marked value starts and ends with one of these.
const MARK: &str = "zq7mark";
const END: &str = "mark9qz";
/// As much as is left of a value that shows only its first or its last four characters.
const CUT: usize = 4;
/// The id of a device is no secret: the window shows it.
const DEVICE: &str = "device-1";
const REVISION: &str = "rev-1";

/// A value that stands for a secret. It is made here and is no real one.
fn marked(name: &str) -> String {
    format!("{MARK}-{name}-{END}")
}

/// The bytes of `text` with each `%7a` as the character it stands for.
fn percent_decoded(text: &str) -> String {
    let (mut out, mut rest) = (Vec::new(), text.as_bytes());
    while let Some((&first, after)) = rest.split_first() {
        let code = after.get(..2).and_then(|hex| std::str::from_utf8(hex).ok());
        match code.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(byte) if first == b'%' => {
                out.push(byte);
                rest = &after[2..];
            }
            _ => {
                out.push(first);
                rest = after;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether `text` holds a marked value or the master key: as it is, in other capitals,
/// percent-encoded once or twice, or cut to its first or last characters.
fn holds_a_secret(text: &str, master: &str) -> bool {
    let mut pieces = vec![&MARK[..CUT], &END[END.len() - CUT..]];
    if !master.is_empty() {
        // Longer than four, because the master key is random.
        pieces.extend([&master[..8], &master[master.len() - 8..]]);
    }
    let pieces: Vec<String> = pieces.iter().map(|piece| piece.to_lowercase()).collect();
    let once = percent_decoded(text);
    let twice = percent_decoded(&once);
    [text, &once, &twice].iter().any(|text| {
        let text = text.to_lowercase();
        pieces.iter().any(|piece| text.contains(piece))
    })
}

fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    let own = |(k, v): &(&str, &str)| ((*k).to_owned(), (*v).to_owned());
    pairs.iter().map(own).collect()
}

/// Put a marked value in every place that can hold a secret. The master key has a fixed
/// form, so the caller makes it and searches for its text.
fn every_secret(dir: &Path, keychain: &FakeKeychain, master: &str) {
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

    let credential = |name: &str| {
        serde_json::to_string(&PairingCredential {
            revision: REVISION.to_owned(),
            worker: marked(&format!("{name}-worker")),
            enrolment: marked(&format!("{name}-enrolment")),
        })
        .unwrap()
    };
    let entries = [
        (kc::ACCOUNT_MASTER_KEY, master.to_owned()),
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
}

/// One service that is collected and has a device to link, so that the code that reads
/// stored logins runs.
fn honeygain() -> CatalogEntryMeta {
    let mut entry = CatalogEntryMeta::default();
    entry.slug = "honeygain".to_owned();
    entry.name = "Honeygain".to_owned();
    entry.collector_type = "api".to_owned();
    entry.required_credential_keys = vec!["EMAIL".to_owned(), "PASSWORD".to_owned()];
    entry.device_link = Some(DeviceLinkMeta {
        id_env: "DEVICE_UUID".to_owned(),
        ..DeviceLinkMeta::default()
    });
    entry
}

fn engines(keychain: Arc<FakeKeychain>) -> Engines {
    Engines {
        runtime: Arc::new(FakeContainerRuntime::default()),
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain,
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: Arc::new(FakePairingEnroller::default()),
        catalog: Arc::new(FakeCatalogProvider::new(vec![honeygain()])),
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

/// The test asks nobody for a rate.
pub(super) struct NoRates;

impl RateSource for NoRates {
    fn get(&self, _: String) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        Box::pin(async { Err("no network here".to_owned()) })
    }
}

/// What the money code tells the window.
#[derive(Clone, Default)]
struct Told(Arc<Mutex<Vec<String>>>);

impl EarningsEvents for Told {
    fn emit(&self, name: &str, payload: serde_json::Value) {
        self.0.lock().unwrap().push(format!("{name}: {payload}"));
    }
}

/// The user always chooses this file.
struct SaveTo(PathBuf);

impl Dialogs for SaveTo {
    fn save(&self, _: &SaveDialog) -> Result<String, String> {
        Ok(self.0.to_str().unwrap().to_owned())
    }

    fn open(&self, _: &OpenDialog) -> Result<String, String> {
        unreachable!()
    }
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
    fn put(&self, text: &str) -> Result<(Copied, u64), NotCopied> {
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
            assert!(!holds_a_secret(text, master), "{from} holds a secret");
        }
    }
}

struct Desk {
    app: Arc<DesktopApp>,
    events: Arc<RecordingEventSink>,
    setup: WinSetupService,
    copier: Arc<SecretCopier>,
    money: Money,
    clip: Arc<Clip>,
    dir: PathBuf,
}

/// Run what `command` runs, with good and with wrong input.
fn call(command: &str, desk: &Desk, seen: &mut Seen) {
    let (app, setup, earnings) = (&desk.app, &desk.setup, &desk.money.earnings);
    let at = command;
    let typed_login = values(&[
        ("HONEYGAIN_EMAIL", "me@example.test"),
        ("HONEYGAIN_PASSWORD", &marked("typed")),
    ]);
    match command {
        "desktop_info" => seen.add(at, desktop_info()),
        // Yes or no.
        "take_setup_resume" => {}
        // `a_broken_or_old_file` fills this one with the error of a failed start.
        "takeover_status" => seen.add(at, TakeoverUiStatus::default()),
        "get_app_state" => {
            seen.add(at, block_on(earnings.get_app_state()));
            seen.add(at, release::release_notice_at(&desk.dir, "0.0.1"));
        }
        "get_credentials" => {
            for slug in ["honeygain", "no-such"] {
                seen.add(at, earnings.get_credentials(slug));
            }
        }
        "save_credentials" => {
            seen.add(at, earnings.save_credentials("no-such", &typed_login));
            seen.add(at, earnings.save_credentials("honeygain", &typed_login));
            // The password was stored, and the window learns only that.
            let view = earnings.get_credentials("honeygain").unwrap();
            assert_eq!(view.values["HONEYGAIN_EMAIL"], "me@example.test");
            assert!(view.saved_secrets["HONEYGAIN_PASSWORD"]);
            seen.add(at, view);
        }
        // A service without a check: the others ask the provider.
        "test_service_credentials" => {
            let check = earnings.test_service_credentials("no-such", &typed_login);
            seen.add(at, block_on(check));
        }
        // This computer joined a server, which reads the balances.
        "collect_service" => {
            for slug in ["honeygain", "no-such"] {
                seen.add(at, block_on(earnings.collect_service(slug)));
            }
        }
        "export_income_csv" => {
            let (live, to) = (&*desk.money.live, SaveTo(desk.dir.join("income.csv")));
            for (start, currency) in [("", "USD"), ("no day", "USD"), ("", "EUR")] {
                let done = income::export_income_csv(&**app, live, &to, start, "", currency);
                seen.add(at, done.map_err(|why| why.message));
            }
            seen.add(at, std::fs::read_to_string(&to.0).unwrap());
        }
        "get_earnings_summary" => seen.add(at, earnings.get_earnings_summary()),
        "list_payouts" => seen.add(at, earnings.list_payouts("")),
        "record_payout" | "remove_payout" => {
            seen.add(at, earnings.record_payout("honeygain", -1.0, "", "", ""));
            let paid = earnings.record_payout("honeygain", 1.0, "USD", "", "");
            let id = paid.as_ref().unwrap().id;
            seen.add(at, paid);
            seen.add(at, earnings.remove_payout(id));
            seen.add(at, earnings.remove_payout(id));
        }
        "reminder_action" => {
            for action in ["snooze", "no-such"] {
                let done = earnings.reminder_action("honeygain", "cashout", action, "", 1);
                seen.add(at, done);
            }
        }
        "preview_import" | "apply_import" => {
            let secret = marked("imported");
            let env = format!("HONEYGAIN_EMAIL=you@example.test\nHONEYGAIN_PASSWORD={secret}\n");
            let broken = format!("{{\"honeygain\": {secret}");
            let live = &*desk.money.live;
            for (name, content) in [(".env", env), ("user-config.json", broken)] {
                let files = vec![ImportFile {
                    name: name.to_owned(),
                    content,
                }];
                let asked = ImportRequest {
                    source: "money4band".to_owned(),
                    files: files.clone(),
                };
                let preview = importers::preview_import(&**app, live, &asked);
                if name == ".env" {
                    assert!(!preview.as_ref().unwrap().rows.is_empty());
                }
                seen.add(at, preview);
                let wanted = ImportApplyRequest {
                    source: asked.source,
                    files,
                    slugs: vec!["honeygain".to_owned()],
                    ..ImportApplyRequest::default()
                };
                let done = importers::apply_import(&**app, live, &wanted);
                assert_eq!(done.is_ok(), name == ".env");
                seen.add(at, done.map_err(|(_, why)| why));
            }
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
        "remove_background_helper" => {
            seen.add(at, helper::remove_background_helper(&FailingHelper))
        }
        "background_helper_status" => seen.add(
            at,
            helper::background_helper_status(
                &FailingHelper,
                &desk.dir,
                "4.0.0",
                &|_| None,
                Some(&|| None),
            ),
        ),
        "dismiss_release_notice" => seen.add(at, release::dismiss_release_notice(&desk.dir, "v9")),
        "host_check" => seen.add(at, setup.host_check()),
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
            // Two minutes later the clipboard cannot be emptied, and the window is told.
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .unwrap()
                .block_on(desk.copier.empty_later(1));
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

fn every_command_without_a_secret(master: &str) {
    let dir = tempfile::TempDir::new().unwrap();
    let keychain = Arc::new(FakeKeychain::default());
    every_secret(dir.path(), &keychain, master);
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
    // With an identity this version opens the folder.
    ClientIdentity::load_or_init(dir.path(), None).unwrap();
    app.startup(opts).unwrap();
    let login = marked("login");
    let logins = values(&[
        ("EMAIL", &login),
        ("PASSWORD", &login),
        ("DEVICE_UUID", DEVICE),
    ]);
    app.save_credentials("honeygain", &logins).unwrap();
    assert_eq!(app.get_credentials("honeygain").unwrap(), logins);
    app.with_store_mut(|store| {
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
                     VALUES ('honeygain', 'c-1', 'cashpilot-honeygain', 'x', 'running', 'docker', '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO pending_device_links(slug, device_id, attempts, first_at, next_at, gave_up)
                     VALUES ('honeygain', ?1, 1, 0, 0, 0)",
                    [DEVICE],
                )?;
                Ok(())
            })
            .unwrap();
    })
    .unwrap();

    // The stored login was read for both pages: the service counts as set up, and its
    // device id was found.
    let state = block_on(app.get_app_state()).unwrap();
    assert_eq!(state.retrying_devices["honeygain"], DEVICE);
    let settings = app.get_settings_state().unwrap();
    let collectors = settings.collectors.iter();
    assert_eq!(
        collectors
            .map(|row| (row.slug.as_str(), row.configured))
            .collect::<Vec<_>>(),
        [("honeygain", true)]
    );
    // Each secret row of Settings is known here. The window gets no value for it, also no
    // mask, in the answer of the read and of a save.
    let saved = block_on(app.save_settings(&values(&[("hostnamePrefix", "attic")]))).unwrap();
    let secret = |settings: &SettingsState| -> Vec<(String, String, Option<bool>)> {
        let rows = settings.environment.iter().filter(|row| row.secret);
        rows.map(|row| (row.key.clone(), row.value.clone(), row.saved))
            .collect()
    };
    let hidden = [
        "fleetApiKey",
        "upstreamKey",
        "earnfmSupabaseAnonKey",
        "repocketFirebaseKey",
    ]
    .map(|key| (key.to_owned(), String::new(), Some(true)));
    assert_eq!(
        [secret(&settings), secret(&saved)],
        [hidden.to_vec(), hidden.to_vec()]
    );

    let clip = Arc::new(Clip::default());
    let providers = Providers {
        balances: LiveCollectorRegistry::default(),
        rates: Arc::new(NoRates),
    };
    let link = EarningsLink::default();
    let (earnings, catalog) = earnings::put_together(&app, shipped().catalog(), &link, providers);
    let about_money = Told::default();
    earnings.set_events(Arc::new(about_money.clone()));
    let desk = Desk {
        money: Money::new(earnings, catalog),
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
    assert!(commands.len() > 20);
    let mut seen = Seen::default();
    for command in &commands {
        call(command, &desk, &mut seen);
    }
    // The same reads while the keychain does not answer.
    let locked = KeychainError::LockedOrDenied("locked".to_owned());
    keychain.set_get_error(Some(locked));
    for command in ["get_app_state", "get_settings_state", "save_settings"] {
        call(command, &desk, &mut seen);
    }
    keychain.set_get_error(None);
    desk.app.emit_error("test", "the events are read");
    let _ = desk.app.shutdown();
    let events = desk.events.events();
    let told =
        |event: &AppEvent| matches!(event, AppEvent::Error { scope, .. } if scope == "clipboard");
    assert!(events.iter().any(told), "no event about the clipboard");
    seen.add("an event", format!("{events:?}"));
    seen.add("an event about money", &*about_money.0.lock().unwrap());
    read_logs(&desk.dir, &mut seen);
    seen.check(master);
}

/// A balance that cannot be read, with the whole login in the reason.
struct Repeats;

impl CollectorRegistry for Repeats {
    fn supports(&self, slug: &str) -> bool {
        slug == "honeygain"
    }

    fn collect<'a>(
        &'a self,
        _: &'a str,
        login: &'a BTreeMap<String, String>,
        _: tokio_util::sync::CancellationToken,
    ) -> BoxFuture<'a, Result<Collected, ProviderError>> {
        let kind = String::new();
        let message = format!("refused: {login:?}");
        assert!(message.contains(MARK));
        Box::pin(async { Err(ProviderError { message, kind }) })
    }
}

/// A provider on this computer. It refuses every request with the text of the request.
fn a_provider_that_repeats() -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", port.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::clone(&asked);
    std::thread::spawn(move || {
        for stream in port.incoming() {
            let (mut stream, mut request, mut part) = (stream.unwrap(), Vec::new(), [0; 1024]);
            loop {
                let text = String::from_utf8_lossy(&request).to_lowercase();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head.split_once("content-length: ").map_or("0", |(_, n)| n);
                    let length = length.lines().next().unwrap_or("0");
                    if body.len() >= length.trim().parse().unwrap() {
                        break;
                    }
                }
                match stream.read(&mut part) {
                    Ok(n) if n > 0 => request.extend_from_slice(&part[..n]),
                    _ => break,
                }
            }
            let text = String::from_utf8_lossy(&request).into_owned();
            let answer = serde_json::json!({ "error": text, "message": text }).to_string();
            requests.lock().unwrap().push(text);
            let _ = write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    (base, asked)
}

/// The money code of a computer that reads its balances itself. `at` is where a login is checked.
pub(crate) fn lead_with(dir: &Path, at: EndpointOverrides) -> Money {
    lead(dir, at, Arc::new(RecordingEventSink::new()))
}

fn lead(dir: &Path, at: EndpointOverrides, events: Arc<RecordingEventSink>) -> Money {
    let app = Arc::new(DesktopApp::new(
        engines(Arc::new(FakeKeychain::default())),
        events,
    ));
    ClientIdentity::load_or_init(dir, None).unwrap();
    app.startup(StartupOptions::new(dir)).unwrap();
    let catalog = Arc::new(LiveEarningsCatalog::new(shipped().catalog(), None));
    let clock = Arc::new(SystemClock);
    let deps = EarningsDeps {
        catalog: Arc::clone(&catalog) as _,
        exchange: Arc::new(Exchange::new(Arc::new(NoRates), Arc::clone(&clock) as _)),
        collectors: Arc::new(Repeats),
        checker: Some(Arc::new(LiveCollectorRegistry::new(
            HttpClient::default(),
            at,
        ))),
        clock,
    };
    Money::new(EarningsApp::new(app, deps), catalog)
}

/// The provider says the login back, when it is checked and when the balance is read.
#[test]
fn a_provider_that_repeats_a_login_does_not_give_it_away() {
    let dir = tempfile::TempDir::new().unwrap();
    let (base, asked) = a_provider_that_repeats();
    let events = Arc::new(RecordingEventSink::new());
    let at = EndpointOverrides::new().with_base("honeygain", &base);
    let money = lead(dir.path(), at, events.clone());
    let (earnings, told) = (&money.earnings, Told::default());
    earnings.set_events(Arc::new(told.clone()));
    let login = values(&[
        ("HONEYGAIN_EMAIL", "me@example.test"),
        ("HONEYGAIN_PASSWORD", &marked("login")),
    ]);
    let mut seen = Seen::default();

    let checked = block_on(earnings.test_service_credentials("honeygain", &login));
    assert_eq!(checked.as_ref().unwrap().outcome, "rejected");
    seen.add("test_service_credentials", checked);
    let asked = asked.lock().unwrap();
    assert!(asked.iter().any(|request| request.contains(MARK)));

    earnings.save_credentials("honeygain", &login).unwrap();
    let read = block_on(earnings.collect_service("honeygain"));
    seen.add("collect_service", read);
    block_on(earnings.collect_all(earnings.app().cancellation_token()));
    let state = block_on(earnings.get_app_state()).unwrap();
    assert!(
        state
            .earnings
            .iter()
            .any(|row| row.error.starts_with("refused"))
    );
    seen.add("get_app_state", state);
    seen.add("get_earnings_summary", earnings.get_earnings_summary());
    let told = told.0.lock().unwrap();
    assert!(told.iter().any(|event| event.contains("refused")));
    seen.add("an event about money", &*told);
    seen.add("an event", format!("{:?}", events.events()));
    read_logs(dir.path(), &mut seen);
    seen.check("");
}

/// A start that fails shows its error on the first page.
fn a_broken_or_old_file(master: &str) {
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
            every_secret(dir.path(), &keychain, master);
        }
        std::fs::write(dir.path().join(file), content).unwrap();
        // The start must stop at the broken file, not at a missing identity.
        ClientIdentity::load_or_init(dir.path(), None).unwrap();
        let events = Arc::new(RecordingEventSink::new());
        let app = DesktopApp::new(engines(keychain), events.clone());
        if let Err(error) = app.startup(StartupOptions::new(dir.path())) {
            failed += 1;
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
    seen.check(master);
}

/// The search finds a value that was changed on its way, and nothing in other text.
#[test]
fn the_search_finds_a_changed_secret() {
    let secret = marked("example");
    let percent = |text: &str| {
        text.bytes()
            .map(|b| format!("%{b:02x}"))
            .collect::<String>()
    };
    let (first, last) = (&secret[..CUT], &secret[secret.len() - CUT..]);
    for changed in [
        secret.clone(),
        secret.to_uppercase(),
        percent(&secret),
        percent(&percent(&secret)),
        percent(&secret).to_uppercase(),
        format!("{first}..."),
        format!("...{last}"),
    ] {
        assert!(holds_a_secret(&format!("a {changed} b"), ""), "{changed}");
    }
    let master = MasterKey::generate().unwrap().to_base64();
    for changed in [&master[..8], &master[master.len() - 8..], &percent(&master)] {
        assert!(holds_a_secret(changed, &master));
        assert!(!holds_a_secret(changed, ""));
    }
    for clean in [
        "",
        "100% of 5 %",
        "%zq %7",
        cashpilot_desktop_app::KEY_MASK,
        DEVICE,
    ] {
        assert!(!holds_a_secret(clean, &master), "{clean}");
    }
}

/// Both run in a process of their own, because its printed lines are searched too. This
/// process makes the master key, so it can search for it in them.
#[test]
fn no_secret_reaches_the_window_or_a_log() {
    const CHILD: &str = "CASHPILOT_TEST_MASTER_KEY";
    if let Ok(master) = std::env::var(CHILD) {
        every_command_without_a_secret(&master);
        a_broken_or_old_file(&master);
        eprintln!("both parts ran");
        return;
    }
    let master = MasterKey::generate().unwrap().to_base64();
    let name = std::thread::current().name().unwrap().to_owned();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&name, "--exact", "--nocapture"])
        .env(CHILD, &master)
        .output()
        .unwrap();
    let printed = [output.stdout, output.stderr].concat();
    let printed = String::from_utf8_lossy(&printed);
    assert!(
        !holds_a_secret(&printed, &master),
        "a printed line holds a marked secret"
    );
    assert!(
        output.status.success() && printed.contains("both parts ran"),
        "{printed}"
    );
}
