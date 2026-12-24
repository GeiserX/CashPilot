//! Regression tests for the B19a r2 review fixes. Each test fails on the code
//! before its fix. Key material is derived at runtime, never written as a literal.

use cashpilot_desktop_app::open_gate;
use cashpilot_desktop_app::{
    CredentialError, decrypt_field, encode_credentials_blob, get_credentials, save_credentials,
    save_credentials_keeping,
};
use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey};
use cashpilot_store_desktop::Store;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use tempfile::TempDir;

fn derived_key(label: &str) -> MasterKey {
    let digest = Sha256::digest(label.as_bytes());
    MasterKey::from_bytes(&digest).expect("32-byte sha256")
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn open_store(dir: &TempDir) -> Store {
    Store::open_with_accounts(dir.path().join("data")).expect("open store")
}

fn row_value(store: &Store, slug: &str) -> String {
    store
        .connection()
        .query_row(
            "SELECT value FROM credentials WHERE slug = ?1",
            [slug],
            |r| r.get(0),
        )
        .expect("row exists")
}

fn cutoff_rows(store: &Store) -> i64 {
    store
        .connection()
        .query_row("SELECT COUNT(*) FROM earnings_currency_cutoffs", [], |r| {
            r.get(0)
        })
        .unwrap()
}

/// Go's base64 decoder skips CR and LF anywhere; a stored envelope with line breaks
/// must still decrypt, while a leading space stays an error.
#[test]
fn r2_decrypt_field_accepts_go_base64_line_breaks_only() {
    let key = derived_key(&["r2", "crlf", "material"].join("-"));
    let blob = encode_credentials_blob(&key, &map(&[("user", "u-crlf")])).unwrap();
    let mid = blob.len() / 2;
    let wrapped = format!("{}\r\n{}\n", &blob[..mid], &blob[mid..]);
    let raw = decrypt_field(&key, EncryptedColumn::CredentialsValue, &wrapped)
        .expect("CR/LF inside the envelope is ignored like Go");
    assert_eq!(raw, br#"{"user":"u-crlf"}"#);

    let spaced = format!(" {blob}");
    assert!(decrypt_field(&key, EncryptedColumn::CredentialsValue, &spaced).is_err());
    let tabbed = format!("{}\t{}", &blob[..mid], &blob[mid..]);
    assert!(decrypt_field(&key, EncryptedColumn::CredentialsValue, &tabbed).is_err());
}

/// A save must not overwrite a stored value the active key cannot read, on both save
/// paths, and must not move the earnings cutoff.
#[test]
fn r2_save_refuses_to_overwrite_an_unreadable_credential() {
    let dir = TempDir::new().unwrap();
    let mut store = open_store(&dir);
    let active = derived_key(&["r2", "active", "material"].join("-"));
    let other = derived_key(&["r2", "other", "material"].join("-"));

    let keep_field = format!("{}_{}", "device", "id");
    save_credentials(
        &mut store,
        &other,
        "myst",
        &map(&[(keep_field.as_str(), "dev-7"), ("region", "us")]),
    )
    .unwrap();
    let sealed = row_value(&store, "myst");
    let cutoffs = cutoff_rows(&store);

    let err = save_credentials(&mut store, &active, "myst", &map(&[("region", "eu")]))
        .expect_err("plain save must refuse");
    assert!(matches!(err, CredentialError::Unreadable { .. }), "{err}");
    let err = save_credentials_keeping(
        &mut store,
        &active,
        "myst",
        &map(&[("region", "eu")]),
        &keep_field,
    )
    .expect_err("keeping save must refuse");
    assert!(matches!(err, CredentialError::Unreadable { .. }), "{err}");

    assert_eq!(row_value(&store, "myst"), sealed, "ciphertext untouched");
    assert_eq!(cutoff_rows(&store), cutoffs, "cutoff untouched");
    // The original key still reads every field, including the one to keep.
    let back = get_credentials(&store, &other, "myst").unwrap();
    assert_eq!(back.get(&keep_field).map(String::as_str), Some("dev-7"));
}

/// An explicit delete still removes a row that the active key cannot read.
#[test]
fn r2_delete_still_removes_an_unreadable_credential() {
    let dir = TempDir::new().unwrap();
    let mut store = open_store(&dir);
    let active = derived_key(&["r2", "active", "material"].join("-"));
    let other = derived_key(&["r2", "other", "material"].join("-"));
    save_credentials(&mut store, &other, "myst", &map(&[("region", "us")])).unwrap();
    cashpilot_desktop_app::delete_credentials_with_key(&mut store, &active, "myst").unwrap();
    assert!(get_credentials(&store, &active, "myst").unwrap().is_empty());
}

/// A failed rotation rename must keep the live log instead of truncating it.
#[cfg(unix)]
#[test]
fn r2_log_rotation_keeps_the_live_log_when_rename_fails() {
    use cashpilot_desktop_app::RotatingLogWriter;
    use std::io::Write;

    let dir = TempDir::new().unwrap();
    let logs = dir.path().join("logs");
    std::fs::create_dir(&logs).unwrap();
    let path = logs.join("desktop.log");
    let mut writer = RotatingLogWriter::new(path.clone(), 64);
    writer
        .write_all(b"first entry that must survive\n")
        .unwrap();
    writer.flush().unwrap();

    // A non-empty folder at the backup path makes the rename fail for every user,
    // root included (folder permissions would not stop root).
    let backup = logs.join("desktop.log.1");
    std::fs::create_dir(&backup).unwrap();
    std::fs::write(backup.join("occupied"), b"x").unwrap();
    let res = writer.write(&[b'x'; 60]);

    assert!(res.is_err(), "the rotation error must reach the caller");
    let kept = std::fs::read_to_string(&path).unwrap();
    assert!(
        kept.contains("first entry that must survive"),
        "live log was truncated: {kept:?}"
    );
    assert!(
        backup.is_dir(),
        "the failed rotation must not replace the backup path"
    );

    // Once the backup path is free again, the next write rotates normally.
    std::fs::remove_dir_all(&backup).unwrap();
    writer.write_all(&[b'y'; 60]).unwrap();
    writer.flush().unwrap();
    assert!(backup.is_file());
}

/// A stale removal plan must be refused even when the options name the live container.
#[tokio::test]
async fn r2_removal_rejects_a_stale_plan_whose_options_name_the_replacement() {
    use cashpilot_desktop_app::{
        ContainerRuntime, DeploySpec, FakeContainerRuntime, HeldSlug, RemoveOptions,
    };
    use tokio_util::sync::CancellationToken;

    let rt = FakeContainerRuntime::default();
    let cancel = CancellationToken::new();
    let held = HeldSlug::mint_for_test("storj");
    let mut spec = DeploySpec::default();
    spec.slug = "storj".to_owned();
    spec.image = "storjlabs/storagenode:1.0.0".to_owned();
    spec.instance = 1;

    let a = rt
        .deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone())
        .await
        .unwrap();
    let plan_a = rt
        .plan_removal("storj", 1, None, cancel.clone())
        .await
        .unwrap();
    assert_eq!(plan_a.container_id, a.container_id);

    rt.remove(&held, &plan_a, 1, RemoveOptions::default(), cancel.clone())
        .await
        .unwrap();
    let b = rt
        .deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone())
        .await
        .unwrap();
    assert_ne!(a.container_id, b.container_id);

    let mut opts = RemoveOptions::default();
    opts.container_id = Some(b.container_id.clone());
    let err = rt
        .remove(&held, &plan_a, 1, opts, cancel.clone())
        .await
        .expect_err("the old plan names container A");
    assert!(err.to_string().contains("stale removal plan"), "{err}");

    // B is still deployed, and a fresh plan with the matching ID removes it.
    let plan_b = rt
        .plan_removal("storj", 1, None, cancel.clone())
        .await
        .unwrap();
    assert_eq!(plan_b.container_id, b.container_id);
    let mut opts = RemoveOptions::default();
    opts.container_id = Some(b.container_id.clone());
    rt.remove(&held, &plan_b, 1, opts, cancel).await.unwrap();
}

mod lifecycle {
    use cashpilot_desktop_app::{
        AppEvent, CatalogProvider, ContainerRuntime, DesktopApp, Engines, EventSink,
        FakeCatalogProvider, FakeContainerRuntime, FakeFirewall, FakeKeychain, FakeLanFence,
        FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar, FakeUpstreamProvider,
        Firewall, Keychain, LanFence, PairingEnroller, RecordingEventSink, SchedulerProvider,
        ServiceRegistrar, StartupOptions, UpstreamProvider,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex, OnceLock, Weak};
    use std::time::Duration;
    use tempfile::TempDir;

    pub(crate) fn engines() -> (Engines, Arc<FakeKeychain>) {
        let keychain = Arc::new(FakeKeychain::default());
        let engines = Engines {
            runtime: Arc::new(FakeContainerRuntime::default()) as Arc<dyn ContainerRuntime>,
            lan_fence: Arc::new(FakeLanFence::default()) as Arc<dyn LanFence>,
            keychain: Arc::clone(&keychain) as Arc<dyn Keychain>,
            registrar: Arc::new(FakeServiceRegistrar::default()) as Arc<dyn ServiceRegistrar>,
            firewall: Arc::new(FakeFirewall::default()) as Arc<dyn Firewall>,
            pairing: Arc::new(FakePairingEnroller::default()) as Arc<dyn PairingEnroller>,
            catalog: Arc::new(FakeCatalogProvider::default()) as Arc<dyn CatalogProvider>,
            scheduler: Arc::new(FakeSchedulerProvider::default()) as Arc<dyn SchedulerProvider>,
            upstream: Arc::new(FakeUpstreamProvider::default()) as Arc<dyn UpstreamProvider>,
        };
        (engines, keychain)
    }

    /// A sink that calls `ready()` from inside `emit`, as a GUI listener would.
    #[derive(Default)]
    struct ReadyProbeSink {
        app: OnceLock<Weak<DesktopApp>>,
        seen: Mutex<Vec<Result<(), String>>>,
    }

    impl EventSink for ReadyProbeSink {
        fn emit(&self, event: AppEvent) {
            if let AppEvent::Error { .. } = event
                && let Some(app) = self.app.get().and_then(Weak::upgrade)
            {
                self.seen.lock().unwrap().push(app.ready());
            }
        }
    }

    #[test]
    fn r2_start_failure_is_stored_before_app_error_is_emitted() {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("config.json"), b"{invalid json").unwrap();
        let sink = Arc::new(ReadyProbeSink::default());
        let app = Arc::new(DesktopApp::new(engines().0, Arc::clone(&sink) as Arc<_>));
        sink.app.set(Arc::downgrade(&app)).ok().unwrap();

        let err = app.startup(StartupOptions::new(dir.path())).unwrap_err();
        let seen = sink.seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![Err(err)],
            "the listener must see the stored failure"
        );
    }

    #[test]
    fn r2_fail_start_after_stop_or_ready_emits_nothing() {
        let dir = TempDir::new().unwrap();
        let events = Arc::new(RecordingEventSink::new());
        let app = DesktopApp::new(engines().0, Arc::clone(&events) as Arc<_>);
        app.startup(StartupOptions::new(dir.path())).unwrap();
        events.clear();

        app.fail_start("late", "ignored while ready");
        assert!(
            app.ready().is_ok(),
            "a ready app is not replaced by a late failure"
        );
        app.shutdown().unwrap();
        app.fail_start("late", "ignored after stop");
        assert_eq!(app.ready().unwrap_err(), "app has stopped");
        assert!(events.events().is_empty(), "{:?}", events.events());
    }

    #[test]
    fn r2_second_startup_is_rejected_without_touching_the_ready_app() {
        let dir = TempDir::new().unwrap();
        let events = Arc::new(RecordingEventSink::new());
        let app = DesktopApp::new(engines().0, Arc::clone(&events) as Arc<_>);
        app.startup(StartupOptions::new(dir.path())).unwrap();
        events.clear();

        // The second attempt would fail on this config if it read it at all.
        std::fs::write(dir.path().join("config.json"), b"{invalid json").unwrap();
        let err = app.startup(StartupOptions::new(dir.path())).unwrap_err();
        assert!(err.contains("already ran"), "{err}");
        assert!(app.ready().is_ok());
        app.with_store(|st| {
            st.connection()
                .query_row("SELECT 1", [], |r| r.get::<_, i64>(0))
        })
        .unwrap()
        .unwrap();
        assert!(events.events().is_empty());
    }

    #[test]
    fn r2_concurrent_shutdown_waits_for_the_drain_and_late_hooks_run() {
        let dir = TempDir::new().unwrap();
        let app = Arc::new(DesktopApp::new(
            engines().0,
            Arc::new(RecordingEventSink::new()) as Arc<_>,
        ));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let reentrant = Arc::new(Mutex::new(None));
        {
            let app_weak = Arc::downgrade(&app);
            let reentrant = Arc::clone(&reentrant);
            app.register_shutdown_hook(move || {
                // A hook that calls shutdown() must not wait for itself.
                if let Some(app) = app_weak.upgrade() {
                    *reentrant.lock().unwrap() = Some(app.shutdown());
                }
                entered_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            });
        }

        let first = {
            let app = Arc::clone(&app);
            std::thread::spawn(move || app.shutdown())
        };
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("hook started");
        assert_eq!(*reentrant.lock().unwrap(), Some(Ok(())));

        let (second_tx, second_rx) = mpsc::channel();
        {
            let app = Arc::clone(&app);
            std::thread::spawn(move || second_tx.send(app.shutdown()).unwrap());
        }
        assert!(
            second_rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "a second shutdown must wait while the first one drains"
        );

        let late = Arc::new(AtomicUsize::new(0));
        {
            let late = Arc::clone(&late);
            app.register_shutdown_hook(move || {
                late.fetch_add(1, Ordering::SeqCst);
            });
        }
        assert_eq!(late.load(Ordering::SeqCst), 1, "a late hook runs at once");

        release_tx.send(()).unwrap();
        assert_eq!(first.join().unwrap(), Ok(()));
        assert_eq!(
            second_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Ok(())
        );
        assert_eq!(app.shutdown(), Ok(()));
    }
}

mod pairing {
    use super::lifecycle::engines;
    use cashpilot_desktop_app::{
        AppEvent, DesktopApp, FakeKeychain, FakePairingEnroller, Keychain, KeychainBackendAdapter,
        PairingEnroller, RecordingEventSink, StartupOptions, save_credentials,
    };
    use cashpilot_desktop_runtime::config::{
        DesktopConfig, PAIRING_FILE, Pairing, PairingCredential, read_pairing, save_config,
    };
    use cashpilot_desktop_runtime::keychain::{
        ACCOUNT_MASTER_KEY, ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT, KEYRING_SERVICE, Secret,
    };
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Arc;
    use tempfile::TempDir;

    const HUB: &str = "https://hub.example.test:8443";

    fn seed_follower(dir: &Path, kc: &FakeKeychain, alternate: bool, rev: &str) {
        let pairing = Pairing {
            revision: rev.to_owned(),
            server_url: HUB.to_owned(),
            suspended: false,
            alternate,
            firewall_program: String::new(),
            remove_firewall: false,
        };
        std::fs::write(
            dir.join(PAIRING_FILE),
            serde_json::to_vec_pretty(&pairing).unwrap(),
        )
        .unwrap();
        save_config(
            dir,
            &DesktopConfig {
                mode: "follower".to_owned(),
                upstream_url: HUB.to_owned(),
                pairing_revision: rev.to_owned(),
                first_run_complete: true,
                ..DesktopConfig::default()
            },
        )
        .unwrap();
        let cred = PairingCredential {
            revision: rev.to_owned(),
            worker: format!("wk-{}", rev),
            enrolment: format!("en-{}", rev),
        };
        let account = if alternate {
            ACCOUNT_PAIRING_ALT
        } else {
            ACCOUNT_PAIRING
        };
        kc.set(
            KEYRING_SERVICE,
            account,
            &Secret::new(serde_json::to_string(&cred).unwrap()),
        )
        .unwrap();
    }

    fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    /// Start options for a folder that this version already works with: it has an identity.
    fn start_current(dir: &Path) -> StartupOptions {
        cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(dir, None).unwrap();
        StartupOptions::new(dir)
    }

    /// Clearing only the enrolment key on the same server keeps the live worker.
    #[tokio::test]
    async fn r2_clearing_only_the_enrolment_key_keeps_the_worker() {
        let dir = TempDir::new().unwrap();
        let (engines, kc) = engines();
        seed_follower(dir.path(), &kc, false, "rev-live-1");
        let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
        app.startup(start_current(dir.path())).unwrap();

        app.save_settings(&values(&[("upstreamKey", "")]))
            .await
            .unwrap();

        let (p, cred) = read_pairing(dir.path(), &KeychainBackendAdapter(kc.as_ref()))
            .unwrap()
            .unwrap();
        assert_eq!(p.server_url, HUB);
        let cred = cred.expect("credential for the new revision");
        assert_eq!(cred.worker, "wk-rev-live-1", "the live worker must survive");
        assert_eq!(cred.enrolment, "");

        // The same save again is now a no-op: nothing more is published.
        app.save_settings(&values(&[("upstreamKey", "")]))
            .await
            .unwrap();
        let (p2, _) = read_pairing(dir.path(), &KeychainBackendAdapter(kc.as_ref()))
            .unwrap()
            .unwrap();
        assert_eq!(p2.revision, p.revision);
    }

    /// Two data folders share the OS keychain slots. A folder never replaces or deletes
    /// a slot that holds another folder's credential.
    #[tokio::test]
    async fn r2_a_data_folder_never_touches_another_folders_pairing_slot() {
        let kc = Arc::new(FakeKeychain::default());
        let make_app = |dir: &TempDir| {
            let (mut engines, _) = engines();
            engines.keychain = Arc::clone(&kc) as Arc<dyn Keychain>;
            let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
            app.startup(StartupOptions::new(dir.path())).unwrap();
            app
        };
        let dir_a = TempDir::new().unwrap();
        let dir_b = TempDir::new().unwrap();
        let app_a = make_app(&dir_a);
        let app_b = make_app(&dir_b);

        // A pairs (address only): its credential lands in the alternate slot.
        app_a
            .save_settings(&values(&[("upstreamUrl", HUB)]))
            .await
            .unwrap();
        let backend = KeychainBackendAdapter(kc.as_ref());
        let (pa, cred_a) = read_pairing(dir_a.path(), &backend).unwrap().unwrap();
        assert!(pa.alternate);
        assert!(cred_a.is_some());

        // B's first pairing would also use the alternate slot: it must refuse.
        let err = app_b
            .save_settings(&values(&[(
                "upstreamUrl",
                "https://other.example.test:8443",
            )]))
            .await
            .expect_err("B must not replace A's credential");
        assert!(
            err.contains("another CashPilotClub Desktop data folder"),
            "{err}"
        );
        let (_, still_a) = read_pairing(dir_a.path(), &backend).unwrap().unwrap();
        assert!(still_a.is_some(), "A's credential is intact");

        // B leaves a pairing whose old slot holds A's credential: B must not delete it.
        let b_pairing = Pairing {
            revision: "rev-b".to_owned(),
            server_url: HUB.to_owned(),
            suspended: false,
            alternate: true,
            firewall_program: String::new(),
            remove_firewall: false,
        };
        std::fs::write(
            dir_b.path().join(PAIRING_FILE),
            serde_json::to_vec_pretty(&b_pairing).unwrap(),
        )
        .unwrap();
        let mut b_cfg = cashpilot_desktop_runtime::config::load_config(dir_b.path())
            .unwrap()
            .0;
        b_cfg.mode = "follower".to_owned();
        b_cfg.upstream_url = HUB.to_owned();
        b_cfg.pairing_revision = "rev-b".to_owned();
        save_config(dir_b.path(), &b_cfg).unwrap();
        app_b
            .save_settings(&values(&[("upstreamUrl", "")]))
            .await
            .unwrap();
        let (_, after_b_leave) = read_pairing(dir_a.path(), &backend).unwrap().unwrap();
        assert!(
            after_b_leave.is_some(),
            "B's Leave must not delete A's credential"
        );
    }

    /// An enroller that reports success without publishing a pairing is not a success.
    #[tokio::test]
    async fn r2_enrolment_success_without_a_published_pairing_is_rejected() {
        let dir = TempDir::new().unwrap();
        let (mut engines, _) = engines();
        engines.pairing = Arc::new(FakePairingEnroller::succeeding()) as Arc<dyn PairingEnroller>;
        let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        let key = format!("en-{}", "join");
        let err = app
            .save_settings(&values(&[
                ("upstreamUrl", HUB),
                ("upstreamKey", key.as_str()),
            ]))
            .await
            .expect_err("nothing was published");
        assert!(err.contains("no matching pairing was published"), "{err}");
    }

    /// The settings view says that a pairing key is saved only for the revision the live
    /// config names, never for another revision on disk.
    #[test]
    fn r2_settings_state_never_mixes_revisions() {
        let dir = TempDir::new().unwrap();
        let (engines, kc) = engines();
        let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        // Another writer publishes server B on disk; the live config still names none.
        seed_follower(dir.path(), &kc, false, "rev-other");
        let state = app.get_settings_state().unwrap();
        let key_row = state
            .environment
            .iter()
            .find(|row| row.key == "upstreamKey")
            .expect("upstreamKey row");
        assert_eq!(key_row.value, "");
        assert_eq!(
            key_row.saved,
            Some(false),
            "a key from another revision counted"
        );
    }

    /// Startup reports how many stored values the accepted key cannot read.
    #[test]
    fn r2_startup_reports_values_the_master_key_cannot_read() {
        use sha2::{Digest, Sha256};
        let derive = |label: &str| {
            cashpilot_desktop_runtime::crypto::MasterKey::from_bytes(&Sha256::digest(
                label.as_bytes(),
            ))
            .unwrap()
        };
        let active = derive(&["r2", "notice", "active"].join("-"));
        let other = derive(&["r2", "notice", "other"].join("-"));

        let dir = TempDir::new().unwrap();
        {
            let mut store =
                cashpilot_store_desktop::Store::open_with_accounts(dir.path().join("data"))
                    .unwrap();
            let one: BTreeMap<String, String> = [("user".to_owned(), "u-1".to_owned())]
                .into_iter()
                .collect();
            save_credentials(&mut store, &active, "earnapp", &one).unwrap();
            save_credentials(&mut store, &other, "myst", &one).unwrap();
            store.close().unwrap();
        }
        let (engines, kc) = engines();
        kc.set(
            KEYRING_SERVICE,
            ACCOUNT_MASTER_KEY,
            &Secret::new(active.to_base64()),
        )
        .unwrap();
        let events = Arc::new(RecordingEventSink::new());
        let app = DesktopApp::new(engines, Arc::clone(&events) as Arc<_>);
        app.startup(start_current(dir.path())).unwrap();

        let notices: Vec<String> = events
            .events()
            .into_iter()
            .filter_map(|e| match e {
                AppEvent::Notice { scope, message } if scope == "store" => Some(message),
                _ => None,
            })
            .collect();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].starts_with("1 of 2 "), "{}", notices[0]);
    }
}

/// A credential stored as a UTF-8 BLOB (the column is not STRICT) reads like text,
/// matching the master-key scan.
#[test]
fn r2_credentials_stored_as_utf8_blob_are_read() {
    let dir = TempDir::new().unwrap();
    let mut store = open_store(&dir);
    let key = derived_key(&["r2", "blob", "material"].join("-"));
    let blob = encode_credentials_blob(&key, &map(&[("user", "u-blob")])).unwrap();
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO credentials(slug, value, updated_at) VALUES ('earnapp', ?1, datetime('now'))",
                [rusqlite::types::Value::Blob(blob.clone().into_bytes())],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        get_credentials(&store, &key, "earnapp").unwrap(),
        map(&[("user", "u-blob")])
    );
    // A keeping save reads the BLOB and keeps its field.
    save_credentials_keeping(&mut store, &key, "earnapp", &map(&[("x", "1")]), "user").unwrap();
    assert_eq!(
        get_credentials(&store, &key, "earnapp").unwrap(),
        map(&[("user", "u-blob"), ("x", "1")])
    );
}

// ---- r3: #1452 r2 review fixes -------------------------------------------------

/// A TEXT cell that is not UTF-8 is a read error, not a panic that poisons the store.
#[test]
fn r3_non_utf8_text_credential_is_an_error_not_a_panic() {
    let dir = TempDir::new().unwrap();
    let mut store = open_store(&dir);
    let key = derived_key(&["r3", "text", "material"].join("-"));
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('bad', CAST(x'ff' AS TEXT), '')",
            [],
        )
        .unwrap();
    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        get_credentials(&store, &key, "bad")
    }))
    .expect("reading a non-UTF-8 TEXT value must not panic");
    assert!(read.is_err());
    let save = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        save_credentials(&mut store, &key, "bad", &map(&[("region", "us")]))
    }))
    .expect("saving over a non-UTF-8 TEXT value must not panic");
    assert!(save.is_err(), "an unreadable value must not be overwritten");
}

/// `log_line` makes one rotation decision for the whole line, so a line never splits
/// across the two generations.
#[test]
fn r3_log_line_rotates_before_a_line_that_would_cross_the_cap() {
    use cashpilot_desktop_app::RotatingLogWriter;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("desktop.log");
    std::fs::write(&path, b"old\n").unwrap();
    let writer = RotatingLogWriter::new(path.clone(), 8);
    writer.log_line("next");
    writer.close().unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "next\n");
    assert_eq!(
        std::fs::read_to_string(writer.rotated_path()).unwrap(),
        "old\n"
    );
}

/// A network attached by the fake shows in its inspection.
#[tokio::test]
async fn r3_fake_network_attachment_is_visible_to_inspect() {
    use cashpilot_desktop_app::{ContainerRuntime, DeploySpec, FakeContainerRuntime, HeldSlug};
    use tokio_util::sync::CancellationToken;
    let rt = FakeContainerRuntime::default();
    let cancel = CancellationToken::new();
    let held = HeldSlug::mint_for_test("storj");
    let mut spec = DeploySpec::default();
    spec.slug = "storj".to_owned();
    spec.image = "storjlabs/storagenode:1.0.0".to_owned();
    spec.instance = 1;
    let info = rt
        .deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone())
        .await
        .unwrap();
    rt.connect_network("cp-net", &info.container_id, cancel.clone())
        .await
        .unwrap();
    let det = rt.inspect("storj", 1, cancel).await.unwrap();
    assert!(
        det.networks.iter().any(|n| n == "cp-net"),
        "{:?}",
        det.networks
    );
}

/// A plan made when no primary existed never removes a primary deployed later.
#[tokio::test]
async fn r3_removal_plan_without_a_container_never_removes_a_later_primary() {
    use cashpilot_desktop_app::{
        ContainerRuntime, DeploySpec, FakeContainerRuntime, HeldSlug, RemoveOptions,
    };
    use tokio_util::sync::CancellationToken;
    let rt = FakeContainerRuntime::default();
    let cancel = CancellationToken::new();
    let held = HeldSlug::mint_for_test("storj");
    let plan = rt
        .plan_removal("storj", 1, None, cancel.clone())
        .await
        .unwrap();
    assert!(plan.container_id.is_empty());
    let mut spec = DeploySpec::default();
    spec.slug = "storj".to_owned();
    spec.image = "storjlabs/storagenode:1.0.0".to_owned();
    spec.instance = 1;
    rt.deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone())
        .await
        .unwrap();
    let err = rt
        .remove(&held, &plan, 1, RemoveOptions::default(), cancel.clone())
        .await
        .expect_err("the plan never saw this container");
    assert!(err.to_string().contains("stale removal plan"), "{err}");
    assert!(rt.inspect("storj", 1, cancel).await.is_ok());
}

/// `remove_copy` never removes the primary (instance 0 or 1).
#[tokio::test]
async fn r3_remove_copy_refuses_the_primary_index() {
    use cashpilot_desktop_app::{ContainerRuntime, DeploySpec, FakeContainerRuntime, HeldSlug};
    use tokio_util::sync::CancellationToken;
    let rt = FakeContainerRuntime::default();
    let cancel = CancellationToken::new();
    let held = HeldSlug::mint_for_test("storj");
    let mut spec = DeploySpec::default();
    spec.slug = "storj".to_owned();
    spec.image = "storjlabs/storagenode:1.0.0".to_owned();
    spec.instance = 1;
    rt.deploy(&held, &spec, open_gate(), &|_| {}, cancel.clone())
        .await
        .unwrap();
    let session = rt.open_session(cancel.clone()).await.unwrap();
    for index in [0, 1] {
        assert!(
            session
                .remove_copy(&held, "storj", index, 10, &[], cancel.clone())
                .await
                .is_err(),
            "index {index} names the primary"
        );
    }
    assert!(rt.inspect("storj", 1, cancel).await.is_ok());
}

/// A guarded fake firewall write needs a readable pairing.json with the guard's revision.
#[tokio::test]
async fn r3_fake_firewall_guard_fails_without_a_readable_revision() {
    use cashpilot_desktop_app::{FakeFirewall, Firewall, FirewallRuleGuard};
    use tokio_util::sync::CancellationToken;
    let dir = TempDir::new().unwrap();
    let fw = FakeFirewall::new(true);
    let guard = FirewallRuleGuard {
        pairing_path: dir.path().join("pairing.json"),
        pairing_revision: "rev-1".to_owned(),
    };
    for body in [
        None,
        Some("not json"),
        Some("{}"),
        Some(r#"{"revision":7}"#),
    ] {
        if let Some(body) = body {
            std::fs::write(&guard.pairing_path, body).unwrap();
        }
        assert!(
            fw.remove_rule("rule", Some(&guard), CancellationToken::new())
                .await
                .is_err(),
            "pairing.json {body:?} must not pass the guard"
        );
    }
    std::fs::write(&guard.pairing_path, r#"{"revision":"rev-1"}"#).unwrap();
    fw.remove_rule("rule", Some(&guard), CancellationToken::new())
        .await
        .unwrap();
}

/// The logical-pixel conversion is exact across the `i32` range.
#[test]
fn r3_logical_pixels_never_overflows() {
    use cashpilot_desktop_app::logical_pixels;
    assert_eq!(logical_pixels(30_000_000, 96), 30_000_000);
    assert_eq!(logical_pixels(i32::MAX, 96), i32::MAX);
    assert_eq!(logical_pixels(i32::MAX, 48), i32::MAX);
    assert_eq!(logical_pixels(i32::MIN, 48), i32::MIN);
    assert_eq!(logical_pixels(1920, 192), 960);
}
