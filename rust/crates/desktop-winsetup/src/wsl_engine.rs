//! CARRIED F: Discover a Docker Engine running inside a WSL2 distribution
//! (`wsl -l -v`, then probe that distro's engine), and surface a localized
//! preflight line when no engine answers (`plan/CARRIED.md:76`, `plan/DESKTOP.md:312`).
//!
//! C1 / m10 contract:
//! - Never invents a fake URI scheme (`wsl://...`) and never copies the Windows
//!   `DOCKER_HOST` into a distro's engine record.
//! - Reports a discovered WSL2 engine as an offer (`WslDockerEngine`) without
//!   falsely claiming `RuntimeStatus.available = true` while no relay/dialer exists.
//! - Runs only inside the host-facts probe, under the snapshot's one deadline with
//!   process kill, never synchronously inside `CheckRuntime`.

use crate::facts::HostFacts;
use cashpilot_desktop_app::i18n;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Instant;

/// i18n key for the CARRIED F preflight line when neither Docker Desktop nor any
/// WSL2 distribution Docker Engine answers.
pub const KEY_WSL_NO_ENGINE_PREFLIGHT: &str = "go.runtime.engine.wslNoEnginePreflight";

/// Localized preflight line for CARRIED F (`plan/CARRIED.md:76`).
pub fn wsl_no_engine_preflight(locale: &str) -> String {
    i18n::t(locale, KEY_WSL_NO_ENGINE_PREFLIGHT, &[])
}

/// Internal Docker Desktop WSL2 distros (not user-managed Docker Engine distros).
const DOCKER_DESKTOP_INTERNAL_DISTROS: [&str; 2] = ["docker-desktop", "docker-desktop-data"];

/// One row parsed from `wsl -l -v`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslDistro {
    pub name: String,
    pub state: String,
    pub version: u8,
    pub is_default: bool,
}

impl WslDistro {
    pub fn is_running_wsl2(&self) -> bool {
        self.version == 2 && self.state.eq_ignore_ascii_case("running")
    }

    pub fn is_docker_desktop_internal(&self) -> bool {
        DOCKER_DESKTOP_INTERNAL_DISTROS
            .iter()
            .any(|d| self.name.eq_ignore_ascii_case(d))
    }
}

/// Answer from probing one WSL2 distro for a running Docker Engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslDistroEngineInfo {
    /// Engine OS type reported by Docker (e.g. `"linux"`).
    pub os_type: String,
    /// Docker Engine server version (e.g. `"27.3.1"`).
    pub server_version: String,
    /// Real dialable endpoint (e.g. a configured relay or TCP `DOCKER_HOST` inside
    /// the distro), or `None` when only the distro-local Unix socket exists and no
    /// Windows-side relay is running yet. Never an invented scheme and never the
    /// Windows `DOCKER_HOST`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker_host: Option<String>,
    /// Whether GPU passthrough (e.g. `/dev/dxg` or `nvidia-smi`) is available in this distro.
    pub gpu_available: bool,
}

/// A discovered WSL2 Docker Engine offered as a runtime candidate.
///
/// Until a Windows-side relay or dialable `docker_host` is active, `reachable` is
/// `false` so callers never falsely treat `RuntimeStatus.available` as `true` (C1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslDockerEngine {
    pub distro: String,
    pub is_default: bool,
    pub os_type: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker_host: Option<String>,
    pub gpu_available: bool,
    pub reachable: bool,
}

/// Result of WSL2 Docker Engine discovery (CARRIED F).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslDiscoveryResult {
    /// Discovered running WSL2 Docker Engine offer, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<WslDockerEngine>,
    /// All distros reported by `wsl -l -v`.
    pub distros: Vec<WslDistro>,
    /// `true` when the scan ended on its own: an engine was found, or every
    /// candidate distro answered. `false` when the list failed or the deadline cut
    /// the scan short, so "no engine" is not proven.
    pub completed: bool,
}

/// Problem key set on [`HostFacts`] when the WSL engine scan did not finish.
pub const PROBLEM_WSL_ENGINE: &str = "wslEngine";

impl WslDiscoveryResult {
    /// Write the scan into the host facts: the offer, and a `wslEngine` problem
    /// when the scan could not finish (so no preflight line claims "no engine").
    pub fn apply(self, f: &mut HostFacts) {
        if !self.completed {
            f.problems
                .insert(PROBLEM_WSL_ENGINE.to_owned(), "timed out".to_owned());
        }
        f.wsl_docker_engine = self.engine;
    }
}

/// Abstraction over `wsl.exe` so CARRIED F tests run on macOS, Linux, and Windows.
///
/// Both calls receive the scan's one deadline and must return by it (the real probe
/// kills `wsl.exe` there).
pub trait WslEngineProbe: Send + Sync {
    /// Raw bytes from `wsl.exe -l -v` (may be UTF-16LE with/without BOM, or UTF-8).
    fn list_distros_raw(&self, deadline: Instant) -> Result<Vec<u8>, String>;

    /// Probe a running WSL2 distro for a Docker Engine and its GPU.
    fn probe_distro_engine(
        &self,
        distro: &str,
        deadline: Instant,
    ) -> Result<Option<WslDistroEngineInfo>, String>;
}

/// Decode `wsl -l -v` output (UTF-16LE with or without BOM, or UTF-8) into structured
/// [`WslDistro`] rows.
pub fn parse_wsl_list_verbose(raw: &[u8]) -> Vec<WslDistro> {
    let text = decode_wsl_output(raw);
    let mut distros = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (is_default, rest) = if let Some(after) = trimmed.strip_prefix('*') {
            (true, after.trim())
        } else {
            (false, trimmed)
        };
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        if tokens.len() < 3 {
            continue;
        }
        // Last token must be a numeric WSL version (1 or 2); skips the header row
        // ("NAME STATE VERSION" in any OS locale).
        let Ok(version) = tokens[tokens.len() - 1].parse::<u8>() else {
            continue;
        };
        let state = tokens[tokens.len() - 2].to_owned();
        let name = tokens[..tokens.len() - 2].join(" ");
        if name.is_empty() {
            continue;
        }
        distros.push(WslDistro {
            name,
            state,
            version,
            is_default,
        });
    }
    distros
}

fn decode_wsl_output(raw: &[u8]) -> String {
    if raw.len() >= 2 && raw[0] == 0xFF && raw[1] == 0xFE {
        return decode_utf16le(&raw[2..]);
    }
    if raw.len() >= 3 && raw[0] == 0xEF && raw[1] == 0xBB && raw[2] == 0xBF {
        return String::from_utf8_lossy(&raw[3..]).into_owned();
    }
    if raw.len() >= 2
        && raw.len().is_multiple_of(2)
        && raw.iter().skip(1).step_by(2).any(|&b| b == 0)
    {
        return decode_utf16le(raw);
    }
    String::from_utf8_lossy(raw).into_owned()
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    String::from_utf16_lossy(&units)
}

/// Discover a running Linux Docker Engine inside a WSL2 distribution.
///
/// Order of preference:
/// 1. Default running WSL2 distro (excluding `docker-desktop` / `docker-desktop-data`)
/// 2. Any other running WSL2 distro in `wsl -l -v` order
///
/// One `deadline` bounds the whole scan: the list and every distro probe get the
/// same deadline, and no distro is probed once it has passed. The host probe passes
/// its snapshot deadline, so the scan ends inside the host reading (Go passes one
/// context through the reading, `internal/winvm/probe.go:50-113`).
pub fn discover_wsl_docker_engine(
    probe: &dyn WslEngineProbe,
    deadline: Instant,
) -> WslDiscoveryResult {
    if Instant::now() >= deadline {
        return WslDiscoveryResult::default();
    }
    let distros = match probe.list_distros_raw(deadline) {
        Ok(raw) => parse_wsl_list_verbose(&raw),
        Err(_) => return WslDiscoveryResult::default(),
    };

    let mut candidates: Vec<&WslDistro> = distros
        .iter()
        .filter(|d| d.is_running_wsl2() && !d.is_docker_desktop_internal())
        .collect();
    candidates.sort_by_key(|d| !d.is_default);

    let mut completed = true;
    for distro in candidates {
        if Instant::now() >= deadline {
            completed = false;
            break;
        }
        match probe.probe_distro_engine(&distro.name, deadline) {
            Ok(Some(info)) if info.os_type.eq_ignore_ascii_case("linux") => {
                let reachable = info
                    .docker_host
                    .as_deref()
                    .is_some_and(|h| h.starts_with("tcp://") || h.starts_with("npipe://"));
                return WslDiscoveryResult {
                    engine: Some(WslDockerEngine {
                        distro: distro.name.clone(),
                        is_default: distro.is_default,
                        os_type: info.os_type,
                        version: info.server_version,
                        docker_host: info.docker_host,
                        gpu_available: info.gpu_available,
                        reachable,
                    }),
                    distros,
                    completed: true,
                };
            }
            Ok(_) => {}
            // A distro that failed or timed out leaves "no engine" unproven.
            Err(_) => completed = false,
        }
    }

    WslDiscoveryResult {
        engine: None,
        distros,
        completed,
    }
}

/// Deterministic fake [`WslEngineProbe`] for cross-OS tests.
#[derive(Debug)]
pub struct FakeWslEngineProbe {
    pub list_output: Result<Vec<u8>, String>,
    pub engines: BTreeMap<String, WslDistroEngineInfo>,
}

impl Default for FakeWslEngineProbe {
    fn default() -> Self {
        Self::empty()
    }
}

impl FakeWslEngineProbe {
    pub fn empty() -> Self {
        Self {
            list_output: Ok(Vec::new()),
            engines: BTreeMap::new(),
        }
    }
}

impl WslEngineProbe for FakeWslEngineProbe {
    fn list_distros_raw(&self, _deadline: Instant) -> Result<Vec<u8>, String> {
        self.list_output.clone()
    }

    fn probe_distro_engine(
        &self,
        distro: &str,
        _deadline: Instant,
    ) -> Result<Option<WslDistroEngineInfo>, String> {
        Ok(self.engines.get(distro).cloned())
    }
}

/// Real Windows `wsl.exe` probe (`#[cfg(windows)]`), bounded with kill at deadline (M5)
/// and using non-login `sh -c` (C1) without copying Windows `DOCKER_HOST` (m10).
#[cfg(windows)]
#[derive(Debug, Default)]
pub struct SystemWslEngineProbe;

#[cfg(windows)]
impl SystemWslEngineProbe {
    fn wsl_exe() -> Result<std::path::PathBuf, String> {
        if let Ok(pf) = std::env::var("ProgramFiles")
            && !pf.is_empty()
        {
            let pkg = std::path::PathBuf::from(pf).join("WSL").join("wsl.exe");
            if std::fs::metadata(&pkg).is_ok() {
                return Ok(pkg);
            }
        }
        Err("WSL package wsl.exe is not installed".to_owned())
    }
}

/// Script run in a distro: one line `OSType|ServerVersion`, then `gpu` or `nogpu`.
/// A non-login `sh -c`, so no user profile runs (C1).
pub const WSL_ENGINE_SCRIPT: &str = "docker info --format '{{.OSType}}|{{.ServerVersion}}' 2>/dev/null || exit 1; if test -e /dev/dxg || command -v nvidia-smi >/dev/null 2>&1; then echo gpu; else echo nogpu; fi";

/// Parse [`WSL_ENGINE_SCRIPT`] output. `None` when no engine answered.
pub fn parse_wsl_engine_output(stdout: &[u8]) -> Option<WslDistroEngineInfo> {
    let text = String::from_utf8_lossy(stdout);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let (os_type, version) = lines.next()?.split_once('|')?;
    if os_type.trim().is_empty() {
        return None;
    }
    let gpu_available = lines.next() == Some("gpu");
    // Never invent a `wsl://` scheme and never copy the Windows-side DOCKER_HOST (C1, m10).
    Some(WslDistroEngineInfo {
        os_type: os_type.trim().to_owned(),
        server_version: version.trim().to_owned(),
        docker_host: None,
        gpu_available,
    })
}

#[cfg(windows)]
impl WslEngineProbe for SystemWslEngineProbe {
    fn list_distros_raw(&self, deadline: Instant) -> Result<Vec<u8>, String> {
        let out = Self::run(&["-l", "-v"], deadline)?;
        if !out.status.success() {
            return Err(format!("wsl -l -v exited with {}", out.status));
        }
        Ok(out.stdout)
    }

    fn probe_distro_engine(
        &self,
        distro: &str,
        deadline: Instant,
    ) -> Result<Option<WslDistroEngineInfo>, String> {
        let out = Self::run(
            &["-d", distro, "--exec", "sh", "-c", WSL_ENGINE_SCRIPT],
            deadline,
        )?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(parse_wsl_engine_output(&out.stdout))
    }
}

#[cfg(windows)]
impl SystemWslEngineProbe {
    /// Run `wsl.exe` with the time left before `deadline`; killed (with every
    /// process it started) when the deadline passes.
    fn run(args: &[&str], deadline: Instant) -> Result<std::process::Output, String> {
        use crate::proc_util::{BoundedExecError, run_command_bounded};
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("timed out".to_owned());
        }
        let exe = Self::wsl_exe()?;
        let mut cmd = Command::new(exe);
        cmd.args(args)
            .env("WSL_UTF8", "1")
            .creation_flags(CREATE_NO_WINDOW);
        run_command_bounded(&mut cmd, left).map_err(|e| match e {
            BoundedExecError::TimedOut => "timed out".to_owned(),
            BoundedExecError::Io(m) => m,
        })
    }
}
