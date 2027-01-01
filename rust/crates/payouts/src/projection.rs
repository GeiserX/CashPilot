use std::collections::BTreeMap;

use cashpilot_earnings::{CompactReport, Day, Report};

use super::{Cashout, Rates, Tier, cashout_eligibility, rounded};

pub const MIN_DAYS_FOR_PROJECTION: usize = 3;
pub const MAX_PROJECTION_DAYS: f64 = 365.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct Point {
    /// Missing or unparseable dates use None.
    pub day: Option<Day>,
    pub balance: Option<f64>,
    pub earned: Option<f64>,
}

/// One account-tagged, currency-tagged reading for §7 #51 multi-account and
/// mixed-currency daily rate calculation (`app/database.py:7342-7382`, `app/payouts.py:288-320`).
#[derive(Clone, Debug, PartialEq)]
pub struct SeriesPoint {
    pub day: Option<Day>,
    pub source: String,
    pub account_id: Option<String>,
    pub currency: String,
    pub balance: Option<f64>,
    pub earned: Option<f64>,
}

/// Account-aware and currency-safe daily rate (§7 #51):
/// - computes each series `(source, account_id)` step independently so two accounts
///   under the same or different sources on the same day never interleave;
/// - skips any step where the currency changes;
/// - sums each `(day, currency)` bucket and divides positive gains by elapsed calendar days.
pub fn daily_rate_series(history: &[SeriesPoint]) -> Option<f64> {
    struct Bucket {
        day: Option<Day>,
        currency: String,
        gain: f64,
    }
    struct Prev {
        currency: String,
        balance: f64,
        earned: Option<f64>,
    }

    let mut prev_by_series: BTreeMap<(&str, Option<&str>), Prev> = BTreeMap::new();
    let mut bucket_index: BTreeMap<(Option<Day>, &str), usize> = BTreeMap::new();
    let mut buckets: Vec<Bucket> = Vec::new();

    for point in history {
        let Some(balance) = point.balance else {
            continue;
        };
        let series_key = (point.source.as_str(), point.account_id.as_deref());
        let step_gain = match prev_by_series.get(&series_key) {
            Some(prev) if prev.currency == point.currency => {
                let raw = match (prev.earned, point.earned) {
                    (Some(before), Some(after)) => after - before,
                    _ => balance - prev.balance,
                };
                raw.max(0.0)
            }
            _ => 0.0,
        };
        prev_by_series.insert(
            series_key,
            Prev {
                currency: point.currency.clone(),
                balance,
                earned: point.earned,
            },
        );
        let key = (point.day, point.currency.as_str());
        if let Some(&idx) = bucket_index.get(&key) {
            buckets[idx].gain += step_gain;
        } else {
            bucket_index.insert(key, buckets.len());
            buckets.push(Bucket {
                day: point.day,
                currency: point.currency.clone(),
                gain: step_gain,
            });
        }
    }

    if buckets.len() < MIN_DAYS_FOR_PROJECTION {
        return None;
    }

    let mut gained = 0.0;
    for pair in buckets.windows(2) {
        if pair[0].currency != pair[1].currency {
            continue;
        }
        if pair[1].gain > 0.0 {
            gained += pair[1].gain;
        }
    }

    let span = match (
        buckets.first().and_then(|p| p.day),
        buckets.last().and_then(|p| p.day),
    ) {
        (Some(a), Some(b)) => {
            let days = a.abs_diff(b);
            if days == 0 {
                return None;
            }
            days
        }
        _ => {
            let intervals = (buckets.len() - 1) as u64;
            if intervals == 0 {
                return None;
            }
            intervals
        }
    };
    Some(gained / span as f64)
}

/// Pinned single-series rule. Retain the order supplied by the caller.
pub fn daily_rate(history: &[Point]) -> Option<f64> {
    let mut points = history.iter().filter_map(|p| Some((p, p.balance?)));
    let (mut older, mut balance) = points.next()?;
    let first = older.day;
    let mut count = 1;
    let mut gained = 0.0;
    for (newer, next) in points {
        let step = match (older.earned, newer.earned) {
            (Some(before), Some(after)) => after - before,
            _ => next - balance,
        };
        gained += step.max(0.0);
        older = newer;
        balance = next;
        count += 1;
    }
    if count < MIN_DAYS_FOR_PROJECTION {
        return None;
    }
    let span = first
        .zip(older.day)
        .map(|(a, b)| a.abs_diff(b))
        .filter(|&days| days > 0)
        .unwrap_or((count - 1) as u64);
    Some(gained / span as f64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Reached,
    Projected,
    NotEnoughData,
    NotEarning,
    TooFar,
    NoThreshold,
    NoMinimumRequired,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reached => "reached",
            Self::Projected => "projected",
            Self::NotEnoughData => "not_enough_data",
            Self::NotEarning => "not_earning",
            Self::TooFar => "too_far",
            Self::NoThreshold => "no_threshold",
            Self::NoMinimumRequired => "no_minimum_required",
        }
    }
}

/// The UI supplies translations. For an uncertain tier use the provider's
/// cashout notes if present, falling back to the supplied message key.
#[derive(Clone, Debug, PartialEq)]
pub struct Projection {
    pub state: State,
    pub days: Option<f64>,
    pub remaining: Option<f64>,
    pub rate_per_day: Option<f64>,
    pub message_key: &'static str,
    pub threshold_text: Option<String>,
    pub rate_text: Option<String>,
    pub remaining_text: Option<String>,
    pub whole_days: Option<u16>,
}

// Python's :g displays six significant digits and switches to scientific
// notation outside the exponent range [-4, 6).
fn fiat_minimum(value: f64) -> String {
    let scientific = format!("{value:.5e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap();
    let exponent: i32 = exponent.parse().unwrap();
    let trim = |s: &str| s.trim_end_matches('0').trim_end_matches('.').to_owned();
    if !(-4..6).contains(&exponent) {
        format!("{}e{exponent:+03}", trim(mantissa))
    } else if exponent == 5 {
        format!("{value:.0}")
    } else {
        let places = (5 - exponent) as usize;
        trim(&format!("{value:.places$}"))
    }
}

/// Provide a native daily rate from daily_rate or the account-aware Report.
pub fn project(
    balance: Option<f64>,
    policy: Option<Cashout<'_>>,
    currency: &str,
    tier: Tier,
    rate: Option<f64>,
    rates: Rates<'_>,
) -> Projection {
    let mut out = Projection {
        state: State::NotEnoughData,
        days: None,
        remaining: None,
        rate_per_day: None,
        message_key: "app.claim.cannot_tell",
        threshold_text: None,
        remaining_text: None,
        rate_text: None,
        whole_days: None,
    };
    let Some(balance) = balance.filter(|b| b.is_finite()) else {
        return out;
    };
    let check = cashout_eligibility(Some(balance), policy, currency, tier, rates);
    let Some(minimum) = check.minimum else {
        out.state = State::NoThreshold;
        out.message_key = "payouts.service_does_not_publish_minimum";
        return out;
    };
    let fiat = rates.is_fiat(currency);
    out.threshold_text = Some(if fiat {
        fiat_minimum(minimum)
    } else {
        rates.format_amount(minimum, currency)
    });
    if minimum == 0.0 || check.eligible == Some(true) {
        out.days = Some(0.0);
        out.remaining = Some(0.0);
        if minimum == 0.0 {
            out.state = State::NoMinimumRequired;
            out.message_key = "payouts.service_has_no_minimum_whatever";
        } else {
            out.state = State::Reached;
            out.message_key = "payouts.you_have_reached_minimum_can";
        }
        return out;
    }
    if check.eligible.is_none() {
        return out;
    }
    if balance == minimum {
        out.message_key = "payouts.balance_must_exceed";
        return out;
    }
    let remaining = minimum - balance;
    out.remaining = Some(rounded(remaining, 12));
    out.remaining_text = Some(rates.format_amount(remaining, currency));
    let Some(rate) = rate.filter(|v| v.is_finite()) else {
        out.message_key = "payouts.go_there_not_enough_history";
        return out;
    };
    if rate <= 0.0 {
        out.state = State::NotEarning;
        out.message_key = "payouts.go_but_has_earned_nothing";
        return out;
    }
    out.rate_per_day = Some(rounded(rate, 12));
    out.rate_text = Some(if fiat {
        format!("{rate:.4}")
    } else {
        rates.format_amount(rate, currency)
    });
    let days = remaining / rate;
    if days > MAX_PROJECTION_DAYS {
        out.state = State::TooFar;
        out.message_key = "payouts.day_would_take_over_year";
    } else {
        out.state = State::Projected;
        out.message_key = "payouts.days_to_minimum";
        out.days = Some(rounded(days, 1));
        out.whole_days = Some(days.round_ties_even() as u16);
    }
    out
}

/// Inputs to the revised server progress card. A pooled holding can be used
/// for lifetime earnings but its rate cannot predict an individual cashout.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub current_balance: Option<f64>,
    pub currency: String,
    /// Present when the recent history identifies multiple current accounts.
    pub largest_balance: Option<f64>,
    pub daily_rate: Option<f64>,
}

impl Progress {
    /// Supply the inclusive start of the balance history window. As in
    /// get_balance_history, only recent history supplies a unit and a maximum.
    /// Recent history still decides whether there is a unit at all. When it
    /// has one and the holding has a single unit, that unit labels the
    /// balance, so a retired account's older unit never does.
    pub fn from_report(report: &Report, since: Day) -> Self {
        let held = &report.total.balances;
        let currency = report
            .days
            .range(since..)
            .rev()
            .find_map(|(_, day)| day.balances.keys().next_back())
            .map(|recent| match held.keys().next() {
                Some(unit) if held.len() == 1 => unit,
                _ => recent,
            })
            .cloned()
            .unwrap_or_default();
        let multiple = !currency.is_empty() && report.account_count > 1;
        Self {
            current_balance: report.latest(None),
            largest_balance: if multiple {
                report.largest.values().copied().reduce(f64::max)
            } else {
                None
            },
            daily_rate: if multiple {
                None
            } else {
                report.daily_rate(&currency, since)
            },
            currency,
        }
    }

    /// Mirror of [`Progress::from_report`] over a cached [`CompactReport`].
    pub fn from_compact_report(report: &CompactReport, since: Day) -> Self {
        let held = &report.total.balances;
        let currency = report
            .recent_currency(since)
            .map(|recent| match held.keys().next() {
                Some(unit) if held.len() == 1 => unit.as_str(),
                _ => recent,
            })
            .unwrap_or_default()
            .to_owned();
        let multiple = !currency.is_empty() && report.account_count > 1;
        Self {
            current_balance: report.latest(None),
            largest_balance: if multiple {
                report.largest.values().copied().reduce(f64::max)
            } else {
                None
            },
            daily_rate: if multiple {
                None
            } else {
                report.daily_rate(&currency, since)
            },
            currency,
        }
    }

    /// A mixed-unit holding has no single headline or projection balance.
    pub fn projection_balance(&self) -> Option<f64> {
        self.current_balance
            .map(|total| self.largest_balance.unwrap_or(total))
    }

    pub fn project(&self, policy: Cashout<'_>, tier: Tier, rates: Rates<'_>) -> Projection {
        project(
            Some(self.projection_balance().unwrap_or_default()),
            Some(policy),
            &policy.payout_currency(&self.currency),
            tier,
            if self.largest_balance.is_some() {
                None
            } else {
                self.daily_rate
            },
            rates,
        )
    }
}

/// Account-mapped variant. Multiple accounts cannot pool their balances to
/// qualify for a payout. The native rate is the report's provider-wide rate.
pub fn project_report(
    report: &Report,
    since: Day,
    policy: Option<Cashout<'_>>,
    currency: &str,
    tier: Tier,
    rates: Rates<'_>,
) -> Projection {
    let unit = currency.trim().to_uppercase();
    project(
        report.largest.get(&unit).copied(),
        policy,
        &unit,
        tier,
        report.daily_rate(&unit, since),
        rates,
    )
}
