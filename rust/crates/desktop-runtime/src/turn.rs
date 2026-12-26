//! Whose turn it is to work on a data folder.
//!
//! The app runs in one process at a time: in the window while one is open, else in the
//! background helper. Three lock files in the app folder say so. They lie beside
//! `.takeover.lock`, because a takeover must not find a `data` folder that we made, and the
//! system frees them when their process ends, so a crash never keeps the other one out.
//!
//! - [`HELPER_LOCK_FILE`]: the one helper of the folder has it for its whole life.
//! - [`WINDOW_LOCK_FILE`]: a window has it for as long as it wants the folder. The helper looks
//!   at it, and gives way while somebody has it.
//! - [`WORK_LOCK_FILE`]: whoever runs the app has it, from before the takeover until the store is
//!   closed and nothing of the app runs any more.
//!
//! They are the outermost locks, in this order. So two starts on one folder never overlap, and
//! none of them saves settings that the other has read and not used yet.

use crate::service_lock::{LockedFile, open_lock_file};
use std::fs::TryLockError;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

pub const HELPER_LOCK_FILE: &str = ".helper.lock";
pub const WINDOW_LOCK_FILE: &str = ".window.lock";
pub const WORK_LOCK_FILE: &str = ".work.lock";
/// All of them. Who erases the folder keeps them until the last step.
pub const LOCK_FILES: [&str; 3] = [HELPER_LOCK_FILE, WINDOW_LOCK_FILE, WORK_LOCK_FILE];

/// How often a waiting window tries again.
const POLL: Duration = Duration::from_millis(50);
/// How long a window waits for its own lock. A helper that looks whether a window is there has
/// it for a moment.
const WINDOW_WAIT: Duration = Duration::from_secs(2);
/// How long a window waits for the work. A helper that works stops in a few seconds, but one that
/// copies the data of an earlier version finishes that first.
pub const WORK_WAIT: Duration = Duration::from_secs(120);

fn try_take(app_dir: &Path, name: &str) -> io::Result<Option<LockedFile>> {
    let file = open_lock_file(&app_dir.join(name), true)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(LockedFile(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

fn wait_for(
    app_dir: &Path,
    name: &str,
    limit: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<LockedFile>, TurnError> {
    let end = Instant::now() + limit;
    loop {
        let failed = |e: io::Error| {
            TurnError::Failed(format!("cannot lock {}: {e}", app_dir.join(name).display()))
        };
        if let Some(lock) = try_take(app_dir, name).map_err(failed)? {
            return Ok(Some(lock));
        }
        if cancelled() {
            return Err(TurnError::Cancelled);
        }
        if Instant::now() >= end {
            return Ok(None);
        }
        std::thread::sleep(POLL);
    }
}

/// The turn of the one background helper of a data folder.
#[must_use = "another helper may work on the folder as soon as this is dropped"]
pub struct HelperLock(#[allow(dead_code)] LockedFile);

impl HelperLock {
    /// One try. `None`: another helper has the folder.
    pub fn try_take(app_dir: &Path) -> io::Result<Option<Self>> {
        Ok(try_take(app_dir, HELPER_LOCK_FILE)?.map(Self))
    }

    /// For somebody who has told the helper to end. An error: it still has the folder.
    pub fn after_the_helper(app_dir: &Path, limit: Duration) -> Result<Self, TurnError> {
        wait_for(app_dir, HELPER_LOCK_FILE, limit, &|| false)?
            .map(Self)
            .ok_or(TurnError::HelperStays)
    }
}

/// The turn to run the app on a data folder.
#[must_use = "another process may run the app as soon as this is dropped"]
pub struct WorkTurn {
    #[allow(dead_code)]
    work: LockedFile,
    /// Freed after the work: the helper must not think that the window is gone before.
    #[allow(dead_code)]
    window: Option<LockedFile>,
}

/// Why a window did not get its turn. It holds nothing then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnError {
    /// Another window has the folder.
    AnotherWindow,
    /// The helper did not stop within the limit.
    HelperStays,
    /// The app is closing.
    Cancelled,
    /// The lock itself does not work, which waiting does not cure.
    Failed(String),
}

impl WorkTurn {
    /// The turn of a window. The helper sees that somebody wants the folder, and gives way.
    pub fn for_window(
        app_dir: &Path,
        limit: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, TurnError> {
        let window = wait_for(app_dir, WINDOW_LOCK_FILE, WINDOW_WAIT, cancelled)?
            .ok_or(TurnError::AnotherWindow)?;
        let work =
            wait_for(app_dir, WORK_LOCK_FILE, limit, cancelled)?.ok_or(TurnError::HelperStays)?;
        Ok(Self {
            work,
            window: Some(window),
        })
    }

    /// One try of the helper, which has its own turn already. `None`: a window has the folder or
    /// wants it.
    pub fn for_helper(app_dir: &Path, _is_the_helper: &HelperLock) -> io::Result<Option<Self>> {
        let Some(work) = try_take(app_dir, WORK_LOCK_FILE)? else {
            return Ok(None);
        };
        // Only now: a window that comes later finds the work taken, and waits for it.
        if window_is_there(app_dir)? {
            return Ok(None);
        }
        Ok(Some(Self { work, window: None }))
    }
}

/// Whether a window has the folder or wants it.
pub fn window_is_there(app_dir: &Path) -> io::Result<bool> {
    let file = open_lock_file(&app_dir.join(WINDOW_LOCK_FILE), true)?;
    // Shared, so that two who only look do not take each other for a window.
    match file.try_lock_shared() {
        Ok(()) => {
            drop(LockedFile(file));
            Ok(false)
        }
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const NOW: Duration = Duration::ZERO;
    const GO_ON: &dyn Fn() -> bool = &|| false;

    fn helper(dir: &Path) -> HelperLock {
        HelperLock::try_take(dir).unwrap().unwrap()
    }

    #[test]
    fn one_works_at_a_time() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let lock = helper(dir);
        assert!(HelperLock::try_take(dir).unwrap().is_none());

        let works = WorkTurn::for_helper(dir, &lock).unwrap().unwrap();
        assert!(!window_is_there(dir).unwrap());
        let stays = WorkTurn::for_window(dir, NOW, GO_ON).err();
        assert_eq!(stays, Some(TurnError::HelperStays));
        // The window that gave up keeps nothing.
        assert!(!window_is_there(dir).unwrap());
        drop(works);

        let window = WorkTurn::for_window(dir, NOW, GO_ON).unwrap();
        assert!(window_is_there(dir).unwrap());
        assert!(WorkTurn::for_helper(dir, &lock).unwrap().is_none());
        drop(window);
        assert!(WorkTurn::for_helper(dir, &lock).unwrap().is_some());
    }

    /// Both start at the same moment, and the window has only its own lock yet.
    #[test]
    fn the_helper_leaves_the_work_to_a_window_that_waits() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let lock = helper(dir);
        let window = try_take(dir, WINDOW_LOCK_FILE).unwrap().unwrap();
        assert!(WorkTurn::for_helper(dir, &lock).unwrap().is_none());
        assert!(try_take(dir, WORK_LOCK_FILE).unwrap().is_some(), "kept");
        drop(window);
    }

    /// The helper sees a window from the moment on when it waits.
    #[test]
    fn a_window_that_waits_is_seen_and_can_be_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let works = WorkTurn::for_helper(dir, &helper(dir)).unwrap();
        let seen = Cell::new(false);
        let closing = || {
            seen.set(window_is_there(dir).unwrap());
            true
        };
        let out = WorkTurn::for_window(dir, WORK_WAIT, &closing).err();
        assert_eq!(out, Some(TurnError::Cancelled));
        assert!(seen.get());
        assert!(!window_is_there(dir).unwrap());
        drop(works);
    }

    /// Never "free": a lock that cannot be opened can be held.
    #[test]
    fn a_lock_that_cannot_be_checked_lets_nobody_begin() {
        for file in [WINDOW_LOCK_FILE, WORK_LOCK_FILE] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let lock = helper(dir);
            std::fs::create_dir(dir.join(file)).unwrap();
            assert!(WorkTurn::for_helper(dir, &lock).is_err(), "{file}");
            let Err(TurnError::Failed(why)) = WorkTurn::for_window(dir, NOW, GO_ON) else {
                panic!("{file}: a window began");
            };
            assert!(why.contains(file), "{why}");
        }
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(WINDOW_LOCK_FILE)).unwrap();
        assert!(window_is_there(tmp.path()).is_err());
    }
}
