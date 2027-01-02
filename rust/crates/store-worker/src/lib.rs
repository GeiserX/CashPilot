//! CashPilot 4.0 worker `/data` persistence layer (§1.8, matrix rows 7, 18, 19).
//!
//! Preserves every 3.x worker file unchanged on upgrade:
//! - `.worker_id` (stable `client_id`)
//! - `.worker_key` (per-worker fleet key, redacted in `Debug`/`Display`)
//! - `.node-accounts.db` (`accounts(slug, instance, account_id)`)
//! - `.isolation_on`, `.routed`, `.restore_unfinished`
//! - `.fence_gated_stopped`, `.fence_gated_failed`, `.fence_gated_identity/`
//! - `.proxied_*` marker files

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cashpilot_backup::{
    BackupOutcome, BackupSpec, MANIFEST_FILENAME, MigrateLock, PRE_4_0_BACKUP_NAME,
    PRE_4_1_BACKUP_NAME, PreUpgradeError as BackupError, RESTORED_STAMP_4_1_FILENAME,
    RESTORED_STAMP_FILENAME, atomic_write_synced, check_no_restore_in_progress,
    create_pre_upgrade_backup, mark_snapshot_stale,
};
use cashpilot_config::secrets::read_key_file;
use rusqlite::{Connection, OpenFlags, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const WORKER_KEY_FILENAME: &str = ".worker_key";
pub const WORKER_ID_FILENAME: &str = ".worker_id";
pub const NODE_ACCOUNTS_DB_FILENAME: &str = ".node-accounts.db";
pub const ISOLATION_ON_FILENAME: &str = ".isolation_on";
pub const ROUTED_FILENAME: &str = ".routed";
pub const RESTORE_UNFINISHED_FILENAME: &str = ".restore_unfinished";
pub const FENCE_GATED_STOPPED_FILENAME: &str = ".fence_gated_stopped";
pub const FENCE_GATED_FAILED_FILENAME: &str = ".fence_gated_failed";
pub const FENCE_GATED_IDENTITY_DIR: &str = ".fence_gated_identity";
pub const PROXIED_MARKER_PREFIX: &str = ".proxied_";
/// `backups/.live_seal`: a digest of [`SEALED_FILES`] as a 4.0 worker last left them. It guards
/// the `pre-4.0.0` snapshot, and a 4.0 worker reads it again after a rollback. So this version
/// writes it only together with that snapshot, never for its own later writes.
pub const LIVE_SEAL_FILENAME: &str = ".live_seal";
/// The same digest as a 4.1 worker last left the files. It guards the `pre-4.1.0` snapshot.
pub const LIVE_SEAL_4_1_FILENAME: &str = ".live_seal-pre-4.1.0";
/// In `backups/` while `pre-4.0.0` is renewed. The old snapshot moves to its archive name before
/// the new folder is there, and without this file a start cut off in between would read that as
/// a snapshot which the user deleted.
pub const RENEWING_4_0_FILENAME: &str = ".renewing-pre-4.0.0";
/// The files an older worker run on the same `/data` can change and a restore would roll back: the
/// worker key and ID, and the account IDs with their rollback sidecars.
const SEALED_FILES: [&str; 5] = [
    WORKER_KEY_FILENAME,
    WORKER_ID_FILENAME,
    NODE_ACCOUNTS_DB_FILENAME,
    ".node-accounts.db-wal",
    ".node-accounts.db-journal",
];

/// Per-worker fleet key read from `<data_dir>/.worker_key`.
/// Never prints key material in `Debug` or `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct WorkerKey(String);

impl WorkerKey {
    pub fn new(raw: String) -> Self {
        Self(raw)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for WorkerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WorkerKey(<hidden>)")
    }
}

impl fmt::Display for WorkerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<hidden>")
    }
}

/// Errors from worker `/data` operations. Never contains key material or raw SQLite values.
pub enum WorkerStoreError {
    Backup(BackupError),
    Io(io::Error),
    Sqlite(rusqlite::Error),
    InvalidMarkerName(String),
}

impl fmt::Debug for WorkerStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backup(e) => f.debug_tuple("Backup").field(e).finish(),
            Self::Io(e) => f.debug_tuple("Io").field(&e.kind()).finish(),
            Self::Sqlite(e) => f
                .debug_tuple("Sqlite")
                .field(&e.sqlite_error_code())
                .finish(),
            Self::InvalidMarkerName(n) => f.debug_tuple("InvalidMarkerName").field(n).finish(),
        }
    }
}

impl fmt::Display for WorkerStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backup(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "worker data I/O error: {e}"),
            Self::Sqlite(_) => f.write_str("worker node-accounts database error"),
            Self::InvalidMarkerName(n) => write!(f, "invalid worker marker name: {n}"),
        }
    }
}

impl std::error::Error for WorkerStoreError {}

impl From<BackupError> for WorkerStoreError {
    fn from(e: BackupError) -> Self {
        Self::Backup(e)
    }
}

impl From<io::Error> for WorkerStoreError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<rusqlite::Error> for WorkerStoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

/// Summary returned by [`WorkerStore::open`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerOpenReport {
    /// What happened to the `pre-4.1.0` snapshot.
    pub backup: BackupOutcome,
    pub client_id: String,
    pub has_worker_key: bool,
    pub ephemeral_name_warning: bool,
}

/// Opened worker data directory.
/// Holds the process-lifetime `.migrate.lock` guard so `restore-backup` refuses while live (C1).
pub struct WorkerStore {
    _lock: MigrateLock,
    data_dir: PathBuf,
    client_id: String,
    worker_key: Option<WorkerKey>,
}

impl fmt::Debug for WorkerStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerStore")
            .field("data_dir", &self.data_dir)
            .field("client_id", &self.client_id)
            .field("has_worker_key", &self.worker_key.is_some())
            .finish()
    }
}

impl WorkerStore {
    /// Open a worker `/data` directory: take `.migrate.lock`, take the one-time snapshots of all
    /// worker files (`backups/pre-4.1.0/`, and `backups/pre-4.0.0/` for a 3.x folder), load `.worker_key` and
    /// `.worker_id` (using 3.x migration rules so no box 401s on upgrade).
    pub fn open(
        data_dir: impl AsRef<Path>,
        worker_name: &str,
        in_container: bool,
    ) -> Result<(Self, WorkerOpenReport), WorkerStoreError> {
        let data_dir = data_dir.as_ref().to_path_buf();
        fs::create_dir_all(&data_dir)?;

        // 1. Exclusive process-lifetime lock, incomplete-restore guard, + one-time snapshots (§5.1, C1, N3)
        let lock = MigrateLock::try_acquire(&data_dir)?;
        let data_dir = lock.root().to_path_buf();
        check_no_restore_in_progress(&data_dir)?;
        let backup = take_snapshots(&data_dir, &lock)?;

        // 2. Load .worker_key if present (never modified unless enrolled/discarded)
        let worker_key = load_worker_key(&data_dir)?;

        // 3. Load or migrate .worker_id (exact 3.x app/worker_api.py:321-365 rules)
        let (client_id, ephemeral_name_warning) =
            load_or_create_client_id(&data_dir, worker_name, worker_key.is_some(), in_container)?;
        write_seal(&data_dir, LIVE_SEAL_4_1_FILENAME)?;

        let report = WorkerOpenReport {
            backup,
            client_id: client_id.clone(),
            has_worker_key: worker_key.is_some(),
            ephemeral_name_warning,
        };
        Ok((
            Self {
                _lock: lock,
                data_dir,
                client_id,
                worker_key,
            },
            report,
        ))
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub fn worker_key(&self) -> Option<&WorkerKey> {
        self.worker_key.as_ref()
    }

    /// Persist a newly issued per-worker key with mode 0600, then adopt it in memory.
    pub fn save_worker_key(&mut self, key: &str) -> Result<(), WorkerStoreError> {
        let path = self.data_dir.join(WORKER_KEY_FILENAME);
        write_secret_file(&path, key.trim())?;
        self.worker_key = Some(WorkerKey::new(key.trim().to_owned()));
        self.reseal();
        Ok(())
    }

    /// Remove `.worker_key` so the next heartbeat re-enrols.
    pub fn discard_worker_key(&mut self) -> Result<(), WorkerStoreError> {
        let path = self.data_dir.join(WORKER_KEY_FILENAME);
        if path.exists() {
            fs::remove_file(&path)?;
        }
        self.worker_key = None;
        self.reseal();
        Ok(())
    }

    /// Read or mint a persistent UUID4 `account_id` for `(slug, instance)` in `.node-accounts.db`.
    /// Existing 3.x rows are returned unchanged (`app/worker_api.py:4054-4069`).
    pub fn node_account_id(&self, slug: &str, instance: i64) -> Result<String, WorkerStoreError> {
        let id = {
            let db = self.open_node_accounts_db()?;
            let fresh = Uuid::new_v4().to_string();
            db.execute(
                "INSERT OR IGNORE INTO accounts (slug, instance, account_id) VALUES (?1, ?2, ?3)",
                params![slug, instance, fresh],
            )?;
            db.query_row(
                "SELECT account_id FROM accounts WHERE slug = ?1 AND instance = ?2",
                params![slug, instance],
                |row| row.get::<_, String>(0),
            )?
        };
        self.reseal();
        Ok(id)
    }

    /// List all `(slug, instance, account_id)` entries in `.node-accounts.db`.
    pub fn list_node_accounts(&self) -> Result<Vec<(String, i64, String)>, WorkerStoreError> {
        let rows = {
            let db = self.open_node_accounts_db()?;
            let mut stmt = db.prepare(
                "SELECT slug, instance, account_id FROM accounts ORDER BY slug, instance",
            )?;
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        // Opening the database creates it and its table when missing.
        self.reseal();
        Ok(rows)
    }

    /// Record the sealed files as this worker left them, once its connection is closed. A
    /// failure is not reported: the next start then sees a change and takes one more snapshot,
    /// which keeps the old one.
    fn reseal(&self) {
        let _ = write_seal(&self.data_dir, LIVE_SEAL_4_1_FILENAME);
    }

    fn open_node_accounts_db(&self) -> Result<Connection, WorkerStoreError> {
        let path = self.data_dir.join(NODE_ACCOUNTS_DB_FILENAME);
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute(
            "CREATE TABLE IF NOT EXISTS accounts (
                slug TEXT,
                instance INTEGER,
                account_id TEXT NOT NULL,
                PRIMARY KEY(slug, instance)
            )",
            [],
        )?;
        Ok(db)
    }

    pub fn has_marker(&self, name: &str) -> bool {
        is_safe_marker_name(name) && self.data_dir.join(name).exists()
    }

    pub fn read_marker(&self, name: &str) -> Result<Option<String>, WorkerStoreError> {
        validate_marker_name(name)?;
        let path = self.data_dir.join(name);
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(fs::read_to_string(path)?))
    }

    pub fn write_marker(&self, name: &str, content: &str) -> Result<(), WorkerStoreError> {
        validate_marker_name(name)?;
        fs::write(self.data_dir.join(name), content)?;
        Ok(())
    }

    pub fn remove_marker(&self, name: &str) -> Result<bool, WorkerStoreError> {
        validate_marker_name(name)?;
        let path = self.data_dir.join(name);
        if path.exists() {
            fs::remove_file(path)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn is_isolation_on(&self) -> bool {
        self.has_marker(ISOLATION_ON_FILENAME)
    }

    pub fn is_routed(&self) -> bool {
        self.has_marker(ROUTED_FILENAME)
    }

    pub fn is_restore_unfinished(&self) -> bool {
        self.has_marker(RESTORE_UNFINISHED_FILENAME)
    }

    pub fn fence_gated_identity_dir(&self) -> PathBuf {
        self.data_dir.join(FENCE_GATED_IDENTITY_DIR)
    }

    /// List all `.proxied_*` marker filenames present in `<data_dir>`.
    pub fn list_proxied_markers(&self) -> Result<Vec<String>, WorkerStoreError> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.data_dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(PROXIED_MARKER_PREFIX) && entry.file_type()?.is_file() {
                out.push(name);
            }
        }
        out.sort();
        Ok(out)
    }
}

/// True when `name` looks like a Docker-assigned 12-hex container ID inside a container
/// (`app/worker_api.py:299-318`).
pub fn is_ephemeral_container_name(name: &str, in_container: bool) -> bool {
    in_container
        && name.len() == 12
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn load_worker_key(data_dir: &Path) -> Result<Option<WorkerKey>, WorkerStoreError> {
    let path = data_dir.join(WORKER_KEY_FILENAME);
    if !path.exists() {
        return Ok(None);
    }
    let raw = read_key_file(&path).map_err(|e| unreadable(&path, io::Error::other(e)))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(WorkerKey::new(trimmed.to_owned())))
    }
}

fn load_or_create_client_id(
    data_dir: &Path,
    worker_name: &str,
    has_worker_key: bool,
    in_container: bool,
) -> Result<(String, bool), WorkerStoreError> {
    let path = data_dir.join(WORKER_ID_FILENAME);
    if path.is_file() {
        let existing = fs::read_to_string(&path).map_err(|e| unreadable(&path, e))?;
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return Ok((trimmed.to_owned(), false));
        }
    }
    let mut ephemeral_warning = false;
    let cid = if has_worker_key && !is_ephemeral_container_name(worker_name, in_container) {
        // Pre-client_id 3.x worker with an enrolled key: preserve WORKER_NAME so it never 401s.
        worker_name.to_owned()
    } else {
        if has_worker_key {
            ephemeral_warning = true;
        }
        Uuid::new_v4().simple().to_string()
    };
    atomic_write_synced(&path, cid.as_bytes(), 0o600)?;
    Ok((cid, ephemeral_warning))
}

fn is_safe_marker_name(name: &str) -> bool {
    if matches!(
        name,
        ISOLATION_ON_FILENAME
            | ROUTED_FILENAME
            | RESTORE_UNFINISHED_FILENAME
            | FENCE_GATED_STOPPED_FILENAME
            | FENCE_GATED_FAILED_FILENAME
    ) {
        return true;
    }
    let Some(suffix) = name.strip_prefix(PROXIED_MARKER_PREFIX) else {
        return false;
    };
    if suffix.is_empty()
        || suffix == "."
        || suffix == ".."
        || suffix.ends_with('.')
        || suffix.ends_with(' ')
    {
        return false;
    }
    suffix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn validate_marker_name(name: &str) -> Result<(), WorkerStoreError> {
    if !is_safe_marker_name(name) {
        return Err(WorkerStoreError::InvalidMarkerName(name.to_owned()));
    }
    Ok(())
}

/// The start stops at a file it cannot read, so the error names the file and the repair.
fn unreadable(path: &Path, e: io::Error) -> io::Error {
    let path = path.display();
    io::Error::new(
        e.kind(),
        format!(
            "{path} cannot be read ({e}). Give the worker read access to this file, or put back a \
             copy of it from a backup, then start the worker again"
        ),
    )
}

/// Hex SHA-256 over each sealed file's name and state: absent, a symlink and its target, or a
/// regular file and its bytes. Only reads files, so it never changes a database or its WAL.
fn live_seal(data_dir: &Path) -> io::Result<String> {
    let mut hasher = Sha256::new();
    for name in SEALED_FILES {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        let path = data_dir.join(name);
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => hasher.update(b"-"),
            Err(e) => return Err(unreadable(&path, e)),
            Ok(meta) if meta.file_type().is_symlink() => {
                hasher.update(b"L");
                let target = fs::read_link(&path).map_err(|e| unreadable(&path, e))?;
                hasher.update(target.as_os_str().as_encoded_bytes());
            }
            Ok(meta) if meta.is_file() => {
                let bytes = fs::read(&path).map_err(|e| unreadable(&path, e))?;
                hasher.update(b"F");
                hasher.update((bytes.len() as u64).to_le_bytes());
                hasher.update(&bytes);
            }
            Ok(_) => hasher.update(b"O"),
        }
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Take the snapshots this start owes, and return what happened to `pre-4.1.0`.
///
/// The worker has no schema version, so only the seals and the restore stamps tell a restart
/// from a start after an older worker ran here. When one ran, a snapshot is older than what that
/// worker saved (a rotated key, new account IDs), and a restore would undo it. So the old
/// snapshot moves to `<label>-<n>` and a fresh one takes its name.
fn take_snapshots(data_dir: &Path, lock: &MigrateLock) -> Result<BackupOutcome, WorkerStoreError> {
    let backups = data_dir.join("backups");
    // A 4.0 binary knows only the first stamp, and writes it whichever folder it restores.
    let restored = path_exists(&backups.join(RESTORED_STAMP_FILENAME))?;
    if restored || !seal_matches(data_dir, PRE_4_1_BACKUP_NAME, LIVE_SEAL_4_1_FILENAME)? {
        mark_snapshot_stale(data_dir, PRE_4_1_BACKUP_NAME, lock)?;
    }

    let renewing = backups.join(RENEWING_4_0_FILENAME);
    // `pre-4.0.0` is the way back to 3.x. A folder a 4.0 worker sealed keeps the one it has, also
    // when the user deleted it: a new one would hold 4.0 data under the wrong name. While 4.1 is
    // the last worker that ran here, a difference from the 4.0 seal is this version's own write.
    let owed_4_0 = if path_exists(&backups.join(PRE_4_0_BACKUP_NAME).join(MANIFEST_FILENAME))? {
        // Not on the first start of 4.1: 4.0.x saved a new worker key without renewing its seal,
        // so there the seal says nothing. `pre-4.1.0` below then holds the files as they are.
        let older_worker_ran = path_exists(&backups.join(RESTORED_STAMP_4_1_FILENAME))?;
        restored
            || (older_worker_ran
                && !seal_matches(data_dir, PRE_4_0_BACKUP_NAME, LIVE_SEAL_FILENAME)?)
    } else {
        // A folder without its manifest, with the stamp still there, is a renewal that was cut off.
        (restored && path_exists(&backups.join(PRE_4_0_BACKUP_NAME))?)
            || !path_exists(&backups.join(LIVE_SEAL_FILENAME))?
            || path_exists(&renewing)?
    };
    if owed_4_0 {
        if path_exists(&backups.join(PRE_4_0_BACKUP_NAME))? {
            atomic_write_synced(&renewing, b"", 0o600)?;
        }
        mark_snapshot_stale(data_dir, PRE_4_0_BACKUP_NAME, lock)?;
        create_pre_upgrade_backup(&BackupSpec::worker(data_dir, PRE_4_0_BACKUP_NAME), lock)?;
        write_seal(data_dir, LIVE_SEAL_FILENAME)?;
    }
    // Also left over when the last start was cut off right after the new snapshot was complete.
    if path_exists(&renewing)? {
        fs::remove_file(&renewing)?;
    }

    let backup =
        create_pre_upgrade_backup(&BackupSpec::worker(data_dir, PRE_4_1_BACKUP_NAME), lock)?;
    // Record a baseline seal immediately after snapshot creation succeeds, before fallible
    // startup loads (.worker_key, .worker_id), so an unchanged retry reuses the snapshot
    // instead of archiving and duplicating it.
    write_seal(data_dir, LIVE_SEAL_4_1_FILENAME)?;
    // Without a `pre-4.0.0` to renew, nothing else takes this stamp away, and each later start
    // would take one more snapshot. What it asked for, a fresh `pre-4.1.0`, is there now.
    if restored && !owed_4_0 {
        fs::remove_file(backups.join(RESTORED_STAMP_FILENAME))?;
    }
    Ok(backup)
}

fn path_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// True when there is no snapshot `label` yet, or the sealed files are as `seal` records them.
/// A snapshot without a seal counts as changed: one extra snapshot never loses data.
fn seal_matches(data_dir: &Path, label: &str, seal: &str) -> Result<bool, WorkerStoreError> {
    let backups = data_dir.join("backups");
    if fs::symlink_metadata(backups.join(label).join(MANIFEST_FILENAME)).is_err() {
        return Ok(true);
    }
    let recorded = match fs::read_to_string(backups.join(seal)) {
        Ok(recorded) => recorded,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    Ok(recorded.trim() == live_seal(data_dir)?)
}

/// Record the sealed files as they are now, when a seal already exists: for a process that
/// writes `.worker_key` or `.node-accounts.db` itself without holding the [`WorkerStore`], so its
/// own write is not later read as an older worker's out-of-band change. Best effort, as
/// [`WorkerStore`]'s own reseal is.
pub fn reseal_existing(data_dir: &Path) {
    let seal = data_dir.join("backups").join(LIVE_SEAL_4_1_FILENAME);
    if fs::symlink_metadata(seal).is_ok() {
        let _ = write_seal(data_dir, LIVE_SEAL_4_1_FILENAME);
    }
}

/// Writes nothing when the seal is right already, so an ordinary restart needs no free space.
fn write_seal(data_dir: &Path, seal: &str) -> Result<(), WorkerStoreError> {
    let path = data_dir.join("backups").join(seal);
    let now = live_seal(data_dir)?;
    if fs::read_to_string(&path).is_ok_and(|recorded| recorded.trim() == now) {
        return Ok(());
    }
    atomic_write_synced(&path, now.as_bytes(), 0o600)?;
    Ok(())
}

fn write_secret_file(path: &Path, content: &str) -> io::Result<()> {
    atomic_write_synced(path, content.as_bytes(), 0o600)
}
