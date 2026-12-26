//! A computer without a Secure VM, whatever is installed on the one that runs the tests.

use cashpilot_desktop_runtime::handover::old_vm::VmHost;

pub struct NoVm;

impl VmHost for NoVm {
    fn folder_exists(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn task_exists(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn is_file(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn task_program(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}
