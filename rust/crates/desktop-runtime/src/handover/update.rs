//! Copy the folder, then update its data. The caller has fenced and stopped the old version.
//!
//! The copy that protects an update holds exactly what is updated: the inputs are compared
//! with it inside the database's writer transaction, right before the first change. When
//! something changed in between, a new copy is made, once.

use super::Stop;
use super::texts;
use super::work::{self, CheckedCopy, FreeBytes};
use crate::client_id::ClientIdentity;
use crate::config::{
    CONFIG_FILE, CONFIG_LOCK_FILE, ConfigSnapshot, DesktopConfig, carry_over_env_into_config,
    config_text, read_raw_config,
};
use crate::fault::reached;
use crate::keychain::{KeychainBackend, VerifyKeyError, preflight_master_key_full_scan};
use crate::lock_wait::{LockDeadline, LockWaitError};
use cashpilot_backup::{MigrateLock, copy_database, same_database_copy};
use cashpilot_store_desktop::{DATABASE_NAME, Error as StoreError, Store};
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
    /// The end of the waits for locks and for the update of the database. Making the copy and
    /// comparing it can add up to 5 seconds each.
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
    /// This run gave a new copy its name, also when `copy` was there before it.
    pub published: bool,
    pub identity: ClientIdentity,
    /// Encrypted values the key does not open. They are kept as they are.
    pub undecryptable: usize,
    /// `config.json` as this update left it.
    settings: Option<String>,
}

impl Updated {
    /// Whether the settings and the identity are still what this update left, so that the copy
    /// holds the data as it was before. A program that ignores the lock can write them at any
    /// moment: ask when the answer is needed. The database is not asked about, because its
    /// rows changed with the update; only an earlier version writes it, and the caller looks
    /// for one.
    pub fn copy_is_current(&self, app_dir: &Path) -> bool {
        read_raw_config(app_dir).is_ok_and(|now| now == self.settings)
            && ClientIdentity::validate_existing(app_dir)
                .is_ok_and(|now| now.as_ref() == Some(&self.identity))
    }
}

/// Why the update stopped, and what is known about the data then.
#[derive(Debug)]
pub struct NotUpdated {
    pub stop: Stop,
    /// The copy that was compared with the data. It was compared again after the failure, and
    /// nothing but this update has changed the data.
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
        /// The copy holds the data as it is, or was before this update.
        copy_is_current: bool,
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
            Ok((identity, undecryptable, settings)) => {
                return Ok(Updated {
                    copy,
                    published,
                    identity,
                    undecryptable,
                    settings,
                });
            }
            Err(Attempt::Stopped {
                stop,
                data_changed,
                copy_is_current,
            }) => {
                return Err(Box::new(NotUpdated {
                    stop,
                    copy: copy_is_current.then_some(copy),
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
                    texts::data_keeps_changing(),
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
            format!("another CashPilotClub program is busy with your data ({name})"),
            texts::data_is_busy(),
        ),
        LockWaitError::Failed(why) => Stop::new(
            "backup_failed",
            why.clone(),
            texts::data_folder_not_written(),
        ),
    }
}

/// A step before the comparison failed: whether the copy holds the data as it is now is not
/// known.
fn not_compared(stop: Stop) -> Attempt {
    Attempt::Stopped {
        stop,
        data_changed: false,
        copy_is_current: false,
    }
}

/// The identity, the values the key does not open, and the settings as they are now.
type Done = (ClientIdentity, usize, Option<String>);

fn update(u: &Update<'_>, copy: &CheckedCopy) -> Result<Done, Attempt> {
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
        not_compared(stop)
    })?;
    let changed = RefCell::new(None);
    let not_alone = RefCell::new(None);
    // The settings that were compared with the copy. Only they are replaced below.
    let settings = RefCell::new(None);
    let refuse = |what: String| {
        let err = StoreError::Unsupported(what.clone());
        *changed.borrow_mut() = Some(what);
        err
    };
    let opened: RefCell<Option<(u64, u64)>> = RefCell::new(None);
    let mut checks = 0;
    let result = Store::migrate_accounts(
        u.app_dir.join("data"),
        // The waits of the update end with the limit of the start. Making the copy and comparing
        // it wait for a busy database on their own, up to 5 seconds each.
        &|| u.deadline.left(),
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
            let has_tables = || {
                tx.query_row("SELECT count(*) FROM sqlite_schema", [], |r| {
                    r.get::<_, i64>(0)
                })
                .map(|count| count > 0)
                .map_err(std::io::Error::other)
            };
            let same = same_inputs(u, copy, &has_tables, &live).map_err(StoreError::Io)?;
            *settings.borrow_mut() = Some(same.map_err(&refuse)?);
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
    if result.is_err() && created.is_some() {
        remove_empty(&database);
    }
    // The transaction is over, so anybody may have changed the data since the comparison.
    let copy_is_current = result.is_err()
        && settings.borrow().is_some()
        && not_alone.borrow().is_none()
        && changed.borrow().is_none()
        && {
            let holds_something = || match fs::metadata(&database) {
                Ok(meta) => Ok(meta.len() > 0),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e),
            };
            let live = compare.path().join("check-again.db");
            reached("compare again", &database).is_ok()
                && matches!(same_inputs(u, copy, &holds_something, &live), Ok(Ok(_)))
        };
    let _ = compare.remove();
    if let Err(err) = result {
        if let Some(stop) = not_alone.take() {
            // The old version works again, so the copy is out of date at any moment.
            return Err(not_compared(stop));
        }
        return Err(match changed.take() {
            Some(what) => Attempt::InputsChanged(what),
            // A failed commit is rolled back by SQLite; the live file is as it was.
            None => Attempt::Stopped {
                stop: Stop::new(
                    "migration_failed",
                    format!("cannot update {}: {err}", database.display()),
                    texts::database_not_written(),
                ),
                data_changed: false,
                copy_is_current,
            },
        });
    }

    // The copy holds the data as it was before this update when the files are still the
    // compared ones, or what this update made of them. See [`Updated::copy_is_current`] for
    // the database.
    let after = |stop: Stop, saved: Option<&String>| {
        let settings = settings.borrow();
        let ours = |now: Option<String>| {
            settings.as_ref() == Some(&now) || (saved.is_some() && saved == now.as_ref())
        };
        Attempt::Stopped {
            stop,
            data_changed: true,
            copy_is_current: read_raw_config(u.app_dir).is_ok_and(ours)
                && identity_now(u.app_dir)
                    .is_ok_and(|now| now.as_ref() == copy.manifest.files.get(&identity_rel())),
        }
    };
    let failed =
        |cause: String| Stop::new("migration_failed", cause, texts::database_not_written());
    reached("committed", &database).map_err(|e| after(failed(e.to_string()), None))?;
    let compared = settings
        .borrow()
        .clone()
        .ok_or_else(|| after(failed("the settings were not compared".into()), None))?;
    let compared = ConfigSnapshot::of(compared).map_err(|e| after(failed(e), None))?;
    let new = new_config(u, &compared).map_err(|e| after(failed(e), None))?;
    let text = new.as_ref().map(|(_, text)| text);
    save_config(u, &compared, new.as_ref().map(|(config, _)| config)).map_err(|e| match e {
        // Nothing was saved: what is there now is another program's, even with the same text.
        NotSaved::Changed(cause) => after(
            Stop::new("data_changing", cause, texts::data_keeps_changing()),
            None,
        ),
        NotSaved::Failed(cause) => after(failed(cause), text),
    })?;
    let identity = ClientIdentity::load_or_init_by(
        u.app_dir,
        Some(&u.legacy_hostname),
        u.recorded_id.as_deref(),
        u.deadline,
    )
    .map_err(|e| after(lock_stop(&e), text))?;
    let saved = match new {
        Some((_, text)) => Some(text),
        None => settings.take().flatten(),
    };
    Ok((identity, undecryptable, saved))
}

/// The key must open what the copy holds. No key is created: a folder without encrypted
/// values gets one at the normal start, under the keychain's lock.
fn check_key(u: &Update<'_>, copy: &CheckedCopy) -> Result<usize, Attempt> {
    let path = copy.path.join("data").join(DATABASE_NAME);
    let unread = |e: String| {
        not_compared(Stop::new(
            "corrupt_backup",
            format!("cannot read the copy {}: {e}", path.display()),
            texts::disk_may_be_damaged(),
        ))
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
        .map_err(|e| not_compared(key_stop(&e)))
}

pub(crate) fn key_stop(err: &VerifyKeyError) -> Stop {
    use crate::keychain::{MasterKeyError, NEEDS_SIGNED_IN_SESSION};
    match err {
        VerifyKeyError::ScanFailed(why) => Stop::new(
            "encrypted_values_unreadable",
            why,
            texts::named_file_is_damaged(),
        ),
        VerifyKeyError::Key(e @ MasterKeyError::NeedsSignedInSession(_)) => Stop::new(
            NEEDS_SIGNED_IN_SESSION,
            e.to_string(),
            texts::sign_in_here(),
        ),
        VerifyKeyError::Key(e) => Stop::new(
            "key_unreadable",
            e.to_string(),
            texts::unlock_the_keychain(),
        ),
    }
}

fn identity_rel() -> String {
    format!("data/{}", crate::client_id::CLIENT_ID_FILE)
}

/// The checksum of the identity file, as a manifest holds it.
fn identity_now(app_dir: &Path) -> std::io::Result<Option<String>> {
    match fs::read(app_dir.join(identity_rel())) {
        Ok(bytes) => Ok(Some(sha256_hex(&bytes))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The compared settings when every input is still the copied one; `Err` inside says which is
/// not. `has_tables` says whether the live database holds anything, for a copy that has none.
/// The live database goes to `live` for the comparison.
fn same_inputs(
    u: &Update<'_>,
    copy: &CheckedCopy,
    has_tables: &dyn Fn() -> std::io::Result<bool>,
    live: &Path,
) -> std::io::Result<Result<Option<String>, String>> {
    let raw = read_raw_config(u.app_dir).map_err(std::io::Error::other)?;
    for (rel, now) in [
        (
            CONFIG_FILE.to_owned(),
            raw.as_ref().map(|raw| sha256_hex(raw.as_bytes())),
        ),
        (identity_rel(), identity_now(u.app_dir)?),
    ] {
        if now.as_ref() != copy.manifest.files.get(&rel) {
            return Ok(Err(rel));
        }
    }
    let rel = format!("data/{DATABASE_NAME}");
    if !copy.manifest.files.contains_key(&rel) || fs::metadata(copy.path.join(&rel))?.len() == 0 {
        // The copy holds no database, so the live one must still be empty.
        return Ok(if has_tables()? { Err(rel) } else { Ok(raw) });
    }
    copy_database(&u.app_dir.join(&rel), live).map_err(std::io::Error::other)?;
    let same = same_database_copy(&copy.path.join(&rel), live).map_err(std::io::Error::other)?;
    Ok(if same { Ok(raw) } else { Err(rel) })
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
        not_compared(Stop::new(
            "migration_failed",
            format!("cannot create {}: {e}", path.display()),
            texts::database_not_written(),
        ))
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

enum NotSaved {
    /// The file is no longer the one that was compared with the copy.
    Changed(String),
    Failed(String),
}

/// The compared settings with those the environment carries and without what this version no
/// longer has, and the text that saves them. `None`: nothing is to be written.
fn new_config(
    u: &Update<'_>,
    compared: &ConfigSnapshot,
) -> Result<Option<(DesktopConfig, String)>, String> {
    let mut config = compared.config.clone();
    let carried = carry_over_env_into_config(&mut config, u.env);
    let old_fields = !config.legacy_timezone.is_empty() || config.legacy_auto_update;
    if carried.is_empty() && !old_fields && compared.existed() {
        return Ok(None);
    }
    let text = config_text(&config)?;
    Ok(Some((config, text)))
}

/// Save the new settings in the place of the ones that were compared with the copy, and of
/// nothing else. The config lock is held.
fn save_config(
    u: &Update<'_>,
    compared: &ConfigSnapshot,
    new: Option<&DesktopConfig>,
) -> Result<(), NotSaved> {
    compared
        .check_unchanged(u.app_dir)
        .map_err(NotSaved::Changed)?;
    let Some(config) = new else {
        // An earlier try may have been cut off between the rename and its sync.
        return crate::crypto::sync_folder(u.app_dir)
            .map_err(|e| NotSaved::Failed(format!("cannot sync {}: {e}", u.app_dir.display())));
    };
    compared
        .replace_with(u.app_dir, config)
        .map_err(NotSaved::Failed)
}
