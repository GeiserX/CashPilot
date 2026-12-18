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
        // An identity is returned only once its folder is known synced in this process
        // (CodeRabbit #1434 client_id.rs:80, r15b re-check B2). The debt follows the
        // folder, not the spelling of its path, and it is not kept across processes:
        // a write by an earlier process may have lost its sync in a crash, so this
        // process syncs the folder once before it first returns an existing identity.
        if let Some(existing) = Self::validate_existing(app_dir)? {
            ensure_data_dir_synced(app_dir, &sync)?;
            return Ok(existing);
        }
        let data_dir = app_dir.join("data");
        fs::create_dir_all(&data_dir)
            .map_err(|e| format!("failed to create data directory: {e}"))?;
        let lock_path = data_dir.join(".client_id.lock");
        let lock_file = crate::crypto::open_regular_lock_file(&lock_path, true)
            .map_err(|e| format!("failed to open data/.client_id.lock: {e}"))?;
        lock_file
            .lock()
            .map_err(|e| format!("failed to lock data/.client_id.lock: {e}"))?;

        let res = Self::load_or_init_locked(app_dir, legacy_hostname, writer);
        let _ = lock_file.unlock();
        let (identity, wrote) = res?;
        if !wrote {
            ensure_data_dir_synced(app_dir, &sync)?;
        }
        Ok(identity)
    }

    /// Reads, or writes, the identity under the lock. `true`: this call wrote it (and the
    /// writer synced the folder).
    fn load_or_init_locked<W>(
        app_dir: &Path,
        legacy_hostname: Option<&str>,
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

        let legacy = legacy_hostname
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let identity = Self {
            id: Uuid::new_v4().to_string(),
            merged: legacy.is_none(),
            legacy_hostname: legacy,
            pending_dir_sync: false,
        };
        let bytes = serde_json::to_vec_pretty(&identity)
            .map_err(|e| format!("failed to serialize .client_id: {e}"))?;
        if let Err((published, e)) = writer(&path, &bytes) {
            if published {
                synced_data_dir(app_dir, Some(false));
            }
            return Err(format!("failed to write data/.client_id: {e}"));
        }
        synced_data_dir(app_dir, Some(true));
        Ok((identity, true))
    }

    /// Return the identity fields to send on the next heartbeat.
    pub fn heartbeat_identity(&self) -> HeartbeatIdentity {
        if !self.merged
            && let Some(ref legacy) = self.legacy_hostname
        {
            return HeartbeatIdentity {
                client_id: legacy.clone(),
                new_client_id: Some(self.id.clone()),
            };
        }
        HeartbeatIdentity {
            client_id: self.id.clone(),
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
        match writer(&path, &bytes) {
            Ok(()) => {
                self.merged = true;
                self.pending_dir_sync = false;
                Ok(())
            }
            Err((published, e)) => {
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

/// Whether this process knows the `data/` folder of `app_dir` synced since its
/// `.client_id` was written. Keyed by the folder's canonical path, so every spelling of
/// one folder shares the answer; a folder that cannot be canonicalized is never known
/// synced. `set` records (`Some(true)`) or clears (`Some(false)`) it; `None` only reads.
fn synced_data_dir(app_dir: &Path, set: Option<bool>) -> bool {
    use std::collections::BTreeSet;
    use std::sync::{Mutex, OnceLock};
    static SYNCED: OnceLock<Mutex<BTreeSet<PathBuf>>> = OnceLock::new();
    let Ok(key) = fs::canonicalize(app_dir.join("data")) else {
        return false;
    };
    let mut synced = SYNCED
        .get_or_init(|| Mutex::new(BTreeSet::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match set {
        Some(true) => {
            synced.insert(key.clone());
        }
        Some(false) => {
            synced.remove(&key);
        }
        None => {}
    }
    synced.contains(&key)
}

/// Sync `data/` of `app_dir` unless this process already knows it synced.
fn ensure_data_dir_synced<S>(app_dir: &Path, sync: &S) -> Result<(), String>
where
    S: Fn(&Path) -> std::io::Result<()>,
{
    if synced_data_dir(app_dir, None) {
        return Ok(());
    }
    sync(&app_dir.join("data"))
        .map_err(|e| format!("failed to sync data/ after writing .client_id: {e}"))?;
    synced_data_dir(app_dir, Some(true));
    Ok(())
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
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
    std::str::from_utf8(&buf[..len])
        .ok()
        .map(str::trim)
        .map(str::to_owned)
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
    String::from_utf16(&buf[..len as usize])
        .ok()
        .map(|s| s.trim().to_owned())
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
        assert_eq!(id.heartbeat_identity().client_id, id.id);
        assert!(id.heartbeat_identity().new_client_id.is_none());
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

    /// client_id.rs:170: after a rename whose folder sync failed, a retry of
    /// `confirm_merge` writes and syncs again; only a successful sync clears the debt,
    /// and later calls are no-ops. The heartbeat stays UUID-only throughout.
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
}
