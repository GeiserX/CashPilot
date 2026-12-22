//! Elevated PowerShell command construction and outcome classification
//! (Go `internal/runtime/elevated.go:11-139`, `internal/runtime/firewall.go:59-70`,
//! `internal/runtime/powershell_path.go:1-24`).

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Result of a succeeded elevated script (Go `runtime.ElevatedResult`,
/// `internal/runtime/elevated.go:16-19`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElevatedResult {
    pub restart_needed: bool,
    /// Stored as `i64` (matching 64-bit Go `int`) so unsigned winget HRESULT codes
    /// such as `0x8A150109` remain positive (m9).
    pub exit_code: i64,
}

pub const EXIT_REBOOT_REQUIRED: u32 = 3010;
pub const EXIT_REBOOT_INITIATED: u32 = 1641;

/// `ERROR_CANCELLED`: user said no at the Windows UAC prompt.
pub const EXIT_CANCELLED: u32 = 1223;
/// `ERROR_TIMEOUT`: script stopped a tool that ran past its limit.
pub const EXIT_TIMEOUT: u32 = 1460;

/// Longest command line `CreateProcess` accepts, in UTF-16 units.
pub const MAX_COMMAND_LINE: usize = 32_767;

/// PowerShell variable prepended to every admin script with the signed-in user's SID.
pub const USER_SID_VARIABLE: &str = "CashPilotUserSid";

/// Error returned by an elevated or user setup command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandError {
    /// Process exited with a Windows 32-bit status/exit code (preserving HRESULT bits).
    ExitCode(u32),
    /// Process could not start, timed out externally, or another non-exit error occurred.
    Other(String),
}

impl CommandError {
    /// Extract the 32-bit unsigned exit code if present (Go `runtime.ExitCodeOf`,
    /// `internal/runtime/elevated.go:96-102`).
    pub fn exit_code(&self) -> Option<u32> {
        match self {
            Self::ExitCode(code) => Some(*code),
            Self::Other(_) => None,
        }
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExitCode(code) => write!(f, "exit status 0x{code:08X}"),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for CommandError {}

/// Encode a PowerShell script as UTF-16LE base64 for `-EncodedCommand`
/// (Go `runtime.EncodeCommand` / `psEncode`, `internal/runtime/firewall.go:60-70`).
pub fn encode_command(script: &str) -> String {
    let utf16: Vec<u16> = script.encode_utf16().collect();
    let mut bytes = Vec::with_capacity(utf16.len() * 2);
    for u in utf16 {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    STANDARD.encode(bytes)
}

/// Full path to Windows PowerShell inside `system_dir` (e.g. `C:\Windows\System32`)
/// (Go `runtime.WindowsPowerShellIn`, `internal/runtime/powershell_path.go:18-24`).
pub fn windows_powershell_in(system_dir: &str) -> Result<String, String> {
    let dir = system_dir.trim().trim_end_matches('\\');
    let check = format!("{dir}\\");
    let b = check.as_bytes();
    if !(b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\') {
        return Err(format!("{system_dir:?} is not an absolute Windows folder"));
    }
    Ok(format!(r"{dir}\WindowsPowerShell\v1.0\powershell.exe"))
}

/// Strict grammar check for a Windows account SID: `^S-1-[0-9]+(-[0-9]+){1,15}$`
/// (Go `internal/runtime/elevated.go:112`).
pub fn is_valid_sid(sid: &str) -> bool {
    let Some(rest) = sid.strip_prefix("S-1-") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('-').collect();
    // 1 authority + 1..=15 sub-authorities => 2..=16 parts total.
    if !(2..=16).contains(&parts.len()) {
        return false;
    }
    parts
        .iter()
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Prepend `$CashPilotUserSid = '<sid>'\n` to `script` after validating `user_sid`
/// (Go `elevatedScript`, `internal/runtime/elevated.go:117-122`).
pub fn elevated_script(script: &str, user_sid: &str) -> Result<String, String> {
    if !is_valid_sid(user_sid) {
        return Err(format!("{user_sid:?} is not a Windows account SID"));
    }
    Ok(format!("${USER_SID_VARIABLE} = '{user_sid}'\n{script}"))
}

/// Short launcher that prompts via `runas` and starts System32's `powershell.exe`
/// (Go `elevatedLauncher`, `internal/runtime/elevated.go:75-90`).
pub fn elevated_launcher(enc: &str) -> String {
    [
        "$ErrorActionPreference = 'Stop'",
        "$ProgressPreference = 'SilentlyContinue'",
        "$si = New-Object System.Diagnostics.ProcessStartInfo",
        "$si.FileName = Join-Path ([Environment]::SystemDirectory) 'WindowsPowerShell\\v1.0\\powershell.exe'",
        &format!("$si.Arguments = '-NoProfile -NonInteractive -EncodedCommand {enc}'"),
        "$si.Verb = 'runas'",
        "$si.UseShellExecute = $true",
        "$si.WindowStyle = 'Hidden'",
        "try { $p = [System.Diagnostics.Process]::Start($si) } catch { $e = $_.Exception; while ($e -and -not ($e -is [System.ComponentModel.Win32Exception])) { $e = $e.InnerException }; if ($e) { exit $e.NativeErrorCode }; exit 1 }",
        "if ($null -eq $p) { exit 1 }",
        "$p.WaitForExit()",
        "exit $p.ExitCode",
    ]
    .join("; ")
}

/// Build the arguments passed to System32's `powershell.exe` after
/// `-NoProfile -NonInteractive`, enforcing `MAX_COMMAND_LINE`
/// (Go `runtime.ElevatedArgs`, `internal/runtime/elevated.go:48-68`).
pub fn elevated_args(
    script: &str,
    user_sid: &str,
    already_elevated: bool,
) -> Result<Vec<String>, String> {
    let full = elevated_script(script, user_sid)?;
    let enc = encode_command(&full);
    let args = if already_elevated {
        vec!["-EncodedCommand".to_owned(), enc]
    } else {
        vec!["-Command".to_owned(), elevated_launcher(&enc)]
    };
    let mut n = 260 + " -NoProfile -NonInteractive".len() + 2;
    for a in &args {
        n += 1 + a.encode_utf16().count() + 2;
    }
    if n > MAX_COMMAND_LINE {
        return Err(format!(
            "the admin script is too long for one Windows command line ({n} of {MAX_COMMAND_LINE} characters)"
        ));
    }
    Ok(args)
}

/// Interpret an elevated PowerShell exit code: 0 is success, 3010/1641 are
/// success with `restart_needed = true`, anything else stays an error
/// (Go `elevatedOutcome`, `internal/runtime/elevated.go:127-139`).
pub fn elevated_outcome(res: Result<(), CommandError>) -> Result<ElevatedResult, CommandError> {
    match res {
        Ok(()) => Ok(ElevatedResult::default()),
        Err(CommandError::ExitCode(code))
            if code == EXIT_REBOOT_REQUIRED || code == EXIT_REBOOT_INITIATED =>
        {
            Ok(ElevatedResult {
                restart_needed: true,
                exit_code: i64::from(code),
            })
        }
        Err(err) => Err(err),
    }
}
