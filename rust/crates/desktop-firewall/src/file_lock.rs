//! Advisory lock files taken as Go `filelock.Acquire` takes them
//! (`internal/filelock`): poll a non-blocking lock every 100 ms until a deadline,
//! instead of blocking until the holder lets go.
//!
//! [`acquire`] waits with the async timer and stops on cancellation, so a task waiting
//! for a lock never blocks the executor thread its holder needs to finish. This
//! matters when the holder keeps the lock across an `.await` (a firewall read under
//! the pairing lock) on a current-thread runtime. [`acquire_blocking`] is for the
//! synchronous paths: it still gives up at the deadline, as Go does, rather than wait
//! forever.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// How long Go waits for the pairing and config locks (`filelock.Acquire(..., 10*time.Second)`).
pub const LOCK_WAIT: Duration = Duration::from_secs(10);

/// Go `filelock` `pollInterval`.
const POLL: Duration = Duration::from_millis(100);

fn open(path: &Path) -> Result<File, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create lock folder: {e}"))?;
    }
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .map_err(|e| format!("open lock: {e}"))
}

/// One non-blocking attempt: `Ok(true)` holds the lock, `Ok(false)` means another
/// holder has it.
fn try_once(file: &File, path: &Path) -> Result<bool, String> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => {
            contested::record(path);
            Ok(false)
        }
        Err(TryLockError::Error(e)) => Err(format!("lock: {e}")),
    }
}

/// Take the lock at `path`, waiting up to `wait` on this thread.
pub fn acquire_blocking(path: &Path, wait: Duration) -> Result<File, String> {
    let file = open(path)?;
    let deadline = Instant::now() + wait;
    loop {
        if try_once(&file, path)? {
            return Ok(file);
        }
        if Instant::now() >= deadline {
            return Err("another holder keeps the lock".to_owned());
        }
        std::thread::sleep(POLL);
    }
}

/// Take the lock at `path`, waiting up to `wait` with the async timer. Returns at once
/// when `cancel` fires.
pub async fn acquire(
    path: &Path,
    wait: Duration,
    cancel: &CancellationToken,
) -> Result<File, String> {
    let file = open(path)?;
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if cancel.is_cancelled() {
            return Err("cancelled".to_owned());
        }
        if try_once(&file, path)? {
            return Ok(file);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("another holder keeps the lock".to_owned());
        }
        tokio::select! {
            _ = cancel.cancelled() => return Err("cancelled".to_owned()),
            _ = tokio::time::sleep(POLL) => {}
        }
    }
}

/// Test seam: how many attempts found a lock file held, by path. Compiled only for
/// tests, so a test can wait until a contender really tried the lock.
#[cfg(any(test, feature = "fakes"))]
pub mod contested {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock};

    fn map() -> &'static Mutex<HashMap<PathBuf, usize>> {
        static MAP: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
        MAP.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(crate) fn record(path: &Path) {
        *map()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(path.to_path_buf())
            .or_default() += 1;
    }

    /// Attempts so far that found `path` held.
    pub fn count(path: &Path) -> usize {
        map()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
            .copied()
            .unwrap_or(0)
    }
}

#[cfg(not(any(test, feature = "fakes")))]
mod contested {
    pub(crate) fn record(_path: &std::path::Path) {}
}
