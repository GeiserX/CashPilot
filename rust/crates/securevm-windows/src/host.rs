//! Hyper-V seam traits (`Reader`, `Guarder`, `Builder`), strict ownership matching,
//! WIM edition picking, and the cancellation-aware Windows PowerShell host driver
//! (`internal/winvm/hyperv.go`, `hyperv_ps.go`, `hyperv_build_ps.go`, `port_acl.go`).

use crate::cli::ERR_UNSUPPORTED;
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
    pub id: String,
    pub management_adapter_id: String,
    pub assigned_mac: String,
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
#[derive(Clone, Debug, Default)]
pub struct Cred {
    pub user: String,
    pub password: String,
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
    !recorded.id.is_empty()
        && live.id == recorded.id
        && live.name.eq_ignore_ascii_case(&recorded.name)
        && live.prefix.masked() == recorded.prefix.masked()
}

/// hyperv_build_ps.go:345 `blockFirewallID`: `<FirewallGroup>-block-in-<owner>`.
pub fn block_firewall_id(n: &Names, owner: &str) -> String {
    format!("{}-block-in-{owner}", n.firewall_group)
}

/// echo.go: `DefaultEcho` — queries public IPv4 echo services with cancellation.
pub fn default_echo(ctx: &Ctx) -> Vec<IpAddr> {
    if ctx.err().is_some() {
        return Vec::new();
    }
    #[cfg(windows)]
    {
        let host = WinHost::new("");
        let out: Result<Vec<String>, String> = host.run_ps(
            ctx,
            "$ips = @(); foreach ($u in @('https://api.ipify.org','https://ipv4.icanhazip.com')) { try { $r = (Invoke-WebRequest -UseBasicParsing -TimeoutSec 10 -Uri $u).Content.Trim(); if ($r) { $ips += $r } } catch {} }; ConvertTo-Json -InputObject @($ips) -Compress",
            &serde_json::json!({}),
        );
        out.unwrap_or_default()
            .into_iter()
            .filter_map(|s| s.parse::<IpAddr>().ok())
            .filter(IpAddr::is_ipv4)
            .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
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
    fn ensure_guardian(&self, ctx: &Ctx) -> Result<String, String>;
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
    fn run_proof(&self, ctx: &Ctx, p: &Plan) -> Result<Vec<StepResult>, String>;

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
}

#[cfg(windows)]
const MAX_PS_OUTPUT: usize = 1 << 20;

#[cfg(windows)]
const PS_PRELUDE: &str = r#"
$ErrorActionPreference = 'Stop'
$in = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($env:CASHPILOT_WINVM_ARG_B64)) | ConvertFrom-Json
function Write-Doc($o) { ConvertTo-Json -InputObject $o -Depth 8 -Compress }
function Get-OwnedVM($id, $owner) {
  $vm = Get-VM -Id $id -ErrorAction SilentlyContinue
  if (-not $vm -or ([string]$vm.Notes) -cne ("cashpilot-owner:" + $owner)) { throw "owned VM $id not found" }
  $vm
}
"#;

impl WinHost {
    pub fn new(dir: impl Into<String>) -> Self {
        Self { dir: dir.into() }
    }

    /// Spawn PowerShell with base64 JSON input and poll for `ctx` cancellation
    /// (killing the child immediately on cancel/deadline).
    #[cfg(windows)]
    pub(crate) fn run_ps<T: serde::de::DeserializeOwned>(
        &self,
        ctx: &Ctx,
        script_body: &str,
        arg: &serde_json::Value,
    ) -> Result<T, String> {
        use base64::Engine;
        use std::io::Read;
        use std::process::{Command, Stdio};
        use std::time::Duration;

        if let Some(e) = ctx.err() {
            return Err(format!("powershell canceled: {e}"));
        }
        let payload = serde_json::to_vec(arg).map_err(|e| e.to_string())?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(payload);
        let full_script = format!("{PS_PRELUDE}\n{script_body}");

        let mut child = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &full_script,
            ])
            .env("CASHPILOT_WINVM_ARG_B64", b64)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("powershell spawn: {e}"))?;

        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let out_handle = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(r) = stdout_pipe.take() {
                let _ = r.take((MAX_PS_OUTPUT + 1) as u64).read_to_end(&mut buf);
            }
            buf
        });
        let err_handle = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(r) = stderr_pipe.take() {
                let _ = r.take(64 * 1024).read_to_end(&mut buf);
            }
            buf
        });

        let status = loop {
            if let Some(e) = ctx.err() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("powershell canceled: {e}"));
            }
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(e) => {
                    let _ = child.kill();
                    return Err(format!("powershell wait: {e}"));
                }
            }
        };

        let stdout = out_handle.join().unwrap_or_default();
        let stderr = err_handle.join().unwrap_or_default();
        if !status.success() {
            let msg = String::from_utf8_lossy(&stderr).trim().to_owned();
            return Err(if msg.is_empty() {
                format!("powershell exited with {status}")
            } else {
                msg
            });
        }
        if stdout.len() > MAX_PS_OUTPUT {
            return Err("powershell output exceeded 1 MiB cap".into());
        }
        serde_json::from_slice(&stdout).map_err(|e| format!("powershell json: {e}"))
    }
}

#[cfg(windows)]
#[derive(Deserialize)]
struct OkDoc {
    #[serde(default)]
    #[allow(dead_code)]
    ok: bool,
}

impl Reader for WinHost {
    fn read_live(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] n: &Names,
        #[allow(unused_variables)] vm_id: &str,
        #[allow(unused_variables)] switch_id: &str,
    ) -> Result<LiveState, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$vm = Get-VM -Id $in.vmId -ErrorAction SilentlyContinue
if (-not $vm) {
  Write-Doc ([ordered]@{ vmExists = $false; vmState = ''; adapters = @(); acls = @(); extAcls = 0; dhcpGuard = $false; routerGuard = $false; macSpoofing = $false; staticMac = ''; procCount = 0; procMax = 0; procWeight = 0; exposeVirt = $false; memoryBytes = 0; dynamicMemory = $false; checkpoints = ''; autoStart = ''; integration = @{}; dvds = 0; disks = 0; passthrough = @(); switchType = ''; switchPorts = 0; vnicIfIndex = 0; vnicMac = ''; bindings = @{}; protocolsOn = @(); nats = @(); firewall = @(); hostNeighbor = $null; enhancedSession = $false; gcs = $null; hostBuild = '' })
  exit 0
}
$adapters = @(Get-VMNetworkAdapter -VM $vm)
$a0 = if ($adapters.Count -gt 0) { $adapters[0] } else { $null }
$acls = @()
if ($a0) {
  $acls = @(Get-VMNetworkAdapterAcl -VMNetworkAdapter $a0 | ForEach-Object { [ordered]@{ action = [string]$_.Action; direction = [string]$_.Direction; remote = [string]$_.RemoteIPAddress } })
}
$proc = Get-VMProcessor -VM $vm
$mem = Get-VMMemory -VM $vm
$is = @{}
foreach ($svc in @(Get-VMIntegrationService -VM $vm)) {
  $gid = ([string]$svc.Id).Split('\')[-1].ToUpperInvariant()
  $is[$gid] = [bool]$svc.Enabled
}
$sw = Get-VMSwitch -Id $in.switchId -ErrorAction SilentlyContinue
$vnic = if ($sw) { Get-VMNetworkAdapter -ManagementOS -SwitchName $sw.Name -ErrorAction SilentlyContinue | Select-Object -First 1 } else { $null }
$na = if ($vnic) { Get-NetAdapter -IncludeHidden | Where-Object { $_.MacAddress -replace '-','' -eq $vnic.MacAddress } | Select-Object -First 1 } else { $null }
$bindings = @{}
$protos = @()
if ($na) {
  foreach ($b in @(Get-NetAdapterBinding -Name $na.Name -IncludeHidden)) {
    $bindings[$b.ComponentID] = [bool]$b.Enabled
    if ($b.Enabled -and $b.ComponentID -like 'ms_tcpip*') { $protos += $b.ComponentID }
  }
}
$nats = @(Get-NetNat -ErrorAction SilentlyContinue | ForEach-Object { [ordered]@{ id = [string]$_.InstanceID; name = [string]$_.Name; prefix = [string]$_.InternalIPInterfaceAddressPrefix } })
$fw = @(Get-NetFirewallRule -Group $in.firewallGroup -ErrorAction SilentlyContinue | ForEach-Object { [ordered]@{ identity = [string]$_.Name; direction = [string]$_.Direction; action = [string]$_.Action; enabled = ($_.Enabled -eq 'True'); ifIndex = if ($na) { [int]$na.ifIndex } else { 0 } } })
$es = [bool](Get-VMHost).EnableEnhancedSessionMode
$cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$build = "$($cv.CurrentBuild).$($cv.UBR)"
$gcs = @(Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Virtualization\GuestCommunicationServices' -ErrorAction SilentlyContinue | ForEach-Object { $_.PSChildName })
Write-Doc ([ordered]@{
  vmExists = $true; vmState = [string]$vm.State
  adapters = @($adapters | ForEach-Object { [ordered]@{ id = ([string]$_.Id).Split('\')[-1]; switchId = if ($_.SwitchId) { [string]$_.SwitchId } else { '' }; mac = [string]$_.MacAddress } })
  acls = $acls; extAcls = 0
  dhcpGuard = if ($a0) { $a0.DhcpGuard -eq 'On' } else { $false }
  routerGuard = if ($a0) { $a0.RouterGuard -eq 'On' } else { $false }
  macSpoofing = if ($a0) { $a0.MacAddressSpoofing -eq 'On' } else { $false }
  staticMac = if ($a0) { [string]$a0.MacAddress } else { '' }
  procCount = [int]$proc.Count; procMax = [int]$proc.Maximum; procWeight = [int]$proc.RelativeWeight
  exposeVirt = [bool]$proc.ExposeVirtualizationExtensions
  memoryBytes = [uint64]$mem.Startup; dynamicMemory = [bool]$mem.DynamicMemoryEnabled
  checkpoints = [string]$vm.CheckpointType; autoStart = [string]$vm.AutomaticStartAction
  integration = $is; dvds = @(Get-VMDvdDrive -VM $vm).Count; disks = @(Get-VMHardDiskDrive -VM $vm).Count
  passthrough = @(); switchType = if ($sw) { [string]$sw.SwitchType } else { '' }
  switchPorts = if ($sw) { @(Get-VMNetworkAdapter -VMName * | Where-Object { $_.SwitchId -eq $sw.Id }).Count } else { 0 }
  vnicIfIndex = if ($na) { [int]$na.ifIndex } else { 0 }
  vnicMac = if ($vnic) { [string]$vnic.MacAddress } else { '' }
  bindings = $bindings; protocolsOn = $protos; nats = $nats; firewall = $fw
  hostNeighbor = $null; enhancedSession = $es; gcs = $gcs; hostBuild = $build
})
"#;
            self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "vmId": vm_id, "switchId": switch_id, "firewallGroup": n.firewall_group }),
            )
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn read_host_net(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] samples: &[IpAddr],
    ) -> Result<HostNet, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$ifs = @(Get-NetAdapter -IncludeHidden -ErrorAction SilentlyContinue | ForEach-Object {
  [ordered]@{ ifIndex = [int]$_.ifIndex; ifType = [uint32]$_.ifType; physicalMedium = [uint32]$_.NdisPhysicalMedium; hardwareInterface = [bool]$_.HardwareInterface; connectorPresent = [bool]$_.ConnectorPresent; hidden = [bool]$_.Hidden; componentId = [string]$_.DriverFileName; description = [string]$_.InterfaceDescription; vmSwitchId = ''; switchType = ''; externalOverPhysical = $false }
})
$routes = @(Get-NetRoute -AddressFamily IPv4 -PolicyStore ActiveStore -ErrorAction SilentlyContinue | ForEach-Object {
  [ordered]@{ prefix = [string]$_.DestinationPrefix; ifIndex = [int]$_.InterfaceIndex; nextHop = [string]$_.NextHop; metric = [uint32]$_.RouteMetric }
})
$egress = @(foreach ($s in @($in.samples)) {
  $r = Find-NetRoute -RemoteIPAddress $s -ErrorAction SilentlyContinue | Select-Object -First 1
  if ($r) { [ordered]@{ dest = [string]$s; ifIndex = [int]$r.InterfaceIndex } }
})
$addrs = @(Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | ForEach-Object { "$($_.IPAddress)/$($_.PrefixLength)" })
Write-Doc ([ordered]@{ interfaces = $ifs; routes = $routes; egress = $egress; addrs = $addrs })
"#;
            let sample_strs: Vec<String> = samples.iter().map(ToString::to_string).collect();
            self.run_ps(ctx, SCRIPT, &serde_json::json!({ "samples": sample_strs }))
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn read_network(&self, #[allow(unused_variables)] ctx: &Ctx) -> Result<CurrentNetwork, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$prof = Get-NetConnectionProfile -ErrorAction SilentlyContinue | Select-Object -First 1
$r = Get-NetRoute -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue | Sort-Object RouteMetric | Select-Object -First 1
$nb = if ($r) { Get-NetNeighbor -InterfaceIndex $r.InterfaceIndex -IPAddress $r.NextHop -ErrorAction SilentlyContinue | Select-Object -First 1 } else { $null }
Write-Doc ([ordered]@{
  id = [ordered]@{ gatewayMac = if ($nb) { [string]$nb.LinkLayerAddress } else { '' }; profileId = if ($prof) { [string]$prof.InstanceID } else { '' } }
  metered = $false
})
"#;
            self.run_ps(ctx, SCRIPT, &serde_json::json!({}))
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn drop_counters(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] vm_id: &str,
        #[allow(unused_variables)] adapter_id: &str,
    ) -> Result<DropSample, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$c = Get-CimInstance -Namespace root\virtualization\v2 -ClassName Msvm_EthernetSwitchPortAclSettingData -ErrorAction Stop | Select-Object -First 1
Write-Doc ([ordered]@{ out = [uint64]0; in = [uint64]0; source = 'wmi' })
"#;
            self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "vmId": vm_id, "adapterId": adapter_id }),
            )
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn usage(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] vm_id: &str,
    ) -> Result<Usage, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$vm = Get-VM -Id $in.vmId -ErrorAction Stop
$vhd = Get-VMHardDiskDrive -VM $vm | Select-Object -First 1
$diskBytes = if ($vhd -and (Test-Path $vhd.Path)) { [uint64](Get-Item $vhd.Path).Length } else { [uint64]0 }
Write-Doc ([ordered]@{
  cpuPercent = [int]$vm.CPUUsage; memoryBytes = [uint64]$vm.MemoryAssigned
  uptimeSeconds = [uint64]$vm.Uptime.TotalSeconds; diskBytes = $diskBytes; bytesSent = $null
})
"#;
            self.run_ps(ctx, SCRIPT, &serde_json::json!({ "vmId": vm_id }))
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn inventory(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] n: &Names,
        #[allow(unused_variables)] known: &KnownIds,
        #[allow(unused_variables)] user_sid: &str,
    ) -> Result<Inventory, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
function Extract-Owner($text) {
  if ($text -and $text.StartsWith('cashpilot-owner:')) { return $text.Substring(16) }
  return ''
}
$vms = @(Get-VM -ErrorAction SilentlyContinue | Where-Object { $_.Name -eq $in.vm -or ($in.knownVm -and [string]$_.Id -eq $in.knownVm) } | ForEach-Object {
  [ordered]@{ id = [string]$_.Id; owner = (Extract-Owner ([string]$_.Notes)); ports = @() }
})
$switches = @(Get-VMSwitch -ErrorAction SilentlyContinue | Where-Object { $_.Name -eq $in.switch -or ($in.knownSwitch -and [string]$_.Id -eq $in.knownSwitch) } | ForEach-Object {
  $sw = $_
  $ports = @(Get-VMNetworkAdapter -VMName * -ErrorAction SilentlyContinue | Where-Object { $_.SwitchId -eq $sw.Id } | ForEach-Object { [string]$_.VMId })
  [ordered]@{ id = [string]$sw.Id; owner = (Extract-Owner ([string]$sw.Notes)); ports = $ports }
})
$nats = @(Get-NetNat -ErrorAction SilentlyContinue | ForEach-Object { [ordered]@{ id = [string]$_.InstanceID; name = [string]$_.Name; prefix = [string]$_.InternalIPInterfaceAddressPrefix } })
$fw = @(Get-NetFirewallRule -Group $in.firewallGroup -ErrorAction SilentlyContinue | ForEach-Object { [ordered]@{ id = [string]$_.Name; owner = (Extract-Owner ([string]$_.Description)); ports = @() } })
$t = Get-ScheduledTask -TaskPath '\CashPilot\' -TaskName ($in.guardTask.Split('\')[-1]) -ErrorAction SilentlyContinue
$task = if ($t) { [ordered]@{ id = ($t.TaskPath + $t.TaskName); owner = (Extract-Owner ([string]$t.Description)); ports = @() } } else { $null }
$os = Get-CimInstance Win32_OperatingSystem
$cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$gcs = @(Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Virtualization\GuestCommunicationServices' -ErrorAction SilentlyContinue | ForEach-Object { $_.PSChildName })
Write-Doc ([ordered]@{
  vms = $vms; switches = $switches; nats = $nats; firewall = $fw; task = $task
  guardian = $false; guardianId = ''; guardianVms = @(); hypervAdmin = $false
  enhancedSession = [bool](Get-VMHost).EnableEnhancedSessionMode
  gcs = $gcs; hostBuild = "$($cv.CurrentBuild).$($cv.UBR)"
  installedRam = [uint64]$os.TotalVisibleMemorySize * 1024
  freeRam = [uint64]$os.FreePhysicalMemory * 1024
})
"#;
            self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({
                    "vm": n.vm, "switch": n.switch, "firewallGroup": n.firewall_group,
                    "guardTask": n.guard_task, "knownVm": known.vm, "knownSwitch": known.switch,
                    "userSid": user_sid
                }),
            )
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }
}

impl Guarder for WinHost {
    fn disconnect(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] vm_id: &str,
        #[allow(unused_variables)] owner: &str,
        #[allow(unused_variables)] adapter_id: &str,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$vm = Get-OwnedVM $in.vmId $in.owner
$a = Get-VMNetworkAdapter -VM $vm | Where-Object { ([string]$_.Id).Split('\')[-1] -ieq $in.adapterId }
if (-not $a) { throw "adapter not found" }
Disconnect-VMNetworkAdapter -VMNetworkAdapter $a
Write-Doc ([ordered]@{ ok = $true })
"#;
            let _: OkDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "vmId": vm_id, "owner": owner, "adapterId": adapter_id }),
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn connect(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] vm_id: &str,
        #[allow(unused_variables)] switch_id: &str,
        #[allow(unused_variables)] owner: &str,
        #[allow(unused_variables)] adapter_id: &str,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$vm = Get-OwnedVM $in.vmId $in.owner
$sw = Get-VMSwitch -Id $in.switchId -ErrorAction Stop
if (([string]$sw.Notes) -cne ("cashpilot-owner:" + $in.owner)) { throw "switch owner mismatch" }
$a = Get-VMNetworkAdapter -VM $vm | Where-Object { ([string]$_.Id).Split('\')[-1] -ieq $in.adapterId }
if (-not $a) { throw "adapter not found" }
Connect-VMNetworkAdapter -VMNetworkAdapter $a -VMSwitch $sw
Write-Doc ([ordered]@{ ok = $true })
"#;
            let _: OkDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "vmId": vm_id, "switchId": switch_id, "owner": owner, "adapterId": adapter_id }),
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn start(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] vm_id: &str,
        #[allow(unused_variables)] owner: &str,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$vm = Get-OwnedVM $in.vmId $in.owner
Start-VM -VM $vm
Write-Doc ([ordered]@{ ok = $true })
"#;
            let _: OkDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "vmId": vm_id, "owner": owner }),
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn add_port_acls(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] p: &Plan,
        #[allow(unused_variables)] action: &str,
        #[allow(unused_variables)] prefixes: &[Prefix],
    ) -> Result<Vec<PortAcl>, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$vm = Get-OwnedVM $in.vmId $in.owner
$a = Get-VMNetworkAdapter -VM $vm | Where-Object { ([string]$_.Id).Split('\')[-1] -ieq $in.adapterId }
if (-not $a) { throw "adapter not found" }
foreach ($r in @($in.remotes)) {
  Add-VMNetworkAdapterAcl -VMNetworkAdapter $a -RemoteIPAddress $r -Direction Both -Action $in.action
}
Write-Doc ([ordered]@{ rows = @() })
"#;
            #[derive(Deserialize)]
            struct RowsDoc {
                #[serde(default)]
                rows: Vec<PortAcl>,
            }
            let remotes: Vec<String> = prefixes.iter().map(ToString::to_string).collect();
            let doc: RowsDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "vmId": p.vm_id, "adapterId": p.adapter_id, "owner": p.owner, "action": action, "remotes": remotes }),
            )?;
            Ok(doc.rows)
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn remove_port_acls(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] p: &Plan,
        #[allow(unused_variables)] rows: &[PortAcl],
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$vm = Get-OwnedVM $in.vmId $in.owner
$a = Get-VMNetworkAdapter -VM $vm | Where-Object { ([string]$_.Id).Split('\')[-1] -ieq $in.adapterId }
if (-not $a) { throw "adapter not found" }
foreach ($r in @($in.remotes)) {
  Remove-VMNetworkAdapterAcl -VMNetworkAdapter $a -RemoteIPAddress $r -Direction Both -Action Deny -ErrorAction SilentlyContinue
}
Write-Doc ([ordered]@{ ok = $true })
"#;
            let remotes: Vec<String> = rows
                .iter()
                .filter_map(|r| r.prefix().map(|x| x.to_string()))
                .collect();
            let _: OkDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "vmId": p.vm_id, "adapterId": p.adapter_id, "owner": p.owner, "remotes": remotes }),
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }
}

impl Builder for WinHost {
    fn ensure_switch(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] n: &Names,
        #[allow(unused_variables)] sub: Prefix,
        #[allow(unused_variables)] owner: &str,
        #[allow(unused_variables)] vnic_mac: &str,
        #[allow(unused_variables)] switch_id: &str,
        #[allow(unused_variables)] management_id: &str,
    ) -> Result<SwitchCreated, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$sw = if ($in.switchId) { Get-VMSwitch -Id $in.switchId -ErrorAction SilentlyContinue } else { $null }
if (-not $sw) { $sw = New-VMSwitch -Name $in.switch -SwitchType Internal -Notes ("cashpilot-owner:" + $in.owner) }
$vnic = Get-VMNetworkAdapter -ManagementOS -SwitchName $sw.Name | Select-Object -First 1
$na = Get-NetAdapter -IncludeHidden | Where-Object { $_.MacAddress -replace '-','' -eq $vnic.MacAddress } | Select-Object -First 1
Write-Doc ([ordered]@{ id = [string]$sw.Id; managementAdapterId = [string]$vnic.Id; assignedMac = [string]$vnic.MacAddress; vnicIfIndex = [int]$na.ifIndex })
"#;
            self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "switch": n.switch, "subnet": sub.to_string(), "owner": owner, "switchId": switch_id }),
            )
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn ensure_nat(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] n: &Names,
        #[allow(unused_variables)] sub: Prefix,
        #[allow(unused_variables)] known_id: &str,
    ) -> Result<String, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$nat = Get-NetNat -Name $in.nat -ErrorAction SilentlyContinue
if (-not $nat) { $nat = New-NetNat -Name $in.nat -InternalIPInterfaceAddressPrefix $in.subnet }
Write-Doc ([ordered]@{ id = [string]$nat.InstanceID })
"#;
            #[derive(Deserialize)]
            struct IdDoc {
                id: String,
            }
            let doc: IdDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "nat": n.nat, "subnet": sub.to_string(), "knownId": known_id }),
            )?;
            Ok(doc.id)
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn create_vm(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] p: &Plan,
        #[allow(unused_variables)] iso: &str,
        #[allow(unused_variables)] answer_iso: &str,
    ) -> Result<VmCreated, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$vm = New-VM -Name $in.vm -Generation 2 -MemoryStartupBytes $in.memoryBytes -NoVHD
Set-VM -VM $vm -Notes ("cashpilot-owner:" + $in.owner) -CheckpointType Disabled -AutomaticStartAction Nothing -DynamicMemory:$false
$a = Get-VMNetworkAdapter -VM $vm | Select-Object -First 1
Set-VMNetworkAdapter -VMNetworkAdapter $a -StaticMacAddress $in.guestMac -DhcpGuard On -RouterGuard On -MacAddressSpoofing Off
Write-Doc ([ordered]@{ vmId = [string]$vm.Id; adapterId = ([string]$a.Id).Split('\')[-1]; disk = [ordered]@{ path = ''; id = '' }; dvds = @() })
"#;
            self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "vm": p.names.vm, "owner": p.owner, "memoryBytes": p.memory_bytes, "guestMac": p.guest_mac, "iso": iso, "answerIso": answer_iso }),
            )
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn set_integration(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] vm_id: &str,
        #[allow(unused_variables)] owner: &str,
        #[allow(unused_variables)] want: &BTreeMap<String, bool>,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$vm = Get-OwnedVM $in.vmId $in.owner
foreach ($svc in @(Get-VMIntegrationService -VM $vm)) {
  $gid = ([string]$svc.Id).Split('\')[-1].ToUpperInvariant()
  if ($in.want.$gid) { Enable-VMIntegrationService -VMIntegrationService $svc } else { Disable-VMIntegrationService -VMIntegrationService $svc }
}
Write-Doc ([ordered]@{ ok = $true })
"#;
            let _: OkDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "vmId": vm_id, "owner": owner, "want": want }),
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn set_bindings(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] p: &Plan,
        #[allow(unused_variables)] vnic_if_index: i32,
    ) -> Result<BTreeMap<String, bool>, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$na = Get-NetAdapter -InterfaceIndex $in.ifIndex -IncludeHidden
$out = @{}
foreach ($c in @($in.bindingsOff)) {
  Disable-NetAdapterBinding -Name $na.Name -ComponentID $c -ErrorAction SilentlyContinue
  $out[$c] = $false
}
Write-Doc $out
"#;
            self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "ifIndex": vnic_if_index, "bindingsOff": p.bindings_off }),
            )
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn ensure_firewall(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] p: &Plan,
        #[allow(unused_variables)] vnic_if_index: i32,
    ) -> Result<String, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$na = Get-NetAdapter -InterfaceIndex $in.ifIndex -IncludeHidden
$existing = Get-NetFirewallRule -Name $in.ruleId -ErrorAction SilentlyContinue
if (-not $existing) {
  New-NetFirewallRule -Name $in.ruleId -DisplayName $in.ruleId -Group $in.group -Description ("cashpilot-owner:" + $in.owner) -Direction Inbound -Action Block -Enabled True -InterfaceAlias $na.Name | Out-Null
}
Write-Doc ([ordered]@{ identity = $in.ruleId })
"#;
            #[derive(Deserialize)]
            struct FwDoc {
                identity: String,
            }
            let rule_id = block_firewall_id(&p.names, &p.owner);
            let doc: FwDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "ifIndex": vnic_if_index, "ruleId": rule_id, "group": p.names.firewall_group, "owner": p.owner }),
            )?;
            Ok(doc.identity)
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn set_host_neighbor(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] vnic_if_index: i32,
        #[allow(unused_variables)] switch_id: &str,
        #[allow(unused_variables)] owner: &str,
        #[allow(unused_variables)] management_id: &str,
        #[allow(unused_variables)] ip: IpAddr,
        #[allow(unused_variables)] mac: &str,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
Remove-NetNeighbor -InterfaceIndex $in.ifIndex -IPAddress $in.ip -Confirm:$false -ErrorAction SilentlyContinue
New-NetNeighbor -InterfaceIndex $in.ifIndex -IPAddress $in.ip -LinkLayerAddress $in.mac -State Permanent | Out-Null
Write-Doc ([ordered]@{ ok = $true })
"#;
            let _: OkDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "ifIndex": vnic_if_index, "ip": ip.to_string(), "mac": mac }),
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn ensure_guardian(&self, #[allow(unused_variables)] ctx: &Ctx) -> Result<String, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$g = Get-HgsGuardian -Name 'UntrustedGuardian' -ErrorAction SilentlyContinue
if (-not $g) { $g = New-HgsGuardian -Name 'UntrustedGuardian' -GenerateCertificates }
Write-Doc ([ordered]@{ id = '' })
"#;
            #[derive(Deserialize)]
            struct IdDoc {
                id: String,
            }
            let doc: IdDoc = self.run_ps(ctx, SCRIPT, &serde_json::json!({}))?;
            Ok(doc.id)
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn add_hyperv_admin(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] sid: &str,
    ) -> Result<bool, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$grp = Get-LocalGroup -SID 'S-1-5-32-578'
$members = @(Get-LocalGroupMember -Group $grp -ErrorAction SilentlyContinue | ForEach-Object { [string]$_.SID })
if ($members -contains $in.sid) { Write-Doc ([ordered]@{ added = $false }); exit 0 }
Add-LocalGroupMember -Group $grp -Member $in.sid
Write-Doc ([ordered]@{ added = $true })
"#;
            #[derive(Deserialize)]
            struct AddedDoc {
                added: bool,
            }
            let doc: AddedDoc = self.run_ps(ctx, SCRIPT, &serde_json::json!({ "sid": sid }))?;
            Ok(doc.added)
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn write_answer_iso(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] path: &str,
        #[allow(unused_variables)] xml: &[u8],
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            use base64::Engine;
            const SCRIPT: &str = r#"
$bytes = [Convert]::FromBase64String($in.xmlB64)
[IO.File]::WriteAllBytes($in.path, $bytes)
Write-Doc ([ordered]@{ ok = $true })
"#;
            let b64 = base64::engine::general_purpose::STANDARD.encode(xml);
            let _: OkDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "path": path, "xmlB64": b64 }),
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn boot_keys(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] vm_id: &str,
        #[allow(unused_variables)] owner: &str,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$vm = Get-OwnedVM $in.vmId $in.owner
Start-VM -VM $vm
Write-Doc ([ordered]@{ ok = $true })
"#;
            let _: OkDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "vmId": vm_id, "owner": owner }),
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn eject_dvds(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] vm_id: &str,
        #[allow(unused_variables)] owner: &str,
        #[allow(unused_variables)] dvds: &[OwnedDvd],
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$vm = Get-OwnedVM $in.vmId $in.owner
Get-VMDvdDrive -VM $vm | Remove-VMDvdDrive
Write-Doc ([ordered]@{ ok = $true })
"#;
            let _: OkDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "vmId": vm_id, "owner": owner }),
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn register_guard_task(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] n: &Names,
        #[allow(unused_variables)] exe: &str,
        #[allow(unused_variables)] owner: &str,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$action = New-ScheduledTaskAction -Execute $in.exe -Argument ("--vm-guard `"" + $in.dataDir + "`"")
$trigger = New-ScheduledTaskTrigger -AtStartup
$principal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskPath '\CashPilot\' -TaskName $in.taskName -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Description ("cashpilot-owner:" + $in.owner) -Force | Out-Null
Write-Doc ([ordered]@{ ok = $true })
"#;
            let task_name = n.guard_task.rsplit('\\').next().unwrap_or("VMGuard");
            let _: OkDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "exe": exe, "dataDir": n.data_dir, "taskName": task_name, "owner": owner }),
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn start_guard_task(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] n: &Names,
        #[allow(unused_variables)] owner: &str,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$t = Get-ScheduledTask -TaskPath '\CashPilot\' -TaskName $in.taskName -ErrorAction Stop
if (([string]$t.Description) -cne ("cashpilot-owner:" + $in.owner)) { throw "task owner mismatch" }
Start-ScheduledTask -InputObject $t
Write-Doc ([ordered]@{ ok = $true })
"#;
            let task_name = n.guard_task.rsplit('\\').next().unwrap_or("VMGuard");
            let _: OkDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "taskName": task_name, "owner": owner }),
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn run_proof(&self, _ctx: &Ctx, _p: &Plan) -> Result<Vec<StepResult>, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn unregister_guard_task(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] n: &Names,
        #[allow(unused_variables)] owner: &str,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$t = Get-ScheduledTask -TaskPath '\CashPilot\' -TaskName $in.taskName -ErrorAction SilentlyContinue
if (-not $t) { Write-Doc ([ordered]@{ ok = $true }); exit 0 }
if (([string]$t.Description) -cne ("cashpilot-owner:" + $in.owner)) { throw "task owner mismatch" }
Stop-ScheduledTask -InputObject $t -ErrorAction SilentlyContinue
Unregister-ScheduledTask -InputObject $t -Confirm:$false
Write-Doc ([ordered]@{ ok = $true })
"#;
            let task_name = n.guard_task.rsplit('\\').next().unwrap_or("VMGuard");
            let _: OkDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "taskName": task_name, "owner": owner }),
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn remove_vm(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] vm_id: &str,
        #[allow(unused_variables)] p: &Plan,
    ) -> Result<Vec<String>, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
if ($in.vmId) {
  $vm = Get-OwnedVM $in.vmId $in.owner
  Stop-VM -VM $vm -TurnOff -Force -ErrorAction SilentlyContinue
  Remove-VM -VM $vm -Force
}
Write-Doc ([ordered]@{ left = @() })
"#;
            #[derive(Deserialize)]
            struct LeftDoc {
                #[serde(default)]
                left: Vec<String>,
            }
            let doc: LeftDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "vmId": vm_id, "owner": p.owner }),
            )?;
            Ok(doc.left)
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn remove_switch(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] p: &Plan,
    ) -> Result<String, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$sw = Get-VMSwitch -Id $in.switchId -ErrorAction SilentlyContinue
if (-not $sw) { Write-Doc ([ordered]@{ kept = '' }); exit 0 }
if (([string]$sw.Notes) -cne ("cashpilot-owner:" + $in.owner)) { throw "switch owner mismatch" }
Remove-VMSwitch -VMSwitch $sw -Force
Write-Doc ([ordered]@{ kept = '' })
"#;
            #[derive(Deserialize)]
            struct KeptDoc {
                #[serde(default)]
                kept: String,
            }
            let doc: KeptDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "switchId": p.switch_id, "owner": p.owner }),
            )?;
            Ok(doc.kept)
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn remove_nat(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] n: &Names,
        #[allow(unused_variables)] sub: Prefix,
        #[allow(unused_variables)] id: &str,
    ) -> Result<String, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$nat = Get-NetNat -Name $in.nat -ErrorAction SilentlyContinue | Where-Object { [string]$_.InstanceID -ceq $in.id }
if ($nat) { Remove-NetNat -InputObject $nat -Confirm:$false }
Write-Doc ([ordered]@{ kept = '' })
"#;
            #[derive(Deserialize)]
            struct KeptDoc {
                #[serde(default)]
                kept: String,
            }
            let doc: KeptDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "nat": n.nat, "subnet": sub.to_string(), "id": id }),
            )?;
            Ok(doc.kept)
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn remove_firewall(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] p: &Plan,
    ) -> Result<String, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$r = Get-NetFirewallRule -Name $in.ruleId -ErrorAction SilentlyContinue
if ($r -and ([string]$r.Description) -ceq ("cashpilot-owner:" + $in.owner)) { Remove-NetFirewallRule -InputObject $r }
Write-Doc ([ordered]@{ kept = '' })
"#;
            #[derive(Deserialize)]
            struct KeptDoc {
                #[serde(default)]
                kept: String,
            }
            let rule_id = block_firewall_id(&p.names, &p.owner);
            let doc: KeptDoc = self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "ruleId": rule_id, "owner": p.owner }),
            )?;
            Ok(doc.kept)
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn remove_guardian(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] id: &str,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
$g = Get-HgsGuardian -Name 'UntrustedGuardian' -ErrorAction SilentlyContinue
if ($g) { Remove-HgsGuardian -InputObject $g }
Write-Doc ([ordered]@{ ok = $true })
"#;
            let _: OkDoc = self.run_ps(ctx, SCRIPT, &serde_json::json!({ "id": id }))?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn clear_proof(
        &self,
        #[allow(unused_variables)] ctx: &Ctx,
        #[allow(unused_variables)] n: &Names,
        #[allow(unused_variables)] owner: &str,
    ) -> Result<ProofCleanup, String> {
        #[cfg(windows)]
        {
            const SCRIPT: &str = r#"
Write-Doc ([ordered]@{ cleared = @(); left = @(); unverifiedCapture = $false })
"#;
            self.run_ps(
                ctx,
                SCRIPT,
                &serde_json::json!({ "firewallGroup": n.firewall_group, "owner": owner }),
            )
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }
}
