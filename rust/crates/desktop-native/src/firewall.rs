//! A native binary's `firewall_block`, kept as one outbound Windows Firewall rule per
//! service, scoped to that binary's path: Go `internal/runtime/firewall.go`,
//! `firewall_consent.go` (the S07/S08 admin step) and the decisions of
//! `firewall_windows.go` / `firewall_other.go`.
//!
//! The PowerShell runs go through [`FirewallHost`], so a test records each script and
//! never raises an admin prompt.

use crate::i18n::ts;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Go: firewall_consent.go:16.
pub const ADMIN_STEP_FIREWALL_RULE: &str = "firewall-rule";
/// Go elevated.go:30, ERROR_CANCELLED: the person chose No at the admin prompt.
pub const EXIT_CANCELLED: u32 = 1223;

/// Go `firewallRuleName` (firewall.go:34-37), shared with the uninstaller.
pub fn firewall_rule_name(slug: &str, program: &str) -> String {
    cashpilot_desktop_runtime::uninstall::firewall_rule_name(slug, program)
}

/// Go `validFirewallNetworks` (firewall.go:41-51): every entry as a canonical IPv4 CIDR.
pub fn valid_firewall_networks(nets: &[String]) -> Result<Vec<String>, String> {
    nets.iter()
        .map(|n| {
            parse_ipv4_cidr(n.trim())
                .ok_or_else(|| format!("firewall_block entry {} is not an IPv4 CIDR", go_quote(n)))
        })
        .collect()
}

/// Go `net.ParseCIDR` for IPv4, answering `ipNet.String()` (the masked network).
fn parse_ipv4_cidr(s: &str) -> Option<String> {
    let (addr, bits) = s.split_once('/')?;
    let ip: std::net::Ipv4Addr = parse_go_ipv4(addr)?;
    if bits.is_empty()
        || bits.len() > 2
        || !bits.bytes().all(|b| b.is_ascii_digit())
        || (bits.len() > 1 && bits.starts_with('0'))
    {
        return None;
    }
    let ones: u32 = bits.parse().ok()?;
    if ones > 32 {
        return None;
    }
    let mask = if ones == 0 {
        0
    } else {
        u32::MAX << (32 - ones)
    };
    Some(format!(
        "{}/{ones}",
        std::net::Ipv4Addr::from(u32::from(ip) & mask)
    ))
}

/// Go `net.ParseIP(...).To4()` for a dotted IPv4 (an IPv4-mapped IPv6 also counts).
fn parse_go_ipv4(s: &str) -> Option<std::net::Ipv4Addr> {
    if let Ok(v4) = s.parse::<std::net::Ipv4Addr>() {
        return Some(v4);
    }
    s.parse::<std::net::Ipv6Addr>().ok()?.to_ipv4_mapped()
}

/// Go `strconv.Quote` / `%q` for plain text.
pub fn go_quote(s: &str) -> String {
    format!("{s:?}")
}

/// The characters PowerShell reads as a single quote: the ASCII one and U+2018,
/// U+2019, U+201A and U+201B. Any of them ends a single-quoted literal.
const PS_SINGLE_QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'];

/// Go `psQuote` (firewall.go:55-57): a single-quoted literal, every character that
/// would end it doubled.
pub fn ps_quote(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        out.push(c);
        if PS_SINGLE_QUOTES.contains(&c) {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Go `psEncode` (firewall.go:63-70): base64 of the script's UTF-16LE bytes.
pub fn ps_encode(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Go `firewallCheckScript` (firewall.go:76-89).
pub fn firewall_check_script(name: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$fw = New-Object -ComObject HNetCfg.FwPolicy2
$cur = $fw.CurrentProfileTypes
$off = $false
foreach ($p in 1, 2, 4) {{ if (($cur -band $p) -and -not $fw.FirewallEnabled($p)) {{ $off = $true }} }}
$r = $null
try {{ $r = $fw.Rules.Item({}) }} catch {{ }}
$o = [ordered]@{{ firewallOff = $off; localIgnored = ($fw.LocalPolicyModifyState -eq 1); found = ($null -ne $r) }}
if ($r) {{ $o.program = $r.ApplicationName; $o.remote = $r.RemoteAddresses; $o.direction = $r.Direction; $o.action = $r.Action; $o.enabled = [bool]$r.Enabled; $o.profiles = $r.Profiles }}
$o | ConvertTo-Json -Compress
",
        ps_quote(name)
    )
}

/// Go `firewallCreateScript` (firewall.go:93-103).
pub fn firewall_create_script(name: &str, program: &str, nets: &[String]) -> String {
    let quoted: Vec<String> = nets.iter().map(|n| ps_quote(n)).collect();
    format!(
        "$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Get-NetFirewallRule -DisplayName {q} -ErrorAction SilentlyContinue | Remove-NetFirewallRule
New-NetFirewallRule -DisplayName {q} -Description {d} -Direction Outbound -Action Block -Program {p} -RemoteAddress {r} -Profile Any -Enabled True | Out-Null
",
        q = ps_quote(name),
        d = ps_quote("Created by CashPilot Club. Keeps the VPN customers of this program off your private networks. Deleted when the service is removed from CashPilot Club."),
        p = ps_quote(program),
        r = quoted.join(","),
    )
}

/// Go `firewallRemoveScript` (firewall.go:106-111).
pub fn firewall_remove_script(name: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Get-NetFirewallRule -DisplayName {} -ErrorAction SilentlyContinue | Remove-NetFirewallRule
",
        ps_quote(name)
    )
}

/// Go `firewallState` (firewall.go:115-125).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FirewallState {
    pub firewall_off: bool,
    pub local_ignored: bool,
    pub found: bool,
    pub program: String,
    pub remote: String,
    pub direction: i64,
    pub action: i64,
    pub enabled: bool,
    pub profiles: i64,
}

/// Go `parseFirewallState` (firewall.go:127-133).
pub fn parse_firewall_state(out: &[u8]) -> Result<FirewallState, String> {
    let text = String::from_utf8_lossy(out);
    let trimmed = text.trim();
    serde_json::from_str(trimmed)
        .map_err(|e| format!("could not read the firewall check: {e}: {trimmed:?}"))
}

impl FirewallState {
    /// Go `notEnforced` (firewall.go:137-145).
    pub fn not_enforced(&self) -> String {
        if self.firewall_off {
            return ts("go.runtime.firewall.off", &[]);
        }
        if self.local_ignored {
            return ts("go.runtime.firewall.policyIgnores", &[]);
        }
        String::new()
    }

    /// Go `matches` (firewall.go:149-163).
    pub fn matches(&self, program: &str, nets: &[String]) -> bool {
        if !self.found
            || !self.enabled
            || self.direction != 2
            || self.action != 0
            || self.profiles != 0x7FFF_FFFF
        {
            return false;
        }
        if clean(&self.program).to_lowercase() != clean(program).to_lowercase() {
            return false;
        }
        let Some(got) = windows_remote_addresses(&self.remote) else {
            return false;
        };
        let mut want = nets.to_vec();
        want.sort();
        got == want
    }
}

/// Lexical `filepath.Clean` for a Windows path (the program the rule covers).
fn clean(p: &str) -> String {
    let p = p.replace('/', "\\");
    let (prefix, rest) = match p.find(':') {
        Some(1) => p.split_at(2),
        _ => ("", p.as_str()),
    };
    let rooted = rest.starts_with('\\');
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('\\') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let body = parts.join("\\");
    let out = if rooted {
        format!("{prefix}\\{body}")
    } else {
        format!("{prefix}{body}")
    };
    if out.is_empty() { ".".into() } else { out }
}

/// Go `windowsRemoteAddresses` (firewall.go:169-194).
pub fn windows_remote_addresses(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for item in s.split(',') {
        let item = item.trim();
        let (addr, mask) = match item.split_once('/') {
            Some((a, m)) => (a, Some(m)),
            None => (item, None),
        };
        let ip = parse_go_ipv4(addr)?;
        let mut ones = 32u32;
        if let Some(m) = mask {
            let m = u32::from(parse_go_ipv4(m)?);
            // net.IPMask.Size: a mask that is not leading ones then zeros has bits 0.
            if m.leading_ones() + m.trailing_zeros() != 32 && m != 0 {
                return None;
            }
            ones = m.leading_ones();
        }
        let mask = if ones == 0 {
            0
        } else {
            u32::MAX << (32 - ones)
        };
        out.push(format!(
            "{}/{ones}",
            std::net::Ipv4Addr::from(u32::from(ip) & mask)
        ));
    }
    out.sort();
    (!out.is_empty()).then_some(out)
}

/// Go `AdminStep` (firewall_consent.go:20-34).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminStep {
    pub needed: bool,
    /// The Docker engine, volume and catalog image the user agreed to use.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub volume_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rule_name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace_rule: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub program: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub networks: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub remove_rule_name: String,
}

impl AdminStep {
    /// Go `approvedBy` (firewall_consent.go:125-130).
    pub fn approved_by(&self, approval: Option<&AdminStep>) -> bool {
        approval.is_some_and(|a| {
            self.needed
                && a.needed
                && self.kind == a.kind
                && self.volume_id == a.volume_id
                && self.rule_name == a.rule_name
                && self.remove_rule_name == a.remove_rule_name
                && self.replace_rule == a.replace_rule
                && self.program == a.program
                && self.networks == a.networks
        })
    }
}

/// A firewall step that failed or was refused. `AdminApprovalNeeded` is Go's typed
/// error of the same name (firewall_consent.go:40-51).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirewallError {
    AdminApprovalNeeded { slug: String, name: String },
    Text(String),
}

impl fmt::Display for FirewallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AdminApprovalNeeded { slug, name } => {
                let name = if name.is_empty() { slug } else { name };
                f.write_str(&ts("go.runtime.firewall.approvalNeeded", &[("name", name)]))
            }
            Self::Text(t) => f.write_str(t),
        }
    }
}

impl std::error::Error for FirewallError {}

/// Go `NameAdminApproval` (firewall_consent.go:55-61).
pub fn name_admin_approval(err: FirewallError, name: &str) -> FirewallError {
    match err {
        FirewallError::AdminApprovalNeeded { slug, name: n }
            if !name.is_empty() && n.is_empty() =>
        {
            FirewallError::AdminApprovalNeeded {
                slug,
                name: name.to_owned(),
            }
        }
        other => other,
    }
}

/// An elevated PowerShell run that failed: its exit code when the process ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElevatedError {
    pub exit_code: Option<u32>,
    pub message: String,
}

impl fmt::Display for ElevatedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// The machine's firewall, as the Go Windows and non-Windows files see it.
pub trait FirewallHost: Send + Sync {
    /// Whether rules exist here at all (Go builds firewall_windows.go only on Windows).
    fn is_windows(&self) -> bool;
    /// Go `readFirewallRule` (firewall_windows.go:48-54): runs the check script.
    fn read_rule(&self, name: &str) -> Result<FirewallState, String>;
    /// Go `RunElevated` (firewall_windows.go:64-85).
    fn run_elevated(&self, script: &str) -> Result<(), ElevatedError>;
}

/// The host on a machine with no Windows Firewall (Go firewall_other.go).
pub struct NoWindowsFirewall;

impl FirewallHost for NoWindowsFirewall {
    fn is_windows(&self) -> bool {
        false
    }
    fn read_rule(&self, _name: &str) -> Result<FirewallState, String> {
        Err("Windows Firewall rules can only be read on Windows".into())
    }
    fn run_elevated(&self, _script: &str) -> Result<(), ElevatedError> {
        Err(ElevatedError {
            exit_code: None,
            message: "admin scripts run only on Windows".into(),
        })
    }
}

fn what(slug: &str, nets: &[String]) -> String {
    ts(
        "go.runtime.firewall.what",
        &[("slug", slug), ("networks", &nets.join(", "))],
    )
}

/// Go `[a b]` formatting of a string slice (the `%v` firewall_other.go prints).
fn go_slice(v: &[String]) -> String {
    format!("[{}]", v.join(" "))
}

/// Go `ensureFirewallRule` (firewall_consent.go:133-152).
pub fn ensure_firewall_rule(
    host: &dyn FirewallHost,
    slug: &str,
    program: &str,
    nets: &[String],
    may_elevate: bool,
) -> Result<(), FirewallError> {
    let name = firewall_rule_name(slug, program);
    let what = what(slug, nets);
    let st = host.read_rule(&name).map_err(|e| {
        FirewallError::Text(format!(
            "{}: {e}",
            ts("go.runtime.firewall.readBeforeFailed", &[("what", &what)])
        ))
    })?;
    if !firewall_next(&st, slug, program, nets, may_elevate, &what)? {
        return Ok(());
    }
    if let Err(e) = host.run_elevated(&firewall_create_script(&name, program, nets)) {
        return Err(firewall_create_failed(slug, nets, &what, &e));
    }
    let st = host.read_rule(&name).map_err(|e| {
        FirewallError::Text(format!(
            "{}: {e}",
            ts("go.runtime.firewall.verifyFailed", &[("what", &what)])
        ))
    })?;
    verify_created_firewall_rule(&st, program, nets, &what)
}

/// Go `firewallNext` (firewall_consent.go:157-168).
pub fn firewall_next(
    st: &FirewallState,
    slug: &str,
    program: &str,
    nets: &[String],
    may_elevate: bool,
    what: &str,
) -> Result<bool, FirewallError> {
    let why = st.not_enforced();
    if !why.is_empty() {
        return Err(firewall_not_enforced(what, &why));
    }
    if st.matches(program, nets) {
        return Ok(false);
    }
    if !may_elevate {
        return Err(FirewallError::AdminApprovalNeeded {
            slug: slug.to_owned(),
            name: String::new(),
        });
    }
    Ok(true)
}

/// Go `firewallReadiness` (firewall_consent.go:172-177).
pub fn firewall_readiness(
    st: &FirewallState,
    program: &str,
    nets: &[String],
    what: &str,
) -> Result<bool, FirewallError> {
    let why = st.not_enforced();
    if !why.is_empty() {
        return Err(firewall_not_enforced(what, &why));
    }
    Ok(st.matches(program, nets))
}

fn firewall_not_enforced(what: &str, why: &str) -> FirewallError {
    FirewallError::Text(ts(
        "go.runtime.firewall.notEnforced",
        &[("what", what), ("why", why)],
    ))
}

/// Go `firewallCreateFailed` (firewall_consent.go:190-195).
fn firewall_create_failed(
    slug: &str,
    nets: &[String],
    what: &str,
    err: &ElevatedError,
) -> FirewallError {
    if err.exit_code == Some(EXIT_CANCELLED) {
        return FirewallError::Text(ts(
            "go.runtime.firewall.declined",
            &[("slug", slug), ("networks", &nets.join(", "))],
        ));
    }
    FirewallError::Text(ts(
        "go.runtime.firewall.createFailed",
        &[("what", what), ("error", &err.message)],
    ))
}

/// Go `firewallRemoveFailed` (firewall_consent.go:197-202).
fn firewall_remove_failed(name: &str, err: &ElevatedError) -> FirewallError {
    if err.exit_code == Some(EXIT_CANCELLED) {
        return FirewallError::Text(ts(
            "go.runtime.firewall.removeDeclined",
            &[("rule", &go_quote(name))],
        ));
    }
    FirewallError::Text(format!(
        "{}: {}",
        ts(
            "go.runtime.firewall.removeFailed",
            &[("rule", &go_quote(name)), ("command", &ps_quote(name))]
        ),
        err.message
    ))
}

/// Go `verifyCreatedFirewallRule` (firewall_consent.go:204-213).
fn verify_created_firewall_rule(
    st: &FirewallState,
    program: &str,
    nets: &[String],
    what: &str,
) -> Result<(), FirewallError> {
    if !st.matches(program, nets) {
        return Err(FirewallError::Text(ts(
            "go.runtime.firewall.notInPlace",
            &[("what", what)],
        )));
    }
    let why = st.not_enforced();
    if !why.is_empty() {
        return Err(FirewallError::Text(ts(
            "go.runtime.firewall.switchedOff",
            &[("what", what), ("why", &why)],
        )));
    }
    Ok(())
}

/// Go `ensureFirewallBlockWith` (firewall_windows.go:109-115, firewall_other.go:20-23).
pub fn ensure_firewall_block_with(
    host: &dyn FirewallHost,
    slug: &str,
    program: &str,
    nets: &[String],
    may_elevate: bool,
) -> Result<(), FirewallError> {
    if !host.is_windows() {
        return Err(FirewallError::Text(ts(
            "go.runtime.firewall.windowsOnly",
            &[("slug", slug), ("networks", &go_slice(nets))],
        )));
    }
    let nets = valid_firewall_networks(nets).map_err(FirewallError::Text)?;
    ensure_firewall_rule(host, slug, program, &nets, may_elevate)
}

/// Go `firewallReady` (firewall_windows.go:120-128, firewall_other.go:27-29).
pub fn firewall_ready(
    host: &dyn FirewallHost,
    slug: &str,
    program: &str,
    nets: &[String],
) -> Result<(bool, bool), FirewallError> {
    if !host.is_windows() {
        return Err(FirewallError::Text(ts(
            "go.runtime.firewall.windowsOnly",
            &[("slug", slug), ("networks", &go_slice(nets))],
        )));
    }
    let what = what(slug, nets);
    let st = host
        .read_rule(&firewall_rule_name(slug, program))
        .map_err(|e| {
            FirewallError::Text(format!(
                "{}: {e}",
                ts("go.runtime.firewall.readBeforeFailed", &[("what", &what)])
            ))
        })?;
    let ready = firewall_readiness(&st, program, nets, &what)?;
    Ok((ready, st.found))
}

/// Go `firewallBlockExists` (firewall_windows.go:131-134, firewall_other.go:32-34).
pub fn firewall_block_exists(
    host: &dyn FirewallHost,
    slug: &str,
    program: &str,
) -> Result<bool, FirewallError> {
    if !host.is_windows() {
        return Ok(false);
    }
    host.read_rule(&firewall_rule_name(slug, program))
        .map(|s| s.found)
        .map_err(FirewallError::Text)
}

/// Go `removeFirewallBlock` (firewall_windows.go:138-151, firewall_other.go:37-39).
pub fn remove_firewall_block(
    host: &dyn FirewallHost,
    slug: &str,
    program: &str,
    may_elevate: bool,
) -> Result<(), FirewallError> {
    if !firewall_block_exists(host, slug, program)? {
        return Ok(());
    }
    if !may_elevate {
        return Err(FirewallError::AdminApprovalNeeded {
            slug: slug.to_owned(),
            name: String::new(),
        });
    }
    let name = firewall_rule_name(slug, program);
    host.run_elevated(&firewall_remove_script(&name))
        .map_err(|e| firewall_remove_failed(&name, &e))
}

/// The firewall seams of the native provider (Go NativeProcessProvider's
/// ensureFirewall, removeFirewall, firewallExists, firewallReady).
pub trait NativeFirewall: Send + Sync {
    fn ensure(
        &self,
        slug: &str,
        program: &str,
        nets: &[String],
        may_elevate: bool,
    ) -> Result<(), FirewallError>;
    fn remove(&self, slug: &str, program: &str, may_elevate: bool) -> Result<(), FirewallError>;
    fn exists(&self, slug: &str, program: &str) -> Result<bool, FirewallError>;
    fn ready(
        &self,
        slug: &str,
        program: &str,
        nets: &[String],
    ) -> Result<(bool, bool), FirewallError>;
}

/// The production seams over a [`FirewallHost`].
pub struct HostFirewall<H: FirewallHost>(pub H);

impl<H: FirewallHost> NativeFirewall for HostFirewall<H> {
    fn ensure(
        &self,
        slug: &str,
        program: &str,
        nets: &[String],
        may_elevate: bool,
    ) -> Result<(), FirewallError> {
        ensure_firewall_block_with(&self.0, slug, program, nets, may_elevate)
    }
    fn remove(&self, slug: &str, program: &str, may_elevate: bool) -> Result<(), FirewallError> {
        remove_firewall_block(&self.0, slug, program, may_elevate)
    }
    fn exists(&self, slug: &str, program: &str) -> Result<bool, FirewallError> {
        firewall_block_exists(&self.0, slug, program)
    }
    fn ready(
        &self,
        slug: &str,
        program: &str,
        nets: &[String],
    ) -> Result<(bool, bool), FirewallError> {
        firewall_ready(&self.0, slug, program, nets)
    }
}

/// Go `obsoleteFirewallProgram` (firewall_consent.go:82-87).
pub fn obsolete_firewall_program(
    prev_firewall: Option<(&[String], &str)>,
    program: &str,
    nets: &[String],
) -> String {
    match prev_firewall {
        Some((block, bin)) if !block.is_empty() && (nets.is_empty() || bin != program) => {
            bin.to_owned()
        }
        _ => String::new(),
    }
}

/// Go `firewallAdminStep` (firewall_consent.go:89-121).
pub fn firewall_admin_step(
    fw: &dyn NativeFirewall,
    slug: &str,
    program: &str,
    nets: &[String],
    old_program: &str,
) -> Result<AdminStep, FirewallError> {
    let mut step = AdminStep::default();
    if !nets.is_empty() {
        let nets = valid_firewall_networks(nets).map_err(FirewallError::Text)?;
        let (ready, found) = fw.ready(slug, program, &nets)?;
        if !ready {
            step.rule_name = firewall_rule_name(slug, program);
            step.replace_rule = found;
            step.program = program.to_owned();
            step.networks = nets;
        }
    }
    if !old_program.is_empty() && fw.exists(slug, old_program)? {
        step.remove_rule_name = firewall_rule_name(slug, old_program);
    }
    step.needed = !step.rule_name.is_empty() || !step.remove_rule_name.is_empty();
    if step.needed {
        step.kind = ADMIN_STEP_FIREWALL_RULE.to_owned();
    }
    Ok(step)
}

#[cfg(any(test, feature = "fakes"))]
pub mod fake {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    /// The value of the single-quoted literal `text` starts with, and what follows it,
    /// as PowerShell reads them: any two single quotes in a row are the second one, any
    /// other ends the literal. `None` when there is no literal or it never ends.
    pub fn ps_literal(text: &str) -> Option<(String, &str)> {
        let mut chars = text.char_indices().peekable();
        chars.next().filter(|(_, c)| PS_SINGLE_QUOTES.contains(c))?;
        let mut value = String::new();
        while let Some((at, c)) = chars.next() {
            if !PS_SINGLE_QUOTES.contains(&c) {
                value.push(c);
                continue;
            }
            match chars.next_if(|(_, next)| PS_SINGLE_QUOTES.contains(next)) {
                Some((_, second)) => value.push(second),
                None => return Some((value, &text[at + c.len_utf8()..])),
            }
        }
        None
    }

    /// The literal given to the first `parameter` of `script`.
    fn argument(script: &str, parameter: &str) -> String {
        script
            .split_once(&format!("{parameter} "))
            .and_then(|(_, rest)| ps_literal(rest))
            .map(|(value, _)| value)
            .unwrap_or_default()
    }

    /// A Windows Firewall in memory: rules by name, every script recorded.
    #[derive(Default)]
    pub struct FakeFirewallHost {
        pub rules: Mutex<BTreeMap<String, FirewallState>>,
        pub scripts: Mutex<Vec<String>>,
        pub reads: Mutex<Vec<String>>,
        pub elevate_error: Mutex<Option<ElevatedError>>,
        pub firewall_off: Mutex<bool>,
    }

    impl FirewallHost for FakeFirewallHost {
        fn is_windows(&self) -> bool {
            true
        }
        fn read_rule(&self, name: &str) -> Result<FirewallState, String> {
            self.reads.lock().unwrap().push(name.to_owned());
            let mut st = self
                .rules
                .lock()
                .unwrap()
                .get(name)
                .cloned()
                .unwrap_or_default();
            st.firewall_off = *self.firewall_off.lock().unwrap();
            Ok(st)
        }
        fn run_elevated(&self, script: &str) -> Result<(), ElevatedError> {
            self.scripts.lock().unwrap().push(script.to_owned());
            if let Some(e) = self.elevate_error.lock().unwrap().clone() {
                return Err(e);
            }
            // Apply what the script asks for, as Windows would.
            let name = argument(script, "-DisplayName");
            if script.contains("New-NetFirewallRule") {
                let program = argument(script, "-Program");
                let remote = script
                    .split("-RemoteAddress ")
                    .nth(1)
                    .and_then(|r| r.split(" -Profile").next())
                    .unwrap_or_default()
                    .replace('\'', "");
                let remote = remote
                    .split(',')
                    .map(|c| {
                        let (a, bits) = c.split_once('/').unwrap_or((c, "32"));
                        let bits: u32 = bits.parse().unwrap_or(32);
                        let m = if bits == 0 {
                            0
                        } else {
                            u32::MAX << (32 - bits)
                        };
                        format!("{a}/{}", std::net::Ipv4Addr::from(m))
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                self.rules.lock().unwrap().insert(
                    name,
                    FirewallState {
                        found: true,
                        program,
                        remote,
                        direction: 2,
                        action: 0,
                        enabled: true,
                        profiles: 0x7FFF_FFFF,
                        ..Default::default()
                    },
                );
            } else {
                self.rules.lock().unwrap().remove(&name);
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeFirewallHost;
    use super::*;

    const PROGRAM: &str = r"C:\Users\me\AppData\Roaming\CashPilot\native\mysterium\myst.exe";

    fn nets() -> Vec<String> {
        vec!["10.0.0.0/8".into(), "192.168.0.0/16".into()]
    }

    #[test]
    fn networks_are_canonical_cidrs() {
        assert_eq!(
            valid_firewall_networks(&[" 10.1.2.3/8 ".into(), "192.168.0.0/16".into()]).unwrap(),
            nets()
        );
        assert_eq!(
            valid_firewall_networks(&["fd00::/8".into()]).unwrap_err(),
            "firewall_block entry \"fd00::/8\" is not an IPv4 CIDR"
        );
        assert!(valid_firewall_networks(&["10.0.0.0".into()]).is_err());
    }

    #[test]
    fn remote_addresses_read_windows_form() {
        assert_eq!(
            windows_remote_addresses("192.168.0.0/255.255.0.0,10.0.0.0/255.0.0.0").unwrap(),
            nets()
        );
        assert_eq!(windows_remote_addresses("1.2.3.4").unwrap(), ["1.2.3.4/32"]);
        assert!(windows_remote_addresses("LocalSubnet").is_none());
        assert!(windows_remote_addresses("10.0.0.0/255.0.255.0").is_none());
    }

    #[test]
    fn scripts_are_gos() {
        assert_eq!(ps_quote("a'b"), "'a''b'");
        // UTF-16LE base64 of "a".
        assert_eq!(ps_encode("a"), "YQA=");
        let s = firewall_create_script("R", PROGRAM, &nets());
        assert!(s.ends_with(&format!(
            "-Direction Outbound -Action Block -Program '{PROGRAM}' -RemoteAddress '10.0.0.0/8','192.168.0.0/16' -Profile Any -Enabled True | Out-Null\n"
        )));
        assert!(s.contains("Get-NetFirewallRule -DisplayName 'R' -ErrorAction SilentlyContinue | Remove-NetFirewallRule\n"));
        assert_eq!(
            firewall_remove_script("R"),
            "$ErrorActionPreference = 'Stop'\n$ProgressPreference = 'SilentlyContinue'\nGet-NetFirewallRule -DisplayName 'R' -ErrorAction SilentlyContinue | Remove-NetFirewallRule\n"
        );
        assert!(
            firewall_check_script("R").contains("try { $r = $fw.Rules.Item('R') } catch { }\n")
        );
    }

    // The scripts run with admin rights: no path or name may end its own literal.
    #[test]
    fn every_powershell_single_quote_stays_inside_its_literal() {
        for q in ['\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'] {
            for text in [
                format!(r"C:\Users\O{q}Malley\myst.exe"),
                format!("x{q}; Write-Output injected; {q}"),
                format!("{q}{q}{q}"),
                format!("{q}'{q}\u{2019}'"),
                q.to_string(),
            ] {
                let code = format!("U+{:04X} in {text:?}", q as u32);
                assert_eq!(
                    fake::ps_literal(&format!("{} -Next", ps_quote(&text))),
                    Some((text.clone(), " -Next")),
                    "{code}"
                );
                let create = firewall_create_script(&text, &text, &nets());
                for (script, before, after) in [
                    (
                        &create,
                        "Get-NetFirewallRule -DisplayName ",
                        " -ErrorAction",
                    ),
                    (
                        &create,
                        "New-NetFirewallRule -DisplayName ",
                        " -Description",
                    ),
                    (&create, " -Program ", " -RemoteAddress "),
                    (
                        &firewall_remove_script(&text),
                        "-DisplayName ",
                        " -ErrorAction",
                    ),
                    (&firewall_check_script(&text), ".Rules.Item(", ") } catch"),
                ] {
                    let (_, rest) = script.split_once(before).unwrap();
                    let (value, rest) = fake::ps_literal(rest).unwrap();
                    assert_eq!(value, text, "{code}: {before}");
                    assert!(rest.starts_with(after), "{code}: {before}: {rest}");
                }
            }
            // The rule Windows then holds is the one that was asked for.
            let program = format!(r"C:\Users\O{q}Malley\myst.exe");
            let fw = HostFirewall(FakeFirewallHost::default());
            fw.ensure("mysterium", &program, &nets(), true).unwrap();
            let step = firewall_admin_step(&fw, "mysterium", &program, &nets(), "").unwrap();
            assert!(!step.needed);
            fw.remove("mysterium", &program, true).unwrap();
            assert!(!fw.exists("mysterium", &program).unwrap());
        }
        // The double quotes and the prime end nothing, so they are not doubled.
        assert_eq!(
            ps_quote("\"\u{201c}\u{201d}\u{2032}`$x"),
            "'\"\u{201c}\u{201d}\u{2032}`$x'"
        );
        // A quote left single ends the literal early: the reader above can fail.
        assert_eq!(
            fake::ps_literal("'O\u{2019}Malley'"),
            Some(("O".to_owned(), "Malley'"))
        );
        assert_eq!(fake::ps_literal("'open"), None);
    }

    // Go firewall_consent_test: an admin step is needed until the rule matches, and the
    // deploy creates exactly the rule the card explained.
    #[test]
    fn admin_step_then_rule_then_nothing() {
        let host = FakeFirewallHost::default();
        let fw = HostFirewall(host);
        let step = firewall_admin_step(&fw, "mysterium", PROGRAM, &nets(), "").unwrap();
        let name = firewall_rule_name("mysterium", PROGRAM);
        assert_eq!(
            serde_json::to_value(&step).unwrap(),
            serde_json::json!({"needed": true, "kind": "firewall-rule", "ruleName": name, "program": PROGRAM, "networks": ["10.0.0.0/8", "192.168.0.0/16"]})
        );
        assert!(step.approved_by(Some(&step.clone())));
        let mut other = step.clone();
        other.networks.pop();
        assert!(!step.approved_by(Some(&other)));
        assert!(!step.approved_by(None));

        let err = fw.ensure("mysterium", PROGRAM, &nets(), false).unwrap_err();
        assert_eq!(
            err,
            FirewallError::AdminApprovalNeeded {
                slug: "mysterium".into(),
                name: String::new()
            }
        );
        assert_eq!(
            name_admin_approval(err, "Mysterium").to_string(),
            "Mysterium was not started: it needs a Windows Firewall rule change, and Windows asks for admin rights to make it. CashPilot Club explains that prompt before it shows: open Mysterium in Catalog and click Deploy"
        );
        fw.ensure("mysterium", PROGRAM, &nets(), true).unwrap();
        assert_eq!(
            *fw.0.scripts.lock().unwrap(),
            [firewall_create_script(&name, PROGRAM, &nets())]
        );
        let step = firewall_admin_step(&fw, "mysterium", PROGRAM, &nets(), "").unwrap();
        assert_eq!(
            serde_json::to_value(&step).unwrap(),
            serde_json::json!({"needed": false})
        );

        // A No at the prompt is the person's choice.
        let host = FakeFirewallHost::default();
        *host.elevate_error.lock().unwrap() = Some(ElevatedError {
            exit_code: Some(EXIT_CANCELLED),
            message: "exit status 1223".into(),
        });
        assert!(
            ensure_firewall_block_with(&host, "mysterium", PROGRAM, &nets(), true)
                .unwrap_err()
                .to_string()
                .starts_with(
                    "mysterium is not running: you chose No at the Windows permission prompt"
                )
        );
        // A firewall that is off would ignore the rule.
        let host = FakeFirewallHost::default();
        *host.firewall_off.lock().unwrap() = true;
        assert_eq!(
            ensure_firewall_block_with(&host, "mysterium", PROGRAM, &nets(), true)
                .unwrap_err()
                .to_string(),
            "mysterium was not started: it needs a Windows Firewall rule that blocks it from 10.0.0.0/8, 192.168.0.0/16, and Windows Firewall is off for the network this computer is on, so the rule would do nothing. Fix that, then click Deploy again"
        );
    }

    #[test]
    fn outside_windows_a_block_refuses() {
        let err = ensure_firewall_block_with(&NoWindowsFirewall, "mysterium", "/x", &nets(), true)
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "mysterium was not started: firewall_block [10.0.0.0/8 192.168.0.0/16] is only implemented on Windows"
        );
        assert!(!firewall_block_exists(&NoWindowsFirewall, "m", "/x").unwrap());
        assert!(remove_firewall_block(&NoWindowsFirewall, "m", "/x", false).is_ok());
    }

    #[test]
    fn a_removed_binary_has_its_rule_removed() {
        let host = FakeFirewallHost::default();
        let fw = HostFirewall(host);
        fw.ensure("m", PROGRAM, &nets(), true).unwrap();
        let old = obsolete_firewall_program(Some((&nets(), PROGRAM)), r"C:\new\myst.exe", &nets());
        assert_eq!(old, PROGRAM);
        let step = firewall_admin_step(&fw, "m", r"C:\new\myst.exe", &[], &old).unwrap();
        assert_eq!(step.remove_rule_name, firewall_rule_name("m", PROGRAM));
        assert!(step.needed && step.rule_name.is_empty());
        assert_eq!(
            fw.remove("m", PROGRAM, false).unwrap_err(),
            FirewallError::AdminApprovalNeeded {
                slug: "m".into(),
                name: String::new()
            }
        );
        fw.remove("m", PROGRAM, true).unwrap();
        assert!(!fw.exists("m", PROGRAM).unwrap());
    }

    #[test]
    fn state_parses_go_json() {
        let st = parse_firewall_state(
            b" {\"firewallOff\":false,\"localIgnored\":true,\"found\":false}\r\n",
        )
        .unwrap();
        assert!(st.local_ignored && !st.found);
        assert_eq!(
            st.not_enforced(),
            "group policy makes Windows Firewall ignore rules created on this computer"
        );
        assert!(
            parse_firewall_state(b"oops")
                .unwrap_err()
                .starts_with("could not read the firewall check: ")
        );
    }
}
