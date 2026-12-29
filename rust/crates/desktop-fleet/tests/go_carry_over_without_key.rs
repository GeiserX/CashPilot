//! A Go 2.x carry-over stopped between its `config.json` marker and `pairing.json`, whose
//! shared 1.x keychain accounts another data folder's publication deleted since (Go
//! `internal/config/pairing.go:118-124`). Go keeps such a folder as it is, says that no key
//! is available, and waits for the user to join or leave (`mode.go:431-463`,
//! `upstream_client.go:321-328`). Both startup repairs do the same.

use cashpilot_desktop_app::traits::{
    FakeCatalogProvider, FakeContainerRuntime, FakeLanFence, FakeSchedulerProvider,
    FakeServiceRegistrar, FakeUpstreamProvider,
};
use cashpilot_desktop_app::{
    DesktopApp, Engines, FakeFirewall, FakeKeychain, JoinRequest, Keychain, NoopEventSink,
    StartupOptions,
};
use cashpilot_desktop_fleet::{
    DesktopPairingEnroller, DesktopUpstreamManager, FakeUpstreamTransport, HeartbeatResponse,
    PairingStore, PublicationRepair, TransportError, get_mode_state, join_cashpilot,
    switch_to_lead,
};
use cashpilot_desktop_runtime::client_id::ClientIdentity;
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, DesktopConfig, PAIRING_FILE, Pairing, PairingCredential, load_config,
};
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER, ACCOUNT_PAIRING_ALT, FALLBACK_PAIRING_ALT,
    KEYRING_SERVICE, Secret,
};
use cashpilot_store_desktop::Store;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const A_SERVER: &str = "http://192.168.1.10:8080";
const B_SERVER: &str = "http://192.168.1.20:8080";
const GO_REVISION: &str = "rev-go";
const NEW_KEY: &str = "enr-new";

/// Where Go staged folder B's credential (`savePairingCredential`, `pairing.go:297-305`):
/// the shared keychain entry, or B's own file when the keychain write failed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Staged {
    Keychain,
    File,
}

const BOTH: [Staged; 2] = [Staged::Keychain, Staged::File];

fn cred(enrolment: &str) -> PairingCredential {
    PairingCredential {
        revision: String::new(),
        worker: String::new(),
        enrolment: enrolment.to_owned(),
    }
}

fn config_bytes(dir: &Path) -> String {
    fs::read_to_string(dir.join(CONFIG_FILE)).unwrap()
}

fn config(dir: &Path) -> DesktopConfig {
    load_config(dir).unwrap().0
}

fn pairing(dir: &Path) -> Option<Pairing> {
    let raw = fs::read_to_string(dir.join(PAIRING_FILE)).ok()?;
    Some(serde_json::from_str(&raw).unwrap())
}

fn legacy_left(kc: &FakeKeychain) -> usize {
    [ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER]
        .into_iter()
        .filter(|a| kc.get(KEYRING_SERVICE, a).is_ok())
        .count()
}

/// Folder B's staged credential as it is stored now.
fn staged_now(kc: &FakeKeychain, dir: &Path, at: Staged) -> Option<String> {
    match at {
        Staged::Keychain => kc
            .get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT)
            .ok()
            .map(|s| s.expose().to_owned()),
        Staged::File => fs::read_to_string(dir.join(FALLBACK_PAIRING_ALT)).ok(),
    }
}

/// The bytes Go stages: no owner and no origin.
fn go_credential() -> String {
    format!(r#"{{"revision":"{GO_REVISION}","worker":"","enrolment":"enr-staged"}}"#)
}

/// A keychain with both shared 1.x accounts.
fn keychain() -> Arc<FakeKeychain> {
    let kc = Arc::new(FakeKeychain::new(true));
    for account in [ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER] {
        kc.set(
            KEYRING_SERVICE,
            account,
            &Secret::new(format!("value-of-{account}")),
        )
        .unwrap();
    }
    kc
}

/// Folder B: Go turned server commands off for the carry-over (`mode.go:261-269`), staged
/// the credential and marked config.json, and never wrote pairing.json.
fn folder_b(kc: &FakeKeychain, at: Staged) -> TempDir {
    let dir = TempDir::new().unwrap();
    ClientIdentity::load_or_init(dir.path(), Some("pc")).unwrap();
    let cfg = DesktopConfig {
        mode: "follower".to_owned(),
        upstream_url: B_SERVER.to_owned(),
        pairing_revision: GO_REVISION.to_owned(),
        first_run_complete: true,
        server_commands_off: true,
        ..DesktopConfig::default()
    };
    fs::write(
        dir.path().join(CONFIG_FILE),
        serde_json::to_vec_pretty(&cfg).unwrap(),
    )
    .unwrap();
    match at {
        Staged::Keychain => kc
            .set(
                KEYRING_SERVICE,
                ACCOUNT_PAIRING_ALT,
                &Secret::new(go_credential()),
            )
            .unwrap(),
        Staged::File => fs::write(dir.path().join(FALLBACK_PAIRING_ALT), go_credential()).unwrap(),
    }
    dir
}

/// Another folder publishes through the fleet's publication code.
fn folder_a_publishes(kc: &FakeKeychain) -> TempDir {
    let dir = TempDir::new().unwrap();
    ClientIdentity::load_or_init(dir.path(), Some("other")).unwrap();
    PairingStore::new(dir.path(), kc)
        .publish_pairing("", A_SERVER, false, cred("enr-a"))
        .unwrap();
    assert_eq!(legacy_left(kc), 0, "folder A retired the shared accounts");
    dir
}

/// A desktop app on `dir` with the real enroller, not started yet.
fn app(dir: &Path, kc: &Arc<FakeKeychain>, transport: &Arc<FakeUpstreamTransport>) -> DesktopApp {
    let keychain = Arc::clone(kc) as Arc<dyn Keychain>;
    let enroller = DesktopPairingEnroller::new(
        dir,
        Arc::clone(&keychain),
        Arc::clone(transport) as _,
        "my-pc",
        "cid-1",
    );
    DesktopApp::new(
        Engines {
            runtime: Arc::new(FakeContainerRuntime::default()),
            lan_fence: Arc::new(FakeLanFence::default()),
            keychain,
            registrar: Arc::new(FakeServiceRegistrar::default()),
            firewall: Arc::new(FakeFirewall::default()),
            pairing: Arc::new(enroller),
            catalog: Arc::new(FakeCatalogProvider::default()),
            scheduler: Arc::new(FakeSchedulerProvider::default()),
            upstream: Arc::new(FakeUpstreamProvider::default()),
        },
        Arc::new(NoopEventSink),
    )
}

fn started(
    dir: &Path,
    kc: &Arc<FakeKeychain>,
    transport: &Arc<FakeUpstreamTransport>,
) -> DesktopApp {
    let app = app(dir, kc, transport);
    if let Err(err) = app.startup(StartupOptions::new(dir)) {
        panic!("the start must succeed: {err}");
    }
    app
}

fn settings(url: &str, key: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("upstreamUrl".to_owned(), url.to_owned()),
        ("upstreamKey".to_owned(), key.to_owned()),
    ])
}

/// `dir` is joined to `B_SERVER` with the key the user typed, on a new revision that both
/// files name, and never with the credential Go staged.
fn assert_joined(dir: &Path, kc: &FakeKeychain) {
    let p = pairing(dir).expect("pairing.json is written");
    let cfg = config(dir);
    assert_ne!(p.revision, GO_REVISION);
    assert_eq!(cfg.pairing_revision, p.revision);
    assert_eq!((p.server_url.as_str(), p.suspended), (B_SERVER, false));
    assert_eq!(
        (cfg.upstream_url.as_str(), cfg.mode.as_str()),
        (B_SERVER, "follower")
    );
    assert!(cfg.server_commands_off, "the upgrade's choice is kept");
    let (live, key) = PairingStore::new(dir, kc)
        .read_pairing_credential(false)
        .unwrap();
    assert_eq!(live, p);
    assert_eq!(key.enrolment, NEW_KEY);
}

fn assert_left(dir: &Path) {
    let p = pairing(dir).expect("pairing.json is written");
    let cfg = config(dir);
    assert_ne!(p.revision, GO_REVISION);
    assert_eq!(cfg.pairing_revision, p.revision);
    assert_eq!(p.server_url, "");
    assert_eq!((cfg.upstream_url.as_str(), cfg.mode.as_str()), ("", "lead"));
}

/// The fleet's repair: another folder's publication took the 1.x keys, so this start and
/// the next change nothing, and nothing Go staged is adopted.
#[test]
fn the_fleet_repair_keeps_a_go_carry_over_whose_key_another_folder_retired() {
    for at in BOTH {
        let kc = keychain();
        let b = folder_b(&kc, at);
        let before = config_bytes(b.path());
        let _a = folder_a_publishes(&kc);
        for start in 0..2 {
            assert_eq!(
                PairingStore::new(b.path(), kc.as_ref())
                    .repair_interrupted_publication(false)
                    .unwrap(),
                PublicationRepair::Unchecked,
                "{at:?}, start {start}"
            );
            assert_eq!(config_bytes(b.path()), before, "{at:?}, start {start}");
            assert!(pairing(b.path()).is_none(), "{at:?}, start {start}");
            assert_eq!(staged_now(&kc, b.path(), at), Some(go_credential()));
        }
    }
}

/// The desktop app's start, after folder A joined from its own Settings: it succeeds,
/// twice, and changes nothing. The computer stays a follower that sends no heartbeat and
/// opens no server API, and its "How this computer runs" card says that no key is
/// available and to join again.
#[tokio::test]
async fn the_app_starts_unjoined_and_says_that_no_key_is_available() {
    use cashpilot_desktop_app::i18n;
    for at in BOTH {
        let kc = keychain();
        let b = folder_b(&kc, at);
        let before = config_bytes(b.path());
        let a = TempDir::new().unwrap();
        started(a.path(), &kc, &Arc::new(FakeUpstreamTransport::default()))
            .save_settings(&settings(A_SERVER, "enr-a"))
            .await
            .unwrap();
        assert_eq!(legacy_left(&kc), 0, "folder A retired the shared accounts");

        for start in 0..2 {
            let transport = Arc::new(FakeUpstreamTransport::default());
            let app = started(b.path(), &kc, &transport);
            app.deliver_startup_effects().await;
            assert_eq!(config_bytes(b.path()), before, "{at:?}, start {start}");
            assert!(pairing(b.path()).is_none(), "{at:?}, start {start}");
            assert_eq!(staged_now(&kc, b.path(), at), Some(go_credential()));
            // Every lead-only job (collection, reminders, the hub switch) reads this mode.
            let shown = app.get_settings_state().unwrap().config;
            assert_eq!(shown.mode, "follower", "not a lead");
            assert!(!shown.fleet_server_enabled);

            // The real heartbeat loop, as it runs for a server in config.json.
            let upstream = Arc::new(DesktopUpstreamManager::new(
                b.path(),
                "my-pc",
                Arc::clone(&kc) as Arc<dyn Keychain>,
                Arc::clone(&transport) as _,
            ));
            upstream
                .start_upstream(Some(Duration::from_secs(3600)))
                .await;
            let said = tokio::time::timeout(Duration::from_secs(10), async {
                while upstream.snapshot().health.last_attempt.is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
            assert!(
                said.is_ok(),
                "{at:?}, start {start}: nothing tells the user"
            );

            let data = TempDir::new().unwrap();
            let store = Store::open_with_accounts(data.path()).unwrap();
            let state = get_mode_state(
                b.path(),
                store.connection(),
                kc.as_ref(),
                &FakeFirewall::default(),
                "/app/cp",
                "my-pc",
                &upstream.snapshot().health,
                CancellationToken::new(),
            )
            .await
            .unwrap();
            upstream.stop_upstream().await;
            assert_eq!(state.mode, "follower");
            let card = state.pairing.expect("the card shows the server");
            assert_eq!(card.server_url, B_SERVER);
            assert_eq!(card.error_code, "no-key");
            assert_eq!(card.last_error, i18n::t("en", "go.app.pairing.noKey", &[]));
            assert!(card.last_error.contains("join again"));
            assert!(card.last_heartbeat.is_empty());

            assert!(transport.sent_payloads().is_empty(), "a key was sent");
            let read = PairingStore::new(b.path(), kc.as_ref())
                .read_pairing_credential(false)
                .unwrap();
            assert_eq!(
                (read.0, read.1.worker.as_str(), read.1.enrolment.as_str()),
                (Pairing::default(), "", ""),
                "no credential for the heartbeat or the server API"
            );
            assert_eq!(config_bytes(b.path()), before, "{at:?}, start {start}");
        }
    }
}

/// From Settings, the user can join again or leave. A join the server refuses changes
/// nothing. The start after each finds a finished pairing.
#[tokio::test]
async fn settings_joins_again_or_leaves() {
    for at in BOTH {
        for leave in [false, true] {
            let kc = keychain();
            let b = folder_b(&kc, at);
            let before = config_bytes(b.path());
            let _a = folder_a_publishes(&kc);
            let transport = Arc::new(FakeUpstreamTransport::failing(TransportError::Unreachable(
                "connection refused".to_owned(),
            )));
            let app = started(b.path(), &kc, &transport);
            if leave {
                app.save_settings(&settings("", ""))
                    .await
                    .unwrap_or_else(|e| panic!("{at:?}: the Leave was refused: {e}"));
                assert_left(b.path());
                assert!(transport.sent_payloads().is_empty());
            } else {
                assert!(
                    app.save_settings(&settings(B_SERVER, NEW_KEY))
                        .await
                        .is_err()
                );
                assert_eq!(config_bytes(b.path()), before, "{at:?}: a refused join");
                assert_eq!(staged_now(&kc, b.path(), at), Some(go_credential()));

                transport.set_default(Ok(HeartbeatResponse {
                    status: "ok".to_owned(),
                    worker_id: 1,
                    ..HeartbeatResponse::default()
                }));
                app.save_settings(&settings(B_SERVER, NEW_KEY))
                    .await
                    .unwrap_or_else(|e| panic!("{at:?}: the join was refused: {e}"));
                assert_joined(b.path(), &kc);
            }

            let after = (config_bytes(b.path()), pairing(b.path()));
            started(b.path(), &kc, &transport);
            assert_eq!((config_bytes(b.path()), pairing(b.path())), after);
        }
    }
}

/// The fleet's mode actions: a join asks to leave first, as Go does while config.json
/// names a server (`mode.go:201-203`), and the Leave then lets it through.
#[tokio::test]
async fn the_mode_actions_leave_and_then_join() {
    for at in BOTH {
        let kc = keychain();
        let b = folder_b(&kc, at);
        let _a = folder_a_publishes(&kc);
        let transport = FakeUpstreamTransport::default();
        let request = JoinRequest::new(B_SERVER, NEW_KEY);
        let join = || {
            join_cashpilot(
                b.path(),
                None,
                kc.as_ref(),
                &transport,
                &request,
                "my-pc",
                "cid-1",
                "",
                CancellationToken::new(),
            )
        };
        assert!(join().await.unwrap_err().contains("already joined"));
        assert!(transport.sent_payloads().is_empty());

        let left = switch_to_lead(
            b.path(),
            kc.as_ref(),
            &FakeFirewall::new(false),
            "/app/cp",
            "my-pc",
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(left.server_url, B_SERVER);
        assert_left(b.path());

        assert!(join().await.unwrap().ok);
        assert_joined(b.path(), &kc);
        assert_eq!(
            PairingStore::new(b.path(), kc.as_ref())
                .repair_interrupted_publication(false)
                .unwrap(),
            PublicationRepair::Nothing
        );
    }
}

/// With no credential Go staged for the marker's revision, a failed first join still
/// clears the server and the mode on both paths: nothing staged, a Go credential for
/// another revision, or a credential this build staged with no owner tag.
#[test]
fn a_failed_first_join_go_did_not_stage_is_still_rolled_back() {
    let other_revision = go_credential().replace(GO_REVISION, "rev-other");
    let this_build = go_credential().replace('}', r#","origin":"desktop-4"}"#);
    for staged in [None, Some(other_revision), Some(this_build)] {
        for through_app in [false, true] {
            let kc = keychain();
            let b = folder_b(&kc, Staged::File);
            let file = b.path().join(FALLBACK_PAIRING_ALT);
            match &staged {
                Some(raw) => fs::write(&file, raw).unwrap(),
                None => fs::remove_file(&file).unwrap(),
            }
            let _a = folder_a_publishes(&kc);
            if through_app {
                started(b.path(), &kc, &Arc::new(FakeUpstreamTransport::default()));
            } else {
                assert_eq!(
                    PairingStore::new(b.path(), kc.as_ref())
                        .repair_interrupted_publication(false)
                        .unwrap(),
                    PublicationRepair::RolledBack
                );
            }
            let cfg = config(b.path());
            assert_eq!(
                (
                    cfg.pairing_revision.as_str(),
                    cfg.upstream_url.as_str(),
                    cfg.mode.as_str()
                ),
                ("", "", "lead"),
                "{staged:?}, app: {through_app}"
            );
            assert!(pairing(b.path()).is_none());
        }
    }
}

/// With a live pairing.json the rollback still goes to that pairing, also when Go staged
/// the stopped publication's credential.
#[test]
fn with_a_live_pairing_a_go_staged_join_still_rolls_back_to_it() {
    let kc = keychain();
    let b = folder_b(&kc, Staged::File);
    let live = r#"{"revision":"rev-live","serverUrl":"http://192.168.1.30:8080"}"#;
    fs::write(b.path().join(PAIRING_FILE), live).unwrap();
    let _a = folder_a_publishes(&kc);
    assert_eq!(
        PairingStore::new(b.path(), kc.as_ref())
            .repair_interrupted_publication(false)
            .unwrap(),
        PublicationRepair::RolledBack
    );
    let cfg = config(b.path());
    assert_eq!(
        (
            cfg.pairing_revision.as_str(),
            cfg.upstream_url.as_str(),
            cfg.mode.as_str()
        ),
        ("rev-live", "http://192.168.1.30:8080", "follower")
    );
}
