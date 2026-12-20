//! CARRIED F: Discover a Docker Engine running inside a WSL2 distribution
//! (`wsl -l -v`, then probe that distro's engine), and surface a preflight line
//! when no engine answers (`plan/CARRIED.md:76`, `plan/DESKTOP.md:312`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Preflight message shown when neither Docker Desktop nor any WSL2 distro
/// Docker Engine answers (`plan/CARRIED.md:76`).
pub const PREFLIGHT_NO_ENGINE_SIGNED_IN_SESSION: &str = "No Docker engine answered (neither Docker Desktop nor a WSL2 distribution). Docker Desktop must run in a signed-in Windows session, or start Docker Engine inside a WSL2 distribution.";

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
    /// Endpoint URI / relay address (e.g. `wsl://Ubuntu/var/run/docker.sock` or `tcp://127.0.0.1:2375`).
    pub host: String,
    /// Whether GPU passthrough (e.g. `/dev/dxg` or `nvidia-smi`) is available in this distro.
    pub gpu_available: bool,
}

/// A discovered WSL2 Docker Engine offered as a runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslDockerEngine {
    pub distro: String,
    pub is_default: bool,
    pub os_type: String,
    pub version: String,
    pub host: String,
    pub gpu_available: bool,
}

/// Result of WSL2 Docker Engine discovery (CARRIED F).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslDiscoveryResult {
    /// Discovered running WSL2 Docker Engine, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<WslDockerEngine>,
    /// All distros reported by `wsl -l -v`.
    pub distros: Vec<WslDistro>,
    /// Non-empty preflight line when no WSL2 Docker Engine answered.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preflight_message: String,
}

/// Abstraction over `wsl.exe` so CARRIED F tests run on macOS, Linux, and Windows.
pub trait WslEngineProbe: Send + Sync {
    /// Raw bytes from `wsl.exe -l -v` (may be UTF-16LE with/without BOM, or UTF-8).
    fn list_distros_raw(&self) -> Result<Vec<u8>, String>;

    /// Probe a running WSL2 distro for a Docker Engine (socket / `DOCKER_HOST` / `docker info` + GPU).
    fn probe_distro_engine(&self, distro: &str) -> Result<Option<WslDistroEngineInfo>, String>;
}

/// Decode `wsl -l -v` output (UTF-16LE with or without BOM, or UTF-8) into structured
/// [`WslDistro`] rows.
///
/// Example `wsl -l -v` output:
/// ```text
///   NAME                   STATE           VERSION
/// * Ubuntu-24.04           Running         2
///   docker-desktop         Stopped         2
///   Debian                 Running         1
/// ```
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
    // wsl.exe without WSL_UTF8=1 writes UTF-16LE without BOM (every other byte is NUL for ASCII).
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
/// When no WSL2 distro engine answers, returns `engine: None` with
/// [`PREFLIGHT_NO_ENGINE_SIGNED_IN_SESSION`].
pub fn discover_wsl_docker_engine(probe: &dyn WslEngineProbe) -> WslDiscoveryResult {
    let distros = match probe.list_distros_raw() {
        Ok(raw) => parse_wsl_list_verbose(&raw),
        Err(_) => {
            return WslDiscoveryResult {
                engine: None,
                distros: Vec::new(),
                preflight_message: PREFLIGHT_NO_ENGINE_SIGNED_IN_SESSION.to_owned(),
            };
        }
    };

    // Candidates: running WSL2 user distros, default first.
    let mut candidates: Vec<&WslDistro> = distros
        .iter()
        .filter(|d| d.is_running_wsl2() && !d.is_docker_desktop_internal())
        .collect();
    candidates.sort_by_key(|d| !d.is_default);

    for distro in candidates {
        if let Ok(Some(info)) = probe.probe_distro_engine(&distro.name)
            && info.os_type.eq_ignore_ascii_case("linux")
        {
            return WslDiscoveryResult {
                engine: Some(WslDockerEngine {
                    distro: distro.name.clone(),
                    is_default: distro.is_default,
                    os_type: info.os_type,
                    version: info.server_version,
                    host: info.host,
                    gpu_available: info.gpu_available,
                }),
                distros,
                preflight_message: String::new(),
            };
        }
    }

    WslDiscoveryResult {
        engine: None,
        distros,
        preflight_message: PREFLIGHT_NO_ENGINE_SIGNED_IN_SESSION.to_owned(),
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
    fn list_distros_raw(&self) -> Result<Vec<u8>, String> {
        self.list_output.clone()
    }

    fn probe_distro_engine(&self, distro: &str) -> Result<Option<WslDistroEngineInfo>, String> {
        Ok(self.engines.get(distro).cloned())
    }
}

/// Real Windows `wsl.exe` probe (`#[cfg(windows)]`).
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

#[cfg(windows)]
impl WslEngineProbe for SystemWslEngineProbe {
    fn list_distros_raw(&self) -> Result<Vec<u8>, String> {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let exe = Self::wsl_exe()?;
        let out = Command::new(exe)
            .args(["-l", "-v"])
            .env("WSL_UTF8", "1")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!("wsl -l -v exited with {}", out.status));
        }
        Ok(out.stdout)
    }

    fn probe_distro_engine(&self, distro: &str) -> Result<Option<WslDistroEngineInfo>, String> {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let exe = Self::wsl_exe()?;
        let out = Command::new(&exe)
            .args([
                "-d",
                distro,
                "--",
                "sh",
                "-lc",
                "docker info --format '{{.OSType}}|{{.ServerVersion}}' 2>/dev/null",
            ])
            .env("WSL_UTF8", "1")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Ok(None);
        }
        let line = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let Some((os_type, version)) = line.split_once('|') else {
            return Ok(None);
        };
        if os_type.is_empty() {
            return Ok(None);
        }
        let gpu_available = Command::new(&exe)
            .args([
                "-d",
                distro,
                "--",
                "sh",
                "-lc",
                "test -e /dev/dxg || command -v nvidia-smi >/dev/null 2>&1",
            ])
            .env("WSL_UTF8", "1")
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .is_ok_and(|s| s.success());
        let host = std::env::var("DOCKER_HOST")
            .ok()
            .filter(|h| !h.trim().is_empty())
            .unwrap_or_else(|| format!("wsl://{distro}/var/run/docker.sock"));
        Ok(Some(WslDistroEngineInfo {
            os_type: os_type.trim().to_owned(),
            server_version: version.trim().to_owned(),
            host,
            gpu_available,
        }))
    }
}
