//! Fleet identity key and TLS leaf file management with flock locking and 0600 permissions.

use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use base64::Engine as _;
use fs2::FileExt;
use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256, PKCS_ED25519};
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;

use crate::{
    IDENTITY_KEY_FILE, LOCK_FILE, TLS_CHAIN_FILE, TLS_KEY_FILE,
    cert::{build_identity_cert, build_leaf_cert, cert_spki_der, verify_pinned_chain},
    endpoint_id,
};

const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const LOCK_POLL: Duration = Duration::from_millis(50);
const PLATFORM_UNSUPPORTED_ACL_DETAIL: &str =
    "private key ACL hardening is not supported on this platform";

#[derive(Debug)]
pub enum IdentityError {
    BrokenKey { path: PathBuf, detail: String },
    Unreadable { path: PathBuf, detail: String },
    LooseKey { path: PathBuf, detail: String },
    LockBusy { path: PathBuf, waited: Duration },
    Io { path: PathBuf, source: io::Error },
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BrokenKey { path, detail } => write!(f, "{}: {detail}", path.display()),
            Self::Unreadable { path, detail } => write!(f, "{}: {detail}", path.display()),
            Self::LooseKey { path, detail } => write!(f, "{}: {detail}", path.display()),
            Self::LockBusy { path, waited } => write!(
                f,
                "another process has held its lock file {} for over {:.1} s. \
                 Stop any other CashPilotClub that uses this data folder, then restart CashPilotClub",
                path.display(),
                waited.as_secs_f64()
            ),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
        }
    }
}

impl std::error::Error for IdentityError {}

pub struct Identity {
    raw_public_key: [u8; 32],
    pub tls_key_path: PathBuf,
    pub tls_chain_path: PathBuf,
    /// The leaf key and chain as read and checked under the folder lock. The
    /// listener builds its TLS config from these bytes, never by reopening the
    /// files, so a later start that rewrites the pair cannot hand it a mismatch.
    tls_key_pem: String,
    tls_chain_pem: Vec<u8>,
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("endpoint_id", &self.endpoint_id())
            .field("tls_key_path", &self.tls_key_path)
            .field("tls_chain_path", &self.tls_chain_path)
            .finish()
    }
}

impl Identity {
    pub fn endpoint_id(&self) -> String {
        endpoint_id(&self.raw_public_key)
    }

    /// The checked TLS leaf key PEM that pairs with [`Identity::tls_chain_pem`].
    pub fn tls_key_pem(&self) -> &str {
        &self.tls_key_pem
    }

    /// The checked `[leaf, identity]` chain PEM that pairs with [`Identity::tls_key_pem`].
    pub fn tls_chain_pem(&self) -> &[u8] {
        &self.tls_chain_pem
    }

    pub fn raw_public_key(&self) -> &[u8; 32] {
        &self.raw_public_key
    }
}

struct FolderLock {
    _file: Option<File>,
    locked: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LockFailure {
    Contended,
    Unsupported,
}

fn classify_lock_error(err: &io::Error) -> LockFailure {
    if err.kind() == io::ErrorKind::WouldBlock
        || err.raw_os_error() == fs2::lock_contended_error().raw_os_error()
    {
        LockFailure::Contended
    } else {
        LockFailure::Unsupported
    }
}

fn acquire_folder_lock(folder: &Path) -> Result<FolderLock, IdentityError> {
    acquire_folder_lock_with(folder, |f| f.try_lock_exclusive())
}

fn acquire_folder_lock_with<F>(folder: &Path, mut try_lock: F) -> Result<FolderLock, IdentityError>
where
    F: FnMut(&File) -> io::Result<()>,
{
    let lock_path = folder.join(LOCK_FILE);
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = match opts.open(&lock_path) {
        Ok(f) => f,
        Err(_) => {
            // Read-only /data or unwritable lock file: continue in read/hard-link only mode.
            return Ok(FolderLock {
                _file: None,
                locked: false,
            });
        }
    };
    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        match try_lock(&file) {
            Ok(()) => {
                return Ok(FolderLock {
                    _file: Some(file),
                    locked: true,
                });
            }
            Err(err) => {
                if classify_lock_error(&err) == LockFailure::Unsupported {
                    // ENOLCK / ENOTSUP / etc. (e.g. NFS without locking): enter read-only mode
                    // as 3.x does — works when files are valid, refuses to mint otherwise.
                    return Ok(FolderLock {
                        _file: None,
                        locked: false,
                    });
                }
                let now = Instant::now();
                if now >= deadline {
                    return Err(IdentityError::LockBusy {
                        path: lock_path,
                        waited: LOCK_TIMEOUT,
                    });
                }
                let sleep_for = LOCK_POLL.min(deadline - now);
                std::thread::sleep(sleep_for);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PrivateStatus {
    #[cfg_attr(not(unix), allow(dead_code))]
    Private,
    #[cfg_attr(not(unix), allow(dead_code))]
    Loose,
    #[cfg_attr(unix, allow(dead_code))]
    UnsupportedPlatform,
}

#[cfg(unix)]
fn ensure_private_with<F>(path: &Path, chmod: F) -> Result<PrivateStatus, io::Error>
where
    F: FnOnce(&Path, fs::Permissions) -> io::Result<()>,
{
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::metadata(path)?;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 == 0 {
        return Ok(PrivateStatus::Private);
    }
    match chmod(path, fs::Permissions::from_mode(0o600)) {
        Ok(()) => Ok(PrivateStatus::Private),
        Err(_) => Ok(PrivateStatus::Loose),
    }
}

#[cfg(unix)]
fn ensure_private(path: &Path) -> Result<PrivateStatus, io::Error> {
    ensure_private_with(path, |p, perm| fs::set_permissions(p, perm))
}

#[cfg(not(unix))]
fn ensure_private(_path: &Path) -> Result<PrivateStatus, io::Error> {
    // Do not claim private permissions without Windows ACL hardening.
    Ok(PrivateStatus::UnsupportedPlatform)
}

#[cfg(unix)]
fn fsync_dir(folder: &Path) -> io::Result<()> {
    let dir = File::open(folder)?;
    dir.sync_all()
}

#[cfg(not(unix))]
fn fsync_dir(_folder: &Path) -> io::Result<()> {
    Ok(())
}

/// Directory fsync errors that only mean "this filesystem does not do that":
/// EINVAL, ENOTSUP and EOPNOTSUPP, as `_FSYNC_UNSUPPORTED` in app/fleet_tls.py.
fn dir_sync_unsupported(err: &io::Error) -> bool {
    const EINVAL: i32 = 22;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    const NOT_SUPPORTED: &[i32] = &[45, 102];
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    const NOT_SUPPORTED: &[i32] = &[95];
    err.raw_os_error()
        .is_some_and(|code| code == EINVAL || NOT_SUPPORTED.contains(&code))
}

fn write_atomic(
    path: &Path,
    data: &[u8],
    mode: u32,
    replace: bool,
    locked: bool,
) -> Result<bool, IdentityError> {
    write_atomic_with(
        path,
        data,
        mode,
        replace,
        locked,
        |from, to| fs::hard_link(from, to),
        fsync_dir,
    )
}

/// `link` publishes a new file without replacing one; `dir_sync` flushes the folder.
fn write_atomic_with<L, F>(
    path: &Path,
    data: &[u8],
    mode: u32,
    replace: bool,
    locked: bool,
    link: L,
    dir_sync: F,
) -> Result<bool, IdentityError>
where
    L: FnOnce(&Path, &Path) -> io::Result<()>,
    F: FnOnce(&Path) -> io::Result<()>,
{
    let folder = path.parent().unwrap_or_else(|| Path::new("."));
    let mut rand_bytes = [0u8; 6];
    getrandom::fill(&mut rand_bytes).map_err(|e| IdentityError::Io {
        path: path.to_path_buf(),
        source: io::Error::other(e.to_string()),
    })?;
    let tmp_name = format!(
        "{}.{}.tmp",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("fleet"),
        hex::encode(rand_bytes)
    );
    let tmp_path = folder.join(tmp_name);

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = opts.open(&tmp_path).map_err(|source| IdentityError::Io {
        path: tmp_path.clone(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(mode));
    }
    let write_res = (|| -> io::Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(IdentityError::Io {
            path: tmp_path,
            source,
        });
    }

    let won = if replace {
        fs::rename(&tmp_path, path).map_err(|source| {
            let _ = fs::remove_file(&tmp_path);
            IdentityError::Io {
                path: path.to_path_buf(),
                source,
            }
        })?;
        true
    } else {
        match link(&tmp_path, path) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp_path);
                true
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&tmp_path);
                false
            }
            Err(err) => {
                let _ = fs::remove_file(&tmp_path);
                if !locked {
                    return Err(IdentityError::Io {
                        path: path.to_path_buf(),
                        source: err,
                    });
                }
                // Fallback when filesystem has no hard links (locked only).
                let mut ex = OpenOptions::new();
                ex.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    ex.mode(mode);
                }
                match ex.open(path) {
                    Ok(mut f) => {
                        // Set the mode on the descriptor before writing, so a
                        // restrictive umask cannot leave an unreadable key
                        // (app/fleet_tls.py fchmod before write).
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            if let Err(source) = f.set_permissions(fs::Permissions::from_mode(mode))
                            {
                                drop(f);
                                let _ = fs::remove_file(path);
                                return Err(IdentityError::Io {
                                    path: path.to_path_buf(),
                                    source,
                                });
                            }
                        }
                        if let Err(source) = f.write_all(data).and_then(|()| f.sync_all()) {
                            let _ = fs::remove_file(path);
                            return Err(IdentityError::Io {
                                path: path.to_path_buf(),
                                source,
                            });
                        }
                        true
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
                    Err(source) => {
                        return Err(IdentityError::Io {
                            path: path.to_path_buf(),
                            source,
                        });
                    }
                }
            }
        }
    };
    if won {
        match dir_sync(folder) {
            Ok(()) => {}
            Err(err) if dir_sync_unsupported(&err) => {}
            Err(source) => {
                return Err(IdentityError::Io {
                    path: folder.to_path_buf(),
                    source,
                });
            }
        }
    }
    Ok(won)
}

fn load_identity_key(path: &Path) -> Result<KeyPair, IdentityError> {
    load_identity_key_with(path, ensure_private)
}

fn load_identity_key_with<F>(path: &Path, check_private: F) -> Result<KeyPair, IdentityError>
where
    F: FnOnce(&Path) -> Result<PrivateStatus, io::Error>,
{
    let pem = fs::read_to_string(path).map_err(|e| IdentityError::Unreadable {
        path: path.to_path_buf(),
        detail: e.to_string(),
    })?;
    let key = KeyPair::from_pem(&pem).map_err(|e| IdentityError::BrokenKey {
        path: path.to_path_buf(),
        detail: format!("not a PEM private key ({e})"),
    })?;
    if key.algorithm() != &PKCS_ED25519 {
        return Err(IdentityError::BrokenKey {
            path: path.to_path_buf(),
            detail: "not an Ed25519 key".into(),
        });
    }
    let status = check_private(path).map_err(|e| IdentityError::Unreadable {
        path: path.to_path_buf(),
        detail: e.to_string(),
    })?;
    match status {
        PrivateStatus::Private => Ok(key),
        PrivateStatus::Loose => Err(IdentityError::LooseKey {
            path: path.to_path_buf(),
            detail: "readable by other users and could not be made 0600".into(),
        }),
        PrivateStatus::UnsupportedPlatform => Err(IdentityError::LooseKey {
            path: path.to_path_buf(),
            detail: PLATFORM_UNSUPPORTED_ACL_DETAIL.into(),
        }),
    }
}

/// RFC 8410 PKCS#8 v1 header for a 32-byte Ed25519 private key seed.
/// Matches Python `cryptography` `Ed25519PrivateKey.private_bytes(PEM, PKCS8, NoEncryption)`.
const ED25519_PKCS8_V1_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

fn generate_ed25519_pkcs8_v1_pem(path: &Path) -> Result<(KeyPair, String), IdentityError> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| IdentityError::Io {
        path: path.to_path_buf(),
        source: io::Error::other(e.to_string()),
    })?;
    let mut der = [0u8; 48];
    der[..16].copy_from_slice(&ED25519_PKCS8_V1_PREFIX);
    der[16..].copy_from_slice(&seed);
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    let pem = format!("-----BEGIN PRIVATE KEY-----\n{b64}\n-----END PRIVATE KEY-----\n");
    let key = KeyPair::from_pem(&pem).map_err(|e| IdentityError::Io {
        path: path.to_path_buf(),
        source: io::Error::other(e.to_string()),
    })?;
    Ok((key, pem))
}

fn load_or_create_identity_key(folder: &Path, locked: bool) -> Result<KeyPair, IdentityError> {
    let path = folder.join(IDENTITY_KEY_FILE);
    if path.exists() {
        return load_identity_key(&path);
    }
    let (key, pem) = generate_ed25519_pkcs8_v1_pem(&path)?;
    if !write_atomic(&path, pem.as_bytes(), 0o600, false, locked)? {
        return load_identity_key(&path);
    }
    Ok(key)
}

/// Read the stored leaf pair and return its bytes only when the key is private,
/// the chain is exactly `[leaf, identity]` with no damaged PEM block, it pins
/// `identity_raw`, and the leaf certificate carries the stored key.
fn read_matching_leaf(
    identity_raw: &[u8; 32],
    key_path: &Path,
    chain_path: &Path,
) -> Option<(String, Vec<u8>)> {
    if !matches!(ensure_private(key_path), Ok(PrivateStatus::Private)) {
        return None;
    }
    let key_pem = fs::read_to_string(key_path).ok()?;
    let leaf_key = KeyPair::from_pem(&key_pem).ok()?;
    if leaf_key.algorithm() != &PKCS_ECDSA_P256_SHA256 {
        return None;
    }
    let chain_pem = fs::read(chain_path).ok()?;
    // Any PEM read error means a damaged chain that the listener would refuse.
    let certs: Vec<Vec<u8>> = CertificateDer::pem_slice_iter(&chain_pem)
        .map(|c| c.map(|c| c.as_ref().to_vec()))
        .collect::<Result<_, _>>()
        .ok()?;
    if certs.len() != 2 {
        return None;
    }
    verify_pinned_chain(&certs, |raw| raw == identity_raw).ok()?;
    let cert_spki = cert_spki_der(&certs[0]).ok()?;
    (cert_spki == leaf_key.public_key_der()).then_some((key_pem, chain_pem))
}

fn ensure_leaf(
    identity: &KeyPair,
    identity_raw: &[u8; 32],
    folder: &Path,
    locked: bool,
) -> Result<(PathBuf, PathBuf, String, Vec<u8>), IdentityError> {
    let key_path = folder.join(TLS_KEY_FILE);
    let chain_path = folder.join(TLS_CHAIN_FILE);
    if let Some((key_pem, chain_pem)) = read_matching_leaf(identity_raw, &key_path, &chain_path) {
        return Ok((key_path, chain_path, key_pem, chain_pem));
    }
    if !locked {
        return Err(IdentityError::Io {
            path: folder.join(LOCK_FILE),
            source: io::Error::other(
                "the TLS leaf must be made again, which needs the folder lock",
            ),
        });
    }
    let leaf_key =
        KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|e| IdentityError::Io {
            path: key_path.clone(),
            source: io::Error::other(e.to_string()),
        })?;
    let ident_cert = build_identity_cert(identity).map_err(|e| IdentityError::Io {
        path: chain_path.clone(),
        source: io::Error::other(e.to_string()),
    })?;
    let leaf_cert =
        build_leaf_cert(identity, &ident_cert, &leaf_key).map_err(|e| IdentityError::Io {
            path: chain_path.clone(),
            source: io::Error::other(e.to_string()),
        })?;
    let key_pem = leaf_key.serialize_pem();
    let chain_pem = format!("{}{}", leaf_cert.pem(), ident_cert.pem());
    // Key first, matching app/fleet_tls.py:554-557.
    write_atomic(&key_path, key_pem.as_bytes(), 0o600, true, locked)?;
    write_atomic(&chain_path, chain_pem.as_bytes(), 0o644, true, locked)?;
    Ok((key_path, chain_path, key_pem, chain_pem.into_bytes()))
}

fn check_platform_acl_support(path: &Path, supported: bool) -> Result<(), IdentityError> {
    if supported {
        Ok(())
    } else {
        Err(IdentityError::LooseKey {
            path: path.to_path_buf(),
            detail: PLATFORM_UNSUPPORTED_ACL_DETAIL.into(),
        })
    }
}

/// Load or create the UI's fleet identity key and TLS leaf pair under `folder`.
pub fn load_identity(folder: &Path) -> Result<Identity, IdentityError> {
    load_identity_with_acl_support(folder, cfg!(unix))
}

fn load_identity_with_acl_support(
    folder: &Path,
    acl_supported: bool,
) -> Result<Identity, IdentityError> {
    check_platform_acl_support(&folder.join(IDENTITY_KEY_FILE), acl_supported)?;
    let lock = acquire_folder_lock(folder)?;
    let key = load_or_create_identity_key(folder, lock.locked)?;
    let raw_public_key: [u8; 32] =
        key.public_key_raw()
            .try_into()
            .map_err(|_| IdentityError::BrokenKey {
                path: folder.join(IDENTITY_KEY_FILE),
                detail: "not a 32-byte Ed25519 key".into(),
            })?;
    let (tls_key_path, tls_chain_path, tls_key_pem, tls_chain_pem) =
        ensure_leaf(&key, &raw_public_key, folder, lock.locked)?;
    Ok(Identity {
        raw_public_key,
        tls_key_path,
        tls_chain_path,
        tls_key_pem,
        tls_chain_pem,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_lock_error_retries_only_on_would_block() {
        assert_eq!(
            classify_lock_error(&io::Error::from(io::ErrorKind::WouldBlock)),
            LockFailure::Contended
        );
        assert_eq!(
            classify_lock_error(&fs2::lock_contended_error()),
            LockFailure::Contended
        );
        for kind in [
            io::ErrorKind::Unsupported,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::InvalidInput,
            io::ErrorKind::Other,
        ] {
            assert_eq!(
                classify_lock_error(&io::Error::from(kind)),
                LockFailure::Unsupported,
                "expected Unsupported for {kind:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn loose_key_that_cannot_be_chmodded_is_refused() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_KEY_FILE);
        fs::write(&path, b"dummy").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        let status = ensure_private_with(&path, |_p, _perm| {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        })
        .unwrap();
        assert_eq!(status, PrivateStatus::Loose);
    }

    #[cfg(unix)]
    #[test]
    fn load_identity_key_refuses_loose_key_and_leaves_file_untouched() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_KEY_FILE);
        let (_key, pem) = generate_ed25519_pkcs8_v1_pem(&path).unwrap();
        fs::write(&path, pem.as_bytes()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        let err = load_identity_key_with(&path, |p| {
            ensure_private_with(p, |_p, _perm| {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            })
        })
        .unwrap_err();
        assert!(
            matches!(err, IdentityError::LooseKey { .. }),
            "expected LooseKey, got {err:?}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), pem);
    }

    #[test]
    fn acquire_folder_lock_switches_to_read_only_on_unsupported_error() {
        let dir = tempfile::tempdir().unwrap();
        let start = Instant::now();
        let lock = acquire_folder_lock_with(dir.path(), |_| {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        })
        .expect("unsupported lock error must switch to read-only mode, not LockBusy");
        assert!(!lock.locked, "unsupported lock error must set locked=false");
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "must not wait for LOCK_TIMEOUT on unsupported lock error"
        );
    }

    #[test]
    fn refuses_before_minting_when_platform_acl_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let err = load_identity_with_acl_support(dir.path(), false).unwrap_err();
        assert!(
            matches!(err, IdentityError::LooseKey { .. }),
            "expected LooseKey on unsupported platform, got {err:?}"
        );
        for name in [LOCK_FILE, IDENTITY_KEY_FILE, TLS_KEY_FILE, TLS_CHAIN_FILE] {
            assert!(
                !dir.path().join(name).exists(),
                "must not mint {name} when platform ACL hardening is unsupported"
            );
        }
    }

    #[test]
    fn write_atomic_treats_unsupported_dir_sync_as_done() {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let codes = [22, 45, 102];
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let codes = [22, 95];
        for code in codes {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(TLS_KEY_FILE);
            let won = write_atomic_with(
                &path,
                b"synthetic-leaf",
                0o600,
                true,
                true,
                |from, to| fs::hard_link(from, to),
                |_| Err(io::Error::from_raw_os_error(code)),
            )
            .unwrap_or_else(|e| panic!("errno {code} must count as unsupported, got {e:?}"));
            assert!(won);
            assert_eq!(fs::read(&path).unwrap(), b"synthetic-leaf");
        }
    }

    #[test]
    fn write_atomic_refuses_when_dir_sync_fails_and_preserves_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_KEY_FILE);
        let err = write_atomic_with(
            &path,
            b"synthetic-key",
            0o600,
            false,
            true,
            |from, to| fs::hard_link(from, to),
            |_| Err(io::Error::other("injected dir sync failure")),
        )
        .unwrap_err();
        assert!(
            matches!(err, IdentityError::Io { .. }),
            "expected Io error on dir sync failure, got {err:?}"
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            b"synthetic-key",
            "published file must be preserved when parent directory sync fails"
        );
    }

    #[test]
    fn a_folder_without_hard_links_still_gets_one_private_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IDENTITY_KEY_FILE);
        let write = |data: &[u8], locked| {
            let no_link = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::Unsupported));
            write_atomic_with(&path, data, 0o600, false, locked, no_link, fsync_dir)
        };

        // Without the folder lock nothing says that no other start is writing it.
        assert!(matches!(
            write(b"first", false),
            Err(IdentityError::Io { .. })
        ));
        assert!(!path.exists());

        assert!(write(b"first", true).unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // A second start takes the key that is there.
        assert!(!write(b"second", true).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"first");
        let left: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "no temporary file stays: {left:?}");
    }

    #[cfg(unix)]
    #[test]
    fn many_starts_at_once_end_with_one_identity_and_one_pair() {
        for round in 0..10 {
            let dir = tempfile::tempdir().unwrap();
            let go = std::sync::Barrier::new(5);
            let made: Vec<Identity> = std::thread::scope(|s| {
                let start = || {
                    go.wait();
                    load_identity(dir.path()).unwrap()
                };
                let starts: Vec<_> = (0..5).map(|_| s.spawn(start)).collect();
                starts.into_iter().map(|t| t.join().unwrap()).collect()
            });
            for one in &made {
                assert_eq!(one.endpoint_id(), made[0].endpoint_id(), "round {round}");
                assert_eq!(one.tls_key_pem(), made[0].tls_key_pem(), "round {round}");
                assert_eq!(
                    one.tls_chain_pem(),
                    made[0].tls_chain_pem(),
                    "round {round}"
                );
            }
            let kept = read_matching_leaf(
                made[0].raw_public_key(),
                &made[0].tls_key_path,
                &made[0].tls_chain_path,
            )
            .expect("the pair on disk matches the identity");
            assert_eq!(kept.0, made[0].tls_key_pem(), "round {round}");
        }
    }
}
