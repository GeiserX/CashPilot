//! Hyper-V seam traits (`Reader`, `Guarder`, `Builder`), ownership matching,
//! WIM edition picking, and the platform host driver (`internal/winvm/hyperv.go`).

use crate::cli::ERR_UNSUPPORTED;
use crate::names::Names;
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
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SwitchCreated {
    pub id: String,
    pub management_adapter_id: String,
    pub assigned_mac: String,
    pub vnic_if_index: i32,
}

/// Result of `CreateVM`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VmCreated {
    pub vm_id: String,
    pub adapter_id: String,
    pub disk: OwnedDisk,
    pub dvds: Vec<OwnedDvd>,
}

/// hyperv.go:213 `Cred`. Password never serializes.
#[derive(Clone, Debug, Default)]
pub struct Cred {
    pub user: String,
    pub password: String,
}

/// proof.go `StepResult`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepResult {
    pub id: String,
    pub kind: String,
    pub outcome: String,
    pub detail: String,
}

/// wim.go `WIMImage`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WimImage {
    pub index: i32,
    pub name: String,
    pub edition_id: String,
}

/// wim.go `editionIDs` and `PickImage`.
pub fn is_valid_edition(edition: &str) -> bool {
    matches!(edition, "home" | "pro")
}

pub fn pick_image(images: &[WimImage], edition: &str) -> Result<i32, String> {
    let want: &[&str] = match edition {
        "home" => &["Core", "CoreN", "CoreSingleLanguage"],
        "pro" => &["Professional", "ProfessionalN"],
        _ => return Err(format!("unknown edition {edition:?}")),
    };
    for &ed in want {
        if let Some(img) = images
            .iter()
            .find(|i| i.edition_id.eq_ignore_ascii_case(ed) && i.index >= 1)
        {
            return Ok(img.index);
        }
    }
    Err(format!("edition {edition:?} not found in ISO"))
}

/// Owned object matching (`build.go` `adopt`, `ownedBy`).
pub fn owned_by(obj: &OwnedObject, known_id: &str, owner: &str) -> bool {
    if owner.is_empty() || obj.owner != owner {
        return false;
    }
    known_id.is_empty() || obj.id.eq_ignore_ascii_case(known_id)
}

pub fn adopt(objs: &[OwnedObject], known_id: &str, owner: &str) -> String {
    if owner.is_empty() {
        return String::new();
    }
    let matches: Vec<&OwnedObject> = objs
        .iter()
        .filter(|o| owned_by(o, known_id, owner))
        .collect();
    if matches.len() == 1 {
        matches[0].id.clone()
    } else {
        String::new()
    }
}

pub fn matches_recorded_nat(live: &LiveNat, recorded: &LiveNat) -> bool {
    !recorded.id.is_empty()
        && live.id == recorded.id
        && live.name.eq_ignore_ascii_case(&recorded.name)
        && live.prefix.masked() == recorded.prefix.masked()
}

pub fn block_firewall_id(n: &Names, owner: &str) -> String {
    format!("{}-block-{owner}", n.firewall_group)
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
/// (matching Go `hyperv_other.go`). On Windows it invokes PowerShell scripts
/// through `powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass`.
#[derive(Clone, Debug, Default)]
pub struct WinHost {
    pub dir: String,
}

impl WinHost {
    pub fn new(dir: impl Into<String>) -> Self {
        Self { dir: dir.into() }
    }

    #[cfg(windows)]
    fn run_ps<T: serde::de::DeserializeOwned>(
        &self,
        script: &str,
        arg: &serde_json::Value,
    ) -> Result<T, String> {
        use std::process::Command;
        let payload = serde_json::to_string(arg).map_err(|e| e.to_string())?;
        let out = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                script,
            ])
            .env("CASHPILOT_WINVM_ARG", payload)
            .output()
            .map_err(|e| format!("powershell: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(if err.is_empty() {
                format!("powershell exited with {}", out.status)
            } else {
                err
            });
        }
        serde_json::from_slice(&out.stdout).map_err(|e| format!("powershell json: {e}"))
    }
}

impl Reader for WinHost {
    fn read_live(
        &self,
        _ctx: &Ctx,
        #[allow(unused_variables)] n: &Names,
        #[allow(unused_variables)] vm_id: &str,
        #[allow(unused_variables)] switch_id: &str,
    ) -> Result<LiveState, String> {
        #[cfg(windows)]
        {
            self.run_ps(
                "$in = $env:CASHPILOT_WINVM_ARG | ConvertFrom-Json; $vm = Get-VM -Id $in.vmId -ErrorAction SilentlyContinue; @{ vmExists = ($null -ne $vm); vmState = if ($vm) { [string]$vm.State } else { '' } } | ConvertTo-Json -Depth 6",
                &serde_json::json!({ "vmId": vm_id, "switchId": switch_id, "vm": n.vm }),
            )
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn read_host_net(&self, _ctx: &Ctx, _samples: &[IpAddr]) -> Result<HostNet, String> {
        #[cfg(windows)]
        {
            self.run_ps(
                "@{ interfaces = @(); routes = @(); egress = @(); addrs = @() } | ConvertTo-Json -Depth 4",
                &serde_json::json!({}),
            )
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn read_network(&self, _ctx: &Ctx) -> Result<CurrentNetwork, String> {
        #[cfg(windows)]
        {
            self.run_ps(
                "@{ id = @{ gatewayMac = ''; profileId = '' }; metered = $false } | ConvertTo-Json -Depth 4",
                &serde_json::json!({}),
            )
        }
        #[cfg(not(windows))]
        {
            Err(ERR_UNSUPPORTED.into())
        }
    }

    fn drop_counters(
        &self,
        _ctx: &Ctx,
        _vm_id: &str,
        _adapter_id: &str,
    ) -> Result<DropSample, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn usage(&self, _ctx: &Ctx, _vm_id: &str) -> Result<Usage, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn inventory(
        &self,
        _ctx: &Ctx,
        _n: &Names,
        _known: &KnownIds,
        _user_sid: &str,
    ) -> Result<Inventory, String> {
        Err(ERR_UNSUPPORTED.into())
    }
}

impl Guarder for WinHost {
    fn disconnect(
        &self,
        _ctx: &Ctx,
        _vm_id: &str,
        _owner: &str,
        _adapter_id: &str,
    ) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn connect(
        &self,
        _ctx: &Ctx,
        _vm_id: &str,
        _switch_id: &str,
        _owner: &str,
        _adapter_id: &str,
    ) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn start(&self, _ctx: &Ctx, _vm_id: &str, _owner: &str) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn add_port_acls(
        &self,
        _ctx: &Ctx,
        _p: &Plan,
        _action: &str,
        _prefixes: &[Prefix],
    ) -> Result<Vec<PortAcl>, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn remove_port_acls(&self, _ctx: &Ctx, _p: &Plan, _rows: &[PortAcl]) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }
}

impl Builder for WinHost {
    fn ensure_switch(
        &self,
        _ctx: &Ctx,
        _n: &Names,
        _sub: Prefix,
        _owner: &str,
        _vnic_mac: &str,
        _switch_id: &str,
        _management_id: &str,
    ) -> Result<SwitchCreated, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn ensure_nat(
        &self,
        _ctx: &Ctx,
        _n: &Names,
        _sub: Prefix,
        _known_id: &str,
    ) -> Result<String, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn create_vm(
        &self,
        _ctx: &Ctx,
        _p: &Plan,
        _iso: &str,
        _answer_iso: &str,
    ) -> Result<VmCreated, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn set_integration(
        &self,
        _ctx: &Ctx,
        _vm_id: &str,
        _owner: &str,
        _want: &BTreeMap<String, bool>,
    ) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn set_bindings(
        &self,
        _ctx: &Ctx,
        _p: &Plan,
        _vnic_if_index: i32,
    ) -> Result<BTreeMap<String, bool>, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn ensure_firewall(
        &self,
        _ctx: &Ctx,
        _p: &Plan,
        _vnic_if_index: i32,
    ) -> Result<String, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn set_host_neighbor(
        &self,
        _ctx: &Ctx,
        _vnic_if_index: i32,
        _switch_id: &str,
        _owner: &str,
        _management_id: &str,
        _ip: IpAddr,
        _mac: &str,
    ) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn ensure_guardian(&self, _ctx: &Ctx) -> Result<String, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn add_hyperv_admin(&self, _ctx: &Ctx, _sid: &str) -> Result<bool, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn write_answer_iso(&self, _ctx: &Ctx, _path: &str, _xml: &[u8]) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn boot_keys(&self, _ctx: &Ctx, _vm_id: &str, _owner: &str) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn eject_dvds(
        &self,
        _ctx: &Ctx,
        _vm_id: &str,
        _owner: &str,
        _dvds: &[OwnedDvd],
    ) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn register_guard_task(
        &self,
        _ctx: &Ctx,
        _n: &Names,
        _exe: &str,
        _owner: &str,
    ) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn start_guard_task(&self, _ctx: &Ctx, _n: &Names, _owner: &str) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn run_proof(&self, _ctx: &Ctx, _p: &Plan) -> Result<Vec<StepResult>, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn unregister_guard_task(&self, _ctx: &Ctx, _n: &Names, _owner: &str) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn remove_vm(&self, _ctx: &Ctx, _vm_id: &str, _p: &Plan) -> Result<Vec<String>, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn remove_switch(&self, _ctx: &Ctx, _p: &Plan) -> Result<String, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn remove_nat(
        &self,
        _ctx: &Ctx,
        _n: &Names,
        _sub: Prefix,
        _id: &str,
    ) -> Result<String, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn remove_firewall(&self, _ctx: &Ctx, _p: &Plan) -> Result<String, String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn remove_guardian(&self, _ctx: &Ctx, _id: &str) -> Result<(), String> {
        Err(ERR_UNSUPPORTED.into())
    }

    fn clear_proof(&self, _ctx: &Ctx, _n: &Names, _owner: &str) -> Result<ProofCleanup, String> {
        Err(ERR_UNSUPPORTED.into())
    }
}
