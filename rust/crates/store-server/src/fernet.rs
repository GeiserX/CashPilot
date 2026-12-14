//! Python `cryptography.fernet` compatible credential encryption for CashPilot 4.0.
//!
//! Wire format matches `cryptography.fernet.Fernet` byte-for-byte:
//! `urlsafe_b64(0x80 || timestamp_be64 || iv_128 || aes128_cbc_pkcs7(plaintext) || hmac_sha256)`
//!
//! Key resolution follows CashPilot 3.x (`app/database.py`):
//! `CASHPILOT_ENCRYPTION_KEY_FILE` > `<data>/.fernet_key` > `CASHPILOT_ENCRYPTION_KEY` > generate.
//! Key material never prints in `Debug`, `Display`, or error messages.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use aes::Aes128;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit};
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{Connection, OpenFlags};
use sha2::Sha256;
use subtle::ConstantTimeEq;

type Aes128CbcEnc = cbc::Encryptor<Aes128>;
type Aes128CbcDec = cbc::Decryptor<Aes128>;
type HmacSha256 = Hmac<Sha256>;

const VERSION: u8 = 0x80;
const TIMESTAMP_LEN: usize = 8;
const IV_LEN: usize = 16;
const HMAC_LEN: usize = 32;
const BLOCK_LEN: usize = 16;
const MIN_TOKEN_BYTES: usize = 1 + TIMESTAMP_LEN + IV_LEN + BLOCK_LEN + HMAC_LEN;

/// Prefix written before Fernet tokens in the `config` table and `*_enc` / `*_encrypted` columns.
pub const ENC_PREFIX: &str = "enc:";

/// Filename for the stored credential encryption key inside the data directory.
pub const FERNET_KEY_FILENAME: &str = ".fernet_key";

/// Config key suffixes that hold secrets and must be encrypted at rest (`app/database.py`).
pub const SECRET_CONFIG_KEYS: &[&str] = &[
    "password",
    "token",
    "auth_token",
    "access_token",
    "api_key",
    "secret_key",
    "session_cookie",
    "auth_cookie",
    "oauth_token",
    "brd_sess_id",
    "remember_web",
    "xsrf_token",
    "cookie",
    "credential",
    "bearer",
    "jwt",
    "passphrase",
    "secret",
    "seed",
    "mnemonic",
    "private_key",
    "keyfile",
    "refresh_token",
    "supporter_key",
];

/// Return `true` when a `config` table key holds a secret value (suffix match, case-insensitive).
pub fn is_secret_config_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SECRET_CONFIG_KEYS
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

/// Errors from Fernet key parsing, encryption/decryption, or startup key verification.
/// Never carries key bytes, plaintext, or ciphertext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FernetError {
    InvalidKey(&'static str),
    InvalidToken,
    InvalidUtf8,
    RandomnessFailed,
    KeyFileUnreadable {
        env_var: &'static str,
        reason: String,
    },
    DataKeyUnusable {
        reason: String,
    },
    KeyPersistFailed {
        reason: String,
    },
    KeyMismatch {
        checked: usize,
        source: KeySource,
        generated_removed: bool,
    },
}

impl fmt::Display for FernetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey(reason) => write!(f, "invalid Fernet encryption key: {reason}"),
            Self::InvalidToken => f.write_str("invalid or corrupted Fernet token"),
            Self::InvalidUtf8 => f.write_str("decrypted credential is not valid UTF-8"),
            Self::RandomnessFailed => f.write_str("system randomness unavailable"),
            Self::KeyFileUnreadable { env_var, reason } => {
                write!(f, "{env_var} could not be used: {reason}")
            }
            Self::DataKeyUnusable { reason } => write!(
                f,
                "existing {FERNET_KEY_FILENAME} is unusable ({reason}); refusing to overwrite"
            ),
            Self::KeyPersistFailed { reason } => write!(
                f,
                "could not persist generated credential-encryption key: {reason}"
            ),
            Self::KeyMismatch {
                checked,
                source,
                generated_removed,
            } => {
                write!(
                    f,
                    "credential-encryption key from {source} decrypts none of the {checked} stored credential(s)"
                )?;
                if *generated_removed {
                    f.write_str("; the newly generated key file was removed")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for FernetError {}

/// Where the active credential-encryption key came from (`app/database.py` KEY_SOURCE_*).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    File,
    Data,
    Env,
    Generated,
}

impl KeySource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Data => "data",
            Self::Env => "env",
            Self::Generated => "generated",
        }
    }
}

impl fmt::Display for KeySource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A 32-byte Fernet key (16-byte signing key + 16-byte AES-128 encryption key).
/// Never prints its key material in `Debug` or `Display`.
#[derive(Clone)]
pub struct FernetKey {
    signing: [u8; 16],
    encryption: [u8; 16],
    encoded: String,
}

impl PartialEq for FernetKey {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.signing.ct_eq(&other.signing) & self.encryption.ct_eq(&other.encryption))
    }
}

impl Eq for FernetKey {}

impl fmt::Debug for FernetKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FernetKey(<hidden>)")
    }
}

impl fmt::Display for FernetKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<hidden>")
    }
}

impl FernetKey {
    /// Generate a fresh random 32-byte Fernet key using OS entropy.
    pub fn generate() -> Result<Self, FernetError> {
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw).map_err(|_| FernetError::RandomnessFailed)?;
        let encoded = URL_SAFE.encode(raw);
        let mut signing = [0u8; 16];
        let mut encryption = [0u8; 16];
        signing.copy_from_slice(&raw[..16]);
        encryption.copy_from_slice(&raw[16..]);
        Ok(Self {
            signing,
            encryption,
            encoded,
        })
    }

    /// Parse a standard 44-character urlsafe-base64 Fernet key (trimmed).
    pub fn from_base64(input: &str) -> Result<Self, FernetError> {
        let trimmed = input.trim();
        if trimmed.len() != 44 {
            return Err(FernetError::InvalidKey(
                "must be 44 characters of urlsafe base64",
            ));
        }
        let decoded = URL_SAFE
            .decode(trimmed.as_bytes())
            .map_err(|_| FernetError::InvalidKey("invalid urlsafe base64"))?;
        if decoded.len() != 32 {
            return Err(FernetError::InvalidKey("must decode to 32 bytes"));
        }
        let mut signing = [0u8; 16];
        let mut encryption = [0u8; 16];
        signing.copy_from_slice(&decoded[..16]);
        encryption.copy_from_slice(&decoded[16..]);
        Ok(Self {
            signing,
            encryption,
            encoded: trimmed.to_owned(),
        })
    }

    /// Expose the encoded key string for persistence or explicit owner reveal.
    /// Callers must never log this value.
    pub fn as_base64(&self) -> &str {
        &self.encoded
    }

    /// Encrypt `plaintext` with the current UTC timestamp and a fresh random 16-byte IV.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<String, FernetError> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| FernetError::RandomnessFailed)?
            .as_secs();
        let mut iv = [0u8; IV_LEN];
        getrandom::fill(&mut iv).map_err(|_| FernetError::RandomnessFailed)?;
        Ok(self.encrypt_at(plaintext, timestamp, iv))
    }

    /// Deterministic encryption with an explicit timestamp and IV (for vectors & tests).
    pub fn encrypt_at(&self, plaintext: &[u8], timestamp: u64, iv: [u8; IV_LEN]) -> String {
        let ciphertext = Aes128CbcEnc::new(&self.encryption.into(), &iv.into())
            .encrypt_padded_vec::<Pkcs7>(plaintext);

        let mut payload =
            Vec::with_capacity(1 + TIMESTAMP_LEN + IV_LEN + ciphertext.len() + HMAC_LEN);
        payload.push(VERSION);
        payload.extend_from_slice(&timestamp.to_be_bytes());
        payload.extend_from_slice(&iv);
        payload.extend_from_slice(&ciphertext);

        let mut mac = <HmacSha256 as KeyInit>::new_from_slice(&self.signing)
            .expect("HMAC accepts 16-byte key");
        mac.update(&payload);
        let tag = mac.finalize().into_bytes();
        payload.extend_from_slice(&tag);

        URL_SAFE.encode(payload)
    }

    /// Decrypt a raw Fernet token (without `enc:` prefix). No TTL check, matching Python 3.x.
    pub fn decrypt(&self, token: &str) -> Result<Vec<u8>, FernetError> {
        let raw = URL_SAFE
            .decode(token.as_bytes())
            .map_err(|_| FernetError::InvalidToken)?;
        if raw.len() < MIN_TOKEN_BYTES || raw[0] != VERSION {
            return Err(FernetError::InvalidToken);
        }
        let mac_offset = raw.len() - HMAC_LEN;
        let signed = &raw[..mac_offset];
        let provided_tag = &raw[mac_offset..];

        let mut mac = <HmacSha256 as KeyInit>::new_from_slice(&self.signing)
            .expect("HMAC accepts 16-byte key");
        mac.update(signed);
        let expected_tag = mac.finalize().into_bytes();
        if !bool::from(expected_tag.as_slice().ct_eq(provided_tag)) {
            return Err(FernetError::InvalidToken);
        }

        let iv_start = 1 + TIMESTAMP_LEN;
        let ct_start = iv_start + IV_LEN;
        let ciphertext = &signed[ct_start..];
        if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(BLOCK_LEN) {
            return Err(FernetError::InvalidToken);
        }
        let iv: [u8; IV_LEN] = signed[iv_start..ct_start]
            .try_into()
            .map_err(|_| FernetError::InvalidToken)?;

        Aes128CbcDec::new(&self.encryption.into(), &iv.into())
            .decrypt_padded_vec::<Pkcs7>(ciphertext)
            .map_err(|_| FernetError::InvalidToken)
    }

    /// Encrypt a UTF-8 string and prefix with `enc:`, matching `app.database.encrypt_value`.
    pub fn encrypt_value(&self, value: &str) -> Result<String, FernetError> {
        Ok(format!("{ENC_PREFIX}{}", self.encrypt(value.as_bytes())?))
    }

    /// Decrypt an `enc:`-prefixed string back to UTF-8. Values without `enc:` are returned as-is,
    /// matching `app.database.decrypt_value` backward compatibility.
    pub fn decrypt_value(&self, value: &str) -> Result<String, FernetError> {
        let Some(token) = value.strip_prefix(ENC_PREFIX) else {
            return Ok(value.to_owned());
        };
        let bytes = self.decrypt(token)?;
        String::from_utf8(bytes).map_err(|_| FernetError::InvalidUtf8)
    }
}

/// Result of resolving the server's credential-encryption key according to 3.x precedence.
pub struct ResolvedKey {
    pub key: FernetKey,
    pub source: KeySource,
    pub warnings: Vec<String>,
    pub ephemeral: bool,
    pub data_key_path: PathBuf,
}

impl fmt::Debug for ResolvedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedKey")
            .field("source", &self.source)
            .field("ephemeral", &self.ephemeral)
            .field("warnings", &self.warnings)
            .finish_non_exhaustive()
    }
}

/// Resolve or generate the Fernet key using CashPilot 3.x precedence:
/// 1. `CASHPILOT_ENCRYPTION_KEY_FILE` (must be readable & valid; never falls back)
/// 2. `<data_dir>/.fernet_key` (if present & non-empty; refuses if unreadable/corrupt)
/// 3. `CASHPILOT_ENCRYPTION_KEY` (used as-is; never copied into `<data_dir>`)
/// 4. Generate a fresh key and persist to `<data_dir>/.fernet_key` with mode 0600
pub fn resolve_fernet_key(
    data_dir: &Path,
    key_file_env: Option<&Path>,
    key_env: Option<&str>,
    allow_ephemeral: bool,
) -> Result<ResolvedKey, FernetError> {
    let data_key_path = data_dir.join(FERNET_KEY_FILENAME);
    let mut warnings = Vec::new();

    let env_trimmed = key_env.map(str::trim).filter(|s| !s.is_empty());
    let (env_key, env_invalid) = match env_trimmed {
        Some(raw) => match FernetKey::from_base64(raw) {
            Ok(k) => (Some(k), None),
            Err(e) => (None, Some(e)),
        },
        None => (None, None),
    };

    // 1. CASHPILOT_ENCRYPTION_KEY_FILE
    if let Some(ext_path) = key_file_env.filter(|p| !p.as_os_str().is_empty()) {
        let raw = fs::read_to_string(ext_path).map_err(|e| FernetError::KeyFileUnreadable {
            env_var: "CASHPILOT_ENCRYPTION_KEY_FILE",
            reason: e.kind().to_string(),
        })?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(FernetError::KeyFileUnreadable {
                env_var: "CASHPILOT_ENCRYPTION_KEY_FILE",
                reason: "file is empty".to_owned(),
            });
        }
        let key = FernetKey::from_base64(trimmed).map_err(|_| FernetError::KeyFileUnreadable {
            env_var: "CASHPILOT_ENCRYPTION_KEY_FILE",
            reason: "not a valid Fernet key".to_owned(),
        })?;
        if let Some(ref ek) = env_key
            && ek != &key
        {
            warnings.push(
                "CASHPILOT_ENCRYPTION_KEY differs from CASHPILOT_ENCRYPTION_KEY_FILE; the file wins."
                    .to_owned(),
            );
        }
        return Ok(ResolvedKey {
            key,
            source: KeySource::File,
            warnings,
            ephemeral: false,
            data_key_path,
        });
    }

    // 2. Existing <data_dir>/.fernet_key
    if data_key_path.exists() {
        let raw = fs::read_to_string(&data_key_path).map_err(|e| FernetError::DataKeyUnusable {
            reason: e.kind().to_string(),
        })?;
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let key =
                FernetKey::from_base64(trimmed).map_err(|_| FernetError::DataKeyUnusable {
                    reason: "not a valid Fernet key".to_owned(),
                })?;
            if env_invalid.is_some() {
                warnings.push(
                    "CASHPILOT_ENCRYPTION_KEY is not a valid Fernet key; ignoring it because the stored key file wins."
                        .to_owned(),
                );
            } else if let Some(ref ek) = env_key
                && ek != &key
            {
                warnings.push(
                    "CASHPILOT_ENCRYPTION_KEY differs from the stored .fernet_key; the stored key wins."
                        .to_owned(),
                );
            }
            return Ok(ResolvedKey {
                key,
                source: KeySource::Data,
                warnings,
                ephemeral: false,
                data_key_path,
            });
        }
        // Empty .fernet_key file: fall through, matching Python app/database.py:243-244.
    }

    // 3. CASHPILOT_ENCRYPTION_KEY
    if let Some(err) = env_invalid {
        return Err(err);
    }
    if let Some(key) = env_key {
        return Ok(ResolvedKey {
            key,
            source: KeySource::Env,
            warnings,
            ephemeral: false,
            data_key_path,
        });
    }

    // 4. Generate a fresh key and persist to <data_dir>/.fernet_key with mode 0600
    let key = FernetKey::generate()?;
    match write_key_file(&data_key_path, key.as_base64()) {
        Ok(()) => Ok(ResolvedKey {
            key,
            source: KeySource::Generated,
            warnings,
            ephemeral: false,
            data_key_path,
        }),
        Err(_reason) if allow_ephemeral => {
            warnings.push(
                "Running with an ephemeral credential-encryption key because CASHPILOT_ALLOW_EPHEMERAL_KEY is set."
                    .to_owned(),
            );
            Ok(ResolvedKey {
                key,
                source: KeySource::Generated,
                warnings,
                ephemeral: true,
                data_key_path,
            })
        }
        Err(reason) => Err(FernetError::KeyPersistFailed { reason }),
    }
}

fn write_key_file(path: &Path, encoded: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.kind().to_string())?;
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| e.kind().to_string())?;
        file.write_all(encoded.as_bytes())
            .map_err(|e| e.kind().to_string())?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| e.kind().to_string())?;
    }
    #[cfg(not(unix))]
    {
        fs::write(path, encoded.as_bytes()).map_err(|e| e.kind().to_string())?;
    }
    Ok(())
}

/// Outcome of verifying the active encryption key against existing ciphertexts in the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyVerifyOutcome {
    /// Database file does not exist yet or contains no `enc:` ciphertexts.
    NoneStored,
    /// At least one stored ciphertext decrypted cleanly with the active key.
    Matched,
    /// None of the stored ciphertexts decrypted, but `CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS` allowed startup.
    AcceptedUnreadable { checked: usize },
}

/// Verify that `resolved.key` decrypts at least one stored ciphertext in `db_path` (if any exist).
/// Matches `app.database.verify_encryption_key_matches`:
/// scans every `*_enc` and `*_encrypted` column across all tables, plus secret keys in `config`.
/// If none decrypt and `accept_unreadable` is false, removes any newly generated `.fernet_key`
/// before returning `Err(FernetError::KeyMismatch)`.
pub fn verify_encryption_key_matches(
    db_path: &Path,
    resolved: &ResolvedKey,
    accept_unreadable: bool,
) -> Result<KeyVerifyOutcome, FernetError> {
    if !db_path.is_file() {
        return Ok(KeyVerifyOutcome::NoneStored);
    }
    let Ok(conn) = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        // Broken database is reported by migration itself, matching Python app/database.py:410-413.
        return Ok(KeyVerifyOutcome::NoneStored);
    };
    let ciphertexts = match collect_stored_ciphertexts(&conn) {
        Ok(list) => list,
        Err(_) => return Ok(KeyVerifyOutcome::NoneStored),
    };
    if ciphertexts.is_empty() {
        return Ok(KeyVerifyOutcome::NoneStored);
    }
    for value in &ciphertexts {
        if let Some(token) = value.strip_prefix(ENC_PREFIX)
            && resolved.key.decrypt(token).is_ok()
        {
            return Ok(KeyVerifyOutcome::Matched);
        }
    }
    let checked = ciphertexts.len();
    if accept_unreadable {
        return Ok(KeyVerifyOutcome::AcceptedUnreadable { checked });
    }
    let mut generated_removed = false;
    if resolved.source == KeySource::Generated && !resolved.ephemeral {
        generated_removed = fs::remove_file(&resolved.data_key_path).is_ok();
    }
    Err(FernetError::KeyMismatch {
        checked,
        source: resolved.source,
        generated_removed,
    })
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn collect_stored_ciphertexts(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;

    let mut out = Vec::new();
    for table in tables {
        let quoted_table = quote_ident(&table);
        let cols: Vec<String> = conn
            .prepare(&format!("PRAGMA table_info({quoted_table})"))?
            .query_map([], |row| row.get(1))?
            .collect::<rusqlite::Result<_>>()?;
        for col in cols {
            let is_enc_col = col.ends_with("_enc") || col.ends_with("_encrypted");
            let is_config_val = table == "config" && col == "value";
            if !is_enc_col && !is_config_val {
                continue;
            }
            let quoted_col = quote_ident(&col);
            if is_config_val {
                let mut stmt = conn.prepare(&format!(
                    "SELECT key, {quoted_col} FROM {quoted_table} WHERE {quoted_col} LIKE 'enc:%'"
                ))?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (key, val) = row?;
                    if is_secret_config_key(&key) {
                        out.push(val);
                    }
                }
            } else {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {quoted_col} FROM {quoted_table} WHERE {quoted_col} LIKE 'enc:%'"
                ))?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
    }
    Ok(out)
}
