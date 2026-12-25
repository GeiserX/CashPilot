use cashpilot_earnings::Day;

use super::{Cashout, rounded};

/// One cash-out row for discontinued-service balance adjustment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CashoutEntry<'a> {
    pub amount: f64,
    pub currency: &'a str,
    pub fx_rate_usd: Option<f64>,
    pub confirmed: bool,
    /// UTC date or timestamp of the cash-out (`detected_at` on server, `paid_on` on Desktop).
    pub paid_at: &'a str,
}

/// Parse a UTC calendar date or timestamp into UTC days since 1970-01-01.
pub fn utc_day(value: &str) -> Option<Day> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp().div_euclid(86_400));
    }
    if trimmed.len() > 10 && trimmed.as_bytes()[10] == b' ' {
        let mut normalized = trimmed.to_owned();
        normalized.replace_range(10..11, "T");
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&normalized) {
            return Some(dt.timestamp().div_euclid(86_400));
        }
    }
    for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
        if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(ndt.and_utc().timestamp().div_euclid(86_400));
        }
    }
    if trimmed.len() == 10
        && let Ok(date) = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
        && date.to_string() == trimmed
    {
        return date
            .and_hms_opt(0, 0, 0)
            .map(|ndt| ndt.and_utc().timestamp().div_euclid(86_400));
    }
    None
}

/// One currency holding of a service for discontinued cash-out allocation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Holding<'a> {
    pub currency: &'a str,
    pub balance: f64,
    /// Recorded USD per 1 unit of `currency` (takes precedence over live quote).
    pub recorded_fx_rate_usd: Option<f64>,
    /// Live USD per 1 unit of `currency` (used only when no recorded rate is stored).
    pub live_fx_rate_usd: Option<f64>,
}

const ZERO_EPSILON: f64 = 1e-9;

fn normalize_unit(currency: &str) -> &str {
    match currency.trim() {
        "" => "USD",
        unit => unit,
    }
}

/// USD per 1 unit of `currency`: recorded rate first, live rate only when none is stored.
pub fn balance_usd_rate(currency: &str, recorded: Option<f64>, live: Option<f64>) -> Option<f64> {
    if normalize_unit(currency).eq_ignore_ascii_case("USD") {
        return Some(1.0);
    }
    let valid = |r: Option<f64>| r.filter(|v| v.is_finite() && *v > 0.0);
    valid(recorded).or_else(|| valid(live))
}

/// Allocate confirmed cash-outs of a discontinued service across all of its currency holdings.
///
/// - Live services (`!discontinued`) and holdings with no applicable subtraction (including
///   negative or non-finite balances) are returned unchanged.
/// - Only confirmed cash-outs dated on a strictly later UTC day than `last_reading_day`
///   are allocated; same-day and earlier cash-outs are left alone.
/// - Each cash-out is allocated once per service: first to matching-currency holdings (no rate
///   needed), then any remainder to other-currency holdings in deterministic uppercase-currency
///   order using the cash-out's stored `fx_rate_usd` and `balance_usd_rate` (recorded first,
///   live fallback).
/// - When something was subtracted from a holding, the result clamps to `>= 0.0` and any
///   floating-point leftover below `1e-9` snaps to `0.0`.
/// - Node providers use net settlements instead of ledger rows; pass `&[]` for them.
pub fn discontinued_balances(
    holdings: &[Holding<'_>],
    last_reading_day: Day,
    discontinued: bool,
    payouts: &[CashoutEntry<'_>],
) -> Vec<f64> {
    let mut remaining: Vec<f64> = holdings.iter().map(|h| h.balance).collect();
    if !discontinued || holdings.is_empty() || payouts.is_empty() {
        return remaining;
    }
    let mut subtracted = vec![false; holdings.len()];
    let mut order: Vec<usize> = (0..holdings.len()).collect();
    order.sort_by(|&a, &b| {
        normalize_unit(holdings[a].currency)
            .to_ascii_uppercase()
            .cmp(&normalize_unit(holdings[b].currency).to_ascii_uppercase())
            .then_with(|| a.cmp(&b))
    });

    for row in payouts {
        if !row.confirmed || !row.amount.is_finite() || row.amount <= 0.0 {
            continue;
        }
        let Some(payout_day) = utc_day(row.paid_at) else {
            continue;
        };
        if payout_day <= last_reading_day {
            continue;
        }
        let pay_unit = normalize_unit(row.currency);
        let mut left = row.amount;

        // Pass 1: same-currency holdings (no rate needed).
        for &i in &order {
            if left <= 0.0 {
                break;
            }
            if !remaining[i].is_finite() || remaining[i] <= 0.0 {
                continue;
            }
            if normalize_unit(holdings[i].currency).eq_ignore_ascii_case(pay_unit) {
                let take = remaining[i].min(left);
                remaining[i] -= take;
                left -= take;
                subtracted[i] = true;
                if remaining[i] < ZERO_EPSILON {
                    remaining[i] = 0.0;
                }
                if left < ZERO_EPSILON {
                    left = 0.0;
                }
            }
        }

        // Pass 2: remainder to other-currency holdings in deterministic order.
        if left > 0.0 {
            let pay_usd_rate = if pay_unit.eq_ignore_ascii_case("USD") {
                match row.fx_rate_usd {
                    Some(r) if r.is_finite() && r > 0.0 => Some(r),
                    Some(_) => None,
                    None => Some(1.0),
                }
            } else {
                row.fx_rate_usd.filter(|r| r.is_finite() && *r > 0.0)
            };
            let Some(pay_rate) = pay_usd_rate else {
                continue;
            };
            let mut left_usd = left * pay_rate;
            if !left_usd.is_finite() || left_usd <= 0.0 {
                continue;
            }
            for &i in &order {
                if left_usd <= 0.0 {
                    break;
                }
                if !remaining[i].is_finite() || remaining[i] <= 0.0 {
                    continue;
                }
                let h = holdings[i];
                if normalize_unit(h.currency).eq_ignore_ascii_case(pay_unit) {
                    continue;
                }
                let Some(bal_rate) =
                    balance_usd_rate(h.currency, h.recorded_fx_rate_usd, h.live_fx_rate_usd)
                else {
                    continue;
                };
                let deduction = left_usd / bal_rate;
                if !deduction.is_finite() || deduction <= 0.0 {
                    continue;
                }
                let take = remaining[i].min(deduction);
                remaining[i] -= take;
                subtracted[i] = true;
                if remaining[i] < ZERO_EPSILON {
                    remaining[i] = 0.0;
                }
                left_usd -= take * bal_rate;
                if left_usd < ZERO_EPSILON {
                    left_usd = 0.0;
                }
            }
        }
    }

    for (rem, did_sub) in remaining.iter_mut().zip(subtracted) {
        if did_sub {
            *rem = rem.max(0.0);
            if *rem < ZERO_EPSILON {
                *rem = 0.0;
            }
        }
    }
    remaining
}

/// Remaining balance of a single-currency holding after confirmed cash-outs of a discontinued
/// service. Thin wrapper around [`discontinued_balances`].
pub fn discontinued_balance(
    balance: f64,
    balance_currency: &str,
    balance_fx_rate_usd: Option<f64>,
    last_reading_day: Day,
    discontinued: bool,
    payouts: &[CashoutEntry<'_>],
) -> f64 {
    discontinued_balances(
        &[Holding {
            currency: balance_currency,
            balance,
            recorded_fx_rate_usd: balance_fx_rate_usd,
            live_fx_rate_usd: None,
        }],
        last_reading_day,
        discontinued,
        payouts,
    )[0]
}

/// Ledger input. Use confirmed=true for a manually entered Desktop payout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Payout<'a> {
    pub amount: f64,
    pub currency: &'a str,
    pub fx_rate_usd: Option<f64>,
    pub confirmed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Lifetime {
    pub earned: Option<f64>,
    pub confirmed_count: usize,
}

/// One provider's native progress card. Count confirmed payouts in the
/// balance unit. A node's cumulative total already includes settlements.
pub fn lifetime_earned(
    balance: Option<f64>,
    currency: &str,
    policy: Cashout<'_>,
    payouts: &[Payout<'_>],
    node_lifetime: Option<f64>,
) -> Lifetime {
    let unit = policy.payout_currency(currency);
    let separate = policy.prefer_payout_currency
        && !policy.currency.trim().is_empty()
        && !unit.eq_ignore_ascii_case(policy.currency.trim());
    let mut total = balance.unwrap_or_default();
    let mut confirmed_count = 0;
    for row in payouts.iter().filter(|p| p.confirmed) {
        let code = if row.currency.is_empty() {
            "USD"
        } else {
            row.currency
        };
        if separate || unit.is_empty() || policy.payout_currency(code).eq_ignore_ascii_case(&unit) {
            confirmed_count += 1;
            total += row.amount;
        }
    }
    let known = !separate && (balance.is_some() || confirmed_count > 0);
    Lifetime {
        earned: node_lifetime
            .or_else(|| known.then(|| rounded(total, 12)))
            .filter(|v| v.is_finite()),
        confirmed_count,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Totals {
    pub paid_out: Option<f64>,
    pub earned_all_time: Option<f64>,
    pub unpriced_payouts: usize,
}

/// Server USD dashboard. Supply the displayed balance after bonus deductions.
/// For node providers substitute their net settlements for ledger rows before
/// calling, so that legacy confirmations do not count a settlement twice.
pub fn server_totals(balance: Option<f64>, ledger: Option<&[Payout<'_>]>) -> Totals {
    let mut result = totals(balance, ledger, Some(1.0), true);
    result.paid_out = result.paid_out.map(|v| rounded(v, 2));
    result.earned_all_time = result.earned_all_time.map(|v| rounded(v, 2));
    result
}

pub(super) fn totals(
    balance: Option<f64>,
    ledger: Option<&[Payout<'_>]>,
    display_per_usd: Option<f64>,
    usd_parity: bool,
) -> Totals {
    let Some(rows) = ledger else {
        return Totals::default();
    };
    let mut paid = Some(0.0);
    let mut unpriced = 0;
    for row in rows.iter().filter(|p| p.confirmed) {
        let rate = if usd_parity && row.currency == "USD" {
            Some(1.0)
        } else {
            row.fx_rate_usd
        };
        let Some(rate) = rate else {
            unpriced += 1;
            continue;
        };
        // Keep scanning confirmed rows even when the total cannot be valued.
        paid = paid
            .zip(display_per_usd)
            .map(|(sum, display)| sum + row.amount * rate * display)
            .filter(|sum| sum.is_finite());
    }
    Totals {
        paid_out: paid,
        earned_all_time: balance
            .zip(paid)
            .map(|(b, sum)| b + sum)
            .filter(|v| v.is_finite()),
        unpriced_payouts: unpriced,
    }
}
