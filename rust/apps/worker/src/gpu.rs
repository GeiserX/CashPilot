//! GPU grant selection, host sysfs probing, and Docker kwargs (`app/gpu.py`).

use std::{collections::BTreeMap, path::Path};

use serde_json::{Map, Value, json};

use crate::{guards, i18n::t, state::WorkerState};

pub const ENV_PREFIX: &str = "NVIDIA_";
pub const VOID_ENV_KEY: &str = "NVIDIA_VISIBLE_DEVICES";
pub const VOID_ENV_VAL: &str = "void";
pub const KFD: &str = "/dev/kfd";
pub const RENDER_NODE_CEILING: [&str; 8] = [
    "/dev/dri/renderD128",
    "/dev/dri/renderD129",
    "/dev/dri/renderD130",
    "/dev/dri/renderD131",
    "/dev/dri/renderD132",
    "/dev/dri/renderD133",
    "/dev/dri/renderD134",
    "/dev/dri/renderD135",
];

const TOOLKIT_URL: &str =
    "https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuGrant {
    pub vendor: String,
    pub count_all: bool,
    pub rocm: bool,
}

impl GpuGrant {
    pub fn to_json(&self) -> Value {
        json!({
            "vendor": self.vendor,
            "count": if self.count_all { json!("all") } else { json!(1) },
            "rocm": self.rocm,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct HostGpus {
    pub conclusive: bool,
    pub reason: Option<String>,
    pub vendors: BTreeMap<String, Vec<String>>,
    pub kfd: bool,
}

#[derive(Debug, Clone, Default)]
pub struct GpuDockerArgs {
    pub device_requests: Vec<Value>,
    pub devices: Vec<String>,
}

fn vendor_label(vendor: &str) -> &'static str {
    match vendor {
        "nvidia" => "NVIDIA",
        "amd" => "AMD",
        "intel" => "Intel",
        _ => "GPU",
    }
}

/// Parse `docker.gpu` from a catalog service entry (`gpu.spec_of`).
pub fn spec_of(svc: Option<&Value>) -> Option<GpuGrant> {
    let block = svc?.get("docker")?.get("gpu")?.as_object()?;
    let vendor = block.get("vendor").and_then(Value::as_str)?;
    if !matches!(vendor, "nvidia" | "amd" | "intel") {
        return None;
    }
    let count_all = match block.get("count") {
        None => false,
        Some(Value::String(s)) if s == "all" => true,
        Some(Value::Number(n)) if n.as_i64() == Some(1) => false,
        _ => return None,
    };
    let rocm = block.get("rocm").and_then(Value::as_bool) == Some(true);
    Some(GpuGrant {
        vendor: vendor.to_owned(),
        count_all,
        rocm,
    })
}

/// The GPU grant the worker's own catalog gives `slug` (`gpu.grant`).
pub fn grant(state: &WorkerState, slug: &str) -> Option<GpuGrant> {
    if slug.is_empty() || slug.starts_with("custom-") {
        return None;
    }
    spec_of(guards::service_data(state, slug))
}

/// All catalog GPU grants for the heartbeat's `system_info.gpu_grants`.
pub fn catalog_grants(state: &WorkerState) -> Map<String, Value> {
    let mut out = Map::new();
    for svc in state.catalog.services() {
        let slug = svc.slug();
        if slug.starts_with("custom-") {
            continue;
        }
        if let Some(g) = spec_of(Some(svc.data())) {
            out.insert(slug.to_owned(), g.to_json());
        }
    }
    out
}

fn read_sysfs_attr(path: &Path) -> std::io::Result<String> {
    let text = std::fs::read_to_string(path)?;
    let trimmed = text.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("empty sysfs attribute {}", path.display()),
        ));
    }
    Ok(trimmed)
}

fn render_number(path: &str) -> u32 {
    path.rsplit_once("renderD")
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(u32::MAX)
}

pub fn local_endpoint(docker_host: &str) -> bool {
    let host = docker_host.trim().to_ascii_lowercase();
    host.is_empty()
        || host.starts_with("unix://")
        || host
            .strip_prefix("npipe:")
            .is_some_and(|rest| rest.trim_start_matches('/').starts_with("./pipe/"))
}

/// True when the Linux kernel release string indicates WSL2 (`"microsoft"`).
pub fn is_wsl_release(osrelease: &Path) -> bool {
    std::fs::read_to_string(osrelease).is_ok_and(|s| s.to_ascii_lowercase().contains("microsoft"))
}

/// Probe host GPUs from Linux sysfs (`gpu.host_gpus`).
pub fn host_gpus(sysfs: &Path, docker_host: &str) -> HostGpus {
    host_gpus_with_osrelease(sysfs, docker_host, Path::new("/proc/sys/kernel/osrelease"))
}

/// Probe host GPUs with an explicit `osrelease` path (used for WSL2 detection and testing).
pub fn host_gpus_with_osrelease(sysfs: &Path, docker_host: &str, osrelease: &Path) -> HostGpus {
    if !cfg!(target_os = "linux") {
        return HostGpus {
            conclusive: false,
            reason: Some(format!(
                "GPU detection is not implemented for {}; this says nothing about whether one exists",
                std::env::consts::OS
            )),
            ..Default::default()
        };
    }
    if !local_endpoint(docker_host) {
        return HostGpus {
            conclusive: false,
            reason: Some(
                "the worker reaches Docker through a network endpoint, so Docker may run on another machine, whose GPUs CashPilotClub cannot read".to_owned(),
            ),
            ..Default::default()
        };
    }
    if is_wsl_release(osrelease) {
        return HostGpus {
            conclusive: false,
            reason: Some(
                "Docker Desktop on WSL2 forwards the host's GPU through a virtual adapter that sysfs does not list; this says nothing about whether one exists".to_owned(),
            ),
            ..Default::default()
        };
    }
    let vendor_by_pci = |pci: &str| match pci {
        "0x10de" => Some("nvidia"),
        "0x1002" => Some("amd"),
        "0x8086" => Some("intel"),
        _ => None,
    };
    let mut vendors: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let pci_dir = sysfs.join("bus/pci/devices");
    let entries = match std::fs::read_dir(&pci_dir) {
        Ok(e) => e,
        Err(exc) => {
            return HostGpus {
                conclusive: false,
                reason: Some(format!(
                    "this machine's GPU devices could not be read ({exc})"
                )),
                ..Default::default()
            };
        }
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return HostGpus {
                conclusive: false,
                reason: Some("this machine's GPU devices could not be read".to_owned()),
                ..Default::default()
            };
        };
        let path = entry.path();
        let Ok(cls) = read_sysfs_attr(&path.join("class")) else {
            return HostGpus {
                conclusive: false,
                reason: Some("this machine's GPU devices could not be read".to_owned()),
                ..Default::default()
            };
        };
        if !cls.starts_with("0x03") {
            continue;
        }
        let Ok(v) = read_sysfs_attr(&path.join("vendor")) else {
            return HostGpus {
                conclusive: false,
                reason: Some("this machine's GPU devices could not be read".to_owned()),
                ..Default::default()
            };
        };
        if let Some(name) = vendor_by_pci(&v) {
            vendors.entry(name.to_owned()).or_default();
        }
    }
    match std::fs::read_dir(sysfs.join("class/drm")) {
        Ok(nodes) => {
            for node in nodes.flatten() {
                let name = node.file_name().to_string_lossy().into_owned();
                if !name.starts_with("renderD") {
                    continue;
                }
                if let Ok(v) = read_sysfs_attr(&node.path().join("device/vendor"))
                    && let Some(vendor) = vendor_by_pci(&v)
                {
                    vendors
                        .entry(vendor.to_owned())
                        .or_default()
                        .push(format!("/dev/dri/{name}"));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(exc) => {
            return HostGpus {
                conclusive: false,
                reason: Some(format!(
                    "this machine's GPU devices could not be read ({exc})"
                )),
                ..Default::default()
            };
        }
    }
    for nodes in vendors.values_mut() {
        nodes.sort_by_key(|p| render_number(p));
    }
    let kfd = match std::fs::metadata(sysfs.join("class/kfd/kfd")) {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(exc) => {
            return HostGpus {
                conclusive: false,
                reason: Some(format!(
                    "this machine's GPU devices could not be read ({exc})"
                )),
                ..Default::default()
            };
        }
    };
    HostGpus {
        conclusive: true,
        reason: None,
        vendors,
        kfd,
    }
}

fn describe(host: &HostGpus) -> String {
    let names: Vec<&str> = ["nvidia", "amd", "intel"]
        .into_iter()
        .filter(|v| host.vendors.contains_key(*v))
        .map(vendor_label)
        .collect();
    if names.is_empty() {
        "no GPU".to_owned()
    } else {
        names.join(", ")
    }
}

/// Why `host` cannot honour `grant`, or `None` (`gpu.missing`).
pub fn missing(grant: &GpuGrant, host: &HostGpus) -> Option<String> {
    if !host.conclusive {
        return None;
    }
    let label = vendor_label(&grant.vendor);
    let Some(nodes) = host.vendors.get(&grant.vendor) else {
        return Some(format!(
            "This machine has no {label} GPU CashPilotClub can pass in (it sees: {}).",
            describe(host)
        ));
    };
    if grant.vendor != "nvidia"
        && !nodes
            .iter()
            .any(|n| RENDER_NODE_CEILING.contains(&n.as_str()))
    {
        return Some(format!(
            "This machine's {label} GPU has no render node CashPilotClub can pass in (/dev/dri/renderD128 to renderD135): its driver is not loaded, or the machine has more GPUs than CashPilotClub passes in."
        ));
    }
    if grant.rocm && !host.kfd {
        return Some(format!(
            "This machine's {label} GPU has no {KFD}: the ROCm driver (amdgpu with KFD) is not loaded."
        ));
    }
    None
}

/// Docker device_requests and devices for `grant` (`gpu.docker_kwargs`).
pub fn docker_kwargs(grant: Option<&GpuGrant>, host: &HostGpus) -> Result<GpuDockerArgs, String> {
    let Some(g) = grant else {
        return Ok(GpuDockerArgs::default());
    };
    if g.vendor == "nvidia" {
        if let Some(problem) = missing(g, host) {
            return Err(problem);
        }
        let count = if g.count_all { -1 } else { 1 };
        return Ok(GpuDockerArgs {
            device_requests: vec![json!({
                "Driver": "nvidia",
                "Count": count,
                "DeviceIDs": [],
                "Capabilities": [["gpu"]],
                "Options": {},
            })],
            devices: Vec::new(),
        });
    }
    if let Some(problem) = missing(g, host) {
        return Err(problem);
    }
    if !host.conclusive {
        return Err(t(
            "err.gpu.cashpilot_could_not_read_machine",
            json!({
                "reason": host.reason.as_deref().unwrap_or("no reason given"),
                "vendor_names": vendor_label(&g.vendor),
            }),
        ));
    }
    let nodes: Vec<&str> = host
        .vendors
        .get(&g.vendor)
        .into_iter()
        .flatten()
        .map(String::as_str)
        .filter(|n| RENDER_NODE_CEILING.contains(n))
        .collect();
    let picked = if g.count_all {
        nodes
    } else {
        nodes.into_iter().take(1).collect()
    };
    let mut devices: Vec<String> = picked.into_iter().map(|n| format!("{n}:{n}:rwm")).collect();
    if g.rocm {
        devices.push(format!("{KFD}:{KFD}:rwm"));
    }
    Ok(GpuDockerArgs {
        device_requests: Vec::new(),
        devices,
    })
}

/// Env stamped on every container: `NVIDIA_VISIBLE_DEVICES=void` unless it holds an NVIDIA grant.
pub fn env_for(grant: Option<&GpuGrant>) -> Option<(&'static str, &'static str)> {
    if grant.is_some_and(|g| g.vendor == "nvidia") {
        None
    } else {
        Some((VOID_ENV_KEY, VOID_ENV_VAL))
    }
}

/// What to do about a GPU error Docker gives at start (`gpu.failure_hint`).
pub fn failure_hint(reason: &str) -> String {
    if reason.contains(r#"could not select device driver "nvidia""#)
        || reason.contains("failed to discover GPU vendor from CDI")
    {
        return format!(
            " This host's Docker cannot pass NVIDIA GPUs into containers: the NVIDIA Container Toolkit is missing, or Docker was not restarted after it was installed. Install it ({TOOLKIT_URL}), run `sudo nvidia-ctk runtime configure --runtime=docker && sudo systemctl restart docker`, then deploy again."
        );
    }
    if reason.contains("error gathering device information while adding custom device") {
        if reason.contains(KFD) {
            return format!(
                " {KFD} is missing on this host: the ROCm driver (amdgpu with KFD) is not loaded."
            );
        }
        if reason.contains("/dev/dri/") {
            return " That render node is gone from this host since CashPilotClub read it: a driver update or a reboot can number them again. Deploy again.".to_owned();
        }
    }
    String::new()
}
