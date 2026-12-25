//! Hardened atomic private-file writer shared by `desktop-firewall` and `desktop-fleet`.
//!
//! Matches `cashpilot_desktop_runtime::crypto::write_private_atomic` (which is `pub(crate)`):
//! - Refuses a text that is too large to be read again before it touches anything.
//! - Uses a unique per-write temp filename (pid + sequence + random bytes) so concurrent
//!   writers in the same process never collide.
//! - Creates the temp file with `create_new(true)` (`O_EXCL`) and mode `0o600` on Unix
//!   (plus explicit `set_permissions(0o600)`), so it can never inherit a leftover file's mode.
//! - On Windows, creates the file with a protected owner-only DACL `D:P(A;;FA;;;<SID>)`
//!   and retries `fs::rename` briefly on sharing violations.
//! - Removes the staging file on any write, sync, or rename error.
//! - Fsyncs the file and (on Unix) its parent directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

struct StagingFileGuard {
    path: Option<PathBuf>,
}

impl StagingFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for StagingFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Build the Windows SDDL string for a protected owner-only private file.
#[cfg(any(windows, test))]
pub fn windows_private_file_sddl(user_sid: &str) -> String {
    format!("D:P(A;;FA;;;{user_sid})")
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn create_private_windows_file(path: &Path) -> std::io::Result<fs::File> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use std::ptr;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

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

    let sddl = windows_private_file_sddl(&sid_str);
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
    let path_wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let handle = unsafe {
        CreateFileW(
            path_wide.as_ptr(),
            FILE_GENERIC_READ | FILE_GENERIC_WRITE,
            0,
            &sa,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    let create_err = if handle == INVALID_HANDLE_VALUE {
        unsafe { GetLastError() }
    } else {
        0
    };
    unsafe { LocalFree(sd.cast()) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::from_raw_os_error(create_err as i32));
    }
    Ok(unsafe { fs::File::from_raw_handle(handle as RawHandle) })
}

/// Atomically write a private 0600 (Unix) / owner-only DACL (Windows) file.
pub fn write_private_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    cashpilot_desktop_runtime::crypto::check_can_be_read_again(data)?;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut rand_bytes = [0u8; 8];
    let rand_suffix = match getrandom::fill(&mut rand_bytes) {
        Ok(()) => u64::from_be_bytes(rand_bytes),
        Err(_) => seq,
    };
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let tmp = path.with_file_name(format!(
        ".{file_name}.{}.{seq}.{rand_suffix:016x}.tmp",
        std::process::id()
    ));

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let mut guard = StagingFileGuard::new(tmp.clone());
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)?;
        guard.disarm();
        if let Some(parent) = path.parent()
            && let Ok(dir) = fs::File::open(parent)
        {
            let _ = dir.sync_all();
        }
    }

    #[cfg(windows)]
    {
        use std::io::Write;
        let f = create_private_windows_file(&tmp)?;
        let mut guard = StagingFileGuard::new(tmp.clone());
        {
            let mut f = f;
            f.write_all(data)?;
            f.sync_all()?;
        }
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
            return Err(err);
        }
        guard.disarm();
    }

    #[cfg(not(any(unix, windows)))]
    {
        use std::io::Write;
        let f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        let mut guard = StagingFileGuard::new(tmp.clone());
        {
            let mut f = f;
            f.write_all(data)?;
            f.sync_all()?;
        }
        fs::rename(&tmp, path)?;
        guard.disarm();
    }

    Ok(())
}
