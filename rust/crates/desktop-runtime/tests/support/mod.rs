//! Helpers for the takeover tests: a 2.x data folder, and pictures of a folder.
#![allow(dead_code)]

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

/// Copy a folder as it is now: what a kill at this moment would leave.
pub fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_tree(&path, &target);
        } else {
            fs::copy(&path, &target).unwrap();
        }
    }
}

pub fn tree_bytes(root: &Path) -> u64 {
    picture(root, &|_| false)
        .values()
        .map(|b| b.len() as u64)
        .sum()
}
