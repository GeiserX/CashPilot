//! A worker on a full disk starts again, because an ordinary restart writes nothing.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::Command;

use cashpilot_backup::{
    BackupOutcome, MANIFEST_FILENAME, PRE_4_0_BACKUP_NAME, PRE_4_1_BACKUP_NAME,
};
use cashpilot_store_worker::{WORKER_ID_FILENAME, WORKER_KEY_FILENAME, WorkerStore};
use tempfile::tempdir;

const FOLDER: &str = "CASHPILOT_TEST_FULL_DISK_FOLDER";

/// Not a test of its own: [`start_on_a_full_disk`] runs it in a process that cannot write.
#[test]
fn in_a_process_that_cannot_write() {
    let Some(data) = std::env::var_os(FOLDER) else {
        return;
    };
    let data = Path::new(&data);
    fs::write(data.join("probe"), "x").expect_err("this process can write");
    fs::remove_file(data.join("probe")).unwrap();
    match WorkerStore::open(data, "box", false) {
        Ok((_, report)) => println!("started: {:?}", report.backup),
        Err(err) => println!("refused: {err}"),
    }
}

/// A file may not grow there, so each write fails as on a full disk, also for root.
fn start_on_a_full_disk(data: &Path) -> String {
    let out = Command::new("sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 0; exec \"$@\"", "sh"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "in_a_process_that_cannot_write", "--nocapture"])
        .env(FOLDER, data)
        .output()
        .unwrap();
    let all = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{all}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    all
}

fn start(data: &Path) -> BackupOutcome {
    WorkerStore::open(data, "box", false).unwrap().1.backup
}

/// A folder that a 3.x worker left.
fn folder(data: &Path) {
    fs::write(data.join(WORKER_ID_FILENAME), "client-1").unwrap();
    fs::write(data.join(WORKER_KEY_FILENAME), "key-1").unwrap();
}

#[test]
fn a_restart_on_a_full_disk_starts_the_worker() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder(data);
    assert!(matches!(start(data), BackupOutcome::Created { .. }));
    for _ in 0..2 {
        let said = start_on_a_full_disk(data);
        assert!(said.contains("started: AlreadyExists"), "{said}");
    }
    // The seal still fits: with space again, the next start takes no second snapshot.
    assert_eq!(start(data), BackupOutcome::AlreadyExists);
}

#[test]
fn a_first_start_on_a_full_disk_is_refused() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder(data);
    let said = start_on_a_full_disk(data);
    assert!(said.contains("refused: "), "{said}");
    for label in [PRE_4_0_BACKUP_NAME, PRE_4_1_BACKUP_NAME] {
        let manifest = data.join("backups").join(label).join(MANIFEST_FILENAME);
        assert!(!manifest.exists(), "{label} looks complete");
    }
    // With space again, the worker starts and has its way back.
    assert!(matches!(start(data), BackupOutcome::Created { .. }));
}

#[test]
fn a_key_from_an_older_worker_still_makes_the_snapshot_stale() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder(data);
    start(data);
    // These restarts keep the seal as it is.
    assert_eq!(start(data), BackupOutcome::AlreadyExists);
    fs::write(data.join(WORKER_KEY_FILENAME), "key-2").unwrap();

    // The snapshot is owed now, so a full disk stops the start, and nothing forgets the change.
    let said = start_on_a_full_disk(data);
    assert!(said.contains("refused: "), "{said}");

    assert!(matches!(start(data), BackupOutcome::Created { .. }));
    let key = |label: &str| {
        let folder = data.join("backups").join(label);
        fs::read_to_string(folder.join(WORKER_KEY_FILENAME)).unwrap()
    };
    assert_eq!(key(PRE_4_1_BACKUP_NAME), "key-2");
    assert_eq!(key(&format!("{PRE_4_1_BACKUP_NAME}-1")), "key-1");
    // The new seal was written, so the one after it is an ordinary restart again.
    assert_eq!(start(data), BackupOutcome::AlreadyExists);
}

#[test]
fn a_file_that_cannot_be_read_is_named_with_the_repair() {
    for name in [WORKER_KEY_FILENAME, WORKER_ID_FILENAME] {
        let dir = tempdir().unwrap();
        let data = dir.path();
        folder(data);
        start(data);
        fs::write(data.join(name), [0xff, 0xfe]).unwrap();
        let why = WorkerStore::open(data, "box", false)
            .unwrap_err()
            .to_string();
        assert!(why.contains(name), "{why}");
        assert!(why.contains("Give the worker read access"), "{why}");
    }
}
