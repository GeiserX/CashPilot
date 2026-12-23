//! The Secure VM an earlier version made on Windows. This version cannot manage it, and it
//! never touches it: not the VM, its data folder, its switch, NAT and firewall rules, and
//! not the guard that keeps the VM off the home network.
//!
//! The names come from `internal/winvm/names.go` and `bootstrap.go` of the earlier version.
//! They never change: the VM exists already.

use crate::paths::TargetOs;
use crate::takeover::same_path;
use crate::vm_roles::{WINVM_MAX_LAB_INSTANCE, WINVM_PRODUCT_DATA_DIR};

/// The guard's scheduled task. It runs as SYSTEM.
pub const GUARD_TASK: &str = r"CashPilot\VMGuard";
/// The program the task runs, below the VM's data folder.
pub const GUARD_PROGRAM: &str = r"guard\CashPilot-guard.exe";

/// What Windows says about a folder or a task.
pub trait VmHost: Send + Sync {
    /// `Err` when the folder cannot be looked at.
    fn folder_exists(&self, path: &str) -> Result<bool, String>;
    /// `Ok(false)` can also mean that this account may not see the task.
    fn task_exists(&self, name: &str) -> Result<bool, String>;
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

/// What the user reads when this computer has such a VM, or may have one. `None`: there is
/// no sign of it. It says neither that a VM is protected nor that there is none.
pub fn notice(host: &dyn VmHost) -> Option<String> {
    const LEFT_ALONE: &str = "This version cannot manage it, and nothing was changed.";
    let folder = WINVM_PRODUCT_DATA_DIR;
    match guard_state(host) {
        GuardState::Present => Some(format!(
            "The Secure VM of an earlier version is on this computer. {LEFT_ALONE} The old guard is still in place."
        )),
        GuardState::Unknown(why) => Some(format!(
            "CashPilot cannot tell whether the Secure VM of an earlier version and its guard are on this computer ({why}). {LEFT_ALONE}"
        )),
        GuardState::Absent if host.folder_exists(folder) == Ok(true) => Some(format!(
            "The data folder of an earlier version's Secure VM is on this computer ({folder}), but CashPilot cannot find its guard. {LEFT_ALONE}"
        )),
        GuardState::Absent => None,
    }
}

/// Why every command of the Secure VM refuses on Windows.
pub fn command_refusal(host: &dyn VmHost) -> String {
    notice(host).unwrap_or_else(|| {
        "This version cannot manage a Secure VM on Windows, and nothing was changed.".to_owned()
    })
}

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

    fn task_exists(&self, name: &str) -> Result<bool, String> {
        #[cfg(windows)]
        {
            crate::helper::query_windows_task_state(name, std::time::Duration::from_secs(10))
                .map(|state| state.is_some())
        }
        #[cfg(not(windows))]
        {
            let _ = name;
            Ok(false)
        }
    }
}
