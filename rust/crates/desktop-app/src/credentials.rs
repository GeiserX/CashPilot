//! K06: Go-compatible credential envelope encryption and decryption.
//!
//! Matches CashPilot-Desktop `9aeb83bc` `internal/store/store.go`:
//! - Envelope: `base64.StdEncoding(12-byte nonce || AES-256-GCM ciphertext || 16-byte tag)`
//!   with empty AAD, backed by `cashpilot_desktop_runtime::crypto::MasterKey`.
//! - No whitespace trimming on base64 input (matches Go `base64.StdEncoding.DecodeString`).
//! - Blank `credentials.value` returns `PayloadTooShort` (matches Go `GetCredentials`).
//! - JSON `null` decodes to an empty map (matches Go `json.Unmarshal`).
//! - Ports `save_credentials_keeping` (Go `Store.SaveCredentialsKeeping`) for B19d (K02).

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cashpilot_desktop_runtime::crypto::{
    CryptoError, EncryptedColumn, MasterKey, NONCE_LEN, encrypt_column_value,
};
use cashpilot_store_desktop::Store;
use rusqlite::OptionalExtension;
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug)]
pub enum CredentialError {
    Crypto(CryptoError),
    Sqlite(String),
    InvalidPayload(String),
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Crypto(e) => write!(f, "credential crypto error: {e}"),
            Self::Sqlite(msg) => write!(f, "credential store error: {msg}"),
            Self::InvalidPayload(msg) => write!(f, "invalid decrypted credential payload: {msg}"),
        }
    }
}

impl std::error::Error for CredentialError {}

impl From<CryptoError> for CredentialError {
    fn from(value: CryptoError) -> Self {
        Self::Crypto(value)
    }
}

/// Decrypt an opaque base64 AES-256-GCM Go envelope from any encrypted Desktop column.
/// Does NOT trim whitespace, matching Go `base64.StdEncoding.DecodeString`.
pub fn decrypt_field(
    key: &MasterKey,
    _column: EncryptedColumn,
    encoded: &str,
) -> Result<Vec<u8>, CredentialError> {
    // Validate strict base64 without trimming before delegating to MasterKey::decrypt.
    let raw = STANDARD
        .decode(encoded)
        .map_err(|_| CredentialError::Crypto(CryptoError::InvalidBase64))?;
    if raw.len() < NONCE_LEN + 16 {
        return Err(CredentialError::Crypto(CryptoError::PayloadTooShort));
    }
    key.decrypt(encoded).map_err(CredentialError::Crypto)
}

/// Encrypt raw bytes into the Go-compatible base64 AES-256-GCM envelope.
pub fn encrypt_field(
    key: &MasterKey,
    column: EncryptedColumn,
    plaintext: &[u8],
) -> Result<String, CredentialError> {
    encrypt_column_value(key, column, plaintext).map_err(CredentialError::Crypto)
}

/// Decode a Go-encrypted `credentials.value` blob into a string map.
/// Never echoes decrypted bytes in parse errors.
pub fn decode_credentials_blob(
    key: &MasterKey,
    encoded: &str,
) -> Result<BTreeMap<String, String>, CredentialError> {
    let raw = decrypt_field(key, EncryptedColumn::CredentialsValue, encoded)?;
    // Go marshals a nil map as `null`; treat JSON null as an empty map just like Go's json.Unmarshal.
    if raw.trim_ascii() == b"null" {
        return Ok(BTreeMap::new());
    }
    serde_json::from_slice::<BTreeMap<String, String>>(&raw).map_err(|e| {
        CredentialError::InvalidPayload(format!(
            "invalid JSON at line {} column {} (details redacted)",
            e.line(),
            e.column()
        ))
    })
}

/// Encode a credential map into the Go-compatible `credentials.value` blob.
pub fn encode_credentials_blob(
    key: &MasterKey,
    values: &BTreeMap<String, String>,
) -> Result<String, CredentialError> {
    let raw = serde_json::to_vec(values)
        .map_err(|e| CredentialError::InvalidPayload(format!("JSON encode failed: {e}")))?;
    encrypt_field(key, EncryptedColumn::CredentialsValue, &raw)
}

/// Read and decrypt stored credentials for `slug` from the Desktop SQLite store.
/// Returns an empty map only when no row exists; a blank stored value returns
/// `PayloadTooShort`, matching Go `Store.GetCredentials`.
pub fn get_credentials(
    store: &Store,
    key: &MasterKey,
    slug: &str,
) -> Result<BTreeMap<String, String>, CredentialError> {
    let encoded: Option<String> = store
        .connection()
        .query_row(
            "SELECT value FROM credentials WHERE slug = ?1",
            [slug],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| CredentialError::Sqlite(e.to_string()))?;

    match encoded {
        None => Ok(BTreeMap::new()),
        Some(blob) => decode_credentials_blob(key, &blob),
    }
}

/// Encrypt and upsert credentials for `slug`, updating `earnings_currency_cutoffs`
/// when the stored map changed (matching Go `Store.SaveCredentials`).
pub fn save_credentials(
    store: &mut Store,
    key: &MasterKey,
    slug: &str,
    values: &BTreeMap<String, String>,
) -> Result<(), CredentialError> {
    save_credentials_keeping(store, key, slug, values, "")
}

/// Encrypt and upsert credentials for `slug`, preserving `keep_key` from the
/// previously stored blob inside the same write transaction when non-empty
/// (matching Go `Store.SaveCredentialsKeeping`).
pub fn save_credentials_keeping(
    store: &mut Store,
    key: &MasterKey,
    slug: &str,
    values: &BTreeMap<String, String>,
    keep_key: &str,
) -> Result<(), CredentialError> {
    write_credentials(store, Some(key), slug, values, keep_key, false)
}

/// Delete stored credentials for `slug` (no-op if absent, never moving the cutoff
/// when no row existed; matches Go `Store.DeleteCredentials`).
pub fn delete_credentials(store: &mut Store, slug: &str) -> Result<(), CredentialError> {
    write_credentials(store, None, slug, &BTreeMap::new(), "", true)
}

/// Delete stored credentials for `slug` using `key` to check whether the existing row
/// was already empty or unreadable (exact Go `Store.DeleteCredentials` parity).
pub fn delete_credentials_with_key(
    store: &mut Store,
    key: &MasterKey,
    slug: &str,
) -> Result<(), CredentialError> {
    write_credentials(store, Some(key), slug, &BTreeMap::new(), "", true)
}

/// Single write path mirroring Go `Store.writeCredentials` (`internal/store/store.go:314-367`):
/// tracks `read_err` separately from `current` (empty when no row exists), preserves
/// Go's overwrite-on-save semantics, and writes `earnings_currency_cutoffs` only when
/// `read_err || current != to_store`.
fn write_credentials(
    store: &mut Store,
    key: Option<&MasterKey>,
    slug: &str,
    values: &BTreeMap<String, String>,
    keep_key: &str,
    del: bool,
) -> Result<(), CredentialError> {
    store
        .write(|tx| {
            let previous: String = tx
                .query_row(
                    "SELECT COALESCE((SELECT value FROM credentials WHERE slug = ?1), '')",
                    [slug],
                    |row| row.get(0),
                )?;

            let mut current = BTreeMap::new();
            let mut read_err = false;
            if !previous.is_empty() {
                match key {
                    Some(k) => match decode_credentials_blob(k, &previous) {
                        Ok(map) => current = map,
                        Err(_) => read_err = true,
                    },
                    None => read_err = true,
                }
            }

            let mut to_store = if del {
                BTreeMap::new()
            } else {
                values.clone()
            };
            if !del
                && !keep_key.is_empty()
                && !read_err
                && let Some(kept) = current.get(keep_key)
                && !kept.is_empty()
            {
                to_store.insert(keep_key.to_owned(), kept.clone());
            }

            if del {
                tx.execute("DELETE FROM credentials WHERE slug = ?1", [slug])?;
            } else {
                let k = key.ok_or_else(|| {
                    cashpilot_store_desktop::Error::Unsupported(
                        "master key required to save credentials".to_owned(),
                    )
                })?;
                let encrypted = encode_credentials_blob(k, &to_store)
                    .map_err(|e| cashpilot_store_desktop::Error::Unsupported(e.to_string()))?;
                tx.execute(
                    "INSERT INTO credentials(slug, value, updated_at)
                     VALUES(?1, ?2, datetime('now'))
                     ON CONFLICT(slug) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    rusqlite::params![slug, encrypted],
                )?;
            }

            if read_err || current != to_store {
                tx.execute(
                    "INSERT INTO earnings_currency_cutoffs(platform, after_id)
                     SELECT ?1, COALESCE(MAX(id), 0) FROM earnings WHERE platform = ?1
                     ON CONFLICT(platform) DO UPDATE SET after_id = excluded.after_id",
                    [slug],
                )?;
            }
            Ok(())
        })
        .map_err(|e| CredentialError::Sqlite(e.to_string()))
}

/// List all slugs that have a row in `credentials`, ordered by slug.
pub fn list_credential_slugs(store: &Store) -> Result<Vec<String>, CredentialError> {
    let mut stmt = store
        .connection()
        .prepare("SELECT slug FROM credentials ORDER BY slug ASC")
        .map_err(|e| CredentialError::Sqlite(e.to_string()))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| CredentialError::Sqlite(e.to_string()))?;
    let mut slugs = Vec::new();
    for row in rows {
        slugs.push(row.map_err(|e| CredentialError::Sqlite(e.to_string()))?);
    }
    Ok(slugs)
}
