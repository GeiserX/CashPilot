//! Platform-neutral Secure VM contracts and instance identity.
//! Go's 2.3 install is the default [`VmInstanceId`]. Every path, host name,
//! service label, state record, and keychain account is derived from the id.
#![deny(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::{
    fmt, fs,
    path::{Path, PathBuf},
};

pub const DEFAULT_INSTANCE: &str = "default";

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct VmInstanceId(String);

impl VmInstanceId {
    pub fn default_instance() -> Self {
        Self(DEFAULT_INSTANCE.to_owned())
    }
    pub fn new(value: impl Into<String>) -> Result<Self, InstanceIdError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 32
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || !value.as_bytes()[0].is_ascii_alphanumeric()
        {
            return Err(InstanceIdError(value));
        }
        Ok(Self(value))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// Stable host-object slug. IDs are ASCII, 1-32 bytes, start with an
    /// alphanumeric, and may continue with alphanumerics, `-`, or `_`.
    pub fn slug(&self) -> &str {
        &self.0
    }
    pub fn is_default(&self) -> bool {
        self.0 == DEFAULT_INSTANCE
    }
}
impl Default for VmInstanceId {
    fn default() -> Self {
        Self::default_instance()
    }
}
impl fmt::Display for VmInstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstanceIdError(pub String);
impl fmt::Display for InstanceIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid Secure VM instance id {:?}", self.0)
    }
}
impl std::error::Error for InstanceIdError {}

/// Common files owned by one VM instance. Platform crates extend this with
/// their host-object names while retaining this identity key.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InstancePaths {
    pub instance: VmInstanceId,
    pub root: PathBuf,
    pub state: PathBuf,
    pub request: PathBuf,
    pub owner: PathBuf,
    pub install: PathBuf,
    pub desired: PathBuf,
    pub status: PathBuf,
    pub proof: PathBuf,
    pub guard_log: PathBuf,
}
impl InstancePaths {
    pub fn under(instance: VmInstanceId, root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let state = root.join("state");
        Self {
            instance,
            root: root.clone(),
            state: state.clone(),
            request: root.join("request"),
            owner: root.join("owner"),
            install: state.join("install.json"),
            desired: state.join("desired.json"),
            status: state.join("status.json"),
            proof: state.join("proof.json"),
            guard_log: state.join("guard.log"),
        }
    }
    pub fn state_path(&self, name: &str) -> PathBuf {
        self.state.join(name)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecureVmStatus {
    pub instance_id: VmInstanceId,
    pub platform: String,
    pub available: bool,
    pub unavailable: String,
    pub installed: bool,
    pub update_needed: bool,
    pub unfinished: bool,
    pub leftovers: bool,
    pub network: String,
    pub fence: String,
    pub reason: String,
    pub busy: String,
    pub fraction: f64,
    pub last_error: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovalReport {
    pub removed: Vec<String>,
    pub kept: Vec<String>,
    pub left: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RoleError {
    Usage(String),
    Unsupported(String),
    Permission(String),
    Failed(String),
}
impl fmt::Display for RoleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(s) | Self::Unsupported(s) | Self::Permission(s) | Self::Failed(s) => {
                f.write_str(s)
            }
        }
    }
}
impl std::error::Error for RoleError {}

/// A small result suitable for CLI dispatch. `exit_code` follows Go roles.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoleResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}
impl RoleResult {
    pub fn ok() -> Self {
        Self {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        }
    }
    pub fn usage(msg: impl Into<String>) -> Self {
        Self {
            exit_code: 2,
            stdout: String::new(),
            stderr: msg.into(),
        }
    }
}

pub const KEYCHAIN_SERVICE: &str = "CashPilot Desktop";
pub const SECUREVM_PASSWORD_ACCOUNT: &str = "securevm-guest-passwords";
pub fn keychain_account(instance: &VmInstanceId) -> String {
    if instance.is_default() {
        SECUREVM_PASSWORD_ACCOUNT.to_owned()
    } else {
        format!("{SECUREVM_PASSWORD_ACCOUNT}:{}", instance.as_str())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SecureVmPasswords {
    pub admin: String,
    pub earner: String,
}
impl SecureVmPasswords {
    pub fn encode(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }
    pub fn decode(raw: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(raw)
    }
}

pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(path, bytes).map_err(|e| e.to_string())
}

/// Host-copy cleanup is deliberately scoped to one instance and never deletes
/// a path outside that instance's allowlist.
pub fn sweep_host_copies(
    instance: &VmInstanceId,
    scope: &[PathBuf],
    copies: &[PathBuf],
) -> Vec<PathBuf> {
    let _ = instance;
    copies
        .iter()
        .filter(|p| scope.iter().any(|root| p.starts_with(root)))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_keychain_name_is_go_vector() {
        assert_eq!(
            keychain_account(&VmInstanceId::default()),
            "securevm-guest-passwords"
        );
    }
    #[test]
    fn ids_are_disjoint() {
        let a = VmInstanceId::default();
        let b = VmInstanceId::new("second").unwrap();
        assert_ne!(keychain_account(&a), keychain_account(&b));
    }

    #[test]
    fn host_copy_sweep_is_scoped_to_instance_roots() {
        let id = VmInstanceId::new("second").unwrap();
        let root = PathBuf::from("/tmp/cashpilot/second");
        let kept = PathBuf::from("/tmp/cashpilot/other/copy");
        let removed = sweep_host_copies(
            &id,
            std::slice::from_ref(&root),
            &[root.join("copy"), kept.clone()],
        );
        assert_eq!(removed, vec![root.join("copy")]);
        assert!(!removed.contains(&kept));
    }
}
