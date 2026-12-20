//! Linux QEMU/KVM Secure VM bindings. Root actions are explicit and all
//! filesystem state is keyed by a VM instance id.
#![deny(unsafe_code)]
use cashpilot_securevm_core::{InstancePaths, RoleResult, SecureVmStatus, VmInstanceId};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    path::{Path, PathBuf},
};

/// Go `internal/linuxvm/allow/gate.go:18`.
pub const GO_DESKTOP_DIR: &str = "/var/lib/cashpilot-vm-desktop";
pub const GO_STATUS_DIR: &str = "/run/cashpilot-vm-status";
/// Go `internal/linuxvm/pins.go:70`.
pub const GO_WRAPPER: &str = "/usr/local/sbin/cashpilot-vm-desktop";
pub const GO_INSTALLED_SCRIPT: &str = "/usr/local/sbin/cashpilot-vm";
pub const GO_INSTALL_LOCK: &str = "/run/cashpilot-vm.install.lock";
pub const GO_SERVER_UNIT: &str = "/etc/systemd/system/cashpilot-vm.service";
pub const GO_KVM: &str = "/dev/kvm";
pub const GO_SYSTEMD_DIR: &str = "/run/systemd/system";
pub const GUEST_RAM_MB: u32 = 2048;
pub const GUEST_CPUS: u32 = 2;
pub const GUEST_DISK_GB: u32 = 20;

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
pub struct LinuxVmPaths {
    pub instance_id: VmInstanceId,
    pub desktop_dir: PathBuf,
    pub status_dir: PathBuf,
    pub paths: InstancePaths,
    pub key: PathBuf,
    pub wrapper: PathBuf,
    pub installed_script: PathBuf,
    pub install_lock: PathBuf,
}
impl LinuxVmPaths {
    pub fn for_instance(id: VmInstanceId) -> Self {
        if id.is_default() {
            let d = PathBuf::from(GO_DESKTOP_DIR);
            let s = PathBuf::from(GO_STATUS_DIR);
            return Self {
                instance_id: id.clone(),
                desktop_dir: d.clone(),
                status_dir: s.clone(),
                paths: InstancePaths::under(id, d.clone()),
                key: d.join("worker.key"),
                wrapper: GO_WRAPPER.into(),
                installed_script: GO_INSTALLED_SCRIPT.into(),
                install_lock: GO_INSTALL_LOCK.into(),
            };
        }
        let root = PathBuf::from(GO_DESKTOP_DIR)
            .join("instances")
            .join(id.as_str());
        let status = PathBuf::from(GO_STATUS_DIR).join(id.as_str());
        Self {
            instance_id: id.clone(),
            desktop_dir: root.clone(),
            status_dir: status.clone(),
            paths: InstancePaths::under(id.clone(), root.clone()),
            key: root.join("worker.key"),
            wrapper: PathBuf::from(GO_WRAPPER)
                .with_file_name(format!("cashpilot-vm-desktop-{}", id.as_str())),
            installed_script: PathBuf::from(GO_INSTALLED_SCRIPT)
                .with_file_name(format!("cashpilot-vm-{}", id.as_str())),
            install_lock: PathBuf::from(GO_INSTALL_LOCK)
                .with_file_name(format!("cashpilot-vm-{}.install.lock", id.as_str())),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RootVerb {
    Start,
    Stop,
    Remove,
}
pub fn wrapper_argv(paths: &LinuxVmPaths, verb: RootVerb) -> Vec<String> {
    let v = match verb {
        RootVerb::Start => "start",
        RootVerb::Stop => "stop",
        RootVerb::Remove => "remove",
    };
    vec![
        "pkexec".into(),
        paths.wrapper.to_string_lossy().into_owned(),
        v.into(),
    ]
}

pub fn wrapper_command(paths: &LinuxVmPaths, verb: RootVerb) -> Command {
    let argv = wrapper_argv(paths, verb);
    Command {
        program: argv[0].clone(),
        args: argv[1..].to_vec(),
    }
}
pub fn sudo_command(paths: &LinuxVmPaths, verb: RootVerb) -> String {
    format!(
        "sudo {} {}",
        paths.wrapper.display(),
        match verb {
            RootVerb::Start => "start",
            RootVerb::Stop => "stop",
            RootVerb::Remove => "remove",
        }
    )
}
pub fn install_command(cache: &Path, uid: u32, sha: &str, commit: &str) -> Result<String, String> {
    if !cache.is_absolute() {
        return Err("the script's cache path is not absolute".into());
    }
    if cache.to_string_lossy().chars().any(|c| c.is_control()) {
        return Err("the script's cache path has a character a pasted command cannot carry".into());
    }
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("not a SHA-256".into());
    }
    if commit.len() != 40
        || !commit
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && b.is_ascii_lowercase())
    {
        return Err("not a full commit".into());
    }
    if uid == 0 {
        return Err("the Secure VM's owner cannot be root".into());
    }
    Ok(format!(
        "sudo sh -c '...' sh '{}' '{}' '{}' '{}'",
        cache.display(),
        sha,
        uid,
        commit
    ))
}

pub trait LinuxHypervisor {
    type Error: fmt::Display;
    fn status(&self, paths: &LinuxVmPaths) -> Result<SecureVmStatus, Self::Error>;
    fn install(&mut self, paths: &LinuxVmPaths) -> Result<(), Self::Error>;
    fn verify(&mut self, paths: &LinuxVmPaths) -> Result<(), Self::Error>;
    fn undo(&mut self, paths: &LinuxVmPaths) -> Result<(), Self::Error>;
    fn place(&mut self, paths: &LinuxVmPaths, slug: &str) -> Result<(), Self::Error>;
    fn start(&mut self, paths: &LinuxVmPaths) -> Result<(), Self::Error>;
    fn stop(&mut self, paths: &LinuxVmPaths) -> Result<(), Self::Error>;
}
pub struct LinuxVmEngine<H> {
    pub paths: LinuxVmPaths,
    pub hypervisor: H,
}
impl<H: LinuxHypervisor> LinuxVmEngine<H> {
    pub fn new(id: VmInstanceId, h: H) -> Self {
        Self {
            paths: LinuxVmPaths::for_instance(id),
            hypervisor: h,
        }
    }
    pub fn status(&self) -> Result<SecureVmStatus, String> {
        self.hypervisor
            .status(&self.paths)
            .map_err(|e| e.to_string())
    }
    pub fn install(&mut self) -> Result<(), String> {
        self.hypervisor
            .install(&self.paths)
            .map_err(|e| e.to_string())
    }
    pub fn verify(&mut self) -> Result<(), String> {
        self.hypervisor
            .verify(&self.paths)
            .map_err(|e| e.to_string())
    }
    pub fn undo(&mut self) -> Result<(), String> {
        self.hypervisor.undo(&self.paths).map_err(|e| e.to_string())
    }
    pub fn place(&mut self, s: &str) -> Result<(), String> {
        self.hypervisor
            .place(&self.paths, s)
            .map_err(|e| e.to_string())
    }
    pub fn start(&mut self) -> Result<(), String> {
        self.hypervisor
            .start(&self.paths)
            .map_err(|e| e.to_string())
    }
    pub fn stop(&mut self) -> Result<(), String> {
        self.hypervisor.stop(&self.paths).map_err(|e| e.to_string())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SweepRecord {
    pub instance_id: VmInstanceId,
    pub removed: Vec<String>,
    pub skipped: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UndoPlan {
    pub commands: Vec<Command>,
    pub remove_paths: Vec<PathBuf>,
}

pub fn undo_plan(paths: &LinuxVmPaths) -> UndoPlan {
    UndoPlan {
        commands: vec![wrapper_command(paths, RootVerb::Remove)],
        remove_paths: vec![
            paths.desktop_dir.clone(),
            paths.status_dir.clone(),
            paths.key.clone(),
        ],
    }
}
pub fn sweep_host_copies(paths: &LinuxVmPaths, copies: &[PathBuf]) -> SweepRecord {
    let root = &paths.desktop_dir;
    let mut out = SweepRecord {
        instance_id: paths.instance_id.clone(),
        ..Default::default()
    };
    for p in copies {
        if p.starts_with(root) {
            out.removed.push(p.to_string_lossy().into_owned())
        } else {
            out.skipped.push(p.to_string_lossy().into_owned())
        }
    }
    out
}
pub fn read_status(paths: &LinuxVmPaths) -> Result<SecureVmStatus, String> {
    cashpilot_securevm_core::read_json(&paths.paths.status)
}
pub fn write_request(paths: &LinuxVmPaths, request: &str) -> Result<PathBuf, String> {
    if !matches!(request, "start" | "stop" | "remove" | "prove") {
        return Err("unknown Secure VM request".into());
    }
    std::fs::create_dir_all(&paths.paths.request).map_err(|e| e.to_string())?;
    let p = paths.paths.request.join(request);
    std::fs::write(&p, []).map_err(|e| e.to_string())?;
    Ok(p)
}
pub fn vm_roles_supported() -> bool {
    cfg!(target_os = "linux")
}
pub fn vm_remove(paths: &LinuxVmPaths) -> RoleResult {
    if !paths.desktop_dir.exists() {
        return RoleResult::usage("Secure VM data folder does not exist");
    };
    RoleResult::ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn go_default_vectors() {
        let p = LinuxVmPaths::for_instance(VmInstanceId::default());
        assert_eq!(p.desktop_dir, PathBuf::from(GO_DESKTOP_DIR));
        assert_eq!(p.status_dir, PathBuf::from(GO_STATUS_DIR));
        assert_eq!(p.wrapper, PathBuf::from(GO_WRAPPER));
        assert_eq!(p.installed_script, PathBuf::from(GO_INSTALLED_SCRIPT));
        assert_eq!(p.key, PathBuf::from(GO_DESKTOP_DIR).join("worker.key"));
    }
    #[test]
    fn second_id_disjoint() {
        let a = LinuxVmPaths::for_instance(VmInstanceId::default());
        let b = LinuxVmPaths::for_instance(VmInstanceId::new("second").unwrap());
        assert_ne!(a.desktop_dir, b.desktop_dir);
        assert_ne!(a.status_dir, b.status_dir);
        assert_ne!(a.wrapper, b.wrapper);
    }
    #[test]
    fn install_vectors() {
        assert!(
            install_command(Path::new("/tmp/x"), 1000, &"a".repeat(64), &"b".repeat(40)).is_ok()
        );
        assert!(
            install_command(
                Path::new("relative"),
                1000,
                &"a".repeat(64),
                &"b".repeat(40)
            )
            .is_err()
        );
    }

    #[test]
    fn wrapper_and_undo_vectors_are_exact() {
        let p = LinuxVmPaths::for_instance(VmInstanceId::default());
        assert_eq!(
            wrapper_command(&p, RootVerb::Start),
            Command {
                program: "pkexec".into(),
                args: vec![GO_WRAPPER.into(), "start".into()],
            }
        );
        let plan = undo_plan(&p);
        assert_eq!(plan.commands[0].args, vec![GO_WRAPPER, "remove"]);
        assert_eq!(plan.remove_paths[0], PathBuf::from(GO_DESKTOP_DIR));
    }
}
