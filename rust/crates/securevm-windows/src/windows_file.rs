//! Handle-based NTFS identity and security checks shared by the elevated roles.
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{Diagnostics::ToolHelp::*, JobObjects::*, Threading::*},
};

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn status(code: u32) -> io::Result<()> {
    if code != 0 {
        Err(io::Error::from_raw_os_error(code as i32))
    } else {
        Ok(())
    }
}

pub fn open(path: &Path, access: u32) -> io::Result<File> {
    open_shared(path, access, FILE_SHARE_READ | FILE_SHARE_WRITE)
}

/// Opens `path` itself, never the target of a link.
pub fn open_shared(path: &Path, access: u32, share: u32) -> io::Result<File> {
    let f = OpenOptions::new()
        .access_mode(access)
        .share_mode(share)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    use std::os::windows::fs::MetadataExt;
    if f.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("reparse point"));
    }
    Ok(f)
}

pub fn id(f: &File) -> io::Result<String> {
    let mut v = [0u64; 3];
    // FILE_ID_INFO is a volume serial followed by a little-endian 128-bit ID.
    unsafe {
        checked(GetFileInformationByHandleEx(
            f.as_raw_handle(),
            FileIdInfo,
            v.as_mut_ptr().cast(),
            24,
        ))?;
    }
    Ok(super::file_id(v))
}

pub fn delete(path: &Path, ids: &[String]) -> io::Result<()> {
    let f = open(path, FILE_READ_ATTRIBUTES | DELETE)?;
    if !ids.contains(&id(&f)?) {
        return Err(io::Error::other("unrecorded file identity"));
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // The handle denies sharing delete until this disposition is applied.
    unsafe {
        checked(SetFileInformationByHandle(
            f.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            size_of_val(&disposition) as u32,
        ))
    }
}

struct Descriptor(PSECURITY_DESCRIPTOR);
impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}
fn descriptor(sddl: &str) -> io::Result<Descriptor> {
    let sddl: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
    let mut sd = Descriptor(null_mut());
    unsafe {
        checked(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd.0,
            null_mut(),
        ))?;
    }
    Ok(sd)
}

/// Makes the folder `path` for the account `user`, SYSTEM and Administrators
/// alone, whatever its parent grants. It never exists with other access. Nobody
/// can rename or replace it while the returned handle is open.
pub fn private_dir(path: &Path, user: &str) -> io::Result<File> {
    use std::os::windows::ffi::OsStrExt;
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let sd = descriptor(&format!(
        "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{user})"
    ))?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    };
    unsafe {
        checked(CreateDirectoryW(name.as_ptr(), &attributes))?;
    }
    // Only a handle that can read data keeps others from renaming.
    open(path, GENERIC_READ)
}

/// Fails unless `user`, SYSTEM and Administrators are the only ones that own `f`
/// or have access to it. A drive without access lists fails too.
pub fn private_to(f: &File, user: &str) -> io::Result<()> {
    let bad = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "other accounts have access to it",
        )
    };
    // The owner of this descriptor is `user`. No account is looked up by name.
    let wanted = descriptor(&format!("O:{user}"))?;
    let mut sd = Descriptor(null_mut());
    let (mut user, mut owner, mut acl) = (null_mut(), null_mut(), null_mut());
    let mut defaulted = 0;
    // All SID and ACE pointers below belong to the two descriptors.
    unsafe {
        checked(GetSecurityDescriptorOwner(
            wanted.0,
            &mut user,
            &mut defaulted,
        ))?;
        status(GetSecurityInfo(
            f.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut sd.0,
        ))?;
        let allowed = |sid| {
            EqualSid(sid, user) != 0
                || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
        };
        if owner.is_null() || !allowed(owner) || acl.is_null() {
            return Err(bad());
        }
        for i in 0..(*acl).AceCount {
            let mut ace = null_mut();
            checked(GetAce(acl, i.into(), &mut ace))?;
            let a = ace.cast::<ACCESS_ALLOWED_ACE>();
            if (*a).Header.AceType != 0 || !allowed((&raw mut (*a).SidStart).cast()) {
                return Err(bad());
            }
        }
    }
    Ok(())
}

pub fn protect(path: &Path, sddl: &str) -> io::Result<()> {
    // SetSecurityInfo also reads the descriptor that it changes.
    let f = open(path, READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES)?;
    let sd = descriptor(sddl)?;
    let (mut present, mut defaulted, mut acl) = (0, 0, null_mut());
    // The DACL borrows the descriptor through SetSecurityInfo.
    unsafe {
        checked(GetSecurityDescriptorDacl(
            sd.0,
            &mut present,
            &mut acl,
            &mut defaulted,
        ))?;
        status(SetSecurityInfo(
            f.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            acl,
            null(),
        ))
    }
}
/// Windows can make the user the owner of what an administrator's process
/// creates. This makes it Administrators, for this process and all it starts.
pub fn own_as_administrators() -> io::Result<()> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / 4];
    let mut len = size_of_val(&sid) as u32;
    let mut token = null_mut();
    unsafe {
        let ptr = sid.as_mut_ptr().cast();
        checked(CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            null_mut(),
            ptr,
            &mut len,
        ))?;
        checked(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_DEFAULT,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        let owner = TOKEN_OWNER { Owner: ptr };
        checked(SetTokenInformation(
            token.as_raw_handle(),
            TokenOwner,
            (&raw const owner).cast(),
            size_of_val(&owner) as u32,
        ))
    }
}
/// The setting that [`own_as_administrators`] changes, for a test that needs it
/// as Windows has it for an administrator's own programs.
#[cfg(test)]
pub fn own_as_user() -> io::Result<()> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    // Aligned for TOKEN_USER, and its SID is in the same buffer.
    let mut user = [0usize; 128];
    let (mut len, mut token) = (0, null_mut());
    unsafe {
        checked(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_DEFAULT | TOKEN_QUERY,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        checked(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut len,
        ))?;
        let owner = TOKEN_OWNER {
            Owner: (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid,
        };
        checked(SetTokenInformation(
            token.as_raw_handle(),
            TokenOwner,
            (&raw const owner).cast(),
            size_of_val(&owner) as u32,
        ))
    }
}
/// SYSTEM or Administrators own the object. With `setup`, they are also the only
/// ones with access, and a folder takes no entries from its parent. A file there
/// inherits its entries from that folder.
pub fn trusted(f: &File, setup: bool) -> io::Result<()> {
    let mut sd = Descriptor(null_mut());
    let (mut owner, mut acl) = (null_mut(), null_mut());
    let bad = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "untrusted owner or setup permissions",
        )
    };
    // All SID and ACE pointers below belong to sd, kept alive until the last check.
    unsafe {
        status(GetSecurityInfo(
            f.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut sd.0,
        ))?;
        let admin = |sid| {
            IsWellKnownSid(sid, WinLocalSystemSid) != 0
                || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
        };
        if !admin(owner) {
            return Err(bad());
        }
        if setup {
            if acl.is_null() || (*acl).AceCount == 0 {
                return Err(bad());
            }
            let folder = f.metadata()?.is_dir();
            let (mut control, mut revision) = (0, 0);
            checked(GetSecurityDescriptorControl(
                sd.0,
                &mut control,
                &mut revision,
            ))?;
            if folder && control & SE_DACL_PROTECTED == 0 {
                return Err(bad());
            }
            for i in 0..(*acl).AceCount {
                let mut ace = null_mut();
                checked(GetAce(acl, i.into(), &mut ace))?;
                let a = ace.cast::<ACCESS_ALLOWED_ACE>();
                if (*a).Header.AceType != 0 || !admin((&raw mut (*a).SidStart).cast()) {
                    return Err(bad());
                }
                if folder && u32::from((*a).Header.AceFlags) & INHERITED_ACE != 0 {
                    return Err(bad());
                }
            }
        }
    }
    Ok(())
}

/// Holds one child and every process it starts. Windows ends them all when
/// the last handle closes, also when this process dies.
pub struct Job(HANDLE);
impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
impl Job {
    /// Takes a child created with `CREATE_SUSPENDED` and then lets it run, so
    /// nothing it starts can be outside the job.
    pub fn hold(child: &std::process::Child) -> io::Result<Self> {
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let h = CreateJobObjectW(null(), null());
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self(h);
            checked(SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ))?;
            checked(AssignProcessToJobObject(job.0, child.as_raw_handle()))?;
            resume(child.id())?;
            Ok(job)
        }
    }
    pub fn end(&self) {
        unsafe {
            TerminateJobObject(self.0, 1);
        }
    }
}
/// A suspended new process has one thread. The standard library keeps no handle to it.
fn resume(pid: u32) -> io::Result<()> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let snap = OwnedHandle::from_raw_handle(snap);
        let mut t = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut more = Thread32First(snap.as_raw_handle(), &mut t);
        while more != 0 {
            if t.th32OwnerProcessID == pid {
                let h = OpenThread(THREAD_SUSPEND_RESUME, 0, t.th32ThreadID);
                if h.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let h = OwnedHandle::from_raw_handle(h);
                if ResumeThread(h.as_raw_handle()) == u32::MAX {
                    return Err(io::Error::last_os_error());
                }
                return Ok(());
            }
            more = Thread32Next(snap.as_raw_handle(), &mut t);
        }
    }
    Err(io::Error::other("the new process has no thread"))
}

pub struct MutationLock(HANDLE);
impl Drop for MutationLock {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}
pub fn lock(ctx: &cashpilot_securevm_core::Ctx) -> Result<MutationLock, String> {
    // A Windows mutex belongs to its acquiring thread. HANDLE keeps this guard !Send.
    unsafe {
        let h = CreateMutexW(null(), 0, windows_sys::w!("Global\\CashPilotVM-Mutation"));
        if h.is_null() {
            return Err(io::Error::last_os_error().to_string());
        }
        loop {
            if let Some(e) = ctx.err() {
                CloseHandle(h);
                return Err(e.to_string());
            }
            match WaitForSingleObject(h, 25) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => return Ok(MutationLock(h)),
                WAIT_TIMEOUT => continue,
                _ => {
                    let e = io::Error::last_os_error();
                    CloseHandle(h);
                    return Err(e.to_string());
                }
            }
        }
    }
}
