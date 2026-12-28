//! What a copy of the data folder holds, and the check that it restores.

use std::fs;
use std::path::{Path, PathBuf};

use cashpilot_backup::{
    BackupManifest, BackupRole, BackupSpec, EntryKind, MIGRATE_LOCK_FILENAME,
    RESTORE_IN_PROGRESS_FILENAME,
};
use cashpilot_store_desktop::DATABASE_NAME;
use sha2::{Digest, Sha256};

use crate::config::{CONFIG_LOCK_FILE, PAIRING_LOCK_FILE};
use crate::paths::ERASE_MARKER_FILE;
use crate::takeover::{TAKEOVER_LOCK_FILE, TAKEOVER_RUN_DIR};
use crate::turn::{HELPER_LOCK_FILE, WINDOW_LOCK_FILE, WORK_LOCK_FILE};

/// Every lock file of the data folder. A lock file holds no data, and Windows lets nobody
/// read a file while it is locked, not even the process that holds the lock: whatever reads
/// the whole folder leaves these out.
pub const LOCK_FILES: [&str; 15] = [
    MIGRATE_LOCK_FILENAME,
    TAKEOVER_LOCK_FILE,
    HELPER_LOCK_FILE,
    WINDOW_LOCK_FILE,
    WORK_LOCK_FILE,
    CONFIG_LOCK_FILE,
    PAIRING_LOCK_FILE,
    "data/.client_id.lock",
    "data/image_updates.lock",
    "data/account-import.lock",
    "data/ipgeo.lock",
    "data/ipquality.lock",
    "data/heartbeat.lock",
    // This version has it in the app folder, the older app in `data`.
    "heartbeat.lock",
    "server-commands-firewall.json.lock",
];

/// The folder of the locks of the services ([`crate::service_lock`]), which are lock files too.
pub const LOCK_FOLDER: &str = "data/locks";

/// What a copy of the app folder leaves out, as paths from that folder. Everything else in
/// it, at any depth, is copied.
/// - `backups`: the copies themselves.
/// - [`LOCK_FILES`] and [`LOCK_FOLDER`].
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
        LOCK_FOLDER,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service_lock::ServiceLocks;

    /// Windows lets nobody read a locked file, and a takeover copies the folder while services
    /// can be locked. So the copy must not even open one.
    #[test]
    fn a_copy_leaves_out_every_lock() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("data")).unwrap();
        fs::write(dir.path().join("config.json"), b"{}").unwrap();
        let locks = ServiceLocks::new(dir.path());
        let _held = locks.try_lock("mysterium").unwrap();
        let _list = locks.lock_list(std::time::Duration::ZERO).unwrap();
        for file in LOCK_FILES {
            fs::write(dir.path().join(file), b"").unwrap();
        }
        #[cfg(unix)]
        for file in LOCK_FILES
            .into_iter()
            .chain(["data/locks/mysterium.lock", "data/locks/_native-list.lock"])
        {
            use std::os::unix::fs::PermissionsExt;
            let none = fs::Permissions::from_mode(0o000);
            fs::set_permissions(dir.path().join(file), none).unwrap();
        }
        let spec = final_snapshot_spec_for(dir.path(), "check", None);
        cashpilot_backup::check_source_readable(&spec).unwrap();
        // The same check does find a file that nobody can read. Root can read each file.
        #[cfg(unix)]
        #[allow(unsafe_code)]
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let none = fs::Permissions::from_mode(0o000);
            fs::set_permissions(dir.path().join("config.json"), none).unwrap();
            cashpilot_backup::check_source_readable(&spec).unwrap_err();
        }
    }
}
