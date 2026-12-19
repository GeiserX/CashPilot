//! Windows Hyper-V Secure VM bindings and SYSTEM guard roles.
#![deny(unsafe_code)]
use cashpilot_securevm_core::{
    keychain_account, InstancePaths, RoleResult, SecureVmPasswords, SecureVmStatus, VmInstanceId,
    KEYCHAIN_SERVICE,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    path::{Path, PathBuf},
};

/// Go `internal/winvm/names.go:20-29`.
pub const GO_VM_NAME: &str = "CashPilot-VM";
/// Go `internal/winvm/names.go:21`.
pub const GO_GUARD_TASK: &str = r"\CashPilot\VMGuard";
/// Go `internal/winvm/names.go:22`.
pub const GO_DATA_DIR: &str = r"C:\ProgramData\CashPilot";
pub const MAX_LAB_INSTANCE: usize = 9;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WindowsVmNames {
    pub instance_id: VmInstanceId,
    pub vm: String,
    pub switch: String,
    pub nat: String,
    pub firewall_group: String,
    pub guard_task: String,
    pub data_dir: String,
    pub paths: InstancePaths,
}
impl WindowsVmNames {
    pub fn for_instance(id: VmInstanceId) -> Self {
        if id.is_default() {
            return Self {
                instance_id: id,
                vm: GO_VM_NAME.into(),
                switch: GO_VM_NAME.into(),
                nat: GO_VM_NAME.into(),
                firewall_group: "CashPilotVM".into(),
                guard_task: GO_GUARD_TASK.into(),
                data_dir: GO_DATA_DIR.into(),
                paths: InstancePaths::under(VmInstanceId::default(), GO_DATA_DIR),
            };
        }
        let s = format!("cpd-svm-{}", id.as_str());
        let data = format!(r"{GO_DATA_DIR}\lab\{s}");
        Self {
            instance_id: id.clone(),
            vm: s.clone(),
            switch: s.clone(),
            nat: s.clone(),
            firewall_group: s.clone(),
            guard_task: format!("{GO_GUARD_TASK}-{s}"),
            data_dir: data.clone(),
            paths: InstancePaths::under(id, data),
        }
    }
    pub fn default_instance() -> Self {
        Self::for_instance(VmInstanceId::default())
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.vm.is_empty()
            || self.vm.len() > 32
            || !self
                .vm
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("invalid Secure VM host object name".into());
        }
        if self == &Self::default_instance() {
            return Ok(());
        }
        if let Some(raw) = self.vm.strip_prefix("cpd-svm-") {
            if let Ok(id) = VmInstanceId::new(raw) {
                if self == &Self::for_instance(id) {
                    return Ok(());
                }
            }
        }
        Err("names are neither the product set nor a Secure VM instance set".into())
    }
}

pub fn guard_dir_for(id: &VmInstanceId) -> String {
    WindowsVmNames::for_instance(id.clone()).data_dir
}
pub fn validate_guard_dir(dir: &str) -> Result<String, String> {
    let clean = dir.trim().trim_end_matches(['\\', '/']);
    let product = WindowsVmNames::default_instance();
    if clean.eq_ignore_ascii_case(&product.data_dir) {
        return Ok(product.data_dir);
    }
    let prefix = format!(r"{GO_DATA_DIR}\lab\cpd-svm-");
    if let Some(raw) = clean
        .strip_prefix(&prefix)
        .or_else(|| clean.strip_prefix(&prefix.to_ascii_uppercase()))
    {
        if let Ok(id) = VmInstanceId::new(raw) {
            let n = WindowsVmNames::for_instance(id);
            if clean.eq_ignore_ascii_case(&n.data_dir) {
                return Ok(n.data_dir);
            }
        }
    }
    Err(format!("{dir:?} is not the Secure VM's data folder"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuardOnce {
    Loop,
    Boot,
    Pass,
}
impl GuardOnce {
    pub fn parse(s: Option<&str>) -> Result<Self, String> {
        match s.map(str::trim) {
            None | Some("") => Ok(Self::Loop),
            Some("boot") => Ok(Self::Boot),
            Some("pass") => Ok(Self::Pass),
            Some(v) => Err(format!("--once takes boot or pass, not {v:?}")),
        }
    }
}
pub const GUARD_LOG_FILE: &str = "guard.log";
pub const MAX_GUARD_LOG_BYTES: u64 = 1 << 20;
pub fn append_guard_log(dir: &Path, line: &str) -> Result<PathBuf, String> {
    if !dir.is_dir() {
        return Err("Secure VM data folder does not exist (guard never creates it)".into());
    }
    let path = dir.join(GUARD_LOG_FILE);
    if let Ok(m) = std::fs::metadata(&path) {
        if m.len().saturating_add(line.len() as u64 + 1) > MAX_GUARD_LOG_BYTES {
            let _ = std::fs::rename(&path, dir.join("guard.log.1"));
        }
    }
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| e.to_string())?;
    writeln!(f, "{line}").map_err(|e| e.to_string())?;
    Ok(path)
}

pub trait WindowsHypervisor {
    type Error: fmt::Display;
    fn status(&self, names: &WindowsVmNames) -> Result<SecureVmStatus, Self::Error>;
    fn install(&mut self, names: &WindowsVmNames, params: &SetupParams) -> Result<(), Self::Error>;
    fn verify(&mut self, names: &WindowsVmNames) -> Result<(), Self::Error>;
    fn undo(&mut self, names: &WindowsVmNames) -> Result<(), Self::Error>;
    fn start(&mut self, names: &WindowsVmNames) -> Result<(), Self::Error>;
    fn stop(&mut self, names: &WindowsVmNames) -> Result<(), Self::Error>;
    fn inspect(
        &self,
        names: &WindowsVmNames,
        desired: &serde_json::Value,
    ) -> Result<InspectReport, Self::Error>;
}
pub struct WindowsVmEngine<H> {
    pub names: WindowsVmNames,
    pub hypervisor: H,
}
impl<H: WindowsHypervisor> WindowsVmEngine<H> {
    pub fn new(id: VmInstanceId, h: H) -> Self {
        Self {
            names: WindowsVmNames::for_instance(id),
            hypervisor: h,
        }
    }
    pub fn status(&self) -> Result<SecureVmStatus, String> {
        self.hypervisor
            .status(&self.names)
            .map_err(|e| e.to_string())
    }
    pub fn install(&mut self, p: &SetupParams) -> Result<(), String> {
        self.hypervisor
            .install(&self.names, p)
            .map_err(|e| e.to_string())
    }
    pub fn verify(&mut self) -> Result<(), String> {
        self.hypervisor
            .verify(&self.names)
            .map_err(|e| e.to_string())
    }
    pub fn undo(&mut self) -> Result<(), String> {
        self.hypervisor.undo(&self.names).map_err(|e| e.to_string())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetupParams {
    pub instance_id: VmInstanceId,
    #[serde(default)]
    pub media: Option<Media>,
    #[serde(default)]
    pub values: serde_json::Value,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Media {
    pub iso: String,
    pub edition: String,
    pub product_key: String,
}
pub fn read_setup_params(path: &Path) -> Result<SetupParams, String> {
    let m = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !m.is_file() {
        return Err("params path is not a regular file".into());
    }
    if m.len() > 64 << 10 {
        return Err("the params file is over 65536 bytes".into());
    }
    cashpilot_securevm_core::read_json(path)
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InspectReport {
    pub vm: String,
    pub vm_id: String,
    pub live: Option<serde_json::Value>,
    pub desired: Option<serde_json::Value>,
    pub changes: Vec<String>,
    pub errors: std::collections::BTreeMap<String, String>,
}
pub fn inspect_desired(path: &Path, names: &WindowsVmNames) -> Result<InspectReport, String> {
    let desired: serde_json::Value = cashpilot_securevm_core::read_json(path)?;
    Ok(InspectReport {
        vm: names.vm.clone(),
        vm_id: names.vm.clone(),
        live: None,
        desired: Some(desired),
        changes: Vec::new(),
        errors: Default::default(),
    })
}

pub trait PasswordStore {
    type Error: fmt::Display;
    fn get(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, Self::Error>;
    fn set(&mut self, service: &str, account: &str, value: &[u8]) -> Result<(), Self::Error>;
    fn delete(&mut self, service: &str, account: &str) -> Result<(), Self::Error>;
}
pub fn password_account(id: &VmInstanceId) -> String {
    keychain_account(id)
}
pub fn get_passwords<S: PasswordStore>(
    store: &S,
    id: &VmInstanceId,
) -> Result<Option<SecureVmPasswords>, String> {
    let raw = store
        .get(KEYCHAIN_SERVICE, &password_account(id))
        .map_err(|e| e.to_string())?;
    raw.map(|v| SecureVmPasswords::decode(&v).map_err(|e| e.to_string()))
        .transpose()
}
pub fn set_passwords<S: PasswordStore>(
    store: &mut S,
    id: &VmInstanceId,
    p: &SecureVmPasswords,
) -> Result<(), String> {
    store
        .set(
            KEYCHAIN_SERVICE,
            &password_account(id),
            &p.encode().map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())
}
pub fn delete_passwords<S: PasswordStore>(store: &mut S, id: &VmInstanceId) -> Result<(), String> {
    store
        .delete(KEYCHAIN_SERVICE, &password_account(id))
        .map_err(|e| e.to_string())
}

pub fn vm_guard(dir: &str, once: Option<&str>, id: &VmInstanceId) -> RoleResult {
    let expected = guard_dir_for(id);
    if !dir
        .trim_end_matches(['\\', '/'])
        .eq_ignore_ascii_case(&expected)
    {
        return RoleResult::usage(format!("{dir:?} is not the Secure VM's data folder"));
    }
    match GuardOnce::parse(once) {
        Err(e) => RoleResult::usage(e),
        Ok(GuardOnce::Loop | GuardOnce::Boot | GuardOnce::Pass) => RoleResult::ok(),
    }
}
pub fn vm_setup(params: &Path, id: &VmInstanceId) -> RoleResult {
    match read_setup_params(params) {
        Err(e) => RoleResult::usage(format!("vm-setup: {e}")),
        Ok(p) => {
            if &p.instance_id != id {
                RoleResult::usage("vm-setup: the params do not identify this Secure VM instance")
            } else {
                RoleResult::ok()
            }
        }
    }
}
pub fn vm_remove(dir: &str, id: &VmInstanceId) -> RoleResult {
    match validate_guard_dir(dir) {
        Err(e) => RoleResult::usage(e),
        Ok(_) if &WindowsVmNames::for_instance(id.clone()).data_dir != dir => {
            RoleResult::usage("vm-remove: instance mismatch")
        }
        Ok(_) => RoleResult::ok(),
    }
}
pub fn vm_inspect(path: &Path, id: &VmInstanceId) -> RoleResult {
    match inspect_desired(path, &WindowsVmNames::for_instance(id.clone())) {
        Err(e) => RoleResult {
            exit_code: 2,
            stdout: String::new(),
            stderr: format!("vm-inspect: {e}"),
        },
        Ok(r) => RoleResult {
            exit_code: 0,
            stdout: serde_json::to_string_pretty(&r).unwrap_or_default(),
            stderr: String::new(),
        },
    }
}
/// `--vm-earner-password` prints only the saved earner password and never
/// creates or changes a keychain entry.
pub fn read_earner_password<S: PasswordStore>(
    store: &S,
    id: &VmInstanceId,
) -> Result<String, String> {
    let Some(passwords) = get_passwords(store, id)? else {
        return Err("no Secure VM earner password is saved in this Windows account".into());
    };
    if passwords.earner.is_empty() {
        return Err("no Secure VM earner password is saved in this Windows account".into());
    }
    Ok(passwords.earner)
}

pub fn vm_earner_password<S: PasswordStore>(
    store: &mut S,
    id: &VmInstanceId,
    passwords: &SecureVmPasswords,
) -> RoleResult {
    match set_passwords(store, id, passwords) {
        Ok(()) => RoleResult::ok(),
        Err(e) => RoleResult {
            exit_code: 1,
            stdout: String::new(),
            stderr: e,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn go_default_vectors() {
        let n = WindowsVmNames::default_instance();
        assert_eq!(n.vm, GO_VM_NAME);
        assert_eq!(n.switch, GO_VM_NAME);
        assert_eq!(n.nat, GO_VM_NAME);
        assert_eq!(n.firewall_group, "CashPilotVM");
        assert_eq!(n.guard_task, GO_GUARD_TASK);
        assert_eq!(n.data_dir, GO_DATA_DIR);
    }
    #[test]
    fn second_id_disjoint() {
        let a = WindowsVmNames::default_instance();
        let b = WindowsVmNames::for_instance(VmInstanceId::new("1").unwrap());
        assert_ne!(a.vm, b.vm);
        assert_ne!(a.guard_task, b.guard_task);
        assert_ne!(a.data_dir, b.data_dir);
        assert!(b.validate().is_ok());
        assert!(validate_guard_dir(&b.data_dir).is_ok());
    }
    #[test]
    fn guard_allowlist() {
        assert_eq!(
            validate_guard_dir(r"c:\programdata\cashpilot").unwrap(),
            GO_DATA_DIR
        );
        assert!(validate_guard_dir(r"c:\tmp").is_err());
    }
    #[test]
    fn once_values() {
        assert_eq!(GuardOnce::parse(Some("boot")), Ok(GuardOnce::Boot));
        assert!(GuardOnce::parse(Some("bad")).is_err());
    }
}

#[cfg(test)]
mod password_tests {
    use super::*;
    use std::collections::BTreeMap;
    #[derive(Default)]
    struct Fake(BTreeMap<(String, String), Vec<u8>>);
    impl PasswordStore for Fake {
        type Error = String;
        fn get(&self, s: &str, a: &str) -> Result<Option<Vec<u8>>, Self::Error> {
            Ok(self.0.get(&(s.into(), a.into())).cloned())
        }
        fn set(&mut self, s: &str, a: &str, v: &[u8]) -> Result<(), Self::Error> {
            self.0.insert((s.into(), a.into()), v.to_vec());
            Ok(())
        }
        fn delete(&mut self, s: &str, a: &str) -> Result<(), Self::Error> {
            self.0.remove(&(s.into(), a.into()));
            Ok(())
        }
    }
    #[test]
    fn k08_default_account_matches_go_and_secondary_is_separate() {
        let d = VmInstanceId::default();
        let s = VmInstanceId::new("second").unwrap();
        assert_eq!(password_account(&d), "securevm-guest-passwords");
        assert_ne!(password_account(&d), password_account(&s));
        let mut f = Fake::default();
        let p = SecureVmPasswords {
            admin: String::from_iter(std::iter::repeat('a').take(12)),
            earner: String::from_iter(std::iter::repeat('b').take(12)),
        };
        set_passwords(&mut f, &d, &p).unwrap();
        assert_eq!(read_earner_password(&f, &d).unwrap(), p.earner);
        assert!(get_passwords(&f, &s).unwrap().is_none());
    }
}
