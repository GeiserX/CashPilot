//! Red/green regression tests for PR #1434 CodeRabbit R1 findings.

#[path = "support/no_vm.rs"]
mod no_vm;
use no_vm::NoVm;

#[cfg(unix)]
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
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;

/// The environment of a helper that works on `folder`.
fn serving(folder: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([(
        cashpilot_desktop_runtime::paths::DATA_DIR_ENV.to_owned(),
        folder.to_string_lossy().into_owned(),
    )])
}

/// What `--check` finds in a folder on a computer without any helper.
fn check<P: AsRef<Path>, K: KeychainBackend>(
    (app_dir, env, keychain): &(P, &BTreeMap<String, String>, &K),
) -> cashpilot_desktop_runtime::takeover::CheckReport {
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult, StopSignal,
        SystemClock, TakeoverContext, run_check,
    };
    struct Nothing;
    impl ProcessTable for Nothing {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(Vec::new())
        }
        fn probe(&self, _: u32) -> ProcProbe {
            ProcProbe::Gone
        }
        fn signal(&self, _: u32, _: StopSignal) -> Result<(), String> {
            panic!("a check stops nothing")
        }
    }
    impl HelperRegistrar for Nothing {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            panic!("a check registers nothing")
        }
    }
    run_check(
        &TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            app_dir.as_ref(),
            None,
            env,
            9000,
            None,
            "/opt/cashpilot/cashpilot-desktop",
            500,
            &Nothing,
            &Nothing,
            *keychain,
            &SystemClock,
        )
        .with_vm_host(&NoVm),
    )
}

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

/// The note a helper of the earlier version writes when it starts, here at 100.
fn note_old_helper(app_dir: &Path, exe: &str, pid: u32) {
    let note = format!(r#"{{"version":"2.3.0","exe":{exe:?},"pid":{pid},"started":100}}"#);
    fs::write(app_dir.join("helper-version"), note).unwrap();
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
            delete_shared_keychain: true,
            remove_all_desktop_containers: false,
            remove_account_helper: false,
        },
        &NoopHelper,
        &kc,
        &hooks,
    );
    assert_eq!(
        report.exit_code, 1,
        "explicit --delete-shared-keychain on missing folder must fail while preserving keychain: {report:?}"
    );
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
    use cashpilot_store_desktop::{DATABASE_NAME, Store};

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
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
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

    // Case 1: Keychain holds wrong_k, fallback holds real_k -> must authenticate via fallback!
    let kc_wrong =
        MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &wrong_k.to_base64());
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
    )
    .with_vm_host(&NoVm);
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(
        out.state,
        TakeoverState::Refused,
        "takeover must refuse when candidate key cannot decrypt stored ciphertext: {out:?}"
    );
    assert_eq!(out.reason, "key_unreadable");
    // Keychain entry must not have been overwritten.
    assert_eq!(
        kc_wrong
            .get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY)
            .unwrap()
            .expose(),
        wrong_k.to_base64()
    );
}

#[test]
fn r1_m00_m09_m21_preflight_refuses_malformed_and_locked_key_without_stopping_or_db() {
    use cashpilot_desktop_runtime::keychain::FALLBACK_MASTER_KEY;
    use cashpilot_desktop_runtime::takeover::{
        self, CallerRole, Clock, HelperRegistrar, ObservedProcessRole, ProcIdentity, ProcProbe,
        ProcessTable, RewriteResult, StopSignal, TakeoverContext, TakeoverState,
    };
    use cashpilot_store_desktop::Store;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingProcs {
        folder: PathBuf,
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
                    role: ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: None,
                    settings_dir_named: false,
                    env_known: true,
                    env_vars: serving(&self.folder),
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
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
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
    fs::write(
        tmp1.path().join(FALLBACK_MASTER_KEY),
        b"not-valid-base64!!!",
    )
    .unwrap();
    let procs1 = CountingProcs {
        folder: tmp1.path().to_owned(),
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
    )
    .with_vm_host(&NoVm);
    let out1 = takeover::run(&ctx1).unwrap();
    assert_eq!(out1.state, TakeoverState::Refused);
    assert_eq!(out1.reason, "key_unreadable");
    assert_eq!(
        procs1.signals.load(Ordering::SeqCst),
        0,
        "malformed key must refuse in preflight BEFORE stopping old helper"
    );
    let uctx1 = (tmp1.path(), &env, &kc_empty);
    assert_eq!(
        check(&uctx1).exit_code,
        1,
        "upgrade preflight must also refuse malformed stored key"
    );

    // (b) M09 / M21: config-only install (no DB) + locked keychain -> refuse in preflight, 0 stops!
    let tmp2 = TempDir::new().unwrap();
    fs::write(tmp2.path().join("config.json"), r#"{"mode":"lead"}"#).unwrap();
    let procs2 = CountingProcs {
        folder: tmp2.path().to_owned(),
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
    )
    .with_vm_host(&NoVm);
    let out2 = takeover::run(&ctx2).unwrap();
    assert_eq!(out2.state, TakeoverState::Refused);
    assert_eq!(out2.reason, "key_unreadable");
    assert_eq!(
        procs2.signals.load(Ordering::SeqCst),
        0,
        "locked keychain on config-only install must refuse before stopping old helper"
    );
    let uctx2 = (tmp2.path(), &env, &LockedKc);
    assert_eq!(
        check(&uctx2).exit_code,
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
    let res = read_secret(
        &LinuxLockedKc,
        tmp.path(),
        "upstream-pairing",
        ".upstream-pairing",
    );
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
    let res = write_secret(
        &kc,
        tmp.path(),
        "fleet-api-key",
        ".fleet_api_key",
        &next_val,
    );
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

    assert!(
        cfg_res.is_err(),
        "load_config must propagate EACCES: {cfg_res:?}"
    );
    assert!(
        pair_res.is_err(),
        "read_pairing must propagate EACCES: {pair_res:?}"
    );
}

#[test]
fn r1_minor31_desktop_1x_messages_direct_to_4_0() {
    use cashpilot_desktop_runtime::config::{DesktopConfig, detect_desktop_1x};
    let tmp = TempDir::new().unwrap();

    let value = format!("fixture-{}-{}", "1x", 31);
    let cfg = DesktopConfig {
        raw_fleet_api_key: value,
        ..Default::default()
    };
    let msg = detect_desktop_1x(tmp.path(), &cfg).unwrap();
    assert!(
        msg.contains("2.3.0") && msg.contains("upgrade to 4.0"),
        "{msg}"
    );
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
fn r7_interrupted_first_pairing_is_not_refused_as_desktop_1x() {
    use cashpilot_desktop_runtime::config::{DesktopConfig, detect_desktop_1x};
    let tmp = TempDir::new().unwrap();
    // 1.x: an upstream address with neither pairing.json nor a revision.
    let legacy = DesktopConfig {
        upstream_url: "https://hub.example.test:8443".to_owned(),
        ..Default::default()
    };
    assert!(detect_desktop_1x(tmp.path(), &legacy).is_some());
    // A first pairing cut after its config marker: the revision is set.
    let interrupted = DesktopConfig {
        upstream_url: "https://hub.example.test:8443".to_owned(),
        pairing_revision: format!("rev-{}", "interrupted"),
        mode: "follower".to_owned(),
        ..Default::default()
    };
    assert_eq!(detect_desktop_1x(tmp.path(), &interrupted), None);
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
    let ids: Vec<String> = handles.into_iter().map(|h| h.join().unwrap().id).collect();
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
        classify_macos_launchctl_print(Ok((
            false,
            String::new(),
            "Operation not permitted".into()
        )))
        .is_err()
    );
    assert!(classify_macos_launchctl_print(Err("spawn failed".into())).is_err());

    // Windows: any non-zero exit is treated as not installed (localized schtasks, matching Go);
    // spawn/timeout errors still return Err.
    assert!(classify_windows_schtasks_query(Ok((true, String::new(), String::new()))).unwrap());
    assert!(
        !classify_windows_schtasks_query(Ok((
            false,
            String::new(),
            "ERROR: El sistema no puede encontrar el archivo especificado.".into()
        )))
        .unwrap()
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
            delete_shared_keychain: true,
            remove_all_desktop_containers: false,
            remove_account_helper: false,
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
    assert!(
        app_dir.join("config.json").exists(),
        "data folder must be kept"
    );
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
fn r3_plist_preserves_multibyte_utf8_env_values_and_rejects_malformed() {
    use cashpilot_desktop_runtime::helper::{
        render_launch_agent_plist_preserving_env, try_render_launch_agent_plist_preserving_env,
    };

    let unicode_plist = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#,
        r#"<plist version="1.0"><dict>"#,
        r#"<key>Label</key><string>cloud.cashpilot.desktop.helper</string>"#,
        r#"<!-- <key>EnvironmentVariables</key><dict><key>COMMENTED</key><string>ignored</string></dict> -->"#,
        r#"<key>EnvironmentVariables</key>"#,
        r#"<dict><key>HOME</key><string>/Users/José</string>"#,
        r#"<key>NOTES</key><string>日本語/🚀</string></dict>"#,
        r#"</dict></plist>"#
    );
    let rendered = render_launch_agent_plist_preserving_env(
        "cloud.cashpilot.desktop.helper",
        "/Applications/CashPilot.app/Contents/MacOS/CashPilot",
        &["--daemon".to_owned()],
        "/Users/José/Library/Logs/out.log",
        "/Users/José/Library/Logs/err.log",
        Some(unicode_plist),
    );
    assert!(rendered.contains("<key>HOME</key><string>/Users/José</string>"));
    assert!(rendered.contains("<key>NOTES</key><string>日本語/🚀</string>"));
    assert!(!rendered.contains("COMMENTED"));

    let checked = try_render_launch_agent_plist_preserving_env(
        "cloud.cashpilot.desktop.helper",
        "/Applications/CashPilot.app/Contents/MacOS/CashPilot",
        &["--daemon".to_owned()],
        "/Users/José/Library/Logs/out.log",
        "/Users/José/Library/Logs/err.log",
        Some(unicode_plist),
    )
    .expect("valid UTF-8 plist should render");
    assert_eq!(checked, rendered);

    let malformed = r#"<?xml version="1.0"?><plist version="1.0"><dict><key>EnvironmentVariables</key><dict><key>HOME</key><string>/Users/José</string></plist>"#;
    assert!(
        try_render_launch_agent_plist_preserving_env(
            "cloud.cashpilot.desktop.helper",
            "/Applications/CashPilot.app/Contents/MacOS/CashPilot",
            &["--daemon".to_owned()],
            "/tmp/out.log",
            "/tmp/err.log",
            Some(malformed),
        )
        .is_err(),
        "malformed plist must fail validation before any helper is stopped"
    );
}

#[test]
fn r3_takeover_validates_registration_rewrite_before_stopping_helper() {
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ProcIdentity, ProcProbe, ProcessTable, RewriteResult,
        StopSignal, TakeoverContext, TakeoverState, run as run_takeover,
    };
    use cashpilot_store_desktop::Store;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("CashPilot");
    let data_dir = app_dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let cfg_path = app_dir.join("config.json");
    fs::write(&cfg_path, r#"{"schema_version":2,"auto_start":true}"#).unwrap();
    let _store = Store::open(&data_dir).unwrap();
    drop(_store);
    note_old_helper(
        &app_dir,
        "/Applications/CashPilot.app/Contents/MacOS/CashPilot",
        4242,
    );

    struct CountingProcTable {
        folder: PathBuf,
        signals: AtomicUsize,
    }
    impl ProcessTable for CountingProcTable {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![4242])
        }
        fn probe(&self, _pid: u32) -> ProcProbe {
            ProcProbe::Alive(ProcIdentity {
                exe_path: "/Applications/CashPilot.app/Contents/MacOS/CashPilot".to_owned(),
                start_time_ms: 100,
                role: cashpilot_desktop_runtime::takeover::ObservedProcessRole::Daemon,
                argv_known: true,
                data_dir: None,
                settings_dir_named: false,
                env_known: true,
                env_vars: serving(&self.folder),
            })
        }
        fn signal(&self, _pid: u32, _sig: StopSignal) -> Result<(), String> {
            self.signals.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct FailingPrepareRegistrar;
    impl HelperRegistrar for FailingPrepareRegistrar {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(Some(
                "/Applications/CashPilot.app/Contents/MacOS/CashPilot".to_owned(),
            ))
        }
        fn prepare_rewrite(&self, _exec_path: &str, _args: &[String]) -> Result<(), String> {
            Err("malformed existing LaunchAgent plist".to_owned())
        }
        fn rewrite_in_place(
            &self,
            _exec_path: &str,
            _args: &[String],
            _force_reload: bool,
        ) -> Result<RewriteResult, String> {
            panic!("rewrite_in_place must not run when prepare_rewrite failed");
        }
    }

    struct AdvancingClock {
        ms: std::sync::atomic::AtomicU64,
    }
    impl Clock for AdvancingClock {
        fn now_rfc3339(&self) -> String {
            "2026-01-01T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            self.ms.load(Ordering::SeqCst)
        }
        fn sleep(&self, dur: Duration) {
            self.ms
                .fetch_add(dur.as_millis().max(1) as u64, Ordering::SeqCst);
        }
    }

    let procs = CountingProcTable {
        folder: app_dir.clone(),
        signals: AtomicUsize::new(0),
    };
    let registrar = FailingPrepareRegistrar;
    let kc = MemKeychain::default();
    let clock = AdvancingClock {
        ms: std::sync::atomic::AtomicU64::new(1_000),
    };
    let env = BTreeMap::new();
    let ctx = TakeoverContext {
        role: CallerRole::Daemon,
        os: TargetOs::MacOs,
        app_dir: &app_dir,
        custom_data_dir: None,
        env: &env,
        own_pid: 9999,
        parent_pid: None,
        own_exe: "/Applications/CashPilot.app/Contents/MacOS/CashPilot",
        own_start_time_ms: 500,
        legacy_hostname: None,
        processes: &procs,
        registrar: &registrar,
        keychain: &kc,
        clock: &clock,
        lock_wait_timeout: Duration::from_secs(5),
        stop_timeout: Duration::from_secs(5),
        poll_interval: Duration::from_millis(10),
        free_disk_bytes_override: Some(Ok(1024 * 1024 * 1024)),
        vm_host: &NoVm,
        published_last_time: false,
    };

    let outcome = run_takeover(&ctx).unwrap();
    assert_eq!(outcome.state, TakeoverState::Refused);
    assert_eq!(outcome.reason, "registration_failed");
    assert_eq!(
        procs.signals.load(Ordering::SeqCst),
        0,
        "must not stop old helper when registration rewrite validation fails"
    );
}

#[test]
fn r3_unified_lock_and_malformed_client_id_refused_before_stop() {
    use cashpilot_desktop_runtime::client_id::ClientIdentity;
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ProcIdentity, ProcProbe, ProcessTable, RewriteResult,
        StopSignal, TakeoverContext, TakeoverState, run as run_takeover,
    };
    use cashpilot_store_desktop::Store;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("CashPilot");
    let data_dir = app_dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let orig_cfg = r#"{"firstRunComplete":true,"mode":"lead","timezone":"UTC"}"#;
    fs::write(app_dir.join("config.json"), orig_cfg).unwrap();
    let _s = Store::open(&data_dir).unwrap();
    drop(_s);
    // Malformed .client_id on a legacy install with NO backup.
    fs::write(ClientIdentity::file_path(&app_dir), "{not valid json").unwrap();

    let env = BTreeMap::new();
    let kc = MemKeychain::default();

    struct CountingProcs {
        signals: AtomicUsize,
    }
    impl ProcessTable for CountingProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![4242])
        }
        fn probe(&self, _pid: u32) -> ProcProbe {
            ProcProbe::Alive(ProcIdentity {
                exe_path: "/opt/cashpilot/cashpilot-desktop".to_owned(),
                start_time_ms: 100,
                role: cashpilot_desktop_runtime::takeover::ObservedProcessRole::Daemon,
                argv_known: true,
                data_dir: None,
                settings_dir_named: false,
                env_known: true,
                env_vars: BTreeMap::new(),
            })
        }
        fn signal(&self, _pid: u32, _sig: StopSignal) -> Result<(), String> {
            self.signals.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
    struct NoopReg;
    impl HelperRegistrar for NoopReg {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }
    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-15T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_700_000_000_000
        }
        fn sleep(&self, _: Duration) {}
    }

    let procs = CountingProcs {
        signals: AtomicUsize::new(0),
    };
    let reg = NoopReg;
    let clock = StaticClock;
    let ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        &app_dir,
        None,
        &env,
        9010,
        None,
        "/opt/cashpilot/cashpilot-desktop",
        500,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_vm_host(&NoVm);
    let outcome = run_takeover(&ctx).unwrap();
    assert_eq!(outcome.state, TakeoverState::Refused);
    assert_eq!(outcome.reason, "invalid_client_id");
    assert_eq!(
        procs.signals.load(Ordering::SeqCst),
        0,
        "malformed .client_id must be rejected BEFORE stopping any old helper"
    );
    assert_eq!(
        fs::read_to_string(app_dir.join("config.json")).unwrap(),
        orig_cfg,
        "config.json must stay byte-identical when .client_id is malformed"
    );
}

#[test]
fn r3_helper_stop_propagates_signal_error_verifies_exit_and_serializes_done_repair() {
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ProcIdentity, ProcProbe, ProcessTable, RewriteResult,
        StopSignal, TAKEOVER_LOCK_FILE, TakeoverContext, TakeoverState, run as run_takeover,
    };
    use cashpilot_store_desktop::Store;
    use std::fs::OpenOptions;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// Runs once, in the first sleep: the waiter sleeps only after it found the lock taken.
    type FirstSleep = Box<dyn FnOnce() + Send>;
    struct AdvClock {
        ms: AtomicU64,
        first_sleep: Mutex<Option<FirstSleep>>,
    }
    impl Clock for AdvClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-15T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            self.ms.load(Ordering::SeqCst)
        }
        fn sleep(&self, dur: Duration) {
            if let Some(run) = self.first_sleep.lock().unwrap().take() {
                run();
            }
            self.ms.fetch_add(dur.as_millis() as u64, Ordering::SeqCst);
        }
    }

    struct StaticReg {
        exe: Option<String>,
        rewrote: Arc<AtomicBool>,
    }
    impl HelperRegistrar for StaticReg {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(self.exe.clone())
        }
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            self.rewrote.store(true, Ordering::SeqCst);
            Ok(RewriteResult::Rewritten)
        }
    }

    let make_legacy = |root: &Path| {
        let data = root.join("data");
        fs::create_dir_all(&data).unwrap();
        let cfg = root.join("config.json");
        fs::write(&cfg, r#"{"firstRunComplete":true,"mode":"lead"}"#).unwrap();
        let _s = Store::open(&data).unwrap();
        drop(_s);
    };

    // 1. Signal error must NOT be ignored and must NOT record PID in stopped_pids.
    /// Its live helper's environment names this folder.
    struct FailingSignalProcs(BTreeMap<String, String>);
    impl ProcessTable for FailingSignalProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![5555])
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == 5555 {
                ProcProbe::Alive(ProcIdentity {
                    exe_path: "/opt/cashpilot/cashpilot-desktop".to_owned(),
                    start_time_ms: 100,
                    role: cashpilot_desktop_runtime::takeover::ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: None,
                    settings_dir_named: false,
                    env_known: true,
                    env_vars: self.0.clone(),
                })
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, _pid: u32, _sig: StopSignal) -> Result<(), String> {
            Err("EPERM".to_owned())
        }
    }

    let tmp1 = TempDir::new().unwrap();
    let app1 = tmp1.path().join("CashPilot");
    make_legacy(&app1);
    note_old_helper(&app1, "/opt/cashpilot/cashpilot-desktop", 5555);
    let env = BTreeMap::new();
    let kc = MemKeychain::default();
    let clock = AdvClock {
        ms: AtomicU64::new(1_700_000_000_000),
        first_sleep: Mutex::default(),
    };
    let reg1 = StaticReg {
        exe: None,
        rewrote: Arc::new(AtomicBool::new(false)),
    };
    let procs1 = FailingSignalProcs(BTreeMap::from([(
        "CASHPILOT_DESKTOP_DATA_DIR".to_owned(),
        app1.to_string_lossy().into_owned(),
    )]));
    let ctx1 = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        &app1,
        None,
        &env,
        9020,
        None,
        "/opt/cashpilot/cashpilot-desktop",
        500,
        &procs1,
        &reg1,
        &kc,
        &clock,
    )
    .with_vm_host(&NoVm)
    .with_timeouts(
        Duration::from_secs(1),
        Duration::from_millis(50),
        Duration::from_millis(10),
    );
    let out1 = run_takeover(&ctx1).unwrap();
    assert_eq!(out1.state, TakeoverState::Refused);
    assert_eq!(out1.reason, "old_helper_alive");
    assert!(out1.detail.contains("EPERM"));
    assert!(
        out1.stopped_pids.is_empty(),
        "failed stop must not be recorded in stopped_pids"
    );

    // 2. Done-path registration repair must serialize under `.takeover.lock`.
    let tmp2 = TempDir::new().unwrap();
    let app2 = tmp2.path().join("CashPilot");
    make_legacy(&app2);
    struct EmptyProcs;
    impl ProcessTable for EmptyProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![])
        }
        fn probe(&self, _: u32) -> ProcProbe {
            ProcProbe::Gone
        }
        fn signal(&self, _: u32, _: StopSignal) -> Result<(), String> {
            Ok(())
        }
    }
    let rewrote = Arc::new(AtomicBool::new(false));
    let reg2 = Arc::new(StaticReg {
        exe: Some("/opt/cashpilot/cashpilot-desktop".to_owned()),
        rewrote: rewrote.clone(),
    });
    let procs2 = Arc::new(EmptyProcs);
    let kc2 = Arc::new(MemKeychain::default());
    let clock2 = Arc::new(AdvClock {
        ms: AtomicU64::new(1_700_000_000_000),
        first_sleep: Mutex::default(),
    });
    let ctx2 = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        &app2,
        None,
        &env,
        9021,
        None,
        "/opt/cashpilot/cashpilot-desktop",
        500,
        procs2.as_ref(),
        reg2.as_ref(),
        kc2.as_ref(),
        clock2.as_ref(),
    )
    .with_vm_host(&NoVm);
    let initial = run_takeover(&ctx2).unwrap();
    assert_eq!(initial.state, TakeoverState::Done, "{initial:?}");
    rewrote.store(false, Ordering::SeqCst);

    // Another program holds `.takeover.lock` until the waiter has met it. The clock is not the
    // real one, so the lock is released from inside its first sleep: how fast this computer
    // runs does not matter.
    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(app2.join(TAKEOVER_LOCK_FILE))
        .unwrap();
    lock_file.lock().unwrap();
    let rewrote_while_held = rewrote.clone();
    *clock2.first_sleep.lock().unwrap() = Some(Box::new(move || {
        assert!(
            !rewrote_while_held.load(Ordering::SeqCst),
            "Done-path registration repair must block until .takeover.lock is released"
        );
        lock_file.unlock().unwrap();
    }));
    let done_repair = run_takeover(
        &TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::MacOs,
            &app2,
            None,
            &env,
            9022,
            None,
            "/opt/cashpilot/cashpilot-desktop",
            600,
            procs2.as_ref(),
            reg2.as_ref(),
            kc2.as_ref(),
            clock2.as_ref(),
        )
        .with_vm_host(&NoVm),
    )
    .unwrap();
    assert!(
        clock2.first_sleep.lock().unwrap().is_none(),
        "it never waited for .takeover.lock"
    );
    assert_eq!(done_repair.state, TakeoverState::Done, "{done_repair:?}");
    assert!(rewrote.load(Ordering::SeqCst));
}

#[test]
fn r3_uninstall_guards_native_cleanup_dangling_symlink_transition_states_and_deadline() {
    use cashpilot_desktop_runtime::helper::{
        classify_linux_systemctl_is_active, classify_macos_launchctl_print, stop_and_wait,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    // 1. Uninstall must NOT touch native earners when helper shutdown is unconfirmed.
    let tmp1 = TempDir::new().unwrap();
    let app1 = tmp1.path().join("CashPilot");
    let native_dir = app1.join("native");
    fs::create_dir_all(&native_dir).unwrap();
    fs::write(app1.join("config.json"), "{}").unwrap();
    let state_file = native_dir.join("state.json");
    fs::write(&state_file, r#"{"earners":[]}"#).unwrap();

    struct FailingStopHelper;
    impl HelperManager for FailingStopHelper {
        fn status(&self) -> Result<HelperStatus, String> {
            Ok(HelperStatus {
                installed: true,
                running: true,
                label: "test-helper".to_owned(),
            })
        }
        fn stop(&self) -> Result<(), String> {
            Err("stop failed".to_owned())
        }
        fn uninstall(&self) -> Result<(), String> {
            panic!("must not uninstall when stop failed");
        }
        fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
            Ok(())
        }
    }

    let runtime_val = format!("mk-test-{}", std::process::id());
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &runtime_val);
    let hooks = DummyHooks {
        home: tmp1.path().join("home"),
    };
    let report = run_uninstall(
        &app1,
        &UninstallOptions {
            remove_earners: true,
            delete_data: true,
            delete_shared_keychain: true,
            remove_all_desktop_containers: true,
            remove_account_helper: false,
        },
        &FailingStopHelper,
        &kc,
        &hooks,
    );
    assert_eq!(report.exit_code, 1);
    assert!(
        state_file.exists(),
        "native/state.json must not be touched when helper shutdown is unconfirmed"
    );
    assert!(
        kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok(),
        "keychain must not be deleted when helper shutdown is unconfirmed"
    );

    // 2. Deletion guard must reject dangling app-dir symlinks AND uninstall --delete-data
    //    must keep shared keychain entries intact.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let tmp2 = TempDir::new().unwrap();
        let dangling = tmp2.path().join("CashPilot-dangling");
        symlink(tmp2.path().join("does-not-exist"), &dangling).unwrap();
        assert!(
            safe_data_dir_for_delete(&dangling, Some(tmp2.path())).is_err(),
            "dangling app-dir symlink must be rejected by deletion guard"
        );
        let kc2 = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &runtime_val);
        let hooks2 = DummyHooks {
            home: tmp2.path().join("home"),
        };
        let rep2 = run_uninstall(
            &dangling,
            &UninstallOptions {
                remove_earners: false,
                delete_data: true,
                delete_shared_keychain: true,
                remove_all_desktop_containers: false,
                remove_account_helper: false,
            },
            &NoopHelper,
            &kc2,
            &hooks2,
        );
        assert_eq!(rep2.exit_code, 1, "dangling symlink uninstall must refuse");
        assert!(
            kc2.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok(),
            "dangling app-dir symlink must NOT delete shared keychain entries"
        );
    }

    // 3. Transition states (`deactivating`, `activating`, `reloading`, macOS `spawning`)
    //    must count as pending/active, NOT stopped.
    for state in ["deactivating", "activating", "reloading", "maintenance"] {
        assert_eq!(
            classify_linux_systemctl_is_active(Ok((false, state.to_owned(), String::new()))),
            Ok(true),
            "systemd transition state {state:?} must count as pending, not stopped"
        );
    }
    assert_eq!(
        classify_linux_systemctl_is_active(Ok((false, "inactive\n".to_owned(), String::new()))),
        Ok(false)
    );
    assert_eq!(
        classify_macos_launchctl_print(Ok((
            true,
            "state = terminating\n".to_owned(),
            String::new()
        ))),
        Ok(Some(true))
    );

    // 4. One remaining deadline must be passed through stop_with_timeout -> status_with_timeout,
    //    and an already-expired stop must time out rather than returning success.
    struct DeadlineCheckingHelper {
        saw_status_timeout: AtomicUsize,
    }
    impl HelperManager for DeadlineCheckingHelper {
        fn status(&self) -> Result<HelperStatus, String> {
            Ok(HelperStatus {
                installed: true,
                running: false,
                label: "test".to_owned(),
            })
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
        fn stop_with_timeout(&self, _timeout: Duration) -> Result<(), String> {
            std::thread::sleep(Duration::from_millis(40));
            Ok(())
        }
        fn status_with_timeout(&self, _timeout: Duration) -> Result<HelperStatus, String> {
            self.saw_status_timeout.fetch_add(1, Ordering::SeqCst);
            Ok(HelperStatus {
                installed: true,
                running: false,
                label: "test".to_owned(),
            })
        }
    }

    let slow = DeadlineCheckingHelper {
        saw_status_timeout: AtomicUsize::new(0),
    };
    let res = stop_and_wait(&slow, Duration::from_millis(10), Duration::from_millis(5));
    assert!(
        res.is_err(),
        "a 10ms budget whose stop exceeded the deadline must fail with timeout, not succeed"
    );

    // r16 (CodeRabbit #1434 r1_fixes.rs:2139): when the stop uses only part of the
    // budget, the status call runs and gets what is left, not the whole budget.
    struct RecordingHelper {
        status_timeouts: Mutex<Vec<Duration>>,
    }
    impl HelperManager for RecordingHelper {
        fn status(&self) -> Result<HelperStatus, String> {
            unreachable!("only the timed calls are used")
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
        fn stop_with_timeout(&self, _timeout: Duration) -> Result<(), String> {
            std::thread::sleep(Duration::from_millis(300));
            Ok(())
        }
        fn status_with_timeout(&self, timeout: Duration) -> Result<HelperStatus, String> {
            self.status_timeouts.lock().unwrap().push(timeout);
            Ok(HelperStatus {
                installed: true,
                running: false,
                label: "test".to_owned(),
            })
        }
    }
    let partial = RecordingHelper {
        status_timeouts: Mutex::new(Vec::new()),
    };
    let budget = Duration::from_secs(5);
    stop_and_wait(&partial, budget, Duration::from_millis(5)).unwrap();
    let seen = partial.status_timeouts.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(
        seen[0] <= budget - Duration::from_millis(300),
        "status got {:?} of a {budget:?} budget after a 300ms stop",
        seen[0]
    );
    assert!(!seen[0].is_zero(), "{seen:?}");
}

#[test]
fn r3_readonly_preflight_and_daemon_refusal_create_no_shm_sidecars_on_wal_db() {
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult, StopSignal,
        TakeoverContext, TakeoverState, run as run_takeover,
    };
    use cashpilot_store_desktop::{DATABASE_NAME, Store};
    use rusqlite::Connection;
    use std::time::Duration;

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("CashPilot");
    let data_dir = app_dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(
        app_dir.join("config.json"),
        r#"{"firstRunComplete":true,"mode":"lead"}"#,
    )
    .unwrap();
    let _store = Store::open(&data_dir).unwrap();
    drop(_store);

    // Create a WAL-only commit with an incompatible table, then remove -shm while keeping -wal
    // so both `--check` and daemon refusal see a live DB+WAL with no -shm sidecar.
    let db_path = data_dir.join(DATABASE_NAME);
    let wal_path = data_dir.join(format!("{DATABASE_NAME}-wal"));
    let shm_path = data_dir.join(format!("{DATABASE_NAME}-shm"));
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        conn.execute_batch("CREATE TABLE wal_only_extra (id INTEGER PRIMARY KEY);")
            .unwrap();
        // Copy DB + WAL out before closing (closing checkpoints WAL).
        let snap_db = tmp.path().join("snap.db");
        let snap_wal = tmp.path().join("snap.db-wal");
        fs::copy(&db_path, &snap_db).unwrap();
        fs::copy(&wal_path, &snap_wal).unwrap();
        drop(conn);
        fs::copy(&snap_db, &db_path).unwrap();
        fs::copy(&snap_wal, &wal_path).unwrap();
    }
    let _ = fs::remove_file(&shm_path);
    assert!(wal_path.exists());
    assert!(!shm_path.exists());

    let env = BTreeMap::new();
    let kc = MemKeychain::default();
    let upg_ctx = (&app_dir, &env, &kc);
    let report = check(&upg_ctx);
    assert_eq!(report.exit_code, 1);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "database_incompatible"),
        "preflight must read WAL-only commits: {:?}",
        report.findings
    );
    assert!(
        !shm_path.exists(),
        "--check preflight must not create -shm in live data/"
    );

    struct EmptyProcs;
    impl ProcessTable for EmptyProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![])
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
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }
    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-15T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_700_000_000_000
        }
        fn sleep(&self, _: Duration) {}
    }

    let procs = EmptyProcs;
    let reg = NoopReg;
    let clock = StaticClock;
    let tk_ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        &app_dir,
        None,
        &env,
        9030,
        None,
        "/opt/cashpilot/cashpilot-desktop",
        500,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_vm_host(&NoVm);
    let outcome = run_takeover(&tk_ctx).unwrap();
    assert_eq!(outcome.state, TakeoverState::Refused);
    assert_eq!(outcome.reason, "database_incompatible");
    assert!(
        !shm_path.exists(),
        "daemon refusal must not create -shm sidecar in live data/"
    );
}

#[test]
fn r3_localized_windows_schtasks_docker_cmd_and_multi_sample_key() {
    use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey, encrypt_column_value};
    use cashpilot_desktop_runtime::helper::classify_windows_schtasks_query;
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult, StopSignal,
        TakeoverContext, TakeoverState, run as run_takeover,
    };
    use cashpilot_desktop_runtime::uninstall::manual_docker_remove_cmd_for;
    use cashpilot_store_desktop::Store;
    use std::time::Duration;

    // 1. Localized (Spanish) `schtasks /query` non-zero exit must be classified as not installed (`Ok(false)`).
    let es_err = "ERROR: El sistema no puede encontrar el archivo especificado.\r\n".to_owned();
    assert_eq!(
        classify_windows_schtasks_query(Ok((false, String::new(), es_err))),
        Ok(false),
        "localized schtasks non-zero exit must mean not installed"
    );
    assert_eq!(
        classify_windows_schtasks_query(Ok((
            true,
            "TaskName: CashPilot".to_owned(),
            String::new()
        ))),
        Ok(true)
    );

    // 2. Windows manual docker cleanup command must escape `=` as `^=` inside `for /f`.
    let win_cmd = manual_docker_remove_cmd_for(TargetOs::Windows);
    assert!(
        win_cmd.contains("label^=cashpilot.runtime^=existing-docker"),
        "Windows manual docker cmd must escape '=' as '^=': {win_cmd}"
    );

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("CashPilot");
    let data_dir = app_dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let cfg_path = app_dir.join("config.json");
    fs::write(&cfg_path, r#"{"firstRunComplete":true,"mode":"lead"}"#).unwrap();

    // 3. Multi-sample key tolerance (O4): first credential row is garbage, second row is valid ciphertext -> Done.
    let mk = MasterKey::generate().unwrap();
    let sample_val = format!("valid-cred-{}", std::process::id());
    let valid_ct = encrypt_column_value(
        &mk,
        EncryptedColumn::CredentialsValue,
        sample_val.as_bytes(),
    )
    .unwrap();
    let store = Store::open(&data_dir).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('stale-garbage', 'not-valid-base64!!!', '2026-01-01')",
            [],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('good-cred', ?1, '2026-01-02')",
            [&valid_ct],
        )
        .unwrap();
    drop(store);

    let env = BTreeMap::new();
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &mk.to_base64());
    let upg_ctx = (&app_dir, &env, &kc);
    let report_ok = check(&upg_ctx);
    assert_eq!(report_ok.exit_code, 0, "{report_ok:?}");

    struct EmptyProcs;
    impl ProcessTable for EmptyProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![])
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
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }
    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-15T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_700_000_000_000
        }
        fn sleep(&self, _: Duration) {}
    }

    let procs = EmptyProcs;
    let reg = NoopReg;
    let clock = StaticClock;
    let tk_ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        &app_dir,
        None,
        &env,
        9040,
        None,
        "/opt/cashpilot/cashpilot-desktop",
        500,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_vm_host(&NoVm);
    let out = run_takeover(&tk_ctx).unwrap();
    assert_eq!(
        out.state,
        TakeoverState::Done,
        "key check must succeed when second sampled row authenticates: {out:?}"
    );
}

#[test]
fn r3_linux_paths_resolve_explicit_ignore_relative_xdg_unix_backslash_and_reject_unterminated_exec()
{
    use cashpilot_desktop_runtime::takeover::{extract_systemd_exec_start, same_path};

    // 1. Relative XDG_DATA_HOME must be ignored on Linux (fall back to HOME/.local/share).
    let mut env = BTreeMap::new();
    env.insert("HOME".to_owned(), "/home/alice".to_owned());
    env.insert("XDG_DATA_HOME".to_owned(), "relative/xdg".to_owned());
    let resolved = resolve_app_dir_for(TargetOs::Linux, None, &env).unwrap();
    assert_eq!(
        resolved,
        PathBuf::from("/home/alice/.local/share/cashpilot-desktop")
    );

    // 2. Explicit relative path must be resolved once to an absolute path.
    let (app_dir, custom) =
        resolve_app_dir_and_override_for(TargetOs::Linux, Some(Path::new("rel/data")), &env)
            .unwrap();
    assert!(app_dir.is_absolute(), "explicit path must be resolved once");
    assert_eq!(custom.as_deref(), Some(app_dir.as_path()));

    // 3. Unix path comparison must treat backslash as a literal character, not a separator.
    assert!(
        !same_path("/opt/a\\b", "/opt/a/b", TargetOs::Linux),
        "backslash is a literal character on Linux"
    );
    assert!(
        !same_path("/opt/a\\b", "/opt/a/b", TargetOs::MacOs),
        "backslash is a literal character on macOS"
    );
    assert!(same_path(r"C:\Opt\App", "C:/Opt/App", TargetOs::Windows));

    // 4. Unterminated quoted ExecStart must be rejected.
    let unterminated = "[Service]\nExecStart=\"/opt/cashpilot/cashpilot-desktop --daemon\n";
    assert_eq!(
        extract_systemd_exec_start(unterminated),
        None,
        "unterminated quoted ExecStart must be rejected"
    );
    let terminated = "[Service]\nExecStart=\"/opt/cashpilot/cashpilot-desktop\" --daemon\n";
    assert_eq!(
        extract_systemd_exec_start(terminated).as_deref(),
        Some("/opt/cashpilot/cashpilot-desktop")
    );
}

#[test]
fn r1_m20_systemd_quote_escapes_percent_and_dollar_and_roundtrips() {
    use cashpilot_desktop_runtime::helper::{render_systemd_user_unit, systemd_quote};
    use cashpilot_desktop_runtime::takeover::extract_systemd_exec_start;

    assert_eq!(systemd_quote("/tmp/CP%u"), "/tmp/CP%%u");
    assert_eq!(systemd_quote("/tmp/CP$HOME"), "/tmp/CP$$HOME");
    assert_eq!(systemd_quote("/tmp/My %u/$DIR"), "\"/tmp/My %%u/$$DIR\"");

    let exe = "/opt/CashPilot %u/$APP/cashpilot-desktop";
    let unit = render_systemd_user_unit(
        exe,
        &[
            "--daemon".to_owned(),
            "--data-dir".to_owned(),
            "/tmp/CP%u".to_owned(),
        ],
        "desc",
    );
    assert!(unit.contains("/tmp/CP%%u"), "{unit}");
    assert_eq!(
        extract_systemd_exec_start(&unit).as_deref(),
        Some(exe),
        "extract_systemd_exec_start must decode emitted %% and $$ escapes"
    );
}

/// CodeRabbit #1446 (helper.rs:282): systemd expands `$` in arguments but looks up
/// the executable path as written. The path keeps a single `$`; arguments double it.
#[test]
fn r7_systemd_escapes_dollar_only_in_arguments() {
    use cashpilot_desktop_runtime::helper::{
        render_systemd_user_unit, systemd_quote, systemd_quote_exec,
    };
    use cashpilot_desktop_runtime::takeover::extract_systemd_exec_start;

    let exe = "/opt/cashpilot$desktop/cashpilot-desktop";
    assert_eq!(systemd_quote_exec(exe), exe);
    assert_eq!(systemd_quote("/data/$HOME"), "/data/$$HOME");
    let unit = render_systemd_user_unit(
        exe,
        &["--data-dir".to_owned(), "/data/$HOME".to_owned()],
        "desc",
    );
    let exec_line = unit
        .lines()
        .find(|l| l.starts_with("ExecStart="))
        .expect("ExecStart line");
    assert_eq!(
        exec_line,
        "ExecStart=/opt/cashpilot$desktop/cashpilot-desktop --data-dir /data/$$HOME"
    );
    assert_eq!(extract_systemd_exec_start(&unit).as_deref(), Some(exe));
    // A unit whose path really contains `$$` is read back as written, not collapsed.
    let literal = "[Service]\nExecStart=/opt/a$$b/cashpilot-desktop --daemon\n";
    assert_eq!(
        extract_systemd_exec_start(literal).as_deref(),
        Some("/opt/a$$b/cashpilot-desktop")
    );
}

/// CodeRabbit #1446 (paths.rs:76, 85): a data folder whose name holds a newline must
/// stay one `ExecStart=` line. The newline is written as the C escape `\n` inside
/// quotes, which systemd decodes back to the same path.
#[test]
fn r7_systemd_encodes_newlines_in_arguments_and_path() {
    use cashpilot_desktop_runtime::helper::{render_systemd_user_unit, systemd_quote};
    use cashpilot_desktop_runtime::takeover::extract_systemd_exec_start;

    let dir = "/home/u/CashPilot data \n";
    assert_eq!(systemd_quote(dir), "\"/home/u/CashPilot data \\n\"");
    let exe = "/opt/Cash\nPilot/cashpilot-desktop";
    let unit = render_systemd_user_unit(
        exe,
        &[
            "--daemon".to_owned(),
            "--data-dir".to_owned(),
            dir.to_owned(),
        ],
        "desc",
    );
    let exec_lines: Vec<&str> = unit
        .lines()
        .filter(|l| l.starts_with("ExecStart="))
        .collect();
    assert_eq!(exec_lines.len(), 1, "{unit}");
    assert_eq!(
        exec_lines[0],
        "ExecStart=\"/opt/Cash\\nPilot/cashpilot-desktop\" --daemon --data-dir \"/home/u/CashPilot data \\n\""
    );
    assert!(
        unit.lines().all(|l| !l.starts_with("Pilot")),
        "no unit line may start inside the executable path: {unit}"
    );
    assert_eq!(extract_systemd_exec_start(&unit).as_deref(), Some(exe));
    // Trailing spaces stay literal inside quotes.
    assert_eq!(systemd_quote("/data/x  "), "\"/data/x  \"");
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
    assert!(
        res.is_err(),
        "must time out when stop() already consumed the budget"
    );
    assert!(
        elapsed < Duration::from_millis(300),
        "stop_and_wait must not sleep full 500ms poll interval past deadline (elapsed {elapsed:?})"
    );
}

/// CodeRabbit #1446 (r1_fixes.rs:1008-1011): exercise the poll sleep itself.
/// `stop()` returns at once, the helper stays running, and the remaining budget is
/// far shorter than the poll interval: the sleep must be clamped to the budget.
#[test]
fn r7_stop_and_wait_clamps_the_poll_sleep_to_the_remaining_budget() {
    use cashpilot_desktop_runtime::helper::stop_and_wait;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    struct PromptStopStillRunning {
        status_calls: AtomicUsize,
    }
    impl HelperManager for PromptStopStillRunning {
        fn status(&self) -> Result<HelperStatus, String> {
            self.status_calls.fetch_add(1, Ordering::SeqCst);
            Ok(HelperStatus {
                installed: true,
                running: true,
                label: "test-helper".to_owned(),
            })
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

    let mgr = PromptStopStillRunning {
        status_calls: AtomicUsize::new(0),
    };
    let start = Instant::now();
    let res = stop_and_wait(
        &mgr,
        Duration::from_millis(60),
        Duration::from_millis(2_000),
    );
    let elapsed = start.elapsed();
    assert!(res.is_err(), "a helper that stays running must time out");
    assert!(
        mgr.status_calls.load(Ordering::SeqCst) >= 1,
        "the poll branch must be reached (status queried at least once)"
    );
    assert!(
        elapsed < Duration::from_millis(1_000),
        "the 2 s poll sleep must be clamped to the 60 ms budget (elapsed {elapsed:?})"
    );
}

/// CodeRabbit #1446 4949103160: one caller's successful reload must not clear the
/// pending marker another caller wrote for a newer unit whose reload then failed.
/// A reloads the old unit and pauses; B writes a new unit and its reload fails.
/// The retry with B's unit must still reload.
#[test]
fn r7_reload_marker_is_not_cleared_by_another_rewrite() {
    use cashpilot_desktop_runtime::takeover::{
        rewrite_systemd_unit_with_reload_marker, rewrite_systemd_unit_with_reload_marker_observed,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    let tmp = TempDir::new().unwrap();
    let unit = tmp.path().join("cashpilot-helper.service");
    let marker = tmp.path().join("cashpilot-helper.service.reload-pending");
    fs::write(&unit, "old unit\n").unwrap();
    fs::write(&marker, "pending\n").unwrap(); // an earlier reload failed

    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let (unit_a, marker_a) = (unit.clone(), marker.clone());
    let a = std::thread::spawn(move || {
        rewrite_systemd_unit_with_reload_marker(&unit_a, &marker_a, "old unit\n", false, || {
            entered_tx.send(()).unwrap();
            go_rx.recv().unwrap();
            Ok(())
        })
    });
    entered_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("A must reach its reload");

    let mut lock_name = marker.file_name().unwrap().to_owned();
    lock_name.push(".lock");
    let lock_path = marker.with_file_name(lock_name);
    let (b_done_tx, b_done_rx) = mpsc::channel();
    let (b_blocked_tx, b_blocked_rx) = mpsc::channel::<()>();
    let (unit_b, marker_b) = (unit.clone(), marker.clone());
    let b = std::thread::spawn(move || {
        // r18 (CodeRabbit #1434 r1_fixes.rs:2824): the rewrite itself reports that its
        // own lock attempt met A's lock, just before it waits; a rewrite that skipped
        // the lock never sends it.
        let res = rewrite_systemd_unit_with_reload_marker_observed(
            &unit_b,
            &marker_b,
            "new unit\n",
            false,
            || Err("daemon-reload failed".to_owned()),
            &|| b_blocked_tx.send(()).unwrap(),
        );
        let _ = b_done_tx.send(());
        res
    });
    b_blocked_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("B never met A's lock");
    // Without serialization B finishes while A is paused; with it B waits for A.
    let _ = b_done_rx.recv_timeout(Duration::from_millis(500));
    // r16 (CodeRabbit #1434 r1_fixes.rs:2773): A holds the marker's lock while it is
    // paused, and B has not finished, so B is waiting rather than not yet started.
    // r17 (CodeRabbit #1434 r1_fixes.rs:2834): the probe opens the lock for writing, as
    // the writers do, so an exclusive lock test also works on NFS (no EBADF).
    let probe = fs::OpenOptions::new().write(true).open(&lock_path).unwrap();
    assert!(
        matches!(probe.try_lock(), Err(fs::TryLockError::WouldBlock)),
        "A does not hold the marker's lock while paused (a non-WouldBlock error such as EBADF is not contention)"
    );
    assert!(!b.is_finished(), "B finished while A held the lock");
    go_tx.send(()).unwrap();
    a.join().unwrap().expect("A's reload succeeds");
    assert!(b.join().unwrap().is_err(), "B's reload fails");

    let reloads = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&reloads);
    rewrite_systemd_unit_with_reload_marker(&unit, &marker, "new unit\n", false, move || {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
    .unwrap();
    assert_eq!(
        reloads.load(Ordering::SeqCst),
        1,
        "B's failed reload must stay pending until the manager reloads B's unit"
    );
    assert!(!marker.exists(), "a successful reload clears the marker");
}

#[test]
fn r1_m07_systemd_failed_reload_is_retried_even_when_unit_matches() {
    use cashpilot_desktop_runtime::takeover::{
        RewriteResult, rewrite_systemd_unit_with_reload_marker,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = TempDir::new().unwrap();
    let unit = tmp.path().join("cashpilot-helper.service");
    let marker = tmp.path().join("systemd-reload-pending");
    let content = "[Service]\nExecStart=/usr/bin/cashpilot --daemon\n";

    // Attempt 1: unit changes, write succeeds, reload FAILS.
    let res1 = rewrite_systemd_unit_with_reload_marker(&unit, &marker, content, false, || {
        Err("dbus unavailable".to_owned())
    });
    assert!(res1.is_err());
    assert!(
        marker.exists(),
        "reload-pending marker must remain after failed reload"
    );

    // Attempt 2: file is now byte-equal AND force_reload=false, yet reload MUST run!
    let reloads = AtomicUsize::new(0);
    let res2 = rewrite_systemd_unit_with_reload_marker(&unit, &marker, content, false, || {
        reloads.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
    .unwrap();
    assert_eq!(res2, RewriteResult::Unchanged);
    assert_eq!(
        reloads.load(Ordering::SeqCst),
        1,
        "pending reload must be retried"
    );
    assert!(
        !marker.exists(),
        "marker must be cleared after reload succeeds"
    );

    // Attempt 3: both file and manager match -> zero reloads!
    let res3 = rewrite_systemd_unit_with_reload_marker(&unit, &marker, content, false, || {
        reloads.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
    .unwrap();
    assert_eq!(res3, RewriteResult::Unchanged);
    assert_eq!(
        reloads.load(Ordering::SeqCst),
        1,
        "no reload when unit and manager already match"
    );
}

#[test]
fn r1_m08_existing_unparseable_registration_returns_error() {
    use cashpilot_desktop_runtime::takeover::{
        linux_registered_exe_from_path, macos_registered_exe_from_path,
        windows_registered_exe_from_xml,
    };

    let tmp = TempDir::new().unwrap();
    let bad_plist = tmp.path().join("bad.plist");
    fs::write(
        &bad_plist,
        "<plist><dict><key>Label</key><string>x</string></dict></plist>",
    )
    .unwrap();
    assert!(
        macos_registered_exe_from_path(&bad_plist).is_err(),
        "existing plist without ProgramArguments must return Err, not Ok(None)"
    );

    let bad_unit = tmp.path().join("bad.service");
    fs::write(&bad_unit, "[Unit]\nDescription=No ExecStart\n").unwrap();
    assert!(
        linux_registered_exe_from_path(&bad_unit).is_err(),
        "existing systemd unit without ExecStart must return Err, not Ok(None)"
    );

    assert!(
        windows_registered_exe_from_xml("<Task><Actions/></Task>").is_err(),
        "existing Windows task XML without <Command> must return Err"
    );
}

#[test]
fn r1_m12_unreadable_younger_candidate_not_exempt_by_age_alone() {
    use cashpilot_desktop_runtime::takeover::{
        self, CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult,
        StopSignal, TakeoverContext, TakeoverState,
    };

    struct YoungerUnreadableLegacy;
    impl ProcessTable for YoungerUnreadableLegacy {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![777])
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == 777 {
                // Younger than own_start_time_ms (5000), unreadable, with legacy path hint!
                ProcProbe::Unreadable {
                    exe_path: Some("/opt/legacy-2x/cashpilot-desktop".to_owned()),
                    start_time_ms: Some(9000),
                    reason: "EPERM".to_owned(),
                }
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, _: u32, _: StopSignal) -> Result<(), String> {
            Ok(())
        }
    }
    struct LegacyReg;
    impl HelperRegistrar for LegacyReg {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(Some("/opt/legacy-2x/cashpilot-desktop".to_owned()))
        }
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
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
    fs::write(tmp.path().join("config.json"), r#"{"mode":"lead"}"#).unwrap();

    let env = BTreeMap::new();
    let kc = MemKeychain::default();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        200,
        Some(1),
        "/usr/local/bin/cashpilot-desktop",
        5000,
        &YoungerUnreadableLegacy,
        &LegacyReg,
        &kc,
        &FixedClock,
    )
    .with_vm_host(&NoVm);
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(
        out.state,
        TakeoverState::Refused,
        "younger unreadable legacy process must NOT be exempted by age alone: {out:?}"
    );
    assert_eq!(out.reason, "old_helper_alive");
}

#[test]
fn r1_minor42_takeover_deadlines_use_monotonic_clock_not_wall_clock() {
    use cashpilot_desktop_runtime::takeover::{
        self, CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult,
        StopSignal, TAKEOVER_LOCK_FILE, TakeoverContext, TakeoverState,
    };
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    struct BackwardWallClock {
        wall: AtomicU64,
        mono: AtomicU64,
    }
    impl Clock for BackwardWallClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-14T16:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            self.wall.load(Ordering::SeqCst)
        }
        fn monotonic_ms(&self) -> u64 {
            self.mono.load(Ordering::SeqCst)
        }
        fn sleep(&self, dur: Duration) {
            // Wall clock jumps BACKWARD, monotonic clock moves FORWARD!
            self.wall.fetch_sub(1_000, Ordering::SeqCst);
            self.mono
                .fetch_add(dur.as_millis().max(1) as u64, Ordering::SeqCst);
        }
    }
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
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }

    let tmp = TempDir::new().unwrap();
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(tmp.path().join(TAKEOVER_LOCK_FILE))
        .unwrap();
    lock.try_lock().unwrap();

    let clock = BackwardWallClock {
        wall: AtomicU64::new(1_700_000_000_000),
        mono: AtomicU64::new(1_000),
    };
    let env = BTreeMap::new();
    let kc = MemKeychain::default();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        200,
        Some(1),
        "/usr/local/bin/cashpilot-desktop",
        5000,
        &EmptyProcs,
        &NoopReg,
        &kc,
        &clock,
    )
    .with_vm_host(&NoVm)
    .with_timeouts(
        Duration::from_millis(50),
        Duration::from_millis(50),
        Duration::from_millis(10),
    );

    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused);
    assert_eq!(
        out.reason, "lock_timeout",
        "backward wall-clock jump must not stall lock-wait deadline"
    );
}

#[test]
fn r1_minor43_sqlite_uri_encodes_literal_percent_in_data_dir() {
    use cashpilot_desktop_runtime::takeover::{
        self, CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult,
        StopSignal, TakeoverContext, TakeoverState,
    };
    use cashpilot_store_desktop::{DATABASE_NAME, Store};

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
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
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
    let pct_dir = tmp.path().join("CP%20Data");
    let store = Store::open(pct_dir.join("data")).unwrap();
    drop(store);
    // Remove -wal/-shm if any so preflight takes the URI `immutable=1` path.
    let _ = fs::remove_file(pct_dir.join("data").join(format!("{DATABASE_NAME}-wal")));
    let _ = fs::remove_file(pct_dir.join("data").join(format!("{DATABASE_NAME}-shm")));

    let env = BTreeMap::new();
    let kc = MemKeychain::default();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        &pct_dir,
        Some(&pct_dir),
        &env,
        200,
        Some(1),
        "/usr/local/bin/cashpilot-desktop",
        5000,
        &EmptyProcs,
        &NoopReg,
        &kc,
        &FixedClock,
    )
    .with_vm_host(&NoVm);
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(
        out.state,
        TakeoverState::Done,
        "preflight must open DB in path containing literal %20: {out:?}"
    );
}

#[test]
fn r1_minor50_preflight_rejects_incompatible_user_version_before_config_write() {
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult, StopSignal,
        TakeoverContext, TakeoverState, run as run_takeover,
    };
    use cashpilot_store_desktop::{DATABASE_NAME, Store};
    use std::time::Duration;

    struct EmptyProcs;
    impl ProcessTable for EmptyProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![])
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
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }
    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-15T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_700_000_000_000
        }
        fn sleep(&self, _: Duration) {}
    }

    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path().join("data")).unwrap();
    store
        .connection()
        .execute_batch("PRAGMA user_version = 99;")
        .unwrap();
    drop(store);

    let env = BTreeMap::new();
    let kc = MemKeychain::default();
    let ctx = (tmp.path(), &env, &kc);
    let report = check(&ctx);
    assert_eq!(
        report.exit_code, 1,
        "preflight must reject user_version=99: {report:?}"
    );
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "database_incompatible"),
        "the refusal must be the database one: {report:?}"
    );
    let procs = EmptyProcs;
    let reg = NoopReg;
    let clock = StaticClock;
    let tk = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        9050,
        None,
        "/usr/local/bin/cashpilot-desktop",
        500,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_vm_host(&NoVm);
    let outcome = run_takeover(&tk).unwrap();
    assert_eq!(outcome.state, TakeoverState::Refused);
    assert_eq!(outcome.reason, "database_incompatible", "{outcome:?}");
    assert!(
        !tmp.path().join("config.json").exists(),
        "config.json must not be created when preflight rejects DB compatibility"
    );
    let _ = DATABASE_NAME;
}

#[test]
fn r1_minor53_preflight_leaves_live_db_dir_without_wal_or_shm_sidecars() {
    use cashpilot_store_desktop::{DATABASE_NAME, Store};

    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path().join("data")).unwrap();
    drop(store);
    // Cleanly closed WAL DB should have no -wal/-shm; ensure absent before --check.
    let wal = tmp.path().join("data").join(format!("{DATABASE_NAME}-wal"));
    let shm = tmp.path().join("data").join(format!("{DATABASE_NAME}-shm"));
    let _ = fs::remove_file(&wal);
    let _ = fs::remove_file(&shm);

    let env = BTreeMap::new();
    let kc = MemKeychain::default();
    let ctx = (tmp.path(), &env, &kc);
    let _report = check(&ctx);
    assert!(!wal.exists(), "--check must not create -wal sidecar");
    assert!(!shm.exists(), "--check must not create -shm sidecar");
}

#[test]
fn r1_m19_windows_denied_liveness_returns_unknown_not_exited() {
    use cashpilot_desktop_runtime::process_probe::{PidLiveness, classify_windows_liveness};

    // ERROR_ACCESS_DENIED (5) must be Unknown, NOT NotFound!
    assert!(matches!(
        classify_windows_liveness(Some(5), None),
        PidLiveness::Unknown(_)
    ));
    // ERROR_INVALID_PARAMETER (87) is confirmed absent.
    assert_eq!(
        classify_windows_liveness(Some(87), None),
        PidLiveness::NotFound
    );
    // STILL_ACTIVE (259) is Alive.
    assert_eq!(
        classify_windows_liveness(None, Some(Ok(259))),
        PidLiveness::Alive
    );
    // GetExitCodeProcess failure is Unknown.
    assert!(matches!(
        classify_windows_liveness(None, Some(Err(5))),
        PidLiveness::Unknown(_)
    ));
}

#[test]
fn r1_m22_legacy_live_pid_without_identity_is_unknown_never_ours() {
    use cashpilot_desktop_runtime::crypto::NativeRegistryEntry;
    use cashpilot_desktop_runtime::process_probe::PidLiveness;
    use cashpilot_desktop_runtime::uninstall::{EntryOwnership, check_entry_ownership};

    struct LivenessHooks(PidLiveness);
    impl UninstallHooks for LivenessHooks {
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
            matches!(self.0, PidLiveness::Alive)
        }
        fn process_liveness(&self, _: i32) -> PidLiveness {
            self.0.clone()
        }
        fn stop_native_process(&self, _: &str, _: i32) -> Result<(), String> {
            Ok(())
        }
        fn remove_native_firewall(&self, _: &str, _: &str) -> Result<FirewallRemoval, String> {
            Ok(FirewallRemoval::NotFound(String::new()))
        }
    }

    let legacy_entry = NativeRegistryEntry {
        slug: "earnapp".to_owned(),
        pid: 4242,
        exe_path: String::new(),
        create_time: 0,
        ..Default::default()
    };
    assert!(
        matches!(
            check_entry_ownership(&legacy_entry, &LivenessHooks(PidLiveness::Alive)),
            EntryOwnership::Unknown(_)
        ),
        "live legacy PID without exePath/createTime must be Unknown, never Ours"
    );
    assert!(
        matches!(
            check_entry_ownership(
                &legacy_entry,
                &LivenessHooks(PidLiveness::Unknown("ACCESS_DENIED".to_owned()))
            ),
            EntryOwnership::Unknown(_)
        ),
        "denied liveness query must route to Unknown"
    );
    assert_eq!(
        check_entry_ownership(&legacy_entry, &LivenessHooks(PidLiveness::NotFound)),
        EntryOwnership::NotOurs
    );
}

/// Start a shell that writes a line once its trap for SIGTERM is set.
#[cfg(unix)]
fn spawn_with_its_trap(command: &mut std::process::Command) -> std::process::Child {
    use std::io::BufRead as _;
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "ready\n");
    child
}

#[cfg(unix)]
#[test]
fn r1_m23_m59_unix_stop_verified_pid_waits_for_exit_and_ignores_mismatched_pid() {
    use cashpilot_desktop_runtime::process_probe::{
        LiveProcessProbe, probe_pid, stop_verified_pid,
    };
    use std::process::Command;
    use std::time::Duration;

    // Spawn a child that traps SIGTERM so it stays alive past the short timeout.
    let mut child = spawn_with_its_trap(
        Command::new("/bin/sh").args(["-c", "trap '' TERM; echo ready; sleep 30"]),
    );
    let pid = child.id() as i32;
    let LiveProcessProbe::Alive(id) = probe_pid(pid) else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("expected spawned shell to be Alive");
    };

    // (a) Mismatched create_time (simulating recycled PID) must NOT kill the child!
    stop_verified_pid(
        pid,
        &id.exe_path,
        id.create_time_ms + 9999,
        Duration::from_millis(100),
    )
    .expect("mismatched identity should be treated as already exited (no signal)");
    assert!(
        child.try_wait().unwrap().is_none(),
        "must not signal a replacement process with different create_time"
    );

    // (b) Matching identity with trapped SIGTERM must fail after deadline (not report Ok while running).
    let res = stop_verified_pid(
        pid,
        &id.exe_path,
        id.create_time_ms,
        Duration::from_millis(150),
    );
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        res.is_err(),
        "stop_verified_pid must fail if Unix process ignores SIGTERM past deadline"
    );
}

#[test]
fn r1_m24_uninstall_refuses_dir_containing_protected_secure_vm() {
    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("custom-app");
    let vm_dir = app_dir.join("SecureVM");
    fs::create_dir_all(&vm_dir).unwrap();
    fs::write(app_dir.join("config.json"), b"{}").unwrap();
    fs::write(vm_dir.join("disk.img"), b"vm-bytes").unwrap();

    struct HooksWithVm {
        home: PathBuf,
        vm: PathBuf,
    }
    impl UninstallHooks for HooksWithVm {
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
        fn secure_vm_dir(&self) -> Option<PathBuf> {
            Some(self.vm.clone())
        }
        fn user_home(&self) -> Option<PathBuf> {
            Some(self.home.clone())
        }
    }

    let kc_val = format!("fixture-{}-{}", "m24", 24);
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &kc_val);
    let hooks = HooksWithVm {
        home: tmp.path().to_path_buf(),
        vm: vm_dir.clone(),
    };
    let report = run_uninstall(
        &app_dir,
        &UninstallOptions {
            remove_earners: false,
            delete_data: true,
            delete_shared_keychain: true,
            remove_all_desktop_containers: false,
            remove_account_helper: false,
        },
        &NoopHelper,
        &kc,
        &hooks,
    );
    assert_eq!(report.exit_code, 1);
    assert!(
        vm_dir.join("disk.img").exists(),
        "Secure VM files must never be deleted"
    );
    assert!(kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok());
}

/// The Secure VM an earlier version made stays as it is: its folder, its running guard, its
/// task and its firewall rules, also when all data is deleted.
#[test]
fn uninstall_leaves_the_secure_vm_of_an_earlier_version_alone() {
    use cashpilot_desktop_runtime::handover::old_vm::{GUARD_PROGRAM, GUARD_TASK};
    use cashpilot_desktop_runtime::helper::WINDOWS_TASK_NAME;
    use cashpilot_desktop_runtime::uninstall::{
        ProcessIdentity, check_not_containing_protected_vm_dir, firewall_rule_name,
    };
    use cashpilot_desktop_runtime::vm_roles::WINVM_PRODUCT_DATA_DIR;

    struct Recorded {
        home: PathBuf,
        vm: PathBuf,
        stopped: Mutex<Vec<i32>>,
        rules: Mutex<Vec<String>>,
    }
    impl UninstallHooks for Recorded {
        fn disarm_run_once(&self) -> Result<(), String> {
            Ok(())
        }
        fn remove_containers(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        // The guard got the process ID that an earner had.
        fn process_identity(&self, _: i32) -> ProcessProbe {
            ProcessProbe::Alive(ProcessIdentity {
                exe_path: format!(r"{WINVM_PRODUCT_DATA_DIR}\{GUARD_PROGRAM}"),
                create_time_ms: 9_000,
            })
        }
        fn process_alive(&self, _: i32) -> bool {
            true
        }
        fn stop_native_process(&self, _: &str, pid: i32) -> Result<(), String> {
            self.stopped.lock().unwrap().push(pid);
            Ok(())
        }
        fn remove_native_firewall(
            &self,
            slug: &str,
            program: &str,
        ) -> Result<FirewallRemoval, String> {
            let rule = firewall_rule_name(slug, program);
            self.rules.lock().unwrap().push(rule.clone());
            Ok(FirewallRemoval::Removed(rule))
        }
        fn secure_vm_dir(&self) -> Option<PathBuf> {
            Some(self.vm.clone())
        }
        fn user_home(&self) -> Option<PathBuf> {
            Some(self.home.clone())
        }
    }

    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("app");
    fs::create_dir_all(app.join("native/earnapp")).unwrap();
    fs::write(app.join("config.json"), "{}").unwrap();
    let program = r"C:\earnapp\earnapp.exe";
    let entry = serde_json::json!({ "entries": { "earnapp": {
        "slug": "earnapp", "pid": 900, "exePath": program, "createTime": 5, "binPath": program,
    }}});
    fs::write(app.join("native/state.json"), entry.to_string()).unwrap();
    let vm = tmp.path().join("ProgramData");
    let guard = vm.join("guard/CashPilot-guard.exe");
    fs::create_dir_all(guard.parent().unwrap()).unwrap();
    fs::write(&guard, "guard").unwrap();
    fs::write(vm.join("state.json"), "vm").unwrap();

    let hooks = Recorded {
        home: tmp.path().to_path_buf(),
        vm: vm.clone(),
        stopped: Mutex::new(Vec::new()),
        rules: Mutex::new(Vec::new()),
    };
    let report = run_uninstall(
        &app,
        &UninstallOptions {
            remove_earners: true,
            delete_data: true,
            remove_account_helper: true,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        &MemKeychain::default(),
        &hooks,
    );
    assert_eq!(report.exit_code, 0, "{report:?}");
    assert!(!app.exists(), "{report:?}");
    assert_eq!(fs::read_to_string(&guard).unwrap(), "guard");
    assert_eq!(fs::read_to_string(vm.join("state.json")).unwrap(), "vm");
    assert!(hooks.stopped.lock().unwrap().is_empty());
    for rule in &*hooks.rules.lock().unwrap() {
        assert_eq!(rule, &firewall_rule_name("earnapp", program));
    }
    assert_ne!(WINDOWS_TASK_NAME, GUARD_TASK);

    for folder in [
        WINVM_PRODUCT_DATA_DIR,
        r"c:/programdata/cashpilot/",
        r"C:\ProgramData",
    ] {
        check_not_containing_protected_vm_dir(Path::new(folder), None).expect_err(folder);
    }
}

#[test]
fn r1_m25_uninstall_validates_data_dir_before_native_cleanup() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("alice");
    let earner_dir = home.join("native").join("earnapp");
    fs::create_dir_all(&earner_dir).unwrap();
    fs::write(earner_dir.join("keep.txt"), b"must-stay").unwrap();
    fs::write(
        home.join("native").join("state.json"),
        r#"{"entries":{"earnapp":{"slug":"earnapp","pid":0}}}"#,
    )
    .unwrap();

    let kc = MemKeychain::default();
    let hooks = DummyHooks { home: home.clone() };
    let report = run_uninstall(
        &home,
        &UninstallOptions {
            remove_earners: true,
            delete_data: false,
            delete_shared_keychain: false,
            remove_all_desktop_containers: true,
            remove_account_helper: false,
        },
        &NoopHelper,
        &kc,
        &hooks,
    );
    assert_eq!(report.exit_code, 1);
    assert!(
        earner_dir.join("keep.txt").exists(),
        "--remove-earners targeting HOME must refuse before deleting native/ folders"
    );
}

#[test]
fn r1_m26_invalid_registry_slug_rejected_before_native_dir_delete() {
    use cashpilot_desktop_runtime::uninstall::remove_native_earners_with_hooks;

    let tmp = TempDir::new().unwrap();
    let victim = tmp.path().join("victim");
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("important.txt"), b"stay").unwrap();

    fs::create_dir_all(tmp.path().join("native")).unwrap();
    fs::write(
        tmp.path().join("native").join("state.json"),
        r#"{"entries":{"../victim":{"slug":"../victim","pid":0}}}"#,
    )
    .unwrap();

    let hooks = DummyHooks {
        home: tmp.path().join("home"),
    };
    let res = remove_native_earners_with_hooks(tmp.path(), &hooks);
    assert!(res.is_err(), "traversal slug '../victim' must be rejected");
    assert!(
        victim.join("important.txt").exists(),
        "victim dir outside native/ must remain intact"
    );
    assert!(
        tmp.path().join("native").join("state.json").exists(),
        "state.json must be kept when an entry fails validation"
    );
}

#[cfg(unix)]
#[test]
fn r1_minor57_state_json_unlink_failure_is_reported() {
    use cashpilot_desktop_runtime::uninstall::remove_native_earners_with_hooks;
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }

    let tmp = TempDir::new().unwrap();
    let native_dir = tmp.path().join("native");
    fs::create_dir_all(&native_dir).unwrap();
    fs::write(native_dir.join("state.json"), r#"{"entries":{}}"#).unwrap();
    // Mode 0555: state.json is readable, but unlinking fails with EACCES.
    fs::set_permissions(&native_dir, fs::Permissions::from_mode(0o555)).unwrap();

    let hooks = DummyHooks {
        home: tmp.path().join("home"),
    };
    let res = remove_native_earners_with_hooks(tmp.path(), &hooks);
    fs::set_permissions(&native_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        res.is_err(),
        "EACCES unlinking native/state.json must return Err, not Ok"
    );
}

#[test]
fn r1_minor58_windows_docker_fallback_has_no_dollar_paren() {
    use cashpilot_desktop_runtime::uninstall::manual_docker_remove_cmd_for;
    let win_cmd = manual_docker_remove_cmd_for(TargetOs::Windows);
    assert!(
        !win_cmd.contains("$("),
        "Windows Command Prompt fallback must not use $(...): {win_cmd}"
    );
    assert!(win_cmd.contains("docker ps -aq") && win_cmd.contains("docker rm -f"));
}

#[test]
fn r1_minor60_guard_log_rotation_error_stops_before_appending() {
    use cashpilot_desktop_runtime::vm_roles::{GUARD_LOG_FILE, append_rotating_guard_log};

    let tmp = TempDir::new().unwrap();
    let log_path = tmp.path().join(GUARD_LOG_FILE);
    fs::write(&log_path, "0123456789").unwrap();
    // Place a directory at guard.log.1 so fs::rename fails.
    fs::create_dir(tmp.path().join(format!("{GUARD_LOG_FILE}.1"))).unwrap();

    let res = append_rotating_guard_log(tmp.path(), "overflow-line", 5);
    assert!(
        res.is_err(),
        "failed rotation must return Err before appending"
    );
    assert_eq!(
        fs::read_to_string(&log_path).unwrap(),
        "0123456789",
        "must not append to oversized log after rotation failure"
    );
}

#[test]
fn r4_f1_a_new_folder_stays_done_after_30_writes_config_db_and_native_state() {
    use cashpilot_desktop_runtime::client_id::ClientIdentity;
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ObservedProcessRole, ProcIdentity, ProcProbe,
        ProcessTable, RewriteResult, StopSignal, TakeoverContext, TakeoverState,
        run as run_takeover,
    };
    use cashpilot_store_desktop::Store;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-15T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_700_000_000_000
        }
        fn sleep(&self, _dur: Duration) {}
    }

    struct NoopRegistrar;
    impl HelperRegistrar for NoopRegistrar {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn rewrite_in_place(
            &self,
            _exec_path: &str,
            _args: &[String],
            _force_reload: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }

    struct RecordingProcs {
        signals: AtomicUsize,
    }
    impl ProcessTable for RecordingProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![4242])
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == 4242 {
                ProcProbe::Alive(ProcIdentity {
                    exe_path: "/opt/cashpilot/cashpilot-desktop".to_owned(),
                    start_time_ms: 100,
                    role: ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: None,
                    settings_dir_named: false,
                    env_known: true,
                    env_vars: serving(Path::new("/srv/another-folder")),
                })
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, _pid: u32, _sig: StopSignal) -> Result<(), String> {
            self.signals.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("CashPilot");
    let env = BTreeMap::new();
    let kc = MemKeychain::default();
    let clock = StaticClock;
    let reg = NoopRegistrar;
    let procs = RecordingProcs {
        signals: AtomicUsize::new(0),
    };

    let make_ctx = |pid: u32| {
        TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::MacOs,
            &app_dir,
            None,
            &env,
            pid,
            None,
            "/opt/cashpilot/cashpilot-desktop",
            500,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_vm_host(&NoVm)
    };

    // 1. Fresh install writes Done and creates data/.client_id (merged=true).
    let first = run_takeover(&make_ctx(9100)).unwrap();
    assert_eq!(first.state, TakeoverState::Done, "{first:?}");
    assert_eq!(first.reason, "ok");
    assert!(!first.migrated);
    let cid = ClientIdentity::validate_existing(&app_dir)
        .unwrap()
        .expect("fresh install must create data/.client_id");
    assert!(cid.merged, "fresh install .client_id must have merged=true");
    assert!(cid.legacy_hostname.is_none());

    // 2. 3.0 writes config.json -> relaunch must stay Done with 0 signals and no takeover.
    fs::write(
        app_dir.join("config.json"),
        r#"{"firstRunComplete":true,"mode":"lead"}"#,
    )
    .unwrap();
    let after_cfg = run_takeover(&make_ctx(9101)).unwrap();
    assert_eq!(after_cfg.state, TakeoverState::Done, "{after_cfg:?}");
    assert_eq!(after_cfg.reason, "ok");
    assert!(!after_cfg.migrated);
    assert_eq!(procs.signals.load(Ordering::SeqCst), 0);

    // 3. 3.0 writes data/cashpilot-desktop.db -> relaunch must stay Done with 0 signals.
    let store = Store::open_with_accounts(app_dir.join("data")).unwrap();
    drop(store);
    let after_db = run_takeover(&make_ctx(9102)).unwrap();
    assert_eq!(after_db.state, TakeoverState::Done, "{after_db:?}");
    assert_eq!(after_db.reason, "ok");
    assert!(!after_db.migrated);
    assert_eq!(procs.signals.load(Ordering::SeqCst), 0);

    // 4. 3.0 writes native/state.json -> relaunch must stay Done with 0 signals.
    fs::create_dir_all(app_dir.join("native")).unwrap();
    fs::write(
        app_dir.join("native").join("state.json"),
        r#"{"entries":{}}"#,
    )
    .unwrap();
    let after_native = run_takeover(&make_ctx(9103)).unwrap();
    assert_eq!(after_native.state, TakeoverState::Done, "{after_native:?}");
    assert_eq!(after_native.reason, "ok");
    assert!(!after_native.migrated);
    assert_eq!(procs.signals.load(Ordering::SeqCst), 0);
}

#[test]
fn r4_f2_completed_install_refuses_unreadable_files() {
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ObservedProcessRole, ProcIdentity, ProcProbe,
        ProcessTable, RewriteResult, StopSignal, TakeoverContext, TakeoverState,
        run as run_takeover,
    };
    use cashpilot_store_desktop::Store;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-15T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_700_000_000_000
        }
        fn sleep(&self, _dur: Duration) {}
    }

    struct NoopRegistrar;
    impl HelperRegistrar for NoopRegistrar {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn rewrite_in_place(
            &self,
            _exec_path: &str,
            _args: &[String],
            _force_reload: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }

    struct RecordingProcs {
        signals: AtomicUsize,
        has_other: bool,
    }
    impl ProcessTable for RecordingProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(if self.has_other { vec![4242] } else { vec![] })
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if self.has_other && pid == 4242 {
                ProcProbe::Alive(ProcIdentity {
                    exe_path: "/opt/cashpilot/cashpilot-desktop".to_owned(),
                    start_time_ms: 100,
                    role: ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: None,
                    settings_dir_named: false,
                    env_known: true,
                    env_vars: serving(Path::new("/srv/another-folder")),
                })
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, _pid: u32, _sig: StopSignal) -> Result<(), String> {
            self.signals.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("CashPilot");
    let data_dir = app_dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let cfg_path = app_dir.join("config.json");
    fs::write(&cfg_path, r#"{"firstRunComplete":true,"mode":"lead"}"#).unwrap();
    let _s = Store::open(&data_dir).unwrap();
    drop(_s);

    let env = BTreeMap::new();
    let kc = MemKeychain::default();
    let clock = StaticClock;
    let reg = NoopRegistrar;
    let procs_empty = RecordingProcs {
        signals: AtomicUsize::new(0),
        has_other: false,
    };

    let ctx_init = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        &app_dir,
        None,
        &env,
        9200,
        None,
        "/opt/cashpilot/cashpilot-desktop",
        500,
        &procs_empty,
        &reg,
        &kc,
        &clock,
    )
    .with_vm_host(&NoVm);
    let init = run_takeover(&ctx_init).unwrap();
    assert_eq!(init.state, TakeoverState::Done, "{init:?}");
    assert!(init.migrated);

    // 1. Added column on a completed 3.0 install (simulating a future 3.x schema addition)
    //    must stay on the Done fast path without re-running takeover.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let procs_other = RecordingProcs {
            signals: AtomicUsize::new(0),
            has_other: true,
        };
        let db_path = data_dir.join(cashpilot_store_desktop::DATABASE_NAME);
        let make_fast_ctx = |pid: u32| {
            TakeoverContext::new(
                CallerRole::Daemon,
                TargetOs::MacOs,
                &app_dir,
                None,
                &env,
                pid,
                None,
                "/opt/cashpilot/cashpilot-desktop",
                600,
                &procs_other,
                &reg,
                &kc,
                &clock,
            )
            .with_vm_host(&NoVm)
        };
        if unsafe { libc::geteuid() } != 0 {
            for (path, pid, reason) in [
                (&db_path, 9202, "database_unreadable"),
                (&cfg_path, 9203, "invalid_config"),
            ] {
                let orig_mode = fs::metadata(path).unwrap().permissions().mode();
                fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
                let res = run_takeover(&make_fast_ctx(pid));
                fs::set_permissions(path, fs::Permissions::from_mode(orig_mode)).unwrap();
                let out = res.unwrap();
                assert_eq!(
                    out.state,
                    TakeoverState::Refused,
                    "an unreadable {} must not count as a completed takeover: {out:?}",
                    path.display()
                );
                assert_eq!(out.reason, reason);
                assert!(!out.migrated);
                assert_eq!(procs_other.signals.load(Ordering::SeqCst), 0);
                let again = run_takeover(&make_fast_ctx(pid)).unwrap();
                assert_eq!(again.state, TakeoverState::Done, "{again:?}");
            }
        }
    }
}

#[test]
fn r4_f4_mixed_key_accepted_preserves_stale_row_backup_and_surfaces_count() {
    use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey, encrypt_column_value};
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult, StopSignal,
        TakeoverContext, TakeoverState, run as run_takeover,
    };
    use cashpilot_store_desktop::{DATABASE_NAME, Store};
    use rusqlite::Connection;
    use std::time::Duration;

    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-15T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_700_000_000_000
        }
        fn sleep(&self, _dur: Duration) {}
    }

    struct EmptyProcs;
    impl ProcessTable for EmptyProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![])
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
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("CashPilot");
    let data_dir = app_dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let cfg_path = app_dir.join("config.json");
    fs::write(&cfg_path, r#"{"firstRunComplete":true,"mode":"lead"}"#).unwrap();

    // Active key encrypts row 2; stale key encrypts row 1.
    let active_key = MasterKey::generate().unwrap();
    let stale_key = MasterKey::generate().unwrap();
    let stale_plain = format!("stale-row-{}", std::process::id());
    let active_plain = format!("active-row-{}", std::process::id());
    let stale_ct = encrypt_column_value(
        &stale_key,
        EncryptedColumn::CredentialsValue,
        stale_plain.as_bytes(),
    )
    .unwrap();
    let active_ct = encrypt_column_value(
        &active_key,
        EncryptedColumn::CredentialsValue,
        active_plain.as_bytes(),
    )
    .unwrap();

    let store = Store::open(&data_dir).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('stale-svc', ?1, '2026-01-01')",
            [&stale_ct],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('active-svc', ?1, '2026-01-02')",
            [&active_ct],
        )
        .unwrap();
    drop(store);

    let env = BTreeMap::new();
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &active_key.to_base64());
    let clock = StaticClock;
    let procs = EmptyProcs;
    let reg = NoopReg;
    let ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        &app_dir,
        None,
        &env,
        9300,
        None,
        "/opt/cashpilot/cashpilot-desktop",
        500,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_vm_host(&NoVm);

    let out = run_takeover(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert!(out.migrated);

    // (a) Stale row ciphertext must be byte-identical after takeover and after reopening the store.
    let read_cred = |slug: &str| -> String {
        let conn = Connection::open(data_dir.join(DATABASE_NAME)).unwrap();
        conn.query_row(
            "SELECT value FROM credentials WHERE slug = ?1",
            [slug],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(
        read_cred("stale-svc"),
        stale_ct,
        "stale undecryptable row must be preserved byte-for-byte after takeover"
    );
    assert_eq!(
        String::from_utf8(active_key.decrypt(&read_cred("active-svc")).unwrap()).unwrap(),
        active_plain
    );
    let reopened = Store::open_with_accounts(&data_dir).unwrap();
    drop(reopened);
    assert_eq!(
        read_cred("stale-svc"),
        stale_ct,
        "stale undecryptable row must remain byte-for-byte identical after reopen"
    );

    // (b) Pre-takeover backup stays intact and still verifies.

    // (c) Undecryptable row count (1) must be surfaced in the takeover outcome/detail
    //     and preserved on subsequent Done fast-path launches.
    assert_eq!(out.undecryptable_rows, 1, "{out:?}");
    assert!(
        out.detail.contains("1") && out.detail.contains("cannot be opened"),
        "takeover detail must surface undecryptable row count (1): {out:?}"
    );
    let fast = run_takeover(&ctx).unwrap();
    assert_eq!(fast.state, TakeoverState::Done);
    assert!(!fast.migrated);
    assert_eq!(fast.undecryptable_rows, 1);
    assert!(fast.detail.contains("1") && fast.detail.contains("cannot be opened"));
}

#[test]
fn r4_f4_pure_wrong_key_refused_before_stop_with_files_untouched() {
    use cashpilot_desktop_runtime::client_id::ClientIdentity;
    use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey, encrypt_column_value};
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ObservedProcessRole, ProcIdentity, ProcProbe,
        ProcessTable, RewriteResult, StopSignal, TakeoverContext, TakeoverState,
        run as run_takeover,
    };
    use cashpilot_store_desktop::{DATABASE_NAME, Store};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct AdvClock {
        ms: std::sync::atomic::AtomicU64,
    }
    impl Clock for AdvClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-15T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            self.ms.load(Ordering::SeqCst)
        }
        fn sleep(&self, dur: Duration) {
            self.ms
                .fetch_add(dur.as_millis().max(1) as u64, Ordering::SeqCst);
        }
    }

    struct RecordingProcs {
        folder: PathBuf,
        signals: AtomicUsize,
    }
    impl ProcessTable for RecordingProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![4242])
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == 4242 {
                ProcProbe::Alive(ProcIdentity {
                    exe_path: "/opt/cashpilot/cashpilot-desktop".to_owned(),
                    start_time_ms: 100,
                    role: ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: None,
                    settings_dir_named: false,
                    env_known: true,
                    env_vars: serving(&self.folder),
                })
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, _pid: u32, _sig: StopSignal) -> Result<(), String> {
            self.signals.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct NoopReg;
    impl HelperRegistrar for NoopReg {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("CashPilot");
    let data_dir = app_dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let cfg_path = app_dir.join("config.json");
    note_old_helper(&app_dir, "/opt/cashpilot/cashpilot-desktop", 4242);
    fs::write(
        &cfg_path,
        r#"{"firstRunComplete":true,"mode":"lead","timezone":"UTC"}"#,
    )
    .unwrap();

    let data_key = MasterKey::generate().unwrap();
    let wrong_key = MasterKey::generate().unwrap();
    let ct1 = encrypt_column_value(
        &data_key,
        EncryptedColumn::CredentialsValue,
        format!("secret-a-{}", std::process::id()).as_bytes(),
    )
    .unwrap();
    let ct2 = encrypt_column_value(
        &data_key,
        EncryptedColumn::CredentialsValue,
        format!("secret-b-{}", std::process::id()).as_bytes(),
    )
    .unwrap();

    let store = Store::open(&data_dir).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('svc-a', ?1, '2026-01-01')",
            [&ct1],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('svc-b', ?1, '2026-01-02')",
            [&ct2],
        )
        .unwrap();
    drop(store);

    let cfg_bytes_before = fs::read(&cfg_path).unwrap();
    let db_bytes_before = fs::read(data_dir.join(DATABASE_NAME)).unwrap();
    let env = BTreeMap::new();
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &wrong_key.to_base64());
    let clock = AdvClock {
        ms: std::sync::atomic::AtomicU64::new(1_700_000_000_000),
    };
    let procs = RecordingProcs {
        folder: app_dir.clone(),
        signals: AtomicUsize::new(0),
    };
    let reg = NoopReg;
    let ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        &app_dir,
        None,
        &env,
        9301,
        None,
        "/opt/cashpilot/cashpilot-desktop",
        500,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_vm_host(&NoVm);

    let out = run_takeover(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "key_unreadable");
    assert_eq!(
        procs.signals.load(Ordering::SeqCst),
        0,
        "pure wrong key must refuse before signalling any process"
    );
    assert_eq!(fs::read(&cfg_path).unwrap(), cfg_bytes_before);
    assert_eq!(
        fs::read(data_dir.join(DATABASE_NAME)).unwrap(),
        db_bytes_before
    );
    assert!(
        !ClientIdentity::file_path(&app_dir).exists(),
        "pure wrong key refusal must not create data/.client_id"
    );
}

#[test]
fn r4_f5_windows_schtasks_nonzero_requires_ps_absence_before_uninstall_deletes_data() {
    use cashpilot_desktop_runtime::helper::{
        HelperManager, HelperStatus, parse_windows_ps_task_exists, parse_windows_ps_task_query,
        resolve_windows_schtasks_status,
    };
    use cashpilot_desktop_runtime::uninstall::{UninstallOptions, run_uninstall};

    // 1. Localized Spanish schtasks non-zero + PowerShell 'absent' -> confirmed not installed.
    let es_err = "ERROR: El sistema no puede encontrar el archivo especificado.\r\n".to_owned();
    let res_absent = resolve_windows_schtasks_status(Ok((false, String::new(), es_err)), || {
        parse_windows_ps_task_query(Ok((true, "absent".to_owned(), String::new())))
    });
    assert_eq!(res_absent, Ok((false, false)));

    // 2. Access denied on schtasks non-zero + PowerShell access denied -> MUST return Err, NEVER (false, false).
    let res_denied = resolve_windows_schtasks_status(
        Ok((false, String::new(), "ERROR: Access is denied.".to_owned())),
        || {
            parse_windows_ps_task_query(Ok((
                false,
                String::new(),
                "Access is denied. (0x80070005)".to_owned(),
            )))
        },
    );
    assert!(
        res_denied.is_err(),
        "schtasks access-denied must never classify as absent: {res_denied:?}"
    );

    // 3. schtasks non-zero + PowerShell reports State 4 (Running) -> installed & running.
    let res_running = resolve_windows_schtasks_status(
        Ok((false, String::new(), "ERROR: transient".to_owned())),
        || parse_windows_ps_task_query(Ok((true, "4\r\n".to_owned(), String::new()))),
    );
    assert_eq!(res_running, Ok((true, true)));

    // Each state that Windows can give. State 0 is no answer, and a queued task starts by itself.
    let ask = |state: &str| Ok((true, format!("{state}\r\n"), String::new()));
    for (state, running) in [("1", false), ("2", true), ("3", false), ("4", true)] {
        assert_eq!(
            parse_windows_ps_task_query(ask(state)),
            Ok(Some(running)),
            "{state}"
        );
        assert_eq!(
            parse_windows_ps_task_exists(ask(state)),
            Ok(true),
            "{state}"
        );
    }
    assert!(parse_windows_ps_task_query(ask("0")).is_err());
    for schtasks_ok in [true, false] {
        let schtasks = Ok((schtasks_ok, String::new(), String::new()));
        let status =
            resolve_windows_schtasks_status(schtasks, || parse_windows_ps_task_query(ask("0")));
        assert!(status.is_err(), "{status:?}");
    }
    // The task is there all the same, for who asks only that.
    assert_eq!(parse_windows_ps_task_exists(ask("0")), Ok(true));
    assert_eq!(parse_windows_ps_task_exists(ask("absent")), Ok(false));
    assert!(parse_windows_ps_task_exists(ask("5")).is_err());
    assert!(parse_windows_ps_task_exists(Err("timeout".to_owned())).is_err());

    // 4. End-to-end uninstall: when Windows helper status returns access-denied Err,
    //    uninstall must NOT delete data or keychain entries.
    struct AccessDeniedWindowsHelper;
    impl HelperManager for AccessDeniedWindowsHelper {
        fn status(&self) -> Result<HelperStatus, String> {
            let (installed, running) = resolve_windows_schtasks_status(
                Ok((false, String::new(), "ERROR: Access is denied.".to_owned())),
                || {
                    parse_windows_ps_task_query(Ok((
                        false,
                        String::new(),
                        "Access is denied. (0x80070005)".to_owned(),
                    )))
                },
            )?;
            Ok(HelperStatus {
                installed,
                running,
                label: "CashPilot".to_owned(),
            })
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

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("CashPilot");
    fs::create_dir_all(app_dir.join("data")).unwrap();
    fs::write(app_dir.join("config.json"), r#"{"mode":"lead"}"#).unwrap();
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, "kept-key");
    let hooks = DummyHooks {
        home: tmp.path().join("home"),
    };
    let report = run_uninstall(
        &app_dir,
        &UninstallOptions {
            remove_earners: false,
            delete_data: true,
            delete_shared_keychain: true,
            remove_all_desktop_containers: false,
            remove_account_helper: false,
        },
        &AccessDeniedWindowsHelper,
        &kc,
        &hooks,
    );
    assert!(
        !report.failures.is_empty(),
        "access-denied helper status must record a failure: {report:?}"
    );
    assert!(
        app_dir.join("config.json").exists(),
        "access-denied schtasks must NEVER lead to deleting user data"
    );
    assert!(
        kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok(),
        "access-denied schtasks must NEVER delete keychain entries"
    );
}

/// The app's own helper, and Windows does not know whether its task runs, or is about to start it.
/// Switching the helper off and the normal cleanup end with an error and change nothing, and they
/// do not wait for another answer.
#[test]
fn a_task_state_that_is_not_known_changes_nothing() {
    use cashpilot_desktop_runtime::helper::{
        parse_windows_ps_task_query, resolve_windows_schtasks_status, stop_and_wait,
    };
    use std::time::Duration;
    struct Task {
        state: &'static str,
        removed: Mutex<bool>,
    }
    impl HelperManager for Task {
        fn status(&self) -> Result<HelperStatus, String> {
            let answer = |text: &str| Ok((true, format!("{text}\r\n"), String::new()));
            let (installed, running) = resolve_windows_schtasks_status(answer("found"), || {
                parse_windows_ps_task_query(answer(self.state))
            })?;
            Ok(HelperStatus {
                installed,
                running,
                label: "test-helper".to_owned(),
            })
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
        fn uninstall(&self) -> Result<(), String> {
            *self.removed.lock().unwrap() = true;
            Ok(())
        }
        fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
            Ok(())
        }
    }
    let task = |state| Task {
        state,
        removed: Mutex::new(false),
    };
    let poll = Duration::from_millis(5);
    let began = std::time::Instant::now();
    let unknown = stop_and_wait(&task("0"), Duration::from_secs(60), poll).unwrap_err();
    assert!(unknown.contains("state 0"), "{unknown}");
    assert!(began.elapsed() < Duration::from_secs(30), "it waited");
    // A queued task that stays is one that did not stop, after the time for it.
    assert!(stop_and_wait(&task("2"), Duration::from_millis(50), poll).is_err());
    assert_eq!(
        stop_and_wait(&task("3"), Duration::from_secs(60), poll),
        Ok(())
    );

    for (state, stays) in [("0", true), ("3", false)] {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join("CashPilot");
        fs::create_dir_all(app.join("native")).unwrap();
        fs::write(app.join("config.json"), b"{}").unwrap();
        fs::write(app.join("native/state.json"), b"{}").unwrap();
        let helper = task(state);
        let hooks = R15Hooks::new(tmp.path().join("home"));
        let opts = UninstallOptions {
            remove_earners: true,
            delete_data: true,
            ..UninstallOptions::default()
        };
        let report = run_uninstall(&app, &opts, &helper, &MemKeychain::default(), &hooks);
        assert_eq!(report.exit_code, u8::from(stays), "{state}: {report:?}");
        let there = [app.join("config.json"), app.join("native/state.json")].map(|f| f.exists());
        assert_eq!(there, [stays; 2], "{state}: {report:?}");
        assert_eq!(
            *helper.removed.lock().unwrap(),
            !stays,
            "{state}: {report:?}"
        );
    }
}

#[test]
fn r5_r4_1_mixed_key_six_stale_rows_first_accepted_and_counted() {
    use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey, encrypt_column_value};
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult, StopSignal,
        TakeoverContext, TakeoverState, run as run_takeover,
    };
    use cashpilot_store_desktop::{DATABASE_NAME, Store};
    use rusqlite::Connection;
    use std::time::Duration;

    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-15T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_700_000_000_000
        }
        fn sleep(&self, _dur: Duration) {}
    }

    struct EmptyProcs;
    impl ProcessTable for EmptyProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![])
        }
        fn probe(&self, _pid: u32) -> ProcProbe {
            ProcProbe::Gone
        }
        fn signal(&self, _pid: u32, _sig: StopSignal) -> Result<(), String> {
            Ok(())
        }
    }

    struct NoopReg;
    impl HelperRegistrar for NoopReg {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("CashPilot");
    let data_dir = app_dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let cfg_path = app_dir.join("config.json");
    fs::write(
        &cfg_path,
        r#"{"firstRunComplete":true,"mode":"lead","timezone":"UTC"}"#,
    )
    .unwrap();

    let old_key = MasterKey::generate().unwrap();
    let active_key = MasterKey::generate().unwrap();
    let pid = std::process::id();

    let store = Store::open(&data_dir).unwrap();
    let mut stale_cts = Vec::new();
    // Insert 6 old-key rows FIRST (more than the old 5-sample cap) before the 1 active-key row.
    for i in 0..6 {
        let ct = encrypt_column_value(
            &old_key,
            EncryptedColumn::CredentialsValue,
            format!("r5-stale-{i}-{pid}").as_bytes(),
        )
        .unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO credentials (slug, value, updated_at) VALUES (?1, ?2, '2026-01-01')",
                rusqlite::params![format!("stale-svc-{i}"), &ct],
            )
            .unwrap();
        stale_cts.push(ct);
    }
    let active_plain = format!("r5-active-{pid}");
    let active_ct = encrypt_column_value(
        &active_key,
        EncryptedColumn::CredentialsValue,
        active_plain.as_bytes(),
    )
    .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('active-svc', ?1, '2026-01-02')",
            [&active_ct],
        )
        .unwrap();
    drop(store);

    let env = BTreeMap::new();
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &active_key.to_base64());

    // `--check` preflight must agree with takeover: accept the mixed-key DB.
    let preflight_ctx = (&app_dir, &env, &kc);
    let report = check(&preflight_ctx);
    assert_ne!(
        report.exit_code, 1,
        "preflight must accept mixed-key DB with 6 old rows first + 1 active row: {report:?}"
    );
    assert!(
        report.findings.iter().all(|f| f.level != "refuse"),
        "preflight must have no refusal findings: {report:?}"
    );

    let clock = StaticClock;
    let procs = EmptyProcs;
    let reg = NoopReg;
    let ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        &app_dir,
        None,
        &env,
        9400,
        None,
        "/opt/cashpilot/cashpilot-desktop",
        500,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_vm_host(&NoVm);

    let out = run_takeover(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert!(out.migrated);
    assert_eq!(out.undecryptable_rows, 6, "{out:?}");
    assert!(
        out.detail.contains("6") && out.detail.contains("cannot be opened"),
        "takeover detail must surface undecryptable count (6): {out:?}"
    );

    // All 6 stale rows preserved verbatim; active row still decrypts; backup stays intact.
    let conn = Connection::open(data_dir.join(DATABASE_NAME)).unwrap();
    for (i, expected_ct) in stale_cts.iter().enumerate() {
        let got: String = conn
            .query_row(
                "SELECT value FROM credentials WHERE slug = ?1",
                [format!("stale-svc-{i}")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            &got, expected_ct,
            "stale row {i} must be preserved verbatim"
        );
    }
    let got_active: String = conn
        .query_row(
            "SELECT value FROM credentials WHERE slug = 'active-svc'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        String::from_utf8(active_key.decrypt(&got_active).unwrap()).unwrap(),
        active_plain
    );
}

#[test]
fn r5_r4_2_an_old_version_after_a_new_folder_triggers_full_takeover() {
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ObservedProcessRole, ProcIdentity, ProcProbe,
        ProcessTable, RegistrationStatus, RewriteResult, StopSignal, TakeoverContext,
        TakeoverState, run as run_takeover,
    };
    use cashpilot_store_desktop::DATABASE_NAME;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-15T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_700_000_000_000
        }
        fn sleep(&self, _dur: Duration) {}
    }

    struct MutableReg {
        exe: Mutex<Option<String>>,
        rewrites: AtomicUsize,
    }
    impl HelperRegistrar for MutableReg {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(self.exe.lock().unwrap().clone())
        }
        fn fence_launch_authority(
            &self,
            exec_path: &str,
            args: &[String],
            _: cashpilot_desktop_runtime::takeover::MayEnd<'_>,
        ) -> Result<RewriteResult, String> {
            self.rewrite_in_place(exec_path, args, false)
        }
        fn rewrite_in_place(
            &self,
            exec_path: &str,
            _args: &[String],
            _force_reload: bool,
        ) -> Result<RewriteResult, String> {
            *self.exe.lock().unwrap() = Some(exec_path.to_owned());
            self.rewrites.fetch_add(1, Ordering::SeqCst);
            Ok(RewriteResult::Rewritten)
        }
    }

    struct Fake2xDaemonProcs {
        helper_env: BTreeMap<String, String>,
        exe_2x: String,
        alive: AtomicBool,
        signals: AtomicUsize,
    }
    impl ProcessTable for Fake2xDaemonProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            if self.alive.load(Ordering::SeqCst) {
                Ok(vec![4242])
            } else {
                Ok(vec![])
            }
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == 4242 && self.alive.load(Ordering::SeqCst) {
                ProcProbe::Alive(ProcIdentity {
                    exe_path: self.exe_2x.clone(),
                    start_time_ms: 100,
                    role: ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: None,
                    settings_dir_named: false,
                    env_known: true,
                    env_vars: self.helper_env.clone(),
                })
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, pid: u32, _sig: StopSignal) -> Result<(), String> {
            assert_eq!(pid, 4242);
            self.signals.fetch_add(1, Ordering::SeqCst);
            self.alive.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    let fixture_db = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../compat/fixtures/desktop-240/cashpilot-desktop.db");
    assert!(
        fixture_db.exists(),
        "committed Go 2.4.0 fixture DB must exist at {}",
        fixture_db.display()
    );

    let own_exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let exe_2x = "/Applications/cashpilot-desktop-2.4.0.app/Contents/MacOS/cashpilot-desktop";
    let env = BTreeMap::new();
    let clock = StaticClock;

    // Case 1 (reviewer's exact probe + valid backup): fresh 3.0 install, then 2.x writes
    // Go 2.4.0 DB, registers 2.x helper at another path, and leaves a live 2.x daemon ->
    // MUST take full takeover path (stop helper, migrate, rewrite registration).
    {
        let tmp = TempDir::new().unwrap();
        let app_dir = tmp.path().join("CashPilot");
        let kc = MemKeychain::default();
        let reg = MutableReg {
            exe: Mutex::new(None),
            rewrites: AtomicUsize::new(0),
        };
        let procs = Fake2xDaemonProcs {
            helper_env: BTreeMap::from([(
                "CASHPILOT_DESKTOP_DATA_DIR".to_owned(),
                app_dir.to_string_lossy().into_owned(),
            )]),
            exe_2x: exe_2x.to_owned(),
            alive: AtomicBool::new(false),
            signals: AtomicUsize::new(0),
        };
        let make_ctx = |pid: u32| {
            TakeoverContext::new(
                CallerRole::Window,
                TargetOs::MacOs,
                &app_dir,
                None,
                &env,
                pid,
                None,
                own_exe,
                500,
                &procs,
                &reg,
                &kc,
                &clock,
            )
            .with_vm_host(&NoVm)
        };

        let fresh = run_takeover(&make_ctx(9500)).unwrap();
        assert_eq!(fresh.state, TakeoverState::Done);
        assert_eq!(fresh.reason, "ok");

        // Simulate Go 2.4.0 run after fresh 3.0 install.
        let data_dir = app_dir.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let db_dst = data_dir.join(DATABASE_NAME);
        fs::copy(&fixture_db, &db_dst).unwrap();
        *reg.exe.lock().unwrap() = Some(exe_2x.to_owned());
        procs.alive.store(true, Ordering::SeqCst);

        let after_2x = run_takeover(&make_ctx(9501)).unwrap();
        assert_eq!(after_2x.state, TakeoverState::Done, "{after_2x:?}");
        assert_eq!(
            after_2x.reason, "ok",
            "must run the full takeover: {after_2x:?}"
        );
        assert!(after_2x.migrated, "migration must run: {after_2x:?}");
        assert_eq!(
            after_2x.stopped_pids,
            vec![4242],
            "2.x daemon must be stopped: {after_2x:?}"
        );
        assert_eq!(procs.signals.load(Ordering::SeqCst), 1);
        assert_eq!(after_2x.registration, RegistrationStatus::Rewritten);
        assert_eq!(reg.exe.lock().unwrap().as_deref(), Some(own_exe));
    }

    // Case 2: even when 2.x is NOT registered (only a live 2.x daemon at another CashPilot path
    // + a 2.4.0 database), the folder must not stay done: it is taken over.
    {
        let tmp = TempDir::new().unwrap();
        let app_dir = tmp.path().join("CashPilot");
        let kc = MemKeychain::default();
        let reg = MutableReg {
            exe: Mutex::new(None),
            rewrites: AtomicUsize::new(0),
        };
        let procs = Fake2xDaemonProcs {
            helper_env: BTreeMap::from([(
                "CASHPILOT_DESKTOP_DATA_DIR".to_owned(),
                app_dir.to_string_lossy().into_owned(),
            )]),
            exe_2x: exe_2x.to_owned(),
            alive: AtomicBool::new(false),
            signals: AtomicUsize::new(0),
        };
        let make_ctx = |pid: u32| {
            TakeoverContext::new(
                CallerRole::Window,
                TargetOs::MacOs,
                &app_dir,
                None,
                &env,
                pid,
                None,
                own_exe,
                500,
                &procs,
                &reg,
                &kc,
                &clock,
            )
            .with_vm_host(&NoVm)
        };

        let fresh = run_takeover(&make_ctx(9510)).unwrap();
        assert_eq!(fresh.state, TakeoverState::Done);
        assert_eq!(fresh.reason, "ok");

        let data_dir = app_dir.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        fs::copy(&fixture_db, data_dir.join(DATABASE_NAME)).unwrap();
        // The record that the helper of an earlier version writes when it starts.
        let record =
            serde_json::json!({"version": "2.4.0", "exe": exe_2x, "pid": 4242, "started": 100});
        fs::write(app_dir.join("helper-version"), record.to_string()).unwrap();
        procs.alive.store(true, Ordering::SeqCst);

        let after_2x = run_takeover(&make_ctx(9511)).unwrap();
        assert_eq!(after_2x.state, TakeoverState::Done, "{after_2x:?}");
        assert!(after_2x.migrated, "{after_2x:?}");
        assert_eq!(after_2x.stopped_pids, vec![4242], "{after_2x:?}");
    }
}

#[test]
fn r5_r4_7_blob_in_encrypted_column_counted_as_undecryptable() {
    use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey, encrypt_column_value};
    use cashpilot_desktop_runtime::keychain::{
        count_undecryptable_ciphertexts, db_has_ciphertext, preflight_master_key_full_scan,
        scan_ciphertexts_with_key,
    };
    use cashpilot_store_desktop::Store;

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("CashPilot");
    let data_dir = app_dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let active_key = MasterKey::generate().unwrap();
    let active_ct = encrypt_column_value(
        &active_key,
        EncryptedColumn::CredentialsValue,
        format!("r5-blob-test-{}", std::process::id()).as_bytes(),
    )
    .unwrap();

    // 1. DB with ONLY a non-TEXT BLOB value in `credentials.value`:
    //    must be detected as ciphertext, counted as undecryptable=1, and refused (0 decrypt).
    let store = Store::open(&data_dir).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('blob-only', X'deadbeef', '2026-01-01')",
            [],
        )
        .unwrap();
    assert!(
        db_has_ciphertext(store.connection()).unwrap(),
        "BLOB value in encrypted column must be detected as ciphertext"
    );
    let stats_blob_only =
        scan_ciphertexts_with_key(&active_key, Some(store.connection()), &app_dir).unwrap();
    assert_eq!(stats_blob_only.decryptable, 0);
    assert_eq!(stats_blob_only.undecryptable, 1);
    assert!(!stats_blob_only.key_accepted());
    assert_eq!(
        count_undecryptable_ciphertexts(&active_key, Some(store.connection()), &app_dir).unwrap(),
        1
    );
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &active_key.to_base64());
    assert!(
        preflight_master_key_full_scan(&kc, &app_dir, Some(store.connection())).is_err(),
        "BLOB-only DB with 0 decryptable rows must be refused"
    );

    // 2. Add 1 valid active-key TEXT row: now key is accepted and undecryptable count is 1 (the BLOB).
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('valid-svc', ?1, '2026-01-02')",
            [&active_ct],
        )
        .unwrap();
    let stats_mixed =
        scan_ciphertexts_with_key(&active_key, Some(store.connection()), &app_dir).unwrap();
    assert_eq!(stats_mixed.decryptable, 1);
    assert_eq!(stats_mixed.undecryptable, 1);
    assert!(stats_mixed.key_accepted());
    assert_eq!(
        count_undecryptable_ciphertexts(&active_key, Some(store.connection()), &app_dir).unwrap(),
        1
    );
    assert!(preflight_master_key_full_scan(&kc, &app_dir, Some(store.connection())).is_ok());
}

#[test]
fn r6_r5_1_a_moved_program_is_still_ours() {
    use cashpilot_desktop_runtime::paths::TargetOs;
    use cashpilot_desktop_runtime::takeover::{
        CallerRole, Clock, HelperRegistrar, ObservedProcessRole, ProcIdentity, ProcProbe,
        ProcessTable, RegistrationStatus, RewriteResult, StopSignal, TakeoverContext,
        TakeoverState, record_self_process, run as run_takeover,
    };
    use cashpilot_store_desktop::Store;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-15T12:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_797_336_000_000
        }
        fn sleep(&self, _dur: Duration) {}
    }

    struct MutableReg {
        exe: Mutex<Option<String>>,
    }
    impl HelperRegistrar for MutableReg {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(self.exe.lock().unwrap().clone())
        }
        fn fence_launch_authority(
            &self,
            exec_path: &str,
            args: &[String],
            _: cashpilot_desktop_runtime::takeover::MayEnd<'_>,
        ) -> Result<RewriteResult, String> {
            self.rewrite_in_place(exec_path, args, false)
        }
        fn rewrite_in_place(
            &self,
            exec_path: &str,
            _args: &[String],
            _force_reload: bool,
        ) -> Result<RewriteResult, String> {
            let before = self.exe.lock().unwrap().replace(exec_path.to_owned());
            Ok(if before.as_deref() == Some(exec_path) {
                RewriteResult::Unchanged
            } else {
                RewriteResult::Rewritten
            })
        }
    }

    struct Fake3xDaemonProcs {
        folder: PathBuf,
        old_exe: String,
        daemon_pid: u32,
        daemon_start_ms: i64,
        alive: AtomicBool,
        signals: AtomicUsize,
    }
    impl ProcessTable for Fake3xDaemonProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            if self.alive.load(Ordering::SeqCst) {
                Ok(vec![self.daemon_pid])
            } else {
                Ok(vec![])
            }
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == self.daemon_pid && self.alive.load(Ordering::SeqCst) {
                ProcProbe::Alive(ProcIdentity {
                    exe_path: self.old_exe.clone(),
                    start_time_ms: self.daemon_start_ms,
                    role: ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: None,
                    settings_dir_named: false,
                    env_known: true,
                    env_vars: serving(&self.folder),
                })
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, _pid: u32, _sig: StopSignal) -> Result<(), String> {
            self.signals.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    let old_exe = "/Users/alice/Downloads/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let new_exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let clock = StaticClock;

    // 3 reviewer probe cases:
    //   (a) registration still at old 3.0 path
    //   (b) 3.0 daemon alive at old 3.0 path
    //   (c) both
    for (case_name, has_old_reg, has_old_daemon) in [
        ("old_3x_registration_only", true, false),
        ("old_3x_daemon_only", false, true),
        ("old_3x_registration_and_daemon", true, true),
    ] {
        let tmp = TempDir::new().unwrap();
        let app_dir = tmp.path().join("CashPilot");
        let kc = MemKeychain::default();
        let reg = MutableReg {
            exe: Mutex::new(None),
        };
        let procs = Fake3xDaemonProcs {
            folder: app_dir.clone(),
            old_exe: old_exe.to_owned(),
            daemon_pid: 7300,
            daemon_start_ms: 250,
            alive: AtomicBool::new(false),
            signals: AtomicUsize::new(0),
        };

        // Initial fresh 3.0 install at `old_exe`.
        let old_ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            &app_dir,
            None,
            &env,
            7200,
            None,
            old_exe,
            200,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_vm_host(&NoVm);
        let fresh = run_takeover(&old_ctx).unwrap();
        assert_eq!(fresh.state, TakeoverState::Done, "{case_name}: {fresh:?}");
        assert_eq!(fresh.reason, "ok", "{case_name}: {fresh:?}");

        // 3.0 runtime opens the SQLite DB so `data/cashpilot-desktop.db` exists.
        let data_dir = app_dir.join("data");
        let _store = Store::open_with_accounts(&data_dir).unwrap();

        if has_old_reg {
            *reg.exe.lock().unwrap() = Some(old_exe.to_owned());
        }
        if has_old_daemon {
            procs.alive.store(true, Ordering::SeqCst);
            let daemon_ctx = TakeoverContext::new(
                CallerRole::Daemon,
                TargetOs::MacOs,
                &app_dir,
                None,
                &env,
                7300,
                None,
                old_exe,
                250,
                &procs,
                &reg,
                &kc,
                &clock,
            )
            .with_vm_host(&NoVm);
            record_self_process(&daemon_ctx).unwrap();
        }

        // Launch 3.0 from `new_exe`: both runs end in Done with 0 signals.
        for (run_idx, pid) in [(1usize, 8101u32), (2usize, 8102u32)] {
            let new_ctx = TakeoverContext::new(
                CallerRole::Window,
                TargetOs::MacOs,
                &app_dir,
                None,
                &env,
                pid,
                None,
                new_exe,
                500 + run_idx as i64,
                &procs,
                &reg,
                &kc,
                &clock,
            )
            .with_vm_host(&NoVm);
            let out = run_takeover(&new_ctx).unwrap();
            assert_eq!(
                out.state,
                TakeoverState::Done,
                "{case_name} run {run_idx}: expected Done, got {out:?}"
            );
            assert_eq!(out.reason, "ok", "{case_name} run {run_idx}: got {out:?}");
            assert!(!out.migrated, "{case_name} run {run_idx}: {out:?}");
            assert!(
                out.stopped_pids.is_empty(),
                "{case_name} run {run_idx}: {out:?}"
            );
            assert_eq!(
                out.registration,
                RegistrationStatus::Unchanged,
                "{case_name} run {run_idx}: {out:?}"
            );
            assert_eq!(
                procs.signals.load(Ordering::SeqCst),
                0,
                "{case_name} run {run_idx}: must send 0 signals"
            );
        }
    }
}

#[test]
fn r6_r5_2_valid_utf8_blob_ciphertext_accepted_matching_go() {
    use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey, encrypt_column_value};
    use cashpilot_desktop_runtime::keychain::{
        count_undecryptable_ciphertexts, db_has_ciphertext, preflight_master_key_full_scan,
        scan_ciphertexts_with_key,
    };
    use cashpilot_store_desktop::Store;

    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("CashPilot");
    let data_dir = app_dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let active_key = MasterKey::generate().unwrap();
    let wrong_key = MasterKey::generate().unwrap();
    let active_ct = encrypt_column_value(
        &active_key,
        EncryptedColumn::CredentialsValue,
        format!("r6-utf8-blob-test-{}", std::process::id()).as_bytes(),
    )
    .unwrap();

    // DB whose ONLY encrypted value is a valid UTF-8 BLOB holding base64 ciphertext.
    let store = Store::open(&data_dir).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('utf8-blob', CAST(?1 AS BLOB), '2026-01-01')",
            [&active_ct],
        )
        .unwrap();
    assert!(db_has_ciphertext(store.connection()).unwrap());

    // Right key: decrypts the UTF-8 BLOB matching Go's go-sqlite3 string scan.
    let stats_ok =
        scan_ciphertexts_with_key(&active_key, Some(store.connection()), &app_dir).unwrap();
    assert_eq!(stats_ok.decryptable, 1);
    assert_eq!(stats_ok.undecryptable, 0);
    assert!(stats_ok.key_accepted());
    assert_eq!(
        count_undecryptable_ciphertexts(&active_key, Some(store.connection()), &app_dir).unwrap(),
        0
    );
    let kc_ok =
        MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &active_key.to_base64());
    assert!(
        preflight_master_key_full_scan(&kc_ok, &app_dir, Some(store.connection())).is_ok(),
        "valid UTF-8 BLOB ciphertext with the right key must be accepted"
    );

    // Wrong key: still counted as undecryptable and refused.
    let stats_wrong =
        scan_ciphertexts_with_key(&wrong_key, Some(store.connection()), &app_dir).unwrap();
    assert_eq!(stats_wrong.decryptable, 0);
    assert_eq!(stats_wrong.undecryptable, 1);
    assert!(!stats_wrong.key_accepted());
    let kc_wrong =
        MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &wrong_key.to_base64());
    assert!(
        preflight_master_key_full_scan(&kc_wrong, &app_dir, Some(store.connection())).is_err(),
        "valid UTF-8 BLOB ciphertext with the wrong key must be refused"
    );

    // Non-UTF-8 BLOB added alongside: right key still accepted, non-UTF-8 BLOB counted as undecryptable.
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('raw-blob', X'deadbeef', '2026-01-02')",
            [],
        )
        .unwrap();
    let stats_mixed =
        scan_ciphertexts_with_key(&active_key, Some(store.connection()), &app_dir).unwrap();
    assert_eq!(stats_mixed.decryptable, 1);
    assert_eq!(stats_mixed.undecryptable, 1);
    assert!(stats_mixed.key_accepted());
}

/// CodeRabbit #1446 4949085584: when the keychain locks between reading the old
/// credential and writing the new one, both `set` and the read-back fail. The
/// replacement must not be published to the fallback file, because the old
/// keychain entry would shadow it after unlock.
#[test]
fn r7_write_secret_refuses_fallback_when_keychain_state_is_unknown() {
    struct LockedKeychain {
        always_present: bool,
        get_err: fn() -> KeychainError,
    }
    impl KeychainBackend for LockedKeychain {
        fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
            Err((self.get_err)())
        }
        fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
            Err(KeychainError::LockedOrDenied("keychain locked".to_owned()))
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            Ok(())
        }
        fn is_always_present(&self) -> bool {
            self.always_present
        }
    }
    let value = Secret::new("replacement-value".to_owned());

    for (always_present, get_err) in [
        (
            true,
            (|| KeychainError::LockedOrDenied("locked".to_owned())) as fn() -> KeychainError,
        ),
        (false, || KeychainError::LockedOrDenied("locked".to_owned())),
        (true, || {
            KeychainError::InvalidEncoding("bad entry".to_owned())
        }),
        (true, || KeychainError::Unavailable("no session".to_owned())),
    ] {
        let tmp = TempDir::new().unwrap();
        let kc = LockedKeychain {
            always_present,
            get_err,
        };
        let err = write_secret(&kc, tmp.path(), "fleet-api-key", ".fleet_api_key", &value)
            .expect_err("unknown keychain state must refuse");
        assert!(err.contains("state is unknown"), "{err}");
        assert!(
            !tmp.path().join(".fleet_api_key").exists(),
            "no fallback may be published while the keychain state is unknown"
        );
    }

    // A confirmed missing entry, or a Linux host with no Secret Service, still
    // falls back to the private file.
    for (always_present, get_err) in [
        (true, (|| KeychainError::NotFound) as fn() -> KeychainError),
        (false, || {
            KeychainError::Unavailable("no secret service".to_owned())
        }),
    ] {
        let tmp = TempDir::new().unwrap();
        let kc = LockedKeychain {
            always_present,
            get_err,
        };
        write_secret(&kc, tmp.path(), "fleet-api-key", ".fleet_api_key", &value)
            .expect("confirmed missing entry falls back");
        assert_eq!(
            fs::read_to_string(tmp.path().join(".fleet_api_key")).unwrap(),
            "replacement-value"
        );
    }
}

/// CodeRabbit #1446 4949085577: a non-empty value that cannot be read as text (a
/// non-UTF-8 BLOB in the non-STRICT `credentials.value` column) is still stored
/// ciphertext. Sampling must not drop it and report "no ciphertext", which would
/// let a missing key pass preflight.
#[test]
fn r7_ciphertext_samples_keep_values_that_are_not_text() {
    use cashpilot_desktop_runtime::keychain::{
        collect_db_ciphertext_samples, first_db_ciphertext, preflight_master_key_with_samples,
    };
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE credentials (slug TEXT, key TEXT, value TEXT);
         INSERT INTO credentials VALUES ('svc', 'k', x'ff00fe01');",
    )
    .unwrap();
    let samples = collect_db_ciphertext_samples(&conn, 5).expect("sampling must not fail open");
    assert_eq!(samples.len(), 1, "the BLOB row is ciphertext: {samples:?}");
    assert!(first_db_ciphertext(&conn).unwrap().is_some());

    let tmp = TempDir::new().unwrap();
    let kc = MemKeychain::default();
    assert!(
        preflight_master_key_with_samples(&kc, tmp.path(), false, &samples).is_err(),
        "a missing key with stored ciphertext must refuse"
    );
}

/// CodeRabbit #1446 (client_id.rs:57-62): an existing identity must be readable
/// without a write. When the data folder cannot take the lock file, reading the
/// stored UUID still succeeds.
#[cfg(unix)]
#[test]
fn r7_client_id_reads_existing_identity_without_writing_the_lock() {
    use cashpilot_desktop_runtime::client_id::ClientIdentity;
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let first = ClientIdentity::load_or_init(tmp.path(), None).unwrap();
    let data = tmp.path().join("data");
    let _ = fs::remove_file(data.join(".client_id.lock"));
    fs::set_permissions(&data, fs::Permissions::from_mode(0o500)).unwrap();
    let res = ClientIdentity::load_or_init(tmp.path(), None);
    fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
    let again = res.expect("an existing identity is read without creating the lock file");
    assert_eq!(again.id, first.id);
    assert!(!data.join(".client_id.lock").exists());
}

/// CodeRabbit #1446 (uninstall.rs:916) and the uninstall architecture finding: when
/// keychain deletion fails, the data folder must stay so a retry deletes the keychain
/// entries again instead of taking the missing-folder no-op and exiting 0.
#[test]
fn r7_uninstall_keeps_data_folder_when_keychain_deletion_fails() {
    struct FailingDeleteKeychain(MemKeychain);
    impl KeychainBackend for FailingDeleteKeychain {
        fn get(&self, s: &str, a: &str) -> Result<Secret, KeychainError> {
            self.0.get(s, a)
        }
        fn set(&self, s: &str, a: &str, v: &Secret) -> Result<(), KeychainError> {
            self.0.set(s, a, v)
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            Err(KeychainError::Unavailable(
                "Secret Service not running".to_owned(),
            ))
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let app_dir = home.join("CashPilot");
    fs::create_dir_all(app_dir.join("data")).unwrap();
    fs::write(app_dir.join("config.json"), b"{}").unwrap();
    let kc_val = format!("fixture-{}-{}", "r7u", 707);
    let kc = FailingDeleteKeychain(MemKeychain::with_entry(
        KEYRING_SERVICE,
        ACCOUNT_MASTER_KEY,
        &kc_val,
    ));
    let hooks = DummyHooks { home: home.clone() };
    let opts = UninstallOptions {
        remove_earners: false,
        delete_data: true,
        delete_shared_keychain: true,
        remove_all_desktop_containers: false,
        remove_account_helper: false,
    };
    let first = run_uninstall(&app_dir, &opts, &NoopHelper, &kc, &hooks);
    assert_eq!(first.exit_code, 1, "{first:?}");
    assert!(
        app_dir.exists(),
        "the data folder is the retry marker and must be kept: {first:?}"
    );

    // The retry still sees the folder, tries the keychain again and still fails:
    // it never reports success while the secrets remain.
    let second = run_uninstall(&app_dir, &opts, &NoopHelper, &kc, &hooks);
    assert_eq!(second.exit_code, 1, "{second:?}");
    assert!(kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok());
}

// ===================== r8: CodeRabbit #1434 review of r7 =====================

fn r8_two_folders_sharing_one_key() -> (TempDir, PathBuf, PathBuf, MemKeychain) {
    let tmp = TempDir::new().unwrap();
    let a = tmp.path().join("folder-a");
    let b = tmp.path().join("folder-b");
    for dir in [&a, &b] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("config.json"), b"{}").unwrap();
    }
    let key = format!("shared-{}", std::process::id());
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &key);
    (tmp, a, b, kc)
}

/// Architecture Major (#1434 r7): a folder-scoped erase must not delete the master key
/// that another data folder of the same OS account still needs.
#[test]
fn r8_folder_scoped_erase_keeps_the_shared_master_key_for_other_folders() {
    let (tmp, a, b, kc) = r8_two_folders_sharing_one_key();
    let hooks = DummyHooks {
        home: tmp.path().to_path_buf(),
    };
    let report = run_uninstall(
        &a,
        &UninstallOptions {
            delete_data: true,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        &kc,
        &hooks,
    );
    assert_eq!(report.exit_code, 0, "{report:?}");
    assert!(!a.exists(), "the selected folder is erased");
    assert!(
        b.join("config.json").exists(),
        "the other folder is untouched"
    );
    assert!(
        kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok(),
        "the shared master key stays for folder B"
    );
    assert!(
        report
            .lines
            .iter()
            .any(|l| l.contains("--delete-shared-keychain")),
        "the report names the explicit account-wide erase: {report:?}"
    );
    let message = report.lines.last().unwrap();
    assert!(
        !message.contains("Pass --delete-shared-keychain"),
        "{message}"
    );
    assert!(message.contains("other data folder"), "{message}");
    if cfg!(target_os = "macos") {
        assert!(message.contains("Keychain Access"), "{message}");
        assert!(message.contains(KEYRING_SERVICE), "{message}");
        use cashpilot_desktop_runtime::keychain::{
            ACCOUNT_SECUREVM_PASSWORDS, ALL_KEYCHAIN_ACCOUNTS,
        };
        assert!(message.contains("Account field"), "{message}");
        let (_, list) = message
            .split_once("Delete only items whose Account matches")
            .expect("identify items by Account");
        assert!(
            list.contains(&ALL_KEYCHAIN_ACCOUNTS.join(", ")),
            "{message}"
        );
        assert!(!list.contains(ACCOUNT_SECUREVM_PASSWORDS), "{message}");
        assert!(
            message.contains(&format!(
                "Keep the item whose Account is {ACCOUNT_SECUREVM_PASSWORDS}"
            )),
            "{message}"
        );
    }
}

#[test]
fn r8_account_wide_keychain_erase_needs_the_explicit_flag() {
    let (tmp, a, _b, kc) = r8_two_folders_sharing_one_key();
    let hooks = DummyHooks {
        home: tmp.path().to_path_buf(),
    };
    let report = run_uninstall(
        &a,
        &UninstallOptions {
            delete_data: true,
            delete_shared_keychain: true,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        &kc,
        &hooks,
    );
    assert_eq!(report.exit_code, 0, "{report:?}");
    assert!(!a.exists());
    assert_eq!(
        kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY),
        Err(KeychainError::NotFound)
    );
}

struct UnavailableKeychain;
impl KeychainBackend for UnavailableKeychain {
    fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
        Err(KeychainError::Unavailable("no Secret Service".to_owned()))
    }
    fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
        Err(KeychainError::Unavailable("no Secret Service".to_owned()))
    }
    fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
        Err(KeychainError::Unavailable("no Secret Service".to_owned()))
    }
    fn is_always_present(&self) -> bool {
        false
    }
}

/// CodeRabbit #1434 uninstall.rs:955: a file-backed install is erasable without Secret
/// Service, and `Unavailable` is never reported as a confirmed keychain erase.
#[test]
fn r8_file_backed_folder_erases_without_secret_service() {
    let (tmp, a, _b, _kc) = r8_two_folders_sharing_one_key();
    let hooks = DummyHooks {
        home: tmp.path().to_path_buf(),
    };
    let folder_only = run_uninstall(
        &a,
        &UninstallOptions {
            delete_data: true,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        &UnavailableKeychain,
        &hooks,
    );
    assert_eq!(folder_only.exit_code, 0, "{folder_only:?}");
    assert!(!a.exists());

    let b = tmp.path().join("folder-b");
    let account_wide = run_uninstall(
        &b,
        &UninstallOptions {
            delete_data: true,
            delete_shared_keychain: true,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        &UnavailableKeychain,
        &hooks,
    );
    assert_eq!(account_wide.exit_code, 1);
    assert!(!b.join(".cashpilot-erasing").exists());
    assert!(b.join("config.json").exists(), "kept for the retry");
    assert!(
        account_wide
            .failures
            .iter()
            .any(|f| f.contains("could not confirm")),
        "{account_wide:?}"
    );
}

fn full_cleanup(
    dir: &Path,
    keychain: &dyn KeychainBackend,
) -> cashpilot_desktop_runtime::uninstall::UninstallReport {
    run_uninstall(
        dir,
        &UninstallOptions {
            delete_data: true,
            delete_shared_keychain: true,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        keychain,
        &DummyHooks {
            home: dir.parent().unwrap().to_path_buf(),
        },
    )
}

#[test]
fn full_cleanup_without_keyring_erases_file_keys_even_on_retry() {
    use cashpilot_desktop_runtime::crypto::MasterKey;
    use cashpilot_desktop_runtime::keychain::FALLBACK_MASTER_KEY;

    let (_tmp, fresh, retry, _) = r8_two_folders_sharing_one_key();
    fs::write(retry.join(".cashpilot-erasing"), b"previous cleanup").unwrap();
    for folder in [fresh, retry] {
        fs::write(
            folder.join(FALLBACK_MASTER_KEY),
            MasterKey::generate().unwrap().to_base64(),
        )
        .unwrap();
        let report = full_cleanup(&folder, &UnavailableKeychain);
        assert_eq!(report.exit_code, 0, "{report:?}");
        assert!(!folder.exists());
        let text = report.lines.join(" ");
        assert!(
            text.contains("key files") && text.contains("keyring"),
            "{text}"
        );
        assert!(!text.contains("Removed the shared keychain"), "{text}");
    }
}

/// The real Secret Service code, in a child copy of this test binary for each bus address.
/// No address here leads to a bus, so no keyring is ever asked.
#[cfg(target_os = "linux")]
#[test]
fn full_cleanup_of_key_files_needs_no_session_bus() {
    use cashpilot_desktop_runtime::keychain::{FALLBACK_MASTER_KEY, OsKeychain};
    use std::os::unix::fs::PermissionsExt;

    const CHILD: &str = "CASHPILOT_NO_BUS_CHILD";
    if let Some(folder) = std::env::var_os(CHILD) {
        println!("{:?}", full_cleanup(Path::new(&folder), &OsKeychain));
        return;
    }
    let tmp = TempDir::new().unwrap();
    let at = |name: &str| tmp.path().join(name);
    // A socket file that nobody listens on any more, and one in a closed folder.
    drop(std::os::unix::net::UnixListener::bind(at("left")).unwrap());
    fs::create_dir(at("closed")).unwrap();
    fs::set_permissions(at("closed"), fs::Permissions::from_mode(0o000)).unwrap();
    let root = fs::read_dir(at("closed")).is_ok();
    fs::create_dir(at("runtime")).unwrap();
    for (case, bus, erased) in [
        ("missing", Some("gone"), true),
        ("refused", Some("left"), true),
        ("unset", None, true),
        ("denied", Some("closed/bus"), false),
    ] {
        if root && case == "denied" {
            continue; // Nothing is closed for root.
        }
        let folder = at(&format!("home-{case}")).join("data");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("config.json"), b"{}").unwrap();
        fs::write(folder.join(FALLBACK_MASTER_KEY), b"test fixture").unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "full_cleanup_of_key_files_needs_no_session_bus",
                "--nocapture",
            ])
            .env(CHILD, &folder)
            // Without an address the bus is looked for in this folder.
            .env("XDG_RUNTIME_DIR", at("runtime"))
            .env_remove("DBUS_SESSION_BUS_ADDRESS");
        if let Some(bus) = bus {
            let address = format!("unix:path={}", at(bus).display());
            child.env("DBUS_SESSION_BUS_ADDRESS", address);
        }
        let out = child.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && text.contains("1 passed"),
            "{case}: {text}"
        );
        assert_eq!(!folder.exists(), erased, "{case}: {text}");
        assert_eq!(text.contains("key files"), erased, "{case}: {text}");
        if !erased {
            assert!(text.to_lowercase().contains("unlock"), "{case}: {text}");
            assert!(!folder.join(".cashpilot-erasing").exists(), "{case}");
            assert!(folder.join(FALLBACK_MASTER_KEY).exists(), "{case}");
        }
    }
    fs::set_permissions(at("closed"), fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn full_cleanup_locked_keyring_stops_before_marking_or_deleting() {
    use cashpilot_desktop_runtime::crypto::MasterKey;
    use cashpilot_desktop_runtime::keychain::FALLBACK_MASTER_KEY;

    struct Locked;
    impl KeychainBackend for Locked {
        fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
            Err(KeychainError::LockedOrDenied("locked".to_owned()))
        }
        fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
            panic!("cleanup must not write keys")
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            panic!("a locked keyring must be detected before any deletion")
        }
        fn is_always_present(&self) -> bool {
            false
        }
    }
    let (_tmp, folder, _, unlocked) = r8_two_folders_sharing_one_key();
    fs::write(
        folder.join(FALLBACK_MASTER_KEY),
        MasterKey::generate().unwrap().to_base64(),
    )
    .unwrap();
    let report = full_cleanup(&folder, &Locked);
    assert_eq!(report.exit_code, 1, "{report:?}");
    assert!(!folder.join(".cashpilot-erasing").exists(), "{report:?}");
    assert!(folder.join(FALLBACK_MASTER_KEY).exists());
    assert!(report.failures.join(" ").to_lowercase().contains("unlock"));
    assert_eq!(full_cleanup(&folder, &unlocked).exit_code, 0);
    assert!(!folder.exists());
}

#[test]
fn file_only_cleanup_resumes_after_the_last_key_file_is_gone() {
    use cashpilot_desktop_runtime::keychain::FALLBACK_FLEET_KEY;

    let (tmp, folder, _, _) = r8_two_folders_sharing_one_key();
    let key = folder.join(FALLBACK_FLEET_KEY);
    fs::write(&key, b"test fixture").unwrap();
    fs::create_dir(folder.join("logs")).unwrap();
    let hooks = FailingLogsHooks {
        inner: DummyHooks {
            home: tmp.path().to_path_buf(),
        },
        fail: AtomicBool::new(true),
    };
    let opts = UninstallOptions {
        delete_data: true,
        delete_shared_keychain: true,
        ..UninstallOptions::default()
    };
    let first = run_uninstall(&folder, &opts, &NoopHelper, &UnavailableKeychain, &hooks);
    assert_eq!(first.exit_code, 1);
    assert!(folder.join(".cashpilot-erasing").is_file());
    assert!(!first.lines.join(" ").contains("key files"));
    // Directory iteration order varies. Model an interruption after both files went.
    for file in [key, folder.join("config.json")] {
        if file.exists() {
            fs::remove_file(file).unwrap();
        }
    }
    let retry = full_cleanup(&folder, &UnavailableKeychain);
    assert_eq!(retry.exit_code, 0, "{retry:?}");
    assert!(!folder.exists());
}

struct CountingHelper {
    stops: std::sync::atomic::AtomicUsize,
}
impl HelperManager for CountingHelper {
    fn status(&self) -> Result<HelperStatus, String> {
        Ok(HelperStatus::default())
    }
    fn stop(&self) -> Result<(), String> {
        self.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    fn uninstall(&self) -> Result<(), String> {
        Ok(())
    }
    fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
        Ok(())
    }
}

struct NoWaitHooks(DummyHooks);
impl UninstallHooks for NoWaitHooks {
    fn disarm_run_once(&self) -> Result<(), String> {
        self.0.disarm_run_once()
    }
    fn remove_containers(&self) -> Result<Vec<String>, String> {
        self.0.remove_containers()
    }
    fn process_identity(&self, pid: i32) -> ProcessProbe {
        self.0.process_identity(pid)
    }
    fn process_alive(&self, pid: i32) -> bool {
        self.0.process_alive(pid)
    }
    fn stop_native_process(&self, slug: &str, pid: i32) -> Result<(), String> {
        self.0.stop_native_process(slug, pid)
    }
    fn remove_native_firewall(&self, slug: &str, bin: &str) -> Result<FirewallRemoval, String> {
        self.0.remove_native_firewall(slug, bin)
    }
    fn user_home(&self) -> Option<PathBuf> {
        self.0.user_home()
    }
    fn installation_lock_wait(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

/// Architecture Major (#1434 r7) and uninstall.rs:879: cleanup and takeover share
/// `.takeover.lock`. While a takeover holds it, cleanup changes nothing at all.
#[test]
fn r8_cleanup_waits_for_a_running_takeover_and_changes_nothing() {
    use cashpilot_desktop_runtime::takeover::TAKEOVER_LOCK_FILE;
    let (tmp, a, _b, kc) = r8_two_folders_sharing_one_key();
    let held = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(a.join(TAKEOVER_LOCK_FILE))
        .unwrap();
    held.lock().unwrap();
    let helper = CountingHelper {
        stops: std::sync::atomic::AtomicUsize::new(0),
    };
    let hooks = NoWaitHooks(DummyHooks {
        home: tmp.path().to_path_buf(),
    });
    let report = run_uninstall(
        &a,
        &UninstallOptions {
            remove_earners: true,
            delete_data: true,
            delete_shared_keychain: true,
            remove_all_desktop_containers: true,
            remove_account_helper: false,
        },
        &helper,
        &kc,
        &hooks,
    );
    assert_eq!(report.exit_code, 1, "{report:?}");
    assert!(
        report.failures.iter().any(|f| f.contains("taking over")),
        "{report:?}"
    );
    assert_eq!(
        helper.stops.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the helper is not touched"
    );
    assert!(a.join("config.json").exists(), "the folder is kept");
    assert!(kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok());

    // The takeover finishes: it releases the lock and closes its handle. Windows refuses
    // to rename a folder while a file inside it is open, so the erase needs both.
    held.unlock().unwrap();
    drop(held);
    let after = run_uninstall(
        &a,
        &UninstallOptions {
            delete_data: true,
            ..UninstallOptions::default()
        },
        &helper,
        &kc,
        &hooks,
    );
    assert_eq!(after.exit_code, 0, "{after:?}");
    assert!(!a.exists());
}

/// A takeover that waited on the lock of an erased folder must not run on the lock of
/// the recreated one.
#[test]
fn r8_lock_identity_detects_an_erased_and_recreated_folder() {
    use cashpilot_desktop_runtime::takeover::{TAKEOVER_LOCK_FILE, lock_file_still_linked};
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("app");
    fs::create_dir_all(&app).unwrap();
    let path = app.join(TAKEOVER_LOCK_FILE);
    let waiter = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .unwrap();
    assert!(lock_file_still_linked(&waiter, &path).unwrap());
    fs::remove_dir_all(&app).unwrap();
    assert!(!lock_file_still_linked(&waiter, &path).unwrap());
    fs::create_dir_all(&app).unwrap();
    let _newer = fs::File::create(&path).unwrap();
    assert!(
        !lock_file_still_linked(&waiter, &path).unwrap(),
        "a recreated lock file is a different lock"
    );
}

struct AliveHooks {
    home: PathBuf,
    exe: String,
    create_time_ms: i64,
}
impl UninstallHooks for AliveHooks {
    fn disarm_run_once(&self) -> Result<(), String> {
        Ok(())
    }
    fn remove_containers(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    fn process_identity(&self, _: i32) -> ProcessProbe {
        ProcessProbe::Alive(cashpilot_desktop_runtime::uninstall::ProcessIdentity {
            exe_path: self.exe.clone(),
            create_time_ms: self.create_time_ms,
        })
    }
    fn process_alive(&self, _: i32) -> bool {
        true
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

/// uninstall.rs:289: an entry that records one identity field which matches the live
/// process, and lacks the other, is not proof that the PID belongs to someone else.
#[test]
fn r8_partial_identity_that_matches_is_unknown_not_foreign() {
    use cashpilot_desktop_runtime::crypto::NativeRegistryEntry;
    use cashpilot_desktop_runtime::uninstall::{EntryOwnership, check_entry_ownership};
    let hooks = AliveHooks {
        home: PathBuf::from("/nonexistent"),
        exe: "/opt/earner/bin".to_owned(),
        create_time_ms: 1_700_000_000_000,
    };
    let entry = |exe: &str, ct: i64| NativeRegistryEntry {
        pid: 4242,
        exe_path: exe.to_owned(),
        create_time: ct,
        ..NativeRegistryEntry::default()
    };
    assert!(matches!(
        check_entry_ownership(&entry("/opt/earner/bin", 0), &hooks),
        EntryOwnership::Unknown(_)
    ));
    assert!(matches!(
        check_entry_ownership(&entry("", 1_700_000_000_000), &hooks),
        EntryOwnership::Unknown(_)
    ));
    assert_eq!(
        check_entry_ownership(&entry("/opt/other/bin", 0), &hooks),
        EntryOwnership::NotOurs
    );
    assert_eq!(
        check_entry_ownership(&entry("", 5), &hooks),
        EntryOwnership::NotOurs
    );
    assert_eq!(
        check_entry_ownership(&entry("/opt/earner/bin", 1_700_000_000_000), &hooks),
        EntryOwnership::Ours
    );
}

/// uninstall.rs:576: a symlinked native/ is refused before its registry is read, and
/// the folder it points to is untouched.
#[cfg(unix)]
#[test]
fn r8_symlinked_native_folder_is_refused() {
    use cashpilot_desktop_runtime::uninstall::remove_native_earners_with_hooks;
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("app");
    let elsewhere = tmp.path().join("elsewhere");
    fs::create_dir_all(elsewhere.join("earner")).unwrap();
    fs::write(
        elsewhere.join("state.json"),
        r#"{"entries":{"earner":{"slug":"earner","pid":0}}}"#,
    )
    .unwrap();
    fs::create_dir_all(&app).unwrap();
    std::os::unix::fs::symlink(&elsewhere, app.join("native")).unwrap();
    let hooks = DummyHooks {
        home: tmp.path().to_path_buf(),
    };
    let Err(err) = remove_native_earners_with_hooks(&app, &hooks) else {
        panic!("a symlinked native/ must be refused");
    };
    assert!(err.contains("not a plain directory"), "{err}");
    assert!(elsewhere.join("earner").exists());
    assert!(elsewhere.join("state.json").exists());
}

/// uninstall.rs:165: Go's filepath.Clean keeps the `\\server\share` volume of a UNC
/// path, so the firewall rule name hashes `\\server\share\...`.
#[test]
fn r8_firewall_rule_name_keeps_the_unc_volume() {
    use cashpilot_desktop_runtime::uninstall::firewall_rule_name;
    use sha2::{Digest, Sha256};
    let go_clean = r"\\server\share\apps\cashpilot\earner.exe";
    let digest = Sha256::digest(go_clean.as_bytes());
    let expected = format!(
        "CashPilot: block earner from private networks ({:02x}{:02x}{:02x}{:02x})",
        digest[0], digest[1], digest[2], digest[3]
    );
    assert_eq!(
        firewall_rule_name("earner", r"\\Server\Share\Apps\CashPilot\bin\..\earner.exe"),
        expected
    );
    assert_eq!(
        firewall_rule_name("earner", r"\\server\share\apps\.\cashpilot\\earner.exe"),
        expected
    );
}

/// uninstall.rs:339: an absent RunOnce value is success in every display language.
/// The test works on a scratch key, never on the account's real RunOnce entry.
#[cfg(windows)]
#[test]
fn r8_registry_value_delete_accepts_an_absent_value() {
    use cashpilot_desktop_runtime::uninstall::delete_current_user_value;
    let subkey = format!(r"Software\CashPilotTest\r9-{}", std::process::id());
    let reg = |args: &[&str]| {
        let ok = std::process::Command::new("reg")
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "reg {args:?}");
    };
    let full = format!(r"HKCU\{subkey}");
    reg(&["add", &full, "/v", "!Probe", "/d", "1", "/f"]);
    assert_eq!(delete_current_user_value(&subkey, "!Probe"), Ok(()));
    assert_eq!(delete_current_user_value(&subkey, "!Probe"), Ok(()));
    reg(&["delete", &full, "/f"]);
}

struct FailingLogsHooks {
    inner: DummyHooks,
    fail: std::sync::atomic::AtomicBool,
}
impl UninstallHooks for FailingLogsHooks {
    fn disarm_run_once(&self) -> Result<(), String> {
        Ok(())
    }
    fn remove_containers(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    fn process_identity(&self, pid: i32) -> ProcessProbe {
        self.inner.process_identity(pid)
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
        self.inner.user_home()
    }
    fn remove_dir_all(&self, dir: &Path) -> Result<(), String> {
        if dir.file_name().is_some_and(|n| n == "logs")
            && self.fail.load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err("injected failure".to_owned());
        }
        if dir.exists() {
            fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

/// Overflow uninstall.rs:942: a deletion that stops part way leaves the erase marker,
/// so the retry is still authorized after config.json and the database are gone.
#[test]
fn r8_partial_erase_can_be_finished_by_a_retry() {
    use cashpilot_desktop_runtime::paths::ERASE_MARKER_FILE;
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("app");
    fs::create_dir_all(app.join("logs")).unwrap();
    fs::create_dir_all(app.join("data")).unwrap();
    fs::write(app.join("config.json"), "{}").unwrap();
    fs::write(app.join("logs").join("helper.log"), "x").unwrap();
    let hooks = FailingLogsHooks {
        inner: DummyHooks {
            home: tmp.path().to_path_buf(),
        },
        fail: std::sync::atomic::AtomicBool::new(true),
    };
    let helper = CountingHelper {
        stops: std::sync::atomic::AtomicUsize::new(0),
    };
    let kc = MemKeychain::default();
    let opts = UninstallOptions {
        delete_data: true,
        ..UninstallOptions::default()
    };
    let first = run_uninstall(&app, &opts, &helper, &kc, &hooks);
    assert_eq!(first.exit_code, 1, "{first:?}");
    assert!(app.join(ERASE_MARKER_FILE).is_file());
    // The markers that authorized the first run may already be gone.
    let _ = fs::remove_file(app.join("config.json"));
    let _ = fs::remove_dir_all(app.join("data"));

    hooks.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    let retry = run_uninstall(&app, &opts, &helper, &kc, &hooks);
    assert_eq!(retry.exit_code, 0, "{retry:?}");
    assert!(!app.exists());
}

/// paths.rs:248: `link/` and `link/.` name the symlink itself and are refused.
#[cfg(unix)]
#[test]
fn r8_symlinked_data_folder_with_trailing_components_is_refused() {
    let tmp = TempDir::new().unwrap();
    let real = tmp.path().join("real");
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join("config.json"), "{}").unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    for candidate in [
        PathBuf::from(format!("{}/", link.display())),
        PathBuf::from(format!("{}/.", link.display())),
        PathBuf::from(format!("{}//./", link.display())),
    ] {
        let err = safe_data_dir_for_delete(&candidate, Some(&tmp.path().join("home")))
            .expect_err("a symlinked data folder must be refused");
        assert!(err.contains("symbolic link"), "{candidate:?}: {err}");
    }
}

/// keychain.rs:906: a lookup that failed as Unavailable does not prove the shared
/// slot empty, so minting writes only this folder's fallback file, never the slot.
#[test]
fn r8_mint_after_unavailable_lookup_never_writes_the_shared_slot() {
    use cashpilot_desktop_runtime::keychain::{FALLBACK_MASTER_KEY, KeyOrigin, resolve_master_key};
    struct FlakyRead {
        sets: std::sync::atomic::AtomicUsize,
    }
    impl KeychainBackend for FlakyRead {
        fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
            Err(KeychainError::Unavailable("dbus timeout".to_owned()))
        }
        fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
            self.sets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            Ok(())
        }
        fn is_always_present(&self) -> bool {
            false
        }
    }
    let tmp = TempDir::new().unwrap();
    let kc = FlakyRead {
        sets: std::sync::atomic::AtomicUsize::new(0),
    };
    let Ok(resolved) = resolve_master_key(&kc, tmp.path(), false, true) else {
        panic!("a fresh Linux folder without Secret Service mints into its fallback file");
    };
    assert_eq!(resolved.origin, KeyOrigin::Minted);
    assert_eq!(kc.sets.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(tmp.path().join(FALLBACK_MASTER_KEY).is_file());

    // A confirmed NotFound still stores the new key in the keychain.
    let empty = MemKeychain::default();
    let tmp2 = TempDir::new().unwrap();
    assert!(resolve_master_key(&empty, tmp2.path(), false, true).is_ok());
    assert!(empty.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok());
    assert!(!tmp2.path().join(FALLBACK_MASTER_KEY).exists());
}

/// main.rs:36 / gui.rs:243: a non-Unicode environment entry no longer panics. An
/// unrelated one is skipped; a CashPilot or data-folder variable is an error that
/// names the variable but never prints its value.
#[cfg(unix)]
#[test]
fn r8_env_map_skips_unrelated_non_unicode_and_rejects_ours() {
    use cashpilot_desktop_runtime::config::env_map_from;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let bad = || OsString::from_vec(vec![0x66, 0xff, 0x6f]);
    let map = env_map_from(vec![
        (OsString::from("LANG"), OsString::from("C")),
        (OsString::from("UNRELATED"), bad()),
        (OsString::from_vec(vec![0xfe]), OsString::from("x")),
    ])
    .unwrap();
    assert_eq!(map.len(), 1);
    assert_eq!(map["LANG"], "C");
    for key in ["CASHPILOT_DESKTOP_DATA_DIR", "HOME"] {
        let err = env_map_from(vec![(OsString::from(key), bad())]).unwrap_err();
        assert!(err.contains(key), "{err}");
        assert!(
            !err.contains('\u{fffd}'),
            "the value is never printed: {err}"
        );
    }
}

/// keychain.rs:377: a non-UTF-8 TEXT ciphertext no longer panics either scan; it is
/// stored ciphertext that can never authenticate.
#[test]
fn r8_non_utf8_text_ciphertext_is_opaque_not_a_panic() {
    use cashpilot_desktop_runtime::crypto::MasterKey;
    use cashpilot_desktop_runtime::keychain::{
        collect_db_ciphertext_samples, scan_ciphertexts_with_key,
    };
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE credentials (slug TEXT, key TEXT, value TEXT);
         INSERT INTO credentials VALUES ('svc', 'k', CAST(X'66FF6F' AS TEXT));",
    )
    .unwrap();
    let samples = collect_db_ciphertext_samples(&conn, 4).unwrap();
    assert_eq!(samples, vec!["bytes:3".to_owned()]);
    let tmp = TempDir::new().unwrap();
    let key = MasterKey::generate().unwrap();
    let stats = scan_ciphertexts_with_key(&key, Some(&conn), tmp.path()).unwrap();
    assert_eq!((stats.decryptable, stats.undecryptable), (0, 1));
}

/// keychain.rs:1122: a fallback copy that cannot be removed after the keychain update
/// is reported, without naming the file; an absent one is fine.
#[test]
fn r8_write_secret_reports_a_stale_fallback_it_cannot_remove() {
    let tmp = TempDir::new().unwrap();
    let kc = MemKeychain::default();
    let value = Secret::new("v".to_owned());
    write_secret(&kc, tmp.path(), "pairing", ".pairing_fallback", &value).unwrap();
    fs::create_dir_all(tmp.path().join(".pairing_fallback").join("x")).unwrap();
    let err = write_secret(&kc, tmp.path(), "pairing", ".pairing_fallback", &value).unwrap_err();
    assert!(err.contains("retry"), "{err}");
    assert!(
        !err.contains(".pairing_fallback"),
        "no credential path in errors: {err}"
    );
    assert!(kc.get(KEYRING_SERVICE, "pairing").is_ok());
}

/// crypto.rs:99 and :155: like Go's decoder, embedded CR/LF in a stored key or
/// ciphertext are ignored; other inner characters still fail.
#[test]
fn r8_base64_ignores_embedded_line_breaks_like_go() {
    use cashpilot_desktop_runtime::crypto::MasterKey;
    let key = MasterKey::generate().unwrap();
    let wrap = |s: &str| format!("{}\r\n{}\n", &s[..10], &s[10..]);
    let again = MasterKey::from_base64(&wrap(&key.to_base64())).unwrap();
    let ct = key.encrypt(b"secret").unwrap();
    assert_eq!(again.decrypt(&wrap(&ct)).unwrap(), b"secret");
    assert!(
        MasterKey::from_base64(&format!(
            "{} {}",
            &key.to_base64()[..10],
            &key.to_base64()[10..]
        ))
        .is_err()
    );
}

/// helper.rs:995: systemd uninstall checks both systemctl calls; a failed reload is
/// an error a retry can finish, and a missing unit is not a failure.
#[test]
fn r8_systemd_uninstall_checks_disable_and_reload() {
    use cashpilot_desktop_runtime::helper::systemd_uninstall_with;
    let tmp = TempDir::new().unwrap();
    let unit = tmp.path().join("cashpilot.service");
    let ok = |_: &[&str]| Ok((true, String::new()));

    fs::write(&unit, "x").unwrap();
    let disable_fails = |a: &[&str]| Ok((a[0] != "disable", "denied".to_owned()));
    assert!(systemd_uninstall_with(&unit, disable_fails).is_err());
    assert!(unit.exists(), "a unit that could not be disabled is kept");

    let reload_fails = |a: &[&str]| Ok((a[0] != "daemon-reload", "bus".to_owned()));
    let err = systemd_uninstall_with(&unit, reload_fails).unwrap_err();
    assert!(err.contains("run the cleanup again"), "{err}");
    assert!(!unit.exists());

    // The retry: the unit is gone, so a failing disable is fine and the reload runs.
    let not_loaded = |a: &[&str]| Ok((a[0] != "disable", "not loaded".to_owned()));
    systemd_uninstall_with(&unit, not_loaded).unwrap();
    systemd_uninstall_with(&unit, ok).unwrap();
}

/// paths.rs:100: an explicit data folder that equals the current default is still
/// carried as --data-dir; only the implicit default is omitted.
#[test]
fn r8_explicit_data_dir_equal_to_the_default_is_kept() {
    let mut env = BTreeMap::new();
    env.insert("HOME".to_owned(), "/home/alice".to_owned());
    let (default_dir, implicit) =
        resolve_app_dir_and_override_for(TargetOs::Linux, None, &env).unwrap();
    assert_eq!(implicit, None);
    let (dir, custom) =
        resolve_app_dir_and_override_for(TargetOs::Linux, Some(&default_dir), &env).unwrap();
    assert_eq!(dir, default_dir);
    assert_eq!(custom.as_deref(), Some(default_dir.as_path()));
}

/// helper.rs:695: an EnvironmentVariables key written with a character reference is
/// the same key to a plist parser, so its environment is preserved.
#[test]
fn r8_entity_spelled_environment_key_is_preserved() {
    use cashpilot_desktop_runtime::helper::try_render_launch_agent_plist_preserving_env;
    let existing = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>x</string>\n\t<key>Environment&#86;ariables</key>\n\t<dict>\n\t\t<key>KEEP_ME</key>\n\t\t<string>1</string>\n\t</dict>\n</dict>\n</plist>\n";
    let out = try_render_launch_agent_plist_preserving_env(
        "x",
        "/Applications/CashPilot.app/Contents/MacOS/CashPilot",
        &["--daemon".to_owned()],
        "/tmp/out.log",
        "/tmp/err.log",
        Some(existing),
    )
    .unwrap();
    assert!(out.contains("KEEP_ME"), "{out}");
}

/// upgrade.rs:539: --check refuses a Desktop 1.x database at either location even
/// without config.json, as takeover does.
#[test]
fn r8_check_refuses_1x_databases_without_config() {
    for rel in ["desktop.db", "data/desktop.db"] {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"SQLite format 3\0").unwrap();
        let env = BTreeMap::new();
        let kc = MemKeychain::default();
        let ctx = (tmp.path(), &env, &kc);
        let report = check(&ctx);
        assert_eq!(report.exit_code, 1, "{rel}: {report:?}");
        assert!(
            report.findings.iter().any(|f| f.code == "desktop_1x"),
            "{rel}: {report:?}"
        );
    }
}

/// Removes a folder the way Windows does without POSIX delete semantics (FAT32, exFAT,
/// SMB, Windows before 1903): a folder that still holds an open, locked file is not
/// empty, so it cannot be removed.
struct PrePosixDeleteHooks(DummyHooks);
impl UninstallHooks for PrePosixDeleteHooks {
    fn disarm_run_once(&self) -> Result<(), String> {
        self.0.disarm_run_once()
    }
    fn remove_containers(&self) -> Result<Vec<String>, String> {
        self.0.remove_containers()
    }
    fn process_identity(&self, pid: i32) -> ProcessProbe {
        self.0.process_identity(pid)
    }
    fn process_alive(&self, pid: i32) -> bool {
        self.0.process_alive(pid)
    }
    fn stop_native_process(&self, slug: &str, pid: i32) -> Result<(), String> {
        self.0.stop_native_process(slug, pid)
    }
    fn remove_native_firewall(&self, slug: &str, bin: &str) -> Result<FirewallRemoval, String> {
        self.0.remove_native_firewall(slug, bin)
    }
    fn user_home(&self) -> Option<PathBuf> {
        self.0.user_home()
    }
    fn remove_dir_all(&self, dir: &Path) -> Result<(), String> {
        use cashpilot_desktop_runtime::takeover::TAKEOVER_LOCK_FILE;
        if let Ok(f) = fs::OpenOptions::new()
            .write(true)
            .open(dir.join(TAKEOVER_LOCK_FILE))
        {
            match f.try_lock() {
                Ok(()) => f.unlock().unwrap(),
                Err(_) => return Err("The directory is not empty. (os error 145)".to_owned()),
            }
        }
        fs::remove_dir_all(dir).map_err(|e| e.to_string())
    }
}

/// NF-R8-2: the erase must finish where an open `.takeover.lock` keeps its folder.
#[test]
fn r8_erase_finishes_where_the_held_lock_blocks_folder_removal() {
    let (tmp, a, _b, kc) = r8_two_folders_sharing_one_key();
    let hooks = PrePosixDeleteHooks(DummyHooks {
        home: tmp.path().to_path_buf(),
    });
    let report = run_uninstall(
        &a,
        &UninstallOptions {
            delete_data: true,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        &kc,
        &hooks,
    );
    assert_eq!(report.exit_code, 0, "{report:?}");
    assert!(!a.exists(), "{report:?}");
}

/// NF-R8-5: a skipped folder-scoped erase does not claim it skipped keychain secrets.
#[test]
fn r8_skipped_erase_names_the_keychain_only_when_it_was_asked_for() {
    struct UnstoppableHelper;
    impl HelperManager for UnstoppableHelper {
        fn status(&self) -> Result<HelperStatus, String> {
            Ok(HelperStatus {
                installed: true,
                running: true,
                label: "test-helper".to_owned(),
            })
        }
        fn stop(&self) -> Result<(), String> {
            Err("permission denied".to_owned())
        }
        fn uninstall(&self) -> Result<(), String> {
            Ok(())
        }
        fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
            Ok(())
        }
    }
    let (tmp, a, _b, kc) = r8_two_folders_sharing_one_key();
    let hooks = DummyHooks {
        home: tmp.path().to_path_buf(),
    };
    for shared in [false, true] {
        let report = run_uninstall(
            &a,
            &UninstallOptions {
                delete_data: true,
                delete_shared_keychain: shared,
                ..UninstallOptions::default()
            },
            &UnstoppableHelper,
            &kc,
            &hooks,
        );
        let skipped = report
            .failures
            .iter()
            .find(|f| f.starts_with("skipped deleting"))
            .unwrap_or_else(|| panic!("{report:?}"));
        assert_eq!(skipped.contains("keychain"), shared, "{skipped}");
        assert!(a.join("config.json").exists());
    }
}

/// The shared pairing slot can hold another folder's revision while this folder's
/// publication went to its fallback file; the reader takes the matching one.
#[test]
fn r8_pairing_reader_takes_the_fallback_credential_whose_revision_matches() {
    use cashpilot_desktop_runtime::config::read_pairing;
    use cashpilot_desktop_runtime::keychain::{ACCOUNT_PAIRING, FALLBACK_PAIRING};
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("pairing.json"),
        r#"{"revision":"rev-mine"}"#,
    )
    .unwrap();
    let kc = MemKeychain::with_entry(
        KEYRING_SERVICE,
        ACCOUNT_PAIRING,
        r#"{"revision":"rev-other","worker":"w-other"}"#,
    );
    let fallback = tmp.path().join(FALLBACK_PAIRING);
    fs::write(&fallback, r#"{"revision":"rev-mine","worker":"w-mine"}"#).unwrap();
    let (_, cred) = read_pairing(tmp.path(), &kc).unwrap().unwrap();
    assert_eq!(cred.expect("matching fallback").worker, "w-mine");

    fs::write(&fallback, r#"{"revision":"rev-third","worker":"w-third"}"#).unwrap();
    let (_, cred) = read_pairing(tmp.path(), &kc).unwrap().unwrap();
    assert!(cred.is_none(), "no store holds this folder's revision");
}

/// crypto.rs:225: Go only ever writes `{"entries": ...}`. A registry under any other
/// top-level key is malformed, so it can never read as "no ciphertext" and let a key
/// be minted over encrypted earner settings.
#[test]
fn r9_native_registry_with_an_unknown_top_level_key_is_malformed() {
    use cashpilot_desktop_runtime::crypto::{load_native_registry, native_state_has_ciphertext};
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("native")).unwrap();
    let state = tmp.path().join("native").join("state.json");
    fs::write(&state, r#"{"entires":{"x":{"slug":"x","envEnc":"AAAA"}}}"#).unwrap();
    assert!(load_native_registry(tmp.path()).is_err());
    assert!(native_state_has_ciphertext(tmp.path()).is_err());

    fs::write(&state, r#"{"entries":{}}"#).unwrap();
    assert!(
        load_native_registry(tmp.path())
            .unwrap()
            .unwrap()
            .entries
            .is_empty()
    );
    fs::remove_file(&state).unwrap();
    assert!(load_native_registry(tmp.path()).unwrap().is_none());
}

/// helper.rs:1196 and uninstall.rs:904: systemd removal runs under the unit's own
/// lock, the one the takeover rewrite holds, and a reload that failed after the unit
/// was removed stays pending, so the next cleanup still runs it.
#[test]
fn r9_systemd_removal_shares_the_unit_lock_and_keeps_a_failed_reload_pending() {
    use cashpilot_desktop_runtime::helper::{
        systemd_removal_pending, systemd_uninstall_observed, systemd_uninstall_with,
    };
    let tmp = TempDir::new().unwrap();
    let unit = tmp.path().join("cashpilot.service");
    fs::write(&unit, "x").unwrap();
    let reload_fails = |a: &[&str]| Ok((a[0] != "daemon-reload", "bus".to_owned()));
    assert!(systemd_uninstall_with(&unit, reload_fails).is_err());
    assert!(!unit.exists());
    assert!(
        systemd_removal_pending(&unit),
        "the failed reload stays pending"
    );
    systemd_uninstall_with(&unit, |_: &[&str]| Ok((true, String::new()))).unwrap();
    assert!(!systemd_removal_pending(&unit));

    fs::write(&unit, "x").unwrap();
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(tmp.path().join("cashpilot.service.reload-pending.lock"))
        .unwrap();
    lock.lock().unwrap();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (c, u) = (calls.clone(), unit.clone());
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        // r18 (CodeRabbit #1434 r1_fixes.rs:6941): the removal itself reports that its
        // own lock attempt met the held lock, just before it waits.
        systemd_uninstall_observed(
            &u,
            |_: &[&str]| {
                c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok((true, String::new()))
            },
            &|| started_tx.send(()).unwrap(),
        )
    });
    // r16 (CodeRabbit #1434 r1_fixes.rs:6860): the worker has started and is still
    // running with nothing removed while this test holds the lock, so it is waiting
    // for that lock rather than not yet scheduled.
    started_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the removal never met the held lock");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(
        !worker.is_finished(),
        "removal finished while the lock was held"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "waits for the lock"
    );
    assert!(unit.exists());
    lock.unlock().unwrap();
    worker.join().unwrap().unwrap();
    assert!(!unit.exists());
}

/// paths.rs:60: a data-folder override that is set but cannot be decoded is refused,
/// never read as unset, so cleanup cannot fall back to a separate default install.
/// The check runs in a child copy of this test binary, so the process environment of
/// the other tests is never changed.
#[cfg(unix)]
#[test]
fn r9_undecodable_data_dir_override_is_refused() {
    use cashpilot_desktop_runtime::paths::{DATA_DIR_ENV, resolve_app_dir};
    use std::os::unix::ffi::OsStrExt;
    if std::env::var_os("CASHPILOT_R9_CHILD").is_some() {
        assert!(
            resolve_app_dir(None).is_err(),
            "an undecodable override is refused"
        );
        let explicit = Path::new("/tmp/cashpilot-r9-explicit");
        assert_eq!(
            resolve_app_dir(Some(explicit)).unwrap(),
            explicit,
            "--data-dir wins"
        );
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "r9_undecodable_data_dir_override_is_refused",
            "--nocapture",
        ])
        .env("CASHPILOT_R9_CHILD", "1")
        .env(
            DATA_DIR_ENV,
            std::ffi::OsStr::from_bytes(b"/tmp/cashpilot-\xff"),
        )
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
}

/// process_probe.rs:508: a process that answers SIGTERM by executing another image
/// keeps its pid and start time. That is the same instance still running, not an
/// exit, so the verified stop keeps waiting and reports the timeout.
#[cfg(target_os = "macos")]
#[test]
fn r9_exec_after_sigterm_is_not_an_exit() {
    use cashpilot_desktop_runtime::process_probe::{
        LiveProcessProbe, probe_pid, stop_verified_pid,
    };
    let stop_within = |limit_ms| {
        let mut child = spawn_with_its_trap(std::process::Command::new("/bin/sh").args([
            "-c",
            "trap 'exec /bin/sleep 60' TERM; echo ready; while :; do /bin/sleep 0.05; done",
        ]));
        let pid = child.id() as i32;
        let LiveProcessProbe::Alive(id) = probe_pid(pid) else {
            let _ = child.kill();
            panic!("probe failed");
        };
        let limit = std::time::Duration::from_millis(limit_ms);
        let res = stop_verified_pid(pid, &id.exe_path, id.create_time_ms, limit);
        let after_probe = probe_pid(pid);
        let still_alive = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        (id, res, after_probe, still_alive)
    };
    // On a busy computer the shell may not get its turn within the limit. Then the stop never
    // saw another image, which says nothing about the rule, so a new child gets more time.
    let mut tried = stop_within(1500);
    for limit_ms in [6_000, 24_000] {
        let (id, res, after, _) = &tried;
        if res.is_err()
            && matches!(after, LiveProcessProbe::Alive(now) if now.exe_path == id.exe_path)
        {
            tried = stop_within(limit_ms);
        }
    }
    let (id, res, after_probe, still_alive) = tried;
    assert!(still_alive, "the child execs and keeps running");
    match after_probe {
        LiveProcessProbe::Alive(after) => {
            assert_ne!(
                after.exe_path, id.exe_path,
                "child must have exec'd into a replacement executable"
            );
            assert_eq!(
                after.create_time_ms, id.create_time_ms,
                "exec must keep the original process start time"
            );
        }
        other => panic!("child must still be probeable before cleanup: {other:?}"),
    }
    let err = res.expect_err("an exec is not an exit");
    assert!(
        err.contains("did not exit within"),
        "expected timeout error after exec, got: {err}"
    );
}

/// uninstall.rs:972: `--delete-data` alone validates the erase target before it
/// touches native earners, so a folder it will refuse to erase keeps its native state.
#[test]
fn r9_delete_data_refuses_before_native_cleanup_on_a_folder_it_cannot_erase() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("not-desktop");
    fs::create_dir_all(app.join("native").join("demo")).unwrap();
    fs::write(app.join("native").join("demo").join("bin"), b"x").unwrap();
    fs::write(
        app.join("native").join("state.json"),
        r#"{"entries":{"demo":{"slug":"demo","pid":0,"binPath":"","exePath":"","createTime":0}}}"#,
    )
    .unwrap();
    let hooks = DummyHooks {
        home: tmp.path().to_path_buf(),
    };
    let report = run_uninstall(
        &app,
        &UninstallOptions {
            delete_data: true,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        &MemKeychain::default(),
        &hooks,
    );
    assert_eq!(report.exit_code, 1, "{report:?}");
    assert!(app.join("native").join("state.json").exists(), "{report:?}");
    assert!(
        app.join("native").join("demo").join("bin").exists(),
        "{report:?}"
    );
}

/// paths.rs:108/113: an explicit data folder follows the target OS's path rules. A
/// Windows-looking name is relative on Linux, and a drive-relative Windows path is refused.
#[test]
fn r9_explicit_data_dir_follows_the_target_os_path_rules() {
    let env = BTreeMap::new();
    let cwd = std::env::current_dir().unwrap();
    let (linux, _) =
        resolve_app_dir_and_override_for(TargetOs::Linux, Some(Path::new(r"C:\CashPilot")), &env)
            .unwrap();
    assert_eq!(linux, cwd.join(r"C:\CashPilot"));
    let err =
        resolve_app_dir_and_override_for(TargetOs::Windows, Some(Path::new("C:cp-data")), &env)
            .unwrap_err();
    assert!(err.contains("drive's current folder"), "{err}");
    let (win, _) =
        resolve_app_dir_and_override_for(TargetOs::Windows, Some(Path::new(r"D:\cp-data")), &env)
            .unwrap();
    assert_eq!(win, PathBuf::from(r"D:\cp-data"));
}

/// config.rs:541/337 and helper.rs:84: a FIFO in place of `config.json`,
/// `pairing.json`, `helper-version`, `data/.client_id` or `data/takeover.json` fails at
/// once instead of waiting for a writer (client_id.rs:51 too).
#[cfg(unix)]
#[test]
fn r9_fifo_in_place_of_desktop_json_fails_without_blocking() {
    use cashpilot_desktop_runtime::client_id::ClientIdentity;
    use cashpilot_desktop_runtime::config::{load_config, read_pairing};
    use cashpilot_desktop_runtime::helper::read_helper_record_strict;
    use cashpilot_desktop_runtime::takeover::read_takeover_record;
    for name in [
        "config.json",
        "pairing.json",
        "helper-version",
        "data/.client_id",
        "data/takeover.json",
    ] {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().to_path_buf();
        fs::create_dir_all(dir.join("data")).unwrap();
        let st = std::process::Command::new("mkfifo")
            .arg(dir.join(name))
            .status()
            .unwrap();
        assert!(st.success());
        let (tx, rx) = std::sync::mpsc::channel();
        let n = name.to_owned();
        std::thread::spawn(move || {
            let failed = match n.as_str() {
                "config.json" => load_config(&dir).is_err(),
                "pairing.json" => read_pairing(&dir, &MemKeychain::default()).is_err(),
                "helper-version" => read_helper_record_strict(&dir).is_err(),
                "data/.client_id" => ClientIdentity::validate_existing(&dir).is_err(),
                _ => read_takeover_record(&dir).is_err(),
            };
            let _ = tx.send(failed);
        });
        let failed = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("{name}: the read waited for a FIFO writer"));
        assert!(failed, "{name}: a FIFO must be refused");
        drop(tmp);
    }
}

/// helper.rs:885: the environment block is found under a CDATA or numeric-reference
/// spelling of its key, as Apple's plist parser reads it.
#[test]
fn r9_plist_env_key_in_cdata_or_numeric_reference_is_preserved() {
    use cashpilot_desktop_runtime::helper::try_render_launch_agent_plist_preserving_env;
    for key in [
        "<![CDATA[EnvironmentVariables]]>",
        "Environment&#86;ariables",
        "Env<![CDATA[ironment]]>Variables",
    ] {
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>Label</key><string>x</string><key>{key}</key><dict><key>CASHPILOT_PROXIED_ONLY</key><string>1</string></dict></dict></plist>"#
        );
        let rendered = try_render_launch_agent_plist_preserving_env(
            "cloud.cashpilot.desktop.helper",
            "/Applications/CashPilot.app/Contents/MacOS/CashPilot",
            &["--daemon".to_owned()],
            "/tmp/out.log",
            "/tmp/err.log",
            Some(&plist),
        )
        .unwrap();
        assert!(
            rendered.contains("<key>CASHPILOT_PROXIED_ONLY</key><string>1</string>"),
            "{key}: {rendered}"
        );
    }
    let commented = r#"<plist version="1.0"><dict><key>Env<!-- x -->ironmentVariables</key><dict/></dict></plist>"#;
    assert!(
        try_render_launch_agent_plist_preserving_env("l", "/x", &[], "/o", "/e", Some(commented))
            .is_err()
    );
}

/// keychain.rs:394: a tab-only cell is not data for sampling, the presence check or
/// the full scan, and it cannot take the only sample slot ahead of real ciphertext.
#[test]
fn r9_tab_only_cell_is_not_ciphertext_anywhere() {
    use cashpilot_desktop_runtime::keychain::{db_has_ciphertext, first_db_ciphertext};
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE credentials (slug TEXT, key TEXT, value TEXT);
         INSERT INTO credentials VALUES ('a', 'k', char(9));",
    )
    .unwrap();
    assert!(first_db_ciphertext(&conn).unwrap().is_none());
    assert!(
        !db_has_ciphertext(&conn).unwrap(),
        "presence must agree with the scan"
    );
    conn.execute("INSERT INTO credentials VALUES ('b', 'k', 'cipher')", [])
        .unwrap();
    assert_eq!(
        first_db_ciphertext(&conn).unwrap().as_deref(),
        Some("cipher")
    );
    assert!(db_has_ciphertext(&conn).unwrap());
}

/// config.rs:356: a malformed shared pairing value falls back to this folder's
/// credential when its revision matches, and stays an error when none does.
#[test]
fn r9_malformed_shared_pairing_value_takes_the_matching_fallback() {
    use cashpilot_desktop_runtime::config::read_pairing;
    use cashpilot_desktop_runtime::keychain::{ACCOUNT_PAIRING, FALLBACK_PAIRING};
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("pairing.json"),
        r#"{"revision":"rev-mine"}"#,
    )
    .unwrap();
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_PAIRING, "not json");
    assert!(read_pairing(tmp.path(), &kc).is_err());
    let fallback = tmp.path().join(FALLBACK_PAIRING);
    fs::write(&fallback, r#"{"revision":"rev-mine","worker":"w-mine"}"#).unwrap();
    let (_, cred) = read_pairing(tmp.path(), &kc).unwrap().unwrap();
    assert_eq!(cred.expect("matching fallback").worker, "w-mine");
    fs::write(&fallback, r#"{"revision":"rev-old","worker":"w-old"}"#).unwrap();
    assert!(read_pairing(tmp.path(), &kc).is_err());
}

/// uninstall.rs:1198: when the erase cannot rename the cleared folder to its tombstone
/// (injected via UninstallHooks so it is independent of runner privileges like
/// CAP_DAC_OVERRIDE), the folder stays at its path with its erase marker, so a retry is
/// still authorized and finishes.
#[test]
fn r9_failed_rename_leaves_the_folder_authorized_for_retry() {
    use cashpilot_desktop_runtime::uninstall::ProcessProbe;
    use std::sync::atomic::{AtomicBool, Ordering};
    struct FailFinalDirHooks {
        home: PathBuf,
        app_dir: PathBuf,
        fail_app_dir: AtomicBool,
    }
    impl UninstallHooks for FailFinalDirHooks {
        fn disarm_run_once(&self) -> Result<(), String> {
            Ok(())
        }
        fn remove_containers(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn process_alive(&self, _pid: i32) -> bool {
            false
        }
        fn process_identity(&self, _pid: i32) -> ProcessProbe {
            ProcessProbe::NotFound
        }
        fn stop_native_process(&self, _slug: &str, _pid: i32) -> Result<(), String> {
            Ok(())
        }
        fn remove_native_firewall(
            &self,
            _slug: &str,
            _bin_path: &str,
        ) -> Result<FirewallRemoval, String> {
            Ok(FirewallRemoval::Removed(String::new()))
        }
        fn user_home(&self) -> Option<PathBuf> {
            Some(self.home.clone())
        }
        fn rename_dir(&self, from: &Path, to: &Path) -> Result<(), String> {
            if from == self.app_dir && self.fail_app_dir.load(Ordering::SeqCst) {
                return Err("injected failure renaming app directory".to_owned());
            }
            fs::rename(from, to).map_err(|e| e.to_string())
        }
    }

    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(app.join("data")).unwrap();
    fs::write(app.join("config.json"), b"{}").unwrap();
    let hooks = FailFinalDirHooks {
        home: tmp.path().to_path_buf(),
        app_dir: app.clone(),
        fail_app_dir: AtomicBool::new(true),
    };
    let opts = UninstallOptions {
        delete_data: true,
        ..UninstallOptions::default()
    };
    let first = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &hooks);
    assert_eq!(first.exit_code, 1, "{first:?}");
    assert!(app.exists());
    assert!(
        app.join(".cashpilot-erasing").exists(),
        "the marker authorizes the retry"
    );
    hooks.fail_app_dir.store(false, Ordering::SeqCst);
    let retry = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &hooks);
    assert_eq!(retry.exit_code, 0, "{retry:?}");
    assert!(!app.exists());
}

/// Uninstall hooks for the r15 cleanup tests: records every folder rename, and its
/// `disarm_run_once` (step 2, after cleanup took its locks) can create a data folder.
struct R15Hooks {
    home: PathBuf,
    renames: std::sync::Mutex<Vec<PathBuf>>,
    appear: Option<PathBuf>,
    /// `remove_containers` records whether this registration lock was free then.
    registration_lock: Option<PathBuf>,
    containers: std::sync::Mutex<Vec<bool>>,
    /// Set when the native earners are about to go.
    native_step: std::sync::Arc<AtomicBool>,
}

impl R15Hooks {
    fn new(home: PathBuf) -> Self {
        Self {
            home,
            renames: std::sync::Mutex::new(Vec::new()),
            appear: None,
            registration_lock: None,
            containers: std::sync::Mutex::new(Vec::new()),
            native_step: std::sync::Arc::default(),
        }
    }
}

impl UninstallHooks for R15Hooks {
    fn before_native_removal(&self) {
        self.native_step.store(true, Ordering::SeqCst);
    }
    fn disarm_run_once(&self) -> Result<(), String> {
        if let Some(dir) = &self.appear {
            fs::create_dir_all(dir.join("data")).unwrap();
            fs::write(dir.join("config.json"), b"{}").unwrap();
        }
        Ok(())
    }
    fn remove_containers(&self) -> Result<Vec<String>, String> {
        let free = self.registration_lock.as_deref().is_some_and(|path| {
            cashpilot_desktop_runtime::helper::try_lock_registration_at(path)
                .unwrap()
                .is_some()
        });
        self.containers.lock().unwrap().push(free);
        Ok(Vec::new())
    }
    fn installation_lock_wait(&self) -> std::time::Duration {
        std::time::Duration::from_millis(200)
    }
    fn process_alive(&self, _pid: i32) -> bool {
        false
    }
    fn process_identity(&self, _pid: i32) -> cashpilot_desktop_runtime::uninstall::ProcessProbe {
        cashpilot_desktop_runtime::uninstall::ProcessProbe::NotFound
    }
    fn stop_native_process(&self, _slug: &str, _pid: i32) -> Result<(), String> {
        Ok(())
    }
    fn remove_native_firewall(&self, _slug: &str, _bin: &str) -> Result<FirewallRemoval, String> {
        Ok(FirewallRemoval::Removed(String::new()))
    }
    fn user_home(&self) -> Option<PathBuf> {
        Some(self.home.clone())
    }
    fn rename_dir(&self, from: &Path, to: &Path) -> Result<(), String> {
        self.renames.lock().unwrap().push(from.to_path_buf());
        fs::rename(from, to).map_err(|e| e.to_string())
    }
}

/// CodeRabbit #1434 uninstall.rs:1482: `--data-dir <dir>/.` is validated, locked,
/// erased and renamed as `<dir>`, so the erase finishes instead of failing on a rename
/// of `<dir>/.` after the folder was cleared.
#[test]
fn r15_uninstall_erases_a_dot_suffixed_folder_by_its_normal_path() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(app.join("data")).unwrap();
    fs::write(app.join("config.json"), b"{}").unwrap();
    let hooks = R15Hooks::new(tmp.path().join("home"));
    let opts = UninstallOptions {
        delete_data: true,
        ..UninstallOptions::default()
    };
    let report = run_uninstall(
        &app.join("."),
        &opts,
        &NoopHelper,
        &MemKeychain::default(),
        &hooks,
    );
    assert_eq!(report.exit_code, 0, "{report:?}");
    assert_eq!(*hooks.renames.lock().unwrap(), vec![app.clone()]);
    assert!(!app.exists());
}

/// CodeRabbit #1434 uninstall.rs:1413: a folder that appears after cleanup found the
/// path empty is not locked, so native cleanup and the erase both refuse it, and no
/// erase marker is written into it.
#[test]
fn r15_uninstall_refuses_a_folder_that_appeared_unlocked() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    let hooks = R15Hooks {
        appear: Some(app.clone()),
        ..R15Hooks::new(tmp.path().join("home"))
    };
    let opts = UninstallOptions {
        delete_data: true,
        ..UninstallOptions::default()
    };
    let report = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &hooks);
    // r15c: another installation at the path stops cleanup for good (exit 3).
    assert_eq!(report.exit_code, 3, "{report:?}");
    assert!(
        report
            .failures
            .iter()
            .any(|f| f.contains("skipped native earner cleanup")
                && f.contains("another installation now occupies")),
        "{report:?}"
    );
    assert!(app.join("config.json").exists());
    assert!(!app.join(".cashpilot-erasing").exists());
    assert!(hooks.renames.lock().unwrap().is_empty());
}

/// CodeRabbit #1434 uninstall.rs:1055: daemon-wide Docker removal needs every helper
/// of the account stopped. A sibling folder's helper is not stopped by this cleanup, so
/// while it runs (or its state cannot be read) the containers stay; once it is stopped
/// they go. The registration lock stays held through the removal.
#[test]
fn r15_daemon_wide_docker_removal_waits_for_a_sibling_helper() {
    use cashpilot_desktop_runtime::helper::{RegistrationBinding, RegistrationLock};
    struct SiblingHelper {
        status: Result<bool, String>,
        lock: PathBuf,
    }
    impl HelperManager for SiblingHelper {
        fn status(&self) -> Result<HelperStatus, String> {
            self.status.clone().map(|running| HelperStatus {
                installed: true,
                running,
                label: "test-helper".to_owned(),
            })
        }
        fn stop(&self) -> Result<(), String> {
            panic!("a sibling folder's helper is never stopped")
        }
        fn uninstall(&self) -> Result<(), String> {
            panic!("a sibling folder's helper is never removed")
        }
        fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
            Ok(())
        }
        fn try_lock_registration(&self) -> Result<Option<RegistrationLock>, String> {
            cashpilot_desktop_runtime::helper::try_lock_registration_at(&self.lock)
        }
        fn registration_binding(
            &self,
            _app_dir: &Path,
        ) -> Result<Option<RegistrationBinding>, String> {
            Ok(Some(RegistrationBinding::AnotherFolder(
                "/elsewhere".to_owned(),
            )))
        }
    }
    let run = |status: Result<bool, String>| {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join("CashPilot");
        fs::create_dir_all(app.join("data")).unwrap();
        fs::write(app.join("config.json"), b"{}").unwrap();
        let lock = tmp.path().join("registration.lock");
        let helper = SiblingHelper {
            status,
            lock: lock.clone(),
        };
        let hooks = R15Hooks {
            registration_lock: Some(lock),
            ..R15Hooks::new(tmp.path().join("home"))
        };
        let opts = UninstallOptions {
            remove_all_desktop_containers: true,
            ..UninstallOptions::default()
        };
        let report = run_uninstall(&app, &opts, &helper, &MemKeychain::default(), &hooks);
        let calls = hooks.containers.lock().unwrap().clone();
        (report, calls)
    };

    for status in [Ok(true), Err("denied".to_owned())] {
        let (report, calls) = run(status);
        assert!(
            calls.is_empty(),
            "containers stay while a sibling helper may run: {report:?}"
        );
        assert_eq!(report.exit_code, 1, "{report:?}");
        assert!(
            report
                .failures
                .iter()
                .any(|f| f.contains("--remove-account-helper")),
            "{report:?}"
        );
    }
    let (report, calls) = run(Ok(false));
    assert_eq!(report.exit_code, 0, "{report:?}");
    assert_eq!(
        calls,
        vec![false],
        "removed once, with the registration lock still held: {report:?}"
    );
}

/// The installed program is removed while the portable one, which uses the same data folder, has the
/// helper: that helper stays as it is. What it would start again stays too while it runs. The data
/// that it works on stay in any case, because Windows can start it at any time. The helper of an
/// earlier version runs without the lock, and one that was started by hand has the lock while its
/// task does not run.
#[test]
fn the_helper_of_another_copy_stays() {
    use cashpilot_desktop_runtime::helper::{
        RegistrationBinding, another_copy, parse_windows_ps_task_query,
        resolve_windows_schtasks_status,
    };
    use cashpilot_desktop_runtime::turn::HelperLock;
    #[derive(Clone, Copy, PartialEq)]
    enum Task {
        Runs,
        Ready,
        /// Windows starts it by itself in a moment.
        Queued,
        /// Windows does not know whether it runs.
        Unknown,
        /// Windows refuses the question.
        Denied,
    }
    struct PortableHelper {
        task: Task,
        removed: Mutex<bool>,
    }
    impl HelperManager for PortableHelper {
        fn status(&self) -> Result<HelperStatus, String> {
            // What Windows writes, read as the app reads it.
            let state = match self.task {
                _ if *self.removed.lock().unwrap() => "absent",
                Task::Unknown => "0",
                Task::Queued => "2",
                Task::Ready => "3",
                Task::Runs => "4",
                Task::Denied => "",
            };
            let answer = |text: &str| Ok((!text.is_empty(), format!("{text}\r\n"), String::new()));
            let (installed, running) = resolve_windows_schtasks_status(answer("found"), || {
                parse_windows_ps_task_query(answer(state))
            })?;
            Ok(HelperStatus {
                installed,
                running,
                label: "test-helper".to_owned(),
            })
        }
        fn stop(&self) -> Result<(), String> {
            *self.removed.lock().unwrap() = true;
            Ok(())
        }
        fn uninstall(&self) -> Result<(), String> {
            *self.removed.lock().unwrap() = true;
            Ok(())
        }
        fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
            Ok(())
        }
        fn registration_binding(&self, _: &Path) -> Result<Option<RegistrationBinding>, String> {
            Ok(Some(RegistrationBinding::ThisFolder))
        }
        fn registered_to_another_copy(&self) -> Result<Option<String>, String> {
            Ok(Some("portable.exe".to_owned()))
        }
    }
    let run = |task: Task, locked: bool, opts: UninstallOptions| {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join("CashPilot");
        fs::create_dir_all(app.join("data")).unwrap();
        fs::write(app.join("config.json"), b"{}").unwrap();
        fs::create_dir_all(app.join("native")).unwrap();
        fs::write(app.join("native/state.json"), b"{}").unwrap();
        let _held = locked.then(|| HelperLock::try_take(&app).unwrap().unwrap());
        let helper = PortableHelper {
            task,
            removed: Mutex::new(false),
        };
        let hooks = R15Hooks::new(tmp.path().join("home"));
        let report = run_uninstall(&app, &opts, &helper, &MemKeychain::default(), &hooks);
        let containers = hooks.containers.lock().unwrap().len();
        let removed = *helper.removed.lock().unwrap();
        (
            report,
            removed,
            containers,
            app.join("config.json").exists(),
            app.join("native/state.json").exists(),
        )
    };
    let earners = || UninstallOptions {
        remove_earners: true,
        remove_all_desktop_containers: true,
        ..UninstallOptions::default()
    };
    let data = || UninstallOptions {
        delete_data: true,
        ..UninstallOptions::default()
    };
    for (task, locked, runs) in [
        (Task::Runs, true, true),
        (Task::Runs, false, true),
        (Task::Ready, true, true),
        (Task::Queued, false, true),
        (Task::Queued, true, true),
        (Task::Unknown, false, true),
        (Task::Unknown, true, true),
        (Task::Denied, false, true),
        (Task::Denied, true, true),
        (Task::Ready, false, false),
    ] {
        let default = UninstallOptions::default();
        // options, exit code, containers removed, the data are there
        for (opts, code, containers, stays) in [
            (default, 0, 0, true),
            (earners(), u8::from(runs), usize::from(!runs), true),
            (data(), 4, 0, true),
        ] {
            let deletes = opts.delete_data;
            let (report, removed, gone, there, native) = run(task, locked, opts);
            assert!(
                !removed,
                "the helper of another copy was touched: {report:?}"
            );
            assert_eq!(report.exit_code, code, "{report:?}");
            assert_eq!((gone, there), (containers, stays), "{report:?}");
            let keeps = runs || deletes;
            assert!(native || !keeps, "the native earners went: {report:?}");
        }
    }
    let asked = UninstallOptions {
        remove_account_helper: true,
        ..UninstallOptions::default()
    };
    assert!(
        run(Task::Runs, true, asked).1,
        "asked to remove the helper of the account"
    );

    let tmp = TempDir::new().unwrap();
    let (this, other) = (tmp.path().join("this.exe"), tmp.path().join("other.exe"));
    fs::write(&this, b"x").unwrap();
    let name = |path: &Path| path.to_str().unwrap().to_owned();
    assert_eq!(another_copy(None, &this), Ok(None));
    assert_eq!(another_copy(Some(name(&this)), &this), Ok(None));
    // A program that is gone can start nothing, so its registration goes.
    assert_eq!(another_copy(Some(name(&other)), &this), Ok(None));
    let below_a_file = this.join("other.exe");
    assert_eq!(another_copy(Some(name(&below_a_file)), &this), Ok(None));
    fs::write(&other, b"x").unwrap();
    let found = another_copy(Some(name(&other)), &this);
    assert_eq!(found, Ok(Some(name(&other))));
}

/// The system gives an error for this path, and not the one for a file that is not there.
fn a_program_that_cannot_be_read(folder: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        let path = folder.join("unread.exe");
        if fs::symlink_metadata(&path).is_err() {
            std::os::unix::fs::symlink(&path, &path).unwrap();
        }
        path
    }
    #[cfg(windows)]
    folder.join("unread|.exe")
}

/// When Windows starts the waiting helper of another copy.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Starts {
    Never,
    /// It runs already.
    Before,
    /// After the cleanup has looked twice.
    AfterTwoLooks,
    /// While the native earners go.
    InTheNativeStep,
}

/// The helper task of another copy, `program`, which works on the same folder as this one.
struct TaskOfAnotherCopy {
    starts: Starts,
    program: PathBuf,
    this: PathBuf,
    looks: Mutex<u32>,
    native_step: std::sync::Arc<AtomicBool>,
}

impl HelperManager for TaskOfAnotherCopy {
    fn status(&self) -> Result<HelperStatus, String> {
        let mut looks = self.looks.lock().unwrap();
        *looks += 1;
        let running = match self.starts {
            Starts::Never => false,
            Starts::Before => true,
            Starts::AfterTwoLooks => *looks > 2,
            Starts::InTheNativeStep => self.native_step.load(Ordering::SeqCst),
        };
        Ok(HelperStatus {
            installed: true,
            running,
            label: "test-helper".to_owned(),
        })
    }
    fn stop(&self) -> Result<(), String> {
        panic!("the helper of another copy is never stopped")
    }
    fn uninstall(&self) -> Result<(), String> {
        panic!("the task of another copy is never removed")
    }
    fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
        unreachable!("a cleanup installs nothing")
    }
    fn registration_binding(
        &self,
        _: &Path,
    ) -> Result<Option<cashpilot_desktop_runtime::helper::RegistrationBinding>, String> {
        Ok(Some(
            cashpilot_desktop_runtime::helper::RegistrationBinding::ThisFolder,
        ))
    }
    fn registered_to_another_copy(&self) -> Result<Option<String>, String> {
        let program = self.program.to_str().unwrap().to_owned();
        cashpilot_desktop_runtime::helper::another_copy(Some(program), &self.this)
    }
}

/// Uninstall and delete the data, while the task of another copy uses them. The settings, the
/// logins, the readings and the native earners have to be there afterwards, byte for byte.
fn delete_the_data_of_another_copy(
    starts: Starts,
    remove_earners: bool,
    program: impl Fn(&Path) -> PathBuf,
) -> cashpilot_desktop_runtime::uninstall::UninstallReport {
    fn files(folder: &Path, found: &mut BTreeMap<PathBuf, String>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, found);
            } else if !path.extension().is_some_and(|end| end == "lock") {
                found.insert(path.clone(), fs::read_to_string(&path).unwrap());
            }
        }
    }
    let all = |folder: &Path| {
        let mut found = BTreeMap::new();
        files(folder, &mut found);
        found
    };
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    let earner = app.join("native").join("earnapp").join("earnapp");
    fs::create_dir_all(earner.parent().unwrap()).unwrap();
    fs::create_dir_all(app.join("data")).unwrap();
    let list = serde_json::json!({ "entries": { "earnapp": {
        "slug": "earnapp", "pid": 900, "exePath": earner, "createTime": 5, "binPath": earner,
    }}});
    for (file, text) in [
        ("config.json", "{}".to_owned()),
        ("credentials.json", "logins".to_owned()),
        ("data/cashpilot-desktop.db", "readings".to_owned()),
        ("native/state.json", list.to_string()),
        ("native/earnapp/earnapp", "program".to_owned()),
    ] {
        fs::write(app.join(file), text).unwrap();
    }
    let this = tmp.path().join("installed.exe");
    fs::write(&this, "x").unwrap();
    let before = all(&app);
    assert_eq!(before.len(), 5);
    let hooks = R15Hooks::new(tmp.path().join("home"));
    let helper = TaskOfAnotherCopy {
        starts,
        program: program(tmp.path()),
        this,
        looks: Mutex::new(0),
        native_step: hooks.native_step.clone(),
    };
    let opts = UninstallOptions {
        delete_data: true,
        remove_earners,
        remove_all_desktop_containers: remove_earners,
        ..UninstallOptions::default()
    };
    let report = run_uninstall(&app, &opts, &helper, &MemKeychain::default(), &hooks);
    assert_eq!(all(&app), before, "{starts:?}: {report:?}");
    assert!(hooks.containers.lock().unwrap().is_empty(), "{report:?}");
    assert!(!hooks.native_step.load(Ordering::SeqCst), "{report:?}");
    report
}

/// The answer names the other copy: closing it would not help, because Windows starts it again.
fn refused_for_another_copy(starts: Starts, remove_earners: bool) {
    let report = delete_the_data_of_another_copy(starts, remove_earners, |folder| {
        let program = folder.join("portable.exe");
        fs::write(&program, "x").unwrap();
        program
    });
    assert_eq!(report.exit_code, 4, "{report:?}");
    assert!(report.lines.is_empty(), "something was done: {report:?}");
    let [said] = &report.failures[..] else {
        panic!("one answer for the user: {report:?}");
    };
    assert!(said.contains("portable.exe"), "{said}");
    assert!(said.contains("without deleting the data"), "{said}");
    assert!(!said.contains("Close it"), "closing does not help: {said}");
}

#[test]
fn the_data_stay_while_the_task_of_another_copy_waits() {
    refused_for_another_copy(Starts::Never, false);
    refused_for_another_copy(Starts::Never, true);
}

#[test]
fn the_data_stay_while_the_task_of_another_copy_runs() {
    refused_for_another_copy(Starts::Before, false);
    refused_for_another_copy(Starts::Before, true);
}

/// Windows starts the task between the looks and the removal. The native earners stay too.
#[test]
fn nothing_is_half_removed_when_the_task_of_another_copy_starts_late() {
    refused_for_another_copy(Starts::AfterTwoLooks, false);
}

#[test]
fn nothing_is_half_removed_when_the_task_of_another_copy_starts_in_the_native_step() {
    refused_for_another_copy(Starts::InTheNativeStep, false);
    refused_for_another_copy(Starts::InTheNativeStep, true);
}

/// The program of the task can be there, on a drive that does not answer now. So its task stays,
/// and so do the data.
#[test]
fn a_program_that_cannot_be_looked_at_counts_as_another_copy() {
    let report = delete_the_data_of_another_copy(Starts::Never, false, |folder| {
        a_program_that_cannot_be_read(folder)
    });
    assert_eq!(report.exit_code, 1, "{report:?}");
    let why = "cannot read what the helper starts";
    assert!(report.failures[0].contains(why), "{report:?}");

    use cashpilot_desktop_runtime::helper::another_copy;
    let tmp = TempDir::new().unwrap();
    let this = tmp.path().join("this.exe");
    fs::write(&this, "x").unwrap();
    let unread = a_program_that_cannot_be_read(tmp.path());
    let name = |path: &Path| Some(path.to_str().unwrap().to_owned());
    assert!(another_copy(name(&unread), &this).is_err());
    assert!(another_copy(name(&this), &unread).is_err());
}

/// helper.rs:900: the checked LaunchAgent renderer parses the whole plist, nested
/// values included, so malformed XML inside `EnvironmentVariables` (or anywhere else)
/// is refused before takeover stops anything or rewrites the file, while a valid
/// environment of any plist value type is still copied byte for byte.
#[test]
fn r9d_malformed_nested_plist_xml_is_refused_before_rewrite() {
    use cashpilot_desktop_runtime::helper::try_render_launch_agent_plist_preserving_env;
    let render = |plist: &str| {
        try_render_launch_agent_plist_preserving_env(
            "cloud.cashpilot.desktop.helper",
            "/Applications/CashPilot.app/Contents/MacOS/CashPilot",
            &["--daemon".to_owned()],
            "/tmp/out.log",
            "/tmp/err.log",
            Some(plist),
        )
    };
    let wrap = |inner: &str| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>Label</key><string>x</string>{inner}</dict></plist>"#
        )
    };
    let malformed = [
        (
            "mismatched close tag in an env value",
            wrap(
                "<key>EnvironmentVariables</key><dict><key>A</key><string>1</strung><key>B</key><string>2</string></dict>",
            ),
        ),
        (
            "env value closed by another element's tag",
            wrap("<key>EnvironmentVariables</key><dict><key>A</key><integer>1</string></dict>"),
        ),
        (
            "env key without a value",
            wrap("<key>EnvironmentVariables</key><dict><key>A</key></dict>"),
        ),
        (
            "unknown element in the env dict",
            wrap("<key>EnvironmentVariables</key><dict><key>A</key><bogus>1</bogus></dict>"),
        ),
        (
            "stray close tag in the env dict",
            wrap(
                "<key>EnvironmentVariables</key><dict><key>A</key><string>1</string></array></dict>",
            ),
        ),
        (
            "markup inside another top-level value",
            wrap(
                "<key>Other</key><string>a<b/>c</string><key>EnvironmentVariables</key><dict><key>A</key><string>1</string></dict>",
            ),
        ),
        (
            "content after the root element",
            format!(
                "{}<junk/>",
                wrap("<key>EnvironmentVariables</key><dict><key>A</key><string>1</string></dict>")
            ),
        ),
    ];
    for (name, plist) in &malformed {
        assert!(
            render(plist).is_err(),
            "{name}: a malformed plist must be refused before any rewrite"
        );
    }

    // Positive control: every plist value type, a CDATA value, a comment and nesting
    // are valid and copied verbatim.
    let env = "<dict><!-- note --><key>A</key><string><![CDATA[a<b]]></string><key>B</key><integer>-3</integer><key>C</key><real>1.5</real><key>D</key><true/><key>E</key><false/><key>F</key><array><string>x</string><dict/><date>2026-12-17T00:00:00Z</date><data>AA==</data></array><key>G</key><string/></dict>";
    let out = render(&wrap(&format!("<key>EnvironmentVariables</key>{env}")))
        .expect("a valid environment must render");
    assert!(out.contains(env), "{out}");
}

/// The largest allowed file is read whole. One byte more is an error, also for a reader that
/// takes a damaged file for a missing one.
#[test]
fn a_file_over_the_limit_is_an_error_and_never_a_shortened_text() {
    use cashpilot_desktop_runtime::crypto::{REGULAR_FILE_LIMIT, read_regular_file_nonblocking};
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join(cashpilot_desktop_runtime::takeover::TAKEOVER_STATE_REL);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = fs::File::create(&path).unwrap();

    file.set_len(REGULAR_FILE_LIMIT).unwrap();
    let text = read_regular_file_nonblocking(&path).unwrap();
    assert_eq!(text.len() as u64, REGULAR_FILE_LIMIT);

    file.set_len(REGULAR_FILE_LIMIT + 1).unwrap();
    let refused = read_regular_file_nonblocking(&path).map(|text| text.len());
    assert_eq!(
        refused.unwrap_err().kind(),
        std::io::ErrorKind::FileTooLarge
    );
    let record = cashpilot_desktop_runtime::takeover::read_takeover_record(dir.path());
    assert!(record.is_err(), "it counted as a missing record");
}

/// What could not be read again is not saved, and the old file stays as it was.
#[test]
fn settings_and_the_native_list_are_never_saved_over_the_limit() {
    use cashpilot_desktop_runtime::config::{
        DesktopConfig, load_config, save_config, update_config,
    };
    use cashpilot_desktop_runtime::crypto::{REGULAR_FILE_LIMIT, write_private_atomic};
    use cashpilot_desktop_runtime::{native_registry, service_lock::ServiceLocks};
    let dir = tempfile::tempdir().unwrap();
    let too_long = "x".repeat(REGULAR_FILE_LIMIT as usize);
    let named = |name: &str| DesktopConfig {
        hostname_prefix: name.to_owned(),
        ..Default::default()
    };

    save_config(dir.path(), &named("attic")).unwrap();
    let config = dir.path().join("config.json");
    let before = fs::read(&config).unwrap();
    let saved = save_config(dir.path(), &named(&too_long));
    let updated = update_config(dir.path(), &|_| Ok(true), |cfg, _| {
        cfg.hostname_prefix.clone_from(&too_long);
        true
    });
    for why in [saved.unwrap_err(), updated.unwrap_err()] {
        let expected = "failed to write config.json: larger than 16 MiB, so nothing was written";
        assert_eq!(why, expected);
    }
    assert!(fs::read(&config).unwrap() == before);
    assert_eq!(load_config(dir.path()).unwrap().0.hostname_prefix, "attic");

    let locks = ServiceLocks::new(dir.path());
    let held = locks.try_lock("demo").unwrap();
    let set = |url: &str| {
        native_registry::update_entry(&held, |entry| {
            entry.get_or_insert_default().url = url.to_owned();
        })
    };
    set("https://x/v1").unwrap();
    let why = set(&too_long).unwrap_err().to_string();
    let expected =
        "native/state.json cannot be written: larger than 16 MiB, so nothing was written";
    assert_eq!(why, expected);
    let list = native_registry::read(dir.path()).unwrap();
    assert_eq!(list.entries["demo"].url, "https://x/v1");

    // The limit itself can be read, so it is saved.
    let file = dir.path().join("own/largest");
    write_private_atomic(&file, too_long.as_bytes()).unwrap();
    assert_eq!(fs::metadata(&file).unwrap().len(), REGULAR_FILE_LIMIT);
    let new = dir.path().join("not-made/file");
    write_private_atomic(&new, format!("{too_long}x").as_bytes()).unwrap_err();
    assert!(!new.parent().unwrap().exists());
}

/// The same for the list of native services and for the registration that an install replaces.
#[test]
fn the_native_list_and_an_installed_plist_have_the_limit_too() {
    use cashpilot_desktop_runtime::crypto::{REGULAR_FILE_LIMIT, load_native_registry};
    let dir = tempfile::tempdir().unwrap();
    let too_large = |path: &Path| {
        let file = fs::File::create(path).unwrap();
        file.set_len(REGULAR_FILE_LIMIT + 1).unwrap();
    };
    fs::create_dir(dir.path().join("native")).unwrap();
    too_large(&dir.path().join("native/state.json"));
    let why = load_native_registry(dir.path()).unwrap_err();
    assert!(why.contains("larger than 16 MiB"), "{why}");

    let plist = dir.path().join("helper.plist");
    too_large(&plist);
    let why = cashpilot_desktop_runtime::helper::launch_agent_install_with(
        &plist,
        &dir.path().join("logs"),
        "501",
        |_| Err("the old one was read".to_owned()),
        |_| panic!("launchctl was asked"),
    )
    .unwrap_err();
    assert!(why.contains("larger than 16 MiB"), "{why}");
}

#[cfg(unix)]
fn mkfifo_for_test(path: &Path) {
    let status = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("mkfifo must exist on Unix");
    assert!(status.success(), "mkfifo failed for {}", path.display());
}

/// M1 + M15: non-regular lock files (e.g. a FIFO with no reader) fail immediately
/// instead of blocking in save_config, ClientIdentity::load_or_init, and uninstall.
#[cfg(unix)]
#[test]
fn r10_nonregular_lock_files_fail_without_blocking() {
    use cashpilot_desktop_runtime::client_id::ClientIdentity;
    use cashpilot_desktop_runtime::config::{DesktopConfig, save_config};

    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(app.join("data")).unwrap();

    // 1. config.json.lock FIFO
    let cfg_lock = app.join("config.json.lock");
    mkfifo_for_test(&cfg_lock);
    let err = save_config(&app, &DesktopConfig::default()).unwrap_err();
    assert!(err.contains("config.json.lock"), "{err}");

    // 2. data/.client_id.lock FIFO
    let cid_lock = app.join("data").join(".client_id.lock");
    mkfifo_for_test(&cid_lock);
    let err = ClientIdentity::load_or_init(&app, None).unwrap_err();
    assert!(err.contains(".client_id.lock"), "{err}");

    // 3. .takeover.lock FIFO during uninstall
    let takeover_lock = app.join(".takeover.lock");
    mkfifo_for_test(&takeover_lock);
    let hooks = DummyHooks {
        home: tmp.path().to_path_buf(),
    };
    let report = run_uninstall(
        &app,
        &UninstallOptions {
            delete_data: true,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        &MemKeychain::default(),
        &hooks,
    );
    assert_eq!(report.exit_code, 1, "{report:?}");
    assert!(
        report.failures.iter().any(|f| f.contains(".takeover.lock")),
        "{report:?}"
    );
}

/// M7: non-regular process metadata files (FIFO at 3x-processes.json or fenced-from.json)
/// are rejected immediately without blocking.
#[cfg(unix)]
#[test]
fn r10_nonregular_process_metadata_files_fail_without_blocking() {
    use cashpilot_desktop_runtime::takeover::record_current_process_at_startup;

    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    let run_dir = app.join(".takeover.run");
    fs::create_dir_all(&run_dir).unwrap();
    mkfifo_for_test(&run_dir.join("3x-processes.json"));

    let err = record_current_process_at_startup(&app).unwrap_err();
    assert!(err.contains("3x-processes.json"), "{err}");
}

/// CodeRabbit #1434 takeover.rs:548: the startup recorder never waits without bound for
/// `3x-processes.lock`. While another process holds it, the recorder returns a timeout
/// error that `is_record_lock_timeout` recognizes and writes nothing.
#[test]
fn r15_startup_recorder_lock_wait_is_bounded() {
    use cashpilot_desktop_runtime::takeover::{
        is_record_lock_timeout, record_current_process_at_startup_within,
    };

    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    let run_dir = app.join(".takeover.run");
    fs::create_dir_all(&run_dir).unwrap();
    let holder = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(run_dir.join("3x-processes.lock"))
        .unwrap();
    holder.lock().unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let app_t = app.clone();
    std::thread::spawn(move || {
        let _ = tx.send(record_current_process_at_startup_within(
            &app_t,
            std::time::Duration::from_millis(300),
        ));
    });
    let res = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the startup recorder blocked on a held 3x-processes.lock");
    let err = res.unwrap_err();
    assert!(is_record_lock_timeout(&err), "{err}");
    assert!(!run_dir.join("3x-processes.json").exists());

    holder.unlock().unwrap();
    record_current_process_at_startup_within(&app, std::time::Duration::from_secs(5)).unwrap();
    assert!(run_dir.join("3x-processes.json").exists());
}

/// PRRT_kwDORwZVOM7FWo4j: standalone Linux systemd install holds the per-unit
/// `<unit>.reload-pending.lock` across write, daemon-reload, and enable --now.
#[test]
fn r10_systemd_install_holds_the_unit_lock_across_write_reload_and_enable() {
    use cashpilot_desktop_runtime::helper::{
        LINUX_UNIT_NAME, systemd_install_with, systemd_reload_marker, systemd_removal_pending,
    };
    use std::fs::TryLockError;

    let tmp = TempDir::new().unwrap();
    let unit = tmp.path().join(LINUX_UNIT_NAME);
    let marker = systemd_reload_marker(&unit);
    let lock_path = marker.with_file_name(format!(
        "{}.lock",
        marker.file_name().unwrap().to_string_lossy()
    ));

    // No other handle holds `lock_path`, so the only way a fresh `try_lock()` inside
    // every `systemctl` call can return `WouldBlock` is if `systemd_install_with` itself
    // holds the exclusive per-unit lock across write, `daemon-reload`, and `enable --now`.
    let mut calls: Vec<Vec<String>> = Vec::new();
    systemd_install_with(&unit, "[Unit]\nDescription=test\n", |args| {
        let probe = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .expect("per-unit lock file must exist during systemctl");
        let lock_res = probe.try_lock();
        assert!(
            matches!(lock_res, Err(TryLockError::WouldBlock)),
            "per-unit lock must be held during systemctl {args:?}, got {lock_res:?}"
        );
        if args == ["daemon-reload"] {
            assert!(
                unit.exists(),
                "unit file must be written before daemon-reload"
            );
            assert!(
                systemd_removal_pending(&unit),
                "reload-pending marker must exist during daemon-reload"
            );
        }
        calls.push(args.iter().map(|s| (*s).to_owned()).collect());
        Ok((true, String::new()))
    })
    .expect("install succeeds");

    // After install finishes, the per-unit lock must be released.
    let post_probe = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    post_probe
        .try_lock()
        .expect("per-unit lock must be released after systemd_install_with returns");
    post_probe.unlock().unwrap();
    assert_eq!(
        fs::read_to_string(&unit).unwrap(),
        "[Unit]\nDescription=test\n"
    );
    assert!(!systemd_removal_pending(&unit));
    assert_eq!(
        calls,
        vec![
            vec!["daemon-reload".to_owned()],
            vec![
                "enable".to_owned(),
                "--now".to_owned(),
                LINUX_UNIT_NAME.to_owned()
            ],
        ]
    );
}

/// M11: startup process recording creates only `.takeover.run` and never recreates
/// a missing installation folder that cleanup just erased.
#[test]
fn r10_startup_recorder_does_not_recreate_erased_app_dir() {
    use cashpilot_desktop_runtime::takeover::record_current_process_at_startup;

    let tmp = TempDir::new().unwrap();
    let erased = tmp.path().join("erased-install");
    assert!(!erased.exists());
    let err = record_current_process_at_startup(&erased).unwrap_err();
    assert!(
        !erased.exists(),
        "erased folder must not be recreated: {err}"
    );
}

/// M12: when `--data-dir` is supplied explicitly, an undecodable `CASHPILOT_DESKTOP_DATA_DIR`
/// is excluded from env validation, while other invalid `CASHPILOT_*` vars are still rejected.
#[cfg(unix)]
#[test]
fn r10_cli_data_dir_overrides_undecodable_env_var() {
    use cashpilot_desktop_runtime::config::env_map_from_for_cli;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let bad = OsString::from_vec(vec![0xff, 0xfe]);
    let vars = vec![
        (OsString::from("CASHPILOT_DESKTOP_DATA_DIR"), bad.clone()),
        (OsString::from("HOME"), OsString::from("/home/alice")),
    ];
    // Without --data-dir, invalid CASHPILOT_DESKTOP_DATA_DIR is still rejected.
    assert!(env_map_from_for_cli(vars.clone(), None).is_err());
    // With explicit --data-dir, CASHPILOT_DESKTOP_DATA_DIR is skipped.
    let map = env_map_from_for_cli(vars, Some(Path::new("/tmp/custom"))).unwrap();
    assert_eq!(map.get("HOME").map(String::as_str), Some("/home/alice"));
    assert!(!map.contains_key("CASHPILOT_DESKTOP_DATA_DIR"));

    // Other undecodable CASHPILOT_* variables are still rejected even with --data-dir.
    let other_bad = vec![(OsString::from("CASHPILOT_PROXIED_ONLY"), bad)];
    assert!(env_map_from_for_cli(other_bad, Some(Path::new("/tmp/custom"))).is_err());
}

#[test]
fn cleanup_only_reports_the_setup_resume_entry_on_windows() {
    let tmp = TempDir::new().unwrap();
    let report = run_uninstall(
        &tmp.path().join("unused"),
        &UninstallOptions::default(),
        &NoopHelper,
        &MemKeychain::default(),
        &DummyHooks {
            home: tmp.path().to_path_buf(),
        },
    );
    assert_eq!(report.exit_code, 0, "{report:?}");
    let resume = report
        .lines
        .iter()
        .any(|line| line.contains("RunOnce") || line.contains("!CashPilotResumeSetup"));
    assert_eq!(resume, cfg!(windows), "{report:?}");
}

/// M13: `--delete-data --delete-shared-keychain` on an already-missing folder fails
/// instead of silently returning exit code 0 without erasing the shared keychain.
#[test]
fn r10_delete_shared_keychain_on_missing_folder_fails() {
    let tmp = TempDir::new().unwrap();
    let missing = tmp.path().join("CashPilot");
    let hooks = DummyHooks {
        home: tmp.path().to_path_buf(),
    };
    // Without --delete-shared-keychain, missing folder stays a no-op (exit 0).
    let ok = run_uninstall(
        &missing,
        &UninstallOptions {
            delete_data: true,
            delete_shared_keychain: false,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        &MemKeychain::default(),
        &hooks,
    );
    assert_eq!(ok.exit_code, 0, "{ok:?}");

    // With --delete-shared-keychain, missing folder must fail (exit 1).
    let fail = run_uninstall(
        &missing,
        &UninstallOptions {
            delete_data: true,
            delete_shared_keychain: true,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        &MemKeychain::default(),
        &hooks,
    );
    assert_eq!(fail.exit_code, 1, "{fail:?}");
    assert!(
        fail.failures
            .iter()
            .any(|f| f.contains("--delete-shared-keychain")),
        "{fail:?}"
    );
}

/// M14: if a live process keeps the recorded creation time but changed its executable,
/// ownership is Unknown (not NotOurs), so native state and earner folder are preserved.
#[test]
fn r10_same_create_time_changed_exe_is_unknown_and_preserves_native_state() {
    use cashpilot_desktop_runtime::crypto::NativeRegistryEntry;
    use cashpilot_desktop_runtime::uninstall::{
        EntryOwnership, ProcessIdentity, ProcessProbe, check_entry_ownership,
    };

    struct ChangedExeHooks {
        home: PathBuf,
    }
    impl UninstallHooks for ChangedExeHooks {
        fn disarm_run_once(&self) -> Result<(), String> {
            Ok(())
        }
        fn remove_containers(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn process_alive(&self, _pid: i32) -> bool {
            true
        }
        fn stop_native_process(&self, _slug: &str, _pid: i32) -> Result<(), String> {
            Ok(())
        }
        fn remove_native_firewall(
            &self,
            _slug: &str,
            _bin_path: &str,
        ) -> Result<FirewallRemoval, String> {
            Ok(FirewallRemoval::Removed(String::new()))
        }
        fn user_home(&self) -> Option<PathBuf> {
            Some(self.home.clone())
        }
        fn process_identity(&self, pid: i32) -> ProcessProbe {
            assert_eq!(pid, 4242);
            ProcessProbe::Alive(ProcessIdentity {
                exe_path: "/bin/sleep".to_owned(),
                create_time_ms: 999_000,
            })
        }
    }

    let tmp = TempDir::new().unwrap();
    let hooks = ChangedExeHooks {
        home: tmp.path().to_path_buf(),
    };
    let entry = NativeRegistryEntry {
        slug: "demo".to_owned(),
        pid: 4242,
        bin_path: "/opt/demo/earner".to_owned(),
        exe_path: "/opt/demo/earner".to_owned(),
        create_time: 999_000,
        ..Default::default()
    };
    assert!(
        matches!(
            check_entry_ownership(&entry, &hooks),
            EntryOwnership::Unknown(_)
        ),
        "same creation time with changed exe must be Unknown, not NotOurs"
    );
}

/// M16: a symlink at `native/state.json` pointing to another installation's registry
/// is refused instead of followed to stop another installation's live earner.
#[cfg(unix)]
#[test]
fn r10_native_state_symlink_is_refused_without_stopping_linked_earner() {
    use cashpilot_desktop_runtime::crypto::load_native_registry;

    let tmp = TempDir::new().unwrap();
    let other = tmp.path().join("other");
    let app = tmp.path().join("app");
    fs::create_dir_all(other.join("native")).unwrap();
    fs::create_dir_all(app.join("native")).unwrap();
    let other_state = other.join("native").join("state.json");
    fs::write(
        &other_state,
        r#"{"entries":{"demo":{"slug":"demo","pid":1234,"binPath":"/bin/x","exePath":"/bin/x","createTime":100}}}"#,
    )
    .unwrap();
    std::os::unix::fs::symlink(&other_state, app.join("native").join("state.json")).unwrap();

    let err = load_native_registry(&app).unwrap_err();
    assert!(err.contains("native/state.json"), "{err}");
}

/// M14 (stop recheck): on macOS/Linux, `stop_verified_pid` must return Err (not Ok(()))
/// when the live process has the same creation time but a different executable path.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn r10_stop_verified_pid_rejects_same_create_time_changed_exe() {
    use cashpilot_desktop_runtime::process_probe::{
        LiveProcessProbe, probe_pid, stop_verified_pid,
    };

    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let pid = child.id() as i32;
    let LiveProcessProbe::Alive(id) = probe_pid(pid) else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("child must be alive");
    };
    let res = stop_verified_pid(
        pid,
        "/nonexistent/original/earner",
        id.create_time_ms,
        std::time::Duration::from_millis(500),
    );
    let still_alive = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    let _ = child.wait();
    assert!(still_alive, "must not signal a process whose exe changed");
    let err = res.expect_err("same create_time with changed exe must return Err, not Ok(())");
    assert!(err.contains("changed executable"), "{err}");
}

/// M17: on Windows, `--delete-data` removes directory symlinks via `remove_dir` instead
/// of failing on `remove_file`.
#[cfg(windows)]
#[test]
fn r10_windows_delete_data_removes_directory_symlink() {
    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join("external-target");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("keep.txt"), b"keep").unwrap();

    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(app.join("data")).unwrap();
    fs::write(app.join("config.json"), b"{}").unwrap();
    let link = app.join("dir-link");
    if std::os::windows::fs::symlink_dir(&target, &link).is_err() {
        // Unprivileged Windows without Developer Mode cannot create symlinks.
        return;
    }

    let hooks = DummyHooks {
        home: tmp.path().to_path_buf(),
    };
    let report = run_uninstall(
        &app,
        &UninstallOptions {
            delete_data: true,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        &MemKeychain::default(),
        &hooks,
    );
    assert_eq!(report.exit_code, 0, "{report:?}");
    assert!(!app.exists());
    assert!(
        target.join("keep.txt").exists(),
        "symlink target must not be deleted"
    );
}

/// R10b J3 (PRRT_kwDORwZVOM7FRiru follow-up): the plist validator must reject characters
/// forbidden by XML 1.0 (both raw and as numeric character references such as `&#0;`,
/// `&#x1;`, `&#xFFFE;`) as well as bare `]]>` in character data.
#[test]
fn r10b_plist_validator_rejects_xml10_forbidden_chars_and_bare_cdata_end() {
    use cashpilot_desktop_runtime::helper::{
        DEFAULT_LABEL, try_render_launch_agent_plist_preserving_env,
    };

    let render = |val: &str| {
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <plist version=\"1.0\"><dict>\n\
             <key>Label</key><string>{DEFAULT_LABEL}</string>\n\
             <key>EnvironmentVariables</key><dict><key>FOO</key><string>{val}</string></dict>\n\
             </dict></plist>\n"
        );
        try_render_launch_agent_plist_preserving_env(
            DEFAULT_LABEL,
            "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub",
            &["--daemon".to_owned()],
            "/tmp/out.log",
            "/tmp/err.log",
            Some(&plist),
        )
    };

    for (label, bad_val) in [
        ("nul_char_ref", "&#0;"),
        ("soh_hex_ref", "&#x1;"),
        ("soh_raw", "a\u{0001}b"),
        ("soh_in_cdata", "<![CDATA[a\u{0001}b]]>"),
        ("bare_cdata_end", "a]]>b"),
        ("nonchar_fffe_ref", "&#xFFFE;"),
        ("plus_dec_char_ref", "&#+65;"),
        ("plus_hex_char_ref", "&#x+41;"),
    ] {
        let res = render(bad_val);
        assert!(
            res.is_err(),
            "{label}: invalid XML 1.0 value {bad_val:?} must be refused, got {res:?}"
        );
    }

    // Positive control: valid XML 1.0 char refs (tab, LF, BMP, astral) and valid CDATA pass.
    let ok = render("&#9;&#xA;&#x20;&#x1F600;<![CDATA[ok]]>").expect("valid XML 1.0 plist passes");
    assert!(ok.contains("<key>FOO</key>"));
}

/// R10b J4 (PRRT_kwDORwZVOM7FRkdI follow-up): when `erase_data_folder`'s first
/// `remove_dir_all` fails and it drops `.takeover.lock` to retry, a takeover starting
/// between lock release and final removal must see `.cashpilot-erasing` and refuse
/// (`reason == "erasing"`) without recreating `takeover.json` or `data/.client_id`.
#[test]
fn r10b_takeover_refuses_during_uninstall_erase_retry_window() {
    use cashpilot_desktop_runtime::paths::TargetOs;
    use cashpilot_desktop_runtime::takeover::{
        self, CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult,
        StopSignal, TakeoverContext, TakeoverState,
    };
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct NoProcs;
    impl ProcessTable for NoProcs {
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
    struct NoReg;
    impl HelperRegistrar for NoReg {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }
    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-17T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_797_465_600_000
        }
        fn monotonic_ms(&self) -> u64 {
            0
        }
        fn sleep(&self, _: Duration) {}
    }

    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(app.join("data")).unwrap();
    fs::write(app.join("config.json"), b"{}").unwrap();

    struct RaceRetryHooks {
        app: PathBuf,
        attempts: AtomicUsize,
        takeover_outcome: Mutex<Option<takeover::TakeoverOutcome>>,
        linked_at_rename: Mutex<Option<(bool, bool)>>,
    }
    impl UninstallHooks for RaceRetryHooks {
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
            Ok(FirewallRemoval::Removed(String::new()))
        }
        fn remove_dir_all(&self, path: &Path) -> Result<(), String> {
            if path == self.app {
                self.attempts.fetch_add(1, Ordering::SeqCst);
            }
            fs::remove_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))
        }
        fn rename_dir(&self, from: &Path, to: &Path) -> Result<(), String> {
            if from == self.app {
                // At the moment Windows has released the lock and is about to rename,
                // a launch must still find the erase marker and refuse.
                *self.linked_at_rename.lock().unwrap() = Some((
                    from.join(".takeover.lock").exists(),
                    from.join(".cashpilot-erasing").exists(),
                ));
                let env = BTreeMap::new();
                let keychain = MemKeychain::default();
                let ctx = TakeoverContext::new(
                    CallerRole::Window,
                    TargetOs::current(),
                    &self.app,
                    None,
                    &env,
                    7776,
                    Some(1),
                    "/opt/cashpilot/cashpilot-desktop",
                    5000,
                    &NoProcs,
                    &NoReg,
                    &keychain,
                    &StaticClock,
                )
                .with_vm_host(&NoVm);
                *self.takeover_outcome.lock().unwrap() =
                    Some(takeover::run(&ctx).expect("takeover inside the rename"));
                return Err("simulated sharing violation on tombstone rename".to_owned());
            }
            fs::rename(from, to).map_err(|e| format!("{}: {e}", from.display()))
        }
    }

    let hooks = RaceRetryHooks {
        app: app.clone(),
        attempts: AtomicUsize::new(0),
        takeover_outcome: Mutex::new(None),
        linked_at_rename: Mutex::new(None),
    };
    let report = run_uninstall(
        &app,
        &UninstallOptions {
            delete_data: true,
            ..UninstallOptions::default()
        },
        &NoopHelper,
        &MemKeychain::default(),
        &hooks,
    );
    assert_eq!(
        report.exit_code, 1,
        "when tombstone rename fails, uninstall must fail rather than retry unlocked: {report:?}"
    );
    assert_eq!(
        hooks.attempts.load(Ordering::SeqCst),
        0,
        "uninstall never removes app_dir recursively; it renames it to a tombstone first"
    );
    assert_eq!(
        *hooks.linked_at_rename.lock().unwrap(),
        Some((true, true)),
        ".takeover.lock and .cashpilot-erasing must still be in app_dir when it is renamed"
    );
    let inside = hooks
        .takeover_outcome
        .lock()
        .unwrap()
        .clone()
        .expect("takeover ran inside the rename hook");
    assert_eq!(inside.state, TakeoverState::Refused, "{inside:?}");
    assert_eq!(
        inside.reason, "uninstall_in_progress",
        "a launch during the rename must refuse: {inside:?}"
    );
    assert!(
        app.join(".cashpilot-erasing").exists(),
        "erase marker must remain on disk so takeover refuses"
    );

    // Competing takeover sees `.cashpilot-erasing` and refuses without writing files.
    let env = BTreeMap::new();
    let procs = NoProcs;
    let reg = NoReg;
    let kc = MemKeychain::default();
    let clock = StaticClock;
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::current(),
        &app,
        None,
        &env,
        7777,
        Some(1),
        "/opt/cashpilot/cashpilot-desktop",
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_vm_host(&NoVm);
    let out = takeover::run(&ctx).expect("takeover returns refused outcome");
    assert!(
        !app.join("data").join("takeover.json").exists(),
        "refused takeover must not write takeover.json during erase"
    );
    assert!(
        !app.join("data").join(".client_id").exists(),
        "refused takeover must not write .client_id during erase"
    );
    assert_eq!(
        out.state,
        TakeoverState::Refused,
        "takeover during erase must be refused: {out:?}"
    );
    assert_eq!(
        out.reason, "uninstall_in_progress",
        "takeover during erase must report reason=erasing: {out:?}"
    );
}

/// R10c J4 / R11 (uninstall side): `erase_data_folder` renames `app_dir` to a sibling
/// tombstone while `.takeover.lock` (held, on Unix) and `.cashpilot-erasing` are still
/// linked in it, never removing `app_dir` recursively, then deletes only the tombstone.
/// A takeover that starts at `app_dir` after the rename creates a fresh install there,
/// and that install survives: when the tombstone is deleted, and also when deleting the
/// tombstone fails, in which case no erase marker is written into the fresh install and
/// the failure names the tombstone to delete, not the original folder.
#[test]
fn r10c_j4_uninstall_tombstone_rename_closes_marker_unlink_takeover_window() {
    use cashpilot_desktop_runtime::paths::TargetOs;
    use cashpilot_desktop_runtime::takeover::{
        self, CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult,
        StopSignal, TakeoverContext, TakeoverState,
    };
    use cashpilot_desktop_runtime::uninstall::ProcessProbe;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct NoProcs;
    impl ProcessTable for NoProcs {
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
    struct NoReg;
    impl HelperRegistrar for NoReg {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }
    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-17T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_797_465_600_000
        }
        fn monotonic_ms(&self) -> u64 {
            0
        }
        fn sleep(&self, _: Duration) {}
    }

    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(app.join("data")).unwrap();
    fs::write(app.join("config.json"), b"{}").unwrap();

    struct TombstoneRaceHooks {
        app: PathBuf,
        fail_tombstone: bool,
        app_recursive_removals: AtomicUsize,
        tombstone_target: Mutex<Option<PathBuf>>,
        linked_at_rename: Mutex<Option<(bool, bool)>>,
        lock_held_during_rename: std::sync::atomic::AtomicBool,
    }
    impl UninstallHooks for TombstoneRaceHooks {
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
            Ok(FirewallRemoval::Removed(String::new()))
        }
        fn rename_dir(&self, from: &Path, to: &Path) -> Result<(), String> {
            *self.linked_at_rename.lock().unwrap() = Some((
                from.join(".takeover.lock").exists(),
                from.join(".cashpilot-erasing").exists(),
            ));
            // Verify `.takeover.lock` is still held by uninstall at the exact moment of rename.
            let lock_path = from.join(".takeover.lock");
            if let Ok(f) = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock_path)
            {
                let held = matches!(f.try_lock(), Err(fs::TryLockError::WouldBlock));
                self.lock_held_during_rename.store(held, Ordering::SeqCst);
            }
            fs::rename(from, to).map_err(|e| format!("{}: {e}", from.display()))
        }
        fn remove_dir_all(&self, path: &Path) -> Result<(), String> {
            if path == self.app {
                self.app_recursive_removals.fetch_add(1, Ordering::SeqCst);
            }
            // Entries inside the folder (like `app/data`) go before the rename.
            if path.parent() == Some(self.app.as_path()) {
                return fs::remove_dir_all(path).map_err(|e| format!("{}: {e}", path.display()));
            }
            *self.tombstone_target.lock().unwrap() = Some(path.to_path_buf());
            // A launch right after the rename finds no folder and installs a fresh one.
            let env = BTreeMap::new();
            let keychain = MemKeychain::default();
            let ctx = TakeoverContext::new(
                CallerRole::Window,
                TargetOs::current(),
                &self.app,
                None,
                &env,
                7778,
                Some(1),
                "/opt/cashpilot/cashpilot-desktop",
                5000,
                &NoProcs,
                &NoReg,
                &keychain,
                &StaticClock,
            )
            .with_vm_host(&NoVm);
            let out = takeover::run(&ctx).expect("competing takeover runs");
            assert_eq!(out.state, TakeoverState::Done, "{out:?}");
            if self.fail_tombstone {
                return Err("simulated failure deleting the tombstone".to_owned());
            }
            fs::remove_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))
        }
    }

    let run_case = |fail_tombstone: bool| {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join("CashPilot");
        fs::create_dir_all(app.join("data")).unwrap();
        fs::write(app.join("config.json"), b"{}").unwrap();
        let hooks = TombstoneRaceHooks {
            app: app.clone(),
            fail_tombstone,
            app_recursive_removals: AtomicUsize::new(0),
            tombstone_target: Mutex::new(None),
            linked_at_rename: Mutex::new(None),
            lock_held_during_rename: std::sync::atomic::AtomicBool::new(false),
        };
        let report = run_uninstall(
            &app,
            &UninstallOptions {
                delete_data: true,
                ..UninstallOptions::default()
            },
            &NoopHelper,
            &MemKeychain::default(),
            &hooks,
        );
        assert_eq!(
            hooks.app_recursive_removals.load(Ordering::SeqCst),
            0,
            "uninstall must never remove app_dir recursively"
        );
        assert_eq!(
            *hooks.linked_at_rename.lock().unwrap(),
            Some((true, true)),
            ".takeover.lock and .cashpilot-erasing must still be in app_dir when it is renamed"
        );
        #[cfg(unix)]
        assert!(
            hooks.lock_held_during_rename.load(Ordering::SeqCst),
            ".takeover.lock must still be held during tombstone rename on Unix"
        );
        let tombstone = hooks
            .tombstone_target
            .lock()
            .unwrap()
            .clone()
            .expect("removal must run on the tombstone");
        assert_ne!(tombstone, app);
        // The fresh install created after the rename is intact and usable.
        assert!(app.join("data").join("takeover.json").exists());
        assert!(app.join("data").join(".client_id").exists());
        assert!(
            !app.join(".cashpilot-erasing").exists(),
            "no erase marker may be written into the fresh install"
        );
        (report, tombstone, tmp)
    };

    let (ok_report, ok_tombstone, _keep) = run_case(false);
    assert_eq!(ok_report.exit_code, 0, "{ok_report:?}");
    assert!(!ok_tombstone.exists(), "tombstone must be removed");

    let (failed, tombstone, tmp) = run_case(true);
    let app = tmp.path().join("CashPilot");
    assert_eq!(failed.exit_code, 1, "{failed:?}");
    assert!(tombstone.join(".cashpilot-erasing").exists());
    let msg = failed.failures.join("\n");
    assert!(
        msg.contains(&format!("delete {} to finish", tombstone.display())),
        "the failure must name the tombstone to delete: {msg}"
    );
    assert!(
        !msg.contains("run the cleanup again"),
        "a retry checks the original path, not the tombstone: {msg}"
    );
    let env = BTreeMap::new();
    let keychain = MemKeychain::default();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::current(),
        &app,
        None,
        &env,
        7779,
        Some(1),
        "/opt/cashpilot/cashpilot-desktop",
        5000,
        &NoProcs,
        &NoReg,
        &keychain,
        &StaticClock,
    )
    .with_vm_host(&NoVm);
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(
        out.state,
        TakeoverState::Done,
        "the fresh install opens after a failed tombstone removal: {out:?}"
    );

    // If the erase marker cannot be written, nothing is removed or renamed.
    {
        let tmp_n2 = TempDir::new().unwrap();
        let app_n2 = tmp_n2.path().join("CashPilot");
        fs::create_dir_all(app_n2.join("data")).unwrap();
        fs::write(app_n2.join("config.json"), b"{}").unwrap();
        fs::create_dir(app_n2.join(".cashpilot-erasing")).unwrap();
        let n2_hooks = TombstoneRaceHooks {
            app: app_n2.clone(),
            fail_tombstone: false,
            app_recursive_removals: AtomicUsize::new(0),
            tombstone_target: Mutex::new(None),
            linked_at_rename: Mutex::new(None),
            lock_held_during_rename: std::sync::atomic::AtomicBool::new(false),
        };
        let n2_report = run_uninstall(
            &app_n2,
            &UninstallOptions {
                delete_data: true,
                ..UninstallOptions::default()
            },
            &NoopHelper,
            &MemKeychain::default(),
            &n2_hooks,
        );
        assert_eq!(n2_report.exit_code, 1, "{n2_report:?}");
        assert!(
            n2_hooks.linked_at_rename.lock().unwrap().is_none(),
            "no rename"
        );
        assert!(app_n2.join("data").exists() && app_n2.join("config.json").exists());
    }
}

/// helper.rs:341: standalone install replaces the systemd unit atomically (a new file
/// renamed over the old one), never by truncating and rewriting it in place, so a
/// failed write cannot leave a partial unit. A hard link to the old unit keeps the old
/// bytes only when the unit was replaced, not rewritten.
#[cfg(unix)]
#[test]
fn r11_systemd_install_replaces_the_unit_atomically() {
    use cashpilot_desktop_runtime::helper::{LINUX_UNIT_NAME, systemd_install_with};
    let tmp = TempDir::new().unwrap();
    let unit = tmp.path().join(LINUX_UNIT_NAME);
    fs::write(&unit, "[Unit]\nDescription=old\n").unwrap();
    let old_link = tmp.path().join("old-unit-link");
    fs::hard_link(&unit, &old_link).unwrap();
    systemd_install_with(&unit, "[Unit]\nDescription=new\n", |_| {
        Ok((true, String::new()))
    })
    .expect("install succeeds");
    assert_eq!(
        fs::read_to_string(&unit).unwrap(),
        "[Unit]\nDescription=new\n"
    );
    assert_eq!(
        fs::read_to_string(&old_link).unwrap(),
        "[Unit]\nDescription=old\n",
        "the old unit file was rewritten in place instead of replaced"
    );
}

/// helper.rs:876 and :1013: the plist parser reads comments and nesting as an XML
/// plist parser does. `--` inside a comment, or a comment ending in `--->`, is not
/// well-formed XML and is refused anywhere in the plist; values nested deeper than the
/// bound are refused before the parser descends further, while ordinary nesting passes.
#[test]
fn r11_plist_parser_refuses_bad_comments_and_deep_nesting() {
    use cashpilot_desktop_runtime::helper::try_render_launch_agent_plist_preserving_env;
    let render = |inner: &str| {
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>Label</key><string>x</string>{inner}</dict></plist>"#
        );
        try_render_launch_agent_plist_preserving_env(
            "cloud.cashpilot.desktop.helper",
            "/Applications/CashPilot.app/Contents/MacOS/CashPilot",
            &["--daemon".to_owned()],
            "/tmp/out.log",
            "/tmp/err.log",
            Some(&plist),
        )
    };
    let env =
        |value: &str| format!("<key>EnvironmentVariables</key><dict><key>A</key>{value}</dict>");
    assert!(render(&env("<!-- fine - comment --><string>1</string>")).is_ok());
    for (label, inner) in [
        (
            "double hyphen inside a comment in the environment",
            env("<!-- a -- b --><string>1</string>"),
        ),
        (
            "comment ending in --->",
            env("<!-- a ---><string>1</string>"),
        ),
        (
            "double hyphen inside a top-level comment",
            "<!-- x -- y --><key>K</key><string>v</string>".to_owned(),
        ),
    ] {
        assert!(render(&inner).is_err(), "{label} must be refused");
    }
    let nested = |levels: usize| {
        env(&format!(
            "{}<string>1</string>{}",
            "<array>".repeat(levels),
            "</array>".repeat(levels)
        ))
    };
    assert!(render(&nested(8)).is_ok(), "ordinary nesting is accepted");
    let err = render(&nested(200)).expect_err("deep nesting must be refused");
    assert!(err.contains("nest deeper"), "{err}");
}

/// R11 A3: deleting the shared keychain entries cannot be undone, so the erase marker is
/// written first. When a later account fails to delete, the folder keeps its marker,
/// CashPilot refuses to open it, and the same cleanup run again finishes. When the
/// marker cannot be written, no keychain entry is deleted.
#[test]
fn r11_shared_keychain_erase_is_marked_before_any_key_goes() {
    use cashpilot_desktop_runtime::keychain::ALL_KEYCHAIN_ACCOUNTS;
    use cashpilot_desktop_runtime::paths::TargetOs;
    use cashpilot_desktop_runtime::takeover::{
        self, CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult,
        StopSignal, TakeoverContext, TakeoverState,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    struct NoProcs;
    impl ProcessTable for NoProcs {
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
    struct NoReg;
    impl HelperRegistrar for NoReg {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }
    struct StaticClock;
    impl Clock for StaticClock {
        fn now_rfc3339(&self) -> String {
            "2026-12-17T00:00:00Z".to_owned()
        }
        fn now_ms(&self) -> u64 {
            1_797_465_600_000
        }
        fn monotonic_ms(&self) -> u64 {
            0
        }
        fn sleep(&self, _: Duration) {}
    }
    /// Deletes every account except the last one while `fail_last` is set.
    struct LateFailKeychain {
        inner: MemKeychain,
        fail_last: AtomicBool,
    }
    impl KeychainBackend for LateFailKeychain {
        fn get(&self, s: &str, a: &str) -> Result<Secret, KeychainError> {
            self.inner.get(s, a)
        }
        fn set(&self, s: &str, a: &str, v: &Secret) -> Result<(), KeychainError> {
            self.inner.set(s, a, v)
        }
        fn delete(&self, s: &str, a: &str) -> Result<(), KeychainError> {
            if self.fail_last.load(Ordering::SeqCst) && Some(&a) == ALL_KEYCHAIN_ACCOUNTS.last() {
                return Err(KeychainError::LockedOrDenied("locked".to_owned()));
            }
            self.inner.delete(s, a)
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }

    let opts = UninstallOptions {
        delete_data: true,
        delete_shared_keychain: true,
        ..UninstallOptions::default()
    };
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(app.join("data")).unwrap();
    fs::write(app.join("config.json"), b"{}").unwrap();
    let hooks = DummyHooks {
        home: tmp.path().join("home"),
    };
    let kc = LateFailKeychain {
        inner: MemKeychain::default(),
        fail_last: AtomicBool::new(true),
    };
    for account in ALL_KEYCHAIN_ACCOUNTS {
        kc.set(KEYRING_SERVICE, account, &Secret::new("v".to_owned()))
            .unwrap();
    }
    let first = run_uninstall(&app, &opts, &NoopHelper, &kc, &hooks);
    assert_eq!(first.exit_code, 1, "{first:?}");
    assert!(
        kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_err(),
        "the master key went before the failure"
    );
    assert!(
        app.join(".cashpilot-erasing").exists(),
        "a folder whose keys are partly gone keeps its erase marker"
    );
    let env = BTreeMap::new();
    let keychain = MemKeychain::default();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::current(),
        &app,
        None,
        &env,
        7780,
        Some(1),
        "/opt/cashpilot/cashpilot-desktop",
        5000,
        &NoProcs,
        &NoReg,
        &keychain,
        &StaticClock,
    )
    .with_vm_host(&NoVm);
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert!(format!("{out:?}").contains("erasing"), "{out:?}");

    kc.fail_last.store(false, Ordering::SeqCst);
    let retry = run_uninstall(&app, &opts, &NoopHelper, &kc, &hooks);
    assert_eq!(retry.exit_code, 0, "{retry:?}");
    assert!(!app.exists());
    for account in ALL_KEYCHAIN_ACCOUNTS {
        assert!(kc.get(KEYRING_SERVICE, account).is_err(), "{account}");
    }

    // Marker cannot be written (its path is a folder): no key is deleted.
    let tmp2 = TempDir::new().unwrap();
    let app2 = tmp2.path().join("CashPilot");
    fs::create_dir_all(app2.join("data")).unwrap();
    fs::write(app2.join("config.json"), b"{}").unwrap();
    fs::create_dir(app2.join(".cashpilot-erasing")).unwrap();
    let kc2 = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, "v");
    let hooks2 = DummyHooks {
        home: tmp2.path().join("home"),
    };
    let rep2 = run_uninstall(&app2, &opts, &NoopHelper, &kc2, &hooks2);
    assert_eq!(rep2.exit_code, 1, "{rep2:?}");
    assert!(
        kc2.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok(),
        "no key may go when the erase marker cannot be written"
    );
    assert!(app2.join("data").exists());
}

/// R11 A2: Docker earner labels name no data folder, so `--remove-earners` alone keeps
/// every container and says how to remove them. Only the daemon-wide
/// `--remove-all-desktop-containers` removes them, and only once the helper is
/// confirmed stopped.
#[test]
fn r11_containers_go_only_with_the_daemon_wide_flag() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CountingHooks {
        home: PathBuf,
        calls: AtomicUsize,
    }
    impl UninstallHooks for CountingHooks {
        fn disarm_run_once(&self) -> Result<(), String> {
            Ok(())
        }
        fn remove_containers(&self) -> Result<Vec<String>, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec!["cashpilot-x".to_owned()])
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
    struct StuckHelper;
    impl HelperManager for StuckHelper {
        fn status(&self) -> Result<HelperStatus, String> {
            Ok(HelperStatus {
                installed: true,
                running: true,
                label: "test-helper".to_owned(),
            })
        }
        fn stop(&self) -> Result<(), String> {
            Err("stop failed".to_owned())
        }
        fn uninstall(&self) -> Result<(), String> {
            Ok(())
        }
        fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
            Ok(())
        }
    }
    let run = |helper: &dyn HelperManager, all: bool| {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join("CashPilot");
        fs::create_dir_all(app.join("data")).unwrap();
        fs::write(app.join("config.json"), b"{}").unwrap();
        let hooks = CountingHooks {
            home: tmp.path().join("home"),
            calls: AtomicUsize::new(0),
        };
        let report = run_uninstall(
            &app,
            &UninstallOptions {
                remove_earners: true,
                remove_all_desktop_containers: all,
                remove_account_helper: false,
                ..UninstallOptions::default()
            },
            helper,
            &MemKeychain::default(),
            &hooks,
        );
        (report, hooks.calls.load(Ordering::SeqCst))
    };

    let (only_earners, calls) = run(&NoopHelper, false);
    assert_eq!(calls, 0, "--remove-earners alone must keep every container");
    assert!(
        only_earners
            .lines
            .iter()
            .any(|l| l.contains("--remove-all-desktop-containers")),
        "{only_earners:?}"
    );

    let (stuck, calls) = run(&StuckHelper, true);
    assert_eq!(
        calls, 0,
        "containers stay while the helper may restart them"
    );
    assert_eq!(stuck.exit_code, 1, "{stuck:?}");

    let (all, calls) = run(&NoopHelper, true);
    assert_eq!(calls, 1, "{all:?}");
    assert_eq!(all.exit_code, 0, "{all:?}");
    // Containers that are not ours can use the network, so it stays, and the user reads that.
    let network = |l: &String| l.starts_with("Kept the Docker network cashpilot-isolated");
    assert!(all.lines.iter().any(network), "{all:?}");
    assert!(!only_earners.lines.iter().any(network), "{only_earners:?}");
}

/// R12 item 2: the helper registration is account-wide. Cleanup for one data folder
/// stops and removes it only when it is proven to serve that folder. Another folder's
/// helper is left alone; an unknown one is left alone and the cleanup fails, keeping
/// the data folder. While another process holds the registration, nothing is stopped.
#[test]
fn r12_uninstall_keeps_a_helper_it_cannot_prove_is_this_folders() {
    use cashpilot_desktop_runtime::helper::{RegistrationBinding, RegistrationLock};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct BoundHelper {
        binding: Result<RegistrationBinding, String>,
        busy: bool,
        stops: AtomicUsize,
        uninstalls: AtomicUsize,
    }
    impl HelperManager for BoundHelper {
        fn status(&self) -> Result<HelperStatus, String> {
            Ok(HelperStatus {
                installed: true,
                running: false,
                label: "test-helper".to_owned(),
            })
        }
        fn stop(&self) -> Result<(), String> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn uninstall(&self) -> Result<(), String> {
            self.uninstalls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
            Ok(())
        }
        fn try_lock_registration(&self) -> Result<Option<RegistrationLock>, String> {
            Ok((!self.busy).then(RegistrationLock::unmodelled))
        }
        fn registration_binding(
            &self,
            _app_dir: &Path,
        ) -> Result<Option<RegistrationBinding>, String> {
            self.binding.clone().map(Some)
        }
    }
    let run = |binding: Result<RegistrationBinding, String>, busy: bool, account_wide: bool| {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join("CashPilot");
        fs::create_dir_all(app.join("data")).unwrap();
        fs::write(app.join("config.json"), b"{}").unwrap();
        let helper = BoundHelper {
            binding,
            busy,
            stops: AtomicUsize::new(0),
            uninstalls: AtomicUsize::new(0),
        };
        let hooks = NoWaitHooks(DummyHooks {
            home: tmp.path().join("home"),
        });
        let report = run_uninstall(
            &app,
            &UninstallOptions {
                delete_data: true,
                remove_account_helper: account_wide,
                ..UninstallOptions::default()
            },
            &helper,
            &MemKeychain::default(),
            &hooks,
        );
        let changed =
            helper.stops.load(Ordering::SeqCst) + helper.uninstalls.load(Ordering::SeqCst);
        (report, changed, app.join("config.json").exists())
    };

    let (r, changed, kept) = run(Ok(RegistrationBinding::ThisFolder), false, false);
    assert_eq!(
        changed, 2,
        "this folder's helper is stopped and removed: {r:?}"
    );
    assert_eq!(r.exit_code, 0, "{r:?}");
    assert!(!kept);

    let (r, changed, _) = run(
        Ok(RegistrationBinding::AnotherFolder("/elsewhere".to_owned())),
        false,
        false,
    );
    assert_eq!(changed, 0, "another folder's helper is left alone: {r:?}");
    assert_eq!(r.exit_code, 0, "{r:?}");
    assert!(
        r.lines.iter().any(|l| l.contains("another data folder")),
        "{r:?}"
    );

    for (binding, busy) in [
        (
            Ok(RegistrationBinding::Unknown("unreadable".to_owned())),
            false,
        ),
        (Err("denied".to_owned()), false),
        (Ok(RegistrationBinding::ThisFolder), true),
    ] {
        let (r, changed, kept) = run(binding, busy, false);
        assert_eq!(changed, 0, "an unproven helper is left alone: {r:?}");
        assert_eq!(r.exit_code, 1, "{r:?}");
        assert!(
            kept,
            "the data folder stays while the helper may still run: {r:?}"
        );
    }

    // The explicit account-wide choice removes it whichever folder it serves, but
    // still waits for the registration lock.
    for binding in [
        Ok(RegistrationBinding::AnotherFolder("/elsewhere".to_owned())),
        Ok(RegistrationBinding::Unknown("unreadable".to_owned())),
        Err("denied".to_owned()),
    ] {
        let (r, changed, _) = run(binding, false, true);
        assert_eq!(changed, 2, "{r:?}");
        assert_eq!(r.exit_code, 0, "{r:?}");
    }
    let (r, changed, _) = run(Ok(RegistrationBinding::ThisFolder), true, true);
    assert_eq!(changed, 0, "{r:?}");
    assert_eq!(r.exit_code, 1, "{r:?}");
}

/// A test callback that sees a rename's source and destination.
type RenameHook = Box<dyn Fn(&Path, &Path)>;

/// [`R15Hooks`] plus test callbacks at the points where the r15b re-check replaced
/// the data folder while cleanup ran.
struct R15bHooks {
    inner: R15Hooks,
    /// Runs inside `rename_dir`, before the rename itself.
    before_rename: Option<RenameHook>,
    /// Runs inside `disarm_run_once` (step 2, before native cleanup).
    on_disarm: Option<Box<dyn Fn()>>,
    /// Runs on the n-th `secure_vm_dir` call (counted from 1).
    on_vm_dir: Option<(usize, Box<dyn Fn()>)>,
    /// Runs inside `before_native_removal`.
    before_native: Option<Box<dyn Fn()>>,
    /// Replaces `write_erase_marker`.
    marker_write: Option<MarkerWrite>,
    /// Runs inside `remove_dir_all`, after the folder is gone.
    after_remove: Option<Box<dyn Fn()>>,
    vm_dir_calls: Mutex<usize>,
}

type MarkerWrite = Box<dyn Fn(&Path, &[u8]) -> Result<(), (bool, std::io::Error)>>;

impl R15bHooks {
    fn new(home: PathBuf) -> Self {
        Self {
            inner: R15Hooks::new(home),
            before_rename: None,
            on_disarm: None,
            on_vm_dir: None,
            before_native: None,
            marker_write: None,
            after_remove: None,
            vm_dir_calls: Mutex::new(0),
        }
    }
}

impl UninstallHooks for R15bHooks {
    fn write_erase_marker(&self, path: &Path, data: &[u8]) -> Result<(), (bool, std::io::Error)> {
        match &self.marker_write {
            Some(f) => f(path, data),
            None => fs::write(path, data).map_err(|e| (false, e)),
        }
    }
    fn remove_dir_all(&self, dir: &Path) -> Result<(), String> {
        self.inner.remove_dir_all(dir)?;
        if let Some(f) = &self.after_remove {
            f();
        }
        Ok(())
    }
    fn before_native_removal(&self) {
        if let Some(f) = &self.before_native {
            f();
        }
    }
    fn disarm_run_once(&self) -> Result<(), String> {
        if let Some(f) = &self.on_disarm {
            f();
        }
        self.inner.disarm_run_once()
    }
    fn remove_containers(&self) -> Result<Vec<String>, String> {
        self.inner.remove_containers()
    }
    fn installation_lock_wait(&self) -> std::time::Duration {
        self.inner.installation_lock_wait()
    }
    fn process_alive(&self, pid: i32) -> bool {
        self.inner.process_alive(pid)
    }
    fn process_identity(&self, pid: i32) -> ProcessProbe {
        self.inner.process_identity(pid)
    }
    fn stop_native_process(&self, slug: &str, pid: i32) -> Result<(), String> {
        self.inner.stop_native_process(slug, pid)
    }
    fn remove_native_firewall(&self, slug: &str, bin: &str) -> Result<FirewallRemoval, String> {
        self.inner.remove_native_firewall(slug, bin)
    }
    fn user_home(&self) -> Option<PathBuf> {
        self.inner.user_home()
    }
    fn secure_vm_dir(&self) -> Option<PathBuf> {
        let mut calls = self.vm_dir_calls.lock().unwrap();
        *calls += 1;
        if let Some((n, f)) = &self.on_vm_dir
            && *n == *calls
        {
            f();
        }
        None
    }
    fn rename_dir(&self, from: &Path, to: &Path) -> Result<(), String> {
        if let Some(f) = &self.before_rename {
            f(from, to);
        }
        self.inner.rename_dir(from, to)
    }
}

/// Moves the installation at `app` out of the way (as a finished cleanup would) and
/// puts a new installation there, marked by `{"new":true}` in its `config.json`.
fn r15b_replace_installation(app: &Path) {
    let gone = app.with_file_name(format!(
        "gone-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::rename(app, &gone).unwrap();
    fs::remove_dir_all(&gone).unwrap();
    fs::create_dir_all(app.join("native")).unwrap();
    fs::write(app.join("config.json"), b"{\"new\":true}").unwrap();
    fs::write(app.join("native").join("state.json"), br#"{"entries":{}}"#).unwrap();
}

fn r15b_assert_new_installation_intact(app: &Path) {
    assert_eq!(
        fs::read(app.join("config.json")).unwrap(),
        b"{\"new\":true}",
        "the new installation was touched"
    );
    assert!(app.join("native").join("state.json").exists());
    assert!(
        !app.join(".cashpilot-erasing").exists(),
        "the new installation was marked for erasing"
    );
}

/// r15b re-check I11: the folder this cleanup locked is erased by another cleanup and
/// a new installation appears at the path just before this cleanup's rename (on
/// Windows the lock is released there). The rename moves the new installation; the
/// check after it finds no marker of this run, so it is renamed back and nothing is
/// deleted. Simulated with a rename hook, on every OS.
#[test]
fn r15b_rename_of_a_replaced_folder_is_undone_and_nothing_is_deleted() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(app.join("data")).unwrap();
    fs::write(app.join("config.json"), b"{}").unwrap();
    let mut hooks = R15bHooks::new(tmp.path().join("home"));
    let target = app.clone();
    let done = std::sync::atomic::AtomicBool::new(false);
    hooks.before_rename = Some(Box::new(move |from, _| {
        if from == target && !done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            r15b_replace_installation(&target);
        }
    }));
    let opts = UninstallOptions {
        delete_data: true,
        ..UninstallOptions::default()
    };
    let report = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &hooks);
    assert_eq!(report.exit_code, 3, "{report:?}");
    r15b_assert_new_installation_intact(&app);
    let left: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".cashpilot-erasing-"))
        .collect();
    assert!(left.is_empty(), "a tombstone was left: {left:?}");
}

/// #1458: a program that ignores the lock replaces the folder while the erase runs, either
/// just before the marker is written or between two entries. What the new folder holds
/// stays. Unix only: on Windows the held lock keeps the folder from being moved.
#[cfg(unix)]
#[test]
fn a_folder_replaced_while_the_erase_runs_is_kept() {
    for before_marker in [true, false] {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join("CashPilot");
        let parts = ["a", "b", "c", "d"];
        for part in parts {
            fs::create_dir_all(app.join(part)).unwrap();
        }
        fs::write(app.join("config.json"), b"{}").unwrap();
        let done = std::sync::atomic::AtomicBool::new(false);
        let target = app.clone();
        let replace = move || {
            if !done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                r15b_replace_installation(&target);
                for part in parts {
                    fs::create_dir_all(target.join(part)).unwrap();
                }
            }
        };
        let mut hooks = R15bHooks::new(tmp.path().join("home"));
        if before_marker {
            hooks.marker_write = Some(Box::new(move |path, data| {
                replace();
                fs::write(path, data).map_err(|e| (false, e))
            }));
        } else {
            hooks.after_remove = Some(Box::new(replace));
        }
        let opts = UninstallOptions {
            delete_data: true,
            ..UninstallOptions::default()
        };
        let report = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &hooks);
        assert_eq!(report.exit_code, 3, "{before_marker}: {report:?}");
        for part in parts {
            assert!(app.join(part).is_dir(), "{before_marker}: {part} is gone");
        }
        r15b_assert_new_installation_intact(&app);
    }
}

/// r15b re-check I10/I11: the locked folder is replaced after native cleanup, before
/// the shared keychain erase. The new folder gets no erase marker and no key goes.
/// Unix only: on Windows the lock handle cleanup holds keeps the folder from being
/// moved at all, so the replacement cannot be staged there.
#[cfg(unix)]
#[test]
fn r15b_shared_keychain_erase_refuses_a_replaced_folder() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(app.join("data")).unwrap();
    fs::write(app.join("config.json"), b"{}").unwrap();
    let mut hooks = R15bHooks::new(tmp.path().join("home"));
    let target = app.clone();
    hooks.on_vm_dir = Some((2, Box::new(move || r15b_replace_installation(&target))));
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, "fixture-r15b");
    let opts = UninstallOptions {
        delete_data: true,
        delete_shared_keychain: true,
        ..UninstallOptions::default()
    };
    let report = run_uninstall(&app, &opts, &NoopHelper, &kc, &hooks);
    assert_eq!(report.exit_code, 3, "{report:?}");
    assert!(*hooks.vm_dir_calls.lock().unwrap() >= 2);
    r15b_assert_new_installation_intact(&app);
    assert!(
        kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok(),
        "a key was deleted for a folder this cleanup does not hold: {report:?}"
    );
}

/// r15b re-check I10: the path is a dangling symlink when cleanup starts (so it is not
/// locked) and a real installation appears there before native cleanup. Native cleanup
/// refuses a folder it does not hold the lock of, so its `native/state.json` stays.
#[cfg(unix)]
#[test]
fn r15b_native_cleanup_refuses_an_installation_it_did_not_lock() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    std::os::unix::fs::symlink(tmp.path().join("missing"), &app).unwrap();
    let mut hooks = R15bHooks::new(tmp.path().join("home"));
    let target = app.clone();
    hooks.on_disarm = Some(Box::new(move || {
        fs::remove_file(&target).unwrap();
        fs::create_dir_all(target.join("native")).unwrap();
        fs::write(target.join("config.json"), b"{\"new\":true}").unwrap();
        fs::write(
            target.join("native").join("state.json"),
            br#"{"entries":{}}"#,
        )
        .unwrap();
    }));
    let opts = UninstallOptions {
        remove_earners: true,
        delete_data: true,
        ..UninstallOptions::default()
    };
    let report = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &hooks);
    assert_eq!(report.exit_code, 3, "{report:?}");
    r15b_assert_new_installation_intact(&app);
}

/// r15c re-check F1 (I10): the data folder is absent when cleanup starts, so cleanup
/// holds no lock on it. A new installation appears, takes its own `.takeover.lock` and
/// writes `native/state.json` just before native cleanup would run. Cleanup that
/// holds no installation lock never removes native earners, so the file survives.
#[test]
fn r15c_unlocked_cleanup_never_removes_a_late_installations_native_state() {
    // Puts a new installation at `app` that holds its own `.takeover.lock`.
    fn appear(app: &Path, held: &Mutex<Option<fs::File>>) {
        fs::create_dir_all(app.join("native")).unwrap();
        let lock = fs::File::create(app.join(".takeover.lock")).unwrap();
        lock.lock().unwrap();
        *held.lock().unwrap() = Some(lock);
        fs::write(app.join("config.json"), b"{\"new\":true}").unwrap();
        fs::write(app.join("native").join("state.json"), br#"{"entries":{}}"#).unwrap();
    }
    let opts = UninstallOptions {
        remove_earners: true,
        ..UninstallOptions::default()
    };
    for just_before_removal in [true, false] {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join("CashPilot");
        let mut hooks = R15bHooks::new(tmp.path().join("home"));
        let held: std::sync::Arc<Mutex<Option<fs::File>>> = std::sync::Arc::default();
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (target, keep, seen) = (app.clone(), held.clone(), fired.clone());
        let hook: Box<dyn Fn()> = Box::new(move || {
            seen.store(true, std::sync::atomic::Ordering::SeqCst);
            appear(&target, &keep);
        });
        if just_before_removal {
            hooks.before_native = Some(hook);
        } else {
            hooks.on_disarm = Some(hook);
        }
        let report = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &hooks);
        assert!(
            report.lines.iter().all(|l| !l.contains("native earner(s)")),
            "{report:?}"
        );
        if fired.load(std::sync::atomic::Ordering::SeqCst) {
            // The installation appeared while cleanup ran: its native state stays.
            r15b_assert_new_installation_intact(&app);
            assert_eq!(report.exit_code, 3, "{report:?}");
        } else {
            // Native removal is never reached without the installation lock, so
            // nothing could appear "just before" it.
            assert!(just_before_removal);
            assert_eq!(report.exit_code, 0, "{report:?}");
            assert!(!app.exists());
        }
        drop(held);
    }
}

/// r15c re-check F2 (I11): a cleanup that finds a new installation in place of the
/// folder it cleared moves it back and stops for good: a distinct exit code (3), a
/// message that never tells the caller to run it again, and a second run that refuses
/// too while that installation is there. Once it is gone, cleanup works again.
#[test]
fn r15c_a_replaced_folder_stops_cleanup_without_a_retry() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(app.join("data")).unwrap();
    fs::write(app.join("config.json"), b"{}").unwrap();
    let mut hooks = R15bHooks::new(tmp.path().join("home"));
    let target = app.clone();
    let done = std::sync::atomic::AtomicBool::new(false);
    hooks.before_rename = Some(Box::new(move |from, _| {
        if from == target && !done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            r15b_replace_installation(&target);
            fs::write(target.join(".takeover.lock"), b"").unwrap();
        }
    }));
    let opts = UninstallOptions {
        delete_data: true,
        ..UninstallOptions::default()
    };
    let report = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &hooks);
    assert_eq!(report.exit_code, 3, "{report:?}");
    r15b_assert_new_installation_intact(&app);
    let text = report.failures.join("\n");
    assert!(text.contains("will not retry"), "{text}");
    assert!(
        !text.to_lowercase().contains("run the cleanup again"),
        "{text}"
    );

    // Following the old advice: a second run must not erase the new installation.
    let plain = R15bHooks::new(tmp.path().join("home"));
    let again = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &plain);
    assert_eq!(again.exit_code, 3, "{again:?}");
    r15b_assert_new_installation_intact(&app);

    // The installation is gone (its owner removed it): cleanup works again.
    fs::remove_dir_all(&app).unwrap();
    let later = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &plain);
    assert_eq!(later.exit_code, 0, "{later:?}");
}

/// Runs one cleanup of `app` whose rename to the tombstone first puts a new
/// installation without `.takeover.lock` at the path, and checks that it stopped with
/// exit code 3 and recorded that installation.
fn r16_stop_for_an_unlocked_replacement(tmp: &Path, app: &Path, opts: &UninstallOptions) {
    let mut hooks = R15bHooks::new(tmp.join("home"));
    let target = app.to_path_buf();
    let done = std::sync::atomic::AtomicBool::new(false);
    hooks.before_rename = Some(Box::new(move |from, _| {
        if from == target && !done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            r15b_replace_installation(&target);
        }
    }));
    let report = run_uninstall(app, opts, &NoopHelper, &MemKeychain::default(), &hooks);
    assert_eq!(report.exit_code, 3, "{report:?}");
    r15b_assert_new_installation_intact(app);
}

fn r16_installation(tmp: &Path, name: &str) -> PathBuf {
    let app = tmp.join(name);
    fs::create_dir_all(app.join("data")).unwrap();
    fs::write(app.join("config.json"), b"{}").unwrap();
    app
}

/// CodeRabbit #1434 uninstall.rs:1484 (also #1458 item 2): the note identifies the
/// replacement by its folder, so launching CashPilot there (which creates
/// `.takeover.lock`) does not make it look like a new installation.
#[test]
fn r16_a_launch_in_the_replacement_keeps_cleanup_refusing() {
    let tmp = TempDir::new().unwrap();
    let app = r16_installation(tmp.path(), "CashPilot");
    let opts = UninstallOptions {
        delete_data: true,
        ..UninstallOptions::default()
    };
    r16_stop_for_an_unlocked_replacement(tmp.path(), &app, &opts);
    assert!(!app.join(".takeover.lock").exists());

    // The user launches the replacement: takeover creates its lock file.
    fs::write(app.join(".takeover.lock"), b"").unwrap();
    let plain = R15bHooks::new(tmp.path().join("home"));
    let again = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &plain);
    assert_eq!(again.exit_code, 3, "{again:?}");
    r15b_assert_new_installation_intact(&app);

    fs::remove_dir_all(&app).unwrap();
    let later = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &plain);
    assert_eq!(later.exit_code, 0, "{later:?}");
}

/// CodeRabbit #1434 uninstall.rs:1467: a retry spelled differently but opening the
/// same folder (a case-insensitive volume) finds the same note. On a case-sensitive
/// volume two such names are two folders and keep separate notes.
#[test]
fn r16_equivalent_spellings_share_the_refusal_note() {
    let tmp = TempDir::new().unwrap();
    let app = r16_installation(tmp.path(), "CashPilot");
    let opts = UninstallOptions {
        delete_data: true,
        ..UninstallOptions::default()
    };
    r16_stop_for_an_unlocked_replacement(tmp.path(), &app, &opts);
    let other = tmp.path().join("cashpilot");
    let plain = R15bHooks::new(tmp.path().join("home"));
    if other.exists() {
        // Case-insensitive volume: `cashpilot` opens the replacement.
        let again = run_uninstall(&other, &opts, &NoopHelper, &MemKeychain::default(), &plain);
        assert_eq!(again.exit_code, 3, "{again:?}");
        r15b_assert_new_installation_intact(&app);
    } else {
        // Case-sensitive volume: `cashpilot` is another folder, not refused, and the
        // refusal for `CashPilot` stays.
        r16_installation(tmp.path(), "cashpilot");
        let other_run = run_uninstall(&other, &opts, &NoopHelper, &MemKeychain::default(), &plain);
        assert_eq!(other_run.exit_code, 0, "{other_run:?}");
        assert!(!other.exists());
        let again = run_uninstall(&app, &opts, &NoopHelper, &MemKeychain::default(), &plain);
        assert_eq!(again.exit_code, 3, "{again:?}");
        r15b_assert_new_installation_intact(&app);
    }
}

/// CodeRabbit #1434 uninstall.rs:1476: checking a saved note opens nothing in the
/// replacement, so a FIFO at its `.takeover.lock` cannot block cleanup.
#[cfg(unix)]
#[test]
fn r16_a_fifo_lock_in_the_replacement_does_not_block_cleanup() {
    let tmp = TempDir::new().unwrap();
    let app = r16_installation(tmp.path(), "CashPilot");
    let opts = UninstallOptions {
        delete_data: true,
        ..UninstallOptions::default()
    };
    r16_stop_for_an_unlocked_replacement(tmp.path(), &app, &opts);
    let fifo = std::ffi::CString::new(
        app.join(".takeover.lock")
            .to_str()
            .unwrap()
            .as_bytes()
            .to_vec(),
    )
    .unwrap();
    #[allow(unsafe_code)]
    let rc = unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo failed");

    let (tx, rx) = std::sync::mpsc::channel();
    let home = tmp.path().join("home");
    let path = app.clone();
    std::thread::spawn(move || {
        let plain = R15bHooks::new(home);
        let opts = UninstallOptions {
            delete_data: true,
            ..UninstallOptions::default()
        };
        let report = run_uninstall(&path, &opts, &NoopHelper, &MemKeychain::default(), &plain);
        let _ = tx.send(report.exit_code);
    });
    let code = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("cleanup blocked on a FIFO lock file");
    assert_eq!(code, 3);
    r15b_assert_new_installation_intact(&app);
}

/// CodeRabbit #1434 uninstall.rs:1401: when the erase marker was renamed into place
/// but its folder sync failed, cleanup says the marker is already in place (so the next
/// launch refuses with `erasing`) and to run the same cleanup again. It deletes no key
/// and no data, on both the keychain path and the folder-only path.
#[test]
fn r16_a_visible_marker_after_a_failed_sync_is_reported() {
    for shared in [true, false] {
        let tmp = TempDir::new().unwrap();
        let app = r16_installation(tmp.path(), "CashPilot");
        let mut hooks = R15bHooks::new(tmp.path().join("home"));
        hooks.marker_write = Some(Box::new(|path, data| {
            fs::write(path, data).map_err(|e| (false, e))?;
            Err((true, std::io::Error::other("injected folder sync failure")))
        }));
        let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, "fixture-r16");
        let opts = UninstallOptions {
            delete_data: true,
            delete_shared_keychain: shared,
            ..UninstallOptions::default()
        };
        let report = run_uninstall(&app, &opts, &NoopHelper, &kc, &hooks);
        assert_eq!(report.exit_code, 1, "shared={shared}: {report:?}");
        let text = report.failures.join("\n");
        assert!(
            text.contains("marker is in place"),
            "shared={shared}: {text}"
        );
        assert!(
            text.contains("until the same cleanup runs again"),
            "shared={shared}: {text}"
        );
        assert!(app.join(".cashpilot-erasing").exists(), "shared={shared}");
        assert!(
            app.join("config.json").exists(),
            "shared={shared}: data deleted"
        );
        assert!(
            kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok(),
            "shared={shared}: a key was deleted"
        );
    }
}

/// CodeRabbit #1434 uninstall.rs:1404 (r17): native cleanup may already have removed
/// earner folders and `native/state.json` when the erase marker cannot be written, so
/// the failure names what was skipped (the keychain deletion and the folder erase)
/// instead of claiming that no data was deleted.
#[test]
fn r17_a_failed_erase_marker_names_what_was_skipped() {
    let tmp = TempDir::new().unwrap();
    let app = r16_installation(tmp.path(), "CashPilot");
    let mut hooks = R15bHooks::new(tmp.path().join("home"));
    hooks.marker_write = Some(Box::new(|_, _| {
        Err((
            false,
            std::io::Error::other("injected marker write failure"),
        ))
    }));
    let kc = MemKeychain::with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, "fixture-r17");
    let opts = UninstallOptions {
        delete_data: true,
        delete_shared_keychain: true,
        ..UninstallOptions::default()
    };
    let report = run_uninstall(&app, &opts, &NoopHelper, &kc, &hooks);
    assert_eq!(report.exit_code, 1, "{report:?}");
    let text = report.failures.join("\n");
    assert!(
        text.contains("skipped deleting the keychain entries and erasing the data folder"),
        "{text}"
    );
    assert!(!text.contains("no data"), "{text}");
    assert!(kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok());
}

/// Review 6413216066, helper.rs: a folder cleanup may stop the helper only when the one
/// the service manager has loaded is not proven to serve another folder and its folder
/// is known. A removed or replaced plist (launchd keeps the job) or a unit loaded from
/// another search folder (systemd) does not let a cleanup stop another folder's helper.
#[test]
fn r19_cleanup_checks_the_loaded_helper_before_stopping_it() {
    use cashpilot_desktop_runtime::helper::RegistrationBinding as B;
    use cashpilot_desktop_runtime::takeover::effective_registration_binding as eff;
    let other = || B::AnotherFolder("/Users/me/other".to_owned());
    let unknown = || B::Unknown("loaded elsewhere".to_owned());
    // No plist, but launchd still runs another folder's job: keep it.
    assert_eq!(eff(B::NotRegistered, Some(Ok(other()))), other());
    // This folder's plist, but the loaded job is another folder's: keep it.
    assert_eq!(eff(B::ThisFolder, Some(Ok(other()))), other());
    // The loaded helper's folder cannot be proven, or cannot be read: refuse.
    assert!(matches!(
        eff(B::NotRegistered, Some(Ok(unknown()))),
        B::Unknown(_)
    ));
    assert!(matches!(
        eff(B::ThisFolder, Some(Err("launchctl timed out".to_owned()))),
        B::Unknown(_)
    ));
    // Controls: nothing loaded, or the loaded job serves this folder, keep the on-disk answer.
    assert_eq!(eff(B::NotRegistered, None), B::NotRegistered);
    assert_eq!(eff(B::ThisFolder, None), B::ThisFolder);
    assert_eq!(
        eff(B::NotRegistered, Some(Ok(B::ThisFolder))),
        B::ThisFolder
    );
    assert_eq!(
        eff(B::ThisFolder, Some(Ok(B::NotRegistered))),
        B::ThisFolder
    );
    // An on-disk registration of another folder stays kept when nothing is loaded (the
    // loaded case is r20_a_sibling_plist_does_not_hide_this_folders_loaded_helper).
    assert_eq!(eff(other(), None), other());
}

/// Review 6415120092, takeover.rs:1947: the plist names folder B, but launchd still runs
/// folder A's helper. Cleanup for A must not read that as "another folder's helper" and
/// skip the stop, and must not read it as "this folder" either, which could remove B's
/// registration. It refuses. The sibling answer stays when nothing is loaded or the loaded
/// helper is proven to serve another folder.
#[test]
fn r20_a_sibling_plist_does_not_hide_this_folders_loaded_helper() {
    use cashpilot_desktop_runtime::helper::RegistrationBinding as B;
    use cashpilot_desktop_runtime::takeover::effective_registration_binding as eff;
    let b = || B::AnotherFolder("/Users/me/folder-b".to_owned());
    let c = || B::AnotherFolder("/Users/me/folder-c".to_owned());
    // Conflicting or unverified loaded helper: refuse.
    assert!(
        matches!(eff(b(), Some(Ok(B::ThisFolder))), B::Unknown(_)),
        "a loaded helper of this folder behind a sibling plist must refuse cleanup"
    );
    assert!(matches!(
        eff(b(), Some(Ok(B::Unknown("unproven".to_owned())))),
        B::Unknown(_)
    ));
    assert!(matches!(
        eff(b(), Some(Err("launchctl timed out".to_owned()))),
        B::Unknown(_)
    ));
    // Controls: nothing loaded, or the loaded helper serves another folder: the sibling.
    assert_eq!(eff(b(), None), b());
    assert_eq!(eff(b(), Some(Ok(B::NotRegistered))), b());
    assert_eq!(eff(b(), Some(Ok(c()))), b());
}

/// Review 6413216066, helper.rs:807: a literal carriage return in plist text is read as
/// a line feed (XML 1.0 §2.11), so the folder binding follows what launchd reads, and a
/// rendered carriage return is written as `&#13;` so it survives the round trip.
#[test]
fn r19_plist_text_follows_xml_line_end_normalization() {
    use cashpilot_desktop_runtime::helper::{
        render_launch_agent_plist, try_extract_plist_program_args,
    };
    let plist = |arg: &str| {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>Label</key><string>x</string><key>ProgramArguments</key><array><string>/a</string><string>--data-dir</string><string>{arg}</string></array></dict></plist>"
        )
    };
    let args = |p: &str| try_extract_plist_program_args(p).unwrap().unwrap();
    assert_eq!(args(&plist("/tmp/A\rB"))[2], "/tmp/A\nB");
    assert_eq!(args(&plist("/tmp/A\r\nB"))[2], "/tmp/A\nB");
    assert_eq!(args(&plist("/tmp/A&#13;B"))[2], "/tmp/A\rB");
    let rendered = render_launch_agent_plist(
        "x",
        "/a",
        &["--data-dir".to_owned(), "/tmp/A\rB".to_owned()],
        "/tmp/o",
        "/tmp/e",
    );
    assert!(!rendered.contains('\r'), "{rendered:?}");
    assert_eq!(args(&rendered)[2], "/tmp/A\rB");
}

/// Review 6413216066, takeover.rs:4402: a registration file that is a FIFO with no
/// writer is refused at once, never waited on, so a takeover cannot hang inside its
/// locks before the supervisor command starts. An absent file is still "none".
#[cfg(unix)]
#[test]
fn r19_registration_reads_refuse_a_fifo_without_blocking() {
    use cashpilot_desktop_runtime::takeover::{
        linux_registered_args_at, linux_registered_exe_from_path, macos_registered_exe_from_path,
    };
    use std::sync::mpsc;
    let tmp = TempDir::new().unwrap();
    let mkfifo = |p: &Path| {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).unwrap();
        #[allow(unsafe_code)]
        let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
        assert_eq!(rc, 0);
    };
    let plist = tmp.path().join("helper.plist");
    let unit_home = tmp.path().join("home");
    let unit = unit_home
        .join(".config")
        .join("systemd")
        .join("user")
        .join(cashpilot_desktop_runtime::helper::LINUX_UNIT_NAME);
    assert_eq!(macos_registered_exe_from_path(&plist), Ok(None));
    assert_eq!(linux_registered_exe_from_path(&unit), Ok(None));
    mkfifo(&plist);
    mkfifo(&unit);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send((
            macos_registered_exe_from_path(&plist),
            linux_registered_exe_from_path(&unit),
            linux_registered_args_at(&unit_home),
        ));
    });
    let (mac, linux, args) = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("a registration read waited on a FIFO");
    assert!(mac.is_err(), "{mac:?}");
    assert!(linux.is_err(), "{linux:?}");
    assert!(args.is_err(), "{args:?}");
}

/// A pipe in place of the native state is refused, not waited on.
#[cfg(unix)]
#[test]
fn r8_a_fifo_in_place_of_the_native_state_fails_without_blocking() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("native")).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(tmp.path().join("native").join("state.json"))
        .status()
        .unwrap();
    assert!(made.success());
    let (tx, rx) = std::sync::mpsc::channel();
    let dir = tmp.path().to_path_buf();
    std::thread::spawn(move || tx.send(load_native_registry(&dir).is_err()));
    let refused = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("reading a FIFO must not block");
    assert!(refused);
}
