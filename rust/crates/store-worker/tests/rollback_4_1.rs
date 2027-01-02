//! Going from 4.0.x to 4.1 and back, twice, on one worker folder.

use std::fs;
use std::path::{Path, PathBuf};

use cashpilot_backup::{
    BackupOutcome, BackupSpec, EntryKind, MANIFEST_FILENAME, MigrateLock, PRE_4_0_BACKUP_NAME,
    PRE_4_1_BACKUP_NAME, WORKER_PIN_FILENAME as UI_PIN, create_pre_upgrade_backup,
    restore_worker_backup,
};
use cashpilot_store_worker::{
    NODE_ACCOUNTS_DB_FILENAME, RENEWING_4_0_FILENAME, WORKER_ID_FILENAME, WORKER_KEY_FILENAME,
    WorkerStore, reseal_existing,
};
use sha2::{Digest, Sha256};
use tempfile::tempdir;

/// The seal of 4.0.x, written out again here: 4.0.x compares it after a rollback, so its bytes
/// are a contract with a released version.
fn seal_of_4_0(data: &Path) -> String {
    let mut hasher = Sha256::new();
    for name in [
        ".worker_key",
        ".worker_id",
        ".node-accounts.db",
        ".node-accounts.db-wal",
        ".node-accounts.db-journal",
    ] {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        match fs::read(data.join(name)) {
            Err(_) => hasher.update(b"-"),
            Ok(bytes) => {
                hasher.update(b"F");
                hasher.update((bytes.len() as u64).to_le_bytes());
                hasher.update(&bytes);
            }
        }
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What `WorkerStore::open` of 4.0.x does to `backups/`, step for step. Returns true when it took
/// a new `pre-4.0.0` snapshot.
fn start_4_0(data: &Path) -> bool {
    let lock = MigrateLock::try_acquire(data).unwrap();
    let backups = data.join("backups");
    let has_snapshot = backups
        .join(PRE_4_0_BACKUP_NAME)
        .join(MANIFEST_FILENAME)
        .exists();
    let seal = fs::read_to_string(backups.join(".live_seal")).unwrap_or_default();
    if has_snapshot && seal.trim() != seal_of_4_0(data) {
        fs::write(backups.join(".restored"), "").unwrap();
    }
    let spec = BackupSpec::worker(data, PRE_4_0_BACKUP_NAME);
    let outcome = create_pre_upgrade_backup(&spec, &lock).unwrap();
    fs::write(backups.join(".live_seal"), seal_of_4_0(data)).unwrap();
    matches!(outcome, BackupOutcome::Created { .. })
}

fn start_4_1(data: &Path) -> BackupOutcome {
    let (_store, report) = WorkerStore::open(data, "box", false).unwrap();
    report.backup
}

fn key(data: &Path) -> String {
    fs::read_to_string(data.join(WORKER_KEY_FILENAME)).unwrap()
}

fn snapshot(data: &Path, label: &str) -> PathBuf {
    data.join("backups").join(label)
}

fn snapshot_key(data: &Path, label: &str) -> String {
    key(&snapshot(data, label))
}

/// A folder that 3.x made and 4.0.x upgraded and ran.
fn folder_4_0(data: &Path) {
    fs::write(data.join(WORKER_ID_FILENAME), "client-1").unwrap();
    fs::write(data.join(WORKER_KEY_FILENAME), "key-3x").unwrap();
    assert!(start_4_0(data));
    // The server issues another key while 4.0.x runs, and 4.0.x restarts.
    fs::write(data.join(WORKER_KEY_FILENAME), "key-4.0").unwrap();
    assert!(start_4_0(data));
    assert_eq!(snapshot_key(data, "pre-4.0.0-1"), "key-3x");
}

/// What 4.1 can do while it runs, outside the `WorkerStore`: enrol again, which replaces the
/// key, and pair.
fn enrol_and_pair(data: &Path, new_key: &str) {
    fs::write(data.join(WORKER_KEY_FILENAME), new_key).unwrap();
    reseal_existing(data);
    fs::write(data.join(".identity_key"), "seed").unwrap();
    fs::write(data.join(UI_PIN), "ab".repeat(32)).unwrap();
}

#[test]
fn goes_to_4_1_and_back_twice_with_a_key_rotated_in_between() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder_4_0(data);
    let pre_4_0 = fs::read(snapshot(data, PRE_4_0_BACKUP_NAME).join(MANIFEST_FILENAME)).unwrap();
    let pre_4_0_unchanged = |when: &str| {
        let now = fs::read(snapshot(data, PRE_4_0_BACKUP_NAME).join(MANIFEST_FILENAME)).unwrap();
        assert_eq!(now, pre_4_0, "{when} replaced the pre-4.0.0 snapshot");
    };

    // Up: 4.1 takes its own snapshot although pre-4.0.0 is there.
    assert!(matches!(start_4_1(data), BackupOutcome::Created { .. }));
    assert_eq!(snapshot_key(data, PRE_4_1_BACKUP_NAME), "key-4.0");
    pre_4_0_unchanged("the upgrade");

    // A new key, pairing and restarts keep that snapshot.
    enrol_and_pair(data, "key-paired");
    for _ in 0..2 {
        assert_eq!(start_4_1(data), BackupOutcome::AlreadyExists);
    }
    assert_eq!(snapshot_key(data, PRE_4_1_BACKUP_NAME), "key-4.0");
    pre_4_0_unchanged("a 4.1 restart");

    // Back: the old key returns, and the pin goes.
    restore_worker_backup(data, PRE_4_1_BACKUP_NAME).unwrap();
    assert_eq!(key(data), "key-4.0");
    assert!(!data.join(UI_PIN).exists(), "the pin survived the rollback");
    assert!(!start_4_0(data), "4.0 must keep its pre-4.0.0 snapshot");
    pre_4_0_unchanged("the rollback");

    // 4.0.x gets a new key, then the second upgrade takes a fresh snapshot of it.
    fs::write(data.join(WORKER_KEY_FILENAME), "key-rotated").unwrap();
    assert!(matches!(start_4_1(data), BackupOutcome::Created { .. }));
    assert!(!data.join(UI_PIN).exists());
    assert_eq!(snapshot_key(data, PRE_4_1_BACKUP_NAME), "key-rotated");
    assert_eq!(snapshot_key(data, "pre-4.1.0-1"), "key-4.0");

    enrol_and_pair(data, "key-paired-again");
    assert_eq!(start_4_1(data), BackupOutcome::AlreadyExists);
    restore_worker_backup(data, PRE_4_1_BACKUP_NAME).unwrap();
    assert_eq!(key(data), "key-rotated");
    assert!(!data.join(UI_PIN).exists());
    assert_eq!(
        fs::read_to_string(data.join(WORKER_ID_FILENAME)).unwrap(),
        "client-1"
    );
}

/// 4.0.x did not renew its seal when the server gave the worker another key. The first start of
/// 4.1 must not take that for a 3.x worker: `pre-4.0.0` is the way back to 3.x, by name.
#[test]
fn a_key_that_4_0_saved_without_its_seal_does_not_replace_the_3x_snapshot() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    fs::write(data.join(WORKER_ID_FILENAME), "client-1").unwrap();
    fs::write(data.join(WORKER_KEY_FILENAME), "key-3x").unwrap();
    assert!(start_4_0(data));
    fs::write(data.join(WORKER_KEY_FILENAME), "key-4.0").unwrap();

    assert!(matches!(start_4_1(data), BackupOutcome::Created { .. }));
    assert_eq!(snapshot_key(data, PRE_4_0_BACKUP_NAME), "key-3x");
    assert!(!snapshot(data, "pre-4.0.0-1").exists());
    assert_eq!(snapshot_key(data, PRE_4_1_BACKUP_NAME), "key-4.0");

    // A restart changes neither.
    assert_eq!(start_4_1(data), BackupOutcome::AlreadyExists);
    assert!(!snapshot(data, "pre-4.0.0-1").exists());
}

/// The restore stamp is needed on its own: the key can be the same before and after.
#[test]
fn an_upgrade_after_a_restore_takes_a_fresh_snapshot_even_with_the_same_key() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder_4_0(data);
    start_4_1(data);
    restore_worker_backup(data, PRE_4_1_BACKUP_NAME).unwrap();
    start_4_0(data);
    fs::write(data.join("note"), "written by 4.0").unwrap();
    assert!(matches!(start_4_1(data), BackupOutcome::Created { .. }));
    assert!(
        snapshot(data, PRE_4_1_BACKUP_NAME).join("note").is_file(),
        "the fresh snapshot misses what 4.0 wrote"
    );
}

/// The user started the 4.0 image again without a restore.
#[test]
fn a_key_that_4_0_saved_without_a_restore_is_in_the_next_snapshot() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder_4_0(data);
    start_4_1(data);
    fs::write(data.join(WORKER_KEY_FILENAME), "key-from-4.0-again").unwrap();
    start_4_0(data);
    assert!(matches!(start_4_1(data), BackupOutcome::Created { .. }));
    assert_eq!(
        snapshot_key(data, PRE_4_1_BACKUP_NAME),
        "key-from-4.0-again"
    );
    assert_eq!(snapshot_key(data, "pre-4.1.0-1"), "key-4.0");
}

/// A restore that the 4.0 image did leaves only 4.0's stamp.
#[test]
fn a_restore_by_the_4_0_image_also_makes_the_4_1_snapshot_stale() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder_4_0(data);
    start_4_1(data);
    fs::write(data.join("backups/.restored"), "").unwrap();
    assert!(matches!(start_4_1(data), BackupOutcome::Created { .. }));
}

/// 3.x straight to 4.1: both ways back exist, and going back to 3.x takes the pin away too.
#[test]
fn a_3x_folder_gets_both_snapshots_and_restoring_the_older_one_makes_both_stale() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    fs::write(data.join(WORKER_ID_FILENAME), "client-1").unwrap();
    fs::write(data.join(WORKER_KEY_FILENAME), "key-3x").unwrap();
    start_4_1(data);
    assert_eq!(snapshot_key(data, PRE_4_0_BACKUP_NAME), "key-3x");
    assert_eq!(snapshot_key(data, PRE_4_1_BACKUP_NAME), "key-3x");

    enrol_and_pair(data, "key-paired");
    assert_eq!(start_4_1(data), BackupOutcome::AlreadyExists);
    restore_worker_backup(data, PRE_4_0_BACKUP_NAME).unwrap();
    assert_eq!(key(data), "key-3x");
    assert!(!data.join(UI_PIN).exists());

    fs::write(data.join(WORKER_KEY_FILENAME), "key-3x-new").unwrap();
    start_4_1(data);
    for label in [PRE_4_0_BACKUP_NAME, PRE_4_1_BACKUP_NAME] {
        assert_eq!(snapshot_key(data, label), "key-3x-new", "{label}");
        assert_eq!(snapshot_key(data, &format!("{label}-1")), "key-3x");
    }
}

/// `docs/encryption-key.md` tells users to delete `pre-4.0.0` once they need no way back to 3.x.
#[test]
fn a_deleted_pre_4_0_snapshot_does_not_come_back_with_4_0_data() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder_4_0(data);
    fs::remove_dir_all(snapshot(data, PRE_4_0_BACKUP_NAME)).unwrap();
    start_4_1(data);
    assert!(!snapshot(data, PRE_4_0_BACKUP_NAME).exists());
    assert_eq!(snapshot_key(data, PRE_4_1_BACKUP_NAME), "key-4.0");
}

/// A 4.0 image leaves its stamp, also when `pre-4.0.0` is deleted. One new snapshot is due for it,
/// not one at each restart.
#[test]
fn a_restore_after_a_deleted_pre_4_0_snapshot_costs_one_new_snapshot() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder_4_0(data);
    fs::remove_dir_all(snapshot(data, PRE_4_0_BACKUP_NAME)).unwrap();
    start_4_1(data);
    fs::write(data.join("backups/.restored"), "").unwrap();
    assert!(matches!(start_4_1(data), BackupOutcome::Created { .. }));
    assert!(!snapshot(data, PRE_4_0_BACKUP_NAME).exists());
    assert_eq!(start_4_1(data), BackupOutcome::AlreadyExists);
}

/// A start that is cut off while it renews `pre-4.0.0` leaves that folder without a manifest.
/// The next start makes it again, and the one after that owes nothing.
#[test]
fn a_renewal_of_pre_4_0_that_was_cut_off_is_made_again_once() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder_4_0(data);
    start_4_1(data);
    fs::write(data.join("backups/.restored"), "").unwrap();
    let old = snapshot(data, PRE_4_0_BACKUP_NAME);
    fs::remove_dir_all(&old).unwrap();
    fs::create_dir(&old).unwrap();
    assert!(matches!(start_4_1(data), BackupOutcome::Created { .. }));
    assert_eq!(snapshot_key(data, PRE_4_0_BACKUP_NAME), "key-4.0");
    assert_eq!(start_4_1(data), BackupOutcome::AlreadyExists);
}

/// Cut off a moment earlier: the old snapshot has its archive name already, and the new folder is
/// not there yet. That is not a snapshot which the user deleted.
#[test]
fn a_renewal_of_pre_4_0_cut_off_before_its_new_folder_is_made_again_once() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder_4_0(data);
    start_4_1(data);
    let backups = data.join("backups");
    let renewing = backups.join(RENEWING_4_0_FILENAME);
    fs::write(backups.join(".restored"), "").unwrap();

    // The note comes first: a start that cannot write it leaves the old snapshot in its place.
    fs::create_dir(&renewing).unwrap();
    assert!(WorkerStore::open(data, "box", false).is_err());
    assert!(!backups.join("pre-4.0.0-2").exists());
    assert_eq!(snapshot_key(data, PRE_4_0_BACKUP_NAME), "key-4.0");
    fs::remove_dir(&renewing).unwrap();

    fs::write(&renewing, "").unwrap();
    fs::rename(
        backups.join(PRE_4_0_BACKUP_NAME),
        backups.join("pre-4.0.0-2"),
    )
    .unwrap();
    assert!(matches!(start_4_1(data), BackupOutcome::Created { .. }));
    assert_eq!(snapshot_key(data, PRE_4_0_BACKUP_NAME), "key-4.0");
    assert!(!renewing.exists());
    assert_eq!(start_4_1(data), BackupOutcome::AlreadyExists);
    assert!(!backups.join("pre-4.0.0-3").exists());
}

/// A 4.0 worker that ran on the folder of a paired one does not know the files of 4.1, so its
/// snapshot holds them.
#[test]
fn a_snapshot_of_4_0_that_holds_a_pin_does_not_bring_it_back() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    fs::write(data.join(WORKER_ID_FILENAME), "client-1").unwrap();
    fs::write(data.join(WORKER_KEY_FILENAME), "key-4.0").unwrap();
    fs::write(data.join(UI_PIN), "old pin").unwrap();
    fs::write(data.join(".identity_key"), "old seed").unwrap();
    let mut spec = BackupSpec::worker(data, PRE_4_0_BACKUP_NAME);
    for entry in &mut spec.entries {
        if let EntryKind::Folder { exclude_names, .. } = entry {
            exclude_names.retain(|name| name != UI_PIN && name != ".identity_key");
        }
    }
    let lock = MigrateLock::try_acquire(data).unwrap();
    create_pre_upgrade_backup(&spec, &lock).unwrap();
    drop(lock);
    let old = snapshot(data, PRE_4_0_BACKUP_NAME);
    assert!(old.join(UI_PIN).exists() && old.join(".identity_key").exists());

    fs::write(data.join(UI_PIN), "new pin").unwrap();
    fs::write(data.join(".identity_key"), "new seed").unwrap();
    restore_worker_backup(data, PRE_4_0_BACKUP_NAME).unwrap();
    assert!(!data.join(UI_PIN).exists());
    assert_eq!(
        fs::read_to_string(data.join(".identity_key")).unwrap(),
        "new seed"
    );
    assert_eq!(key(data), "key-4.0");
}

/// The files of 4.1 stay out of a snapshot, so a restore cannot bring an old identity back.
#[test]
fn a_snapshot_never_holds_the_pin_or_the_identity() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder_4_0(data);
    for name in cashpilot_backup::WORKER_4_1_FILENAMES {
        fs::write(data.join(name), "4.1").unwrap();
    }
    start_4_1(data);
    let snapshot = snapshot(data, PRE_4_1_BACKUP_NAME);
    for name in cashpilot_backup::WORKER_4_1_FILENAMES {
        assert!(!snapshot.join(name).exists(), "{name}");
    }
    restore_worker_backup(data, PRE_4_1_BACKUP_NAME).unwrap();
    assert!(!data.join(UI_PIN).exists());
    assert!(data.join(".identity_key").exists(), "only the pin goes");
}

/// A new account ID is this worker's own write: it must not cost the snapshot of 4.0.
#[test]
fn own_account_ids_keep_the_snapshot() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    folder_4_0(data);
    let (store, _) = WorkerStore::open(data, "box", false).unwrap();
    store.node_account_id("mysterium", 1).unwrap();
    drop(store);
    assert_eq!(start_4_1(data), BackupOutcome::AlreadyExists);
    restore_worker_backup(data, PRE_4_1_BACKUP_NAME).unwrap();
    assert!(!data.join(NODE_ACCOUNTS_DB_FILENAME).exists());
}
