//! Persisted UUID v4 `client_id` and `new_client_id` merge state (§4 row 4, matrix row 32).
//!
//! Stored at `<appDir>/data/.client_id` (0600) so it survives a rollback to
//! Desktop 2.3.0 (which rewrites `config.json` and drops unknown fields).
//!
//! Legacy hostname lookup matches Go's `os.Hostname()` byte-for-byte:
//! - Unix: `libc::gethostname`
//! - Windows: `GetComputerNameExW(ComputerNamePhysicalDnsHostname, ...)`
//!
//! Falling back to `"desktop"` only if the OS call fails or returns empty.

use crate::lock_wait::{LockDeadline, LockWaitError};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const CLIENT_ID_FILE: &str = ".client_id";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientIdentity {
    /// Persisted UUID v4 for Desktop 3.0+.
    pub id: String,
    /// Legacy hostname `client_id` used by Desktop 2.x (if upgraded from 2.x).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_hostname: Option<String>,
    /// True once the upstream server has confirmed the `new_client_id` merge
    /// (or on a fresh 3.0 install that never reported under a hostname).
    #[serde(default)]
    pub merged: bool,
    /// The confirmed record was renamed into place, but syncing its folder failed, so
    /// the confirmation may not survive a crash yet. Kept in memory only: a retry of
    /// `confirm_merge` writes and syncs again until it succeeds.
    #[serde(skip)]
    pending_dir_sync: bool,
}

/// The `(client_id, new_client_id)` pair to put on the next heartbeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatIdentity {
    pub client_id: String,
    pub new_client_id: Option<String>,
}

impl ClientIdentity {
    pub fn file_path(app_dir: &Path) -> PathBuf {
        app_dir.join("data").join(CLIENT_ID_FILE)
    }

    /// Read-only validation of an existing `data/.client_id`.
    /// Returns `Ok(None)` ONLY when the file does not exist (`NotFound`).
    /// Returns `Err` if the file is unreadable, invalid JSON, or contains an invalid UUID.
    pub fn validate_existing(app_dir: &Path) -> Result<Option<Self>, String> {
        let path = Self::file_path(app_dir);
        match crate::crypto::read_regular_file_nonblocking(&path) {
            Ok(raw) => {
                let parsed: Self = serde_json::from_str(&raw)
                    .map_err(|e| format!("failed to parse data/.client_id: {e}"))?;
                if Uuid::parse_str(&parsed.id).is_err() {
                    return Err(format!("invalid UUID in data/.client_id: {}", parsed.id));
                }
                Ok(Some(parsed))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("failed to read data/.client_id: {e}")),
        }
    }

    /// Load existing `.client_id` or initialize a new persisted UUID v4.
    ///
    /// When `legacy_hostname` is `Some(host)` (an upgraded 2.x install), the new
    /// record starts with `merged = false` so heartbeats send `(host, uuid)` until
    /// confirmed. On a fresh 3.0 install (`legacy_hostname = None`), `merged = true`.
    /// Idempotent: if `.client_id` already exists, it is returned unchanged.
    pub fn load_or_init(app_dir: &Path, legacy_hostname: Option<&str>) -> Result<Self, String> {
        Self::load_or_init_with(
            app_dir,
            legacy_hostname,
            crate::crypto::write_private_atomic_report_published,
            sync_dir,
        )
    }

    /// [`Self::load_or_init`] that waits for `.client_id.lock` no longer than `deadline`.
    /// A lost `.client_id` gets back the id in `recorded_id`, so Fleet keeps one device.
    /// Whether that id was already merged with `legacy_hostname` is not known, so the merge
    /// is asked for again.
    pub fn load_or_init_by(
        app_dir: &Path,
        legacy_hostname: Option<&str>,
        recorded_id: Option<&str>,
        deadline: &LockDeadline<'_>,
    ) -> Result<Self, LockWaitError> {
        Self::load_or_init_locking(
            app_dir,
            legacy_hostname,
            recorded_id,
            crate::crypto::write_private_atomic_report_published,
            sync_dir,
            &|file| deadline.lock_file(file, "data/.client_id.lock"),
        )
    }

    fn load_or_init_with<W, S>(
        app_dir: &Path,
        legacy_hostname: Option<&str>,
        writer: W,
        sync: S,
    ) -> Result<Self, String>
    where
        W: FnOnce(&Path, &[u8]) -> Result<(), (bool, std::io::Error)>,
        S: Fn(&Path) -> std::io::Result<()>,
    {
        Self::load_or_init_locking(app_dir, legacy_hostname, None, writer, sync, &wait_forever)
            .map_err(|e| e.to_string())
    }

    fn load_or_init_locking<W, S>(
        app_dir: &Path,
        legacy_hostname: Option<&str>,
        recorded_id: Option<&str>,
        writer: W,
        sync: S,
        lock: IdentityLock<'_>,
    ) -> Result<Self, LockWaitError>
    where
        W: FnOnce(&Path, &[u8]) -> Result<(), (bool, std::io::Error)>,
        S: Fn(&Path) -> std::io::Result<()>,
    {
        // An identity is returned only once its folder is known synced in this process
        // (CodeRabbit #1434 client_id.rs:80, r15b B2, r15c F8). What is known synced is
        // one identity file (its file id and content), not a path: another identity
        // at the same path, or a rewrite whose sync failed, owes a sync again. Nothing
        // is kept across processes: a write by an earlier process may have lost its
        // sync in a crash, so this process syncs once before it first returns it.
        if let Some(existing) = Self::validate_existing(app_dir).map_err(LockWaitError::Failed)? {
            ensure_data_dir_synced(app_dir, &existing, &sync, lock)?;
            return Ok(existing);
        }
        let data_dir = app_dir.join("data");
        fs::create_dir_all(&data_dir)
            .map_err(|e| LockWaitError::Failed(format!("failed to create data directory: {e}")))?;
        let lock_path = data_dir.join(".client_id.lock");
        let lock_file = crate::crypto::open_regular_lock_file(&lock_path, true).map_err(|e| {
            LockWaitError::Failed(format!("failed to open data/.client_id.lock: {e}"))
        })?;
        lock(&lock_file)?;

        let res = Self::load_or_init_locked(app_dir, legacy_hostname, recorded_id, writer);
        let _ = lock_file.unlock();
        let (identity, wrote) = res.map_err(LockWaitError::Failed)?;
        if !wrote {
            ensure_data_dir_synced(app_dir, &identity, &sync, lock)?;
        }
        Ok(identity)
    }

    /// Reads, or writes, the identity under the lock. `true`: this call wrote it (and the
    /// writer synced the folder).
    fn load_or_init_locked<W>(
        app_dir: &Path,
        legacy_hostname: Option<&str>,
        recorded_id: Option<&str>,
        writer: W,
    ) -> Result<(Self, bool), String>
    where
        W: FnOnce(&Path, &[u8]) -> Result<(), (bool, std::io::Error)>,
    {
        let path = Self::file_path(app_dir);
        match crate::crypto::read_regular_file_nonblocking(&path) {
            Ok(raw) => {
                let parsed: Self = serde_json::from_str(&raw)
                    .map_err(|e| format!("failed to parse data/.client_id: {e}"))?;
                if Uuid::parse_str(&parsed.id).is_err() {
                    return Err(format!("invalid UUID in data/.client_id: {}", parsed.id));
                }
                return Ok((parsed, false));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("failed to read data/.client_id: {e}")),
        }

        // As Go sends it (`os.Hostname()`): the server knows the device by this exact name.
        let legacy = legacy_hostname
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        let identity = Self {
            id: recorded_id
                .and_then(|id| Uuid::parse_str(id).ok())
                .unwrap_or_else(Uuid::new_v4)
                .to_string(),
            merged: legacy.is_none(),
            legacy_hostname: legacy,
            pending_dir_sync: false,
        };
        let bytes = serde_json::to_vec_pretty(&identity)
            .map_err(|e| format!("failed to serialize .client_id: {e}"))?;
        if let Err((published, e)) = writer(&path, &bytes) {
            if published {
                forget_synced(app_dir);
            }
            return Err(format!("failed to write data/.client_id: {e}"));
        }
        remember_synced(app_dir, &identity);
        Ok((identity, true))
    }

    /// Return the identity fields to send on the next heartbeat. The UUID goes on the
    /// wire as 32 lowercase hex digits without hyphens, the only form Fleet accepts as
    /// a merge target; `data/.client_id` keeps the hyphenated form it always had.
    pub fn heartbeat_identity(&self) -> HeartbeatIdentity {
        let wire_id = Uuid::parse_str(&self.id)
            .map(|u| u.simple().to_string())
            .unwrap_or_else(|_| self.id.clone());
        if !self.merged
            && let Some(ref legacy) = self.legacy_hostname
        {
            return HeartbeatIdentity {
                client_id: legacy.clone(),
                new_client_id: Some(wire_id),
            };
        }
        HeartbeatIdentity {
            client_id: wire_id,
            new_client_id: None,
        }
    }

    /// Mark the merge as confirmed by the server and persist `.client_id`.
    /// Call this ONLY after the server acknowledges a heartbeat carrying `new_client_id`.
    pub fn confirm_merge(&mut self, app_dir: &Path) -> Result<(), String> {
        self.confirm_merge_with(
            app_dir,
            crate::crypto::write_private_atomic_report_published,
        )
    }

    fn confirm_merge_with<F>(&mut self, app_dir: &Path, writer: F) -> Result<(), String>
    where
        F: FnOnce(&Path, &[u8]) -> Result<(), (bool, std::io::Error)>,
    {
        if self.merged && !self.pending_dir_sync {
            return Ok(());
        }
        let mut confirmed = self.clone();
        confirmed.merged = true;
        confirmed.pending_dir_sync = false;
        let path = Self::file_path(app_dir);
        let bytes = serde_json::to_vec_pretty(&confirmed)
            .map_err(|e| format!("failed to serialize .client_id: {e}"))?;
        // Hold `.client_id.lock` from the write until what is known synced is updated,
        // so another write for this folder cannot land in between and be taken for
        // this one's synced file.
        let lock_file = crate::crypto::open_regular_lock_file(
            &app_dir.join("data").join(".client_id.lock"),
            true,
        )
        .map_err(|e| format!("failed to open data/.client_id.lock: {e}"))?;
        lock_file
            .lock()
            .map_err(|e| format!("failed to lock data/.client_id.lock: {e}"))?;
        // Confirm only the identity that is still on disk: a folder re-initialized with
        // another UUID since this one was loaded is never overwritten with it.
        let res = match Self::validate_existing(app_dir) {
            Ok(Some(on_disk)) if on_disk.id == self.id => {
                self.publish_confirmed(app_dir, &path, &bytes, confirmed, writer)
            }
            Ok(Some(_)) => Err(
                "data/.client_id now holds another identity; the merge confirmation is not saved"
                    .to_owned(),
            ),
            Ok(None) => {
                Err("data/.client_id is gone; the merge confirmation is not saved".to_owned())
            }
            Err(e) => Err(e),
        };
        let _ = lock_file.unlock();
        res
    }

    fn publish_confirmed<F>(
        &mut self,
        app_dir: &Path,
        path: &Path,
        bytes: &[u8],
        confirmed: Self,
        writer: F,
    ) -> Result<(), String>
    where
        F: FnOnce(&Path, &[u8]) -> Result<(), (bool, std::io::Error)>,
    {
        match writer(path, bytes) {
            Ok(()) => {
                self.merged = true;
                self.pending_dir_sync = false;
                remember_synced(app_dir, &confirmed);
                Ok(())
            }
            Err((published, e)) => {
                // The record on disk may have changed without a sync: a read of it owes
                // a sync again, whatever this process knew before (r15c re-check F8).
                forget_synced(app_dir);
                if published {
                    // Rename succeeded, so `.client_id` on disk already carries `merged: true`.
                    // Reconcile in-memory state with the published record (the heartbeat
                    // sends only the UUID from now on) while still surfacing the
                    // parent-directory sync error, and keep the sync owed for a retry.
                    self.merged = true;
                    self.pending_dir_sync = true;
                }
                Err(format!("failed to write data/.client_id: {e}"))
            }
        }
    }
}

/// The identity file this process last knew synced, per `data/` folder (keyed by its
/// canonical path, so every spelling of one folder shares it): the file's id and the
/// record it holds. A folder that cannot be canonicalized, or a file that cannot be
/// identified, is never known synced.
type SyncedKey = (u64, u64, String);

fn synced_files() -> std::sync::MutexGuard<'static, std::collections::BTreeMap<PathBuf, SyncedKey>>
{
    use std::collections::BTreeMap;
    use std::sync::{Mutex, OnceLock};
    static SYNCED: OnceLock<Mutex<BTreeMap<PathBuf, SyncedKey>>> = OnceLock::new();
    SYNCED
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The folder key and the identity-file key of `identity` as it sits in `app_dir` now.
fn synced_key(app_dir: &Path, identity: &ClientIdentity) -> Option<(PathBuf, SyncedKey)> {
    let folder = fs::canonicalize(app_dir.join("data")).ok()?;
    let meta = fs::symlink_metadata(ClientIdentity::file_path(app_dir)).ok()?;
    #[cfg(unix)]
    let id = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let id = {
        let _ = meta;
        (0, 0)
    };
    let record = serde_json::to_string(identity).ok()?;
    Some((folder, (id.0, id.1, record)))
}

/// Record that `identity`'s file in `app_dir` is synced.
fn remember_synced(app_dir: &Path, identity: &ClientIdentity) {
    if let Some((folder, key)) = synced_key(app_dir, identity) {
        synced_files().insert(folder, key);
    }
}

/// Forget what this process knew synced in `app_dir`'s `data/` folder.
fn forget_synced(app_dir: &Path) {
    if let Ok(folder) = fs::canonicalize(app_dir.join("data")) {
        synced_files().remove(&folder);
    }
}

/// Takes `.client_id.lock` on the opened file, or says why not.
type IdentityLock<'a> = &'a dyn Fn(&fs::File) -> Result<(), LockWaitError>;

fn wait_forever(file: &fs::File) -> Result<(), LockWaitError> {
    file.lock()
        .map_err(|e| LockWaitError::Failed(format!("failed to lock data/.client_id.lock: {e}")))
}

/// Sync `data/` of `app_dir` unless this process already knows `identity`'s file there
/// synced.
fn ensure_data_dir_synced<S>(
    app_dir: &Path,
    identity: &ClientIdentity,
    sync: &S,
    lock: IdentityLock<'_>,
) -> Result<(), LockWaitError>
where
    S: Fn(&Path) -> std::io::Result<()>,
{
    if let Some((folder, key)) = synced_key(app_dir, identity)
        && synced_files().get(&folder) == Some(&key)
    {
        return Ok(());
    }
    // Hold `.client_id.lock` from identifying the file through the sync and the cache
    // update, as confirmation writers do: a replacement published meanwhile (whose own
    // sync failed) cannot be recorded as synced by this earlier sync.
    let lock_file =
        crate::crypto::open_regular_lock_file(&app_dir.join("data").join(".client_id.lock"), true)
            .map_err(|e| {
                LockWaitError::Failed(format!("failed to open data/.client_id.lock: {e}"))
            })?;
    lock(&lock_file)?;
    let known = synced_key(app_dir, identity);
    let res = sync(&app_dir.join("data")).map_err(|e| {
        LockWaitError::Failed(format!(
            "failed to sync data/ after writing .client_id: {e}"
        ))
    });
    if res.is_ok()
        && let Some((folder, key)) = known
    {
        synced_files().insert(folder, key);
    }
    let _ = lock_file.unlock();
    res
}

pub(crate) fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Return this machine's hostname matching Go's `os.Hostname()` (and falling back
/// to `"desktop"` as in Go `internal/runtime/runtime.go:1577-1582`).
pub fn device_hostname() -> String {
    os_hostname()
        .filter(|h| !h.trim().is_empty())
        .unwrap_or_else(|| "desktop".to_owned())
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn os_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast::<libc::c_char>(), buf.len()) };
    if rc != 0 {
        return None;
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    std::str::from_utf8(&buf[..len]).ok().map(str::to_owned)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn os_hostname() -> Option<String> {
    use windows_sys::Win32::System::SystemInformation::{
        ComputerNamePhysicalDnsHostname, GetComputerNameExW,
    };

    let mut len: u32 = 0;
    unsafe {
        GetComputerNameExW(
            ComputerNamePhysicalDnsHostname,
            std::ptr::null_mut(),
            &mut len,
        );
    }
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    let ok =
        unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, buf.as_mut_ptr(), &mut len) };
    if ok == 0 {
        return None;
    }
    String::from_utf16(&buf[..len as usize]).ok()
}

#[cfg(not(any(unix, windows)))]
fn os_hostname() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r10_confirm_merge_reconciles_on_post_rename_sync_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut id = ClientIdentity::load_or_init(tmp.path(), Some("legacy-host")).unwrap();
        assert!(!id.merged);

        // Pre-rename failure leaves live identity unmerged.
        let err = id
            .confirm_merge_with(tmp.path(), |_path, _bytes| {
                Err((false, std::io::Error::other("disk full before rename")))
            })
            .unwrap_err();
        assert!(err.contains("disk full before rename"), "{err}");
        assert!(!id.merged, "pre-rename failure must leave merged=false");
        assert_eq!(id.heartbeat_identity().client_id, "legacy-host");

        // Post-rename dir-sync failure still returns Err, but reconciles live identity.
        let err = id
            .confirm_merge_with(tmp.path(), |_path, _bytes| {
                Err((true, std::io::Error::other("parent dir fsync failed")))
            })
            .unwrap_err();
        assert!(err.contains("parent dir fsync failed"), "{err}");
        assert!(
            id.merged,
            "post-rename sync failure must reconcile live identity with published record"
        );
        assert_eq!(id.heartbeat_identity().client_id, id.id.replace('-', ""));
        assert!(id.heartbeat_identity().new_client_id.is_none());
    }

    /// The server finds the 2.x device by the name Go sent, spaces and all.
    #[test]
    fn a_legacy_hostname_is_kept_as_go_sends_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let id = ClientIdentity::load_or_init(tmp.path(), Some(" my pc ")).unwrap();
        assert_eq!(id.heartbeat_identity().client_id, " my pc ");

        let blank = tempfile::TempDir::new().unwrap();
        let id = ClientIdentity::load_or_init(blank.path(), Some("  ")).unwrap();
        assert!(id.legacy_hostname.is_none() && id.merged);
    }

    /// CodeRabbit #1434 client_id.rs:80: a new identity whose rename succeeded but whose
    /// folder sync failed is not returned by a retry until a sync succeeds; the UUID is
    /// kept, and once synced later calls read it without syncing.
    #[test]
    fn r15_load_or_init_retries_the_owed_folder_sync() {
        let tmp = tempfile::TempDir::new().unwrap();
        let failing = |path: &Path, bytes: &[u8]| {
            crate::crypto::write_private_atomic_report_published(path, bytes)?;
            Err((true, std::io::Error::other("parent dir fsync failed")))
        };
        let syncs = std::cell::Cell::new(0usize);
        let sync_fails = |_: &Path| {
            syncs.set(syncs.get() + 1);
            Err(std::io::Error::other("still failing"))
        };
        let err =
            ClientIdentity::load_or_init_with(tmp.path(), None, failing, sync_fails).unwrap_err();
        assert!(err.contains("parent dir fsync failed"), "{err}");
        let published = ClientIdentity::validate_existing(tmp.path())
            .unwrap()
            .unwrap();

        let unused = |_: &Path, _: &[u8]| -> Result<(), (bool, std::io::Error)> {
            panic!("an identity on disk is never written again")
        };
        let err =
            ClientIdentity::load_or_init_with(tmp.path(), None, unused, sync_fails).unwrap_err();
        assert!(err.contains("still failing"), "{err}");
        assert_eq!(syncs.get(), 1);

        let sync_ok = |_: &Path| {
            syncs.set(syncs.get() + 1);
            Ok(())
        };
        let id = ClientIdentity::load_or_init_with(tmp.path(), None, unused, sync_ok).unwrap();
        assert_eq!(id.id, published.id, "the published UUID is kept");
        assert_eq!(syncs.get(), 2);
        let id = ClientIdentity::load_or_init_with(tmp.path(), None, unused, sync_ok).unwrap();
        assert_eq!(id.id, published.id);
        assert_eq!(syncs.get(), 2, "nothing is owed after a successful sync");
    }

    /// r15b re-check B2: the folder-sync debt follows the folder, not the path's
    /// spelling, and an identity this process did not write (a crash may have lost the
    /// write's sync) is synced once before this process first returns it.
    #[cfg(unix)]
    #[test]
    fn r15b_owed_sync_follows_the_folder_and_covers_a_fresh_process() {
        let tmp = tempfile::TempDir::new().unwrap();
        let app = tmp.path().join("app");
        fs::create_dir_all(&app).unwrap();
        let alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(&app, &alias).unwrap();
        let failing = |path: &Path, bytes: &[u8]| {
            crate::crypto::write_private_atomic_report_published(path, bytes)?;
            Err((true, std::io::Error::other("parent dir fsync failed")))
        };
        let syncs = std::cell::Cell::new(0usize);
        let sync_ok = |_: &Path| {
            syncs.set(syncs.get() + 1);
            Ok(())
        };
        let unused = |_: &Path, _: &[u8]| -> Result<(), (bool, std::io::Error)> {
            panic!("an identity on disk is never written again")
        };
        ClientIdentity::load_or_init_with(&app, None, failing, sync_ok).unwrap_err();
        let id = ClientIdentity::load_or_init_with(&alias, None, unused, sync_ok).unwrap();
        assert_eq!(
            syncs.get(),
            1,
            "the retry through an alias skipped the owed sync"
        );
        ClientIdentity::load_or_init_with(&app, None, unused, sync_ok).unwrap();
        assert_eq!(syncs.get(), 1, "synced once, under either spelling");
        assert!(!id.id.is_empty());

        // Written by an earlier process: synced on this process's first read only.
        let other = tmp.path().join("other");
        fs::create_dir_all(other.join("data")).unwrap();
        fs::copy(
            ClientIdentity::file_path(&app),
            ClientIdentity::file_path(&other),
        )
        .unwrap();
        let before = syncs.get();
        ClientIdentity::load_or_init_with(&other, None, unused, sync_ok).unwrap();
        assert_eq!(syncs.get(), before + 1, "a first read must sync the folder");
        ClientIdentity::load_or_init_with(&other, None, unused, sync_ok).unwrap();
        assert_eq!(syncs.get(), before + 1);
    }

    /// r15c re-check F8 (B2): the synced fact belongs to one identity file, not to the
    /// folder's path. A `data/` replaced at a synced path by another identity, and a
    /// `confirm_merge` whose rename published but whose sync failed, both owe a sync
    /// before the identity is returned again.
    #[test]
    fn r15c_owed_sync_is_bound_to_the_identity_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let app = tmp.path().join("app");
        fs::create_dir_all(&app).unwrap();
        let sync_ok = |_: &Path| Ok(());
        let sync_fails = |_: &Path| Err(std::io::Error::other("still failing"));
        let unused = |_: &Path, _: &[u8]| -> Result<(), (bool, std::io::Error)> {
            panic!("an identity on disk is never written again")
        };
        let write = crate::crypto::write_private_atomic_report_published;
        let first = ClientIdentity::load_or_init_with(&app, None, write, sync_ok).unwrap();
        ClientIdentity::load_or_init_with(&app, None, unused, sync_fails)
            .expect("a synced identity is returned without another sync");

        // Another identity now sits at the same path.
        fs::remove_dir_all(app.join("data")).unwrap();
        fs::create_dir_all(app.join("data")).unwrap();
        let other = ClientIdentity {
            id: Uuid::new_v4().to_string(),
            legacy_hostname: None,
            merged: true,
            pending_dir_sync: false,
        };
        fs::write(
            ClientIdentity::file_path(&app),
            serde_json::to_vec_pretty(&other).unwrap(),
        )
        .unwrap();
        let err = ClientIdentity::load_or_init_with(&app, None, unused, sync_fails)
            .expect_err("a replaced identity was returned unsynced");
        assert!(err.contains("still failing"), "{err}");
        assert_ne!(other.id, first.id);

        // A merge confirmation that published but did not sync.
        let legacy = tmp.path().join("legacy");
        fs::create_dir_all(&legacy).unwrap();
        let mut id =
            ClientIdentity::load_or_init_with(&legacy, Some("host"), write, sync_ok).unwrap();
        let published_unsynced = |path: &Path, bytes: &[u8]| {
            crate::crypto::write_private_atomic_report_published(path, bytes)?;
            Err((true, std::io::Error::other("parent dir fsync failed")))
        };
        assert!(id.confirm_merge_with(&legacy, published_unsynced).is_err());
        let err = ClientIdentity::load_or_init_with(&legacy, None, unused, sync_fails)
            .expect_err("the unsynced confirmation was returned");
        assert!(err.contains("still failing"), "{err}");
        let reread = ClientIdentity::load_or_init_with(&legacy, None, unused, sync_ok).unwrap();
        assert!(reread.merged);
    }

    /// client_id.rs:170: after a rename whose folder sync failed, a retry of
    /// `confirm_merge` writes and syncs again; only a successful sync clears the debt,
    /// and later calls are no-ops. The heartbeat stays UUID-only throughout.
    #[test]
    fn r19_confirm_merge_only_confirms_the_identity_on_disk() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("data")).unwrap();
        let mut held = ClientIdentity::load_or_init(tmp.path(), Some("old-host")).unwrap();
        // The folder is re-initialized with another identity while `held` is retained.
        fs::remove_file(ClientIdentity::file_path(tmp.path())).unwrap();
        let other = ClientIdentity::load_or_init(tmp.path(), Some("old-host")).unwrap();
        assert_ne!(other.id, held.id);
        assert!(held.confirm_merge(tmp.path()).is_err());
        let on_disk = ClientIdentity::validate_existing(tmp.path())
            .unwrap()
            .unwrap();
        assert_eq!(
            on_disk.id, other.id,
            "the newer identity is not overwritten"
        );
        assert!(!on_disk.merged);
        // A missing record is not recreated either.
        fs::remove_file(ClientIdentity::file_path(tmp.path())).unwrap();
        assert!(held.confirm_merge(tmp.path()).is_err());
        assert!(!ClientIdentity::file_path(tmp.path()).exists());
        // Control: the identity on disk is confirmed.
        let mut current = ClientIdentity::load_or_init(tmp.path(), Some("old-host")).unwrap();
        current.confirm_merge(tmp.path()).unwrap();
        assert!(
            ClientIdentity::validate_existing(tmp.path())
                .unwrap()
                .unwrap()
                .merged
        );
    }

    #[test]
    fn r11_confirm_merge_retries_the_owed_folder_sync() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut id = ClientIdentity::load_or_init(tmp.path(), Some("legacy-host")).unwrap();
        let calls = std::cell::Cell::new(0usize);
        let failing = |_: &Path, _: &[u8]| {
            calls.set(calls.get() + 1);
            Err((true, std::io::Error::other("parent dir fsync failed")))
        };
        assert!(id.confirm_merge_with(tmp.path(), failing).is_err());
        assert!(id.merged);
        assert!(id.heartbeat_identity().new_client_id.is_none());
        assert_eq!(calls.get(), 1);

        let ok = |path: &Path, bytes: &[u8]| {
            calls.set(calls.get() + 1);
            crate::crypto::write_private_atomic_report_published(path, bytes)
        };
        assert!(id.confirm_merge_with(tmp.path(), ok).is_ok());
        assert_eq!(calls.get(), 2, "the retry must write and sync again");
        let on_disk = ClientIdentity::load_or_init(tmp.path(), None).unwrap();
        assert!(on_disk.merged);
        assert_eq!(on_disk.id, id.id);

        assert!(id.confirm_merge_with(tmp.path(), ok).is_ok());
        assert_eq!(calls.get(), 2, "nothing is owed after a successful sync");
    }

    /// CodeRabbit #1434 client_id.rs:152: the heartbeat carries the UUID as 32
    /// lowercase hex digits, the form Fleet's merge accepts, before and after the merge.
    /// `data/.client_id` keeps the hyphenated form.
    #[test]
    fn r16_heartbeat_sends_the_uuid_in_simple_hex_form() {
        let is_fleet_uuid =
            |s: &str| s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        let tmp = tempfile::TempDir::new().unwrap();
        let mut id = ClientIdentity::load_or_init(tmp.path(), Some("legacy-host")).unwrap();
        assert_eq!(id.id.len(), 36, "the stored id keeps its hyphens");
        let hb = id.heartbeat_identity();
        assert_eq!(hb.client_id, "legacy-host");
        let new_id = hb.new_client_id.expect("a merge is requested");
        assert!(is_fleet_uuid(&new_id), "{new_id}");
        assert_eq!(new_id, id.id.replace('-', ""));

        id.confirm_merge(tmp.path()).unwrap();
        let after = id.heartbeat_identity();
        assert_eq!(
            after.client_id, new_id,
            "the merged id is the one Fleet stored"
        );
        assert!(after.new_client_id.is_none());
        let on_disk = ClientIdentity::validate_existing(tmp.path())
            .unwrap()
            .unwrap();
        assert_eq!(on_disk.id, id.id);
    }

    /// CodeRabbit #1434 client_id.rs:269: two confirmations for one folder in one
    /// process. The second, whose folder sync fails, cannot land between the first's
    /// write and its cache update, so the first never marks the second's file synced
    /// and a later load still owes a sync.
    #[cfg(unix)]
    #[test]
    fn r16_a_concurrent_confirmation_cannot_borrow_the_first_ones_sync() {
        use std::sync::mpsc;
        let tmp = tempfile::TempDir::new().unwrap();
        let app = tmp.path().to_path_buf();
        let mut first = ClientIdentity::load_or_init(&app, Some("host")).unwrap();
        let mut second = first.clone();
        let (written_tx, written_rx) = mpsc::channel::<()>();
        let app2 = app.clone();
        let racer = std::thread::spawn(move || {
            written_rx.recv().unwrap();
            let _ = second.confirm_merge_with(&app2, |path, bytes| {
                crate::crypto::write_private_atomic_report_published(path, bytes)?;
                Err((true, std::io::Error::other("second sync failed")))
            });
        });
        first
            .confirm_merge_with(&app, |path, bytes| {
                crate::crypto::write_private_atomic_report_published(path, bytes)?;
                written_tx.send(()).unwrap();
                // Leave the second confirmation time to run if nothing stops it.
                std::thread::sleep(std::time::Duration::from_millis(300));
                Ok(())
            })
            .unwrap();
        racer.join().unwrap();
        let synced = std::sync::atomic::AtomicUsize::new(0);
        let unused = |_: &Path, _: &[u8]| -> Result<(), (bool, std::io::Error)> {
            panic!("an identity on disk is never written again")
        };
        ClientIdentity::load_or_init_with(&app, None, unused, |_: &Path| {
            synced.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            synced.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the second confirmation's unsynced file was taken as synced"
        );
    }

    /// CodeRabbit #1434 client_id.rs:223 (r17): a reader that syncs the folder holds
    /// `.client_id.lock` through the cache update, so a confirmation that publishes a
    /// replacement during that sync (and fails its own sync) cannot be recorded as
    /// synced by the reader's earlier sync. The next load syncs again.
    #[test]
    fn r17_a_readers_sync_does_not_cover_a_replacement_published_during_it() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let tmp = tempfile::TempDir::new().unwrap();
        let app = tmp.path().to_path_buf();
        let unmerged = ClientIdentity::load_or_init(&app, Some("host")).unwrap();
        let mut first = unmerged.clone();
        first
            .confirm_merge_with(&app, |p, b| {
                crate::crypto::write_private_atomic_report_published(p, b)
            })
            .unwrap();
        forget_synced(&app);
        let unused = |_: &Path, _: &[u8]| -> Result<(), (bool, std::io::Error)> {
            panic!("an identity on disk is never written again")
        };
        let racer = std::sync::Mutex::new(None);
        ClientIdentity::load_or_init_with(&app, None, unused, |_: &Path| {
            let mut second = unmerged.clone();
            let app2 = app.clone();
            let handle = std::thread::spawn(move || {
                let _ = second.confirm_merge_with(&app2, |path, bytes| {
                    crate::crypto::write_private_atomic_report_published(path, bytes)?;
                    Err((true, std::io::Error::other("second sync failed")))
                });
            });
            // Leave the confirmation time to publish if nothing stops it.
            std::thread::sleep(std::time::Duration::from_millis(300));
            *racer.lock().unwrap() = Some(handle);
            Ok(())
        })
        .unwrap();
        racer.lock().unwrap().take().unwrap().join().unwrap();
        let synced = AtomicUsize::new(0);
        ClientIdentity::load_or_init_with(&app, None, unused, |_: &Path| {
            synced.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            synced.load(Ordering::SeqCst),
            1,
            "the replacement was taken as synced by the reader's earlier sync"
        );
    }
}
