//! macOS Secure VM bindings. The default instance preserves Go's 2.3 names
//! byte for byte. Additional instances are additive and have separate state.
#![deny(unsafe_code)]
use cashpilot_securevm_core::{InstancePaths, RoleResult, SecureVmStatus, VmInstanceId};
use serde::{Deserialize, Serialize};
use std::{net::IpAddr, path::PathBuf};

/// Commands are kept as argv vectors so tests can compare them with the Go
/// runner at `internal/macvm/engine.go:731-785` without invoking a hypervisor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Command {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

pub trait CommandRunner {
    type Error: std::fmt::Display;
    fn run(&mut self, command: Command) -> Result<Vec<u8>, Self::Error>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UndoPlan {
    pub earners: Vec<String>,
    pub kept: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MacInstallPlan {
    pub commands: Vec<Command>,
    pub files: Vec<PathBuf>,
}

/// The file picker in `app_securevm.go` accepts one local Apple IPSW. The
/// validation is kept separate from the UI so the same error is returned by
/// CLI and desktop callers.
pub fn securevm_pick_iso(path: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(path.trim());
    if !p.is_absolute() || !p.is_file() {
        return Err("the Secure VM IPSW must be an existing absolute file".into());
    }
    if p.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("ipsw"))
        != Some(true)
    {
        return Err("the Secure VM image must have an .ipsw extension".into());
    }
    Ok(p)
}

pub fn securevm_set_media(path: &str) -> Result<PathBuf, String> {
    securevm_pick_iso(path)
}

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
    pub vnc_endpoint: String,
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
                vnc_endpoint: "vnc://127.0.0.1:5900".into(),
                paths: InstancePaths::under(VmInstanceId::default(), GO_ROOT),
                plist: GO_PLIST.into(),
            };
        }
        let suffix = id.as_str();
        let mut hash = 0xcbf29ce484222325u64;
        for byte in suffix.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        let vnc_port = 6000 + hash % 1000;
        let root = PathBuf::from(GO_ROOT).join("instances").join(suffix);
        let label = format!("{GO_LABEL}.{suffix}");
        Self {
            instance_id: id.clone(),
            vm_name: format!("{GO_VM_NAME}-{suffix}"),
            label: label.clone(),
            anchor: format!("{GO_ANCHOR}-{suffix}"),
            vnc_endpoint: format!("vnc://127.0.0.1:{vnc_port}"),
            paths: InstancePaths::under(id, &root),
            plist: PathBuf::from("/Library/LaunchDaemons").join(format!("{label}.plist")),
        }
    }
    pub fn default_instance() -> Self {
        Self::for_instance(VmInstanceId::default())
    }
}

pub fn launch_daemon_plist(definition: &LaunchDaemonDefinition) -> String {
    let args = definition
        .args
        .iter()
        .map(|arg| format!("<string>{arg}</string>"))
        .collect::<Vec<_>>()
        .join("");
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>Label</key><string>{}</string><key>ProgramArguments</key><array><string>{}</string>{}</array><key>RunAtLoad</key><true/><key>KeepAlive</key><true/></dict></plist>",
        definition.label, definition.executable, args
    )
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

pub fn run_macvm_install<R: CommandRunner>(
    runner: &mut R,
    names: &MacVmNames,
    tart: &str,
    tart_home: &str,
    owner: &str,
    tools: &str,
    app_version: &str,
) -> RoleResult {
    let plan = install_plan(names, tart, tart_home, owner, tools, app_version);
    for command in &plan.commands {
        if let Err(error) = runner.run(command.clone()) {
            return RoleResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: error.to_string(),
            };
        }
    }
    let record = serde_json::json!({
        "instanceId": names.instance_id,
        "vm": names.vm_name,
        "label": names.label,
        "owner": owner,
        "appVersion": app_version,
    });
    if let Err(error) = cashpilot_securevm_core::write_json(&names.paths.install, &record) {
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

pub fn run_macvm_remove<R: CommandRunner>(
    runner: &mut R,
    names: &MacVmNames,
    tart: &str,
    tart_home: &str,
    owner: &str,
    tools: &str,
) -> RoleResult {
    for command in undo_commands(names, tart, tart_home, owner, tools) {
        if let Err(error) = runner.run(command) {
            return RoleResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: error.to_string(),
            };
        }
    }
    let report = serde_json::json!({ "instanceId": names.instance_id, "removed": true });
    let _ = std::fs::remove_file(&names.paths.install);
    RoleResult {
        exit_code: 0,
        stdout: serde_json::to_string(&report).unwrap_or_default(),
        stderr: String::new(),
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

/// The exact user-side stop command used by Go. `Start` and `Verify` write
/// request files because launchd owns the fenced start and proof.
pub fn stop_command(
    names: &MacVmNames,
    tart: impl Into<String>,
    tart_home: impl Into<String>,
) -> Command {
    Command {
        program: tart.into(),
        args: vec!["stop".into(), names.vm_name.clone()],
        env: vec![("TART_HOME".into(), tart_home.into())],
    }
}

pub fn open_screen_command(url: impl Into<String>) -> Command {
    Command {
        program: "/usr/bin/open".into(),
        args: vec![url.into()],
        env: Vec::new(),
    }
}

/// Deterministic command/file sequence corresponding to the Go install
/// worker. The caller executes these through B19a's command runner and writes
/// the returned state files only after each command succeeds.
pub fn install_plan(
    names: &MacVmNames,
    tart: &str,
    tart_home: &str,
    owner: &str,
    tools: &str,
    app_version: &str,
) -> MacInstallPlan {
    let env = vec![("TART_HOME".into(), tart_home.into())];
    let admin = vec![
        "install".into(),
        "--owner".into(),
        owner.into(),
        "--tart-home".into(),
        tart_home.into(),
        "--tools".into(),
        tools.into(),
        "--app-version".into(),
        app_version.into(),
        "--instance".into(),
        names.instance_id.to_string(),
    ];
    MacInstallPlan {
        commands: vec![
            Command {
                program: tart.into(),
                args: vec!["create".into(), "--name".into(), names.vm_name.clone()],
                env: env.clone(),
            },
            Command {
                program: tart.into(),
                args: vec!["run".into(), names.vm_name.clone()],
                env: env.clone(),
            },
            Command {
                program: "/usr/bin/osascript".into(),
                args: admin,
                env: Vec::new(),
            },
        ],
        files: vec![names.paths.install.clone(), names.paths.status.clone()],
    }
}

/// Exact elevated removal command and post-removal probes from the Go undo
/// path. Probe commands are represented in order so a fake runner can assert
/// the complete vector.
pub fn undo_commands(
    names: &MacVmNames,
    tart: &str,
    tart_home: &str,
    owner: &str,
    tools: &str,
) -> Vec<Command> {
    vec![
        Command {
            program: "/usr/bin/osascript".into(),
            args: vec![
                "remove".into(),
                "--owner".into(),
                owner.into(),
                "--tart-home".into(),
                tart_home.into(),
                "--tools".into(),
                tools.into(),
                "--instance".into(),
                names.instance_id.to_string(),
            ],
            env: Vec::new(),
        },
        Command {
            program: tart.into(),
            args: vec!["stop".into(), names.vm_name.clone()],
            env: vec![("TART_HOME".into(), tart_home.into())],
        },
        Command {
            program: "/bin/launchctl".into(),
            args: vec!["print".into(), format!("system/{}", names.label)],
            env: Vec::new(),
        },
        Command {
            program: "/bin/ps".into(),
            args: vec!["-axo".into(), "pid=,command=".into()],
            env: Vec::new(),
        },
    ]
}

/// The app-side part of `SecureVMOpenScreen`: only loopback VNC URLs are
/// accepted, matching `engine.go:731-760`.
pub fn validate_vnc_url(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.starts_with("vnc://127.0.0.1:")
        && value[value.len().saturating_sub(1)..]
            .chars()
            .all(|c| c.is_ascii_digit())
    {
        return Ok(value.to_owned());
    }
    Err("the Secure VM's screen address is invalid".into())
}

pub fn undo_plan(paths: &InstancePaths) -> Result<UndoPlan, String> {
    let mut earners = Vec::new();
    if paths.install.exists() {
        earners.push("Secure VM guest".into());
    }
    let kept = [paths.root.join("bin"), paths.root.join("state")]
        .into_iter()
        .filter(|p| p.exists())
        .map(|p| p.display().to_string())
        .collect();
    Ok(UndoPlan { earners, kept })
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
        assert_eq!(n.vnc_endpoint, "vnc://127.0.0.1:5900");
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
        assert_ne!(a.vnc_endpoint, b.vnc_endpoint);
    }

    #[test]
    fn command_vectors_match_default_go_names() {
        let n = MacVmNames::default_instance();
        let plan = install_plan(
            &n,
            "/usr/local/bin/tart",
            "/var/lib/tart",
            "alice",
            "/opt/tools",
            "2.3.0",
        );
        assert_eq!(plan.commands[0].args, vec!["create", "--name", GO_VM_NAME]);
        assert_eq!(plan.commands[1].args, vec!["run", GO_VM_NAME]);
        assert_eq!(plan.commands[2].program, "/usr/bin/osascript");
        assert_eq!(plan.commands[2].args[0], "install");
        assert_eq!(
            undo_commands(&n, "tart", "/var/lib/tart", "alice", "/opt/tools")[2].args,
            vec!["print", format!("system/{GO_LABEL}")]
        );
    }

    #[test]
    fn pick_iso_rejects_bad_extension_and_accepts_existing_ipsw() {
        let path = std::env::temp_dir().join(format!("cashpilot-{}.ipsw", std::process::id()));
        std::fs::write(&path, b"fixture").unwrap();
        assert_eq!(securevm_pick_iso(path.to_str().unwrap()).unwrap(), path);
        assert!(securevm_pick_iso("/tmp/not-an-iso.img").is_err());
        let _ = std::fs::remove_file(path);
    }
}
