//! Copy the folder, then update its data. The caller has fenced and stopped the old version.
//!
//! The copy that protects an update holds exactly what is updated: the inputs are compared
//! with it inside the database's writer transaction, right before the first change. When
//! something changed in between, a new copy is made, once.

use super::Stop;
use super::work::{self, CheckedCopy, FreeBytes};
use crate::client_id::ClientIdentity;
use crate::config::{
    CONFIG_FILE, CONFIG_LOCK_FILE, carry_over_env_into_config, load_config, write_config_unlocked,
};
use crate::fault::reached;
use crate::keychain::{KeychainBackend, VerifyKeyError, preflight_master_key_full_scan};
use crate::lock_wait::{LockDeadline, LockWaitError};
use cashpilot_backup::{MigrateLock, copy_database, same_database_copy};
use cashpilot_store_desktop::{DATABASE_NAME, Error as StoreError, Store};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub struct Update<'a> {
    pub app_dir: &'a Path,
    pub env: &'a BTreeMap<String, String>,
    pub lock: &'a MigrateLock,
    pub keychain: &'a dyn KeychainBackend,
    pub deadline: &'a LockDeadline<'a>,
    pub free: FreeBytes<'a>,
    /// The hostname the old version reported under.
    pub legacy_hostname: String,
    /// The identity the last finished takeover recorded.
    pub recorded_id: Option<String>,
    pub source_version: Option<String>,
    /// UTC time for the name of the copy.
    pub time: String,
    /// Asked after the copy and right before the first change, while nobody else can commit
    /// to the database. An error changes nothing.
    pub before_change: &'a dyn Fn() -> Result<(), Stop>,
}

#[derive(Debug)]
pub struct Updated {
    pub copy: CheckedCopy,
    pub identity: ClientIdentity,
    /// Encrypted values the key does not open. They are kept as they are.
    pub undecryptable: usize,
}

/// Why the update stopped, and what is known about the data then.
#[derive(Debug)]
pub struct NotUpdated {
    pub stop: Stop,
    /// The copy of this attempt that holds the data as it is, or was before the update.
    /// Without one, nothing of the old data was changed.
    pub copy: Option<CheckedCopy>,
    /// This attempt gave a new copy its name, also when a later step failed.
    pub published: bool,
    /// The database update is saved, or may be.
    pub data_changed: bool,
}

impl NotUpdated {
    fn before_copy(stop: Stop) -> Box<Self> {
        Box::new(Self {
            stop,
            copy: None,
            published: false,
            data_changed: false,
        })
    }
}

enum Attempt {
    /// The data is no longer what the copy holds. Nothing was changed.
    InputsChanged(String),
    Stopped {
        stop: Stop,
        data_changed: bool,
    },
}

pub fn copy_and_update(u: &Update<'_>) -> Result<Updated, Box<NotUpdated>> {
    // Held from before the files are listed until config.json is saved. A pairing is saved
    // under the same lock, so the copy never holds one half of it.
    let _config_lock = u
        .deadline
        .lock_path(&u.app_dir.join(CONFIG_LOCK_FILE))
        .map_err(|e| NotUpdated::before_copy(lock_stop(&e)))?;
    let mut earlier: Option<CheckedCopy> = None;
    let mut published = false;
    loop {
        let copy = work::check_room(u.app_dir, u.free, &[])
            .and_then(|()| {
                work::stage_copy(
                    u.app_dir,
                    u.lock,
                    u.source_version.as_deref(),
                    &u.time,
                    #[cfg(feature = "fault-injection")]
                    &mut || {
                        let _ = reached("listed", u.app_dir);
                    },
                )
            })
            .and_then(|staged| staged.publish(u.app_dir, &mut published));
        let copy = match copy {
            Ok(copy) => copy,
            Err(stop) => {
                return Err(Box::new(NotUpdated {
                    stop,
                    // The first copy, if any, is already known to be out of date.
                    copy: None,
                    published,
                    data_changed: false,
                }));
            }
        };
        let changed = match update(u, &copy) {
            Ok((identity, undecryptable)) => {
                return Ok(Updated {
                    copy,
                    identity,
                    undecryptable,
                });
            }
            Err(Attempt::Stopped { stop, data_changed }) => {
                return Err(Box::new(NotUpdated {
                    stop,
                    copy: Some(copy),
                    published,
                    data_changed,
                }));
            }
            Err(Attempt::InputsChanged(what)) => what,
        };
        if let Some(first) = earlier {
            let files = work::changed_between(&first.manifest, &copy.manifest);
            let what = if files.is_empty() {
                changed
            } else {
                files.join(", ")
            };
            return Err(Box::new(NotUpdated {
                stop: Stop::new(
                    "data_changing",
                    format!("another program keeps changing your data ({what})"),
                    "quit every other CashPilot program and every program that syncs or backs up this folder",
                ),
                // The data kept changing, so no copy holds it as it is.
                copy: None,
                published,
                data_changed: false,
            }));
        }
        earlier = Some(copy);
    }
}

pub(super) fn lock_stop(err: &LockWaitError) -> Stop {
    match err {
        LockWaitError::TimedOut { name } => Stop::new(
            "lock_timeout",
            format!("another CashPilot program is busy with your data ({name})"),
            "wait a minute, then open CashPilot again. If this stays, quit every other CashPilot program first",
        ),
        LockWaitError::Failed(why) => Stop::new(
            "backup_failed",
            why.clone(),
            "check this disk for room and errors, and make sure this computer account may write in the CashPilot data folder",
        ),
    }
}

fn stopped(reason: &'static str, cause: String, next: &str, data_changed: bool) -> Attempt {
    Attempt::Stopped {
        stop: Stop::new(reason, cause, next),
        data_changed,
    }
}

const DATABASE_NEXT: &str =
    "quit every other CashPilot program, and check this disk for room and errors";

fn update(u: &Update<'_>, copy: &CheckedCopy) -> Result<(ClientIdentity, usize), Attempt> {
    let undecryptable = check_key(u, copy)?;
    let had = |rel: &str| copy.manifest.files.contains_key(rel);
    let database_rel = format!("data/{DATABASE_NAME}");
    let database = u.app_dir.join(&database_rel);

    let created = if had(&database_rel) {
        None
    } else {
        Some(create_database_file(&database)?)
    };
    let compare = work::private_folder(u.app_dir).map_err(|stop| {
        if created.is_some() {
            remove_empty(&database);
        }
        Attempt::Stopped {
            stop,
            data_changed: false,
        }
    })?;
    let changed = RefCell::new(None);
    let not_alone = RefCell::new(None);
    let refuse = |what: String| {
        let err = StoreError::Unsupported(what.clone());
        *changed.borrow_mut() = Some(what);
        err
    };
    let opened: RefCell<Option<(u64, u64)>> = RefCell::new(None);
    let mut checks = 0;
    let result = Store::migrate_accounts(
        u.app_dir.join("data"),
        |_| {
            *opened.borrow_mut() = Some(file_id(&database).map_err(StoreError::Io)?);
            if created.is_some() && *opened.borrow() != created {
                return Err(refuse(format!("{database_rel} was replaced")));
            }
            Ok(())
        },
        |tx| {
            // From here on nobody else can commit to this database.
            checks += 1;
            let live = compare.path().join(format!("check-{checks}.db"));
            let same = same_inputs(u, copy, tx, &live).map_err(StoreError::Io)?;
            same.map_err(&refuse)?;
            reached("compared", &database).map_err(StoreError::Io)?;
            (u.before_change)().map_err(|stop| {
                let err = StoreError::Unsupported(stop.cause.clone());
                *not_alone.borrow_mut() = Some(stop);
                err
            })
        },
        |_| {
            // The path must still name the file that is being updated.
            let now = file_id(&database).map_err(StoreError::Io)?;
            if *opened.borrow() != Some(now) {
                return Err(refuse(format!("{database_rel} was replaced")));
            }
            reached("commit", &database).map_err(StoreError::Io)
        },
    );
    let _ = compare.remove();
    if let Err(err) = result {
        if created.is_some() {
            remove_empty(&database);
        }
        if let Some(stop) = not_alone.take() {
            return Err(Attempt::Stopped {
                stop,
                data_changed: false,
            });
        }
        return Err(match changed.take() {
            Some(what) => Attempt::InputsChanged(what),
            // A failed commit is rolled back by SQLite; the live file is as it was.
            None => stopped(
                "migration_failed",
                format!("cannot update {}: {err}", database.display()),
                DATABASE_NEXT,
                false,
            ),
        });
    }

    let after = |cause: String| stopped("migration_failed", cause, DATABASE_NEXT, true);
    reached("committed", &database).map_err(|e| after(e.to_string()))?;
    save_config(u).map_err(after)?;
    let identity = ClientIdentity::load_or_init_by(
        u.app_dir,
        Some(&u.legacy_hostname),
        u.recorded_id.as_deref(),
        u.deadline,
    )
    .map_err(|e| Attempt::Stopped {
        stop: lock_stop(&e),
        data_changed: true,
    })?;
    Ok((identity, undecryptable))
}

/// The key must open what the copy holds. No key is created: a folder without encrypted
/// values gets one at the normal start, under the keychain's lock.
fn check_key(u: &Update<'_>, copy: &CheckedCopy) -> Result<usize, Attempt> {
    let path = copy.path.join("data").join(DATABASE_NAME);
    let unread = |e: String| {
        stopped(
            "corrupt_backup",
            format!("cannot read the copy {}: {e}", path.display()),
            "check this disk for errors",
            false,
        )
    };
    let conn = match fs::metadata(&path) {
        Ok(meta) if meta.len() > 0 => {
            Some(crate::upgrade::open_unchanging_database(&path).map_err(unread)?)
        }
        Ok(_) => None,
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(unread(e.to_string())),
    };
    preflight_master_key_full_scan(u.keychain, u.app_dir, conn.as_ref())
        .map(|stats| stats.undecryptable)
        .map_err(|e| Attempt::Stopped {
            stop: key_stop(&e),
            data_changed: false,
        })
}

pub(crate) fn key_stop(err: &VerifyKeyError) -> Stop {
    use crate::keychain::{MasterKeyError, NEEDS_SIGNED_IN_SESSION};
    match err {
        VerifyKeyError::ScanFailed(why) => Stop::new(
            "encrypted_values_unreadable",
            why,
            "check this disk for errors, or put a backup of the named file there",
        ),
        VerifyKeyError::Key(e @ MasterKeyError::NeedsSignedInSession(_)) => Stop::new(
            NEEDS_SIGNED_IN_SESSION,
            e.to_string(),
            "sign in to this computer and open CashPilot there",
        ),
        VerifyKeyError::Key(e) => Stop::new(
            "key_unreadable",
            e.to_string(),
            "unlock the keychain of this computer account and allow CashPilot to use it",
        ),
    }
}

/// `Err` inside says which input is no longer the copied one.
fn same_inputs(
    u: &Update<'_>,
    copy: &CheckedCopy,
    tx: &Connection,
    live: &Path,
) -> std::io::Result<Result<(), String>> {
    for rel in [
        CONFIG_FILE.to_owned(),
        format!("data/{}", crate::client_id::CLIENT_ID_FILE),
    ] {
        let now = match fs::read(u.app_dir.join(&rel)) {
            Ok(bytes) => Some(sha256_hex(&bytes)),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if now.as_ref() != copy.manifest.files.get(&rel) {
            return Ok(Err(rel));
        }
    }
    let rel = format!("data/{DATABASE_NAME}");
    if !copy.manifest.files.contains_key(&rel) || fs::metadata(copy.path.join(&rel))?.len() == 0 {
        // The copy holds no database, so the live one must still be empty.
        let tables: i64 = tx
            .query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))
            .map_err(std::io::Error::other)?;
        return Ok(if tables == 0 { Ok(()) } else { Err(rel) });
    }
    copy_database(&u.app_dir.join(&rel), live).map_err(std::io::Error::other)?;
    let same = same_database_copy(&copy.path.join(&rel), live).map_err(std::io::Error::other)?;
    Ok(if same { Ok(()) } else { Err(rel) })
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The copy holds no database. Create the empty file ourselves: one that is there already
/// is another program's, and its rows are not in the copy.
fn create_database_file(path: &Path) -> Result<(u64, u64), Attempt> {
    let failed = |e: std::io::Error| {
        stopped(
            "migration_failed",
            format!("cannot create {}: {e}", path.display()),
            DATABASE_NEXT,
            false,
        )
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(failed)?;
    }
    let mut new = fs::OpenOptions::new();
    new.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        new.mode(0o600);
    }
    match new.open(path) {
        Ok(_) => file_id(path).map_err(failed),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(Attempt::InputsChanged(format!(
            "data/{DATABASE_NAME} appeared"
        ))),
        Err(e) => Err(failed(e)),
    }
}

/// Remove the database file this update created, when it still holds nothing.
fn remove_empty(path: &Path) {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == 0) {
        let _ = fs::remove_file(path);
    }
}

/// Which file the path names. On Unix the file is not opened: closing any handle of a file
/// drops the locks SQLite holds on it in this process.
fn file_id(path: &Path) -> std::io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(path).map(|meta| (meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let file = fs::File::open(path)?;
        crate::takeover::file_identity(&file).map_err(std::io::Error::other)
    }
}

/// Apply the settings the environment carries and drop what this version no longer has.
/// The config lock is held, and the file is read again under it.
fn save_config(u: &Update<'_>) -> Result<(), String> {
    let (mut config, existed) = load_config(u.app_dir)?;
    let carried = carry_over_env_into_config(&mut config, u.env);
    let old_fields = !config.legacy_timezone.is_empty() || config.legacy_auto_update;
    if carried.is_empty() && !old_fields && existed {
        // An earlier try may have been cut off between the rename and its sync.
        return crate::crypto::sync_folder(u.app_dir)
            .map_err(|e| format!("cannot sync {}: {e}", u.app_dir.display()));
    }
    write_config_unlocked(u.app_dir, &config)
}
