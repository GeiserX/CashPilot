//! Windows host probes trait, concurrent snapshot with timeout, host facts cache,
//! cross-OS fake, and `#[cfg(windows)]` system probes
//! (Go `internal/winvm/probe.go:16-113`, `probe_windows.go:1-466`, `probe_other.go:1-28`,
//! `probe_wmi.go:17-33`, `host_check.go:116-214`).

use crate::engine_local::probe_docker_desktop_pipes;
use crate::engine_state::HostHints;
use crate::facts::{HostFacts, Tri};
use crate::wsl_engine::{WslEngineProbe, discover_wsl_docker_engine};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// Bounds one whole host snapshot reading (Go `winvm.ProbeTimeout`,
/// `internal/winvm/probe.go:19`).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a background reading serves `CheckRuntime` (Go `hostFactsTTL`,
/// `host_check.go:118`).
pub const HOST_FACTS_TTL: Duration = Duration::from_secs(10 * 60);

/// Probe result mutator applied onto `HostFacts` on the collector thread.
pub type FactPatch = Box<dyn FnOnce(&mut HostFacts) + Send>;

/// Error returned by an individual probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    TimedOut,
    Message(String),
}

impl ProbeError {
    pub fn problem_text(&self) -> String {
        match self {
            Self::TimedOut => "timed out".to_owned(),
            Self::Message(m) => m.clone(),
        }
    }
}

/// The nine probes, in the order their slots appear in [`ProbeSlots`].
pub const PROBE_NAMES: [&str; 9] = [
    "os",
    "processor",
    "cpu",
    "features",
    "wsl",
    "docker",
    "account",
    "restart",
    "services",
];

/// One "in flight" flag per probe kind, kept by a long-lived [`HostProbes`] value.
///
/// Only the two WMI reads use them, as Go's `lockWMI` does
/// (`internal/winvm/probe_wmi.go:22-33`): a WMI kind whose previous read is still
/// running is not started again, and that reading reports "previous WMI read is still
/// running". In this port both WMI reads are child processes that
/// [`crate::proc_util::run_command_bounded`] kills at the deadline, so their flag
/// clears by then. Every other probe starts fresh in each snapshot and is abandoned at
/// the deadline (Go `snapshot`, `internal/winvm/probe.go:50-113`), so a hung native
/// call never blocks a later snapshot.
#[derive(Debug, Default)]
pub struct ProbeSlots([AtomicBool; 9]);

impl ProbeSlots {
    /// Whether the worker for `name` from an earlier reading is still running.
    pub fn busy(&self, name: &str) -> bool {
        PROBE_NAMES
            .iter()
            .position(|n| *n == name)
            .is_some_and(|i| self.0[i].load(Ordering::SeqCst))
    }
}

/// Abstraction over the 9 Windows host probes so tests run on macOS, Linux, and Windows
/// (Go `winvm.probes`, `internal/winvm/probe.go:23-42`).
///
/// Every probe receives the snapshot's one `deadline` (Go passes one context to all
/// nine, `probe.go:56-57`). Child processes run with the time left and are killed at
/// it (M5, matching Go `exec.CommandContext`), so a probe built from processes ends by
/// the deadline.
pub trait HostProbes: Send + Sync {
    fn supported(&self) -> bool;
    /// In-flight flags for the WMI probes (`cpu`, `features`); `None` turns Go's
    /// `lockWMI` rule off.
    fn in_flight(&self) -> Option<&ProbeSlots> {
        None
    }
    fn os_version(&self, deadline: Instant) -> Result<FactPatch, ProbeError>;
    fn processor(&self, deadline: Instant) -> Result<FactPatch, ProbeError>;
    fn cpu(&self, deadline: Instant) -> Result<FactPatch, ProbeError>;
    fn features(&self, deadline: Instant) -> Result<FactPatch, ProbeError>;
    fn wsl(&self, deadline: Instant) -> Result<FactPatch, ProbeError>;
    fn docker(&self, deadline: Instant) -> Result<FactPatch, ProbeError>;
    fn account(&self, deadline: Instant) -> Result<FactPatch, ProbeError>;
    fn restart(&self, deadline: Instant) -> Result<FactPatch, ProbeError>;
    fn services(&self, deadline: Instant) -> Result<FactPatch, ProbeError>;
}

/// Clears a probe's in-flight flag when its worker ends, however it ends.
struct SlotRelease {
    probes: Arc<dyn HostProbes>,
    index: usize,
}

impl Drop for SlotRelease {
    fn drop(&mut self) {
        if let Some(slots) = self.probes.in_flight() {
            slots.0[self.index].store(false, Ordering::SeqCst);
        }
    }
}

/// Go's text when a WMI read of the same kind is still running (probe_wmi.go:28-30).
const WMI_STILL_RUNNING: &str = "previous WMI read is still running";

/// The probes Go reads over WMI and guards with `lockWMI` (probe_wmi.go:22-33).
fn is_wmi_probe(name: &str) -> bool {
    matches!(name, "cpu" | "features")
}

/// Run all 9 probes concurrently with one hard deadline, leaving any slow probe's facts
/// `Unknown` and recording `"timed out"` in `facts.problems`
/// (Go `winvm.snapshot`, `internal/winvm/probe.go:50-113`).
pub fn snapshot(probes: Arc<dyn HostProbes>, goos: &str, timeout: Duration) -> HostFacts {
    let mut f = HostFacts::unknown(goos);
    if !probes.supported() {
        f.derive();
        return f;
    }
    f.supported = true;

    let deadline = Instant::now() + timeout;
    let (tx, rx) = mpsc::channel::<(&'static str, Result<FactPatch, ProbeError>)>();
    let mut pending: BTreeSet<&'static str> = BTreeSet::new();

    for (index, name) in PROBE_NAMES.into_iter().enumerate() {
        let one_in_flight = is_wmi_probe(name);
        if one_in_flight
            && let Some(slots) = probes.in_flight()
            && slots.0[index].swap(true, Ordering::SeqCst)
        {
            f.problems
                .insert(name.to_owned(), WMI_STILL_RUNNING.to_owned());
            continue;
        }
        pending.insert(name);
        let p = Arc::clone(&probes);
        let release = one_in_flight.then(|| SlotRelease {
            probes: Arc::clone(&probes),
            index,
        });
        let tx = tx.clone();
        thread::spawn(move || {
            let _release = release;
            let res = match name {
                "os" => p.os_version(deadline),
                "processor" => p.processor(deadline),
                "cpu" => p.cpu(deadline),
                "features" => p.features(deadline),
                "wsl" => p.wsl(deadline),
                "docker" => p.docker(deadline),
                "account" => p.account(deadline),
                "restart" => p.restart(deadline),
                "services" => p.services(deadline),
                _ => Err(ProbeError::Message("unknown probe".to_owned())),
            };
            // The receiver may be gone after the deadline; the send then fails
            // harmlessly and the worker ends.
            let _ = tx.send((name, res));
        });
    }
    drop(tx);

    while !pending.is_empty() {
        let now = Instant::now();
        if now >= deadline {
            for name in std::mem::take(&mut pending) {
                f.problems.insert(name.to_owned(), "timed out".to_owned());
            }
            break;
        }
        match rx.recv_timeout(deadline - now) {
            Ok((name, res)) => {
                pending.remove(name);
                match res {
                    Ok(patch) => patch(&mut f),
                    Err(err) => {
                        f.problems.insert(name.to_owned(), err.problem_text());
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                for name in std::mem::take(&mut pending) {
                    f.problems.insert(name.to_owned(), "timed out".to_owned());
                }
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    f.derive();
    f
}

/// Time left before `deadline`, or [`ProbeError::TimedOut`] when none is.
pub fn time_left(deadline: Instant) -> Result<Duration, ProbeError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(ProbeError::TimedOut)
    } else {
        Ok(left)
    }
}

/// Cached host facts with monotonic generation ordering so a slow background refresh
/// never overwrites a newer `HostCheck` reading (Go `hostFacts`, `host_check.go:122-197`).
pub struct HostFactsCache {
    inner: Mutex<HostFactsCacheState>,
    read: Arc<dyn Fn() -> HostFacts + Send + Sync>,
    updated: Option<Arc<dyn Fn() + Send + Sync>>,
    ttl: Duration,
}

struct HostFactsCacheState {
    facts: HostFacts,
    at: Option<Instant>,
    refreshing: bool,
    started: u64,
    stored: u64,
}

impl HostFactsCache {
    pub fn new(read: Arc<dyn Fn() -> HostFacts + Send + Sync>) -> Self {
        Self {
            inner: Mutex::new(HostFactsCacheState {
                facts: HostFacts::default(),
                at: None,
                refreshing: false,
                started: 0,
                stored: 0,
            }),
            read,
            updated: None,
            ttl: HOST_FACTS_TTL,
        }
    }

    pub fn with_updated_callback(mut self, cb: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.updated = Some(cb);
        self
    }

    pub(crate) fn set_updated_callback(&mut self, cb: Arc<dyn Fn() + Send + Sync>) {
        self.updated = Some(cb);
    }

    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// Read the PC now, storing it only if no newer reading has already stored
    /// (Go `hostFacts.refresh`, `host_check.go:153-165`).
    pub fn refresh(&self) -> HostFacts {
        let n = {
            let mut st = self.inner.lock().unwrap();
            st.started += 1;
            st.started
        };
        let f = (self.read)();
        {
            let mut st = self.inner.lock().unwrap();
            if n > st.stored {
                st.facts = f.clone();
                st.at = Some(Instant::now());
                st.stored = n;
            }
        }
        f
    }

    /// Return the last cached reading (or empty before the first)
    /// (Go `hostFacts.cached`, `host_check.go:168-172`).
    pub fn cached(&self) -> HostFacts {
        self.inner.lock().unwrap().facts.clone()
    }

    /// Return cached hints immediately and start one background refresh if empty or stale
    /// (Go `hostFacts.hints`, `host_check.go:176-197`).
    pub fn hints(self: &Arc<Self>) -> HostHints {
        let (f, at) = {
            let mut st = self.inner.lock().unwrap();
            let stale = st.at.is_none_or(|t| t.elapsed() > self.ttl);
            if stale && !st.refreshing {
                st.refreshing = true;
                let this = Arc::clone(self);
                thread::spawn(move || {
                    this.refresh();
                    {
                        let mut st = this.inner.lock().unwrap();
                        st.refreshing = false;
                    }
                    if let Some(ref cb) = this.updated {
                        cb();
                    }
                });
            }
            (st.facts.clone(), st.at)
        };
        if at.is_none() {
            return HostHints::default();
        }
        f.to_host_hints()
    }
}

/// Non-Windows host probes: reports `supported() == false`
/// (Go `otherProbes`, `internal/winvm/probe_other.go:12-28`).
#[derive(Debug, Default)]
pub struct UnsupportedHostProbes;

impl HostProbes for UnsupportedHostProbes {
    fn supported(&self) -> bool {
        false
    }
    fn os_version(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
        Err(ProbeError::Message(
            "host checks run only on Windows".to_owned(),
        ))
    }
    fn processor(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.os_version(deadline)
    }
    fn cpu(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.os_version(deadline)
    }
    fn features(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.os_version(deadline)
    }
    fn wsl(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.os_version(deadline)
    }
    fn docker(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.os_version(deadline)
    }
    fn account(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.os_version(deadline)
    }
    fn restart(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.os_version(deadline)
    }
    fn services(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.os_version(deadline)
    }
}

pub use crate::engine_local::PipePingFn;

/// Fake [`HostProbes`] for deterministic cross-OS tests.
pub struct FakeHostProbes {
    pub supported: bool,
    pub facts: HostFacts,
    pub errors: std::collections::BTreeMap<String, ProbeError>,
    pub delays: std::collections::BTreeMap<String, Duration>,
    /// Optional pipe pinger invoked during `docker()` when `docker_desktop_running == Yes`
    /// so tests exercise the real `probe_docker_desktop_pipes` path (M1).
    pub pipe_pinger: Option<PipePingFn>,
    /// Optional WSL2 engine probe invoked during `wsl()` when `wsl_installed == Yes`
    /// so CARRIED F discovery runs inside the bounded host probe (C1).
    pub wsl_probe: Option<Arc<dyn WslEngineProbe>>,
    /// How many times each probe has been called (tests read it).
    pub calls: Arc<Mutex<std::collections::BTreeMap<String, usize>>>,
    /// One-in-flight flags, as the real probes keep them.
    pub slots: ProbeSlots,
    /// Probes that never return until [`FakeHostProbes::release_hangs`]: a native
    /// call that ignores every deadline.
    pub hangs: std::collections::BTreeSet<String>,
    /// Gate the hung probes wait on (public so `..Default::default()` works).
    pub hang_gate: Arc<(Mutex<bool>, std::sync::Condvar)>,
}

impl Default for FakeHostProbes {
    fn default() -> Self {
        Self {
            supported: true,
            facts: HostFacts::unknown("windows"),
            errors: std::collections::BTreeMap::new(),
            delays: std::collections::BTreeMap::new(),
            pipe_pinger: None,
            wsl_probe: None,
            calls: Arc::new(Mutex::new(std::collections::BTreeMap::new())),
            slots: ProbeSlots::default(),
            hangs: std::collections::BTreeSet::new(),
            hang_gate: Arc::new((Mutex::new(false), std::sync::Condvar::new())),
        }
    }
}

impl FakeHostProbes {
    /// Let every hung probe return (tests call it when they are done).
    pub fn release_hangs(&self) {
        let (lock, cvar) = &*self.hang_gate;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }

    /// Calls made to probe `name` so far.
    pub fn call_count(&self, name: &str) -> usize {
        self.calls.lock().unwrap().get(name).copied().unwrap_or(0)
    }

    /// A delay models a native call that cannot be interrupted: it ignores the
    /// deadline on purpose.
    fn maybe_delay_or_err(&self, name: &str) -> Result<(), ProbeError> {
        *self
            .calls
            .lock()
            .unwrap()
            .entry(name.to_owned())
            .or_default() += 1;
        if self.hangs.contains(name) {
            let (lock, cvar) = &*self.hang_gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cvar.wait(released).unwrap();
            }
        }
        if let Some(&d) = self.delays.get(name) {
            thread::sleep(d);
        }
        if let Some(err) = self.errors.get(name) {
            return Err(err.clone());
        }
        Ok(())
    }
}

impl HostProbes for FakeHostProbes {
    fn supported(&self) -> bool {
        self.supported
    }

    fn in_flight(&self) -> Option<&ProbeSlots> {
        Some(&self.slots)
    }

    fn os_version(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.maybe_delay_or_err("os")?;
        let build = self.facts.build;
        let ubr = self.facts.ubr;
        let edition = self.facts.edition_id.clone();
        Ok(Box::new(move |f| {
            f.build = build;
            f.ubr = ubr;
            f.edition_id = edition;
        }))
    }

    fn processor(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.maybe_delay_or_err("processor")?;
        let arch = self.facts.arch.clone();
        let firmware = self.facts.firmware;
        let slat = self.facts.slat;
        Ok(Box::new(move |f| {
            f.arch = arch;
            f.firmware = firmware;
            f.slat = slat;
        }))
    }

    fn cpu(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.maybe_delay_or_err("cpu")?;
        let hyp = self.facts.hypervisor_present;
        let man = self.facts.manufacturer.clone();
        let model = self.facts.model.clone();
        let boot = self.facts.last_boot.clone();
        Ok(Box::new(move |f| {
            f.hypervisor_present = hyp;
            f.manufacturer = man;
            f.model = model;
            f.last_boot = boot;
        }))
    }

    fn features(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.maybe_delay_or_err("features")?;
        let wsl_f = self.facts.wsl_feature;
        let vmp_f = self.facts.vm_platform_feature;
        Ok(Box::new(move |f| {
            f.wsl_feature = wsl_f;
            f.vm_platform_feature = vmp_f;
        }))
    }

    fn wsl(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.maybe_delay_or_err("wsl")?;
        let installed = self.facts.wsl_installed;
        let ver = self.facts.wsl_version.clone();
        let scan = if installed == Tri::Yes {
            self.wsl_probe
                .as_ref()
                .map(|p| discover_wsl_docker_engine(p.as_ref(), deadline))
        } else {
            None
        };
        Ok(Box::new(move |f| {
            f.wsl_installed = installed;
            f.wsl_version = ver;
            if let Some(scan) = scan {
                scan.apply(f);
            }
        }))
    }

    fn docker(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.maybe_delay_or_err("docker")?;
        let installed = self.facts.docker_desktop_installed;
        let running = self.facts.docker_desktop_running;
        let started = self.facts.docker_desktop_started;
        let service = self.facts.docker_service.clone();
        let backend = self.facts.docker_backend.clone();
        let reason = if running == Tri::Yes {
            if let Some(ref pinger) = self.pipe_pinger {
                probe_docker_desktop_pipes(|host| pinger(host)).to_owned()
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        Ok(Box::new(move |f| {
            f.docker_desktop_installed = installed;
            f.docker_desktop_running = running;
            f.docker_desktop_started = started;
            f.docker_service = service;
            f.docker_backend = backend;
            f.desktop_engine_reason = reason;
        }))
    }

    fn account(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.maybe_delay_or_err("account")?;
        let sid = self.facts.user_sid.clone();
        let group = self.facts.docker_users_group;
        let listed = self.facts.docker_users_listed;
        let token = self.facts.docker_users_token;
        Ok(Box::new(move |f| {
            f.user_sid = sid;
            f.docker_users_group = group;
            f.docker_users_listed = listed;
            f.docker_users_token = token;
        }))
    }

    fn restart(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.maybe_delay_or_err("restart")?;
        let pending = self.facts.restart_pending;
        let reasons = self.facts.restart_reasons.clone();
        Ok(Box::new(move |f| {
            f.restart_pending = pending;
            f.restart_reasons = reasons;
        }))
    }

    fn services(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
        self.maybe_delay_or_err("services")?;
        let lanman = self.facts.lanman_server.clone();
        let others = self.facts.other_hypervisors;
        let names = self.facts.other_hypervisor_names.clone();
        Ok(Box::new(move |f| {
            f.lanman_server = lanman;
            f.other_hypervisors = others;
            f.other_hypervisor_names = names;
        }))
    }
}

/// Real Windows host probes (Go `internal/winvm/probe_windows.go:1-466`,
/// `probe_wmi.go:17-33`). Keeps one in-flight flag per probe kind, so a stalled
/// read is never started twice (M5). Build it once and reuse it.
#[cfg(windows)]
#[allow(unsafe_code)]
#[derive(Debug, Default)]
pub struct SystemHostProbes {
    slots: ProbeSlots,
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win_impl {
    use super::*;
    use crate::elevated::{encode_command, windows_powershell_in};
    use crate::engine_local::docker_desktop_engine_reason_by;
    use crate::facts::{
        BACKEND_UNKNOWN, CPU_SCRIPT, FEATURE_SCRIPT, Tri, apply_processor_facts, docker_backend,
        other_hypervisors, parse_cim, parse_wsl_version, restart_pending, settings_file_found,
        start_type_name,
    };
    use crate::proc_util::{BoundedExecError, run_command_bounded};
    use crate::wsl_engine::{SystemWslEngineProbe, discover_wsl_docker_engine};
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::ptr;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_INVALID_DATA, ERROR_NO_MORE_FILES,
        ERROR_NONE_MAPPED, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SUCCESS, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::NetworkManagement::NetManagement::{
        LOCALGROUP_MEMBERS_INFO_0, MAX_PREFERRED_LENGTH, NetApiBufferFree, NetLocalGroupGetMembers,
    };
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{
        CheckTokenMembership, EqualSid, GetTokenInformation, LookupAccountNameW, TOKEN_QUERY,
        TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_64KEY, REG_DWORD,
        REG_MULTI_SZ, REG_SZ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW,
        QueryServiceConfigW, QueryServiceStatus, SC_HANDLE, SC_MANAGER_CONNECT,
        SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING,
        SERVICE_STATUS, SERVICE_STOPPED,
    };
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, IsProcessorFeaturePresent, IsWow64Process2, OpenProcessToken,
        PF_SECOND_LEVEL_ADDRESS_TRANSLATION, PF_VIRT_FIRMWARE_ENABLED,
    };
    use windows_sys::Win32::System::WindowsProgramming::GetComputerNameW;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn system_directory() -> Result<String, String> {
        let mut buf = vec![0u16; 260];
        let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
        if len == 0 || (len as usize) >= buf.len() {
            return Err("GetSystemDirectoryW failed".to_owned());
        }
        Ok(OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned())
    }

    /// Read the local computer name via `GetComputerNameW` (m4, matching Go
    /// `windows.ComputerName()` instead of `COMPUTERNAME` env var).
    fn computer_name() -> Option<String> {
        let mut buf = vec![0u16; 256];
        let mut size = buf.len() as u32;
        let ok = unsafe { GetComputerNameW(buf.as_mut_ptr(), &mut size) };
        if ok == 0 || size == 0 {
            return None;
        }
        Some(
            OsString::from_wide(&buf[..size as usize])
                .to_string_lossy()
                .into_owned(),
        )
    }

    fn run_cim_script(script: &str, deadline: Instant) -> Result<FactPatch, ProbeError> {
        let timeout = time_left(deadline)?;
        let sys_dir = system_directory().map_err(ProbeError::Message)?;
        let ps = windows_powershell_in(&sys_dir).map_err(ProbeError::Message)?;
        let enc = encode_command(script);
        let mut cmd = Command::new(ps);
        cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &enc])
            .creation_flags(CREATE_NO_WINDOW);
        let output = run_command_bounded(&mut cmd, timeout).map_err(|e| match e {
            BoundedExecError::TimedOut => ProbeError::TimedOut,
            BoundedExecError::Io(m) => ProbeError::Message(format!("PowerShell: {m}")),
        })?;
        if !output.status.success() {
            let code = output.status.code().unwrap_or(1);
            return Err(ProbeError::Message(format!(
                "PowerShell: exit status {code}"
            )));
        }
        let cim = parse_cim(&output.stdout).map_err(ProbeError::Message)?;
        Ok(Box::new(move |f| cim.apply(f)))
    }

    fn reg_open_read(root: HKEY, subkey: &str) -> Result<HKEY, u32> {
        let wide = wide_null(subkey);
        let mut hkey: HKEY = ptr::null_mut();
        let rc = unsafe {
            RegOpenKeyExW(
                root,
                wide.as_ptr(),
                0,
                KEY_QUERY_VALUE | KEY_WOW64_64KEY,
                &mut hkey,
            )
        };
        if rc == ERROR_SUCCESS {
            Ok(hkey)
        } else {
            Err(rc)
        }
    }

    fn reg_read_string(hkey: HKEY, name: &str) -> Result<String, u32> {
        let wide = wide_null(name);
        let mut ty: u32 = 0;
        let mut len: u32 = 0;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                wide.as_ptr(),
                ptr::null_mut(),
                &mut ty,
                ptr::null_mut(),
                &mut len,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(rc);
        }
        if ty != REG_SZ || len < 2 {
            return Err(ERROR_INVALID_DATA);
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                wide.as_ptr(),
                ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr() as *mut u8,
                &mut len,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(rc);
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(OsString::from_wide(&buf[..end])
            .to_string_lossy()
            .into_owned())
    }

    fn reg_read_u32(hkey: HKEY, name: &str) -> Result<u32, u32> {
        let wide = wide_null(name);
        let mut ty: u32 = 0;
        let mut val: u32 = 0;
        let mut len: u32 = std::mem::size_of::<u32>() as u32;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                wide.as_ptr(),
                ptr::null_mut(),
                &mut ty,
                (&mut val as *mut u32) as *mut u8,
                &mut len,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(rc);
        }
        if ty != REG_DWORD {
            return Err(ERROR_INVALID_DATA);
        }
        Ok(val)
    }

    /// Read a `REG_MULTI_SZ` value. A non-`REG_MULTI_SZ` type returns
    /// `Err(ERROR_INVALID_DATA)` so callers do not treat it as absent (m5).
    fn reg_read_multi_sz(hkey: HKEY, name: &str) -> Result<Vec<String>, u32> {
        let wide = wide_null(name);
        let mut ty: u32 = 0;
        let mut len: u32 = 0;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                wide.as_ptr(),
                ptr::null_mut(),
                &mut ty,
                ptr::null_mut(),
                &mut len,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(rc);
        }
        if ty != REG_MULTI_SZ {
            return Err(ERROR_INVALID_DATA);
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                wide.as_ptr(),
                ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr() as *mut u8,
                &mut len,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(rc);
        }
        let mut out = Vec::new();
        for slice in buf.split(|&c| c == 0) {
            if !slice.is_empty() {
                out.push(OsString::from_wide(slice).to_string_lossy().into_owned());
            }
        }
        Ok(out)
    }

    fn open_service(name: &str, access: u32) -> Result<(SC_HANDLE, SC_HANDLE), (bool, u32)> {
        let scm = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) };
        if scm.is_null() {
            return Err((false, unsafe { GetLastError() }));
        }
        let wide = wide_null(name);
        let svc = unsafe { OpenServiceW(scm, wide.as_ptr(), access) };
        if svc.is_null() {
            let err = unsafe { GetLastError() };
            unsafe { CloseServiceHandle(scm) };
            return Err((err == ERROR_SERVICE_DOES_NOT_EXIST, err));
        }
        Ok((scm, svc))
    }

    fn service_exists(name: &str) -> Tri {
        match open_service(name, SERVICE_QUERY_STATUS) {
            Ok((scm, svc)) => {
                unsafe {
                    CloseServiceHandle(svc);
                    CloseServiceHandle(scm);
                }
                Tri::Yes
            }
            Err((true, _)) => Tri::No,
            Err((false, _)) => Tri::Unknown,
        }
    }

    fn service_start_type(name: &str) -> String {
        let (scm, svc) = match open_service(name, SERVICE_QUERY_CONFIG) {
            Ok(handles) => handles,
            Err((true, _)) => return "absent".to_owned(),
            Err((false, _)) => return "unknown".to_owned(),
        };
        let mut needed: u32 = 0;
        unsafe { QueryServiceConfigW(svc, ptr::null_mut(), 0, &mut needed) };
        let res = if needed == 0 {
            "unknown".to_owned()
        } else {
            let mut buf = vec![0u8; needed as usize];
            let cfg = buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
            let ok = unsafe { QueryServiceConfigW(svc, cfg, needed, &mut needed) };
            if ok != 0 {
                start_type_name(unsafe { (*cfg).dwStartType }).to_owned()
            } else {
                "unknown".to_owned()
            }
        };
        unsafe {
            CloseServiceHandle(svc);
            CloseServiceHandle(scm);
        }
        res
    }

    fn service_state(name: &str) -> String {
        let (scm, svc) = match open_service(name, SERVICE_QUERY_STATUS) {
            Ok(handles) => handles,
            Err((true, _)) => return "absent".to_owned(),
            Err((false, _)) => return "unknown".to_owned(),
        };
        let mut st: SERVICE_STATUS = unsafe { std::mem::zeroed() };
        let ok = unsafe { QueryServiceStatus(svc, &mut st) };
        unsafe {
            CloseServiceHandle(svc);
            CloseServiceHandle(scm);
        }
        if ok == 0 {
            return "unknown".to_owned();
        }
        match st.dwCurrentState {
            SERVICE_RUNNING => "running".to_owned(),
            SERVICE_STOPPED => "stopped".to_owned(),
            SERVICE_START_PENDING => "starting".to_owned(),
            _ => "unknown".to_owned(),
        }
    }

    fn process_running(exe: &str) -> Tri {
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return Tri::Unknown;
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
        while ok != 0 {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = OsString::from_wide(&entry.szExeFile[..end])
                .to_string_lossy()
                .into_owned();
            if name.eq_ignore_ascii_case(exe) {
                unsafe { CloseHandle(snap) };
                return Tri::Yes;
            }
            ok = unsafe { Process32NextW(snap, &mut entry) };
        }
        let err = unsafe { GetLastError() };
        unsafe { CloseHandle(snap) };
        if err == ERROR_NO_MORE_FILES {
            Tri::No
        } else {
            Tri::Unknown
        }
    }

    fn docker_installed() -> Tri {
        const UNINSTALL: &str =
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Docker Desktop";
        let mut certain = true;
        for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
            match reg_open_read(root, UNINSTALL) {
                Ok(hkey) => {
                    unsafe { RegCloseKey(hkey) };
                    return Tri::Yes;
                }
                Err(ERROR_FILE_NOT_FOUND) => {}
                Err(_) => certain = false,
            }
        }
        let mut paths = Vec::new();
        if let Ok(pf) = std::env::var("ProgramFiles")
            && !pf.is_empty()
        {
            paths.push(
                PathBuf::from(pf)
                    .join("Docker")
                    .join("Docker")
                    .join("Docker Desktop.exe"),
            );
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.is_empty()
        {
            paths.push(
                PathBuf::from(local)
                    .join("Programs")
                    .join("DockerDesktop")
                    .join("Docker Desktop.exe"),
            );
        }
        for p in paths {
            match std::fs::metadata(&p) {
                Ok(_) => return Tri::Yes,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => certain = false,
            }
        }
        if certain { Tri::No } else { Tri::Unknown }
    }

    fn local_group_has(group: &str, user_sid: *mut core::ffi::c_void) -> Result<bool, u32> {
        let wide = wide_null(group);
        let mut buf: *mut u8 = ptr::null_mut();
        let mut read: u32 = 0;
        let mut total: u32 = 0;
        let mut resume: usize = 0;
        let rc = unsafe {
            NetLocalGroupGetMembers(
                ptr::null(),
                wide.as_ptr(),
                0,
                &mut buf,
                MAX_PREFERRED_LENGTH,
                &mut read,
                &mut total,
                &mut resume,
            )
        };
        if rc != 0 {
            if !buf.is_null() {
                unsafe { NetApiBufferFree(buf as *const _) };
            }
            return Err(rc);
        }
        let mut found = false;
        if !buf.is_null() && read > 0 {
            let members = unsafe {
                std::slice::from_raw_parts(buf as *const LOCALGROUP_MEMBERS_INFO_0, read as usize)
            };
            for m in members {
                if !m.lgrmi0_sid.is_null() && unsafe { EqualSid(m.lgrmi0_sid, user_sid) } != 0 {
                    found = true;
                    break;
                }
            }
        }
        if !buf.is_null() {
            unsafe { NetApiBufferFree(buf as *const _) };
        }
        Ok(found)
    }

    impl HostProbes for SystemHostProbes {
        fn in_flight(&self) -> Option<&ProbeSlots> {
            Some(&self.slots)
        }

        fn supported(&self) -> bool {
            true
        }

        fn os_version(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
            let hkey = reg_open_read(
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            )
            .map_err(|rc| ProbeError::Message(format!("registry error {rc}")))?;
            let build_text = reg_read_string(hkey, "CurrentBuild");
            let ubr = reg_read_u32(hkey, "UBR").unwrap_or(0) as i32;
            let edition = reg_read_string(hkey, "EditionID").unwrap_or_default();
            unsafe { RegCloseKey(hkey) };
            let build_text =
                build_text.map_err(|rc| ProbeError::Message(format!("registry error {rc}")))?;
            let build: i32 = build_text.trim().parse().map_err(|_| {
                ProbeError::Message(format!("CurrentBuild {build_text:?} is not a number"))
            })?;
            let edition = edition.trim().to_owned();
            Ok(Box::new(move |f| {
                f.build = build;
                f.ubr = ubr;
                f.edition_id = edition;
            }))
        }

        fn processor(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
            let mut process: u16 = 0;
            let mut native: u16 = 0;
            let ok = unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) };
            if ok == 0 {
                native = 0;
            }
            let firmware = unsafe { IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED) } != 0;
            let slat =
                unsafe { IsProcessorFeaturePresent(PF_SECOND_LEVEL_ADDRESS_TRANSLATION) } != 0;
            Ok(Box::new(move |f| {
                apply_processor_facts(f, native, firmware, slat);
            }))
        }

        fn cpu(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
            run_cim_script(CPU_SCRIPT, deadline)
        }

        fn features(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
            run_cim_script(FEATURE_SCRIPT, deadline)
        }

        fn wsl(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
            let pf = std::env::var("ProgramFiles")
                .map_err(|_| ProbeError::Message("ProgramFiles is not set".to_owned()))?;
            if pf.is_empty() {
                return Err(ProbeError::Message("ProgramFiles is not set".to_owned()));
            }
            let exe = PathBuf::from(pf).join("WSL").join("wsl.exe");
            match std::fs::metadata(&exe) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Box::new(|f| {
                        f.wsl_installed = Tri::No;
                    }));
                }
                Err(e) => return Err(ProbeError::Message(e.to_string())),
            }
            let mut cmd = Command::new(&exe);
            cmd.arg("--version")
                .env("WSL_UTF8", "1")
                .creation_flags(CREATE_NO_WINDOW);
            let version = match run_command_bounded(&mut cmd, time_left(deadline)?) {
                Ok(out) if out.status.success() => parse_wsl_version(&out.stdout),
                Ok(_) => String::new(),
                Err(BoundedExecError::TimedOut) => return Err(ProbeError::TimedOut),
                Err(_) => String::new(),
            };
            // CARRIED F: the engine scan shares this reading's deadline.
            let scan = discover_wsl_docker_engine(&SystemWslEngineProbe, deadline);
            Ok(Box::new(move |f| {
                f.wsl_installed = Tri::Yes;
                f.wsl_version = version;
                scan.apply(f);
            }))
        }

        fn docker(&self, deadline: Instant) -> Result<FactPatch, ProbeError> {
            let installed = docker_installed();
            let running = process_running("Docker Desktop.exe");
            let mut started = Tri::Unknown;
            let mut backend = BACKEND_UNKNOWN;
            if let Ok(app_data) = std::env::var("APPDATA")
                && !app_data.is_empty()
            {
                let mut stat_results = Vec::new();
                for name in ["settings-store.json", "settings.json"] {
                    let path = PathBuf::from(&app_data).join("Docker").join(name);
                    match std::fs::metadata(&path) {
                        Ok(_) => {
                            stat_results.push(Ok(()));
                            if backend == BACKEND_UNKNOWN
                                && let Ok(data) = std::fs::read(&path)
                            {
                                backend = docker_backend(&data);
                            }
                        }
                        Err(e) => stat_results.push(Err(e.kind())),
                    }
                }
                started = settings_file_found(&stat_results);
            }
            let service = service_state("com.docker.service");
            // M1: probe Docker Desktop's own named pipes via real HTTP GET /_ping
            // (Go probe_windows.go:165-167).
            let engine_reason = if running == Tri::Yes {
                // Go gives each pipe 1 s inside the reading's context
                // (engine_local.go:62-63); never past the reading's deadline.
                docker_desktop_engine_reason_by(deadline).to_owned()
            } else {
                String::new()
            };
            Ok(Box::new(move |f| {
                f.docker_desktop_installed = installed;
                f.docker_desktop_running = running;
                f.docker_desktop_started = started;
                f.docker_service = service;
                f.docker_backend = backend.to_owned();
                f.desktop_engine_reason = engine_reason;
            }))
        }

        fn account(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
            let mut token: HANDLE = ptr::null_mut();
            if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
                return Err(ProbeError::Message(format!(
                    "OpenProcessToken failed: {}",
                    unsafe { GetLastError() }
                )));
            }
            let mut needed: u32 = 0;
            unsafe { GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed) };
            let mut buf = vec![0u8; needed as usize];
            let ok = unsafe {
                GetTokenInformation(
                    token,
                    TokenUser,
                    buf.as_mut_ptr() as *mut _,
                    needed,
                    &mut needed,
                )
            };
            unsafe { CloseHandle(token) };
            if ok == 0 {
                return Err(ProbeError::Message(format!(
                    "GetTokenInformation failed: {}",
                    unsafe { GetLastError() }
                )));
            }
            let user_sid = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
            let mut sid_str_ptr: *mut u16 = ptr::null_mut();
            let sid_text = if unsafe { ConvertSidToStringSidW(user_sid, &mut sid_str_ptr) } != 0 {
                let mut len = 0usize;
                while unsafe { *sid_str_ptr.add(len) } != 0 {
                    len += 1;
                }
                let s =
                    OsString::from_wide(unsafe { std::slice::from_raw_parts(sid_str_ptr, len) })
                        .to_string_lossy()
                        .into_owned();
                unsafe { LocalFree(sid_str_ptr as *mut _) };
                s
            } else {
                String::new()
            };

            let mut group = Tri::Unknown;
            let mut listed = Tri::Unknown;
            let mut in_token = Tri::Unknown;
            if let Some(computer) = computer_name() {
                let acct = wide_null(&format!(r"{computer}\docker-users"));
                let mut sid_len: u32 = 0;
                let mut dom_len: u32 = 0;
                let mut use_kind: i32 = 0;
                unsafe {
                    LookupAccountNameW(
                        ptr::null(),
                        acct.as_ptr(),
                        ptr::null_mut(),
                        &mut sid_len,
                        ptr::null_mut(),
                        &mut dom_len,
                        &mut use_kind,
                    );
                }
                let err = unsafe { GetLastError() };
                if err == ERROR_NONE_MAPPED {
                    group = Tri::No;
                    listed = Tri::No;
                    in_token = Tri::No;
                } else if sid_len > 0 {
                    let mut gsid = vec![0u8; sid_len as usize];
                    let mut dom = vec![0u16; dom_len as usize];
                    if unsafe {
                        LookupAccountNameW(
                            ptr::null(),
                            acct.as_ptr(),
                            gsid.as_mut_ptr() as *mut _,
                            &mut sid_len,
                            dom.as_mut_ptr(),
                            &mut dom_len,
                            &mut use_kind,
                        )
                    } != 0
                    {
                        group = Tri::Yes;
                        let mut is_mem: i32 = 0;
                        if unsafe {
                            CheckTokenMembership(
                                ptr::null_mut(),
                                gsid.as_mut_ptr() as *mut _,
                                &mut is_mem,
                            )
                        } != 0
                        {
                            in_token = Tri::of(is_mem != 0);
                        }
                        if let Ok(has) = local_group_has("docker-users", user_sid) {
                            listed = Tri::of(has);
                        }
                    }
                }
            }

            Ok(Box::new(move |f| {
                f.user_sid = sid_text;
                f.docker_users_group = group;
                f.docker_users_listed = listed;
                f.docker_users_token = in_token;
            }))
        }

        fn restart(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
            let mut reasons = Vec::new();
            let mut certain = true;
            let mut key_exists = |path: &str| -> bool {
                match reg_open_read(HKEY_LOCAL_MACHINE, path) {
                    Ok(h) => {
                        unsafe { RegCloseKey(h) };
                        true
                    }
                    Err(ERROR_FILE_NOT_FOUND) => false,
                    Err(_) => {
                        certain = false;
                        false
                    }
                }
            };
            if key_exists(
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending",
            ) {
                reasons.push("cbs".to_owned());
            }
            if key_exists(
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired",
            ) {
                reasons.push("windows-update".to_owned());
            }
            match reg_open_read(
                HKEY_LOCAL_MACHINE,
                r"SYSTEM\CurrentControlSet\Control\Session Manager",
            ) {
                Ok(h) => {
                    let res = reg_read_multi_sz(h, "PendingFileRenameOperations");
                    unsafe { RegCloseKey(h) };
                    match res {
                        Ok(ops) if ops.iter().any(|v| !v.trim().is_empty()) => {
                            reasons.push("file-rename".to_owned());
                        }
                        Ok(_) | Err(ERROR_FILE_NOT_FOUND) => {}
                        Err(_) => certain = false,
                    }
                }
                Err(_) => certain = false,
            }
            let pending = restart_pending(&reasons, certain);
            Ok(Box::new(move |f| {
                f.restart_pending = pending;
                f.restart_reasons = reasons;
            }))
        }

        fn services(&self, _deadline: Instant) -> Result<FactPatch, ProbeError> {
            let lanman = service_start_type("LanmanServer");
            let (others, names) =
                other_hypervisors(service_exists("VBoxSup"), service_exists("vmx86"));
            Ok(Box::new(move |f| {
                f.lanman_server = lanman;
                f.other_hypervisors = others;
                f.other_hypervisor_names = names;
            }))
        }
    }
}

/// Return the default OS host probes (`SystemHostProbes` on Windows,
/// `UnsupportedHostProbes` elsewhere).
pub fn system_host_probes() -> Arc<dyn HostProbes> {
    #[cfg(windows)]
    {
        Arc::new(SystemHostProbes::default())
    }
    #[cfg(not(windows))]
    {
        Arc::new(UnsupportedHostProbes)
    }
}
