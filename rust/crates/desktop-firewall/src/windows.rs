//! Windows host firewall rule generation, parsing, and execution (NetFirewall / PowerShell).
//!
//! Matches Go `worker_api_firewall.go` and `internal/runtime/firewall_windows.go`:
//! - Single-quoted PowerShell literals escape both ASCII `'` and Unicode curly quotes
//!   (U+2018..=U+201B), preventing injection from user paths like `O’Brien`.
//! - Before the scoped Allow rule is created or updated, the inbound Block rules for
//!   this program that cover TCP on the port are checked. Only the Block rules Windows
//!   makes itself when someone presses Cancel on its own prompt (`TCP Query User{...}`)
//!   are removed, as Go removes them. Any other Block rule is policy CashPilot did not
//!   make: it is left in place and the install stops with an error naming it.
//! - The Allow rule carries an owner tag for the data folder that installed it (in its
//!   Description). Removal deletes only an untagged rule or one with this folder's tag,
//!   because the rule name is the same for every data folder on the computer.
//! - Elevated writes take `<pairing.json>.lock` and verify the pairing revision before
//!   mutating the firewall, so a stale UAC prompt cannot race a newer pairing.
//! - Always invokes `powershell.exe` from `%SystemRoot%\System32\WindowsPowerShell\v1.0`
//!   (never from `PATH`) with `-EncodedCommand` (UTF-16LE base64).

use base64::Engine;
use cashpilot_desktop_app::{
    FirewallError, FirewallRuleGuard, FirewallRuleSpec, FirewallRuleState,
};
use serde::Deserialize;
use std::net::IpAddr;
#[cfg(target_os = "windows")]
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

/// Helper PowerShell function matching Go `blocksPortFilter`: checks whether a port filter
/// covers TCP on `$port` (Protocol Any/TCP/6, LocalPort Any, exact port, or range `lo-hi`).
pub const BLOCKS_PORT_FILTER: &str = r#"function Test-CoversPort($pf, [int]$port) {
  if ($null -eq $pf) { return $false }
  if (@('Any', 'TCP', '6') -notcontains [string]$pf.Protocol) { return $false }
  foreach ($p in @($pf.LocalPort)) {
    $p = [string]$p
    if ($p -eq 'Any' -or $p -eq [string]$port) { return $true }
    if ($p -match '^(\d+)-(\d+)$' -and [int]$Matches[1] -le $port -and $port -le [int]$Matches[2]) { return $true }
  }
  return $false
}"#;

/// Escape `s` as a PowerShell single-quoted literal.
///
/// Inside single quotes, PowerShell terminates the string at ASCII `'` and also at
/// Unicode curly quotes U+2018..=U+201B. Doubling each prevents breakout (e.g. `O’Brien`).
pub fn ps_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        out.push(ch);
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Encode a PowerShell script as UTF-16LE base64 for `-EncodedCommand`.
pub fn ps_encode(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Prefix of the owner tag kept in the Allow rule's Description.
pub const OWNER_TAG_PREFIX: &str = "CashPilot server commands; folder ";

/// The owner tag of the data folder whose `pairing.json` is at `pairing_path`: the first
/// 16 hex digits of the SHA-256 of the path (compared without regard to case on
/// Windows, where paths are not case-sensitive). It names the folder without putting
/// the path, which can carry the user name, into the firewall settings.
pub fn owner_tag(pairing_path: &std::path::Path) -> String {
    use sha2::{Digest, Sha256};
    let mut path = pairing_path.to_string_lossy().into_owned();
    if cfg!(windows) {
        path = path.to_lowercase();
    }
    let digest = Sha256::digest(path.as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Build the PowerShell script that creates or updates the scoped inbound Allow rule.
/// Same as [`add_rule_script_owned`] with no owner tag.
pub fn add_rule_script(spec: &FirewallRuleSpec) -> String {
    add_rule_script_owned(spec, None)
}

/// Build the PowerShell script that creates or updates the scoped inbound Allow rule,
/// tagged with `owner` (see [`owner_tag`]) when given.
///
/// Inbound Block rules for this program that cover TCP on the port win over the Allow
/// rule. The script removes only the ones Windows made itself from its own prompt
/// (named `TCP Query User{...}` or `UDP Query User{...}`), and only when
/// `spec.remove_conflicting_blocks` asks for it. Any other such Block rule is someone
/// else's policy: nothing is changed, and the script fails with the rules' names.
pub fn add_rule_script_owned(spec: &FirewallRuleSpec, owner: Option<&str>) -> String {
    let subnets: Vec<String> = spec.remote_subnets.iter().map(|s| ps_literal(s)).collect();
    let id = ps_literal(&spec.id);
    let display = ps_literal(if spec.display_name.is_empty() {
        &spec.id
    } else {
        &spec.display_name
    });
    let direction = if spec.direction.is_empty() {
        "Inbound"
    } else {
        &spec.direction
    };
    let action = if spec.action.is_empty() {
        "Allow"
    } else {
        &spec.action
    };
    let protocol = if spec.protocol.is_empty() {
        "TCP"
    } else {
        &spec.protocol
    };
    let profile = if spec.profile.is_empty() {
        "Private"
    } else {
        &spec.profile
    };
    // `-RemotePort Any`: an update must also undo a remote-port filter edited in by
    // hand, or the rule would stay narrower than its definition.
    let mut scope = format!(
        " -Enabled True -Direction {} -Action {} -Protocol {} -LocalPort {} -RemotePort Any -Profile {} -Program {}",
        ps_literal(direction),
        ps_literal(action),
        ps_literal(protocol),
        spec.port,
        ps_literal(profile),
        ps_literal(&spec.program),
    );
    if !subnets.is_empty() {
        scope.push_str(&format!(" -RemoteAddress @({})", subnets.join(",")));
    }
    if let Some(tag) = owner {
        scope.push_str(&format!(
            " -Description {}",
            ps_literal(&format!("{OWNER_TAG_PREFIX}{tag}"))
        ));
    }

    let mut lines = vec!["$ErrorActionPreference = 'Stop'".to_owned()];
    lines.push(BLOCKS_PORT_FILTER.to_owned());
    lines.push(format!(
        "$conflicts = @(Get-NetFirewallApplicationFilter -Program {} -ErrorAction SilentlyContinue | \
         Get-NetFirewallRule -ErrorAction SilentlyContinue | \
         Where-Object {{ $_.Direction -eq 'Inbound' -and $_.Action -eq 'Block' -and \
         (Test-CoversPort ($_ | Get-NetFirewallPortFilter) {}) }})",
        ps_literal(&spec.program),
        spec.port
    ));
    lines.push(
        "$fromPrompt = @($conflicts | Where-Object { [string]$_.Name -like 'TCP Query User{*' -or [string]$_.Name -like 'UDP Query User{*' })"
            .to_owned(),
    );
    lines.push(
        "$others = @($conflicts | Where-Object { -not ([string]$_.Name -like 'TCP Query User{*' -or [string]$_.Name -like 'UDP Query User{*') })"
            .to_owned(),
    );
    lines.push(format!(
        "if ($others.Count -gt 0) {{ throw ('An inbound Block rule that CashPilot did not make covers TCP port {} for this program, so it stays in place and blocks server commands: ' + (($others | ForEach-Object {{ [string]$_.DisplayName }}) -join ', ')) }}",
        spec.port
    ));
    if spec.remove_conflicting_blocks {
        lines.push("$fromPrompt | Remove-NetFirewallRule".to_owned());
    }
    lines.push(format!(
        "if (Get-NetFirewallRule -Name {id} -ErrorAction SilentlyContinue) {{"
    ));
    lines.push(format!(
        "  Set-NetFirewallRule -Name {id}{scope} | Out-Null"
    ));
    lines.push("} else {".to_owned());
    lines.push(format!(
        "  New-NetFirewallRule -Name {id} -DisplayName {display}{scope} | Out-Null"
    ));
    lines.push("}".to_owned());
    lines.push("exit 0".to_owned());
    lines.join("\n")
}

/// Build the PowerShell script that deletes a named firewall rule. Same as
/// [`remove_rule_script_owned`] with no owner tag.
pub fn remove_rule_script(id: &str) -> String {
    remove_rule_script_owned(id, None)
}

/// Build the PowerShell script that deletes a named firewall rule.
///
/// The lookup reports its errors, as the inspection does: only a lookup that worked
/// and found nothing is an idempotent success. The rule name is shared by every data
/// folder on the computer, so a rule is deleted only when its Description carries no
/// owner tag (a rule from Go or from before the tag) or carries `owner`. A rule tagged
/// for another folder is left in place and the script fails.
pub fn remove_rule_script_owned(id: &str, owner: Option<&str>) -> String {
    let theirs = match owner {
        Some(tag) => format!("$Matches[1] -cne {}", ps_literal(tag)),
        None => "$true".to_owned(),
    };
    [
        "$ErrorActionPreference = 'Stop'".to_owned(),
        format!(
            "$rule = Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object {{ $_.Name -eq {} }} | Select-Object -First 1",
            ps_literal(id)
        ),
        "if ($null -ne $rule) {".to_owned(),
        format!(
            "  if ([string]$rule.Description -match {} -and ({theirs})) {{ throw 'The firewall rule belongs to another CashPilot data folder on this computer, so it stays in place.' }}",
            ps_literal(&format!("^{}([0-9a-f]+)$", OWNER_TAG_PREFIX.replace(';', ";")))
        ),
        "  $rule | Remove-NetFirewallRule".to_owned(),
        "}".to_owned(),
        "exit 0".to_owned(),
    ]
    .join("\n")
}

/// Build the PowerShell script that inspects a named firewall rule and prints JSON.
///
/// Go `namedFirewallRuleScript` (`internal/runtime/firewall.go:205-217`) lists the
/// persistent rules and filters them by name, under `$ErrorActionPreference = 'Stop'`:
/// a lookup that fails ends the script with an error, so the caller keeps a pending
/// removal. Only an empty result prints `Found = false`.
pub fn named_firewall_rule_script(id: &str) -> String {
    format!(
        r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$rule = Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object {{ $_.Name -eq {id} }} | Select-Object -First 1
if ($null -eq $rule) {{
  @{{ Found = $false }} | ConvertTo-Json -Compress
  exit 0
}}
$app = $rule | Get-NetFirewallApplicationFilter | Select-Object -First 1
$pf = $rule | Get-NetFirewallPortFilter | Select-Object -First 1
$af = $rule | Get-NetFirewallAddressFilter | Select-Object -First 1
@{{
  Found = $true
  Program = [string]$app.Program
  Enabled = [string]$rule.Enabled
  Direction = [string]$rule.Direction
  Action = [string]$rule.Action
  Profile = [string]$rule.Profile
  Port = [string](@($pf.LocalPort) -join ',')
  RemotePort = [string](@($pf.RemotePort) -join ',')
  Protocol = [string]$pf.Protocol
  Remote = @($af.RemoteAddress | ForEach-Object {{ [string]$_ }})
}} | ConvertTo-Json -Compress
exit 0"#,
        id = ps_literal(id)
    )
}

/// Wrap `script` with the pairing-revision lock guard (matches Go `runFirewallScript`).
///
/// When `firewall_program` is `Some(prog)`, the guard checks that the pairing is not
/// suspended, `removeFirewall` is not true, and `firewallProgram == prog`. When `None`
/// (removal), it checks that `removeFirewall == true`.
pub fn guarded_script(
    script: &str,
    guard: &FirewallRuleGuard,
    firewall_program: Option<&str>,
) -> String {
    let lock_path = format!("{}.lock", guard.pairing_path.display());
    let pairing_path = guard.pairing_path.display().to_string();
    let expect = match firewall_program {
        Some(prog) if !prog.is_empty() => format!(
            "$pending.suspended -ne $true -and $pending.removeFirewall -ne $true -and $pending.firewallProgram -eq {}",
            ps_literal(prog)
        ),
        _ => "$pending.removeFirewall -eq $true".to_owned(),
    };
    let body = script.strip_suffix("\nexit 0").unwrap_or(script);
    [
        "$ErrorActionPreference = 'Stop'".to_owned(),
        format!(
            "$lock = [IO.File]::Open({}, 'Open', 'ReadWrite', 'ReadWrite')",
            ps_literal(&lock_path)
        ),
        "try {".to_owned(),
        "  $lock.Lock(0, 1)".to_owned(),
        format!(
            "  $pending = Get-Content -Raw -Encoding UTF8 -LiteralPath {} | ConvertFrom-Json",
            ps_literal(&pairing_path)
        ),
        format!(
            "  if ($pending.revision -cne {} -or -not ({expect})) {{ throw 'The firewall request was superseded.' }}",
            ps_literal(&guard.pairing_revision)
        ),
        body.to_owned(),
        "} finally { $lock.Dispose() }".to_owned(),
        "exit 0".to_owned(),
    ]
    .join("\n")
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawNamedRule {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    program: String,
    #[serde(default)]
    enabled: String,
    #[serde(default)]
    direction: String,
    #[serde(default)]
    action: String,
    #[serde(default)]
    profile: String,
    #[serde(default)]
    port: String,
    #[serde(default)]
    protocol: String,
    /// Absent in output from before the field: read as `Any`.
    #[serde(default = "any_port")]
    remote_port: String,
    #[serde(default)]
    remote: Vec<String>,
}

fn any_port() -> String {
    "Any".to_owned()
}

/// Parse the JSON output from [`named_firewall_rule_script`] into [`FirewallRuleState`].
///
/// If `expected_port` and `expected_subnets` are provided, `state.program` is cleared
/// whenever the rule's enabled/direction/action/profile/port/protocol/subnets do not
/// match the expected scoped Allow rule (matching Go `ReadNamedFirewallRule`).
pub fn parse_named_rule_json(
    raw: &str,
    expected_port: Option<u16>,
    expected_subnets: Option<&[&str]>,
) -> Result<FirewallRuleState, FirewallError> {
    let parsed: RawNamedRule = serde_json::from_str(raw.trim())
        .map_err(|e| FirewallError::Failed(format!("invalid firewall JSON output: {e}")))?;
    if !parsed.found {
        return Ok(FirewallRuleState::default());
    }
    let enabled = parsed.enabled.eq_ignore_ascii_case("true");
    let mut state = FirewallRuleState {
        found: true,
        program: parsed.program.clone(),
        enabled,
        direction: parsed.direction.clone(),
        action: parsed.action.clone(),
        profile: parsed.profile.clone(),
    };
    if let Some(port) = expected_port {
        let port_ok = parsed.port.trim() == port.to_string();
        let proto_ok = parsed.protocol.eq_ignore_ascii_case("tcp") || parsed.protocol.trim() == "6";
        // A remote-port filter blocks peers that connect from ephemeral ports.
        let remote_port_ok = parsed.remote_port.trim().eq_ignore_ascii_case("any");
        let scope_ok = enabled
            && parsed.direction.eq_ignore_ascii_case("inbound")
            && parsed.action.eq_ignore_ascii_case("allow")
            && parsed.profile.eq_ignore_ascii_case("private")
            && port_ok
            && proto_ok
            && remote_port_ok;
        let subnets_ok = match expected_subnets {
            Some(want) => subnets_match(&parsed.remote, want),
            None => true,
        };
        if !scope_ok || !subnets_ok {
            state.program.clear();
        }
    }
    Ok(state)
}

/// Compare observed Windows Firewall remote address entries against expected CIDR subnets.
fn subnets_match(observed: &[String], expected: &[&str]) -> bool {
    let mut got: Vec<String> = Vec::with_capacity(observed.len());
    for entry in observed {
        if let Some(norm) = normalize_cidr_or_mask(entry) {
            got.push(norm);
        } else {
            return false;
        }
    }
    let mut want: Vec<String> = expected
        .iter()
        .filter_map(|s| normalize_cidr_or_mask(s))
        .collect();
    if got.len() != observed.len() || want.len() != expected.len() {
        return false;
    }
    got.sort();
    want.sort();
    got == want
}

/// Normalize a CIDR (`10.0.0.0/8`) or Windows dotted-mask (`10.0.0.0/255.0.0.0`) entry.
pub fn normalize_cidr_or_mask(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let (ip_str, suffix) = trimmed.split_once('/')?;
    let ip: IpAddr = ip_str.parse().ok()?;
    let prefix_len: u8 = if let Ok(n) = suffix.parse::<u8>() {
        n
    } else if let (IpAddr::V4(_), Ok(mask_ip)) = (ip, suffix.parse::<std::net::Ipv4Addr>()) {
        let bits = u32::from(mask_ip);
        let ones = bits.leading_ones() as u8;
        if bits.trailing_zeros() + u32::from(ones) != 32 {
            return None;
        }
        ones
    } else {
        return None;
    };
    match ip {
        IpAddr::V4(v4) if prefix_len <= 32 => {
            let mask = if prefix_len == 0 {
                0u32
            } else {
                !0u32 << (32 - prefix_len)
            };
            let masked = std::net::Ipv4Addr::from(u32::from(v4) & mask);
            Some(format!("{masked}/{prefix_len}"))
        }
        IpAddr::V6(v6) if prefix_len <= 128 => {
            let mask = if prefix_len == 0 {
                0u128
            } else {
                !0u128 << (128 - prefix_len)
            };
            let masked = std::net::Ipv6Addr::from(u128::from(v6) & mask);
            Some(format!("{masked}/{prefix_len}"))
        }
        _ => None,
    }
}

/// Exit code returned by Windows when the user cancels a UAC elevation prompt (`ERROR_CANCELLED`).
pub const EXIT_CANCELLED: i32 = 1223;

/// Maximum Windows `CreateProcess` command-line length in UTF-16 code units (matches Go `MaxCommandLine`).
pub const MAX_COMMAND_LINE: usize = 32_767;

/// Timeout for reading a Windows Firewall rule (matches Go `ReadNamedFirewallRule` 8 s).
pub const READ_RULE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// Build the PowerShell launcher script that requests UAC elevation (`Verb = 'runas'`) and runs
/// `encoded_script` inside System32's `powershell.exe` hidden, returning the child's exit code
/// (or `Win32Exception.NativeErrorCode`, e.g. `1223` on UAC cancel). Matches Go `elevatedLauncher`.
pub fn elevated_launcher(encoded_script: &str) -> String {
    [
        "$ErrorActionPreference = 'Stop'",
        "$ProgressPreference = 'SilentlyContinue'",
        "$si = New-Object System.Diagnostics.ProcessStartInfo",
        "$si.FileName = Join-Path ([Environment]::SystemDirectory) 'WindowsPowerShell\\v1.0\\powershell.exe'",
        &format!("$si.Arguments = '-NoProfile -NonInteractive -EncodedCommand {encoded_script}'"),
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

/// Build the arguments to pass to System32's `powershell.exe` after `-NoProfile -NonInteractive`
/// for an admin script (matches Go `runtime.ElevatedArgs`).
///
/// When `already_elevated` is `true`, runs `-EncodedCommand <enc>` directly; otherwise wraps it
/// in [`elevated_launcher`] so Windows prompts via UAC. Refuses scripts exceeding [`MAX_COMMAND_LINE`].
pub fn elevated_args(script: &str, already_elevated: bool) -> Result<Vec<String>, FirewallError> {
    let enc = ps_encode(script);
    let args = if already_elevated {
        vec!["-EncodedCommand".to_owned(), enc]
    } else {
        vec!["-Command".to_owned(), elevated_launcher(&enc)]
    };
    let mut utf16_len = 260 + " -NoProfile -NonInteractive".len() + 2;
    for arg in &args {
        utf16_len += 1 + arg.encode_utf16().count() + 2;
    }
    if utf16_len > MAX_COMMAND_LINE {
        return Err(FirewallError::Failed(format!(
            "the admin script is too long for one Windows command line ({utf16_len} of {MAX_COMMAND_LINE} characters)"
        )));
    }
    Ok(args)
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn is_process_elevated() -> bool {
    use std::ptr;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token = ptr::null_mut();
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut returned: u32 = 0;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    unsafe { CloseHandle(token) };
    ok != 0 && elevation.TokenIsElevated != 0
}

#[cfg(target_os = "windows")]
fn powershell_exe() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    PathBuf::from(root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe")
}

#[cfg(target_os = "windows")]
async fn run_powershell_args(
    args: &[String],
    timeout: Option<std::time::Duration>,
    cancel: CancellationToken,
) -> Result<String, FirewallError> {
    use tokio::process::Command;

    if cancel.is_cancelled() {
        return Err(FirewallError::Cancelled);
    }
    let mut cmd = Command::new(powershell_exe());
    cmd.args(["-NoProfile", "-NonInteractive"]).args(args);
    // Go `exec.CommandContext` (`internal/runtime/powershell_windows.go:30`): the
    // process stops when the call is cancelled or times out.
    let output = crate::process::run_to_output(cmd, "PowerShell", timeout, cancel).await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if output.status.code() == Some(EXIT_CANCELLED)
            || stderr.to_ascii_lowercase().contains("canceled by the user")
        {
            return Err(FirewallError::ElevationCancelled(if stderr.is_empty() {
                "Windows admin prompt was cancelled".to_owned()
            } else {
                stderr
            }));
        }
        if output.status.code() == Some(5)
            || stderr.to_ascii_lowercase().contains("access is denied")
            || stderr.to_ascii_lowercase().contains("access denied")
        {
            return Err(FirewallError::ElevationRequired(if stderr.is_empty() {
                "administrator permission is required to change Windows Firewall".to_owned()
            } else {
                stderr
            }));
        }
        return Err(FirewallError::Failed(if stderr.is_empty() {
            format!("PowerShell exited with {}", output.status)
        } else {
            stderr
        }));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The cancellation token an elevated run hands to its launcher.
///
/// Already elevated, the script runs in the direct child, which a cancel kills. Through
/// UAC the launcher starts a separate elevated PowerShell that Windows does not stop
/// with its parent, and this process has no right to stop it. Killing the launcher
/// would report `Cancelled` while the elevated script could still change the rule, so
/// once launched the run is not cancelled: the caller waits for the script's outcome.
/// A cancel that came before the launch still stops it, in [`run_to_output`].
///
/// [`run_to_output`]: crate::process::run_to_output
pub fn elevated_run_cancel(
    already_elevated: bool,
    cancel: &CancellationToken,
) -> CancellationToken {
    if already_elevated {
        cancel.clone()
    } else {
        CancellationToken::new()
    }
}

#[cfg(target_os = "windows")]
async fn run_powershell_elevated(
    script: &str,
    cancel: CancellationToken,
) -> Result<String, FirewallError> {
    if cancel.is_cancelled() {
        return Err(FirewallError::Cancelled);
    }
    let elevated = is_process_elevated();
    let args = elevated_args(script, elevated)?;
    run_powershell_args(&args, None, elevated_run_cancel(elevated, &cancel)).await
}

#[cfg(target_os = "windows")]
pub(crate) async fn read_rule_os(
    id: &str,
    expected_port: Option<u16>,
    expected_subnets: Option<&[&str]>,
    cancel: CancellationToken,
) -> Result<FirewallRuleState, FirewallError> {
    let args = vec![
        "-EncodedCommand".to_owned(),
        ps_encode(&named_firewall_rule_script(id)),
    ];
    let raw = run_powershell_args(&args, Some(READ_RULE_TIMEOUT), cancel).await?;
    parse_named_rule_json(&raw, expected_port, expected_subnets)
}

#[cfg(target_os = "windows")]
pub(crate) async fn ensure_rule_os(
    spec: &FirewallRuleSpec,
    guard: Option<&FirewallRuleGuard>,
    cancel: CancellationToken,
) -> Result<(), FirewallError> {
    let script = match guard {
        Some(g) => guarded_script(
            &add_rule_script_owned(spec, Some(&owner_tag(&g.pairing_path))),
            g,
            Some(&spec.program),
        ),
        None => add_rule_script(spec),
    };
    let _ = run_powershell_elevated(&script, cancel).await?;
    Ok(())
}

#[cfg(target_os = "windows")]
pub(crate) async fn remove_rule_os(
    id: &str,
    guard: Option<&FirewallRuleGuard>,
    cancel: CancellationToken,
) -> Result<(), FirewallError> {
    let script = match guard {
        Some(g) => guarded_script(
            &remove_rule_script_owned(id, Some(&owner_tag(&g.pairing_path))),
            g,
            None,
        ),
        None => remove_rule_script(id),
    };
    let _ = run_powershell_elevated(&script, cancel).await?;
    Ok(())
}
