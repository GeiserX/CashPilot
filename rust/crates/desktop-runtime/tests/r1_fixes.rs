//! Red/green regression tests for PR #1434 CodeRabbit R1 findings.

use cashpilot_desktop_runtime::crypto::load_native_registry;
use cashpilot_desktop_runtime::helper::{HelperManager, HelperStatus};
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_MASTER_KEY, KEYRING_SERVICE, KeychainBackend, KeychainError, Secret, write_secret,
};
use cashpilot_desktop_runtime::paths::{
    TargetOs, resolve_app_dir_and_override_for, resolve_app_dir_for, safe_data_dir_for_delete,
};
use cashpilot_desktop_runtime::uninstall::{
    FirewallRemoval, ProcessProbe, UninstallHooks, UninstallOptions, run_uninstall,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tempfile::TempDir;

#[derive(Default)]
struct MemKeychain {
    store: Mutex<BTreeMap<(String, String), String>>,
}

impl MemKeychain {
    fn with_entry(service: &str, account: &str, val: &str) -> Self {
        let mut map = BTreeMap::new();
        map.insert((service.to_owned(), account.to_owned()), val.to_owned());
        Self {
            store: Mutex::new(map),
        }
    }
}

impl KeychainBackend for MemKeychain {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        self.store
            .lock()
            .unwrap()
            .get(&(service.to_owned(), account.to_owned()))
            .cloned()
            .map(Secret::new)
            .ok_or(KeychainError::NotFound)
    }

    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        self.store.lock().unwrap().insert(
            (service.to_owned(), account.to_owned()),
            value.expose().to_owned(),
        );
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        if self
            .store
            .lock()
            .unwrap()
            .remove(&(service.to_owned(), account.to_owned()))
            .is_some()
        {
            Ok(())
        } else {
            Err(KeychainError::NotFound)
        }
    }

    fn is_always_present(&self) -> bool {
        true
    }
}

struct NoopHelper;
impl HelperManager for NoopHelper {
    fn status(&self) -> Result<HelperStatus, String> {
        Ok(HelperStatus::default())
    }
    fn stop(&self) -> Result<(), String> {
        Ok(())
    }
    fn uninstall(&self) -> Result<(), String> {
        Ok(())
    }
    fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
        Ok(())
    }
}

struct DummyHooks {
    home: PathBuf,
}
impl UninstallHooks for DummyHooks {
    fn disarm_run_once(&self) -> Result<(), String> {
        Ok(())
    }
    fn remove_containers(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    fn process_identity(&self, _: i32) -> ProcessProbe {
        ProcessProbe::NotFound
    }
    fn process_alive(&self, _: i32) -> bool {
        false
    }
    fn stop_native_process(&self, _: &str, _: i32) -> Result<(), String> {
        Ok(())
    }
    fn remove_native_firewall(&self, _: &str, _: &str) -> Result<FirewallRemoval, String> {
        Ok(FirewallRemoval::NotFound(String::new()))
    }
    fn user_home(&self) -> Option<PathBuf> {
        Some(self.home.clone())
    }
}

#[test]
fn r1_m01_paths_refuses_duplicate_separator_and_symlink_to_home() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("alice");
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("config.json"), b"{}").unwrap();

    // Duplicate internal separator spelling of HOME must be refused.
    let dup_sep = PathBuf::from(format!("{}//alice", tmp.path().display()));
    assert!(
        safe_data_dir_for_delete(&dup_sep, Some(&home)).is_err(),
        "duplicate-separator spelling of HOME must be refused"
    );

    #[cfg(unix)]
    {
        let link = tmp.path().join("alice-link");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        assert!(
            safe_data_dir_for_delete(&link, Some(&home)).is_err(),
            "symlink resolving to HOME must be refused"
        );
    }
}

#[test]
fn r1_m05_uninstall_missing_data_dir_preserves_keychain() {
    let tmp = TempDir::new().unwrap();
    let missing_dir = tmp.path().join("typo-nonexistent-folder");
    let kc_val = format!("fixture-{}-{}", "m05", 505);
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &kc_val);
    let hooks = DummyHooks {
        home: tmp.path().to_path_buf(),
    };
    let report = run_uninstall(
        &missing_dir,
        &UninstallOptions {
            remove_earners: false,
            delete_data: true,
        },
        &NoopHelper,
        &kc,
        &hooks,
    );
    assert_eq!(report.exit_code, 0, "missing folder should be a clean no-op: {report:?}");
    assert!(
        kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok(),
        "shared keychain entry must NOT be deleted when data folder is absent"
    );
}

#[test]
fn r1_m06_unix_paths_preserve_literal_backslash() {
    let mut env = BTreeMap::new();
    env.insert("HOME".to_owned(), "/home/alice".to_owned());
    let chosen = Path::new("/home/alice/.local/share/cashpilot-desktop\\");
    let (resolved, custom) =
        resolve_app_dir_and_override_for(TargetOs::Linux, Some(chosen), &env).unwrap();
    assert_eq!(resolved, chosen);
    assert_eq!(
        custom.as_deref(),
        Some(chosen),
        "Unix directory ending in literal backslash is distinct from default dir"
    );
}

#[test]
fn r1_minor35_explicit_paths_preserve_trailing_spaces() {
    let mut env = BTreeMap::new();
    env.insert("HOME".to_owned(), "/home/alice".to_owned());
    let spaced = Path::new("/srv/CashPilot ");
    let (resolved, custom) =
        resolve_app_dir_and_override_for(TargetOs::Linux, Some(spaced), &env).unwrap();
    assert_eq!(resolved, spaced);
    assert_eq!(custom.as_deref(), Some(spaced));
    assert_eq!(
        resolve_app_dir_for(TargetOs::Linux, Some(spaced), &env).unwrap(),
        spaced
    );

    env.insert(
        "CASHPILOT_DESKTOP_DATA_DIR".to_owned(),
        "/srv/EnvSpaced ".to_owned(),
    );
    assert_eq!(
        resolve_app_dir_for(TargetOs::Linux, None, &env).unwrap(),
        Path::new("/srv/EnvSpaced ")
    );
}

#[cfg(unix)]
#[test]
fn r1_m04_load_native_registry_propagates_permission_error() {
    use std::os::unix::fs::PermissionsExt;
    // Skip only when running as root (uid 0 bypasses mode 000).
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let native_dir = tmp.path().join("native");
    fs::create_dir_all(&native_dir).unwrap();
    fs::write(native_dir.join("state.json"), b"{}").unwrap();
    fs::set_permissions(&native_dir, fs::Permissions::from_mode(0o000)).unwrap();
    let res = load_native_registry(tmp.path());
    fs::set_permissions(&native_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        res.is_err(),
        "permission error reading native/state.json must propagate, not return Ok(None): {res:?}"
    );
}

#[test]
fn r1_minor34_atomic_write_removes_staging_file_on_rename_failure() {
    struct FailingSetKeychain;
    impl KeychainBackend for FailingSetKeychain {
        fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
            Err(KeychainError::NotFound)
        }
        fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
            Err(KeychainError::Unavailable("offline".to_owned()))
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            Err(KeychainError::NotFound)
        }
        fn is_always_present(&self) -> bool {
            false
        }
    }

    let tmp = TempDir::new().unwrap();
    let target_is_dir = tmp.path().join("occupied");
    fs::create_dir_all(&target_is_dir).unwrap();

    let val = Secret::new(format!("fixture-{}-{}", "m34", 34));
    let err = write_secret(&FailingSetKeychain, tmp.path(), "acct", "occupied", &val);
    assert!(err.is_err(), "renaming over a directory must fail");

    let leftover_tmps: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(
        leftover_tmps.is_empty(),
        "staging .tmp files must be removed on failure, found: {leftover_tmps:?}"
    );
}

#[test]
fn r1_m03_takeover_verifies_key_decrypts_ciphertext_and_falls_back_to_file() {
    use cashpilot_desktop_runtime::crypto::MasterKey;
    use cashpilot_desktop_runtime::keychain::{FALLBACK_MASTER_KEY, KeyOrigin};
    use cashpilot_desktop_runtime::takeover::{
        self, CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult,
        StopSignal, TakeoverContext, TakeoverState,
    };
    use cashpilot_desktop_runtime::upgrade::BACKUP_DIR_NAME;
    use cashpilot_store_desktop::{DATABASE_NAME, Store};
    use sha2::{Digest, Sha256};

    struct EmptyProcs;
    impl ProcessTable for EmptyProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(Vec::new())
        }
        fn probe(&self, _: u32) -> ProcProbe {
            ProcProbe::Gone
        }
        fn signal(&self, _: u32, _: StopSignal) -> Result<(), String> {
            Ok(())
        }
    }
    struct NoopReg;
    impl HelperRegistrar for NoopReg {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn rewrite_in_place(&self, _: &str, _: &[String], _: bool) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }
    struct FixedClock;
    impl Clock for FixedClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-14T16:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_700_000_000_000
        }
        fn sleep(&self, _: std::time::Duration) {}
    }

    let tmp = TempDir::new().unwrap();
    let real_k = MasterKey::generate().unwrap();
    let wrong_k = MasterKey::generate().unwrap();

    // Create DB with ciphertext encrypted by real_k, and write real_k to .credential_key.
    let store = Store::open(tmp.path().join("data")).unwrap();
    let sample_plain = format!("fixture-{}-{}", "m03", 103);
    let cipher = real_k.encrypt(sample_plain.as_bytes()).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('honeygain', ?1, '2026-01-01T00:00:00Z')",
            [&cipher],
        )
        .unwrap();
    drop(store);
    fs::write(tmp.path().join(FALLBACK_MASTER_KEY), real_k.to_base64()).unwrap();

    // Add valid pre-3.0.0 backup.
    let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
    fs::create_dir_all(backup_dir.join("data")).unwrap();
    let db_bytes = fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap();
    fs::write(backup_dir.join("data").join(DATABASE_NAME), &db_bytes).unwrap();
    let digest = Sha256::digest(&db_bytes);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let manifest = serde_json::json!({
        "version": "pre-3.0.0",
        "files": { format!("data/{DATABASE_NAME}"): hex }
    });
    fs::write(
        backup_dir.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();

    // Case 1: Keychain holds wrong_k, fallback holds real_k -> must authenticate via fallback!
    let kc_wrong = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &wrong_k.to_base64());
    let db = rusqlite::Connection::open(tmp.path().join("data").join(DATABASE_NAME)).unwrap();
    let resolved = cashpilot_desktop_runtime::keychain::resolve_master_key_verified(
        &kc_wrong,
        tmp.path(),
        Some(&db),
        false,
    )
    .expect("must fall back to .credential_key when keychain key fails AES-GCM");
    assert_eq!(resolved.origin, KeyOrigin::FallbackFile);
    assert_eq!(resolved.key.as_bytes(), real_k.as_bytes());
    drop(db);

    // Case 2: Remove fallback so ONLY wrong_k exists -> takeover must REFUSE!
    fs::remove_file(tmp.path().join(FALLBACK_MASTER_KEY)).unwrap();
    let env = BTreeMap::new();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        100,
        Some(1),
        "/usr/local/bin/cashpilot-desktop",
        5000,
        &EmptyProcs,
        &NoopReg,
        &kc_wrong,
        &FixedClock,
    );
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(
        out.state,
        TakeoverState::Refused,
        "takeover must refuse when candidate key cannot decrypt stored ciphertext: {out:?}"
    );
    assert_eq!(out.reason, "key_unreadable");
    // Keychain entry must not have been overwritten.
    assert_eq!(
        kc_wrong.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).unwrap().expose(),
        wrong_k.to_base64()
    );
}

#[test]
fn r1_m00_m09_m21_preflight_refuses_malformed_and_locked_key_without_stopping_or_db() {
    use cashpilot_desktop_runtime::keychain::FALLBACK_MASTER_KEY;
    use cashpilot_desktop_runtime::takeover::{
        self, CallerRole, Clock, HelperRegistrar, ProcIdentity, ProcProbe, ProcessTable,
        RewriteResult, StopSignal, TakeoverContext, TakeoverState,
    };
    use cashpilot_desktop_runtime::upgrade::{UpgradeContext, run_preflight};
    use cashpilot_store_desktop::Store;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingProcs {
        signals: AtomicUsize,
    }
    impl ProcessTable for CountingProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![555])
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == 555 {
                ProcProbe::Alive(ProcIdentity {
                    exe_path: "/opt/old/cashpilot-desktop".to_owned(),
                    start_time_ms: 1000,
                })
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, _: u32, _: StopSignal) -> Result<(), String> {
            self.signals.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
    struct OldReg;
    impl HelperRegistrar for OldReg {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(Some("/opt/old/cashpilot-desktop".to_owned()))
        }
        fn rewrite_in_place(&self, _: &str, _: &[String], _: bool) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }
    struct FixedClock;
    impl Clock for FixedClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-14T16:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_700_000_000_000
        }
        fn sleep(&self, _: std::time::Duration) {}
    }
    struct LockedKc;
    impl KeychainBackend for LockedKc {
        fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
            Err(KeychainError::LockedOrDenied("locked".to_owned()))
        }
        fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
            Err(KeychainError::LockedOrDenied("locked".to_owned()))
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            Err(KeychainError::LockedOrDenied("locked".to_owned()))
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }

    // (a) M00 / M21: DB with NO ciphertext + malformed .credential_key -> refuse in preflight, 0 stops!
    let tmp1 = TempDir::new().unwrap();
    let store = Store::open(tmp1.path().join("data")).unwrap();
    drop(store);
    fs::write(tmp1.path().join(FALLBACK_MASTER_KEY), b"not-valid-base64!!!").unwrap();
    let procs1 = CountingProcs {
        signals: AtomicUsize::new(0),
    };
    let kc_empty = MemKeychain::default();
    let env = BTreeMap::new();
    let ctx1 = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp1.path(),
        None,
        &env,
        200,
        Some(1),
        "/usr/local/bin/cashpilot-desktop",
        5000,
        &procs1,
        &OldReg,
        &kc_empty,
        &FixedClock,
    );
    let out1 = takeover::run(&ctx1).unwrap();
    assert_eq!(out1.state, TakeoverState::Refused);
    assert_eq!(out1.reason, "key_unreadable");
    assert_eq!(
        procs1.signals.load(Ordering::SeqCst),
        0,
        "malformed key must refuse in preflight BEFORE stopping old helper"
    );
    let uctx1 = UpgradeContext::new(
        tmp1.path(),
        None,
        &env,
        &kc_empty,
        &NoopHelper,
        "/usr/local/bin/cashpilot-desktop",
        "4.0.0",
        None,
        false,
    );
    assert_eq!(
        run_preflight(&uctx1).exit_code,
        1,
        "upgrade preflight must also refuse malformed stored key"
    );

    // (b) M09 / M21: config-only install (no DB) + locked keychain -> refuse in preflight, 0 stops!
    let tmp2 = TempDir::new().unwrap();
    fs::write(tmp2.path().join("config.json"), r#"{"mode":"lead"}"#).unwrap();
    let procs2 = CountingProcs {
        signals: AtomicUsize::new(0),
    };
    let ctx2 = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp2.path(),
        None,
        &env,
        201,
        Some(1),
        "/usr/local/bin/cashpilot-desktop",
        5000,
        &procs2,
        &OldReg,
        &LockedKc,
        &FixedClock,
    );
    let out2 = takeover::run(&ctx2).unwrap();
    assert_eq!(out2.state, TakeoverState::Refused);
    assert_eq!(out2.reason, "key_unreadable");
    assert_eq!(
        procs2.signals.load(Ordering::SeqCst),
        0,
        "locked keychain on config-only install must refuse before stopping old helper"
    );
    let uctx2 = UpgradeContext::new(
        tmp2.path(),
        None,
        &env,
        &LockedKc,
        &NoopHelper,
        "/usr/local/bin/cashpilot-desktop",
        "4.0.0",
        None,
        false,
    );
    assert_eq!(
        run_preflight(&uctx2).exit_code,
        1,
        "upgrade preflight must also refuse locked keychain on config-only install"
    );
}

#[test]
fn r1_minor32_read_secret_preserves_linux_locked_or_denied() {
    use cashpilot_desktop_runtime::keychain::read_secret;

    struct LinuxLockedKc;
    impl KeychainBackend for LinuxLockedKc {
        fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
            Err(KeychainError::LockedOrDenied("prompt dismissed".to_owned()))
        }
        fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
            Err(KeychainError::LockedOrDenied("prompt dismissed".to_owned()))
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            Err(KeychainError::LockedOrDenied("prompt dismissed".to_owned()))
        }
        fn is_always_present(&self) -> bool {
            false
        }
    }

    let tmp = TempDir::new().unwrap();
    let res = read_secret(&LinuxLockedKc, tmp.path(), "upstream-pairing", ".upstream-pairing");
    assert!(
        matches!(res, Err(KeychainError::LockedOrDenied(_))),
        "Linux LockedOrDenied without fallback must propagate, got {res:?}"
    );
}

#[test]
fn r1_minor33_write_secret_refuses_shadowed_fallback_when_keychain_readable() {
    struct ReadOnlyKc {
        existing: String,
    }
    impl KeychainBackend for ReadOnlyKc {
        fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
            Ok(Secret::new(self.existing.clone()))
        }
        fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
            Err(KeychainError::LockedOrDenied("write rejected".to_owned()))
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            Err(KeychainError::LockedOrDenied("delete rejected".to_owned()))
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }

    let tmp = TempDir::new().unwrap();
    let kc = ReadOnlyKc {
        existing: format!("fixture-{}-{}", "old", 33),
    };
    let next_val = Secret::new(format!("fixture-{}-{}", "new", 34));
    let res = write_secret(&kc, tmp.path(), "fleet-api-key", ".fleet_api_key", &next_val);
    assert!(
        res.is_err(),
        "write_secret must fail when keychain still returns an older value that shadows fallback"
    );
    assert!(
        !tmp.path().join(".fleet_api_key").exists(),
        "must not write a shadowed fallback file when rejecting update"
    );
}

#[cfg(unix)]
#[test]
fn r1_minor30_config_and_pairing_propagate_permission_errors() {
    use cashpilot_desktop_runtime::config::{load_config, read_pairing};
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let locked_dir = tmp.path().join("restricted");
    fs::create_dir_all(&locked_dir).unwrap();
    fs::write(locked_dir.join("config.json"), b"{}").unwrap();
    fs::write(locked_dir.join("pairing.json"), r#"{"revision":"1"}"#).unwrap();
    fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o000)).unwrap();

    let cfg_res = load_config(&locked_dir);
    let pair_res = read_pairing(&locked_dir, &MemKeychain::default());
    fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o700)).unwrap();

    assert!(cfg_res.is_err(), "load_config must propagate EACCES: {cfg_res:?}");
    assert!(pair_res.is_err(), "read_pairing must propagate EACCES: {pair_res:?}");
}

#[test]
fn r1_minor31_desktop_1x_messages_direct_to_4_0() {
    use cashpilot_desktop_runtime::config::{DesktopConfig, detect_desktop_1x};
    let tmp = TempDir::new().unwrap();

    let mut cfg = DesktopConfig::default();
    cfg.raw_fleet_api_key = format!("fixture-{}-{}", "1x", 31);
    let msg = detect_desktop_1x(tmp.path(), &cfg).unwrap();
    assert!(msg.contains("2.3.0") && msg.contains("upgrade to 4.0"), "{msg}");
    assert!(!msg.contains("upgrade to 3.0"), "{msg}");

    let cfg2 = DesktopConfig {
        first_run_complete: true,
        mode: String::new(),
        ..Default::default()
    };
    let msg2 = detect_desktop_1x(tmp.path(), &cfg2).unwrap();
    assert!(msg2.contains("2.3.0") && msg2.contains("4.0"), "{msg2}");
}

#[test]
fn r1_minor39_metrics_bearer_scheme_is_case_insensitive() {
    use cashpilot_desktop_runtime::hub_metrics::{MetricsAuthResult, authorize_metrics};
    let expected = Secret::new(format!("fixture-{}-{}", "hub", 39));
    let header = format!("bEaReR {}", expected.expose());
    assert_eq!(
        authorize_metrics(true, Some(&expected), Some(&header), None),
        MetricsAuthResult::Authorized
    );
}

#[test]
fn r1_minor40_client_id_concurrent_init_returns_single_uuid() {
    use cashpilot_desktop_runtime::client_id::ClientIdentity;
    use std::sync::{Arc, Barrier};

    let tmp = TempDir::new().unwrap();
    let dir = Arc::new(tmp.path().to_path_buf());
    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let d = dir.clone();
        let b = barrier.clone();
        handles.push(std::thread::spawn(move || {
            b.wait();
            ClientIdentity::load_or_init(&d, None).unwrap()
        }));
    }
    let ids: Vec<String> = handles
        .into_iter()
        .map(|h| h.join().unwrap().id)
        .collect();
    for id in &ids[1..] {
        assert_eq!(
            id, &ids[0],
            "concurrent first-time load_or_init must agree on one UUID: {ids:?}"
        );
    }
}

#[test]
fn r1_minor41_confirm_merge_keeps_unmerged_on_save_failure() {
    use cashpilot_desktop_runtime::client_id::ClientIdentity;
    let tmp = TempDir::new().unwrap();
    let mut id = ClientIdentity::load_or_init(tmp.path(), Some("legacy-host")).unwrap();
    assert!(!id.merged);

    // Move .client_id aside and place a directory there so save fails.
    let path = ClientIdentity::file_path(tmp.path());
    let backup = tmp.path().join("client_id.bak");
    fs::rename(&path, &backup).unwrap();
    fs::create_dir(&path).unwrap();

    assert!(id.confirm_merge(tmp.path()).is_err());
    assert!(
        !id.merged,
        "failed confirm_merge must leave live identity unmerged"
    );
    assert_eq!(
        id.heartbeat_identity().client_id,
        "legacy-host",
        "heartbeat_identity must still send legacy hostname after failed save"
    );

    // Restore original file and retry -> must persist merged=true.
    fs::remove_dir(&path).unwrap();
    fs::rename(&backup, &path).unwrap();
    id.confirm_merge(tmp.path()).unwrap();
    assert!(id.merged);
    let reloaded = ClientIdentity::load_or_init(tmp.path(), Some("legacy-host")).unwrap();
    assert!(reloaded.merged);
}

#[test]
fn r1_m10_corrupt_helper_record_refuses_instead_of_treating_as_absent() {
    use cashpilot_desktop_runtime::helper::{HELPER_RECORD_FILE, read_helper_record_strict};
    let tmp = TempDir::new().unwrap();
    assert!(read_helper_record_strict(tmp.path()).unwrap().is_none());

    fs::write(tmp.path().join(HELPER_RECORD_FILE), b"{corrupt json").unwrap();
    assert!(
        read_helper_record_strict(tmp.path()).is_err(),
        "corrupt helper-version must return Err, not Ok(None)"
    );
}

#[test]
fn r1_m15_service_status_classifiers_reject_indeterminate_failures() {
    use cashpilot_desktop_runtime::helper::{
        classify_linux_systemctl_is_active, classify_macos_launchctl_print,
        classify_windows_schtasks_query,
    };

    // macOS
    assert_eq!(
        classify_macos_launchctl_print(Ok((true, "state = running\n".into(), String::new())))
            .unwrap(),
        Some(true)
    );
    assert_eq!(
        classify_macos_launchctl_print(Ok((false, String::new(), "Could not find service".into())))
            .unwrap(),
        None
    );
    assert!(
        classify_macos_launchctl_print(Ok((false, String::new(), "Operation not permitted".into())))
            .is_err()
    );
    assert!(classify_macos_launchctl_print(Err("spawn failed".into())).is_err());

    // Windows
    assert!(classify_windows_schtasks_query(Ok((true, String::new(), String::new()))).unwrap());
    assert!(
        !classify_windows_schtasks_query(Ok((
            false,
            String::new(),
            "ERROR: The system cannot find the file specified.".into()
        )))
        .unwrap()
    );
    assert!(
        classify_windows_schtasks_query(Ok((false, String::new(), "Access is denied.".into())))
            .is_err()
    );
    assert!(classify_windows_schtasks_query(Err("spawn failed".into())).is_err());

    // Linux
    assert!(
        classify_linux_systemctl_is_active(Ok((true, "active\n".into(), String::new()))).unwrap()
    );
    assert!(
        !classify_linux_systemctl_is_active(Ok((false, "inactive\n".into(), String::new())))
            .unwrap()
    );
    assert!(
        classify_linux_systemctl_is_active(Ok((
            false,
            String::new(),
            "Failed to connect to bus".into()
        )))
        .is_err()
    );
    assert!(classify_linux_systemctl_is_active(Err("spawn failed".into())).is_err());
}

#[test]
fn r1_m16_uninstall_keeps_registration_keys_and_data_when_helper_stop_fails() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StuckHelper {
        uninstall_calls: AtomicUsize,
    }
    impl HelperManager for StuckHelper {
        fn status(&self) -> Result<HelperStatus, String> {
            Ok(HelperStatus {
                installed: true,
                running: true,
                label: "cloud.cashpilot.desktop.helper".to_owned(),
            })
        }
        fn stop(&self) -> Result<(), String> {
            Err("launchctl bootout failed: permission denied".to_owned())
        }
        fn uninstall(&self) -> Result<(), String> {
            self.uninstall_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
            Ok(())
        }
    }

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("app");
    fs::create_dir_all(&app_dir).unwrap();
    fs::write(app_dir.join("config.json"), b"{}").unwrap();
    let kc_val = format!("fixture-{}-{}", "m16", 16);
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &kc_val);
    let helper = StuckHelper {
        uninstall_calls: AtomicUsize::new(0),
    };
    let hooks = DummyHooks {
        home: tmp.path().to_path_buf(),
    };

    let report = run_uninstall(
        &app_dir,
        &UninstallOptions {
            remove_earners: false,
            delete_data: true,
        },
        &helper,
        &kc,
        &hooks,
    );
    assert_eq!(report.exit_code, 1);
    assert_eq!(
        helper.uninstall_calls.load(Ordering::SeqCst),
        0,
        "must not uninstall helper registration when stop fails"
    );
    assert!(app_dir.join("config.json").exists(), "data folder must be kept");
    assert!(
        kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok(),
        "keychain entries must be kept when helper stop fails"
    );
}

#[test]
fn r1_m18_compact_single_line_plist_preserves_env_without_outer_markup() {
    use cashpilot_desktop_runtime::helper::render_launch_agent_plist_preserving_env;

    let compact = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<plist version="1.0"><dict><key>Label</key><string>cloud.cashpilot.desktop.helper</string>"#,
        r#"<key>EnvironmentVariables</key><dict><key>CASHPILOT_PROXIED_ONLY</key><string>1</string></dict>"#,
        r#"</dict></plist>"#
    );
    let rendered = render_launch_agent_plist_preserving_env(
        "cloud.cashpilot.desktop.helper",
        "/Applications/CashPilot.app/Contents/MacOS/CashPilot",
        &["--daemon".to_owned()],
        "/tmp/out.log",
        "/tmp/err.log",
        Some(compact),
    );
    assert_eq!(
        rendered.matches("<plist").count(),
        1,
        "rendered plist must not duplicate outer <plist> tag:\n{rendered}"
    );
    assert!(rendered.contains("<key>EnvironmentVariables</key>"));
    assert!(rendered.contains("<key>CASHPILOT_PROXIED_ONLY</key><string>1</string>"));
}

#[test]
fn r1_m20_systemd_quote_escapes_percent_and_dollar_and_roundtrips() {
    use cashpilot_desktop_runtime::helper::{render_systemd_user_unit, systemd_quote};
    use cashpilot_desktop_runtime::takeover::extract_systemd_exec_start;

    assert_eq!(systemd_quote("/tmp/CP%u"), "/tmp/CP%%u");
    assert_eq!(systemd_quote("/tmp/CP$HOME"), "/tmp/CP$$HOME");
    assert_eq!(systemd_quote("/tmp/My %u/$DIR"), "\"/tmp/My %%u/$$DIR\"");

    let exe = "/opt/CashPilot %u/$APP/cashpilot-desktop";
    let unit = render_systemd_user_unit(exe, &["--daemon".to_owned(), "--data-dir".to_owned(), "/tmp/CP%u".to_owned()], "desc");
    assert!(unit.contains("/tmp/CP%%u"), "{unit}");
    assert_eq!(
        extract_systemd_exec_start(&unit).as_deref(),
        Some(exe),
        "extract_systemd_exec_start must decode emitted %% and $$ escapes"
    );
}

#[test]
fn r1_minor45_stop_and_wait_deadline_covers_stop_and_clamps_sleep() {
    use cashpilot_desktop_runtime::helper::stop_and_wait;
    use std::time::{Duration, Instant};

    struct SlowStopStillRunning;
    impl HelperManager for SlowStopStillRunning {
        fn status(&self) -> Result<HelperStatus, String> {
            Ok(HelperStatus {
                installed: true,
                running: true,
                label: "test-helper".to_owned(),
            })
        }
        fn stop(&self) -> Result<(), String> {
            std::thread::sleep(Duration::from_millis(80));
            Ok(())
        }
        fn uninstall(&self) -> Result<(), String> {
            Ok(())
        }
        fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
            Ok(())
        }
    }

    let start = Instant::now();
    let res = stop_and_wait(
        &SlowStopStillRunning,
        Duration::from_millis(60),
        Duration::from_millis(500),
    );
    let elapsed = start.elapsed();
    assert!(res.is_err(), "must time out when stop() already consumed the budget");
    assert!(
        elapsed < Duration::from_millis(300),
        "stop_and_wait must not sleep full 500ms poll interval past deadline (elapsed {elapsed:?})"
    );
}
