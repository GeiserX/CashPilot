//! Sync OS keychain engine trait, `NoLogonSession` error (CARRIED E), adapter to
//! `cashpilot-desktop-runtime`, and feature-gated in-memory fake.

use cashpilot_desktop_runtime::keychain::{
    KeychainBackend, KeychainError as RuntimeKeychainError, Secret,
};
use std::fmt;
use std::path::{Path, PathBuf};

/// Keychain error distinguishing Windows error 1312 (`NoLogonSession`, CARRIED E)
/// from locked/denied and unavailable errors.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeychainError {
    NotFound,
    NoLogonSession(String),
    LockedOrDenied(String),
    Unavailable(String),
    InvalidEncoding(String),
}

impl fmt::Display for KeychainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("keychain entry not found"),
            Self::NoLogonSession(msg) => {
                write!(
                    f,
                    "keychain requires a signed-in session (error 1312): {msg}"
                )
            }
            Self::LockedOrDenied(msg) => write!(f, "keychain locked or access denied: {msg}"),
            Self::Unavailable(msg) => write!(f, "keychain unavailable: {msg}"),
            Self::InvalidEncoding(msg) => write!(f, "keychain entry has invalid encoding: {msg}"),
        }
    }
}

impl std::error::Error for KeychainError {}

impl From<RuntimeKeychainError> for KeychainError {
    fn from(err: RuntimeKeychainError) -> Self {
        match err {
            RuntimeKeychainError::NotFound => Self::NotFound,
            RuntimeKeychainError::LockedOrDenied(msg)
                if msg.contains("1312") || msg.contains("NO_SUCH_LOGON_SESSION") =>
            {
                Self::NoLogonSession(msg)
            }
            RuntimeKeychainError::LockedOrDenied(msg) => Self::LockedOrDenied(msg),
            RuntimeKeychainError::Unavailable(msg) => Self::Unavailable(msg),
            RuntimeKeychainError::InvalidEncoding(msg) => Self::InvalidEncoding(msg),
        }
    }
}

impl From<KeychainError> for RuntimeKeychainError {
    fn from(err: KeychainError) -> Self {
        match err {
            KeychainError::NotFound => Self::NotFound,
            KeychainError::NoLogonSession(msg) | KeychainError::LockedOrDenied(msg) => {
                Self::LockedOrDenied(msg)
            }
            KeychainError::Unavailable(msg) => Self::Unavailable(msg),
            KeychainError::InvalidEncoding(msg) => Self::InvalidEncoding(msg),
        }
    }
}

/// Sync, thread-safe engine trait for OS keychain access.
pub trait Keychain: Send + Sync {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError>;
    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError>;
    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError>;
    /// Whether non-`NotFound` errors must refuse key regeneration (macOS/Windows).
    fn is_always_present(&self) -> bool;
    /// Path of the lock file that serializes changes to this keychain's entries across
    /// processes. The OS keychain is shared by every data folder of one OS account, so
    /// its lock is [`account_keychain_lock_path`]. `Ok(None)` means the keychain is
    /// private to this process (an in-memory fake). `Err` means the lock cannot be
    /// located; shared entries are then never changed.
    fn account_lock_path(&self) -> Result<Option<PathBuf>, String>;
}

/// The account-wide keychain lock file of the OS user running this process.
///
/// It depends only on the OS user's home folder, never on the data folder, the
/// `--data-dir` flag, `CASHPILOT_DESKTOP_DATA_DIR`, `XDG_DATA_HOME` or `APPDATA`, so
/// every data folder of one OS account finds the same file.
pub fn account_keychain_lock_path() -> Result<PathBuf, String> {
    let home = std::env::home_dir()
        .filter(|h| !h.as_os_str().is_empty())
        .ok_or_else(|| "cannot find the home folder of this OS user".to_owned())?;
    Ok(account_keychain_lock_path_in(&home))
}

/// [`account_keychain_lock_path`] for the home folder `home`.
pub fn account_keychain_lock_path_in(home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        home.join("Library")
            .join("Application Support")
            .join("com.cashpilot.desktop.keychain.lock")
    }
    #[cfg(target_os = "windows")]
    {
        home.join("AppData")
            .join("Local")
            .join("CashPilot Desktop")
            .join("keychain.lock")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        home.join(".config")
            .join("cashpilot-desktop")
            .join("keychain.lock")
    }
}

/// Bridges any `&dyn Keychain` into `cashpilot_desktop_runtime::keychain::KeychainBackend`.
pub struct KeychainBackendAdapter<'a>(pub &'a dyn Keychain);

impl KeychainBackend for KeychainBackendAdapter<'_> {
    fn get(&self, service: &str, account: &str) -> Result<Secret, RuntimeKeychainError> {
        self.0.get(service, account).map_err(Into::into)
    }

    fn set(
        &self,
        service: &str,
        account: &str,
        value: &Secret,
    ) -> Result<(), RuntimeKeychainError> {
        self.0.set(service, account, value).map_err(Into::into)
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), RuntimeKeychainError> {
        self.0.delete(service, account).map_err(Into::into)
    }

    fn is_always_present(&self) -> bool {
        self.0.is_always_present()
    }
}

/// Adapter exposing `cashpilot_desktop_runtime::keychain::OsKeychain` as [`Keychain`].
///
/// When called from inside a Tokio runtime (for example, an async Tauri command),
/// each blocking OS keychain call is offloaded onto a plain OS thread so Linux
/// Secret Service's internal `block_on` never panics with nested-runtime errors.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsKeychainEngine;

fn run_off_tokio<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, KeychainError> + Send + 'static,
) -> Result<T, KeychainError> {
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(f)
            .join()
            .map_err(|_| KeychainError::Unavailable("keychain worker thread panicked".to_owned()))?
    } else {
        f()
    }
}

impl Keychain for OsKeychainEngine {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        let svc = service.to_owned();
        let acct = account.to_owned();
        run_off_tokio(move || {
            cashpilot_desktop_runtime::keychain::OsKeychain
                .get(&svc, &acct)
                .map_err(Into::into)
        })
    }

    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        let svc = service.to_owned();
        let acct = account.to_owned();
        let secret = Secret::new(value.expose().to_owned());
        run_off_tokio(move || {
            cashpilot_desktop_runtime::keychain::OsKeychain
                .set(&svc, &acct, &secret)
                .map_err(Into::into)
        })
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        let svc = service.to_owned();
        let acct = account.to_owned();
        run_off_tokio(move || {
            cashpilot_desktop_runtime::keychain::OsKeychain
                .delete(&svc, &acct)
                .map_err(Into::into)
        })
    }

    fn is_always_present(&self) -> bool {
        cashpilot_desktop_runtime::keychain::OsKeychain.is_always_present()
    }

    fn account_lock_path(&self) -> Result<Option<PathBuf>, String> {
        account_keychain_lock_path().map(Some)
    }
}

#[cfg(any(test, feature = "fakes"))]
mod fake {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeKeychainState {
        entries: BTreeMap<(String, String), String>,
        always_present: bool,
        get_error: Option<KeychainError>,
        set_error: Option<KeychainError>,
        account_lock: Option<PathBuf>,
    }

    /// In-memory fake implementation of [`Keychain`].
    pub struct FakeKeychain {
        inner: Mutex<FakeKeychainState>,
    }

    impl Default for FakeKeychain {
        fn default() -> Self {
            Self::new(true)
        }
    }

    impl FakeKeychain {
        pub fn new(always_present: bool) -> Self {
            Self {
                inner: Mutex::new(FakeKeychainState {
                    always_present,
                    ..FakeKeychainState::default()
                }),
            }
        }

        pub fn set_get_error(&self, err: Option<KeychainError>) {
            self.inner.lock().unwrap().get_error = err;
        }

        pub fn set_set_error(&self, err: Option<KeychainError>) {
            self.inner.lock().unwrap().set_error = err;
        }

        /// Share an account-wide lock file, as the OS keychain does. Without one the
        /// fake is private to the process and no account lock is taken.
        pub fn set_account_lock_path(&self, path: Option<PathBuf>) {
            self.inner.lock().unwrap().account_lock = path;
        }

        pub fn len(&self) -> usize {
            self.inner.lock().unwrap().entries.len()
        }

        pub fn is_empty(&self) -> bool {
            self.len() == 0
        }
    }

    impl Keychain for FakeKeychain {
        fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
            let st = self.inner.lock().unwrap();
            if let Some(ref err) = st.get_error {
                return Err(err.clone());
            }
            st.entries
                .get(&(service.to_owned(), account.to_owned()))
                .cloned()
                .map(Secret::new)
                .ok_or(KeychainError::NotFound)
        }

        fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
            let mut st = self.inner.lock().unwrap();
            if let Some(ref err) = st.set_error {
                return Err(err.clone());
            }
            st.entries.insert(
                (service.to_owned(), account.to_owned()),
                value.expose().to_owned(),
            );
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            let mut st = self.inner.lock().unwrap();
            st.entries.remove(&(service.to_owned(), account.to_owned()));
            Ok(())
        }

        fn is_always_present(&self) -> bool {
            self.inner.lock().unwrap().always_present
        }

        fn account_lock_path(&self) -> Result<Option<PathBuf>, String> {
            Ok(self.inner.lock().unwrap().account_lock.clone())
        }
    }
}

#[cfg(any(test, feature = "fakes"))]
pub use fake::FakeKeychain;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn run_off_tokio_allows_nested_runtime_block_on() {
        let out = run_off_tokio(|| {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| KeychainError::Unavailable(e.to_string()))?;
            Ok(rt.block_on(async { 7usize }))
        });
        assert_eq!(out, Ok(7));
    }
}
