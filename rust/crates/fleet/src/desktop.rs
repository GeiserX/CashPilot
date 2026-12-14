//! Desktop wire projections. URLs are opaque data and are never contacted.

use std::collections::BTreeMap;

use cashpilot_contracts::desktop_version;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::COMMAND_FEATURE;

#[derive(Debug, Deserialize, Serialize)]
pub struct Container {
    pub slug: String,
    #[serde(default)]
    pub instance: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub container_id: String,
    pub cpu_percent: Option<f64>,
    pub memory_mb: Option<f64>,
    pub net_rx_bytes: Option<u64>,
    pub net_tx_bytes: Option<u64>,
}

impl Container {
    pub fn for_heartbeat(mut self) -> Option<Self> {
        if self.slug.is_empty() {
            return None;
        }
        self.instance = self.instance.max(1);
        if self.container_id.len() == 64 && self.container_id.bytes().all(|b| b.is_ascii_hexdigit())
        {
            self.container_id.truncate(12);
        }
        if self.net_rx_bytes.is_none() || self.net_tx_bytes.is_none() {
            self.net_rx_bytes = None;
            self.net_tx_bytes = None;
        }
        Some(self)
    }
}

#[derive(Deserialize)]
pub struct DailyBalance {
    pub platform: String,
    pub day: String,
    pub balance: f64,
    #[serde(default)]
    pub currency: String,
}

#[derive(Serialize)]
pub struct HistoricalReading<'a> {
    pub slug: &'a str,
    pub date: &'a str,
    pub balance: f64,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub currency: &'a str,
}

impl DailyBalance {
    /// Desktop doesn't store the historical exchange rate.
    pub fn reading(&self) -> Option<HistoricalReading<'_>> {
        let slug = self.platform.trim();
        let date = self.day.trim();
        if slug.is_empty() || date.is_empty() {
            return None;
        }
        Some(HistoricalReading {
            slug,
            date,
            balance: self.balance,
            currency: self.currency.trim(),
        })
    }
}

#[derive(Serialize)]
pub struct SystemInfo<'a> {
    pub device_type: &'static str,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub version: &'a str,
    pub proxied: Vec<Value>,
    pub containers_listed: bool,
    pub gpu_grants: BTreeMap<String, Value>,
}

#[derive(Serialize)]
pub struct Payload<'a> {
    pub name: &'a str,
    pub client_id: &'a str,
    pub url: &'a str,
    pub apps: Vec<Value>,
    pub system_info: SystemInfo<'a>,
    pub containers: Vec<Container>,
}

/// First report with a successful live inventory read and no negotiated command URL.
pub fn first_report<'a>(host: &'a str, build_tag: &'a str, live: Vec<Container>) -> Payload<'a> {
    Payload {
        name: host,
        client_id: host,
        url: "",
        apps: Vec::new(),
        system_info: SystemInfo {
            device_type: "desktop",
            version: desktop_version(build_tag),
            proxied: Vec::new(),
            containers_listed: true,
            gpu_grants: BTreeMap::new(),
        },
        containers: live
            .into_iter()
            .filter_map(Container::for_heartbeat)
            .collect(),
    }
}

#[derive(Default)]
pub struct Commands {
    supported: Option<bool>,
}

impl Commands {
    pub fn url<'a>(&self, available: &'a str) -> &'a str {
        if self.supported == Some(true) {
            available
        } else {
            ""
        }
    }

    /// Return whether the change warrants another heartbeat immediately.
    pub fn apply(&mut self, status: u16, features: Option<&Value>, available: &str) -> bool {
        if status != 200 {
            self.supported = None;
            return false;
        }
        let takes = features
            .and_then(Value::as_array)
            .is_some_and(|items| items.iter().any(|v| v.as_str() == Some(COMMAND_FEATURE)));
        let previous = self.supported.replace(takes).unwrap_or_default();
        takes != previous && !available.is_empty()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum FleetExits<'a> {
    Missing,
    Unavailable,
    Listed(Vec<&'a str>),
}

pub fn parse_exits(field: Option<&Value>) -> FleetExits<'_> {
    match field {
        None => FleetExits::Missing,
        Some(Value::Array(entries)) => {
            FleetExits::Listed(entries.iter().filter_map(Value::as_str).collect())
        }
        Some(_) => FleetExits::Unavailable,
    }
}

#[derive(Debug, Deserialize)]
pub struct FleetEarnings {
    pub window_days: Option<i64>,
    pub currency: Option<String>,
    pub platforms: Option<Vec<Option<FleetPlatform>>>,
    pub total_usd: Option<f64>,
    pub platforms_without_readings: Option<Vec<Option<String>>>,
}

#[derive(Debug, Deserialize)]
pub struct FleetPlatform {
    pub slug: Option<String>,
    pub usd: Option<f64>,
    pub shared_with_other_workers: Option<bool>,
}

pub fn parse_earnings(field: Option<&Value>) -> serde_json::Result<Option<FleetEarnings>> {
    match field {
        None | Some(Value::Null) => Ok(None),
        Some(value) if value.is_object() => FleetEarnings::deserialize(value).map(Some),
        Some(_) => Err(serde::de::Error::custom("expected an earnings object")),
    }
}
