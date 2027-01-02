//! Go `go-keyring v0.2.8`-compatible keychain access and the Desktop 3.0 no-mint rule.
//!
//! Frozen identifiers (Go `internal/config/config.go:24-34`, `pairing.go:286-287`,
//! `securevm_passwords.go:13`):
//! - Service: `"CashPilot Desktop"`
//! - Accounts:
//!   - `"credential-master-key"` (fallback `.credential_key`, 0600)
//!   - `"fleet-api-key"` (fallback `.fleet_api_key`, 0600)
//!   - `"upstream-pairing"`, `"upstream-pairing-alt"` (fallback `.upstream-pairing`, `.upstream-pairing-alt`)
//!   - `"securevm-guest-passwords"`
//!   - Legacy 1.x accounts (only removed during `--uninstall-cleanup --delete-data`):
//!     `"upstream-enrolment-key"`, `"upstream-worker-key"`
//!
//! OS wire compatibility verified against `go-keyring@v0.2.8`:
//! - macOS: `/usr/bin/security` generic password with `go-keyring-base64:` (and `go-keyring-encoded:` hex) codec.
//! - Windows: `CredReadW`/`CredWriteW`/`CredDeleteW` (`CRED_TYPE_GENERIC`), `TargetName = "{service}:{user}"`,
//!   `UserName = user`, UTF-8 bytes in `CredentialBlob`, `CRED_PERSIST_LOCAL_MACHINE`.
//! - Linux: freedesktop Secret Service over D-Bus (`org.freedesktop.secrets`, default collection,
//!   attributes `service` and `username`, label `"Password for '{user}' on '{service}'"`). Never uses `secret-tool`.

use crate::crypto::{
    ENCRYPTED_COLUMNS, MasterKey, native_state_has_ciphertext, write_private_atomic,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
pub use cashpilot_config::secrets::Secret;
use rusqlite::Connection;
use std::fmt;
use std::fs;
use std::path::Path;

pub const KEYRING_SERVICE: &str = "CashPilot Desktop";
pub const ACCOUNT_MASTER_KEY: &str = "credential-master-key";
pub const ACCOUNT_FLEET_KEY: &str = "fleet-api-key";
pub const ACCOUNT_PAIRING: &str = "upstream-pairing";
pub const ACCOUNT_PAIRING_ALT: &str = "upstream-pairing-alt";
pub const ACCOUNT_SECUREVM_PASSWORDS: &str = "securevm-guest-passwords";
pub const ACCOUNT_LEGACY_ENROL: &str = "upstream-enrolment-key";
pub const ACCOUNT_LEGACY_WORKER: &str = "upstream-worker-key";

pub const FALLBACK_MASTER_KEY: &str = ".credential_key";
pub const FALLBACK_FLEET_KEY: &str = ".fleet_api_key";
pub const FALLBACK_PAIRING: &str = ".upstream-pairing";
pub const FALLBACK_PAIRING_ALT: &str = ".upstream-pairing-alt";

/// Keychain accounts removed by `--uninstall-cleanup --delete-data --delete-shared-keychain`.
/// Deliberately excludes `securevm-guest-passwords`: uninstall never removes the
/// Secure VM, and the kept Secure VM still needs its guest passwords.
pub const ALL_KEYCHAIN_ACCOUNTS: &[&str] = &[
    ACCOUNT_MASTER_KEY,
    ACCOUNT_FLEET_KEY,
    ACCOUNT_PAIRING,
    ACCOUNT_PAIRING_ALT,
    ACCOUNT_LEGACY_ENROL,
    ACCOUNT_LEGACY_WORKER,
];

/// `go-keyring@v0.2.8` Linux Secret Service constants.
pub const LINUX_LOGIN_COLLECTION_PATH: &str = "/org/freedesktop/secrets/collection/login";
pub const LINUX_SECRET_CONTENT_TYPE: &str = "text/plain; charset=utf8";

/// `go-keyring@v0.2.8` macOS prefixes (`keyring_darwin.go:32-33`).
pub const GO_KEYRING_HEX_PREFIX: &str = "go-keyring-encoded:";
pub const GO_KEYRING_BASE64_PREFIX: &str = "go-keyring-base64:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeychainError {
    NotFound,
    LockedOrDenied(String),
    Unavailable(String),
    InvalidEncoding(String),
}

impl fmt::Display for KeychainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("keychain entry not found"),
            Self::LockedOrDenied(msg) => write!(f, "keychain locked or access denied: {msg}"),
            Self::Unavailable(msg) => write!(f, "keychain unavailable: {msg}"),
            Self::InvalidEncoding(msg) => write!(f, "keychain entry has invalid encoding: {msg}"),
        }
    }
}

impl std::error::Error for KeychainError {}

/// Abstraction over the OS keychain so every policy rule (no-mint, fallback,
/// redaction, uninstall) is tested deterministically on every OS.
pub trait KeychainBackend {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError>;
    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError>;
    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError>;
    /// Whether an error other than `NotFound` must refuse regeneration
    /// (true on macOS and Windows, matching Go `refuseKeyRegen`).
    fn is_always_present(&self) -> bool;

    /// Check access before a full erase. The live Linux backend checks lock metadata
    /// without unlocking, prompting or reading any secret.
    fn check_for_cleanup(&self) -> Result<(), KeychainError> {
        for account in ALL_KEYCHAIN_ACCOUNTS {
            match self.get(KEYRING_SERVICE, account) {
                Ok(_) | Err(KeychainError::NotFound) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }
}

/// Decode a raw string read from macOS `/usr/bin/security find-generic-password -wa`
/// using the exact `go-keyring@v0.2.8` rules (`keyring_darwin.go:56-66`).
pub fn decode_go_keyring_macos(raw: &str) -> Result<String, KeychainError> {
    let trimmed = raw.trim();
    if let Some(hex_str) = trimmed.strip_prefix(GO_KEYRING_HEX_PREFIX) {
        let bytes = decode_hex(hex_str)
            .map_err(|e| KeychainError::InvalidEncoding(format!("hex decode: {e}")))?;
        return String::from_utf8(bytes)
            .map_err(|e| KeychainError::InvalidEncoding(format!("utf-8 decode: {e}")));
    }
    if let Some(b64_str) = trimmed.strip_prefix(GO_KEYRING_BASE64_PREFIX) {
        let bytes = STANDARD
            .decode(b64_str)
            .map_err(|e| KeychainError::InvalidEncoding(format!("base64 decode: {e}")))?;
        return String::from_utf8(bytes)
            .map_err(|e| KeychainError::InvalidEncoding(format!("utf-8 decode: {e}")));
    }
    Ok(trimmed.to_owned())
}

/// Encode a secret for macOS `/usr/bin/security add-generic-password` in the
/// exact `go-keyring@v0.2.8` format (`keyring_darwin.go:74`) so Desktop 2.3
/// rollback always decodes it cleanly.
pub fn encode_go_keyring_macos(secret: &str) -> String {
    format!(
        "{GO_KEYRING_BASE64_PREFIX}{}",
        STANDARD.encode(secret.as_bytes())
    )
}

/// Format the Windows Credential Manager `TargetName` matching `go-keyring@v0.2.8`
/// (`keyring_windows.go:97-99`): `service + ":" + username`.
pub fn windows_target_name(service: &str, account: &str) -> String {
    format!("{service}:{account}")
}

/// Format the Linux Secret Service item label matching `go-keyring@v0.2.8`
/// (`keyring_unix.go:44`): `"Password for '{user}' on '{service}'"`.
pub fn linux_secret_label(service: &str, account: &str) -> String {
    format!("Password for '{account}' on '{service}'")
}

/// Seam for testing the macOS `/usr/bin/security` call path on any OS (M8).
pub fn macos_security_get_via<F>(
    service: &str,
    account: &str,
    run: F,
) -> Result<Secret, KeychainError>
where
    F: FnOnce(&[&str]) -> Result<(bool, String, String), String>,
{
    let args = ["find-generic-password", "-s", service, "-wa", account];
    let (ok, stdout, stderr) = run(&args).map_err(KeychainError::Unavailable)?;
    if !ok {
        if stderr.contains("could not be found") || stdout.contains("could not be found") {
            return Err(KeychainError::NotFound);
        }
        return Err(KeychainError::LockedOrDenied(stderr.trim().to_owned()));
    }
    let decoded = decode_go_keyring_macos(&stdout)?;
    Ok(Secret::new(decoded))
}

/// The exact `LockedOrDenied` text [`windows_cred_read_via`] gives Win32 error 1312
/// (`ERROR_NO_SUCH_LOGON_SESSION`). [`is_no_logon_session_error`] matches this text
/// whole, so no other error that merely contains "1312" is taken for it.
pub const NO_LOGON_SESSION_MESSAGE: &str = "the helper needs a signed-in Windows session (Windows Credential Manager returned ERROR_NO_SUCH_LOGON_SESSION / 1312)";

/// Outcome code a takeover reports for 1312 (CARRIED E): the
/// "needs a signed-in session" state, never `master_key_unreadable` or
/// `key_unreadable`.
pub const NEEDS_SIGNED_IN_SESSION: &str = "needs_signed_in_session";

/// Seam for testing the Windows `CredReadW` call path on any OS (M8).
pub fn windows_cred_read_via<F>(
    service: &str,
    account: &str,
    read_fn: F,
) -> Result<Secret, KeychainError>
where
    F: FnOnce(&str) -> Result<Vec<u8>, u32>,
{
    const WIN32_ERROR_NOT_FOUND: u32 = 1168;
    const WIN32_ERROR_NO_SUCH_LOGON_SESSION: u32 = 1312;
    let target = windows_target_name(service, account);
    match read_fn(&target) {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Secret::new)
            .map_err(|e| KeychainError::InvalidEncoding(e.to_string())),
        Err(WIN32_ERROR_NOT_FOUND) => Err(KeychainError::NotFound),
        Err(WIN32_ERROR_NO_SUCH_LOGON_SESSION) => Err(KeychainError::LockedOrDenied(
            NO_LOGON_SESSION_MESSAGE.to_owned(),
        )),
        Err(code) => Err(KeychainError::LockedOrDenied(format!("Win32 error {code}"))),
    }
}

/// Operation stage in the Linux Secret Service D-Bus backend, used to map live
/// errors cleanly between `Unavailable` (no D-Bus / no Secret Service) and
/// `LockedOrDenied` (locked keyring, dismissed unlock prompt, denied search/read).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxSecretOp {
    Connect,
    OpenCollection,
    CollectionLockCheck,
    CollectionUnlock,
    SearchItems,
    ItemLockCheck,
    ItemUnlock,
    GetSecret,
}

/// Pure, cross-platform error classifier called directly by Linux `os_impl::get`
/// so the live Secret Service error mapping is unit-testable without a D-Bus daemon.
pub fn map_linux_secret_service_op_error(op: LinuxSecretOp, msg: String) -> KeychainError {
    match op {
        LinuxSecretOp::Connect => {
            KeychainError::Unavailable(format!("D-Bus Secret Service: {msg}"))
        }
        LinuxSecretOp::OpenCollection => {
            KeychainError::Unavailable(format!("default collection: {msg}"))
        }
        LinuxSecretOp::CollectionLockCheck => {
            KeychainError::LockedOrDenied(format!("keyring collection lock check failed: {msg}"))
        }
        LinuxSecretOp::CollectionUnlock => KeychainError::LockedOrDenied(format!(
            "keyring collection locked or unlock prompt dismissed: {msg}"
        )),
        LinuxSecretOp::SearchItems => {
            KeychainError::LockedOrDenied(format!("keyring search_items denied: {msg}"))
        }
        LinuxSecretOp::ItemLockCheck => {
            KeychainError::LockedOrDenied(format!("keyring item lock check failed: {msg}"))
        }
        LinuxSecretOp::ItemUnlock => KeychainError::LockedOrDenied(format!(
            "keyring item locked or unlock prompt dismissed: {msg}"
        )),
        LinuxSecretOp::GetSecret => {
            KeychainError::LockedOrDenied(format!("keyring get_secret failed: {msg}"))
        }
    }
}

/// Seam for testing the Linux Secret Service D-Bus call path on any OS (M8).
/// The closure returns `KeychainError` directly so locked/dismissed prompts
/// (`LockedOrDenied`) are never collapsed into `Unavailable`.
pub fn linux_secret_service_get_via<F>(
    service: &str,
    account: &str,
    search_fn: F,
) -> Result<Secret, KeychainError>
where
    F: FnOnce(&[(&str, &str)]) -> Result<Option<Vec<u8>>, KeychainError>,
{
    let attrs = [("service", service), ("username", account)];
    match search_fn(&attrs) {
        Ok(Some(bytes)) => String::from_utf8(bytes)
            .map(Secret::new)
            .map_err(|e| KeychainError::InvalidEncoding(e.to_string())),
        Ok(None) => Err(KeychainError::NotFound),
        Err(err) => Err(err),
    }
}

fn decode_hex(s: &str) -> Result<Vec<u8>, &'static str> {
    if !s.len().is_multiple_of(2) {
        return Err("odd hex length");
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for &[hi_b, lo_b] in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(hi_b)?;
        let lo = hex_nibble(lo_b)?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, &'static str> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("invalid hex digit"),
    }
}

/// Where the resolved master key came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOrigin {
    Keychain,
    FallbackFile,
    Minted,
}

/// Result of resolving the Desktop master key. Does NOT derive `Debug`.
pub struct ResolvedMasterKey {
    pub key: MasterKey,
    pub origin: KeyOrigin,
}

impl fmt::Debug for ResolvedMasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedMasterKey")
            .field("key", &self.key)
            .field("origin", &self.origin)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MasterKeyError {
    /// No-mint rule triggered: database or native state contains ciphertext but no
    /// readable master key was found in the keychain or `.credential_key`.
    RefusedNoMint { reason: String },
    /// Windows Credential Manager returned ERROR_NO_SUCH_LOGON_SESSION (1312):
    /// no interactive signed-in Windows session (CARRIED E). Never reported as
    /// "existing key unreadable" and never mints a new key.
    NeedsSignedInSession(String),
    /// Keychain is locked, denied, or unreachable (never treated as "no key").
    KeychainLocked(String),
    /// Stored key exists but is malformed.
    MalformedKey(String),
    /// Could not mint or persist a fresh key on an empty install.
    PersistenceFailed(String),
}

impl fmt::Display for MasterKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RefusedNoMint { reason } => write!(
                f,
                "credential master key is unreadable while encrypted data exists ({reason}); refusing to mint a new key"
            ),
            // Go `windowsCredentialManagerUnavailableError` (internal/config/config.go:630-632).
            Self::NeedsSignedInSession(msg) => write!(
                f,
                "credential master key: Windows Credential Manager is not available in this session; the daemon needs a signed-in Windows session for Credential Manager (no key was read or changed): {msg}"
            ),
            Self::KeychainLocked(msg) => write!(
                f,
                "credential master key is unreadable (keychain locked, denied, or unavailable: {msg}); refusing to regenerate"
            ),
            Self::MalformedKey(msg) => write!(f, "stored credential master key is invalid: {msg}"),
            Self::PersistenceFailed(msg) => write!(f, "failed to store new master key: {msg}"),
        }
    }
}

/// Whether `err` represents Windows Credential Manager error 1312
/// (`ERROR_NO_SUCH_LOGON_SESSION`, CARRIED E).
pub fn is_no_logon_session_error(err: &KeychainError) -> bool {
    matches!(err, KeychainError::LockedOrDenied(msg) if msg == NO_LOGON_SESSION_MESSAGE)
}

impl std::error::Error for MasterKeyError {}

/// Maximum number of stored ciphertexts sampled during master-key authentication (O4).
/// A key passes if ANY sampled ciphertext authenticates; takeover refuses only if NONE do.
pub const MAX_KEY_CHECK_SAMPLES: usize = 5;

/// Inspect a Desktop SQLite database and collect up to `limit` non-empty ciphertext values
/// across all authoritative `ENCRYPTED_COLUMNS`.
/// One stored credential cell, read through `get_ref` so a non-UTF-8 TEXT value
/// cannot panic the way converting it to `rusqlite::types::Value` does.
enum StoredCell {
    Null,
    /// TEXT or a UTF-8 BLOB, read as text the way Go's go-sqlite3 string scan does;
    /// numbers as their decimal text, which never authenticates.
    Text(String),
    /// Bytes that are not UTF-8 (TEXT or BLOB): stored ciphertext that never decrypts.
    Opaque(usize),
}

fn read_stored_cell(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredCell> {
    use rusqlite::types::ValueRef;
    Ok(match row.get_ref(0)? {
        ValueRef::Null => StoredCell::Null,
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => StoredCell::Text(text.to_owned()),
            Err(_) => StoredCell::Opaque(bytes.len()),
        },
        ValueRef::Integer(i) => StoredCell::Text(i.to_string()),
        ValueRef::Real(r) => StoredCell::Text(r.to_string()),
    })
}

/// The one rule for "this cell holds stored data", shared by sampling, the
/// presence check and the full scan: text that is empty after Rust's `trim()` is
/// not data, and bytes that are not UTF-8 always are.
fn cell_is_stored(cell: &StoredCell) -> bool {
    match cell {
        StoredCell::Null => false,
        StoredCell::Text(t) => !t.trim().is_empty(),
        StoredCell::Opaque(_) => true,
    }
}

pub fn collect_db_ciphertext_samples(
    db: &Connection,
    limit: usize,
) -> Result<Vec<String>, rusqlite::Error> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut samples = Vec::new();
    for &col in ENCRYPTED_COLUMNS {
        if samples.len() >= limit {
            break;
        }
        let table = col.table();
        let column = col.column();
        let table_exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [table],
            |row| row.get(0),
        )?;
        if !table_exists {
            continue;
        }
        let col_exists: bool = db.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name='{column}')"
            ),
            [],
            |row| row.get(0),
        )?;
        if !col_exists {
            continue;
        }
        // No SQL `trim()` or `LIMIT`: SQLite's `trim()` keeps a tab-only cell that
        // Rust treats as empty, and such a cell must never take the only sample slot.
        let mut stmt = db.prepare(&format!(
            "SELECT {column} FROM {table} WHERE {column} IS NOT NULL"
        ))?;
        // Read the raw value and propagate every row error: a value that cannot be
        // read as text (for example a BLOB in the non-STRICT column) is still stored
        // ciphertext, never "no sample". UTF-8 BLOBs are sampled as their text, as Go's
        // go-sqlite3 string scan does; other values are kept as an opaque sample that
        // can never authenticate.
        let rows = stmt.query_map([], read_stored_cell)?;
        for row in rows {
            let cell = row?;
            if !cell_is_stored(&cell) {
                continue;
            }
            let sample = match cell {
                StoredCell::Text(t) => t,
                StoredCell::Opaque(len) => format!("bytes:{len}"),
                StoredCell::Null => continue,
            };
            samples.push(sample);
            if samples.len() >= limit {
                break;
            }
        }
    }
    Ok(samples)
}

/// Inspect a Desktop SQLite database and return the first non-empty ciphertext value
/// across all authoritative `ENCRYPTED_COLUMNS`, if any.
pub fn first_db_ciphertext(db: &Connection) -> Result<Option<String>, rusqlite::Error> {
    Ok(collect_db_ciphertext_samples(db, 1)?.into_iter().next())
}

/// Inspect a Desktop SQLite database to determine whether ANY authoritative
/// encrypted column (`ENCRYPTED_COLUMNS`) holds a non-empty value, including
/// non-TEXT (e.g. BLOB) values (C2, R4-7).
pub fn db_has_ciphertext(db: &Connection) -> Result<bool, rusqlite::Error> {
    for &col in ENCRYPTED_COLUMNS {
        let table = col.table();
        let column = col.column();
        let table_exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [table],
            |row| row.get(0),
        )?;
        if !table_exists {
            continue;
        }
        let col_exists: bool = db.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name='{column}')"
            ),
            [],
            |row| row.get(0),
        )?;
        if !col_exists {
            continue;
        }
        let mut stmt = db.prepare(&format!(
            "SELECT {column} FROM {table} WHERE {column} IS NOT NULL"
        ))?;
        for cell in stmt.query_map([], read_stored_cell)? {
            if cell_is_stored(&cell?) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Collect up to `MAX_KEY_CHECK_SAMPLES` non-empty ciphertexts across SQLite
/// (`ENCRYPTED_COLUMNS`) and `<appDir>/native/state.json` (`envEnc`).
pub fn collect_ciphertext_samples(
    db: Option<&Connection>,
    app_dir: &Path,
) -> Result<Vec<String>, String> {
    let mut samples = if let Some(conn) = db {
        collect_db_ciphertext_samples(conn, MAX_KEY_CHECK_SAMPLES).map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };
    if samples.len() < MAX_KEY_CHECK_SAMPLES
        && let Some(reg) = crate::crypto::load_native_registry(app_dir)?
    {
        for entry in reg.entries.values() {
            if let Some(enc) = entry.env_enc.as_deref()
                && !enc.trim().is_empty()
            {
                samples.push(enc.to_owned());
                if samples.len() >= MAX_KEY_CHECK_SAMPLES {
                    break;
                }
            }
        }
    }
    Ok(samples)
}

/// Outcome of a full read-only scan of all stored ciphertexts across SQLite
/// (`ENCRYPTED_COLUMNS`) and `<appDir>/native/state.json` (`envEnc`) against one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CiphertextScanStats {
    pub decryptable: usize,
    pub undecryptable: usize,
    /// True when `native/state.json` existed but failed JSON parsing (treated as
    /// potential ciphertext so minting is refused if no key exists).
    pub native_parse_corrupt: bool,
}

impl CiphertextScanStats {
    pub fn total(&self) -> usize {
        self.decryptable + self.undecryptable
    }

    /// True if any ciphertext (or corrupt `native/state.json`) exists.
    pub fn has_ciphertext(&self) -> bool {
        self.total() > 0 || self.native_parse_corrupt
    }

    /// R4-1 / F4 ruling: accept the key when either zero ciphertexts exist OR at least
    /// one ciphertext in the full scan decrypts. Refuse only when zero decrypt and at
    /// least one ciphertext exists.
    pub fn key_accepted(&self) -> bool {
        self.total() == 0 || self.decryptable > 0
    }
}

/// Error from full-scan key verification distinguishing DB/IO scan errors from
/// master-key / authentication errors.
#[derive(Debug)]
pub enum VerifyKeyError {
    ScanFailed(String),
    Key(MasterKeyError),
}

/// Scan all non-empty values across SQLite (`ENCRYPTED_COLUMNS`) and
/// `<appDir>/native/state.json` (`envEnc`) in a single read-only pass, counting both
/// decryptable and undecryptable entries (including non-TEXT / BLOB values per R4-7).
///
/// Strictly read-only: never modifies, deletes, or re-encrypts any row.
pub fn scan_ciphertexts_with_key(
    key: &MasterKey,
    db: Option<&Connection>,
    app_dir: &Path,
) -> Result<CiphertextScanStats, String> {
    let mut stats = CiphertextScanStats::default();
    if let Some(conn) = db {
        for &col in ENCRYPTED_COLUMNS {
            let table = col.table();
            let column = col.column();
            let table_exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                    [table],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            if !table_exists {
                continue;
            }
            let col_exists: bool = conn
                .query_row(
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name='{column}')"
                    ),
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            if !col_exists {
                continue;
            }
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {column} FROM {table} WHERE {column} IS NOT NULL"
                ))
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], read_stored_cell)
                .map_err(|e| e.to_string())?;
            for row_res in rows {
                match row_res.map_err(|e| e.to_string())? {
                    cell if !cell_is_stored(&cell) => {}
                    StoredCell::Text(s) if key.decrypt(&s).is_ok() => stats.decryptable += 1,
                    StoredCell::Text(_) | StoredCell::Opaque(_) => stats.undecryptable += 1,
                    StoredCell::Null => {}
                }
            }
        }
    }
    match crate::crypto::load_native_registry(app_dir) {
        Ok(Some(reg)) => {
            for entry in reg.entries.values() {
                if let Some(enc) = entry.env_enc.as_deref()
                    && !enc.trim().is_empty()
                {
                    if key.decrypt(enc).is_ok() {
                        stats.decryptable += 1;
                    } else {
                        stats.undecryptable += 1;
                    }
                }
            }
        }
        Ok(None) => {}
        Err(err) if err.starts_with("failed to parse native/state.json:") => {
            stats.native_parse_corrupt = true;
        }
        Err(err) => return Err(err),
    }
    Ok(stats)
}

/// Count all non-empty ciphertext values across SQLite (`ENCRYPTED_COLUMNS`) and
/// `<appDir>/native/state.json` (`envEnc`) that cannot be decrypted with `key`,
/// including non-TEXT (BLOB) values in encrypted columns (R4-7).
///
/// Strictly read-only: never modifies, deletes, or re-encrypts any row.
pub fn count_undecryptable_ciphertexts(
    key: &MasterKey,
    db: Option<&Connection>,
    app_dir: &Path,
) -> Result<usize, String> {
    Ok(scan_ciphertexts_with_key(key, db, app_dir)?.undecryptable)
}

fn has_any_ciphertext_or_corrupt(
    db: Option<&Connection>,
    app_dir: &Path,
) -> Result<(bool, bool), String> {
    let db_has = if let Some(conn) = db {
        db_has_ciphertext(conn).map_err(|e| e.to_string())?
    } else {
        false
    };
    match crate::crypto::load_native_registry(app_dir) {
        Ok(Some(reg)) => {
            let native_has = reg.entries.values().any(|entry| {
                entry
                    .env_enc
                    .as_deref()
                    .is_some_and(|enc| !enc.trim().is_empty())
            });
            Ok((db_has || native_has, false))
        }
        Ok(None) => Ok((db_has, false)),
        Err(err) if err.starts_with("failed to parse native/state.json:") => Ok((db_has, true)),
        Err(err) => Err(err),
    }
}

/// Return the first non-empty ciphertext across SQLite (`ENCRYPTED_COLUMNS`)
/// and `<appDir>/native/state.json` (`envEnc`).
pub fn first_ciphertext_sample(
    db: Option<&Connection>,
    app_dir: &Path,
) -> Result<Option<String>, String> {
    Ok(collect_ciphertext_samples(db, app_dir)?.into_iter().next())
}

/// Combined ciphertext detector across BOTH SQLite (`ENCRYPTED_COLUMNS`) AND
/// `<appDir>/native/state.json` (`envEnc`) (C2).
pub fn has_any_ciphertext(db: Option<&Connection>, app_dir: &Path) -> Result<bool, String> {
    if let Some(conn) = db
        && db_has_ciphertext(conn).map_err(|e| e.to_string())?
    {
        return Ok(true);
    }
    native_state_has_ciphertext(app_dir)
}

/// Resolve the Desktop master key enforcing the **no-mint rule** (§4 row 4, §5.1 step 4,
/// matrix row 28, C2, M3):
///
/// 1. Try the OS keychain (`CashPilot Desktop` / `credential-master-key`) — never modifies
///    an existing keychain entry (§5.4).
/// 2. Try the 0600 fallback file `<appDir>/.credential_key`.
/// 3. If neither yields a valid 32-byte key:
///    - If `has_ciphertext` is true → **REFUSE** and NEVER mint (on every OS, for any error).
///    - If keychain returned `Unavailable` or `LockedOrDenied` → **REFUSE** and NEVER treat
///      a connection/spawn/lock failure as "no key" (M3).
///    - If `allow_mint` is false (e.g. `--check` dry-run) → **REFUSE** without writing.
///    - Otherwise (`NotFound` on a fresh install with no ciphertext) → mint a 32-byte key
///      and persist keychain-first with 0600 `.credential_key` fallback.
pub fn resolve_master_key(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    has_ciphertext: bool,
    allow_mint: bool,
) -> Result<ResolvedMasterKey, MasterKeyError> {
    resolve_master_key_with_sample(backend, app_dir, has_ciphertext, None, allow_mint)
}

/// Resolve the Desktop master key AND verify it against ALL stored ciphertexts in
/// `db` and `<appDir>/native/state.json` (R4-1). Accepts the key when either zero
/// ciphertexts exist OR at least one ciphertext in the full scan decrypts; refuses
/// only when zero decrypt and at least one ciphertext exists.
pub fn resolve_master_key_verified(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    db: Option<&Connection>,
    allow_mint: bool,
) -> Result<ResolvedMasterKey, MasterKeyError> {
    resolve_master_key_verified_with_stats(backend, app_dir, db, allow_mint)
        .map(|(resolved, _)| resolved)
        .map_err(|err| match err {
            VerifyKeyError::ScanFailed(e) => MasterKeyError::RefusedNoMint { reason: e },
            VerifyKeyError::Key(e) => e,
        })
}

/// Resolve the Desktop master key and authenticate it against ALL stored ciphertexts
/// in `db` and `<appDir>/native/state.json` in a single read-only scan per candidate
/// key (R4-1). Returns both the resolved key and the full [`CiphertextScanStats`]
/// (including `undecryptable`) so callers never need a second pass.
pub fn resolve_master_key_verified_with_stats(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    db: Option<&Connection>,
    allow_mint: bool,
) -> Result<(ResolvedMasterKey, CiphertextScanStats), VerifyKeyError> {
    let mode = if allow_mint {
        FullScanResolveMode::AllowMint
    } else {
        FullScanResolveMode::RefuseMint
    };
    let (resolved, stats) = resolve_master_key_full_scan_inner(backend, app_dir, db, mode)?;
    Ok((
        resolved.expect("non-preflight full-scan resolution always returns a key"),
        stats,
    ))
}

/// The key check of a takeover. It creates no key, and it accepts exactly what
/// [`resolve_master_key_verified_with_stats`] accepts.
pub fn preflight_master_key_full_scan(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    db: Option<&Connection>,
) -> Result<CiphertextScanStats, VerifyKeyError> {
    let (_, stats) = resolve_master_key_full_scan_inner(
        backend,
        app_dir,
        db,
        FullScanResolveMode::PreflightDryRun,
    )?;
    Ok(stats)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FullScanResolveMode {
    AllowMint,
    RefuseMint,
    PreflightDryRun,
}

fn resolve_master_key_full_scan_inner(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    db: Option<&Connection>,
    mode: FullScanResolveMode,
) -> Result<(Option<ResolvedMasterKey>, CiphertextScanStats), VerifyKeyError> {
    let mut kc_auth_failed = false;
    let kc_err = match backend.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY) {
        Ok(secret) if !secret.expose().trim().is_empty() => {
            let key = MasterKey::from_base64(secret.expose())
                .map_err(|e| VerifyKeyError::Key(MasterKeyError::MalformedKey(e.to_string())))?;
            let stats =
                scan_ciphertexts_with_key(&key, db, app_dir).map_err(VerifyKeyError::ScanFailed)?;
            if stats.key_accepted() {
                return Ok((
                    Some(ResolvedMasterKey {
                        key,
                        origin: KeyOrigin::Keychain,
                    }),
                    stats,
                ));
            }
            kc_auth_failed = true;
            KeychainError::InvalidEncoding(
                "keychain master key failed to decrypt stored ciphertext".to_owned(),
            )
        }
        Ok(_) => KeychainError::NotFound,
        Err(err) => err,
    };

    let fallback_path = app_dir.join(FALLBACK_MASTER_KEY);
    match cashpilot_config::secrets::read_key_file(&fallback_path) {
        Ok(raw) if !raw.trim().is_empty() => {
            let key = MasterKey::from_base64(&raw)
                .map_err(|e| VerifyKeyError::Key(MasterKeyError::MalformedKey(e.to_string())))?;
            let stats =
                scan_ciphertexts_with_key(&key, db, app_dir).map_err(VerifyKeyError::ScanFailed)?;
            if stats.key_accepted() {
                return Ok((
                    Some(ResolvedMasterKey {
                        key,
                        origin: KeyOrigin::FallbackFile,
                    }),
                    stats,
                ));
            }
            return Err(VerifyKeyError::Key(MasterKeyError::RefusedNoMint {
                reason:
                    "stored master key failed AES-GCM authentication against existing ciphertext"
                        .to_owned(),
            }));
        }
        Ok(_) | Err(cashpilot_config::secrets::FileError::Io(std::io::ErrorKind::NotFound)) => {}
        Err(cashpilot_config::secrets::FileError::NotRegular) => {
            return Err(VerifyKeyError::Key(MasterKeyError::MalformedKey(
                ".credential_key is not a regular file".to_owned(),
            )));
        }
        Err(cashpilot_config::secrets::FileError::TooLarge) => {
            return Err(VerifyKeyError::Key(MasterKeyError::MalformedKey(
                ".credential_key exceeds 64 KiB limit".to_owned(),
            )));
        }
        Err(cashpilot_config::secrets::FileError::Io(kind)) => {
            return Err(VerifyKeyError::Key(MasterKeyError::MalformedKey(format!(
                "could not read .credential_key ({kind})"
            ))));
        }
    }

    if kc_auth_failed {
        return Err(VerifyKeyError::Key(MasterKeyError::RefusedNoMint {
            reason: "keychain master key failed AES-GCM authentication against existing ciphertext and no matching .credential_key exists"
                .to_owned(),
        }));
    }

    let (has_ct, native_parse_corrupt) =
        has_any_ciphertext_or_corrupt(db, app_dir).map_err(VerifyKeyError::ScanFailed)?;
    let has_ciphertext = has_ct || native_parse_corrupt;
    let allow_mint = mode == FullScanResolveMode::AllowMint;
    match finish_missing_master_key(backend, &fallback_path, kc_err, has_ciphertext, allow_mint) {
        Ok(resolved) => Ok((
            Some(resolved),
            CiphertextScanStats {
                decryptable: 0,
                undecryptable: 0,
                native_parse_corrupt,
            },
        )),
        Err(MasterKeyError::RefusedNoMint { .. })
            if mode == FullScanResolveMode::PreflightDryRun && !has_ciphertext =>
        {
            Ok((
                None,
                CiphertextScanStats {
                    decryptable: 0,
                    undecryptable: 0,
                    native_parse_corrupt,
                },
            ))
        }
        Err(err) => Err(VerifyKeyError::Key(err)),
    }
}

fn finish_missing_master_key(
    backend: &dyn KeychainBackend,
    fallback_path: &Path,
    kc_err: KeychainError,
    has_ciphertext: bool,
    allow_mint: bool,
) -> Result<ResolvedMasterKey, MasterKeyError> {
    // CARRIED E: Windows Credential Manager error 1312 (ERROR_NO_SUCH_LOGON_SESSION)
    // must always produce NeedsSignedInSession, never "existing key unreadable" and
    // never a newly minted key, whether or not ciphertext is present.
    if is_no_logon_session_error(&kc_err) {
        return Err(MasterKeyError::NeedsSignedInSession(
            NO_LOGON_SESSION_MESSAGE.to_owned(),
        ));
    }

    // No-mint rule: ciphertext present + unreadable/missing key -> ALWAYS refuse, NEVER mint.
    if has_ciphertext {
        return Err(MasterKeyError::RefusedNoMint {
            reason: kc_err.to_string(),
        });
    }

    // On platforms where the keychain is always present (macOS, Windows), any error
    // other than NotFound means locked/denied -> refuse. On Linux, LockedOrDenied or
    // InvalidEncoding refuses, while Unavailable (e.g. headless / dbus-run-session with
    // no keyring) falls back to minting into the 0600 `.credential_key` file as Go does
    // (internal/config/config.go:587-590, 615-619).
    let refuse_without_ciphertext = if backend.is_always_present() {
        !matches!(kc_err, KeychainError::NotFound)
    } else {
        !matches!(
            kc_err,
            KeychainError::NotFound | KeychainError::Unavailable(_)
        )
    };
    if refuse_without_ciphertext {
        return Err(MasterKeyError::KeychainLocked(kc_err.to_string()));
    }

    if !allow_mint {
        return Err(MasterKeyError::RefusedNoMint {
            reason: "master key not yet created (dry run)".to_owned(),
        });
    }

    let key =
        MasterKey::generate().map_err(|e| MasterKeyError::PersistenceFailed(e.to_string()))?;
    let encoded = Secret::new(key.to_base64());
    // Only a confirmed NotFound proves the shared slot is empty. After Unavailable the
    // slot may hold another data folder's key, so the new key goes to this folder's
    // fallback file and the slot is never written.
    // Known limitation: nothing serialises this check and the write across data folders.
    // Two new folders of one OS account that mint at the same moment can both see the
    // slot empty, and the later write replaces the earlier key. Closing it needs an
    // account-wide lock held from the slot read to the write.
    let slot_confirmed_empty = matches!(kc_err, KeychainError::NotFound);
    if !slot_confirmed_empty
        || backend
            .set(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &encoded)
            .is_err()
    {
        write_private_atomic(fallback_path, encoded.expose().as_bytes())
            .map_err(|e| MasterKeyError::PersistenceFailed(e.to_string()))?;
    }
    Ok(ResolvedMasterKey {
        key,
        origin: KeyOrigin::Minted,
    })
}

/// Check the stored key without creating one.
/// Refuses locked, malformed, unreadable, or non-authenticating stored keys regardless of
/// whether the database exists yet, while permitting a genuinely absent key when no
/// ciphertext exists and the backend permits key creation.
pub fn preflight_master_key(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    has_ciphertext: bool,
    sample_ciphertext: Option<&str>,
) -> Result<(), MasterKeyError> {
    let samples: Vec<String> = sample_ciphertext.map(str::to_owned).into_iter().collect();
    preflight_master_key_with_samples(backend, app_dir, has_ciphertext, &samples)
}

/// Multi-sample variant of [`preflight_master_key`] (O4): passes if ANY sampled
/// ciphertext authenticates with the stored key; refuses only if NONE do.
pub fn preflight_master_key_with_samples(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    has_ciphertext: bool,
    samples: &[String],
) -> Result<(), MasterKeyError> {
    match resolve_master_key_with_samples(backend, app_dir, has_ciphertext, samples, false) {
        Ok(_) => Ok(()),
        Err(MasterKeyError::RefusedNoMint { .. }) if !has_ciphertext && samples.is_empty() => {
            Ok(())
        }
        Err(err) => Err(err),
    }
}

pub fn resolve_master_key_with_sample(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    has_ciphertext: bool,
    sample_ciphertext: Option<&str>,
    allow_mint: bool,
) -> Result<ResolvedMasterKey, MasterKeyError> {
    let samples: Vec<String> = sample_ciphertext.map(str::to_owned).into_iter().collect();
    resolve_master_key_with_samples(backend, app_dir, has_ciphertext, &samples, allow_mint)
}

pub fn resolve_master_key_with_samples(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    has_ciphertext: bool,
    samples: &[String],
    allow_mint: bool,
) -> Result<ResolvedMasterKey, MasterKeyError> {
    let mut kc_auth_failed = false;
    let kc_err = match backend.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY) {
        Ok(secret) if !secret.expose().trim().is_empty() => {
            let key = MasterKey::from_base64(secret.expose())
                .map_err(|e| MasterKeyError::MalformedKey(e.to_string()))?;
            if !samples.is_empty() {
                if samples.iter().any(|ct| key.decrypt(ct).is_ok()) {
                    return Ok(ResolvedMasterKey {
                        key,
                        origin: KeyOrigin::Keychain,
                    });
                }
                kc_auth_failed = true;
                KeychainError::InvalidEncoding(
                    "keychain master key failed to decrypt stored ciphertext".to_owned(),
                )
            } else {
                return Ok(ResolvedMasterKey {
                    key,
                    origin: KeyOrigin::Keychain,
                });
            }
        }
        Ok(_) => KeychainError::NotFound,
        Err(err) => err,
    };

    let fallback_path = app_dir.join(FALLBACK_MASTER_KEY);
    match cashpilot_config::secrets::read_key_file(&fallback_path) {
        Ok(raw) if !raw.trim().is_empty() => {
            let key = MasterKey::from_base64(&raw)
                .map_err(|e| MasterKeyError::MalformedKey(e.to_string()))?;
            if !samples.is_empty() {
                if samples.iter().any(|ct| key.decrypt(ct).is_ok()) {
                    return Ok(ResolvedMasterKey {
                        key,
                        origin: KeyOrigin::FallbackFile,
                    });
                }
                return Err(MasterKeyError::RefusedNoMint {
                    reason: "stored master key failed AES-GCM authentication against existing ciphertext"
                        .to_owned(),
                });
            }
            return Ok(ResolvedMasterKey {
                key,
                origin: KeyOrigin::FallbackFile,
            });
        }
        Ok(_) | Err(cashpilot_config::secrets::FileError::Io(std::io::ErrorKind::NotFound)) => {}
        Err(cashpilot_config::secrets::FileError::NotRegular) => {
            return Err(MasterKeyError::MalformedKey(
                ".credential_key is not a regular file".to_owned(),
            ));
        }
        Err(cashpilot_config::secrets::FileError::TooLarge) => {
            return Err(MasterKeyError::MalformedKey(
                ".credential_key exceeds 64 KiB limit".to_owned(),
            ));
        }
        Err(cashpilot_config::secrets::FileError::Io(kind)) => {
            return Err(MasterKeyError::MalformedKey(format!(
                "could not read .credential_key ({kind})"
            )));
        }
    }

    if kc_auth_failed {
        return Err(MasterKeyError::RefusedNoMint {
            reason: "keychain master key failed AES-GCM authentication against existing ciphertext and no matching .credential_key exists"
                .to_owned(),
        });
    }

    finish_missing_master_key(
        backend,
        &fallback_path,
        kc_err,
        has_ciphertext || !samples.is_empty(),
        allow_mint,
    )
}

/// Read a non-master Desktop secret (e.g. `fleet-api-key`) keychain-first, then 0600 fallback.
/// Never modifies existing keychain entries on read (§5.4).
pub fn read_secret(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    account: &str,
    fallback_file: &str,
) -> Result<Option<Secret>, KeychainError> {
    let kc_err = match backend.get(KEYRING_SERVICE, account) {
        Ok(secret) if !secret.expose().trim().is_empty() => return Ok(Some(secret)),
        Ok(_) => KeychainError::NotFound,
        Err(err) => err,
    };

    let path = app_dir.join(fallback_file);
    match cashpilot_config::secrets::read_key_file(&path) {
        Ok(raw) => {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Ok(Some(Secret::new(trimmed.to_owned())));
            }
        }
        Err(cashpilot_config::secrets::FileError::Io(std::io::ErrorKind::NotFound)) => {}
        Err(cashpilot_config::secrets::FileError::NotRegular) => {
            return Err(KeychainError::InvalidEncoding(format!(
                "{fallback_file} is not a regular file"
            )));
        }
        Err(cashpilot_config::secrets::FileError::TooLarge) => {
            return Err(KeychainError::InvalidEncoding(format!(
                "{fallback_file} exceeds 64 KiB limit"
            )));
        }
        Err(cashpilot_config::secrets::FileError::Io(kind)) => {
            return Err(KeychainError::Unavailable(format!(
                "could not read {fallback_file} ({kind})"
            )));
        }
    }

    let propagate_err = if backend.is_always_present() {
        !matches!(kc_err, KeychainError::NotFound)
    } else {
        !matches!(
            kc_err,
            KeychainError::NotFound | KeychainError::Unavailable(_)
        )
    };
    if propagate_err {
        return Err(kc_err);
    }
    Ok(None)
}

/// Write a Desktop secret keychain-first, removing the fallback file only when
/// the keychain write succeeds (matching Go `writeSecret`).
/// If the keychain write fails while a readable keychain entry still exists
/// (which `read_secret` would prefer over the fallback), return an error rather
/// than writing a shadowed fallback file. The same holds when the entry's state
/// cannot be read (locked, denied, undecodable): the fallback is written only for a
/// confirmed missing entry or a backend known to be absent.
pub fn write_secret(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    account: &str,
    fallback_file: &str,
    value: &Secret,
) -> Result<(), String> {
    let path = app_dir.join(fallback_file);
    match backend.set(KEYRING_SERVICE, account, value) {
        Ok(()) => {
            // The keychain holds the new value; a stale fallback that cannot be removed
            // is reported so the caller retries instead of believing cleanup finished.
            return match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!(
                    "updated keychain entry {account}, but could not remove its old fallback copy ({}); retry to finish the cleanup",
                    e.kind()
                )),
            };
        }
        Err(set_err) => match backend.get(KEYRING_SERVICE, account) {
            Ok(existing) if !existing.expose().trim().is_empty() => {
                return Err(format!(
                    "failed to update keychain entry {account} ({set_err}); refusing to write fallback because existing keychain entry would still take precedence"
                ));
            }
            // Confirmed empty or missing: the fallback file is what readers will use.
            Ok(_) | Err(KeychainError::NotFound) => {}
            // No keychain backend at all (Linux without Secret Service): readers fall
            // back to the file too, as `read_secret` does.
            Err(KeychainError::Unavailable(_)) if !backend.is_always_present() => {}
            // Locked, denied, undecodable or otherwise unknown: an existing entry may
            // still be there and would shadow the fallback once the keychain unlocks,
            // so publishing the new value now could not be read back. Refuse.
            Err(get_err) => {
                return Err(format!(
                    "failed to update keychain entry {account} ({set_err}) and its current state is unknown ({get_err}); refusing to write fallback"
                ));
            }
        },
    }
    write_private_atomic(&path, value.expose().as_bytes())
        .map_err(|e| format!("failed to write fallback secret file {fallback_file}: {e}"))
}

/// Remove all CashPilot Desktop entries from the OS keychain
/// (`--uninstall-cleanup --delete-data --delete-shared-keychain`).
pub fn delete_all_keychain_secrets(backend: &dyn KeychainBackend) -> Result<(), String> {
    let mut errors = Vec::new();
    for account in ALL_KEYCHAIN_ACCOUNTS {
        match backend.delete(KEYRING_SERVICE, account) {
            Ok(()) | Err(KeychainError::NotFound) => {}
            Err(err) => errors.push(format!("{account}: {err}")),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// Live OS keychain backend compatible with `go-keyring@v0.2.8` on macOS, Windows, and Linux.
pub struct OsKeychain;

impl KeychainBackend for OsKeychain {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        os_impl::get(service, account)
    }

    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        os_impl::set(service, account, value)
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        os_impl::delete(service, account)
    }

    fn is_always_present(&self) -> bool {
        cfg!(any(target_os = "macos", target_os = "windows"))
    }

    #[cfg(target_os = "linux")]
    fn check_for_cleanup(&self) -> Result<(), KeychainError> {
        os_impl::check_for_cleanup()
    }
}

#[cfg(target_os = "macos")]
mod os_impl {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    const SECURITY_BIN: &str = "/usr/bin/security";

    pub fn get(service: &str, account: &str) -> Result<Secret, KeychainError> {
        macos_security_get_via(service, account, |args| {
            let output = Command::new(SECURITY_BIN)
                .args(args)
                .output()
                .map_err(|e| e.to_string())?;
            Ok((
                output.status.success(),
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ))
        })
    }

    pub fn set(service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        let encoded = encode_go_keyring_macos(value.expose());
        let line = format!(
            "add-generic-password -U -s {} -a {} -w {}\n",
            shell_quote_security(service),
            shell_quote_security(account),
            shell_quote_security(&encoded),
        );
        let mut child = Command::new(SECURITY_BIN)
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| KeychainError::Unavailable(e.to_string()))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(line.as_bytes())
                .map_err(|e| KeychainError::Unavailable(e.to_string()))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|e| KeychainError::Unavailable(e.to_string()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(KeychainError::LockedOrDenied(stderr.trim().to_owned()));
        }
        Ok(())
    }

    pub fn delete(service: &str, account: &str) -> Result<(), KeychainError> {
        let output = Command::new(SECURITY_BIN)
            .args(["delete-generic-password", "-s", service, "-a", account])
            .output()
            .map_err(|e| KeychainError::Unavailable(e.to_string()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("could not be found") {
                return Err(KeychainError::NotFound);
            }
            return Err(KeychainError::LockedOrDenied(stderr.trim().to_owned()));
        }
        Ok(())
    }

    fn shell_quote_security(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('\'');
        for ch in s.chars() {
            if ch == '\'' {
                out.push_str("'\\''");
            } else {
                out.push(ch);
            }
        }
        out.push('\'');
        out
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod os_impl {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    };

    fn wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    pub fn get(service: &str, account: &str) -> Result<Secret, KeychainError> {
        windows_cred_read_via(service, account, |target_str| {
            let target = wide_null(target_str);
            let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
            if ok == 0 {
                return Err(unsafe { GetLastError() });
            }
            let bytes = unsafe {
                let cred = &*cred_ptr;
                if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(
                        cred.CredentialBlob,
                        cred.CredentialBlobSize as usize,
                    )
                    .to_vec()
                }
            };
            unsafe { CredFree(cred_ptr as *const _) };
            Ok(bytes)
        })
    }

    pub fn set(service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        let mut target = wide_null(&windows_target_name(service, account));
        let mut user = wide_null(account);
        let mut blob = value.expose().as_bytes().to_vec();
        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            Comment: ptr::null_mut(),
            LastWritten: windows_sys::Win32::Foundation::FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            CredentialBlobSize: u32::try_from(blob.len())
                .map_err(|_| KeychainError::InvalidEncoding("secret too large".to_owned()))?,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: ptr::null_mut(),
            TargetAlias: ptr::null_mut(),
            UserName: user.as_mut_ptr(),
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(KeychainError::LockedOrDenied(format!("Win32 error {err}")));
        }
        Ok(())
    }

    pub fn delete(service: &str, account: &str) -> Result<(), KeychainError> {
        let target = wide_null(&windows_target_name(service, account));
        let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Err(KeychainError::NotFound);
            }
            return Err(KeychainError::LockedOrDenied(format!("Win32 error {err}")));
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod os_impl {
    use super::*;
    use secret_service::{EncryptionType, SecretService};
    use std::collections::HashMap;

    fn run_rt<F, T>(fut: F) -> Result<T, KeychainError>
    where
        F: std::future::Future<Output = Result<T, KeychainError>>,
    {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| KeychainError::Unavailable(format!("tokio runtime: {e}")))?;
        rt.block_on(fut)
    }

    pub fn check_for_cleanup() -> Result<(), KeychainError> {
        use secret_service::Error;
        use std::io::ErrorKind;

        let denied = |e: Error| KeychainError::LockedOrDenied(e.to_string());
        // zbus reports the socket of a bus that is not there in a variant of its own, and
        // secret-service does not know it.
        let no_bus = |e: &Error| {
            matches!(e, Error::Zbus(zbus::Error::Connection(io, _))
                if matches!(io.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused))
        };
        run_rt(async {
            // Only a missing bus, service or collection permits file-only cleanup.
            // A failed lock check or a denied search must leave the folder usable.
            let ss = SecretService::connect(EncryptionType::Dh)
                .await
                .map_err(|e| {
                    if matches!(&e, Error::Unavailable)
                        || no_bus(&e)
                        || matches!(&e, Error::Zbus(zbus::Error::MethodError(name, ..))
                        if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown")
                    {
                        KeychainError::Unavailable(e.to_string())
                    } else {
                        denied(e)
                    }
                })?;
            let collections = ss.get_all_collections().await.map_err(denied)?;
            let login = collections
                .into_iter()
                .find(|c| c.collection_path.as_str() == LINUX_LOGIN_COLLECTION_PATH);
            let collection = match login {
                Some(login) => login,
                None => ss.get_default_collection().await.map_err(|e| match e {
                    Error::NoResult => KeychainError::Unavailable(e.to_string()),
                    _ => denied(e),
                })?,
            };
            if collection.is_locked().await.map_err(denied)? {
                return Err(denied(Error::Locked));
            }
            for &account in ALL_KEYCHAIN_ACCOUNTS {
                let attrs = HashMap::from([("service", KEYRING_SERVICE), ("username", account)]);
                for item in collection.search_items(attrs).await.map_err(denied)? {
                    if item.is_locked().await.map_err(denied)? {
                        return Err(denied(Error::Locked));
                    }
                }
            }
            Ok(())
        })
    }

    async fn open_linux_collection<'a>(
        ss: &'a SecretService<'a>,
    ) -> Result<secret_service::Collection<'a>, KeychainError> {
        if let Ok(all) = ss.get_all_collections().await
            && let Some(login) = all
                .into_iter()
                .find(|c| c.collection_path.as_str() == LINUX_LOGIN_COLLECTION_PATH)
        {
            return Ok(login);
        }
        ss.get_default_collection()
            .await
            .map_err(|e| KeychainError::Unavailable(format!("default collection: {e}")))
    }

    pub fn get(service: &str, account: &str) -> Result<Secret, KeychainError> {
        linux_secret_service_get_via(service, account, |attrs| {
            let owned_attrs: Vec<(String, String)> = attrs
                .iter()
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
            run_rt(async move {
                let ss = SecretService::connect(EncryptionType::Dh)
                    .await
                    .map_err(|e| {
                        map_linux_secret_service_op_error(LinuxSecretOp::Connect, e.to_string())
                    })?;
                let collection = open_linux_collection(&ss).await?;
                let coll_locked = collection.is_locked().await.map_err(|e| {
                    map_linux_secret_service_op_error(
                        LinuxSecretOp::CollectionLockCheck,
                        e.to_string(),
                    )
                })?;
                if coll_locked {
                    collection.unlock().await.map_err(|e| {
                        map_linux_secret_service_op_error(
                            LinuxSecretOp::CollectionUnlock,
                            e.to_string(),
                        )
                    })?;
                }
                let search_map: HashMap<&str, &str> = owned_attrs
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                let items = collection.search_items(search_map).await.map_err(|e| {
                    map_linux_secret_service_op_error(LinuxSecretOp::SearchItems, e.to_string())
                })?;
                let Some(item) = items.into_iter().next() else {
                    return Ok(None);
                };
                let item_locked = item.is_locked().await.map_err(|e| {
                    map_linux_secret_service_op_error(LinuxSecretOp::ItemLockCheck, e.to_string())
                })?;
                if item_locked {
                    item.unlock().await.map_err(|e| {
                        map_linux_secret_service_op_error(LinuxSecretOp::ItemUnlock, e.to_string())
                    })?;
                }
                let bytes = item.get_secret().await.map_err(|e| {
                    map_linux_secret_service_op_error(LinuxSecretOp::GetSecret, e.to_string())
                })?;
                Ok(Some(bytes))
            })
        })
    }

    pub fn set(service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        let svc = service.to_owned();
        let acct = account.to_owned();
        let label = linux_secret_label(service, account);
        let secret_bytes = value.expose().as_bytes().to_vec();
        run_rt(async move {
            let ss = SecretService::connect(EncryptionType::Dh)
                .await
                .map_err(|e| KeychainError::Unavailable(format!("D-Bus Secret Service: {e}")))?;
            let collection = open_linux_collection(&ss).await?;
            if collection.is_locked().await.unwrap_or(false) {
                collection
                    .unlock()
                    .await
                    .map_err(|e| KeychainError::LockedOrDenied(e.to_string()))?;
            }
            let attrs = HashMap::from([("service", svc.as_str()), ("username", acct.as_str())]);
            collection
                .create_item(
                    &label,
                    attrs,
                    &secret_bytes,
                    true,
                    LINUX_SECRET_CONTENT_TYPE,
                )
                .await
                .map_err(|e| KeychainError::Unavailable(format!("create_item: {e}")))?;
            Ok(())
        })
    }

    pub fn delete(service: &str, account: &str) -> Result<(), KeychainError> {
        let svc = service.to_owned();
        let acct = account.to_owned();
        run_rt(async move {
            let ss = SecretService::connect(EncryptionType::Dh)
                .await
                .map_err(|e| KeychainError::Unavailable(format!("D-Bus Secret Service: {e}")))?;
            let collection = open_linux_collection(&ss).await?;
            if collection.is_locked().await.unwrap_or(false) {
                collection
                    .unlock()
                    .await
                    .map_err(|e| KeychainError::LockedOrDenied(e.to_string()))?;
            }
            let attrs = HashMap::from([("service", svc.as_str()), ("username", acct.as_str())]);
            let items = collection
                .search_items(attrs)
                .await
                .map_err(|e| KeychainError::Unavailable(format!("search_items: {e}")))?;
            if items.is_empty() {
                return Err(KeychainError::NotFound);
            }
            for item in items {
                item.delete()
                    .await
                    .map_err(|e| KeychainError::Unavailable(format!("delete: {e}")))?;
            }
            Ok(())
        })
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod os_impl {
    use super::*;

    pub fn get(_service: &str, _account: &str) -> Result<Secret, KeychainError> {
        Err(KeychainError::Unavailable(
            "unsupported OS keychain".to_owned(),
        ))
    }

    pub fn set(_service: &str, _account: &str, _value: &Secret) -> Result<(), KeychainError> {
        Err(KeychainError::Unavailable(
            "unsupported OS keychain".to_owned(),
        ))
    }

    pub fn delete(_service: &str, _account: &str) -> Result<(), KeychainError> {
        Err(KeychainError::Unavailable(
            "unsupported OS keychain".to_owned(),
        ))
    }
}
