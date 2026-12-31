//! The commands for the Secure VM. One page and one set of commands serve every system. Only Linux
//! has an engine in this version: elsewhere each command answers [`NOT_READY`], and the page says
//! that it is not available.

use cashpilot_desktop_app::DesktopApp;
use cashpilot_desktop_app::securevm::{SecureVmBindings, SecureVmStatus};
use cashpilot_securevm_core::Ctx;
use cashpilot_securevm_core::types::{Proof, RemoveResult, UndoPlan};
use std::sync::Arc;
use tauri::State;

use crate::money::counted;

/// `src/bridge/app.ts` knows this text and shows the sentence for a call that is not ready.
pub const NOT_READY: &str = "not_ready";

pub struct SecureVm {
    app: Arc<DesktopApp>,
    /// `None`: this version has no engine for this system.
    vm: Option<Arc<SecureVmBindings>>,
}

impl SecureVm {
    pub fn new(app: Arc<DesktopApp>) -> Self {
        Self {
            app,
            vm: for_this_system().map(Arc::new),
        }
    }

    fn here(&self) -> Result<Arc<SecureVmBindings>, String> {
        self.vm.clone().ok_or_else(|| NOT_READY.to_owned())
    }
}

#[cfg(target_os = "linux")]
fn for_this_system() -> Option<SecureVmBindings> {
    use cashpilot_desktop_app::{i18n, securevm::current_platform};
    use cashpilot_securevm_core::InstanceId;
    use cashpilot_securevm_linux::{LinuxVmEngine, host::Host};
    // No earner can be placed yet, so there is no list of them.
    let none = Box::new(|_: &Ctx| Ok(Default::default()));
    let engine = LinuxVmEngine::new(InstanceId::DEFAULT, none, Box::new(Vec::new))
        .with_host(Arc::new(Host::default()));
    let vm = SecureVmBindings::new(current_platform(), i18n::current());
    Some(vm.with_default_engine(Arc::new(engine)))
}

#[cfg(not(target_os = "linux"))]
fn for_this_system() -> Option<SecureVmBindings> {
    None
}

/// The files, the worker in the VM and the wait for a proof take a while, so nothing of them runs
/// on an async worker.
async fn off_worker<T: Send + 'static>(
    vm: &SecureVm,
    work: impl FnOnce(&SecureVmBindings, &Ctx) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let vm = vm.here()?;
    tauri::async_runtime::spawn_blocking(move || work(&vm, &Ctx::background()))
        .await
        .map_err(|e| e.to_string())?
}

/// The same for a command that changes something: see [`counted`]. `tests/shell.rs` lists for every
/// command here which of the two it takes.
async fn change<T: Send + 'static>(
    vm: &SecureVm,
    work: impl FnOnce(&SecureVmBindings, &Ctx) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let here = vm.here()?;
    counted(&vm.app, move || work(&here, &Ctx::background())).await
}

#[tauri::command]
pub async fn secure_vm_status(vm: State<'_, SecureVm>) -> Result<SecureVmStatus, String> {
    off_worker(&vm, |vm, ctx| Ok(vm.secure_vm_status(ctx))).await
}

/// It shows the command that the user runs, and runs nothing.
#[tauri::command]
pub async fn secure_vm_install(vm: State<'_, SecureVm>) -> Result<(), String> {
    change(&vm, |vm, ctx| vm.secure_vm_install(ctx)).await
}

/// It waits for the guard's own proof, and changes nothing.
#[tauri::command]
pub async fn secure_vm_verify(vm: State<'_, SecureVm>) -> Result<Proof, String> {
    off_worker(&vm, |vm, ctx| vm.secure_vm_verify(ctx)).await
}

#[tauri::command]
pub async fn secure_vm_undo_plan(vm: State<'_, SecureVm>) -> Result<UndoPlan, String> {
    off_worker(&vm, |vm, ctx| vm.secure_vm_undo_plan(ctx)).await
}

#[tauri::command]
pub async fn secure_vm_undo(vm: State<'_, SecureVm>) -> Result<RemoveResult, String> {
    change(&vm, |vm, ctx| vm.secure_vm_undo(ctx)).await
}

#[tauri::command]
pub async fn secure_vm_start(vm: State<'_, SecureVm>) -> Result<(), String> {
    change(&vm, |vm, ctx| vm.secure_vm_start(ctx)).await
}

#[tauri::command]
pub async fn secure_vm_stop(vm: State<'_, SecureVm>) -> Result<(), String> {
    change(&vm, |vm, ctx| vm.secure_vm_stop(ctx)).await
}
