//! Restore-upload directory sweep (`app/main.py:_restore_sweep` / `_run_restore_sweep`).
//!
//! Deletes unknown/orphan files left in `<DB_DIR>/restore-uploads/` (for example after a
//! crash or restart) without ever following symlinks out of the folder.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use cashpilot_scheduler::Outcome;

use crate::ServerJobs;

/// Subdirectory under `<DB_DIR>` holding staged `.cpbackup` uploads.
pub const RESTORE_UPLOADS_DIR: &str = "restore-uploads";

fn is_link_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Remove every entry in `<data_dir>/restore-uploads/` whose path is not in `keep`.
///
/// Never follows a symlink at `restore-uploads` itself or on any entry inside it:
/// symlinks inside the folder are unlinked without touching their target.
pub fn sweep_restore_uploads_dir(data_dir: &Path, keep: &BTreeSet<PathBuf>) {
    let dir = data_dir.join(RESTORE_UPLOADS_DIR);
    let Ok(dir_meta) = fs::symlink_metadata(&dir) else {
        return;
    };
    if is_link_or_reparse(&dir_meta) || !dir_meta.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if keep.contains(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_link_or_reparse(&meta) || meta.is_file() {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Run `Job::RestoreSweep` or `StartupStep::RestoreSweep`.
pub fn run_restore_sweep(jobs: &ServerJobs) -> Outcome {
    if let Some(hook) = jobs.restore_sweep.get() {
        hook();
    } else if let Some(data_dir) = jobs.store.db_path().and_then(Path::parent) {
        sweep_restore_uploads_dir(data_dir, &BTreeSet::new());
    }
    Outcome::Success
}
