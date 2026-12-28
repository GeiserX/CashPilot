//! L10 (`GetSettingsState`), L11 (`SaveSettings`), and L12 (`CompleteOnboarding`).
//!
//! Matches Go `9aeb83bc` (`app.go:1409-1641`, `mode.go:313-363`, `ipquality.go:60-66`,
//! `miners/targets.go:245-305`, `upstream/serverurl.go:28-105`) with 4.0 proposal
//! §3.7 and §7 #27/#28:
//! - Dead `timezone` and `autoUpdate` settings are dropped (L29).
//! - Broken `CASHPILOT_DATA_DIR` row is replaced by `"Data Directory"` showing `<appDir>` (L30).
//! - All labels, sources, help, and error messages use Go's `go.app.settings.*` i18n strings.
//! - `EnvSetting` and `SettingsState` use a redacting `Debug` impl (never log secrets).

use crate::i18n;
use crate::links::shown_address;
use cashpilot_desktop_runtime::config::{
    DesktopConfig, ENV_EARNER_SECRETS, ENV_PROXIED_ONLY, ImageUpdates, earner_secrets_mode,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::time::UNIX_EPOCH;

/// Exact 44 supported display currencies from Go `app.go:2684-2691`.
pub const SUPPORTED_CURRENCIES: &[&str] = &[
    "USD", "EUR", "GBP", "JPY", "AUD", "BGN", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "HKD",
    "HUF", "IDR", "ILS", "INR", "ISK", "KRW", "MXN", "MYR", "NOK", "NZD", "PHP", "PLN", "RON",
    "SEK", "SGD", "THB", "TRY", "ZAR", "AED", "ARS", "CLP", "COP", "EGP", "MAD", "NGN", "PEN",
    "SAR", "TWD", "UAH", "VND", "MYST",
];

/// Default IP-quality list definitions matching Go `internal/ipquality/lists.go:66-75`.
pub const IP_QUALITY_LISTS: &[(&str, &str)] = &[
    ("dc", "dc_list"),
    ("dc_asn", "dc_list"),
    ("vpn", "dc_list"),
    ("vpn_asn", "dc_list"),
    ("tor", "tor_list"),
    ("drop", "drop_list"),
    ("drop_asn", "drop_list"),
    ("ipsum", "ipsum"),
];

pub const MAX_MINER_DEVICES: usize = 64;

pub fn is_supported_currency(code: &str) -> bool {
    SUPPORTED_CURRENCIES.contains(&code)
}

pub fn supported_currencies() -> Vec<String> {
    SUPPORTED_CURRENCIES
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

/// One row in the Settings view (matches Go `EnvSetting` JSON shape).
/// Custom `Debug` redacts `value` whenever `secret == true`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvSetting {
    pub key: String,
    pub label: String,
    pub value: String,
    pub source: String,
    pub secret: bool,
    pub read_only: bool,
    pub help: String,
    /// Only on a secret row: whether a value is stored. Left out when Rust could not find
    /// out, because "not saved" would then be a wrong answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<bool>,
}

impl EnvSetting {
    /// A secret row. It takes whether a value is stored and never the value, so the
    /// window cannot get it. The tests of the window's commands list every secret row.
    fn secret(key: &str, label: String, source: String, help: String, saved: Option<bool>) -> Self {
        Self {
            key: key.to_owned(),
            label,
            value: String::new(),
            source,
            secret: true,
            read_only: false,
            help,
            saved,
        }
    }
}

impl fmt::Debug for EnvSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let displayed = if self.secret {
            "<hidden>"
        } else {
            self.value.as_str()
        };
        f.debug_struct("EnvSetting")
            .field("key", &self.key)
            .field("label", &self.label)
            .field("value", &displayed)
            .field("source", &self.source)
            .field("secret", &self.secret)
            .field("read_only", &self.read_only)
            .field("saved", &self.saved)
            .finish()
    }
}

/// One collector configuration row (matches Go `CollectorSetting` JSON shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectorSetting {
    pub slug: String,
    pub name: String,
    pub configured: bool,
    pub collector: String,
}

/// Status of one local IP-quality list (matches Go `ipquality.ListStatus`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpQualityListStatus {
    pub id: String,
    pub source: String,
    pub present: bool,
    pub rows: Option<i64>,
    pub age_seconds: Option<i64>,
}

/// Network table status in `IpChecksView` (matches Go `activity.IPGeoStatus`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpGeoStatus {
    pub present: bool,
    pub age_seconds: Option<i64>,
    pub rows: Option<i64>,
}

/// IP checks card view in `SettingsState` (matches Go `IPChecksView`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpChecksView {
    pub mode: String,
    #[serde(default)]
    pub lists: Vec<IpQualityListStatus>,
    pub networks: Option<IpGeoStatus>,
}

/// Join `host` and `port` into a host:port string, bracketing IPv6 literals
/// (matching Go `net.JoinHostPort`).
pub fn join_host_port(host: &str, port: u16) -> String {
    let trimmed = host.trim();
    if trimmed.contains(':') && !trimmed.starts_with('[') {
        format!("[{trimmed}]:{port}")
    } else {
        format!("{trimmed}:{port}")
    }
}

fn split_host_port(listen: &str) -> Option<(&str, &str)> {
    if let Some(rest) = listen.strip_prefix('[') {
        let (host, after) = rest.split_once("]:")?;
        Some((host, after))
    } else {
        let (host, port) = listen.rsplit_once(':')?;
        // Unbracketed IPv6 has more than one colon; reject as ambiguous.
        if host.contains(':') {
            return None;
        }
        Some((host, port))
    }
}

fn is_wildcard_host(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return true;
    }
    trimmed
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_unspecified())
}

/// Format the URL workers should use for `CASHPILOT_UI_URL` from a listener
/// `"host:port"` (matching Go `fleetURLFor`, `fleet_reach.go:83-95`):
/// - swaps a wildcard host (`0.0.0.0`, `::`, `""`) for `lan_address()`, falling back to `127.0.0.1`;
/// - brackets IPv6 literals via `net.JoinHostPort` semantics.
pub fn fleet_url_for(listen: &str, lan_address: impl FnOnce() -> String) -> String {
    let Some((host, port)) = split_host_port(listen) else {
        return format!("http://{listen}");
    };
    let effective_host = if is_wildcard_host(host) {
        let lan = lan_address();
        if lan.trim().is_empty() {
            "127.0.0.1".to_owned()
        } else {
            lan.trim().to_owned()
        }
    } else {
        host.to_owned()
    };
    if effective_host.contains(':') && !effective_host.starts_with('[') {
        format!("http://[{effective_host}]:{port}")
    } else {
        format!("http://{effective_host}:{port}")
    }
}

/// Best-effort local LAN IP discovery matching Go `firstLANAddress` (`fleet_server.go:569`).
/// Tries a UDP route lookup first, then falls back to scanning up, non-loopback IPv4 interfaces
/// so offline LAN-only machines still get their LAN address instead of `127.0.0.1`.
pub fn first_lan_address() -> String {
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0")
        && sock.connect("8.8.8.8:80").is_ok()
        && let Ok(local) = sock.local_addr()
    {
        return local.ip().to_string();
    }
    first_lan_address_from_interfaces().unwrap_or_default()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InterfaceCandidate {
    up: bool,
    loopback: bool,
    ip: IpAddr,
}

/// Select the first up, non-loopback, non-unspecified IPv4 address (mirrors Go
/// `firstLANAddress` interface scan in `fleet_server.go:577-600`).
fn select_lan_ipv4(candidates: &[InterfaceCandidate]) -> Option<String> {
    for cand in candidates {
        if !cand.up || cand.loopback {
            continue;
        }
        if let IpAddr::V4(ip) = cand.ip
            && !ip.is_loopback()
            && !ip.is_unspecified()
        {
            return Some(ip.to_string());
        }
    }
    None
}

fn first_lan_address_from_interfaces() -> Option<String> {
    let ifaces = if_addrs::get_if_addrs().ok()?;
    let candidates: Vec<InterfaceCandidate> = ifaces
        .into_iter()
        .map(|iface| InterfaceCandidate {
            up: iface.is_oper_up(),
            loopback: iface.is_loopback(),
            ip: iface.ip(),
        })
        .collect();
    select_lan_ipv4(&candidates)
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

/// One risk notice that the user accepted (`cashpilot-desktop-fence` stores it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConsentView {
    pub text_version: String,
    /// RFC 3339, UTC.
    pub accepted_at: String,
}

/// The accepted notices in config.json. Only these two values leave the unknown part of
/// the config, which can hold anything a newer version wrote.
fn session_consent(cfg: &DesktopConfig) -> BTreeMap<String, SessionConsentView> {
    cfg.extra
        .get("sessionConsent")
        .and_then(|saved| serde_json::from_value(saved.clone()).ok())
        .unwrap_or_default()
}

/// Explicit renderer-facing projection of [`DesktopConfig`].
///
/// Omits persisted collector keys (`collectorKeys`), legacy key fields, and any
/// unknown flattened fields from `config.json` so the renderer only receives
/// established UI settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopConfigView {
    #[serde(default)]
    pub first_run_complete: bool,
    #[serde(default)]
    pub display_currency: String,
    #[serde(default)]
    pub runtime_provider: String,
    #[serde(default)]
    pub hostname_prefix: String,
    #[serde(default)]
    pub collect_interval_minutes: i32,
    #[serde(default)]
    pub retention_days: i32,
    #[serde(default)]
    pub fleet_bind_address: String,
    #[serde(default)]
    pub fleet_port: u16,
    #[serde(default)]
    pub metrics_enabled: bool,
    #[serde(default)]
    pub fleet_server_enabled: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub upstream_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub miners: String,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub upstream_interval_minutes: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub upstream_history_pushed_to: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub drift_warnings_off: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub drift_ignored: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub isolation: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub isolation_on: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub activity_enabled: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ip_checks: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub server_commands_off: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub server_commands_chosen: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pairing_revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_updates: Option<ImageUpdates>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxied_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earner_secrets: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pids_limit: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_image: Option<String>,
    /// The risk notices that the user accepted, by service.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub session_consent: BTreeMap<String, SessionConsentView>,
}

impl From<&DesktopConfig> for DesktopConfigView {
    fn from(cfg: &DesktopConfig) -> Self {
        Self {
            first_run_complete: cfg.first_run_complete,
            display_currency: cfg.display_currency.clone(),
            runtime_provider: cfg.runtime_provider.clone(),
            hostname_prefix: cfg.hostname_prefix.clone(),
            collect_interval_minutes: cfg.collect_interval_minutes,
            retention_days: cfg.retention_days,
            fleet_bind_address: cfg.fleet_bind_address.clone(),
            fleet_port: cfg.fleet_port,
            metrics_enabled: cfg.metrics_enabled,
            fleet_server_enabled: cfg.fleet_server_enabled,
            upstream_url: shown_address(&cfg.upstream_url),
            miners: cfg.miners.clone(),
            upstream_interval_minutes: cfg.upstream_interval_minutes,
            upstream_history_pushed_to: shown_address(&cfg.upstream_history_pushed_to),
            drift_warnings_off: cfg.drift_warnings_off,
            drift_ignored: cfg.drift_ignored.clone(),
            isolation: cfg.isolation.clone(),
            isolation_on: cfg.isolation_on,
            activity_enabled: cfg.activity_enabled,
            ip_checks: cfg.ip_checks.clone(),
            mode: cfg.mode.clone(),
            language: cfg.language.clone(),
            server_commands_off: cfg.server_commands_off,
            server_commands_chosen: cfg.server_commands_chosen,
            pairing_revision: cfg.pairing_revision.clone(),
            image_updates: cfg.image_updates.clone(),
            proxied_only: cfg.proxied_only,
            earner_secrets: cfg.earner_secrets.clone(),
            pids_limit: cfg.pids_limit,
            tunnel_image: cfg.tunnel_image.clone(),
            session_consent: session_consent(cfg),
        }
    }
}

/// Snapshot returned by `GetSettingsState` and `SaveSettings` (matches Go `SettingsState`).
/// Custom `Debug` uses `EnvSetting`'s redacting `Debug` so fleet/pairing keys never log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsState {
    pub environment: Vec<EnvSetting>,
    pub collectors: Vec<CollectorSetting>,
    pub config: DesktopConfigView,
    pub ip_checks: IpChecksView,
}

impl fmt::Debug for SettingsState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsState")
            .field("environment", &self.environment)
            .field("collectors", &self.collectors)
            .field("config", &self.config)
            .field("ip_checks", &self.ip_checks)
            .finish()
    }
}

/// Normalize the isolation setting to `"auto"`, `"on"`, or `"off"`.
pub fn effective_isolation(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" => "on",
        "off" => "off",
        _ => "auto",
    }
}

/// Read stored IP checks mode: `""` or anything other than `"off"` is `"local"` (Go `ipquality.Mode`).
pub fn effective_ip_checks_mode(raw: &str) -> &'static str {
    if raw.trim().eq_ignore_ascii_case("off") {
        "off"
    } else {
        "local"
    }
}

/// Validate a mode typed into Settings: ONLY `"off"` or `"local"` (Go `ipquality.CleanMode`).
pub fn clean_ip_checks_mode(locale: &str, raw: &str) -> Result<String, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" => Ok("off".to_owned()),
        "local" => Ok("local".to_owned()),
        _ => {
            let quoted = format!("{raw:?}");
            Err(i18n::t(
                locale,
                "go.app.settings.error.ipChecks",
                &[("value", &quoted)],
            ))
        }
    }
}

/// The rows and the age in seconds of a table that the IP checks downloaded. `None`: it is not
/// there, or it cannot be read.
fn inspect_table(path: &Path) -> Option<(i64, i64)> {
    let now = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let meta = std::fs::metadata(path).ok()?;
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    let conn = rusqlite::Connection::open_with_flags(path, flags).ok()?;
    let rows: String = conn
        .query_row("SELECT v FROM meta WHERE k = 'rows'", [], |r| r.get(0))
        .ok()?;
    let built = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(now);
    Some((rows.parse().ok()?, (now - built).max(0)))
}

/// Inspect `<appDir>/data/ipq-<id>.sqlite` files for Go's 8 IP-quality lists.
pub fn inspect_ip_quality_lists(data_dir: &Path) -> Vec<IpQualityListStatus> {
    IP_QUALITY_LISTS
        .iter()
        .map(|&(id, source)| {
            let table = inspect_table(&data_dir.join(format!("ipq-{id}.sqlite")));
            IpQualityListStatus {
                id: id.to_owned(),
                source: source.to_owned(),
                present: table.is_some(),
                rows: table.map(|t| t.0),
                age_seconds: table.map(|t| t.1),
            }
        })
        .collect()
}

/// The table of the networks, `<appDir>/data/ipgeo.sqlite`.
pub fn inspect_network_table(data_dir: &Path) -> IpGeoStatus {
    let table = inspect_table(&data_dir.join("ipgeo.sqlite"));
    IpGeoStatus {
        present: table.is_some(),
        rows: table.map(|t| t.0),
        age_seconds: table.map(|t| t.1),
    }
}

/// Validate a comma-separated LAN miners target list matching Go `internal/miners/targets.go`.
pub fn validate_miners_list(locale: &str, raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let entries: Vec<&str> = trimmed.split(',').collect();
    if entries.len() > MAX_MINER_DEVICES {
        return Err(i18n::t(
            locale,
            "go.app.settings.error.minersTooMany",
            &[("max", &MAX_MINER_DEVICES.to_string())],
        ));
    }
    for (idx, raw_entry) in entries.iter().enumerate() {
        let entry = raw_entry.trim();
        let n = (idx + 1).to_string();
        if entry.is_empty()
            || entry.len() > 200
            || !entry.is_ascii()
            || entry.chars().any(|c| c.is_control() || c == ' ')
        {
            return Err(i18n::t(
                locale,
                "go.app.settings.error.minersEntry",
                &[("n", &n)],
            ));
        }
        let Some((scheme, rest)) = entry.split_once("://") else {
            return Err(i18n::t(
                locale,
                "go.app.settings.error.minersEntry",
                &[("n", &n)],
            ));
        };
        let scheme_lc = scheme.to_ascii_lowercase();
        if scheme_lc != "axeos" && scheme_lc != "cgminer" {
            return Err(i18n::t(
                locale,
                "go.app.settings.error.minersEntry",
                &[("n", &n)],
            ));
        }
        if rest.is_empty() || rest.contains(['/', '?', '#', '@']) {
            return Err(i18n::t(
                locale,
                "go.app.settings.error.minersEntry",
                &[("n", &n)],
            ));
        }
        let (host, port_opt) = if let Some(after_open) = rest.strip_prefix('[') {
            let Some((h, tail)) = after_open.split_once(']') else {
                return Err(i18n::t(
                    locale,
                    "go.app.settings.error.minersEntry",
                    &[("n", &n)],
                ));
            };
            let port_part = if tail.is_empty() {
                None
            } else if let Some(p) = tail.strip_prefix(':') {
                Some(p)
            } else {
                return Err(i18n::t(
                    locale,
                    "go.app.settings.error.minersEntry",
                    &[("n", &n)],
                ));
            };
            (h, port_part)
        } else if let Some((h, p)) = rest.split_once(':') {
            (h, Some(p))
        } else {
            (rest, None)
        };
        if let Some(p) = port_opt {
            let Ok(port_num) = p.parse::<u16>() else {
                return Err(i18n::t(
                    locale,
                    "go.app.settings.error.minersEntry",
                    &[("n", &n)],
                ));
            };
            if port_num == 0 {
                return Err(i18n::t(
                    locale,
                    "go.app.settings.error.minersEntry",
                    &[("n", &n)],
                ));
            }
        }
        if host.is_empty() {
            return Err(i18n::t(
                locale,
                "go.app.settings.error.minersEntry",
                &[("n", &n)],
            ));
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            if !is_private_miner_ip(ip) {
                return Err(i18n::t(
                    locale,
                    "go.app.settings.error.minersNotAllowed",
                    &[("entry", entry)],
                ));
            }
        } else if !is_valid_dns_host(host) {
            return Err(i18n::t(
                locale,
                "go.app.settings.error.minersEntry",
                &[("n", &n)],
            ));
        }
    }
    Ok(())
}

fn is_private_miner_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_rfc1918_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_rfc1918_v4(mapped);
            }
            if v6 == "fd00:ec2::254".parse::<Ipv6Addr>().unwrap() {
                return false;
            }
            (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

fn is_rfc1918_v4(v4: Ipv4Addr) -> bool {
    let [a, b, _, _] = v4.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

fn is_valid_dns_host(host: &str) -> bool {
    let trimmed = host.trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return false;
    }
    trimmed.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

/// Check a server address that the user enters: [`validate_server_url`], and no user name
/// or password in it.
pub fn validate_new_server_url(server_url: &str) -> Result<(), String> {
    if url::Url::parse(server_url.trim())
        .is_ok_and(|url| !url.username().is_empty() || url.password().is_some())
    {
        return Err("server URL must not contain a user name or password".to_owned());
    }
    validate_server_url(server_url)
}

/// Whether this Desktop may send its keys to `server_url`, a stored address too. The same
/// rule as Go `internal/upstream/serverurl.go`, so an address with a user name and password
/// that an older version stored still passes. An error never repeats the address: it could
/// hold a password.
pub fn validate_server_url(server_url: &str) -> Result<(), String> {
    let trimmed = server_url.trim();
    let parsed =
        url::Url::parse(trimmed).map_err(|e| format!("server URL is not parseable: {e}"))?;
    let host_raw = parsed
        .host_str()
        .ok_or_else(|| "server URL has no host".to_owned())?;
    let host = bare_host(host_raw);
    if host.is_empty() {
        return Err("server URL has no host".to_owned());
    }
    if host == "metadata.google.internal" || host == "metadata" {
        return Err(format!(
            "server URL host {host} is a cloud metadata endpoint"
        ));
    }
    if let Ok(ip) = host.parse::<IpAddr>()
        && is_metadata_ip(ip)
    {
        return Err(format!(
            "server URL host {host} is a cloud metadata address"
        ));
    }
    match parsed.scheme().to_ascii_lowercase().as_str() {
        "https" => Ok(()),
        "http" => {
            if cleartext_allowed(&host) {
                Ok(())
            } else {
                Err(format!(
                    "server URL is plain http to {host}, which is not provably private; \
                     use https, or http only to an IP on this machine, the LAN or Tailscale, \
                     a single-label name, or a .local, .lan, .home.arpa, .internal or .ts.net name, \
                     so the pairing key is not sent in clear text"
                ))
            }
        }
        other => Err(format!(
            "server URL scheme {other:?} is not allowed (only http and https)"
        )),
    }
}

/// Whether this address belongs to the metadata service of a cloud, which gives out its keys.
pub fn is_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4 == Ipv4Addr::new(169, 254, 169, 254) || v4 == Ipv4Addr::new(169, 254, 170, 2)
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_metadata_ip(IpAddr::V4(mapped));
            }
            v6 == "fd00:ec2::254".parse::<Ipv6Addr>().unwrap()
        }
    }
}

/// The host of a URL as [`cleartext_allowed`] takes it: lower case, without the brackets of IPv6
/// and without a dot at the end.
pub fn bare_host(host: &str) -> String {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Whether plain http may carry a key to this [`bare_host`]: only when it cannot be on the public
/// internet. For the server this computer joins and for the workers that report to it.
pub fn cleartext_allowed(host: &str) -> bool {
    if !host
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b':' | b'-'))
    {
        return false;
    }
    if host == "localhost" {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                let [a, b, _, _] = v4.octets();
                a == 127
                    || a == 10
                    || (a == 172 && (16..=31).contains(&b))
                    || (a == 192 && b == 168)
                    || (a == 169 && b == 254)
                    || (a == 100 && (64..=127).contains(&b))
            }
            IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    return cleartext_allowed(&mapped.to_string());
                }
                v6.is_loopback()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
    }
    if host.contains('.') {
        const PRIVATE_SUFFIXES: &[&str] = &[".local", ".lan", ".home.arpa", ".internal", ".ts.net"];
        return PRIVATE_SUFFIXES
            .iter()
            .any(|s| host.ends_with(s) && host.len() > s.len());
    }
    let is_numeric = host.bytes().all(|b| b.is_ascii_digit())
        || host
            .strip_prefix("0x")
            .is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_hexdigit()));
    !host.contains(':') && !is_numeric
}

fn parse_off_flag(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "off" | "false" | "0" | "no"
    )
}

/// Whether this computer runs services only through a proxy: on if the environment or the
/// saved setting says so. The start check, the hold, the Settings screen and the fleet report
/// all take this answer.
pub fn proxied_only(env_on: bool, saved: Option<bool>) -> bool {
    env_on || saved.unwrap_or(false)
}

/// Whether the environment the app was started with turns proxy-only on.
pub(crate) fn env_proxied_only(env: &BTreeMap<String, String>) -> bool {
    env.get(ENV_PROXIED_ONLY).is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Build the `environment` rows for `GetSettingsState` using Go's localized
/// `go.app.settings.*` labels/sources/help, with dead settings (`timezone`,
/// `autoUpdate`, `CASHPILOT_DATA_DIR`) dropped and the 6 §3.7 advanced rows included.
pub fn build_env_settings(
    locale: &str,
    cfg: &DesktopConfig,
    env_proxied_only: bool,
    app_dir: &Path,
    fleet_key_saved: Option<bool>,
    fleet_ui_url: &str,
    upstream_key_saved: Option<bool>,
) -> Vec<EnvSetting> {
    let src_cfg = i18n::t(locale, "go.app.settings.source.config", &[]);
    let src_rt = i18n::t(locale, "go.app.settings.source.runtime", &[]);
    let src_ro = i18n::t(locale, "go.app.settings.source.readOnly", &[]);
    let update_check_off = cfg
        .extra
        .get("updateCheckOff")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // An empty text means that the user removed the key.
    let stored = |key: &Option<String>| Some(key.as_ref().is_some_and(|k| !k.is_empty()));

    vec![
        EnvSetting {
            key: "hostnamePrefix".to_owned(),
            label: i18n::t(locale, "go.app.settings.hostnamePrefix.label", &[]),
            value: cfg.hostname_prefix.clone(),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.hostnamePrefix.help", &[]),
            saved: None,
        },
        EnvSetting {
            key: "collectIntervalMinutes".to_owned(),
            label: i18n::t(locale, "go.app.settings.collectInterval.label", &[]),
            value: cfg.collect_interval_minutes.to_string(),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.collectInterval.help", &[]),
            saved: None,
        },
        EnvSetting {
            key: "displayCurrency".to_owned(),
            label: i18n::t(locale, "go.app.settings.displayCurrency.label", &[]),
            value: cfg.display_currency.clone(),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.displayCurrency.help", &[]),
            saved: None,
        },
        EnvSetting {
            read_only: true,
            ..EnvSetting::secret(
                "fleetApiKey",
                i18n::t(locale, "go.app.settings.apiKey.label", &[]),
                src_cfg.clone(),
                i18n::t(locale, "go.app.settings.apiKey.help", &[]),
                fleet_key_saved,
            )
        },
        EnvSetting {
            key: "fleetUiUrl".to_owned(),
            label: i18n::t(locale, "go.app.settings.uiUrl.label", &[]),
            value: fleet_ui_url.to_owned(),
            source: src_rt,
            secret: false,
            read_only: true,
            help: i18n::t(
                locale,
                "go.app.settings.uiUrl.help",
                &[("var", "CASHPILOT_UI_URL")],
            ),
            saved: None,
        },
        EnvSetting {
            key: "fleetServerEnabled".to_owned(),
            label: i18n::t(locale, "go.app.settings.fleetServer.label", &[]),
            value: cfg.fleet_server_enabled.to_string(),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.fleetServer.help", &[]),
            saved: None,
        },
        EnvSetting {
            key: "fleetBindAddress".to_owned(),
            label: i18n::t(locale, "go.app.settings.fleetBind.label", &[]),
            value: cfg.fleet_bind_address.clone(),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.fleetBind.help", &[]),
            saved: None,
        },
        EnvSetting {
            key: "fleetPort".to_owned(),
            label: i18n::t(locale, "go.app.settings.fleetPort.label", &[]),
            value: cfg.fleet_port.to_string(),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.fleetPort.help", &[]),
            saved: None,
        },
        EnvSetting {
            key: "updateCheck".to_owned(),
            label: i18n::t(locale, "go.app.settings.updateCheck.label", &[]),
            value: (!update_check_off).to_string(),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.updateCheck.help", &[]),
            saved: None,
        },
        EnvSetting {
            key: "driftWarnings".to_owned(),
            label: i18n::t(locale, "go.app.settings.driftWarnings.label", &[]),
            value: (!cfg.drift_warnings_off).to_string(),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.driftWarnings.help", &[]),
            saved: None,
        },
        EnvSetting {
            key: "isolation".to_owned(),
            label: i18n::t(locale, "go.app.settings.isolation.label", &[]),
            value: effective_isolation(&cfg.isolation).to_owned(),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.isolation.help", &[]),
            saved: None,
        },
        EnvSetting {
            key: "miners".to_owned(),
            label: i18n::t(locale, "go.app.settings.miners.label", &[]),
            value: cfg.miners.clone(),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.miners.help", &[]),
            saved: None,
        },
        EnvSetting {
            key: "upstreamUrl".to_owned(),
            label: i18n::t(locale, "go.app.settings.upstreamUrl.label", &[]),
            value: shown_address(&cfg.upstream_url),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.upstreamUrl.help", &[]),
            saved: None,
        },
        EnvSetting::secret(
            "upstreamKey",
            i18n::t(locale, "go.app.settings.upstreamKey.label", &[]),
            src_cfg.clone(),
            i18n::t(
                locale,
                "go.app.settings.upstreamKey.help",
                &[("var", "CASHPILOT_API_KEY")],
            ),
            upstream_key_saved,
        ),
        EnvSetting {
            key: "dataDir".to_owned(),
            label: i18n::t(locale, "go.app.settings.dataDir.label", &[]),
            value: app_dir.display().to_string(),
            source: src_ro.clone(),
            secret: false,
            read_only: true,
            help: i18n::t(locale, "go.app.settings.dataDir.help", &[]),
            saved: None,
        },
        EnvSetting {
            key: "runtimeProvider".to_owned(),
            label: i18n::t(locale, "go.app.settings.runtimeProvider.label", &[]),
            value: cfg.runtime_provider.clone(),
            source: src_ro.clone(),
            secret: false,
            read_only: true,
            help: i18n::t(
                locale,
                "go.app.settings.runtimeProvider.help",
                &[("provider", "existing-docker")],
            ),
            saved: None,
        },
        // Six §3.7 advanced settings carried over from environment into config.json.
        EnvSetting {
            key: "proxiedOnly".to_owned(),
            label: i18n::t(locale, "go.app.settings.proxiedOnly.label", &[]),
            value: proxied_only(env_proxied_only, cfg.proxied_only).to_string(),
            source: if env_proxied_only {
                src_ro
            } else {
                src_cfg.clone()
            },
            secret: false,
            read_only: env_proxied_only,
            help: if env_proxied_only {
                proxied_only_locked(locale)
            } else {
                i18n::t(locale, "go.app.settings.proxiedOnly.help", &[])
            },
            saved: None,
        },
        EnvSetting {
            key: "earnerSecrets".to_owned(),
            label: i18n::t(locale, "go.app.settings.earnerSecrets.label", &[]),
            value: earner_secrets_mode(cfg.earner_secrets.as_deref()).to_owned(),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.earnerSecrets.help", &[]),
            saved: None,
        },
        EnvSetting {
            key: "pidsLimit".to_owned(),
            label: i18n::t(locale, "go.app.settings.pidsLimit.label", &[]),
            value: cfg
                .pids_limit
                .map(|n| n.to_string())
                .unwrap_or_else(|| "512".to_owned()),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.pidsLimit.help", &[]),
            saved: None,
        },
        EnvSetting {
            key: "tunnelImage".to_owned(),
            label: i18n::t(locale, "go.app.settings.tunnelImage.label", &[]),
            value: cfg.tunnel_image.clone().unwrap_or_default(),
            source: src_cfg.clone(),
            secret: false,
            read_only: false,
            help: i18n::t(locale, "go.app.settings.tunnelImage.help", &[]),
            saved: None,
        },
        // Blank or left-out values on save keep the stored key; clearing requires `clearEarnfmSupabaseAnonKey=true` or
        // `clearRepocketFirebaseKey=true`.
        EnvSetting::secret(
            "earnfmSupabaseAnonKey",
            i18n::t(locale, "go.app.settings.earnfmSupabaseAnonKey.label", &[]),
            src_cfg.clone(),
            i18n::t(locale, "go.app.settings.earnfmSupabaseAnonKey.help", &[]),
            stored(&cfg.collector_keys.earnfm_supabase_anon_key),
        ),
        EnvSetting::secret(
            "repocketFirebaseKey",
            i18n::t(locale, "go.app.settings.repocketFirebaseKey.label", &[]),
            src_cfg,
            i18n::t(locale, "go.app.settings.repocketFirebaseKey.help", &[]),
            stored(&cfg.collector_keys.repocket_firebase_key),
        ),
    ]
}

/// Side-effect flags returned after validating and applying `SaveSettings`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveSettingsOutcome {
    pub interval_changed: bool,
    pub fleet_restart_needed: bool,
    pub isolation_changed: bool,
    /// Whether services may run from this computer's own IP. The environment can rule it all the
    /// same.
    pub proxied_only_changed: bool,
    /// The IP checks were turned on or off.
    pub ip_checks_changed: bool,
    pub pairing_left: bool,
}

fn proxied_only_locked(locale: &str) -> String {
    i18n::t(
        locale,
        "go.app.settings.proxiedOnly.locked",
        &[("var", ENV_PROXIED_ONLY)],
    )
}

/// "Earner secrets delivery: file. Not available in this version yet. Nothing was changed."
pub fn secret_files_not_built(locale: &str) -> String {
    format!(
        "{}: file. {}",
        i18n::t(locale, "go.app.settings.earnerSecrets.label", &[]),
        i18n::t(locale, "bridge.notReady", &[])
    )
}

/// Whether the user chose secrets as a file, in the settings or in the environment. Either
/// one counts, so neither can switch off the choice made in the other.
fn secret_files_chosen(saved: Option<&str>, env: Option<&str>) -> bool {
    [saved, env].map(earner_secrets_mode).contains(&"file")
}

impl crate::DesktopApp {
    /// Whether the user chose secrets as a file.
    pub fn wants_secret_files(&self) -> Result<bool, String> {
        let saved = self.live_config()?.earner_secrets;
        let env = std::env::var(ENV_EARNER_SECRETS).ok();
        Ok(secret_files_chosen(saved.as_deref(), env.as_deref()))
    }

    /// [`Self::wants_secret_files`], or an error when they are chosen and this build cannot do
    /// it: the secrets would be in the container's settings, where the user does not want them.
    /// Ask before creating the container of a catalog service that has a secret value, and
    /// read the settings again first ([`Self::reload_config_off_worker`]): this answers from
    /// memory, and another process may have saved the choice.
    pub fn secret_files(&self) -> Result<bool, String> {
        let chosen = self.wants_secret_files()?;
        if chosen && !self.engines().runtime.start_programs().any() {
            let locale = self.active_locale().unwrap_or_else(|| "en".to_owned());
            return Err(secret_files_not_built(&locale));
        }
        Ok(chosen)
    }
}

/// Validate and apply a `SaveSettings` payload onto `cfg` (matches Go `app.go:1455-1595`).
/// While the environment turns proxy-only on, "off" is refused, and "on" is not stored: the
/// Settings screen sends the row back as it shows it. `secret_files`: this build has a program
/// that starts a service with its secrets from a file.
pub fn apply_settings(
    locale: &str,
    cfg: &mut DesktopConfig,
    env_proxied_only: bool,
    secret_files: bool,
    values: &BTreeMap<String, String>,
) -> Result<SaveSettingsOutcome, String> {
    let prev_interval = cfg.collect_interval_minutes;
    let prev_fleet_port = cfg.fleet_port;
    let prev_fleet_bind = cfg.fleet_bind_address.clone();
    let prev_isolation = cfg.isolation.clone();

    let mut next = cfg.clone();

    if let Some(raw) = values.get("displayCurrency").map(|s| s.trim())
        && !raw.is_empty()
    {
        let upper = raw.to_ascii_uppercase();
        if !is_supported_currency(&upper) {
            return Err(i18n::t(
                locale,
                "go.app.settings.error.currency",
                &[("value", raw)],
            ));
        }
        next.display_currency = upper;
    }

    if let Some(raw) = values.get("hostnamePrefix").map(|s| s.trim())
        && !raw.is_empty()
    {
        next.hostname_prefix = raw.to_owned();
    }

    if let Some(raw) = values.get("fleetServerEnabled") {
        let joined = next.mode == "follower";
        let on = raw.trim().eq_ignore_ascii_case("true");
        next.fleet_server_enabled = on && !joined;
        // The user's own choice counts from now on. "On" waits while a join is not proven yet,
        // and is what a rollback of that join gives.
        if on && joined {
            next.hub_on_if_taken_back();
        } else {
            next.set_hub_note(None);
        }
    }

    if let Some(raw) = values.get("driftWarnings") {
        next.drift_warnings_off = parse_off_flag(raw);
    }

    if let Some(raw) = values.get("updateCheck") {
        let off = parse_off_flag(raw);
        if off {
            next.extra
                .insert("updateCheckOff".to_owned(), serde_json::Value::Bool(true));
        } else {
            next.extra.remove("updateCheckOff");
        }
    }

    if let Some(raw) = values.get("isolation") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => next.isolation.clear(),
            "on" => next.isolation = "on".to_owned(),
            "off" => {
                next.isolation = "off".to_owned();
                next.isolation_on = false;
            }
            _ => {
                let quoted = format!("{raw:?}");
                return Err(i18n::t(
                    locale,
                    "go.app.settings.error.isolation",
                    &[("value", &quoted)],
                ));
            }
        }
    }

    if let Some(raw) = values.get("ipChecks") {
        next.ip_checks = clean_ip_checks_mode(locale, raw)?;
    }

    if let Some(raw) = values.get("miners") {
        let trimmed = raw.trim();
        validate_miners_list(locale, trimmed)?;
        next.miners = trimmed.to_owned();
    }

    if let Some(raw) = values.get("fleetBindAddress").map(|s| s.trim())
        && !raw.is_empty()
    {
        if raw != "localhost" && raw.parse::<IpAddr>().is_err() {
            let quoted = format!("{raw:?}");
            return Err(i18n::t(
                locale,
                "go.app.settings.error.fleetBind",
                &[("value", &quoted)],
            ));
        }
        next.fleet_bind_address = raw.to_owned();
    }

    if let Some(raw) = values.get("collectIntervalMinutes").map(|s| s.trim())
        && !raw.is_empty()
    {
        let minutes: i32 = raw
            .parse()
            .map_err(|_| i18n::t(locale, "go.app.settings.error.collectInterval", &[]))?;
        if minutes <= 0 {
            return Err(i18n::t(
                locale,
                "go.app.settings.error.collectInterval",
                &[],
            ));
        }
        next.collect_interval_minutes = minutes;
    }

    if let Some(raw) = values.get("fleetPort").map(|s| s.trim())
        && !raw.is_empty()
    {
        let port: i32 = raw.parse().map_err(|_| {
            i18n::t(
                locale,
                "go.app.settings.error.fleetPort",
                &[("min", "1"), ("max", "65535")],
            )
        })?;
        if !(1..=65535).contains(&port) {
            return Err(i18n::t(
                locale,
                "go.app.settings.error.fleetPort",
                &[("min", "1"), ("max", "65535")],
            ));
        }
        next.fleet_port = port as u16;
    }

    // Six §3.7 advanced settings.
    if let Some(raw) = values.get("proxiedOnly") {
        let on = !parse_off_flag(raw);
        if !env_proxied_only {
            next.proxied_only = Some(on);
        } else if !on {
            return Err(proxied_only_locked(locale));
        }
    }
    if let Some(raw) = values.get("earnerSecrets") {
        let norm = raw.trim().to_ascii_lowercase();
        match norm.as_str() {
            // A build without the start program cannot deliver secrets as a file, so choosing it
            // would promise a protection that is not there. A choice made earlier is sent back
            // with every save and stays; `DesktopApp::secret_files` answers for it.
            "file"
                if !secret_files
                    && earner_secrets_mode(cfg.earner_secrets.as_deref()) != "file" =>
            {
                return Err(secret_files_not_built(locale));
            }
            "env" | "file" => next.earner_secrets = Some(norm),
            "" => next.earner_secrets = None,
            _ => return Err(format!("invalid earnerSecrets mode: {raw:?}")),
        }
    }
    if let Some(raw) = values.get("pidsLimit").map(|s| s.trim()) {
        if raw.is_empty() {
            next.pids_limit = None;
        } else {
            let limit: i64 = raw
                .parse()
                .map_err(|_| "pidsLimit must be a positive integer".to_owned())?;
            if limit <= 0 {
                return Err("pidsLimit must be a positive integer".to_owned());
            }
            next.pids_limit = Some(limit);
        }
    }
    if let Some(raw) = values.get("tunnelImage") {
        let trimmed = raw.trim();
        next.tunnel_image = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
    }
    // Collector override keys are write-only: `build_env_settings` blanks their rows so
    // persisted keys never reach the renderer. A blank or omitted value therefore keeps
    // the stored key; clearing requires an explicit `clearEarnfmSupabaseAnonKey=true`
    // or `clearRepocketFirebaseKey=true` flag, which persists `Some("")` so startup env
    // carry-over does not re-import the cleared key on restart.
    if values
        .get("clearEarnfmSupabaseAnonKey")
        .is_some_and(|raw| raw.trim().eq_ignore_ascii_case("true"))
    {
        next.collector_keys.earnfm_supabase_anon_key = Some(String::new());
    }
    if let Some(raw) = values.get("earnfmSupabaseAnonKey").map(|s| s.trim())
        && !raw.is_empty()
    {
        next.collector_keys.earnfm_supabase_anon_key = Some(raw.to_owned());
    }
    if values
        .get("clearRepocketFirebaseKey")
        .is_some_and(|raw| raw.trim().eq_ignore_ascii_case("true"))
    {
        next.collector_keys.repocket_firebase_key = Some(String::new());
    }
    if let Some(raw) = values.get("repocketFirebaseKey").map(|s| s.trim())
        && !raw.is_empty()
    {
        next.collector_keys.repocket_firebase_key = Some(raw.to_owned());
    }

    let outcome = SaveSettingsOutcome {
        interval_changed: next.collect_interval_minutes != prev_interval,
        fleet_restart_needed: next.fleet_port != prev_fleet_port
            || next.fleet_bind_address != prev_fleet_bind,
        isolation_changed: next.isolation != prev_isolation,
        proxied_only_changed: next.proxied_only != cfg.proxied_only,
        ip_checks_changed: effective_ip_checks_mode(&next.ip_checks)
            != effective_ip_checks_mode(&cfg.ip_checks),
        pairing_left: false,
    };

    *cfg = next;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn p3_b_select_lan_ipv4_skips_loopback_down_ipv6_and_unspecified() {
        let candidates = [
            InterfaceCandidate {
                up: true,
                loopback: true,
                ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            },
            InterfaceCandidate {
                up: false,
                loopback: false,
                ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 99)),
            },
            InterfaceCandidate {
                up: true,
                loopback: false,
                ip: IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
            },
            InterfaceCandidate {
                up: true,
                loopback: false,
                ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            },
            InterfaceCandidate {
                up: true,
                loopback: false,
                ip: IpAddr::V4(Ipv4Addr::new(192, 168, 42, 17)),
            },
            InterfaceCandidate {
                up: true,
                loopback: false,
                ip: IpAddr::V4(Ipv4Addr::new(10, 10, 0, 55)),
            },
        ];
        assert_eq!(
            select_lan_ipv4(&candidates).as_deref(),
            Some("192.168.42.17")
        );

        let none_eligible = [
            InterfaceCandidate {
                up: true,
                loopback: true,
                ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            },
            InterfaceCandidate {
                up: false,
                loopback: false,
                ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5)),
            },
        ];
        assert_eq!(select_lan_ipv4(&none_eligible), None);
    }

    fn choose(cfg: &mut DesktopConfig, value: &str) -> Result<(), String> {
        let values = BTreeMap::from([("earnerSecrets".to_owned(), value.to_owned())]);
        apply_settings("en", cfg, false, false, &values).map(|_| ())
    }

    #[test]
    fn secrets_as_a_file_can_be_chosen_with_a_start_program() {
        let mut cfg = DesktopConfig::default();
        let values = BTreeMap::from([("earnerSecrets".to_owned(), " FILE ".to_owned())]);
        apply_settings("en", &mut cfg, false, true, &values).unwrap();
        assert_eq!(cfg.earner_secrets.as_deref(), Some("file"));
    }

    #[test]
    fn secrets_as_a_file_cannot_be_chosen_without_a_start_program() {
        let mut cfg = DesktopConfig::default();
        let err = choose(&mut cfg, " FILE ").unwrap_err();
        assert!(
            err.contains("file") && err.contains("Not available"),
            "{err}"
        );
        assert_eq!(cfg.earner_secrets, None);
        choose(&mut cfg, "env").unwrap();
        assert!(choose(&mut cfg, "file").is_err());

        // A choice made earlier comes back with every save. It stays and stops none.
        cfg.earner_secrets = Some("file".to_owned());
        choose(&mut cfg, "file").unwrap();
        assert_eq!(cfg.earner_secrets.as_deref(), Some("file"));
        choose(&mut cfg, "env").unwrap();
        assert_eq!(cfg.earner_secrets.as_deref(), Some("env"));
    }

    /// The save, the screen and the deploy agree on what a stored value means.
    #[test]
    fn a_stored_choice_counts_however_it_is_written() {
        for (stored, mode) in [
            ("FILE", "file"),
            (" file ", "file"),
            ("Env", "env"),
            ("?", "env"),
        ] {
            let mut cfg = DesktopConfig {
                earner_secrets: Some(stored.to_owned()),
                ..DesktopConfig::default()
            };
            assert_eq!(secret_files_chosen(Some(stored), None), mode == "file");
            let rows = build_env_settings("en", &cfg, false, Path::new("."), None, "", None);
            let shown = rows.iter().find(|r| r.key == "earnerSecrets").unwrap();
            assert_eq!(shown.value, mode, "{stored:?}");

            // The screen sends every row back when the user changes another one.
            for sent in [mode, stored] {
                if sent == "?" {
                    continue;
                }
                let values = BTreeMap::from([
                    ("earnerSecrets".to_owned(), sent.to_owned()),
                    ("displayCurrency".to_owned(), "EUR".to_owned()),
                ]);
                apply_settings("en", &mut cfg, false, false, &values).unwrap();
                assert_eq!(cfg.display_currency, "EUR");
                assert_eq!(cfg.earner_secrets.as_deref(), Some(mode), "{stored:?}");
                cfg.earner_secrets = Some(stored.to_owned());
            }
        }
    }

    #[test]
    fn either_place_can_choose_secrets_as_a_file() {
        for (saved, env, chosen) in [
            (None, None, false),
            (Some("env"), None, false),
            (Some("env"), Some("env"), false),
            (None, Some("yes"), false),
            (Some("file"), None, true),
            (Some("file"), Some("env"), true),
            (None, Some(" File "), true),
            (Some("env"), Some("file"), true),
        ] {
            assert_eq!(secret_files_chosen(saved, env), chosen, "{saved:?} {env:?}");
        }
    }
}
