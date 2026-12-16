//! Windows host firewall rule generation, parsing, and execution (NetFirewall / PowerShell).
//!
//! Matches Go `worker_api_firewall.go` and `internal/runtime/firewall_windows.go`:
//! - Single-quoted PowerShell literals escape both ASCII `'` and Unicode curly quotes
//!   (U+2018..=U+201B), preventing injection from user paths like `O’Brien`.
//! - Conflicting inbound Block rules covering TCP on the target port are removed before
//!   creating/updating the scoped Allow rule.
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
#[cfg(target_os = "windows")]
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

/// Build the PowerShell script that creates or updates the scoped inbound Allow rule,
/// optionally removing conflicting inbound Block rules for the same program & port.
pub fn add_rule_script(spec: &FirewallRuleSpec) -> String {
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
    let mut scope = format!(
        " -Enabled True -Direction {} -Action {} -Protocol {} -LocalPort {} -Profile {} -Program {}",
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

    let mut lines = vec!["$ErrorActionPreference = 'Stop'".to_owned()];
    if spec.remove_conflicting_blocks {
        lines.push(BLOCKS_PORT_FILTER.to_owned());
        lines.push(format!(
            "Get-NetFirewallApplicationFilter -Program {} -ErrorAction SilentlyContinue | \
             Get-NetFirewallRule -ErrorAction SilentlyContinue | \
             Where-Object {{ $_.Direction -eq 'Inbound' -and $_.Action -eq 'Block' -and \
             (Test-CoversPort ($_ | Get-NetFirewallPortFilter) {}) }} | Remove-NetFirewallRule",
            ps_literal(&spec.program),
            spec.port
        ));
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

/// Build the PowerShell script that deletes a named firewall rule (idempotent).
pub fn remove_rule_script(id: &str) -> String {
    [
        "$ErrorActionPreference = 'Stop'".to_owned(),
        format!(
            "Get-NetFirewallRule -Name {} -ErrorAction SilentlyContinue | Remove-NetFirewallRule",
            ps_literal(id)
        ),
        "exit 0".to_owned(),
    ]
    .join("\n")
}

/// Build the PowerShell script that inspects a named firewall rule and prints JSON.
pub fn named_firewall_rule_script(id: &str) -> String {
    format!(
        r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$rule = Get-NetFirewallRule -Name {id} -ErrorAction SilentlyContinue | Select-Object -First 1
if ($null -eq $rule) {{
  @{{ Found = $false }} | ConvertTo-Json -Compress
  exit 0
}}
$app = $rule | Get-NetFirewallApplicationFilter -ErrorAction SilentlyContinue | Select-Object -First 1
$pf = $rule | Get-NetFirewallPortFilter -ErrorAction SilentlyContinue | Select-Object -First 1
$af = $rule | Get-NetFirewallAddressFilter -ErrorAction SilentlyContinue | Select-Object -First 1
@{{
  Found = $true
  Program = [string]$app.Program
  Enabled = [string]$rule.Enabled
  Direction = [string]$rule.Direction
  Action = [string]$rule.Action
  Profile = [string]$rule.Profile
  Port = [string](@($pf.LocalPort) -join ',')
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
    #[serde(default)]
    remote: Vec<String>,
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
        let scope_ok = enabled
            && parsed.direction.eq_ignore_ascii_case("inbound")
            && parsed.action.eq_ignore_ascii_case("allow")
            && parsed.profile.eq_ignore_ascii_case("private")
            && port_ok
            && proto_ok;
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
async fn run_powershell(script: &str, cancel: CancellationToken) -> Result<String, FirewallError> {
    use tokio::process::Command;

    if cancel.is_cancelled() {
        return Err(FirewallError::Cancelled);
    }
    let encoded = ps_encode(script);
    let mut cmd = Command::new(powershell_exe());
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-EncodedCommand",
        &encoded,
    ]);
    let child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| FirewallError::Failed(format!("failed to start PowerShell: {e}")))?;

    let output = tokio::select! {
        _ = cancel.cancelled() => {
            return Err(FirewallError::Cancelled);
        }
        res = child.wait_with_output() => {
            res.map_err(|e| FirewallError::Failed(format!("PowerShell execution failed: {e}")))?
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if output.status.code() == Some(1223) || stderr.contains("canceled by the user") {
            return Err(FirewallError::ElevationCancelled(stderr));
        }
        return Err(FirewallError::Failed(if stderr.is_empty() {
            format!("PowerShell exited with {}", output.status)
        } else {
            stderr
        }));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(target_os = "windows")]
pub(crate) async fn read_rule_os(
    id: &str,
    expected_port: Option<u16>,
    expected_subnets: Option<&[&str]>,
    cancel: CancellationToken,
) -> Result<FirewallRuleState, FirewallError> {
    let raw = run_powershell(&named_firewall_rule_script(id), cancel).await?;
    parse_named_rule_json(&raw, expected_port, expected_subnets)
}

#[cfg(target_os = "windows")]
pub(crate) async fn ensure_rule_os(
    spec: &FirewallRuleSpec,
    guard: Option<&FirewallRuleGuard>,
    cancel: CancellationToken,
) -> Result<(), FirewallError> {
    let base = add_rule_script(spec);
    let script = match guard {
        Some(g) => guarded_script(&base, g, Some(&spec.program)),
        None => base,
    };
    let _ = run_powershell(&script, cancel).await?;
    Ok(())
}

#[cfg(target_os = "windows")]
pub(crate) async fn remove_rule_os(
    id: &str,
    guard: Option<&FirewallRuleGuard>,
    cancel: CancellationToken,
) -> Result<(), FirewallError> {
    let base = remove_rule_script(id);
    let script = match guard {
        Some(g) => guarded_script(&base, g, None),
        None => base,
    };
    let _ = run_powershell(&script, cancel).await?;
    Ok(())
}
