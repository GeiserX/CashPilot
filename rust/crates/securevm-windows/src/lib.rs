//! Windows Hyper-V Secure VM bindings and SYSTEM guard roles.
#![deny(unsafe_code)]
use cashpilot_securevm_core::{
    InstancePaths, KEYCHAIN_SERVICE, RoleResult, SecureVmPasswords, SecureVmStatus, VmInstanceId,
    keychain_account,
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Command {
    pub program: String,
    pub args: Vec<String>,
}
pub trait CommandRunner {
    type Error: fmt::Display;
    fn run(&mut self, command: Command) -> Result<Vec<u8>, Self::Error>;
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MediaSelection {
    pub iso: String,
    pub edition: String,
    pub product_key: String,
    pub image_index: u32,
}
pub trait IsoInspector {
    type Error: fmt::Display;
    fn image_editions(&mut self, iso: &str) -> Result<Vec<String>, Self::Error>;
}

/// The elevated bootstrap fields emitted by Go `internal/winvm/engine.go`.
/// Keeping this as data makes the exact sequence testable without Hyper-V.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SetupBootstrap {
    pub exe: String,
    pub exe_hash: String,
    pub data_dir: String,
    pub task_path: String,
    pub task_name: String,
    pub params: String,
    pub params_hash: String,
    pub log: String,
}

pub fn setup_bootstrap(
    names: &WindowsVmNames,
    exe: &str,
    exe_hash: &str,
    params: &str,
    params_hash: &str,
) -> SetupBootstrap {
    SetupBootstrap {
        exe: exe.into(),
        exe_hash: exe_hash.into(),
        data_dir: names.data_dir.clone(),
        task_path: names.guard_task.clone(),
        task_name: names.vm.clone(),
        params: params.into(),
        params_hash: params_hash.into(),
        log: format!(r"{}\setup.log", names.data_dir),
    }
}

pub fn remove_bootstrap(names: &WindowsVmNames, exe: &str, exe_hash: &str) -> SetupBootstrap {
    SetupBootstrap {
        exe: exe.into(),
        exe_hash: exe_hash.into(),
        data_dir: names.data_dir.clone(),
        task_path: names.guard_task.clone(),
        task_name: names.vm.clone(),
        params: String::new(),
        params_hash: String::new(),
        log: format!(r"{}\remove.log", names.data_dir),
    }
}

/// Go `internal/winvm/engine.go:131-183` validation and image lookup.
pub fn set_media<I: IsoInspector>(
    inspector: &mut I,
    iso: &str,
    edition: &str,
    key: &str,
) -> Result<MediaSelection, String> {
    let iso = iso.trim();
    let key = key.trim().to_ascii_uppercase();
    let edition = edition.trim().to_ascii_lowercase();
    if iso.is_empty()
        || iso.contains("..")
        || !iso.to_ascii_lowercase().ends_with(".iso")
        || iso.chars().any(|c| c.is_control())
    {
        return Err("the Windows ISO path is invalid".into());
    }
    if key.len() != 29
        || !key.chars().enumerate().all(|(i, c)| {
            if matches!(i, 5 | 11 | 17 | 23) {
                c == '-'
            } else {
                c.is_ascii_alphanumeric()
            }
        })
    {
        return Err("the Windows product key is invalid".into());
    }
    if !matches!(edition.as_str(), "home" | "pro") {
        return Err("the Windows ISO has no requested edition".into());
    }
    let editions = inspector
        .image_editions(iso)
        .map_err(|e| format!("could not read the Windows ISO: {e}"))?;
    let image_index = editions
        .iter()
        .position(|e| e.eq_ignore_ascii_case(&edition))
        .map(|i| i as u32 + 1)
        .ok_or_else(|| "the Windows ISO has no requested edition".to_owned())?;
    Ok(MediaSelection {
        iso: iso.to_owned(),
        edition,
        product_key: key,
        image_index,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuardMode {
    Boot,
    Pass,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuardOutcome {
    pub network: String,
    pub fence: String,
    pub reason: String,
}
pub trait GuardBackend {
    type Error: fmt::Display;
    fn disconnect(&mut self) -> Result<(), Self::Error>;
    fn compare(&mut self) -> Result<bool, Self::Error>;
    fn connect(&mut self) -> Result<(), Self::Error>;
    fn start(&mut self) -> Result<(), Self::Error>;
    fn cut(&mut self) -> Result<(), Self::Error>;
}

/// One-shot Boot/Pass sequence from `internal/winvm/guard.go:90-115`.
pub fn guard_once<B: GuardBackend>(
    backend: &mut B,
    mode: GuardMode,
) -> Result<GuardOutcome, String> {
    backend.disconnect().map_err(|e| e.to_string())?;
    if !backend.compare().map_err(|e| e.to_string())? {
        backend.cut().map_err(|e| e.to_string())?;
        return Ok(GuardOutcome {
            network: "disconnected".into(),
            fence: "cut".into(),
            reason: "the live fence differs from the proven fence".into(),
        });
    }
    if mode == GuardMode::Boot {
        backend.connect().map_err(|e| e.to_string())?;
        backend.start().map_err(|e| e.to_string())?;
        return Ok(GuardOutcome {
            network: "connected".into(),
            fence: "held".into(),
            reason: "the proven fence is held".into(),
        });
    }
    Ok(GuardOutcome {
        network: "disconnected".into(),
        fence: "held".into(),
        reason: "the periodic pass leaves the VM disconnected".into(),
    })
}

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

pub fn run_vm_guard_once<B: GuardBackend>(
    backend: &mut B,
    dir: &Path,
    mode: GuardMode,
    id: &VmInstanceId,
) -> RoleResult {
    if dir
        .to_string_lossy()
        .eq_ignore_ascii_case(&guard_dir_for(id))
        == false
    {
        return RoleResult::usage(format!(
            "{:?} is not the Secure VM's data folder",
            dir.display()
        ));
    }
    match guard_once(backend, mode) {
        Ok(outcome) => {
            let record = serde_json::json!({
                "instanceId": id,
                "network": outcome.network,
                "fence": outcome.fence,
                "reason": outcome.reason,
            });
            if let Err(error) = append_guard_log(dir, &record.to_string()) {
                return RoleResult {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: error,
                };
            }
            RoleResult {
                exit_code: 0,
                stdout: serde_json::to_string(&record).unwrap_or_default(),
                stderr: String::new(),
            }
        }
        Err(error) => RoleResult {
            exit_code: 1,
            stdout: String::new(),
            stderr: error,
        },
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

pub fn setup_commands(
    names: &WindowsVmNames,
    params: &SetupParams,
    executable: &str,
) -> Vec<Command> {
    let encoded = serde_json::to_string(params).unwrap_or_default();
    vec![
        Command {
            program: "powershell.exe".into(),
            args: vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                format!("New-VM -Name '{}'", names.vm),
            ],
        },
        Command {
            program: "powershell.exe".into(),
            args: vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                format!("Set-VM -Name '{}' -Path '{}'", names.vm, names.data_dir),
            ],
        },
        Command {
            program: "schtasks.exe".into(),
            args: vec![
                "/Create".into(),
                "/TN".into(),
                names.guard_task.clone(),
                "/TR".into(),
                format!("\"{}\" --vm-guard \"{}\"", executable, names.data_dir),
                "/SC".into(),
                "ONSTART".into(),
                "/RU".into(),
                "SYSTEM".into(),
                "/F".into(),
            ],
        },
        Command {
            program: "cashpilot-desktop.exe".into(),
            args: vec!["--vm-setup".into(), encoded],
        },
    ]
}

pub fn remove_commands(names: &WindowsVmNames) -> Vec<Command> {
    vec![
        Command {
            program: "schtasks.exe".into(),
            args: vec![
                "/Delete".into(),
                "/TN".into(),
                names.guard_task.clone(),
                "/F".into(),
            ],
        },
        Command {
            program: "powershell.exe".into(),
            args: vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                format!("Remove-VM -Name '{}' -Force", names.vm),
            ],
        },
    ]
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

/// Port of `vmEarnerPasswordMain` and `writeVMEarnerPassword` in
/// `vm_setup.go`. `is_windows` is supplied by the desktop dispatcher so the
/// library remains deterministic on all three host platforms.
pub fn vm_earner_password_role<S: PasswordStore>(
    store: &S,
    id: &VmInstanceId,
    is_windows: bool,
    bad_args: bool,
) -> RoleResult {
    if bad_args || !is_windows {
        return RoleResult {
            exit_code: 2,
            stdout: String::new(),
            stderr: "Use --vm-earner-password on Windows with no arguments.".into(),
        };
    }
    match read_earner_password(store, id) {
        Ok(password) => RoleResult {
            exit_code: 0,
            stdout: format!("{password}\n"),
            stderr: String::new(),
        },
        Err(error) => RoleResult {
            exit_code: 1,
            stdout: String::new(),
            stderr: error,
        },
    }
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

    struct Images;
    impl IsoInspector for Images {
        type Error = String;
        fn image_editions(&mut self, _iso: &str) -> Result<Vec<String>, Self::Error> {
            Ok(vec!["Home".into(), "Pro".into()])
        }
    }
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

    #[test]
    fn set_media_matches_go_iso_and_product_key_vectors() {
        let mut images = Images;
        let selected = set_media(
            &mut images,
            "/tmp/windows.iso",
            " PRO ",
            "aaaaa-aaaaa-aaaaa-aaaaa-aaaaa",
        )
        .unwrap();
        assert_eq!(selected.image_index, 2);
        assert_eq!(selected.edition, "pro");
        assert_eq!(selected.product_key, "AAAAA-AAAAA-AAAAA-AAAAA-AAAAA");
        assert!(
            set_media(
                &mut images,
                "/tmp/windows.img",
                "pro",
                "AAAAA-AAAAA-AAAAA-AAAAA-AAAAA"
            )
            .is_err()
        );
    }

    #[test]
    fn setup_and_remove_bootstrap_vectors_are_stable() {
        let names = WindowsVmNames::default_instance();
        assert_eq!(
            setup_bootstrap(&names, "cashpilot.exe", "abc", "params", "def"),
            SetupBootstrap {
                exe: "cashpilot.exe".into(),
                exe_hash: "abc".into(),
                data_dir: GO_DATA_DIR.into(),
                task_path: GO_GUARD_TASK.into(),
                task_name: GO_VM_NAME.into(),
                params: "params".into(),
                params_hash: "def".into(),
                log: r"C:\ProgramData\CashPilot\setup.log".into(),
            }
        );
        assert_eq!(
            remove_bootstrap(&names, "cashpilot.exe", "abc").log,
            r"C:\ProgramData\CashPilot\remove.log"
        );
        let setup = setup_commands(
            &names,
            &SetupParams {
                instance_id: VmInstanceId::default(),
                media: None,
                values: serde_json::json!({}),
            },
            "cashpilot.exe",
        );
        assert_eq!(setup[0].program, "powershell.exe");
        assert!(setup[0].args[3].contains("New-VM -Name 'CashPilot-VM'"));
        assert_eq!(setup[2].program, "schtasks.exe");
        assert!(setup[2].args.contains(&"SYSTEM".into()));
        assert_eq!(remove_commands(&names)[0].args[0], "/Delete");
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

    #[test]
    fn earner_role_matches_go_exit_and_output_vectors() {
        let id = VmInstanceId::default();
        let mut f = Fake::default();
        let p = SecureVmPasswords {
            admin: "aaaaaaaaaaaa".into(),
            earner: "bbbbbbbbbbbb".into(),
        };
        set_passwords(&mut f, &id, &p).unwrap();
        let ok = vm_earner_password_role(&f, &id, true, false);
        assert_eq!(ok.exit_code, 0);
        assert_eq!(ok.stdout, "bbbbbbbbbbbb\n");
        let missing = vm_earner_password_role(&Fake::default(), &id, true, false);
        assert_eq!(missing.exit_code, 1);
        assert_eq!(
            missing.stderr,
            "no Secure VM earner password is saved in this Windows account"
        );
        let usage = vm_earner_password_role(&f, &id, false, false);
        assert_eq!(usage.exit_code, 2);
        assert_eq!(
            usage.stderr,
            "Use --vm-earner-password on Windows with no arguments."
        );
    }
}
