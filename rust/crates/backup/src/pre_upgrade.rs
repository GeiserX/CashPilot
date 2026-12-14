//! Shared pre-upgrade backup (`backups/pre-4.0.0/`, `backups/pre-3.0.0/`),
//! process-lifetime `.migrate.lock`, disk-space preflight, and `restore_backup`
//! for CashPilot server, worker, and Desktop (§5.1, §5.4).
//!
//! Spec-driven: callers pass a [`BackupSpec`] naming the root folder, backup
//! label, and explicit entries (plain files, SQLite databases, or folders with
//! exclusions). No product-specific database names are hardcoded here.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use fs2::FileExt;
use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Exclusive lock file taken for the lifetime of a running CashPilot process
/// and checked by `restore_backup`.
pub const MIGRATE_LOCK_FILENAME: &str = ".migrate.lock";
/// Default backup label for the 3.x -> 4.0.0 server/worker upgrade.
pub const PRE_4_0_BACKUP_NAME: &str = "pre-4.0.0";
/// Default backup label for the 2.x -> 3.0.0 Desktop upgrade.
pub const PRE_3_0_BACKUP_NAME: &str = "pre-3.0.0";
/// Manifest written LAST to mark a backup complete.
pub const MANIFEST_FILENAME: &str = "manifest.json";
/// Synced marker written before restore commit phase and removed on completion (N3).
pub const RESTORE_IN_PROGRESS_FILENAME: &str = ".restore-in-progress";

const SAFETY_MARGIN_BYTES: u64 = 64 * 1024;
const RESTORE_TMP_SUFFIX: &str = ".restore.tmp";

/// One entry in a [`BackupSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    /// A single plain file at `rel_path` (skipped if absent).
    PlainFile(String),
    /// A SQLite database at `rel_path` (copied via SQLite backup API; `-wal`/`-shm`
    /// sidecars are accounted for in preflight and removed only after tmp+fsync on restore).
    SqliteFile(String),
    /// A directory under `root` (`""` means `root` itself).
    Folder {
        rel_path: String,
        recursive: bool,
        exclude_names: Vec<String>,
        exclude_prefixes: Vec<String>,
    },
}

/// Declarative specification of what to back up and restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSpec {
    pub root: PathBuf,
    pub label: String,
    pub entries: Vec<EntryKind>,
    /// When set, skip creating a fresh backup if the spec's SQLite database already exists
    /// at `PRAGMA user_version >= this value` (N7: pre-4.0.0 is taken only when DB < 23 or absent).
    pub skip_if_user_version_at_least: Option<i32>,
}

impl BackupSpec {
    /// Standard server `/data` spec (§1.8, §5.1 item 3).
    pub fn server(data_dir: impl Into<PathBuf>, label: impl Into<String>) -> Self {
        Self {
            root: data_dir.into(),
            label: label.into(),
            skip_if_user_version_at_least: Some(23),
            entries: vec![
                EntryKind::SqliteFile("cashpilot.db".into()),
                EntryKind::Folder {
                    rel_path: String::new(),
                    recursive: false,
                    exclude_names: vec![
                        MIGRATE_LOCK_FILENAME.into(),
                        RESTORE_IN_PROGRESS_FILENAME.into(),
                        "backups".into(),
                        "cashpilot.db".into(),
                        "cashpilot.db-wal".into(),
                        "cashpilot.db-shm".into(),
                        "cashpilot.db-journal".into(),
                        ".fleet_tls.lock".into(),
                    ],
                    exclude_prefixes: vec!["ipgeo.sqlite".into(), "ipq-".into(), ".tls_".into()],
                },
            ],
        }
    }

    /// Standard worker `/data` spec (§1.8, §5.1 item 3).
    pub fn worker(data_dir: impl Into<PathBuf>, label: impl Into<String>) -> Self {
        Self {
            root: data_dir.into(),
            label: label.into(),
            skip_if_user_version_at_least: None,
            entries: vec![
                EntryKind::SqliteFile(".node-accounts.db".into()),
                EntryKind::Folder {
                    rel_path: String::new(),
                    recursive: true,
                    exclude_names: vec![
                        MIGRATE_LOCK_FILENAME.into(),
                        RESTORE_IN_PROGRESS_FILENAME.into(),
                        "backups".into(),
                        ".node-accounts.db".into(),
                        ".node-accounts.db-wal".into(),
                        ".node-accounts.db-shm".into(),
                        ".node-accounts.db-journal".into(),
                    ],
                    exclude_prefixes: Vec::new(),
                },
            ],
        }
    }
}

/// Manifest stored at `<root>/backups/<label>/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    pub version: u32,
    pub name: String,
    /// Relative path (forward-slash separated) -> lowercase hex SHA-256.
    pub files: BTreeMap<String, String>,
    /// Relative paths in `files` that are SQLite databases (whose `-wal`/`-shm`/`-journal`
    /// sidecars must be cleared right before renaming into place on restore).
    #[serde(default)]
    pub sqlite_files: Vec<String>,
    /// True if a primary SQLite database file existed when the backup was taken (N7).
    #[serde(default)]
    pub source_db_present: bool,
    /// Source SQLite `PRAGMA user_version` recorded when the backup was taken (N7).
    #[serde(default)]
    pub source_user_version: Option<i32>,
}

/// Result of running the one-time pre-upgrade backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupOutcome {
    /// A complete backup with a valid `manifest.json` already existed; left untouched.
    AlreadyExists,
    /// Source DB was already at or above the target schema version; no pre-upgrade backup needed (N7).
    SkippedUpToDate { user_version: i32 },
    /// Created a new backup with `files_backed_up` entries.
    Created { files_backed_up: usize, bytes: u64 },
}

/// Fault injection points for matrix row 18 & M2/M3/K3 testing.
#[cfg(feature = "fault-injection")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupFault {
    MidCopy,
    BeforeManifest,
    RestoreMidCopy,
    /// Fires in the restore commit phase after sidecars are removed and before renames (K3).
    BeforeRestoreRenames,
}

/// Errors from locking, preflight, backup, or restore.
#[derive(Debug)]
pub enum PreUpgradeError {
    LockHeld,
    RestoreInProgress(PathBuf),
    InsufficientSpace { required: u64, available: u64 },
    MissingBackup(String),
    CorruptBackup(String),
    InvalidBackupName(String),
    Interrupted,
    Io(io::Error),
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
}

impl fmt::Display for PreUpgradeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LockHeld => f.write_str("another CashPilot process holds .migrate.lock"),
            Self::RestoreInProgress(marker) => write!(
                f,
                "a previous restore-backup did not finish (.restore-in-progress exists); re-run restore-backup to complete it, or delete {} to start on the current data",
                marker.display()
            ),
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
            Self::Interrupted => f.write_str("backup or restore interrupted"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
            // N6: show the SQLite error code without leaking trigger text or values.
            Self::Sqlite(e) => match e.sqlite_error_code() {
                Some(code) => write!(f, "SQLite backup error ({code:?})"),
                None => f.write_str("SQLite backup error"),
            },
            Self::Json(_) => f.write_str("manifest JSON error"),
        }
    }
}

impl std::error::Error for PreUpgradeError {}

impl From<io::Error> for PreUpgradeError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<rusqlite::Error> for PreUpgradeError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

impl From<serde_json::Error> for PreUpgradeError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

/// Process-lifetime guard holding an exclusive OS file lock on `<root>/.migrate.lock`.
/// Keep this alive for the full lifetime of a running server, worker, or Desktop process
/// so `restore_backup` refuses with `PreUpgradeError::LockHeld` while live (C1).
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
    /// Acquire a non-blocking exclusive lock on `<root>/.migrate.lock`.
    /// Returns `Err(PreUpgradeError::LockHeld)` if another handle or process holds it.
    pub fn try_acquire(root: impl AsRef<Path>) -> Result<Self, PreUpgradeError> {
        Self::try_acquire_with(root, |file| file.try_lock_exclusive())
    }

    fn try_acquire_with<F>(root: impl AsRef<Path>, lock_fn: F) -> Result<Self, PreUpgradeError>
    where
        F: FnOnce(&File) -> io::Result<()>,
    {
        let root = root.as_ref();
        fs::create_dir_all(root)?;
        let path = root.join(MIGRATE_LOCK_FILENAME);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        // N9: map ONLY fs2::lock_contended_error() to LockHeld; all other OS errors are I/O.
        if let Err(err) = lock_fn(&file) {
            let contended = fs2::lock_contended_error();
            if err.raw_os_error() == contended.raw_os_error() || err.kind() == contended.kind() {
                return Err(PreUpgradeError::LockHeld);
            }
            return Err(PreUpgradeError::Io(err));
        }
        Ok(Self { file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Refuse startup if an interrupted `restore_backup` left `.restore-in-progress` behind (N3).
pub fn check_no_restore_in_progress(root: &Path) -> Result<(), PreUpgradeError> {
    let marker = root.join(RESTORE_IN_PROGRESS_FILENAME);
    if marker.exists() {
        return Err(PreUpgradeError::RestoreInProgress(marker));
    }
    Ok(())
}

impl Drop for MigrateLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Atomically write `data` to `dest` via a sibling temp file, `sync_all`, rename, and
/// parent directory fsync. Sets Unix permissions to `mode` (e.g. `0o600`).
pub fn atomic_write_synced(dest: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let tmp = parent.join(format!(".{name}.tmp.{}", std::process::id()));
    {
        let mut file = open_private_write(&tmp, mode)?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    set_unix_mode(&tmp, mode)?;
    if let Err(err) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    sync_dir(parent)?;
    Ok(())
}

/// Copy `src` to `dest` and `sync_all` `dest`. Sets Unix mode when `mode` is `Some`.
pub fn copy_file_synced(src: &Path, dest: &Path, mode: Option<u32>) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut reader = File::open(src)?;
    let mut writer = match mode {
        Some(m) => open_private_write(dest, m)?,
        None => fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(dest)?,
    };
    io::copy(&mut reader, &mut writer)?;
    writer.sync_all()?;
    if let Some(m) = mode {
        set_unix_mode(dest, m)?;
    }
    Ok(())
}

/// Fsync a directory on Unix (no-op on platforms where directories cannot be opened for sync).
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        if let Ok(d) = File::open(dir) {
            d.sync_all()?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

fn open_private_write(path: &Path, mode: u32) -> io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
    }
    opts.open(path)
}

fn set_unix_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
    Ok(())
}

/// Estimate disk bytes required to create the backup described by `spec`.
pub fn estimate_backup_bytes(spec: &BackupSpec) -> Result<u64, PreUpgradeError> {
    if !spec.root.is_dir() {
        return Ok(SAFETY_MARGIN_BYTES);
    }
    let mut total: u64 = SAFETY_MARGIN_BYTES;
    for entry in collect_spec_entries(spec)? {
        if let Ok(meta) = fs::metadata(&entry.abs_path) {
            total = total.saturating_add(meta.len());
        }
        if entry.is_sqlite {
            let wal = PathBuf::from(format!("{}-wal", entry.abs_path.display()));
            if let Ok(meta) = fs::metadata(&wal) {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

/// Check available disk space on the filesystem containing `path` using `fs2::available_space`
/// (cross-platform: macOS, Linux, and Windows).
pub fn check_free_space(
    path: &Path,
    required_bytes: u64,
    available_override: Option<u64>,
) -> Result<(), PreUpgradeError> {
    let available = match available_override {
        Some(v) => v,
        None => {
            let probe = if path.exists() {
                path
            } else {
                path.parent().unwrap_or_else(|| Path::new("."))
            };
            fs2::available_space(probe)?
        }
    };
    if available < required_bytes {
        return Err(PreUpgradeError::InsufficientSpace {
            required: required_bytes,
            available,
        });
    }
    Ok(())
}

/// Create `<spec.root>/backups/<spec.label>/` once (idempotent).
/// - If `manifest.json` exists and parses validly -> `Ok(BackupOutcome::AlreadyExists)`.
/// - M1: If `manifest.json` exists but is corrupt/truncated -> `Err(PreUpgradeError::CorruptBackup)`
///   WITHOUT deleting or overwriting the backup directory.
/// - If `manifest.json` does not exist -> redoes any incomplete backup cleanly.
pub fn create_pre_upgrade_backup(spec: &BackupSpec) -> Result<BackupOutcome, PreUpgradeError> {
    create_pre_upgrade_backup_inner(spec, None, None)
}

/// Fault-injection test entry point (`fault-injection` feature only).
#[cfg(feature = "fault-injection")]
pub fn create_pre_upgrade_backup_with_hooks(
    spec: &BackupSpec,
    fault: Option<BackupFault>,
    available_space_override: Option<u64>,
) -> Result<BackupOutcome, PreUpgradeError> {
    create_pre_upgrade_backup_inner(spec, fault, available_space_override)
}

fn validate_backup_name(name: &str) -> Result<(), PreUpgradeError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
    {
        return Err(PreUpgradeError::InvalidBackupName(name.to_owned()));
    }
    Ok(())
}

fn create_pre_upgrade_backup_inner(
    spec: &BackupSpec,
    #[cfg(feature = "fault-injection")] fault: Option<BackupFault>,
    #[cfg(not(feature = "fault-injection"))] _fault: Option<()>,
    available_space_override: Option<u64>,
) -> Result<BackupOutcome, PreUpgradeError> {
    validate_backup_name(&spec.label)?;
    let backups_root = spec.root.join("backups");
    let backup_dir = backups_root.join(&spec.label);
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);

    // M1 + B2: If manifest.json exists at all, NEVER delete or overwrite the backup.
    // A corrupt/truncated manifest must refuse with CorruptBackup so pre-4.0.0 is preserved.
    // An empty manifest from a fresh install (no pre-4.0 files) is valid on startup -> AlreadyExists.
    if manifest_path.exists() {
        read_manifest(&manifest_path, &spec.label, false)?;
        return Ok(BackupOutcome::AlreadyExists);
    }

    // N7: Inspect primary SQLite DB user_version before deciding whether to take a backup.
    let (source_db_present, source_user_version) = inspect_source_sqlite_version(spec)?;
    if let (Some(min_ver), Some(actual_ver)) =
        (spec.skip_if_user_version_at_least, source_user_version)
        && actual_ver >= min_ver
    {
        return Ok(BackupOutcome::SkippedUpToDate {
            user_version: actual_ver,
        });
    }

    // Preflight free-space check before writing anything (§5.1 item 2).
    let required = estimate_backup_bytes(spec)?;
    check_free_space(&spec.root, required, available_space_override)?;

    // Clean any incomplete backup left without a manifest.
    if backup_dir.exists() {
        fs::remove_dir_all(&backup_dir)?;
    }
    fs::create_dir_all(&backups_root)?;
    set_unix_mode(&backups_root, 0o700)?;
    fs::create_dir_all(&backup_dir)?;
    set_unix_mode(&backup_dir, 0o700)?;

    let entries = collect_spec_entries(spec)?;
    let mut files_map = BTreeMap::new();
    let mut sqlite_files = Vec::new();
    let mut created_dirs = BTreeSet::new();
    created_dirs.insert(backup_dir.clone());
    let mut total_bytes: u64 = 0;

    for (idx, entry) in entries.iter().enumerate() {
        #[cfg(feature = "fault-injection")]
        if fault == Some(BackupFault::MidCopy) && idx > 0 {
            return Err(PreUpgradeError::Interrupted);
        }
        #[cfg(not(feature = "fault-injection"))]
        let _ = idx;

        let dest = backup_dir.join(&entry.rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
            let mut cur = parent;
            while cur != backup_dir && cur.starts_with(&backup_dir) {
                created_dirs.insert(cur.to_path_buf());
                let Some(next) = cur.parent() else {
                    break;
                };
                cur = next;
            }
        }
        if entry.is_sqlite {
            sqlite_backup_file_synced(&entry.abs_path, &dest)?;
            sqlite_files.push(entry.rel_key.clone());
        } else {
            copy_file_synced(&entry.abs_path, &dest, Some(0o600))?;
        }
        let (digest, len) = sha256_file(&dest)?;
        total_bytes = total_bytes.saturating_add(len);
        files_map.insert(entry.rel_key.clone(), digest);
    }

    #[cfg(feature = "fault-injection")]
    if fault == Some(BackupFault::BeforeManifest) {
        return Err(PreUpgradeError::Interrupted);
    }

    // N8: fsync every created parent dir BEFORE writing manifest.json.
    for dir in &created_dirs {
        sync_dir(dir)?;
    }

    let manifest = BackupManifest {
        version: 1,
        name: spec.label.clone(),
        files: files_map,
        sqlite_files,
        source_db_present,
        source_user_version,
    };
    let manifest_json = serde_json::to_vec_pretty(&manifest)?;
    atomic_write_synced(&manifest_path, &manifest_json, 0o600)?;
    sync_dir(&backup_dir)?;
    sync_dir(&backups_root)?;

    Ok(BackupOutcome::Created {
        files_backed_up: entries.len(),
        bytes: total_bytes,
    })
}

fn inspect_source_sqlite_version(
    spec: &BackupSpec,
) -> Result<(bool, Option<i32>), PreUpgradeError> {
    for kind in &spec.entries {
        if let EntryKind::SqliteFile(rel) = kind {
            validate_relative_key(rel)?;
            let abs = spec.root.join(rel);
            let Ok(meta) = fs::symlink_metadata(&abs) else {
                return Ok((false, None));
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Ok((false, None));
            }
            let conn = Connection::open_with_flags(&abs, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            conn.busy_timeout(Duration::from_secs(5))?;
            let uv: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            return Ok((true, Some(uv)));
        }
    }
    Ok((false, None))
}

/// Restore `<root>/backups/<backup_name>` back into `<root>`.
/// Refuses while another process holds `<root>/.migrate.lock` (C1).
/// Uses tmp -> fsync -> remove SQLite sidecars -> rename -> fsync dir so a copy failure
/// never deletes the live WAL or corrupts live files (M2, M3).
pub fn restore_backup(root: &Path, backup_name: &str) -> Result<BackupManifest, PreUpgradeError> {
    restore_backup_inner(root, backup_name, None)
}

/// Fault-injection test entry point for restore (`fault-injection` feature only).
#[cfg(feature = "fault-injection")]
pub fn restore_backup_with_fault(
    root: &Path,
    backup_name: &str,
    fault: Option<BackupFault>,
) -> Result<BackupManifest, PreUpgradeError> {
    restore_backup_inner(root, backup_name, fault)
}

fn restore_backup_inner(
    root: &Path,
    backup_name: &str,
    #[cfg(feature = "fault-injection")] fault: Option<BackupFault>,
    #[cfg(not(feature = "fault-injection"))] _fault: Option<()>,
) -> Result<BackupManifest, PreUpgradeError> {
    validate_backup_name(backup_name)?;
    let _lock = MigrateLock::try_acquire(root)?;

    let backup_dir = root.join("backups").join(backup_name);
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);
    if !manifest_path.is_file() {
        return Err(PreUpgradeError::MissingBackup(backup_name.to_owned()));
    }
    let manifest = read_manifest(&manifest_path, backup_name, true)?;

    // Verify EVERY manifest path (M7a) and SHA-256 before modifying anything in root.
    for (rel_key, expected_sha) in &manifest.files {
        validate_relative_key(rel_key)?;
        let src = backup_dir.join(rel_key);
        if !src.is_file() {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "missing file in backup: {rel_key}"
            )));
        }
        let (actual_sha, _) = sha256_file(&src)?;
        if &actual_sha != expected_sha {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "checksum mismatch for {rel_key}"
            )));
        }
    }

    // M3: Clean up any leftover *.restore.tmp files from an interrupted earlier restore.
    cleanup_restore_temps(root);

    let sqlite_set: BTreeSet<&str> = manifest.sqlite_files.iter().map(String::as_str).collect();

    // Stage ALL files to *.restore.tmp and fsync them BEFORE touching any live file or WAL (M2, M3).
    let mut staged: Vec<(PathBuf, PathBuf, bool)> = Vec::with_capacity(manifest.files.len());
    for rel_key in manifest.files.keys() {
        let src = backup_dir.join(rel_key);
        let dest = root.join(rel_key);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = restore_tmp_path(&dest);
        if let Err(err) = copy_file_synced(&src, &tmp, Some(0o600)) {
            let _ = fs::remove_file(&tmp);
            for (prev_tmp, _, _) in &staged {
                let _ = fs::remove_file(prev_tmp);
            }
            return Err(PreUpgradeError::Io(err));
        }
        let is_sqlite = sqlite_set.contains(rel_key.as_str());
        staged.push((tmp, dest, is_sqlite));

        // N4: fire RestoreMidCopy AFTER the SQLite file has been staged so the test proves
        // staging ran while the live WAL remained untouched and byte-equal.
        #[cfg(feature = "fault-injection")]
        if fault == Some(BackupFault::RestoreMidCopy) && is_sqlite {
            for (prev_tmp, _, _) in &staged {
                let _ = fs::remove_file(prev_tmp);
            }
            return Err(PreUpgradeError::Interrupted);
        }
    }

    // N3: Write a synced `.restore-in-progress` marker before the commit phase.
    let marker_path = root.join(RESTORE_IN_PROGRESS_FILENAME);
    atomic_write_synced(&marker_path, backup_name.as_bytes(), 0o600)?;

    // N1 + N3: Remove SQLite sidecars (-wal, -shm, -journal) strictly (any error except NotFound
    // is fatal BEFORE renaming!), then fsync their parent dirs before the renames.
    let mut sidecar_dirs = BTreeSet::new();
    for (_, dest, is_sqlite) in &staged {
        if *is_sqlite {
            for suffix in ["-wal", "-shm", "-journal"] {
                let sidecar = PathBuf::from(format!("{}{suffix}", dest.display()));
                if let Err(err) = remove_sidecar_strict(&sidecar) {
                    for (prev_tmp, _, _) in &staged {
                        let _ = fs::remove_file(prev_tmp);
                    }
                    return Err(PreUpgradeError::Io(err));
                }
            }
            if let Some(parent) = dest.parent() {
                sidecar_dirs.insert(parent.to_path_buf());
            }
        }
    }
    for dir in &sidecar_dirs {
        sync_dir(dir)?;
    }

    // K3: Fault point after sidecar removal and before renames to prove `.restore-in-progress`
    // was written and synced before the commit phase began.
    #[cfg(feature = "fault-injection")]
    if fault == Some(BackupFault::BeforeRestoreRenames) {
        return Err(PreUpgradeError::Interrupted);
    }

    // Commit phase: atomically rename staged files into place and fsync every parent dir.
    let mut synced_dirs = BTreeSet::new();
    for (tmp, dest, _) in staged {
        fs::rename(&tmp, &dest)?;
        if let Some(parent) = dest.parent() {
            synced_dirs.insert(parent.to_path_buf());
        }
    }
    for dir in synced_dirs {
        sync_dir(&dir)?;
    }

    // N3: Remove `.restore-in-progress` and fsync root dir once restore is complete.
    remove_sidecar_strict(&marker_path)?;
    sync_dir(root)?;

    Ok(manifest)
}

fn remove_sidecar_strict(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io::Error::new(
            e.kind(),
            format!("failed to remove sidecar {}: {e}", path.display()),
        )),
    }
}

fn restore_tmp_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(RESTORE_TMP_SUFFIX);
    PathBuf::from(s)
}

fn cleanup_restore_temps(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "backups" {
            continue;
        }
        if let Ok(ft) = entry.file_type() {
            if ft.is_file() && name.ends_with(RESTORE_TMP_SUFFIX) {
                let _ = fs::remove_file(&path);
            } else if ft.is_dir() {
                cleanup_restore_temps(&path);
            }
        }
    }
}

fn read_manifest(
    path: &Path,
    expected_name: &str,
    require_non_empty: bool,
) -> Result<BackupManifest, PreUpgradeError> {
    let raw = fs::read(path).map_err(|e| PreUpgradeError::CorruptBackup(e.to_string()))?;
    let manifest: BackupManifest = serde_json::from_slice(&raw)
        .map_err(|e| PreUpgradeError::CorruptBackup(format!("invalid manifest.json: {e}")))?;
    if manifest.version != 1 {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "unsupported manifest version {}",
            manifest.version
        )));
    }
    // B2 + N7: Refuse an empty manifest on restore with a clear explanation, while allowing
    // fresh-install empty manifests on the startup path. Always enforce name/folder match.
    if require_non_empty && manifest.files.is_empty() {
        return Err(PreUpgradeError::CorruptBackup(
            "this backup is empty because the install had no data before 4.0".to_owned(),
        ));
    }
    if manifest.name != expected_name {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "manifest name '{}' does not match backup folder '{}'",
            manifest.name, expected_name
        )));
    }
    Ok(manifest)
}

/// Reject path traversal, absolute paths, Windows drive letters (`C:...`), backslashes, and UNC paths (M7a).
pub fn validate_relative_key(rel: &str) -> Result<(), PreUpgradeError> {
    if rel.is_empty() || rel.starts_with('/') || rel.starts_with('\\') || rel.contains('\\') {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "unsafe relative path in manifest: {rel}"
        )));
    }
    // Reject Windows drive prefixes like "C:foo" or "c:/foo" on every OS.
    let bytes = rel.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "Windows drive path forbidden in manifest: {rel}"
        )));
    }
    for segment in rel.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(PreUpgradeError::CorruptBackup(format!(
                "unsafe path segment in manifest: {rel}"
            )));
        }
    }
    let p = Path::new(rel);
    if p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(PreUpgradeError::CorruptBackup(format!(
            "unsafe relative path in manifest: {rel}"
        )));
    }
    Ok(())
}

struct CollectedEntry {
    abs_path: PathBuf,
    rel_path: PathBuf,
    rel_key: String,
    is_sqlite: bool,
}

fn collect_spec_entries(spec: &BackupSpec) -> Result<Vec<CollectedEntry>, PreUpgradeError> {
    if !spec.root.is_dir() {
        return Ok(Vec::new());
    }
    let mut seen = BTreeSet::new();
    let mut entries = Vec::new();

    // Pass 1: explicit SqliteFile and PlainFile entries first so they claim their paths.
    for kind in &spec.entries {
        match kind {
            EntryKind::SqliteFile(rel) | EntryKind::PlainFile(rel) => {
                validate_relative_key(rel)?;
                let abs = spec.root.join(rel);
                let Ok(meta) = fs::symlink_metadata(&abs) else {
                    continue;
                };
                if meta.file_type().is_symlink() || !meta.is_file() {
                    continue;
                }
                if seen.insert(rel.clone()) {
                    entries.push(CollectedEntry {
                        abs_path: abs,
                        rel_path: PathBuf::from(rel),
                        rel_key: rel.clone(),
                        is_sqlite: matches!(kind, EntryKind::SqliteFile(_)),
                    });
                }
            }
            EntryKind::Folder { .. } => {}
        }
    }

    // Pass 2: Folder entries (skipping already-claimed paths, symlinks, and exclusions).
    for kind in &spec.entries {
        if let EntryKind::Folder {
            rel_path,
            recursive,
            exclude_names,
            exclude_prefixes,
        } = kind
        {
            if !rel_path.is_empty() {
                validate_relative_key(rel_path)?;
            }
            let base = if rel_path.is_empty() {
                spec.root.clone()
            } else {
                spec.root.join(rel_path)
            };
            if !base.is_dir() {
                continue;
            }
            collect_folder(
                &spec.root,
                &base,
                *recursive,
                exclude_names,
                exclude_prefixes,
                &mut seen,
                &mut entries,
            )?;
        }
    }

    entries.sort_by(|a, b| a.rel_key.cmp(&b.rel_key));
    Ok(entries)
}

fn collect_folder(
    root: &Path,
    dir: &Path,
    recursive: bool,
    exclude_names: &[String],
    exclude_prefixes: &[String],
    seen: &mut BTreeSet<String>,
    out: &mut Vec<CollectedEntry>,
) -> Result<(), PreUpgradeError> {
    for item in fs::read_dir(dir)? {
        let item = item?;
        let ft = item.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let name = item.file_name().to_string_lossy().into_owned();
        if name.ends_with(RESTORE_TMP_SUFFIX) {
            continue;
        }
        if dir == root
            && (exclude_names.iter().any(|e| e == &name)
                || exclude_prefixes.iter().any(|p| name.starts_with(p)))
        {
            continue;
        }
        let abs = item.path();
        if ft.is_dir() {
            if recursive {
                collect_folder(
                    root,
                    &abs,
                    recursive,
                    exclude_names,
                    exclude_prefixes,
                    seen,
                    out,
                )?;
            }
        } else if ft.is_file() {
            let rel_path = abs
                .strip_prefix(root)
                .expect("child under root")
                .to_path_buf();
            let rel_key = rel_path
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if seen.insert(rel_key.clone()) {
                out.push(CollectedEntry {
                    abs_path: abs,
                    rel_path,
                    rel_key,
                    is_sqlite: false,
                });
            }
        }
    }
    Ok(())
}

fn sqlite_backup_file_synced(src: &Path, dest: &Path) -> Result<(), PreUpgradeError> {
    // N6: Open source READ_WRITE so any 3.x hot rollback journal rolls back cleanly before backup.
    let reader = Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    reader.busy_timeout(Duration::from_secs(5))?;
    let mut writer = Connection::open(dest)?;
    {
        let backup = Backup::new(&reader, &mut writer)?;
        backup.run_to_completion(100, Duration::from_millis(10), None)?;
    }
    writer
        .close()
        .map_err(|(_, e)| PreUpgradeError::Sqlite(e))?;
    set_unix_mode(dest, 0o600)?;
    // N2: Open write(true) so FlushFileBuffers succeeds on Windows as well as Unix.
    fs::OpenOptions::new().write(true).open(dest)?.sync_all()?;
    Ok(())
}

fn sha256_file(path: &Path) -> Result<(String, u64), PreUpgradeError> {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// K11 (N9): Non-contention errors returned by `try_lock_exclusive` itself (after `open()`
    /// succeeds) must map to `PreUpgradeError::Io`, while `fs2::lock_contended_error()` maps to
    /// `PreUpgradeError::LockHeld`.
    #[test]
    fn k11_try_lock_non_contention_error_maps_to_io_not_lock_held() {
        let dir = tempfile::tempdir().unwrap();

        let err = MigrateLock::try_acquire_with(dir.path(), |_| {
            Err(io::Error::new(io::ErrorKind::Unsupported, "ENOLCK"))
        })
        .unwrap_err();
        assert!(
            matches!(err, PreUpgradeError::Io(ref e) if e.kind() == io::ErrorKind::Unsupported),
            "non-contention lock error must map to PreUpgradeError::Io, got {err:?}"
        );

        let contended_err =
            MigrateLock::try_acquire_with(dir.path(), |_| Err(fs2::lock_contended_error()))
                .unwrap_err();
        assert!(
            matches!(contended_err, PreUpgradeError::LockHeld),
            "contended lock error must map to PreUpgradeError::LockHeld, got {contended_err:?}"
        );
    }
}
