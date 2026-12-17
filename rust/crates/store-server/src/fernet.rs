//! Python `cryptography.fernet` compatible credential encryption for CashPilot 4.0.
//!
//! Wire format matches `cryptography.fernet.Fernet` byte-for-byte:
//! `urlsafe_b64(0x80 || timestamp_be64 || iv_128 || aes128_cbc_pkcs7(plaintext) || hmac_sha256)`
//!
//! Key resolution follows CashPilot 3.x (`app/database.py`):
//! `CASHPILOT_ENCRYPTION_KEY_FILE` > `<data>/.fernet_key` > `CASHPILOT_ENCRYPTION_KEY` > generate.
//! Deliberate 4.0 hardening (M7): if no key resolves and the database already holds secret
//! `enc:` values, startup refuses BEFORE writing a new `.fernet_key` (eliminating the 3.x
//! crash window where a newly minted wrong key could survive a kill and outrank a valid env key).
//!
//! All key file reads go through `cashpilot_config::secrets::read_key_file`.
//! Key material never prints in `Debug`, `Display`, or error messages.

use std::collections::VecDeque;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use aes::Aes128;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use cashpilot_config::secrets::{FileError, decode_fernet_base64, read_key_file};
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit};
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::SqliteErrorKind;

type Aes128CbcEnc = cbc::Encryptor<Aes128>;
type Aes128CbcDec = cbc::Decryptor<Aes128>;
type HmacSha256 = Hmac<Sha256>;

const VERSION: u8 = 0x80;
const TIMESTAMP_LEN: usize = 8;
const IV_LEN: usize = 16;
const HMAC_LEN: usize = 32;
const BLOCK_LEN: usize = 16;
const MIN_TOKEN_BYTES: usize = 1 + TIMESTAMP_LEN + IV_LEN + BLOCK_LEN + HMAC_LEN;

#[cfg(unix)]
type FileIdentity = (u64, u64);

#[cfg(unix)]
fn file_identity_no_follow(path: &Path) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(unix)]
fn file_identity_follow(path: &Path) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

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
    ClockUnavailable,
    KeyFileUnreadable {
        env_var: &'static str,
        reason: String,
    },
    DataKeyUnusable {
        reason: String,
    },
    DataKeyUnreadable {
        reason: String,
    },
    KeyPersistFailed {
        reason: String,
    },
    MissingKeyForExistingCiphertexts {
        checked: usize,
        data_key_path: PathBuf,
    },
    EmptyDataKeyForExistingCiphertexts {
        checked: usize,
        data_key_path: PathBuf,
    },
    DatabaseCheckFailed {
        sqlite: SqliteErrorKind,
    },
    KeyMismatch {
        checked: usize,
        source: KeySource,
        generated_removed: bool,
    },
    KeyNotRemovable,
    KeyRemoveFailed {
        reason: String,
    },
    KeyPolicySyncFailed {
        reason: String,
    },
}

impl fmt::Display for FernetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey(reason) => write!(f, "invalid Fernet encryption key: {reason}"),
            Self::InvalidToken => f.write_str("invalid or corrupted Fernet token"),
            Self::InvalidUtf8 => f.write_str("decrypted credential is not valid UTF-8"),
            Self::RandomnessFailed => f.write_str("system randomness unavailable"),
            Self::ClockUnavailable => f.write_str("system clock is before the Unix epoch"),
            Self::KeyFileUnreadable { env_var, reason } => {
                write!(f, "{env_var} could not be used: {reason}")
            }
            Self::DataKeyUnusable { reason } => write!(
                f,
                "existing {FERNET_KEY_FILENAME} is unusable ({reason}); refusing to overwrite"
            ),
            Self::DataKeyUnreadable { reason } => write!(
                f,
                "{FERNET_KEY_FILENAME} could not be read ({reason}); fix its permissions or remove it"
            ),
            Self::KeyPersistFailed { reason } => write!(
                f,
                "could not persist generated credential-encryption key: {reason}"
            ),
            Self::MissingKeyForExistingCiphertexts {
                checked,
                data_key_path,
            } => write!(
                f,
                "database already holds {checked} encrypted credential(s), but no key was found \
                 in CASHPILOT_ENCRYPTION_KEY_FILE, {}, or CASHPILOT_ENCRYPTION_KEY; refusing to \
                 mint a new key (set CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS=true to start anyway)",
                data_key_path.display()
            ),
            Self::EmptyDataKeyForExistingCiphertexts {
                checked,
                data_key_path,
            } => write!(
                f,
                "{} exists but is empty while the database already holds {checked} encrypted \
                 credential(s); restore the original key, or to abandon the old credentials, \
                 both delete the empty file and set CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS=true \
                 (setting the option alone will not replace the empty file)",
                data_key_path.display()
            ),
            Self::DatabaseCheckFailed { sqlite } => write!(
                f,
                "cannot inspect existing database for encrypted credentials ({sqlite}); refusing \
                 to mint or accept a key"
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
            Self::KeyNotRemovable => f.write_str(
                "the key file in the data folder is the only copy of the active key, so it was not deleted",
            ),
            Self::KeyRemoveFailed { reason } => {
                write!(f, "could not delete data folder key file: {reason}")
            }
            Self::KeyPolicySyncFailed { reason } => {
                write!(
                    f,
                    "could not update backups/{KEY_POLICY_FILENAME}: {reason}"
                )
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

    /// Parse a Fernet key using the shared `cashpilot_config::secrets::decode_fernet_base64`
    /// normalization (strict subset of Python `cryptography.fernet.Fernet`: rejects stray
    /// non-alphabet bytes such as vertical tabs `\x0b`), while requiring exactly 32 decoded bytes.
    pub fn from_base64(input: &str) -> Result<Self, FernetError> {
        if input.trim().is_empty() {
            return Err(FernetError::InvalidKey("key is empty"));
        }
        let decoded = decode_fernet_base64(input).ok_or(FernetError::InvalidKey(
            "invalid base64 or stray non-alphabet bytes (remove non-base64 characters from key)",
        ))?;
        if decoded.len() != 32 {
            return Err(FernetError::InvalidKey("must decode to 32 bytes"));
        }
        let mut signing = [0u8; 16];
        let mut encryption = [0u8; 16];
        signing.copy_from_slice(&decoded[..16]);
        encryption.copy_from_slice(&decoded[16..]);
        let encoded = URL_SAFE.encode(&decoded);
        Ok(Self {
            signing,
            encryption,
            encoded,
        })
    }

    /// Expose the encoded key string for persistence or explicit owner reveal.
    /// Callers must audit first and never log this value.
    pub fn as_base64(&self) -> &str {
        &self.encoded
    }

    /// Encrypt `plaintext` with the current UTC timestamp and a fresh random 16-byte IV.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<String, FernetError> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| FernetError::ClockUnavailable)?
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
    /// Uses Python-compatible Base64 decoding (whitespace, standard alphabet, padding tolerance)
    /// while keeping version, constant-time HMAC-SHA256, and PKCS#7 verification strict.
    pub fn decrypt(&self, token: &str) -> Result<Vec<u8>, FernetError> {
        let raw = decode_fernet_base64(token).ok_or(FernetError::InvalidToken)?;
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
    pub external_file_path: Option<PathBuf>,
    pub(crate) env_key_matches: bool,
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

/// State of `<data_dir>/.fernet_key` relative to the active key (`app/database.py:455-482`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataKeyCopy {
    None,
    Same,
    Different,
    Unreadable,
}

/// Operator-facing status of the active encryption key (never contains key material).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptionKeyStatus {
    pub source: KeySource,
    pub file: Option<PathBuf>,
    pub file_inside: bool,
    pub data_file: PathBuf,
    pub data_copy: DataKeyCopy,
    pub env_same: bool,
    /// True when a retained pre-upgrade backup under `<data_dir>/backups/` still holds a copy
    /// of the active key (or cannot be scanned).
    pub backup_copy: bool,
    pub outside: bool,
    pub removable: bool,
}

/// Compute encryption key status, re-reading `<data_dir>/.fernet_key` and any external key file
/// via `cashpilot_config::secrets::read_key_file` (matches `app/database.py:445-482`).
pub fn encryption_key_status(resolved: &ResolvedKey) -> EncryptionKeyStatus {
    let data_copy = if !resolved.data_key_path.exists() {
        DataKeyCopy::None
    } else {
        // N8: readable UTF-8 file with invalid or non-matching key is `Different` (matches Python
        // app/database.py:455-462); only an I/O or non-UTF-8 error is `Unreadable`.
        match read_key_file(&resolved.data_key_path) {
            Ok(raw) => match FernetKey::from_base64(raw.trim()) {
                Ok(stored) if stored == resolved.key => DataKeyCopy::Same,
                _ => DataKeyCopy::Different,
            },
            Err(_) => DataKeyCopy::Unreadable,
        }
    };
    let reported_source = if resolved.source == KeySource::Generated {
        KeySource::Data
    } else {
        resolved.source
    };
    let env_same = reported_source == KeySource::Data && resolved.env_key_matches;
    let mut file_inside = false;
    let mut file_outside = false;
    if reported_source == KeySource::File
        && let Some(ext_path) = resolved.external_file_path.as_deref()
    {
        let parent = resolved
            .data_key_path
            .parent()
            .unwrap_or_else(|| Path::new("."));
        file_inside = match (fs::canonicalize(ext_path), fs::canonicalize(parent)) {
            (Ok(ext_c), Ok(par_c)) => ext_c.starts_with(&par_c),
            _ => true,
        };
        if !file_inside && !path_depends_on_entry(ext_path, &resolved.data_key_path) {
            file_outside = read_key_file(ext_path)
                .ok()
                .and_then(|s| FernetKey::from_base64(&s).ok())
                .is_some_and(|k| k == resolved.key);
        }
    }
    let parent_dir = resolved
        .data_key_path
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let has_leftover_tmp = has_temp_key_files(parent_dir);
    let has_matching_tmp = has_matching_temp_key_files(parent_dir, &resolved.key);
    let backup_copy = has_backup_key_copy(parent_dir, &resolved.key);
    let outside = (file_outside || reported_source == KeySource::Env)
        && data_copy == DataKeyCopy::None
        && !has_leftover_tmp
        && !backup_copy;
    let removable = (data_copy == DataKeyCopy::Same
        || (data_copy == DataKeyCopy::None && has_matching_tmp))
        && (file_outside
            || env_same
            || (reported_source == KeySource::Env && data_copy == DataKeyCopy::None));
    EncryptionKeyStatus {
        source: reported_source,
        file: if reported_source == KeySource::File {
            resolved.external_file_path.clone()
        } else {
            None
        },
        file_inside,
        data_file: resolved.data_key_path.clone(),
        data_copy,
        env_same,
        backup_copy,
        outside,
        removable,
    }
}

/// Returns `true` if resolving `path` (following directory and file symlinks step by step)
/// traverses `forbidden_entry`, or if resolution cannot be verified. Compares filesystem
/// identity of the parent directory and each traversed entry without following the final symlink
/// so case aliases (e.g. `data/.FERNET_KEY` or `DaTa/.fernet_key` on case-insensitive APFS)
/// are caught while independent external files remain removable.
fn path_depends_on_entry(path: &Path, forbidden_entry: &Path) -> bool {
    const MAX_SYMLINK_HOPS: usize = 64;

    let Some(forbidden_parent) = forbidden_entry.parent() else {
        return true;
    };
    match fs::symlink_metadata(forbidden_entry) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    }
    #[cfg(unix)]
    let (Some(forbidden_entry_id), Some(forbidden_parent_id)) = (
        file_identity_no_follow(forbidden_entry),
        file_identity_follow(forbidden_parent),
    ) else {
        return true;
    };
    #[cfg(not(unix))]
    let Ok(forbidden_parent_canon) = fs::canonicalize(forbidden_parent) else {
        return true;
    };
    #[cfg(not(unix))]
    let Some(forbidden_name) = forbidden_entry.file_name() else {
        return true;
    };

    let start = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let Ok(cwd) = std::env::current_dir() else {
            return true;
        };
        cwd.join(path)
    };

    let mut resolved = PathBuf::new();

    #[derive(Clone)]
    enum Step {
        Prefix(std::ffi::OsString),
        Root,
        Parent,
        Normal(std::ffi::OsString),
    }

    let push_front_path = |steps: &mut VecDeque<Step>, p: &Path| {
        let mut items = Vec::new();
        for comp in p.components() {
            match comp {
                Component::Prefix(pre) => items.push(Step::Prefix(pre.as_os_str().to_os_string())),
                Component::RootDir => items.push(Step::Root),
                Component::CurDir => {}
                Component::ParentDir => items.push(Step::Parent),
                Component::Normal(s) => items.push(Step::Normal(s.to_os_string())),
            }
        }
        for item in items.into_iter().rev() {
            steps.push_front(item);
        }
    };

    let mut steps: VecDeque<Step> = VecDeque::new();
    push_front_path(&mut steps, &start);
    let mut hops = 0usize;

    while let Some(step) = steps.pop_front() {
        match step {
            Step::Prefix(pre) => resolved.push(pre),
            Step::Root => resolved.push(Path::new(std::path::MAIN_SEPARATOR_STR)),
            Step::Parent => {
                resolved.pop();
            }
            Step::Normal(name) => {
                let next = resolved.join(&name);
                #[cfg(unix)]
                {
                    let Some(cur_parent_id) = file_identity_follow(&resolved) else {
                        return true;
                    };
                    let Some(next_entry_id) = file_identity_no_follow(&next) else {
                        return true;
                    };
                    if cur_parent_id == forbidden_parent_id && next_entry_id == forbidden_entry_id {
                        return true;
                    }
                }
                #[cfg(not(unix))]
                {
                    if let Ok(cur_parent_canon) = fs::canonicalize(&resolved) {
                        if cur_parent_canon == forbidden_parent_canon
                            && name
                                .to_string_lossy()
                                .eq_ignore_ascii_case(&forbidden_name.to_string_lossy())
                        {
                            return true;
                        }
                    } else {
                        return true;
                    }
                }
                match fs::symlink_metadata(&next) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return true;
                        }
                        let Ok(target) = fs::read_link(&next) else {
                            return true;
                        };
                        if target.is_absolute() {
                            resolved.clear();
                        }
                        push_front_path(&mut steps, &target);
                    }
                    Ok(_) => {
                        resolved = next;
                    }
                    Err(_) => return true,
                }
            }
        }
    }
    false
}

/// Expose the active key string for explicit owner reveal (callers audit first and never log).
pub fn encryption_key_value(resolved: &ResolvedKey) -> &str {
    resolved.key.as_base64()
}

/// Remove `<data_dir>/.fernet_key` once an external copy (external file or equal env var) is verified
/// by re-reading at removal time (`app/database.py:490-501`).
///
/// Persists the updated key separation policy (`backups/.key_policy`) BEFORE unlinking the live
/// key file so a read-only `backups/` directory fails without deleting `.fernet_key` and can be
/// retried cleanly once permissions are fixed.
pub fn remove_data_folder_key(resolved: &ResolvedKey) -> Result<(), FernetError> {
    let status = encryption_key_status(resolved);
    if !status.removable {
        return Err(FernetError::KeyNotRemovable);
    }
    if let Some(parent) = resolved.data_key_path.parent() {
        sync_recorded_key_policy_with_live_copy(parent, resolved, false)?;
    }
    if status.data_copy != DataKeyCopy::None {
        match fs::remove_file(&resolved.data_key_path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(FernetError::KeyRemoveFailed {
                    reason: e.kind().to_string(),
                });
            }
        }
    }
    if let Some(parent) = resolved.data_key_path.parent() {
        cleanup_temp_key_files(parent, &resolved.key)
            .map_err(|reason| FernetError::KeyRemoveFailed { reason })?;
    }
    Ok(())
}

/// Non-secret marker under `<data_dir>/backups/` recording that the server runs with its
/// encryption key outside `<data_dir>`, so an offline `restore-backup` run without the
/// service's environment variables still does not write `.fernet_key` back into `<data_dir>`.
pub const KEY_POLICY_FILENAME: &str = ".key_policy";

/// Key separation policy recorded for `<data_dir>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedKeyPolicy {
    ExternalFile,
    EnvironmentOnly,
}

/// Read `<data_dir>/backups/.key_policy` strictly.
///
/// - Returns `Ok(None)` ONLY when the marker (or `backups/`) is genuinely absent (`NotFound`).
/// - Returns `Ok(Some(policy))` when the marker is a regular non-symlink file <= 64 bytes holding
///   `"external-file"` or `"environment-only"`.
/// - Returns `Err(reason)` when the marker cannot be inspected or read, is a symlink or
///   non-regular file (such as a FIFO or directory), exceeds 64 bytes, or holds unrecognized text.
///   Offline `restore-backup` must treat any `Err` as fatal before staging so an unreadable
///   policy marker never degrades into a no-policy fallback that writes `.fernet_key` back.
pub fn read_recorded_key_policy_strict(
    data_dir: &Path,
) -> Result<Option<RecordedKeyPolicy>, String> {
    let path = data_dir.join("backups").join(KEY_POLICY_FILENAME);
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "backups/{KEY_POLICY_FILENAME} could not be inspected ({})",
                e.kind()
            ));
        }
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "backups/{KEY_POLICY_FILENAME} is not a regular file"
        ));
    }
    if meta.len() > 64 {
        return Err(format!(
            "backups/{KEY_POLICY_FILENAME} exceeds maximum expected size"
        ));
    }
    let raw = read_regular_policy_string(&path)
        .map_err(|e| format!("backups/{KEY_POLICY_FILENAME} could not be read ({e})"))?;
    match raw.trim() {
        "external-file" => Ok(Some(RecordedKeyPolicy::ExternalFile)),
        "environment-only" => Ok(Some(RecordedKeyPolicy::EnvironmentOnly)),
        _ => Err(format!(
            "backups/{KEY_POLICY_FILENAME} contains an unrecognized key policy"
        )),
    }
}

/// Read `<data_dir>/backups/.key_policy` if it is a readable regular non-symlink file.
pub fn read_recorded_key_policy(data_dir: &Path) -> Option<RecordedKeyPolicy> {
    read_recorded_key_policy_strict(data_dir).ok().flatten()
}

/// Bounded read of a regular non-symlink policy marker file (<= 64 bytes) using
/// `O_NONBLOCK | O_NOFOLLOW` on Unix and handle-level `is_file()` verification so a FIFO or
/// symlink swapped in after `symlink_metadata` can never block under `.migrate.lock`.
fn read_regular_policy_string(path: &Path) -> Result<String, String> {
    cashpilot_config::secrets::read_regular_file_bounded(path, 64).map_err(|e| e.to_string())
}

/// True when `data_key_path` holds a non-empty (usable) local key file.
///
/// Matches the key resolver's absent-or-blank rule (`resolve_fernet_key_for_db`):
/// - Missing file (`NotFound`) -> `Ok(false)`
/// - Readable file containing only whitespace -> `Ok(false)` (does not supply a key)
/// - Readable file containing non-whitespace bytes -> `Ok(true)` (local-file precedence applies)
/// - Unreadable, non-regular, or oversized file -> `Err(reason)` (never treated as blank).
pub fn data_key_has_usable_copy(data_key_path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(data_key_path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.kind().to_string()),
        Ok(_) => {}
    }
    match read_key_file(data_key_path) {
        Ok(raw) => Ok(!raw.trim().is_empty()),
        Err(FileError::Io(io::ErrorKind::NotFound)) => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

/// Update or clear `<data_dir>/backups/.key_policy` to reflect the active key separation policy.
/// Only writes when `<data_dir>/backups` exists as a regular directory and the value changes.
/// Returns an error if persisting or clearing the marker fails so callers can surface or retry it.
pub fn sync_recorded_key_policy(
    data_dir: &Path,
    resolved: &ResolvedKey,
) -> Result<(), FernetError> {
    let live_copy = data_key_has_usable_copy(&resolved.data_key_path)
        .map_err(|reason| FernetError::DataKeyUnreadable { reason })?;
    sync_recorded_key_policy_with_live_copy(data_dir, resolved, live_copy)
}

fn sync_recorded_key_policy_with_live_copy(
    data_dir: &Path,
    resolved: &ResolvedKey,
    live_copy: bool,
) -> Result<(), FernetError> {
    let backups_dir = data_dir.join("backups");
    let meta = match fs::symlink_metadata(&backups_dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(FernetError::KeyPolicySyncFailed {
                reason: e.kind().to_string(),
            });
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Ok(());
    }
    let policy_path = backups_dir.join(KEY_POLICY_FILENAME);
    let desired: Option<&str> = if live_copy || resolved.ephemeral {
        None
    } else if resolved.source == KeySource::File {
        let outside = resolved
            .external_file_path
            .as_deref()
            .is_some_and(|ext_path| {
                matches!(
                    (fs::canonicalize(ext_path), fs::canonicalize(data_dir)),
                    (Ok(ext_c), Ok(par_c)) if !ext_c.starts_with(&par_c)
                ) && !path_depends_on_entry(ext_path, &resolved.data_key_path)
            });
        outside.then_some("external-file\n")
    } else if resolved.source == KeySource::Env || resolved.env_key_matches {
        Some("environment-only\n")
    } else {
        None
    };

    match desired {
        Some(want) => {
            // Inspect without following symlinks or opening FIFOs/special files:
            // - Regular non-symlink file matching `want` (bounded read) -> sync `backups/` only.
            // - Missing or symlink or regular file with different text -> atomically write/replace.
            // - Any other non-regular file (e.g. FIFO, directory, socket) -> fail closed without
            //   opening it (opening a FIFO without a writer would block under `.migrate.lock`).
            let already_matches = match fs::symlink_metadata(&policy_path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                Err(e) => {
                    return Err(FernetError::KeyPolicySyncFailed {
                        reason: e.kind().to_string(),
                    });
                }
                Ok(m) if m.file_type().is_symlink() => false,
                Ok(m) if !m.is_file() => {
                    return Err(FernetError::KeyPolicySyncFailed {
                        reason: "policy marker is not a regular file".to_owned(),
                    });
                }
                Ok(m) if m.len() <= 64 => {
                    read_regular_policy_string(&policy_path).ok().as_deref() == Some(want)
                }
                Ok(_) => false,
            };
            if !already_matches {
                cashpilot_backup::atomic_write_synced(&policy_path, want.as_bytes(), 0o600)
                    .map_err(|e| FernetError::KeyPolicySyncFailed {
                        reason: e.kind().to_string(),
                    })?;
            } else {
                cashpilot_backup::sync_dir(&backups_dir).map_err(|e| {
                    FernetError::KeyPolicySyncFailed {
                        reason: e.kind().to_string(),
                    }
                })?;
            }
        }
        None => {
            match fs::remove_file(&policy_path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(FernetError::KeyPolicySyncFailed {
                        reason: e.kind().to_string(),
                    });
                }
            }
            cashpilot_backup::sync_dir(&backups_dir).map_err(|e| {
                FernetError::KeyPolicySyncFailed {
                    reason: e.kind().to_string(),
                }
            })?;
        }
    }
    Ok(())
}

/// True when `path` is a regular non-symlink file up to [`KEY_COPY_CANDIDATE_MAX_BYTES`]
/// whose trimmed content decodes to `active_key`.
pub fn file_matches_fernet_key(path: &Path, active_key: &FernetKey) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > KEY_COPY_CANDIDATE_MAX_BYTES
    {
        return false;
    }
    matches!(staging_file_matches_key(path, active_key), Ok(true))
}

/// Resolve or generate the Fernet key using CashPilot 3.x precedence, with M7/N1 pre-mint
/// ciphertext protection against `db_path`:
/// 1. `CASHPILOT_ENCRYPTION_KEY_FILE` (read via `read_key_file`; never falls back)
/// 2. `<data_dir>/.fernet_key` (read via `read_key_file`; refuses if unreadable/corrupt)
/// 3. `CASHPILOT_ENCRYPTION_KEY` (used as-is; never copied into `<data_dir>`)
/// 4. Generate a fresh key and atomically persist to `<data_dir>/.fernet_key` with no-clobber (mode 0600)
///
/// Before step 4 mints any key, `db_path` is checked: if it exists and holds secret `enc:` values,
/// or if it exists and cannot be opened or scanned ("can't tell -> refuse", N1), startup refuses
/// BEFORE writing any key file (unless `accept_unreadable` is true).
pub fn resolve_fernet_key_for_db(
    data_dir: &Path,
    db_path: &Path,
    key_file_env: Option<&Path>,
    key_env: Option<&str>,
    allow_ephemeral: bool,
    accept_unreadable: bool,
) -> Result<ResolvedKey, FernetError> {
    resolve_fernet_key_for_db_inner(
        data_dir,
        db_path,
        key_file_env,
        key_env,
        allow_ephemeral,
        accept_unreadable,
        None,
    )
}

fn resolve_fernet_key_for_db_inner(
    data_dir: &Path,
    db_path: &Path,
    key_file_env: Option<&Path>,
    key_env: Option<&str>,
    allow_ephemeral: bool,
    accept_unreadable: bool,
    #[cfg(feature = "fault-injection")] fault: Option<KeyPublishFault>,
    #[cfg(not(feature = "fault-injection"))] fault: Option<()>,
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
        let raw = read_key_file(ext_path).map_err(|e| FernetError::KeyFileUnreadable {
            env_var: "CASHPILOT_ENCRYPTION_KEY_FILE",
            reason: e.to_string(),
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
        let env_key_matches = env_key.as_ref().is_some_and(|ek| ek == &key);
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
            external_file_path: Some(ext_path.to_path_buf()),
            env_key_matches,
        });
    }

    // 2. Existing <data_dir>/.fernet_key
    let mut data_key_was_empty = false;
    if data_key_path.exists() {
        let raw = read_key_file(&data_key_path).map_err(|e| FernetError::DataKeyUnusable {
            reason: e.to_string(),
        })?;
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let key =
                FernetKey::from_base64(trimmed).map_err(|_| FernetError::DataKeyUnusable {
                    reason: "not a valid Fernet key".to_owned(),
                })?;
            let env_key_matches = env_key.as_ref().is_some_and(|ek| ek == &key);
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
            // CR4 retry (Item 2) / R1-N13: Best-effort parent-dir sync when loading an existing
            // `.fernet_key` so a retry after an earlier dir-sync failure confirms durability.
            // Use a non-panicking stderr write so a broken stderr cannot interrupt startup.
            warn_if_existing_dir_sync_fails(data_dir, &mut warnings, fault);
            return Ok(ResolvedKey {
                key,
                source: KeySource::Data,
                warnings,
                ephemeral: false,
                data_key_path,
                external_file_path: None,
                env_key_matches,
            });
        }
        // Empty .fernet_key file: fall through, matching Python app/database.py:243-244.
        data_key_was_empty = true;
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
            external_file_path: None,
            env_key_matches: true,
        });
    }

    // 4. M7 + N1 + CR-3 + A22-12 ("can't tell -> refuse"): Always inspect db_path BEFORE minting
    // or replacing a `.fernet_key`, even when `accept_unreadable` is set. If `.fernet_key` was
    // observed empty while ciphertexts exist, diagnose EmptyDataKeyForExistingCiphertexts on the
    // very first refusal so the operator immediately sees the two-step recovery instructions.
    let existing_ciphertext_count = check_db_ciphertexts(db_path)?.map_or(0, |c| c.len());
    if existing_ciphertext_count > 0 && data_key_was_empty {
        return Err(FernetError::EmptyDataKeyForExistingCiphertexts {
            checked: existing_ciphertext_count,
            data_key_path,
        });
    }
    if !accept_unreadable && existing_ciphertext_count > 0 {
        return Err(FernetError::MissingKeyForExistingCiphertexts {
            checked: existing_ciphertext_count,
            data_key_path,
        });
    }

    // Mint a fresh key and persist to <data_dir>/.fernet_key with no-clobber (N4, mode 0600, fsynced).
    let key = FernetKey::generate()?;
    persist_or_load_minted_key_inner(
        data_key_path,
        key,
        allow_ephemeral,
        existing_ciphertext_count,
        warnings,
        fault,
    )
}

fn persist_or_load_minted_key_inner(
    data_key_path: PathBuf,
    key: FernetKey,
    allow_ephemeral: bool,
    existing_ciphertext_count: usize,
    mut warnings: Vec<String>,
    #[cfg(feature = "fault-injection")] fault: Option<KeyPublishFault>,
    #[cfg(not(feature = "fault-injection"))] fault: Option<()>,
) -> Result<ResolvedKey, FernetError> {
    match write_key_file_inner(&data_key_path, key.as_base64(), None, fault) {
        Ok(WriteKeyOutcome::Written) => Ok(ResolvedKey {
            key,
            source: KeySource::Generated,
            warnings,
            ephemeral: false,
            data_key_path,
            external_file_path: None,
            env_key_matches: false,
        }),
        Ok(WriteKeyOutcome::AlreadyExists) => {
            // Another process created .fernet_key concurrently (N4), or an empty .fernet_key was
            // left behind (CR #5): re-read it; preserve any valid key, repair only if confirmed
            // empty AND no ciphertexts exist (CR-3).
            let raw = read_key_file(&data_key_path).map_err(|e| FernetError::DataKeyUnusable {
                reason: e.to_string(),
            })?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                if existing_ciphertext_count > 0 {
                    return Err(FernetError::EmptyDataKeyForExistingCiphertexts {
                        checked: existing_ciphertext_count,
                        data_key_path,
                    });
                }
                match replace_empty_key_file_inner(&data_key_path, key.as_base64(), fault) {
                    Ok(WriteKeyOutcome::Written) => {
                        return Ok(ResolvedKey {
                            key,
                            source: KeySource::Generated,
                            warnings,
                            ephemeral: false,
                            data_key_path,
                            external_file_path: None,
                            env_key_matches: false,
                        });
                    }
                    Ok(WriteKeyOutcome::AlreadyExists) => {
                        // A concurrent writer populated .fernet_key while we staged the repair.
                        let raw2 = read_key_file(&data_key_path).map_err(|e| {
                            FernetError::DataKeyUnusable {
                                reason: e.to_string(),
                            }
                        })?;
                        let existing = FernetKey::from_base64(raw2.trim()).map_err(|_| {
                            FernetError::DataKeyUnusable {
                                reason: "not a valid Fernet key".to_owned(),
                            }
                        })?;
                        let parent = data_key_path.parent().unwrap_or_else(|| Path::new("."));
                        warn_if_existing_dir_sync_fails(parent, &mut warnings, fault);
                        return Ok(ResolvedKey {
                            key: existing,
                            source: KeySource::Data,
                            warnings,
                            ephemeral: false,
                            data_key_path,
                            external_file_path: None,
                            env_key_matches: false,
                        });
                    }
                    Err(reason) => return Err(FernetError::KeyPersistFailed { reason }),
                }
            }
            let existing =
                FernetKey::from_base64(trimmed).map_err(|_| FernetError::DataKeyUnusable {
                    reason: "not a valid Fernet key".to_owned(),
                })?;
            let parent = data_key_path.parent().unwrap_or_else(|| Path::new("."));
            warn_if_existing_dir_sync_fails(parent, &mut warnings, fault);
            Ok(ResolvedKey {
                key: existing,
                source: KeySource::Data,
                warnings,
                ephemeral: false,
                data_key_path,
                external_file_path: None,
                env_key_matches: false,
            })
        }
        Err(WriteKeyError::BeforePublish(_reason)) if allow_ephemeral => {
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
                external_file_path: None,
                env_key_matches: false,
            })
        }
        Err(WriteKeyError::BeforePublish(reason) | WriteKeyError::AfterPublishDirSync(reason)) => {
            Err(FernetError::KeyPersistFailed { reason })
        }
    }
}

fn warn_if_existing_dir_sync_fails(
    parent: &Path,
    warnings: &mut Vec<String>,
    #[cfg(feature = "fault-injection")] fault: Option<KeyPublishFault>,
    #[cfg(not(feature = "fault-injection"))] fault: Option<()>,
) {
    if let Err(reason) = sync_parent_dir_with_fault(parent, fault) {
        // The reason names the data directory, which can hold a credential: redact it before
        // it is kept or printed, as every other message naming that directory is.
        let reason = cashpilot_config::redact_message_naming_dir(&reason, parent);
        warnings.push(reason.clone());
        let _ = writeln!(io::stderr(), "cashpilot-store-server: warning: {reason}");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteKeyOutcome {
    Written,
    AlreadyExists,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WriteKeyError {
    BeforePublish(String),
    AfterPublishDirSync(String),
}

impl WriteKeyError {
    fn as_str(&self) -> &str {
        match self {
            Self::BeforePublish(msg) | Self::AfterPublishDirSync(msg) => msg,
        }
    }

    fn into_message(self) -> String {
        match self {
            Self::BeforePublish(msg) | Self::AfterPublishDirSync(msg) => msg,
        }
    }

    #[cfg(test)]
    fn contains(&self, pat: &str) -> bool {
        self.as_str().contains(pat)
    }
}

impl fmt::Display for WriteKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

fn random_tmp_key_path(parent: &Path) -> Result<PathBuf, String> {
    let mut rand_bytes = [0u8; 8];
    getrandom::fill(&mut rand_bytes).map_err(|_| "randomness unavailable".to_owned())?;
    let mut hex = String::with_capacity(16);
    for b in rand_bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(parent.join(format!(
        "{FERNET_KEY_FILENAME}.tmp.{}.{hex}",
        std::process::id()
    )))
}

/// Fault points for testing atomic key publication (CR #6, #7, F3, CR4; `fault-injection` feature only).
#[cfg(feature = "fault-injection")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPublishFault {
    /// Simulate a crash right after `hard_link` and before removing the temp file.
    CrashAfterLinkBeforeUnlink,
    /// Simulate a filesystem where `hard_link` returns EPERM/ENOTSUP (triggers F3 fallback).
    LinkUnsupported,
    /// Simulate a non-fallback publication failure (e.g. read-only filesystem).
    PublishFailed,
    /// Simulate a parent-directory open/sync failure (CR4).
    DirSyncFailed,
    /// Simulate `hard_link` returning ENOTSUP followed by a parent-directory sync failure (Item 3).
    LinkUnsupportedAndDirSyncFailed,
}

fn is_temp_or_staging_key_filename(name: &str) -> bool {
    let tmp_prefix = format!("{FERNET_KEY_FILENAME}.tmp.");
    let restore_tmp = format!("{FERNET_KEY_FILENAME}.restore.tmp");
    name.starts_with(&tmp_prefix) || name.eq_ignore_ascii_case(&restore_tmp)
}

fn has_temp_key_files(dir: &Path) -> bool {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return false,
        // R1-M5: If the directory cannot be scanned (e.g. mode 0300), treat staging copies as
        // unknown rather than absent so status never reports `outside: true` prematurely.
        Err(_) => return true,
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let name = entry.file_name();
        if is_temp_or_staging_key_filename(&name.to_string_lossy()) {
            match entry.file_type() {
                Ok(ft) if ft.is_file() => return true,
                Ok(_) => {}
                Err(_) => return true,
            }
        }
    }
    false
}

fn staging_file_matches_key(
    path: &Path,
    active_key: &FernetKey,
) -> Result<bool, cashpilot_config::secrets::FileError> {
    let raw = read_key_file(path)?;
    Ok(FernetKey::from_base64(raw.trim()).is_ok_and(|stored| stored == *active_key))
}

fn has_matching_temp_key_files(dir: &Path, active_key: &FernetKey) -> bool {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return false,
        // R1-M5: If the directory cannot be scanned (e.g. mode 0300), keep removable=true
        // so the operator can fix permissions and retry cleanup (which fails closed on scan).
        Err(_) => return true,
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let name = entry.file_name();
        if is_temp_or_staging_key_filename(&name.to_string_lossy()) {
            match entry.file_type() {
                Ok(ft) if ft.is_file() => match staging_file_matches_key(&entry.path(), active_key)
                {
                    Ok(true) => return true,
                    Ok(false) => {}
                    Err(cashpilot_config::secrets::FileError::Io(io::ErrorKind::NotFound)) => {}
                    // R3-B: An unreadable staging file is not a verified nonmatch; keep
                    // cleanup available for retry once permissions are fixed.
                    Err(_) => return true,
                },
                Ok(_) => {}
                Err(_) => return true,
            }
        }
    }
    false
}

/// Recursively scan `<data_dir>/backups/` for any retained copy of the active encryption key
/// (or unreadable key file / unscannable backup directory).
fn has_backup_key_copy(data_dir: &Path, active_key: &FernetKey) -> bool {
    let backups_dir = data_dir.join("backups");
    match fs::symlink_metadata(&backups_dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return false,
        Err(_) => return true,
        Ok(m) if !m.is_dir() => return false,
        Ok(_) => {}
    }
    scan_backup_dir_for_key(&backups_dir, active_key)
}

fn scan_backup_dir_for_key(dir: &Path, active_key: &FernetKey) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return true;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return true;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if scan_backup_dir_for_key(&path, active_key) {
                return true;
            }
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.eq_ignore_ascii_case(FERNET_KEY_FILENAME)
            || is_temp_or_staging_key_filename(&name_str)
        {
            match read_key_file(&path) {
                Ok(_) => {
                    if staging_file_matches_key(&path, active_key).unwrap_or(true) {
                        return true;
                    }
                }
                Err(_) => return true,
            }
        } else if meta.len() <= KEY_COPY_CANDIDATE_MAX_BYTES {
            // A key file kept under any other name (`CASHPILOT_ENCRYPTION_KEY_FILE` pointed at
            // `/data/key.txt` during the upgrade): compare small files by content. A file that
            // cannot be read counts as a copy, so `outside` is never claimed without proof.
            // Text that is not UTF-8 read fine and is not a key; only a failed read counts.
            match staging_file_matches_key(&path, active_key) {
                Ok(false)
                | Err(cashpilot_config::secrets::FileError::Io(io::ErrorKind::InvalidData)) => {}
                Ok(true) | Err(_) => return true,
            }
        }
    }
    false
}

/// The largest file the key resolver reads ([`read_key_file`]): a key with surrounding
/// whitespace up to that size is a key the resolver accepts, so it is a key copy too.
const KEY_COPY_CANDIDATE_MAX_BYTES: u64 = cashpilot_config::secrets::KEY_FILE_LIMIT;

fn cleanup_temp_key_files(dir: &Path, active_key: &FernetKey) -> Result<(), String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(format!(
                "could not scan {} for leftover staging key files ({}); fix directory permissions and retry cleanup",
                dir.display(),
                e.kind()
            ));
        }
    };
    let mut removed = false;
    let mut first_err: Option<String> = None;
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                first_err.get_or_insert_with(|| {
                    format!("could not read entry in {} ({})", dir.display(), e.kind())
                });
                continue;
            }
        };
        let name = entry.file_name();
        if is_temp_or_staging_key_filename(&name.to_string_lossy()) {
            let is_file = match entry.file_type() {
                Ok(ft) => ft.is_file(),
                Err(e) => {
                    first_err.get_or_insert_with(|| {
                        format!(
                            "could not inspect staging key file in {} ({})",
                            dir.display(),
                            e.kind()
                        )
                    });
                    continue;
                }
            };
            if is_file {
                match staging_file_matches_key(&entry.path(), active_key) {
                    Ok(true) => match fs::remove_file(entry.path()) {
                        Ok(()) => removed = true,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => {
                            first_err.get_or_insert_with(|| {
                                format!(
                                    "could not remove staging key file in {} ({})",
                                    dir.display(),
                                    e.kind()
                                )
                            });
                        }
                    },
                    Ok(false) => {}
                    Err(cashpilot_config::secrets::FileError::Io(io::ErrorKind::NotFound)) => {}
                    Err(e) => {
                        first_err.get_or_insert_with(|| {
                            format!(
                                "could not inspect staging key file in {} ({e})",
                                dir.display()
                            )
                        });
                    }
                }
            }
        }
    }
    #[cfg(unix)]
    if removed && let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = removed;
    if let Some(reason) = first_err {
        return Err(reason);
    }
    Ok(())
}

fn write_synced_temp_key(parent: &Path, encoded: &str) -> Result<PathBuf, String> {
    fs::create_dir_all(parent).map_err(|e| e.kind().to_string())?;
    let write_to = |target: &Path| -> io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(target)?;
        let res = (|| -> io::Result<()> {
            file.write_all(encoded.as_bytes())?;
            file.sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(target, fs::Permissions::from_mode(0o600))?;
            }
            Ok(())
        })();
        if res.is_err() {
            drop(file);
            let _ = fs::remove_file(target);
        }
        res
    };

    for _ in 0..8 {
        let candidate = random_tmp_key_path(parent)?;
        match write_to(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "failed to write temp key in {}: {}",
                    parent.display(),
                    e.kind()
                ));
            }
        }
    }
    Err(format!(
        "failed to allocate unique temp key in {}: {}",
        parent.display(),
        io::ErrorKind::AlreadyExists
    ))
}

/// Write a secret key file with no-clobber semantics (N4, m2, CR #6, #7):
/// write a randomly-named temp file with mode 0600, fsync it, `hard_link` into place (failing with
/// `AlreadyExists` rather than overwriting), unlink the temp file, then fsync parent dir.
/// Never creates the final `.fernet_key` name before the complete key is fsynced.
#[cfg(test)]
fn write_key_file(path: &Path, encoded: &str) -> Result<WriteKeyOutcome, String> {
    write_key_file_inner(path, encoded, None, None).map_err(WriteKeyError::into_message)
}

#[cfg(feature = "fault-injection")]
#[allow(dead_code)]
pub(crate) fn write_key_file_with_fault(
    path: &Path,
    encoded: &str,
    fault: Option<KeyPublishFault>,
) -> Result<(), String> {
    write_key_file_inner(path, encoded, None, fault)
        .map(|_| ())
        .map_err(WriteKeyError::into_message)
}

/// CR-4: Fsync the parent directory on Unix and propagate open/sync failures so we never report
/// a durable key when directory sync failed. Any visible key file is preserved on disk for retry.
fn sync_parent_dir_with_fault(
    parent: &Path,
    #[cfg(feature = "fault-injection")] fault: Option<KeyPublishFault>,
    #[cfg(not(feature = "fault-injection"))] _fault: Option<()>,
) -> Result<(), String> {
    #[cfg(feature = "fault-injection")]
    if matches!(
        fault,
        Some(KeyPublishFault::DirSyncFailed | KeyPublishFault::LinkUnsupportedAndDirSyncFailed)
    ) {
        return Err(format!(
            "failed to fsync directory {} (fault-injected): key file was preserved; retry to confirm durability",
            parent.display()
        ));
    }
    #[cfg(unix)]
    {
        let dir = fs::File::open(parent).map_err(|e| {
            format!(
                "failed to open directory {} for sync ({}): key file was preserved; retry after fixing directory permissions",
                parent.display(),
                e.kind()
            )
        })?;
        dir.sync_all().map_err(|e| {
            format!(
                "failed to fsync directory {} ({}): key file was preserved; retry to confirm durability",
                parent.display(),
                e.kind()
            )
        })?;
    }
    #[cfg(not(unix))]
    let _ = parent;
    Ok(())
}

fn write_key_file_inner(
    path: &Path,
    encoded: &str,
    held_lock: Option<&fs::File>,
    #[cfg(feature = "fault-injection")] fault: Option<KeyPublishFault>,
    #[cfg(not(feature = "fault-injection"))] fault: Option<()>,
) -> Result<WriteKeyOutcome, WriteKeyError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp_path = write_synced_temp_key(parent, encoded).map_err(|reason| {
        WriteKeyError::BeforePublish(format!(
            "failed to stage key file {} ({reason}): check directory permissions",
            path.display()
        ))
    })?;

    #[cfg(feature = "fault-injection")]
    let link_res: io::Result<()> = match fault {
        Some(
            KeyPublishFault::LinkUnsupported | KeyPublishFault::LinkUnsupportedAndDirSyncFailed,
        ) => Err(io::Error::from(io::ErrorKind::Unsupported)),
        Some(KeyPublishFault::PublishFailed) => {
            Err(io::Error::from(io::ErrorKind::ReadOnlyFilesystem))
        }
        _ => fs::hard_link(&tmp_path, path),
    };
    #[cfg(not(feature = "fault-injection"))]
    let link_res: io::Result<()> = fs::hard_link(&tmp_path, path);

    match link_res {
        Ok(()) => {
            #[cfg(feature = "fault-injection")]
            if fault == Some(KeyPublishFault::CrashAfterLinkBeforeUnlink) {
                return Ok(WriteKeyOutcome::Written);
            }
            let _ = fs::remove_file(&tmp_path);
            sync_parent_dir_with_fault(parent, fault)
                .map_err(WriteKeyError::AfterPublishDirSync)?;
            Ok(WriteKeyOutcome::Written)
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&tmp_path);
            Ok(WriteKeyOutcome::AlreadyExists)
        }
        // F3: On filesystems without hard-link support (EPERM/ENOTSUP), fall back to a
        // locked no-replace rename so we still never clobber an existing key or expose a partial one.
        // If the caller already holds `.fernet_key.lock`, reuse it instead of re-locking (which
        // would self-deadlock on flock).
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported
            ) =>
        {
            let _acquired_lock = if held_lock.is_some() {
                None
            } else {
                match lock_fernet_key_file(parent) {
                    Ok(l) => Some(l),
                    Err(lock_err) => {
                        let _ = fs::remove_file(&tmp_path);
                        return Err(WriteKeyError::BeforePublish(format!(
                            "failed to publish key file {} after hard-link fallback ({lock_err})",
                            path.display()
                        )));
                    }
                }
            };
            match fs::symlink_metadata(path) {
                Ok(_) => {
                    let _ = fs::remove_file(&tmp_path);
                    Ok(WriteKeyOutcome::AlreadyExists)
                }
                Err(meta_err) if meta_err.kind() == io::ErrorKind::NotFound => {
                    if let Err(rename_err) = fs::rename(&tmp_path, path) {
                        let _ = fs::remove_file(&tmp_path);
                        return Err(WriteKeyError::BeforePublish(format!(
                            "failed to publish key file {} via no-replace rename ({}): check directory permissions",
                            path.display(),
                            rename_err.kind()
                        )));
                    }
                    sync_parent_dir_with_fault(parent, fault)
                        .map_err(WriteKeyError::AfterPublishDirSync)?;
                    Ok(WriteKeyOutcome::Written)
                }
                Err(meta_err) => {
                    let _ = fs::remove_file(&tmp_path);
                    Err(WriteKeyError::BeforePublish(format!(
                        "failed to inspect key file {} ({}): check directory permissions",
                        path.display(),
                        meta_err.kind()
                    )))
                }
            }
        }
        // CR #7 / F3: never fall back to creating `path` before writing the key; return an
        // actionable error naming the target path.
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            Err(WriteKeyError::BeforePublish(format!(
                "failed to publish key file {} ({}): check directory permissions and filesystem support",
                path.display(),
                err.kind()
            )))
        }
    }
}

/// Acquire an exclusive advisory lock on `<parent>/.fernet_key.lock` to serialize
/// empty-key replacement across concurrent processes/threads (F1).
fn lock_fernet_key_file(parent: &Path) -> Result<fs::File, String> {
    let lock_path = parent.join(format!("{FERNET_KEY_FILENAME}.lock"));
    let mut opts = fs::OpenOptions::new();
    opts.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let lock_file = opts
        .open(&lock_path)
        .map_err(|e| format!("failed to open {}: {}", lock_path.display(), e.kind()))?;
    lock_file
        .lock()
        .map_err(|e| format!("failed to lock {}: {}", lock_path.display(), e.kind()))?;
    Ok(lock_file)
}

/// Atomically replace a confirmed-empty `.fernet_key` file (CR #5, F1) after the DB check has passed.
/// Takes an exclusive flock on `.fernet_key.lock` around check-empty + write + rename so two
/// concurrent starters cannot clobber each other's newly generated key.
fn replace_empty_key_file_inner(
    path: &Path,
    encoded: &str,
    #[cfg(feature = "fault-injection")] fault: Option<KeyPublishFault>,
    #[cfg(not(feature = "fault-injection"))] fault: Option<()>,
) -> Result<WriteKeyOutcome, String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let lock = lock_fernet_key_file(parent)?;

    match read_key_file(path) {
        Ok(raw) if !raw.trim().is_empty() => return Ok(WriteKeyOutcome::AlreadyExists),
        Ok(_) => {}
        Err(cashpilot_config::secrets::FileError::Io(io::ErrorKind::NotFound)) => {
            // Another process unlinked the empty file; publish with no-clobber while keeping our lock.
            return write_key_file_inner(path, encoded, Some(&lock), fault)
                .map_err(WriteKeyError::into_message);
        }
        Err(_) => {
            return Err(format!(
                "existing key file {} is unreadable",
                path.display()
            ));
        }
    }

    let tmp_path = write_synced_temp_key(parent, encoded)?;
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to replace {}: {}",
            path.display(),
            err.kind()
        ));
    }
    sync_parent_dir_with_fault(parent, fault)?;
    Ok(WriteKeyOutcome::Written)
}

/// Shared predicate (F8): returns `true` when `<data_dir>/.fernet_key` is absent or empty
/// (0 bytes or whitespace-only), matching `resolve_fernet_key_for_db`'s `raw.trim().is_empty()`.
///
/// It uses the resolver's own rule, so both agree on when a key is minted: `exists()` follows
/// a symlink (a dangling link reads as absent), and `read_key_file` follows it too, so a
/// symlink to a whitespace-only file reads as empty. An unreadable key never reads as empty.
fn is_data_key_absent_or_empty(data_key_path: &Path) -> bool {
    if !data_key_path.exists() {
        return true;
    }
    read_key_file(data_key_path)
        .map(|raw| raw.trim().is_empty())
        .unwrap_or(false)
}

/// Returns `true` if `resolve_fernet_key_for_db` would mint a brand-new `.fernet_key`
/// (i.e. neither `CASHPILOT_ENCRYPTION_KEY_FILE`, nor `CASHPILOT_ENCRYPTION_KEY`, nor a
/// non-empty `<data_dir>/.fernet_key` is present). Used by `ServerStore::open` so a blank
/// install creates its 0-file `pre-4.0.0` backup BEFORE minting a new key.
pub(crate) fn will_mint_new_key(
    data_dir: &Path,
    key_file_env: Option<&Path>,
    key_env: Option<&str>,
) -> bool {
    if key_file_env.is_some_and(|p| !p.as_os_str().is_empty()) {
        return false;
    }
    if key_env.map(str::trim).is_some_and(|s| !s.is_empty()) {
        return false;
    }
    is_data_key_absent_or_empty(&data_dir.join(FERNET_KEY_FILENAME))
}

/// Read-only preflight check before minting a new key: refuses if `db_path` exists and
/// holds stored `enc:` ciphertexts (unless `accept_unreadable` is true).
pub(crate) fn preflight_no_ciphertexts_before_mint(
    data_dir: &Path,
    db_path: &Path,
    accept_unreadable: bool,
) -> Result<(), FernetError> {
    if let Some(ciphertexts) = check_db_ciphertexts(db_path)?
        && !ciphertexts.is_empty()
        && !accept_unreadable
    {
        let data_key_path = data_dir.join(FERNET_KEY_FILENAME);
        let checked = ciphertexts.len();
        if data_key_path.exists() {
            return Err(FernetError::EmptyDataKeyForExistingCiphertexts {
                checked,
                data_key_path,
            });
        }
        return Err(FernetError::MissingKeyForExistingCiphertexts {
            checked,
            data_key_path,
        });
    }
    Ok(())
}

/// Inspect `db_path` for stored `enc:` ciphertexts.
/// - Returns `Ok(None)` ONLY when `db_path` definitely does not exist (`NotFound`).
/// - Rejects symlinks and non-regular files (FIFOs, sockets, devices, directories) BEFORE opening (CR #8, A3).
/// - Returns `Err(FernetError::DatabaseCheckFailed)` when `db_path` exists (or stat fails) and
///   cannot be opened or scanned ("can't tell -> refuse", N1).
fn check_db_ciphertexts(db_path: &Path) -> Result<Option<Vec<String>>, FernetError> {
    let smeta = match fs::symlink_metadata(db_path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(FernetError::DatabaseCheckFailed {
                sqlite: SqliteErrorKind {
                    code: None,
                    extended: None,
                    os_kind: Some(e.kind()),
                },
            });
        }
        Ok(m) => m,
    };
    if smeta.file_type().is_symlink() || !smeta.file_type().is_file() {
        return Err(FernetError::DatabaseCheckFailed {
            sqlite: SqliteErrorKind {
                code: Some(rusqlite::ErrorCode::CannotOpen),
                extended: None,
                os_kind: Some(io::ErrorKind::InvalidInput),
            },
        });
    }
    let conn =
        Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| {
            FernetError::DatabaseCheckFailed {
                sqlite: SqliteErrorKind::from_error_for_path(&e, db_path),
            }
        })?;
    let ciphertexts =
        collect_stored_ciphertexts(&conn).map_err(|e| FernetError::DatabaseCheckFailed {
            sqlite: SqliteErrorKind::from(&e),
        })?;
    Ok(Some(ciphertexts))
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
/// Refuses if an existing database cannot be opened or scanned ("can't tell -> refuse", N1).
pub fn verify_encryption_key_matches(
    db_path: &Path,
    resolved: &ResolvedKey,
    accept_unreadable: bool,
) -> Result<KeyVerifyOutcome, FernetError> {
    let Some(ciphertexts) = check_db_ciphertexts(db_path)? else {
        return Ok(KeyVerifyOutcome::NoneStored);
    };
    verify_ciphertexts_with_key(&ciphertexts, resolved, accept_unreadable)
}

/// Verify that `resolved.key` decrypts at least one stored ciphertext on an already-open
/// SQLite connection (used by `ServerStore::finish_open` so a replaced database cannot bypass
/// key verification).
pub(crate) fn verify_encryption_key_matches_conn(
    conn: &Connection,
    resolved: &ResolvedKey,
    accept_unreadable: bool,
) -> Result<KeyVerifyOutcome, FernetError> {
    let ciphertexts =
        collect_stored_ciphertexts(conn).map_err(|e| FernetError::DatabaseCheckFailed {
            sqlite: SqliteErrorKind::from(&e),
        })?;
    verify_ciphertexts_with_key(&ciphertexts, resolved, accept_unreadable)
}

fn verify_ciphertexts_with_key(
    ciphertexts: &[String],
    resolved: &ResolvedKey,
    accept_unreadable: bool,
) -> Result<KeyVerifyOutcome, FernetError> {
    if ciphertexts.is_empty() {
        return Ok(KeyVerifyOutcome::NoneStored);
    }
    for value in ciphertexts {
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
    // R3-C: Do not auto-unlink `resolved.data_key_path` on mismatch; return `KeyMismatch` and
    // leave the file on disk for explicit operator recovery so a concurrent rename can never be
    // deleted by stale ownership checks.
    Err(FernetError::KeyMismatch {
        checked,
        source: resolved.source,
        generated_removed: false,
    })
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn value_ref_utf8(v: ValueRef<'_>) -> Option<&str> {
    match v {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => std::str::from_utf8(bytes).ok(),
        _ => None,
    }
}

/// Collect every `enc:` value (TEXT or UTF-8 BLOB, CR-7) in `*_enc`, `*_encrypted`, and secret
/// `config` rows. Non-UTF-8/INTEGER/NULL values are skipped rather than failing open (m3).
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
                    "SELECT key, {quoted_col} FROM {quoted_table} WHERE {quoted_col} IS NOT NULL"
                ))?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let Some(key) = value_ref_utf8(row.get_ref(0)?) else {
                        continue;
                    };
                    let Some(val) = value_ref_utf8(row.get_ref(1)?) else {
                        continue;
                    };
                    if !crate::upgrade::INERT_CONFIG_KEYS.contains(&key)
                        && is_secret_config_key(key)
                        && val.starts_with(ENC_PREFIX)
                    {
                        out.push(val.to_owned());
                    }
                }
            } else {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {quoted_col} FROM {quoted_table} WHERE {quoted_col} IS NOT NULL"
                ))?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let Some(val) = value_ref_utf8(row.get_ref(0)?) else {
                        continue;
                    };
                    if val.starts_with(ENC_PREFIX) {
                        out.push(val.to_owned());
                    }
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// N4: write_key_file never clobbers an existing .fernet_key (returns AlreadyExists).
    #[test]
    fn n4_write_key_file_never_clobbers_existing_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FERNET_KEY_FILENAME);
        let first = FernetKey::generate().unwrap();
        let second = FernetKey::generate().unwrap();

        assert!(matches!(
            write_key_file(&path, first.as_base64()).unwrap(),
            WriteKeyOutcome::Written
        ));
        assert_eq!(
            write_key_file(&path, second.as_base64()).unwrap(),
            WriteKeyOutcome::AlreadyExists
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), first.as_base64());
    }

    /// Item 1: A stale `.fernet_key.tmp.<pid>.0` left by a crashed container start must not block
    /// minting a new key on the next start (same PID in containers).
    #[test]
    fn stale_tmp_key_file_does_not_block_key_minting() {
        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join(format!(
            "{FERNET_KEY_FILENAME}.tmp.{}.0",
            std::process::id()
        ));
        fs::write(&stale, "stale-leftover").unwrap();

        let db_path = dir.path().join("cashpilot.db");
        let resolved =
            resolve_fernet_key_for_db(dir.path(), &db_path, None, None, false, false).unwrap();
        assert_eq!(resolved.source, KeySource::Generated);
        assert!(dir.path().join(FERNET_KEY_FILENAME).is_file());
    }

    /// Item 2 (N4): When another process creates `.fernet_key` (K1) between the existence check
    /// and link, we must re-read and return K1 without clobbering K1's file on disk.
    #[test]
    fn n4_concurrent_mint_rereads_existing_key_without_clobbering() {
        let dir = tempfile::tempdir().unwrap();
        let data_key_path = dir.path().join(FERNET_KEY_FILENAME);
        let k1 = FernetKey::generate().unwrap();
        let k2 = FernetKey::generate().unwrap();
        assert_ne!(k1, k2);

        fs::write(&data_key_path, k1.as_base64()).unwrap();

        let resolved =
            persist_or_load_minted_key_inner(data_key_path.clone(), k2, false, 0, Vec::new(), None)
                .unwrap();
        assert_eq!(resolved.source, KeySource::Data);
        assert_eq!(
            resolved.key, k1,
            "must return existing K1, not newly minted K2"
        );
        assert_eq!(
            fs::read_to_string(&data_key_path).unwrap(),
            k1.as_base64(),
            "existing K1 file must remain byte-unchanged"
        );
    }

    /// CR #6 & #7: Fault-inject key publication:
    /// (a) CrashAfterLinkBeforeUnlink leaves a .fernet_key.tmp.* copy -> encryption_key_status
    ///     must NOT report `outside == true`, and remove_data_folder_key removes the leftover too.
    /// (b) LinkUnsupported returns Err WITHOUT creating `.fernet_key` (never publishes partial).
    #[cfg(feature = "fault-injection")]
    #[test]
    fn cr6_cr7_key_publication_fault_injection() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let key = FernetKey::generate().unwrap();
        let ext_file = dir.path().join("external.key");
        fs::write(&ext_file, key.as_base64()).unwrap();

        // (a) Simulate crash right after hard_link and before temp unlink
        let data_key = data_dir.join(FERNET_KEY_FILENAME);
        write_key_file_with_fault(
            &data_key,
            key.as_base64(),
            Some(KeyPublishFault::CrashAfterLinkBeforeUnlink),
        )
        .unwrap();
        assert!(data_key.is_file());
        assert!(has_temp_key_files(&data_dir));

        let db_path = data_dir.join("cashpilot.db");
        let resolved =
            resolve_fernet_key_for_db(&data_dir, &db_path, Some(&ext_file), None, false, false)
                .unwrap();
        // Even if .fernet_key were removed manually while a .fernet_key.tmp.* copy remains,
        // encryption_key_status must NOT report `outside == true`.
        fs::remove_file(&data_key).unwrap();
        assert!(
            !encryption_key_status(&resolved).outside,
            "outside must be false while a .fernet_key.tmp.* copy remains in data_dir"
        );
        // Restore .fernet_key and remove via remove_data_folder_key -> cleans leftover temp too!
        fs::write(&data_key, key.as_base64()).unwrap();
        remove_data_folder_key(&resolved).unwrap();
        assert!(!data_key.exists());
        assert!(!has_temp_key_files(&data_dir));
        assert!(encryption_key_status(&resolved).outside);

        // (b) PublishFailed returns an actionable error naming the path without creating .fernet_key
        let dir2 = tempfile::tempdir().unwrap();
        let data_key2 = dir2.path().join(FERNET_KEY_FILENAME);
        let err = write_key_file_with_fault(
            &data_key2,
            key.as_base64(),
            Some(KeyPublishFault::PublishFailed),
        )
        .unwrap_err();
        assert!(
            err.contains(&data_key2.display().to_string()),
            "publish failure must name target path, got: {err}"
        );
        assert!(
            !data_key2.exists(),
            ".fernet_key must never be created when atomic publication fails"
        );
        assert!(!has_temp_key_files(dir2.path()));
    }

    /// F3: When `hard_link` returns EPERM/ENOTSUP, fall back to a locked no-replace rename;
    /// on other errors, return an actionable error naming the target path without creating it.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn f3_hard_link_unsupported_falls_back_to_no_replace_rename_and_errors_name_path() {
        let dir = tempfile::tempdir().unwrap();
        let data_key = dir.path().join(FERNET_KEY_FILENAME);
        let k1 = FernetKey::generate().unwrap();
        let k2 = FernetKey::generate().unwrap();

        // 1. Empty dir + LinkUnsupported -> falls back to locked no-replace rename and writes k1
        let outcome = write_key_file_inner(
            &data_key,
            k1.as_base64(),
            None,
            Some(KeyPublishFault::LinkUnsupported),
        )
        .expect("LinkUnsupported must fall back to no-replace rename");
        assert!(matches!(outcome, WriteKeyOutcome::Written));
        assert_eq!(fs::read_to_string(&data_key).unwrap(), k1.as_base64());
        assert!(!has_temp_key_files(dir.path()));

        // 2. Existing key + LinkUnsupported -> must NOT replace existing k1
        let outcome2 = write_key_file_inner(
            &data_key,
            k2.as_base64(),
            None,
            Some(KeyPublishFault::LinkUnsupported),
        )
        .expect("existing key under fallback must return AlreadyExists");
        assert_eq!(outcome2, WriteKeyOutcome::AlreadyExists);
        assert_eq!(
            fs::read_to_string(&data_key).unwrap(),
            k1.as_base64(),
            "no-replace fallback must preserve existing key"
        );
        assert!(!has_temp_key_files(dir.path()));

        // 3. Non-fallback failure -> actionable error names target path without creating it
        let dir2 = tempfile::tempdir().unwrap();
        let blocked_key = dir2.path().join(FERNET_KEY_FILENAME);
        let err = write_key_file_inner(
            &blocked_key,
            k1.as_base64(),
            None,
            Some(KeyPublishFault::PublishFailed),
        )
        .unwrap_err();
        assert!(
            err.contains(&blocked_key.display().to_string()),
            "error must name target path, got: {err}"
        );
        assert!(!blocked_key.exists());
        assert!(!has_temp_key_files(dir2.path()));
    }

    /// Regression test for self-deadlock: if `.fernet_key` was empty and then unlinked before
    /// `replace_empty_key_file` reaches `read_key_file` (`NotFound`), AND `hard_link` fails with
    /// `LinkUnsupported`, the F3 fallback must NOT re-lock `.fernet_key.lock` on a new fd.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn f3_replace_empty_key_file_not_found_with_link_unsupported_does_not_deadlock() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let data_key = dir.path().join(FERNET_KEY_FILENAME);
        // Simulate an empty .fernet_key that was removed just before the NotFound branch.
        fs::write(&data_key, "").unwrap();
        fs::remove_file(&data_key).unwrap();

        let key = FernetKey::generate().unwrap();
        let encoded = key.as_base64().to_owned();
        let path_clone = data_key.clone();

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let res = replace_empty_key_file_inner(
                &path_clone,
                &encoded,
                Some(KeyPublishFault::LinkUnsupported),
            );
            let _ = tx.send(res);
        });

        let outcome = rx
            .recv_timeout(Duration::from_secs(10))
            .expect(
                "replace_empty_key_file deadlocked when NotFound fell back under LinkUnsupported",
            )
            .expect("replace_empty_key_file should succeed via locked no-replace rename");
        assert!(matches!(outcome, WriteKeyOutcome::Written));
        assert_eq!(fs::read_to_string(&data_key).unwrap(), key.as_base64());
        assert!(!has_temp_key_files(dir.path()));
    }

    /// CR-4: If opening or syncing the parent directory fails on Unix (e.g. mode 0300 dir),
    /// key publication must NOT report `Written`; it returns an error while preserving the key.
    #[cfg(unix)]
    #[test]
    fn cr4_dir_sync_failure_propagates_error_and_preserves_visible_key() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("restricted");
        fs::create_dir(&sub).unwrap();
        let data_key = sub.join(FERNET_KEY_FILENAME);
        let key = FernetKey::generate().unwrap();

        // Mode 0300 allows creating/linking files inside `sub` but denies File::open(&sub) for sync
        // (for non-root users). Skip only if the runner can still open a 0300 directory (e.g. root).
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o300)).unwrap();
        let can_open_dir = fs::File::open(&sub).is_ok();
        if can_open_dir {
            let _ = fs::set_permissions(&sub, fs::Permissions::from_mode(0o700));
            return;
        }

        let res = write_key_file(&data_key, key.as_base64());
        let _ = fs::set_permissions(&sub, fs::Permissions::from_mode(0o700));

        assert!(
            res.is_err(),
            "dir open/sync failure must propagate Err, got {res:?}"
        );
        assert_eq!(
            fs::read_to_string(&data_key).unwrap(),
            key.as_base64(),
            "published key file must be preserved on disk for retry"
        );
    }

    /// Item 2 (CR4 retry): Loading an existing `.fernet_key` tries `sync_parent_dir`, logs a
    /// warning (path only, never the key), and STILL returns `Ok(ResolvedKey)` when dir sync fails.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn item2_existing_key_load_warns_and_continues_on_dir_sync_failure() {
        let dir = tempfile::tempdir().unwrap();
        let data_key = dir.path().join(FERNET_KEY_FILENAME);
        let db_path = dir.path().join("cashpilot.db");
        let key = FernetKey::generate().unwrap();
        fs::write(&data_key, key.as_base64()).unwrap();

        let resolved = resolve_fernet_key_for_db_inner(
            dir.path(),
            &db_path,
            None,
            None,
            false,
            false,
            Some(KeyPublishFault::DirSyncFailed),
        )
        .expect("loading existing key must not hard-fail on dir sync failure");
        assert_eq!(resolved.source, KeySource::Data);
        assert_eq!(resolved.key, key);
        assert!(
            resolved
                .warnings
                .iter()
                .any(|w| w.contains(&dir.path().display().to_string())
                    && !w.contains(key.as_base64())),
            "expected warning naming data dir path without key material, got {:?}",
            resolved.warnings
        );
    }

    /// Item 3a: When `sync_parent_dir` fails at the rename fallback (`hard_link` ENOTSUP),
    /// `persist_or_load_minted_key_inner` must propagate `KeyPersistFailed` while preserving the key.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn item3_rename_fallback_dir_sync_failure_propagates_key_persist_failed() {
        let dir = tempfile::tempdir().unwrap();
        let data_key = dir.path().join(FERNET_KEY_FILENAME);
        let key = FernetKey::generate().unwrap();

        let err = persist_or_load_minted_key_inner(
            data_key.clone(),
            key.clone(),
            false,
            0,
            Vec::new(),
            Some(KeyPublishFault::LinkUnsupportedAndDirSyncFailed),
        )
        .unwrap_err();
        assert!(
            matches!(err, FernetError::KeyPersistFailed { .. }),
            "rename fallback dir sync failure must propagate KeyPersistFailed, got {err:?}"
        );
        assert_eq!(
            fs::read_to_string(&data_key).unwrap(),
            key.as_base64(),
            "visible key must be preserved on disk for retry"
        );
    }

    /// Item 3b: When `sync_parent_dir` fails at empty-key replacement (`replace_empty_key_file_inner`),
    /// `persist_or_load_minted_key_inner` must propagate `KeyPersistFailed` while preserving the key.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn item3_replace_empty_key_dir_sync_failure_propagates_key_persist_failed() {
        let dir = tempfile::tempdir().unwrap();
        let data_key = dir.path().join(FERNET_KEY_FILENAME);
        fs::write(&data_key, "").unwrap();
        let key = FernetKey::generate().unwrap();

        let err = persist_or_load_minted_key_inner(
            data_key.clone(),
            key.clone(),
            false,
            0,
            Vec::new(),
            Some(KeyPublishFault::DirSyncFailed),
        )
        .unwrap_err();
        assert!(
            matches!(err, FernetError::KeyPersistFailed { .. }),
            "empty-key replace dir sync failure must propagate KeyPersistFailed, got {err:?}"
        );
        assert_eq!(
            fs::read_to_string(&data_key).unwrap(),
            key.as_base64(),
            "visible replaced key must be preserved on disk for retry"
        );
    }

    /// R1-M6: Both `AlreadyExists` reload branches must check directory durability and record a
    /// warning when directory sync fails (instead of silently returning a persistent key).
    #[cfg(unix)]
    #[test]
    fn r1_m6_concurrent_winner_reload_checks_dir_sync_and_warns() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("restricted");
        fs::create_dir(&sub).unwrap();
        let data_key = sub.join(FERNET_KEY_FILENAME);
        let winner_key = FernetKey::generate().unwrap();
        let loser_key = FernetKey::generate().unwrap();
        fs::write(&data_key, winner_key.as_base64()).unwrap();

        fs::set_permissions(&sub, fs::Permissions::from_mode(0o300)).unwrap();
        if fs::File::open(&sub).is_ok() {
            let _ = fs::set_permissions(&sub, fs::Permissions::from_mode(0o700));
            return;
        }

        let resolved = persist_or_load_minted_key_inner(
            data_key.clone(),
            loser_key,
            false,
            0,
            Vec::new(),
            None,
        );
        let _ = fs::set_permissions(&sub, fs::Permissions::from_mode(0o700));

        let resolved = resolved.expect("concurrent winner reload must succeed with warning");
        assert_eq!(resolved.source, KeySource::Data);
        assert_eq!(resolved.key, winner_key);
        assert!(
            resolved
                .warnings
                .iter()
                .any(|w| w.contains(&sub.display().to_string())
                    && !w.contains(winner_key.as_base64())),
            "concurrent winner reload must warn on dir-sync failure, got {:?}",
            resolved.warnings
        );
    }

    /// R1-M7: When key publication succeeds (file is visible on disk) and only parent directory
    /// sync fails, `allow_ephemeral=true` must NOT fall back to an ephemeral key; it must return
    /// `KeyPersistFailed` and preserve the published key for retry. Pre-publication failures still
    /// fall back to ephemeral when `allow_ephemeral=true`.
    #[cfg(unix)]
    #[test]
    fn r1_m7_dir_sync_failure_after_publish_does_not_fallback_to_ephemeral() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("restricted");
        fs::create_dir(&sub).unwrap();
        let data_key = sub.join(FERNET_KEY_FILENAME);
        let key = FernetKey::generate().unwrap();

        fs::set_permissions(&sub, fs::Permissions::from_mode(0o300)).unwrap();
        if fs::File::open(&sub).is_ok() {
            let _ = fs::set_permissions(&sub, fs::Permissions::from_mode(0o700));
            return;
        }

        let res = persist_or_load_minted_key_inner(
            data_key.clone(),
            key.clone(),
            true,
            0,
            Vec::new(),
            None,
        );
        let _ = fs::set_permissions(&sub, fs::Permissions::from_mode(0o700));

        assert!(
            matches!(res, Err(FernetError::KeyPersistFailed { .. })),
            "post-publication dir-sync failure must return KeyPersistFailed even with allow_ephemeral=true, got {res:?}"
        );
        assert_eq!(
            fs::read_to_string(&data_key).unwrap(),
            key.as_base64(),
            "published key file must be preserved on disk for retry"
        );

        // Pre-publication failure (read-only directory) with allow_ephemeral=true still falls back
        let ro_sub = dir.path().join("readonly");
        fs::create_dir(&ro_sub).unwrap();
        let ro_key_path = ro_sub.join(FERNET_KEY_FILENAME);
        fs::set_permissions(&ro_sub, fs::Permissions::from_mode(0o500)).unwrap();
        let ro_res =
            persist_or_load_minted_key_inner(ro_key_path.clone(), key, true, 0, Vec::new(), None);
        let _ = fs::set_permissions(&ro_sub, fs::Permissions::from_mode(0o700));
        let ro_resolved =
            ro_res.expect("pre-publication failure with allow_ephemeral=true must fall back");
        assert!(ro_resolved.ephemeral);
        assert!(!ro_key_path.exists());
    }

    /// R1-N13: Existing-key dir-sync failure records warning in `ResolvedKey.warnings` and returns
    /// the key even when stderr is a closed pipe (non-panicking diagnostic write).
    #[cfg(unix)]
    #[test]
    fn r1_n13_existing_key_dir_sync_warning_survives_broken_stderr() {
        use std::os::unix::fs::PermissionsExt;

        const CHILD_ENV: &str = "CASHPILOT_TEST_BROKEN_STDERR_N13";
        if std::env::var_os(CHILD_ENV).is_none() {
            let exe = std::env::current_exe().unwrap();
            let mut child = std::process::Command::new(exe)
                .args([
                    "--exact",
                    "fernet::tests::r1_n13_existing_key_dir_sync_warning_survives_broken_stderr",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            // Close the read end of stderr before releasing the child via stdin EOF.
            drop(child.stderr.take());
            drop(child.stdin.take());
            let output = child.wait_with_output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "dir-sync warning must survive a closed stderr pipe without panicking (status={:?}, stdout={stdout})",
                output.status
            );
            assert!(
                stdout.contains("1 passed"),
                "subprocess must execute the exact test: {stdout}"
            );
            return;
        }

        let mut sync_buf = Vec::new();
        let _ = io::Read::read_to_end(&mut io::stdin(), &mut sync_buf);

        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("restricted");
        fs::create_dir(&sub).unwrap();
        let data_key = sub.join(FERNET_KEY_FILENAME);
        let db_path = sub.join("cashpilot.db");
        let key = FernetKey::generate().unwrap();
        fs::write(&data_key, key.as_base64()).unwrap();

        fs::set_permissions(&sub, fs::Permissions::from_mode(0o300)).unwrap();
        if fs::File::open(&sub).is_ok() {
            let _ = fs::set_permissions(&sub, fs::Permissions::from_mode(0o700));
            return;
        }

        let resolved = resolve_fernet_key_for_db(&sub, &db_path, None, None, false, false);
        let _ = fs::set_permissions(&sub, fs::Permissions::from_mode(0o700));

        let resolved = resolved.expect("existing key load must succeed when dir sync fails");
        assert_eq!(resolved.source, KeySource::Data);
        assert_eq!(resolved.key, key);
        assert!(!resolved.warnings.is_empty());
    }
    /// CodeRabbit (#1451, fernet.rs:1544): a `.fernet_key` symlink to a whitespace-only file
    /// is empty for the resolver (it follows the link and mints), so the backup-before-mint
    /// predicate must say the same, and the backup is taken before the key is minted.
    #[cfg(unix)]
    #[test]
    fn cr_symlinked_whitespace_data_key_counts_as_empty_like_the_resolver() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("blank-key");
        fs::write(&target, b"  \n").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(FERNET_KEY_FILENAME)).unwrap();
        assert!(will_mint_new_key(dir.path(), None, None));
        // A dangling link is absent for `exists()`, so the resolver mints there too.
        let dangling = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            dangling.path().join("missing"),
            dangling.path().join(FERNET_KEY_FILENAME),
        )
        .unwrap();
        assert!(will_mint_new_key(dangling.path(), None, None));
        // A valid key is never "empty".
        let valid = tempfile::tempdir().unwrap();
        fs::write(
            valid.path().join(FERNET_KEY_FILENAME),
            FernetKey::generate().unwrap().as_base64(),
        )
        .unwrap();
        assert!(!will_mint_new_key(valid.path(), None, None));
    }

    /// CodeRabbit (#1451, fernet.rs:1164): a retained key copy under a custom filename (from
    /// `CASHPILOT_ENCRYPTION_KEY_FILE=/data/key.txt` at upgrade time) is still found. Other
    /// small files are not mistaken for it.
    #[test]
    fn cr_backup_key_copy_under_custom_name_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let key = FernetKey::generate().unwrap();
        let snap = dir.path().join("backups").join("pre-4.0.0");
        fs::create_dir_all(&snap).unwrap();
        fs::write(snap.join("notes.txt"), b"not a key").unwrap();
        // A small binary file reads fine but is not key text: it is not a copy either.
        fs::write(snap.join("blob.bin"), [0xff_u8, 0xfe, 0x00, 0x81]).unwrap();
        assert!(!has_backup_key_copy(dir.path(), &key));
        fs::write(snap.join("key.txt"), format!("{}\n", key.as_base64())).unwrap();
        assert!(has_backup_key_copy(dir.path(), &key));
    }

    /// CodeRabbit (#1451, fernet.rs:1164/1182): the resolver reads key files up to 64 KiB and
    /// trims whitespace, so a valid key padded past 256 bytes under a custom name is a copy.
    /// A file past the resolver's limit could never have been the key, and is skipped.
    #[test]
    fn cr_padded_custom_named_key_copy_past_256_bytes_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let key = FernetKey::generate().unwrap();
        let snap = dir.path().join("backups").join("pre-4.0.0");
        fs::create_dir_all(&snap).unwrap();
        let limit = cashpilot_config::secrets::KEY_FILE_LIMIT as usize;
        let too_big = format!("{}{}", key.as_base64(), " ".repeat(limit));
        fs::write(snap.join("big.txt"), &too_big).unwrap();
        assert!(!has_backup_key_copy(dir.path(), &key));
        let padded = format!("{}{}\n", key.as_base64(), " ".repeat(300));
        assert!(padded.len() > 256);
        fs::write(snap.join("key.txt"), &padded).unwrap();
        assert!(has_backup_key_copy(dir.path(), &key));
    }

    /// Round 10 (PRRT_kwDORwZVOM7F1QRt): a dangling `/data/.fernet_key` symlink yields
    /// `FileError::Io(NotFound)` from `read_key_file` and must be treated as absent (`Ok(false)`)
    /// by `data_key_has_usable_copy` and `sync_recorded_key_policy`, matching the resolver, while
    /// non-regular, oversized, and symlink-loop targets still return `Err`.
    #[cfg(unix)]
    #[test]
    fn r10_dangling_data_key_symlink_is_absent_for_policy_sync() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let ext_dir = dir.path().join("secrets");
        fs::create_dir_all(data_dir.join("backups")).unwrap();
        fs::create_dir_all(&ext_dir).unwrap();

        let ext_key = ext_dir.join("key.txt");
        let key = FernetKey::generate().unwrap();
        fs::write(&ext_key, key.as_base64()).unwrap();

        let data_key = data_dir.join(FERNET_KEY_FILENAME);
        std::os::unix::fs::symlink(data_dir.join("missing-target"), &data_key).unwrap();

        assert_eq!(
            data_key_has_usable_copy(&data_key),
            Ok(false),
            "dangling .fernet_key symlink must be treated as absent"
        );

        let db_path = data_dir.join("cashpilot.db");
        let resolved =
            resolve_fernet_key_for_db(&data_dir, &db_path, Some(&ext_key), None, false, false)
                .unwrap();
        sync_recorded_key_policy(&data_dir, &resolved)
            .expect("dangling .fernet_key symlink must not block policy sync");
        assert_eq!(
            read_recorded_key_policy_strict(&data_dir).unwrap(),
            Some(RecordedKeyPolicy::ExternalFile)
        );

        // Control: non-regular (directory), oversized, and symlink loop still fail closed.
        let dir_case = dir.path().join("dir-key");
        fs::create_dir(&dir_case).unwrap();
        assert!(data_key_has_usable_copy(&dir_case).is_err());

        let big_case = dir.path().join("big-key");
        let limit = cashpilot_config::secrets::KEY_FILE_LIMIT as usize;
        fs::write(&big_case, vec![b'a'; limit + 1]).unwrap();
        assert!(data_key_has_usable_copy(&big_case).is_err());

        let loop_case = dir.path().join("loop-key");
        std::os::unix::fs::symlink(&loop_case, &loop_case).unwrap();
        assert!(data_key_has_usable_copy(&loop_case).is_err());
    }
}
