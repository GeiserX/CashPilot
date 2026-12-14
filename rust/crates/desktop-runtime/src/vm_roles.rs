//! Secure VM root roles: `--macvm <daemon|install|remove>` and `--vm-guard <dir> [--once boot|pass]`
//! (§1.6, §4 row 4, matrix row 29).
//!
//! Desktop 3.0 accepts these flags from its first build so existing macOS root
//! LaunchDaemons and Windows SYSTEM Scheduled Tasks never crash-loop when 3.0
//! is installed over 2.x.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

/// Frozen macOS Secure VM LaunchDaemon label (Go `internal/macvm/names.go`).
pub const MACVM_DAEMON_LABEL: &str = "cloud.cashpilot.desktop.macvm";
/// Frozen Windows Secure VM product data folder (Go `internal/winvm/names.go`).
pub const WINVM_PRODUCT_DATA_DIR: &str = r"C:\ProgramData\CashPilot\SecureVM";
pub const WINVM_MAX_LAB_INSTANCE: usize = 8;
pub const GUARD_LOG_FILE: &str = "guard.log";
pub const MAX_GUARD_LOG_BYTES: u64 = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacVmRole {
    Daemon,
    Install {
        owner: String,
        tart_home: String,
        tools: String,
        deny: Vec<IpAddr>,
        app_version: String,
    },
    Remove {
        owner: String,
        tart_home: String,
        tools: String,
    },
}

/// Parse `--macvm <role> [flags...]` matching Go `internal/macvm/cli.go:33-86`.
pub fn parse_macvm_args(
    role: &str,
    args: &[String],
    default_app_version: &str,
) -> Result<MacVmRole, String> {
    let mut owner = String::new();
    let mut tart_home = String::new();
    let mut tools = String::new();
    let mut deny_raw = String::new();
    let mut app_version = default_app_version.to_owned();

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let flag = arg
            .strip_prefix("--")
            .or_else(|| arg.strip_prefix('-'))
            .ok_or_else(|| format!("unexpected positional argument: {arg}"))?;
        let (name, inline_val) = match flag.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (flag, None),
        };
        let next_val = |idx: &mut usize| -> Result<String, String> {
            if let Some(v) = inline_val {
                return Ok(v.to_owned());
            }
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("flag --{name} requires a value"))
        };
        match name {
            "owner" => owner = next_val(&mut i)?,
            "tart-home" => tart_home = next_val(&mut i)?,
            "tools" => tools = next_val(&mut i)?,
            "deny" => deny_raw = next_val(&mut i)?,
            "app-version" => app_version = next_val(&mut i)?,
            other => return Err(format!("unknown --macvm flag: --{other}")),
        }
        i += 1;
    }

    match role {
        "daemon" => Ok(MacVmRole::Daemon),
        "install" => {
            let mut deny = Vec::new();
            for item in deny_raw.split(',') {
                let s = item.trim();
                if s.is_empty() {
                    continue;
                }
                let addr: IpAddr = s
                    .parse()
                    .map_err(|e| format!("invalid IP in --deny ({s}): {e}"))?;
                deny.push(addr);
            }
            Ok(MacVmRole::Install {
                owner,
                tart_home,
                tools,
                deny,
                app_version,
            })
        }
        "remove" => Ok(MacVmRole::Remove {
            owner,
            tart_home,
            tools,
        }),
        other => Err(format!(
            "unknown --macvm role {other:?}: expected daemon, install or remove"
        )),
    }
}

/// Validate that `--macvm` runs as root (matching Go `internal/macvm/cli.go:29-32`).
pub fn check_macvm_root(is_root: bool) -> Result<(), String> {
    if !is_root {
        return Err("the Secure VM's admin step must run as root".to_owned());
    }
    Ok(())
}

/// Allowed `--once` values for `--vm-guard` (Go `vm_guard.go:76-96`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmGuardOnce {
    Loop,
    Boot,
    Pass,
}

impl VmGuardOnce {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim) {
            None | Some("") => Ok(Self::Loop),
            Some("boot") => Ok(Self::Boot),
            Some("pass") => Ok(Self::Pass),
            Some(other) => Err(format!("--once takes boot or pass, not {other:?}")),
        }
    }
}

/// Validate `--vm-guard <data folder>` against the frozen allowlist so the SYSTEM
/// guard can never be pointed at an arbitrary user-controlled directory
/// (matches Go `vm_guard.go:98-113`).
pub fn validate_guard_dir(dir: &str) -> Result<String, String> {
    let clean = dir.trim().trim_end_matches(['\\', '/']);
    let mut allowed = vec![WINVM_PRODUCT_DATA_DIR.to_owned()];
    for i in 1..=WINVM_MAX_LAB_INSTANCE {
        allowed.push(format!(r"C:\ProgramData\CashPilot\SecureVM-Lab-{i}"));
    }
    for candidate in allowed {
        if clean.eq_ignore_ascii_case(&candidate) {
            return Ok(candidate);
        }
    }
    Err(format!("{dir:?} is not the Secure VM's data folder"))
}

/// Append a log line to `<dir>/guard.log`, rotating to `guard.log.1` once it
/// exceeds `max_bytes` (matching Go `vm_guard.go:126-151`).
pub fn append_rotating_guard_log(
    dir: &Path,
    line: &str,
    max_bytes: u64,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(GUARD_LOG_FILE);
    if let Ok(meta) = fs::metadata(&path)
        && meta.len().saturating_add(line.len() as u64 + 1) > max_bytes
    {
        let rotated = dir.join(format!("{GUARD_LOG_FILE}.1"));
        let _ = fs::rename(&path, &rotated);
    }
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| e.to_string())?;
    writeln!(f, "{line}").map_err(|e| e.to_string())?;
    Ok(path)
}
