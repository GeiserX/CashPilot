//! Read-only dashboard payload for local IPC and web hosts.
//! The host supplies pricing and joins the service inventory to current readings.
use cashpilot_earnings::Report;
use serde::{Deserialize, Serialize};

#[cfg(feature = "view")]
pub mod view;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Dashboard {
    /// None while the valuation is unavailable. An empty history is explicit.
    pub summary: Option<Summary>,
    pub services: Vec<NativeRow>,
    /// Host-ordered daily gains, oldest first. Empty when unavailable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub daily: Vec<DailyPoint>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DailyPoint {
    /// Display label supplied by the host, for example "Jan 02".
    pub date: String,
    /// Finite, nonnegative gain in the summary's display currency.
    pub amount: f64,
}

/// Current balance before bonus adjustments. Ignore lifetime and adjusted fields
/// in legacy responses. New producers should set both flags explicitly.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Summary {
    pub total: Option<f64>,
    #[serde(alias = "display_currency")]
    pub display_currency: Option<String>,
    #[serde(alias = "has_readings")]
    pub has_readings: Option<bool>,
    #[serde(alias = "total_known")]
    pub total_known: Option<bool>,
    #[serde(alias = "rates_stale")]
    pub rates_stale: bool,
    #[serde(alias = "unpriced_platforms")]
    pub unpriced_platforms: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Valuation {
    NoReadings,
    Unpriced,
    Partial(f64),
    Priced(f64),
}

impl Summary {
    pub fn currency(&self) -> &str {
        unit(self.display_currency.as_deref())
    }

    pub fn valuation(&self) -> Valuation {
        if self.has_readings == Some(false) {
            return Valuation::NoReadings;
        }
        let Some(total) = self.total.filter(|n| n.is_finite()) else {
            return Valuation::Unpriced;
        };
        let omitted = !self.unpriced_platforms.is_empty();
        // Desktop requires totalKnown. The legacy web endpoint supplies
        // has_readings instead. Its zero with omissions may have no priced
        // contributors at all. Only an explicit known flag resolves that tie.
        let known = self
            .total_known
            .unwrap_or(self.has_readings == Some(true) && (!omitted || total != 0.0));
        if !known {
            Valuation::Unpriced
        } else if omitted || self.rates_stale {
            Valuation::Partial(total)
        } else {
            Valuation::Priced(total)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    #[serde(alias = "exited", alias = "dead")]
    Stopped,
    #[serde(alias = "external")]
    Elsewhere,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NativeRow {
    pub name: String,
    #[serde(default)]
    pub status: Status,
    /// The latest valid reading in its own unit, or None if unavailable.
    pub balance: Option<f64>,
    pub currency: Option<String>,
}

impl NativeRow {
    pub fn unit(&self) -> &str {
        unit(self.currency.as_deref())
    }

    /// Keep one row per current unit, including points. Preserve the inventory
    /// row when there is no reading. USD accruals cannot value current holdings.
    pub fn from_report(name: &str, status: Status, report: &Report) -> Vec<Self> {
        let balances = &report.total.balances;
        if balances.is_empty() {
            return vec![Self {
                name: name.to_owned(),
                status,
                balance: None,
                currency: None,
            }];
        }
        balances
            .iter()
            .map(|(currency, &value)| Self {
                name: name.to_owned(),
                status,
                balance: value.is_finite().then_some(value),
                currency: Some(currency.clone()),
            })
            .collect()
    }
}

fn unit(currency: Option<&str>) -> &str {
    currency
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("USD")
}
