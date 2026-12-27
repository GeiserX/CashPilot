//! The list of native services, `<app folder>/native/state.json`, and who may change it.
//!
//! Every Desktop process on one data folder reads and writes this one file. A writer
//! reads it, changes one entry and writes all of it again, so two writers at once would
//! lose an entry. Each writer therefore holds two locks:
//!
//! 1. the [`ServiceLock`] of the service, for the whole change of that service;
//! 2. the lock of the list, only while the file is read and written again.
//!
//! The order is always service first, then list. Nobody waits for a service while it
//! holds the list: that lock never leaves the functions here, and they take no other.
//!
//! Readers need no lock, because a new list replaces the file in one step.

use crate::crypto::{
    NativeRegistry, NativeRegistryEntry, read_native_state_no_follow,
    write_private_atomic_report_published,
};
use crate::service_lock::{LockError, ServiceLock, ServiceLocks};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a writer waits for the list. Another writer holds it for milliseconds.
pub const LIST_WAIT: Duration = Duration::from_secs(5);

/// Why the list was not changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// The lock of the list. [`LockError::Busy`] is worth another try soon.
    Lock(LockError),
    /// The file is there and cannot be read. It is never written over then.
    Unreadable(String),
    /// The new list could not be written, or it is not sure to last through a power loss.
    Unwritten {
        /// The new list is in its place all the same, and everybody reads it.
        published: bool,
        error: String,
    },
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lock(e) => e.fmt(f),
            Self::Unreadable(e) => write!(f, "native/state.json cannot be read: {e}"),
            Self::Unwritten { error, .. } => {
                write!(f, "native/state.json cannot be written: {error}")
            }
        }
    }
}

impl std::error::Error for RegistryError {}

fn state_path(app_dir: &Path) -> PathBuf {
    app_dir.join("native").join("state.json")
}

/// The list as it is now. No file is an empty list. A link or a pipe in its place is
/// refused, because it could name the services of another folder or never end.
pub fn read(app_dir: &Path) -> Result<NativeRegistry, String> {
    let raw = crate::fault::reached("look at", Path::new("the list"))
        .and_then(|()| read_native_state_no_follow(app_dir));
    let Some(raw) = raw.map_err(|e| e.to_string())? else {
        return Ok(NativeRegistry::default());
    };
    if raw.trim() == "null" {
        return Err("the file holds null".to_owned());
    }
    serde_json::from_str(&raw).map_err(|e| e.to_string())
}

/// Change the entry of the held service, and no other. `change` gets the entry as it is
/// under the lock of the list: `None` when there is none, and setting `None` removes it.
///
/// This tries once and never waits, so that an async caller can wait in its own way.
///
/// A change needs the lock of its service:
/// ```
/// use cashpilot_desktop_runtime::native_registry::update_entry;
/// use cashpilot_desktop_runtime::service_lock::{ServiceLock, ServiceLocks};
/// fn change(held: &ServiceLock) {
///     let _ = update_entry(held, |entry| *entry = None);
/// }
/// ```
/// The name alone is not enough:
/// ```compile_fail
/// use cashpilot_desktop_runtime::native_registry::update_entry;
/// use cashpilot_desktop_runtime::service_lock::{ServiceLock, ServiceLocks};
/// fn change(held: &str) {
///     let _ = update_entry(held, |entry| *entry = None);
/// }
/// ```
pub fn update_entry(
    held: &ServiceLock,
    change: impl FnOnce(&mut Option<NativeRegistryEntry>),
) -> Result<(), RegistryError> {
    let _list = held.try_lock_list().map_err(RegistryError::Lock)?;
    let app_dir = held.app_dir();
    let mut list = read(app_dir).map_err(RegistryError::Unreadable)?;
    let mut entry = list.entries.remove(held.slug());
    change(&mut entry);
    if let Some(entry) = entry {
        list.entries.insert(held.slug().to_owned(), entry);
    }
    let path = state_path(app_dir);
    if let Some(dir) = path.parent() {
        create_private_dir(dir).map_err(|e| unwritten((false, e)))?;
    }
    let raw = serde_json::to_vec_pretty(&list).map_err(|e| unwritten((false, e.into())))?;
    write_private_atomic_report_published(&path, &raw).map_err(unwritten)
}

fn unwritten((published, e): (bool, io::Error)) -> RegistryError {
    let error = e.to_string();
    RegistryError::Unwritten { published, error }
}

/// Remove the whole list if `done` says that nothing in it is left to do. `done` sees the
/// list as it is under its lock, so no writer adds an entry between that look and the
/// removal. `false` means that the list stays because of `done`.
///
/// The caller may hold services, but must not wait for one in `done`.
pub fn remove_list(
    locks: &ServiceLocks,
    limit: Duration,
    done: impl FnOnce(&NativeRegistry) -> bool,
) -> Result<bool, RegistryError> {
    let _list = locks.lock_list(limit).map_err(RegistryError::Lock)?;
    let app_dir = locks.app_dir();
    let list = read(app_dir).map_err(RegistryError::Unreadable)?;
    if !done(&list) {
        return Ok(false);
    }
    // On Windows a reader can be in the way for a moment, as for a write of the list.
    let mut tries = if cfg!(windows) { 8 } else { 1 };
    loop {
        tries -= 1;
        match fs::remove_file(state_path(app_dir)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(_) if tries > 0 => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => return Err(unwritten((false, e))),
            Ok(()) => return Ok(true),
        }
    }
}

/// New folders get 0700, existing ones keep their mode.
fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}
