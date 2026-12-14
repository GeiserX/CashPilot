use cashpilot_desktop_runtime::{
    client_id::ClientIdentity,
    config::{
        DesktopConfig, ENV_EARNER_SECRETS, ENV_EARNFM_KEY, ENV_PIDS_LIMIT, ENV_PROXIED_ONLY,
        ENV_REPOCKET_KEY, ENV_TUNNEL_IMAGE, Pairing, PairingCredential, detect_desktop_1x,
        load_config, read_pairing, settings_rows,
    },
    crypto::{MasterKey, NativeProcessState, decrypt_native_env},
    helper::{
        HelperManager, HelperRecord, HelperStatus, helper_args, quote_windows_arg,
        render_launch_agent_plist, render_systemd_user_unit, render_windows_task_xml,
        utf16le_with_bom, write_helper_record,
    },
    hub_metrics::{MetricsAuthResult, authorize_metrics},
    keychain::{
        ACCOUNT_FLEET_KEY, ACCOUNT_MASTER_KEY, ACCOUNT_PAIRING, KEYRING_SERVICE, KeyOrigin,
        KeychainBackend, KeychainError, MasterKeyError, Secret, decode_go_keyring_macos,
        encode_go_keyring_macos, resolve_master_key, windows_target_name,
    },
    paths::{TargetOs, resolve_app_dir_for, safe_data_dir},
    uninstall::{UninstallHooks, UninstallOptions, run_uninstall},
    upgrade::{
        BACKUP_DIR_NAME, BACKUP_MANIFEST_FILE, FaultPoint, MIGRATIONS_LOG_FILE, UpgradeContext,
        is_manifest_valid, run_preflight, run_upgrade,
    },
    vm_roles::{
        MacVmRole, VmGuardOnce, WINVM_PRODUCT_DATA_DIR, append_rotating_guard_log,
        check_macvm_root, parse_macvm_args, validate_guard_dir,
    },
};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

#[derive(Clone, Default)]
struct FakeKeychain {
    entries: Arc<Mutex<BTreeMap<(String, String), Secret>>>,
    locked: bool,
    always_present: bool,
    set_calls: Arc<Mutex<usize>>,
}

impl FakeKeychain {
    fn with_entry(self, service: &str, account: &str, value: &str) -> Self {
        self.entries.lock().unwrap().insert(
            (service.to_owned(), account.to_owned()),
            Secret::new(value.to_owned()),
        );
        self
    }

    fn count(&self) -> usize {
        self.entries.lock().unwrap().len()
    }

    fn set_count(&self) -> usize {
        *self.set_calls.lock().unwrap()
    }
}

impl KeychainBackend for FakeKeychain {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        if self.locked {
            return Err(KeychainError::LockedOrDenied(
                "keychain is locked".to_owned(),
            ));
        }
        self.entries
            .lock()
            .unwrap()
            .get(&(service.to_owned(), account.to_owned()))
            .cloned()
            .ok_or(KeychainError::NotFound)
    }

    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        *self.set_calls.lock().unwrap() += 1;
        if self.locked {
            return Err(KeychainError::LockedOrDenied(
                "keychain is locked".to_owned(),
            ));
        }
        self.entries
            .lock()
            .unwrap()
            .insert((service.to_owned(), account.to_owned()), value.clone());
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        if self.locked {
            return Err(KeychainError::LockedOrDenied(
                "keychain is locked".to_owned(),
            ));
        }
        self.entries
            .lock()
            .unwrap()
            .remove(&(service.to_owned(), account.to_owned()))
            .map(|_| ())
            .ok_or(KeychainError::NotFound)
    }

    fn is_always_present(&self) -> bool {
        self.always_present
    }
}

#[derive(Clone, Default)]
struct FakeHelper {
    status: Arc<Mutex<HelperStatus>>,
    stopped: Arc<Mutex<bool>>,
    uninstalled: Arc<Mutex<bool>>,
    stop_before_write_seen: Arc<Mutex<bool>>,
    app_dir_check: Option<PathBuf>,
}

impl FakeHelper {
    fn running_2x(label: &str, app_dir: PathBuf) -> Self {
        Self {
            status: Arc::new(Mutex::new(HelperStatus {
                installed: true,
                running: true,
                label: label.to_owned(),
            })),
            stopped: Arc::new(Mutex::new(false)),
            uninstalled: Arc::new(Mutex::new(false)),
            stop_before_write_seen: Arc::new(Mutex::new(false)),
            app_dir_check: Some(app_dir),
        }
    }

    fn was_stopped(&self) -> bool {
        *self.stopped.lock().unwrap()
    }

    fn was_uninstalled(&self) -> bool {
        *self.uninstalled.lock().unwrap()
    }
}

impl HelperManager for FakeHelper {
    fn status(&self) -> Result<HelperStatus, String> {
        Ok(self.status.lock().unwrap().clone())
    }

    fn stop(&self) -> Result<(), String> {
        *self.stopped.lock().unwrap() = true;
        self.status.lock().unwrap().running = false;
        // Verify backup directory does NOT exist yet when stop() runs (§3.7, §5.1 step 1).
        if let Some(ref dir) = self.app_dir_check
            && !dir.join("backups").join(BACKUP_DIR_NAME).exists()
        {
            *self.stop_before_write_seen.lock().unwrap() = true;
        }
        Ok(())
    }

    fn uninstall(&self) -> Result<(), String> {
        *self.uninstalled.lock().unwrap() = true;
        let mut st = self.status.lock().unwrap();
        st.installed = false;
        st.running = false;
        Ok(())
    }

    fn install(&self, _exec_path: &str, _args: &[String]) -> Result<(), String> {
        let mut st = self.status.lock().unwrap();
        st.installed = true;
        st.running = true;
        Ok(())
    }
}

struct FakeUninstallHooks {
    run_once_disarmed: Mutex<bool>,
    containers_removed: Mutex<bool>,
    native_removed: Mutex<bool>,
    secure_vm: Option<PathBuf>,
    home: PathBuf,
}

impl UninstallHooks for FakeUninstallHooks {
    fn disarm_run_once(&self) -> Result<(), String> {
        *self.run_once_disarmed.lock().unwrap() = true;
        Ok(())
    }

    fn remove_containers(&self) -> Result<Vec<String>, String> {
        *self.containers_removed.lock().unwrap() = true;
        Ok(vec!["cashpilot-honeygain".to_owned()])
    }

    fn remove_native_earners(&self, _app_dir: &Path) -> Result<Vec<String>, String> {
        *self.native_removed.lock().unwrap() = true;
        Ok(vec!["earnapp".to_owned()])
    }

    fn secure_vm_dir(&self) -> Option<PathBuf> {
        self.secure_vm.clone()
    }

    fn user_home(&self) -> Option<PathBuf> {
        Some(self.home.clone())
    }
}

/// Build a realistic Go Desktop 2.3.0 fixture directory with:
/// - `config.json` (with dead `timezone` & `autoUpdate`, `mode = "follower"`, `pairingRevision`)
/// - `pairing.json` + keychain `upstream-pairing`
/// - `helper-version` for v2.3.0
/// - `data/cashpilot-desktop.db` with AES-256-GCM encrypted credentials
/// - `native/state.json` with plaintext env secrets
fn build_go_230_fixture(app_dir: &Path) -> (MasterKey, FakeKeychain, String) {
    let master_key = MasterKey::generate().unwrap();
    let cred_plaintext = r#"{"EMAIL":"owner@example.com","PASSWORD":""}"#;
    let cred_enc = master_key.encrypt(cred_plaintext.as_bytes()).unwrap();

    // Create 2.3.0 baseline DB with encrypted credentials.
    let data_dir = app_dir.join("data");
    let store = Store::open(&data_dir).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at)
             VALUES ('honeygain', ?1, '2026-01-01T00:00:00Z')",
            [&cred_enc],
        )
        .unwrap();
    drop(store);

    // Go 2.3.0 config.json with dead fields and pairingRevision.
    let config_json = serde_json::json!({
        "firstRunComplete": true,
        "displayCurrency": "EUR",
        "runtimeProvider": "existing-docker",
        "autoUpdate": true,
        "hostnamePrefix": "studio-box",
        "collectIntervalMinutes": 30,
        "retentionDays": 400,
        "timezone": "Europe/Madrid",
        "fleetBindAddress": "127.0.0.1",
        "fleetPort": 8085,
        "metricsEnabled": true,
        "fleetServerEnabled": false,
        "upstreamUrl": "https://hub.example.com:8443",
        "mode": "follower",
        "pairingRevision": "rev-230-abc"
    });
    fs::write(
        app_dir.join("config.json"),
        serde_json::to_vec_pretty(&config_json).unwrap(),
    )
    .unwrap();

    // Go 2.3.0 pairing.json
    let pairing = Pairing {
        revision: "rev-230-abc".to_owned(),
        server_url: "https://hub.example.com:8443".to_owned(),
        suspended: false,
        alternate: false,
        firewall_program: String::new(),
        remove_firewall: false,
    };
    fs::write(
        app_dir.join("pairing.json"),
        serde_json::to_vec_pretty(&pairing).unwrap(),
    )
    .unwrap();

    // Go 2.3.0 helper-version
    write_helper_record(
        app_dir,
        &HelperRecord {
            version: "2.3.0".to_owned(),
            exe: "/Applications/CashPilotClub Desktop.app/Contents/MacOS/CashPilot Desktop"
                .to_owned(),
            pid: 4242,
            started: 1_700_000_000_000,
        },
    )
    .unwrap();

    // Go 2.3.0 plaintext native/state.json
    fs::create_dir_all(app_dir.join("native")).unwrap();
    let native_state = serde_json::json!({
        "earnapp": {
            "pid": 9999,
            "env": {
                "EARNAPP_UUID": ""
            }
        }
    });
    fs::write(
        app_dir.join("native").join("state.json"),
        serde_json::to_vec_pretty(&native_state).unwrap(),
    )
    .unwrap();

    let pairing_cred = serde_json::to_string(&PairingCredential {
        revision: "rev-230-abc".to_owned(),
        worker: "".to_owned(),
        enrolment: String::new(),
    })
    .unwrap();

    let keychain = FakeKeychain {
        always_present: true,
        ..Default::default()
    }
    .with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &master_key.to_base64())
    .with_entry(KEYRING_SERVICE, ACCOUNT_FLEET_KEY, "")
    .with_entry(KEYRING_SERVICE, ACCOUNT_PAIRING, &pairing_cred);

    (master_key, keychain, cred_plaintext.to_owned())
}

// =========================================================================
// Matrix row 28: Go 2.3 keychain compatibility & no-mint rule
// =========================================================================

#[test]
fn row28_go_keyring_wire_compatibility_and_no_mint_rule() {
    // 1. macOS go-keyring v0.2.8 base64 & hex codecs
    let key = MasterKey::generate().unwrap();
    let raw_b64 = key.to_base64();
    let encoded_macos = encode_go_keyring_macos(&raw_b64);
    assert!(encoded_macos.starts_with("go-keyring-base64:"));
    assert_eq!(decode_go_keyring_macos(&encoded_macos).unwrap(), raw_b64);

    // Legacy hex prefix from go-keyring
    let hex_encoded = "go-keyring-encoded:68656c6c6f";
    assert_eq!(decode_go_keyring_macos(hex_encoded).unwrap(), "hello");
    assert_eq!(
        decode_go_keyring_macos("plain-value\n").unwrap(),
        "plain-value"
    );

    // 2. Windows TargetName format: "{service}:{account}"
    assert_eq!(
        windows_target_name(KEYRING_SERVICE, ACCOUNT_MASTER_KEY),
        "CashPilot Desktop:credential-master-key"
    );

    // 3. No-mint rule: ciphertext present + key missing -> REFUSE, never mint (even on Linux!)
    let tmp = TempDir::new().unwrap();
    let empty_linux_kc = FakeKeychain {
        always_present: false,
        ..Default::default()
    };
    let err = resolve_master_key(&empty_linux_kc, tmp.path(), true, true).unwrap_err();
    assert!(matches!(err, MasterKeyError::RefusedNoMint { .. }));
    assert_eq!(empty_linux_kc.set_count(), 0, "must NEVER mint a key");
    assert!(!tmp.path().join(".credential_key").exists());

    // 4. No-mint rule: ciphertext present + keychain locked -> REFUSE, never mint
    let locked_kc = FakeKeychain {
        locked: true,
        always_present: true,
        ..Default::default()
    };
    let err = resolve_master_key(&locked_kc, tmp.path(), true, true).unwrap_err();
    assert!(matches!(err, MasterKeyError::RefusedNoMint { .. }));
    assert_eq!(locked_kc.set_count(), 0);

    // 5. Fresh install (no ciphertext) + NotFound -> mints 32-byte key
    let fresh_kc = FakeKeychain {
        always_present: true,
        ..Default::default()
    };
    let resolved = resolve_master_key(&fresh_kc, tmp.path(), false, true).unwrap();
    assert_eq!(resolved.origin, KeyOrigin::Minted);
    assert_eq!(fresh_kc.set_count(), 1);

    // 6. End-to-end: real Desktop DB with ciphertext in `credentials.value`, missing key ->
    //    both preflight and run_upgrade REFUSE and NEVER mint a new key
    let tmp_db = TempDir::new().unwrap();
    let (_mk, _orig_kc, _) = build_go_230_fixture(tmp_db.path());
    let missing_kc = FakeKeychain {
        always_present: false,
        ..Default::default()
    };
    let helper = FakeHelper::default();
    let env = BTreeMap::new();
    let ctx = UpgradeContext {
        app_dir: tmp_db.path(),
        env: &env,
        keychain: &missing_kc,
        helper: &helper,
        current_exe: "/bin/cp",
        current_version: "3.0.0",
        legacy_hostname: Some("no-mint-box"),
        available_disk_bytes: Some(50 * 1024 * 1024),
        fault: FaultPoint::None,
    };
    assert_eq!(run_preflight(&ctx).exit_code, 1);
    let err = run_upgrade(&ctx).unwrap_err();
    assert!(err.contains("refusing to mint"), "{err}");
    assert_eq!(missing_kc.set_count(), 0);
    assert!(!tmp_db.path().join(".credential_key").exists());
}

// =========================================================================
// Matrix row 24: Desktop 2.3.0 -> 3.0 with live helper
// =========================================================================

#[test]
fn row24_upgrade_from_go_230_stops_helper_first_and_preserves_data() {
    let tmp = TempDir::new().unwrap();
    let (master_key, keychain, expected_cred) = build_go_230_fixture(tmp.path());
    let helper = FakeHelper::running_2x("cloud.cashpilot.desktop.helper", tmp.path().to_path_buf());
    let env = BTreeMap::new();

    let ctx = UpgradeContext {
        app_dir: tmp.path(),
        env: &env,
        keychain: &keychain,
        helper: &helper,
        current_exe: "/Applications/CashPilotClub Desktop.app/Contents/MacOS/CashPilot Desktop",
        current_version: "3.0.0",
        legacy_hostname: Some("my-macbook"),
        available_disk_bytes: Some(100 * 1024 * 1024),
        fault: FaultPoint::None,
    };

    let outcome = run_upgrade(&ctx).unwrap();
    assert!(outcome.stopped_legacy_helper);
    assert!(helper.was_stopped());
    assert!(
        *helper.stop_before_write_seen.lock().unwrap(),
        "2.x helper must be stopped BEFORE backups or config writes"
    );
    assert!(outcome.backup_created);
    assert!(outcome.native_env_encrypted);

    // Backup manifest is valid
    let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
    assert!(is_manifest_valid(
        &backup_dir,
        &backup_dir.join(BACKUP_MANIFEST_FILE)
    ));

    // Credentials decrypt with the unchanged keychain master key
    assert_eq!(
        keychain.set_count(),
        0,
        "3.0 must not modify existing keychain entries"
    );
    let store = Store::open_with_accounts(tmp.path().join("data")).unwrap();
    let enc: String = store
        .connection()
        .query_row(
            "SELECT value FROM credentials WHERE slug='honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let decrypted = String::from_utf8(master_key.decrypt(&enc).unwrap()).unwrap();
    assert_eq!(decrypted, expected_cred);

    // native/state.json plaintext env was encrypted and roundtrips
    let native_raw = fs::read_to_string(tmp.path().join("native").join("state.json")).unwrap();
    assert!(!native_raw.contains(""));
    let states: BTreeMap<String, NativeProcessState> = serde_json::from_str(&native_raw).unwrap();
    let env_map = decrypt_native_env(&states["earnapp"], &master_key).unwrap();
    assert_eq!(env_map["EARNAPP_UUID"], "");

    // Pairing kept
    let (pairing, cred) = read_pairing(tmp.path(), &keychain).unwrap().unwrap();
    assert_eq!(pairing.revision, "rev-230-abc");
    assert_eq!(cred.unwrap().worker, "");

    // Dead settings (timezone, autoUpdate) dropped on save
    let cfg_text = fs::read_to_string(tmp.path().join("config.json")).unwrap();
    assert!(!cfg_text.contains("\"timezone\""));
    assert!(!cfg_text.contains("\"autoUpdate\""));
}

// =========================================================================
// Matrix row 25: Desktop main (968759f1, account tables) -> 3.0
// =========================================================================

#[test]
fn row25_upgrade_from_desktop_main_with_account_tables() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    // Seed a Desktop main 968759f1 database with account tables installed
    let store = Store::open_with_accounts(&data_dir).unwrap();
    assert!(store.has_accounts());
    store
        .connection()
        .execute(
            "INSERT INTO earnings_accounts (platform, lookup, account_id)
             VALUES ('honeygain', X'deadbeef', 'acct-1')",
            [],
        )
        .unwrap();
    drop(store);

    let keychain = FakeKeychain {
        always_present: true,
        ..Default::default()
    };
    let helper = FakeHelper::default();
    let env = BTreeMap::new();
    let ctx = UpgradeContext {
        app_dir: tmp.path(),
        env: &env,
        keychain: &keychain,
        helper: &helper,
        current_exe: "/usr/bin/cashpilot-desktop",
        current_version: "3.0.0",
        legacy_hostname: None,
        available_disk_bytes: Some(50 * 1024 * 1024),
        fault: FaultPoint::None,
    };

    run_upgrade(&ctx).unwrap();
    let reopened = Store::open_with_accounts(&data_dir).unwrap();
    let acct_id: String = reopened
        .connection()
        .query_row(
            "SELECT account_id FROM earnings_accounts WHERE platform='honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(acct_id, "acct-1");
}

// =========================================================================
// Matrix row 18: Interrupted upgrade (backup, schema, key read, full disk)
// =========================================================================

#[test]
fn row18_interrupted_upgrade_and_full_disk_preflight() {
    // (a) Full disk at preflight refuses before writing anything
    let tmp_disk = TempDir::new().unwrap();
    let (_, kc_disk, _) = build_go_230_fixture(tmp_disk.path());
    let helper = FakeHelper::default();
    let env = BTreeMap::new();
    let ctx_disk = UpgradeContext {
        app_dir: tmp_disk.path(),
        env: &env,
        keychain: &kc_disk,
        helper: &helper,
        current_exe: "/bin/cp",
        current_version: "3.0.0",
        legacy_hostname: Some("box-1"),
        available_disk_bytes: Some(100),
        fault: FaultPoint::InsufficientDiskSpace,
    };
    let err = run_upgrade(&ctx_disk).unwrap_err();
    assert!(err.contains("insufficient free disk space"), "{err}");
    assert!(!tmp_disk.path().join("backups").exists());
    assert!(!tmp_disk.path().join("data").join(".client_id").exists());

    // (b) Interrupted mid-backup (no manifest.json) -> next start redoes backup cleanly
    let tmp_bak = TempDir::new().unwrap();
    let (_, kc_bak, _) = build_go_230_fixture(tmp_bak.path());
    let ctx_fail = UpgradeContext {
        app_dir: tmp_bak.path(),
        env: &env,
        keychain: &kc_bak,
        helper: &helper,
        current_exe: "/bin/cp",
        current_version: "3.0.0",
        legacy_hostname: Some("box-1"),
        available_disk_bytes: Some(50 * 1024 * 1024),
        fault: FaultPoint::DuringBackupBeforeManifest,
    };
    assert!(run_upgrade(&ctx_fail).is_err());
    let backup_dir = tmp_bak.path().join("backups").join(BACKUP_DIR_NAME);
    assert!(backup_dir.exists());
    assert!(!backup_dir.join(BACKUP_MANIFEST_FILE).exists());

    let ctx_ok = UpgradeContext {
        fault: FaultPoint::None,
        ..ctx_fail
    };
    let outcome = run_upgrade(&ctx_ok).unwrap();
    assert!(outcome.backup_created);
    assert!(is_manifest_valid(
        &backup_dir,
        &backup_dir.join(BACKUP_MANIFEST_FILE)
    ));

    // (c) Interrupted during schema step -> next start completes cleanly
    let tmp_schema = TempDir::new().unwrap();
    let (_, kc_schema, _) = build_go_230_fixture(tmp_schema.path());
    let ctx_schema_fail = UpgradeContext {
        app_dir: tmp_schema.path(),
        env: &env,
        keychain: &kc_schema,
        helper: &helper,
        current_exe: "/bin/cp",
        current_version: "3.0.0",
        legacy_hostname: Some("box-1"),
        available_disk_bytes: Some(50 * 1024 * 1024),
        fault: FaultPoint::DuringSchemaStep,
    };
    assert!(run_upgrade(&ctx_schema_fail).is_err());
    let ctx_schema_ok = UpgradeContext {
        fault: FaultPoint::None,
        ..ctx_schema_fail
    };
    let outcome = run_upgrade(&ctx_schema_ok).unwrap();
    assert!(
        !outcome.backup_created,
        "complete backup is never overwritten"
    );
    assert_eq!(run_preflight(&ctx_schema_ok).exit_code, 0);
}

// =========================================================================
// Matrix row 19: Retry 3 times, then --check
// =========================================================================

#[test]
fn row19_three_runs_are_byte_identical_then_check_exits_zero() {
    let tmp = TempDir::new().unwrap();
    let (_, keychain, _) = build_go_230_fixture(tmp.path());
    let helper = FakeHelper::default();
    let mut env = BTreeMap::new();
    env.insert(ENV_PROXIED_ONLY.to_owned(), "true".to_owned());

    let ctx = UpgradeContext {
        app_dir: tmp.path(),
        env: &env,
        keychain: &keychain,
        helper: &helper,
        current_exe: "/bin/cp",
        current_version: "3.0.0",
        legacy_hostname: Some("box-retry"),
        available_disk_bytes: Some(50 * 1024 * 1024),
        fault: FaultPoint::None,
    };

    let run1 = run_upgrade(&ctx).unwrap();
    assert!(!run1.steps_applied.is_empty());

    let snap = |rel: &str| fs::read(tmp.path().join(rel)).unwrap();
    let manifest1 = snap(&format!("backups/{BACKUP_DIR_NAME}/{BACKUP_MANIFEST_FILE}"));
    let config1 = snap("config.json");
    let client_id1 = snap("data/.client_id");
    let migrations1 = snap(MIGRATIONS_LOG_FILE);

    for _ in 0..2 {
        let retry = run_upgrade(&ctx).unwrap();
        assert!(retry.steps_applied.is_empty(), "retry must be a no-op");
        assert!(!retry.backup_created);
        assert_eq!(
            snap(&format!("backups/{BACKUP_DIR_NAME}/{BACKUP_MANIFEST_FILE}")),
            manifest1
        );
        assert_eq!(snap("config.json"), config1);
        assert_eq!(snap("data/.client_id"), client_id1);
        assert_eq!(snap(MIGRATIONS_LOG_FILE), migrations1);
    }

    let check = run_preflight(&ctx);
    assert_eq!(check.exit_code, 0);
    assert!(!check.backup_needed);
}

// =========================================================================
// Matrix row 26: Custom data folder & Windows paths with spaces
// =========================================================================

#[test]
fn row26_app_folder_precedence_and_windows_paths_with_spaces() {
    let mut env = BTreeMap::new();
    env.insert("HOME".to_owned(), "/Users/alice".to_owned());
    env.insert(
        "APPDATA".to_owned(),
        r"C:\Users\Alice Smith\AppData\Roaming".to_owned(),
    );
    env.insert("XDG_DATA_HOME".to_owned(), "/home/alice/.xdg".to_owned());

    // OS defaults match Go config.go
    assert_eq!(
        resolve_app_dir_for(TargetOs::MacOs, None, &env).unwrap(),
        PathBuf::from("/Users/alice/Library/Application Support/com.cashpilot.desktop")
    );
    assert_eq!(
        resolve_app_dir_for(TargetOs::Windows, None, &env).unwrap(),
        PathBuf::from(r"C:\Users\Alice Smith\AppData\Roaming\CashPilot Desktop")
    );
    assert_eq!(
        resolve_app_dir_for(TargetOs::Linux, None, &env).unwrap(),
        PathBuf::from("/home/alice/.xdg/cashpilot-desktop")
    );

    // Env override
    env.insert(
        "CASHPILOT_DESKTOP_DATA_DIR".to_owned(),
        r"C:\Users\Jane Doe\Env Data".to_owned(),
    );
    assert_eq!(
        resolve_app_dir_for(TargetOs::Windows, None, &env).unwrap(),
        PathBuf::from(r"C:\Users\Jane Doe\Env Data")
    );

    // CLI --data-dir wins over env
    let cli_dir = Path::new(r"C:\Users\Jane Doe\My CashPilot Data");
    assert_eq!(
        resolve_app_dir_for(TargetOs::Windows, Some(cli_dir), &env).unwrap(),
        PathBuf::from(r"C:\Users\Jane Doe\My CashPilot Data")
    );

    // Helper rendering with spaces across all 3 OSes
    let args = helper_args(Some(cli_dir));
    assert_eq!(
        args,
        vec![
            "--daemon",
            "--data-dir",
            r"C:\Users\Jane Doe\My CashPilot Data"
        ]
    );
    assert_eq!(
        quote_windows_arg(r"C:\Users\Jane Doe\My CashPilot Data"),
        r#""C:\Users\Jane Doe\My CashPilot Data""#
    );
    let win_xml = render_windows_task_xml(
        r"C:\Program Files\CashPilot\CashPilot Desktop.exe",
        &args,
        r"PC\Jane Doe",
        "Helper",
    );
    assert!(win_xml.contains(
        r#"<Arguments>--daemon --data-dir &quot;C:\Users\Jane Doe\My CashPilot Data&quot;</Arguments>"#
    ));
    let utf16 = utf16le_with_bom(&win_xml);
    assert_eq!(&utf16[..2], &[0xFF, 0xFE]);

    let plist = render_launch_agent_plist(
        "cloud.cashpilot.desktop.helper",
        "/Applications/CashPilot Desktop.app/Contents/MacOS/CashPilot Desktop",
        &args,
        "/tmp/out.log",
        "/tmp/err.log",
    );
    assert!(plist.contains("<string>--data-dir</string>"));
    assert!(plist.contains(r"<string>C:\Users\Jane Doe\My CashPilot Data</string>"));

    let unit = render_systemd_user_unit("/opt/CashPilot/cashpilot-desktop", &args, "Helper");
    assert!(unit.contains("--data-dir"));
}

// =========================================================================
// Matrix row 27: Desktop 1.x refusal (D5)
// =========================================================================

#[test]
fn row27_desktop_1x_is_refused() {
    // 1. Legacy plaintext fleetApiKey in config.json
    let tmp1 = TempDir::new().unwrap();
    let cfg = DesktopConfig {
        raw_fleet_api_key: "".to_owned(),
        ..Default::default()
    };
    let msg = detect_desktop_1x(tmp1.path(), &cfg).unwrap();
    assert!(msg.contains("2.3.0"));

    // 2. Legacy 1.x pairing file (.upstream_enrolment_key)
    let tmp2 = TempDir::new().unwrap();
    fs::write(tmp2.path().join(".upstream_enrolment_key"), "").unwrap();
    let msg = detect_desktop_1x(tmp2.path(), &DesktopConfig::default()).unwrap();
    assert!(msg.contains("2.3.0"));

    // 3. upstreamUrl without pairing.json
    let tmp3 = TempDir::new().unwrap();
    let cfg3 = DesktopConfig {
        upstream_url: "https://server.example.com".to_owned(),
        ..Default::default()
    };
    let msg = detect_desktop_1x(tmp3.path(), &cfg3).unwrap();
    assert!(msg.contains("2.3.0"));

    // 4. firstRunComplete without mode
    let tmp4 = TempDir::new().unwrap();
    let cfg4 = DesktopConfig {
        first_run_complete: true,
        mode: String::new(),
        ..Default::default()
    };
    let msg = detect_desktop_1x(tmp4.path(), &cfg4).unwrap();
    assert!(msg.contains("2.3.0"));

    // 5. Preflight returns exit_code 1 for 1.x
    fs::write(
        tmp1.path().join("config.json"),
        r#"{"firstRunComplete":true,"fleetApiKey":"","mode":"lead"}"#,
    )
    .unwrap();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let env = BTreeMap::new();
    let ctx = UpgradeContext {
        app_dir: tmp1.path(),
        env: &env,
        keychain: &kc,
        helper: &helper,
        current_exe: "/bin/cp",
        current_version: "3.0.0",
        legacy_hostname: None,
        available_disk_bytes: Some(50 * 1024 * 1024),
        fault: FaultPoint::None,
    };
    assert_eq!(run_preflight(&ctx).exit_code, 1);
    assert!(run_upgrade(&ctx).is_err());
}

// =========================================================================
// Matrix row 29: Secure VM root jobs (--macvm, --vm-guard)
// =========================================================================

#[test]
fn row29_macvm_and_vm_guard_roles() {
    assert!(check_macvm_root(false).is_err());
    assert!(check_macvm_root(true).is_ok());

    assert_eq!(
        parse_macvm_args("daemon", &[], "3.0.0").unwrap(),
        MacVmRole::Daemon
    );
    let install = parse_macvm_args(
        "install",
        &[
            "--owner".to_owned(),
            "sergio".to_owned(),
            "--tart-home".to_owned(),
            "/Users/sergio/.tart".to_owned(),
            "--tools".to_owned(),
            "/Users/sergio/.tools".to_owned(),
            "--deny".to_owned(),
            "10.0.0.1, 192.168.1.5".to_owned(),
            "--app-version".to_owned(),
            "3.0.0".to_owned(),
        ],
        "3.0.0",
    )
    .unwrap();
    assert!(matches!(install, MacVmRole::Install { deny, .. } if deny.len() == 2));
    assert!(parse_macvm_args("bogus", &[], "3.0.0").is_err());

    // --vm-guard allowlist and --once
    assert_eq!(
        validate_guard_dir(WINVM_PRODUCT_DATA_DIR).unwrap(),
        WINVM_PRODUCT_DATA_DIR
    );
    assert!(validate_guard_dir(r"C:\ProgramData\CashPilot\SecureVM-Lab-3").is_ok());
    assert!(validate_guard_dir(r"C:\Users\attacker\fake").is_err());
    assert_eq!(VmGuardOnce::parse(None).unwrap(), VmGuardOnce::Loop);
    assert_eq!(VmGuardOnce::parse(Some("boot")).unwrap(), VmGuardOnce::Boot);
    assert_eq!(VmGuardOnce::parse(Some("pass")).unwrap(), VmGuardOnce::Pass);
    assert!(VmGuardOnce::parse(Some("invalid")).is_err());

    // Rotating guard log
    let tmp = TempDir::new().unwrap();
    append_rotating_guard_log(tmp.path(), "line-1-xxxxxxxxxx", 20).unwrap();
    append_rotating_guard_log(tmp.path(), "line-2-yyyyyyyyyy", 20).unwrap();
    assert!(tmp.path().join("guard.log").exists());
    assert!(tmp.path().join("guard.log.1").exists());
}

// =========================================================================
// Matrix row 30: Rollback 3.0 -> 2.3.0 -> 3.0
// =========================================================================

#[test]
fn row30_rollback_to_230_and_reupgrade_to_30() {
    let tmp = TempDir::new().unwrap();
    let (master_key, keychain, expected_cred) = build_go_230_fixture(tmp.path());
    let helper = FakeHelper::default();
    let mut env = BTreeMap::new();
    env.insert(ENV_PROXIED_ONLY.to_owned(), "1".to_owned());
    env.insert(ENV_EARNER_SECRETS.to_owned(), "file".to_owned());
    env.insert(ENV_PIDS_LIMIT.to_owned(), "256".to_owned());
    env.insert(
        ENV_TUNNEL_IMAGE.to_owned(),
        "ghcr.io/example/tunnel:1".to_owned(),
    );
    env.insert(
        ENV_EARNFM_KEY.to_owned(),
        "".to_owned(),
    );
    env.insert(
        ENV_REPOCKET_KEY.to_owned(),
        "".to_owned(),
    );

    let ctx = UpgradeContext {
        app_dir: tmp.path(),
        env: &env,
        keychain: &keychain,
        helper: &helper,
        current_exe: "/bin/cp",
        current_version: "3.0.0",
        legacy_hostname: Some("rollback-box"),
        available_disk_bytes: Some(50 * 1024 * 1024),
        fault: FaultPoint::None,
    };

    // 1. First upgrade to 3.0 carries over all 6 env vars
    let out1 = run_upgrade(&ctx).unwrap();
    assert_eq!(out1.carry_over_events.len(), 6);
    let uuid_before = out1.client_id.id.clone();
    let (cfg1, _) = load_config(tmp.path()).unwrap();
    assert_eq!(cfg1.proxied_only, Some(true));
    assert_eq!(cfg1.earner_secrets.as_deref(), Some("file"));
    assert_eq!(cfg1.pids_limit, Some(256));
    assert_eq!(
        cfg1.tunnel_image.as_deref(),
        Some("ghcr.io/example/tunnel:1")
    );
    assert_eq!(
        cfg1.collector_keys.earnfm_supabase_anon_key.as_deref(),
        Some("")
    );

    // 2. Simulate rollback to 2.3.0:
    //    - 2.3.0 opens DB (user_version == 0) and decrypts credentials with unchanged keychain
    let db = rusqlite::Connection::open(tmp.path().join("data").join(DATABASE_NAME)).unwrap();
    let uv: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(
        uv, 0,
        "Desktop DB user_version must stay 0 for 2.3.0 rollback"
    );
    let enc: String = db
        .query_row(
            "SELECT value FROM credentials WHERE slug='honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        String::from_utf8(master_key.decrypt(&enc).unwrap()).unwrap(),
        expected_cred
    );
    drop(db);

    //    - 2.3.0 rewrites config.json dropping the 6 new 3.0 fields
    let rolled_back_cfg = serde_json::json!({
        "firstRunComplete": true,
        "displayCurrency": "EUR",
        "runtimeProvider": "existing-docker",
        "hostnamePrefix": "studio-box",
        "collectIntervalMinutes": 30,
        "retentionDays": 400,
        "fleetBindAddress": "127.0.0.1",
        "fleetPort": 8085,
        "upstreamUrl": "https://hub.example.com:8443",
        "mode": "follower",
        "pairingRevision": "rev-230-abc"
    });
    fs::write(
        tmp.path().join("config.json"),
        serde_json::to_vec_pretty(&rolled_back_cfg).unwrap(),
    )
    .unwrap();

    // 3. Upgrade back to 3.0: re-carries the 6 env vars cleanly (no marker!) and keeps UUID
    let out2 = run_upgrade(&ctx).unwrap();
    assert_eq!(out2.carry_over_events.len(), 6);
    assert_eq!(out2.client_id.id, uuid_before);
    assert!(
        !out2.backup_created,
        "existing pre-3.0.0 backup is preserved"
    );
}

// =========================================================================
// Matrix row 31: --uninstall-cleanup
// =========================================================================

#[test]
fn row31_uninstall_cleanup_keeps_or_deletes_custom_data_and_never_touches_vm() {
    let tmp = TempDir::new().unwrap();
    let custom_dir = tmp.path().join("Custom CashPilot Data");
    let vm_dir = tmp.path().join("SecureVM");
    fs::create_dir_all(&custom_dir).unwrap();
    fs::create_dir_all(&vm_dir).unwrap();
    fs::write(custom_dir.join("config.json"), "{}").unwrap();
    fs::write(vm_dir.join("install.json"), "{}").unwrap();

    let keychain = FakeKeychain::default()
        .with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, "k1")
        .with_entry(KEYRING_SERVICE, ACCOUNT_FLEET_KEY, "k2");
    let helper = FakeHelper::running_2x("CashPilot\\Helper", custom_dir.clone());
    let hooks = FakeUninstallHooks {
        run_once_disarmed: Mutex::new(false),
        containers_removed: Mutex::new(false),
        native_removed: Mutex::new(false),
        secure_vm: Some(vm_dir.clone()),
        home: tmp.path().join("home"),
    };

    // Pass 1: without --delete-data -> helper & RunOnce removed, data kept
    let rep1 = run_uninstall(
        &custom_dir,
        &UninstallOptions {
            remove_earners: false,
            delete_data: false,
        },
        &helper,
        &keychain,
        &hooks,
    );
    assert_eq!(rep1.exit_code, 0);
    assert!(helper.was_stopped());
    assert!(helper.was_uninstalled());
    assert!(*hooks.run_once_disarmed.lock().unwrap());
    assert!(!*hooks.containers_removed.lock().unwrap());
    assert!(custom_dir.exists());
    assert_eq!(keychain.count(), 2);

    // Pass 2: with --remove-earners --delete-data -> custom dir & keychain deleted, SecureVM kept
    let rep2 = run_uninstall(
        &custom_dir,
        &UninstallOptions {
            remove_earners: true,
            delete_data: true,
        },
        &helper,
        &keychain,
        &hooks,
    );
    assert_eq!(rep2.exit_code, 0);
    assert!(*hooks.containers_removed.lock().unwrap());
    assert!(*hooks.native_removed.lock().unwrap());
    assert!(!custom_dir.exists());
    assert_eq!(keychain.count(), 0);
    assert!(
        vm_dir.exists(),
        "Secure VM dir must NEVER be removed by uninstall"
    );

    // Unsafe data dirs are refused
    assert!(safe_data_dir(Path::new("/"), None).is_err());
    assert!(safe_data_dir(Path::new(r"C:\"), None).is_err());
    assert!(safe_data_dir(Path::new("relative/dir"), None).is_err());
    assert!(safe_data_dir(Path::new("/Users/alice"), Some(Path::new("/Users/alice"))).is_err());
}

// =========================================================================
// Matrix row 32: Persisted UUID client_id & new_client_id merge
// =========================================================================

#[test]
fn row32_uuid_client_id_retries_on_lost_merge_heartbeat() {
    let tmp = TempDir::new().unwrap();
    let mut id = ClientIdentity::load_or_init(tmp.path(), Some("old-macbook")).unwrap();
    assert!(!id.merged);

    // First heartbeat: sends (old-macbook, uuid)
    let hb1 = id.heartbeat_identity();
    assert_eq!(hb1.client_id, "old-macbook");
    assert_eq!(hb1.new_client_id.as_deref(), Some(id.id.as_str()));

    // First heartbeat lost -> reload & retry sends the EXACT SAME (old-macbook, uuid)
    let id_reloaded = ClientIdentity::load_or_init(tmp.path(), Some("ignored-host")).unwrap();
    assert_eq!(id_reloaded.heartbeat_identity(), hb1);

    // Server confirms merge -> switches permanently to (uuid, None)
    id.confirm_merge(tmp.path()).unwrap();
    let hb2 = id.heartbeat_identity();
    assert_eq!(hb2.client_id, id.id);
    assert_eq!(hb2.new_client_id, None);

    // Reload after confirmation still uses uuid
    let id_after = ClientIdentity::load_or_init(tmp.path(), Some("old-macbook")).unwrap();
    assert!(id_after.merged);
    assert_eq!(id_after.heartbeat_identity(), hb2);
}

// =========================================================================
// D11 (/metrics behind fleet key) & Redaction & Plain Settings labels
// =========================================================================

#[test]
fn d11_metrics_requires_fleet_key_and_secrets_never_print() {
    let fleet_key = Secret::new("");

    assert_eq!(
        authorize_metrics(
            false,
            Some(&fleet_key),
            Some("Bearer "),
            None
        ),
        MetricsAuthResult::Disabled
    );
    assert_eq!(
        authorize_metrics(true, Some(&fleet_key), None, None),
        MetricsAuthResult::Unauthorized
    );
    assert_eq!(
        authorize_metrics(true, Some(&fleet_key), Some("Bearer wrong-key"), None),
        MetricsAuthResult::Unauthorized
    );
    assert_eq!(
        authorize_metrics(
            true,
            Some(&fleet_key),
            Some("Bearer "),
            None
        ),
        MetricsAuthResult::Authorized
    );
    assert_eq!(
        authorize_metrics(
            true,
            Some(&fleet_key),
            None,
            Some("")
        ),
        MetricsAuthResult::Authorized
    );

    // Redaction: no secret sentinel ever appears in Debug or Display output
    let master = MasterKey::generate().unwrap();
    let master_b64 = master.to_base64();
    assert!(!format!("{master:?}").contains(&master_b64));
    assert!(!format!("{master}").contains(&master_b64));
    assert!(!format!("{fleet_key:?}").contains(""));
    assert!(!format!("{fleet_key}").contains(""));

    let mut cfg = DesktopConfig {
        upstream_url: "https://hub.example.com/path"
            .to_owned(),
        ..Default::default()
    };
    cfg.collector_keys.earnfm_supabase_anon_key = Some("".to_owned());
    cfg.collector_keys.repocket_firebase_key = Some("repocket-raw-sentinel".to_owned());
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains(""), "{dbg}");
    assert!(!dbg.contains(""), "{dbg}");
    assert!(!dbg.contains(""), "{dbg}");
    assert!(!dbg.contains("repocket-raw-sentinel"), "{dbg}");

    let pcred = PairingCredential {
        revision: "r1".to_owned(),
        worker: "worker-secret-sentinel".to_owned(),
        enrolment: "enrol-secret-sentinel".to_owned(),
    };
    let pdbg = format!("{pcred:?}");
    assert!(!pdbg.contains("worker-secret-sentinel"));
    assert!(!pdbg.contains("enrol-secret-sentinel"));

    // Plain Settings labels (§3.7, §7 #27, #28)
    let rows = settings_rows(&cfg, Path::new("/custom/folder"));
    assert!(
        rows.iter()
            .any(|r| r.label == "Data folder" && r.value == "/custom/folder")
    );
    assert!(rows.iter().all(|r| !r.label.contains("CASHPILOT_")));
    assert!(
        rows.iter()
            .all(|r| r.key != "timezone" && r.key != "autoUpdate")
    );
}
