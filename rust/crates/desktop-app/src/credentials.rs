//! K06: Go-compatible credential envelope encryption and decryption.
//!
//! Matches CashPilot-Desktop `9aeb83bc` `internal/store/store.go`:
//! - Envelope: `base64.StdEncoding(12-byte nonce || AES-256-GCM ciphertext || 16-byte tag)`
//!   with empty AAD, backed by `cashpilot_desktop_runtime::crypto::MasterKey`.
//! - `credentials.value`: encrypted JSON object `map[string]string`.
//! - Also exposes typed helpers for `fleet_devices.api_key_enc`, `proxies.value`,
//!   and `custom_services.value` so Wave 1 crates share one decryption layer.

use cashpilot_desktop_runtime::crypto::{
    CryptoError, EncryptedColumn, MasterKey, decrypt_column_value, encrypt_column_value,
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
pub fn decrypt_field(
    key: &MasterKey,
    column: EncryptedColumn,
    encoded: &str,
) -> Result<Vec<u8>, CredentialError> {
    decrypt_column_value(key, column, encoded).map_err(CredentialError::Crypto)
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
/// Returns an empty map when no row exists, matching Go `Store.GetCredentials`.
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
        Some(blob) if blob.is_empty() => Ok(BTreeMap::new()),
        Some(blob) => decode_credentials_blob(key, &blob),
    }
}

/// Encrypt and upsert credentials for `slug`, updating `earnings_currency_cutoffs`
/// when the stored map changed (matching Go `Store.writeCredentials`).
pub fn save_credentials(
    store: &mut Store,
    key: &MasterKey,
    slug: &str,
    values: &BTreeMap<String, String>,
) -> Result<(), CredentialError> {
    let encrypted = encode_credentials_blob(key, values)?;
    store
        .write(|tx| {
            let previous: Option<String> = tx
                .query_row(
                    "SELECT value FROM credentials WHERE slug = ?1",
                    [slug],
                    |row| row.get(0),
                )
                .optional()?;

            let changed = match previous.as_deref() {
                None | Some("") => true,
                Some(prev) => match decode_credentials_blob(key, prev) {
                    Ok(existing) => existing != *values,
                    Err(_) => true,
                },
            };

            tx.execute(
                "INSERT INTO credentials(slug, value, updated_at)
                 VALUES(?1, ?2, datetime('now'))
                 ON CONFLICT(slug) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                rusqlite::params![slug, encrypted],
            )?;

            if changed {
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

/// Delete stored credentials for `slug` (no-op if absent).
pub fn delete_credentials(store: &mut Store, slug: &str) -> Result<(), CredentialError> {
    store
        .write(|tx| {
            tx.execute("DELETE FROM credentials WHERE slug = ?1", [slug])?;
            tx.execute(
                "INSERT INTO earnings_currency_cutoffs(platform, after_id)
                 SELECT ?1, COALESCE(MAX(id), 0) FROM earnings WHERE platform = ?1
                 ON CONFLICT(platform) DO UPDATE SET after_id = excluded.after_id",
                [slug],
            )?;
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
