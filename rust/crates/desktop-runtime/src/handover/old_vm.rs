//! The Secure VM an earlier version made on Windows. This version cannot manage it, and it
//! never touches it: not the VM, its data folder, its switch, NAT and firewall rules, and
//! not the guard that keeps the VM off the home network.
//!
//! The names come from `internal/winvm/names.go` and `bootstrap.go` of the earlier version.
//! They never change: the VM exists already.

use super::texts;
use crate::paths::TargetOs;
use crate::takeover::same_path;
use crate::vm_roles::{WINVM_MAX_LAB_INSTANCE, WINVM_PRODUCT_DATA_DIR};
use std::path::PathBuf;

/// The guard's scheduled task. It runs as SYSTEM.
pub const GUARD_TASK: &str = r"CashPilot\VMGuard";
/// The program the task runs, below the VM's data folder.
pub const GUARD_PROGRAM: &str = r"guard\CashPilot-guard.exe";

/// What Windows says about a folder, a file or a task.
pub trait VmHost: Send + Sync {
    /// Also for a file. `Err` when it cannot be looked at.
    fn folder_exists(&self, path: &str) -> Result<bool, String>;
    /// `Ok(false)` can also mean that this account may not see the task.
    fn task_exists(&self, name: &str) -> Result<bool, String>;
    /// There is a file at `path`, and it is neither a folder nor a link.
    fn is_file(&self, path: &str) -> Result<bool, String>;
    /// The one program the task starts. `None`: there is no such task, or it does something
    /// else too.
    fn task_program(&self, name: &str) -> Result<Option<String>, String>;
    /// Whether the Secure VM of an earlier version is on this Mac or Linux computer.
    fn other_system_vm(&self) -> Result<bool, String> {
        Ok(false)
    }
}

/// Whether the guard of an earlier version is on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardState {
    Absent,
    Present,
    /// It cannot be told, and this says why.
    Unknown(String),
}

/// The guard's program, named only by its file.
pub(crate) fn is_guard_name(exe: &str) -> bool {
    let file = GUARD_PROGRAM.rsplit('\\').next().unwrap_or(GUARD_PROGRAM);
    exe.eq_ignore_ascii_case(file)
}

/// The data folder and the task of the VM whose guard is exactly `exe`.
pub(crate) fn guard_at(exe: &str) -> Option<(String, String)> {
    let product = (WINVM_PRODUCT_DATA_DIR.to_owned(), GUARD_TASK.to_owned());
    let labs = (1..=WINVM_MAX_LAB_INSTANCE).map(|n| {
        (
            format!(r"{WINVM_PRODUCT_DATA_DIR}\lab\cpd-svm-{n}"),
            format!("{GUARD_TASK}-cpd-svm-{n}"),
        )
    });
    std::iter::once(product).chain(labs).find(|(folder, _)| {
        same_path(
            exe,
            &format!(r"{folder}\{GUARD_PROGRAM}"),
            TargetOs::Windows,
        )
    })
}

/// The guard of the VM every user can have.
pub fn guard_state(host: &dyn VmHost) -> GuardState {
    guard_state_of(host, WINVM_PRODUCT_DATA_DIR, GUARD_TASK)
}

/// The folder decides: only an administrator can make it, and a normal account often cannot
/// see a SYSTEM task. The task is asked when the folder does not answer.
pub(crate) fn guard_state_of(host: &dyn VmHost, folder: &str, task: &str) -> GuardState {
    if host.folder_exists(folder) == Ok(false) {
        return GuardState::Absent;
    }
    let guard = host.folder_exists(&format!(r"{folder}\guard"));
    if guard == Ok(true) {
        return GuardState::Present;
    }
    match (host.task_exists(task), guard) {
        (Ok(true), _) => GuardState::Present,
        (Ok(false), Ok(_)) => GuardState::Absent,
        (Err(why), _) | (_, Err(why)) => GuardState::Unknown(why),
    }
}

/// The guard's program is there, and its task starts exactly this program. Only this allows
/// the words that the guard is still in place.
fn guard_was_seen(host: &dyn VmHost) -> bool {
    let program = format!(r"{WINVM_PRODUCT_DATA_DIR}\{GUARD_PROGRAM}");
    host.is_file(&program) == Ok(true)
        && matches!(host.task_program(GUARD_TASK), Ok(Some(starts))
            if same_path(starts.trim_matches('"'), &program, TargetOs::Windows))
}

/// What the user reads when this computer has such a VM, or may have one. `None`: there is
/// no sign of it. It says neither that a VM is protected nor that there is none.
pub fn notice(host: &dyn VmHost) -> Option<String> {
    let folder = WINVM_PRODUCT_DATA_DIR;
    match guard_state(host) {
        GuardState::Present if guard_was_seen(host) => Some(texts::old_vm_with_guard()),
        GuardState::Present => Some(texts::old_vm_guard_not_confirmed()),
        GuardState::Unknown(why) => Some(texts::old_vm_unknown(&why)),
        GuardState::Absent if host.folder_exists(folder) == Ok(true) => {
            Some(texts::old_vm_folder_only(folder))
        }
        GuardState::Absent => None,
    }
}

/// Why every command of the Secure VM refuses on Windows.
pub fn command_refusal(host: &dyn VmHost) -> String {
    notice(host).unwrap_or_else(texts::no_secure_vm)
}

/// Where an earlier version keeps the Secure VM on this system (Go `macvm.RootDir`,
/// `macvm.VMName` and `DESKTOP_DIR` of `cashpilot-vm`). Its Undo removes these. On Linux only the
/// VM that the Desktop made has this folder, not one that a server made.
fn vm_places(os: TargetOs, home: Option<PathBuf>) -> Vec<PathBuf> {
    match os {
        TargetOs::MacOs => {
            std::iter::once("/Library/Application Support/CashPilot/SecureVM".into())
                .chain(home.map(|home| home.join(".tart/vms/CashPilot-VM")))
                .collect()
        }
        TargetOs::Linux => vec!["/var/lib/cashpilot-vm-desktop".into()],
        TargetOs::Windows => Vec::new(),
    }
}

#[cfg(windows)]
const TASK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The real computer. Only Windows can have this VM.
pub struct OsVmHost;

impl VmHost for OsVmHost {
    fn folder_exists(&self, path: &str) -> Result<bool, String> {
        if !cfg!(windows) {
            return Ok(false);
        }
        match std::fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("cannot look at {path}: {e}")),
        }
    }

    fn other_system_vm(&self) -> Result<bool, String> {
        for place in vm_places(TargetOs::current(), std::env::home_dir()) {
            match std::fs::symlink_metadata(&place) {
                Ok(_) => return Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot look at {}: {e}", place.display())),
            }
        }
        Ok(false)
    }

    fn task_exists(&self, name: &str) -> Result<bool, String> {
        #[cfg(windows)]
        {
            crate::helper::query_windows_task_state(name, TASK_WAIT).map(|state| state.is_some())
        }
        #[cfg(not(windows))]
        {
            let _ = name;
            Ok(false)
        }
    }

    fn is_file(&self, path: &str) -> Result<bool, String> {
        std::fs::symlink_metadata(path)
            .map(|found| found.is_file())
            .map_err(|e| format!("cannot look at {path}: {e}"))
    }

    fn task_program(&self, name: &str) -> Result<Option<String>, String> {
        #[cfg(windows)]
        {
            crate::helper::query_windows_task_program(name, TASK_WAIT)
        }
        #[cfg(not(windows))]
        {
            let _ = name;
            Ok(None)
        }
    }
}
