//! Windows host facts and pure derivations (Go `internal/winvm/preflight.go:29-397`
//! and `internal/winvm/probe.go:115-368`).

use crate::engine_state::HostHints;
use crate::time_util::normalize_boot_time;
use crate::wsl_engine::WslDockerEngine;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::io;

/// Tri-state fact: `"unknown"`, `"yes"`, or `"no"` (Go `winvm.Tri`,
/// `internal/winvm/preflight.go:31-37`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tri {
    #[default]
    Unknown,
    Yes,
    No,
}

impl Tri {
    pub fn of(b: bool) -> Self {
        if b { Self::Yes } else { Self::No }
    }

    pub fn from_opt(b: Option<bool>) -> Self {
        match b {
            Some(v) => Self::of(v),
            None => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Yes => "yes",
            Self::No => "no",
        }
    }
}

impl fmt::Display for Tri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub const WSL_READY: &str = "ready";
pub const WSL_MISSING: &str = "missing";
pub const WSL_OUTDATED: &str = "outdated";
pub const WSL_UNKNOWN: &str = "unknown";

/// Oldest WSL package Docker Desktop's WSL 2 backend accepts
/// (Go `winvm.MinWSLVersion`, `internal/winvm/preflight.go:64`).
pub const MIN_WSL_VERSION: &str = "2.1.5";

/// First Windows 11 build (Go `winvm.Windows11Build`, `internal/winvm/preflight.go:68`).
pub const WINDOWS11_BUILD: i32 = 22_000;

pub const BACKEND_WSL: &str = "wsl";
pub const BACKEND_HYPERV: &str = "hyperv";
pub const BACKEND_UNKNOWN: &str = "unknown";

pub const HOST_NOT_WINDOWS: &str = "not-windows";
pub const HOST_ARM: &str = "arm";
pub const HOST_WINDOWS10: &str = "windows-10";
pub const HOST_HOME_EDITION: &str = "home-edition";
pub const HOST_UNKNOWN_EDITION: &str = "unknown-edition";
pub const HOST_UNKNOWN_BUILD: &str = "unknown-build";
pub const HOST_UNKNOWN_ARCH: &str = "unknown-arch";

/// PowerShell CIM probe scripts (Go `internal/winvm/probe.go:144-167`).
pub const CPU_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$o = [ordered]@{}
try {
  $cs = Get-CimInstance -ClassName Win32_ComputerSystem
  $o.hypervisorPresent = $cs.HypervisorPresent
  $o.manufacturer = $cs.Manufacturer
  $o.model = $cs.Model
} catch { }
try { $o.lastBoot = (Get-CimInstance -ClassName Win32_OperatingSystem).LastBootUpTime.ToUniversalTime().ToString('o') } catch { }
try {
  $p = @(Get-CimInstance -ClassName Win32_Processor)[0]
  $o.architecture = $p.Architecture
  $o.firmware = $p.VirtualizationFirmwareEnabled
  $o.slat = $p.SecondLevelAddressTranslationExtensions
} catch { }
$o | ConvertTo-Json -Compress"#;

pub const FEATURE_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$o = [ordered]@{}
try { $f = Get-CimInstance -ClassName Win32_OptionalFeature -Filter "Name='Microsoft-Windows-Subsystem-Linux'"; if ($f) { $o.wslFeature = $f.InstallState } else { $o.wslFeature = 3 } } catch { }
try { $f = Get-CimInstance -ClassName Win32_OptionalFeature -Filter "Name='VirtualMachinePlatform'"; if ($f) { $o.vmpFeature = $f.InstallState } else { $o.vmpFeature = 3 } } catch { }
$o | ConvertTo-Json -Compress"#;

/// Secure VM host eligibility verdict (Go `winvm.HostVerdict`,
/// `internal/winvm/preflight.go:190-193`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostVerdict {
    pub eligible: Tri,
    pub reason: String,
}

/// One reading of this PC (Go `winvm.HostFacts`, `internal/winvm/preflight.go:72-179`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFacts {
    pub os: String,
    pub supported: bool,

    pub build: i32,
    pub ubr: i32,
    pub edition_id: String,

    pub arch: String,

    pub hypervisor_present: Tri,
    #[serde(rename = "virtualizationFirmware")]
    pub firmware: Tri,
    pub slat: Tri,

    pub wsl_feature: Tri,
    pub vm_platform_feature: Tri,
    pub wsl_installed: Tri,
    pub wsl_version: String,

    pub docker_desktop_installed: Tri,
    pub docker_desktop_running: Tri,
    pub docker_desktop_started: Tri,
    pub docker_service: String,
    /// Docker Desktop's own named pipes reason (unserialized, Go `desktopEngineReason`).
    #[serde(skip)]
    pub desktop_engine_reason: String,

    pub user_sid: String,
    pub docker_users_group: Tri,
    pub docker_users_listed: Tri,
    pub docker_users_token: Tri,

    pub restart_pending: Tri,
    pub restart_reasons: Vec<String>,

    pub lanman_server: String,
    pub other_hypervisors: Tri,
    pub other_hypervisor_names: Vec<String>,
    pub manufacturer: String,
    pub model: String,
    pub last_boot: String,
    pub docker_backend: String,

    pub problems: BTreeMap<String, String>,

    pub virtualization: Tri,
    #[serde(rename = "hyperVEdition")]
    pub hyper_v_edition: Tri,
    pub wsl: String,
    pub secure_vm_host: HostVerdict,
    pub is_vm: Tri,
    /// CARRIED F: Docker Engine discovered inside a running WSL2 distribution during
    /// host probes (cached, never scanned inline in `CheckRuntime`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wsl_docker_engine: Option<WslDockerEngine>,
}

impl HostFacts {
    /// Reading where nothing is known yet (Go `unknownFacts`,
    /// `internal/winvm/preflight.go:208-234`).
    pub fn unknown(goos: &str) -> Self {
        Self {
            os: goos.to_owned(),
            arch: "unknown".to_owned(),
            hypervisor_present: Tri::Unknown,
            firmware: Tri::Unknown,
            slat: Tri::Unknown,
            wsl_feature: Tri::Unknown,
            vm_platform_feature: Tri::Unknown,
            wsl_installed: Tri::Unknown,
            docker_desktop_installed: Tri::Unknown,
            docker_desktop_running: Tri::Unknown,
            docker_desktop_started: Tri::Unknown,
            docker_service: "unknown".to_owned(),
            docker_users_group: Tri::Unknown,
            docker_users_listed: Tri::Unknown,
            docker_users_token: Tri::Unknown,
            restart_pending: Tri::Unknown,
            restart_reasons: Vec::new(),
            lanman_server: "unknown".to_owned(),
            other_hypervisors: Tri::Unknown,
            other_hypervisor_names: Vec::new(),
            docker_backend: BACKEND_UNKNOWN.to_owned(),
            problems: BTreeMap::new(),
            is_vm: Tri::Unknown,
            ..Self::default()
        }
    }

    /// Fill the derived fields from the raw ones (Go `derive`,
    /// `internal/winvm/preflight.go:237-243`).
    pub fn derive(&mut self) {
        self.virtualization = virtualization_on(self.hypervisor_present, self.firmware);
        self.hyper_v_edition = hyper_v_edition(&self.edition_id);
        self.wsl = wsl_state(self).to_owned();
        self.secure_vm_host = secure_vm_host(self);
        self.is_vm = virtual_machine(&self.manufacturer, &self.model);
    }

    /// Convert cached facts into [`HostHints`] for engine status classification
    /// (Go `hostHints`, `host_check.go:201-214`).
    pub fn to_host_hints(&self) -> HostHints {
        HostHints {
            docker_installed: self.docker_desktop_installed.as_str().to_owned(),
            docker_started: self.docker_desktop_started.as_str().to_owned(),
            docker_running: self.docker_desktop_running.as_str().to_owned(),
            virtualization: self.virtualization.as_str().to_owned(),
            wsl: self.wsl.clone(),
            wsl_version: self.wsl_version.clone(),
            docker_backend: self.docker_backend.clone(),
            docker_users_listed: self.docker_users_listed.as_str().to_owned(),
            docker_users_token: self.docker_users_token.as_str().to_owned(),
            restart_pending: self.restart_pending.as_str().to_owned(),
        }
    }
}

const VM_MARKERS: [&str; 11] = [
    "virtual machine",
    "vmware",
    "virtualbox",
    "innotek",
    "qemu",
    "kvm",
    "xen",
    "parallels",
    "bochs",
    "amazon ec2",
    "google compute engine",
];

/// Go `virtualMachine`, `internal/winvm/preflight.go:254-265`.
pub fn virtual_machine(manufacturer: &str, model: &str) -> Tri {
    let text = format!("{} {}", manufacturer.trim(), model.trim()).to_ascii_lowercase();
    if text.trim().is_empty() {
        return Tri::Unknown;
    }
    if VM_MARKERS.iter().any(|m| text.contains(m)) {
        return Tri::Yes;
    }
    Tri::No
}

/// Go `virtualizationOn`, `internal/winvm/preflight.go:270-280`.
pub fn virtualization_on(hypervisor: Tri, firmware: Tri) -> Tri {
    if hypervisor == Tri::Yes || firmware == Tri::Yes {
        Tri::Yes
    } else if hypervisor == Tri::No && firmware == Tri::No {
        Tri::No
    } else {
        Tri::Unknown
    }
}

/// Go `HyperVEdition`, `internal/winvm/preflight.go:286-302`.
pub fn hyper_v_edition(edition_id: &str) -> Tri {
    let id = edition_id.trim().to_ascii_lowercase();
    if id.is_empty() {
        return Tri::Unknown;
    }
    for prefix in ["core", "cloud"] {
        if id.starts_with(prefix) {
            return Tri::No;
        }
    }
    for prefix in [
        "professional",
        "education",
        "enterprise",
        "iotenterprise",
        "server",
    ] {
        if id.starts_with(prefix) {
            return Tri::Yes;
        }
    }
    Tri::Unknown
}

/// Go `wslState`, `internal/winvm/preflight.go:313-336`.
pub fn wsl_state(f: &HostFacts) -> &'static str {
    if f.vm_platform_feature == Tri::No {
        return WSL_MISSING;
    }
    match f.wsl_installed {
        Tri::No => {
            if f.wsl_feature == Tri::Yes || f.vm_platform_feature == Tri::Yes {
                WSL_OUTDATED
            } else if f.wsl_feature == Tri::No {
                WSL_MISSING
            } else {
                WSL_UNKNOWN
            }
        }
        Tri::Yes => {
            if f.wsl_version.is_empty() {
                WSL_UNKNOWN
            } else if version_less(&f.wsl_version, MIN_WSL_VERSION) {
                WSL_OUTDATED
            } else {
                WSL_READY
            }
        }
        Tri::Unknown => WSL_UNKNOWN,
    }
}

/// Go `secureVMHost`, `internal/winvm/preflight.go:341-363`.
pub fn secure_vm_host(f: &HostFacts) -> HostVerdict {
    if f.os != "windows" {
        return HostVerdict {
            eligible: Tri::No,
            reason: HOST_NOT_WINDOWS.to_owned(),
        };
    }
    if f.arch == "arm64" || f.arch == "arm" {
        return HostVerdict {
            eligible: Tri::No,
            reason: HOST_ARM.to_owned(),
        };
    }
    if f.build > 0 && f.build < WINDOWS11_BUILD {
        return HostVerdict {
            eligible: Tri::No,
            reason: HOST_WINDOWS10.to_owned(),
        };
    }
    if f.hyper_v_edition == Tri::No {
        return HostVerdict {
            eligible: Tri::No,
            reason: HOST_HOME_EDITION.to_owned(),
        };
    }
    if f.arch != "x64" {
        return HostVerdict {
            eligible: Tri::Unknown,
            reason: HOST_UNKNOWN_ARCH.to_owned(),
        };
    }
    if f.build == 0 {
        return HostVerdict {
            eligible: Tri::Unknown,
            reason: HOST_UNKNOWN_BUILD.to_owned(),
        };
    }
    if f.hyper_v_edition != Tri::Yes {
        return HostVerdict {
            eligible: Tri::Unknown,
            reason: HOST_UNKNOWN_EDITION.to_owned(),
        };
    }
    HostVerdict {
        eligible: Tri::Yes,
        reason: String::new(),
    }
}

/// Go `archName`, `internal/winvm/preflight.go:366-378`.
pub fn arch_name(code: i32) -> &'static str {
    match code {
        0 => "x86",
        5 => "arm",
        9 => "x64",
        12 => "arm64",
        _ => "unknown",
    }
}

/// Go `machineArch`, `internal/winvm/probe.go:196-208`.
pub fn machine_arch(machine: u16) -> &'static str {
    match machine {
        0x8664 => "x64",
        0xAA64 => "arm64",
        0x014C => "x86",
        0x01C4 => "arm",
        _ => "unknown",
    }
}

/// Go `versionLess`, `internal/winvm/preflight.go:382-397`.
pub fn version_less(a: &str, b: &str) -> bool {
    let pa: Vec<&str> = a.split('.').collect();
    let pb: Vec<&str> = b.split('.').collect();
    let len = pa.len().max(pb.len());
    for i in 0..len {
        let x: i64 = pa.get(i).and_then(|s| s.parse().ok()).unwrap_or(0);
        let y: i64 = pb.get(i).and_then(|s| s.parse().ok()).unwrap_or(0);
        if x != y {
            return x < y;
        }
    }
    false
}

/// Decoded CIM JSON answer from `CPU_SCRIPT` or `FEATURE_SCRIPT`
/// (Go `cimFacts`, `internal/winvm/probe.go:169-179`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CimFacts {
    pub hypervisor_present: Option<bool>,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub last_boot: Option<String>,
    pub architecture: Option<i32>,
    pub firmware: Option<bool>,
    pub slat: Option<bool>,
    pub wsl_feature: Option<i32>,
    pub vmp_feature: Option<i32>,
}

impl CimFacts {
    /// Apply decoded CIM facts into `HostFacts`, letting native processor facts win
    /// (Go `cimFacts.apply`, `internal/winvm/probe.go:221-251`).
    pub fn apply(&self, f: &mut HostFacts) {
        if let Some(v) = self.hypervisor_present {
            f.hypervisor_present = Tri::of(v);
        }
        if let Some(ref m) = self.manufacturer {
            f.manufacturer = m.trim().to_owned();
        }
        if let Some(ref m) = self.model {
            f.model = m.trim().to_owned();
        }
        if let Some(ref lb) = self.last_boot {
            f.last_boot = normalize_boot_time(lb);
        }
        if let Some(v) = self.firmware
            && f.firmware == Tri::Unknown
        {
            f.firmware = Tri::of(v);
        }
        if let Some(v) = self.slat
            && f.slat == Tri::Unknown
        {
            f.slat = Tri::of(v);
        }
        if let Some(code) = self.architecture
            && f.arch == "unknown"
        {
            f.arch = arch_name(code).to_owned();
        }
        if let Some(state) = self.wsl_feature {
            f.wsl_feature = feature_state(Some(state));
        }
        if let Some(state) = self.vmp_feature {
            f.vm_platform_feature = feature_state(Some(state));
        }
    }
}

/// Apply native processor probe results (Go `processorFacts`,
/// `internal/winvm/probe.go:183-191`).
pub fn apply_processor_facts(f: &mut HostFacts, machine: u16, firmware: bool, slat: bool) {
    let a = machine_arch(machine);
    if a != "unknown" {
        f.arch = a.to_owned();
    }
    f.firmware = Tri::of(firmware);
    f.slat = Tri::of(slat);
}

/// Decode `CPU_SCRIPT` or `FEATURE_SCRIPT` JSON output (Go `parseCIM`,
/// `internal/winvm/probe.go:213-219`), replacing invalid OEM-code-page bytes
/// lossily the way Go's `encoding/json` does (m6).
pub fn parse_cim(out: &[u8]) -> Result<CimFacts, String> {
    let lossy = String::from_utf8_lossy(out);
    let trimmed = lossy.trim();
    serde_json::from_str::<CimFacts>(trimmed)
        .map_err(|e| format!("could not read the CIM answer: {e}"))
}

/// Go `featureState`, `internal/winvm/probe.go:346-357`.
pub fn feature_state(state: Option<i32>) -> Tri {
    match state {
        Some(1) => Tri::Yes,
        Some(2 | 3) => Tri::No,
        _ => Tri::Unknown,
    }
}

/// Go `settingsFileFound`, `internal/winvm/probe.go:119-136`.
pub fn settings_file_found(stat_results: &[Result<(), io::ErrorKind>]) -> Tri {
    if stat_results.is_empty() {
        return Tri::Unknown;
    }
    let mut absent = true;
    for res in stat_results {
        match res {
            Ok(()) => return Tri::Yes,
            Err(io::ErrorKind::NotFound) => {}
            Err(_) => absent = false,
        }
    }
    if absent { Tri::No } else { Tri::Unknown }
}

/// Go `restartPending`, `internal/winvm/probe.go:278-288`.
pub fn restart_pending(reasons: &[String], certain: bool) -> Tri {
    if reasons.iter().any(|r| r == "cbs" || r == "windows-update") {
        return Tri::Yes;
    }
    if certain { Tri::No } else { Tri::Unknown }
}

/// Go `startTypeName`, `internal/winvm/probe.go:293-303`.
pub fn start_type_name(start_type: u32) -> &'static str {
    match start_type {
        0..=2 => "auto",
        3 => "manual",
        4 => "disabled",
        _ => "unknown",
    }
}

/// Go `otherHypervisors`, `internal/winvm/probe.go:307-322`.
pub fn other_hypervisors(virtual_box: Tri, vmware: Tri) -> (Tri, Vec<String>) {
    let mut names = Vec::new();
    if virtual_box == Tri::Yes {
        names.push("VirtualBox".to_owned());
    }
    if vmware == Tri::Yes {
        names.push("VMware".to_owned());
    }
    if !names.is_empty() {
        return (Tri::Yes, names);
    }
    if virtual_box == Tri::No && vmware == Tri::No {
        return (Tri::No, names);
    }
    (Tri::Unknown, names)
}

/// Read which engine a Docker Desktop settings file chooses, matching JSON keys
/// case-insensitively like Go `encoding/json` (`settings.json` has `"wslEngineEnabled"`,
/// `settings-store.json` has `"WslEngineEnabled"`)
/// (Go `dockerBackend`, `internal/winvm/probe.go:333-342`).
pub fn docker_backend(data: &[u8]) -> &'static str {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_slice::<serde_json::Value>(data)
    else {
        return BACKEND_UNKNOWN;
    };
    for (k, v) in map {
        if k.eq_ignore_ascii_case("wslEngineEnabled") {
            return match v.as_bool() {
                Some(true) => BACKEND_WSL,
                Some(false) => BACKEND_HYPERV,
                None => BACKEND_UNKNOWN,
            };
        }
    }
    BACKEND_UNKNOWN
}

/// Extract the first dotted version (`\d+\.\d+\.\d+(?:\.\d+)?`) from `wsl --version`
/// output, dropping NUL bytes from UTF-16LE output first
/// (Go `parseWSLVersion`, `internal/winvm/probe.go:359-368`).
pub fn parse_wsl_version(out: &[u8]) -> String {
    let clean: Vec<u8> = out.iter().copied().filter(|&b| b != 0).collect();
    let s = String::from_utf8_lossy(&clean);
    let bytes = s.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    while i < n {
        if bytes[i].is_ascii_digit() {
            let start = i;
            let mut groups = 0usize;
            let mut j = i;
            while j < n && bytes[j].is_ascii_digit() {
                while j < n && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                groups += 1;
                if groups == 4 {
                    break;
                }
                if j + 1 < n && bytes[j] == b'.' && bytes[j + 1].is_ascii_digit() {
                    j += 1;
                } else {
                    break;
                }
            }
            if groups >= 3 {
                return s[start..j].to_owned();
            }
            i = j;
        } else {
            i += 1;
        }
    }
    String::new()
}
