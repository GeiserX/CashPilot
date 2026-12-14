//! OS keychain engine trait, adapter to `cashpilot-desktop-runtime`, and in-memory fake.
//!
//! Used by B19a (master key + fleet key), B19d (credentials), B19e (pairing slots),
//! and B19f (Secure VM guest passwords).

use cashpilot_desktop_runtime::keychain::{KeychainBackend, KeychainError, Secret};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Thread-safe engine trait for OS keychain access.
pub trait Keychain: Send + Sync {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError>;
    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError>;
    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError>;
    /// Whether non-`NotFound` errors must refuse key regeneration (macOS/Windows).
    fn is_always_present(&self) -> bool;
}

/// Bridges any `&dyn Keychain` into `cashpilot_desktop_runtime::keychain::KeychainBackend`.
pub struct KeychainBackendAdapter<'a>(pub &'a dyn Keychain);

impl KeychainBackend for KeychainBackendAdapter<'_> {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        self.0.get(service, account)
    }

    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        self.0.set(service, account, value)
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        self.0.delete(service, account)
    }

    fn is_always_present(&self) -> bool {
        self.0.is_always_present()
    }
}

/// Adapter exposing `cashpilot_desktop_runtime::keychain::OsKeychain` as [`Keychain`].
#[derive(Debug, Default, Clone, Copy)]
pub struct OsKeychainEngine;

impl Keychain for OsKeychainEngine {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        cashpilot_desktop_runtime::keychain::OsKeychain.get(service, account)
    }

    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        cashpilot_desktop_runtime::keychain::OsKeychain.set(service, account, value)
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        cashpilot_desktop_runtime::keychain::OsKeychain.delete(service, account)
    }

    fn is_always_present(&self) -> bool {
        cashpilot_desktop_runtime::keychain::OsKeychain.is_always_present()
    }
}

#[derive(Default)]
struct FakeKeychainState {
    entries: BTreeMap<(String, String), String>,
    always_present: bool,
    get_error: Option<KeychainError>,
    set_error: Option<KeychainError>,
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
}
