//! Go-compatible AES-256-GCM encryption for Desktop credentials and
//! Go-compatible `native/state.json` parser (`{"entries": {slug: {...}}}`).
//!
//! Wire format matches Go `internal/store/store.go:1556-1576`:
//! `base64.StdEncoding(12-byte random nonce || AES-256-GCM ciphertext || 16-byte tag)`
//! with empty AAD.
//!
//! HOLD (M2): Desktop 2.3 has no `envEnc` field in `native/state.json`, so
//! encrypting `env` on upgrade awaits the lead's rollback decision. Until then,
//! we parse and preserve Go's real `{"entries": {slug: {..., "env": ["K=V"]}}}`
//! shape, and detect any `envEnc` for the no-mint rule without writing `envEnc`.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

pub const MASTER_KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;

/// Single authoritative table of every SQLite column that holds AES-256-GCM
/// ciphertext in Desktop 2.3.0 / 3.0. Both the encrypt/decrypt helpers and the
/// no-mint ciphertext detector derive from this table (C2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncryptedColumn {
    CredentialsValue,
    FleetDevicesApiKeyEnc,
    ProxiesValue,
    CustomServicesValue,
}

impl EncryptedColumn {
    pub const fn table(self) -> &'static str {
        match self {
            Self::CredentialsValue => "credentials",
            Self::FleetDevicesApiKeyEnc => "fleet_devices",
            Self::ProxiesValue => "proxies",
            Self::CustomServicesValue => "custom_services",
        }
    }

    pub const fn column(self) -> &'static str {
        match self {
            Self::CredentialsValue => "value",
            Self::FleetDevicesApiKeyEnc => "api_key_enc",
            Self::ProxiesValue => "value",
            Self::CustomServicesValue => "value",
        }
    }
}

/// Every encrypted SQLite column in Go Desktop 2.3.0 (`internal/store/`).
pub const ENCRYPTED_COLUMNS: &[EncryptedColumn] = &[
    EncryptedColumn::CredentialsValue,
    EncryptedColumn::FleetDevicesApiKeyEnc,
    EncryptedColumn::ProxiesValue,
    EncryptedColumn::CustomServicesValue,
];

/// Encrypt a plaintext value destined for one of the authoritative `EncryptedColumn`s.
pub fn encrypt_column_value(
    key: &MasterKey,
    _col: EncryptedColumn,
    plaintext: &[u8],
) -> Result<String, CryptoError> {
    key.encrypt(plaintext)
}

/// Decrypt a ciphertext value read from one of the authoritative `EncryptedColumn`s.
pub fn decrypt_column_value(
    key: &MasterKey,
    _col: EncryptedColumn,
    encoded: &str,
) -> Result<Vec<u8>, CryptoError> {
    key.decrypt(encoded)
}

/// A 32-byte AES-256 master key. Never derives `Debug` and never prints its bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct MasterKey([u8; MASTER_KEY_LEN]);

impl MasterKey {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CryptoError> {
        if bytes.len() != MASTER_KEY_LEN {
            return Err(CryptoError::InvalidKeyLength(bytes.len()));
        }
        let mut key = [0u8; MASTER_KEY_LEN];
        key.copy_from_slice(bytes);
        Ok(Self(key))
    }

    pub fn from_base64(encoded: &str) -> Result<Self, CryptoError> {
        let decoded = STANDARD
            .decode(encoded.trim())
            .map_err(|_| CryptoError::InvalidBase64)?;
        Self::from_bytes(&decoded)
    }

    pub fn generate() -> Result<Self, CryptoError> {
        let mut bytes = [0u8; MASTER_KEY_LEN];
        getrandom::fill(&mut bytes).map_err(|_| CryptoError::RngFailed)?;
        Ok(Self(bytes))
    }

    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0)
    }

    pub fn as_bytes(&self) -> &[u8; MASTER_KEY_LEN] {
        &self.0
    }

    /// Encrypt `plaintext` in the exact Go Desktop `store.encrypt` format.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<String, CryptoError> {
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|_| CryptoError::RngFailed)?;
        self.encrypt_inner(plaintext, nonce)
    }

    /// Deterministic encryption with an explicit 12-byte nonce (test / fault-injection builds only).
    #[cfg(any(test, feature = "fault-injection"))]
    pub fn encrypt_with_nonce(
        &self,
        plaintext: &[u8],
        nonce_bytes: [u8; NONCE_LEN],
    ) -> Result<String, CryptoError> {
        self.encrypt_inner(plaintext, nonce_bytes)
    }

    fn encrypt_inner(
        &self,
        plaintext: &[u8],
        nonce_bytes: [u8; NONCE_LEN],
    ) -> Result<String, CryptoError> {
        let cipher = Aes256Gcm::new_from_slice(&self.0)
            .map_err(|_| CryptoError::InvalidKeyLength(self.0.len()))?;
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(nonce, plaintext)
            .map_err(|_| CryptoError::EncryptFailed)?;
        let mut sealed = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        sealed.extend_from_slice(&nonce_bytes);
        sealed.extend_from_slice(&ciphertext);
        Ok(STANDARD.encode(sealed))
    }

    /// Decrypt a Go Desktop `store.encrypt` payload.
    pub fn decrypt(&self, encoded: &str) -> Result<Vec<u8>, CryptoError> {
        let sealed = STANDARD
            .decode(encoded.trim())
            .map_err(|_| CryptoError::InvalidBase64)?;
        if sealed.len() < NONCE_LEN + 16 {
            return Err(CryptoError::PayloadTooShort);
        }
        let (nonce_bytes, ciphertext) = sealed.split_at(NONCE_LEN);
        let cipher = Aes256Gcm::new_from_slice(&self.0)
            .map_err(|_| CryptoError::InvalidKeyLength(self.0.len()))?;
        let nonce = Nonce::from_slice(nonce_bytes);
        cipher
            .decrypt(nonce, ciphertext)
            .map_err(|_| CryptoError::DecryptFailed)
    }
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MasterKey(<hidden>)")
    }
}

impl fmt::Display for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<hidden>")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    InvalidKeyLength(usize),
    InvalidBase64,
    PayloadTooShort,
    RngFailed,
    EncryptFailed,
    DecryptFailed,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKeyLength(len) => {
                write!(f, "invalid master key length: expected 32 bytes, got {len}")
            }
            Self::InvalidBase64 => f.write_str("invalid base64 encoding"),
            Self::PayloadTooShort => f.write_str("encrypted payload too short"),
            Self::RngFailed => f.write_str("system random number generator failed"),
            Self::EncryptFailed => f.write_str("AES-256-GCM encryption failed"),
            Self::DecryptFailed => {
                f.write_str("AES-256-GCM decryption failed (wrong key or tampered ciphertext)")
            }
        }
    }
}

impl std::error::Error for CryptoError {}

/// Real Go `<appDir>/native/state.json` top-level shape
/// (Go `internal/runtime/native.go:1256-1285`): `{"entries": {slug: {...}}}`.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeRegistry {
    #[serde(default)]
    pub entries: BTreeMap<String, NativeRegistryEntry>,
}

impl fmt::Debug for NativeRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeRegistry")
            .field("entry_slugs", &self.entries.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// One entry in `<appDir>/native/state.json` matching Go `nativeRegistryEntry`.
/// Never derives `Debug` because `env` may contain earner credentials.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeRegistryEntry {
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub pid: i32,
    #[serde(default)]
    pub bin_path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Go stores env as `["KEY=VALUE", ...]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// Optional 3.0 encrypted env blob (read-only until HOLD M2 is decided).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_enc: Option<String>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub archive: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub firewall_block: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub exe_path: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub create_time: i64,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub desired: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

impl fmt::Debug for NativeRegistryEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeRegistryEntry")
            .field("slug", &self.slug)
            .field("pid", &self.pid)
            .field("env_count", &self.env.len())
            .field("has_env_enc", &self.env_enc.is_some())
            .field("desired", &self.desired)
            .finish()
    }
}

/// Load `<appDir>/native/state.json` in Go's real `{"entries": {...}}` format.
pub fn load_native_registry(app_dir: &Path) -> Result<Option<NativeRegistry>, String> {
    let path = app_dir.join("native").join("state.json");
    if !path.exists() {
        return Ok(None);
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("failed to read native/state.json: {e}"))?;
    let reg: NativeRegistry = serde_json::from_str(&raw).map_err(|_| {
        "failed to parse native/state.json: invalid JSON format or field type".to_owned()
    })?;
    Ok(Some(reg))
}

/// Load `<appDir>/native/state.json`, treating missing OR corrupt JSON as an empty
/// registry (matching Go's `NativeProcessProvider.readRegistry()`).
pub fn load_native_registry_or_empty(app_dir: &Path) -> NativeRegistry {
    load_native_registry(app_dir)
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Returns true if `<appDir>/native/state.json` contains any non-empty `envEnc` ciphertext.
/// Uses the strict `load_native_registry` so a corrupt or unreadable `state.json` refuses
/// instead of counting as "no ciphertext" (Addendum #2: "can't tell -> refuse").
pub fn native_state_has_ciphertext(app_dir: &Path) -> Result<bool, String> {
    let Some(reg) = load_native_registry(app_dir)? else {
        return Ok(false);
    };
    Ok(reg.entries.values().any(|entry| {
        entry
            .env_enc
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    }))
}

/// Read the environment list (`["K=V", ...]`) for one `NativeRegistryEntry`,
/// decrypting `envEnc` if present or returning plaintext `env`.
pub fn read_native_entry_env(
    entry: &NativeRegistryEntry,
    master_key: &MasterKey,
) -> Result<Vec<String>, String> {
    if let Some(ref enc) = entry.env_enc
        && !enc.trim().is_empty()
    {
        let plain = master_key
            .decrypt(enc)
            .map_err(|e| format!("failed to decrypt native env: {e}"))?;
        // Never include serde_json's error text, which can echo decrypted secret values.
        let env: Vec<String> = serde_json::from_slice(&plain).map_err(|e| {
            format!(
                "failed to parse decrypted native env (invalid JSON at line {} column {}; details redacted)",
                e.line(),
                e.column()
            )
        })?;
        return Ok(env);
    }
    Ok(entry.env.clone())
}

/// Atomically write a private 0600 file:
/// - uses a unique per-write temp filename (pid + counter) so concurrent writers never collide;
/// - explicitly sets 0600 on Unix;
/// - fsyncs the file and (on Unix) its parent directory;
/// - on Windows, retries `fs::rename` briefly on sharing violations (matching Go `renameReplacing`).
pub(crate) fn write_private_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let tmp = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    if tmp.exists() {
        let _ = fs::remove_file(&tmp);
    }

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)?;
        if let Some(parent) = path.parent()
            && let Ok(dir) = fs::File::open(parent)
        {
            let _ = dir.sync_all();
        }
    }

    #[cfg(not(unix))]
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        let mut last_err = None;
        for attempt in 0..8 {
            match fs::rename(&tmp, path) {
                Ok(()) => {
                    last_err = None;
                    break;
                }
                Err(err) if attempt < 7 => {
                    last_err = Some(err);
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }
        if let Some(err) = last_err {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
    }

    Ok(())
}
