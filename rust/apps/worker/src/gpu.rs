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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VendorInfo {
    pub pci: usize,
    pub render_nodes: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct HostGpus {
    pub conclusive: bool,
    pub reason: Option<String>,
    pub vendors: BTreeMap<String, VendorInfo>,
    pub kfd: bool,
    pub nvidia_module: bool,
}

impl HostGpus {
    /// Serialise `vendors` in the exact 3.x `app/gpu.py:host_gpus` heartbeat shape.
    pub fn vendors_json(&self) -> Map<String, Value> {
        let mut out = Map::new();
        for (vendor, info) in &self.vendors {
            let mut entry = Map::new();
            entry.insert("pci".into(), json!(info.pci));
            entry.insert("render_nodes".into(), json!(info.render_nodes));
            if vendor == "amd" {
                entry.insert("kfd".into(), json!(self.kfd));
            }
            out.insert(vendor.clone(), Value::Object(entry));
        }
        out
    }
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
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes);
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

pub fn current_system_os() -> &'static str {
    match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "Darwin",
        "windows" => "Windows",
        other => other,
    }
}

/// Probe host GPUs from Linux sysfs (`gpu.host_gpus`).
pub fn host_gpus(sysfs: &Path, docker_host: &str) -> HostGpus {
    host_gpus_with_osrelease(sysfs, docker_host, Path::new("/proc/sys/kernel/osrelease"))
}

/// Probe host GPUs with an explicit `osrelease` path (used for WSL2 detection and testing).
pub fn host_gpus_with_osrelease(sysfs: &Path, docker_host: &str, osrelease: &Path) -> HostGpus {
    host_gpus_for_platform(sysfs, docker_host, osrelease, current_system_os())
}

/// Probe host GPUs with explicit `osrelease` and `system_os` (`"Linux"`, `"Darwin"`, etc.)
/// so tests on macOS can exercise every Linux sysfs path identically to 3.x `app/gpu.py:host_gpus`.
pub fn host_gpus_for_platform(
    sysfs: &Path,
    docker_host: &str,
    osrelease: &Path,
    system_os: &str,
) -> HostGpus {
    if system_os != "Linux" {
        return HostGpus {
            conclusive: false,
            reason: Some(format!(
                "GPU detection is not implemented for {system_os}; this says nothing about whether one exists"
            )),
            ..Default::default()
        };
    }
    if is_wsl_release(osrelease) {
        return HostGpus {
            conclusive: false,
            reason: Some(
                "this is WSL, where a GPU is not on the PCI bus CashPilotClub reads".to_owned(),
            ),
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
    let vendor_by_pci = |pci: &str| match pci {
        "0x10de" => Some("nvidia"),
        "0x1002" => Some("amd"),
        "0x8086" => Some("intel"),
        _ => None,
    };
    let mut vendors: BTreeMap<String, VendorInfo> = BTreeMap::new();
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
        let entry = match entry {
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
        let path = entry.path();
        let cls = match read_sysfs_attr(&path.join("class")) {
            Ok(c) => c,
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
        if !cls.starts_with("0x03") {
            continue;
        }
        let v = match read_sysfs_attr(&path.join("vendor")) {
            Ok(v) => v,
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
        if let Some(name) = vendor_by_pci(&v) {
            vendors.entry(name.to_owned()).or_default().pci += 1;
        }
    }
    match std::fs::read_dir(sysfs.join("class/drm")) {
        Ok(nodes) => {
            for node in nodes {
                let node = match node {
                    Ok(n) => n,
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
                let name = node.file_name().to_string_lossy().into_owned();
                if !name.starts_with("renderD") {
                    continue;
                }
                match read_sysfs_attr(&node.path().join("device/vendor")) {
                    Ok(v) => {
                        if let Some(vendor) = vendor_by_pci(&v) {
                            vendors
                                .entry(vendor.to_owned())
                                .or_default()
                                .render_nodes
                                .push(format!("/dev/dri/{name}"));
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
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
    for info in vendors.values_mut() {
        info.render_nodes.sort_by_key(|p| render_number(p));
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
    let nvidia_module = match std::fs::metadata(sysfs.join("module/nvidia")) {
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
        nvidia_module,
    }
}

/// Run `nvidia-smi --query-gpu=name --format=csv,noheader` with a 10 s timeout,
/// matching `app/worker_api.py:547-561`.
pub fn run_nvidia_smi() -> Option<Vec<String>> {
    run_nvidia_smi_cmd(
        "nvidia-smi",
        &["--query-gpu=name", "--format=csv,noheader"],
        std::time::Duration::from_secs(10),
    )
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if let Ok(raw) = i32::try_from(pid)
        && let Some(pgid) = rustix::process::Pid::from_raw(raw)
    {
        let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
    }
}

#[cfg(not(unix))]
fn kill_process_group(_pid: u32) {}

/// Run a GPU probe command with a strict total `timeout` covering BOTH process exit AND
/// draining stdout (capped at 64 KiB). Places the child in its own process group on Unix so
/// a grandchild that keeps stdout open after the parent exits is killed via syscall on timeout,
/// and never joins the reader thread unboundedly on timeout or error.
pub fn run_nvidia_smi_cmd(
    program: &str,
    args: &[&str],
    timeout: std::time::Duration,
) -> Option<Vec<String>> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().ok()?;
    let pid = child.id();
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::sync_channel::<String>(1);
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(65_536).read_to_end(&mut buf);
        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_process_group(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                kill_process_group(pid);
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let Some(status) = status else {
        drop(reader);
        return None;
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    let output = match rx.recv_timeout(remaining) {
        Ok(out) => {
            let _ = reader.join();
            out
        }
        Err(_) => {
            // Safe after the leader was reaped: POSIX cannot reuse a PGID while any member
            // remains in that group (such as a grandchild still holding stdout open).
            kill_process_group(pid);
            drop(reader);
            return None;
        }
    };
    if !status.success() {
        return None;
    }
    let devices: Vec<String> = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    Some(devices)
}

/// Three-valued GPU presence report for the worker heartbeat (`app/worker_api.py:_gpu_presence`).
pub fn gpu_presence(
    sysfs: &Path,
    docker_host: &str,
    osrelease: &Path,
    system_os: &str,
    dri_dir: &Path,
    dockerenv: &Path,
) -> Value {
    gpu_presence_with(
        sysfs,
        docker_host,
        osrelease,
        system_os,
        dri_dir,
        dockerenv,
        run_nvidia_smi,
    )
}

/// Same as [`gpu_presence`] with an injectable `nvidia-smi` probe for deterministic testing.
pub fn gpu_presence_with(
    sysfs: &Path,
    docker_host: &str,
    osrelease: &Path,
    system_os: &str,
    dri_dir: &Path,
    dockerenv: &Path,
    nvidia_smi: impl FnOnce() -> Option<Vec<String>>,
) -> Value {
    let host = host_gpus_for_platform(sysfs, docker_host, osrelease, system_os);
    if host.conclusive {
        let mut devices = Vec::new();
        for vendor in ["nvidia", "amd", "intel"] {
            let Some(info) = host.vendors.get(vendor) else {
                continue;
            };
            let nodes = info.render_nodes.len();
            let suffix = if nodes > 0 {
                format!(
                    " ({nodes} render node{})",
                    if nodes != 1 { "s" } else { "" }
                )
            } else {
                String::new()
            };
            devices.push(format!("{} GPU{suffix}", vendor_label(vendor)));
        }
        let available = !host.vendors.is_empty();
        let mut out = Map::new();
        out.insert("available".into(), json!(available));
        out.insert("devices".into(), json!(devices));
        out.insert(
            "detected_by".into(),
            if available {
                json!("sysfs")
            } else {
                Value::Null
            },
        );
        out.insert("vendors".into(), Value::Object(host.vendors_json()));
        if !available {
            out.insert(
                "reason".into(),
                json!("sysfs lists no NVIDIA, AMD or Intel GPU on this machine"),
            );
        }
        return Value::Object(out);
    }

    if !local_endpoint(docker_host) {
        return json!({
            "available": null,
            "devices": [],
            "detected_by": null,
            "reason": host.reason,
        });
    }

    let mut devices: Vec<String> = Vec::new();
    let mut how: Option<&'static str> = None;

    if let Some(found) = nvidia_smi()
        && !found.is_empty()
    {
        devices = found;
        how = Some("nvidia-smi");
    }

    if devices.is_empty() && dri_dir.is_dir() {
        let mut render_nodes: Vec<String> = std::fs::read_dir(dri_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with("renderD")
                    .then(|| e.path().display().to_string())
            })
            .collect();
        render_nodes.sort();
        if !render_nodes.is_empty() {
            devices = vec![format!("DRM render node ({})", render_nodes.len())];
            how = Some("drm");
        }
    }

    if !devices.is_empty() {
        return json!({
            "available": true,
            "devices": devices,
            "detected_by": how,
        });
    }

    if system_os != "Linux" {
        return json!({
            "available": null,
            "devices": [],
            "detected_by": null,
            "reason": t("worker.gpu_detection_not_implemented_says", json!({"platform": system_os})),
        });
    }

    if dockerenv.exists() {
        return json!({
            "available": null,
            "devices": [],
            "detected_by": null,
            "reason": t("worker.no_gpu_visible_inside_container", json!({})),
        });
    }

    json!({
        "available": null,
        "devices": [],
        "detected_by": null,
        "reason": host.reason,
    })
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
    let Some(info) = host.vendors.get(&grant.vendor) else {
        return Some(format!(
            "This machine has no {label} GPU CashPilotClub can pass in (it sees: {}).",
            describe(host)
        ));
    };
    if grant.vendor != "nvidia"
        && !info
            .render_nodes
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
        .map(|info| info.render_nodes.as_slice())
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
