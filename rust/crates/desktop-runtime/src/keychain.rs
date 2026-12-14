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
//! - Linux: freedesktop Secret Service (`service` and `username` attributes) via `secret-tool`, falling back
//!   to 0600 files when the session secret service is unavailable.

use crate::crypto::{MasterKey, write_private_atomic};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rusqlite::Connection;
use std::fmt;
use std::fs;
use std::path::Path;

/// A Desktop secret string (keychain value, collector key, fleet token, pairing token).
/// Never derives `Debug` and never prints its raw contents.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<hidden>)")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<hidden>")
    }
}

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

/// All keychain accounts removed by `--uninstall-cleanup --delete-data`.
pub const ALL_KEYCHAIN_ACCOUNTS: &[&str] = &[
    ACCOUNT_MASTER_KEY,
    ACCOUNT_FLEET_KEY,
    ACCOUNT_PAIRING,
    ACCOUNT_PAIRING_ALT,
    ACCOUNT_SECUREVM_PASSWORDS,
    ACCOUNT_LEGACY_ENROL,
    ACCOUNT_LEGACY_WORKER,
];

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
    /// No-mint rule triggered: database contains ciphertext but no readable
    /// master key was found in the keychain or `.credential_key`.
    RefusedNoMint { reason: String },
    /// Keychain is locked or denied access on macOS/Windows.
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
                "credential master key is unreadable while the database holds encrypted data ({reason}); refusing to mint a new key"
            ),
            Self::KeychainLocked(msg) => write!(
                f,
                "credential master key is present but unreadable (keychain locked or access denied: {msg}); refusing to regenerate"
            ),
            Self::MalformedKey(msg) => write!(f, "stored credential master key is invalid: {msg}"),
            Self::PersistenceFailed(msg) => write!(f, "failed to store new master key: {msg}"),
        }
    }
}

impl std::error::Error for MasterKeyError {}

/// Inspect a Desktop SQLite database to determine whether it holds ANY
/// encrypted ciphertext (`credentials.value`, `fleet_devices.api_key_enc`, or `proxies.value`).
pub fn db_has_ciphertext(db: &Connection) -> Result<bool, rusqlite::Error> {
    for (table, column) in [
        ("credentials", "value"),
        ("fleet_devices", "api_key_enc"),
        ("proxies", "value"),
    ] {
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
        let has_rows: bool = db.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM {table} WHERE {column} IS NOT NULL AND trim({column}) != '')"
            ),
            [],
            |row| row.get(0),
        )?;
        if has_rows {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Resolve the Desktop master key enforcing the **no-mint rule** (§4 row 4, §5.1 step 4,
/// matrix row 28):
///
/// 1. Try the OS keychain (`CashPilot Desktop` / `credential-master-key`) — never modifies
///    an existing keychain entry (§5.4).
/// 2. Try the 0600 fallback file `<appDir>/.credential_key`.
/// 3. If neither yields a valid 32-byte key:
///    - If `has_ciphertext` is true → **REFUSE** and NEVER mint (on every OS, for any error).
///    - If keychain returned `LockedOrDenied` on macOS/Windows → **REFUSE** and never mint.
///    - If `allow_mint` is false (e.g. `--check` dry-run) → **REFUSE** without writing.
///    - Otherwise (fresh install with no ciphertext) → mint a 32-byte key and persist
///      keychain-first with 0600 `.credential_key` fallback.
pub fn resolve_master_key(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    has_ciphertext: bool,
    allow_mint: bool,
) -> Result<ResolvedMasterKey, MasterKeyError> {
    let kc_err = match backend.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY) {
        Ok(secret) if !secret.expose().trim().is_empty() => {
            let key = MasterKey::from_base64(secret.expose())
                .map_err(|e| MasterKeyError::MalformedKey(e.to_string()))?;
            return Ok(ResolvedMasterKey {
                key,
                origin: KeyOrigin::Keychain,
            });
        }
        Ok(_) => KeychainError::NotFound,
        Err(err) => err,
    };

    let fallback_path = app_dir.join(FALLBACK_MASTER_KEY);
    if let Ok(raw) = fs::read_to_string(&fallback_path)
        && !raw.trim().is_empty()
    {
        let key = MasterKey::from_base64(&raw)
            .map_err(|e| MasterKeyError::MalformedKey(e.to_string()))?;
        return Ok(ResolvedMasterKey {
            key,
            origin: KeyOrigin::FallbackFile,
        });
    }

    // No-mint rule: ciphertext present + unreadable/missing key -> ALWAYS refuse, NEVER mint.
    if has_ciphertext {
        return Err(MasterKeyError::RefusedNoMint {
            reason: kc_err.to_string(),
        });
    }

    if backend.is_always_present() && !matches!(kc_err, KeychainError::NotFound) {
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
    if backend
        .set(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &encoded)
        .is_err()
    {
        write_private_atomic(&fallback_path, encoded.expose().as_bytes())
            .map_err(|e| MasterKeyError::PersistenceFailed(e.to_string()))?;
    }
    Ok(ResolvedMasterKey {
        key,
        origin: KeyOrigin::Minted,
    })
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
    if let Ok(raw) = fs::read_to_string(&path) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(Some(Secret::new(trimmed.to_owned())));
        }
    }

    if backend.is_always_present() && !matches!(kc_err, KeychainError::NotFound) {
        return Err(kc_err);
    }
    Ok(None)
}

/// Write a Desktop secret keychain-first, removing the fallback file only when
/// the keychain write succeeds (matching Go `writeSecret`).
pub fn write_secret(
    backend: &dyn KeychainBackend,
    app_dir: &Path,
    account: &str,
    fallback_file: &str,
    value: &Secret,
) -> Result<(), String> {
    let path = app_dir.join(fallback_file);
    if backend.set(KEYRING_SERVICE, account, value).is_ok() {
        let _ = fs::remove_file(&path);
        return Ok(());
    }
    write_private_atomic(&path, value.expose().as_bytes())
        .map_err(|e| format!("failed to write fallback secret file {fallback_file}: {e}"))
}

/// Remove all CashPilot Desktop entries from the OS keychain (`--uninstall-cleanup --delete-data`).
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
}

#[cfg(target_os = "macos")]
mod os_impl {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    const SECURITY_BIN: &str = "/usr/bin/security";

    pub fn get(service: &str, account: &str) -> Result<Secret, KeychainError> {
        let output = Command::new(SECURITY_BIN)
            .args(["find-generic-password", "-s", service, "-wa", account])
            .output()
            .map_err(|e| KeychainError::Unavailable(e.to_string()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            if stderr.contains("could not be found") || stdout.contains("could not be found") {
                return Err(KeychainError::NotFound);
            }
            return Err(KeychainError::LockedOrDenied(stderr.trim().to_owned()));
        }
        let raw = String::from_utf8_lossy(&output.stdout);
        let decoded = decode_go_keyring_macos(&raw)?;
        Ok(Secret::new(decoded))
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
        let target = wide_null(&windows_target_name(service, account));
        let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Err(KeychainError::NotFound);
            }
            return Err(KeychainError::LockedOrDenied(format!("Win32 error {err}")));
        }
        let result = unsafe {
            let cred = &*cred_ptr;
            let slice = if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
            };
            String::from_utf8(slice.to_vec())
                .map(Secret::new)
                .map_err(|e| KeychainError::InvalidEncoding(e.to_string()))
        };
        unsafe { CredFree(cred_ptr as *const _) };
        result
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

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod os_impl {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    pub fn get(service: &str, account: &str) -> Result<Secret, KeychainError> {
        let output = Command::new("secret-tool")
            .args(["lookup", "service", service, "username", account])
            .output()
            .map_err(|e| KeychainError::Unavailable(e.to_string()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.trim().is_empty() {
                return Err(KeychainError::NotFound);
            }
            return Err(KeychainError::Unavailable(stderr.trim().to_owned()));
        }
        let val = String::from_utf8_lossy(&output.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        if val.is_empty() {
            return Err(KeychainError::NotFound);
        }
        Ok(Secret::new(val))
    }

    pub fn set(service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        let label = format!("Password for '{account}' on '{service}'");
        let mut child = Command::new("secret-tool")
            .args([
                "store", "--label", &label, "service", service, "username", account,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| KeychainError::Unavailable(e.to_string()))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(value.expose().as_bytes())
                .map_err(|e| KeychainError::Unavailable(e.to_string()))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|e| KeychainError::Unavailable(e.to_string()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(KeychainError::Unavailable(stderr.trim().to_owned()));
        }
        Ok(())
    }

    pub fn delete(service: &str, account: &str) -> Result<(), KeychainError> {
        let output = Command::new("secret-tool")
            .args(["clear", "service", service, "username", account])
            .output()
            .map_err(|e| KeychainError::Unavailable(e.to_string()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(KeychainError::Unavailable(stderr.trim().to_owned()));
        }
        Ok(())
    }
}
