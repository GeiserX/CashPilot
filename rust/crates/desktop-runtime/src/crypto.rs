//! Go-compatible AES-256-GCM encryption for Desktop credentials and
//! encrypted `native/state.json` environment values (§4 row 8).
//!
//! Wire format matches Go `internal/store/store.go:1556-1576`:
//! `base64.StdEncoding(12-byte random nonce || AES-256-GCM ciphertext || 16-byte tag)`
//! with empty AAD.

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
        self.encrypt_with_nonce(plaintext, nonce)
    }

    /// Deterministic encryption with an explicit 12-byte nonce (for tests / vectors).
    pub fn encrypt_with_nonce(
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

/// One entry in `<appDir>/native/state.json`.
/// In 2.x, `env` was stored in plaintext (`BTreeMap<String, String>`).
/// In 3.0 (§4 row 8), `env` is encrypted with the master key into `envEnc`
/// and `env` is cleared on write.
#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct NativeProcessState {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_enc: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl fmt::Debug for NativeProcessState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeProcessState")
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field("has_env_enc", &self.env_enc.is_some())
            .finish()
    }
}

/// Migrate `<appDir>/native/state.json` from plaintext `env` to `envEnc`
/// encrypted with `master_key`. Idempotent: returns `Ok(false)` when no
/// plaintext `env` remains or the file does not exist.
pub fn encrypt_native_state_file(app_dir: &Path, master_key: &MasterKey) -> Result<bool, String> {
    let path = app_dir.join("native").join("state.json");
    if !path.exists() {
        return Ok(false);
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("failed to read native/state.json: {e}"))?;
    let mut entries: BTreeMap<String, NativeProcessState> = serde_json::from_str(&raw)
        .map_err(|e| format!("failed to parse native/state.json: {e}"))?;

    let mut changed = false;
    for state in entries.values_mut() {
        if !state.env.is_empty() {
            let env_json = serde_json::to_vec(&state.env)
                .map_err(|e| format!("failed to serialize native env: {e}"))?;
            let enc = master_key
                .encrypt(&env_json)
                .map_err(|e| format!("failed to encrypt native env: {e}"))?;
            state.env_enc = Some(enc);
            state.env.clear();
            changed = true;
        }
    }

    if !changed {
        return Ok(false);
    }

    let serialized = serde_json::to_string_pretty(&entries)
        .map_err(|e| format!("failed to serialize native/state.json: {e}"))?;
    write_private_atomic(&path, serialized.as_bytes())
        .map_err(|e| format!("failed to write native/state.json: {e}"))?;
    Ok(true)
}

/// Read the decrypted environment map for one `NativeProcessState`.
pub fn decrypt_native_env(
    state: &NativeProcessState,
    master_key: &MasterKey,
) -> Result<BTreeMap<String, String>, String> {
    if let Some(ref enc) = state.env_enc {
        let plain = master_key
            .decrypt(enc)
            .map_err(|e| format!("failed to decrypt native env: {e}"))?;
        let env: BTreeMap<String, String> = serde_json::from_slice(&plain)
            .map_err(|e| format!("failed to parse decrypted native env: {e}"))?;
        return Ok(env);
    }
    Ok(state.env.clone())
}

pub(crate) fn write_private_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, data)?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}
