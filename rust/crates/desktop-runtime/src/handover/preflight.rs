//! Everything a copy and an update need, tried before the old version is touched.
//!
//! What can fail and stay failed is found here, while background earning still runs. The
//! old version may write during these checks, so nothing here replaces the copy's own test.

use super::Stop;
use super::start::temp_folder_stop;
use super::texts;
use super::update::key_stop;
use super::work::{self, FreeBytes};
use crate::client_id::CLIENT_ID_FILE;
use crate::config::CONFIG_LOCK_FILE;
use crate::final_backup::final_snapshot_spec_for;
use crate::keychain::{KeychainBackend, preflight_master_key_full_scan};
use crate::upgrade::{
    ReadError, ReadOnlyDbGuard, is_no_room, no_room_error, open_db_readonly_without_sidecars,
};
use cashpilot_backup::PreUpgradeError;
use cashpilot_store_desktop::{DATABASE_NAME, Error as StoreError, Store};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub struct Preflight<'a> {
    pub app_dir: &'a Path,
    /// `None`: the key is not asked for.
    pub keychain: Option<&'a dyn KeychainBackend>,
    pub free: FreeBytes<'a>,
    /// `--check` reads only: it removes no abandoned folder and does not try a write.
    pub read_only: bool,
}

/// Refuse now what would stop the copy or the update later. No key is created.
pub fn check(p: &Preflight<'_>) -> Result<(), Stop> {
    // First, and without a look at the free room: what an earlier try left may be what
    // fills the disk.
    if p.read_only {
        let reclaimable = work::reclaimable_bytes(p.app_dir).unwrap_or(0);
        let free = |path: &Path| Ok((p.free)(path)?.saturating_add(reclaimable));
        work::check_room(p.app_dir, &free, &[])?;
    } else {
        let kept = work::remove_abandoned(p.app_dir)?;
        work::check_room(p.app_dir, p.free, &kept)?;
    }
    cashpilot_backup::check_source_readable(&final_snapshot_spec_for(p.app_dir, "check", None))
        .map_err(|e| match e {
            PreUpgradeError::Io(e) => Stop::new(
                "source_unreadable",
                e.to_string(),
                texts::named_file_unreadable(),
            ),
            other => Stop::new(
                "source_unreadable",
                other.to_string(),
                texts::named_file_does_not_fit(),
            ),
        })?;
    check_write_access(p.app_dir)?;
    check_database_and_key(p)?;
    if p.read_only {
        return Ok(());
    }
    work::probe(p.app_dir)
}

/// The files the update writes in place. Opening them changes nothing, and this process has
/// no database open yet, so closing them drops no lock of SQLite.
fn check_write_access(app_dir: &Path) -> Result<(), Stop> {
    let database = format!("data/{DATABASE_NAME}");
    for name in [
        format!("{database}-wal"),
        format!("{database}-shm"),
        format!("{database}-journal"),
        database,
        CONFIG_LOCK_FILE.to_owned(),
        format!("data/{CLIENT_ID_FILE}.lock"),
    ] {
        let path = app_dir.join(name);
        match fs::OpenOptions::new().write(true).open(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                return Err(Stop::new(
                    "backup_failed",
                    format!("cannot write {}: {e}", path.display()),
                    texts::named_file_not_written(),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Every database that goes into the copy is read once, in a private copy. A damaged page
/// would otherwise show only in the copy, when the old version is already stopped.
fn check_database_and_key(p: &Preflight<'_>) -> Result<(), Stop> {
    let ours = p.app_dir.join("data").join(DATABASE_NAME);
    let spec = final_snapshot_spec_for(p.app_dir, "check", None);
    // The list has resolved paths, and the data folder may be reached through a link.
    let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let main = real(&ours);
    for path in cashpilot_backup::databases_in(&spec)
        .map_err(|e| unreadable(&ours, &e.to_string()))?
        .iter()
        .filter(|path| real(path) != main)
    {
        open_whole(path)?;
    }
    let guard = match fs::symlink_metadata(&ours) {
        Ok(meta) if meta.len() > 0 => {
            let guard = open_whole(&ours)?;
            crate::fault::reached("validate", &ours)
                .map_err(|_| StoreError::Sqlite(no_room_error()))
                .and_then(|()| Store::validate_accounts_readonly(guard.connection()))
                .map_err(|e| match &e {
                    StoreError::Sqlite(err) if is_no_room(err) => temp_folder_stop(&e.to_string()),
                    _ => unreadable(&ours, &e.to_string()),
                })?;
            Some(guard)
        }
        Ok(_) => None,
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(unreadable(&ours, &e.to_string())),
    };
    let Some(keychain) = p.keychain else {
        return Ok(());
    };
    preflight_master_key_full_scan(
        keychain,
        p.app_dir,
        guard.as_ref().map(ReadOnlyDbGuard::connection),
    )
    .map(drop)
    .map_err(|e| key_stop(&e))
}

/// A private copy of the database at `path`, with every page of it read.
fn open_whole(path: &Path) -> Result<ReadOnlyDbGuard, Stop> {
    let guard = open_db_readonly_without_sidecars(path).map_err(|e| match e {
        ReadError::Scratch(why) => temp_folder_stop(&why),
        ReadError::Unsupported(why) | ReadError::Failed(why) => unreadable(path, &why),
    })?;
    let found: String = guard
        .connection()
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(|e| match is_no_room(&e) {
            true => temp_folder_stop(&e.to_string()),
            false => unreadable(path, &e.to_string()),
        })?;
    if found != "ok" {
        return Err(unreadable(
            path,
            &format!("the database is damaged: {found}"),
        ));
    }
    Ok(guard)
}

fn unreadable(path: &Path, why: &str) -> Stop {
    Stop::new(
        "database_unreadable",
        format!("{}: {why}", path.display()),
        texts::database_is_damaged(path),
    )
}
