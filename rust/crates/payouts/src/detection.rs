use super::{Cashout, Rates, Tier, rounded};

// Subtract the decimal spellings before converting back to binary. For example,
// subtracting a small threshold from a large balance in binary loses small units.
fn decimal_difference(previous: f64, current: f64) -> Option<f64> {
    fn parts(value: f64) -> Option<(i128, u32)> {
        let text = value.to_string();
        let scale = text
            .split_once('.')
            .map_or(0, |(_, frac)| frac.len() as u32);
        Some((text.replace('.', "").parse().ok()?, scale))
    }

    let (old, a) = parts(previous)?;
    let (new, b) = parts(current)?;
    let scale = a.max(b);
    let old = old.checked_mul(10_i128.checked_pow(scale - a)?)?;
    let new = new.checked_mul(10_i128.checked_pow(scale - b)?)?;
    let difference = new.checked_sub(old)?;
    format!("{difference}e-{scale}").parse().ok()
}

pub fn balance_change(previous: f64, current: f64) -> f64 {
    if !previous.is_finite() || !current.is_finite() {
        return current - previous;
    }
    rounded(
        decimal_difference(previous, current).unwrap_or(current - previous),
        12,
    )
}

fn probable_amount(previous: f64, current: f64, threshold: f64) -> Option<f64> {
    if !threshold.is_finite() || threshold <= 0.0 {
        return None;
    }
    // An exclusive cashout cutoff is inclusive for a probable drop.
    let amount = -balance_change(previous, current);
    (amount.is_finite() && amount >= threshold).then_some(amount)
}

pub fn looks_like_payout(previous: f64, current: f64, threshold: Option<f64>) -> bool {
    threshold
        .and_then(|minimum| probable_amount(previous, current, minimum))
        .is_some()
}

/// A question for a human. This type has no way to represent confirmed income.
#[derive(Clone, Debug, PartialEq)]
pub struct Probable {
    pub amount: f64,
    pub threshold: f64,
    /// Interpolation values for alert.payout.reason.
    pub amount_text: String,
    pub threshold_text: String,
}

/// Compare readings from the same account and unit only. A collector threshold
/// replaces the catalog even when zero. The pinned detector uses the later
/// catalog tier as written, without the conversion used for eligibility.
pub fn detect(
    previous: Option<f64>,
    current: f64,
    policy: Option<Cashout<'_>>,
    currency: &str,
    reported: Option<f64>,
    rates: Rates<'_>,
) -> Option<Probable> {
    let (threshold, unit) = match reported {
        Some(value) => (value, currency),
        None => {
            let cashout = policy?;
            let declared = cashout.currency.trim();
            (
                cashout.min_payout(Tier::AfterFirst)?,
                if declared.is_empty() {
                    currency
                } else {
                    declared
                },
            )
        }
    };
    let amount = probable_amount(previous?, current, threshold)?;
    Some(Probable {
        amount,
        threshold,
        amount_text: rates.format_amount(amount, currency),
        threshold_text: rates.format_amount(threshold, unit),
    })
}
