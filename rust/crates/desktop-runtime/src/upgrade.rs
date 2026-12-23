//! Desktop 3.0 upgrade preflight (`--check`), fail-closed `backups/pre-3.0.0/` verification,
//! read-only sidecar-free SQLite inspection, and the single migration routine (`run_migration_locked`).
//!
//! `takeover::run` is the sole entry point for Desktop 3.0 upgrades and serializes all
//! migrations under `<appDir>/.takeover.lock`:
//! 1. Preflight (`--check` / `takeover::run` step 4) validates 1.x refusal, `config.json`,
//!    `data/.client_id`, free disk space, schema compatibility, master-key readability, and
//!    `backups/pre-3.0.0/` integrity without modifying live files or creating `-shm` sidecars;
//! 2. `takeover::run` stops verified old 2.x daemon helpers;
//! 3. `run_migration_locked` runs under `.takeover.lock` (key verification before mutation,
//!    `config.json` env carry-over and dead-field cleanup, atomic `Store::open_with_accounts`,
//!    verbatim preservation of `native/state.json` and undecryptable rows, and persisted UUID
//!    `data/.client_id` per M4);
//! 4. `takeover::run` rewrites the helper registration on disk and records `data/takeover.json`.

use crate::client_id::{ClientIdentity, device_hostname};
use crate::config::{carry_over_env_into_config, detect_desktop_1x, load_config, save_config};
use crate::crypto::load_native_registry_or_empty;
use crate::helper::{DEFAULT_STOP_POLL, DEFAULT_STOP_TIMEOUT, HelperManager};
use crate::keychain::{
    KeychainBackend, NEEDS_SIGNED_IN_SESSION, VerifyKeyError, preflight_master_key_full_scan,
    resolve_master_key_verified_with_stats,
};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const BACKUP_DIR_NAME: &str = "pre-3.0.0";
pub const BACKUP_MANIFEST_FILE: &str = "manifest.json";
/// Marker present while a snapshot still lacks completed restore verification.
/// Its presence makes the snapshot fail closed on retry.
pub const BACKUP_VERIFICATION_MARKER: &str = "pre-3.0.0.unverified";

/// Fault-injection hook compiled ONLY into test / `fault-injection` builds (Minor 4, M8).
#[cfg(any(test, feature = "fault-injection"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FaultPoint {
    #[default]
    None,
    /// Fail INSIDE the schema SQLite transaction after a write so SQLite rolls back atomically.
    DuringSchemaStep,
    /// Fail during key reading (row 18: refuses without minting).
    DuringKeyRead,
    /// Simulate insufficient free disk space during preflight.
    InsufficientDiskSpace,
    /// Fail immediately after `config.json` atomic rename, before DB migration.
    AfterConfigWrite,
    /// Fail immediately after DB schema commit, before `data/.client_id` persistence.
    AfterDbCommit,
    /// 2.x creates an Accounts database with a row right before Step 7 opens it.
    AccountsDbAppearsBeforeOpen,
    /// The Accounts database is replaced by a copy (another file) right before Step 7
    /// opens it.
    AccountsDbReplacedBeforeOpen,
    /// The empty Accounts database Step 7 just created is replaced by a database with a
    /// row after Step 7 opens it and before Step 7 checks it.
    AccountsDbReplacedAfterOpen,
}

/// The one pre-upgrade manifest, owned by `cashpilot-backup`: the producer writes it, this
/// admission check reads it, and `cashpilot_backup::restore_backup` restores from it. Desktop
/// keeps no manifest type of its own, so the three cannot disagree on the format.
pub use cashpilot_backup::{BACKUP_MANIFEST_VERSION, BackupManifest, BackupRole};

/// Fail-closed state of `<appDir>/backups/pre-3.0.0/` (M1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupState {
    /// No `backups/pre-3.0.0/` directory yet (c2's shared backup module will create it).
    Absent,
    /// `manifest.json` is present and every listed file matches its SHA-256 -> NEVER overwrite.
    Complete,
    /// `manifest.json` is present but corrupt or a listed file is missing/modified -> REFUSE, NEVER overwrite.
    CorruptManifest(String),
    /// `backups/pre-3.0.0/` exists without `manifest.json` -> incomplete (c2's shared backup module redoes it).
    IncompleteNoManifest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckFinding {
    pub level: String,
    pub code: String,
    pub message: String,
}

/// Output of `cashpilot-desktop --check [--upgrade] [--json]` (§3.9, §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckReport {
    /// 0 = ready, 1 = refuse, 2 = warnings.
    pub exit_code: u8,
    pub app_dir: String,
    pub backup_needed: bool,
    pub planned_steps: Vec<String>,
    pub findings: Vec<CheckFinding>,
}

pub struct UpgradeContext<'a> {
    pub app_dir: &'a Path,
    pub custom_data_dir: Option<&'a Path>,
    pub env: &'a BTreeMap<String, String>,
    pub keychain: &'a dyn KeychainBackend,
    pub helper: &'a dyn HelperManager,
    pub current_exe: &'a str,
    pub current_version: &'a str,
    pub legacy_hostname: Option<&'a str>,
    pub self_is_daemon: bool,
    pub stop_timeout: Duration,
    pub stop_poll_interval: Duration,
    #[cfg(any(test, feature = "fault-injection"))]
    pub fault: FaultPoint,
}

impl<'a> UpgradeContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app_dir: &'a Path,
        custom_data_dir: Option<&'a Path>,
        env: &'a BTreeMap<String, String>,
        keychain: &'a dyn KeychainBackend,
        helper: &'a dyn HelperManager,
        current_exe: &'a str,
        current_version: &'a str,
        legacy_hostname: Option<&'a str>,
        self_is_daemon: bool,
    ) -> Self {
        Self {
            app_dir,
            custom_data_dir,
            env,
            keychain,
            helper,
            current_exe,
            current_version,
            legacy_hostname,
            self_is_daemon,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            stop_poll_interval: DEFAULT_STOP_POLL,
            #[cfg(any(test, feature = "fault-injection"))]
            fault: FaultPoint::None,
        }
    }

    pub fn default_stop_timeout() -> Duration {
        DEFAULT_STOP_TIMEOUT
    }

    pub fn default_stop_poll() -> Duration {
        DEFAULT_STOP_POLL
    }
}

/// Open a regular file without following a final symlink on Unix (`O_NOFOLLOW`), and
/// without waiting for a writer when the entry is a FIFO (`O_NONBLOCK`),
/// verifying on the opened handle that it is a regular file.
fn open_regular_file_nofollow(path: &Path) -> Result<(fs::File, fs::Metadata), String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    Ok((file, meta))
}

/// Number of hard links to an open file on Windows (`nNumberOfLinks`), so a backup
/// entry that shares its data with another path is refused as on Unix.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn windows_link_count(file: &fs::File) -> Result<u32, String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    // SAFETY: a zeroed plain-data struct filled by the call on a handle we own.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(info.nNumberOfLinks)
}

/// Inspect `<appDir>/backups/pre-3.0.0/` without modifying anything (M1, #48).
/// A backup with `manifest.json` present is NEVER overwritten; if corrupt, aliased
/// (symlinked root/manifest, hard-linked file), or missing listed files, returns
/// `BackupState::CorruptManifest` so the upgrade refuses.
pub fn inspect_pre_300_backup(app_dir: &Path) -> BackupState {
    inspect_pre_300_backup_with_manifest(app_dir).0
}

/// [`inspect_pre_300_backup`], plus the manifest it verified when the state is
/// `Complete`. Decide coverage from this very value: the file on disk may change after
/// it was verified.
pub fn inspect_pre_300_backup_with_manifest(
    app_dir: &Path,
) -> (BackupState, Option<BackupManifest>) {
    inspect_pre_300_backup_with_marker_policy(app_dir, true)
}

/// Inspect a snapshot while its takeover-owned verification marker is present.
/// This is only for the writer that is actively verifying the snapshot. Startup
/// admission must use [`inspect_pre_300_backup_with_manifest`] so an unverified
/// snapshot is never reused.
pub fn inspect_pre_300_backup_with_marker(app_dir: &Path) -> (BackupState, Option<BackupManifest>) {
    inspect_pre_300_backup_with_marker_policy(app_dir, false)
}

fn inspect_pre_300_backup_with_marker_policy(
    app_dir: &Path,
    reject_marker: bool,
) -> (BackupState, Option<BackupManifest>) {
    let mut verified = None;
    let state = inspect_pre_300_backup_into(app_dir, &mut verified, reject_marker);
    (state, verified)
}

fn inspect_pre_300_backup_into(
    app_dir: &Path,
    verified: &mut Option<BackupManifest>,
    reject_marker: bool,
) -> BackupState {
    let backups_root = app_dir.join("backups");
    match fs::symlink_metadata(&backups_root) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return BackupState::CorruptManifest(format!(
                "backups directory {} is a symbolic link; refusing to trust non-independent backup root",
                backups_root.display()
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return BackupState::CorruptManifest(format!(
                "backups path {} is not a directory",
                backups_root.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return BackupState::Absent,
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "backups directory {} is unreadable: {e}",
                backups_root.display()
            ));
        }
    }

    if reject_marker {
        let rejected_marker = backups_root.join(BACKUP_VERIFICATION_MARKER);
        match fs::symlink_metadata(&rejected_marker) {
            Ok(_) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup {} has no completed restore verification; refusing to trust it",
                    rejected_marker.display()
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 rejection marker {} is unreadable: {e}",
                    rejected_marker.display()
                ));
            }
        }
    }

    let backup_dir = backups_root.join(BACKUP_DIR_NAME);
    match fs::symlink_metadata(&backup_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup root {} is a symbolic link; refusing to trust aliased backup root",
                backup_dir.display()
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup root {} is not a directory",
                backup_dir.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return BackupState::Absent,
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup root {} is unreadable: {e}",
                backup_dir.display()
            ));
        }
    }

    let manifest_path = backup_dir.join(BACKUP_MANIFEST_FILE);
    match fs::symlink_metadata(&manifest_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is a symbolic link; refusing to trust aliased manifest",
                manifest_path.display()
            ));
        }
        Ok(meta) if !meta.is_file() => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is not a regular file",
                manifest_path.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return BackupState::IncompleteNoManifest;
        }
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is unreadable: {e}",
                manifest_path.display()
            ));
        }
    }

    let (mut manifest_file, manifest_meta) = match open_regular_file_nofollow(&manifest_path) {
        Ok(v) => v,
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is unreadable: {e}; refusing to overwrite an existing backup",
                manifest_path.display()
            ));
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if manifest_meta.nlink() > 1 {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is hard-linked (nlink={}); refusing to trust non-independent manifest",
                manifest_path.display(),
                manifest_meta.nlink()
            ));
        }
    }
    #[cfg(windows)]
    {
        let _ = manifest_meta;
        match windows_link_count(&manifest_file) {
            Ok(n) if n > 1 => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} is hard-linked (links={n}); refusing to trust non-independent manifest",
                    manifest_path.display()
                ));
            }
            Ok(_) => {}
            Err(e) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} link count is unreadable: {e}",
                    manifest_path.display()
                ));
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = manifest_meta;

    let mut raw = String::new();
    if let Err(e) = std::io::Read::read_to_string(&mut manifest_file, &mut raw) {
        return BackupState::CorruptManifest(format!(
            "pre-3.0.0 backup manifest {} is unreadable: {e}; refusing to overwrite an existing backup",
            manifest_path.display()
        ));
    }
    let manifest: BackupManifest = match serde_json::from_str(&raw) {
        Ok(m) => m,
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} is corrupt JSON: {e}; refusing to overwrite an existing backup",
                manifest_path.display()
            ));
        }
    };
    // The shared reader's own rules (numeric format version, folder name, safe keys, and
    // `sqlite_files` for every database), so an admitted backup is one `restore_backup` reads
    // and whose SQLite sidecars it clears.
    if let Err(e) = cashpilot_backup::validate_manifest(&manifest, BACKUP_DIR_NAME) {
        return BackupState::CorruptManifest(format!(
            "pre-3.0.0 backup manifest {} does not follow the shared backup contract: {e}",
            manifest_path.display()
        ));
    }
    if manifest.role != Some(BackupRole::Desktop) {
        return BackupState::CorruptManifest(format!(
            "pre-3.0.0 backup manifest {} is not a Desktop snapshot (role {:?}); refusing to admit it",
            manifest_path.display(),
            manifest.role.map(BackupRole::as_str)
        ));
    }
    if manifest.files.is_empty() {
        return BackupState::CorruptManifest(format!(
            "pre-3.0.0 backup manifest {} lists no files; refusing to treat an empty manifest as complete",
            manifest_path.display()
        ));
    }
    let canonical_backup_dir = match fs::canonicalize(&backup_dir) {
        Ok(p) => p,
        Err(e) => {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup directory {} cannot be resolved: {e}",
                backup_dir.display()
            ));
        }
    };
    if let Ok(canonical_app_dir) = fs::canonicalize(app_dir)
        && (canonical_backup_dir == canonical_app_dir
            || canonical_app_dir.starts_with(&canonical_backup_dir))
    {
        return BackupState::CorruptManifest(format!(
            "pre-3.0.0 backup directory {} aliases the live app folder; refusing to trust non-independent backup",
            backup_dir.display()
        ));
    }

    // C1B-SPEC manifest rule (T16/T17, #48): check ONLY the manifest's own recorded entries
    // against the backup's contents, never against the live app folder (which changes
    // after the first launch). Confine every entry path to `backup_dir`, reject symlinks
    // and hard-linked files, require independent regular files, and hash the opened handle.
    for (rel, expected_hash) in &manifest.files {
        let rel_path = Path::new(rel);
        let bytes = rel.as_bytes();
        let has_windows_drive_prefix =
            bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        let starts_with_root_sep = rel.starts_with('/') || rel.starts_with('\\');
        if rel.is_empty()
            || crate::paths::is_absolute_any_os(rel_path)
            || has_windows_drive_prefix
            || starts_with_root_sep
            || rel_path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
            || rel.split(['/', '\\']).any(|seg| seg == "..")
        {
            return BackupState::CorruptManifest(format!(
                "pre-3.0.0 backup manifest {} contains unsafe entry path {rel}; refusing to traverse outside backup folder",
                manifest_path.display()
            ));
        }
        // Reject symlinks anywhere along the relative entry path so the backup cannot
        // point at live files outside `backup_dir`.
        let mut cursor = backup_dir.clone();
        for comp in rel_path.components() {
            if let std::path::Component::Normal(seg) = comp {
                cursor.push(seg);
                match fs::symlink_metadata(&cursor) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return BackupState::CorruptManifest(format!(
                            "pre-3.0.0 backup manifest {} entry {rel} traverses a symbolic link; refusing to trust non-independent backup",
                            manifest_path.display()
                        ));
                    }
                    Ok(_) => {}
                    Err(_) => {
                        return BackupState::CorruptManifest(format!(
                            "pre-3.0.0 backup manifest {} references missing file {rel}; refusing to overwrite an existing backup",
                            manifest_path.display()
                        ));
                    }
                }
            }
        }
        let file_path = backup_dir.join(rel_path);
        match fs::canonicalize(&file_path) {
            Ok(p) if p.starts_with(&canonical_backup_dir) => {}
            Ok(_) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} entry {rel} resolves outside backup directory",
                    manifest_path.display()
                ));
            }
            Err(_) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} references missing file {rel}; refusing to overwrite an existing backup",
                    manifest_path.display()
                ));
            }
        }
        let (mut opened, file_meta) = match open_regular_file_nofollow(&file_path) {
            Ok(v) => v,
            Err(e) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} entry {rel} is not an independent regular file: {e}",
                    manifest_path.display()
                ));
            }
        };
        #[cfg(windows)]
        match windows_link_count(&opened) {
            Ok(n) if n > 1 => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} entry {rel} is hard-linked (links={n}); refusing to trust non-independent backup",
                    manifest_path.display()
                ));
            }
            Ok(_) => {}
            Err(e) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} entry {rel} link count is unreadable: {e}",
                    manifest_path.display()
                ));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if file_meta.nlink() > 1 {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} entry {rel} is hard-linked (nlink={}); refusing to trust non-independent backup",
                    manifest_path.display(),
                    file_meta.nlink()
                ));
            }
            let live_candidate = app_dir.join(rel_path);
            if let Ok(live_meta) = fs::symlink_metadata(&live_candidate)
                && live_meta.dev() == file_meta.dev()
                && live_meta.ino() == file_meta.ino()
            {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} entry {rel} aliases the live file; refusing to trust non-independent backup",
                    manifest_path.display()
                ));
            }
        }
        #[cfg(not(unix))]
        let _ = file_meta;

        match sha256_reader(&mut opened, &file_path) {
            Ok(actual) if &actual == expected_hash => {}
            Ok(_) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} hash mismatch for {rel}; refusing to overwrite an existing backup",
                    manifest_path.display()
                ));
            }
            Err(_) => {
                return BackupState::CorruptManifest(format!(
                    "pre-3.0.0 backup manifest {} references missing file {rel}; refusing to overwrite an existing backup",
                    manifest_path.display()
                ));
            }
        }
    }
    *verified = Some(manifest);
    BackupState::Complete
}

/// The file identity of an Accounts database a takeover created, bound into its marker
/// [`crate::takeover::ACCOUNTS_DB_CREATED_FILE`]: the device (volume serial on Windows),
/// the inode (file index on Windows) and, where the platform reports it, the birth time.
/// A database created later at the same path is another file, so it does not match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountsDbIdentity {
    dev: u64,
    ino: u64,
    birth_ns: Option<u64>,
}

/// What `.takeover.run/accounts-db-created` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AccountsDbCreatedMarker {
    Absent,
    /// Empty: written by Step 7a just before Step 7 creates the database, not yet bound
    /// to the file Step 7 created.
    Pending,
    /// Bound to the database file Step 7 created.
    Bound(AccountsDbIdentity),
    /// Not a regular file, or content this version does not write: binds nothing.
    Unrecognised,
}

pub(crate) fn accounts_db_created_marker_path(app_dir: &Path) -> PathBuf {
    app_dir
        .join(crate::takeover::TAKEOVER_RUN_DIR)
        .join(crate::takeover::ACCOUNTS_DB_CREATED_FILE)
}

pub(crate) fn read_accounts_db_created_marker(
    app_dir: &Path,
) -> Result<AccountsDbCreatedMarker, String> {
    let marker = accounts_db_created_marker_path(app_dir);
    match fs::symlink_metadata(&marker) {
        Ok(meta) if !meta.is_file() => return Ok(AccountsDbCreatedMarker::Unrecognised),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AccountsDbCreatedMarker::Absent);
        }
        Err(e) => return Err(format!("cannot read {}: {e}", marker.display())),
    }
    let (mut file, _) = open_regular_file_nofollow(&marker)?;
    let mut raw = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut raw)
        .map_err(|e| format!("cannot read {}: {e}", marker.display()))?;
    if raw.is_empty() {
        return Ok(AccountsDbCreatedMarker::Pending);
    }
    Ok(serde_json::from_slice(&raw)
        .map(AccountsDbCreatedMarker::Bound)
        .unwrap_or(AccountsDbCreatedMarker::Unrecognised))
}

/// The identity of the regular file at `db`, without following a symbolic link.
pub(crate) fn accounts_db_identity(db: &Path) -> Result<AccountsDbIdentity, String> {
    let meta =
        fs::symlink_metadata(db).map_err(|e| format!("cannot stat {}: {e}", db.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", db.display()));
    }
    let birth_ns = meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| u64::try_from(d.as_nanos()).ok());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(AccountsDbIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
            birth_ns,
        })
    }
    #[cfg(windows)]
    {
        let (dev, ino) = windows_file_id(db)?;
        Ok(AccountsDbIdentity { dev, ino, birth_ns })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = birth_ns;
        Err(format!("cannot identify {} on this platform", db.display()))
    }
}

/// Volume serial number and file index of the file at `path`, opened without following
/// a reparse point.
#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_file_id(path: &Path) -> Result<(u64, u64), String> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_OPEN_REPARSE_POINT, GetFileInformationByHandle,
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    // SAFETY: a zeroed plain-data struct filled by the call on a handle we own.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
        return Err(format!(
            "cannot identify {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((u64::from(info.dwVolumeSerialNumber), index))
}

/// Whether the regular file at `db` provably holds no rows: every table in one consistent
/// read-only snapshot is empty. A file that cannot be read as SQLite is not provably empty.
pub(crate) fn accounts_db_holds_no_rows(db: &Path) -> Result<bool, String> {
    let meta =
        fs::symlink_metadata(db).map_err(|e| format!("cannot stat {}: {e}", db.display()))?;
    if !meta.is_file() {
        return Ok(false);
    }
    let guard = open_settled_db_readonly(db)?;
    connection_holds_no_rows(guard.connection(), db)
}

/// Whether every table the open connection `conn` (on `db`) sees is empty.
pub(crate) fn connection_holds_no_rows(conn: &Connection, db: &Path) -> Result<bool, String> {
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|e| format!("cannot list the tables of {}: {e}", db.display()))?;
    for table in tables {
        let quoted = table.replace('"', "\"\"");
        let has_row: bool = conn
            .query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM \"{quoted}\")"),
                [],
                |row| row.get(0),
            )
            .map_err(|e| format!("cannot read table {table} of {}: {e}", db.display()))?;
        if has_row {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Run by Step 7 on the connection it just opened on `db`, before anything is written
/// to the file. The connection now holds the file, so a replacement at the path after
/// this point does not change what Step 7 migrates. `expected` is what Step 5 observed:
/// - a database: the path must still name that very file, or the file Step 7 opened is
///   not the one the pre-3.0.0 backup was checked against;
/// - none: the file Step 7 opened is the one it just created, so it holds no rows. A
///   database with rows appeared after Step 7a and the backup never covered it.
///
/// Returns the identity of the file Step 7 opened. `Err` holds the refusal text.
/// `fail_after_mark` is a fault for tests: the proof stops right after it marks the file.
pub(crate) fn check_opened_accounts_db(
    db: &Path,
    expected: Option<&AccountsDbIdentity>,
    conn: &Connection,
    fail_after_mark: bool,
) -> Result<AccountsDbIdentity, String> {
    let live = match fs::symlink_metadata(db) {
        Ok(_) => accounts_db_identity(db)?,
        Err(e) => {
            return Err(format!(
                "cannot stat the Accounts database {} Step 7 opened: {e}",
                db.display()
            ));
        }
    };
    match expected {
        Some(checked) if live == *checked => Ok(live),
        Some(_) => Err(format!(
            "the Accounts database {} Step 7 opened is not the file the pre-3.0.0 backup was checked against; refusing to migrate it",
            db.display()
        )),
        None => match connection_holds_no_rows(conn, db)? {
            true => prove_created_accounts_db(db, conn, fail_after_mark),
            false => Err(format!(
                "the Accounts database {} Step 7 opened appeared after the pre-3.0.0 backup was checked and holds rows; refusing to migrate it",
                db.display()
            )),
        },
    }
}

/// The identity of the file at `db`, proven to be the very file `conn` opened and to hold
/// no rows. The identity at the path is read before and after a separate read of that
/// path, and must not change. The read must see a random schema cookie
/// (`schema_version`) written through `conn` (so it is the file `conn` holds) and no
/// rows. The connection's earlier cookie is then restored. Anything else is a refusal:
/// an identity is never bound to the created-database marker without this proof.
///
/// The mark is the schema cookie, not `user_version` or `application_id`, because no
/// validator reads the cookie: a run that stops before the restore leaves a database a
/// rerun still accepts. SQLite only compares the cookie for change, and the restore puts
/// back the value any other connection cached, so the mark never makes a stale schema
/// look current.
fn prove_created_accounts_db(
    db: &Path,
    conn: &Connection,
    fail_after_mark: bool,
) -> Result<AccountsDbIdentity, String> {
    use std::hash::{BuildHasher, Hasher};
    let refuse = |why: String| {
        format!(
            "the Accounts database {} Step 7 created cannot be proven to be the empty file at that path ({why}); refusing to migrate it",
            db.display()
        )
    };
    let original: i32 = conn
        .query_row("PRAGMA schema_version", [], |row| row.get(0))
        .map_err(|e| refuse(format!("cannot read its schema cookie: {e}")))?;
    // Positive and far below `i32::MAX`, so later schema changes never wrap it.
    let nonce = loop {
        let raw = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        let n = ((raw ^ (raw >> 32)) & 0x3fff_ffff) as i32;
        if n != 0 && n != original {
            break n;
        }
    };
    conn.pragma_update(None, "schema_version", nonce)
        .map_err(|e| refuse(format!("cannot mark the file Step 7 opened: {e}")))?;
    if fail_after_mark {
        return Err(refuse("fault injected after the mark".to_owned()));
    }
    let proven = (|| {
        let before = accounts_db_identity(db).map_err(&refuse)?;
        let guard = open_settled_db_readonly(db).map_err(&refuse)?;
        let seen: i32 = guard
            .connection()
            .query_row("PRAGMA schema_version", [], |row| row.get(0))
            .map_err(|e| refuse(format!("cannot read the file at the path: {e}")))?;
        if seen != nonce {
            return Err(refuse(
                "the file at the path is not the file Step 7 opened".to_owned(),
            ));
        }
        if !connection_holds_no_rows(guard.connection(), db)? {
            return Err(refuse("the file at the path holds rows".to_owned()));
        }
        drop(guard);
        let after = accounts_db_identity(db).map_err(&refuse)?;
        if before != after {
            return Err(refuse(
                "the file at the path changed while it was checked".to_owned(),
            ));
        }
        Ok(before)
    })();
    let restored = conn
        .pragma_update(None, "schema_version", original)
        .map_err(|e| refuse(format!("cannot restore its schema cookie: {e}")));
    match (proven, restored) {
        (Ok(identity), Ok(())) => Ok(identity),
        (Err(e), Ok(())) | (Ok(_), Err(e)) => Err(e),
        (Err(e), Err(restore)) => Err(format!("{e}; {restore}")),
    }
}

/// After Step 7, settle a pending marker. `opened` is the identity of the database Step 7
/// opened and checked ([`check_opened_accounts_db`]); the marker is bound to that file,
/// never to whatever is at the path now. Without one, Step 7 opened nothing it checked:
/// the marker is removed when no database exists, so it never stands for one that
/// appears later, and otherwise stays pending, which exempts only a database that holds
/// no rows. A bound, absent or unrecognised marker is left as it is.
pub(crate) fn settle_accounts_db_created_marker(
    app_dir: &Path,
    opened: Option<&AccountsDbIdentity>,
) -> Result<(), String> {
    if read_accounts_db_created_marker(app_dir)? != AccountsDbCreatedMarker::Pending {
        return Ok(());
    }
    let marker = accounts_db_created_marker_path(app_dir);
    if let Some(identity) = opened {
        let raw = serde_json::to_vec(identity)
            .map_err(|e| format!("cannot encode {}: {e}", marker.display()))?;
        return crate::crypto::write_private_atomic(&marker, &raw)
            .map_err(|e| format!("cannot write {}: {e}", marker.display()));
    }
    let db = app_dir.join("data").join(DATABASE_NAME);
    match fs::symlink_metadata(&db) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match fs::remove_file(&marker) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot remove {}: {e}", marker.display())),
            }
            let run_dir = app_dir.join(crate::takeover::TAKEOVER_RUN_DIR);
            crate::client_id::sync_dir(&run_dir)
                .map_err(|e| format!("cannot sync {}: {e}", run_dir.display()))
        }
        Err(e) => Err(format!("cannot stat {}: {e}", db.display())),
    }
}

/// The takeover migrates the live Accounts database, so a snapshot that does not hold it
/// cannot undo the takeover. Run on a `Complete` backup ([`inspect_pre_300_backup`] has
/// already verified every entry's path and SHA-256): when `data/cashpilot-desktop.db`
/// exists, the manifest must list it in both `files` and `sqlite_files`. Two databases
/// are exempt, because they hold no 2.x data the snapshot must restore:
/// - the very file a takeover created, named by the identity bound into its marker
///   [`crate::takeover::ACCOUNTS_DB_CREATED_FILE`]. Any other file at that path, such as
///   one 2.x creates after a rollback, needs coverage;
/// - under a pending marker (a takeover stopped between Step 7a and binding the file it
///   created), a database that provably holds no rows.
///
/// `Err` holds the refusal text. This form inspects the backup itself; the takeover and
/// `--check` use [`check_verified_backup_covers_live_accounts_db`] with the manifest
/// their own inspection verified.
pub fn check_backup_covers_live_accounts_db(app_dir: &Path) -> Result<(), String> {
    match inspect_pre_300_backup_with_manifest(app_dir) {
        (BackupState::Complete, Some(manifest)) => {
            check_verified_backup_covers_live_accounts_db(app_dir, &manifest).map(drop)
        }
        (state, _) => Err(format!(
            "the pre-3.0.0 backup is not complete ({state:?}); refusing to admit it"
        )),
    }
}

/// Why the live Accounts database needs no more from the snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountsDbCoverage {
    /// There is no live Accounts database.
    NoDatabase,
    /// The verified manifest lists it.
    InSnapshot,
    /// It is the very file a takeover created, bound into its marker.
    CreatedByTakeover,
    /// A takeover stopped while creating it, and it holds no rows now. Step 7 must find
    /// it still empty before it binds the marker.
    PendingAndEmpty,
}

/// The coverage check of [`check_backup_covers_live_accounts_db`] against `manifest`,
/// the manifest [`inspect_pre_300_backup_with_manifest`] verified. The manifest file is
/// never read again.
pub fn check_verified_backup_covers_live_accounts_db(
    app_dir: &Path,
    manifest: &BackupManifest,
) -> Result<AccountsDbCoverage, String> {
    let db_rel = format!("data/{DATABASE_NAME}");
    let db_path = app_dir.join("data").join(DATABASE_NAME);
    match fs::symlink_metadata(&db_path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AccountsDbCoverage::NoDatabase);
        }
        Err(e) => {
            return Err(format!(
                "cannot check whether the live Accounts database {db_rel} exists: {e}; refusing to admit the pre-3.0.0 backup"
            ));
        }
    }
    if manifest.files.contains_key(&db_rel) && manifest.sqlite_files.contains(&db_rel) {
        return Ok(AccountsDbCoverage::InSnapshot);
    }
    let marker_note = match read_accounts_db_created_marker(app_dir)? {
        AccountsDbCreatedMarker::Bound(created) => match accounts_db_identity(&db_path) {
            Ok(live) if live == created => return Ok(AccountsDbCoverage::CreatedByTakeover),
            Ok(_) => format!(
                "; it is not the file the takeover created ({} names another file)",
                crate::takeover::ACCOUNTS_DB_CREATED_FILE
            ),
            Err(e) => format!("; cannot match it to the file the takeover created: {e}"),
        },
        AccountsDbCreatedMarker::Pending => match accounts_db_holds_no_rows(&db_path) {
            Ok(true) => return Ok(AccountsDbCoverage::PendingAndEmpty),
            Ok(false) => {
                "; a takeover stopped while creating it, but it holds rows, so it may hold 2.x data"
                    .to_owned()
            }
            Err(e) => format!(
                "; a takeover stopped while creating it, and it cannot be proven empty: {e}"
            ),
        },
        AccountsDbCreatedMarker::Absent | AccountsDbCreatedMarker::Unrecognised => String::new(),
    };
    let manifest_path = app_dir
        .join("backups")
        .join(BACKUP_DIR_NAME)
        .join(BACKUP_MANIFEST_FILE);
    Err(format!(
        "pre-3.0.0 backup manifest {} does not cover the live Accounts database {db_rel}{marker_note}; refusing to change an installation the backup cannot restore",
        manifest_path.display()
    ))
}

/// Pure preflight (`--check [--upgrade]`): inspects `app_dir`, `config.json`,
/// `backups/pre-3.0.0/`, `native/state.json`, keychain/no-mint rule, and DB
/// compatibility without writing anything.
pub fn run_preflight(ctx: &UpgradeContext<'_>) -> CheckReport {
    let mut findings = Vec::new();
    let mut planned_steps = Vec::new();
    let mut refused = false;
    let mut warned = false;

    // 1. Check backup state (M1: fail closed on corrupt manifest; never overwrite).
    //    Align `--check` with daemon takeover: a legacy install without a complete
    //    pre-3.0.0 backup plans the snapshot the takeover writes (c2) and checks its room.
    //    The legacy test is takeover's own, so a folder holding only a 2.x
    //    `native/state.json` needs the backup here too.
    let has_legacy = crate::takeover::has_legacy_install(ctx.app_dir);
    let has_valid_client_id = ClientIdentity::validate_existing(ctx.app_dir)
        .ok()
        .flatten()
        .is_some();
    let is_legacy = has_legacy && !has_valid_client_id;

    let (backup_state, verified_manifest) = inspect_pre_300_backup_with_manifest(ctx.app_dir);
    let backup_needed = is_legacy
        && matches!(
            backup_state,
            BackupState::Absent | BackupState::IncompleteNoManifest
        );
    match &backup_state {
        BackupState::CorruptManifest(msg) => {
            refused = true;
            findings.push(CheckFinding {
                level: "refuse".to_owned(),
                code: "corrupt_backup_manifest".to_owned(),
                message: msg.clone(),
            });
        }
        BackupState::IncompleteNoManifest | BackupState::Absent if is_legacy => {
            // c2: the takeover writes the snapshot itself once the old helper is stopped
            // (Step 6b), so the check plans it and asks only for the room it needs.
            planned_steps.push(
                "write backups/pre-3.0.0/ (manifest last) after the old helper stops, and verify it restores"
                    .to_owned(),
            );
            let room = crate::final_backup::required_snapshot_bytes(ctx.app_dir).and_then(|snap| {
                let required = snap.saturating_add(
                    crate::takeover::required_takeover_disk_bytes(ctx.app_dir),
                );
                let avail = crate::takeover::available_disk_space(ctx.app_dir)?;
                if avail < required {
                    Err(format!(
                        "insufficient free disk space for the pre-3.0.0 backup ({avail} bytes available, {required} bytes required)"
                    ))
                } else {
                    Ok(())
                }
            });
            if let Err(msg) = room {
                refused = true;
                findings.push(CheckFinding {
                    level: "refuse".to_owned(),
                    code: "insufficient_disk_space".to_owned(),
                    message: msg,
                });
            }
        }
        BackupState::Complete if is_legacy => {
            // Only a takeover still to come migrates the live database; once the install
            // is 3.0, the database is its own and the old snapshot need not hold it.
            let covered = match &verified_manifest {
                Some(manifest) => {
                    check_verified_backup_covers_live_accounts_db(ctx.app_dir, manifest)
                }
                None => Err("the verified pre-3.0.0 backup manifest is missing".to_owned()),
            };
            if let Err(msg) = covered {
                refused = true;
                findings.push(CheckFinding {
                    level: "refuse".to_owned(),
                    code: "corrupt_backup_manifest".to_owned(),
                    message: msg,
                });
            }
        }
        BackupState::IncompleteNoManifest | BackupState::Absent | BackupState::Complete => {}
    }

    // 1b. Real free disk space check matching daemon takeover preflight.
    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == FaultPoint::InsufficientDiskSpace {
        refused = true;
        findings.push(CheckFinding {
            level: "refuse".to_owned(),
            code: "insufficient_disk_space".to_owned(),
            message: "insufficient free disk space for pre-3.0.0 backup".to_owned(),
        });
    }
    let required_bytes = crate::takeover::required_takeover_disk_bytes(ctx.app_dir);
    match crate::takeover::available_disk_space(ctx.app_dir) {
        Err(err) => {
            refused = true;
            findings.push(CheckFinding {
                level: "refuse".to_owned(),
                code: "insufficient_disk_space".to_owned(),
                message: format!("cannot verify free disk space: {err}"),
            });
        }
        Ok(avail) if avail < required_bytes => {
            refused = true;
            findings.push(CheckFinding {
                level: "refuse".to_owned(),
                code: "insufficient_disk_space".to_owned(),
                message: format!(
                    "insufficient free disk space ({avail} bytes available, {required_bytes} bytes required)"
                ),
            });
        }
        Ok(_) => {}
    }

    // 2. Load config.json and check Desktop 1.x refusal (D5, matrix row 27).
    // The same 1.x database locations takeover refuses (`takeover.rs` step 4a), with or
    // without config.json.
    if ctx.app_dir.join("desktop.db").exists()
        || ctx.app_dir.join("data").join("desktop.db").exists()
    {
        refused = true;
        findings.push(CheckFinding {
            level: "refuse".to_owned(),
            code: "desktop_1x_unsupported".to_owned(),
            message:
                "Desktop 1.x database (desktop.db) is unsupported; upgrade through Desktop 2.3 first"
                    .to_owned(),
        });
    }
    match load_config(ctx.app_dir) {
        Err(err) => {
            refused = true;
            findings.push(CheckFinding {
                level: "refuse".to_owned(),
                code: "invalid_config".to_owned(),
                message: err,
            });
        }
        Ok((mut cfg, _)) => {
            // Without config.json, `cfg` is empty and only the 1.x pairing files count.
            if let Some(reason) = detect_desktop_1x(ctx.app_dir, &cfg) {
                refused = true;
                findings.push(CheckFinding {
                    level: "refuse".to_owned(),
                    code: "desktop_1x_unsupported".to_owned(),
                    message: reason,
                });
            }
            if !cfg.legacy_timezone.is_empty() || cfg.legacy_auto_update {
                warned = true;
                findings.push(CheckFinding {
                    level: "warn".to_owned(),
                    code: "dead_settings_removed".to_owned(),
                    message:
                        "dead config.json fields (timezone/autoUpdate) will be dropped on save"
                            .to_owned(),
                });
            }
            let carry = carry_over_env_into_config(&mut cfg, ctx.env);
            if !carry.is_empty() {
                planned_steps.push(format!(
                    "carry over {} environment setting(s) into config.json",
                    carry.len()
                ));
            }
        }
    }

    // 3. Validate any existing `data/.client_id` before mutation.
    if let Err(err) = ClientIdentity::validate_existing(ctx.app_dir) {
        refused = true;
        findings.push(CheckFinding {
            level: "refuse".to_owned(),
            code: "invalid_client_id".to_owned(),
            message: err,
        });
    }

    // 3b. Tolerate corrupt native/state.json as empty (matching Go readRegistry(), Item 7).
    let _ = load_native_registry_or_empty(ctx.app_dir);

    // 4. Inspect DB compatibility & ciphertext (without creating -wal/-shm sidecars in the live dir)
    //    + full-scan key verification across SQLite and native/state.json (C2, M3, O4, R4-1).
    let db_path = ctx.app_dir.join("data").join(DATABASE_NAME);
    let mut db_guard: Option<ReadOnlyDbGuard> = None;
    if db_path.exists() {
        match open_settled_db_readonly(&db_path) {
            Err(err) => {
                refused = true;
                findings.push(CheckFinding {
                    level: "refuse".to_owned(),
                    code: "database_unreadable".to_owned(),
                    message: format!("cannot open {}: {err}", db_path.display()),
                });
            }
            Ok(guard) => {
                if let Err(err) = Store::validate_accounts_readonly(guard.connection()) {
                    refused = true;
                    findings.push(CheckFinding {
                        level: "refuse".to_owned(),
                        code: "database_incompatible".to_owned(),
                        message: format!("incompatible Desktop database: {err}"),
                    });
                } else {
                    db_guard = Some(guard);
                }
            }
        }
    }

    #[cfg(any(test, feature = "fault-injection"))]
    if ctx.fault == FaultPoint::DuringKeyRead {
        refused = true;
        findings.push(CheckFinding {
            level: "refuse".to_owned(),
            code: "key_read_fault".to_owned(),
            message: "fault injected during master key reading; refusing without minting"
                .to_owned(),
        });
    }

    if !refused
        && let Err(err) = preflight_master_key_full_scan(
            ctx.keychain,
            ctx.app_dir,
            db_guard.as_ref().map(ReadOnlyDbGuard::connection),
        )
    {
        refused = true;
        let (code, message) = match err {
            VerifyKeyError::ScanFailed(msg) => (
                if db_guard.is_some() {
                    "database_query_failed"
                } else {
                    "native_state_unreadable"
                },
                msg,
            ),
            VerifyKeyError::Key(crate::keychain::MasterKeyError::KeychainLocked(msg)) => {
                ("keychain_unavailable_or_locked", msg)
            }
            // CARRIED E: Credential Manager 1312 is its own outcome, never "unreadable".
            VerifyKeyError::Key(e @ crate::keychain::MasterKeyError::NeedsSignedInSession(_)) => {
                (NEEDS_SIGNED_IN_SESSION, e.to_string())
            }
            VerifyKeyError::Key(e) => ("master_key_unreadable", e.to_string()),
        };
        findings.push(CheckFinding {
            level: "refuse".to_owned(),
            code: code.to_owned(),
            message,
        });
    }
    drop(db_guard);

    if !ClientIdentity::file_path(ctx.app_dir).exists() {
        planned_steps.push("initialize persisted UUID data/.client_id".to_owned());
    }

    let exit_code = if refused {
        1
    } else if warned {
        2
    } else {
        0
    };

    CheckReport {
        exit_code,
        app_dir: ctx.app_dir.display().to_string(),
        backup_needed,
        planned_steps,
        findings,
    }
}

/// Parameters for the single migration routine used exclusively by `takeover::run`.
pub(crate) struct MigrationParams<'a> {
    pub app_dir: &'a Path,
    pub env: &'a BTreeMap<String, String>,
    pub keychain: &'a dyn KeychainBackend,
    pub legacy_hostname: Option<&'a str>,
    /// Run on the Accounts database connection right after it is opened, before anything
    /// is written to it; an error aborts the migration with nothing written to the file.
    pub check_opened_db: &'a dyn Fn(&Connection) -> Result<(), String>,
    /// Run inside the migration's write transaction, under SQLite's writer lock, before it
    /// commits; an error rolls the migration back.
    pub check_under_write_lock: &'a dyn Fn(&Connection) -> Result<(), String>,
    #[cfg(any(test, feature = "fault-injection"))]
    pub fault: FaultPoint,
}

/// Result of the single migration routine used exclusively by `takeover::run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MigrationOutput {
    pub client_id: ClientIdentity,
    pub undecryptable_rows: usize,
}

/// Single migration routine called under `.takeover.lock` exclusively by `takeover::run`.
pub(crate) fn run_migration_locked(params: MigrationParams<'_>) -> Result<MigrationOutput, String> {
    // 1. Validate existing `data/.client_id` UNDER the lock before any mutation.
    let existing_client_id = ClientIdentity::validate_existing(params.app_dir)?;
    let client_id_existed = existing_client_id.is_some();

    let data_dir = params.app_dir.join("data");
    let db_path = data_dir.join(DATABASE_NAME);
    let db_existed = db_path.exists();
    let (mut cfg, cfg_existed) = load_config(params.app_dir)?;
    let is_legacy = (cfg_existed || db_existed) && !client_id_existed;

    // 2. Validate/resolve the master key BEFORE mutating config.json or the database
    //    so a locked/missing/wrong key never leaves partially applied state.
    #[cfg(any(test, feature = "fault-injection"))]
    if params.fault == FaultPoint::DuringKeyRead {
        return Err("fault injected during key reading".to_owned());
    }
    let pre_db_guard = if db_existed {
        Some(
            open_settled_db_readonly(&db_path)
                .map_err(|e| format!("cannot open {}: {e}", db_path.display()))?,
        )
    } else {
        None
    };
    let (_resolved_key, scan_stats) = resolve_master_key_verified_with_stats(
        params.keychain,
        params.app_dir,
        pre_db_guard.as_ref().map(ReadOnlyDbGuard::connection),
        true,
    )
    .map_err(|err| match err {
        VerifyKeyError::ScanFailed(e) => e,
        VerifyKeyError::Key(e) => e.to_string(),
    })?;
    let undecryptable_rows = scan_stats.undecryptable;
    drop(pre_db_guard);
    if undecryptable_rows > 0 {
        eprintln!(
            "CashPilotClub Desktop warning: {undecryptable_rows} encrypted row(s) could not be decrypted with the active master key and were preserved verbatim"
        );
    }

    // 3. For a fresh install, initialize `data/.client_id` (merged=true) before creating
    //    config.json or the database so a transient error cannot leave newly created files
    //    behind that would cause a retry to misclassify as legacy.
    let mut fresh_client_id: Option<ClientIdentity> = None;
    if !is_legacy && !client_id_existed {
        fresh_client_id = Some(ClientIdentity::load_or_init(params.app_dir, None)?);
    }

    // 4. Write `config.json` atomically if changed or absent.
    let carry_over_events = carry_over_env_into_config(&mut cfg, params.env);
    let had_dead_fields = !cfg.legacy_timezone.is_empty() || cfg.legacy_auto_update;
    if !carry_over_events.is_empty() || had_dead_fields || !cfg_existed {
        save_config(params.app_dir, &cfg)?;
    } else {
        // A retry finds the settings an earlier run renamed into place, maybe without
        // its folder sync: sync now, so the migration never completes on a config.json
        // that a crash could still take back.
        crate::client_id::sync_dir(params.app_dir)
            .map_err(|e| format!("failed to sync the config.json folder: {e}"))?;
    }
    #[cfg(any(test, feature = "fault-injection"))]
    if params.fault == FaultPoint::AfterConfigWrite {
        return Err("fault injected after config.json rename".to_owned());
    }

    // 5. Schema open/upgrade via `store-desktop` (atomic transaction). The caller checks
    //    the file SQLite opened before anything is written to it.
    #[cfg(any(test, feature = "fault-injection"))]
    match params.fault {
        FaultPoint::AccountsDbAppearsBeforeOpen => fault_2x_creates_accounts_db(&data_dir)?,
        FaultPoint::AccountsDbReplacedBeforeOpen => fault_replace_accounts_db(&db_path)?,
        _ => {}
    }
    #[cfg(any(test, feature = "fault-injection"))]
    let fail_schema = params.fault == FaultPoint::DuringSchemaStep;
    #[cfg(not(any(test, feature = "fault-injection")))]
    let fail_schema = false;
    let store = Store::open_with_accounts_checked(
        &data_dir,
        |conn| {
            #[cfg(any(test, feature = "fault-injection"))]
            if params.fault == FaultPoint::AccountsDbReplacedAfterOpen {
                fault_replace_accounts_db_with_rows(&data_dir)
                    .map_err(cashpilot_store_desktop::Error::Unsupported)?;
            }
            (params.check_opened_db)(conn).map_err(cashpilot_store_desktop::Error::Unsupported)
        },
        |tx| {
            if fail_schema {
                return Err(cashpilot_store_desktop::Error::Unsupported(
                    "fault injected inside schema transaction".to_owned(),
                ));
            }
            (params.check_under_write_lock)(tx).map_err(cashpilot_store_desktop::Error::Unsupported)
        },
    )
    .map_err(|e| {
        if fail_schema {
            format!("schema step rolled back: {e}")
        } else {
            format!("failed to open Desktop database: {e}")
        }
    })?;
    drop(store);

    #[cfg(any(test, feature = "fault-injection"))]
    if params.fault == FaultPoint::AfterDbCommit {
        return Err("fault injected after DB commit, before client_id persistence".to_owned());
    }

    // 6. Preserve `native/state.json` plaintext (corrupt treated as empty).
    let _ = load_native_registry_or_empty(params.app_dir);

    // 7. Initialize persisted UUID `data/.client_id` (idempotent).
    let client_id = if let Some(id) = fresh_client_id {
        id
    } else if let Some(id) = existing_client_id {
        id
    } else {
        let legacy_host = if cfg_existed || db_existed {
            Some(
                params
                    .legacy_hostname
                    .map(str::to_owned)
                    .unwrap_or_else(device_hostname),
            )
        } else {
            None
        };
        ClientIdentity::load_or_init(params.app_dir, legacy_host.as_deref())?
    };

    Ok(MigrationOutput {
        client_id,
        undecryptable_rows,
    })
}

/// What a 2.x launch does on a folder with no Accounts database: create one with a row.
#[cfg(any(test, feature = "fault-injection"))]
pub(crate) fn fault_2x_creates_accounts_db(data_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(data_dir).map_err(|e| format!("fault: {e}"))?;
    Store::open(data_dir)
        .and_then(Store::close)
        .map_err(|e| format!("fault: {e}"))?;
    let conn = Connection::open(data_dir.join(DATABASE_NAME)).map_err(|e| format!("fault: {e}"))?;
    conn.execute(
        "INSERT INTO earnings(platform,balance,currency,created_at) VALUES ('p',2,'USD','then')",
        [],
    )
    .map(drop)
    .map_err(|e| format!("fault: {e}"))
}

/// Replace the Accounts database with another file that holds a row, by a rename over it.
#[cfg(any(test, feature = "fault-injection"))]
fn fault_replace_accounts_db_with_rows(data_dir: &Path) -> Result<(), String> {
    let other = data_dir.with_file_name("data.replacement");
    fault_2x_creates_accounts_db(&other)?;
    fs::rename(other.join(DATABASE_NAME), data_dir.join(DATABASE_NAME))
        .map_err(|e| format!("fault: {e}"))?;
    fs::remove_dir_all(&other).map_err(|e| format!("fault: {e}"))
}

/// Replace the Accounts database with a byte-identical copy: another file at the same path.
#[cfg(any(test, feature = "fault-injection"))]
pub(crate) fn fault_replace_accounts_db(db: &Path) -> Result<(), String> {
    let aside = db.with_extension("db.replaced");
    fs::rename(db, &aside).map_err(|e| format!("fault: {e}"))?;
    fs::copy(&aside, db)
        .map(drop)
        .map_err(|e| format!("fault: {e}"))
}

pub(crate) struct ReadOnlyDbGuard {
    conn: Option<Connection>,
    temp_dir: Option<PathBuf>,
}

impl ReadOnlyDbGuard {
    pub(crate) fn connection(&self) -> &Connection {
        self.conn
            .as_ref()
            .expect("SQLite connection is open until ReadOnlyDbGuard is dropped")
    }
}

impl Drop for ReadOnlyDbGuard {
    fn drop(&mut self) {
        // Close SQLite before deleting staging files (prevents Windows sharing violations).
        let _ = self.conn.take();
        if let Some(dir) = self.temp_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Open `db_path` read-only without creating `-wal` or `-shm` sidecar files in the live
/// database directory. The check always reads ONE consistent snapshot staged in a new
/// owner-only directory, so a WAL that appears after the check cannot hide a commit:
///
/// 1. While a connection holds the WAL open (its `-shm` exists), SQLite itself takes the
///    snapshot: the live file is opened `mode=ro&readonly_shm=1`, which can neither create
///    nor write any file in the live directory, and `VACUUM INTO` copies one read
///    transaction into the staging directory. A checkpoint cannot split it.
/// 2. Otherwise no connection has the WAL open, so the database (and its WAL, if any) is
///    copied, and the copy is accepted only if neither changed, the WAL neither appeared
///    nor vanished, and no `-shm` or hot `-journal` appeared across the whole copy;
///    otherwise the snapshot is retried. Each attempt looks at the WAL afresh.
pub(crate) fn open_settled_db_readonly(db_path: &Path) -> Result<ReadOnlyDbGuard, String> {
    const SNAPSHOT_ATTEMPTS: usize = 4;
    let wal_path = db_path.with_file_name(format!("{DATABASE_NAME}-wal"));
    let shm_path = db_path.with_file_name(format!("{DATABASE_NAME}-shm"));
    let journal_path = db_path.with_file_name(format!("{DATABASE_NAME}-journal"));
    let mut last_err = String::new();
    for _ in 0..SNAPSHOT_ATTEMPTS {
        let stage_dir = create_settled_staging_dir()?;
        let mut guard = ReadOnlyDbGuard {
            conn: None,
            temp_dir: Some(stage_dir.clone()),
        };
        let staged_db = stage_dir.join(DATABASE_NAME);
        let wal_present = wal_path.exists();
        // Without `-shm` no connection has the database open, so copy the files and
        // prove nothing changed. Opening through SQLite here is not safe: Windows
        // SQLite creates the missing `-shm` in the live directory even read-only.
        let staged = if wal_present && shm_path.exists() {
            snapshot_settled_db(db_path, &staged_db)
        } else {
            copy_settled_snapshot(
                db_path,
                &wal_path,
                wal_present,
                &shm_path,
                &journal_path,
                &stage_dir,
            )
        };
        match staged {
            Ok(()) => {
                let conn =
                    Connection::open_with_flags(&staged_db, OpenFlags::SQLITE_OPEN_READ_ONLY)
                        .map_err(|e| e.to_string())?;
                guard.conn = Some(conn);
                return Ok(guard);
            }
            Err(e) => last_err = e,
        }
        drop(guard);
    }
    Err(format!(
        "could not take a consistent read-only snapshot of the database: {last_err}"
    ))
}

/// Cheap, zero-copy, sidecar-free database compatibility check for the `Done` fast path.
///
/// Reads the 100-byte SQLite header magic directly, then runs the schema validator
/// (which also requires `user_version` and `application_id` to be 0, read through SQLite
/// so a committed `-wal` counts) on an in-place read-only connection without creating `-shm` (`immutable=1` when no
/// `-wal` and no non-empty `-journal` exists, or `readonly_shm=1` when `-wal` and `-shm`
/// both exist). Never copies the database or touches `TMPDIR` on clean repeat launches.
///
/// When a stray `-wal` without `-shm` or a non-empty `-journal` is present, falls back
/// once to a private staged snapshot in `TMPDIR` so WAL/journal state is validated
/// without touching the live directory.
///
/// `strict_schema` is the fresh-install check, where an empty file is a database not yet
/// initialized and so compatible. On a migrated install (`strict_schema == false`) every
/// Desktop table exists, so an empty file is a replacement and incompatible.
///
/// Returns `Ok(true)` if compatible, `Ok(false)` if incompatible (including a path that
/// is not a regular file, such as a FIFO, which is never opened in blocking mode), or
/// `Err` on transient read/open errors.
pub(crate) fn check_db_compatible_no_copy(
    db_path: &Path,
    strict_schema: bool,
) -> Result<bool, String> {
    use std::io::Read;

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A FIFO at the database path would block a plain open until a writer appears.
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = opts
        .open(db_path)
        .map_err(|e| format!("cannot open {}: {e}", db_path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", db_path.display()))?;
    if !meta.is_file() {
        return Ok(false);
    }
    let mut header = [0u8; 100];
    let mut read_total = 0usize;
    while read_total < header.len() {
        let n = file
            .read(&mut header[read_total..])
            .map_err(|e| format!("cannot read {}: {e}", db_path.display()))?;
        if n == 0 {
            break;
        }
        read_total += n;
    }
    if read_total == 0 {
        return Ok(strict_schema);
    }
    if read_total < 100 || &header[..16] != b"SQLite format 3\0" {
        return Ok(false);
    }
    // `user_version` and `application_id` are not read from this header: a committed
    // `-wal` can change them, so the validator reads them through SQLite below.
    drop(file);

    let wal_path = db_path.with_file_name(format!("{DATABASE_NAME}-wal"));
    let shm_path = db_path.with_file_name(format!("{DATABASE_NAME}-shm"));
    let journal_path = db_path.with_file_name(format!("{DATABASE_NAME}-journal"));
    let wal_exists = wal_path.exists();
    let shm_exists = shm_path.exists();
    let hot_journal = is_hot_journal(&journal_path)?;

    let validate_conn = |conn: &Connection| -> Result<bool, String> {
        let res = if strict_schema {
            Store::validate_accounts_readonly(conn)
        } else {
            Store::validate_accounts_readonly_allowing_additive_columns(conn)
        };
        match res {
            Ok(()) => Ok(true),
            Err(cashpilot_store_desktop::Error::Unsupported(_)) => Ok(false),
            Err(cashpilot_store_desktop::Error::Sqlite(rusqlite::Error::SqliteFailure(err, _)))
                if matches!(
                    err.code,
                    rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt
                ) =>
            {
                Ok(false)
            }
            Err(e) => Err(format!("cannot validate {}: {e}", db_path.display())),
        }
    };

    if !wal_exists && !hot_journal {
        let conn = Connection::open_with_flags(
            sqlite_uri(db_path, "mode=ro&immutable=1"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(|e| format!("cannot open {}: {e}", db_path.display()))?;
        return validate_conn(&conn);
    }

    if wal_exists && shm_exists && !hot_journal {
        let conn = Connection::open_with_flags(
            sqlite_uri(db_path, "mode=ro&readonly_shm=1"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(|e| format!("cannot open {}: {e}", db_path.display()))?;
        return validate_conn(&conn);
    }

    if wal_exists && !shm_exists && !hot_journal {
        // Crash leftover `-wal` with no `-shm`: fall back once to the private staged
        // snapshot so SQLite replays the WAL in the staging dir without touching `data/`.
        let guard = open_settled_db_readonly(db_path)?;
        return validate_conn(guard.connection());
    }

    // Non-empty `-journal` present: stage db + journal into a private temp dir and let
    // SQLite validate the staged copy without modifying the live directory.
    let stage_dir = create_settled_staging_dir()?;
    let mut guard = ReadOnlyDbGuard {
        conn: None,
        temp_dir: Some(stage_dir.clone()),
    };
    let before = (file_stamp(db_path)?, file_stamp(&journal_path)?);
    let staged_db = stage_dir.join(DATABASE_NAME);
    copy_settled_file(db_path, &staged_db)
        .map_err(|e| format!("failed to stage database for read-only check: {e}"))?;
    copy_settled_file(
        &journal_path,
        &stage_dir.join(format!("{DATABASE_NAME}-journal")),
    )
    .map_err(|e| format!("failed to stage journal for read-only check: {e}"))?;
    let after = (file_stamp(db_path)?, file_stamp(&journal_path)?);
    if before != after {
        return Err("the database changed while it was being copied".to_owned());
    }
    let conn = Connection::open_with_flags(&staged_db, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| format!("cannot open staged {}: {e}", db_path.display()))?;
    let res = validate_conn(&conn);
    guard.conn = Some(conn);
    res
}

/// Copy `src` to a new file `dst`, like `fs::copy`, but open `src` without waiting for
/// a writer (`O_NONBLOCK` on Unix) and check on that same handle that it is a regular
/// file, so a FIFO at a database or sidecar path fails at once instead of blocking.
fn copy_settled_file(src: &Path, dst: &Path) -> Result<(), String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let mut from = opts
        .open(src)
        .map_err(|e| format!("cannot open {}: {e}", src.display()))?;
    let meta = from
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", src.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", src.display()));
    }
    let mut to =
        fs::File::create(dst).map_err(|e| format!("cannot create {}: {e}", dst.display()))?;
    std::io::copy(&mut from, &mut to).map_err(|e| format!("cannot copy {}: {e}", src.display()))?;
    Ok(())
}

/// Whether `journal_path` is a rollback journal a reader must replay (hot), by
/// SQLite's own test: the file is non-empty and its first byte is not zero. A missing
/// file, the 0-byte journal `journal_mode=TRUNCATE` leaves, and the journal with a
/// zeroed header that `journal_mode=PERSIST` leaves after a commit are not hot. The
/// file is opened without waiting for a writer, and anything but a regular file is an
/// error rather than a guess.
fn is_hot_journal(journal_path: &Path) -> Result<bool, String> {
    use std::io::Read;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = match opts.open(journal_path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("cannot open {}: {e}", journal_path.display())),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", journal_path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", journal_path.display()));
    }
    let mut first = [0u8; 1];
    match file.read(&mut first) {
        Ok(0) => Ok(false),
        Ok(_) => Ok(first[0] != 0),
        Err(e) => Err(format!("cannot read {}: {e}", journal_path.display())),
    }
}

fn sqlite_uri(path: &Path, params: &str) -> String {
    format!(
        "file:{}?{params}",
        path.to_string_lossy()
            .replace('%', "%25")
            .replace('?', "%3f")
            .replace('#', "%23")
    )
}

/// Snapshot the live WAL database through SQLite in one read transaction.
fn snapshot_settled_db(db_path: &Path, staged_db: &Path) -> Result<(), String> {
    let live = Connection::open_with_flags(
        sqlite_uri(db_path, "mode=ro&readonly_shm=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| format!("cannot read the live database without writing: {e}"))?;
    let target = staged_db
        .to_str()
        .ok_or_else(|| "staging path is not valid UTF-8".to_owned())?;
    live.execute("VACUUM INTO ?1", [target])
        .map_err(|e| format!("cannot snapshot the live database: {e}"))?;
    Ok(())
}

/// Length and modification time of a file, used to prove a copy saw no writer. An
/// unreadable modification time is an error, never a wildcard that always matches.
fn file_stamp(path: &Path) -> Result<(u64, std::time::SystemTime), String> {
    let meta = fs::metadata(path).map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    let modified = meta.modified().map_err(|e| {
        format!(
            "cannot read the modification time of {}: {e}",
            path.display()
        )
    })?;
    Ok((meta.len(), modified))
}

/// Copy the database, and its WAL when present, while no connection holds them open,
/// and accept the copy only if nothing changed while copying.
fn copy_settled_snapshot(
    db_path: &Path,
    wal_path: &Path,
    wal_present: bool,
    shm_path: &Path,
    journal_path: &Path,
    stage_dir: &Path,
) -> Result<(), String> {
    let wal_stamp = |present: bool| -> Result<_, String> {
        if present {
            file_stamp(wal_path).map(Some)
        } else {
            Ok(None)
        }
    };
    if is_hot_journal(journal_path)? {
        return Err("a write transaction is in progress (hot journal)".to_owned());
    }
    let before = (file_stamp(db_path)?, wal_stamp(wal_present)?);
    copy_settled_file(db_path, &stage_dir.join(DATABASE_NAME))
        .map_err(|e| format!("failed to stage database for read-only check: {e}"))?;
    #[cfg(test)]
    settled_tests::run_between_copies_hook();
    if wal_present {
        copy_settled_file(wal_path, &stage_dir.join(format!("{DATABASE_NAME}-wal")))
            .map_err(|e| format!("failed to stage WAL for read-only check: {e}"))?;
    }
    if wal_path.exists() != wal_present || shm_path.exists() || is_hot_journal(journal_path)? {
        return Err("the database changed while it was being copied".to_owned());
    }
    let after = (file_stamp(db_path)?, wal_stamp(wal_present)?);
    if before != after {
        return Err("the database changed while it was being copied".to_owned());
    }
    Ok(())
}

/// Create a new staging directory under the temp root. On Unix it is mode 0700, so
/// only the current user can enter it. On Windows it inherits the ACL of the temp
/// root, which for the per-user `%TEMP%` (`%LOCALAPPDATA%\Temp`) grants only the
/// user, SYSTEM and Administrators. The name is random and creation fails on an
/// existing path, so a directory planted in a shared temp root is never reused.
fn create_settled_staging_dir() -> Result<PathBuf, String> {
    let root = std::env::temp_dir();
    for _ in 0..16 {
        let mut rand = [0u8; 8];
        getrandom::fill(&mut rand)
            .map_err(|e| format!("failed to create staging dir name: {e}"))?;
        let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();
        let dir = root.join(format!(
            "cashpilot-preflight-{}-{suffix}",
            std::process::id()
        ));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&dir) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    // The mode passed to mkdir is masked by the umask; pin it.
                    use std::os::unix::fs::PermissionsExt;
                    if let Err(e) = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)) {
                        let _ = fs::remove_dir(&dir);
                        return Err(format!("failed to secure staging dir: {e}"));
                    }
                }
                return Ok(dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("failed to create staging dir: {e}")),
        }
    }
    Err("failed to create a unique staging dir".to_owned())
}

fn sha256_reader<R: std::io::Read>(reader: &mut R, path: &Path) -> Result<String, String> {
    let mut hasher = Sha256::new();
    std::io::copy(reader, &mut hasher)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

/// Open `db_path` read-only without creating `-wal` or `-shm` sidecar files in the live
/// database directory. The check always reads ONE consistent snapshot staged in a new
/// owner-only directory, so a WAL that appears after the check cannot hide a commit:
///
/// 1. While a connection holds the WAL open (its `-shm` exists), SQLite itself takes the
///    snapshot: the live file is opened `mode=ro&readonly_shm=1`, which can neither create
///    nor write any file in the live directory, and `VACUUM INTO` copies one read
///    transaction into the staging directory. A checkpoint cannot split it.
/// 2. Otherwise no connection has the WAL open, so the database (and its WAL, if any) is
///    copied, and the copy is accepted only if neither changed, the WAL neither appeared
///    nor vanished, and no `-shm` or hot `-journal` appeared across the whole copy;
///    otherwise the snapshot is retried. Each attempt looks at the WAL afresh.
pub(crate) fn open_db_readonly_without_sidecars(
    db_path: &Path,
) -> Result<ReadOnlyDbGuard, ReadError> {
    const SNAPSHOT_ATTEMPTS: usize = 4;
    let wal_path = beside(db_path, "wal");
    let shm_path = beside(db_path, "shm");
    let journal_path = beside(db_path, "journal");
    let mut last_err = String::new();
    for _ in 0..SNAPSHOT_ATTEMPTS {
        let stage_dir = create_private_staging_dir()?;
        let mut guard = ReadOnlyDbGuard {
            conn: None,
            temp_dir: Some(stage_dir.clone()),
        };
        let staged_db = stage_dir.join(DATABASE_NAME);
        let wal_present = wal_path.exists();
        // Without `-shm` no connection has the database open, so copy the files and
        // prove nothing changed. Opening through SQLite here is not safe: Windows
        // SQLite creates the missing `-shm` in the live directory even read-only.
        let staged = if wal_present && shm_path.exists() {
            snapshot_via_sqlite(db_path, &staged_db)
        } else {
            copy_quiescent_snapshot(
                db_path,
                &wal_path,
                wal_present,
                &shm_path,
                &journal_path,
                &stage_dir,
            )
        };
        match staged {
            Ok(()) => {
                // A copied hot journal is rolled back by the first read, which needs write
                // access to the copy. The live files are not touched.
                let staged_journal = stage_dir.join(format!("{DATABASE_NAME}-journal"));
                let flags = if staged_journal.exists() {
                    OpenFlags::SQLITE_OPEN_READ_WRITE
                } else {
                    OpenFlags::SQLITE_OPEN_READ_ONLY
                };
                let conn = Connection::open_with_flags(&staged_db, flags)
                    .map_err(|e| ReadError::Failed(e.to_string()))?;
                // The first read replays the journal, and that writes to the copy.
                crate::fault::reached("replay", &staged_db)
                    .map_err(|_| no_room_error())
                    .and_then(|()| {
                        conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
                            r.get::<_, i64>(0)
                        })
                    })
                    .map_err(|e| match is_no_room(&e) {
                        true => ReadError::Scratch(format!("{}: {e}", staged_db.display())),
                        false => ReadError::Failed(format!(
                            "the copy of the database does not open: {e}"
                        )),
                    })?;
                guard.conn = Some(conn);
                return Ok(guard);
            }
            Err(ReadError::Failed(e)) => last_err = e,
            Err(e) => return Err(e),
        }
        drop(guard);
    }
    Err(ReadError::Failed(format!(
        "could not take a consistent read-only snapshot of the database: {last_err}"
    )))
}

/// SQLite could not write. Every question here only reads the live database, so this is about
/// the private copy or SQLite's own temporary files, and says nothing about the database.
pub(crate) fn is_no_room(err: &rusqlite::Error) -> bool {
    use rusqlite::ffi;
    matches!(
        err.sqlite_error().map(|err| err.extended_code),
        Some(
            ffi::SQLITE_FULL
                | ffi::SQLITE_IOERR_WRITE
                | ffi::SQLITE_IOERR_FSYNC
                | ffi::SQLITE_IOERR_TRUNCATE
        )
    )
}

/// What SQLite says when the disk is full, for the point where a test makes it so.
pub(crate) fn no_room_error() -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL), None)
}

/// The file SQLite keeps beside a database.
fn beside(db_path: &Path, suffix: &str) -> PathBuf {
    let mut name = db_path.file_name().unwrap_or_default().to_os_string();
    name.push(format!("-{suffix}"));
    db_path.with_file_name(name)
}

/// Why a question to a database has no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// It can be read, and it is not a database this version knows.
    Unsupported(String),
    /// It cannot be read now.
    Failed(String),
    /// The temporary folder has no place for the private copy. The database may be fine.
    Scratch(String),
}

/// Ask a database a question without changing anything beside it. It is read in place when
/// no recovery is due: `immutable=1` without a WAL, `readonly_shm=1` while `-wal` and `-shm`
/// both exist. What a crash left behind (a `-wal` alone, a hot journal) is recovered in a
/// private copy. The caller has checked that the file is a regular one and not empty.
pub(crate) fn with_database_in_place<T>(
    db_path: &Path,
    ask: &dyn Fn(&Connection) -> cashpilot_store_desktop::Result<T>,
) -> Result<T, ReadError> {
    let answer = |conn: &Connection| {
        ask(conn).map_err(|e| match e {
            cashpilot_store_desktop::Error::Unsupported(why) => ReadError::Unsupported(why),
            cashpilot_store_desktop::Error::Sqlite(err) if is_no_room(&err) => {
                ReadError::Scratch(err.to_string())
            }
            cashpilot_store_desktop::Error::Sqlite(rusqlite::Error::SqliteFailure(err, why))
                if matches!(
                    err.code,
                    rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt
                ) =>
            {
                ReadError::Unsupported(why.unwrap_or_else(|| err.to_string()))
            }
            e => ReadError::Failed(format!("cannot read {}: {e}", db_path.display())),
        })
    };
    let wal = beside(db_path, "wal").exists();
    let hot_journal = is_hot_journal(&beside(db_path, "journal")).map_err(ReadError::Failed)?;
    let in_place = match (hot_journal, wal) {
        (false, false) => "mode=ro&immutable=1",
        (false, true) if beside(db_path, "shm").exists() => "mode=ro&readonly_shm=1",
        _ => {
            let guard = open_db_readonly_without_sidecars(db_path)?;
            return answer(guard.connection());
        }
    };
    let conn = Connection::open_with_flags(
        sqlite_uri(db_path, in_place),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| ReadError::Failed(format!("cannot open {}: {e}", db_path.display())))?;
    answer(&conn)
}

/// Open a database nobody writes, such as the one in a published copy. It creates no file.
pub(crate) fn open_unchanging_database(db_path: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(
        sqlite_uri(db_path, "mode=ro&immutable=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| e.to_string())
}

/// Copy `src` to a new file `dst`, like `fs::copy`, but open `src` without waiting for
/// a writer (`O_NONBLOCK` on Unix) and check on that same handle that it is a regular
/// file, so a FIFO at a database or sidecar path fails at once instead of blocking.
fn copy_regular_nonblocking(src: &Path, dst: &Path) -> Result<(), ReadError> {
    use std::io::{Read, Write};
    let failed = |what: &str, e: std::io::Error| {
        ReadError::Failed(format!("cannot {what} {}: {e}", src.display()))
    };
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let mut from = opts.open(src).map_err(|e| failed("open", e))?;
    let meta = from.metadata().map_err(|e| failed("stat", e))?;
    if !meta.is_file() {
        return Err(ReadError::Failed(format!(
            "{} is not a regular file",
            src.display()
        )));
    }
    let scratch = |e: std::io::Error| ReadError::Scratch(format!("{}: {e}", dst.display()));
    let mut to = crate::fault::reached("stage", dst)
        .and_then(|()| fs::File::create(dst))
        .map_err(scratch)?;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        match from.read(&mut buf).map_err(|e| failed("copy", e))? {
            0 => return Ok(()),
            n => to.write_all(&buf[..n]).map_err(scratch)?,
        }
    }
}

/// Snapshot the live WAL database through SQLite in one read transaction.
fn snapshot_via_sqlite(db_path: &Path, staged_db: &Path) -> Result<(), ReadError> {
    let live = Connection::open_with_flags(
        sqlite_uri(db_path, "mode=ro&readonly_shm=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| {
        ReadError::Failed(format!(
            "cannot read the live database without writing: {e}"
        ))
    })?;
    let scratch =
        |why: &dyn std::fmt::Display| ReadError::Scratch(format!("{}: {why}", staged_db.display()));
    let target = staged_db
        .to_str()
        .ok_or_else(|| scratch(&"the path is not valid UTF-8"))?;
    crate::fault::reached("stage", staged_db).map_err(|e| scratch(&e))?;
    live.execute("VACUUM INTO ?1", [target])
        .map_err(|e| match is_no_room(&e) {
            true => scratch(&e),
            false => ReadError::Failed(format!("cannot snapshot the live database: {e}")),
        })?;
    Ok(())
}

/// Copy the database with its WAL and its hot journal, when present, and accept the copy
/// only if none of the files changed while copying. SQLite recovers the copy as it would
/// recover the live files. A `-shm` alone holds no data: a crash leaves it behind, so only
/// one that appears during the copy counts, because then a program opened the database.
fn copy_quiescent_snapshot(
    db_path: &Path,
    wal_path: &Path,
    wal_present: bool,
    shm_path: &Path,
    journal_path: &Path,
    stage_dir: &Path,
) -> Result<(), ReadError> {
    let stamps = |wal: bool, journal: bool| -> Result<_, String> {
        Ok((
            file_stamp(db_path)?,
            wal.then(|| file_stamp(wal_path)).transpose()?,
            journal.then(|| file_stamp(journal_path)).transpose()?,
        ))
    };
    let hot = is_hot_journal(journal_path).map_err(ReadError::Failed)?;
    let shm_present = shm_path.exists();
    let before = stamps(wal_present, hot).map_err(ReadError::Failed)?;
    copy_regular_nonblocking(db_path, &stage_dir.join(DATABASE_NAME))?;
    #[cfg(test)]
    tests::run_between_copies_hook();
    for (present, live, suffix) in [
        (wal_present, wal_path, "wal"),
        (hot, journal_path, "journal"),
    ] {
        if present {
            copy_regular_nonblocking(live, &stage_dir.join(format!("{DATABASE_NAME}-{suffix}")))?;
        }
    }
    if wal_path.exists() != wal_present
        || (shm_path.exists() && !shm_present)
        || is_hot_journal(journal_path).map_err(ReadError::Failed)? != hot
        || before != stamps(wal_present, hot).map_err(ReadError::Failed)?
    {
        return Err(ReadError::Failed(
            "the database changed while it was being copied".to_owned(),
        ));
    }
    Ok(())
}

/// The start of the name of a staging directory. The process ID and a random number follow.
const STAGING_PREFIX: &str = "cashpilot-preflight-";

/// Create a new staging directory under the temp root that only the current user can
/// enter. The name is random and creation fails on an existing path, so a directory
/// planted in a shared temp root is never reused.
fn create_private_staging_dir() -> Result<PathBuf, ReadError> {
    let root = std::env::temp_dir();
    let scratch = |why: String| ReadError::Scratch(format!("{}: {why}", root.display()));
    for _ in 0..16 {
        let mut rand = [0u8; 8];
        getrandom::fill(&mut rand).map_err(|e| scratch(e.to_string()))?;
        let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();
        let dir = root.join(format!("{STAGING_PREFIX}{}-{suffix}", std::process::id()));
        match crate::crypto::create_private_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(scratch(e.to_string())),
        }
    }
    Err(scratch("no free name for a new folder".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        static BETWEEN_COPIES: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Called by the copy path between copying the database and its WAL.
    pub(super) fn run_between_copies_hook() {
        BETWEEN_COPIES.with(|h| {
            if let Some(f) = h.borrow_mut().as_mut() {
                f();
            }
        });
    }

    fn set_between_copies_hook(f: Option<Box<dyn FnMut()>>) {
        BETWEEN_COPIES.with(|h| *h.borrow_mut() = f);
    }

    fn wal_db_with_rows(dir: &Path, rows: usize) -> Connection {
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let w = Connection::open(data.join(DATABASE_NAME)).unwrap();
        w.pragma_update(None, "journal_mode", "WAL").unwrap();
        w.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        w.execute_batch("CREATE TABLE credentials (slug TEXT, key TEXT, value TEXT);")
            .unwrap();
        for i in 0..rows {
            w.execute(
                "INSERT INTO credentials VALUES ('svc', ?1, 'ciphertext')",
                [i.to_string()],
            )
            .unwrap();
        }
        w
    }

    fn staged_count(guard: &ReadOnlyDbGuard) -> i64 {
        guard
            .connection()
            .query_row("SELECT count(*) FROM credentials", [], |r| r.get(0))
            .unwrap()
    }

    /// CodeRabbit #1446 4949085602: a checkpoint between copying the main file and
    /// the WAL moved committed rows into the main file and truncated the WAL, so the
    /// staged copy lost them. With a live writer the snapshot is one SQLite read.
    #[test]
    fn r7_wal_snapshot_survives_a_checkpoint_during_staging() {
        let tmp = TempDir::new().unwrap();
        let writer = std::rc::Rc::new(wal_db_with_rows(tmp.path(), 2));
        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        assert!(
            db_path
                .with_file_name(format!("{DATABASE_NAME}-shm"))
                .exists()
        );

        let w = std::rc::Rc::clone(&writer);
        set_between_copies_hook(Some(Box::new(move || {
            w.execute(
                "INSERT INTO credentials VALUES ('svc', 'late', 'ciphertext')",
                [],
            )
            .unwrap();
            w.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .unwrap();
        })));
        let guard = open_db_readonly_without_sidecars(&db_path);
        set_between_copies_hook(None);
        let guard = guard.expect("snapshot");
        let count = staged_count(&guard);
        assert!(
            count >= 2,
            "the snapshot must contain every committed row (got {count})"
        );
        let live: Vec<_> = fs::read_dir(tmp.path().join("data"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            live.iter().all(|n| n.starts_with(DATABASE_NAME)),
            "nothing new in the live directory: {live:?}"
        );
    }

    /// With no `-shm` (no open connection), the copy path stages the WAL and proves
    /// the copy saw no writer: a change during the copy is retried, and nothing is
    /// created in the live directory. Windows CI caught SQLite creating `-shm` here.
    #[test]
    fn r7_wal_snapshot_copy_path_retries_on_change_and_creates_no_sidecar() {
        let src = TempDir::new().unwrap();
        let writer = wal_db_with_rows(src.path(), 50);
        let crash = TempDir::new().unwrap();
        let data = crash.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let db_path = data.join(DATABASE_NAME);
        fs::copy(src.path().join("data").join(DATABASE_NAME), &db_path).unwrap();
        let wal = data.join(format!("{DATABASE_NAME}-wal"));
        fs::copy(
            src.path().join("data").join(format!("{DATABASE_NAME}-wal")),
            &wal,
        )
        .unwrap();
        drop(writer);
        let shm = data.join(format!("{DATABASE_NAME}-shm"));
        assert!(!shm.exists());

        let calls = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let c = std::rc::Rc::clone(&calls);
        let wal_hook = wal.clone();
        set_between_copies_hook(Some(Box::new(move || {
            c.set(c.get() + 1);
            if c.get() == 1 {
                // A writer touched the WAL mid-copy: this attempt must be discarded.
                let mut bytes = fs::read(&wal_hook).unwrap();
                bytes.extend_from_slice(&[0u8; 8]);
                fs::write(&wal_hook, bytes).unwrap();
            }
        })));
        let guard = open_db_readonly_without_sidecars(&db_path);
        set_between_copies_hook(None);
        let guard = guard.expect("snapshot after retry");
        assert_eq!(staged_count(&guard), 50);
        assert!(calls.get() >= 2, "the changed copy must be retried");
        assert!(
            !shm.exists(),
            "no -shm may be created in the live directory"
        );
    }

    /// The copy path accepts a copy only if the database and WAL did not change
    /// while they were copied.
    #[test]
    fn r7_quiescent_copy_rejects_a_wal_changed_mid_copy() {
        let src = TempDir::new().unwrap();
        let writer = wal_db_with_rows(src.path(), 5);
        let live = TempDir::new().unwrap();
        let db_path = live.path().join(DATABASE_NAME);
        let wal = live.path().join(format!("{DATABASE_NAME}-wal"));
        let shm = live.path().join(format!("{DATABASE_NAME}-shm"));
        fs::copy(src.path().join("data").join(DATABASE_NAME), &db_path).unwrap();
        fs::copy(
            src.path().join("data").join(format!("{DATABASE_NAME}-wal")),
            &wal,
        )
        .unwrap();
        drop(writer);

        let journal = live.path().join(format!("{DATABASE_NAME}-journal"));
        let quiet = TempDir::new().unwrap();
        copy_quiescent_snapshot(&db_path, &wal, true, &shm, &journal, quiet.path())
            .expect("unchanged copy");

        let wal_hook = wal.clone();
        set_between_copies_hook(Some(Box::new(move || {
            let mut bytes = fs::read(&wal_hook).unwrap();
            bytes.extend_from_slice(&[0u8; 8]);
            fs::write(&wal_hook, bytes).unwrap();
        })));
        let changed = TempDir::new().unwrap();
        let res = copy_quiescent_snapshot(&db_path, &wal, true, &shm, &journal, changed.path());
        set_between_copies_hook(None);
        assert!(res.is_err(), "a WAL changed mid-copy must be rejected");
    }

    /// CodeRabbit #1434 upgrade.rs:839: a database with no WAL is staged too, and a WAL
    /// that appears while it is copied is not missed: the attempt is discarded and the
    /// next one reads the new commit.
    #[test]
    fn r8_a_wal_that_appears_during_the_check_is_not_missed() {
        let tmp = TempDir::new().unwrap();
        drop(wal_db_with_rows(tmp.path(), 3));
        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        let wal = db_path.with_file_name(format!("{DATABASE_NAME}-wal"));
        assert!(!wal.exists(), "closing the last connection removes the WAL");

        let late: std::rc::Rc<std::cell::RefCell<Option<Connection>>> = Default::default();
        let keep = std::rc::Rc::clone(&late);
        let live = db_path.clone();
        set_between_copies_hook(Some(Box::new(move || {
            if keep.borrow().is_some() {
                return;
            }
            let w = Connection::open(&live).unwrap();
            w.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
            w.execute(
                "INSERT INTO credentials VALUES ('svc', 'late', 'ciphertext')",
                [],
            )
            .unwrap();
            *keep.borrow_mut() = Some(w);
        })));
        let guard = open_db_readonly_without_sidecars(&db_path);
        set_between_copies_hook(None);
        let guard = guard.expect("snapshot");
        assert_eq!(staged_count(&guard), 4, "the late commit must be read");
        assert!(guard.temp_dir.is_some(), "a database without WAL is staged");
    }

    /// NF-2: a WAL that vanishes between attempts (a writer checkpointed and closed)
    /// sends the next attempt down the no-WAL path instead of failing every attempt.
    #[test]
    fn r8_a_wal_that_vanishes_between_attempts_is_retried_without_it() {
        let src = TempDir::new().unwrap();
        let writer = wal_db_with_rows(src.path(), 7);
        let live = TempDir::new().unwrap();
        let data = live.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let db_path = data.join(DATABASE_NAME);
        let wal = data.join(format!("{DATABASE_NAME}-wal"));
        fs::copy(src.path().join("data").join(DATABASE_NAME), &db_path).unwrap();
        fs::copy(
            src.path().join("data").join(format!("{DATABASE_NAME}-wal")),
            &wal,
        )
        .unwrap();
        drop(writer);

        let live_db = db_path.clone();
        let fired = std::rc::Rc::new(std::cell::Cell::new(false));
        let once = std::rc::Rc::clone(&fired);
        set_between_copies_hook(Some(Box::new(move || {
            if once.replace(true) {
                return;
            }
            // A writer opens, reads, and closes: SQLite checkpoints and removes -wal/-shm.
            let w = Connection::open(&live_db).unwrap();
            w.query_row("SELECT count(*) FROM credentials", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap();
            drop(w);
        })));
        let guard = open_db_readonly_without_sidecars(&db_path);
        set_between_copies_hook(None);
        let guard = guard.expect("snapshot after the WAL vanished");
        assert!(!wal.exists());
        assert_eq!(staged_count(&guard), 7);
    }

    /// NF-2: an unreadable modification time is an error, never a match.
    #[test]
    fn r8_file_stamp_of_a_missing_file_is_an_error() {
        let tmp = TempDir::new().unwrap();
        assert!(file_stamp(&tmp.path().join("absent")).is_err());
    }

    /// CodeRabbit #1446 4949103189: the staged database is readable only by its owner.
    #[cfg(unix)]
    #[test]
    fn r7_wal_snapshot_staging_dir_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let _writer = wal_db_with_rows(tmp.path(), 1);
        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        let guard = open_db_readonly_without_sidecars(&db_path).expect("snapshot");
        let dir = guard.temp_dir.clone().expect("a WAL snapshot is staged");
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode,
            0o700,
            "staging dir {} has mode {mode:o}",
            dir.display()
        );
        drop(guard);
        assert!(!dir.exists(), "the staging dir is removed with the guard");
    }
    use tempfile::TempDir;

    /// CodeRabbit #1434 upgrade.rs:1163: a FIFO at the database or WAL path fails the
    /// snapshot copy at once instead of blocking the open until a writer appears.
    #[cfg(unix)]
    #[test]
    fn r15_snapshot_copy_does_not_block_on_a_fifo() {
        let mkfifo = |path: &Path| {
            let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
            // SAFETY: `c` is a valid NUL-terminated path.
            #[allow(unsafe_code)]
            let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo failed");
        };
        for fifo_at_wal in [true, false] {
            let src = TempDir::new().unwrap();
            let writer = wal_db_with_rows(src.path(), 2);
            let live = TempDir::new().unwrap();
            let db_path = live.path().join(DATABASE_NAME);
            let wal = live.path().join(format!("{DATABASE_NAME}-wal"));
            let shm = live.path().join(format!("{DATABASE_NAME}-shm"));
            let journal = live.path().join(format!("{DATABASE_NAME}-journal"));
            if fifo_at_wal {
                fs::copy(src.path().join("data").join(DATABASE_NAME), &db_path).unwrap();
                mkfifo(&wal);
            } else {
                mkfifo(&db_path);
            }
            drop(writer);
            let stage = TempDir::new().unwrap();
            let stage_path = stage.path().to_path_buf();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(copy_quiescent_snapshot(
                    &db_path,
                    &wal,
                    fifo_at_wal,
                    &shm,
                    &journal,
                    &stage_path,
                ));
            });
            let res = rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap_or_else(|_| panic!("the copy blocked on a FIFO (at WAL: {fifo_at_wal})"));
            let err = res.expect_err("a FIFO is not a database file");
            assert!(
                matches!(&err, ReadError::Failed(why) if why.contains("not a regular file")),
                "{err:?}"
            );
        }
    }

    /// CodeRabbit #1434 upgrade.rs:1187: after a `journal_mode=PERSIST` commit SQLite
    /// leaves a non-empty journal with a zeroed header. That journal is not a write in
    /// progress, so the snapshot succeeds and shows the committed row. A journal whose
    /// header is set still counts as hot.
    #[test]
    fn r16_a_persist_journal_with_a_zeroed_header_is_not_a_write() {
        let dir = TempDir::new().unwrap();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let db_path = data.join(DATABASE_NAME);
        let journal = data.join(format!("{DATABASE_NAME}-journal"));
        {
            let w = Connection::open(&db_path).unwrap();
            w.pragma_update(None, "journal_mode", "PERSIST").unwrap();
            w.execute_batch("CREATE TABLE credentials (slug TEXT, key TEXT, value TEXT);")
                .unwrap();
            w.execute("INSERT INTO credentials VALUES ('svc', 'k', 'v')", [])
                .unwrap();
        }
        let len = fs::metadata(&journal).unwrap().len();
        assert!(len > 0, "PERSIST left no journal");
        assert_eq!(
            fs::read(&journal).unwrap()[0],
            0,
            "the header is not zeroed"
        );
        assert!(!is_hot_journal(&journal).unwrap());
        let guard = open_db_readonly_without_sidecars(&db_path).unwrap();
        assert_eq!(staged_count(&guard), 1);
        drop(guard);
        assert_eq!(
            fs::metadata(&journal).unwrap().len(),
            len,
            "the live journal changed"
        );

        let mut bytes = fs::read(&journal).unwrap();
        bytes[0] = 0xd9;
        fs::write(&journal, &bytes).unwrap();
        assert!(is_hot_journal(&journal).unwrap());
        // A header that is only half there holds nothing to roll back.
        let guard = open_db_readonly_without_sidecars(&db_path).unwrap();
        assert_eq!(staged_count(&guard), 1);
    }

    /// The files a kill leaves in the middle of a write: pages of the new state are already
    /// in the database, and the journal holds the old ones.
    fn killed_during_a_write(dir: &Path) -> PathBuf {
        let source = dir.join("source.db");
        let w = Connection::open(&source).unwrap();
        w.execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA cache_size=1; PRAGMA cache_spill=1;
             CREATE TABLE credentials (slug TEXT, key TEXT, value TEXT);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400)
             INSERT INTO credentials SELECT 'old', i, hex(zeroblob(400)) FROM n;",
        )
        .unwrap();
        w.execute_batch("BEGIN; UPDATE credentials SET slug = 'new';")
            .unwrap();
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let live = data.join(DATABASE_NAME);
        fs::copy(&source, &live).unwrap();
        fs::copy(
            dir.join("source.db-journal"),
            data.join(format!("{DATABASE_NAME}-journal")),
        )
        .unwrap();
        live
    }

    #[test]
    fn a_database_killed_during_a_write_is_read_as_the_last_commit_left_it() {
        let tmp = TempDir::new().unwrap();
        let live = killed_during_a_write(tmp.path());
        let journal = live.with_file_name(format!("{DATABASE_NAME}-journal"));
        assert!(is_hot_journal(&journal).unwrap(), "no hot journal was made");
        let before = (fs::read(&live).unwrap(), fs::read(&journal).unwrap());

        let changed = |conn: &Connection| -> i64 {
            conn.query_row(
                "SELECT count(*) FROM credentials WHERE slug <> 'old'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let bare = tmp.path().join("bare.db");
        fs::copy(&live, &bare).unwrap();
        assert!(
            changed(&Connection::open(&bare).unwrap()) > 0,
            "the write never reached the database file"
        );
        let guard = open_db_readonly_without_sidecars(&live).unwrap();
        assert_eq!(staged_count(&guard), 400);
        assert_eq!(changed(guard.connection()), 0);
        assert_eq!(
            (fs::read(&live).unwrap(), fs::read(&journal).unwrap()),
            before,
            "the live files changed"
        );
    }

    #[test]
    fn a_shm_file_left_alone_does_not_block_the_read() {
        let tmp = TempDir::new().unwrap();
        drop(wal_db_with_rows(tmp.path(), 3));
        let live = tmp.path().join("data").join(DATABASE_NAME);
        let shm = live.with_file_name(format!("{DATABASE_NAME}-shm"));
        fs::write(&shm, vec![0u8; 32768]).unwrap();
        let guard = open_db_readonly_without_sidecars(&live).unwrap();
        assert_eq!(staged_count(&guard), 3);
        assert_eq!(fs::read(&shm).unwrap(), vec![0u8; 32768]);
    }
}

#[cfg(test)]
mod settled_tests {
    use super::*;
    use crate::config::ENV_PROXIED_ONLY;

    thread_local! {
        static BETWEEN_COPIES: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Called by the copy path between copying the database and its WAL.
    pub(super) fn run_between_copies_hook() {
        BETWEEN_COPIES.with(|h| {
            if let Some(f) = h.borrow_mut().as_mut() {
                f();
            }
        });
    }

    fn set_between_copies_hook(f: Option<Box<dyn FnMut()>>) {
        BETWEEN_COPIES.with(|h| *h.borrow_mut() = f);
    }

    fn wal_db_with_rows(dir: &Path, rows: usize) -> Connection {
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let w = Connection::open(data.join(DATABASE_NAME)).unwrap();
        w.pragma_update(None, "journal_mode", "WAL").unwrap();
        w.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        w.execute_batch("CREATE TABLE credentials (slug TEXT, key TEXT, value TEXT);")
            .unwrap();
        for i in 0..rows {
            w.execute(
                "INSERT INTO credentials VALUES ('svc', ?1, 'ciphertext')",
                [i.to_string()],
            )
            .unwrap();
        }
        w
    }

    fn staged_count(guard: &ReadOnlyDbGuard) -> i64 {
        guard
            .connection()
            .query_row("SELECT count(*) FROM credentials", [], |r| r.get(0))
            .unwrap()
    }

    /// CodeRabbit #1446 4949085602: a checkpoint between copying the main file and
    /// the WAL moved committed rows into the main file and truncated the WAL, so the
    /// staged copy lost them. With a live writer the snapshot is one SQLite read.
    #[test]
    fn r7_wal_snapshot_survives_a_checkpoint_during_staging() {
        let tmp = TempDir::new().unwrap();
        let writer = std::rc::Rc::new(wal_db_with_rows(tmp.path(), 2));
        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        assert!(
            db_path
                .with_file_name(format!("{DATABASE_NAME}-shm"))
                .exists()
        );

        let w = std::rc::Rc::clone(&writer);
        set_between_copies_hook(Some(Box::new(move || {
            w.execute(
                "INSERT INTO credentials VALUES ('svc', 'late', 'ciphertext')",
                [],
            )
            .unwrap();
            w.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .unwrap();
        })));
        let guard = open_settled_db_readonly(&db_path);
        set_between_copies_hook(None);
        let guard = guard.expect("snapshot");
        let count = staged_count(&guard);
        assert!(
            count >= 2,
            "the snapshot must contain every committed row (got {count})"
        );
        let live: Vec<_> = fs::read_dir(tmp.path().join("data"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            live.iter().all(|n| n.starts_with(DATABASE_NAME)),
            "nothing new in the live directory: {live:?}"
        );
    }

    /// With no `-shm` (no open connection), the copy path stages the WAL and proves
    /// the copy saw no writer: a change during the copy is retried, and nothing is
    /// created in the live directory. Windows CI caught SQLite creating `-shm` here.
    #[test]
    fn r7_wal_snapshot_copy_path_retries_on_change_and_creates_no_sidecar() {
        let src = TempDir::new().unwrap();
        let writer = wal_db_with_rows(src.path(), 50);
        let crash = TempDir::new().unwrap();
        let data = crash.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let db_path = data.join(DATABASE_NAME);
        fs::copy(src.path().join("data").join(DATABASE_NAME), &db_path).unwrap();
        let wal = data.join(format!("{DATABASE_NAME}-wal"));
        fs::copy(
            src.path().join("data").join(format!("{DATABASE_NAME}-wal")),
            &wal,
        )
        .unwrap();
        drop(writer);
        let shm = data.join(format!("{DATABASE_NAME}-shm"));
        assert!(!shm.exists());

        let calls = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let c = std::rc::Rc::clone(&calls);
        let wal_hook = wal.clone();
        set_between_copies_hook(Some(Box::new(move || {
            c.set(c.get() + 1);
            if c.get() == 1 {
                // A writer touched the WAL mid-copy: this attempt must be discarded.
                let mut bytes = fs::read(&wal_hook).unwrap();
                bytes.extend_from_slice(&[0u8; 8]);
                fs::write(&wal_hook, bytes).unwrap();
            }
        })));
        let guard = open_settled_db_readonly(&db_path);
        set_between_copies_hook(None);
        let guard = guard.expect("snapshot after retry");
        assert_eq!(staged_count(&guard), 50);
        assert!(calls.get() >= 2, "the changed copy must be retried");
        assert!(
            !shm.exists(),
            "no -shm may be created in the live directory"
        );
    }

    /// The copy path accepts a copy only if the database and WAL did not change
    /// while they were copied.
    #[test]
    fn r7_quiescent_copy_rejects_a_wal_changed_mid_copy() {
        let src = TempDir::new().unwrap();
        let writer = wal_db_with_rows(src.path(), 5);
        let live = TempDir::new().unwrap();
        let db_path = live.path().join(DATABASE_NAME);
        let wal = live.path().join(format!("{DATABASE_NAME}-wal"));
        let shm = live.path().join(format!("{DATABASE_NAME}-shm"));
        fs::copy(src.path().join("data").join(DATABASE_NAME), &db_path).unwrap();
        fs::copy(
            src.path().join("data").join(format!("{DATABASE_NAME}-wal")),
            &wal,
        )
        .unwrap();
        drop(writer);

        let journal = live.path().join(format!("{DATABASE_NAME}-journal"));
        let quiet = TempDir::new().unwrap();
        copy_settled_snapshot(&db_path, &wal, true, &shm, &journal, quiet.path())
            .expect("unchanged copy");

        let wal_hook = wal.clone();
        set_between_copies_hook(Some(Box::new(move || {
            let mut bytes = fs::read(&wal_hook).unwrap();
            bytes.extend_from_slice(&[0u8; 8]);
            fs::write(&wal_hook, bytes).unwrap();
        })));
        let changed = TempDir::new().unwrap();
        let res = copy_settled_snapshot(&db_path, &wal, true, &shm, &journal, changed.path());
        set_between_copies_hook(None);
        assert!(res.is_err(), "a WAL changed mid-copy must be rejected");
    }

    /// CodeRabbit #1434 upgrade.rs:839: a database with no WAL is staged too, and a WAL
    /// that appears while it is copied is not missed: the attempt is discarded and the
    /// next one reads the new commit.
    #[test]
    fn r8_a_wal_that_appears_during_the_check_is_not_missed() {
        let tmp = TempDir::new().unwrap();
        drop(wal_db_with_rows(tmp.path(), 3));
        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        let wal = db_path.with_file_name(format!("{DATABASE_NAME}-wal"));
        assert!(!wal.exists(), "closing the last connection removes the WAL");

        let late: std::rc::Rc<std::cell::RefCell<Option<Connection>>> = Default::default();
        let keep = std::rc::Rc::clone(&late);
        let live = db_path.clone();
        set_between_copies_hook(Some(Box::new(move || {
            if keep.borrow().is_some() {
                return;
            }
            let w = Connection::open(&live).unwrap();
            w.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
            w.execute(
                "INSERT INTO credentials VALUES ('svc', 'late', 'ciphertext')",
                [],
            )
            .unwrap();
            *keep.borrow_mut() = Some(w);
        })));
        let guard = open_settled_db_readonly(&db_path);
        set_between_copies_hook(None);
        let guard = guard.expect("snapshot");
        assert_eq!(staged_count(&guard), 4, "the late commit must be read");
        assert!(guard.temp_dir.is_some(), "a database without WAL is staged");
    }

    /// NF-2: a WAL that vanishes between attempts (a writer checkpointed and closed)
    /// sends the next attempt down the no-WAL path instead of failing every attempt.
    #[test]
    fn r8_a_wal_that_vanishes_between_attempts_is_retried_without_it() {
        let src = TempDir::new().unwrap();
        let writer = wal_db_with_rows(src.path(), 7);
        let live = TempDir::new().unwrap();
        let data = live.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let db_path = data.join(DATABASE_NAME);
        let wal = data.join(format!("{DATABASE_NAME}-wal"));
        fs::copy(src.path().join("data").join(DATABASE_NAME), &db_path).unwrap();
        fs::copy(
            src.path().join("data").join(format!("{DATABASE_NAME}-wal")),
            &wal,
        )
        .unwrap();
        drop(writer);

        let live_db = db_path.clone();
        let fired = std::rc::Rc::new(std::cell::Cell::new(false));
        let once = std::rc::Rc::clone(&fired);
        set_between_copies_hook(Some(Box::new(move || {
            if once.replace(true) {
                return;
            }
            // A writer opens, reads, and closes: SQLite checkpoints and removes -wal/-shm.
            let w = Connection::open(&live_db).unwrap();
            w.query_row("SELECT count(*) FROM credentials", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap();
            drop(w);
        })));
        let guard = open_settled_db_readonly(&db_path);
        set_between_copies_hook(None);
        let guard = guard.expect("snapshot after the WAL vanished");
        assert!(!wal.exists());
        assert_eq!(staged_count(&guard), 7);
    }

    /// NF-2: an unreadable modification time is an error, never a match.
    #[test]
    fn r8_file_stamp_of_a_missing_file_is_an_error() {
        let tmp = TempDir::new().unwrap();
        assert!(file_stamp(&tmp.path().join("absent")).is_err());
    }

    /// CodeRabbit #1446 4949103189: the staged database is readable only by its owner.
    #[cfg(unix)]
    #[test]
    fn r7_wal_snapshot_staging_dir_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let _writer = wal_db_with_rows(tmp.path(), 1);
        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        let guard = open_settled_db_readonly(&db_path).expect("snapshot");
        let dir = guard.temp_dir.clone().expect("a WAL snapshot is staged");
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode,
            0o700,
            "staging dir {} has mode {mode:o}",
            dir.display()
        );
        drop(guard);
        assert!(!dir.exists(), "the staging dir is removed with the guard");
    }
    use crate::crypto::{EncryptedColumn, MasterKey, encrypt_column_value};
    use crate::keychain::{ACCOUNT_MASTER_KEY, KEYRING_SERVICE, KeychainError, Secret};
    use std::collections::HashMap;
    use std::sync::Mutex;
    use tempfile::TempDir;

    struct UnitKeychain(Mutex<HashMap<(String, String), String>>);

    impl KeychainBackend for UnitKeychain {
        fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
            self.0
                .lock()
                .unwrap()
                .get(&(service.to_owned(), account.to_owned()))
                .cloned()
                .map(Secret::new)
                .ok_or(KeychainError::NotFound)
        }
        fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
            self.0.lock().unwrap().insert(
                (service.to_owned(), account.to_owned()),
                value.expose().to_owned(),
            );
            Ok(())
        }
        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            self.0
                .lock()
                .unwrap()
                .remove(&(service.to_owned(), account.to_owned()));
            Ok(())
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }

    /// CodeRabbit #1446 4949103176: a data folder holding only `native/state.json`
    /// with an `envEnc` value passed preflight with its key; the key then vanished
    /// before the locked phase. The locked phase samples native state itself and must
    /// refuse to mint a replacement key, leaving nothing behind.
    #[test]
    fn r7_locked_phase_refuses_mint_when_only_native_ciphertext_exists() {
        let tmp = TempDir::new().unwrap();
        let app_dir = tmp.path().join("CashPilot");
        fs::create_dir_all(app_dir.join("native")).unwrap();
        let key = MasterKey::generate().unwrap();
        let ct = key.encrypt(b"[\"SECRET=unit\"]").unwrap();
        let state = serde_json::json!({
            "entries": {"earnapp": {"slug": "earnapp", "pid": 0, "envEnc": ct, "desired": "stopped"}}
        });
        fs::write(
            app_dir.join("native").join("state.json"),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();

        // The key is gone by the time the locked phase reads it.
        let kc = UnitKeychain(Mutex::new(HashMap::new()));
        let env = BTreeMap::new();
        let res = run_migration_locked(MigrationParams {
            app_dir: &app_dir,
            env: &env,
            keychain: &kc,
            legacy_hostname: None,
            check_opened_db: &|_| Ok(()),
            check_under_write_lock: &|_| Ok(()),
            fault: FaultPoint::None,
        });
        assert!(
            res.is_err(),
            "native ciphertext without its key must refuse: {res:?}"
        );
        assert!(kc.0.lock().unwrap().is_empty(), "no key may be minted");
        assert!(!app_dir.join(".credential_key").exists(), "no fallback key");
        assert!(!app_dir.join("config.json").exists(), "no config written");
        assert!(
            !app_dir.join("data").join(DATABASE_NAME).exists(),
            "no database"
        );
    }

    /// Review 6413216066, config.rs:591: a migration retry that finds config.json already
    /// carried over still syncs its folder. A folder that cannot be opened for the sync
    /// makes the sync visible as an error; before the fix the retry skipped it.
    #[cfg(unix)]
    #[test]
    fn r19_a_migration_retry_syncs_the_config_folder() {
        use std::os::unix::fs::PermissionsExt;
        let run = |locked: bool| {
            let tmp = TempDir::new().unwrap();
            let app_dir = tmp.path().join("CashPilot");
            let data_dir = app_dir.join("data");
            fs::create_dir_all(&data_dir).unwrap();
            fs::write(
                app_dir.join("config.json"),
                r#"{"firstRunComplete":true,"mode":"standalone"}"#,
            )
            .unwrap();
            drop(Store::open(&data_dir).unwrap());
            let key = MasterKey::generate().unwrap();
            let mut map = HashMap::new();
            map.insert(
                (KEYRING_SERVICE.to_owned(), ACCOUNT_MASTER_KEY.to_owned()),
                key.to_base64(),
            );
            let kc = UnitKeychain(Mutex::new(map));
            let env = BTreeMap::new();
            if locked {
                fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o300)).unwrap();
            }
            let unreadable = locked && fs::File::open(&app_dir).is_err();
            let res = run_migration_locked(MigrationParams {
                app_dir: &app_dir,
                env: &env,
                keychain: &kc,
                legacy_hostname: None,
                check_opened_db: &|_| Ok(()),
                check_under_write_lock: &|_| Ok(()),
                fault: FaultPoint::None,
            });
            fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o700)).unwrap();
            (res, unreadable)
        };
        let (control, _) = run(false);
        assert!(control.is_ok(), "{control:?}");
        let (res, unreadable) = run(true);
        if !unreadable {
            // Running as root: the folder still opens, so the failure cannot be made.
            return;
        }
        assert!(
            res.as_ref()
                .is_err_and(|e| e.contains("failed to sync the config.json folder")),
            "{res:?}"
        );
    }

    #[test]
    fn r4_f7_run_migration_locked_refuses_wrong_key_before_mutating_files() {
        let tmp = TempDir::new().unwrap();
        let app_dir = tmp.path().join("CashPilot");
        let data_dir = app_dir.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let cfg_path = app_dir.join("config.json");
        fs::write(
            &cfg_path,
            r#"{"firstRunComplete":true,"mode":"standalone","timezone":"UTC"}"#,
        )
        .unwrap();

        let data_key = MasterKey::generate().unwrap();
        let wrong_key = MasterKey::generate().unwrap();
        let ct = encrypt_column_value(
            &data_key,
            EncryptedColumn::CredentialsValue,
            format!("unit-secret-{}", std::process::id()).as_bytes(),
        )
        .unwrap();
        let store = Store::open(&data_dir).unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO credentials (slug, value, updated_at) VALUES ('svc', ?1, '2026-01-01')",
                [&ct],
            )
            .unwrap();
        drop(store);

        let cfg_before = fs::read(&cfg_path).unwrap();
        let db_before = fs::read(data_dir.join(DATABASE_NAME)).unwrap();

        let mut map = HashMap::new();
        map.insert(
            (KEYRING_SERVICE.to_owned(), ACCOUNT_MASTER_KEY.to_owned()),
            wrong_key.to_base64(),
        );
        let kc = UnitKeychain(Mutex::new(map));
        let mut env = BTreeMap::new();
        env.insert(ENV_PROXIED_ONLY.to_owned(), "true".to_owned());

        // Call run_migration_locked directly, bypassing takeover preflight 4d.
        let res = run_migration_locked(MigrationParams {
            app_dir: &app_dir,
            env: &env,
            keychain: &kc,
            legacy_hostname: None,
            check_opened_db: &|_| Ok(()),
            check_under_write_lock: &|_| Ok(()),
            fault: FaultPoint::None,
        });
        assert!(
            res.is_err(),
            "run_migration_locked must refuse a wrong master key on its own: {res:?}"
        );
        assert_eq!(
            fs::read(&cfg_path).unwrap(),
            cfg_before,
            "config.json must remain untouched when migration key check fails"
        );
        assert_eq!(
            fs::read(data_dir.join(DATABASE_NAME)).unwrap(),
            db_before,
            "database must remain untouched when migration key check fails"
        );
        assert!(
            !ClientIdentity::file_path(&app_dir).exists(),
            "data/.client_id must not be created when migration key check fails"
        );
    }

    /// The Done fast path reads `user_version`/`application_id` through SQLite, so a
    /// value committed in `-wal` decides (main header 5, WAL 0 is compatible); a migrated
    /// install's empty replacement is incompatible while a fresh install's empty file is
    /// not yet initialized; and a FIFO at the database path is refused without blocking.
    #[test]
    fn r11_no_copy_check_reads_committed_metadata_and_refuses_odd_files() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        drop(Store::open_with_accounts(&data).unwrap());
        let live = data.join(DATABASE_NAME);
        assert_eq!(check_db_compatible_no_copy(&live, false), Ok(true));

        let conn = Connection::open(&live).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             PRAGMA user_version = 5;
             PRAGMA wal_checkpoint(TRUNCATE);
             PRAGMA user_version = 0;",
        )
        .unwrap();
        for with_shm in [true, false] {
            let copy = tempfile::tempdir().unwrap();
            let db = copy.path().join(DATABASE_NAME);
            fs::copy(&live, &db).unwrap();
            for side in ["-wal", "-shm"] {
                if side == "-shm" && !with_shm {
                    continue;
                }
                fs::copy(
                    data.join(format!("{DATABASE_NAME}{side}")),
                    copy.path().join(format!("{DATABASE_NAME}{side}")),
                )
                .unwrap();
            }
            let raw = fs::read(&db).unwrap();
            assert_eq!(
                u32::from_be_bytes([raw[60], raw[61], raw[62], raw[63]]),
                5,
                "control: the main file header still says user_version=5"
            );
            for strict in [true, false] {
                assert_eq!(
                    check_db_compatible_no_copy(&db, strict),
                    Ok(true),
                    "the committed user_version is 0 (shm={with_shm}, strict={strict})"
                );
            }
        }
        drop(conn);

        let empty = tempfile::tempdir().unwrap();
        let empty_db = empty.path().join(DATABASE_NAME);
        fs::write(&empty_db, b"").unwrap();
        assert_eq!(check_db_compatible_no_copy(&empty_db, true), Ok(true));
        assert_eq!(
            check_db_compatible_no_copy(&empty_db, false),
            Ok(false),
            "a migrated install's database replaced by an empty file is incompatible"
        );

        #[cfg(unix)]
        {
            let fifo_dir = tempfile::tempdir().unwrap();
            let fifo = fifo_dir.path().join(DATABASE_NAME);
            let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
            // SAFETY: `c` is a valid NUL-terminated path.
            #[allow(unsafe_code)]
            let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo failed");
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(check_db_compatible_no_copy(&fifo, false));
            });
            let res = rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the check blocked on a FIFO at the database path");
            assert_eq!(res, Ok(false));
        }
    }

    /// CodeRabbit #1434 upgrade.rs:1163: a FIFO at the database or WAL path fails the
    /// snapshot copy at once instead of blocking the open until a writer appears.
    #[cfg(unix)]
    #[test]
    fn r15_snapshot_copy_does_not_block_on_a_fifo() {
        let mkfifo = |path: &Path| {
            let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
            // SAFETY: `c` is a valid NUL-terminated path.
            #[allow(unsafe_code)]
            let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo failed");
        };
        for fifo_at_wal in [true, false] {
            let src = TempDir::new().unwrap();
            let writer = wal_db_with_rows(src.path(), 2);
            let live = TempDir::new().unwrap();
            let db_path = live.path().join(DATABASE_NAME);
            let wal = live.path().join(format!("{DATABASE_NAME}-wal"));
            let shm = live.path().join(format!("{DATABASE_NAME}-shm"));
            let journal = live.path().join(format!("{DATABASE_NAME}-journal"));
            if fifo_at_wal {
                fs::copy(src.path().join("data").join(DATABASE_NAME), &db_path).unwrap();
                mkfifo(&wal);
            } else {
                mkfifo(&db_path);
            }
            drop(writer);
            let stage = TempDir::new().unwrap();
            let stage_path = stage.path().to_path_buf();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(copy_settled_snapshot(
                    &db_path,
                    &wal,
                    fifo_at_wal,
                    &shm,
                    &journal,
                    &stage_path,
                ));
            });
            let res = rx
                .recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|_| panic!("the copy blocked on a FIFO (at WAL: {fifo_at_wal})"));
            let err = res.expect_err("a FIFO is not a database file");
            assert!(err.contains("not a regular file"), "{err}");
        }
    }

    /// CodeRabbit #1434 upgrade.rs:1187: after a `journal_mode=PERSIST` commit SQLite
    /// leaves a non-empty journal with a zeroed header. That journal is not a write in
    /// progress, so the snapshot succeeds and shows the committed row. A journal whose
    /// header is set still counts as hot.
    #[test]
    fn r16_a_persist_journal_with_a_zeroed_header_is_not_a_write() {
        let dir = TempDir::new().unwrap();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let db_path = data.join(DATABASE_NAME);
        let journal = data.join(format!("{DATABASE_NAME}-journal"));
        {
            let w = Connection::open(&db_path).unwrap();
            w.pragma_update(None, "journal_mode", "PERSIST").unwrap();
            w.execute_batch("CREATE TABLE credentials (slug TEXT, key TEXT, value TEXT);")
                .unwrap();
            w.execute("INSERT INTO credentials VALUES ('svc', 'k', 'v')", [])
                .unwrap();
        }
        let len = fs::metadata(&journal).unwrap().len();
        assert!(len > 0, "PERSIST left no journal");
        assert_eq!(
            fs::read(&journal).unwrap()[0],
            0,
            "the header is not zeroed"
        );
        assert!(!is_hot_journal(&journal).unwrap());
        let guard = open_settled_db_readonly(&db_path).unwrap();
        assert_eq!(staged_count(&guard), 1);
        drop(guard);
        assert_eq!(
            fs::metadata(&journal).unwrap().len(),
            len,
            "the live journal changed"
        );

        let mut bytes = fs::read(&journal).unwrap();
        bytes[0] = 0xd9;
        fs::write(&journal, &bytes).unwrap();
        assert!(is_hot_journal(&journal).unwrap());
        let err = open_settled_db_readonly(&db_path).err().unwrap();
        assert!(err.contains("hot journal"), "{err}");
    }
}
