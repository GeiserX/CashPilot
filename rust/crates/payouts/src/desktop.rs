//! Desktop ledger rules at 26eaf87a. Desktop has no automatic detection.
use super::{Cashout, Payout, Rates, Tier, Totals, lifetime};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Progress {
    pub minimum: Option<f64>,
    pub comparable: bool,
    pub eligible: bool,
    pub percent: f64,
}

/// A manual ledger entry cannot prove a prior payment on this account.
/// Desktop compares matching units directly and does not convert thresholds.
pub fn progress(balance: Option<f64>, currency: &str, cashout: Cashout<'_>) -> Progress {
    let minimum = cashout.min_payout(Tier::FirstOrUnknown);
    let mut result = Progress {
        minimum,
        ..Progress::default()
    };
    let Some(balance) = balance.filter(|v| v.is_finite()) else {
        return result;
    };
    if currency != cashout.currency {
        return result;
    }
    let threshold = minimum.unwrap_or_default();
    let reached = cashout.meets(balance, threshold);
    if !reached
        && cashout
            .min_after_first
            .is_some_and(|later| later > 0.0 && cashout.meets(balance, later))
    {
        return result;
    }
    result.comparable = true;
    if threshold > 0.0 {
        result.eligible = reached;
        result.percent = (balance / threshold * 100.0).clamp(0.0, 100.0);
    }
    result
}

/// None means an unreadable ledger. An empty slice is a successful read.
/// Desktop uses the stored quote even for USD and converts each priced row
/// into the display currency before summing.
pub fn totals(
    balance: Option<f64>,
    ledger: Option<&[Payout<'_>]>,
    display_currency: &str,
    rates: Rates<'_>,
) -> Totals {
    lifetime::totals(balance, ledger, rates.fiat(display_currency), false)
}
