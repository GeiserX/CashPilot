//! Hyper-V seam traits (`Reader`, `Guarder`, `Builder`), strict ownership matching,
//! WIM edition picking, and the cancellation-aware Windows PowerShell host driver
//! (`internal/winvm/hyperv.go`, `hyperv_ps.go`, `hyperv_build_ps.go`, `port_acl.go`).

#[cfg(not(windows))]
use crate::cli::ERR_UNSUPPORTED;
use crate::types::{
    Neighbor, check_subnet, check_win_path, is_valid_digest, is_valid_guid, is_valid_nat_id,
    is_valid_owner, is_valid_sid, normalize_mac, port_acl_digest,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use cashpilot_securevm_core::goflag::go_quote;
use cashpilot_securevm_core::{Clock, SystemClock};
use serde_json::{Value, json};
use std::time::Duration;
macro_rules! script {
    ($($part:literal),+) => { concat!(include_str!("scripts/hvPrelude.ps1"),$(include_str!(concat!("scripts/",$part,".ps1")),)+) };
}
pub(crate) use script;

/// The longest one PowerShell call may take. A role runs many of them, so
/// this bounds a stuck provider without bounding the role.
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// The same for the short reads and changes a guard pass is made of. The guard
/// must get past a stuck one soon, to take the VM off the network.
pub(crate) const GUARD_CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// How long closing one of the proof's holes, or its capture, may take.
pub(crate) const HOLE_TIMEOUT: Duration = Duration::from_secs(120);

fn short(ctx: &Ctx) -> Ctx {
    ctx.with_timeout(GUARD_CALL_TIMEOUT)
}

/// For a script that must not be killed half way, because its change would
/// then be unknown. An interrupt takes effect before it or after it.
pub(crate) fn whole(ctx: &Ctx) -> Result<Ctx, String> {
    match ctx.err() {
        Some(e) => Err(e.to_string()),
        None => Ok(ctx.without_cancel()),
    }
}

use crate::names::Names;
use crate::proof::StepResult;
use crate::types::{
    CurrentNetwork, DropSample, HostNet, LiveNat, LiveState, OwnedDisk, OwnedDvd, Plan, PortAcl,
    Prefix, Usage,
};
use cashpilot_securevm_core::Ctx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::IpAddr;

/// hyperv.go:122 `ProofCleanup`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofCleanup {
    #[serde(default)]
    pub cleared: Vec<String>,
    #[serde(default)]
    pub left: Vec<String>,
    #[serde(default)]
    pub unverified_capture: bool,
}

/// hyperv.go:130 `KnownIDs`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KnownIds {
    pub vm: String,
    pub switch: String,
    pub owner: String,
}

/// hyperv.go:159 `OwnedObject`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedObject {
    pub id: String,
    pub owner: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<String>,
}

/// hyperv.go:136 `Inventory`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Inventory {
    #[serde(default)]
    pub vms: Vec<OwnedObject>,
    #[serde(default)]
    pub switches: Vec<OwnedObject>,
    #[serde(default)]
    pub nats: Vec<LiveNat>,
    #[serde(default)]
    pub firewall: Vec<OwnedObject>,
    pub task: Option<OwnedObject>,
    pub guardian: bool,
    #[serde(default)]
    pub guardian_id: String,
    #[serde(default)]
    pub guardian_vms: Vec<String>,
    pub hyperv_admin: bool,
    pub enhanced_session: bool,
    pub gcs: Option<Vec<String>>,
    pub host_build: String,
    pub installed_ram: u64,
    pub free_ram: u64,
}

/// Result of `EnsureSwitch`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchCreated {
    #[serde(rename = "switchId")]
    pub id: String,
    #[serde(rename = "managementId")]
    pub management_adapter_id: String,
    #[serde(rename = "mac")]
    pub assigned_mac: String,
    #[serde(rename = "ifIndex")]
    pub vnic_if_index: i32,
}

/// Result of `CreateVM`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmCreated {
    pub vm_id: String,
    pub adapter_id: String,
    pub disk: OwnedDisk,
    #[serde(default)]
    pub dvds: Vec<OwnedDvd>,
}

/// hyperv.go:213 `Cred`. Password never serializes.
#[derive(Clone, Default)]
pub struct Cred {
    pub user: String,
    pub password: String,
}
impl std::fmt::Debug for Cred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cred")
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

/// wim.go `WIMImage`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WimImage {
    pub index: i32,
    pub name: String,
    pub edition_id: String,
}

/// wim.go:112 `editionIDs` and `PickImage`: accepts ONLY `Core` ("home") or
/// `Professional` ("pro"), never N or SingleLanguage editions.
pub fn is_valid_edition(edition: &str) -> bool {
    matches!(edition, "home" | "pro")
}

pub fn pick_image(images: &[WimImage], edition: &str) -> Result<i32, String> {
    let want = match edition {
        "home" => "Core",
        "pro" => "Professional",
        _ => {
            return Err(format!(
                "edition {edition:?} is neither \"home\" nor \"pro\""
            ));
        }
    };
    for img in images {
        if img.edition_id.eq_ignore_ascii_case(want) && img.index >= 1 {
            return Ok(img.index);
        }
    }
    let label = if edition == "home" { "Home" } else { "Pro" };
    Err(format!("this ISO has no Windows 11 {label} edition"))
}

/// build.go:515 `ownedBy`: requires BOTH a non-empty recorded ID AND a matching
/// non-empty owner token. An empty ID is NEVER a wildcard.
pub fn owned_by(obj: &OwnedObject, known_id: &str, owner: &str) -> bool {
    !known_id.is_empty()
        && !owner.is_empty()
        && obj.owner == owner
        && obj.id.eq_ignore_ascii_case(known_id)
}

/// build.go:501 `adopt`: returns the ID ONLY when exactly one live object matches
/// `owned_by(o, known_id, owner)`.
pub fn adopt(objs: &[OwnedObject], known_id: &str, owner: &str) -> String {
    let mut found = String::new();
    for o in objs {
        if !owned_by(o, known_id, owner) {
            continue;
        }
        if !found.is_empty() {
            return String::new();
        }
        found = o.id.clone();
    }
    found
}

pub fn matches_recorded_nat(live: &LiveNat, recorded: &LiveNat) -> bool {
    is_valid_nat_id(&recorded.id)
        && live.id == recorded.id
        && live.name.eq_ignore_ascii_case(&recorded.name)
        && live.prefix.masked() == recorded.prefix
}

/// hyperv_build_ps.go:345 `blockFirewallID`: `<FirewallGroup>-block-in-<owner>`.
pub fn block_firewall_id(n: &Names, owner: &str) -> String {
    format!("{}-block-in-{owner}", n.firewall_group)
}

/// echo.go: `DefaultEcho` — queries public IPv4 echo services with cancellation.
pub fn default_echo(ctx: &Ctx) -> Vec<IpAddr> {
    echo_through(&WinHost::new(""), ctx)
}
fn echo_through(h: &WinHost, ctx: &Ctx) -> Vec<IpAddr> {
    if ctx.err().is_some() {
        return Vec::new();
    }
    let mut ips: Vec<IpAddr> = h
        .call::<Vec<String>>(&short(ctx), script!("Echo"), json!({}))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| s.parse().ok())
        .filter(public_ip)
        .collect();
    ips.sort();
    ips.dedup();
    ips
}

pub(crate) fn public_ip(ip: &IpAddr) -> bool {
    ip.is_ipv4() && !crate::types::static_deny().iter().any(|p| p.contains(*ip))
}

/// hyperv.go:24 `Reader` — strictly read-only host inspection.
pub trait Reader {
    fn read_live(
        &self,
        ctx: &Ctx,
        n: &Names,
        vm_id: &str,
        switch_id: &str,
    ) -> Result<LiveState, String>;
    fn read_host_net(&self, ctx: &Ctx, samples: &[IpAddr]) -> Result<HostNet, String>;
    fn read_network(&self, ctx: &Ctx) -> Result<CurrentNetwork, String>;
    fn drop_counters(&self, ctx: &Ctx, vm_id: &str, adapter_id: &str)
    -> Result<DropSample, String>;
    fn usage(&self, ctx: &Ctx, vm_id: &str) -> Result<Usage, String>;
    fn inventory(
        &self,
        ctx: &Ctx,
        n: &Names,
        known: &KnownIds,
        user_sid: &str,
    ) -> Result<Inventory, String>;
}

/// hyperv.go:46 `Guarder` — what `--vm-guard` needs.
pub trait Guarder: Reader {
    fn disconnect(
        &self,
        ctx: &Ctx,
        vm_id: &str,
        owner: &str,
        adapter_id: &str,
    ) -> Result<(), String>;
    fn connect(
        &self,
        ctx: &Ctx,
        vm_id: &str,
        switch_id: &str,
        owner: &str,
        adapter_id: &str,
    ) -> Result<(), String>;
    fn start(&self, ctx: &Ctx, vm_id: &str, owner: &str) -> Result<(), String>;
    fn add_port_acls(
        &self,
        ctx: &Ctx,
        p: &Plan,
        action: &str,
        prefixes: &[Prefix],
    ) -> Result<Vec<PortAcl>, String>;
    fn remove_port_acls(&self, ctx: &Ctx, p: &Plan, rows: &[PortAcl]) -> Result<(), String>;
}

/// hyperv.go:65 `Builder` — what `--vm-setup` and `--vm-remove` need.
pub trait Builder: Guarder {
    #[allow(clippy::too_many_arguments)]
    fn ensure_switch(
        &self,
        ctx: &Ctx,
        n: &Names,
        sub: Prefix,
        owner: &str,
        vnic_mac: &str,
        switch_id: &str,
        management_id: &str,
    ) -> Result<SwitchCreated, String>;
    fn ensure_nat(
        &self,
        ctx: &Ctx,
        n: &Names,
        sub: Prefix,
        owner: &str,
        known_id: &str,
    ) -> Result<String, String>;
    fn create_vm(
        &self,
        ctx: &Ctx,
        p: &Plan,
        iso: &str,
        answer_iso: &str,
    ) -> Result<VmCreated, String>;
    fn set_integration(
        &self,
        ctx: &Ctx,
        vm_id: &str,
        owner: &str,
        want: &BTreeMap<String, bool>,
    ) -> Result<(), String>;
    fn set_bindings(
        &self,
        ctx: &Ctx,
        p: &Plan,
        vnic_if_index: i32,
    ) -> Result<BTreeMap<String, bool>, String>;
    fn ensure_firewall(&self, ctx: &Ctx, p: &Plan, vnic_if_index: i32) -> Result<String, String>;
    #[allow(clippy::too_many_arguments)]
    fn set_host_neighbor(
        &self,
        ctx: &Ctx,
        vnic_if_index: i32,
        switch_id: &str,
        owner: &str,
        management_id: &str,
        ip: IpAddr,
        mac: &str,
    ) -> Result<(), String>;
    fn ensure_guardian(&self, ctx: &Ctx, owner: &str) -> Result<String, String>;
    fn add_hyperv_admin(&self, ctx: &Ctx, sid: &str) -> Result<bool, String>;
    fn write_answer_iso(&self, ctx: &Ctx, path: &str, xml: &[u8]) -> Result<(), String>;
    fn boot_keys(&self, ctx: &Ctx, vm_id: &str, owner: &str) -> Result<(), String>;
    fn eject_dvds(
        &self,
        ctx: &Ctx,
        vm_id: &str,
        owner: &str,
        dvds: &[OwnedDvd],
    ) -> Result<(), String>;
    fn register_guard_task(
        &self,
        ctx: &Ctx,
        n: &Names,
        exe: &str,
        owner: &str,
    ) -> Result<(), String>;
    fn start_guard_task(&self, ctx: &Ctx, n: &Names, owner: &str) -> Result<(), String>;
    fn guest(
        &self,
        ctx: &Ctx,
        p: &Plan,
        password: &str,
        script: GuestScript,
        arg: Value,
    ) -> Result<Value, String>;
    fn echo(&self) -> crate::guard::EchoFn {
        Box::new(default_echo)
    }
    fn run_proof(
        &self,
        ctx: &Ctx,
        p: &mut Plan,
        password: &str,
        h: &HostNet,
        own: &[IpAddr],
        steps: &mut Vec<StepResult>,
    ) -> Result<(), String>;

    // Removal side
    fn unregister_guard_task(&self, ctx: &Ctx, n: &Names, owner: &str) -> Result<(), String>;
    fn remove_vm(&self, ctx: &Ctx, vm_id: &str, p: &Plan) -> Result<Vec<String>, String>;
    fn remove_switch(&self, ctx: &Ctx, p: &Plan) -> Result<String, String>;
    fn remove_nat(&self, ctx: &Ctx, n: &Names, sub: Prefix, id: &str) -> Result<String, String>;
    fn remove_firewall(&self, ctx: &Ctx, p: &Plan) -> Result<String, String>;
    fn remove_guardian(&self, ctx: &Ctx, id: &str) -> Result<(), String>;
    fn clear_proof(&self, ctx: &Ctx, n: &Names, owner: &str) -> Result<ProofCleanup, String>;
}

/// Platform Hyper-V host driver. Off Windows every method returns `ERR_UNSUPPORTED`
/// (matching Go `hyperv_other.go`). On Windows it invokes fixed PowerShell scripts
/// with base64 JSON input, 1 MiB output cap, and cancellation-aware child polling.
#[derive(Clone, Debug, Default)]
pub struct WinHost {
    pub dir: String,
    #[cfg(test)]
    pub(crate) fake: Option<FakeShell>,
}

#[cfg(test)]
type FakeRun =
    dyn Fn(&Ctx, &str, &Value, Option<GuestScript>) -> Result<Value, String> + Send + Sync;
/// Answers a script in place of PowerShell, so tests run the real driver.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct FakeShell(pub std::sync::Arc<FakeRun>);
#[cfg(test)]
impl std::fmt::Debug for FakeShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FakeShell")
    }
}

#[derive(Clone, Copy)]
pub enum GuestScript {
    Ping,
    FirstSession,
    Tcp,
    Dns,
    Neighbor,
    HvSock,
    Egress,
}

#[cfg(windows)]
impl GuestScript {
    fn source(self) -> &'static str {
        match self {
            Self::Ping => include_str!("scripts/GuestPing.ps1"),
            Self::FirstSession => include_str!("scripts/FirstSession.ps1"),
            Self::Tcp => include_str!("scripts/GuestTCP.ps1"),
            Self::Dns => include_str!("scripts/GuestDNS.ps1"),
            Self::Neighbor => include_str!("scripts/GuestNeighbor.ps1"),
            Self::HvSock => include_str!("scripts/GuestHVSock.ps1"),
            Self::Egress => include_str!("scripts/GuestEgress.ps1"),
        }
    }
}

#[cfg(windows)]
struct Staged {
    _root: std::fs::File,
    rel: String,
    _lease: std::fs::File,
}
#[cfg(windows)]
impl Staged {
    fn new(dir: &std::path::Path, body: &str) -> Result<Self, String> {
        use sha2::{Digest, Sha256};
        use windows_sys::Win32::{Foundation::GENERIC_READ, Storage::FileSystem::*};
        // Access to the list makes this handle deny a rename of the folder.
        let root = crate::artifacts::win::open(dir, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
            .map_err(|e| e.to_string())?;
        crate::artifacts::check_created_directory(dir)?;
        // The script is fixed. The caller's arguments only travel in the environment.
        let bytes = format!("\u{feff}{body}").into_bytes();
        let rel = format!("cashpilot-{:x}.ps1", Sha256::digest(&bytes));
        let path = dir.join(&rel);
        static STAGE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = STAGE.lock().map_err(|_| "staging lock poisoned")?;
        if !path.try_exists().map_err(|e| e.to_string())? {
            crate::artifacts::write_journaled_atomic(dir, &rel, &bytes, 0o600)?;
        }
        // The held file is the one that is checked, and nobody can change it.
        let lease = crate::artifacts::win::open_shared(&path, GENERIC_READ, FILE_SHARE_READ)
            .and_then(|f| crate::artifacts::win::trusted(&f, false).map(|_| f))
            .map_err(|e| e.to_string())?;
        let id = crate::artifacts::handle_id(&lease).map_err(|e| e.to_string())?;
        crate::artifacts::check_journaled_id(dir, &path, &id)?;
        if crate::types::read_open(&lease, bytes.len()).map_err(|e| e.to_string())? != bytes {
            return Err("staged script changed".into());
        }
        Ok(Self {
            _root: root,
            rel,
            _lease: lease,
        })
    }
}

#[cfg(any(windows, test))]
type Output = std::thread::JoinHandle<std::io::Result<Vec<u8>>>;
/// How long a script's processes and output may take to end once told to.
#[cfg(any(windows, test))]
const END_TIMEOUT: Duration = Duration::from_secs(5);

/// A script and every process it started. None of them outlives this value.
#[cfg(any(windows, test))]
struct Tree {
    child: std::process::Child,
    #[cfg(windows)]
    job: crate::artifacts::win::Job,
}
#[cfg(any(windows, test))]
impl Tree {
    fn spawn(command: &mut std::process::Command) -> Result<Self, String> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
            command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
            let mut child = command.spawn().map_err(|e| e.to_string())?;
            match crate::artifacts::win::Job::hold(&child) {
                Ok(job) => Ok(Self { child, job }),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    Err(format!("PowerShell could not be contained: {e}"))
                }
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let child = command.process_group(0).spawn();
            Ok(Self {
                child: child.map_err(|e| e.to_string())?,
            })
        }
    }
    fn end(&mut self) {
        #[cfg(windows)]
        self.job.end();
        #[cfg(unix)]
        let _ = std::process::Command::new("/bin/kill")
            .args(["-KILL", &format!("-{}", self.child.id())])
            .stderr(std::process::Stdio::null())
            .status();
        let _ = self.child.kill();
    }
}
#[cfg(any(windows, test))]
impl Drop for Tree {
    fn drop(&mut self) {
        self.end();
    }
}

/// Runs one PowerShell process. When the input holds a secret, an error names
/// only the exit code, because it ends up in a log that every user can read.
#[cfg(any(windows, test))]
fn execute(ctx: &Ctx, mut command: std::process::Command, secret: bool) -> Result<Vec<u8>, String> {
    use std::io::Read;
    use std::process::Stdio;
    const LIMIT: usize = 1 << 20;
    const RAW_LIMIT: usize = LIMIT.div_ceil(3) * 4 + 64;
    if let Some(e) = ctx.err() {
        return Err(e.to_string());
    }
    fn drain(mut input: impl Read + Send + 'static, max: usize) -> Output {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            input
                .by_ref()
                .take((max + 1) as u64)
                .read_to_end(&mut b)
                .and_then(|_| std::io::copy(&mut input, &mut std::io::sink()))?;
            Ok(b)
        })
    }
    let mut tree = Tree::spawn(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?;
    let stdout = drain(tree.child.stdout.take().unwrap(), RAW_LIMIT);
    let stderr = drain(tree.child.stderr.take().unwrap(), 4096);
    let read = || stdout.is_finished() && stderr.is_finished();
    // A process the script left behind can hold the output open after it exits.
    let ended = loop {
        let exited = match tree.child.try_wait() {
            Ok(Some(s)) if read() => break Ok(s),
            Ok(s) => s.is_some(),
            Err(e) => break Err(e.to_string()),
        };
        match ctx.err() {
            Some(e) if exited => break Err(format!("PowerShell output stayed open: {e}")),
            Some(e) => break Err(e.to_string()),
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    };
    let status = match ended {
        Ok(s) => s,
        Err(e) => {
            tree.end();
            let limit = std::time::Instant::now() + END_TIMEOUT;
            while !(read() && matches!(tree.child.try_wait(), Ok(Some(_)))) {
                if std::time::Instant::now() >= limit {
                    return Err(format!("{e}, and PowerShell could not be ended"));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            return Err(e);
        }
    };
    let bytes = |r: Output| {
        r.join()
            .map_err(|_| "output reader".to_owned())?
            .map_err(|e| e.to_string())
    };
    let (out, err) = (bytes(stdout)?, bytes(stderr)?);
    if !status.success() && secret {
        return Err(format!("PowerShell {status}"));
    }
    if !status.success() {
        return Err(format!(
            "PowerShell {status}: {}",
            String::from_utf8_lossy(&err).trim()
        ));
    }
    if out.len() > RAW_LIMIT {
        return Err("PowerShell output over 1 MiB".into());
    }
    let doc = STANDARD
        .decode(String::from_utf8_lossy(&out).trim())
        .map_err(|e| e.to_string())?;
    if doc.len() > LIMIT {
        return Err("PowerShell document over 1 MiB".into());
    }
    Ok(doc)
}

/// The guest's password and the answer file travel under these two names.
#[cfg(any(windows, test))]
fn has_secret(arg: &Value) -> bool {
    ["password", "xml"].iter().any(|k| arg.get(k).is_some())
}

impl WinHost {
    pub fn new(dir: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            #[cfg(test)]
            fake: None,
        }
    }

    pub(crate) fn call<T: serde::de::DeserializeOwned>(
        &self,
        ctx: &Ctx,
        script: &'static str,
        arg: Value,
    ) -> Result<T, String> {
        self.invoke(ctx, script, arg, None)
    }
    pub(crate) fn invoke<T: serde::de::DeserializeOwned>(
        &self,
        ctx: &Ctx,
        script: &'static str,
        arg: Value,
        guest: Option<GuestScript>,
    ) -> Result<T, String> {
        let ctx = &ctx.with_timeout(CALL_TIMEOUT);
        #[cfg(test)]
        if let Some(f) = &self.fake {
            let doc = f.0(ctx, script, &arg, guest)?;
            return serde_json::from_value(doc).map_err(|e| e.to_string());
        }
        self.powershell(ctx, script, arg, guest)
    }
    #[cfg(not(windows))]
    fn powershell<T>(
        &self,
        _: &Ctx,
        _: &'static str,
        _: Value,
        _: Option<GuestScript>,
    ) -> Result<T, String> {
        Err(ERR_UNSUPPORTED.into())
    }
    #[cfg(windows)]
    fn powershell<T: serde::de::DeserializeOwned>(
        &self,
        ctx: &Ctx,
        script: &'static str,
        arg: Value,
        guest: Option<GuestScript>,
    ) -> Result<T, String> {
        use std::{path::Path, process::Command};
        let secret = has_secret(&arg);
        let root = crate::elevate::powershell_dir()?;
        let input = arg.to_string();
        if input.len() > 64 << 10 {
            return Err("PowerShell input over 64 KiB".into());
        }
        let mut cmd = Command::new(root.join("powershell.exe"));
        cmd.args(["-NoProfile", "-NonInteractive"])
            .env(
                "PSModulePath",
                format!(
                    r"C:\Program Files\WindowsPowerShell\Modules;{}\Modules",
                    root.display()
                ),
            )
            .env("CPD_HV_ARG", STANDARD.encode(input));
        let dir = Path::new(&self.dir);
        let mut staged = Vec::new();
        let result = (|| {
            if self.dir.is_empty() {
                // Inspection and echo never write to the inspected directory.
                cmd.args(["-Command", script]);
            } else {
                let host = Staged::new(dir, script)?;
                cmd.args(["-ExecutionPolicy", "Bypass", "-File"])
                    .arg(dir.join(&host.rel));
                staged.push(host);
                if let Some(g) = guest {
                    let file = Staged::new(dir, g.source())?;
                    cmd.env("CPD_HV_GUEST_FILE", dir.join(&file.rel));
                    staged.push(file);
                }
            }
            serde_json::from_slice(&execute(ctx, cmd, secret)?).map_err(|e| e.to_string())
        })();
        drop(staged);
        result
    }
    pub(crate) fn ok(&self, ctx: &Ctx, script: &'static str, arg: Value) -> Result<(), String> {
        let doc: Value = self.call(ctx, script, arg)?;
        if doc["ok"] != true {
            return Err("PowerShell did not confirm success".into());
        }
        Ok(())
    }
}

fn field<T: serde::de::DeserializeOwned>(v: &Value, key: &str) -> Result<T, String> {
    serde_json::from_value(v[key].clone()).map_err(|e| format!("{key}: {e}"))
}

fn live_state(mut v: Value) -> Result<LiveState, String> {
    if !field::<bool>(&v, "vmExists")? {
        return Ok(LiveState::default());
    }
    let adapters = v["adapters"].as_array().ok_or("unread adapters")?;
    let on = |key: &str, val: &str| {
        !adapters.is_empty()
            && adapters
                .iter()
                .all(|a| a[key].as_str().is_some_and(|s| s.eq_ignore_ascii_case(val)))
    };
    let (dhcp, router, spoof) = (
        on("dhcpGuard", "On"),
        on("routerGuard", "On"),
        !on("macSpoofing", "Off"),
    );
    if let Some(a) = adapters.first()
        && a["dynamicMac"] == false
    {
        v["staticMac"] = a["mac"].clone();
    }
    v["dhcpGuard"] = json!(dhcp);
    v["routerGuard"] = json!(router);
    v["macSpoofing"] = json!(spoof);
    for acl in v["acls"].as_array_mut().ok_or("unread ACLs")? {
        if !acl["local"].as_str().unwrap_or_default().trim().is_empty() {
            return Err("ACL has a local match".into());
        }
        if let Some(ip) = acl["remote"]
            .as_str()
            .and_then(|s| s.trim().parse::<IpAddr>().ok())
        {
            acl["remote"] = json!(Prefix::new(ip, if ip.is_ipv4() { 32 } else { 128 }));
        }
    }
    for key in [
        "extAcls",
        "procCount",
        "procMax",
        "procWeight",
        "dvds",
        "disks",
        "switchPorts",
    ] {
        if v[key].is_null() {
            v[key] = json!(-1)
        }
    }
    for key in [
        "exposeVirt",
        "dynamicMemory",
        "managementDhcp",
        "enhancedSession",
    ] {
        if v[key].is_null() {
            v[key] = json!(true)
        }
    }
    if v["passthrough"].is_null() {
        v["passthrough"] = json!(["unread"])
    }
    let mut neighbors: Vec<_> = v["neighbors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| serde_json::from_value::<Neighbor>(n.clone()).ok())
        .filter(|n| normalize_mac(&n.mac).is_ok())
        .collect();
    neighbors.sort_by_key(|n| n.ip);
    if neighbors.len() > 1 {
        neighbors[0].state = format!("{}, and {} more", neighbors[0].state, neighbors.len() - 1)
    }
    let mut l: LiveState = serde_json::from_value(v).map_err(|e| e.to_string())?;
    l.host_neighbor = neighbors.into_iter().next();
    l.integration = l
        .integration
        .into_iter()
        .map(|(k, v)| (k.trim_matches(['{', '}']).to_ascii_uppercase(), v))
        .collect();
    Ok(l)
}

fn network(v: Value) -> CurrentNetwork {
    let cost = v["cost"].as_str().unwrap_or_default().to_lowercase();
    let metered = v["roaming"] == true
        || v["overDataLimit"] == true
        || matches!(cost.as_str(), "fixed" | "variable");
    let mut id = crate::types::NetworkId {
        gateway_mac: v["gatewayMac"].as_str().unwrap_or_default().into(),
        profile_id: v["profileId"].as_str().unwrap_or_default().into(),
    };
    if !metered && cost != "unrestricted" {
        id = crate::types::NetworkId::default()
    }
    CurrentNetwork { id, metered }
}
fn drops(v: &Value, vm: &str, adapter: &str) -> Option<DropSample> {
    let name = v["vmName"].as_str()?;
    if name.is_empty() {
        return None;
    }
    let start = format!("{name}_").to_lowercase();
    let end = format!("_{vm}--{adapter}").to_lowercase();
    let mut found = v["instances"].as_array()?.iter().filter(|i| {
        let s = i["name"].as_str().unwrap_or_default().to_lowercase();
        s.starts_with(&start) && s.ends_with(&end) && s.len() > start.len() + end.len()
    });
    let row = found.next()?;
    if found.next().is_some() {
        return None;
    }
    Some(DropSample {
        out: row["out"].as_u64()?,
        in_drops: row["in"].as_u64()?,
        source: v["source"].as_str().unwrap_or("wmi").into(),
    })
}
/// The scripts change the host as administrator, so the driver checks every
/// value again before it starts one.
fn check(what: &str, value: &str, ok: bool) -> Result<(), String> {
    if ok {
        return Ok(());
    }
    Err(format!("{what} {} is not valid", go_quote(value)))
}
fn check_guid(what: &str, id: &str) -> Result<(), String> {
    check(what, id, is_valid_guid(id))
}
fn check_owner(owner: &str) -> Result<(), String> {
    check("owner", owner, is_valid_owner(owner))
}
fn check_index(i: i32) -> Result<(), String> {
    check(
        "interface index",
        &i.to_string(),
        (1..=1 << 24).contains(&i),
    )
}
fn check_vm(vm: &str, owner: &str) -> Result<(), String> {
    check_guid("VM ID", vm)?;
    check_owner(owner)
}
fn check_adapter(vm: &str, owner: &str, adapter: &str) -> Result<(), String> {
    check_vm(vm, owner)?;
    check_guid("VM adapter ID", adapter)
}
fn check_switch(sw: &str, owner: &str, i: i32) -> Result<(), String> {
    check_guid("switch ID", sw)?;
    check_owner(owner)?;
    check_index(i)
}

fn task(n: &Names, owner: &str) -> Result<Value, String> {
    n.validate()?;
    let pos = n.guard_task.rfind('\\').ok_or("invalid guard task")? + 1;
    Ok(json!({
        "taskPath": &n.guard_task[..pos],
        "taskName": &n.guard_task[pos..],
        "owner": owner
    }))
}
impl Reader for WinHost {
    fn read_live(
        &self,
        ctx: &Ctx,
        n: &Names,
        vm_id: &str,
        switch_id: &str,
    ) -> Result<LiveState, String> {
        n.validate()?;
        check_guid("VM ID", vm_id)?;
        check_guid("switch ID", switch_id)?;
        live_state(self.call(
            &short(ctx),
            script!(
                "portACLPrelude",
                "firewallIdentityPS",
                "netTransPS",
                "ReadLive"
            ),
            json!({"vm":vm_id,"switchId":switch_id,"group":n.firewall_group}),
        )?)
    }
    fn read_host_net(&self, ctx: &Ctx, samples: &[IpAddr]) -> Result<HostNet, String> {
        for ip in samples {
            let plain = !ip.is_unspecified() && !ip.is_multicast() && !ip.is_loopback();
            check("egress sample", &ip.to_string(), ip.is_ipv4() && plain)?;
        }
        let v: Value = self.call(
            &short(ctx),
            script!("ReadHostNet"),
            json!({"samples":samples}),
        )?;
        let phys: Vec<i32> = field(&v, "physical")?;
        let mut h: HostNet = serde_json::from_value(v).map_err(|e| e.to_string())?;
        for i in &mut h.interfaces {
            i.hardware_interface &= phys.contains(&i.if_index)
        }
        Ok(h)
    }
    fn read_network(&self, ctx: &Ctx) -> Result<CurrentNetwork, String> {
        self.call(&short(ctx), script!("ReadNetwork"), json!({}))
            .map(network)
    }
    fn drop_counters(&self, ctx: &Ctx, vm: &str, adapter: &str) -> Result<DropSample, String> {
        if !is_valid_guid(vm) || !is_valid_guid(adapter) {
            return Err("invalid counter IDs".into());
        }
        let arg = json!({"vm":vm,"adapter":adapter});
        for attempt in 0..3 {
            if attempt == 1 {
                SystemClock
                    .sleep(ctx, Duration::from_secs(2))
                    .map_err(|e| e.to_string())?
            }
            let script = if attempt == 2 {
                script!("Pdh")
            } else {
                script!("DropCounters")
            };
            if let Ok(v) = self.call(&short(ctx), script, arg.clone())
                && let Some(sample) = drops(&v, vm, adapter)
            {
                return Ok(sample);
            }
        }
        Err("no drop counter answered for this adapter".into())
    }
    fn usage(&self, ctx: &Ctx, vm: &str) -> Result<Usage, String> {
        check_guid("VM ID", vm)?;
        self.call(&short(ctx), script!("Usage"), json!({"vm":vm}))
    }
    fn inventory(
        &self,
        ctx: &Ctx,
        n: &Names,
        k: &KnownIds,
        sid: &str,
    ) -> Result<Inventory, String> {
        for (what, id) in [("VM ID", &k.vm), ("switch ID", &k.switch)] {
            check(what, id, id.is_empty() || is_valid_guid(id))?;
        }
        check(
            "owner",
            &k.owner,
            k.owner.is_empty() || is_valid_owner(&k.owner),
        )?;
        check("account", sid, sid.is_empty() || is_valid_sid(sid))?;
        let mut arg = task(n, &k.owner)?;
        arg["vm"] = json!(n.vm);
        arg["switch"] = json!(n.switch);
        arg["vmId"] = json!(k.vm);
        arg["switchId"] = json!(k.switch);
        arg["sid"] = json!(sid);
        arg["group"] = json!(n.firewall_group);
        self.call(&short(ctx), script!("buildPrelude", "Inventory"), arg)
    }
}

fn confirm_rows(owner: &str, action: u8, ps: &[Prefix], rows: &[PortAcl]) -> Result<(), String> {
    if rows.len() != 2 * ps.len()
        || ps.iter().any(|&q| {
            rows.iter()
                .filter(|r| {
                    r.valid()
                        && r.name.starts_with(owner)
                        && r.action == action
                        && r.prefix() == Some(q)
                })
                .fold(0, |d, r| d | r.direction)
                != 3
        })
    {
        return Err("Hyper-V did not confirm both recorded ACL directions".into());
    }
    Ok(())
}
impl Guarder for WinHost {
    fn disconnect(&self, ctx: &Ctx, vm: &str, owner: &str, adapter: &str) -> Result<(), String> {
        check_adapter(vm, owner, adapter)?;
        let v: Value = self.call(
            &short(ctx),
            script!("Disconnect"),
            json!({"vm":vm,"owner":owner,"adapter":adapter}),
        )?;
        if v["connected"] != 0 {
            return Err("adapters are still connected".into());
        }
        Ok(())
    }
    fn connect(
        &self,
        ctx: &Ctx,
        vm: &str,
        sw: &str,
        owner: &str,
        adapter: &str,
    ) -> Result<(), String> {
        check_adapter(vm, owner, adapter)?;
        check_guid("switch ID", sw)?;
        let v: Value = self.call(
            &short(ctx),
            script!("Connect"),
            json!({"vm":vm,"owner":owner,"adapter":adapter,"switchId":sw}),
        )?;
        if !field::<String>(&v, "switchId")?.eq_ignore_ascii_case(sw) {
            return Err("wrong switch".into());
        }
        Ok(())
    }
    fn start(&self, ctx: &Ctx, vm: &str, owner: &str) -> Result<(), String> {
        check_vm(vm, owner)?;
        let v: Value = self.call(
            &short(ctx),
            script!("Start"),
            json!({"vm":vm,"owner":owner}),
        )?;
        if v["state"] != "Running" {
            return Err("VM did not start".into());
        }
        Ok(())
    }
    fn add_port_acls(
        &self,
        ctx: &Ctx,
        p: &Plan,
        action: &str,
        ps: &[Prefix],
    ) -> Result<Vec<PortAcl>, String> {
        let code = match action {
            "Deny" if ps.len() <= 4096 => 2,
            "Allow" if ps.len() == 1 && ps[0].is_single_ip() => 1,
            _ => return Err("invalid ACL request".into()),
        };
        check_adapter(&p.vm_id, &p.owner, &p.adapter_id)?;
        for (i, q) in ps.iter().enumerate() {
            // A rule over all of IPv6 is the one IPv6 Deny there is.
            let known = q.is_v4() || (q.bits() == 0 && q.addr().is_unspecified());
            let ok = code == 1 || (known && q.masked() == *q);
            check("prefix", &q.to_string(), ok && !ps[..i].contains(q))?;
        }
        let mut rows = Vec::new();
        for batch in ps.chunks(32) {
            let doc = self.call(
                &short(ctx),
                script!("portACLPrelude", "directory", "files", "AddPortACLs"),
                json!({
                    "vm": p.vm_id,
                    "adapter": p.adapter_id,
                    "owner": p.owner,
                    "action": code,
                    "remotes": batch,
                    "journal": self.dir
                }),
            )?;
            let part: Vec<PortAcl> = field(&doc, "rows")?;
            confirm_rows(&p.owner, code, batch, &part)?;
            rows.extend(part);
        }
        Ok(rows)
    }
    fn remove_port_acls(&self, ctx: &Ctx, p: &Plan, rows: &[PortAcl]) -> Result<(), String> {
        check_adapter(&p.vm_id, &p.owner, &p.adapter_id)?;
        if rows
            .iter()
            .any(|a| !a.valid() || !a.name.starts_with(&p.owner))
        {
            return Err("unverified ACL".into());
        }
        for batch in rows.chunks(32) {
            self.ok(
                &short(ctx),
                script!("portACLPrelude", "RemovePortACLs"),
                json!({
                    "vm": p.vm_id,
                    "adapter": p.adapter_id,
                    "owner": p.owner,
                    "rows": batch
                }),
            )?;
        }
        Ok(())
    }
}

pub(crate) fn dash(mac: &str) -> String {
    mac.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| String::from_utf8_lossy(c))
        .collect::<Vec<_>>()
        .join("-")
}
pub(crate) fn management(p: &Plan, idx: i32) -> Value {
    json!({
        "switchId": p.switch_id,
        "managementId": p.management_adapter_id,
        "owner": p.owner,
        "ifIndex": idx
    })
}
pub(crate) fn firewall(p: &Plan, idx: i32) -> Value {
    let mut arg = management(p, idx);
    arg["group"] = json!(p.names.firewall_group);
    arg["id"] = json!(block_firewall_id(&p.names, &p.owner));
    arg["identity"] = json!(p.firewall_identity);
    arg
}
impl Builder for WinHost {
    fn ensure_switch(
        &self,
        ctx: &Ctx,
        n: &Names,
        sub: Prefix,
        owner: &str,
        mac: &str,
        sw: &str,
        mgmt: &str,
    ) -> Result<SwitchCreated, String> {
        n.validate()?;
        check_subnet(sub)?;
        check_owner(owner)?;
        if !sw.is_empty() {
            check_guid("switch ID", sw)?;
            normalize_mac(mac)?;
        }
        let result: SwitchCreated = self.call(
            ctx,
            script!("buildPrelude", "directory", "files", "EnsureSwitch"),
            json!({
                "switch":n.switch,"switchId":sw,"managementId":mgmt,"owner":owner,"mac":mac,"journal":self.dir,
                "gateway":crate::types::next_ipv4(sub.addr()),"prefixLen":sub.bits()
            }),
        )?;
        if !is_valid_guid(&result.id)
            || !is_valid_nat_id(&result.management_adapter_id)
            || result.vnic_if_index <= 0
            || (!sw.is_empty()
                && (!sw.eq_ignore_ascii_case(&result.id)
                    || !mgmt.eq_ignore_ascii_case(&result.management_adapter_id)
                    || mac != result.assigned_mac))
        {
            return Err("switch or management adapter identity changed".into());
        }
        Ok(result)
    }
    fn ensure_nat(
        &self,
        ctx: &Ctx,
        n: &Names,
        sub: Prefix,
        owner: &str,
        id: &str,
    ) -> Result<String, String> {
        n.validate()?;
        check_subnet(sub)?;
        check_owner(owner)?;
        let v = self.call(
            ctx,
            script!(
                "buildPrelude",
                "natOwnershipPrelude",
                "directory",
                "files",
                "EnsureNAT"
            ),
            json!({"nat":n.nat,"prefix":sub,"id":id,"owner":owner,"journal":self.dir}),
        )?;
        let actual: String = field(&v, "id")?;
        if !is_valid_nat_id(&actual) {
            return Err("invalid NAT identity".into());
        }
        Ok(actual)
    }
    fn create_vm(&self, ctx: &Ctx, p: &Plan, iso: &str, answer: &str) -> Result<VmCreated, String> {
        p.names.validate()?;
        check_owner(&p.owner)?;
        check_win_path("ISO", iso)?;
        check_win_path("answer ISO", answer)?;
        normalize_mac(&p.guest_mac)?;
        let arg = json!({
            "vm": p.names.vm, "owner": p.owner, "dataDir": p.names.data_dir,
            "memory": p.memory_bytes, "diskBytes": 128 * crate::types::GIB,
            "procCount": p.proc_count, "procMax": p.proc_max, "procWeight": p.proc_weight,
            "mac": p.guest_mac, "iso": iso, "answer": answer
        });
        let v: VmCreated = self.call(
            ctx,
            script!(
                "buildPrelude",
                "diskIdentityPrelude",
                "directory",
                "files",
                "CreateVM"
            ),
            arg,
        )?;
        v.disk.validate()?;
        if v.disk.folder_id.is_empty()
            || v.dvds.len() != 2
            || !is_valid_guid(&v.vm_id)
            || !is_valid_guid(&v.adapter_id)
        {
            return Err("unverified VM media or identity".into());
        }
        Ok(v)
    }
    fn set_integration(
        &self,
        ctx: &Ctx,
        vm: &str,
        owner: &str,
        want: &BTreeMap<String, bool>,
    ) -> Result<(), String> {
        check_vm(vm, owner)?;
        for id in want.keys() {
            check_guid("integration service", id)?;
        }
        self.ok(
            ctx,
            script!("buildPrelude", "SetIntegration"),
            json!({"vm":vm,"owner":owner,"want":want}),
        )
    }
    fn set_bindings(
        &self,
        ctx: &Ctx,
        p: &Plan,
        idx: i32,
    ) -> Result<BTreeMap<String, bool>, String> {
        check_switch(&p.switch_id, &p.owner, idx)?;
        let known = crate::types::bindings_off();
        for c in &p.bindings_off {
            check("network component", c, known.contains(c))?;
        }
        let mut arg = management(p, idx);
        arg["off"] = json!(p.bindings_off);
        arg["expected"] = json!(p.management_bindings);
        let b: BTreeMap<String, bool> = field(
            &self.call(ctx, script!("buildPrelude", "SetBindings"), arg)?,
            "bindings",
        )?;
        if b.is_empty() {
            return Err("no management bindings".into());
        }
        Ok(b)
    }
    fn ensure_firewall(&self, ctx: &Ctx, p: &Plan, idx: i32) -> Result<String, String> {
        p.names.validate()?;
        check_switch(&p.switch_id, &p.owner, idx)?;
        let mut arg = firewall(p, idx);
        arg["journal"] = json!(self.dir);
        let id: String = field(
            &self.call(
                ctx,
                script!(
                    "buildPrelude",
                    "firewallIdentityPS",
                    "directory",
                    "files",
                    "EnsureFirewall"
                ),
                arg,
            )?,
            "identity",
        )?;
        check("firewall identity", &id, is_valid_digest(&id))?;
        Ok(id)
    }
    fn set_host_neighbor(
        &self,
        ctx: &Ctx,
        idx: i32,
        sw: &str,
        owner: &str,
        mgmt: &str,
        ip: IpAddr,
        mac: &str,
    ) -> Result<(), String> {
        check_switch(sw, owner, idx)?;
        let private = matches!(ip, IpAddr::V4(v4) if v4.is_private());
        check("guest address", &ip.to_string(), private)?;
        let mac = &normalize_mac(mac)?;
        self.ok(
            ctx,
            script!("buildPrelude", "SetHostNeighbor"),
            json!({
                "ifIndex": idx,
                "switchId": sw,
                "owner": owner,
                "managementId": mgmt,
                "ip": ip,
                "mac": dash(mac)
            }),
        )
    }
    fn ensure_guardian(&self, ctx: &Ctx, owner: &str) -> Result<String, String> {
        check_owner(owner)?;
        let id: String = field(
            &self.call(
                ctx,
                script!("buildPrelude", "directory", "files", "EnsureGuardian"),
                json!({"owner":owner,"journal":self.dir}),
            )?,
            "id",
        )?;
        check("guardian", &id, id.is_empty() || is_valid_digest(&id))?;
        Ok(id)
    }
    fn add_hyperv_admin(&self, ctx: &Ctx, sid: &str) -> Result<bool, String> {
        check("account", sid, is_valid_sid(sid))?;
        field(
            &self.call(
                ctx,
                script!("buildPrelude", "AddHyperVAdmin"),
                json!({"sid":sid}),
            )?,
            "added",
        )
    }
    fn write_answer_iso(&self, ctx: &Ctx, path: &str, xml: &[u8]) -> Result<(), String> {
        check_win_path("answer ISO", path)?;
        if xml.is_empty() || xml.len() > 40 << 10 {
            return Err(format!("the answer file is {} bytes", xml.len()));
        }
        self.ok(
            ctx,
            script!("buildPrelude", "directory", "files", "WriteAnswerISO"),
            json!({"path":path,"xml":STANDARD.encode(xml)}),
        )
    }
    fn boot_keys(&self, ctx: &Ctx, vm: &str, owner: &str) -> Result<(), String> {
        check_vm(vm, owner)?;
        self.ok(
            ctx,
            script!("buildPrelude", "BootKeys"),
            json!({"vm":vm,"owner":owner}),
        )
    }
    fn eject_dvds(
        &self,
        ctx: &Ctx,
        vm: &str,
        owner: &str,
        dvds: &[OwnedDvd],
    ) -> Result<(), String> {
        check_vm(vm, owner)?;
        let v: Value = self.call(
            ctx,
            script!("buildPrelude", "EjectDVDs"),
            json!({"vm":vm,"owner":owner,"dvds":dvds}),
        )?;
        if v["left"] != 0 {
            return Err("unverified DVD drives remain".into());
        }
        Ok(())
    }
    fn register_guard_task(
        &self,
        ctx: &Ctx,
        n: &Names,
        exe: &str,
        owner: &str,
    ) -> Result<(), String> {
        check_owner(owner)?;
        check_win_path("guard exe", exe)?;
        check_win_path("data folder", &n.data_dir)?;
        let mut arg = task(n, owner)?;
        arg["exe"] = json!(exe);
        arg["dir"] = json!(n.data_dir);
        arg["delay"] = json!(crate::diff::PROOF_LOCK_TTL.as_secs());
        self.ok(ctx, script!("buildPrelude", "RegisterGuardTask"), arg)
    }
    fn start_guard_task(&self, ctx: &Ctx, n: &Names, owner: &str) -> Result<(), String> {
        check_owner(owner)?;
        self.ok(
            ctx,
            script!("buildPrelude", "StartGuardTask"),
            task(n, owner)?,
        )
    }
    fn guest(
        &self,
        ctx: &Ctx,
        p: &Plan,
        password: &str,
        script: GuestScript,
        arg: Value,
    ) -> Result<Value, String> {
        check_vm(&p.vm_id, &p.owner)?;
        crate::build::check_password("cpadmin", password)?;
        let arg = arg.to_string();
        if arg.len() > 32 << 10 {
            return Err(format!("the guest argument is {} bytes", arg.len()));
        }
        let v: Value = self.invoke(
            ctx,
            script!("buildPrelude", "Guest"),
            json!({
                "vm": p.vm_id,
                "owner": p.owner,
                "user": "cpadmin",
                "password": password,
                "arg": arg
            }),
            Some(script),
        )?;
        let out = field::<String>(&v, "out")?;
        if out.len() > 65536 {
            return Err("guest response over 64 KiB".into());
        }
        serde_json::from_str(&out).map_err(|e| e.to_string())
    }
    fn echo(&self) -> crate::guard::EchoFn {
        // Without a directory, so that it writes nothing there.
        let mut h = self.clone();
        h.dir.clear();
        Box::new(move |ctx| echo_through(&h, ctx))
    }
    fn run_proof(
        &self,
        ctx: &Ctx,
        p: &mut Plan,
        password: &str,
        h: &HostNet,
        own: &[IpAddr],
        steps: &mut Vec<StepResult>,
    ) -> Result<(), String> {
        crate::runner::run(self, ctx, p, password, h, own, steps)
    }
    fn unregister_guard_task(&self, ctx: &Ctx, n: &Names, owner: &str) -> Result<(), String> {
        check_owner(owner)?;
        self.ok(
            ctx,
            script!("buildPrelude", "UnregisterGuardTask"),
            task(n, owner)?,
        )
    }
    fn remove_vm(&self, ctx: &Ctx, vm: &str, p: &Plan) -> Result<Vec<String>, String> {
        check("VM ID", vm, vm.is_empty() || is_valid_guid(vm))?;
        check_owner(&p.owner)?;
        if let Some(disk) = &p.disk {
            disk.validate()?;
        }
        let v = self.call(
            ctx,
            script!(
                "portACLPrelude",
                "diskIdentityPrelude",
                "directory",
                "vmFolderPS",
                "RemoveVM"
            ),
            json!({
                "vm": vm,
                "owner": p.owner,
                "disk": p.disk,
                "adapter": p.adapter_id,
                "aclDigest": port_acl_digest(&p.port_acls)
            }),
        )?;
        field(&v, "left")
    }
    fn remove_switch(&self, ctx: &Ctx, p: &Plan) -> Result<String, String> {
        check_guid("switch ID", &p.switch_id)?;
        check_owner(&p.owner)?;
        let IpAddr::V4(net) = p.subnet.masked().addr() else {
            return Err("non-IPv4 subnet".into());
        };
        let broadcast = std::net::Ipv4Addr::from(u32::from(net) | (u32::MAX >> p.subnet.bits()));
        let arg = json!({
            "switchId": p.switch_id, "owner": p.owner, "managementId": p.management_adapter_id,
            "mac": p.host_vnic_mac, "gateway": p.gateway, "prefixLen": p.subnet.bits(),
            "guest": p.guest_ip, "guestMac": dash(&p.guest_mac),
            "bindings": p.management_bindings, "broadcast": broadcast
        });
        let v = self.call(ctx, script!("buildPrelude", "RemoveSwitch"), arg)?;
        field(&v, "kept")
    }
    fn remove_nat(&self, ctx: &Ctx, n: &Names, sub: Prefix, id: &str) -> Result<String, String> {
        n.validate()?;
        check_subnet(sub)?;
        check("NAT ID", id, is_valid_nat_id(id))?;
        field(
            &self.call(
                ctx,
                script!("buildPrelude", "natOwnershipPrelude", "RemoveNAT"),
                json!({"nat":n.nat,"prefix":sub,"id":id}),
            )?,
            "kept",
        )
    }
    fn remove_firewall(&self, ctx: &Ctx, p: &Plan) -> Result<String, String> {
        p.names.validate()?;
        check_owner(&p.owner)?;
        let mut arg = firewall(p, 0);
        arg["alias"] = json!(format!("vEthernet ({})", p.names.switch));
        field(
            &self.call(
                ctx,
                script!("buildPrelude", "firewallIdentityPS", "RemoveFirewall"),
                arg,
            )?,
            "kept",
        )
    }
    fn remove_guardian(&self, ctx: &Ctx, id: &str) -> Result<(), String> {
        check("guardian", id, is_valid_digest(id))?;
        self.ok(
            ctx,
            script!("buildPrelude", "RemoveGuardian"),
            json!({"id":id}),
        )
    }
    fn clear_proof(&self, ctx: &Ctx, n: &Names, _owner: &str) -> Result<ProofCleanup, String> {
        n.validate()?;
        self.call(
            ctx,
            script!("buildPrelude", "ClearProof"),
            json!({
                "group": format!("{}-proof", n.firewall_group),
                "elementPrefix": format!("CashPilot Secure VM proof {}.", n.vm)
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn b1_b8_provider_observations_and_acl_identities() {
        let rows: Vec<_> = [1, 2]
            .into_iter()
            .map(|d| {
                json!({
                    "id": format!("provider-{d}"),
                    "name": format!("owner-{d}"),
                    "direction": d,
                    "action": 2,
                    "applicability": 2,
                    "type": 2,
                    "local": "",
                    "localBits": 0,
                    "remote": "203.0.113.1",
                    "remoteBits": 32
                })
            })
            .collect();
        let mut doc = json!({"vmExists":true,"adapters":[{"id":"a","switchId":"s","mac":"00155D010203","dynamicMac":false,"dhcpGuard":"On","routerGuard":"On","macSpoofing":"Off"}],
            "acls":[{"action":"Deny","direction":"Inbound","remote":"203.0.113.1","local":""}],"portAcls":rows,"managementAdapterId":"m",
            "neighbors":[{"ip":"10.1.2.3","mac":"00-15-5D-01-02-03","state":"Permanent"},{"ip":"10.1.2.255","mac":"FF-FF-FF-FF-FF-FF","state":"Permanent"}],
            "passthrough":["com:device"],"extAcls":1});
        let l = live_state(doc.clone()).unwrap();
        assert!(l.dhcp_guard && l.router_guard && !l.mac_spoofing);
        assert_eq!(l.management_adapter_id, "m");
        assert_eq!(l.ext_acls, 1);
        assert_eq!(l.passthrough, ["com:device"]);
        assert_eq!(l.host_neighbor.unwrap().ip.to_string(), "10.1.2.3");
        let pair = l.port_acls.unwrap();
        let q = [l.acls[0].remote];
        confirm_rows("owner", 2, &q, &pair).unwrap();
        assert!(confirm_rows("owner", 2, &q, &pair[..1]).is_err());
        assert!(confirm_rows("other", 2, &q, &pair).is_err());
        doc.as_object_mut().unwrap().remove("portAcls");
        assert!(live_state(doc).unwrap().port_acls.is_none());
        assert!(network(json!({"cost":"Fixed"})).metered);
        assert!(
            network(json!({"profileId":"p","gatewayMac":"m"}))
                .id
                .profile_id
                .is_empty()
        );
        assert_eq!(
            drops(
                &json!({"vmName":"vm","instances":[{"name":"vm_NIC_ID--A","in":3,"out":9}]}),
                "id",
                "a"
            )
            .unwrap()
            .in_drops,
            3
        );
    }
    /// One bad value stops a call before any script runs. The same call with
    /// good values reaches the script.
    #[test]
    fn a_bad_argument_never_reaches_a_script() {
        use std::sync::{Arc, Mutex};
        let ran = Arc::new(Mutex::new(0));
        let count = ran.clone();
        let mut h = WinHost::new("");
        h.fake = Some(FakeShell(Arc::new(move |_, _, _, _| {
            *count.lock().unwrap() += 1;
            Err("ran".into())
        })));
        let mut good = crate::runner::tests::plan();
        good.disk = Some(OwnedDisk {
            path: r"C:\ProgramData\CashPilot\vm-1\CashPilot-VM.vhdx".into(),
            id: "1".repeat(48),
            folder_id: String::new(),
        });
        let ctx = &Ctx::background();
        let (iso, pw) = (r"C:\ISO\Win11.iso", "p".repeat(20));
        let exe = good.names.guard_exe();
        let sid = "S-1-5-21-1-2-3-1001";
        let digest = "b".repeat(64);
        let gone = |r: Result<(), String>| r.unwrap_err();
        type Call<'a> = Box<dyn Fn(&Plan, &str) -> String + 'a>;
        // Each call takes a plan and one more value. The third entry is a good
        // value, and the rest are bad ones.
        let calls: Vec<(&str, Call, &str, Vec<String>)> = vec![
            (
                "read_live",
                Box::new(|p, v| gone(h.read_live(ctx, &p.names, v, &p.switch_id).map(drop))),
                &good.vm_id,
                vec!["".into(), "vm' ; x".into()],
            ),
            (
                "read_host_net",
                Box::new(|_, v| gone(h.read_host_net(ctx, &[v.parse().unwrap()]).map(drop))),
                "1.1.1.1",
                vec!["127.0.0.1".into(), "224.0.0.1".into(), "::1".into()],
            ),
            (
                "usage",
                Box::new(|_, v| gone(h.usage(ctx, v).map(drop))),
                &good.vm_id,
                vec!["vm".into()],
            ),
            (
                "inventory",
                Box::new(|p, v| {
                    let known = KnownIds::default();
                    gone(h.inventory(ctx, &p.names, &known, v).map(drop))
                }),
                sid,
                vec!["Everyone".into()],
            ),
            (
                "disconnect",
                Box::new(|p, v| gone(h.disconnect(ctx, &p.vm_id, &p.owner, v))),
                &good.adapter_id,
                vec!["".into()],
            ),
            (
                "connect",
                Box::new(|p, v| gone(h.connect(ctx, &p.vm_id, v, &p.owner, &p.adapter_id))),
                &good.switch_id,
                vec!["".into()],
            ),
            (
                "start",
                Box::new(|p, v| gone(h.start(ctx, &p.vm_id, v))),
                &good.owner,
                vec!["".into(), "A".repeat(32)],
            ),
            (
                "add_port_acls",
                Box::new(|p, v| {
                    let q = Prefix::must(v);
                    gone(h.add_port_acls(ctx, p, "Deny", &[q]).map(drop))
                }),
                "203.0.113.0/24",
                vec!["203.0.113.1/24".into(), "fe80::/10".into()],
            ),
            (
                "ensure_switch",
                Box::new(|p, v| {
                    let r =
                        h.ensure_switch(ctx, &p.names, p.subnet, &p.owner, &p.host_vnic_mac, v, "");
                    gone(r.map(drop))
                }),
                "",
                vec!["switch".into()],
            ),
            (
                "ensure_nat",
                Box::new(|p, v| {
                    let sub = Prefix::must(v);
                    gone(h.ensure_nat(ctx, &p.names, sub, &p.owner, "").map(drop))
                }),
                "172.31.250.0/29",
                vec!["172.31.250.0/24".into(), "8.8.8.0/29".into()],
            ),
            (
                "create_vm",
                Box::new(|p, v| gone(h.create_vm(ctx, p, v, iso).map(drop))),
                iso,
                vec![
                    r"\\host\share\a.iso".into(),
                    "C:\\a\u{7}.iso".into(),
                    format!(r"C:\{}.iso", "a".repeat(240)),
                ],
            ),
            (
                "set_integration",
                Box::new(|p, v| {
                    let want = BTreeMap::from([(v.to_owned(), true)]);
                    gone(h.set_integration(ctx, &p.vm_id, &p.owner, &want))
                }),
                &good.vm_id,
                vec!["Heartbeat".into()],
            ),
            (
                "set_bindings",
                Box::new(|p, v| {
                    let mut p = p.clone();
                    p.bindings_off = vec![v.into()];
                    gone(h.set_bindings(ctx, &p, 7).map(drop))
                }),
                "ms_tcpip6",
                vec!["ms_tcpip".into()],
            ),
            (
                "ensure_firewall",
                Box::new(|p, v| gone(h.ensure_firewall(ctx, p, v.parse().unwrap()).map(drop))),
                "7",
                vec!["0".into(), "-1".into(), "16777217".into()],
            ),
            (
                "set_host_neighbor",
                Box::new(|p, v| {
                    let ip = v.parse().unwrap();
                    let (sw, owner) = (&p.switch_id, &p.owner);
                    gone(h.set_host_neighbor(ctx, 7, sw, owner, "m", ip, &p.guest_mac))
                }),
                "172.31.250.2",
                vec!["8.8.8.8".into(), "fd00::1".into()],
            ),
            (
                "add_hyperv_admin",
                Box::new(|_, v| gone(h.add_hyperv_admin(ctx, v).map(drop))),
                sid,
                vec!["".into(), "Everyone".into()],
            ),
            (
                "write_answer_iso",
                Box::new(|_, v| gone(h.write_answer_iso(ctx, iso, v.as_bytes()))),
                "<unattend/>",
                vec!["".into(), "x".repeat((40 << 10) + 1)],
            ),
            (
                "boot_keys",
                Box::new(|p, v| gone(h.boot_keys(ctx, v, &p.owner))),
                &good.vm_id,
                vec!["".into()],
            ),
            (
                "eject_dvds",
                Box::new(|p, v| gone(h.eject_dvds(ctx, v, &p.owner, &[]))),
                &good.vm_id,
                vec!["".into()],
            ),
            (
                "register_guard_task",
                Box::new(|p, v| gone(h.register_guard_task(ctx, &p.names, v, &p.owner))),
                &exe,
                vec!["guard.exe".into(), r"C:\..\guard.exe".into()],
            ),
            (
                "start_guard_task",
                Box::new(|p, v| gone(h.start_guard_task(ctx, &p.names, v))),
                &good.owner,
                vec!["".into()],
            ),
            (
                "unregister_guard_task",
                Box::new(|p, v| gone(h.unregister_guard_task(ctx, &p.names, v))),
                &good.owner,
                vec!["".into()],
            ),
            (
                "guest",
                Box::new(|p, v| {
                    let arg = json!({});
                    gone(h.guest(ctx, p, v, GuestScript::Ping, arg).map(drop))
                }),
                &pw,
                vec![
                    "short".into(),
                    format!("{} {}", "p".repeat(10), "p".repeat(10)),
                ],
            ),
            (
                "guest argument",
                Box::new(|p, v| {
                    let arg = json!(v);
                    gone(h.guest(ctx, p, &pw, GuestScript::Ping, arg).map(drop))
                }),
                "x",
                vec!["x".repeat(32 << 10)],
            ),
            (
                "remove_vm",
                Box::new(|p, v| {
                    let mut p = p.clone();
                    p.disk.as_mut().unwrap().path = v.into();
                    gone(h.remove_vm(ctx, &p.vm_id, &p).map(drop))
                }),
                r"C:\a\b.vhdx",
                vec![r"C:\a\b.txt".into()],
            ),
            (
                "remove_switch",
                Box::new(|p, v| {
                    let mut p = p.clone();
                    p.switch_id = v.into();
                    gone(h.remove_switch(ctx, &p).map(drop))
                }),
                &good.switch_id,
                vec!["".into()],
            ),
            (
                "remove_nat",
                Box::new(|p, v| gone(h.remove_nat(ctx, &p.names, p.subnet, v).map(drop))),
                "nat;0",
                vec!["".into(), "a\nb".into()],
            ),
            (
                "remove_firewall",
                Box::new(|p, v| {
                    let mut p = p.clone();
                    p.owner = v.into();
                    gone(h.remove_firewall(ctx, &p).map(drop))
                }),
                &good.owner,
                vec!["".into()],
            ),
            (
                "remove_guardian",
                Box::new(|_, v| gone(h.remove_guardian(ctx, v))),
                &digest,
                vec!["".into(), "B".repeat(64)],
            ),
            (
                "clear_proof",
                Box::new(|p, v| {
                    let mut n = p.names.clone();
                    n.vm = v.into();
                    gone(h.clear_proof(ctx, &n, "").map(drop))
                }),
                &good.names.vm,
                vec!["other".into()],
            ),
        ];
        let mut reached = vec![];
        for (name, call, ok, bad) in &calls {
            assert_eq!(call(&good, ok), "ran", "{name}");
            assert!(std::mem::take(&mut *ran.lock().unwrap()) > 0, "{name}");
            for v in bad {
                call(&good, v);
                if std::mem::take(&mut *ran.lock().unwrap()) > 0 {
                    reached.push(format!("{name} {v:.20}"));
                }
            }
        }
        assert!(reached.is_empty(), "{reached:#?}");
    }
    /// The scripts that hold the ISO and compare the adapter name are the
    /// pinned ones.
    #[test]
    fn changed_scripts_match_their_pins() {
        use sha2::{Digest, Sha256};
        let pins = include_str!("../tests/fixtures/script-pins.txt");
        let create = script!(
            "buildPrelude",
            "diskIdentityPrelude",
            "directory",
            "files",
            "CreateVM"
        );
        let live = script!(
            "portACLPrelude",
            "firewallIdentityPS",
            "netTransPS",
            "ReadLive"
        );
        let stop = script!(
            "buildPrelude",
            "diskIdentityPrelude",
            "nicPacketsPrelude",
            "PktmonStop"
        );
        for (name, body) in [
            ("CreateVM", create),
            ("ReadLive", live),
            ("Prober.PktmonStop", stop),
        ] {
            let hash = Sha256::digest(body.replace("\r\n", "\n"));
            let line = format!("{hash:x}  host {name}");
            assert!(pins.lines().any(|l| l == line), "{line}");
        }
        assert!(!create.contains("-Path $in.iso"));
        let at = |s: &str| create.find(s).unwrap_or_else(|| panic!("no {s}"));
        assert!(at("[IO.FileShare]::Read)") < at("FinalPath($iso.SafeFileHandle)"));
        assert!(at("-Path $isoPath -Passthru") < at("$iso.Dispose()"));
        assert!(live.contains("Get-NetAdapterBinding -Name $name"));
    }
    #[cfg(unix)]
    #[test]
    fn b1_running_child_deadline() {
        let mut cmd = std::process::Command::new("/bin/sleep");
        cmd.arg("10");
        let now = std::time::Instant::now();
        assert!(
            execute(
                &Ctx::background().with_timeout(Duration::from_millis(80)),
                cmd,
                false
            )
            .unwrap_err()
            .contains("deadline")
        );
        assert!(now.elapsed() < Duration::from_secs(3));
    }
    /// Whether the process ended. If not, it is stopped here.
    fn ended(pid: &str) -> bool {
        let run = |exe: &str, args: &[&str]| std::process::Command::new(exe).args(args).output();
        for _ in 0..100 {
            let gone = if cfg!(windows) {
                let filter = format!("PID eq {pid}");
                let out = run("tasklist", &["/NH", "/FI", &filter]).unwrap().stdout;
                !String::from_utf8_lossy(&out).contains(pid)
            } else {
                !run("/bin/kill", &["-0", pid]).unwrap().status.success()
            };
            if gone {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = if cfg!(windows) {
            run("taskkill", &["/F", "/PID", pid])
        } else {
            run("/bin/kill", &["-KILL", pid])
        };
        false
    }
    /// The script starts a process that holds its output open, and then exits
    /// or hangs. The call ends all of it and its own readers.
    #[test]
    fn a_stopped_call_ends_its_whole_process_tree() {
        for hangs in [false, true] {
            let dir = crate::artifacts::test_dir();
            let file = dir.path().join("pid");
            let mut cmd;
            if cfg!(windows) {
                let wait = ["", "; Start-Sleep 60"][usize::from(hangs)];
                cmd = std::process::Command::new("powershell.exe");
                cmd.args(["-NoProfile", "-NonInteractive", "-Command"])
                    .arg(format!(
                        "$p = Start-Process powershell.exe '-NoProfile -Command Start-Sleep 60' \
                     -NoNewWindow -PassThru; [IO.File]::WriteAllText($env:PID_FILE, \
                     [string]$p.Id + ' '){wait}"
                    ));
            } else {
                let wait = ["", "; sleep 60"][usize::from(hangs)];
                cmd = std::process::Command::new("/bin/sh");
                cmd.arg("-c")
                    .arg(format!("sleep 60 & echo $! > \"$PID_FILE\"{wait}"));
            }
            cmd.env("PID_FILE", &file);
            let ctx = Ctx::background().with_timeout(Duration::from_secs(40));
            let stop = ctx.clone();
            let pid = std::thread::spawn(move || {
                loop {
                    let text = std::fs::read_to_string(&file).unwrap_or_default();
                    if text.ends_with([' ', '\n']) {
                        // Time for the script to exit, when it does.
                        std::thread::sleep(Duration::from_millis(300));
                        stop.cancel();
                        return text.trim().to_owned();
                    }
                    assert!(stop.err().is_none(), "the script did not start");
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
            let result = execute(&ctx, cmd, false);
            let pid = pid.join().unwrap();
            let ended = ended(&pid);
            let err = result.unwrap_err();
            assert!(err.ends_with("context canceled"), "{hangs}: {err}");
            assert_eq!(err.contains("stayed open"), !hangs, "{err}");
            assert!(ended, "{hangs}: a process outlived the call");
        }
    }
    #[cfg(unix)]
    #[test]
    fn a_call_with_a_secret_reports_only_its_exit_code() {
        for (arg, secret) in [
            (json!({"password": "x"}), true),
            (json!({"xml": "x"}), true),
            (json!({"vm": "x"}), false),
        ] {
            assert_eq!(has_secret(&arg), secret);
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args(["-c", "echo said-by-the-script >&2; exit 7"]);
            let e = execute(&Ctx::background(), cmd, has_secret(&arg)).unwrap_err();
            assert!(e.contains('7'), "{e}");
            assert_eq!(e.contains("said-by-the-script"), !secret, "{e}");
        }
    }
    /// A Remove without a plan deletes the scripts that it staged itself.
    #[test]
    fn a_remove_without_a_plan_leaves_no_script_of_its_own() {
        use std::sync::Arc;
        let dir = crate::artifacts::test_dir();
        let root = dir.path().to_path_buf();
        let put = |root: &std::path::Path, name: &str| {
            crate::artifacts::write_journaled_atomic(root, name, b"x", 0o600).unwrap()
        };
        put(&root, "cashpilot-old.ps1");
        put(&root, "status.json");
        let mut h = WinHost::new("");
        h.fake = Some(FakeShell(Arc::new(move |_, script, _, _| {
            put(&root, "cashpilot-new.ps1");
            put(&root, "setup.log");
            if script.ends_with(include_str!("scripts/ClearProof.ps1")) {
                return Err("stuck".into());
            }
            Ok(json!({
                "vms": [], "switches": [], "nats": [], "firewall": [], "task": null,
                "guardian": false, "hypervAdmin": true, "enhancedSession": false, "gcs": [],
                "hostBuild": "", "installedRam": 0, "freeRam": 0
            }))
        })));
        let deps = crate::build::RemoveDeps::new(&h, dir.path());
        let names = crate::names::product_names();
        let (res, end) = crate::build::remove_vm(&Ctx::background(), &deps, &names);
        assert_eq!(end.unwrap_err(), "stuck");
        let here = |name: &str| dir.path().join(name).exists();
        assert!(!here("cashpilot-new.ps1"));
        assert!(here("cashpilot-old.ps1") && here("status.json") && here("setup.log"));
        assert!(!res.left.unwrap().join(" ").contains("cashpilot-new"));
    }
    #[cfg(unix)]
    #[test]
    fn output_held_by_a_descendant_has_a_deadline() {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", "sleep 20 & echo e30="]);
        let now = std::time::Instant::now();
        let ctx = Ctx::background().with_timeout(Duration::from_millis(1500));
        let err = execute(&ctx, cmd, false).unwrap_err();
        assert!(err.ends_with("deadline exceeded"), "{err}");
        assert!(now.elapsed() < Duration::from_secs(6));
    }
    /// Every call of a guard pass, of the final boot and of a Remove has its
    /// own limit, though their contexts have none.
    #[test]
    fn every_powershell_call_is_bounded() {
        use std::sync::{Arc, Mutex};
        let dir = crate::artifacts::test_dir();
        let p = crate::runner::tests::plan();
        crate::build::save_plan_file(dir.path(), &p).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let mut h = WinHost::new(dir.path().to_str().unwrap());
        h.fake = Some(FakeShell(Arc::new(move |ctx, script, arg, _| {
            log.lock().unwrap().push(ctx.remaining());
            if script.ends_with(include_str!("scripts/Echo.ps1")) {
                return Ok(json!(["203.0.113.10", "10.0.0.1", "203.0.113.10"]));
            }
            if arg["group"].is_string() && arg["sid"].is_string() {
                return Ok(json!({
                    "vms": [{"id": p.vm_id, "owner": p.owner}], "switches": [], "nats": [],
                    "firewall": [], "task": null, "guardian": false, "hypervAdmin": true,
                    "enhancedSession": false, "gcs": [], "hostBuild": "", "installedRam": 0,
                    "freeRam": 0
                }));
            }
            Err("stuck".into())
        })));
        let ctx = Ctx::background();
        let limits = |max: Duration, least: usize| {
            let calls = std::mem::take(&mut *seen.lock().unwrap());
            assert!(calls.len() >= least, "{} calls", calls.len());
            for left in calls {
                assert!(left.is_some_and(|d| d <= max), "{left:?}");
            }
        };
        crate::guard::GuardEngine::new(&h, dir.path()).pass_status(&ctx);
        limits(GUARD_CALL_TIMEOUT, 6);
        // The answer comes from this host's shell, so no request leaves the test.
        let public: Vec<IpAddr> = vec!["203.0.113.10".parse().unwrap()];
        assert_eq!(h.echo()(&ctx), public);
        limits(GUARD_CALL_TIMEOUT, 1);
        let plan = crate::runner::tests::plan();
        assert!(crate::build::boot_for_test(&ctx, &h, dir.path(), &plan).is_err());
        let state = crate::guard::GuardEngine::new(&h, dir.path()).load_state();
        assert_eq!(
            state.own_ips.prefixes(),
            [Prefix::new(public[0], 32).unwrap()]
        );
        limits(CALL_TIMEOUT, 6);
        let deps = crate::build::RemoveDeps::new(&h, dir.path());
        assert!(crate::build::remove_vm(&ctx, &deps, &plan.names).1.is_err());
        limits(CALL_TIMEOUT, 2);
    }
}
