//! Offline net earnings from a single synthetic trailing-window snapshot.

mod http;
mod power;

use std::collections::BTreeMap;

pub use cashpilot_pricing::Rates;
pub use http::{Caller, demo_router, live_router};
pub use power::{energy_cost, estimate_watts};
use serde::Serialize;

/// A priced delta can measure zero. A baseline can also carry the server's
/// legacy 0.0 placeholder, with measured=false. None is explicitly unknown.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Earning {
    pub usd: Option<f64>,
    pub measured: bool,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Service {
    /// Whether catalog.mining_facts is truthy, independent of category.
    pub miner: bool,
    pub mining_category: bool,
    pub gpu: bool,
    pub accrued: bool,
    /// A deployment with status "external". Any container overrides it.
    pub external: bool,
}

impl Service {
    fn draws_device_power(self) -> bool {
        self.mining_category || self.gpu
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Worker {
    pub id: i64,
    pub client_id: String,
    pub metered: Option<bool>,
    pub host_tdp_watts: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Container {
    #[serde(rename = "_worker_id")]
    pub worker_id: Option<i64>,
    pub slug: String,
    pub service: String,
    pub status: String,
    pub cpu_percent: Option<f64>,
}

impl Container {
    fn platform(&self) -> &str {
        if self.slug.is_empty() {
            &self.service
        } else {
            &self.slug
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Inventory {
    pub workers: Vec<Worker>,
    pub containers: Vec<Container>,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub config: BTreeMap<String, String>,
    pub rates: Rates,
    pub earned: BTreeMap<String, Earning>,
    pub services: BTreeMap<String, Service>,
    /// None means either inventory read failed. An empty inventory is known.
    pub inventory: Option<Inventory>,
}

#[derive(Debug, Serialize)]
pub struct Row {
    pub platform: String,
    pub gross: Option<f64>,
    pub cost: Option<f64>,
    pub net: Option<f64>,
    pub cost_quality: &'static str,
    pub negative: bool,
    pub cost_attributable: bool,
    pub watts: Option<f64>,
    pub watts_source: Option<&'static str>,
    pub unmetered: bool,
    pub gross_basis: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub break_even_price_per_kwh: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub currency: &'static str,
    pub price_per_kwh: Option<f64>,
    pub cost_known: bool,
    pub cost_unknown_for: Vec<String>,
    pub gross_unknown_for: Vec<String>,
    pub services: Vec<Row>,
    pub total_gross: Option<f64>,
    pub total_cost: Option<f64>,
    pub total_net: Option<f64>,
    pub negative_services: Vec<String>,
    pub window_days: i64,
    pub host_tdp_watts: f64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub watts_unavailable: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fx_unavailable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tariff_currency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_unavailable_reason: Option<String>,
}

// Decimal formatting rounds the original binary float to nearest, ties even.
// Multiplying by 10_000 first can change which side of a tie the value is on.
fn round4(value: f64) -> f64 {
    format!("{value:.4}").parse().expect("formatted float")
}

impl Snapshot {
    /// Apply the same metering override when reading CPU as when pricing it.
    pub fn is_metered(&self, worker: &Worker) -> bool {
        power::worker_terms(self, Some(worker)).0
    }

    fn setting(&self, key: &str) -> Option<&str> {
        self.config
            .get(key)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    fn number(value: &str) -> Option<f64> {
        value.trim().parse::<f64>().ok().filter(|v| v.is_finite())
    }

    fn service(&self, slug: &str) -> Service {
        self.services.get(slug).copied().unwrap_or_default()
    }

    /// Uses the caller's window gains as supplied. No ledger or clock reads.
    ///
    /// The tariff currency is read as 3.x `_tariff_currency(...) or "EUR"`
    /// (app/main.py:15180-15190, 12594): stripped, a lone `€`/`£` is its code,
    /// anything else is upper-cased.
    pub fn summarise(&self, days: i64) -> Report {
        let window_days = days.max(1);
        let hours = window_days as f64 * 24.0;
        let host_tdp_watts = self
            .setting("power_host_tdp_watts")
            .and_then(Self::number)
            .unwrap_or(65.0);
        let currency = tariff_currency(self.setting("power_currency"));
        let currency = currency.as_str();
        let price = self
            .setting("power_price_per_kwh")
            .or_else(|| self.setting("electricity_price_per_kwh"))
            .and_then(Self::number)
            .unwrap_or(0.0);
        let converted = if price == 0.0 {
            Some(0.0)
        } else {
            self.rates.server_to_usd(price, currency)
        };
        let fx_unavailable = converted.is_none();
        let watts_unavailable = self.inventory.is_none();
        let fleet = power::observe(self, host_tdp_watts);
        // The server query orders by platform. Extra miners follow in slug order.
        let extra = fleet.iter().filter_map(|(&slug, draw)| {
            (draw.running && self.service(slug).miner && !self.earned.contains_key(slug))
                .then_some(slug)
        });
        let platforms = self.earned.keys().map(String::as_str).chain(extra);
        // The handler fetches the whole external deployment list only when
        // at least one device-powered platform has no container.
        let check_external = self.earned.keys().any(|slug| {
            self.service(slug).draws_device_power() && !fleet.contains_key(slug.as_str())
        });
        let mut missing_cpu = false;
        let mut services = Vec::new();
        let mut cost_unknown_for = Vec::new();
        let mut gross_unknown_for = Vec::new();
        let mut negative_services = Vec::new();
        let mut gross_sum = 0.0;
        let mut cost_sum = 0.0;
        let mut net_sum = 0.0;
        for slug in platforms {
            let service = self.service(slug);
            let earning = self.earned.get(slug).copied().unwrap_or_default();
            let draw = fleet.get(slug).copied().unwrap_or_default();
            let power = draw.resolve(self, slug, service, check_external);
            missing_cpu |= power.missing_miner_cpu;
            let gross = earning
                .usd
                .filter(|_| earning.measured || !(power.device || service.accrued));
            let watts = power.watts;
            let attributable = power.source == Some("entered") || watts.is_some_and(|w| w >= 5.0);
            let break_even = gross
                .zip(watts)
                .filter(|&(_, w)| earning.measured && attributable && w > 0.0)
                .map(|(g, w)| round4(g / (w / 1000.0 * hours)));
            let cost = converted
                .filter(|p| *p > 0.0)
                .zip(watts)
                .map(|(p, w)| energy_cost(w, hours, p));
            let net = gross.zip(cost).map(|(g, c)| g - c);
            let negative = net.is_some_and(|n| n < 0.0);
            if negative {
                negative_services.push(slug.to_owned());
            }
            if let Some(g) = gross {
                gross_sum += g;
            } else {
                gross_unknown_for.push(slug.to_owned());
            }
            if let Some(c) = cost {
                cost_sum += c;
            } else {
                cost_unknown_for.push(slug.to_owned());
            }
            if let Some(n) = net {
                net_sum += n;
            }
            services.push(Row {
                platform: slug.to_owned(),
                gross: gross.map(round4),
                cost: cost.map(round4),
                net: net.map(round4),
                negative,
                cost_quality: if cost.is_some() {
                    "estimated"
                } else {
                    "unknown"
                },
                cost_attributable: attributable,
                watts,
                watts_source: power.source,
                unmetered: draw.unmetered && !draw.metered,
                gross_basis: if service.accrued { "accrued" } else { "earned" },
                break_even_price_per_kwh: break_even,
            });
        }
        let price_per_kwh = converted.filter(|p| {
            *p > 0.0 && (!watts_unavailable || services.iter().any(|r| r.watts.is_some()))
        });
        let empty = services.is_empty();
        let cost_known =
            price_per_kwh.is_some() && (empty || cost_unknown_for.len() < services.len());
        let gross_known = empty || gross_unknown_for.len() < services.len();
        let net_known =
            price_per_kwh.is_some() && (empty || services.iter().any(|r| r.net.is_some()));
        let cost_unavailable_reason = if fx_unavailable {
            Some(format!(
                "Your tariff is in {currency} and earnings are recorded in USD. No {currency}-to-USD rate is available right now, so a net figure would be two different currencies subtracted from each other."
            ))
        } else if watts_unavailable {
            Some("CashPilotClub could not reach its workers. Costs that need worker readings are unknown, not zero.".into())
        } else if missing_cpu {
            Some("A running miner has no CPU reading, so its electricity cost is unknown.".into())
        } else {
            None
        };
        Report {
            currency: "USD",
            price_per_kwh,
            cost_known,
            cost_unknown_for,
            gross_unknown_for,
            services,
            total_gross: gross_known.then(|| round4(gross_sum)),
            total_cost: cost_known.then(|| round4(cost_sum)),
            total_net: net_known.then(|| round4(net_sum)),
            negative_services,
            window_days,
            host_tdp_watts,
            watts_unavailable,
            fx_unavailable,
            tariff_currency: fx_unavailable.then(|| currency.to_owned()),
            cost_unavailable_reason,
        }
    }
}

/// 3.x `_tariff_currency(value) or "EUR"`.
pub fn tariff_currency(value: Option<&str>) -> String {
    let typed = value.unwrap_or("").trim();
    let code = match typed {
        "\u{20ac}" => "EUR".to_owned(),
        "\u{a3}" => "GBP".to_owned(),
        other => other.to_uppercase(),
    };
    if code.is_empty() {
        "EUR".to_owned()
    } else {
        code
    }
}
