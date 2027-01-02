//! Windows host firewall rule generation, parsing, and execution (NetFirewall / PowerShell).
//!
//! Matches Go `worker_api_firewall.go` and `internal/runtime/firewall_windows.go`:
//! - Single-quoted PowerShell literals escape both ASCII `'` and Unicode curly quotes
//!   (U+2018..=U+201B), preventing injection from user paths like `O’Brien`.
//! - Before the scoped Allow rule is created or updated, the inbound Block rules for
//!   this program that cover TCP on the port, on a profile the Allow rule uses, are
//!   checked. A failed lookup stops the install. A Block rule Windows made from its own
//!   prompt (`TCP Query User{...}`) is removed only when its whole scope is the prompt
//!   rule's default: this program alone, TCP on this port or any port, the Allow rule's
//!   profiles, any address, any remote port, every service, interface and interface
//!   type, no security conditions ([`PROMPT_RULE_IS_OURS`], [`NO_EXTRA_SCOPE`]). Any
//!   other Block rule is left in place and the install stops with an error naming it.
//! - The Allow rule carries an owner tag for the data folder that installed it (in its
//!   Description). The rule name is the same for every data folder on the computer, so
//!   an install updates and a removal deletes only a rule with this folder's exact tag,
//!   or an untagged rule whose whole scope is the rule Go CashPilot made for this
//!   program ([`LEGACY_RULE`]). Anything else stops the script. Every install and
//!   removal runs under one host-wide mutex.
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

/// The first line of a script whose text is read. Without it PowerShell writes in the code page of
/// the computer, and a path with an accent comes back as another one.
pub const UTF8_OUTPUT: &str = "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)";

/// `script` with [`UTF8_OUTPUT`] before it.
pub fn in_utf8(script: &str) -> String {
    format!("{UTF8_OUTPUT}\n{script}")
}

/// Prefix of the owner tag kept in the Allow rule's Description.
pub const OWNER_TAG_PREFIX: &str = "CashPilot server commands; folder ";

/// The owner tag of the data folder whose `pairing.json` is at `pairing_path`: the first
/// 16 hex digits of the SHA-256 of the path. It names the folder without putting the
/// path, which can carry the user name, into the firewall settings. On Windows the path
/// is compared as Windows compares it ([`owner_tag_for`]).
pub fn owner_tag(pairing_path: &std::path::Path) -> String {
    owner_tag_for(&pairing_path.to_string_lossy(), cfg!(windows))
}

/// [`owner_tag`] for a path written as `path`. With `windows`, the spellings Windows
/// reads as one folder give one tag: `/` and `\` are the same separator, and case does
/// not matter.
pub fn owner_tag_for(path: &str, windows: bool) -> String {
    use sha2::{Digest, Sha256};
    let path = if windows {
        path.replace('/', "\\").to_lowercase()
    } else {
        path.to_owned()
    };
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
/// Inbound Block rules for this program that cover TCP on the port, on a profile the
/// Allow rule uses, win over the Allow rule. The script removes one only when
/// `spec.remove_conflicting_blocks` asks for it and the rule is proven to be a Windows
/// prompt rule for this program alone ([`PROMPT_RULE_IS_OURS`]). Any other such Block
/// rule is someone else's policy: nothing is changed, and the script fails with the
/// rules' names. An existing rule with this name is updated only when its Description
/// is empty or this folder's tag. All of it runs under [`HOST_MUTEX`], and every check
/// runs before the first change.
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
    // `-RemotePort Any` and `-LocalAddress Any`: an update must also undo a remote-port
    // or local-address filter edited in by hand, or the rule would stay narrower than
    // its definition.
    let mut scope = format!(
        " -Enabled True -Direction {} -Action {} -Protocol {} -LocalPort {} -RemotePort Any -LocalAddress Any -Profile {} -Program {}",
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

    let program = ps_literal(&spec.program);
    let port = spec.port;
    let mut body = legacy_values();
    body.extend([
        format!("$program = {program}"),
        format!(
            "$ours = @({})",
            profile
                .split(',')
                .map(|p| ps_literal(p.trim()))
                .collect::<Vec<_>>()
                .join(",")
        ),
        // No `-Program` and no `-ErrorAction SilentlyContinue`: a lookup by program
        // reports "not found" as an error, and hiding errors would read a failed lookup
        // as "no Block rule". Listing every filter has no not-found case, so any error
        // here stops the script before anything is changed.
        "$rules = @(Get-NetFirewallApplicationFilter | Where-Object { [string]$_.Program -eq $program } | ForEach-Object { $_ | Get-NetFirewallRule })".to_owned(),
        format!(
            "$conflicts = @($rules | Where-Object {{ [string]$_.Enabled -eq 'True' -and [string]$_.Direction -eq 'Inbound' -and [string]$_.Action -eq 'Block' -and (Test-SharesProfile $_.Profile $ours) -and (Test-CoversPort ($_ | Get-NetFirewallPortFilter) {port}) }})"
        ),
    ]);
    if spec.remove_conflicting_blocks {
        body.push(format!(
            "$fromPrompt = @($conflicts | Where-Object {{ Test-PromptRuleIsOurs $_ $program {port} $ours }})"
        ));
    } else {
        body.push("$fromPrompt = @()".to_owned());
    }
    body.push("$others = @($conflicts | Where-Object { $fromPrompt -notcontains $_ })".to_owned());
    body.push(format!(
        "if ($others.Count -gt 0) {{ throw ('Server commands cannot be turned on: an inbound Block rule covers TCP port {port} for CashPilot Club, and CashPilot Club cannot prove it made that rule, so it stays in place. Remove it in Windows Defender Firewall > Inbound Rules, then try again: ' + (($others | ForEach-Object {{ [string]$_.DisplayName }}) -join ', ')) }}"
    ));
    body.push(
        "$existing = @(Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object { $_.Name -eq $id })".to_owned(),
    );
    body.push(format!(
        "if ($existing.Count -gt 0 -and -not {}) {{ throw 'The CashPilot server commands firewall rule is not proven to be this data folder''s: it carries another data folder''s tag, or no tag and a scope that is not the rule CashPilot Club made. It stays as it is. Turn server commands off in the data folder that made it, or remove the rule in Windows Defender Firewall > Inbound Rules, then try again.' }}",
        owned_rule(owner, "$existing[0]", true)
    ));
    // The Allow rule goes in first. A failed write then leaves the prompt's Block rule
    // in place, and a failed removal after it is reported and fixed by trying again.
    body.push("if ($existing.Count -gt 0) {".to_owned());
    body.push(format!("  Set-NetFirewallRule -Name $id{scope} | Out-Null"));
    body.push("} else {".to_owned());
    body.push(format!(
        "  New-NetFirewallRule -Name $id -DisplayName {display}{scope} | Out-Null"
    ));
    body.push("}".to_owned());
    body.push(
        "try { $fromPrompt | Remove-NetFirewallRule } catch { throw ('The CashPilot server commands rule is in place, but the Block rule Windows made from its prompt could not be removed, so it still wins. Try again: ' + $_.Exception.Message) }".to_owned(),
    );

    let mut lines = vec![
        "$ErrorActionPreference = 'Stop'".to_owned(),
        BLOCKS_PORT_FILTER.to_owned(),
        SHARES_PROFILE.to_owned(),
        NO_EXTRA_SCOPE.to_owned(),
        PROMPT_RULE_IS_OURS.to_owned(),
        LEGACY_RULE.to_owned(),
        format!("$legacyProgram = {program}"),
        format!("$id = {id}"),
    ];
    lines.extend(host_serialized(body));
    lines.push("exit 0".to_owned());
    lines.join("\n")
}

/// Name of the host-wide mutex that serializes every install and removal of the
/// server commands rule. The rule name is the same for every data folder on the
/// computer, so two folders must not both see "absent" and both create it.
pub const HOST_MUTEX: &str = "Global\\CashPilotServerCommandsFirewall";

/// Wrap `body` in the host-wide mutex [`HOST_MUTEX`]. A wait longer than 30 seconds
/// stops the script before it changes anything. A mutex left by a run that died is
/// taken over: Windows hands it to the next waiter with `AbandonedMutexException`.
fn host_serialized(body: Vec<String>) -> Vec<String> {
    let mut lines = vec![
        format!(
            "$hostLock = New-Object System.Threading.Mutex($false, {})",
            ps_literal(HOST_MUTEX)
        ),
        "try { $held = $hostLock.WaitOne(30000) } catch [System.Threading.AbandonedMutexException] { $held = $true }".to_owned(),
        "if (-not $held) { throw 'Another CashPilot Club data folder is changing the server commands firewall rule. Try again in a minute.' }".to_owned(),
        "try {".to_owned(),
    ];
    lines.extend(body.into_iter().map(|l| format!("  {l}")));
    lines.push("} finally { $hostLock.ReleaseMutex(); $hostLock.Dispose() }".to_owned());
    lines
}

/// PowerShell condition: the rule in `var` is one this data folder may change. Its
/// Description is exactly this folder's tag, or, when `legacy` is set, it has no
/// Description and its whole scope is the rule Go CashPilot made for
/// `$legacyProgram` ([`LEGACY_RULE`]; Go sets no Description,
/// `worker_api_firewall.go:80-82`). An empty Description alone is not proof: any rule
/// can carry the reserved name. A foreign tag, a malformed tag or any other text is
/// never ours.
fn owned_rule(owner: Option<&str>, var: &str, legacy: bool) -> String {
    let mut any = Vec::new();
    if let Some(tag) = owner {
        any.push(format!(
            "[string]{var}.Description -ceq {}",
            ps_literal(&format!("{OWNER_TAG_PREFIX}{tag}"))
        ));
    }
    if legacy {
        any.push(format!("(Test-IsLegacyRule {var} $legacyProgram)"));
    }
    if any.is_empty() {
        return "$false".to_owned();
    }
    format!("({})", any.join(" -or "))
}

/// Remote addresses as Windows reports them, mapped to the CIDR they stand for:
/// Windows shows `10.0.0.0/8` as `10.0.0.0/255.0.0.0`; IPv6 prefixes stay as given.
fn remote_address_map(subnets: &[&str]) -> String {
    let mut pairs = Vec::new();
    for s in subnets {
        pairs.push(format!("{} = {}", ps_literal(s), ps_literal(s)));
        if let Some((addr, len)) = s.split_once('/')
            && let (Ok(std::net::IpAddr::V4(_)), Ok(len)) =
                (addr.parse::<std::net::IpAddr>(), len.parse::<u32>())
            && len <= 32
        {
            let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
            let mask = std::net::Ipv4Addr::from(mask);
            pairs.push(format!(
                "{} = {}",
                ps_literal(&format!("{addr}/{mask}")),
                ps_literal(s)
            ));
        }
    }
    format!("@{{ {} }}", pairs.join("; "))
}

/// Helper PowerShell functions: whether a rule has nothing beyond the default scope
/// outside its program, ports, profiles and remote addresses. Local address any,
/// remote port any, every service, interface and interface type, no package, no
/// owner, no source mapping, and no security conditions (authentication, encryption,
/// block override, users, machines). `$edges` lists the edge traversal values the
/// caller accepts.
pub const NO_EXTRA_SCOPE: &str = r#"function Test-OnlyAny($values) {
  $v = @(@($values) | ForEach-Object { [string]$_ })
  return ($v.Count -eq 1 -and $v[0] -eq 'Any')
}
function Test-NoExtraScope($rule, $edges) {
  if (@($edges) -notcontains [string]$rule.EdgeTraversalPolicy) { return $false }
  if (-not [string]::IsNullOrEmpty([string]$rule.Owner)) { return $false }
  if ([string]$rule.LooseSourceMapping -eq 'True' -or [string]$rule.LocalOnlyMapping -eq 'True') { return $false }
  $apps = @($rule | Get-NetFirewallApplicationFilter)
  if ($apps.Count -ne 1 -or -not [string]::IsNullOrEmpty([string]$apps[0].Package)) { return $false }
  $af = @($rule | Get-NetFirewallAddressFilter)
  if ($af.Count -ne 1 -or -not (Test-OnlyAny $af[0].LocalAddress)) { return $false }
  $pf = @($rule | Get-NetFirewallPortFilter)
  if ($pf.Count -ne 1 -or -not (Test-OnlyAny $pf[0].RemotePort)) { return $false }
  if ($null -ne $pf[0].DynamicTarget -and -not (Test-OnlyAny $pf[0].DynamicTarget)) { return $false }
  $sf = @($rule | Get-NetFirewallServiceFilter)
  if ($sf.Count -ne 1 -or -not (Test-OnlyAny $sf[0].Service)) { return $false }
  $nf = @($rule | Get-NetFirewallInterfaceFilter)
  if ($nf.Count -ne 1 -or -not (Test-OnlyAny $nf[0].InterfaceAlias)) { return $false }
  $tf = @($rule | Get-NetFirewallInterfaceTypeFilter)
  if ($tf.Count -ne 1 -or -not (Test-OnlyAny $tf[0].InterfaceType)) { return $false }
  $sec = @($rule | Get-NetFirewallSecurityFilter)
  if ($sec.Count -ne 1) { return $false }
  $x = $sec[0]
  if ([string]$x.Authentication -ne 'NotRequired' -or [string]$x.Encryption -ne 'NotRequired' -or [string]$x.OverrideBlockRules -ne 'False') { return $false }
  if (-not (Test-OnlyAny $x.LocalUser) -or -not (Test-OnlyAny $x.RemoteUser) -or -not (Test-OnlyAny $x.RemoteMachine)) { return $false }
  return $true
}"#;

/// Helper PowerShell function: whether an untagged rule with the reserved name is the
/// rule Go CashPilot made for `$program` (`worker_api_firewall.go:63-89`): no
/// Description, inbound, Allow, TCP on the worker API port and no other, the Private
/// profile only, remote addresses exactly the private LAN and Tailscale ranges, and
/// the default scope everywhere else ([`NO_EXTRA_SCOPE`], edge traversal Block, the
/// default for a new rule). `$LegacyRemote` maps each reported remote address to its
/// range.
pub const LEGACY_RULE: &str = r#"function Test-IsLegacyRule($rule, $program) {
  if ([string]::IsNullOrEmpty($program)) { return $false }
  if ([string]$rule.Description -ne '') { return $false }
  if ([string]$rule.Direction -ne 'Inbound' -or [string]$rule.Action -ne 'Allow' -or [string]$rule.Profile -ne 'Private') { return $false }
  $apps = @($rule | Get-NetFirewallApplicationFilter)
  if ($apps.Count -ne 1 -or [string]$apps[0].Program -ne $program) { return $false }
  $pf = @($rule | Get-NetFirewallPortFilter)
  if ($pf.Count -ne 1 -or @('TCP', '6') -notcontains [string]$pf[0].Protocol) { return $false }
  $ports = @(@($pf[0].LocalPort) | ForEach-Object { [string]$_ })
  if ($ports.Count -ne 1 -or $ports[0] -ne [string]$LegacyPort) { return $false }
  $af = @($rule | Get-NetFirewallAddressFilter)
  if ($af.Count -ne 1) { return $false }
  $seen = @(@($af[0].RemoteAddress) | ForEach-Object { $k = [string]$_; if ($LegacyRemote.ContainsKey($k)) { $LegacyRemote[$k] } else { '?' + $k } })
  $want = @($LegacyRemote.Values | Sort-Object -Unique)
  $got = @($seen | Sort-Object -Unique)
  if ($seen.Count -ne $want.Count -or $got.Count -ne $want.Count) { return $false }
  foreach ($g in $got) { if ($want -notcontains $g) { return $false } }
  return (Test-NoExtraScope $rule @('Block'))
}"#;

/// PowerShell lines that set the legacy rule's port and remote ranges for
/// [`LEGACY_RULE`], from Go's values (`WORKER_API_PORT`, `PRIVATE_SUBNETS`).
fn legacy_values() -> Vec<String> {
    vec![
        format!("$LegacyPort = {}", crate::WORKER_API_PORT),
        format!(
            "$LegacyRemote = {}",
            remote_address_map(crate::PRIVATE_SUBNETS)
        ),
    ]
}

/// Helper PowerShell function: whether a rule's profiles share one with `$ours`. A Block
/// rule only for profiles the Allow rule does not use does not block it, so it is not
/// a conflict and is left alone.
pub const SHARES_PROFILE: &str = r#"function Test-SharesProfile($ruleProfile, $ours) {
  $theirs = @(([string]$ruleProfile) -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })
  if ($theirs.Count -eq 0 -or $theirs -contains 'Any' -or $ours -contains 'Any') { return $true }
  foreach ($p in $theirs) { if ($ours -contains $p) { return $true } }
  return $false
}"#;

/// Helper PowerShell function: whether a covering Block rule is one Windows made from
/// its own prompt for this program alone, with the prompt rule's default scope, so
/// removing it opens nothing but this program. It must be named `TCP Query User{...}`,
/// filter exactly one program (ours), take TCP on exactly our port or on any port
/// (Windows makes prompt rules for the whole program), use only profiles the Allow
/// rule also uses, take any remote address, and have nothing else in its scope
/// ([`NO_EXTRA_SCOPE`]; edge traversal Block or DeferToUser, neither of which lets
/// traffic through a Block rule).
pub const PROMPT_RULE_IS_OURS: &str = r#"function Test-PromptRuleIsOurs($rule, $program, [int]$port, $ours) {
  if (-not ([string]$rule.Name -like 'TCP Query User{*')) { return $false }
  $apps = @($rule | Get-NetFirewallApplicationFilter)
  if ($apps.Count -ne 1 -or [string]$apps[0].Program -ne $program) { return $false }
  $pfs = @($rule | Get-NetFirewallPortFilter)
  if ($pfs.Count -ne 1 -or @('TCP', '6') -notcontains [string]$pfs[0].Protocol) { return $false }
  $ports = @($pfs[0].LocalPort | ForEach-Object { [string]$_ })
  if ($ports.Count -ne 1 -or @('Any', [string]$port) -notcontains $ports[0]) { return $false }
  $theirs = @(([string]$rule.Profile) -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })
  if ($theirs.Count -eq 0) { return $false }
  if ($ours -notcontains 'Any') {
    foreach ($p in $theirs) { if ($ours -notcontains $p) { return $false } }
  }
  $af = @($rule | Get-NetFirewallAddressFilter)
  if ($af.Count -ne 1 -or -not (Test-OnlyAny $af[0].RemoteAddress)) { return $false }
  return (Test-NoExtraScope $rule @('Block', 'DeferToUser'))
}"#;

/// Build the PowerShell script that deletes a named firewall rule. Same as
/// [`remove_rule_script_owned`] with no owner tag and no legacy program, so it deletes
/// nothing that exists.
pub fn remove_rule_script(id: &str) -> String {
    remove_rule_script_owned(id, None, None)
}

/// Build the PowerShell script that deletes a named firewall rule.
///
/// The lookup reports its errors, as the inspection does: only a lookup that worked
/// and found nothing is an idempotent success. The rule name is shared by every data
/// folder on the computer, so a rule is deleted only when its Description is exactly
/// `owner`'s tag, or when it is the untagged rule Go CashPilot made for
/// `legacy_program` ([`LEGACY_RULE`]). Any other rule (another folder's tag, a
/// malformed tag, other text, or no tag with any other scope) is left in place and the
/// script fails. It runs under [`HOST_MUTEX`].
pub fn remove_rule_script_owned(
    id: &str,
    owner: Option<&str>,
    legacy_program: Option<&str>,
) -> String {
    let mut body = legacy_values();
    body.push(format!(
        "$legacyProgram = {}",
        ps_literal(legacy_program.unwrap_or(""))
    ));
    body.extend([
        format!(
            "$rule = Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object {{ $_.Name -eq {} }} | Select-Object -First 1",
            ps_literal(id)
        ),
        "if ($null -ne $rule) {".to_owned(),
        format!(
            "  if (-not {}) {{ throw 'The CashPilot server commands firewall rule is not proven to be this data folder''s: it carries another data folder''s tag, or no tag and a scope that is not the rule CashPilot Club made. It stays in place; remove it in Windows Defender Firewall > Inbound Rules if it is not wanted.' }}",
            owned_rule(owner, "$rule", legacy_program.is_some())
        ),
        "  $rule | Remove-NetFirewallRule".to_owned(),
        "}".to_owned(),
    ]);
    let mut lines = vec![
        "$ErrorActionPreference = 'Stop'".to_owned(),
        NO_EXTRA_SCOPE.to_owned(),
        LEGACY_RULE.to_owned(),
    ];
    lines.extend(host_serialized(body));
    lines.push("exit 0".to_owned());
    lines.join("\n")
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
  LocalAddress = [string](@($af.LocalAddress) -join ',')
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
    /// Absent in output from before the field: read as `Any`.
    #[serde(default = "any_port")]
    local_address: String,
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
        made_for: parsed.program.clone(),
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
        // A rule narrowed to one local address misses traffic to the others.
        let local_address_ok = parsed.local_address.trim().eq_ignore_ascii_case("any");
        let scope_ok = enabled
            && local_address_ok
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

/// How long the read of a Windows Firewall rule may take. It needs the firewall commands, and
/// for the first one PowerShell may look through every installed module: that took more than 20
/// seconds on a Windows computer with an ARM processor. A read that is done ends at once.
pub const READ_RULE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Build the PowerShell launcher script that requests UAC elevation (`Verb = 'runas'`) and runs
/// `encoded_script` inside System32's `powershell.exe` hidden, returning the child's exit code
/// (or `Win32Exception.NativeErrorCode`, e.g. `1223` on UAC cancel). Matches Go `elevatedLauncher`.
pub fn elevated_launcher(encoded_script: &str) -> String {
    [
        UTF8_OUTPUT,
        "$ErrorActionPreference = 'Stop'",
        "$ProgressPreference = 'SilentlyContinue'",
        "$si = [System.Diagnostics.ProcessStartInfo]::new()",
        "$si.FileName = [Environment]::SystemDirectory + '\\WindowsPowerShell\\v1.0\\powershell.exe'",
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
    let args = elevated_args(&in_utf8(script), elevated)?;
    run_powershell_args(&args, None, elevated_run_cancel(elevated, &cancel)).await
}

/// Run one script to its end on a thread of its own, for a caller that is not async.
#[cfg(target_os = "windows")]
fn wait_for<F>(run: impl FnOnce() -> F + Send) -> Result<String, FirewallError>
where
    F: Future<Output = Result<String, FirewallError>>,
{
    let failed = |why: String| FirewallError::Failed(why);
    std::thread::scope(|scope| {
        let done = scope.spawn(|| {
            let on = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| failed(e.to_string()))?;
            on.block_on(run())
        });
        done.join()
            .unwrap_or_else(|_| Err(failed("the script for the firewall failed".to_owned())))
    })
}

/// Run a script that only reads, and answer what it wrote.
#[cfg(target_os = "windows")]
pub fn run_script(script: &str) -> Result<String, FirewallError> {
    let args = ["-EncodedCommand".to_owned(), ps_encode(&in_utf8(script))];
    let cancel = CancellationToken::new();
    wait_for(|| async move { run_powershell_args(&args, Some(READ_RULE_TIMEOUT), cancel).await })
}

/// Run a script with the rights of an administrator. Windows asks the user first. A no is
/// [`FirewallError::ElevationCancelled`], and then nothing ran.
#[cfg(target_os = "windows")]
pub fn run_script_as_admin(script: &str) -> Result<String, FirewallError> {
    wait_for(|| run_powershell_elevated(script, CancellationToken::new()))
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
    // The untagged rule Go made is recognised only for a copy of this app. An earlier one
    // can lie in another folder, so the rule itself says which. The script looks again.
    let own = std::env::current_exe();
    let own = own.map_or_else(|_| String::new(), |p| p.display().to_string());
    let rule = read_rule_os(id, None, None, cancel.clone()).await?;
    let program = crate::is_rule_to_go(&rule, &own).then_some(rule.made_for);
    let script = match guard {
        Some(g) => guarded_script(
            &remove_rule_script_owned(id, Some(&owner_tag(&g.pairing_path)), program.as_deref()),
            g,
            None,
        ),
        None => remove_rule_script_owned(id, None, program.as_deref()),
    };
    let _ = run_powershell_elevated(&script, cancel).await?;
    Ok(())
}
