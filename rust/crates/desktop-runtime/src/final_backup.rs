//! The final pre-3.0.0 snapshot the takeover writes (B17c c2, `DESKTOP.md` B12).
//!
//! The takeover writes it after Step 6 has stopped the old helper, so no 2.x process can
//! still write the folder while it is copied. The shared `cashpilot-backup` module does the
//! copy: every payload file first, synced, then `manifest.json` last. A crash before the
//! manifest leaves a folder without one, which the admission check reads as incomplete and
//! the next start redoes. The manifest type is the one `cashpilot-backup` owns, so this
//! writer, the admission check ([`crate::upgrade::inspect_pre_300_backup_with_manifest`])
//! and `cashpilot_backup::restore_backup` read the same format.
//!
//! Before the takeover goes on, [`verify_snapshot_restores`] restores the snapshot into a
//! scratch folder with `cashpilot_backup::restore_backup` and checks every restored file
//! against the manifest. A snapshot that does not restore refuses the takeover.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use cashpilot_backup::{
    BackupManifest, BackupOutcome, BackupRole, BackupSpec, EntryKind, MIGRATE_LOCK_FILENAME,
    MigrateLock, RESTORE_IN_PROGRESS_FILENAME, estimate_backup_bytes,
};
use cashpilot_store_desktop::DATABASE_NAME;
use sha2::{Digest, Sha256};

use crate::config::{CONFIG_LOCK_FILE, PAIRING_LOCK_FILE};
use crate::paths::ERASE_MARKER_FILE;
use crate::takeover::{TAKEOVER_LOCK_FILE, TAKEOVER_RUN_DIR};
use crate::upgrade::{BACKUP_DIR_NAME, BACKUP_MANIFEST_FILE};

/// The scratch folder, under `.takeover.run`, where the snapshot is test-restored.
pub const RESTORE_CHECK_DIR: &str = "restore-check";

/// Top-level names of the app folder the snapshot leaves out. Everything else in the
/// folder, at any depth, is copied.
/// - `backups`: the snapshots themselves.
/// - `.migrate.lock`, `.restore-in-progress`: the shared module's own lock and marker.
/// - `.takeover.lock`, `.takeover.run`: this takeover's lock and run state.
/// - the erase marker: `--uninstall-cleanup --delete-data` owns it.
/// - `logs`: the running 3.0 process writes its own log there while the copy runs;
///   nothing in it is state a rollback needs.
pub fn excluded_top_level_names() -> Vec<String> {
    vec![
        "backups".to_owned(),
        MIGRATE_LOCK_FILENAME.to_owned(),
        RESTORE_IN_PROGRESS_FILENAME.to_owned(),
        TAKEOVER_LOCK_FILE.to_owned(),
        TAKEOVER_RUN_DIR.to_owned(),
        ERASE_MARKER_FILE.to_owned(),
        "logs".to_owned(),
    ]
}

/// The [`BackupSpec`] of the final pre-3.0.0 snapshot: the Accounts database through the
/// SQLite backup API (so its WAL comes along), and every other file of the app folder.
/// `source_app_version` is the 2.x helper record's version when one is known.
pub fn final_snapshot_spec(app_dir: &Path, source_app_version: Option<&str>) -> BackupSpec {
    BackupSpec {
        root: app_dir.to_path_buf(),
        label: BACKUP_DIR_NAME.to_owned(),
        entries: vec![
            EntryKind::SqliteFile(format!("data/{DATABASE_NAME}")),
            EntryKind::Folder {
                rel_path: String::new(),
                recursive: true,
                exclude_names: excluded_top_level_names(),
                exclude_prefixes: Vec::new(),
            },
        ],
        // A Desktop snapshot is never skipped for a schema version: 2.x and 3.0 share one.
        skip_if_user_version_at_least: None,
        allow_target_version_backup: false,
        source_app_version: source_app_version.map(str::to_owned),
        role: Some(BackupRole::Desktop),
    }
}

/// Every lock file of the data folder. A lock file holds no data, and Windows lets nobody
/// read a file while it is locked, not even the process that holds the lock: whatever reads
/// the whole folder leaves these out.
pub const LOCK_FILES: [&str; 5] = [
    MIGRATE_LOCK_FILENAME,
    TAKEOVER_LOCK_FILE,
    CONFIG_LOCK_FILE,
    PAIRING_LOCK_FILE,
    "data/.client_id.lock",
];

/// What a copy of the app folder leaves out, as paths from that folder. Everything else in
/// it, at any depth, is copied.
/// - `backups`: the copies themselves.
/// - [`LOCK_FILES`].
/// - `.restore-in-progress`: the shared module's own marker.
/// - `.takeover.run`: this takeover's run state.
/// - the erase marker: `--uninstall-cleanup --delete-data` owns it.
/// - `logs`: the running 3.0 process writes its own log there while the copy runs;
///   nothing in it is state a rollback needs.
pub fn excluded_names() -> Vec<String> {
    [
        "backups",
        RESTORE_IN_PROGRESS_FILENAME,
        TAKEOVER_RUN_DIR,
        ERASE_MARKER_FILE,
        "logs",
    ]
    .into_iter()
    .chain(LOCK_FILES)
    .map(str::to_owned)
    .collect()
}

/// Files of a copy that belong to the computer as it was then, and must not go into a folder
/// that is restored by hand: they name running programs, or are the copy's own.
pub const NOT_TO_RESTORE: [&str; 5] = [
    "manifest.json",
    "helper-version",
    "helper-run.json",
    "data/takeover.json",
    "data/takeover.log",
];

/// The copy with the name `label`: the Accounts database through the SQLite backup API, so
/// its WAL comes along, and every other file of the app folder. `source_app_version` is
/// the version the old helper recorded.
pub fn final_snapshot_spec_for(
    app_dir: &Path,
    label: &str,
    source_app_version: Option<&str>,
) -> BackupSpec {
    BackupSpec {
        root: app_dir.to_path_buf(),
        label: label.to_owned(),
        entries: vec![
            EntryKind::SqliteFile(format!("data/{DATABASE_NAME}")),
            EntryKind::Folder {
                rel_path: String::new(),
                recursive: true,
                exclude_names: excluded_names(),
                exclude_prefixes: Vec::new(),
            },
        ],
        // A Desktop copy is never skipped for a schema version: 2.x and 3.0 share one.
        skip_if_user_version_at_least: None,
        allow_target_version_backup: false,
        source_app_version: source_app_version.map(str::to_owned),
        role: Some(BackupRole::Desktop),
    }
}

/// Free bytes the snapshot needs at its peak: the snapshot itself, the scratch copy of it
/// the restore check reads, and the `*.restore.tmp` staging copy `restore_backup` writes
/// before it commits. All three exist at once until the check removes its scratch folder.
/// The estimate covers every file the snapshot takes, so a large file outside `data/`
/// counts three times too.
pub fn required_snapshot_bytes(app_dir: &Path) -> Result<u64, String> {
    let spec = final_snapshot_spec(app_dir, None);
    estimate_backup_bytes(&spec)
        .map(|bytes| bytes.saturating_mul(3))
        .map_err(|e| format!("cannot estimate the size of the pre-3.0.0 backup: {e}"))
}

/// How [`write_final_snapshot`] failed. Each maps to the takeover's refusal reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotError {
    /// The snapshot could not be written (`backup_failed`).
    Write(String),
    /// The snapshot was written but does not verify or restore (`corrupt_backup`).
    Verify(String),
}

/// Write the final pre-3.0.0 snapshot under `lock`. The caller must have stopped every
/// old helper first. An existing complete snapshot is never overwritten: the shared module
/// returns `AlreadyExists` for it, and a corrupt one is an error, never replaced.
pub fn write_final_snapshot(
    app_dir: &Path,
    lock: &MigrateLock,
    source_app_version: Option<&str>,
    #[cfg(feature = "fault-injection")] fault: Option<cashpilot_backup::BackupFault>,
) -> Result<BackupOutcome, SnapshotError> {
    let spec = final_snapshot_spec(app_dir, source_app_version);
    #[cfg(feature = "fault-injection")]
    let written = cashpilot_backup::create_pre_upgrade_backup_with_hooks(&spec, lock, fault, None);
    #[cfg(not(feature = "fault-injection"))]
    let written = cashpilot_backup::create_pre_upgrade_backup(&spec, lock);
    written.map_err(|e| match e {
        cashpilot_backup::PreUpgradeError::CorruptBackup(msg) => {
            SnapshotError::Verify(format!("the existing pre-3.0.0 backup is damaged: {msg}"))
        }
        other => SnapshotError::Write(format!("cannot write the pre-3.0.0 backup: {other}")),
    })
}

/// Restore the snapshot `manifest` describes into a scratch folder with the shared
/// `restore_backup`, and check every restored file against the manifest's SHA-256 and
/// every restored database with SQLite's `quick_check`. The scratch folder is removed
/// on every path. `Err` holds the refusal text.
pub fn verify_snapshot_restores(app_dir: &Path, manifest: &BackupManifest) -> Result<(), String> {
    let scratch = app_dir.join(TAKEOVER_RUN_DIR).join(RESTORE_CHECK_DIR);
    remove_scratch(&scratch)?;
    let result = restore_into_scratch(app_dir, &scratch, manifest);
    let cleaned = remove_scratch(&scratch);
    result?;
    cleaned
}

fn remove_scratch(scratch: &Path) -> Result<(), String> {
    match fs::remove_dir_all(scratch) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "cannot remove the restore check folder {}: {e}",
            scratch.display()
        )),
    }
}

fn restore_into_scratch(
    app_dir: &Path,
    scratch: &Path,
    manifest: &BackupManifest,
) -> Result<(), String> {
    let src_dir = app_dir.join("backups").join(BACKUP_DIR_NAME);
    let dst_dir = scratch.join("backups").join(BACKUP_DIR_NAME);
    fs::create_dir_all(&dst_dir)
        .map_err(|e| format!("cannot create {}: {e}", dst_dir.display()))?;
    // Copy exactly what the manifest lists, plus the manifest itself: the restore reads
    // nothing else.
    let mut names: Vec<&str> = manifest.files.keys().map(String::as_str).collect();
    names.push(BACKUP_MANIFEST_FILE);
    for rel in names {
        let from = src_dir.join(rel);
        let to = dst_dir.join(rel);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        fs::copy(&from, &to)
            .map_err(|e| format!("cannot copy {} for the restore check: {e}", from.display()))?;
    }
    let restored = cashpilot_backup::restore_backup(scratch, BACKUP_DIR_NAME)
        .map_err(|e| format!("the pre-3.0.0 backup does not restore: {e}"))?;
    if &restored != manifest {
        return Err(
            "the pre-3.0.0 backup restored a manifest other than the one checked".to_owned(),
        );
    }
    for (rel, expected) in &manifest.files {
        let path = scratch.join(rel);
        let actual = sha256_path(&path)?;
        if &actual != expected {
            return Err(format!(
                "the pre-3.0.0 backup restored {rel} with other content than its manifest records"
            ));
        }
    }
    for rel in &manifest.sqlite_files {
        quick_check(&scratch.join(rel))?;
    }
    Ok(())
}

/// Every file of `manifest` is in `root` with the content it names, and every database in it
/// passes SQLite's own check.
pub(crate) fn check_restored_files(root: &Path, manifest: &BackupManifest) -> Result<(), String> {
    for (rel, expected) in &manifest.files {
        let path = root.join(rel);
        let actual = sha256_path(&path)?;
        if &actual != expected {
            return Err(format!(
                "{rel} was restored with other content than the manifest of the copy records"
            ));
        }
    }
    for rel in &manifest.sqlite_files {
        quick_check(&root.join(rel))?;
    }
    Ok(())
}

fn sha256_path(path: &Path) -> Result<String, String> {
    let bytes =
        fs::read(path).map_err(|e| format!("cannot read restored {}: {e}", path.display()))?;
    let digest = Sha256::digest(&bytes);
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn quick_check(db: &PathBuf) -> Result<(), String> {
    let conn = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("the restored database {} does not open: {e}", db.display()))?;
    let verdict: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(|e| {
            format!(
                "the restored database {} cannot be checked: {e}",
                db.display()
            )
        })?;
    if verdict != "ok" {
        return Err(format!(
            "the restored database {} fails SQLite's quick_check: {verdict}",
            db.display()
        ));
    }
    Ok(())
}
