//! Pure payout rules. The caller supplies an account-scoped history, catalog
//! policy, rates and calendar day. No clock, ledger writes or provider access.

pub mod desktop;
mod detection;
mod lifetime;
pub mod manual;
mod projection;

pub use detection::{Probable, balance_change, detect, looks_like_payout};
pub use lifetime::{
    CashoutEntry, Holding, Lifetime, Payout, Totals, balance_usd_rate, discontinued_balance,
    discontinued_balances, lifetime_earned, server_totals, utc_day,
};
pub use projection::{
    MAX_PROJECTION_DAYS, MIN_DAYS_FOR_PROJECTION, Point, Progress, Projection, SeriesPoint, State,
    daily_rate, daily_rate_series, project, project_report,
};

/// Rates from one snapshot. Fiat is quoted in units per dollar, tokens in
/// dollars per unit. Supply only fresh quotes when preparing a Desktop entry.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rates<'a> {
    pub fiat_per_usd: &'a [(&'a str, f64)],
    pub usd_per_token: &'a [(&'a str, f64)],
}

fn quote(table: &[(&str, f64)], code: &str) -> Option<f64> {
    table
        .iter()
        .find(|(unit, _)| unit.eq_ignore_ascii_case(code))
        .map(|&(_, rate)| rate)
        .filter(|rate| rate.is_finite() && *rate > 0.0)
}

fn token_quote(table: &[(&str, f64)], code: &str) -> Option<f64> {
    table
        .iter()
        .find(|(unit, _)| unit.eq_ignore_ascii_case(code))
        .map(|&(_, rate)| rate)
        .filter(|rate| rate.is_finite())
}

impl Rates<'_> {
    fn fiat(&self, currency: &str) -> Option<f64> {
        if currency.eq_ignore_ascii_case("USD") {
            Some(1.0)
        } else {
            quote(self.fiat_per_usd, currency)
        }
    }

    fn to_usd(self, value: f64, currency: &str) -> Option<f64> {
        let result = if currency.eq_ignore_ascii_case("USD") {
            value
        } else if let Some(rate) = token_quote(self.usd_per_token, currency) {
            value * rate
        } else {
            value / self.fiat(currency)?
        };
        result.is_finite().then_some(result)
    }

    fn is_fiat(self, currency: &str) -> bool {
        currency.is_empty() || self.fiat(currency.trim()).is_some()
    }

    /// The empty currency uses the dashboard's USD default.
    pub fn format_amount(self, value: f64, currency: &str) -> String {
        if !value.is_finite() {
            return format!("{value:.2}");
        }
        if self.is_fiat(currency) {
            let places = cashpilot_pricing::fiat_decimals(currency);
            return format!("{value:.places$}");
        }
        let places = if value == 0.0 {
            8
        } else {
            (7.0 - value.abs().log10().floor()).clamp(8.0, 12.0) as usize
        };
        let mut text = format!("{value:.places$}");
        let keep = text.find('.').unwrap() + 3;
        while text.len() > keep && text.ends_with('0') {
            text.pop();
        }
        text
    }
}

/// One service's cashout section. Pass None for a missing or empty section.
/// Preserve a declared minimum of zero when adapting catalog data.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cashout<'a> {
    pub min_amount: Option<f64>,
    pub min_after_first: Option<f64>,
    pub min_exclusive: bool,
    pub currency: &'a str,
    pub currency_aliases: &'a [&'a str],
    pub prefer_payout_currency: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tier {
    #[default]
    FirstOrUnknown,
    AfterFirst,
}

impl Tier {
    /// Server detection timestamps for confirmed payouts on this account.
    /// Equal timestamps do not establish order. Manual Desktop rows don't
    /// supply this evidence. Use the same time unit for both arguments.
    pub fn from_confirmed(account_since: Option<i64>, detected: &[i64]) -> Self {
        if account_since.is_some_and(|since| detected.iter().any(|&at| at > since)) {
            Self::AfterFirst
        } else {
            Self::FirstOrUnknown
        }
    }
}

impl Cashout<'_> {
    pub fn min_payout(self, tier: Tier) -> Option<f64> {
        match tier {
            Tier::FirstOrUnknown => self.min_amount,
            Tier::AfterFirst => self.min_after_first.or(self.min_amount),
        }
        .filter(|v| v.is_finite() && *v >= 0.0)
    }

    /// Alias changes only the ticker. Preserve the original quantity and FX.
    pub fn payout_currency(self, currency: &str) -> String {
        if !self.currency.trim().is_empty()
            && self
                .currency_aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(currency))
        {
            self.currency.trim().to_uppercase()
        } else {
            currency.to_owned()
        }
    }

    pub fn min_payout_in(self, currency: &str, tier: Tier, rates: Rates<'_>) -> Option<f64> {
        let minimum = self.min_payout(tier)?;
        let source = self.currency.trim();
        let target = currency.trim();
        if minimum == 0.0
            || source.is_empty()
            || target.is_empty()
            || source.eq_ignore_ascii_case(target)
        {
            return Some(minimum);
        }
        let converted = rates.to_usd(minimum, source)? / rates.to_usd(1.0, target)?;
        converted.is_finite().then_some(converted)
    }

    fn meets(self, balance: f64, minimum: f64) -> bool {
        if self.min_exclusive {
            balance > minimum
        } else {
            balance >= minimum
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Eligibility {
    pub eligible: Option<bool>,
    pub minimum: Option<f64>,
}

pub fn cashout_eligibility(
    balance: Option<f64>,
    policy: Option<Cashout<'_>>,
    currency: &str,
    tier: Tier,
    rates: Rates<'_>,
) -> Eligibility {
    let Some(cashout) = policy else {
        return Eligibility {
            eligible: Some(false),
            minimum: None,
        };
    };
    let minimum = cashout.min_payout_in(currency, tier, rates);
    let eligible =
        balance
            .filter(|v| v.is_finite())
            .zip(minimum)
            .and_then(|(balance, threshold)| {
                if balance > 0.0 && cashout.meets(balance, threshold) {
                    Some(true)
                } else if tier == Tier::FirstOrUnknown
                    && cashout.min_after_first.is_some()
                    && cashout
                        .min_payout_in(currency, Tier::AfterFirst, rates)
                        .is_some_and(|later| cashout.meets(balance, later))
                {
                    None
                } else {
                    Some(false)
                }
            });
    Eligibility { eligible, minimum }
}

// Decimal formatting rounds ties to even, like Python round(value, places).
// Scaling the binary float first can move values across a half-way boundary.
fn rounded(value: f64, places: usize) -> f64 {
    format!("{value:.places$}").parse().unwrap()
}
