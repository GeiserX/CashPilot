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
