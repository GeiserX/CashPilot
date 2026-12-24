//! One lock per service, shared by every Desktop process on one data folder.
//!
//! The window and the background helper run the same services. The lock is for whoever
//! changes a service's containers, native process or stored rows, for the whole change.
//! It keeps out only those who take it too. So far that is the clean-up of the
//! uninstaller; the changes the app makes itself follow.
//!
//! A lock has two halves: a name in this process, and an exclusive system lock on
//! `<app folder>/data/locks/<slug>.lock`. The system frees the second one when its
//! process ends, so a crash never leaves a service locked. Lock files are never deleted:
//! two processes that lock two different files would both hold the service.
//!
//! A lock that cannot be taken is an error of its own ([`LockError::Failed`]). The first
//! half alone is never enough, because the other process would not see it.

use crate::takeover::file_identity;
use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How often a waiter tries again, and so how fast it notices a cancel.
pub const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long a change a person asked for waits for another change of the same service.
pub const USER_WAIT: Duration = Duration::from_secs(240);

/// Why a lock was not taken. The caller holds nothing in every case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockError {
    /// Another holder has it now. Only a try gives this.
    Busy { slug: String },
    /// Another holder kept it until the limit of the wait.
    TimeOver { slug: String },
    /// The caller gave up the wait.
    Cancelled { slug: String },
    /// The lock itself does not work, which waiting does not cure.
    Failed {
        slug: String,
        path: PathBuf,
        reason: String,
    },
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy { slug } | Self::TimeOver { slug } => {
                write!(f, "another change of {slug} is still running")
            }
            Self::Cancelled { slug } => {
                write!(f, "the wait for another change of {slug} was cancelled")
            }
            Self::Failed { slug, path, reason } => write!(
                f,
                "the lock of {slug} cannot be taken: {}: {reason}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for LockError {}

/// The locks of the services of one data folder. Clones share the first half.
#[derive(Clone)]
pub struct ServiceLocks {
    inner: Arc<Inner>,
}

struct Inner {
    dir: PathBuf,
    held: Mutex<BTreeSet<String>>,
    /// `File::try_lock`, except in the test of a file system that refuses locks.
    try_lock: fn(&File) -> Result<(), TryLockError>,
}

impl ServiceLocks {
    /// The locks of the installation in `app_dir`. Creates nothing until a lock is taken.
    pub fn new(app_dir: &Path) -> Self {
        Self::with_try_lock(app_dir, File::try_lock)
    }

    fn with_try_lock(app_dir: &Path, try_lock: fn(&File) -> Result<(), TryLockError>) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir: app_dir.join("data").join("locks"),
                held: Mutex::default(),
                try_lock,
            }),
        }
    }

    /// The lock file of `slug`.
    pub fn path(&self, slug: &str) -> PathBuf {
        self.inner.path(slug, "lock")
    }

    /// Take the lock only if nobody holds it now, else [`LockError::Busy`].
    pub fn try_lock(&self, slug: &str) -> Result<ServiceLock, LockError> {
        self.waiter(slug)
            .attempt()?
            .ok_or_else(|| LockError::Busy { slug: slug.into() })
    }

    /// Take the lock, waiting up to `limit` while another holder keeps it. The wait also
    /// ends, within [`POLL_INTERVAL`], once `cancelled` answers true.
    pub fn lock(
        &self,
        slug: &str,
        limit: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<ServiceLock, LockError> {
        let started = Instant::now();
        let mut waiter = self.waiter(slug);
        loop {
            if cancelled() {
                return Err(LockError::Cancelled { slug: slug.into() });
            }
            if let Some(lock) = waiter.poll()? {
                return Ok(lock);
            }
            let left = limit.saturating_sub(started.elapsed());
            if left.is_zero() {
                return Err(LockError::TimeOver { slug: slug.into() });
            }
            std::thread::sleep(left.min(POLL_INTERVAL));
        }
    }

    /// Take the lock of every service in `slugs`, or of none. `limit` is for all of them
    /// together. The order is always by name, so two callers never wait for each other in
    /// a circle.
    pub fn lock_all(
        &self,
        slugs: &[&str],
        limit: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<ServiceLock>, LockError> {
        let started = Instant::now();
        let sorted: BTreeSet<&str> = slugs.iter().copied().collect();
        let mut held = Vec::with_capacity(sorted.len());
        for slug in sorted {
            let left = limit.saturating_sub(started.elapsed());
            held.push(self.lock(slug, left, cancelled)?);
        }
        Ok(held)
    }

    /// A wait the caller drives itself, one [`ServiceWaiter::poll`] at a time.
    pub fn waiter(&self, slug: &str) -> ServiceWaiter {
        ServiceWaiter {
            inner: Arc::clone(&self.inner),
            slug: slug.into(),
            file: None,
            mark: None,
        }
    }
}

impl Inner {
    /// A plain slug names its file as it is. Any other, and any that starts with `x-`,
    /// becomes `x-<hex>`, so two slugs never share a file.
    fn path(&self, slug: &str, extension: &str) -> PathBuf {
        let plain = slug.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
            && !slug.starts_with("x-");
        let mut name = String::new();
        if plain {
            name.push_str(slug);
        } else {
            name.push_str("x-");
            for byte in slug.bytes() {
                let _ = write!(name, "{byte:02x}");
            }
        }
        self.dir.join(format!("{name}.{extension}"))
    }

    fn slot(self: &Arc<Self>, slug: &str) -> Option<Slot> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.insert(slug.into()).then(|| Slot {
            inner: Arc::clone(self),
            slug: slug.into(),
        })
    }
}

/// A wait for one service's lock. While it waits, every process can see that it does
/// ([`ServiceLock::someone_waits`]). Dropping it ends the wait.
pub struct ServiceWaiter {
    inner: Arc<Inner>,
    slug: String,
    file: Option<File>,
    mark: Option<LockedFile>,
}

impl ServiceWaiter {
    /// Try once. `None` means that another holder still has the lock.
    pub fn poll(&mut self) -> Result<Option<ServiceLock>, LockError> {
        let lock = self.attempt()?;
        if lock.is_some() {
            self.mark = None;
        } else if self.mark.is_none() {
            // Without the mark only the order of the turns suffers, so an error is no
            // reason to refuse. The next poll tries again.
            self.mark = open_lock_file(&self.inner.path(&self.slug, "wait"), true)
                .ok()
                .and_then(|file| file.try_lock_shared().is_ok().then(|| LockedFile(file)));
        }
        Ok(lock)
    }

    fn attempt(&mut self) -> Result<Option<ServiceLock>, LockError> {
        let path = self.inner.path(&self.slug, "lock");
        let failed = |reason: String| LockError::Failed {
            slug: self.slug.clone(),
            path: path.clone(),
            reason,
        };
        let Some(slot) = self.inner.slot(&self.slug) else {
            return Ok(None);
        };
        let file = match self.file.take() {
            Some(file) => file,
            None => open_lock_file(&path, true).map_err(|e| failed(e.to_string()))?,
        };
        match (self.inner.try_lock)(&file) {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                self.file = Some(file);
                return Ok(None);
            }
            Err(TryLockError::Error(e)) => return Err(failed(e.to_string())),
        }
        let lock = ServiceLock {
            file: LockedFile(file),
            slot,
        };
        // The file may have been replaced during the wait. Then this is the lock of a file
        // nobody else opens any more: let it go, and the next poll opens the new one.
        if still_linked(&lock.file.0, &path).map_err(failed)? {
            Ok(Some(lock))
        } else {
            Ok(None)
        }
    }
}

/// The held lock of one service. Dropping it frees the service.
#[must_use = "the service is free again as soon as this is dropped"]
pub struct ServiceLock {
    // Declared first, so dropped first: the file is free before the name is.
    file: LockedFile,
    slot: Slot,
}

impl ServiceLock {
    pub fn slug(&self) -> &str {
        &self.slot.slug
    }

    /// Whether someone waits for this lock now, in this process or another one. On an
    /// error the answer is no: it decides only who goes first, never who holds the lock.
    pub fn someone_waits(&self) -> bool {
        let path = self.slot.inner.path(self.slug(), "wait");
        let Ok(file) = open_lock_file(&path, false) else {
            return false;
        };
        match file.try_lock() {
            Ok(()) => {
                drop(LockedFile(file));
                false
            }
            Err(TryLockError::WouldBlock) => true,
            Err(TryLockError::Error(_)) => false,
        }
    }
}

impl fmt::Debug for ServiceLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ServiceLock").field(&self.slug()).finish()
    }
}

/// The half of a lock that is in this process.
struct Slot {
    inner: Arc<Inner>,
    slug: String,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.inner
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.slug);
    }
}

/// A file with a system lock on it.
struct LockedFile(File);

impl Drop for LockedFile {
    fn drop(&mut self) {
        // Closing is not enough: the lock lives on while a child process has the handle.
        let _ = self.0.unlock();
    }
}

/// Open a lock file, private to this account, and refuse anything but a regular file.
/// A link is refused too: two services could then share one lock.
fn open_lock_file(path: &Path, create: bool) -> io::Result<File> {
    if create && let Some(dir) = path.parent() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(dir)?;
    }
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        // Without delete sharing nobody can remove the file while it is open.
        options
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    #[cfg(windows)]
    let link = {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    #[cfg(not(windows))]
    let link = false;
    if link || !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Whether `path` still names the open `file`.
fn still_linked(file: &File, path: &Path) -> Result<bool, String> {
    let linked = match open_lock_file(path, false) {
        Ok(linked) => linked,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.to_string()),
    };
    match (file_identity(file), file_identity(&linked)) {
        (Ok(ours), Ok(theirs)) => Ok(ours == theirs),
        _ => Err("cannot tell which file this is".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file system without locks refuses the change. It is neither "busy" nor held by
    /// the name in this process alone.
    #[test]
    fn a_failing_lock_call_refuses_the_change() {
        let dir = tempfile::tempdir().unwrap();
        let locks = ServiceLocks::with_try_lock(dir.path(), |_| {
            Err(TryLockError::Error(io::ErrorKind::Unsupported.into()))
        });
        let failed = |result: Result<ServiceLock, LockError>| {
            assert!(
                matches!(&result, Err(LockError::Failed { slug, path, .. })
                    if slug == "demo" && *path == locks.path("demo")),
                "a lock that does not work was answered with {result:?}"
            );
        };
        failed(locks.try_lock("demo"));
        failed(locks.lock("demo", Duration::from_secs(5), &|| false));
        assert!(locks.inner.held.lock().unwrap().is_empty());
    }
}
