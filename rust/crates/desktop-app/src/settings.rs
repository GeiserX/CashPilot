//! L10 (`GetSettingsState`), L11 (`SaveSettings`), and L12 (`CompleteOnboarding`).
//!
//! Matches Go `app.go:1409-1641, 1744-1749` with 4.0 proposal §3.7 and §7 #27/#28:
//! - Dead `timezone` and `autoUpdate` settings are dropped (L29).
//! - Broken `CASHPILOT_DATA_DIR` row is replaced by plain `"Data folder"` showing `<appDir>` (L30).
//! - Plain human-readable labels for Settings rows.

use cashpilot_desktop_runtime::config::DesktopConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;

/// Exact 44 supported display currencies from Go `app.go:2684-2691`.
pub const SUPPORTED_CURRENCIES: &[&str] = &[
    "USD", "EUR", "GBP", "JPY", "AUD", "BGN", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "HKD",
    "HUF", "IDR", "ILS", "INR", "ISK", "KRW", "MXN", "MYR", "NOK", "NZD", "PHP", "PLN", "RON",
    "SEK", "SGD", "THB", "TRY", "ZAR", "AED", "ARS", "CLP", "COP", "EGP", "MAD", "NGN", "PEN",
    "SAR", "TWD", "UAH", "VND", "MYST",
];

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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvSetting {
    pub key: String,
    pub label: String,
    pub value: String,
    pub source: String,
    pub secret: bool,
    pub read_only: bool,
    pub help: String,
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

/// IP checks card view in `SettingsState` (matches Go `IPChecksView`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpChecksView {
    pub mode: String,
    #[serde(default)]
    pub lists: Vec<String>,
}

/// Snapshot returned by `GetSettingsState` and `SaveSettings` (matches Go `SettingsState`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsState {
    pub environment: Vec<EnvSetting>,
    pub collectors: Vec<CollectorSetting>,
    pub config: DesktopConfig,
    pub ip_checks: IpChecksView,
}

/// Normalize the isolation setting to `"auto"`, `"on"`, or `"off"`.
pub fn effective_isolation(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" => "on",
        "off" => "off",
        _ => "auto",
    }
}

/// Normalize IP checks mode (`""` / `"local"` -> `"local"`, `"off"`, `"online"`).
pub fn clean_ip_checks_mode(raw: &str) -> Result<String, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "local" => Ok("local".to_owned()),
        "off" => Ok("off".to_owned()),
        "online" => Ok("online".to_owned()),
        other => Err(format!("invalid ipChecks mode: {other:?}")),
    }
}

fn parse_off_flag(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "off" | "false" | "0" | "no"
    )
}

/// Build the `environment` rows for `GetSettingsState` with plain labels,
/// dead settings (`timezone`, `autoUpdate`) removed, and `"Data folder"` showing `app_dir`.
pub fn build_env_settings(
    cfg: &DesktopConfig,
    app_dir: &Path,
    fleet_key: &str,
    fleet_ui_url: &str,
) -> Vec<EnvSetting> {
    let update_check_off = cfg
        .extra
        .get("updateCheckOff")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    vec![
        EnvSetting {
            key: "hostnamePrefix".to_owned(),
            label: "Hostname prefix".to_owned(),
            value: cfg.hostname_prefix.clone(),
            source: "Config".to_owned(),
            secret: false,
            read_only: false,
            help: "Prefix used for container hostnames.".to_owned(),
        },
        EnvSetting {
            key: "collectIntervalMinutes".to_owned(),
            label: "Collection interval (minutes)".to_owned(),
            value: cfg.collect_interval_minutes.to_string(),
            source: "Config".to_owned(),
            secret: false,
            read_only: false,
            help: "How often balances are collected in the background.".to_owned(),
        },
        EnvSetting {
            key: "displayCurrency".to_owned(),
            label: "Display currency".to_owned(),
            value: cfg.display_currency.clone(),
            source: "Config".to_owned(),
            secret: false,
            read_only: false,
            help: "Currency used for dashboard totals.".to_owned(),
        },
        EnvSetting {
            key: "fleetApiKey".to_owned(),
            label: "Fleet API key".to_owned(),
            value: fleet_key.to_owned(),
            source: "Config".to_owned(),
            secret: true,
            read_only: true,
            help: "Bearer key used by workers and mobile devices reporting to this Desktop."
                .to_owned(),
        },
        EnvSetting {
            key: "fleetUiUrl".to_owned(),
            label: "Fleet hub URL".to_owned(),
            value: fleet_ui_url.to_owned(),
            source: "Runtime".to_owned(),
            secret: false,
            read_only: true,
            help: "Address workers use to reach this Desktop hub.".to_owned(),
        },
        EnvSetting {
            key: "fleetServerEnabled".to_owned(),
            label: "Fleet hub enabled".to_owned(),
            value: cfg.fleet_server_enabled.to_string(),
            source: "Config".to_owned(),
            secret: false,
            read_only: false,
            help: "Accept worker and mobile heartbeats on this machine.".to_owned(),
        },
        EnvSetting {
            key: "fleetBindAddress".to_owned(),
            label: "Fleet bind address".to_owned(),
            value: cfg.fleet_bind_address.clone(),
            source: "Config".to_owned(),
            secret: false,
            read_only: false,
            help: "IP address or localhost for the fleet hub listener.".to_owned(),
        },
        EnvSetting {
            key: "fleetPort".to_owned(),
            label: "Fleet port".to_owned(),
            value: cfg.fleet_port.to_string(),
            source: "Config".to_owned(),
            secret: false,
            read_only: false,
            help: "TCP port for the fleet hub listener.".to_owned(),
        },
        EnvSetting {
            key: "updateCheck".to_owned(),
            label: "Release update check".to_owned(),
            value: (!update_check_off).to_string(),
            source: "Config".to_owned(),
            secret: false,
            read_only: false,
            help: "Check for newer CashPilotClub Desktop releases.".to_owned(),
        },
        EnvSetting {
            key: "driftWarnings".to_owned(),
            label: "Container drift warnings".to_owned(),
            value: (!cfg.drift_warnings_off).to_string(),
            source: "Config".to_owned(),
            secret: false,
            read_only: false,
            help: "Warn when a running container differs from the current catalog.".to_owned(),
        },
        EnvSetting {
            key: "isolation".to_owned(),
            label: "LAN isolation".to_owned(),
            value: effective_isolation(&cfg.isolation).to_owned(),
            source: "Config".to_owned(),
            secret: false,
            read_only: false,
            help: "Keep earners off the local network (auto, on, or off).".to_owned(),
        },
        EnvSetting {
            key: "miners".to_owned(),
            label: "LAN miners".to_owned(),
            value: cfg.miners.clone(),
            source: "Config".to_owned(),
            secret: false,
            read_only: false,
            help: "Comma-separated LAN miner endpoints to read.".to_owned(),
        },
        EnvSetting {
            key: "upstreamUrl".to_owned(),
            label: "Upstream server URL".to_owned(),
            value: cfg.upstream_url.clone(),
            source: "Config".to_owned(),
            secret: false,
            read_only: false,
            help: "CashPilot server URL when paired as a worker.".to_owned(),
        },
        EnvSetting {
            key: "dataDir".to_owned(),
            label: "Data folder".to_owned(),
            value: app_dir.display().to_string(),
            source: "Read-only".to_owned(),
            secret: false,
            read_only: true,
            help: "Folder holding Desktop settings, database, and logs.".to_owned(),
        },
        EnvSetting {
            key: "runtimeProvider".to_owned(),
            label: "Runtime provider".to_owned(),
            value: cfg.runtime_provider.clone(),
            source: "Read-only".to_owned(),
            secret: false,
            read_only: true,
            help: "Container runtime provider in use.".to_owned(),
        },
    ]
}

/// Side-effect flags returned after validating and applying `SaveSettings`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveSettingsOutcome {
    pub interval_changed: bool,
    pub fleet_restart_needed: bool,
    pub isolation_changed: bool,
}

/// Validate and apply a `SaveSettings` payload onto `cfg` (matches Go `app.go:1455-1595`).
pub fn apply_settings(
    cfg: &mut DesktopConfig,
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
            return Err(format!("unsupported display currency: {raw}"));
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
        next.fleet_server_enabled = raw.trim().eq_ignore_ascii_case("true") && !joined;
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
            _ => return Err(format!("invalid isolation setting: {:?}", raw)),
        }
    }

    if let Some(raw) = values.get("ipChecks") {
        next.ip_checks = clean_ip_checks_mode(raw)?;
    }

    if let Some(raw) = values.get("miners") {
        next.miners = raw.trim().to_owned();
    }

    if let Some(raw) = values.get("fleetBindAddress").map(|s| s.trim())
        && !raw.is_empty()
    {
        if raw != "localhost" && raw.parse::<IpAddr>().is_err() {
            return Err(format!("invalid fleet bind address: {:?}", raw));
        }
        next.fleet_bind_address = raw.to_owned();
    }

    if let Some(raw) = values.get("collectIntervalMinutes").map(|s| s.trim())
        && !raw.is_empty()
    {
        let minutes: i32 = raw
            .parse()
            .map_err(|_| "collectIntervalMinutes must be a positive integer".to_owned())?;
        if minutes <= 0 {
            return Err("collectIntervalMinutes must be a positive integer".to_owned());
        }
        next.collect_interval_minutes = minutes;
    }

    if let Some(raw) = values.get("fleetPort").map(|s| s.trim())
        && !raw.is_empty()
    {
        let port: i32 = raw
            .parse()
            .map_err(|_| "fleetPort must be between 1 and 65535".to_owned())?;
        if !(1..=65535).contains(&port) {
            return Err("fleetPort must be between 1 and 65535".to_owned());
        }
        next.fleet_port = port as u16;
    }

    // 4.0 carried-over advanced settings (§3.6, §3.7) if explicitly provided.
    if let Some(raw) = values.get("proxiedOnly") {
        next.proxied_only = Some(!parse_off_flag(raw));
    }
    if let Some(raw) = values.get("earnerSecrets") {
        let norm = raw.trim().to_ascii_lowercase();
        match norm.as_str() {
            "env" | "file" => next.earner_secrets = Some(norm),
            "" => next.earner_secrets = None,
            _ => return Err(format!("invalid earnerSecrets mode: {:?}", raw)),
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

    let outcome = SaveSettingsOutcome {
        interval_changed: next.collect_interval_minutes != prev_interval,
        fleet_restart_needed: next.fleet_port != prev_fleet_port
            || next.fleet_bind_address != prev_fleet_bind,
        isolation_changed: next.isolation != prev_isolation,
    };

    *cfg = next;
    Ok(outcome)
}
