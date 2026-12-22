//! CARRIED E: Windows Credential Manager error 1312 (`ERROR_NO_SUCH_LOGON_SESSION`).
//!
//! Production master-key resolution runs through
//! `cashpilot_desktop_runtime::keychain::resolve_master_key`, where error 1312
//! produces [`MasterKeyError::NeedsSignedInSession`] — never
//! `RefusedNoMint` / `KeychainLocked` ("existing key unreadable") and never
//! minting or regenerating a new key (`plan/CARRIED.md:75`, `plan/DESKTOP.md:311`).

use cashpilot_desktop_runtime::keychain::{
    KeychainBackend, MasterKeyError, ResolvedMasterKey, resolve_master_key,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Win32 `ERROR_NOT_FOUND` (1168): credential target does not exist.
pub const WIN32_ERROR_NOT_FOUND: u32 = 1168;

/// Win32 `ERROR_NO_SUCH_LOGON_SESSION` (1312): no interactive logon session.
pub const WIN32_ERROR_NO_SUCH_LOGON_SESSION: u32 = 1312;

/// Serializable status projection of master-key resolution (never carries key bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MasterKeySessionView {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub win32_code: Option<u32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

impl MasterKeySessionView {
    /// Project a `desktop-runtime` [`MasterKeyError`] onto a UI/preflight state.
    pub fn from_master_key_error(err: &MasterKeyError) -> Self {
        match err {
            MasterKeyError::NeedsSignedInSession(_) => Self {
                state: "needs-signed-in-session".to_owned(),
                win32_code: Some(WIN32_ERROR_NO_SUCH_LOGON_SESSION),
                message: err.to_string(),
            },
            MasterKeyError::RefusedNoMint { .. } | MasterKeyError::KeychainLocked(_) => Self {
                state: "existing-key-unreadable".to_owned(),
                win32_code: None,
                message: err.to_string(),
            },
            MasterKeyError::MalformedKey(_) => Self {
                state: "invalid-encoding".to_owned(),
                win32_code: None,
                message: err.to_string(),
            },
            MasterKeyError::PersistenceFailed(_) => Self {
                state: "persistence-failed".to_owned(),
                win32_code: None,
                message: err.to_string(),
            },
        }
    }

    /// Project the production [`resolve_master_key`] result onto a redacted view.
    pub fn from_resolution(res: &Result<ResolvedMasterKey, MasterKeyError>) -> Self {
        match res {
            Ok(_) => Self {
                state: "loaded".to_owned(),
                win32_code: None,
                message: String::new(),
            },
            Err(err) => Self::from_master_key_error(err),
        }
    }
}

/// Resolve the Desktop master key through the production `desktop-runtime` path.
pub fn resolve_master_key_for_session(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    has_ciphertext: bool,
    allow_mint: bool,
) -> Result<ResolvedMasterKey, MasterKeyError> {
    resolve_master_key(backend, app_dir, has_ciphertext, allow_mint)
}
