//! What this version does with a data folder before the app opens it.

#[path = "../../../desktop-runtime/tests/support/no_vm.rs"]
mod no_vm;

use super::keychain;
use cashpilot_desktop_app::KeychainBackendAdapter;
use cashpilot_desktop_runtime::paths::TargetOs;
use cashpilot_desktop_runtime::takeover::{
    CallerRole, HelperRegistrar, OsProcessTable, ProcProbe, ProcessTable, RewriteResult,
    StopSignal, SystemClock, TakeoverContext, TakeoverOutcome, run,
};
use std::collections::BTreeMap;
use std::path::Path;

/// A computer without a helper, on which only these processes run. They are real ones.
#[derive(Default)]
pub struct Computer {
    pub processes: Vec<u32>,
    pub env: BTreeMap<String, String>,
}

impl ProcessTable for Computer {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        Ok(self.processes.clone())
    }
    fn probe(&self, pid: u32) -> ProcProbe {
        OsProcessTable::new().probe(pid)
    }
    fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
        OsProcessTable::new().signal(pid, sig)
    }
}

impl HelperRegistrar for Computer {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn rewrite_in_place(&self, _: &str, _: &[String], _: bool) -> Result<RewriteResult, String> {
        Ok(RewriteResult::Unchanged)
    }
}

impl Computer {
    pub fn first_start(&self, app: &Path) -> TakeoverOutcome {
        let keychain = keychain();
        let keychain = KeychainBackendAdapter(&keychain);
        let mut ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::current(),
            app,
            None,
            &self.env,
            std::process::id(),
            None,
            "/nowhere/this-version",
            i64::MAX,
            self,
            self,
            &keychain,
            &SystemClock,
        )
        .with_vm_host(&no_vm::NoVm);
        ctx.free_disk_bytes_override = Some(Ok(u64::MAX));
        run(&ctx).unwrap()
    }
}
