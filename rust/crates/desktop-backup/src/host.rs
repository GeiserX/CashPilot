//! What the backup bindings need from the rest of Desktop, as traits, so each binding
//! runs against B19a's `DesktopApp` in the app and against a small fake in tests.
//!
//! - [`AppContext`]: the app's readiness gate, locale, clock, host name, store and
//!   decrypted credentials. `DesktopApp` implements it below.
//! - [`BackupServices`]: the Go `services.Manager` calls these bindings make (critical
//!   volumes, state fingerprint, read the state, restore checks). B19b's container
//!   engine supplies the Docker-backed one; until then nothing implements it in the app.
//! - [`Dialogs`]: the native save and open dialogs (Go `askWhereToSave`, `askWhichFile`).

use std::collections::BTreeMap;

use rusqlite::{Connection, Transaction};

use crate::status::Volume;

/// The readiness gate, locale, clock and store a binding runs against.
pub trait AppContext {
    /// Go `a.ready()`: `Err` while the app is still starting or failed to start.
    fn ready(&self) -> Result<(), String>;
    /// The locale every message is written in (`"en"` when none is set).
    fn locale(&self) -> String;
    /// Seconds since 1970, UTC.
    fn now(&self) -> i64;
    /// Go `runtime.DeviceHostname()`.
    fn hostname(&self) -> String;
    /// Read the Desktop database. A change goes through [`Self::write`].
    fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> T) -> Result<T, String>;
    /// Change the Desktop database in one transaction of the store's writer. `op` can run
    /// more than once when another writer is busy, so it only touches the database.
    fn write<T>(
        &self,
        op: impl FnMut(&Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, String>;
    /// `slug`'s saved credentials, decrypted (Go `store.GetCredentials`).
    fn credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, String>;
    /// Run a step that changes something and that no command around it counts: closing the app
    /// waits for it, and an app that closes does not begin it.
    fn change<T>(&self, step: impl FnOnce() -> T) -> Result<T, String>;
    /// Go `a.emitError(scope, err)`: an `app:error` event for the window.
    fn emit_error(&self, scope: &str, err: &str);
    /// Run `f` with the shared explicit-save map locked, so no other credential save lands
    /// between its reads and its writes. `f` saves only through writes that do not take
    /// this lock themselves (`ImportHost::save_credentials`).
    fn with_explicit_credential_saves_lock<R>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, u64>) -> Result<R, String>,
    ) -> Result<R, String>;
}

/// What `services.ReadState` returns: Docker's archive of every critical mount, the
/// mount targets, and the fingerprint of the container the archive was copied from
/// ("" when unknown).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StateRead {
    pub payload: Vec<u8>,
    pub targets: Vec<String>,
    pub fingerprint: String,
}

/// A restore that is running or did not finish (Go `store.RestoreHold`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreHold {
    pub slug: String,
    /// Volume name -> label value.
    pub volumes: BTreeMap<String, String>,
    /// Seconds since 1970.
    pub started_at: i64,
}

/// The Go `services.Manager` calls the backup bindings make.
pub trait BackupServices {
    /// The catalog's display name for `slug`, or `slug` (Go `a.serviceName`).
    fn service_name(&self, slug: &str) -> String;
    /// The mounts the catalog marks irreplaceable (Go `CriticalVolumes`).
    fn critical_volumes(&self, slug: &str) -> Vec<Volume>;
    /// Where the state lives now, "" when unknown (Go `StateFingerprint`).
    fn state_fingerprint(&self, slug: &str) -> Result<String, String>;
    /// Docker's archive of every critical mount (Go `ReadState`).
    fn read_state(&self, slug: &str) -> Result<StateRead, String>;
    /// Mount target -> volume name a restore would create (Go `RestoreVolumes`).
    fn restore_volumes(&self, slug: &str) -> Result<BTreeMap<String, String>, String>;
    /// Why `slug` cannot be restored here now, or "" (Go `RestoreRefusal`).
    fn restore_refusal(
        &self,
        slug: &str,
        credentials: &BTreeMap<String, String>,
    ) -> Result<String, String>;
    /// Restores running or unfinished (Go `UnfinishedRestores`).
    fn unfinished_restores(&self) -> Result<Vec<RestoreHold>, String>;
    /// Delete what an unfinished restore of `slug` left (Go `DiscardRestore`).
    fn discard_restore(&self, slug: &str) -> Result<(), String>;
}

/// One file-type filter of a dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFilter {
    pub display_name: String,
    pub pattern: String,
}

/// A save dialog (Go `wailsruntime.SaveDialogOptions`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveDialog {
    pub title: String,
    pub default_filename: String,
    pub can_create_directories: bool,
    pub filters: Vec<FileFilter>,
}

/// An open dialog (Go `wailsruntime.OpenDialogOptions`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenDialog {
    pub title: String,
    pub filters: Vec<FileFilter>,
}

/// The native dialogs. Each returns the chosen path, or "" when dismissed.
pub trait Dialogs {
    fn save(&self, opts: &SaveDialog) -> Result<String, String>;
    fn open(&self, opts: &OpenDialog) -> Result<String, String>;
}

impl AppContext for cashpilot_desktop_app::DesktopApp {
    fn ready(&self) -> Result<(), String> {
        cashpilot_desktop_app::DesktopApp::ready(self)
    }

    fn locale(&self) -> String {
        self.active_locale().unwrap_or_else(|| "en".to_owned())
    }

    fn now(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    fn hostname(&self) -> String {
        cashpilot_desktop_app::device_hostname()
    }

    fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> T) -> Result<T, String> {
        self.with_store(|store| f(store.connection()))
    }

    fn write<T>(
        &self,
        mut op: impl FnMut(&Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, String> {
        self.with_store_mut(|store| store.write(|tx| op(tx).map_err(Into::into)))?
            .map_err(|e| e.to_string())
    }

    fn credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, String> {
        self.with_store_and_key(|store, key| {
            cashpilot_desktop_app::get_credentials(store, key, slug).map_err(|e| e.to_string())
        })?
    }

    fn change<T>(&self, step: impl FnOnce() -> T) -> Result<T, String> {
        let _work = self.running().begin()?;
        Ok(step())
    }

    fn emit_error(&self, scope: &str, err: &str) {
        cashpilot_desktop_app::DesktopApp::emit_error(self, scope, err);
    }

    fn with_explicit_credential_saves_lock<R>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, u64>) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut guard = self.lock_explicit_credential_saves()?;
        f(&mut guard)
    }
}
