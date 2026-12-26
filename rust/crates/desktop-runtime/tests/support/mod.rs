//! Helpers for the takeover tests: a 2.x data folder, and pictures of a folder.
#![allow(dead_code)]

use cashpilot_config::secrets::Secret;
use cashpilot_desktop_runtime::crypto::MasterKey;
use cashpilot_desktop_runtime::keychain::{KeychainBackend, KeychainError};
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub const DATABASE: &str = "data/cashpilot-desktop.db";

/// A data folder as an old version leaves it: settings, a database with rows that no
/// migration of ours has seen, native state and a pairing with its credential file.
pub fn old_folder() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("data")).unwrap();
    fs::create_dir_all(root.join("native")).unwrap();
    fs::write(root.join("config.json"), r#"{"timezone":"Europe/Madrid"}"#).unwrap();
    fs::write(root.join("native/state.json"), "{}").unwrap();
    fs::write(root.join("pairing.json"), "revision-1").unwrap();
    fs::write(root.join(".credential-1"), "for revision-1").unwrap();
    old_database(&root.join(DATABASE));
    tmp
}

/// The tables of the old version, which knows no accounts yet, with one earning.
pub fn old_database(path: &Path) {
    let store = cashpilot_store_desktop::Store::open(path.parent().unwrap()).unwrap();
    store.close().unwrap();
    add_earning(path, "first");
}

pub fn add_earning(path: &Path, platform: &str) {
    let db = Connection::open(path).unwrap();
    db.execute(
        "INSERT INTO earnings(platform,balance,currency,created_at) VALUES (?1,2,'USD','then')",
        [platform],
    )
    .unwrap();
}

/// The platforms with an earning, in the order they were added.
pub fn earnings(path: &Path) -> Vec<String> {
    let db = Connection::open(path).unwrap();
    let mut read = db
        .prepare("SELECT platform FROM earnings ORDER BY id")
        .unwrap();
    let rows = read.query_map([], |r| r.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

/// Every file under `root` with its content, except what `skip` names.
pub fn picture(root: &Path, skip: &dyn Fn(&str) -> bool) -> BTreeMap<String, Vec<u8>> {
    fn walk(
        root: &Path,
        dir: &Path,
        skip: &dyn Fn(&str) -> bool,
        out: &mut BTreeMap<String, Vec<u8>>,
    ) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap();
            let rel = rel.to_string_lossy().replace('\\', "/");
            if skip(&rel) {
                continue;
            }
            if path.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                walk(root, &path, skip, out);
            } else {
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, skip, &mut out);
    out
}

/// Copy a folder as it is now: what a kill at this moment would leave. Windows lets nobody
/// read a locked file: a lock file is copied by its name alone, and there the `-shm` of an
/// open database, which holds no data, is left out.
pub fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        let name = path.to_string_lossy();
        if path.is_dir() {
            copy_tree(&path, &target);
        } else if name.ends_with(".lock") {
            fs::File::create(&target).unwrap();
        } else if !(cfg!(windows) && name.ends_with("-shm")) {
            fs::copy(&path, &target).unwrap();
        }
    }
}

/// What the files under `root` use. It reads sizes only: an update may hold its locks now,
/// and Windows lets nobody read a locked file.
pub fn tree_bytes(root: &Path) -> u64 {
    fs::read_dir(root)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let meta = fs::metadata(&path).unwrap();
            if meta.is_dir() {
                tree_bytes(&path)
            } else {
                meta.len()
            }
        })
        .sum()
}

/// A keychain that holds at most one key and notes every write.
#[derive(Default)]
pub struct TestKeychain {
    pub key: Option<String>,
    pub writes: std::sync::Mutex<Vec<String>>,
}

impl TestKeychain {
    pub fn with_key(key: &MasterKey) -> Self {
        Self {
            key: Some(key.to_base64()),
            ..Self::default()
        }
    }
}

impl KeychainBackend for TestKeychain {
    fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
        self.key
            .clone()
            .map(Secret::new)
            .ok_or(KeychainError::NotFound)
    }
    fn set(&self, _: &str, account: &str, _: &Secret) -> Result<(), KeychainError> {
        self.writes.lock().unwrap().push(format!("set {account}"));
        Ok(())
    }
    fn delete(&self, _: &str, account: &str) -> Result<(), KeychainError> {
        self.writes
            .lock()
            .unwrap()
            .push(format!("delete {account}"));
        Ok(())
    }
    fn is_always_present(&self) -> bool {
        false
    }
}

/// Leave the database as a crash in the middle of a write leaves it: some changed pages are
/// in the file, and the journal that takes them back lies beside it.
pub fn interrupt_a_write(path: &Path) {
    let aside = tempfile::tempdir().unwrap();
    let work = aside.path().join("cashpilot-desktop.db");
    fs::copy(path, &work).unwrap();
    let db = Connection::open(&work).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=DELETE; PRAGMA cache_size=1; PRAGMA cache_spill=1;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400)
         INSERT INTO earnings(platform,balance,currency,created_at)
         SELECT 'saved', i, 'USD', hex(zeroblob(400)) FROM n;
         PRAGMA shrink_memory; BEGIN; UPDATE earnings SET platform = 'half done';",
    )
    .unwrap();
    fs::copy(&work, path).unwrap();
    let journal = |db: &Path| db.with_file_name("cashpilot-desktop.db-journal");
    fs::copy(journal(&work), journal(path)).unwrap();
    assert_ne!(
        fs::read(journal(path)).unwrap()[0],
        0,
        "no hot journal was made"
    );
    db.execute_batch("ROLLBACK").unwrap();
}
