//! `compat upgrade` never takes a pre-upgrade backup that loses or destroys committed rows of a
//! second known database. Unix only: the first case makes the main file read-only by mode.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::Command;

use rusqlite::Connection;

fn fixture_key() -> String {
    use base64::Engine as _;
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(b"cashpilot-fernet-fixture-v1");
    base64::engine::general_purpose::URL_SAFE.encode(digest)
}

/// A server data folder on the 3.x schema with its key, plus `.node-accounts.db` whose one
/// committed row is only in its `-wal` (copied while the writer was still open).
fn data_dir_with_wal_only_row(data: &Path) {
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/server_v22_main.db"),
        data.join("cashpilot.db"),
    )
    .unwrap();
    fs::write(data.join(".fernet_key"), fixture_key()).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let src = scratch.path().join("node.db");
    let c = Connection::open(&src).unwrap();
    c.pragma_update(None, "journal_mode", "WAL").unwrap();
    c.execute_batch(
        "PRAGMA wal_autocheckpoint = 0; CREATE TABLE t (v TEXT); PRAGMA wal_checkpoint(TRUNCATE);",
    )
    .unwrap();
    c.execute("INSERT INTO t VALUES ('committed')", []).unwrap();
    fs::copy(&src, data.join(".node-accounts.db")).unwrap();
    fs::copy(
        scratch.path().join("node.db-wal"),
        data.join(".node-accounts.db-wal"),
    )
    .unwrap();
    drop(c);
}

fn assert_upgrade_refuses_and_keeps_the_wal(data: &Path) {
    let wal = data.join(".node-accounts.db-wal");
    let before = fs::read(&wal).unwrap();
    assert!(!before.is_empty());
    let out = Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["compat", "upgrade", "--data-dir"])
        .arg(data)
        .env_remove("CASHPILOT_ENCRYPTION_KEY")
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "the upgrade must refuse: {stderr}");
    assert!(
        stderr.contains("refusing to take the pre-upgrade backup")
            && stderr.contains(".node-accounts.db"),
        "the refusal must say why: {stderr}"
    );
    assert!(
        !data.join("backups/pre-4.0.0/manifest.json").exists(),
        "no backup may be published: {stderr}"
    );
    assert_eq!(
        fs::read(&wal).unwrap(),
        before,
        "the WAL must stay as it was"
    );
}

/// Round 3b review, reproduction 1: the second database's header is damaged and the main file is
/// read-only. The old backup copied it as a plain file, verified it, and its restore lost the
/// committed row that only the WAL held.
#[test]
fn damaged_secondary_database_with_a_wal_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let data = tempfile::tempdir().unwrap();
    data_dir_with_wal_only_row(data.path());
    let main = data.path().join(".node-accounts.db");
    let mut bytes = fs::read(&main).unwrap();
    assert_eq!(bytes[0], b'S');
    bytes[0] = b'X';
    fs::write(&main, bytes).unwrap();
    fs::set_permissions(&main, fs::Permissions::from_mode(0o400)).unwrap();
    assert_upgrade_refuses_and_keeps_the_wal(data.path());
}

/// Round 3b review, reproduction 2: a zero-byte second database with a recoverable WAL. The old
/// backup opened it, SQLite deleted the WAL, and an empty database was published with no
/// warning.
#[test]
fn zero_byte_secondary_database_with_a_wal_is_refused() {
    let data = tempfile::tempdir().unwrap();
    data_dir_with_wal_only_row(data.path());
    fs::write(data.path().join(".node-accounts.db"), b"").unwrap();
    assert_upgrade_refuses_and_keeps_the_wal(data.path());
}
