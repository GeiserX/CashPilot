//! Pre-upgrade backup (`backups/pre-4.0.0/`), exclusive `.migrate.lock`,
//! disk-space preflight, and `restore-backup` for CashPilot 4.0 (§5.1, §5.4).

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use fs2::FileExt;
use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::SERVER_DB_FILENAME;

/// Exclusive lock file taken during upgrade and checked by `restore-backup`.
pub const MIGRATE_LOCK_FILENAME: &str = ".migrate.lock";
/// Default backup name for the 3.x -> 4.0.0 upgrade.
pub const PRE_4_0_BACKUP_NAME: &str = "pre-4.0.0";
/// Manifest written LAST to mark a backup complete.
pub const MANIFEST_FILENAME: &str = "manifest.json";

const WORKER_NODE_ACCOUNTS_DB: &str = ".node-accounts.db";
const SAFETY_MARGIN_BYTES: u64 = 64 * 1024;

/// Which role's data directory is being backed up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackupRole {
    Server,
    Worker,
}

/// Manifest stored at `<data_dir>/backups/<name>/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    pub version: u32,
    pub role: BackupRole,
    pub name: String,
    /// Relative path (forward-slash separated) -> lowercase hex SHA-256.
    pub files: BTreeMap<String, String>,
}

/// Result of running the one-time pre-upgrade backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupOutcome {
    /// A complete backup with a valid `manifest.json` already existed; left untouched.
    AlreadyExists,
    /// Created a new backup with `files_backed_up` entries.
    Created { files_backed_up: usize, bytes: u64 },
}

/// Fault injection points for matrix row 18 (interrupted backup).
#[cfg(feature = "fault-injection")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupFault {
    BeforeManifest,
}

/// Errors from locking, preflight, backup, or restore.
#[derive(Debug)]
pub enum BackupError {
    LockHeld,
    InsufficientSpace { required: u64, available: u64 },
    MissingBackup(String),
    CorruptBackup(String),
    InvalidBackupName(String),
    Interrupted,
    Io(io::Error),
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LockHeld => f.write_str("another CashPilot process holds .migrate.lock"),
            Self::InsufficientSpace {
                required,
                available,
            } => write!(
                f,
                "insufficient disk space for pre-upgrade backup: need {required} bytes, only {available} bytes available"
            ),
            Self::MissingBackup(name) => {
                write!(f, "backup '{name}' does not exist or is incomplete")
            }
            Self::CorruptBackup(reason) => write!(f, "backup integrity check failed: {reason}"),
            Self::InvalidBackupName(name) => write!(f, "invalid backup name '{name}'"),
            Self::Interrupted => f.write_str("backup interrupted before writing manifest"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Sqlite(_) => f.write_str("SQLite backup error"),
            Self::Json(_) => f.write_str("manifest JSON error"),
        }
    }
}

impl std::error::Error for BackupError {}

impl From<io::Error> for BackupError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<rusqlite::Error> for BackupError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

impl From<serde_json::Error> for BackupError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

/// Guard holding an exclusive OS file lock on `<data_dir>/.migrate.lock`.
/// Dropping releases the lock.
pub struct MigrateLock {
    file: File,
    path: PathBuf,
}

impl fmt::Debug for MigrateLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MigrateLock")
            .field("path", &self.path)
            .finish()
    }
}

impl MigrateLock {
    /// Acquire a non-blocking exclusive lock on `<data_dir>/.migrate.lock`.
    /// Returns `Err(BackupError::LockHeld)` if another process currently holds it.
    pub fn try_acquire(data_dir: &Path) -> Result<Self, BackupError> {
        fs::create_dir_all(data_dir)?;
        let path = data_dir.join(MIGRATE_LOCK_FILENAME);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        file.try_lock_exclusive()
            .map_err(|_| BackupError::LockHeld)?;
        Ok(Self { file, path })
    }
}

impl Drop for MigrateLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Estimate the disk space (in bytes) required to back up `data_dir` for `role`.
pub fn estimate_backup_bytes(data_dir: &Path, role: BackupRole) -> Result<u64, BackupError> {
    if !data_dir.is_dir() {
        return Ok(SAFETY_MARGIN_BYTES);
    }
    let mut total: u64 = SAFETY_MARGIN_BYTES;
    for entry in collect_backup_entries(data_dir, role)? {
        if let Ok(meta) = fs::metadata(&entry.abs_path) {
            total = total.saturating_add(meta.len());
        }
        if entry.is_sqlite {
            // Include WAL size if present since SQLite backup materializes committed frames.
            let wal = PathBuf::from(format!("{}-wal", entry.abs_path.display()));
            if let Ok(meta) = fs::metadata(&wal) {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

/// Check available disk space on the filesystem containing `data_dir`.
pub fn check_free_space(
    data_dir: &Path,
    required_bytes: u64,
    available_override: Option<u64>,
) -> Result<(), BackupError> {
    let available = match available_override {
        Some(v) => v,
        None => available_disk_bytes(data_dir)?,
    };
    if available < required_bytes {
        return Err(BackupError::InsufficientSpace {
            required: required_bytes,
            available,
        });
    }
    Ok(())
}

#[cfg(unix)]
fn available_disk_bytes(path: &Path) -> Result<u64, BackupError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let probe = if path.exists() {
        path
    } else {
        path.parent().unwrap_or_else(|| Path::new("/"))
    };
    let c_path = CString::new(probe.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(BackupError::Io(io::Error::last_os_error()));
    }
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

#[cfg(not(unix))]
fn available_disk_bytes(_path: &Path) -> Result<u64, BackupError> {
    Ok(u64::MAX)
}

/// Create `<data_dir>/backups/pre-4.0.0/` once (idempotent).
/// Never overwrites a backup that already has a valid `manifest.json`.
/// Redoes an incomplete backup that lacks `manifest.json`.
pub fn create_pre_upgrade_backup(
    data_dir: &Path,
    role: BackupRole,
    backup_name: &str,
) -> Result<BackupOutcome, BackupError> {
    create_pre_upgrade_backup_inner(data_dir, role, backup_name, false, None)
}

/// Test helper with optional fault injection and free-space override (matrix row 18).
#[cfg(feature = "fault-injection")]
pub fn create_pre_upgrade_backup_with_hooks(
    data_dir: &Path,
    role: BackupRole,
    backup_name: &str,
    fault: Option<BackupFault>,
    available_space_override: Option<u64>,
) -> Result<BackupOutcome, BackupError> {
    create_pre_upgrade_backup_inner(
        data_dir,
        role,
        backup_name,
        fault == Some(BackupFault::BeforeManifest),
        available_space_override,
    )
}

fn validate_backup_name(name: &str) -> Result<(), BackupError> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(BackupError::InvalidBackupName(name.to_owned()));
    }
    Ok(())
}

fn create_pre_upgrade_backup_inner(
    data_dir: &Path,
    role: BackupRole,
    backup_name: &str,
    abort_before_manifest: bool,
    available_space_override: Option<u64>,
) -> Result<BackupOutcome, BackupError> {
    validate_backup_name(backup_name)?;
    let backup_dir = data_dir.join("backups").join(backup_name);
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);

    // A backup with a valid manifest is complete and never overwritten (§5.1 item 3).
    if manifest_path.is_file() && read_manifest(&manifest_path).is_ok() {
        return Ok(BackupOutcome::AlreadyExists);
    }

    // Preflight free-space check before writing anything (§5.1 item 2).
    let required = estimate_backup_bytes(data_dir, role)?;
    check_free_space(data_dir, required, available_space_override)?;

    // Clean any incomplete backup left without a manifest.
    if backup_dir.exists() {
        fs::remove_dir_all(&backup_dir)?;
    }
    fs::create_dir_all(&backup_dir)?;

    let entries = collect_backup_entries(data_dir, role)?;
    let mut files_map = BTreeMap::new();
    let mut total_bytes: u64 = 0;

    for entry in &entries {
        let dest = backup_dir.join(&entry.rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        if entry.is_sqlite {
            sqlite_backup_file(&entry.abs_path, &dest)?;
        } else {
            fs::copy(&entry.abs_path, &dest)?;
        }
        let (digest, len) = sha256_file(&dest)?;
        total_bytes = total_bytes.saturating_add(len);
        files_map.insert(entry.rel_key.clone(), digest);
    }

    if abort_before_manifest {
        return Err(BackupError::Interrupted);
    }

    let manifest = BackupManifest {
        version: 1,
        role,
        name: backup_name.to_owned(),
        files: files_map,
    };
    let manifest_json = serde_json::to_vec_pretty(&manifest)?;
    let tmp_manifest = backup_dir.join(".manifest.json.tmp");
    fs::write(&tmp_manifest, &manifest_json)?;
    fs::rename(&tmp_manifest, &manifest_path)?;

    Ok(BackupOutcome::Created {
        files_backed_up: entries.len(),
        bytes: total_bytes,
    })
}

/// Restore `<data_dir>/backups/<backup_name>` back into `<data_dir>`.
/// Refuses while another 4.x process holds `.migrate.lock` (§5.4).
pub fn restore_backup(data_dir: &Path, backup_name: &str) -> Result<BackupManifest, BackupError> {
    validate_backup_name(backup_name)?;
    let _lock = MigrateLock::try_acquire(data_dir)?;

    let backup_dir = data_dir.join("backups").join(backup_name);
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);
    if !manifest_path.is_file() {
        return Err(BackupError::MissingBackup(backup_name.to_owned()));
    }
    let manifest = read_manifest(&manifest_path)?;

    // Verify EVERY file's SHA-256 before modifying data_dir.
    for (rel_key, expected_sha) in &manifest.files {
        validate_relative_key(rel_key)?;
        let src = backup_dir.join(rel_key);
        if !src.is_file() {
            return Err(BackupError::CorruptBackup(format!(
                "missing file in backup: {rel_key}"
            )));
        }
        let (actual_sha, _) = sha256_file(&src)?;
        if &actual_sha != expected_sha {
            return Err(BackupError::CorruptBackup(format!(
                "checksum mismatch for {rel_key}"
            )));
        }
    }

    // Restore files back into data_dir.
    for rel_key in manifest.files.keys() {
        let src = backup_dir.join(rel_key);
        let dest = data_dir.join(rel_key);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        // Remove stale SQLite WAL/SHM sidecars before restoring a .db file.
        if rel_key == SERVER_DB_FILENAME || rel_key == WORKER_NODE_ACCOUNTS_DB {
            let _ = fs::remove_file(PathBuf::from(format!("{}-wal", dest.display())));
            let _ = fs::remove_file(PathBuf::from(format!("{}-shm", dest.display())));
        }
        let tmp = dest.with_extension("restore.tmp");
        fs::copy(&src, &tmp)?;
        fs::rename(&tmp, &dest)?;
    }

    Ok(manifest)
}

fn read_manifest(path: &Path) -> Result<BackupManifest, BackupError> {
    let raw = fs::read(path)?;
    let manifest: BackupManifest = serde_json::from_slice(&raw)?;
    if manifest.version != 1 {
        return Err(BackupError::CorruptBackup(format!(
            "unsupported manifest version {}",
            manifest.version
        )));
    }
    Ok(manifest)
}

fn validate_relative_key(rel: &str) -> Result<(), BackupError> {
    let p = Path::new(rel);
    if p.is_absolute()
        || p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(BackupError::CorruptBackup(format!(
            "unsafe relative path in manifest: {rel}"
        )));
    }
    Ok(())
}

struct BackupEntry {
    abs_path: PathBuf,
    rel_path: PathBuf,
    rel_key: String,
    is_sqlite: bool,
}

fn collect_backup_entries(
    data_dir: &Path,
    role: BackupRole,
) -> Result<Vec<BackupEntry>, BackupError> {
    if !data_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    match role {
        BackupRole::Server => {
            for item in fs::read_dir(data_dir)? {
                let item = item?;
                let file_type = item.file_type()?;
                if file_type.is_symlink() || !file_type.is_file() {
                    continue;
                }
                let name = item.file_name().to_string_lossy().into_owned();
                if should_exclude_server_file(&name) {
                    continue;
                }
                let is_sqlite = name == SERVER_DB_FILENAME;
                entries.push(BackupEntry {
                    abs_path: item.path(),
                    rel_path: PathBuf::from(&name),
                    rel_key: name,
                    is_sqlite,
                });
            }
        }
        BackupRole::Worker => {
            collect_worker_recursive(data_dir, data_dir, &mut entries)?;
        }
    }
    entries.sort_by(|a, b| a.rel_key.cmp(&b.rel_key));
    Ok(entries)
}

fn should_exclude_server_file(name: &str) -> bool {
    if name == MIGRATE_LOCK_FILENAME || name == "backups" {
        return true;
    }
    // SQLite WAL/SHM sidecars are captured via SQLite backup API on cashpilot.db.
    if name == "cashpilot.db-wal" || name == "cashpilot.db-shm" {
        return true;
    }
    // Caches excluded per §5.1 item 3.
    if name.starts_with("ipgeo.sqlite") || name.starts_with("ipq-") {
        return true;
    }
    // TLS files excluded per §5.1 item 3 (HA exclusion parity; 4.0 never changes them).
    if name.starts_with(".tls_") || name == ".fleet_tls.lock" {
        return true;
    }
    false
}

fn collect_worker_recursive(
    root: &Path,
    dir: &Path,
    out: &mut Vec<BackupEntry>,
) -> Result<(), BackupError> {
    for item in fs::read_dir(dir)? {
        let item = item?;
        let file_type = item.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let name = item.file_name().to_string_lossy().into_owned();
        if dir == root
            && (name == MIGRATE_LOCK_FILENAME
                || name == "backups"
                || name == ".node-accounts.db-wal"
                || name == ".node-accounts.db-shm")
        {
            continue;
        }
        let abs_path = item.path();
        if file_type.is_dir() {
            collect_worker_recursive(root, &abs_path, out)?;
        } else if file_type.is_file() {
            let rel_path = abs_path
                .strip_prefix(root)
                .expect("child path under root")
                .to_path_buf();
            let rel_key = rel_path
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let is_sqlite = rel_key == WORKER_NODE_ACCOUNTS_DB;
            out.push(BackupEntry {
                abs_path,
                rel_path,
                rel_key,
                is_sqlite,
            });
        }
    }
    Ok(())
}

fn sqlite_backup_file(src: &Path, dest: &Path) -> Result<(), BackupError> {
    let reader = Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    reader.busy_timeout(Duration::from_secs(5))?;
    let mut writer = Connection::open(dest)?;
    let backup = Backup::new(&reader, &mut writer)?;
    backup.run_to_completion(100, Duration::from_millis(10), None)?;
    Ok(())
}

fn sha256_file(path: &Path) -> Result<(String, u64), BackupError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok((hex, total))
}
