use super::{Cashout, rounded};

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
