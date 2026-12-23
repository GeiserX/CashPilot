//! Disk-backed staging store for `.cpbackup` restore uploads
//! (`app/main.py:api_restore_upload`, `_restore_sweep`, `_restore_expire`).
//!
//! Only ciphertext-sealed `.cpbackup` bundles are written to `<DB_DIR>/restore-uploads/`.
//! The folder is created with `cashpilot_backup::create_private_dir` (`0o700` on Unix,
//! protected owner-only DACL on Windows) and each file with
//! `cashpilot_backup::create_private_file` (`O_CREAT | O_EXCL` `0o600` on Unix, verified
//! protected owner-only DACL on Windows).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cashpilot_server_jobs::jobs::restore_sweep::{RESTORE_UPLOADS_DIR, sweep_restore_uploads_dir};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

/// `RESTORE_UPLOAD_MAX`: 65 MiB (64 MiB worker export cap + header/encryption headroom).
pub const RESTORE_UPLOAD_MAX: usize = 65 * 1024 * 1024;
/// `RESTORE_UPLOAD_TTL`: 15 minutes.
pub const RESTORE_UPLOAD_TTL_SECS: i64 = 15 * 60;
/// `RESTORE_UPLOAD_MAX_PENDING`: at most 4 pending + receiving uploads at once.
pub const RESTORE_UPLOAD_MAX_PENDING: usize = 4;
/// `RESTORE_UPLOAD_IDLE`: 60 s per-chunk idle deadline.
pub const RESTORE_UPLOAD_IDLE: Duration = Duration::from_secs(60);
/// `_RESTORE_HEADER_MAX`: 64 KiB header cap.
pub const RESTORE_HEADER_MAX: usize = 64 * 1024;

/// Metadata for one staged upload waiting for its restore (`_restore_uploads` entry).
/// Never holds bundle bytes or passphrases.
#[derive(Clone)]
pub struct UploadEntry {
    pub id: String,
    pub path: PathBuf,
    pub slug: String,
    pub sha256: String,
    pub size: usize,
    pub uid: i64,
    pub made_on: Option<String>,
    pub created: i64,
}

impl std::fmt::Debug for UploadEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadEntry")
            .field("id", &self.id)
            .field("slug", &self.slug)
            .field("size", &self.size)
            .field("uid", &self.uid)
            .field("created", &self.created)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Inner {
    uploads: BTreeMap<String, UploadEntry>,
    receiving: BTreeSet<PathBuf>,
    inflight: BTreeSet<String>,
}

/// Shared upload staging registry, expiry timers, sweep, and single-flight lock.
pub struct RestoreUploads {
    data_dir: Option<PathBuf>,
    fixed_now: Option<DateTime<Utc>>,
    ttl: Duration,
    defer_interval: Duration,
    max_bytes: usize,
    idle_timeout: Duration,
    inner: Mutex<Inner>,
}

#[derive(Debug)]
pub enum BeginError {
    TooManyPending,
    TooLarge,
    Io(io::Error),
}

#[derive(Debug)]
pub enum AcquireError {
    NotFound,
    Busy(Box<UploadEntry>),
}

pub enum ReadUploadError {
    Changed,
}

enum ExpireAction {
    Done,
    Defer,
}

/// Drop guard that releases a `receiving` slot and removes any partial file on failure or disconnect.
pub struct ReceivingGuard {
    uploads: Arc<RestoreUploads>,
    path: PathBuf,
    armed: bool,
}

impl ReceivingGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ReceivingGuard {
    fn drop(&mut self) {
        if self.armed {
            if let Ok(mut g) = self.uploads.inner.lock() {
                g.receiving.remove(&self.path);
            }
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Drop guard that clears `_restore_inflight` when a restore attempt finishes.
pub struct InflightGuard {
    uploads: Arc<RestoreUploads>,
    sha256: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = self.uploads.inner.lock() {
            g.inflight.remove(&self.sha256);
        }
    }
}

impl RestoreUploads {
    pub fn new(data_dir: Option<PathBuf>, fixed_now: Option<DateTime<Utc>>) -> Self {
        Self {
            data_dir,
            fixed_now,
            ttl: Duration::from_secs(RESTORE_UPLOAD_TTL_SECS as u64),
            defer_interval: Duration::from_secs(1),
            max_bytes: RESTORE_UPLOAD_MAX,
            idle_timeout: RESTORE_UPLOAD_IDLE,
            inner: Mutex::new(Inner::default()),
        }
    }

    pub fn with_limits(
        mut self,
        ttl: Duration,
        defer_interval: Duration,
        max_bytes: usize,
        idle_timeout: Duration,
    ) -> Self {
        self.ttl = ttl;
        self.defer_interval = defer_interval;
        self.max_bytes = max_bytes;
        self.idle_timeout = idle_timeout;
        self
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn idle_timeout(&self) -> Duration {
        self.idle_timeout
    }

    pub fn uploads_dir(&self) -> Option<PathBuf> {
        self.data_dir.as_ref().map(|d| d.join(RESTORE_UPLOADS_DIR))
    }

    pub fn now_secs(&self) -> i64 {
        self.fixed_now.unwrap_or_else(Utc::now).timestamp()
    }

    /// `_restore_forget(upload_id)`: drop metadata and delete the file on disk.
    pub fn forget(&self, upload_id: &str) {
        let path = {
            let Ok(mut g) = self.inner.lock() else {
                return;
            };
            g.uploads
                .remove(upload_id)
                .map(|e| e.path)
                .or_else(|| self.uploads_dir().map(|d| d.join(upload_id)))
        };
        if let Some(p) = path {
            let _ = fs::remove_file(&p);
        }
    }

    /// `_restore_sweep()`: remove expired/missing uploads (sparing in-flight) and
    /// delete any unknown file in `<DB_DIR>/restore-uploads/` without following symlinks.
    pub fn sweep(&self) {
        self.sweep_locked(|| {});
    }

    #[cfg(test)]
    fn sweep_with_pause(&self, before_dir_sweep: impl FnOnce()) {
        self.sweep_locked(before_dir_sweep);
    }

    fn sweep_locked(&self, before_dir_sweep: impl FnOnce()) {
        let now = self.now_secs();
        let ttl_secs = self.ttl.as_secs() as i64;
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        let mut expired = Vec::new();
        for (id, entry) in &g.uploads {
            if g.inflight.contains(&entry.sha256) {
                continue;
            }
            if now - entry.created > ttl_secs || fs::symlink_metadata(&entry.path).is_err() {
                expired.push(id.clone());
            }
        }
        for id in expired {
            if let Some(entry) = g.uploads.remove(&id) {
                let _ = fs::remove_file(&entry.path);
            }
        }
        let mut keep: BTreeSet<PathBuf> = g.uploads.values().map(|e| e.path.clone()).collect();
        keep.extend(g.receiving.iter().cloned());
        before_dir_sweep();
        if let Some(data_dir) = &self.data_dir {
            sweep_restore_uploads_dir(data_dir, &keep);
        }
    }

    /// Reserve a receiving slot and create the private file `<DB_DIR>/restore-uploads/<upload_id>`.
    pub fn begin_receiving(
        self: &Arc<Self>,
        declared_len: Option<u128>,
        upload_id: &str,
    ) -> Result<(ReceivingGuard, File), BeginError> {
        self.sweep();
        let dir = self.uploads_dir().ok_or_else(|| {
            BeginError::Io(io::Error::new(
                io::ErrorKind::Unsupported,
                "restore uploads require a file-backed data directory",
            ))
        })?;
        let path = {
            let mut g = self
                .inner
                .lock()
                .map_err(|_| BeginError::Io(io::Error::other("upload lock poisoned")))?;
            if g.uploads.len() + g.receiving.len() >= RESTORE_UPLOAD_MAX_PENDING {
                return Err(BeginError::TooManyPending);
            }
            if declared_len.is_some_and(|n| n > self.max_bytes as u128) {
                return Err(BeginError::TooLarge);
            }
            cashpilot_backup::create_private_dir(&dir).map_err(BeginError::Io)?;
            let path = dir.join(upload_id);
            g.receiving.insert(path.clone());
            path
        };
        let guard = ReceivingGuard {
            uploads: Arc::clone(self),
            path: path.clone(),
            armed: true,
        };
        let file = cashpilot_backup::create_private_file(&path).map_err(BeginError::Io)?;
        Ok((guard, file))
    }

    /// Commit a validated upload, transfer its slot from `receiving` to `uploads`,
    /// and schedule the per-upload TTL expiry timer.
    pub fn finish_receiving(self: &Arc<Self>, mut guard: ReceivingGuard, entry: UploadEntry) {
        let upload_id = entry.id.clone();
        if let Ok(mut g) = self.inner.lock() {
            g.receiving.remove(&guard.path);
            guard.armed = false;
            g.uploads.insert(upload_id.clone(), entry);
        }
        self.spawn_expiry_timer(upload_id);
    }

    /// `_restore_expire(upload_id)`: delete after TTL, deferring while in flight.
    fn spawn_expiry_timer(self: &Arc<Self>, upload_id: String) {
        let this = Arc::clone(self);
        let ttl = self.ttl;
        let defer = self.defer_interval;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                tokio::time::sleep(ttl).await;
                loop {
                    match this.try_expire_once(&upload_id) {
                        ExpireAction::Done => break,
                        ExpireAction::Defer => tokio::time::sleep(defer).await,
                    }
                }
            });
        }
    }

    fn try_expire_once(&self, upload_id: &str) -> ExpireAction {
        let path = {
            let Ok(mut g) = self.inner.lock() else {
                return ExpireAction::Done;
            };
            let Some(entry) = g.uploads.get(upload_id) else {
                return ExpireAction::Done;
            };
            if g.inflight.contains(&entry.sha256) {
                return ExpireAction::Defer;
            }
            g.uploads.remove(upload_id).map(|e| e.path)
        };
        if let Some(p) = path {
            let _ = fs::remove_file(&p);
        }
        ExpireAction::Done
    }

    /// Look up `upload_id` for `uid` and mark its SHA-256 in flight (one restore at a time).
    pub fn acquire_inflight(
        self: &Arc<Self>,
        upload_id: &str,
        uid: i64,
    ) -> Result<(UploadEntry, InflightGuard), AcquireError> {
        self.sweep();
        let mut g = self.inner.lock().map_err(|_| AcquireError::NotFound)?;
        let entry = g
            .uploads
            .get(upload_id)
            .filter(|e| e.uid == uid)
            .cloned()
            .ok_or(AcquireError::NotFound)?;
        if !g.inflight.is_empty() {
            return Err(AcquireError::Busy(Box::new(entry)));
        }
        g.inflight.insert(entry.sha256.clone());
        let guard = InflightGuard {
            uploads: Arc::clone(self),
            sha256: entry.sha256.clone(),
        };
        Ok((entry, guard))
    }

    /// Read the staged file from disk (capped at `max_bytes + 1`) and verify its SHA-256.
    pub fn read_verified(&self, entry: &UploadEntry) -> Result<Vec<u8>, ReadUploadError> {
        let meta = fs::symlink_metadata(&entry.path).map_err(|_| ReadUploadError::Changed)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(ReadUploadError::Changed);
        }
        let file = File::open(&entry.path).map_err(|_| ReadUploadError::Changed)?;
        let cap = (self.max_bytes as u64).saturating_add(1);
        let mut buf = Vec::with_capacity(entry.size.min(self.max_bytes));
        file.take(cap)
            .read_to_end(&mut buf)
            .map_err(|_| ReadUploadError::Changed)?;
        if buf.len() > self.max_bytes {
            return Err(ReadUploadError::Changed);
        }
        let digest = hex::encode(Sha256::digest(&buf));
        if digest != entry.sha256 {
            return Err(ReadUploadError::Changed);
        }
        Ok(buf)
    }

    /// Test helper: inspect currently tracked upload IDs.
    #[cfg(test)]
    pub fn upload_count(&self) -> usize {
        self.inner.lock().map(|g| g.uploads.len()).unwrap_or(0)
    }

    /// Test helper: inspect currently receiving upload count.
    #[cfg(test)]
    pub fn receiving_count(&self) -> usize {
        self.inner.lock().map(|g| g.receiving.len()).unwrap_or(0)
    }

    /// Test helper: inspect currently in-flight restore count.
    #[cfg(test)]
    pub fn inflight_count(&self) -> usize {
        self.inner.lock().map(|g| g.inflight.len()).unwrap_or(0)
    }

    /// Test helper: backdate an upload's creation timestamp.
    #[cfg(test)]
    pub fn set_created_for_test(&self, upload_id: &str, created: i64) {
        if let Ok(mut g) = self.inner.lock()
            && let Some(entry) = g.uploads.get_mut(upload_id)
        {
            entry.created = created;
        }
    }

    /// Test helper: hold a SHA-256 in flight directly.
    #[cfg(test)]
    pub fn hold_inflight_for_test(self: &Arc<Self>, sha256: String) -> InflightGuard {
        if let Ok(mut g) = self.inner.lock() {
            g.inflight.insert(sha256.clone());
        }
        InflightGuard {
            uploads: Arc::clone(self),
            sha256,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn upload_arriving_during_sweep_is_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("restore-uploads")).unwrap();
        let uploads = Arc::new(RestoreUploads::new(Some(dir.path().to_path_buf()), None));

        let (entered_tx, entered_rx) = mpsc::channel();
        let u_sweep = Arc::clone(&uploads);
        let sweeper = std::thread::spawn(move || {
            u_sweep.sweep_with_pause(|| {
                entered_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(120));
            });
        });

        entered_rx.recv().unwrap();
        let (guard, _file) = uploads.begin_receiving(None, "newcomer").unwrap();
        sweeper.join().unwrap();
        assert!(
            guard.path().exists(),
            "sweep must not unlink an upload that started while the sweep was running"
        );
    }
}
