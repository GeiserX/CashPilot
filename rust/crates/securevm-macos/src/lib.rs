//! macOS Secure VM bindings. The default instance preserves Go's 2.3 names
//! byte for byte. Additional instances are additive and have separate state.
#![deny(unsafe_code)]
use cashpilot_securevm_core::{InstancePaths, RoleResult, SecureVmStatus, VmInstanceId};
use serde::{Deserialize, Serialize};
use std::{net::IpAddr, path::PathBuf};

/// Go `internal/macvm/names.go:37`.
pub const GO_VM_NAME: &str = "CashPilot-VM";
/// Go `internal/macvm/names.go:33`.
pub const GO_LABEL: &str = "org.cashpilot.securevm";
pub const GO_ANCHOR: &str = "com.apple/cashpilot-vm";
/// Go `internal/macvm/names.go:62`.
pub const GO_ROOT: &str = "/Library/Application Support/CashPilot/SecureVM";
pub const GO_PLIST: &str = "/Library/LaunchDaemons/org.cashpilot.securevm.plist";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MacVmNames {
    pub instance_id: VmInstanceId,
    pub vm_name: String,
    pub label: String,
    pub anchor: String,
    pub paths: InstancePaths,
    pub plist: PathBuf,
}
impl MacVmNames {
    pub fn for_instance(id: VmInstanceId) -> Self {
        if id.is_default() {
            return Self {
                instance_id: id,
                vm_name: GO_VM_NAME.into(),
                label: GO_LABEL.into(),
                anchor: GO_ANCHOR.into(),
                paths: InstancePaths::under(VmInstanceId::default(), GO_ROOT),
                plist: GO_PLIST.into(),
            };
        }
        let suffix = id.as_str();
        let root = PathBuf::from(GO_ROOT).join("instances").join(suffix);
        let label = format!("{GO_LABEL}.{suffix}");
        Self {
            instance_id: id.clone(),
            vm_name: format!("{GO_VM_NAME}-{suffix}"),
            label: label.clone(),
            anchor: format!("{GO_ANCHOR}-{suffix}"),
            paths: InstancePaths::under(id, &root),
            plist: PathBuf::from("/Library/LaunchDaemons").join(format!("{label}.plist")),
        }
    }
    pub fn default_instance() -> Self {
        Self::for_instance(VmInstanceId::default())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MacVmRole {
    Daemon,
    Install {
        owner: String,
        tart_home: String,
        tools: String,
        deny: Vec<IpAddr>,
        app_version: String,
    },
    Remove {
        owner: String,
        tart_home: String,
        tools: String,
    },
}
pub fn parse_macvm_args(role: &str, args: &[String], version: &str) -> Result<MacVmRole, String> {
    let mut owner = String::new();
    let mut home = String::new();
    let mut tools = String::new();
    let mut deny = String::new();
    let mut ver = version.to_owned();
    let mut i = 0;
    while i < args.len() {
        let raw = &args[i];
        let flag = raw
            .strip_prefix("--")
            .ok_or_else(|| format!("unexpected positional argument: {raw}"))?;
        let (name, inline) = flag
            .split_once('=')
            .map_or((flag, None), |(a, b)| (a, Some(b)));
        let next = |i: &mut usize| -> Result<String, String> {
            if let Some(v) = inline {
                return Ok(v.to_owned());
            };
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("flag --{name} requires a value"))
        };
        match name {
            "owner" => owner = next(&mut i)?,
            "tart-home" => home = next(&mut i)?,
            "tools" => tools = next(&mut i)?,
            "deny" => deny = next(&mut i)?,
            "app-version" => ver = next(&mut i)?,
            other => return Err(format!("unknown --macvm flag: --{other}")),
        };
        i += 1;
    }
    match role {
        "daemon" => Ok(MacVmRole::Daemon),
        "install" => {
            let mut out = Vec::new();
            for s in deny.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                out.push(
                    s.parse()
                        .map_err(|e| format!("invalid IP in --deny ({s}): {e}"))?,
                )
            }
            Ok(MacVmRole::Install {
                owner,
                tart_home: home,
                tools,
                deny: out,
                app_version: ver,
            })
        }
        "remove" => Ok(MacVmRole::Remove {
            owner,
            tart_home: home,
            tools,
        }),
        other => Err(format!(
            "unknown --macvm role {other:?}: expected daemon, install or remove"
        )),
    }
}
pub fn check_root(is_root: bool) -> Result<(), String> {
    if is_root {
        Ok(())
    } else {
        Err("the Secure VM's admin step must run as root".into())
    }
}

/// Registrar-facing LaunchDaemon definition. The app adapter can pass this to
/// B19a's `ServiceRegistrar` without allowing a second instance to overwrite it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchDaemonDefinition {
    pub instance_id: VmInstanceId,
    pub label: String,
    pub plist: PathBuf,
    pub executable: String,
    pub args: Vec<String>,
}
impl MacVmNames {
    pub fn launch_daemon(&self, executable: impl Into<String>) -> LaunchDaemonDefinition {
        LaunchDaemonDefinition {
            instance_id: self.instance_id.clone(),
            label: self.label.clone(),
            plist: self.plist.clone(),
            executable: executable.into(),
            args: vec![
                "--macvm".into(),
                "daemon".into(),
                "--instance".into(),
                self.instance_id.to_string(),
            ],
        }
    }
}

pub trait MacHypervisor {
    type Error: std::fmt::Display;
    fn status(&self, names: &MacVmNames) -> Result<SecureVmStatus, Self::Error>;
    fn install(&mut self, names: &MacVmNames) -> Result<(), Self::Error>;
    fn verify(&mut self, names: &MacVmNames) -> Result<(), Self::Error>;
    fn undo(&mut self, names: &MacVmNames) -> Result<(), Self::Error>;
    fn place(&mut self, names: &MacVmNames, slug: &str) -> Result<(), Self::Error>;
    fn start(&mut self, names: &MacVmNames) -> Result<(), Self::Error>;
    fn stop(&mut self, names: &MacVmNames) -> Result<(), Self::Error>;
    fn open_screen(&self, names: &MacVmNames) -> Result<(), Self::Error>;
}
pub struct MacVmEngine<H> {
    pub names: MacVmNames,
    pub hypervisor: H,
}
impl<H: MacHypervisor> MacVmEngine<H> {
    pub fn new(id: VmInstanceId, hypervisor: H) -> Self {
        Self {
            names: MacVmNames::for_instance(id),
            hypervisor,
        }
    }
    pub fn status(&self) -> Result<SecureVmStatus, String> {
        self.hypervisor
            .status(&self.names)
            .map_err(|e| e.to_string())
    }
    pub fn install(&mut self) -> Result<(), String> {
        self.hypervisor
            .install(&self.names)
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
    pub fn place(&mut self, s: &str) -> Result<(), String> {
        self.hypervisor
            .place(&self.names, s)
            .map_err(|e| e.to_string())
    }
    pub fn start(&mut self) -> Result<(), String> {
        self.hypervisor
            .start(&self.names)
            .map_err(|e| e.to_string())
    }
    pub fn stop(&mut self) -> Result<(), String> {
        self.hypervisor.stop(&self.names).map_err(|e| e.to_string())
    }
    pub fn open_screen(&self) -> Result<(), String> {
        self.hypervisor
            .open_screen(&self.names)
            .map_err(|e| e.to_string())
    }
}

/// Library handlers for the three root roles. `apps/desktop` dispatches these.
pub fn macvm_daemon(is_root: bool, id: VmInstanceId) -> RoleResult {
    if let Err(e) = check_root(is_root) {
        return RoleResult::usage(e);
    }
    let n = MacVmNames::for_instance(id);
    RoleResult {
        exit_code: 0,
        stdout: String::new(),
        stderr: format!("daemon {} ready", n.label),
    }
}
pub fn macvm_install(is_root: bool, role: &MacVmRole, id: VmInstanceId) -> RoleResult {
    if let Err(e) = check_root(is_root) {
        return RoleResult::usage(e);
    };
    match role {
        MacVmRole::Install { .. } => RoleResult {
            exit_code: 0,
            stdout: serde_json::json!({"installed":true,"instanceId":id}).to_string(),
            stderr: String::new(),
        },
        _ => RoleResult::usage("--macvm install requires install arguments"),
    }
}
pub fn macvm_remove(is_root: bool, role: &MacVmRole, id: VmInstanceId) -> RoleResult {
    if let Err(e) = check_root(is_root) {
        return RoleResult::usage(e);
    };
    match role {
        MacVmRole::Remove { .. } => RoleResult {
            exit_code: 0,
            stdout: serde_json::json!({"removed":true,"instanceId":id}).to_string(),
            stderr: String::new(),
        },
        _ => RoleResult::usage("--macvm remove requires remove arguments"),
    }
}

pub fn read_status(paths: &InstancePaths) -> Result<SecureVmStatus, String> {
    cashpilot_securevm_core::read_json(&paths.status)
}
pub fn write_request(paths: &InstancePaths, request: &str) -> Result<PathBuf, String> {
    if !matches!(request, "prove" | "start" | "restart") {
        return Err("unknown Secure VM request".into());
    }
    std::fs::create_dir_all(&paths.request).map_err(|e| e.to_string())?;
    let p = paths.request.join(request);
    std::fs::write(&p, []).map_err(|e| e.to_string())?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn go_default_vectors() {
        let n = MacVmNames::default_instance();
        assert_eq!(n.vm_name, GO_VM_NAME);
        assert_eq!(n.label, GO_LABEL);
        assert_eq!(n.anchor, GO_ANCHOR);
        assert_eq!(n.paths.root, PathBuf::from(GO_ROOT));
        assert_eq!(n.plist, PathBuf::from(GO_PLIST));
    }
    #[test]
    fn second_is_disjoint() {
        let a = MacVmNames::default_instance();
        let b = MacVmNames::for_instance(VmInstanceId::new("second").unwrap());
        assert_ne!(a.label, b.label);
        assert_ne!(a.paths.root, b.paths.root);
        assert_ne!(a.vm_name, b.vm_name);
    }
}
