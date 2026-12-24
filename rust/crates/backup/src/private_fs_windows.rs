//! Private archive files and directories on Windows (ported from Go `cmd/cpbackup/archive_windows.go`).
//!
//! On Windows a new file or folder takes the access rules its parent passes down, so a
//! private file in a shared folder could be readable by other accounts. Here the file gets
//! a protected DACL with one full-access rule for the current user, set by `CreateFileW`
//! itself, so there is no moment when the inherited rules apply. The rules are then read
//! back from the new file, because some destinations ignore them, before any data is
//! written. `CREATE_NEW` refuses a path that already exists.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
    GetSecurityDescriptorControl, GetTokenInformation, PSECURITY_DESCRIPTOR, PSID,
    SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateDirectoryW, CreateFileW, DELETE, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL,
    FILE_DISPOSITION_INFO, FILE_READ_ATTRIBUTES, FileDispositionInfo, READ_CONTROL,
    SetFileInformationByHandle,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::ArchivePermissionsError;

/// `ACCESS_ALLOWED_ACE_TYPE` (winnt.h), kept here so the crate needs no SystemServices.
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

/// The current user's SID, in the `TOKEN_USER` buffer that owns it.
pub(crate) struct CurrentUser {
    buf: Vec<u64>,
}

impl CurrentUser {
    pub(crate) fn get() -> io::Result<Self> {
        let mut token: HANDLE = null_mut();
        // SAFETY: GetCurrentProcess returns a pseudo-handle; `token` is a valid out pointer.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = token_user(token);
        // SAFETY: `token` was opened above and is closed exactly once.
        unsafe { CloseHandle(token) };
        result
    }

    pub(crate) fn sid(&self) -> PSID {
        // SAFETY: `buf` holds the TOKEN_USER GetTokenInformation wrote, 8-byte aligned.
        unsafe { (*(self.buf.as_ptr() as *const TOKEN_USER)).User.Sid }
    }

    fn sid_string(&self) -> io::Result<String> {
        let mut wide: *mut u16 = null_mut();
        // SAFETY: `sid` points into `buf`, which outlives the call; `wide` is an out pointer.
        if unsafe { ConvertSidToStringSidW(self.sid(), &mut wide) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: on success `wide` is a NUL-terminated string LocalAlloc'd by the call.
        let text = unsafe {
            let mut len = 0;
            while *wide.add(len) != 0 {
                len += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(wide, len));
            LocalFree(wide as *mut c_void);
            text
        };
        Ok(text)
    }
}

fn token_user(token: HANDLE) -> io::Result<CurrentUser> {
    let mut len = 0u32;
    // SAFETY: a size query with a null buffer; it fails with ERROR_INSUFFICIENT_BUFFER.
    unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` has at least `len` writable bytes.
    if unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(CurrentUser { buf })
}

/// A security descriptor built from SDDL, freed with `LocalFree`.
pub(crate) struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    pub(crate) fn from_sddl(sddl: &str) -> io::Result<Self> {
        let wide: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `wide` is NUL-terminated; `sd` is an out pointer.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(sd))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the descriptor was LocalAlloc'd by the SDDL conversion.
        unsafe { LocalFree(self.0) };
    }
}

/// Create `path` so only the current user can open it (Go `createArchive`).
pub fn create_archive(path: &Path) -> io::Result<File> {
    let me = CurrentUser::get()?;
    let sd = Descriptor::from_sddl(&format!("D:P(A;;FA;;;{})", me.sid_string()?))?;
    open_private_archive(path, me.sid(), &sd)
}

/// Create `dir` with a protected owner-only DACL (`D:P(A;OICI;FA;;;<SID>)`).
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    let me = CurrentUser::get()?;
    let sd = Descriptor::from_sddl(&format!("D:P(A;OICI;FA;;;{})", me.sid_string()?))?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    };
    let wide: Vec<u16> = windows_path(dir)?.encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and `sa` with its descriptor outlive the call.
    if unsafe { CreateDirectoryW(wide.as_ptr(), &sa) } == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(err);
        }
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if super::is_link_or_reparse(&meta) || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "private directory path is not a plain directory",
        ));
    }
    Ok(())
}

/// Go `openPrivateArchive`.
pub(crate) fn open_private_archive(path: &Path, me: PSID, sd: &Descriptor) -> io::Result<File> {
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    };
    let wide: Vec<u16> = windows_path(path)?.encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and `sa` with its descriptor outlive the call.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE | DELETE | FILE_READ_ATTRIBUTES | READ_CONTROL,
            0,
            &sa,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `handle` is a new, owned file handle; `File` closes it exactly once.
    let file = unsafe { File::from_raw_handle(handle) };
    if let Err(cause) = check_archive_permissions(file.as_raw_handle(), me) {
        return Err(discard_unverified_archive(path, file, &cause));
    }
    Ok(file)
}

/// Like `os.OpenFile`, accept paths beyond the legacy length limit (Go
/// `archiveWindowsPath`).
fn windows_path(path: &Path) -> io::Result<std::ffi::OsString> {
    let text = path.as_os_str().to_string_lossy();
    if [r"\\?\", r"\\.\", r"\??\"]
        .iter()
        .any(|p| text.starts_with(*p))
    {
        return Ok(path.as_os_str().to_owned());
    }
    let full = std::path::absolute(path)?;
    let full_text = full.as_os_str().to_string_lossy().into_owned();
    if full_text.len() < 248 {
        return Ok(full.into_os_string());
    }
    Ok(match full_text.strip_prefix(r"\\") {
        Some(unc) => format!(r"\\?\UNC\{unc}").into(),
        None => format!(r"\\?\{full_text}").into(),
    })
}

/// Remove the empty archive through its handle, so cleanup cannot reach a replacement at
/// the same name (Go `discardUnverifiedArchive`).
pub(crate) fn discard_unverified_archive(path: &Path, file: File, cause: &io::Error) -> io::Error {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: `file` is open with DELETE access; `info` lives for the call.
    let deleted = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&info as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    let delete_err = (deleted == 0).then(io::Error::last_os_error);
    drop(file);
    let mut msg = format!(
        "secure create {}: could not verify private archive permissions\n{cause}",
        path.display()
    );
    if let Some(e) = delete_err {
        msg.push_str(&format!("\ncould not remove the empty archive: {e}"));
    }
    io::Error::other(ArchivePermissionsError(msg))
}

/// Read the access rules back on the new file before it receives data (Go
/// `checkArchivePermissions`).
pub(crate) fn check_archive_permissions(file: HANDLE, me: PSID) -> io::Result<()> {
    let mut dacl: *mut ACL = null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: valid handle and out pointers; `sd` is LocalFree'd below.
    let rc = unsafe {
        GetSecurityInfo(
            file,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        )
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    let _owned = Descriptor(sd);
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: `sd` is the descriptor GetSecurityInfo returned.
    if unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `dacl` is null or points into `sd`, which `_owned` keeps alive.
    if control & SE_DACL_PROTECTED == 0 || dacl.is_null() || unsafe { (*dacl).AceCount } != 1 {
        return Err(io::Error::other("expected one private access rule"));
    }
    let mut ace: *mut c_void = null_mut();
    // SAFETY: the DACL has one ACE, index 0.
    if unsafe { GetAce(dacl, 0, &mut ace) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let ace = ace as *const ACCESS_ALLOWED_ACE;
    // SAFETY: `ace` points into the DACL; for an ACCESS_ALLOWED_ACE the SID starts at
    // `SidStart`, and the type is checked before the SID is read.
    let private = unsafe {
        (*ace).Header.AceType == ACCESS_ALLOWED_ACE_TYPE
            && (*ace).Header.AceFlags == 0
            && (*ace).Mask == FILE_ALL_ACCESS
            && EqualSid(std::ptr::addr_of!((*ace).SidStart) as PSID, me) != 0
    };
    if !private {
        return Err(io::Error::other(
            "expected full access for the current user only",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_permissions_error(e: &io::Error) -> bool {
        e.get_ref()
            .is_some_and(|i| i.is::<ArchivePermissionsError>())
    }

    #[test]
    fn the_archive_is_private_to_the_current_user_and_takes_the_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.tar");
        let mut f = create_archive(&path).unwrap();
        let me = CurrentUser::get().unwrap();
        check_archive_permissions(f.as_raw_handle(), me.sid()).unwrap();
        io::Write::write_all(&mut f, b"plain").unwrap();
        f.sync_all().unwrap();
        drop(f);
        assert_eq!(std::fs::read(&path).unwrap(), b"plain");
        let again = create_archive(&path).unwrap_err();
        assert!(!is_permissions_error(&again), "{again}");
        assert_eq!(std::fs::read(&path).unwrap(), b"plain");
    }

    #[test]
    fn an_extra_access_rule_refuses_and_removes_the_empty_archive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unexpected.tar");
        let me = CurrentUser::get().unwrap();
        let sd = Descriptor::from_sddl(&format!(
            "D:P(A;;FA;;;{})(A;;FR;;;WD)",
            me.sid_string().unwrap()
        ))
        .unwrap();
        let err = open_private_archive(&path, me.sid(), &sd).unwrap_err();
        assert!(is_permissions_error(&err), "{err}");
        assert!(
            err.to_string().contains("expected one private access rule"),
            "{err}"
        );
        assert!(!path.exists(), "the rejected archive is removed");
    }

    #[test]
    fn a_rule_for_another_account_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("other.tar");
        let me = CurrentUser::get().unwrap();
        let sd = Descriptor::from_sddl("D:P(A;;FA;;;WD)").unwrap();
        let err = open_private_archive(&path, me.sid(), &sd).unwrap_err();
        assert!(is_permissions_error(&err), "{err}");
        assert!(
            err.to_string()
                .contains("expected full access for the current user only"),
            "{err}"
        );
        assert!(!path.exists(), "the rejected archive is removed");
    }
}
