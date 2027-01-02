//! `.cpbackup` encrypted state bundle reader/writer compatible with
//! CashPilot 3.x (`app/state_backup.py`) and CashPilot-Desktop 2.x (`cmd/cpbackup`),
//! plus shared spec-driven pre-upgrade backup, `.migrate.lock`, and `restore_backup`
//! used by server, worker, and Desktop.

pub mod archive;
pub mod cli;
pub mod pre_upgrade;
pub mod private_fs;

pub use private_fs::{ArchivePermissionsError, create_private_dir, create_private_file};

pub use archive::{
    Entry as ArchiveEntry, Header as ArchiveHeader, MAX_ARCHIVE_BYTES, MAX_ARCHIVE_ENTRIES,
    MAX_STATE_BYTES, ManifestEntry, ROOT as MANIFEST_ROOT, manifest_differences, read_entries,
    relative_archive, split_archives, tree_manifest,
};

pub use pre_upgrade::{
    BACKUP_MANIFEST_VERSION, BackupManifest, BackupOutcome, BackupRole, BackupScope, BackupSpec,
    EntryKind, ExistingBackupState, MANIFEST_FILENAME, MIGRATE_LOCK_FILENAME, MigrateLock,
    PRE_3_0_BACKUP_NAME, PRE_4_0_BACKUP_NAME, PRE_4_1_BACKUP_NAME, PreUpgradeError,
    RESTORE_IN_PROGRESS_FILENAME, RESTORED_STAMP_4_1_FILENAME, RESTORED_STAMP_FILENAME,
    RestoreReport, SCHEMA_4_0, SCHEMA_4_1, WORKER_4_1_FILENAMES, WORKER_IDENTITY_FILENAMES,
    WORKER_PIN_FILENAME, WORKER_RESTORE_RECORD_FILENAME, atomic_write_synced, changed_paths,
    check_database_recoverable, check_free_space, check_no_restore_in_progress,
    check_source_readable, copy_data_root_into, copy_database, copy_file_synced,
    create_pre_upgrade_backup, custom_database_backup_label, databases_in, estimate_backup_bytes,
    inspect_existing_backup_readonly, is_live_docker_record, mark_snapshot_stale, path_with_suffix,
    read_manifest, restore_backup, restore_backup_keeping_live, restore_backup_keeping_live_where,
    restore_server_backup_keeping_live_where, restore_worker_backup, same_database_copy,
    same_file_identity, sync_dir, validate_manifest, validate_relative_key, verify_backup_readonly,
    write_manifest,
};
#[cfg(feature = "fault-injection")]
pub use pre_upgrade::{
    BackupFault, copy_data_root_into_with_hooks, create_pre_upgrade_backup_with_hooks,
    restore_backup_with_fault,
};

use std::fmt;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use scrypt::Params as ScryptParams;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use x25519_dalek::{PublicKey, StaticSecret};

pub const MAGIC: &str = "CASHPILOT-BACKUP";
pub const VERSION: u32 = 1;
pub const MODE_PASSPHRASE: &str = "passphrase";
pub const MODE_RECIPIENT: &str = "recipient";
pub const MIN_PASSPHRASE_LENGTH: usize = 12;
/// Maximum allowed JSON header size in a `.cpbackup` bundle (1 MiB).
/// Real headers are a few hundred bytes; this bounds parsing of untrusted files.
pub const MAX_HEADER_BYTES: usize = 1024 * 1024;

const SCRYPT_LOG_N: u8 = 15; // 2^15 = 32768
const SCRYPT_R: u32 = 8;
const SCRYPT_P: u32 = 1;
const SALT_BYTES: usize = 16;
const NONCE_BYTES: usize = 12;
const KEY_BYTES: usize = 32;
const HKDF_INFO: &[u8] = b"cashpilot-backup-v1";

/// Unencrypted, AAD-authenticated header of a `.cpbackup` bundle.
///
/// Fields are ordered alphabetically so `serde_json::to_vec` stays close to Python's
/// `sort_keys=True` layout, but byte-for-byte identical JSON serialization across Rust and
/// Python is NOT required (for example, non-ASCII characters are emitted as UTF-8 in Rust and
/// `\uXXXX` escapes in Python). Both readers authenticate the exact stored header bytes from
/// the bundle as AEAD AAD without reserializing; future readers must preserve this invariant
/// and never reserialize the parsed header before authentication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleHeader {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ephemeral_public_key: Option<String>,
    pub magic: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    pub mode: String,
    pub nonce: String,
    pub salt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub version: u32,
}

/// Secret X25519 private key (32 bytes). Never prints key material in `Debug` or `Display`.
#[derive(Clone)]
pub struct RecipientPrivateKey([u8; 32]);

impl RecipientPrivateKey {
    pub fn from_hex(hex_str: &str) -> Result<Self, BackupError> {
        let bytes = decode_hex_fixed::<32>(hex_str.trim())
            .ok_or_else(|| BackupError::InvalidKey("private key must be 32 bytes of hex".into()))?;
        Ok(Self(bytes))
    }

    pub fn to_hex(&self) -> String {
        encode_hex(&self.0)
    }

    pub fn public_key_hex(&self) -> String {
        let secret = StaticSecret::from(self.0);
        let public = PublicKey::from(&secret);
        encode_hex(public.as_bytes())
    }
}

impl fmt::Debug for RecipientPrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecipientPrivateKey(<hidden>)")
    }
}

impl fmt::Display for RecipientPrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<hidden>")
    }
}

/// Errors from sealing, inspecting, opening, or verifying a `.cpbackup` bundle.
/// Never echoes passphrases, keys, or plaintext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupError {
    NotABundle,
    UnsupportedVersion(u32),
    MalformedHeader(String),
    PassphraseTooShort,
    MissingCredential(&'static str),
    InvalidKey(String),
    UnknownMode(String),
    DecryptFailed,
    ChecksumMismatch,
    RandomnessFailed,
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotABundle => f.write_str("not a CashPilotClub backup bundle"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported bundle version {v}"),
            Self::MalformedHeader(r) => write!(f, "bundle header is malformed: {r}"),
            Self::PassphraseTooShort => write!(
                f,
                "passphrase must be at least {MIN_PASSPHRASE_LENGTH} characters"
            ),
            Self::MissingCredential(msg) => f.write_str(msg),
            Self::InvalidKey(r) => write!(f, "invalid X25519 key: {r}"),
            Self::UnknownMode(m) => write!(f, "unknown bundle mode {m}"),
            Self::DecryptFailed => {
                f.write_str("could not decrypt bundle: wrong passphrase/key or tampered ciphertext")
            }
            Self::ChecksumMismatch => {
                f.write_str("bundle decrypted but payload checksum does not match header")
            }
            Self::RandomnessFailed => f.write_str("system randomness unavailable"),
        }
    }
}

impl std::error::Error for BackupError {}

/// Target encryption mode for [`seal`].
pub enum SealTarget<'a> {
    Passphrase(&'a str),
    RecipientPublicKeyHex(&'a str),
}

/// Credential for [`open_bundle`] and [`verify`].
pub enum OpenCredential<'a> {
    Passphrase(&'a str),
    RecipientPrivateKey(&'a RecipientPrivateKey),
}

/// Verification result matching `app.state_backup.verify`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyResult {
    pub ok: bool,
    pub matches: bool,
    pub backup_sha256: Option<String>,
    pub live_sha256: Option<String>,
    pub reason: String,
}

/// Generate a fresh X25519 keypair as `(private_key, public_key_hex)`.
pub fn generate_recipient_keypair() -> Result<(RecipientPrivateKey, String), BackupError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| BackupError::RandomnessFailed)?;
    let priv_key = RecipientPrivateKey(bytes);
    let pub_hex = priv_key.public_key_hex();
    Ok((priv_key, pub_hex))
}

/// Encrypt `payload` into a `.cpbackup` bundle compatible with Python 3.x and Desktop 2.x.
pub fn seal(
    payload: &[u8],
    target: SealTarget<'_>,
    metadata: Map<String, Value>,
) -> Result<Vec<u8>, BackupError> {
    let mut salt = [0u8; SALT_BYTES];
    let mut nonce_bytes = [0u8; NONCE_BYTES];
    getrandom::fill(&mut salt).map_err(|_| BackupError::RandomnessFailed)?;
    getrandom::fill(&mut nonce_bytes).map_err(|_| BackupError::RandomnessFailed)?;

    let (mode, ephemeral_public_key, key_bytes) = match target {
        SealTarget::Passphrase(passphrase) => {
            if passphrase.chars().count() < MIN_PASSPHRASE_LENGTH {
                return Err(BackupError::PassphraseTooShort);
            }
            let key = derive_from_passphrase(passphrase, &salt)?;
            (MODE_PASSPHRASE.to_owned(), None, key)
        }
        SealTarget::RecipientPublicKeyHex(pub_hex) => {
            let recip_bytes = decode_hex_fixed::<32>(pub_hex.trim()).ok_or_else(|| {
                BackupError::InvalidKey("recipient public key must be 32 bytes of hex".into())
            })?;
            let recipient = PublicKey::from(recip_bytes);
            let mut eph_bytes = [0u8; 32];
            getrandom::fill(&mut eph_bytes).map_err(|_| BackupError::RandomnessFailed)?;
            let ephemeral = StaticSecret::from(eph_bytes);
            let eph_pub = PublicKey::from(&ephemeral);
            let shared = ephemeral.diffie_hellman(&recipient);
            if !shared.was_contributory() {
                return Err(BackupError::InvalidKey(
                    "recipient public key is a low-order X25519 point".into(),
                ));
            }
            let key = derive_shared(shared.as_bytes(), &salt);
            (
                MODE_RECIPIENT.to_owned(),
                Some(encode_hex(eph_pub.as_bytes())),
                key,
            )
        }
    };

    let header = BundleHeader {
        ephemeral_public_key,
        magic: MAGIC.to_owned(),
        metadata: Some(metadata),
        mode,
        nonce: encode_hex(&nonce_bytes),
        salt: encode_hex(&salt),
        sha256: Some(sha256_hex(payload)),
        version: VERSION,
    };
    let header_bytes =
        serde_json::to_vec(&header).map_err(|e| BackupError::MalformedHeader(e.to_string()))?;

    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key_bytes));
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: payload,
                aad: &header_bytes,
            },
        )
        .map_err(|_| BackupError::DecryptFailed)?;

    let len = u32::try_from(header_bytes.len())
        .map_err(|_| BackupError::MalformedHeader("header too large".into()))?;
    let mut out = Vec::with_capacity(4 + header_bytes.len() + ciphertext.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&header_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Read and validate the unencrypted header of a `.cpbackup` bundle.
pub fn read_header(bundle: &[u8]) -> Result<BundleHeader, BackupError> {
    let (header, _, _) = split_bundle(bundle)?;
    Ok(header)
}

/// Decrypt a `.cpbackup` bundle using a passphrase or X25519 private key.
pub fn open_bundle(bundle: &[u8], cred: OpenCredential<'_>) -> Result<Vec<u8>, BackupError> {
    let (header, header_bytes, ciphertext) = split_bundle(bundle)?;
    let salt = decode_hex_fixed::<SALT_BYTES>(&header.salt)
        .ok_or_else(|| BackupError::MalformedHeader("invalid salt".into()))?;
    let nonce_bytes = decode_hex_fixed::<NONCE_BYTES>(&header.nonce)
        .ok_or_else(|| BackupError::MalformedHeader("invalid nonce".into()))?;

    let key_bytes = match header.mode.as_str() {
        MODE_PASSPHRASE => match cred {
            OpenCredential::Passphrase(p) if !p.is_empty() => derive_from_passphrase(p, &salt)?,
            _ => {
                return Err(BackupError::MissingCredential(
                    "this bundle requires a passphrase",
                ));
            }
        },
        MODE_RECIPIENT => match cred {
            OpenCredential::RecipientPrivateKey(priv_key) => {
                let eph_hex = header.ephemeral_public_key.as_deref().ok_or_else(|| {
                    BackupError::MalformedHeader("missing ephemeral_public_key".into())
                })?;
                let eph_bytes = decode_hex_fixed::<32>(eph_hex).ok_or_else(|| {
                    BackupError::MalformedHeader("invalid ephemeral_public_key".into())
                })?;
                let ephemeral = PublicKey::from(eph_bytes);
                let secret = StaticSecret::from(priv_key.0);
                let shared = secret.diffie_hellman(&ephemeral);
                if !shared.was_contributory() {
                    return Err(BackupError::InvalidKey(
                        "ephemeral public key is a low-order X25519 point".into(),
                    ));
                }
                derive_shared(shared.as_bytes(), &salt)
            }
            _ => {
                return Err(BackupError::MissingCredential(
                    "this bundle requires the recipient X25519 private key",
                ));
            }
        },
        other => return Err(BackupError::UnknownMode(other.to_owned())),
    };

    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key_bytes));
    let nonce = Nonce::from_slice(&nonce_bytes);
    let payload = cipher
        .decrypt(
            nonce,
            Payload {
                msg: ciphertext,
                aad: header_bytes,
            },
        )
        .map_err(|_| BackupError::DecryptFailed)?;

    if let Some(expected) = header.sha256.as_deref().filter(|s| !s.is_empty()) {
        let actual = sha256_hex(&payload);
        if actual.len() != expected.len()
            || !bool::from(actual.as_bytes().ct_eq(expected.as_bytes()))
        {
            return Err(BackupError::ChecksumMismatch);
        }
    }
    Ok(payload)
}

/// Verify whether `bundle` opens cleanly and matches `live_payload` by SHA-256 digest.
pub fn verify(bundle: &[u8], live_payload: &[u8], cred: OpenCredential<'_>) -> VerifyResult {
    match open_bundle(bundle, cred) {
        Err(err) => VerifyResult {
            ok: false,
            matches: false,
            backup_sha256: None,
            live_sha256: None,
            reason: err.to_string(),
        },
        Ok(restored) => {
            let live_digest = sha256_hex(live_payload);
            let backup_digest = sha256_hex(&restored);
            let matches = bool::from(live_digest.as_bytes().ct_eq(backup_digest.as_bytes()));
            VerifyResult {
                ok: true,
                matches,
                backup_sha256: Some(backup_digest),
                live_sha256: Some(live_digest),
                reason: if matches {
                    "This backup matches the state currently on disk.".to_owned()
                } else {
                    "This backup opens correctly but no longer matches the live volume — it is out of date."
                        .to_owned()
                },
            }
        }
    }
}

fn split_bundle(bundle: &[u8]) -> Result<(BundleHeader, &[u8], &[u8]), BackupError> {
    if bundle.len() < 4 {
        return Err(BackupError::NotABundle);
    }
    let length = usize::try_from(u32::from_be_bytes([
        bundle[0], bundle[1], bundle[2], bundle[3],
    ]))
    .map_err(|_| BackupError::NotABundle)?;
    let end = 4usize.checked_add(length).ok_or(BackupError::NotABundle)?;
    if length == 0 || length > MAX_HEADER_BYTES || bundle.len() < end {
        return Err(BackupError::NotABundle);
    }
    let header_bytes = &bundle[4..end];
    let ciphertext = &bundle[end..];
    let header: BundleHeader =
        serde_json::from_slice(header_bytes).map_err(|_| BackupError::NotABundle)?;
    if header.magic != MAGIC {
        return Err(BackupError::NotABundle);
    }
    if header.version != VERSION {
        return Err(BackupError::UnsupportedVersion(header.version));
    }
    Ok((header, header_bytes, ciphertext))
}

fn derive_from_passphrase(
    passphrase: &str,
    salt: &[u8; SALT_BYTES],
) -> Result<[u8; KEY_BYTES], BackupError> {
    let params = ScryptParams::new(SCRYPT_LOG_N, SCRYPT_R, SCRYPT_P)
        .map_err(|_| BackupError::DecryptFailed)?;
    let mut out = [0u8; KEY_BYTES];
    scrypt::scrypt(passphrase.as_bytes(), salt, &params, &mut out)
        .map_err(|_| BackupError::DecryptFailed)?;
    Ok(out)
}

fn derive_shared(shared: &[u8; 32], salt: &[u8; SALT_BYTES]) -> [u8; KEY_BYTES] {
    let hk = Hkdf::<Sha256>::new(Some(salt), shared);
    let mut out = [0u8; KEY_BYTES];
    hk.expand(HKDF_INFO, &mut out)
        .expect("32-byte HKDF-SHA256 output is always valid");
    out
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    encode_hex(&digest)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn decode_hex_fixed<const N: usize>(hex: &str) -> Option<[u8; N]> {
    if hex.len() != N * 2 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; N];
    for (i, pair) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let s = std::str::from_utf8(pair).ok()?;
        out[i] = u8::from_str_radix(s, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod hex_and_bundle_tests {
    use super::*;

    /// F6 (audit-23 P2): Malformed hex containing leading `+` signs must be rejected, and
    /// truncated / overflowing bundle header lengths must return `NotABundle` without panicking.
    #[test]
    fn f6_decode_hex_rejects_leading_plus_and_split_bundle_rejects_overflow() {
        let plus_hex = "+1".repeat(32);
        assert_eq!(plus_hex.len(), 64);
        assert!(
            decode_hex_fixed::<32>(&plus_hex).is_none(),
            "leading '+' in hex pairs must be rejected"
        );
        assert!(
            RecipientPrivateKey::from_hex(&plus_hex).is_err(),
            "RecipientPrivateKey::from_hex must reject signed hex pairs"
        );
        assert!(
            decode_hex_fixed::<32>(&"ab".repeat(32)).is_some(),
            "valid 64-char ASCII hex must decode"
        );

        // Overflowing 32-bit length header (0xFFFF_FFFF) and truncated headers must fail cleanly.
        assert!(matches!(
            split_bundle(&[0xff, 0xff, 0xff, 0xff, b'{', b'}']),
            Err(BackupError::NotABundle)
        ));
        assert!(matches!(
            split_bundle(&[0x00, 0x00, 0x00, 0x10, b'{']),
            Err(BackupError::NotABundle)
        ));
        assert!(matches!(
            split_bundle(&[0, 0]),
            Err(BackupError::NotABundle)
        ));
    }
}
