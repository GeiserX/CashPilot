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
use crate::fleet::Link;
use crate::money::Money;
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_desktop_app::{
    AppEvent, BoxFuture, CatalogEntryMeta, ClipboardFailed, Copied, DeviceLinkMeta, Engines,
    FakeCatalogProvider, FakeContainerRuntime, FakeFirewall, FakeKeychain, FakeLanFence,
    FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar, FakeUpstreamProvider,
    Keychain, KeychainError, NotCopied, RecordingEventSink, SecretClipboard, SecretName,
    check_link,
};
use cashpilot_desktop_backup::compose;
use cashpilot_desktop_backup::host::{Dialogs, OpenDialog, SaveDialog};
use cashpilot_desktop_backup::importers::{self, ImportApplyRequest, ImportFile, ImportRequest};
use cashpilot_desktop_backup::income;
use cashpilot_desktop_earnings::{
    Collected, CollectorRegistry, EarningsApp, EarningsDeps, EarningsEvents, Exchange,
    LiveCollectorRegistry, LiveEarningsCatalog, ProviderError, RateSource, SystemClock,
};
use cashpilot_desktop_runtime::client_id::ClientIdentity;
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, CollectorKeys, DesktopConfig, ENV_EARNFM_KEY, ENV_REPOCKET_KEY, PAIRING_FILE,
    Pairing, PairingCredential, save_config,
};
use cashpilot_desktop_runtime::crypto::MasterKey;
use cashpilot_desktop_runtime::helper::{HelperManager, HelperStatus};
use cashpilot_desktop_runtime::keychain as kc;
use cashpilot_desktop_runtime::turn::HelperLock;
use cashpilot_desktop_services::lifecycle::RemovalRequest;
use cashpilot_desktop_services::{CustomDefinition, CustomEnv};
use cashpilot_desktop_shell::{helper, release};
use cashpilot_desktop_start::activity::ActivityParts;
use cashpilot_desktop_start::deploy::{Choice, Deploys, WalletChoice};
use cashpilot_desktop_start::earnings::Providers;
use cashpilot_desktop_start::fleet::{FleetParts, LiveDeviceLinkRegistrar};
use cashpilot_desktop_start::ip_checks::IpChecks;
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

pub(super) fn engines(keychain: Arc<FakeKeychain>) -> Engines {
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

/// The language of the messages is one for the whole process, and the tests run side by side. A test
/// that needs a language or changes it holds this. At its end the language is as it was before.
pub(crate) struct InLanguage {
    before: String,
    _alone: std::sync::MutexGuard<'static, ()>,
}

pub(crate) fn in_language(code: &str) -> InLanguage {
    static ALONE: Mutex<()> = Mutex::new(());
    let alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let before = i18n::current();
    i18n::set_current(code);
    InLanguage {
        before,
        _alone: alone,
    }
}

impl Drop for InLanguage {
    fn drop(&mut self) {
        i18n::set_current(&self.before);
    }
}

/// An app whose start is not over. Nothing in it reaches this computer.
pub(super) fn app_that_waits() -> DesktopApp {
    app_that_tells(Arc::new(RecordingEventSink::new()))
}

pub(super) fn app_that_tells(events: Arc<RecordingEventSink>) -> DesktopApp {
    DesktopApp::new(engines(Arc::new(FakeKeychain::default())), events)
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

/// Where no Docker answers. The tests that start the whole app run in a process that has only this.
const NO_DOCKER: &str = "tcp://127.0.0.1:9";

/// The parts of the product, which reach nothing outside of the test. The providers are at `at`.
fn cut_off(product: Parts, keychain: Arc<FakeKeychain>, at: &EndpointOverrides) -> Parts {
    assert_eq!(std::env::var("DOCKER_HOST").as_deref(), Ok(NO_DOCKER));
    Parts {
        others: Engines {
            keychain,
            registrar: Arc::new(FakeServiceRegistrar::default()),
            firewall: Arc::new(FakeFirewall::default()),
            ..Engines::product()
        },
        lookup: || Box::pin(async { String::new() }),
        providers: Providers {
            balances: LiveCollectorRegistry::new(HttpClient::default(), at.clone()),
            rates: Arc::new(NoRates),
            node: "http://127.0.0.1:9".to_owned(),
        },
        fleet: FleetParts {
            links: LiveDeviceLinkRegistrar::new(HttpClient::default(), at.clone()),
            listen: |address, _| std::net::TcpListener::bind((address, 0)),
            ..product.fleet
        },
        // No list is downloaded.
        ip_checks: IpChecks {
            sources: None,
            ..product.ip_checks
        },
        // Nor is the table of the networks.
        activity: ActivityParts {
            networks: String::new(),
            ..product.activity
        },
        ..product
    }
}

/// The whole app, as the window has it. The providers that it asks are at `at`.
fn whole_app(
    dir: &Path,
    keychain: Arc<FakeKeychain>,
    events: Arc<RecordingEventSink>,
    env: &[(&str, String)],
    at: &EndpointOverrides,
) -> Desktop {
    let desktop = Desktop::new(cut_off(product_parts(), keychain, at), events);
    let mut opts = StartupOptions::new(dir);
    let env = env.iter().map(|(k, v)| ((*k).to_owned(), v.clone()));
    opts.env = env.collect();
    opts.other_accounts = |_| None;
    // With an identity this version opens the folder.
    ClientIdentity::load_or_init(dir, None).unwrap();
    let turn = WorkTurn::for_window(dir, std::time::Duration::ZERO, &|| false).unwrap();
    desktop
        .start(opts, tauri::async_runtime::handle().inner(), &turn)
        .unwrap();
    desktop
}

/// The test asks nobody for a rate.
struct NoRates;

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
    link: Link,
    here: Desktop,
    deploys: Arc<Deploys>,
    clip: Arc<Clip>,
    dir: PathBuf,
}

/// What a round of Activity stored just now.
fn measured(app: &DesktopApp) {
    let rows = "INSERT INTO activity_samples (container, window_end, status)
        VALUES ('cashpilot-honeygain', unixepoch(), 'ok');
        INSERT INTO activity_dest_raw (container, window_end, dir, proto, ip, port, class)
        VALUES ('cashpilot-honeygain', unixepoch(), 'out', 'tcp', '203.0.113.25', 25, 'public');
        INSERT INTO activity_alerts (kind, subject, message, created_at)
        VALUES ('activity_mail', 'cashpilot-honeygain', 'it sent mail', unixepoch());";
    let stored = app.with_store_mut(|store| store.write(|tx| Ok(tx.execute_batch(rows)?)));
    stored.unwrap().unwrap();
}

/// Run what `command` runs, with good and with wrong input.
fn call(command: &str, desk: &Desk, seen: &mut Seen) {
    let (app, setup, earnings) = (&desk.app, &desk.setup, &desk.money.earnings);
    let (fleet, here) = (&desk.link.fleet, &desk.here);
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
        "start_note_shown" => seen.add(at, news_are_read(&desk.dir)),
        "get_app_state" => {
            // One of the user, with a login. The command is no secret: the editor shows it. The
            // state has no use for it.
            let mine = CustomDefinition {
                name: "Mine".to_owned(),
                image: "example/mine:1".to_owned(),
                command: "run --as-typed".to_owned(),
                env: vec![CustomEnv {
                    key: "LOGIN".to_owned(),
                    value: marked("own-login"),
                    secret: true,
                }],
                ..CustomDefinition::default()
            };
            let saved = desk.deploys.save_custom_service("", &mine).unwrap();
            for locale in ["en", "de", "ar"] {
                let state = block_on(super::state_of(&desk.here, locale.to_owned()));
                if let Ok(state) = &state {
                    let sent = |s: &&serde_json::Value| s["slug"] == *saved.slug;
                    let sent = state.services.iter().find(sent).expect("it is sent");
                    assert_eq!(sent["custom"], true, "{locale}");
                    assert!(!sent.to_string().contains("as-typed"), "{locale}");
                }
                seen.add(at, state);
            }
            // One that can be read again is in the whole answer at once, not only in the list.
            for deleted in [1, 0] {
                let row = format!("UPDATE custom_services SET deleted = {deleted}");
                let app = &desk.here.app;
                let set = app.with_store_mut(|store| store.write(|tx| Ok(tx.execute_batch(&row)?)));
                set.unwrap().unwrap();
                let state = block_on(super::state_of(&desk.here, "en".to_owned())).unwrap();
                let listed = state.services.iter().any(|s| s["slug"] == *saved.slug);
                let scaled = state.scaling.contains_key(&saved.slug);
                assert_eq!((listed, scaled), (deleted == 0, deleted == 0));
            }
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
        "preflight_service" | "deploy_admin_step" => {
            for slug in ["honeygain", "no-such"] {
                seen.add(at, block_on(desk.deploys.preflight(slug)));
                seen.add(at, block_on(desk.deploys.admin_step(slug)));
            }
        }
        // No Docker answers here. `desktop-start` has a Docker that repeats a login.
        "deploy_service"
        | "deploy_service_leaving_route"
        | "deploy_service_with_admin_approval" => {
            for (slug, image) in [
                ("honeygain", None),
                ("honeygain", Some("a b")),
                ("no-such", None),
            ] {
                let choice = Choice {
                    image: image.map(str::to_owned),
                    leave_route: (command != "deploy_service").then_some(1),
                    ..Choice::default()
                };
                let done = block_on(desk.deploys.deploy(slug, &typed_login, choice));
                assert!(done.is_err());
                seen.add(at, done);
            }
        }
        // `desktop-start` has a Docker that makes a wallet.
        "deploy_service_wallet" => {
            for mode in ["import", "generate", "keep", "no-such"] {
                let choice = Choice {
                    wallet: WalletChoice::new(mode, marked("phrase")),
                    ..Choice::default()
                };
                let work = desk
                    .deploys
                    .deploy_wallet("honeygain", &typed_login, choice);
                let done = block_on(work);
                assert!(done.is_err());
                seen.add(at, done);
            }
        }
        // The one command that gives the words, and only to who asks for them. No service here
        // has any.
        "reveal_wallet_seed" => {
            for slug in ["honeygain", "no-such"] {
                let words = block_on(desk.deploys.reveal_wallet(slug, slug));
                seen.add(at, words.map(|_| "").unwrap_err());
            }
        }
        // It answers nothing.
        "wallet_words_written" => desk.deploys.words_written("honeygain"),
        "accept_session_risk" | "revoke_session_risk" => {
            for slug in ["honeygain", "no-such"] {
                seen.add(at, desk.deploys.accept_risk(slug, "v1"));
                seen.add(at, desk.deploys.revoke_risk(slug));
            }
        }
        "list_custom_services" | "save_custom_service" | "delete_custom_service" => {
            let deploys = &desk.deploys;
            let mut mine = CustomDefinition {
                name: command.replace('_', " "),
                image: "example/mine:1".to_owned(),
                env: vec![CustomEnv {
                    key: "LOGIN".to_owned(),
                    value: marked("own"),
                    secret: true,
                }],
                ..CustomDefinition::default()
            };
            let saved = deploys.save_custom_service("", &mine).unwrap();
            seen.add(at, &saved);
            seen.add(at, deploys.list_custom_services());
            mine.image.clear();
            seen.add(at, deploys.save_custom_service(&saved.slug, &mine));
            for slug in [saved.slug.as_str(), "honeygain", "no-such"] {
                seen.add(at, block_on(deploys.delete_custom_service(slug)));
            }
        }
        "export_compose" => {
            let to = SaveTo(desk.dir.join("docker-compose.yml"));
            for slug in ["honeygain", "no-such"] {
                let body = block_on(desk.deploys.compose_file(&[slug.to_owned()], ""));
                let done = body.and_then(|body| compose::export_compose(&**app, &to, &body));
                assert_eq!(done.is_ok(), slug == "honeygain", "{done:?}");
                seen.add(at, done);
            }
            let file = std::fs::read_to_string(&to.0).unwrap();
            assert!(file.contains("HONEYGAIN_PASSWORD"), "{file}");
            seen.add(at, file);
        }
        "get_fleet_state" => seen.add(at, fleet.get_fleet_state()),
        "add_fleet_device" | "remove_fleet_device" => {
            seen.add(at, fleet.add_fleet_device(&values(&[("name", "")])));
            let added = fleet.add_fleet_device(&values(&[("name", command)]));
            let id = added.as_ref().unwrap().devices.iter();
            let id = id.filter(|d| d.name == command).map(|d| d.id).next();
            seen.add(at, added);
            seen.add(at, fleet.remove_fleet_device(id.unwrap()));
            seen.add(at, fleet.remove_fleet_device(-1));
        }
        "get_mode_state" => seen.add(at, block_on(fleet.get_mode_state())),
        // None of these addresses is joined. A saved login or key must not come back either.
        "join_cash_pilot" => {
            let typed = marked("typed");
            for url in [
                format!("https://me:{typed}@new.example.test"),
                format!("http://me:{typed}@203.0.113.7"),
                format!("http://me:{typed}@169.254.169.254"),
                "http://169.254.169.254".to_owned(),
                "no address".to_owned(),
                String::new(),
            ] {
                let block = format!("CASHPILOT_UI_URL={url}\nCASHPILOT_API_KEY={typed}");
                for asked in [
                    serde_json::json!({ "block": "", "url": url, "key": typed }),
                    serde_json::json!({ "block": block, "url": "", "key": "" }),
                ] {
                    let asked = serde_json::from_value(asked).unwrap();
                    let joined = block_on(fleet.join_cashpilot(&asked));
                    assert!(!joined.as_ref().is_ok_and(|j| j.ok));
                    seen.add(at, joined);
                }
            }
        }
        "switch_to_lead" => seen.add(at, block_on(fleet.switch_to_lead())),
        "start_as_lead" => seen.add(at, block_on(fleet.start_as_lead())),
        "retry_server_commands_firewall_removal" => {
            seen.add(at, block_on(fleet.retry_firewall_removal()));
        }
        // `a_worker_that_repeats` has a worker for these two.
        "deploy_to_worker" => {
            for slug in ["honeygain", "no-such"] {
                let asked = serde_json::json!({ "workerId": 1, "values": typed_login });
                let asked = serde_json::from_value(asked).unwrap();
                seen.add(at, block_on(fleet.deploy_to_worker(slug, &asked)));
            }
        }
        "command_worker_copy" => {
            let done = fleet.command_worker_copy(1, "honeygain", "stop", 1, &[]);
            seen.add(at, block_on(done));
        }
        // No Docker answers in this process, so these say why they could not. The texts of a Docker
        // that repeats a login are tested where they are made.
        "start_service"
        | "stop_service"
        | "start_service_copy"
        | "stop_service_copy"
        | "get_logs"
        | "get_copy_logs"
        | "plan_service_removal"
        | "remove_service_report"
        | "ignore_drift" => {
            for slug in ["proxyrack", "honeygain", "no-such"] {
                let asked = RemovalRequest {
                    delete_data: true,
                    ..RemovalRequest::default()
                };
                match command {
                    "start_service" => seen.add(at, block_on(here.start_service(slug))),
                    "stop_service" => seen.add(at, block_on(here.stop_service(slug))),
                    "start_service_copy" => {
                        seen.add(at, block_on(here.start_service_copy(slug, 2)))
                    }
                    "stop_service_copy" => seen.add(at, block_on(here.stop_service_copy(slug, 2))),
                    "get_logs" => seen.add(at, block_on(here.services.get_logs(slug, 9))),
                    "get_copy_logs" => {
                        seen.add(at, block_on(here.services.get_copy_logs(slug, 2, 9)));
                    }
                    "plan_service_removal" => {
                        seen.add(at, block_on(here.plan_service_removal(slug)));
                    }
                    "remove_service_report" => {
                        seen.add(at, block_on(here.remove_service_report(slug, &asked)));
                    }
                    _ => seen.add(at, here.services.ignore_drift(slug)),
                }
            }
        }
        "container_cli" => seen.add(at, block_on(here.services.container_cli())),
        "refresh_deployments" => seen.add(at, block_on(here.refresh_deployments())),
        "enable_isolation" => seen.add(at, block_on(here.enable_isolation())),
        "get_usage" => {
            for container in ["", "cashpilot-honeygain", "no-such"] {
                seen.add(at, cashpilot_desktop_usage::get_usage(app, 7, container));
            }
        }
        "get_activity"
        | "get_activity_detail"
        | "set_activity_enabled"
        | "delete_activity_data"
        | "refresh_activity_networks" => {
            let activity = here.activity().unwrap();
            for on in [true, false] {
                let switched = block_on(activity.set_activity_enabled(on));
                assert_eq!(switched.as_ref().unwrap().enabled, on);
                seen.add(at, switched);
                // Each of them reads the settings, which hold marked values.
                let read = std::fs::read_to_string(desk.dir.join(CONFIG_FILE)).unwrap();
                assert!(read.contains(MARK));
                measured(app);
                let shown = activity.get_activity(7);
                let shown_all = shown.as_ref().unwrap();
                assert_eq!((shown_all.containers.len(), shown_all.alerts.len()), (1, 1));
                seen.add(at, shown);
                for container in ["cashpilot-honeygain", "no-such"] {
                    let detail = activity.get_activity_detail(container, 7);
                    let rows = usize::from(on && container != "no-such");
                    assert_eq!(detail.as_ref().unwrap().raw.len(), rows);
                    seen.add(at, detail);
                }
                seen.add(at, block_on(activity.refresh_activity_networks()));
                seen.add(at, activity.delete_activity_data());
            }
        }
        "get_image_updates" => seen.add(at, here.services.get_image_updates()),
        "save_image_updates" => {
            for mode in ["notify", "no-such"] {
                let saved = here.services.save_image_updates(mode, 3, &values(&[]));
                seen.add(at, saved);
            }
        }
        "run_image_updates" => {
            let looked = here.check_images().map(block_on);
            seen.add(at, looked);
        }
        "get_language_state" => {
            let webview = ["en".to_owned()];
            seen.add(at, language_now(app, Some(&desk.dir), &[], &webview));
            // Before the start it reads the settings itself, and they are full of secrets.
            let waits = app_that_waits();
            seen.add(at, language_now(&waits, Some(&desk.dir), &[], &webview));
        }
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
        "install_background_helper" => {
            let install = helper::install_background_helper;
            seen.add(at, install(&FailingHelper, "/opt/cashpilot", None));
        }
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
        // They read only what root writes about the VM. Placing reads a login too, and answers
        // nothing. That no error text has it, or the key of the VM's worker, is in the tests of
        // `securevm-linux`.
        "secure_vm_status"
        | "secure_vm_install"
        | "secure_vm_verify"
        | "secure_vm_undo_plan"
        | "secure_vm_undo"
        | "secure_vm_place"
        | "secure_vm_start"
        | "secure_vm_stop" => {}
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
    let _language = in_language("en");
    let dir = tempfile::TempDir::new().unwrap();
    let keychain = Arc::new(FakeKeychain::default());
    every_secret(dir.path(), &keychain, master);
    let events = Arc::new(RecordingEventSink::new());
    let env = [
        (ENV_EARNFM_KEY, marked("env-1")),
        (ENV_REPOCKET_KEY, marked("env-2")),
    ];
    let (base, asked) = a_provider_that_repeats("127.0.0.1");
    let at = EndpointOverrides::new().with_base("honeygain", &base);
    let at = at.with_base("proxyrack", &base);
    let desktop = whole_app(dir.path(), keychain.clone(), events.clone(), &env, &at);
    let app = Arc::clone(&desktop.app);
    let login = marked("login");
    let logins = values(&[
        ("HONEYGAIN_EMAIL", "me@example.test"),
        ("HONEYGAIN_PASSWORD", &login),
    ]);
    app.save_credentials("honeygain", &logins).unwrap();
    assert_eq!(app.get_credentials("honeygain").unwrap(), logins);
    let device = values(&[("API_KEY", &login), ("UUID", DEVICE)]);
    app.save_credentials("proxyrack", &device).unwrap();
    // The next attempt is in 2100: the app's own round does not take the row away meanwhile.
    app.with_store_mut(|store| {
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
                     VALUES ('proxyrack', 'c-1', 'cashpilot-proxyrack', 'x', 'running', 'docker', '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO pending_device_links(slug, device_id, attempts, first_at, next_at, gave_up)
                     VALUES ('proxyrack', ?1, 1, 0, 4102444800, 0)",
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
    assert_eq!(state.retrying_devices["proxyrack"], DEVICE);
    let settings = app.get_settings_state().unwrap();
    let collectors = settings.collectors.iter();
    assert_eq!(
        collectors
            .filter(|row| row.configured)
            .map(|row| row.slug.as_str())
            .collect::<std::collections::BTreeSet<_>>(),
        ["honeygain", "proxyrack"].into()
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
    let about_money = Told::default();
    desktop.earnings.set_events(Arc::new(about_money.clone()));
    let desk = Desk {
        here: desktop.clone(),
        money: Money::new(desktop.earnings, desktop.earnings_catalog),
        link: Link {
            app: app.clone(),
            fleet: desktop.fleet,
        },
        deploys: desktop.deploys,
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
    // These two end the membership, which the others need.
    let ends = ["switch_to_lead", "start_as_lead"];
    for command in commands.iter().filter(|c| !ends.contains(&c.as_str())) {
        call(command, &desk, &mut seen);
    }
    // The same reads while the keychain does not answer.
    let locked = KeychainError::LockedOrDenied("locked".to_owned());
    keychain.set_get_error(Some(locked));
    for command in [
        "get_app_state",
        "get_settings_state",
        "save_settings",
        "get_fleet_state",
        "get_mode_state",
        "switch_to_lead",
    ] {
        call(command, &desk, &mut seen);
    }
    keychain.set_get_error(None);
    // From here on it reads the balances itself, and the provider repeats the login.
    for command in ends.iter().chain(&["get_mode_state", "get_app_state"]) {
        assert!(commands.iter().any(|c| c == command));
        call(command, &desk, &mut seen);
    }
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !asked.lock().unwrap().iter().any(|r| r.contains(MARK)) {
        assert!(std::time::Instant::now() < end, "no login was sent");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    call("get_app_state", &desk, &mut seen);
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

/// A provider or a worker on this computer. It refuses every request with the text of the request,
/// except the question of a deploy what runs there.
fn a_provider_that_repeats(ip: &str) -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let port = std::net::TcpListener::bind((ip, 0)).unwrap();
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
            let member = [marked("accepted"), marked("issued")];
            let (status, answer) = if member.iter().any(|key| text.contains(key)) {
                let key = marked("issued");
                let known =
                    serde_json::json!({ "status": "ok", "worker_id": 1, "worker_key": key });
                ("200 OK", known)
            } else if text.starts_with("GET /api/containers/") {
                let free = serde_json::json!({ "exists": false, "expected_container": "none" });
                ("200 OK", free)
            } else {
                let said = serde_json::json!({ "error": text, "message": text, "detail": text });
                ("401 Unauthorized", said)
            };
            let answer = answer.to_string();
            requests.lock().unwrap().push(text);
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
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
    let mut opts = StartupOptions::new(dir);
    opts.discontinued = shipped().discontinued();
    app.startup(opts).unwrap();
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
    let (base, asked) = a_provider_that_repeats("127.0.0.1");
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

/// Printed by a computer where `a_worker_that_repeats` can ask no worker.
const NO_LAN: &str = "no LAN address here, so no worker was asked";

/// The JSON of a request that `a_provider_that_repeats` got.
fn sent_json(request: &str) -> serde_json::Value {
    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
}

/// The devices that report here, and a worker and a server that say back what they are sent.
fn a_worker_that_repeats() {
    let dir = tempfile::TempDir::new().unwrap();
    let keychain = Arc::new(FakeKeychain::default());
    let key = kc::Secret::new(marked("fleet"));
    keychain
        .set(kc::KEYRING_SERVICE, kc::ACCOUNT_FLEET_KEY, &key)
        .unwrap();
    let config = DesktopConfig {
        first_run_complete: true,
        mode: "lead".to_owned(),
        fleet_server_enabled: true,
        ..DesktopConfig::default()
    };
    save_config(dir.path(), &config).unwrap();
    let events = Arc::new(RecordingEventSink::new());
    let at = EndpointOverrides::new();
    let desktop = whole_app(dir.path(), keychain, events.clone(), &[], &at);
    let (app, fleet) = (&desktop.app, &desktop.fleet);
    let mut seen = Seen::default();

    // The key was typed, and the server says it back with its refusal.
    let (server, asked) = a_provider_that_repeats("127.0.0.1");
    let key = marked("typed");
    let block = format!("CASHPILOT_UI_URL={server}\nCASHPILOT_API_KEY={key}");
    for join in [
        serde_json::json!({ "block": "", "url": server, "key": key }),
        serde_json::json!({ "block": block, "url": "", "key": "" }),
    ] {
        let join = serde_json::from_value(join).unwrap();
        let joined = block_on(fleet.join_cashpilot(&join)).unwrap();
        assert_eq!(joined.code, "key-refused");
        seen.add("join_cash_pilot", joined);
        let asked = std::mem::take(&mut *asked.lock().unwrap());
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains(&key));
    }

    // No command goes to a worker on the loopback address.
    let mut issued = String::new();
    let lan = cashpilot_desktop_app::first_lan_address();
    if lan.is_empty() {
        eprintln!("{NO_LAN}");
    } else {
        let (worker, asked) = a_provider_that_repeats(&lan);
        let beat = serde_json::json!({
            "name": "attic", "url": worker, "client_id": "id-attic",
            "containers": [{ "slug": "honeygain", "status": "running", "instance": 1 }],
            "system_info": { "arch": "x86_64", "os": "linux" },
        });
        let hub = app.engines().upstream.fleet_listen_addr().unwrap();
        let answer = reported(&hub, &marked("fleet"), &beat.to_string());
        issued = answer["worker_key"].as_str().unwrap().to_owned();
        let id = answer["worker_id"].as_i64().unwrap();
        // It takes commands only with this key, after a heartbeat that came with it.
        reported(&hub, &issued, &beat.to_string());

        let stopped = block_on(fleet.command_worker_copy(id, "honeygain", "stop", 1, &[]));
        assert!(stopped.as_ref().unwrap_err().contains("***"), "{stopped:?}");
        seen.add("command_worker_copy", stopped);
        let typed = values(&[
            ("HONEYGAIN_EMAIL", "me@example.test"),
            ("HONEYGAIN_PASSWORD", &marked("typed")),
        ]);
        let deploy = serde_json::json!({ "workerId": id, "values": typed });
        let deploy = serde_json::from_value(deploy).unwrap();
        let deployed = block_on(fleet.deploy_to_worker("honeygain", &deploy));
        assert!(deployed.is_err(), "{deployed:?}");
        seen.add("deploy_to_worker", deployed);
        {
            let asked = asked.lock().unwrap();
            let sent = |what: &str| asked.iter().any(|request| request.contains(what));
            // They were sent, so the worker could say them back.
            assert!(sent(&marked("typed")), "the deploy sent no value");
            assert!(sent(&issued) && !sent(&marked("fleet")));
        }
        seen.add("get_fleet_state", fleet.get_fleet_state());
        let mut state = block_on(desktop.earnings.get_app_state()).unwrap();
        fleet.fill(&mut state).unwrap();
        assert_eq!(state.worker_targets.len(), 1);
        seen.add("get_app_state", state);
    }

    // This one lets the computer in. The join and the heartbeats after it name the version.
    let join = serde_json::json!({ "url": server, "key": marked("accepted") });
    let join = serde_json::from_value(join).unwrap();
    let joined = block_on(fleet.join_cashpilot(&join)).unwrap();
    assert!(joined.ok, "{}", joined.code);
    seen.add("join_cash_pilot", joined);
    let late = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while asked.lock().unwrap().len() < 2 {
        assert!(std::time::Instant::now() < late, "no heartbeat came");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    for request in &*asked.lock().unwrap() {
        let version = &sent_json(request)["system_info"]["version"];
        assert_eq!(version, crate::app_version());
    }
    seen.add("get_mode_state", block_on(fleet.get_mode_state()));

    app.shutdown().unwrap();
    let link = Link {
        app: Arc::clone(app),
        fleet: Arc::clone(fleet),
    };
    let late = crate::fleet::change(&link, |_| -> Result<(), String> { panic!("it ran") });
    let late = block_on(late).unwrap_err();
    assert!(late.contains("is closing"), "{late}");
    seen.add("an event", format!("{:?}", events.events()));
    read_logs(dir.path(), &mut seen);
    // Also the key that the hub made for the worker, which has no mark.
    seen.check(&issued);
}

/// The background helper does the work of the window while no window is open, so a server gets the
/// same report from both, with the version of this app.
fn the_helper_reports_what_the_window_reports() {
    let dir = tempfile::TempDir::new().unwrap();
    let keychain = Arc::new(FakeKeychain::default());
    let at = EndpointOverrides::new();
    let (server, asked) = a_provider_that_repeats("127.0.0.1");
    // The last one that came after the first `more`.
    let report = |more: usize| {
        let late = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while asked.lock().unwrap().len() <= more {
            assert!(std::time::Instant::now() < late, "no heartbeat came");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let sent = sent_json(asked.lock().unwrap().last().unwrap());
        sent["system_info"].as_object().unwrap().clone()
    };

    let events = Arc::new(RecordingEventSink::new());
    let desktop = whole_app(dir.path(), keychain.clone(), events, &[], &at);
    let join = serde_json::json!({ "url": server, "key": marked("accepted") });
    let join = serde_json::from_value(join).unwrap();
    let joined = block_on(desktop.fleet.join_cashpilot(&join)).unwrap();
    assert!(joined.ok, "{}", joined.code);
    // The first request is the join.
    let window = report(1);
    desktop.app.shutdown().unwrap();
    drop(desktop);

    let before = asked.lock().unwrap().len();
    let lock = HelperLock::try_take(dir.path()).unwrap().unwrap();
    let turn = WorkTurn::for_helper(dir.path(), &lock).unwrap().unwrap();
    let worker = crate::helper::Worker::new(dir.path()).unwrap();
    let folder = dir.path().to_owned();
    let works = std::thread::spawn(move || {
        worker.work_with(&folder, turn, |parts| cut_off(parts, keychain, &at))
    });
    let helper = report(before);
    // The helper gives way to a window.
    let limit = std::time::Duration::from_secs(60);
    drop(WorkTurn::for_window(dir.path(), limit, &|| false).unwrap());
    works.join().unwrap().unwrap();
    assert_eq!(window["version"], crate::app_version());
    assert_eq!(helper["version"], window["version"]);
    let names = |report: &serde_json::Map<_, _>| report.keys().cloned().collect::<Vec<String>>();
    assert_eq!(names(&helper), names(&window));
}

/// The answer to one heartbeat of a worker.
fn reported(hub: &str, key: &str, body: &str) -> serde_json::Value {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(hub).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .unwrap();
    write!(
        stream,
        "POST /api/workers/heartbeat HTTP/1.1\r\nHost: {hub}\r\nAuthorization: Bearer {key}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    serde_json::from_str(answer.split_once("\r\n\r\n").unwrap().1).unwrap()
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
        let language = || language_now(&app, Some(dir.path()), &[], &[]);
        seen.add("get_language_state", language());
        if let Err(error) = app.startup(StartupOptions::new(dir.path())) {
            failed += 1;
            seen.add("takeover_status", startup_failure_takeover_status(error));
        }
        seen.add("get_language_state", language());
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

/// Before the start the command for the language reads the settings itself. It gives the
/// language and nothing else of the file, also when the language there is another text.
#[test]
fn the_language_before_the_start_is_all_that_leaves_the_settings() {
    let dir = tempfile::TempDir::new().unwrap();
    let master = MasterKey::generate().unwrap().to_base64();
    every_secret(dir.path(), &FakeKeychain::default(), &master);
    let file = dir.path().join(CONFIG_FILE);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(holds_a_secret(&text, &master), "the file has secrets");
    let mut settings: serde_json::Value = serde_json::from_str(&text).unwrap();
    let app = app_that_waits();
    for (saved, preference, active) in [("es", "es", "es"), (&*marked("language"), "", "en")] {
        settings["language"] = saved.into();
        std::fs::write(&file, settings.to_string()).unwrap();
        let said = language_now(&app, Some(dir.path()), &["fr".to_owned()], &[]);
        let wanted =
            cashpilot_desktop_app::language::build_language_state(preference, "fr", active, None);
        let [said, wanted] = [said, wanted].map(|state| serde_json::to_value(state).unwrap());
        assert_eq!(said, wanted);
        assert!(!holds_a_secret(&said.to_string(), &master));
    }
}

/// The started app gives a language and no other text either, and it leaves the file alone.
#[test]
fn the_language_after_the_start_is_all_that_leaves_the_settings() {
    let _language = in_language("en");
    let dir = tempfile::TempDir::new().unwrap();
    let keychain = Arc::new(FakeKeychain::default());
    let start = || {
        let events = Arc::new(RecordingEventSink::new());
        let app = DesktopApp::new(engines(Arc::clone(&keychain)), events);
        app.startup(StartupOptions::new(dir.path())).unwrap();
        app
    };
    let _ = start().shutdown();
    let file = dir.path().join(CONFIG_FILE);
    let text = std::fs::read_to_string(&file).unwrap();
    let mut settings: serde_json::Value = serde_json::from_str(&text).unwrap();
    for (saved, preference) in [("", ""), ("es", "es"), (&*marked("language"), "")] {
        settings["language"] = saved.into();
        std::fs::write(&file, settings.to_string()).unwrap();
        let app = start();
        assert!(app.ready().is_ok());
        let before = std::fs::read_to_string(&file).unwrap();
        let said = language_now(&app, Some(dir.path()), &[], &[]);
        assert_eq!(said.preference, preference, "saved: {saved:?}");
        assert!(!holds_a_secret(&serde_json::to_string(&said).unwrap(), ""));
        let after = std::fs::read_to_string(&file).unwrap();
        assert_eq!(after, before, "the question changed the settings");
        let kept: serde_json::Value = serde_json::from_str(&after).unwrap();
        assert_eq!(kept["language"].as_str().unwrap_or_default(), saved);
        let _ = app.shutdown();
    }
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

/// All four run in a process of their own, because its printed lines are searched too, and
/// because it has no Docker. This process makes the master key, so it can search for it in them.
#[test]
fn no_secret_reaches_the_window_or_a_log() {
    const CHILD: &str = "CASHPILOT_TEST_MASTER_KEY";
    if let Ok(master) = std::env::var(CHILD) {
        every_command_without_a_secret(&master);
        a_broken_or_old_file(&master);
        a_worker_that_repeats();
        the_helper_reports_what_the_window_reports();
        eprintln!("all parts ran");
        return;
    }
    let master = MasterKey::generate().unwrap().to_base64();
    let name = std::thread::current().name().unwrap().to_owned();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&name, "--exact", "--nocapture"])
        .env(CHILD, &master)
        .env("DOCKER_HOST", NO_DOCKER)
        .env_remove("DOCKER_CONTEXT")
        .output()
        .unwrap();
    let printed = [output.stdout, output.stderr].concat();
    let printed = String::from_utf8_lossy(&printed);
    assert!(
        !holds_a_secret(&printed, &master),
        "a printed line holds a marked secret"
    );
    assert!(
        output.status.success() && printed.contains("all parts ran"),
        "{printed}"
    );
    if printed.contains(NO_LAN) {
        use std::io::Write;
        assert!(std::env::var_os("CI").is_none(), "{NO_LAN}");
        // `eprintln!` shows nothing when the test passes.
        let _ = writeln!(std::io::stderr(), "skipped in part: {NO_LAN}");
    }
}
