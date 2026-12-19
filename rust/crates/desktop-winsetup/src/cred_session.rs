//! CARRIED E: Windows Credential Manager error 1312 (`ERROR_NO_SUCH_LOGON_SESSION`).
//!
//! When the Windows helper (`--daemon`) runs without a signed-in interactive session
//! (for example over SSH), `CredReadW` fails with Win32 error 1312
//! (`ERROR_NO_SUCH_LOGON_SESSION`).
//!
//! Contract (`plan/CARRIED.md:75`, `plan/DESKTOP.md:311`):
//! - 1312 MUST produce [`MasterKeySessionState::NeedsSignedInSession`].
//! - 1312 is NEVER reported as `ExistingKeyUnreadable`.
//! - 1312 NEVER triggers minting or regenerating a new master key (zero writes).
//! - Every OS Credential Manager call sits behind [`CredentialManager`] so tests
//!   run deterministically on macOS, Linux, and Windows.

use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_MASTER_KEY, KEYRING_SERVICE, KeychainError, Secret, windows_target_name,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Win32 `ERROR_NOT_FOUND` (1168): credential target does not exist.
pub const WIN32_ERROR_NOT_FOUND: u32 = 1168;

/// Win32 `ERROR_NO_SUCH_LOGON_SESSION` (1312): no interactive logon session.
pub const WIN32_ERROR_NO_SUCH_LOGON_SESSION: u32 = 1312;

/// Plain-language state message for CARRIED E.
pub const NEEDS_SIGNED_IN_SESSION_MESSAGE: &str = "CashPilot needs a signed-in Windows session to read its Credential Manager key (Windows error 1312: ERROR_NO_SUCH_LOGON_SESSION). Sign in to Windows and try again.";

/// Outcome of reading the Windows master key from Credential Manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MasterKeySessionState {
    /// Existing master key read cleanly.
    Loaded(Secret),
    /// Credential entry does not exist (`ERROR_NOT_FOUND` / 1168).
    Missing,
    /// `ERROR_NO_SUCH_LOGON_SESSION` (1312): no interactive logon session.
    /// Never reported as `ExistingKeyUnreadable`, and never mints a new key.
    NeedsSignedInSession { win32_code: u32, message: String },
    /// Any other Win32 failure (e.g. access denied): refuse, never mint.
    ExistingKeyUnreadable { win32_code: u32, message: String },
    /// Stored bytes were not valid UTF-8.
    InvalidEncoding(String),
}

/// Serializable status projection of [`MasterKeySessionState`] (never carries key bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MasterKeySessionView {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub win32_code: Option<u32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

impl MasterKeySessionState {
    /// Whether this state allows minting a brand-new key when no ciphertext exists.
    /// Strictly `true` ONLY for [`Self::Missing`].
    pub fn may_mint_new_key(&self) -> bool {
        matches!(self, Self::Missing)
    }

    pub fn is_needs_signed_in_session(&self) -> bool {
        matches!(self, Self::NeedsSignedInSession { .. })
    }

    pub fn is_existing_key_unreadable(&self) -> bool {
        matches!(self, Self::ExistingKeyUnreadable { .. })
    }

    /// Safe, redacted UI/preflight projection (never includes secret bytes).
    pub fn view(&self) -> MasterKeySessionView {
        match self {
            Self::Loaded(_) => MasterKeySessionView {
                state: "loaded".to_owned(),
                win32_code: None,
                message: String::new(),
            },
            Self::Missing => MasterKeySessionView {
                state: "missing".to_owned(),
                win32_code: Some(WIN32_ERROR_NOT_FOUND),
                message: String::new(),
            },
            Self::NeedsSignedInSession {
                win32_code,
                message,
            } => MasterKeySessionView {
                state: "needs-signed-in-session".to_owned(),
                win32_code: Some(*win32_code),
                message: message.clone(),
            },
            Self::ExistingKeyUnreadable {
                win32_code,
                message,
            } => MasterKeySessionView {
                state: "existing-key-unreadable".to_owned(),
                win32_code: Some(*win32_code),
                message: message.clone(),
            },
            Self::InvalidEncoding(msg) => MasterKeySessionView {
                state: "invalid-encoding".to_owned(),
                win32_code: None,
                message: msg.clone(),
            },
        }
    }
}

/// Abstraction over Windows Credential Manager (`CredReadW` / `CredWriteW`)
/// so CARRIED E tests run on every OS.
pub trait CredentialManager: Send + Sync {
    fn read_generic(&self, target: &str) -> Result<Vec<u8>, u32>;
    fn write_generic(&self, target: &str, user: &str, blob: &[u8]) -> Result<(), u32>;
}

/// Read the CashPilot master key from Windows Credential Manager, classifying
/// Win32 error 1312 distinctly as [`MasterKeySessionState::NeedsSignedInSession`]
/// and guaranteeing zero writes on any error (including 1312).
pub fn read_master_key_state(creds: &dyn CredentialManager) -> MasterKeySessionState {
    let target = windows_target_name(KEYRING_SERVICE, ACCOUNT_MASTER_KEY);
    match creds.read_generic(&target) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(s) => MasterKeySessionState::Loaded(Secret::new(s)),
            Err(e) => MasterKeySessionState::InvalidEncoding(e.to_string()),
        },
        Err(WIN32_ERROR_NOT_FOUND) => MasterKeySessionState::Missing,
        Err(WIN32_ERROR_NO_SUCH_LOGON_SESSION) => MasterKeySessionState::NeedsSignedInSession {
            win32_code: WIN32_ERROR_NO_SUCH_LOGON_SESSION,
            message: NEEDS_SIGNED_IN_SESSION_MESSAGE.to_owned(),
        },
        Err(code) => MasterKeySessionState::ExistingKeyUnreadable {
            win32_code: code,
            message: format!("Windows Credential Manager returned error {code}"),
        },
    }
}

/// Load or mint the master key safely:
/// - `Loaded`: returns the existing key with zero writes.
/// - `Missing` + `!has_ciphertext`: mints via `mint_key()`, writes to Credential Manager, returns it.
/// - `Missing` + `has_ciphertext`: refuses (no-mint rule), returns `ExistingKeyUnreadable`.
/// - `NeedsSignedInSession` (1312): refuses, NEVER calls `mint_key()`, NEVER writes, NEVER
///   reports `ExistingKeyUnreadable`.
/// - `ExistingKeyUnreadable` / `InvalidEncoding`: refuses, NEVER calls `mint_key()`, NEVER writes.
pub fn load_or_mint_master_key<F>(
    creds: &dyn CredentialManager,
    has_ciphertext: bool,
    mint_key: F,
) -> MasterKeySessionState
where
    F: FnOnce() -> Secret,
{
    let state = read_master_key_state(creds);
    match state {
        MasterKeySessionState::Missing => {
            if has_ciphertext {
                return MasterKeySessionState::ExistingKeyUnreadable {
                    win32_code: WIN32_ERROR_NOT_FOUND,
                    message: "encrypted credentials exist, but the master key is missing from Credential Manager".to_owned(),
                };
            }
            let new_key = mint_key();
            let target = windows_target_name(KEYRING_SERVICE, ACCOUNT_MASTER_KEY);
            match creds.write_generic(&target, ACCOUNT_MASTER_KEY, new_key.expose().as_bytes()) {
                Ok(()) => MasterKeySessionState::Loaded(new_key),
                Err(WIN32_ERROR_NO_SUCH_LOGON_SESSION) => {
                    MasterKeySessionState::NeedsSignedInSession {
                        win32_code: WIN32_ERROR_NO_SUCH_LOGON_SESSION,
                        message: NEEDS_SIGNED_IN_SESSION_MESSAGE.to_owned(),
                    }
                }
                Err(code) => MasterKeySessionState::ExistingKeyUnreadable {
                    win32_code: code,
                    message: format!("Windows Credential Manager write returned error {code}"),
                },
            }
        }
        other => other,
    }
}

/// Classify a `cashpilot_desktop_runtime::keychain::KeychainError` so callers
/// going through the shared keychain backend also distinguish 1312 from
/// `ExistingKeyUnreadable`.
pub fn classify_desktop_keychain_error(err: &KeychainError) -> MasterKeySessionState {
    match err {
        KeychainError::NotFound => MasterKeySessionState::Missing,
        KeychainError::InvalidEncoding(msg) => MasterKeySessionState::InvalidEncoding(msg.clone()),
        KeychainError::LockedOrDenied(msg) | KeychainError::Unavailable(msg) => {
            if msg.contains("ERROR_NO_SUCH_LOGON_SESSION") || msg.contains("1312") {
                MasterKeySessionState::NeedsSignedInSession {
                    win32_code: WIN32_ERROR_NO_SUCH_LOGON_SESSION,
                    message: NEEDS_SIGNED_IN_SESSION_MESSAGE.to_owned(),
                }
            } else {
                MasterKeySessionState::ExistingKeyUnreadable {
                    win32_code: 0,
                    message: msg.clone(),
                }
            }
        }
    }
}

/// In-memory fake [`CredentialManager`] for cross-OS tests.
#[derive(Debug, Default)]
pub struct FakeCredentialManager {
    inner: Mutex<FakeCredState>,
}

#[derive(Debug, Default)]
struct FakeCredState {
    entries: BTreeMap<String, Vec<u8>>,
    forced_read_error: Option<u32>,
    forced_write_error: Option<u32>,
    read_calls: usize,
    write_calls: usize,
}

impl FakeCredentialManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_read_error(code: u32) -> Self {
        let m = Self::new();
        m.inner.lock().unwrap().forced_read_error = Some(code);
        m
    }

    pub fn insert(&self, target: &str, blob: Vec<u8>) {
        self.inner
            .lock()
            .unwrap()
            .entries
            .insert(target.to_owned(), blob);
    }

    pub fn set_write_error(&self, code: Option<u32>) {
        self.inner.lock().unwrap().forced_write_error = code;
    }

    pub fn read_calls(&self) -> usize {
        self.inner.lock().unwrap().read_calls
    }

    pub fn write_calls(&self) -> usize {
        self.inner.lock().unwrap().write_calls
    }
}

impl CredentialManager for FakeCredentialManager {
    fn read_generic(&self, target: &str) -> Result<Vec<u8>, u32> {
        let mut st = self.inner.lock().unwrap();
        st.read_calls += 1;
        if let Some(code) = st.forced_read_error {
            return Err(code);
        }
        st.entries.get(target).cloned().ok_or(WIN32_ERROR_NOT_FOUND)
    }

    fn write_generic(&self, target: &str, _user: &str, blob: &[u8]) -> Result<(), u32> {
        let mut st = self.inner.lock().unwrap();
        st.write_calls += 1;
        if let Some(code) = st.forced_write_error {
            return Err(code);
        }
        st.entries.insert(target.to_owned(), blob.to_vec());
        Ok(())
    }
}

/// Real Windows Credential Manager (`CredReadW` / `CredWriteW`).
#[cfg(windows)]
#[allow(unsafe_code)]
#[derive(Debug, Default)]
pub struct Win32CredentialManager;

#[cfg(windows)]
#[allow(unsafe_code)]
impl CredentialManager for Win32CredentialManager {
    fn read_generic(&self, target: &str) -> Result<Vec<u8>, u32> {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::ptr;
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::Security::Credentials::{
            CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
        };

        let wide: Vec<u16> = OsStr::new(target).encode_wide().chain(Some(0)).collect();
        let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
        let ok = unsafe { CredReadW(wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok == 0 {
            return Err(unsafe { GetLastError() });
        }
        let bytes = unsafe {
            let cred = &*cred_ptr;
            if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
                    .to_vec()
            }
        };
        unsafe { CredFree(cred_ptr as *const _) };
        Ok(bytes)
    }

    fn write_generic(&self, target: &str, user: &str, blob: &[u8]) -> Result<(), u32> {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::ptr;
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::Security::Credentials::{
            CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
        };

        let mut wide_target: Vec<u16> = OsStr::new(target).encode_wide().chain(Some(0)).collect();
        let mut wide_user: Vec<u16> = OsStr::new(user).encode_wide().chain(Some(0)).collect();
        let mut buf = blob.to_vec();
        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: wide_target.as_mut_ptr(),
            Comment: ptr::null_mut(),
            LastWritten: unsafe { std::mem::zeroed() },
            CredentialBlobSize: buf.len() as u32,
            CredentialBlob: buf.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: ptr::null_mut(),
            TargetAlias: ptr::null_mut(),
            UserName: wide_user.as_mut_ptr(),
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            Err(unsafe { GetLastError() })
        } else {
            Ok(())
        }
    }
}
