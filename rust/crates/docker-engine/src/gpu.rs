//! Host GPU detection and grant validation for miners (R42).
//!
//! Mirrors Go `internal/runtime/gpu.go` and `internal/runtime/runtime.go:1942`:
//! - NVIDIA grants become Docker `DeviceRequests` (`driver: "nvidia"`, default `Count: 1`,
//!   or `-1` only when `all: true`), capability `"gpu"`.
//! - AMD and Intel grants bind only that vendor's DRM render nodes inside `RENDER_NODE_CEILING`
//!   (`/dev/dri/renderD128`..`135`), never `card*` display control nodes. ROCm also binds `/dev/kfd`.
//! - Every container without an NVIDIA grant refuses user-supplied `NVIDIA_*` env vars and
//!   receives `NVIDIA_VISIBLE_DEVICES=void`.
//! - Host device allowlist (`is_allowed_device`) permits only `/dev/net/tun`.

use cashpilot_desktop_app::ContainerError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::RwLock;

/// The language of the GPU messages below. Go reads them through `i18n.T`, which follows
/// the window's current language; the app sets this one when its language changes.
/// Empty reads as English.
static LOCALE: RwLock<String> = RwLock::new(String::new());

/// Set the language of the GPU messages (Go `i18n.T`'s current language).
pub fn set_locale(locale: &str) {
    *LOCALE.write().unwrap_or_else(|e| e.into_inner()) = locale.to_owned();
}

/// Go's message `key` in the current language, with English as the fallback.
fn tr(key: &str, args: &[(&str, &str)]) -> String {
    let locale = LOCALE.read().unwrap_or_else(|e| e.into_inner()).clone();
    let locale = if locale.trim().is_empty() {
        "en"
    } else {
        locale.as_str()
    };
    cashpilot_desktop_app::i18n::t(locale, key, args)
}

/// Where Go sends a user who needs the NVIDIA Container Toolkit (`gpu.go:55`).
const TOOLKIT_URL: &str =
    "https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html";
/// The command Go's NVIDIA hint names (`gpu.go:60`).
const TOOLKIT_COMMAND: &str =
    "`sudo nvidia-ctk runtime configure --runtime=docker && sudo systemctl restart docker`";

/// Exact device path for AMD ROCm kernel fusion driver.
pub const KFD_DEVICE: &str = "/dev/kfd";

/// Environment variable stamped to `"void"` on every non-NVIDIA-grant container.
pub const NVIDIA_VISIBLE_DEVICES: &str = "NVIDIA_VISIBLE_DEVICES";

/// Environment variable value that hides all NVIDIA GPUs from CUDA images.
pub const NVIDIA_VISIBLE_VOID: &str = "void";

/// Prefix of NVIDIA GPU environment variables refused on non-NVIDIA containers.
pub const GPU_ENV_PREFIX: &str = "NVIDIA_";

/// Supported GPU vendor identifiers in canonical display order.
pub const GPU_VENDORS: &[&str] = &["nvidia", "amd", "intel"];

/// Catalog GPU requirement parsed from `docker.gpu` (matches Go `internal/catalog/gpu.go:25-29`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuGrant {
    pub vendor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rocm: Option<bool>,
}

impl GpuGrant {
    /// Whether this grant requests all GPUs (`count: "all"`).
    pub fn is_all(&self) -> bool {
        self.count
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("all"))
    }

    /// Requested NVIDIA GPU count (`-1` for `"all"`, otherwise `1` matching Go `internal/catalog/gpu.go:34`).
    pub fn nvidia_count(&self) -> i64 {
        if self.is_all() {
            -1
        } else {
            self.count
                .as_ref()
                .and_then(Value::as_i64)
                .filter(|&n| n > 0)
                .unwrap_or(1)
        }
    }

    /// Whether ROCm (`/dev/kfd`) is requested.
    pub fn wants_rocm(&self) -> bool {
        self.rocm.unwrap_or(false)
    }
}

/// Report whether a declared host device is inside the runtime allowlist
/// (mirrors Go `internal/runtime/runtime.go:1942-1949`, `AllowedDevice`).
pub fn is_allowed_device(host_path: &str) -> bool {
    host_path.trim().trim_end_matches('/') == "/dev/net/tun"
}

/// Daemon identity facts needed to decide whether this process's `/sys` matches the daemon.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DaemonFacts {
    pub daemon_host: String,
    pub hostname: String,
    pub kernel_version: String,
    pub architecture: String,
    pub os_type: String,
}

/// Per-vendor hardware summary read from sysfs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GpuVendorInfo {
    pub pci_count: usize,
    pub render_nodes: Vec<String>,
}

/// Result of reading the host's GPUs from sysfs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostGpus {
    /// True only when the daemon shares this machine's kernel and every sysfs read succeeded.
    /// When false, `vendors` must never be treated as "no GPU".
    pub conclusive: bool,
    pub reason: String,
    pub vendors: BTreeMap<String, GpuVendorInfo>,
    pub kfd: bool,
}

/// Resources granted to a container for a GPU-enabled service.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GpuResources {
    pub nvidia: bool,
    pub nvidia_all: bool,
    pub device_requests: Vec<String>,
    pub devices: Vec<String>,
}

/// Check whether `path` is inside the allowed render-node ceiling (`/dev/dri/renderD128..135`).
///
/// Exact paths only; never `/dev/dri` as a prefix and never `card*` nodes.
pub fn is_allowed_render_node(path: &str) -> bool {
    let Some(num_str) = path.strip_prefix("/dev/dri/renderD") else {
        return false;
    };
    matches!(num_str.parse::<u32>(), Ok(128..=135))
}

/// Report whether `host` is a local Unix socket or local Windows named pipe (`npipe:////./pipe/...`).
pub fn local_daemon_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    if lower.starts_with("unix://") {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("npipe:") {
        let normalized = rest.replace('\\', "/");
        return normalized.trim_start_matches('/').starts_with("./pipe/");
    }
    false
}

/// Report whether the Docker daemon runs on this machine's own kernel.
pub fn same_kernel(
    facts: &DaemonFacts,
    host_os: &str,
    os_release_path: &Path,
    local_hostname: Option<&str>,
) -> Result<(), String> {
    // Go names the OS by GOOS (gpu.go:144-146), where a Mac is "darwin".
    if host_os != "linux" {
        let os = if host_os == "macos" {
            "darwin"
        } else {
            host_os
        };
        return Err(tr("go.runtime.gpu.reason.notImplemented", &[("os", os)]));
    }
    let release = read_sysfs_value(os_release_path).unwrap_or_default();
    if release.contains("microsoft") {
        return Err(tr("go.runtime.gpu.reason.wsl", &[]));
    }
    if !local_daemon_host(&facts.daemon_host) {
        return Err(tr("go.runtime.gpu.reason.remote", &[]));
    }
    if facts.hostname.trim().is_empty() {
        return Err(tr("go.runtime.gpu.reason.unknownHost", &[]));
    }
    // Go: a hostname that cannot be read counts as another machine (gpu.go:159-164).
    let Some(host) = local_hostname.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(tr("go.runtime.gpu.reason.vm", &[]));
    };
    let other_kernel =
        !facts.kernel_version.is_empty() && !facts.kernel_version.eq_ignore_ascii_case(&release);
    if !host.eq_ignore_ascii_case(facts.hostname.trim()) || other_kernel {
        return Err(tr("go.runtime.gpu.reason.vm", &[]));
    }
    Ok(())
}

/// Read host GPUs from the real system `/sys` and `/proc/sys/kernel/osrelease`.
pub fn read_host_gpus(facts: &DaemonFacts) -> HostGpus {
    let host_name = std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::fs::read_to_string("/proc/sys/kernel/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
        });
    read_host_gpus_from(
        facts,
        std::env::consts::OS,
        Path::new("/sys"),
        Path::new("/proc/sys/kernel/osrelease"),
        host_name.as_deref(),
    )
}

/// Read host GPUs from an injectable sysfs root (used in tests).
pub fn read_host_gpus_from(
    facts: &DaemonFacts,
    host_os: &str,
    sysfs_root: &Path,
    os_release_path: &Path,
    local_hostname: Option<&str>,
) -> HostGpus {
    let mut result = HostGpus::default();
    if let Err(reason) = same_kernel(facts, host_os, os_release_path, local_hostname) {
        result.reason = reason;
        return result;
    }

    let pci_dir = sysfs_root.join("bus").join("pci").join("devices");
    let entries = match std::fs::read_dir(&pci_dir) {
        Ok(e) => e,
        Err(err) => {
            let error = format!("open {}: {err}", pci_dir.display());
            result.reason = tr(
                "go.runtime.gpu.reason.unreadable",
                &[("error", error.as_str())],
            );
            return result;
        }
    };

    let mut failed = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let dir = entry.path();
        let class = match read_sysfs_value(&dir.join("class")) {
            Ok(v) => v,
            Err(e) => {
                failed.push(e);
                continue;
            }
        };
        if !class.starts_with("0x03") {
            continue;
        }
        let vendor_id = match read_sysfs_value(&dir.join("vendor")) {
            Ok(v) => v,
            Err(e) => {
                failed.push(e);
                continue;
            }
        };
        if let Some(vendor) = vendor_for_pci_id(&vendor_id) {
            result
                .vendors
                .entry(vendor.to_owned())
                .or_default()
                .pci_count += 1;
        }
    }

    let drm_dir = sysfs_root.join("class").join("drm");
    match std::fs::read_dir(&drm_dir) {
        Ok(nodes) => {
            for node in nodes.filter_map(Result::ok) {
                let name = node.file_name().to_string_lossy().into_owned();
                if !name.starts_with("renderD") {
                    continue;
                }
                let vendor_path = drm_dir.join(&name).join("device").join("vendor");
                match read_sysfs_value(&vendor_path) {
                    Ok(vendor_id) => {
                        if let Some(vendor) = vendor_for_pci_id(&vendor_id) {
                            result
                                .vendors
                                .entry(vendor.to_owned())
                                .or_default()
                                .render_nodes
                                .push(format!("/dev/dri/{name}"));
                        }
                    }
                    Err(_) if !vendor_path.exists() => {
                        // Non-PCI DRM render node (e.g. ARM SoC); ignore.
                    }
                    Err(e) => failed.push(e),
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => failed.push(err.to_string()),
    }

    for info in result.vendors.values_mut() {
        info.render_nodes
            .sort_by_key(|p| render_number(p).unwrap_or(u32::MAX));
    }

    let kfd_path = sysfs_root.join("class").join("kfd").join("kfd");
    let kfd_present = match std::fs::metadata(&kfd_path) {
        Ok(_) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => {
            failed.push(err.to_string());
            false
        }
    };

    if !failed.is_empty() {
        return HostGpus {
            conclusive: false,
            reason: tr(
                "go.runtime.gpu.reason.partial",
                &[("failures", failed.join("; ").as_str())],
            ),
            vendors: BTreeMap::new(),
            kfd: false,
        };
    }

    result.kfd = kfd_present;
    result.conclusive = true;
    result
}

impl HostGpus {
    /// Human-readable summary of detected vendors (`"NVIDIA, Intel"` or `"no GPU"`).
    pub fn describe(&self) -> String {
        let names: Vec<&str> = GPU_VENDORS
            .iter()
            .filter(|&&v| self.vendors.contains_key(v))
            .map(|&v| vendor_display_name(v))
            .collect();
        if names.is_empty() {
            "no GPU".to_owned()
        } else {
            names.join(", ")
        }
    }

    /// Return the vendor's render nodes that fall within `RENDER_NODE_CEILING`.
    pub fn render_nodes(&self, vendor: &str) -> Vec<String> {
        self.vendors
            .get(vendor)
            .map(|v| {
                v.render_nodes
                    .iter()
                    .filter(|p| is_allowed_render_node(p))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Explain why this host cannot honour `grant`, or `None` if it can (or read is inconclusive).
    pub fn missing_reason(&self, grant: &GpuGrant) -> Option<String> {
        if !self.conclusive {
            return None;
        }
        let label = vendor_display_name(&grant.vendor);
        if !self.vendors.contains_key(&grant.vendor) {
            return Some(tr(
                "go.runtime.gpu.missing.vendor",
                &[("vendor", label), ("sees", &self.describe())],
            ));
        }
        if grant.vendor != "nvidia" && self.render_nodes(&grant.vendor).is_empty() {
            return Some(tr(
                "go.runtime.gpu.missing.renderNode",
                &[("vendor", label)],
            ));
        }
        if grant.wants_rocm() && !self.kfd {
            return Some(tr(
                "go.runtime.gpu.missing.kfd",
                &[("vendor", label), ("device", KFD_DEVICE)],
            ));
        }
        None
    }
}

/// Build container GPU resources for a grant against detected `HostGpus`.
pub fn build_gpu_resources(
    grant: Option<&GpuGrant>,
    host: &HostGpus,
) -> Result<GpuResources, String> {
    let Some(grant) = grant else {
        return Ok(GpuResources::default());
    };
    if let Some(reason) = host.missing_reason(grant) {
        return Err(reason);
    }
    if grant.vendor == "nvidia" {
        let token = if grant.is_all() {
            "nvidia:all".to_owned()
        } else {
            format!("nvidia:{}", grant.nvidia_count())
        };
        return Ok(GpuResources {
            nvidia: true,
            nvidia_all: grant.is_all(),
            device_requests: vec![token],
            devices: Vec::new(),
        });
    }
    if host.render_nodes(&grant.vendor).is_empty() {
        return Err(format!(
            "No {} DRM render node found on this host ({}).",
            vendor_display_name(&grant.vendor),
            if host.reason.is_empty() {
                "no renderD128-135 node"
            } else {
                &host.reason
            }
        ));
    }
    Ok(GpuResources {
        nvidia: false,
        nvidia_all: false,
        device_requests: Vec::new(),
        devices: grant_devices(grant, host),
    })
}

/// Go `grantDevices` (`gpu.go:349-358`): the device paths an AMD or Intel grant gets from
/// a conclusive read that has the vendor: its first render node (or all of them with
/// `count: all`) and, for ROCm, `/dev/kfd`.
fn grant_devices(grant: &GpuGrant, host: &HostGpus) -> Vec<String> {
    let mut nodes = host.render_nodes(&grant.vendor);
    if !grant.is_all() {
        nodes.truncate(1);
    }
    if grant.wants_rocm() {
        nodes.push(KFD_DEVICE.to_owned());
    }
    nodes
}

/// Go `hostGPUDevices` (`gpu.go:360-387`): the device paths a deploy on this computer
/// would pass in for an AMD or Intel grant, for the compose export, which has to name
/// them. It fails when they cannot be known: the runtime runs elsewhere, the read is not
/// conclusive, or the vendor is missing. `facts` are the daemon's (`/info`).
pub fn host_gpu_devices(facts: &DaemonFacts, grant: &GpuGrant) -> Result<Vec<String>, String> {
    if grant.vendor == "nvidia" {
        return Err(NVIDIA_BY_REQUEST.to_owned());
    }
    host_gpu_devices_on(&read_host_gpus(facts), grant)
}

/// [`host_gpu_devices`] on a read already made.
pub fn host_gpu_devices_on(host: &HostGpus, grant: &GpuGrant) -> Result<Vec<String>, String> {
    if grant.vendor == "nvidia" {
        return Err(NVIDIA_BY_REQUEST.to_owned());
    }
    if !host.conclusive {
        return Err(host.reason.clone());
    }
    if let Some(problem) = host.missing_reason(grant) {
        return Err(problem);
    }
    Ok(grant_devices(grant, host))
}

/// Go `gpu.go:375`.
const NVIDIA_BY_REQUEST: &str =
    "an NVIDIA GPU is passed in by a device request, not by device paths";

/// Go `withGPUHint` (`gpu.go:415-436`): add what to do to a GPU error Docker gives at
/// create or start. The message is kept and the hint follows it; any other error is
/// returned as it is. `host_os` is this computer's (`std::env::consts::OS`).
pub fn with_gpu_hint(err: ContainerError, host_os: &str) -> ContainerError {
    let hinted = |reason: &str| -> Option<String> {
        if reason.contains(r#"could not select device driver "nvidia""#)
            || reason.contains("failed to discover GPU vendor from CDI")
        {
            let hint = if host_os == "macos" || host_os == "darwin" {
                tr("go.runtime.gpu.macNvidiaHint", &[])
            } else {
                tr(
                    "go.runtime.gpu.nvidiaHint",
                    &[("url", TOOLKIT_URL), ("command", TOOLKIT_COMMAND)],
                )
            };
            return Some(format!("{reason}. {hint}"));
        }
        if reason.contains("error gathering device information while adding custom device") {
            if reason.contains(KFD_DEVICE) {
                return Some(tr(
                    "go.runtime.gpu.kfdMissing",
                    &[("error", reason), ("device", KFD_DEVICE)],
                ));
            }
            if reason.contains("/dev/dri/") {
                return Some(tr("go.runtime.gpu.renderNodeGone", &[("error", reason)]));
            }
        }
        None
    };
    let rewrap = |msg: String, make: fn(String) -> ContainerError| match hinted(&msg) {
        Some(text) => make(text),
        None => make(msg),
    };
    match err {
        ContainerError::Failed(msg) => rewrap(msg, ContainerError::Failed),
        ContainerError::Conflict(msg) => rewrap(msg, ContainerError::Conflict),
        ContainerError::NotFound(msg) => rewrap(msg, ContainerError::NotFound),
        ContainerError::Unavailable(msg) => rewrap(msg, ContainerError::Unavailable),
        ContainerError::Timeout(msg) => rewrap(msg, ContainerError::Timeout),
        other => other,
    }
}

/// Report whether `path` is an allowed USB serial receiver (`/dev/ttyUSB0-9` or `/dev/ttyACM0-9`,
/// matching Go `internal/catalog/catalog.go:936-941`).
pub fn is_serial_device(path: &str) -> bool {
    let rest = path
        .strip_prefix("/dev/ttyUSB")
        .or_else(|| path.strip_prefix("/dev/ttyACM"));
    matches!(rest, Some(d) if d.len() == 1 && d.as_bytes()[0].is_ascii_digit())
}

/// Refuse any user-supplied `NVIDIA_*` variable (always, matching Go `internal/runtime/gpu.go:398-412`),
/// then stamp `NVIDIA_VISIBLE_DEVICES=void` when the container has no NVIDIA grant.
pub fn stamp_gpu_env(
    env: &mut BTreeMap<String, String>,
    has_nvidia_grant: bool,
) -> Result<(), String> {
    for key in env.keys() {
        if key.to_ascii_uppercase().starts_with(GPU_ENV_PREFIX) {
            return Err(format!("container environment cannot set {key}"));
        }
    }
    if !has_nvidia_grant {
        env.insert(
            NVIDIA_VISIBLE_DEVICES.to_owned(),
            NVIDIA_VISIBLE_VOID.to_owned(),
        );
    }
    Ok(())
}

/// Backward-compatible wrapper stamping `NVIDIA_VISIBLE_DEVICES=void` when `!has_nvidia_grant`.
pub fn apply_nvidia_void_stamp(env: &mut BTreeMap<String, String>, has_nvidia_grant: bool) {
    if !has_nvidia_grant {
        env.insert(
            NVIDIA_VISIBLE_DEVICES.to_owned(),
            NVIDIA_VISIBLE_VOID.to_owned(),
        );
    }
}

fn vendor_for_pci_id(id: &str) -> Option<&'static str> {
    match id {
        "0x10de" => Some("nvidia"),
        "0x1002" => Some("amd"),
        "0x8086" => Some("intel"),
        _ => None,
    }
}

fn vendor_display_name(vendor: &str) -> &str {
    match vendor {
        "nvidia" => "NVIDIA",
        "amd" => "AMD",
        "intel" => "Intel",
        other => other,
    }
}

fn render_number(path: &str) -> Option<u32> {
    path.split_once("renderD")?.1.parse().ok()
}

fn read_sysfs_value(path: &Path) -> Result<String, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let val = raw.trim().to_ascii_lowercase();
    if val.is_empty() {
        return Err(format!("{} is empty", path.display()));
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    fn make_fake_sysfs(dir: &Path, vendor_hex: &str, render_name: &str, with_kfd: bool) {
        let pci = dir.join("bus/pci/devices/0000:01:00.0");
        std::fs::create_dir_all(&pci).unwrap();
        std::fs::write(pci.join("class"), "0x030000\n").unwrap();
        std::fs::write(pci.join("vendor"), format!("{vendor_hex}\n")).unwrap();

        let drm_dev = dir.join(format!("class/drm/{render_name}/device"));
        std::fs::create_dir_all(&drm_dev).unwrap();
        std::fs::write(drm_dev.join("vendor"), format!("{vendor_hex}\n")).unwrap();

        if with_kfd {
            let kfd = dir.join("class/kfd/kfd");
            std::fs::create_dir_all(&kfd).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detects_amd_rocm_render_node_and_refuses_nvidia() {
        let tmp = tempfile::tempdir().unwrap();
        let sysfs = tmp.path().join("sys");
        let osrel = tmp.path().join("osrelease");
        std::fs::write(&osrel, "6.8.0-45-generic\n").unwrap();
        make_fake_sysfs(&sysfs, "0x1002", "renderD128", true);

        let facts = DaemonFacts {
            daemon_host: "unix:///var/run/docker.sock".to_owned(),
            hostname: "rig-1".to_owned(),
            kernel_version: "6.8.0-45-generic".to_owned(),
            architecture: "x86_64".to_owned(),
            os_type: "linux".to_owned(),
        };
        let gpus = read_host_gpus_from(&facts, "linux", &sysfs, &osrel, Some("rig-1"));
        assert!(gpus.conclusive);
        assert!(gpus.kfd);
        assert_eq!(gpus.describe(), "AMD");
        assert_eq!(gpus.render_nodes("amd"), vec!["/dev/dri/renderD128"]);

        let amd_grant = GpuGrant {
            vendor: "amd".to_owned(),
            count: None,
            rocm: Some(true),
        };
        let res = build_gpu_resources(Some(&amd_grant), &gpus).unwrap();
        assert!(!res.nvidia);
        assert_eq!(res.devices, vec!["/dev/dri/renderD128", "/dev/kfd"]);

        let nv_grant = GpuGrant {
            vendor: "nvidia".to_owned(),
            count: None,
            rocm: None,
        };
        assert!(build_gpu_resources(Some(&nv_grant), &gpus).is_err());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn non_linux_host_detection_returns_inconclusive_cleanly() {
        let facts = DaemonFacts {
            daemon_host: "unix:///var/run/docker.sock".to_owned(),
            hostname: "workstation".to_owned(),
            kernel_version: String::new(),
            architecture: "x86_64".to_owned(),
            os_type: "linux".to_owned(),
        };
        let gpus = read_host_gpus(&facts);
        assert!(!gpus.conclusive);
        assert!(gpus.vendors.is_empty());
        assert_eq!(gpus.describe(), "no GPU");
        assert!(
            gpus.reason.contains("is not implemented for"),
            "{}",
            gpus.reason
        );
    }

    #[test]
    fn stamp_gpu_env_refuses_user_nvidia_var_and_stamps_void() {
        let mut env = BTreeMap::new();
        stamp_gpu_env(&mut env, false).unwrap();
        assert_eq!(
            env.get(NVIDIA_VISIBLE_DEVICES).map(String::as_str),
            Some("void")
        );

        let mut bad = BTreeMap::new();
        bad.insert("NVIDIA_VISIBLE_DEVICES".to_owned(), "all".to_owned());
        assert!(stamp_gpu_env(&mut bad, false).is_err());

        let mut env_nv = BTreeMap::new();
        stamp_gpu_env(&mut env_nv, true).unwrap();
        assert!(!env_nv.contains_key(NVIDIA_VISIBLE_DEVICES));
    }

    #[test]
    fn render_node_ceiling_and_allowed_device_enforce_limits() {
        assert!(is_allowed_render_node("/dev/dri/renderD128"));
        assert!(is_allowed_render_node("/dev/dri/renderD135"));
        assert!(!is_allowed_render_node("/dev/dri/renderD136"));
        assert!(!is_allowed_render_node("/dev/dri/card0"));
        assert!(!is_allowed_render_node("/dev/dri"));

        assert!(is_allowed_device("/dev/net/tun"));
        assert!(!is_allowed_device("/dev/sda"));
    }

    /// Go `TestWithGPUHint` (gpu_test.go:447-466): Docker's own messages keep their text
    /// and gain the hint; anything else, and a non-GPU device, is left alone.
    #[test]
    fn with_gpu_hint_matches_go() {
        let cases = [
            (
                r#"Error response from daemon: could not select device driver "nvidia" with capabilities: [[gpu]]"#,
                "NVIDIA Container Toolkit",
            ),
            (
                "Error response from daemon: failed to discover GPU vendor from CDI: no known GPU vendor found",
                "NVIDIA Container Toolkit",
            ),
            (
                r#"error gathering device information while adding custom device "/dev/dri/renderD128": no such file or directory"#,
                "render node is gone",
            ),
            (
                r#"error gathering device information while adding custom device "/dev/kfd": no such file or directory"#,
                "ROCm driver",
            ),
        ];
        for (msg, want) in cases {
            let ContainerError::Failed(got) =
                with_gpu_hint(ContainerError::Failed(msg.to_owned()), "linux")
            else {
                panic!("the variant changed");
            };
            assert!(
                got.starts_with(msg) && got.contains(want),
                "{msg:?} -> {got:?}"
            );
        }
        let nvidia = r#"could not select device driver "nvidia""#;
        let ContainerError::Conflict(mac) =
            with_gpu_hint(ContainerError::Conflict(nvidia.to_owned()), "macos")
        else {
            panic!("the variant changed");
        };
        assert_eq!(
            mac,
            format!(
                "{nvidia}. Docker on a Mac cannot pass an NVIDIA GPU into a container. Run this miner on a Linux or Windows computer with an NVIDIA GPU, for example as a CashPilotClub worker."
            )
        );
        for plain in [
            "port is already allocated",
            r#"error gathering device information while adding custom device "/dev/net/tun": x"#,
        ] {
            assert_eq!(
                with_gpu_hint(ContainerError::Failed(plain.to_owned()), "linux"),
                ContainerError::Failed(plain.to_owned())
            );
        }
        assert_eq!(
            with_gpu_hint(ContainerError::Cancelled, "linux"),
            ContainerError::Cancelled
        );
    }

    /// Go `fakeSysfs` (gpu_test.go:23-65) on every OS: PCI names use '_' for ':'.
    fn go_fake_sysfs(
        root: &Path,
        pci: &[(&str, &str, &str)],
        render: &[(&str, &str)],
        kfd: bool,
    ) -> (DaemonFacts, std::path::PathBuf) {
        let write = |path: std::path::PathBuf, value: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("{value}\n")).unwrap();
        };
        std::fs::create_dir_all(root.join("bus/pci/devices")).unwrap();
        for (name, class, vendor) in pci {
            let dir = root.join("bus/pci/devices").join(name.replace(':', "_"));
            write(dir.join("class"), class);
            write(dir.join("vendor"), vendor);
        }
        for (node, vendor) in render {
            write(
                root.join("class/drm").join(node).join("device/vendor"),
                vendor,
            );
        }
        write(root.join("class/drm/card0/device/vendor"), "0x1002");
        if kfd {
            write(root.join("class/kfd/kfd/dev"), "511:0");
        }
        let release = root.join("osrelease");
        write(release.clone(), "6.8.0-generic");
        let facts = DaemonFacts {
            daemon_host: "unix:///var/run/docker.sock".to_owned(),
            hostname: "minerbox".to_owned(),
            os_type: "linux".to_owned(),
            ..DaemonFacts::default()
        };
        (facts, release)
    }

    /// Go `TestHostGPUDevicesIsWhatTheDeployPassesIn` (gpu_test.go:261-286).
    #[test]
    fn host_gpu_devices_is_what_the_deploy_passes_in() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = tmp.path().join("sys");
        let (mut facts, release) = go_fake_sysfs(
            &sys,
            &[
                ("0000:00:02.0", "0x030000", "0x8086"),
                ("0000:03:00.0", "0x030000", "0x1002"),
            ],
            &[("renderD128", "0x8086"), ("renderD129", "0x1002")],
            true,
        );
        let read = |facts: &DaemonFacts| {
            read_host_gpus_from(facts, "linux", &sys, &release, Some("minerbox"))
        };
        let grant = |vendor: &str, rocm: bool| GpuGrant {
            vendor: vendor.to_owned(),
            count: None,
            rocm: rocm.then_some(true),
        };
        let host = read(&facts);
        assert_eq!(
            host_gpu_devices_on(&host, &grant("amd", true)).unwrap(),
            vec!["/dev/dri/renderD129", KFD_DEVICE],
            "the AMD node, not the Intel renderD128"
        );
        assert_eq!(
            host_gpu_devices_on(&host, &grant("intel", false)).unwrap(),
            vec!["/dev/dri/renderD128"]
        );
        assert!(host_gpu_devices_on(&host, &grant("nvidia", false)).is_err());
        // The deploy passes the same nodes in.
        assert_eq!(
            build_gpu_resources(Some(&grant("amd", true)), &host)
                .unwrap()
                .devices,
            vec!["/dev/dri/renderD129", KFD_DEVICE]
        );

        facts.daemon_host = "tcp://10.0.0.5:2376".to_owned();
        let err = host_gpu_devices_on(&read(&facts), &grant("amd", false)).unwrap_err();
        assert!(err.contains("network endpoint"), "{err}");

        // Go watchtowerSysfs (gpu_test.go:76-86): Intel, a BMC's ASPEED chip, audio.
        let tmp = tempfile::tempdir().unwrap();
        let sys = tmp.path().join("sys");
        let (facts, release) = go_fake_sysfs(
            &sys,
            &[
                ("0000:00:02.0", "0x030000", "0x8086"),
                ("0000:00:02.1", "0x030000", "0x8086"),
                ("0000:09:00.0", "0x030000", "0x1a03"),
                ("0000:00:1f.3", "0x040300", "0x8086"),
            ],
            &[
                ("renderD128", "0x8086"),
                ("renderD129", "0x8086"),
                ("renderD130", "0x8086"),
            ],
            false,
        );
        let host = read_host_gpus_from(&facts, "linux", &sys, &release, Some("minerbox"));
        let err = host_gpu_devices_on(&host, &grant("amd", false)).unwrap_err();
        assert_eq!(
            err,
            "This computer has no AMD GPU CashPilotClub can pass in (it sees: Intel)"
        );
    }

    #[test]
    fn remote_daemon_is_inconclusive_even_with_matching_hostname() {
        let tmp = tempfile::tempdir().unwrap();
        let osrel = tmp.path().join("osrelease");
        std::fs::write(&osrel, "6.8.0\n").unwrap();
        let facts = DaemonFacts {
            daemon_host: "tcp://10.0.0.5:2376".to_owned(),
            hostname: "rig-1".to_owned(),
            kernel_version: "6.8.0".to_owned(),
            architecture: "x86_64".to_owned(),
            os_type: "linux".to_owned(),
        };
        let gpus = read_host_gpus_from(&facts, "linux", tmp.path(), &osrel, Some("rig-1"));
        assert!(!gpus.conclusive);
        assert!(gpus.reason.contains("network endpoint"), "{}", gpus.reason);
    }
}
