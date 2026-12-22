//! D8, Go `internal/config/pairing.go:118-123`: every publication deletes the two
//! pre-revision keychain accounts (`upstream-enrolment-key`, `upstream-worker-key`).
//! They are shared by every data folder of the OS account, so a folder with no
//! `pairing.json` must not see them after another folder published. They go only once
//! the new `pairing.json` is on disk, so a publication that did not land keeps them.

use cashpilot_desktop_app::{FakeKeychain, Keychain, KeychainBackendAdapter, KeychainError};
use cashpilot_desktop_firewall::file_lock;
use cashpilot_desktop_fleet::{PairingStore, PublicationRepair};
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, PairingCredential, legacy_1x_carry_over_present,
};
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_FLEET_KEY, ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER, KEYRING_SERVICE, Secret,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const SERVER: &str = "http://192.168.1.20:8080";

/// A shared keychain holding both 1.x accounts and one unrelated entry.
fn keychain_with_legacy() -> FakeKeychain {
    let kc = FakeKeychain::new(true);
    for account in [
        ACCOUNT_LEGACY_ENROL,
        ACCOUNT_LEGACY_WORKER,
        ACCOUNT_FLEET_KEY,
    ] {
        kc.set(
            KEYRING_SERVICE,
            account,
            &Secret::new(format!("value-of-{account}")),
        )
        .unwrap();
    }
    kc
}

fn legacy_left(kc: &FakeKeychain) -> Vec<&'static str> {
    [ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER]
        .into_iter()
        .filter(|a| kc.get(KEYRING_SERVICE, a).is_ok())
        .collect()
}

fn folder() -> TempDir {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join(CONFIG_FILE),
        br#"{"mode":"lead","firstRunComplete":true}"#,
    )
    .unwrap();
    dir
}

fn no_key() -> PairingCredential {
    PairingCredential {
        revision: String::new(),
        worker: String::new(),
        enrolment: String::new(),
    }
}

#[test]
fn publication_deletes_the_shared_legacy_accounts() {
    let dir = folder();
    let kc = keychain_with_legacy();
    let store = PairingStore::new(dir.path(), &kc);
    store.publish_pairing("", "", false, no_key()).unwrap();
    assert!(legacy_left(&kc).is_empty(), "left: {:?}", legacy_left(&kc));
    assert!(
        kc.get(KEYRING_SERVICE, ACCOUNT_FLEET_KEY).is_ok(),
        "only the two pre-revision accounts go"
    );
}

#[tokio::test]
async fn an_async_publication_deletes_the_shared_legacy_accounts() {
    let dir = folder();
    let kc = keychain_with_legacy();
    let store = PairingStore::new(dir.path(), &kc);
    store
        .publish_pairing_async("", "", false, no_key(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(legacy_left(&kc).is_empty(), "left: {:?}", legacy_left(&kc));
}

#[test]
fn a_failed_pairing_write_keeps_the_shared_legacy_accounts() {
    let dir = folder();
    let kc = keychain_with_legacy();
    let store = PairingStore::new(dir.path(), &kc);
    store.set_fail_pairing_writes(Some("disk full".to_owned()));
    assert!(store.publish_pairing("", "", false, no_key()).is_err());
    assert!(store.read_pairing().unwrap().is_none());
    assert_eq!(legacy_left(&kc).len(), 2);
}

#[test]
fn an_interrupted_publication_keeps_them_until_its_repair_lands() {
    let dir = folder();
    let kc = keychain_with_legacy();
    let store = PairingStore::new(dir.path(), &kc);
    store.set_stop_after_marker(true);
    assert!(store.publish_pairing("", "", false, no_key()).is_err());
    assert_eq!(legacy_left(&kc).len(), 2, "pairing.json was never written");
    store.set_stop_after_marker(false);
    let repair = store.repair_interrupted_publication(false).unwrap();
    assert!(matches!(repair, PublicationRepair::Completed(_)));
    assert!(legacy_left(&kc).is_empty(), "left: {:?}", legacy_left(&kc));
}

#[test]
fn after_one_folder_publishes_another_folder_sees_no_legacy_accounts() {
    let kc = keychain_with_legacy();
    let backend = KeychainBackendAdapter(&kc);
    let first = folder();
    let second = folder();
    // Positive control: before any publication, the second folder (no pairing.json)
    // reads the shared accounts as a waiting 1.x carry-over.
    assert_eq!(
        legacy_1x_carry_over_present(second.path(), &backend, SERVER, true),
        Ok(true)
    );
    PairingStore::new(first.path(), &kc)
        .publish_pairing("", "", false, no_key())
        .unwrap();
    assert!(!second.path().join("pairing.json").exists());
    assert_eq!(
        legacy_1x_carry_over_present(second.path(), &backend, SERVER, true),
        Ok(false)
    );
}

/// A shared keychain that records, at each deletion of a 1.x account, whether the
/// account-wide lock was held then: a second handle on the lock file finds it taken.
struct LockProbe {
    inner: FakeKeychain,
    lock: PathBuf,
    held_at_delete: Mutex<Vec<bool>>,
}

impl LockProbe {
    fn new(lock: PathBuf) -> Self {
        let inner = keychain_with_legacy();
        inner.set_account_lock_path(Some(lock.clone()));
        Self {
            inner,
            lock,
            held_at_delete: Mutex::new(Vec::new()),
        }
    }

    fn held_at_delete(&self) -> Vec<bool> {
        self.held_at_delete.lock().unwrap().clone()
    }
}

impl Keychain for LockProbe {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        self.inner.get(service, account)
    }
    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        self.inner.set(service, account, value)
    }
    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        if [ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER].contains(&account) {
            let probe = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&self.lock)
                .unwrap();
            let held = match probe.try_lock() {
                Ok(()) => {
                    probe.unlock().unwrap();
                    false
                }
                Err(fs::TryLockError::WouldBlock) => true,
                Err(fs::TryLockError::Error(e)) => panic!("probe the account lock: {e}"),
            };
            self.held_at_delete.lock().unwrap().push(held);
        }
        self.inner.delete(service, account)
    }
    fn is_always_present(&self) -> bool {
        self.inner.is_always_present()
    }
    fn account_lock_path(&self) -> Result<Option<PathBuf>, String> {
        self.inner.account_lock_path()
    }
}

fn assert_deleted_under_the_lock(kc: &LockProbe) {
    assert!(
        legacy_left(&kc.inner).is_empty(),
        "left: {:?}",
        legacy_left(&kc.inner)
    );
    assert_eq!(
        kc.held_at_delete(),
        vec![true, true],
        "a 1.x account was deleted without the account lock"
    );
}

#[test]
fn the_shared_legacy_accounts_go_under_the_account_lock() {
    let account = TempDir::new().unwrap();
    let kc = LockProbe::new(account.path().join("keychain.lock"));
    let dir = folder();
    PairingStore::new(dir.path(), &kc)
        .publish_pairing("", "", false, no_key())
        .unwrap();
    assert_deleted_under_the_lock(&kc);
}

#[tokio::test]
async fn an_async_publication_deletes_them_under_the_account_lock() {
    let account = TempDir::new().unwrap();
    let kc = LockProbe::new(account.path().join("keychain.lock"));
    let dir = folder();
    PairingStore::new(dir.path(), &kc)
        .publish_pairing_async("", "", false, no_key(), &CancellationToken::new())
        .await
        .unwrap();
    assert_deleted_under_the_lock(&kc);
}

#[test]
fn a_repair_deletes_them_under_the_account_lock() {
    let account = TempDir::new().unwrap();
    let kc = LockProbe::new(account.path().join("keychain.lock"));
    let dir = folder();
    let store = PairingStore::new(dir.path(), &kc);
    store.set_stop_after_marker(true);
    assert!(store.publish_pairing("", "", false, no_key()).is_err());
    store.set_stop_after_marker(false);
    let repair = store.repair_interrupted_publication(false).unwrap();
    assert!(matches!(repair, PublicationRepair::Completed(_)));
    assert_deleted_under_the_lock(&kc);
}

/// A keychain whose account lock cannot be taken: the lock's folder is a file.
fn keychain_with_unlockable_account(account: &Path) -> FakeKeychain {
    let not_a_folder = account.join("not-a-folder");
    fs::write(&not_a_folder, b"").unwrap();
    let kc = keychain_with_legacy();
    kc.set_account_lock_path(Some(not_a_folder.join("keychain.lock")));
    kc
}

#[test]
fn without_the_account_lock_a_publication_keeps_the_shared_legacy_accounts() {
    let account = TempDir::new().unwrap();
    let kc = keychain_with_unlockable_account(account.path());
    let dir = folder();
    let store = PairingStore::new(dir.path(), &kc);
    let next = store.publish_pairing("", "", false, no_key()).unwrap();
    assert_eq!(store.read_pairing().unwrap(), Some(next), "it still stands");
    assert_eq!(
        legacy_left(&kc).len(),
        2,
        "deleted without the account lock"
    );
}

#[tokio::test]
async fn without_the_account_lock_an_async_publication_keeps_them() {
    let account = TempDir::new().unwrap();
    let kc = keychain_with_unlockable_account(account.path());
    let dir = folder();
    let store = PairingStore::new(dir.path(), &kc);
    let next = store
        .publish_pairing_async("", "", false, no_key(), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(store.read_pairing().unwrap(), Some(next));
    assert_eq!(
        legacy_left(&kc).len(),
        2,
        "deleted without the account lock"
    );
}

#[test]
fn without_the_account_lock_a_repair_keeps_them() {
    let account = TempDir::new().unwrap();
    let kc = keychain_with_unlockable_account(account.path());
    let dir = folder();
    let store = PairingStore::new(dir.path(), &kc);
    store.set_stop_after_marker(true);
    assert!(store.publish_pairing("", "", false, no_key()).is_err());
    store.set_stop_after_marker(false);
    let repair = store.repair_interrupted_publication(false).unwrap();
    assert!(matches!(repair, PublicationRepair::Completed(_)));
    assert_eq!(
        legacy_left(&kc).len(),
        2,
        "deleted without the account lock"
    );
}

/// Another folder holds the account lock; the publication waits for it and is
/// cancelled during that wait. The publication stands, the shared accounts stay.
#[tokio::test]
async fn a_cancelled_account_lock_wait_keeps_the_shared_legacy_accounts() {
    let account = TempDir::new().unwrap();
    let lock_path = account.path().join("keychain.lock");
    let kc = keychain_with_legacy();
    kc.set_account_lock_path(Some(lock_path.clone()));
    let held = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    held.lock().unwrap();
    let before = file_lock::contested::count(&lock_path);
    let dir = folder();
    let store = PairingStore::new(dir.path(), &kc);
    let cancel = CancellationToken::new();
    let publish = store.publish_pairing_async("", "", false, no_key(), &cancel);
    let canceller = async {
        let waited = Instant::now();
        while file_lock::contested::count(&lock_path) == before {
            assert!(
                waited.elapsed() < Duration::from_secs(5),
                "the publication never asked for the account lock"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cancel.cancel();
    };
    let (published, ()) = tokio::join!(publish, canceller);
    let next = published.unwrap();
    assert_eq!(store.read_pairing().unwrap(), Some(next), "it still stands");
    assert_eq!(legacy_left(&kc).len(), 2, "deleted after a cancelled wait");
    held.unlock().unwrap();
}
