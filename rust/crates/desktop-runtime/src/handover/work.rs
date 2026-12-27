//! The work folder: where the copy is made and tested before it gets its final name.
//!
//! Everything half done lives in `.takeover.run/copy-<number>/`. The file `owner` in it holds
//! the same number, so a later start knows the folder is ours and may remove it. `owner` is
//! written first and removed last: a kill at any time leaves either an empty folder, or one
//! that still proves whose it is. The user's files go into the folder `root` in it, so none of
//! them can take the place of `owner`, whatever its name is.
//!
//! A copy with its final name, `backups/handover-<number>-<time>`, is never changed, replaced,
//! renamed or removed here.

use super::Stop;
use super::texts;
use crate::client_id::CLIENT_ID_FILE;
use crate::config::CONFIG_FILE;
use crate::crypto::{create_private_dir, publish_folder, sync_folder};
use crate::final_backup::final_snapshot_spec_for;
use crate::helper::HELPER_RECORD_FILE;
use crate::takeover::{TAKEOVER_RUN_DIR, TAKEOVER_STATE_REL, required_takeover_disk_bytes};
use cashpilot_backup::{BackupManifest, MigrateLock, PreUpgradeError};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

const OWNER_FILE: &str = "owner";
/// The folder in the work folder that holds the copy, in `backups/`, and what it restores.
const RESTORE_ROOT: &str = "root";
const WORK_PREFIX: &str = "copy-";
/// The name the work folder has while it is tried out in `backups/`.
const PROBE_PREFIX: &str = ".probe-";
/// Written and removed by every probe. A kill can leave it; it does not count as data.
const PROBE_FILE: &str = ".takeover-probe.tmp";
const COPY_PREFIX: &str = "handover-";

/// The free bytes at a path; tests give their own.
pub type FreeBytes<'a> = &'a dyn Fn(&Path) -> Result<u64, String>;

/// A copy under its final name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedCopy {
    pub path: PathBuf,
    pub manifest: BackupManifest,
    /// `false` when an equal copy was there already and was used again.
    pub is_new: bool,
}

/// A folder of ours in `.takeover.run/` or `backups/`, by its name.
struct Candidate {
    path: PathBuf,
    number: String,
}

fn candidates(app_dir: &Path) -> io::Result<Vec<Candidate>> {
    let mut found = Vec::new();
    for (parent, prefix) in [
        (app_dir.join(TAKEOVER_RUN_DIR), WORK_PREFIX),
        (app_dir.join("backups"), PROBE_PREFIX),
    ] {
        let entries = match fs::read_dir(&parent) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(in_path(&parent, &e)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| in_path(&parent, &e))?;
            let name = entry.file_name();
            let Some(number) = name.to_str().and_then(|n| n.strip_prefix(prefix)) else {
                continue;
            };
            let meta =
                fs::symlink_metadata(entry.path()).map_err(|e| in_path(&entry.path(), &e))?;
            if meta.is_dir() && !super::folder::is_link(&meta) {
                found.push(Candidate {
                    number: number.to_owned(),
                    path: entry.path(),
                });
            }
        }
    }
    Ok(found)
}

impl Candidate {
    /// Whether this folder is ours to remove: `owner` holds its number. Without that, only a
    /// folder in which nothing but an unfinished `owner` was ever written.
    fn is_ours(&self) -> io::Result<bool> {
        let owner = match crate::crypto::read_regular_file_nonblocking(&self.path.join(OWNER_FILE))
        {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            Err(e) if e.kind() == ErrorKind::InvalidData => return Ok(false),
            Err(e) => return Err(in_path(&self.path, &e)),
        };
        if !self.number.is_empty() && owner == self.number {
            return Ok(true);
        }
        let mut only_owner = true;
        for entry in fs::read_dir(&self.path).map_err(|e| in_path(&self.path, &e))? {
            only_owner &= entry.map_err(|e| in_path(&self.path, &e))?.file_name() == OWNER_FILE;
        }
        Ok(only_owner && self.number.starts_with(&owner))
    }
}

/// Remove the work folders and probes an earlier start left behind. Nothing here needs free
/// room, so it comes before every check that can fail for lack of it. Folders with such a
/// name that are not proven ours stay, and are returned.
pub fn remove_abandoned(app_dir: &Path) -> Result<Vec<PathBuf>, Stop> {
    let mut kept = Vec::new();
    let mut run = || -> io::Result<()> {
        for dir in [app_dir.to_path_buf(), app_dir.join("data")] {
            match fs::remove_file(dir.join(PROBE_FILE)) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(in_path(&dir, &e)),
                _ => {}
            }
        }
        for found in candidates(app_dir)? {
            if found.is_ours()? {
                remove_work_folder(&found.path)?;
            } else {
                kept.push(found.path);
            }
        }
        Ok(())
    };
    run().map_err(|e| {
        Stop::new(
            "backup_failed",
            format!("a folder of an earlier try cannot be removed: {e}"),
            texts::data_folder_not_written(),
        )
    })?;
    Ok(kept)
}

/// The bytes [`remove_abandoned`] would free. `--check` shows them and removes nothing.
pub fn reclaimable_bytes(app_dir: &Path) -> Result<u64, String> {
    let mut total = 0;
    for found in candidates(app_dir).map_err(|e| e.to_string())? {
        if found.is_ours().map_err(|e| e.to_string())? {
            total += tree_bytes(&found.path).map_err(|e| e.to_string())?;
        }
    }
    Ok(total)
}

fn tree_bytes(dir: &Path) -> io::Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        total += if meta.is_dir() {
            tree_bytes(&entry.path())?
        } else {
            meta.len()
        };
    }
    Ok(total)
}

/// Remove a folder of ours, `owner` last.
fn remove_work_folder(dir: &Path) -> io::Result<()> {
    crate::fault::reached("remove", dir)?;
    for entry in fs::read_dir(dir).map_err(|e| in_path(dir, &e))? {
        let entry = entry.map_err(|e| in_path(dir, &e))?;
        if entry.file_name() != OWNER_FILE {
            remove_any(&entry.path())?;
            crate::fault::reached("removed", &entry.path())?;
        }
    }
    match fs::remove_file(dir.join(OWNER_FILE)) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(in_path(dir, &e)),
        _ => {}
    }
    crate::fault::reached("removed", &dir.join(OWNER_FILE))?;
    fs::remove_dir(dir).map_err(|e| in_path(dir, &e))
}

/// Remove a file, a link (never what it points to) or a folder with its content.
fn remove_any(path: &Path) -> io::Result<()> {
    let is_dir = fs::symlink_metadata(path)
        .map_err(|e| in_path(path, &e))?
        .is_dir();
    if is_dir {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
    .map_err(|e| in_path(path, &e))
}

/// The bytes one attempt needs: the copy, its test restore, and the update itself. WAL files
/// count. Publishing removes the test restore before the update needs its own room.
pub fn needed_bytes(app_dir: &Path) -> Result<u64, String> {
    let one_copy = cashpilot_backup::estimate_backup_bytes(&final_snapshot_spec_for(
        app_dir,
        COPY_PREFIX,
        None,
    ))
    .map_err(|e| format!("cannot read the size of {}: {e}", app_dir.display()))?;
    Ok(one_copy
        .saturating_mul(2)
        .saturating_add(required_takeover_disk_bytes(app_dir)))
}

/// Refuse when there is no room for one attempt. `kept` are the folders
/// [`remove_abandoned`] did not dare to remove; they may be what fills the disk.
pub fn check_room(app_dir: &Path, free: FreeBytes<'_>, kept: &[PathBuf]) -> Result<(), Stop> {
    let read = || -> Result<(u64, u64), String> { Ok((needed_bytes(app_dir)?, free(app_dir)?)) };
    let (needed, free) = read().map_err(|e| {
        Stop::new(
            "insufficient_disk_space",
            format!("the free room on the disk is not known: {e}"),
            texts::data_folder_unreadable(),
        )
    })?;
    if free >= needed {
        return Ok(());
    }
    Err(Stop::new(
        "insufficient_disk_space",
        format!(
            "the disk of {} has {} free, and a safe update needs {}",
            app_dir.display(),
            megabytes(free),
            megabytes(needed)
        ),
        texts::make_room(
            &megabytes(needed - free),
            COPY_PREFIX,
            &app_dir.join("backups"),
            kept,
        ),
    ))
}

/// Rounded up: a number the user can act on is never too small.
fn megabytes(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(1_000_000))
}

/// Do in the real places what the copy and the update will need: add and remove a file in the
/// data folder and in `data/`, make a private folder, write and sync a file in it, move the
/// folder into `backups/` and back. It leaves nothing behind.
pub fn probe(app_dir: &Path) -> Result<(), Stop> {
    for dir in [app_dir.to_path_buf(), app_dir.join("data")] {
        let tried = dir.join(PROBE_FILE);
        let replace = || -> io::Result<()> {
            if !dir.is_dir() {
                return Ok(());
            }
            write_new_synced(&tried, b"probe")?;
            fs::remove_file(&tried)
        };
        replace().map_err(|e| write_stop(app_dir, &in_path(&tried, &e)))?;
    }
    let work = WorkFolder::create(app_dir)?;
    let tried = app_dir
        .join("backups")
        .join(format!("{PROBE_PREFIX}{}", work.number));
    let run = || -> io::Result<()> {
        make_backups_folder(app_dir)?;
        write_new_synced(&work.path.join("probe"), b"probe")?;
        publish_folder(&work.path, &tried).map_err(|e| in_path(&tried, &e))?;
        sync_folder(&app_dir.join("backups"))?;
        publish_folder(&tried, &work.path).map_err(|e| in_path(&work.path, &e))
    };
    let result = run();
    if result.is_err() && fs::symlink_metadata(&tried).is_ok() {
        // The way back failed: the folder still carries its `owner`, so it can go here.
        let _ = remove_work_folder(&tried);
    }
    result.map_err(|e| write_stop(app_dir, &e))?;
    work.remove()
}

fn make_backups_folder(app_dir: &Path) -> io::Result<()> {
    let backups = app_dir.join("backups");
    match create_private_dir(&backups) {
        Ok(()) => sync_folder(app_dir),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(in_path(&backups, &e)),
    }
}

/// Create a file that must be new, and sync it.
fn write_new_synced(path: &Path, data: &[u8]) -> io::Result<()> {
    crate::fault::reached("write", path)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| in_path(path, &e))?;
    file.write_all(data)
        .and_then(|()| file.sync_all())
        .map_err(|e| in_path(path, &e))
}

/// A new folder for the private files of one step. The caller removes it; after a kill the
/// next start does.
pub fn private_folder(app_dir: &Path) -> Result<WorkFolder, Stop> {
    WorkFolder::create(app_dir)
}

/// Keep `files` of the folder `from` in the new folder `backups/<name>`, and read them back. An
/// equal folder with that name is used again. One with other files is damaged: it stays, and the new
/// one gets a number.
pub(super) fn keep_files(
    app_dir: &Path,
    name: &str,
    from: &Path,
    files: &BTreeMap<String, String>,
) -> Result<(), Stop> {
    // A link leads to files that others can change or take away, so it is no copy.
    let is_real = |folder: &Path| {
        fs::symlink_metadata(folder)
            .is_ok_and(|meta| meta.is_dir() && !super::folder::is_link(&meta))
    };
    // The same goes for a file in it with a second name, and for one that `from` leads to.
    let is_its_own = |file: &Path, name: &str| {
        fs::symlink_metadata(file).is_ok_and(|meta| !super::folder::is_link(&meta))
            && super::folder::link_count(file).is_ok_and(|names| names <= 1)
            && fs::canonicalize(file)
                .is_ok_and(|kept| !fs::canonicalize(from.join(name)).is_ok_and(|used| used == kept))
    };
    let holds_them = |folder: &Path| {
        is_real(folder)
            && files.iter().all(|(name, text)| {
                let file = folder.join(name);
                is_its_own(&file, name)
                    && crate::crypto::read_regular_file_nonblocking(&file)
                        .is_ok_and(|kept| kept == *text)
            })
    };
    let failed = |e: io::Error| write_stop(app_dir, &e);
    let backups = app_dir.join("backups");
    let mut kept = backups.join(name);
    let mut number = 1;
    while fs::symlink_metadata(&kept).is_ok() {
        if holds_them(&kept) {
            // An earlier start may have been cut off between the rename and its sync.
            return sync_folder(&backups).map_err(failed);
        }
        number += 1;
        kept = backups.join(format!("{name}-{number}"));
    }
    let work = WorkFolder::create(app_dir)?;
    let write = || -> io::Result<()> {
        let staged = work.path.join(RESTORE_ROOT);
        create_private_dir(&staged).map_err(|e| in_path(&staged, &e))?;
        for (name, text) in files {
            write_new_synced(&staged.join(name), text.as_bytes())?;
        }
        // It leaves the private work folder, so its access is its own and not that of a parent.
        crate::crypto::make_folder_private(&staged)?;
        sync_folder(&staged)?;
        make_backups_folder(app_dir)?;
        publish_folder(&staged, &kept).map_err(|e| in_path(&kept, &e))?;
        sync_folder(&backups)?;
        match holds_them(&kept) {
            true => Ok(()),
            false => Err(io::Error::other(format!(
                "{} does not hold what was written",
                kept.display()
            ))),
        }
    };
    let written = write().map_err(failed);
    // If it stays, the next start removes it.
    let removed = work.remove();
    written.and(removed)
}

/// Our work folder, with its proof inside.
pub struct WorkFolder {
    path: PathBuf,
    number: String,
}

impl WorkFolder {
    fn create(app_dir: &Path) -> Result<Self, Stop> {
        let make = || -> io::Result<Self> {
            let run = app_dir.join(TAKEOVER_RUN_DIR);
            match create_private_dir(&run) {
                Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(in_path(&run, &e)),
                _ => {}
            }
            let mut bytes = [0u8; 8];
            getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
            let number: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            let path = run.join(format!("{WORK_PREFIX}{number}"));
            create_private_dir(&path).map_err(|e| in_path(&path, &e))?;
            // The proof is on the disk before anything that needs it.
            write_new_synced(&path.join(OWNER_FILE), number.as_bytes())?;
            sync_folder(&path)?;
            sync_folder(&run)?;
            Ok(Self { path, number })
        };
        make().map_err(|e| write_stop(app_dir, &e))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn remove(self) -> Result<(), Stop> {
        remove_work_folder(&self.path).map_err(|e| {
            Stop::new(
                "backup_failed",
                format!("a temporary folder cannot be removed: {e}"),
                texts::data_folder_not_written(),
            )
        })
    }
}

/// A copy in the work folder that was restored there once and checked file by file.
pub struct StagedCopy {
    work: WorkFolder,
    name: String,
    manifest: BackupManifest,
}

/// Copy the whole folder and test that the copy restores. The caller has stopped the old
/// version and holds `config.json.lock` from before this call until the update is saved.
/// `time` is the UTC time in the name, for people; the number in front gives the order.
pub fn stage_copy(
    app_dir: &Path,
    lock: &MigrateLock,
    source_version: Option<&str>,
    time: &str,
    #[cfg(feature = "fault-injection")] after_listing: &mut dyn FnMut(),
) -> Result<StagedCopy, Stop> {
    let highest = published_numbers(app_dir)
        .map_err(|e| write_stop(app_dir, &e))?
        .last()
        .map_or(0, |(number, _)| *number);
    let time: String = time.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let name = format!("{COPY_PREFIX}{:04}-{time}", highest + 1);
    let work = WorkFolder::create(app_dir)?;
    match fill(
        app_dir,
        lock,
        source_version,
        &name,
        &work,
        #[cfg(feature = "fault-injection")]
        after_listing,
    ) {
        Ok(manifest) => Ok(StagedCopy {
            work,
            name,
            manifest,
        }),
        Err(stop) => {
            // The room is needed for the next try. If it stays, the next start removes it.
            let _ = work.remove();
            Err(stop)
        }
    }
}

fn fill(
    app_dir: &Path,
    lock: &MigrateLock,
    source_version: Option<&str>,
    name: &str,
    work: &WorkFolder,
    #[cfg(feature = "fault-injection")] after_listing: &mut dyn FnMut(),
) -> Result<BackupManifest, Stop> {
    let spec = final_snapshot_spec_for(app_dir, name, source_version);
    let root = work.path.join(RESTORE_ROOT);
    create_private_dir(&root).map_err(|e| write_stop(app_dir, &in_path(&root, &e)))?;
    #[cfg(feature = "fault-injection")]
    let copied =
        cashpilot_backup::copy_data_root_into_with_hooks(&spec, lock, &root, after_listing, None);
    #[cfg(not(feature = "fault-injection"))]
    let copied = cashpilot_backup::copy_data_root_into(&spec, lock, &root);
    let manifest = copied.map_err(|e| copy_stop(app_dir, &e))?;
    // It leaves the private work folder, so its access is its own and not that of a parent.
    crate::crypto::make_folder_private(&root.join("backups").join(name))
        .map_err(|e| write_stop(app_dir, &e))?;

    let damaged = |why: String| {
        Stop::new(
            "corrupt_backup",
            format!("the copy of your data did not pass its test: {why}"),
            texts::disk_may_be_damaged(),
        )
    };
    crate::fault::reached("restore", &work.path).map_err(|e| write_stop(app_dir, &e))?;
    // The copy sits in `backups/` of this folder, so it restores into the same folder: that
    // needs room for one more copy, not two.
    let restored = cashpilot_backup::restore_backup(&root, name).map_err(|e| match e {
        PreUpgradeError::Io(_) | PreUpgradeError::InsufficientSpace { .. } => {
            copy_stop(app_dir, &e)
        }
        other => damaged(other.to_string()),
    })?;
    if restored != manifest {
        return Err(damaged("its list of files changed".to_owned()));
    }
    crate::fault::reached("restored", &work.path).map_err(|e| write_stop(app_dir, &e))?;
    crate::final_backup::check_restored_files(&root, &manifest).map_err(damaged)?;
    Ok(manifest)
}

/// Files that change without the user's data changing. They are copied, but do not make two
/// copies different.
fn is_volatile(rel: &str) -> bool {
    matches!(
        rel,
        "data/takeover.json" | "data/takeover.log" | "helper-run.json"
    ) || [PROBE_FILE.to_owned(), format!("data/{PROBE_FILE}")].contains(&rel.to_owned())
        || is_staged(rel)
}

/// Whether this is the staged text of a file that a start writes, left behind by a kill:
/// `.<name>.<process>.<number>.tmp` beside it, as `write_private_atomic` names it. Any other
/// `.tmp` file may be the user's, so a change of it counts.
fn is_staged(rel: &str) -> bool {
    [
        CONFIG_FILE.to_owned(),
        HELPER_RECORD_FILE.to_owned(),
        TAKEOVER_STATE_REL.to_owned(),
        format!("data/{CLIENT_ID_FILE}"),
    ]
    .iter()
    .any(|file| {
        let (folder, name) = file
            .rsplit_once('/')
            .map_or(("", &file[..]), |(folder, name)| {
                (&file[..=folder.len()], name)
            });
        rel.strip_prefix(&format!("{folder}.{name}."))
            .and_then(|rest| rest.strip_suffix(".tmp")?.split_once('.'))
            .is_some_and(|(process, number)| {
                [process, number]
                    .iter()
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            })
    })
}

impl StagedCopy {
    /// Give the copy its final name, or drop it when the newest copy there holds the same
    /// data and still passes its checks. Both ways end with the names safe on the disk.
    /// `published` becomes true once a new copy has its name, also when a later step fails.
    pub fn publish(self, app_dir: &Path, published: &mut bool) -> Result<CheckedCopy, Stop> {
        let backups = app_dir.join("backups");
        let failed = |e: io::Error| write_stop(app_dir, &e);
        let staged = self.work.path.join(RESTORE_ROOT).join("backups");
        let newest = published_numbers(app_dir).map_err(failed)?.pop();
        if let Some((_, name)) = newest
            && let Ok(manifest) = cashpilot_backup::verify_backup_readonly(app_dir, &name, true)
            && cashpilot_backup::changed_paths(&manifest, &self.manifest, &is_volatile).is_empty()
        {
            // An earlier start may have been cut off between the rename and its sync.
            sync_folder(&backups).map_err(failed)?;
            sync_folder(app_dir).map_err(failed)?;
            self.work.remove()?;
            return Ok(CheckedCopy {
                path: backups.join(name),
                manifest,
                is_new: false,
            });
        }
        make_backups_folder(app_dir).map_err(failed)?;
        let path = backups.join(&self.name);
        let moved = publish_folder(&staged.join(&self.name), &path);
        *published |= fs::symlink_metadata(&path).is_ok();
        moved.map_err(|e| failed(in_path(&path, &e)))?;
        sync_folder(&staged).map_err(failed)?;
        sync_folder(&backups).map_err(failed)?;
        sync_folder(app_dir).map_err(failed)?;
        self.work.remove()?;
        Ok(CheckedCopy {
            path,
            manifest: self.manifest,
            is_new: true,
        })
    }
}

/// Every published name with its number, in order. A damaged copy counts: its number is used.
fn published_numbers(app_dir: &Path) -> io::Result<Vec<(u64, String)>> {
    let backups = app_dir.join("backups");
    let entries = match fs::read_dir(&backups) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(in_path(&backups, &e)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let name = entry.map_err(|e| in_path(&backups, &e))?.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(number) = name
            .strip_prefix(COPY_PREFIX)
            .and_then(|rest| rest.split('-').next())
            .and_then(|digits| digits.parse().ok())
        {
            found.push((number, name.to_owned()));
        }
    }
    found.sort();
    Ok(found)
}

/// The newest published copy that passes its checks, for a text that names it.
pub fn newest_checked_copy(app_dir: &Path) -> Option<PathBuf> {
    let names = published_numbers(app_dir).ok()?;
    names.into_iter().rev().find_map(|(_, name)| {
        cashpilot_backup::verify_backup_readonly(app_dir, &name, true)
            .ok()
            .map(|_| app_dir.join("backups").join(name))
    })
}

/// The paths two copies made in a row disagree on. Only this may name a changing file.
pub fn changed_between(a: &BackupManifest, b: &BackupManifest) -> Vec<String> {
    cashpilot_backup::changed_paths(a, b, &is_volatile)
}

fn in_path(path: &Path, err: &io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{}: {err}", path.display()))
}

fn write_stop(app_dir: &Path, err: &io::Error) -> Stop {
    if err.kind() == ErrorKind::StorageFull || err.kind() == ErrorKind::QuotaExceeded {
        return Stop::new(
            "insufficient_disk_space",
            format!("the disk is full: {err}"),
            free_what(app_dir),
        );
    }
    Stop::new(
        "backup_failed",
        format!("cannot write the copy of your data: {err}"),
        texts::folder_not_written(app_dir),
    )
}

fn copy_stop(app_dir: &Path, err: &PreUpgradeError) -> Stop {
    match err {
        PreUpgradeError::InsufficientSpace {
            required,
            available,
        } => Stop::new(
            "insufficient_disk_space",
            format!(
                "the disk has {} free, and the copy of your data needs {}",
                megabytes(*available),
                megabytes(*required)
            ),
            free_what(app_dir),
        ),
        PreUpgradeError::Io(e) => write_stop(app_dir, e),
        other => Stop::new(
            "backup_failed",
            format!("cannot copy your data: {other}"),
            texts::database_not_written(),
        ),
    }
}

fn free_what(app_dir: &Path) -> String {
    match needed_bytes(app_dir) {
        Ok(needed) => texts::have_room(&megabytes(needed)),
        Err(_) => texts::make_some_room(),
    }
}
