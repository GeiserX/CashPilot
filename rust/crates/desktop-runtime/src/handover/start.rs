//! Does this start need a takeover? The data decides, not a record of an earlier takeover.
//!
//! A current folder starts directly. Everything here only reads, and it does not walk the
//! folder, look at the free room or touch a key, so a start that needs nothing costs little.

use super::Stop;
use super::texts;
use crate::client_id::ClientIdentity;
use crate::config::{CONFIG_FILE, ConfigSnapshot, carry_over_env_into_config, detect_desktop_1x};
use crate::takeover::{FENCED_FROM_FILE, TAKEOVER_RUN_DIR};
use cashpilot_store_desktop::{DATABASE_NAME, SchemaWork, Store};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// What the folder's data asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataState {
    /// No version has used this folder yet.
    Fresh,
    /// Opening it changes no old data.
    Current,
    /// Opening it would change old data, for these reasons. That needs a checked copy first.
    NeedsUpdate(Vec<String>),
}

/// Read what the data needs. `recorded_id` is the identity the last finished takeover
/// recorded, when that record could be read.
pub fn data_state(
    app_dir: &Path,
    env: &BTreeMap<String, String>,
    recorded_id: Option<&str>,
) -> Result<DataState, Stop> {
    data_state_and_settings(app_dir, env, recorded_id).map(|(state, _)| state)
}

/// [`data_state`], and the settings it looked at.
pub(super) fn data_state_and_settings(
    app_dir: &Path,
    env: &BTreeMap<String, String>,
    recorded_id: Option<&str>,
) -> Result<(DataState, ConfigSnapshot), Stop> {
    let mut reasons = Vec::new();
    let settings = settings_after_1x(app_dir)?;
    let (mut config, has_config) = (settings.config.clone(), settings.existed());
    if !config.legacy_timezone.is_empty() || config.legacy_auto_update {
        reasons.push("config.json has settings of an earlier version".to_owned());
    }
    let carried = !carry_over_env_into_config(&mut config, env).is_empty();

    let database = database_work(app_dir)?;
    if let SchemaWork::Pending(why) = &database {
        reasons.push(format!("the database needs an update: {why}"));
    }

    let identity = ClientIdentity::validate_existing(app_dir).map_err(|e| {
        Stop::new(
            "invalid_client_id",
            e,
            texts::identity_is_damaged(&ClientIdentity::file_path(app_dir)),
        )
    })?;
    let has_native = app_dir.join("native").join("state.json").exists();
    let has_helper = app_dir.join(crate::helper::HELPER_RECORD_FILE).exists();
    let has_data = has_config || has_native || has_helper || database != SchemaWork::New;
    match &identity {
        None if !has_data && recorded_id.is_none() => return Ok((DataState::Fresh, settings)),
        None => reasons.push("this computer has no identity here yet".to_owned()),
        Some(found) if recorded_id.is_some_and(|recorded| recorded != found.id) => {
            reasons.push("the identity of this computer is not the recorded one".to_owned());
        }
        Some(_) => {}
    }
    // Settings from the environment change old data only when there is some.
    if carried && has_data {
        reasons.push("settings from the environment go into config.json".to_owned());
    }
    let state = if reasons.is_empty() {
        DataState::Current
    } else {
        DataState::NeedsUpdate(reasons)
    };
    Ok((state, settings))
}

/// The question before this version opens the folder for writing, after the takeover. `Err`
/// says why it must not, for the user. The settings are the ones the answer is about: only
/// they may be replaced.
pub fn ready_to_open(
    app_dir: &Path,
    env: &BTreeMap<String, String>,
) -> Result<(DataState, ConfigSnapshot), String> {
    let recorded = crate::takeover::read_takeover_record(app_dir)
        .map_err(|why| texts::one_line(&why))?
        .and_then(|rec| rec.client_id);
    let (state, settings) =
        data_state_and_settings(app_dir, env, recorded.as_deref()).map_err(|stop| {
            let cause = texts::one_line(&stop.cause);
            let next = texts::one_line(&stop.next);
            texts::cause_and_steps(cause.trim_end_matches('.'), &next)
        })?;
    match state {
        DataState::NeedsUpdate(why) => Err(texts::not_copied_yet(&why.join("; "))),
        ready => {
            let _ = crate::fault::reached("decided", app_dir);
            Ok((ready, settings))
        }
    }
}

/// The settings of a folder that Desktop 1.x did not leave: only 2.x takes over its data.
fn settings_after_1x(app_dir: &Path) -> Result<ConfigSnapshot, Stop> {
    let desktop_1x = |why| Stop::new("desktop_1x", why, texts::folder_of_desktop_1x());
    if ["desktop.db", "data/desktop.db"]
        .iter()
        .any(|name| app_dir.join(name).exists())
    {
        return Err(desktop_1x("the database desktop.db is here".to_owned()));
    }
    let settings = ConfigSnapshot::read(app_dir).map_err(|e| {
        Stop::new(
            "invalid_config",
            e,
            texts::settings_are_damaged(&app_dir.join(CONFIG_FILE)),
        )
    })?;
    match detect_desktop_1x(app_dir, &settings.config) {
        Some(why) => Err(desktop_1x(why)),
        None => Ok(settings),
    }
}

/// What a writable open would do to the database. It reads the live file in place, and
/// goes through a private copy only for a database that a crash left behind.
fn database_work(app_dir: &Path) -> Result<SchemaWork, Stop> {
    let path = app_dir.join("data").join(DATABASE_NAME);
    let unreadable = |why: String| {
        Stop::new(
            "database_unreadable",
            why,
            texts::database_is_damaged(&path),
        )
    };
    let length = match fs::symlink_metadata(&path) {
        Ok(meta) => meta.len(),
        Err(e) if e.kind() == ErrorKind::NotFound => 0,
        Err(e) => return Err(unreadable(format!("cannot read {}: {e}", path.display()))),
    };
    if length == 0 {
        // SQLite would throw these away together with the rows only they still hold.
        for suffix in ["wal", "journal"] {
            let beside = path.with_file_name(format!("{DATABASE_NAME}-{suffix}"));
            if fs::symlink_metadata(&beside).is_ok_and(|meta| meta.len() > 0) {
                return Err(unreadable(format!(
                    "{} is missing or empty, but {} still belongs to it",
                    path.display(),
                    beside.display()
                )));
            }
        }
        return Ok(SchemaWork::New);
    }
    crate::upgrade::with_database_in_place(&path, &|conn| {
        // One read transaction: both answers are about the same state of the database.
        let read = conn.unchecked_transaction()?;
        Store::validate_accounts_readonly(&read)?;
        crate::fault::reached("validated", &path).map_err(cashpilot_store_desktop::Error::Io)?;
        Store::accounts_schema_work(&read)
    })
    .map_err(|e| match e {
        crate::upgrade::ReadError::Unsupported(why) => Stop::new(
            "database_incompatible",
            format!(
                "this version does not know the database {}: {why}",
                path.display()
            ),
            texts::database_of_a_newer_version(),
        ),
        crate::upgrade::ReadError::Failed(why) => unreadable(why),
        crate::upgrade::ReadError::Scratch(why) => temp_folder_stop(&why),
    })
}

/// The database is read in a private copy in the temporary folder, and there is no place.
pub(super) fn temp_folder_stop(why: &str) -> Stop {
    Stop::new(
        "backup_failed",
        format!("CashPilot Club cannot make a temporary copy of the database ({why})"),
        texts::temp_folder_full(&std::env::temp_dir()),
    )
}

/// Whether an earlier takeover of this folder passed the fence and did not finish.
pub fn unfinished_takeover(app_dir: &Path) -> Result<bool, Stop> {
    let path = app_dir.join(TAKEOVER_RUN_DIR).join(FENCED_FROM_FILE);
    match fs::symlink_metadata(&path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Stop::new(
            "unsafe_folder",
            format!("cannot read {}: {e}", path.display()),
            texts::data_folder_unreadable(),
        )),
    }
}
