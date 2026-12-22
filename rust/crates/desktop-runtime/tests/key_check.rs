//! The check of the master key before a takeover changes anything: it reads, and that is all.

use cashpilot_config::secrets::Secret;
use cashpilot_desktop_runtime::crypto::MasterKey;
use cashpilot_desktop_runtime::keychain::{
    KeychainBackend, KeychainError, preflight_master_key_full_scan,
};
use rusqlite::Connection;
use std::cell::RefCell;

/// A keychain that notes every write and knows at most one key.
struct Watched {
    key: Option<String>,
    writes: RefCell<Vec<String>>,
}

impl KeychainBackend for Watched {
    fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
        self.key
            .clone()
            .map(Secret::new)
            .ok_or(KeychainError::NotFound)
    }
    fn set(&self, _: &str, account: &str, _: &Secret) -> Result<(), KeychainError> {
        self.writes.borrow_mut().push(format!("set {account}"));
        Ok(())
    }
    fn delete(&self, _: &str, account: &str) -> Result<(), KeychainError> {
        self.writes.borrow_mut().push(format!("delete {account}"));
        Ok(())
    }
    fn is_always_present(&self) -> bool {
        false
    }
}

#[test]
fn checking_the_key_never_creates_one() {
    let ours = MasterKey::generate().unwrap();
    let other = MasterKey::generate().unwrap();
    // (the key in the keychain, an encrypted value is stored, the check passes)
    let cases = [
        (None, false, true),
        (None, true, false),
        (Some(&ours), true, true),
        (Some(&other), true, false),
    ];
    for (i, (key, stored, passes)) in cases.into_iter().enumerate() {
        let folder = tempfile::tempdir().unwrap();
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE credentials (slug TEXT, key TEXT, value TEXT);")
            .unwrap();
        if stored {
            db.execute(
                "INSERT INTO credentials VALUES ('svc', 'k', ?1)",
                [ours.encrypt(b"value").unwrap()],
            )
            .unwrap();
        }
        let keychain = Watched {
            key: key.map(MasterKey::to_base64),
            writes: RefCell::default(),
        };
        let checked = preflight_master_key_full_scan(&keychain, folder.path(), Some(&db));
        assert_eq!(checked.is_ok(), passes, "case {i}: {checked:?}");
        assert!(keychain.writes.borrow().is_empty(), "case {i} wrote a key");
        assert_eq!(
            std::fs::read_dir(folder.path()).unwrap().count(),
            0,
            "case {i} left a file"
        );
    }
}
