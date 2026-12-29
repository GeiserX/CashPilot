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
/// Decode standard base64 the way Go's `base64.StdEncoding.DecodeString` does after
/// `strings.TrimSpace`: surrounding whitespace is trimmed and `\r`/`\n` anywhere in
/// the text are ignored.
fn go_base64_decode(encoded: &str) -> Result<Vec<u8>, CryptoError> {
    let compact: String = encoded
        .trim()
        .chars()
        .filter(|c| *c != '\r' && *c != '\n')
        .collect();
    STANDARD
        .decode(compact)
        .map_err(|_| CryptoError::InvalidBase64)
}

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
        Self::from_bytes(&go_base64_decode(encoded)?)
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
        let sealed = go_base64_decode(encoded)?;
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
/// Go writes no other top-level key, so another key marks a malformed file.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeRegistry {
    #[serde(default, deserialize_with = "null_is_empty")]
    pub entries: BTreeMap<String, NativeRegistryEntry>,
}

/// Go reads `"entries": null` as a list without entries (`native.go:1515`).
fn null_is_empty<'de, D: serde::Deserializer<'de>>(
    entries: D,
) -> Result<BTreeMap<String, NativeRegistryEntry>, D::Error> {
    Ok(Option::deserialize(entries)?.unwrap_or_default())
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
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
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

/// The largest file [`read_regular_file_nonblocking`] reads: far more than any of the settings,
/// records and service definitions it is asked for.
pub const REGULAR_FILE_LIMIT: u64 = 16 << 20;

/// Read a file as text, refusing anything but a regular file. On Unix the open does
/// not wait for a writer, so a FIFO planted in its place fails at once. A file over
/// [`REGULAR_FILE_LIMIT`] is an error (`FileTooLarge`), never a shortened text.
pub fn read_regular_file_nonblocking(path: &Path) -> std::io::Result<String> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    read_regular_file(opts.open(path)?)
}

/// The text of an open file, by the rules of [`read_regular_file_nonblocking`].
fn read_regular_file(file: fs::File) -> std::io::Result<String> {
    use std::io::Read;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    // Counted while it is read, because a file can grow after its size was asked for.
    let mut bytes = Vec::new();
    file.take(REGULAR_FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > REGULAR_FILE_LIMIT {
        return Err(too_large(""));
    }
    String::from_utf8(bytes).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        )
    })
}

fn too_large(so: &str) -> std::io::Error {
    let limit = REGULAR_FILE_LIMIT >> 20;
    let text = format!("larger than {limit} MiB{so}");
    std::io::Error::new(std::io::ErrorKind::FileTooLarge, text)
}

/// Refuse to save what [`read_regular_file_nonblocking`] would refuse to read again. A
/// writer asks before it touches the file, so the old one stays.
pub fn check_can_be_read_again(data: &[u8]) -> std::io::Result<()> {
    if data.len() as u64 > REGULAR_FILE_LIMIT {
        return Err(too_large(", so nothing was written"));
    }
    Ok(())
}

/// Open a lock file for advisory locking without blocking on Unix non-regular files
/// (such as a FIFO with no reader), and reject any handle that is not a regular file.
pub fn open_regular_lock_file(path: &Path, create: bool) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(create).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Load `<appDir>/native/state.json` in Go's real `{"entries": {...}}` format.
/// Opens `state.json` relative to the validated `native/` directory without following
/// symlinks on either component so a symlink cannot supply another install's entries.
pub fn load_native_registry(app_dir: &Path) -> Result<Option<NativeRegistry>, String> {
    let raw = crate::fault::reached("read", Path::new("state.json"));
    let raw = match raw.and_then(|()| read_native_state_no_follow(app_dir)) {
        Ok(Some(s)) => s,
        Ok(None) => return Ok(None),
        Err(e) => return Err(format!("failed to read native/state.json: {e}")),
    };
    let reg: NativeRegistry = serde_json::from_str(&raw).map_err(|_| {
        "failed to parse native/state.json: invalid JSON format or field type".to_owned()
    })?;
    Ok(Some(reg))
}

#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn read_native_state_no_follow(app_dir: &Path) -> std::io::Result<Option<String>> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;

    let native_dir = app_dir.join("native");
    let c_dir = CString::new(native_dir.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL byte")
    })?;
    let dir_fd = unsafe {
        libc::open(
            c_dir.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if dir_fd < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(err);
    }
    // Wrap dir_fd in a File so it is always closed on every return path.
    let _dir_guard = unsafe { fs::File::from_raw_fd(dir_fd) };
    let c_file = CString::new("state.json").expect("static filename has no NUL");
    let file_fd = unsafe {
        libc::openat(
            dir_fd,
            c_file.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if file_fd < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(err);
    }
    let file = unsafe { fs::File::from_raw_fd(file_fd) };
    read_regular_file(file).map(Some)
}

#[cfg(not(unix))]
pub(crate) fn read_native_state_no_follow(app_dir: &Path) -> std::io::Result<Option<String>> {
    let native_dir = app_dir.join("native");
    match fs::symlink_metadata(&native_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "native/ must be a real directory, not a symlink",
            ));
        }
        Ok(_) => {}
    }
    let path = native_dir.join("state.json");
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(m) if m.file_type().is_symlink() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "native/state.json must not be a symlink",
            ));
        }
        Ok(_) => {}
    }
    match read_regular_file_nonblocking(&path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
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

struct StagingFileGuard {
    path: Option<std::path::PathBuf>,
}

impl StagingFileGuard {
    fn new(path: std::path::PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for StagingFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = fs::remove_file(p);
        }
    }
}

/// Format a protected, owner-only Windows SDDL security descriptor for private secret files:
/// `D:P(A;;FA;;;{user_sid})` blocks inherited ACEs (`P`) and grants Full Access only to `user_sid`.
#[cfg(any(windows, test))]
pub(crate) fn windows_private_file_sddl(user_sid: &str) -> String {
    format!("D:P(A;;FA;;;{user_sid})")
}

/// [`windows_private_file_sddl`] for a folder: new files (`OI`) and folders (`CI`) in it
/// inherit the same single entry.
#[cfg(any(windows, test))]
fn windows_private_dir_sddl(user_sid: &str) -> String {
    format!("D:P(A;OICI;FA;;;{user_sid})")
}

/// Paths shorter than this many UTF-16 units pass to Win32 unchanged; std uses the
/// same threshold (`MAX_PATH - 12`, the limit for a directory name).
#[cfg(any(windows, test))]
const WINDOWS_LEGACY_PATH_LIMIT: usize = 248;

/// Apply std's long-path rule to an absolute Windows path: below the legacy limit,
/// or already verbatim (`\\?\`) or a device path (`\\.\`), it is unchanged; a UNC
/// path `\\server\share\...` becomes `\\?\UNC\server\share\...`; a drive path
/// `C:\...` becomes `\\?\C:\...`.
#[cfg(any(windows, test))]
fn windows_long_path_str(abs: &str) -> String {
    if abs.encode_utf16().count() < WINDOWS_LEGACY_PATH_LIMIT
        || abs.starts_with(r"\\?\")
        || abs.starts_with(r"\\.\")
    {
        return abs.to_owned();
    }
    if let Some(unc) = abs.strip_prefix(r"\\") {
        return format!(r"\\?\UNC\{unc}");
    }
    format!(r"\\?\{abs}")
}

/// Make `path` absolute and normalized (as `GetFullPathNameW` does), then apply
/// [`windows_long_path_str`]. A verbatim path is used as given, because
/// normalizing would change its meaning.
#[cfg(windows)]
fn windows_long_path(path: &Path) -> std::io::Result<std::ffi::OsString> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let raw: Vec<u16> = path.as_os_str().encode_wide().collect();
    let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
    if raw.starts_with(&verbatim) {
        return Ok(path.as_os_str().to_owned());
    }
    let abs = std::path::absolute(path)?;
    match abs.to_str() {
        Some(s) => Ok(OsString::from(windows_long_path_str(s))),
        None => {
            // Unpaired surrogates: apply the same rule on the raw UTF-16 units.
            let units: Vec<u16> = abs.as_os_str().encode_wide().collect();
            if units.len() < WINDOWS_LEGACY_PATH_LIMIT {
                return Ok(abs.into_os_string());
            }
            let unc: Vec<u16> = r"\\".encode_utf16().collect();
            let mut out: Vec<u16>;
            if units.starts_with(&unc) {
                out = r"\\?\UNC\".encode_utf16().collect();
                out.extend_from_slice(&units[2..]);
            } else {
                out = verbatim.clone();
                out.extend_from_slice(&units);
            }
            Ok(OsString::from_wide(&out))
        }
    }
}

/// Run `create` with security attributes that give access to the current user only.
/// `sddl_for` turns the user's SID into the descriptor text.
#[cfg(windows)]
#[allow(unsafe_code)]
fn with_private_windows_access<T>(
    sddl_for: fn(&str) -> String,
    create: impl FnOnce(&windows_sys::Win32::Security::SECURITY_ATTRIBUTES) -> std::io::Result<T>,
) -> std::io::Result<T> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // 1. Read the current process user SID.
    let mut token = ptr::null_mut();
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut needed: u32 = 0;
    unsafe {
        GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        let err = std::io::Error::last_os_error();
        unsafe { CloseHandle(token) };
        return Err(err);
    }
    let mut buf = vec![0u8; needed as usize];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    unsafe { CloseHandle(token) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }

    let token_user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    let mut sid_wstr: *mut u16 = ptr::null_mut();
    let ok = unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_wstr) };
    if ok == 0 || sid_wstr.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let sid_str = unsafe {
        let mut len = 0usize;
        while *sid_wstr.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(sid_wstr, len));
        LocalFree(sid_wstr.cast());
        s
    };

    // 2. Build a protected DACL granting Full Access ONLY to the current user SID.
    let sddl = sddl_for(&sid_str);
    let sddl_wide: Vec<u16> = OsStr::new(&sddl).encode_wide().chain(Some(0)).collect();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_wide.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            ptr::null_mut(),
        )
    };
    if ok == 0 || sd.is_null() {
        return Err(std::io::Error::last_os_error());
    }

    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    let created = create(&sa);
    unsafe { LocalFree(sd.cast()) };
    created
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn create_private_windows_file(path: &Path) -> std::io::Result<fs::File> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    };

    // `CreateFileW` gets no long-path conversion, unlike std's `OpenOptions`. Apply
    // std's rule so a staging path at or above the legacy limit still opens.
    let long_path = windows_long_path(path)?;
    let path_wide: Vec<u16> = long_path.encode_wide().chain(Some(0)).collect();
    with_private_windows_access(windows_private_file_sddl, |access| {
        let handle = unsafe {
            CreateFileW(
                path_wide.as_ptr(),
                FILE_GENERIC_READ | FILE_GENERIC_WRITE,
                0,
                access,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { fs::File::from_raw_handle(handle as RawHandle) })
    })
}

/// Create the new file `path` for the current user only, from its first moment. For a file
/// that the user puts where he likes, so also on a drive that keeps no permissions (FAT,
/// some network shares): there it is a plain file. An existing path is an error.
pub fn create_private_file(path: &Path) -> std::io::Result<fs::File> {
    #[cfg(windows)]
    {
        // Such a drive mostly ignores the access rules. Some refuse the file because of them.
        private_or_plain(
            || create_private_windows_file(path),
            || windows_drive_keeps_permissions(path),
            || {
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
            },
        )
    }
    #[cfg(not(windows))]
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path)
    }
}

/// A plain file only where the drive says that it keeps no permissions. When it keeps them,
/// or does not answer, the refusal stands.
#[cfg(any(windows, test))]
fn private_or_plain<T>(
    private: impl FnOnce() -> std::io::Result<T>,
    keeps_permissions: impl FnOnce() -> std::io::Result<bool>,
    plain: impl FnOnce() -> std::io::Result<T>,
) -> std::io::Result<T> {
    private().or_else(|refused| match keeps_permissions() {
        Ok(false) => plain(),
        _ => Err(refused),
    })
}

/// Whether the drive or share that `path` is on stores access rules. The folder is asked,
/// because the file itself may not be there.
#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_drive_keeps_permissions(path: &Path) -> std::io::Result<bool> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
    /// winnt.h, kept here so the crate needs no SystemServices.
    const FILE_PERSISTENT_ACLS: u32 = 0x8;

    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    let long_path = windows_long_path(folder.unwrap_or(Path::new(".")))?;
    let wide: Vec<u16> = long_path.encode_wide().chain(Some(0)).collect();
    // The root is never longer than the path and its closing backslash.
    let mut root = vec![0u16; wide.len().max(260) + 1];
    // SAFETY: `wide` ends with a NUL, and `root` has the length that is given.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut flags = 0;
    // SAFETY: `root` ends with a NUL, and what is not asked for is null.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(flags & FILE_PERSISTENT_ACLS != 0)
}

/// Create the new folder `path` for the current user only. What is created in it gets the
/// same access: on Windows by inheritance, on Unix because nobody else can enter it.
/// An existing path is an error, never reused.
pub fn create_private_dir(path: &Path) -> std::io::Result<()> {
    crate::fault::reached("mkdir", path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new().mode(0o700).create(path)?;
        // The mode given to mkdir is masked by the umask.
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).inspect_err(|_| {
            let _ = fs::remove_dir(path);
        })
    }
    #[cfg(windows)]
    {
        create_private_windows_dir(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        fs::create_dir(path)
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn create_private_windows_dir(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
    let long_path = windows_long_path(path)?;
    let wide: Vec<u16> = long_path.encode_wide().chain(Some(0)).collect();
    with_private_windows_access(windows_private_dir_sddl, |access| {
        if unsafe { CreateDirectoryW(wide.as_ptr(), access) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    })
}

/// Give an existing folder access rights of its own, for the current user only, as
/// [`create_private_dir`] does for a new one. No parent can widen them later.
pub fn make_folder_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
    }
    #[cfg(windows)]
    {
        make_windows_folder_private(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn make_windows_folder_private(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW,
    };
    let long_path = windows_long_path(path)?;
    let wide: Vec<u16> = long_path.encode_wide().chain(Some(0)).collect();
    with_private_windows_access(windows_private_dir_sddl, |access| {
        // SAFETY: the path ends with a NUL, and the descriptor outlives the call.
        let ok = unsafe {
            SetFileSecurityW(
                wide.as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                access.lpSecurityDescriptor,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    })
}

/// Rename the folder `from` to `to` on the same disk, and never over something that is
/// there. The caller holds the lock under which `to` gets its name. The new name lasts
/// through a power loss only after [`sync_folder`] on both parents; Windows cannot sync a
/// folder, so there the move itself returns only once it is on the disk.
pub fn publish_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    crate::fault::reached("publish", to)?;
    match fs::symlink_metadata(to) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} is already there", to.display()),
            ));
        }
    }
    #[cfg(windows)]
    {
        // A virus scanner that looks at the new files can hold the folder for a moment.
        let mut attempt = 0;
        while let Err(err) = move_folder_write_through(from, to) {
            attempt += 1;
            if attempt == 20 {
                return Err(err);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    #[cfg(not(windows))]
    fs::rename(from, to)?;
    crate::fault::reached("published", to)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn move_folder_write_through(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let wide = |path: &Path| -> std::io::Result<Vec<u16>> {
        let long = windows_long_path(path)?;
        Ok(long.encode_wide().chain(Some(0)).collect())
    };
    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY: both paths end with a NUL and outlive the call. Without
    // `MOVEFILE_REPLACE_EXISTING` an existing target is an error.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Make the names in `dir` last through a power loss. Windows has no such call.
pub fn sync_folder(dir: &Path) -> std::io::Result<()> {
    crate::fault::reached("sync", dir)?;
    crate::client_id::sync_dir(dir)
}

/// Atomically write a private 0600 file:
/// - refuses more than [`REGULAR_FILE_LIMIT`] before it touches anything;
/// - uses a unique per-write temp filename (pid + counter) so concurrent writers never collide;
/// - explicitly sets 0600 on Unix and a protected owner-only DACL on Windows;
/// - removes the staging file on any write, sync, or rename error;
/// - fsyncs the file and (on Unix) its parent directory;
/// - on Windows, retries `fs::rename` briefly on sharing violations (matching Go `renameReplacing`).
pub fn write_private_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    write_private_atomic_report_published(path, data).map_err(|(_, e)| e)
}

/// Like [`write_private_atomic`], but on error returns `(published, err)` where
/// `published == true` means the rename succeeded and the new file is already visible
/// on disk even though the post-rename parent directory sync failed.
pub(crate) fn write_private_atomic_report_published(
    path: &Path,
    data: &[u8],
) -> Result<(), (bool, std::io::Error)> {
    use crate::fault::reached;
    use std::sync::atomic::{AtomicU64, Ordering};
    check_can_be_read_again(data).map_err(|e| (false, e))?;
    reached("write", path).map_err(|e| (false, e))?;

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| (false, e))?;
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
            .open(&tmp)
            .map_err(|e| (false, e))?;
        let mut guard = StagingFileGuard::new(tmp.clone());
        f.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| (false, e))?;
        f.write_all(data).map_err(|e| (false, e))?;
        f.sync_all().map_err(|e| (false, e))?;
        drop(f);
        // Open the parent before the rename so a missing or unreadable directory fails
        // with nothing published. A sync failure after the rename is still returned
        // with `published = true` so callers can reconcile live in-memory state.
        let dir = path
            .parent()
            .map(fs::File::open)
            .transpose()
            .map_err(|e| (false, e))?;
        reached("rename", path).map_err(|e| (false, e))?;
        fs::rename(&tmp, path).map_err(|e| (false, e))?;
        guard.disarm();
        reached("renamed", path).map_err(|e| (true, e))?;
        if let Some(dir) = dir {
            dir.sync_all().map_err(|e| (true, e))?;
        }
    }

    #[cfg(windows)]
    {
        use std::io::Write;
        let f = create_private_windows_file(&tmp).map_err(|e| (false, e))?;
        let mut guard = StagingFileGuard::new(tmp.clone());
        {
            let mut f = f;
            f.write_all(data).map_err(|e| (false, e))?;
            f.sync_all().map_err(|e| (false, e))?;
        }
        reached("rename", path).map_err(|e| (false, e))?;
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
            return Err((false, err));
        }
        guard.disarm();
        reached("renamed", path).map_err(|e| (true, e))?;
    }

    #[cfg(not(any(unix, windows)))]
    {
        use std::io::Write;
        let f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| (false, e))?;
        let mut guard = StagingFileGuard::new(tmp.clone());
        {
            let mut f = f;
            f.write_all(data).map_err(|e| (false, e))?;
            f.sync_all().map_err(|e| (false, e))?;
        }
        fs::rename(&tmp, path).map_err(|e| (false, e))?;
        guard.disarm();
    }

    reached("written", path).map_err(|e| (true, e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What moves out of a private folder keeps its access when the new parent is open.
    #[cfg(windows)]
    #[test]
    #[allow(unsafe_code)]
    fn a_folder_made_private_keeps_its_own_access_after_a_move() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Security::{
            DACL_SECURITY_INFORMATION, GetFileSecurityW, GetSecurityDescriptorControl,
            SE_DACL_PROTECTED,
        };
        let is_protected = |path: &Path| {
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let mut buf = vec![0u64; 512];
            let mut needed = 0;
            let (mut control, mut revision) = (0, 0);
            unsafe {
                assert_ne!(
                    GetFileSecurityW(
                        wide.as_ptr(),
                        DACL_SECURITY_INFORMATION,
                        buf.as_mut_ptr().cast(),
                        4096,
                        &mut needed
                    ),
                    0
                );
                assert_ne!(
                    GetSecurityDescriptorControl(
                        buf.as_mut_ptr().cast(),
                        &mut control,
                        &mut revision
                    ),
                    0
                );
            }
            control & SE_DACL_PROTECTED != 0
        };
        let open = tempfile::tempdir().unwrap();
        let work = open.path().join("work");
        create_private_dir(&work).unwrap();
        let copy = work.join("copy");
        fs::create_dir(&copy).unwrap();
        fs::write(copy.join("file"), b"data").unwrap();
        assert!(!is_protected(&copy), "a plain folder only inherits");
        make_folder_private(&copy).unwrap();
        let moved = open.path().join("copy");
        publish_folder(&copy, &moved).unwrap();
        assert!(is_protected(&moved));
        assert_eq!(fs::read(moved.join("file")).unwrap(), b"data");
    }

    /// CodeRabbit #1446 4949085529: the raw `CreateFileW` path gets std's long-path
    /// conversion. Short paths are unchanged; long drive and UNC paths gain the
    /// verbatim prefix; verbatim and device paths are left alone.
    #[test]
    fn r7_windows_long_path_rule_matches_std() {
        let short = r"C:\Users\Jane\AppData\Roaming\CashPilot\.config.json.1.0.tmp";
        assert_eq!(windows_long_path_str(short), short);

        let long_dir = format!(r"C:\Users\Jane\{}", "d".repeat(240));
        let long = format!(r"{long_dir}\.config.json.1234.5.tmp");
        assert!(long.encode_utf16().count() >= WINDOWS_LEGACY_PATH_LIMIT);
        assert_eq!(windows_long_path_str(&long), format!(r"\\?\{long}"));

        let unc = format!(r"\\server\share\{}\x.tmp", "u".repeat(250));
        assert_eq!(
            windows_long_path_str(&unc),
            format!(r"\\?\UNC\server\share\{}\x.tmp", "u".repeat(250))
        );

        let verbatim = format!(r"\\?\C:\{}", "v".repeat(300));
        assert_eq!(windows_long_path_str(&verbatim), verbatim);
        let device = format!(r"\\.\pipe\{}", "p".repeat(300));
        assert_eq!(windows_long_path_str(&device), device);

        // Exactly one unit below the limit stays unchanged; at the limit it converts.
        let below = format!(r"C:\{}", "b".repeat(WINDOWS_LEGACY_PATH_LIMIT - 4));
        assert_eq!(below.encode_utf16().count(), WINDOWS_LEGACY_PATH_LIMIT - 1);
        assert_eq!(windows_long_path_str(&below), below);
        let at = format!(r"C:\{}", "b".repeat(WINDOWS_LEGACY_PATH_LIMIT - 3));
        assert_eq!(windows_long_path_str(&at), format!(r"\\?\{at}"));
    }

    /// End to end on Windows: a staging path past the legacy limit still writes.
    /// Fails with ERROR_PATH_NOT_FOUND when `CreateFileW` receives the raw path.
    #[cfg(windows)]
    #[test]
    fn r7_write_private_atomic_handles_long_staging_paths() {
        use std::os::windows::ffi::OsStrExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let mut dir = tmp.path().to_path_buf();
        let pid = std::process::id();
        // Grow the directory until the actual staging path exceeds
        // WINDOWS_LEGACY_PATH_LIMIT in UTF-16 code units regardless of PID/counter length.
        loop {
            let sample_staging = dir.join(format!(".config.json.{pid}.0.tmp"));
            if sample_staging.as_os_str().encode_wide().count() > WINDOWS_LEGACY_PATH_LIMIT {
                break;
            }
            dir.push("cashpilot-long-dir");
        }
        let sample_staging = dir.join(format!(".config.json.{pid}.0.tmp"));
        assert!(
            sample_staging.as_os_str().encode_wide().count() > WINDOWS_LEGACY_PATH_LIMIT,
            "staging path must exceed WINDOWS_LEGACY_PATH_LIMIT ({WINDOWS_LEGACY_PATH_LIMIT} UTF-16 units)"
        );
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("config.json");
        write_private_atomic(&dest, b"{}").expect("long staging path must be created");
        assert_eq!(fs::read(&dest).unwrap(), b"{}");
    }

    #[test]
    fn r1_m02_windows_private_sddl_is_protected_and_owner_only() {
        let sddl = windows_private_file_sddl("S-1-5-21-1000-2000-3000-1001");
        assert_eq!(sddl, "D:P(A;;FA;;;S-1-5-21-1000-2000-3000-1001)");
        assert!(
            sddl.starts_with("D:P("),
            "DACL must be protected (no inheritance)"
        );
        assert!(!sddl.contains("WD"), "must not grant access to Everyone");
        assert!(
            !sddl.contains("BU"),
            "must not grant access to Builtin Users"
        );
    }

    #[test]
    fn only_a_drive_without_permissions_gets_a_plain_file() {
        use std::io::{Error, ErrorKind};
        let refused = || Err(Error::from(ErrorKind::PermissionDenied));
        let made = |private: Result<&'static str, Error>, keeps: Result<bool, Error>| {
            private_or_plain(|| private, || keeps, || Ok("plain"))
        };
        assert_eq!(made(refused(), Ok(false)).unwrap(), "plain");
        for keeps in [Ok(true), Err(Error::other("no answer"))] {
            let error = made(refused(), keeps).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        }
        assert_eq!(made(Ok("private"), Ok(false)).unwrap(), "private");
    }

    #[test]
    fn a_new_private_file_never_replaces_another() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("new");
        create_private_file(&path).unwrap();
        fs::write(&path, "first").unwrap();
        let error = create_private_file(&path).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&path).unwrap(), "first");
        #[cfg(windows)]
        {
            assert!(windows_drive_keeps_permissions(&path).unwrap());
            let never_made = tmp.path().join("never made");
            assert!(windows_drive_keeps_permissions(&never_made).unwrap());
            let sddl = windows_sddl_of(&path);
            assert!(is_protected_owner_only_sddl(&sddl).is_ok(), "{sddl}");
        }
    }

    #[cfg(windows)]
    #[allow(unsafe_code)]
    fn windows_sddl_of(path: &Path) -> String {
        use std::os::windows::ffi::OsStrExt;
        use std::ptr;
        use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
        use windows_sys::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
            SDDL_REVISION_1, SE_FILE_OBJECT,
        };
        use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let rc = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut sd,
            )
        };
        assert_eq!(rc, ERROR_SUCCESS, "GetNamedSecurityInfoW failed: {rc}");
        assert!(!sd.is_null());

        let mut sddl_ptr: *mut u16 = ptr::null_mut();
        let ok = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut sddl_ptr,
                ptr::null_mut(),
            )
        };
        unsafe { LocalFree(sd.cast()) };
        assert_ne!(
            ok, 0,
            "ConvertSecurityDescriptorToStringSecurityDescriptorW failed"
        );
        assert!(!sddl_ptr.is_null());

        unsafe {
            let mut len = 0usize;
            while *sddl_ptr.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(sddl_ptr, len));
            LocalFree(sddl_ptr.cast());
            s
        }
    }

    #[cfg(windows)]
    #[test]
    fn r3_windows_private_file_has_protected_owner_only_dacl() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file_path = tmp.path().join("private.bin");
        write_private_atomic(&file_path, b"payload").unwrap();
        let sddl = windows_sddl_of(&file_path);
        assert!(
            is_protected_owner_only_sddl(&sddl).is_ok(),
            "unexpected file DACL SDDL: {sddl} ({:?})",
            is_protected_owner_only_sddl(&sddl)
        );
    }

    /// Read from the disk after the rename: a folder moved into place keeps its access.
    #[cfg(windows)]
    #[test]
    fn a_published_folder_and_its_files_stay_private_on_windows() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (staged, published) = (tmp.path().join("staged"), tmp.path().join("published"));
        create_private_dir(&staged).unwrap();
        fs::create_dir(staged.join("data")).unwrap();
        fs::write(staged.join("data").join("copied.bin"), b"x").unwrap();
        publish_folder(&staged, &published).unwrap();
        let folder = windows_sddl_of(&published);
        assert!(is_protected_owner_only_sddl(&folder).is_ok(), "{folder}");
        for inside in ["data", r"data\copied.bin"] {
            let sddl = windows_sddl_of(&published.join(inside));
            assert_eq!(sddl.matches("(A;").count(), 1, "{inside}: {sddl}");
            assert!(!sddl.contains(";WD)") && !sddl.contains(";BU)"), "{sddl}");
        }
    }

    fn is_protected_owner_only_sddl(sddl: &str) -> Result<(), String> {
        if !sddl.starts_with("D:P") {
            return Err(format!("file DACL must be protected (D:P): {sddl}"));
        }
        if sddl.contains(";WD)") || sddl.contains(";BU)") || sddl.contains(";AU)") {
            return Err(format!(
                "file DACL must be owner-only without Everyone/Users/Authenticated Users: {sddl}"
            ));
        }
        Ok(())
    }

    #[test]
    fn r4_f3_windows_sddl_accepts_dpai_protected_dacl() {
        assert!(is_protected_owner_only_sddl("D:P(A;;FA;;;S-1-5-21-1000)").is_ok());
        assert!(
            is_protected_owner_only_sddl("D:PAI(A;;FA;;;S-1-5-21-1000)").is_ok(),
            "NTFS reports protected DACL with auto-inherited flag as D:PAI(...)"
        );
        assert!(is_protected_owner_only_sddl("D:AI(A;;FA;;;S-1-5-21-1000)").is_err());
        assert!(is_protected_owner_only_sddl("D:PAI(A;;FA;;;WD)").is_err());
    }

    #[test]
    fn a_private_windows_folder_hands_its_access_down() {
        assert_eq!(
            windows_private_dir_sddl("S-1-5-21-7"),
            "D:P(A;OICI;FA;;;S-1-5-21-7)"
        );
    }

    #[test]
    fn a_folder_is_published_once_and_never_over_another() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (staged, published) = (tmp.path().join("staged"), tmp.path().join("published"));
        create_private_dir(&staged).unwrap();
        assert!(create_private_dir(&staged).is_err(), "a folder was reused");
        fs::write(staged.join("new"), b"new").unwrap();
        // An empty folder too: plain `rename` on Unix would replace it.
        fs::create_dir(&published).unwrap();
        let err = publish_folder(&staged, &published).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(staged.join("new").exists());
        fs::remove_dir(&published).unwrap();
        publish_folder(&staged, &published).unwrap();
        assert_eq!(fs::read(published.join("new")).unwrap(), b"new");
        assert!(!staged.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&published).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[test]
    fn a_private_write_fails_at_each_point_and_leaves_one_whole_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("state.json");
        for (stop, expected) in [
            ("write state.json", "old"),
            ("rename state.json", "old"),
            ("renamed state.json", "new"),
            ("written state.json", "new"),
        ] {
            fs::write(&file, "old").unwrap();
            crate::fault::set_hook(Some(Box::new(move |point| {
                if point == stop {
                    return Err(std::io::Error::other("stopped"));
                }
                Ok(())
            })));
            let result = write_private_atomic_report_published(&file, b"new");
            crate::fault::set_hook(None);
            let (published, _) = result.expect_err(stop);
            assert_eq!(published, expected == "new", "{stop}");
            assert_eq!(fs::read_to_string(&file).unwrap(), expected, "{stop}");
            assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1, "{stop}");
        }
    }
}
