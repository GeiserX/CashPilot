//! Offline valuation of current holdings. The caller owns every snapshot,
//! including its UTC timestamps. No provider, wall clock or ledger writes.

pub mod currencies;
pub use currencies::{
    ISO4217_FIAT, MAX_CARRY_FORWARD_DAYS, fiat_decimals, format_display_fiat, format_fiat_decimal,
    format_native_fiat, is_iso4217_fiat, is_valid_quote_date, is_valid_quote_series,
};

use std::collections::BTreeMap;

use cashpilot_dashboard::Summary;
use cashpilot_earnings::{Amounts, Report};

pub const STALE_AFTER_SECONDS: i64 = 30 * 60;

/// Supply uppercase currency codes. USD parity is intrinsic.
#[derive(Debug, Default, Clone)]
pub struct Rates {
    /// Native units per USD.
    pub fiat: Amounts,
    /// USD per token.
    pub crypto_usd: Amounts,
}

/// Times are Unix seconds, with None for a source that has never succeeded.
#[derive(Debug, Clone, Copy)]
pub enum Host<'a> {
    Server {
        fiat_updated: Option<i64>,
        crypto_updated: Option<i64>,
        /// USD per unit for the current holding only, keyed by platform then unit.
        /// Only for imported summaries without per-account close details.
        /// Ledger reports always use the selected accounts' own observations.
        recorded_usd: &'a BTreeMap<String, Amounts>,
    },
    Desktop {
        /// Last successful joint refresh.
        updated: Option<i64>,
        display: &'a str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Staleness {
    pub fiat: bool,
    pub crypto: bool,
}

impl Staleness {
    pub fn any(self) -> bool {
        self.fiat || self.crypto
    }
}

fn stale(now: i64, updated: Option<i64>) -> bool {
    updated.is_none_or(|time| now.saturating_sub(time) > STALE_AFTER_SECONDS)
}

impl Host<'_> {
    pub fn staleness(self, now: i64) -> Staleness {
        let (fiat, crypto) = match self {
            Self::Server {
                fiat_updated,
                crypto_updated,
                ..
            } => (fiat_updated, crypto_updated),
            Self::Desktop { updated, .. } => (updated, updated),
        };
        Staleness {
            fiat: stale(now, fiat),
            crypto: stale(now, crypto),
        }
    }
}

pub fn is_points(unit: &str) -> bool {
    unit.trim().eq_ignore_ascii_case("GRASS")
}

fn price(rates: &Amounts, unit: &str) -> Option<f64> {
    if is_points(unit) || unit.trim().is_empty() {
        return None;
    }
    rates
        .get(unit)
        .copied()
        .filter(|p| p.is_finite() && *p > 0.0)
}

fn finite(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

impl Rates {
    /// Cached prices remain usable for display during a refresh outage.
    pub fn to_usd(&self, amount: f64, unit: &str) -> Option<f64> {
        if unit == "USD" {
            return finite(amount);
        }
        if let Some(usd) = price(&self.crypto_usd, unit) {
            finite(amount * usd)
        } else {
            finite(amount / price(&self.fiat, unit)?)
        }
    }

    /// Server conversion, 3.x `exchange_rates.to_usd`: a token quote the server holds
    /// prices the amount whatever its sign, 0 included; only a non-finite quote is
    /// skipped. Fiat still needs a positive rate. [`Self::to_usd`] keeps the desktop
    /// rule, which prices with positive quotes only.
    pub fn server_to_usd(&self, amount: f64, unit: &str) -> Option<f64> {
        if unit != "USD"
            && !is_points(unit)
            && let Some(usd) = self.crypto_usd.get(unit).filter(|q| q.is_finite())
        {
            return finite(amount * usd);
        }
        self.to_usd(amount, unit)
    }

    /// Server classification follows the fiat table. A missing code denotes USD.
    pub fn is_fiat(&self, unit: Option<&str>) -> bool {
        let unit = unit.unwrap_or_default().trim().to_ascii_uppercase();
        unit.is_empty() || unit == "USD" || (!is_points(&unit) && self.fiat.contains_key(&unit))
    }

    /// Desktop accepts either a valid fiat quote or a valid token quote.
    pub fn convertible(&self, unit: &str) -> bool {
        unit == "USD"
            || price(&self.fiat, unit).is_some()
            || price(&self.crypto_usd, unit).is_some()
    }

    /// Server conversion has only fiat targets.
    pub fn from_usd(&self, usd: f64, unit: &str) -> Option<f64> {
        if unit == "USD" {
            return finite(usd);
        }
        finite(usd * price(&self.fiat, unit)?)
    }

    /// Desktop routes both legs through USD, even for equal units, and
    /// allows a token as the display currency.
    pub fn to_display(&self, amount: f64, unit: &str, display: &str) -> Option<f64> {
        let usd = self.to_usd(amount, unit)?;
        if display != "USD" && price(&self.fiat, display).is_none() {
            return finite(usd / price(&self.crypto_usd, display)?);
        }
        self.from_usd(usd, display)
    }

    /// Desktop's stricter rule for a new reading. Never stamp a stale price.
    pub fn fresh_usd_rate(&self, unit: &str, now: i64, updated: Option<i64>) -> Option<f64> {
        let unit = unit.trim().to_ascii_uppercase();
        if unit != "USD" && stale(now, updated) {
            return None;
        }
        self.to_usd(1.0, &unit)
    }

    /// Unrounded USD gauge for one platform. A recorded subtotal covers
    /// only accounts with prices. Omit the gauge if no unit could be valued.
    pub fn platform_usd(&self, report: &Report) -> Option<f64> {
        let total = report
            .total
            .balances
            .iter()
            .filter(|(unit, _)| !is_points(unit))
            .filter_map(|(unit, &balance)| {
                self.server_to_usd(balance, unit)
                    .or_else(|| report.recorded_value(unit)?.priced_usd.and_then(finite))
            })
            .reduce(|sum, value| sum + value)?;
        finite(total)
    }

    /// Current pre-bonus balance. Each platform appears once and its units
    /// are priced independently. Native rows remain available via
    /// [cashpilot_dashboard::NativeRow::from_report].
    pub fn summary(&self, reports: &BTreeMap<&str, &Report>, host: Host<'_>, now: i64) -> Summary {
        let age = host.staleness(now);
        let desktop = matches!(host, Host::Desktop { .. });
        let display = match host {
            Host::Desktop { display, .. } if !display.trim().is_empty() => display.trim(),
            _ => "USD",
        };

        let mut has_readings = false;
        let mut priced = false;
        let mut omissions = Vec::new();
        let mut rates_stale = desktop && age.any();
        let mut total = 0.0;
        // Server starts with the rounded sum of all current USD balances,
        // then rounds after EACH converted holding in platform order.
        if !desktop {
            let usd = reports.values().filter_map(|r| r.total.balances.get("USD"));
            total = cents(usd.filter(|v| v.is_finite()).sum());
        }
        for (&slug, report) in reports {
            let mut missing = false;
            for (unit, &amount) in &report.total.balances {
                has_readings = true;
                if is_points(unit) {
                    continue;
                }
                let converted = match host {
                    Host::Desktop { .. } => self.to_display(amount, unit, display),
                    Host::Server { .. } if unit == "USD" => {
                        // Already included in the USD subtotal.
                        priced |= amount.is_finite();
                        missing |= !amount.is_finite();
                        continue;
                    }
                    Host::Server { recorded_usd, .. } => {
                        if let Some(usd) = self.server_to_usd(amount, unit) {
                            rates_stale |=
                                if self.crypto_usd.get(unit).is_some_and(|q| q.is_finite()) {
                                    age.crypto
                                } else {
                                    age.fiat
                                };
                            Some(usd)
                        } else if let Some(recorded) = report.recorded_value(unit) {
                            missing |= recorded.missing_quote;
                            let subtotal = recorded.priced_usd.and_then(finite);
                            rates_stale |= subtotal.is_some();
                            subtotal
                        } else {
                            let stored =
                                recorded_usd.get(slug).and_then(|rates| price(rates, unit));
                            let fallback = stored.and_then(|rate| finite(amount * rate));
                            rates_stale |= fallback.is_some();
                            fallback
                        }
                    }
                };
                if let Some(value) = converted {
                    priced = true;
                    total += value;
                    if !desktop {
                        total = cents(total);
                    }
                } else {
                    missing = true;
                }
            }
            if missing {
                omissions.push(slug.to_owned());
            }
        }

        // Desktop regards an empty install as a known zero. The web host
        // explicitly distinguishes it from the first measured zero.
        let known =
            total.is_finite() && (priced || omissions.is_empty()) && (desktop || has_readings);
        Summary {
            total: known.then_some(total),
            display_currency: Some(display.to_owned()),
            has_readings: (!desktop).then_some(has_readings),
            total_known: Some(known),
            rates_stale: rates_stale || (desktop && !omissions.is_empty()),
            unpriced_platforms: omissions,
        }
    }
}

// As in Python round(value, 2), round the binary value directly to decimal
// with ties to even. Multiplying by 100 first changes cases such as 2.675.
fn cents(value: f64) -> f64 {
    format!("{value:.2}").parse().expect("formatted f64")
}
