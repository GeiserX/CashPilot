use super::View;
use axum::{
    Json,
    response::{IntoResponse, Response},
};
use cashpilot_earnings::{Amounts, Day, Ledger, Reading, Stream};
use cashpilot_payouts::{
    Cashout, Payout, Rates as PayoutRates, Tier, cashout_eligibility, server_totals,
};
use cashpilot_pricing::{Rates, is_points};
use chrono::{DateTime, Datelike, NaiveDate};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Synthetic service metadata. Supply the translated notes and the tier for
/// the current account. An absent cashout section differs from an unknown minimum.
#[derive(Clone, Copy, Default)]
pub struct Service<'a> {
    pub name: Option<&'a str>,
    pub signup_bonus: Option<&'a str>,
    pub cashout: Option<Cashout<'a>>,
    pub tier: Tier,
    pub method: Option<&'a str>,
    pub dashboard_url: &'a str,
    pub notes: &'a str,
}

/// Values from the same observation as the daily closes. Missing worker and
/// payout observations are unknown. A successful empty payout read is Some(&[]).
#[derive(Default)]
pub struct Context<'a> {
    pub services: BTreeMap<String, Service<'a>>,
    pub rates: Rates,
    pub active_services: Option<usize>,
    /// Substitute net node settlements for overlapping confirmations upstream.
    pub payouts: Option<&'a [Payout<'a>]>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SnapshotError {
    TaggedAccount,
    DuplicateClose,
    InvalidDate,
    InvalidReading,
}

#[derive(Serialize)]
struct HistoryRow {
    #[serde(skip)]
    day: Day,
    date: String,
    platform: String,
    balance: f64,
    currency: String,
}

/// Ready-to-serve immutable projections. Construction does all ledger replay
/// and cashout comparisons outside the request path.
pub struct Snapshot {
    summary: Value,
    per_day: BTreeMap<Day, f64>,
    breakdown: Vec<Value>,
    history: Vec<HistoryRow>,
}

fn date(day: Day) -> Option<NaiveDate> {
    DateTime::from_timestamp(day.checked_mul(86_400)?, 0).map(|utc| utc.date_naive())
}

// Decimal rounding on the original binary value, as in Python round().
fn rounded(value: f64, places: usize) -> f64 {
    format!("{value:.places$}").parse().expect("formatted f64")
}

fn quotes(amounts: &Amounts) -> Vec<(&str, f64)> {
    amounts
        .iter()
        .map(|(unit, &price)| (unit.as_str(), price))
        .collect()
}

impl Service<'_> {
    fn bonus(self) -> f64 {
        self.signup_bonus
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|n| n.is_finite())
            .unwrap_or_default()
    }

    fn entry(
        self,
        slug: &str,
        row: &Reading,
        previous: f64,
        updated: &str,
        rates: PayoutRates<'_>,
    ) -> Value {
        let check = cashout_eligibility(
            Some(row.balance),
            self.cashout,
            &row.currency,
            self.tier,
            rates,
        );
        let policy = self.cashout.unwrap_or_default();
        let unit = policy.currency.trim().to_ascii_uppercase();
        let bonus = self.bonus();
        json!({
            "platform": slug,
            "name": self.name.unwrap_or(slug),
            "balance": rounded(row.balance, 12),
            "balance_adjusted": rounded((row.balance - bonus).max(0.0), 12),
            "signup_bonus": rounded(bonus, 12),
            "currency": row.currency,
            "last_updated": updated,
            "delta": rounded(row.balance - previous, 12),
            "cashout": {
                "eligible": check.eligible,
                "min_amount": policy.min_payout(self.tier),
                "min_amount_exclusive": policy.min_exclusive,
                "min_amount_comparable": check.minimum,
                "min_amount_currency": (!unit.is_empty()).then_some(unit),
                "method": self.method.unwrap_or("redirect"),
                "dashboard_url": self.dashboard_url,
                "notes": self.notes,
            }
        })
    }
}

type Closes<'a> = BTreeMap<Day, Vec<&'a Reading>>;

// The dashboard SQL selects the last USD date independently from the last
// reading and joins *all* USD rows on that date. Keep this legacy behavior
// confined to the gross headline. Adjusted totals use one row per platform.
fn latest_usd(rows: &Closes<'_>) -> f64 {
    rows.values()
        .rev()
        .find_map(|day| {
            let mut usd = day
                .iter()
                .filter(|r| r.currency == "USD")
                .map(|r| r.balance);
            usd.next().map(|first| usd.fold(first, |sum, n| sum + n))
        })
        .unwrap_or_default()
}

impl Snapshot {
    /// Supply one untagged close per platform, source and UTC day, in ascending
    /// database ID order within ties. The input is borrowed only during replay.
    pub fn new(rows: &[(Stream, Reading)], context: Context<'_>) -> Result<Self, SnapshotError> {
        let mut ledger = Ledger::default();
        let mut seen = BTreeSet::new();
        let mut platforms: BTreeMap<&str, Closes<'_>> = BTreeMap::new();
        let mut history = Vec::with_capacity(rows.len());
        for (stream, row) in rows {
            if stream.account_id().is_some() {
                return Err(SnapshotError::TaggedAccount);
            }
            if !seen.insert((stream, row.day)) {
                return Err(SnapshotError::DuplicateClose);
            }
            let day = date(row.day).ok_or(SnapshotError::InvalidDate)?;
            if !(1..=9999).contains(&day.year()) {
                return Err(SnapshotError::InvalidDate);
            }
            ledger
                .upsert(stream, row.clone())
                .map_err(|_| SnapshotError::InvalidReading)?;
            platforms
                .entry(stream.platform())
                .or_default()
                .entry(row.day)
                .or_default()
                .push(row);
            history.push(HistoryRow {
                day: row.day,
                date: day.to_string(),
                platform: stream.platform().to_owned(),
                balance: row.balance,
                currency: row.currency.clone(),
            });
        }
        // The pinned date-index scan walks backwards. A stable sort keeps
        // descending row IDs within a single date and platform.
        history.reverse();
        history.sort_by(|a, b| b.day.cmp(&a.day).then_with(|| a.platform.cmp(&b.platform)));

        let fiat = quotes(&context.rates.fiat);
        let tokens = quotes(&context.rates.crypto_usd);
        let payout_rates = PayoutRates {
            fiat_per_usd: &fiat,
            usd_per_token: &tokens,
        };
        let mut total = rounded(platforms.values().map(latest_usd).sum(), 2);
        let mut total_adjusted = 0.0;
        let mut total_bonus = 0.0;
        let mut unpriced = Vec::new();
        let mut per_day = BTreeMap::new();
        let mut breakdown = Vec::new();
        for (slug, closes) in platforms {
            // The chart and both time windows use the same priced steps.
            for (day, figures) in ledger.report(slug, Day::MAX).days {
                if let Some(gain) = figures.accrued_usd {
                    *per_day.entry(day).or_insert(0.0) += gain;
                }
            }

            let service = context.services.get(slug).copied().unwrap_or_default();
            let mut days = closes.iter().rev();
            let (&day, latest) = days.next().expect("populated platform");
            let updated = date(day).expect("validated day").to_string();
            // get_earnings_per_service joins each latest row to each previous
            // row. The signed native delta is independent of chart accruals.
            // SQLite's covering index for the previous-day join visits the
            // prior balances in ascending order within each platform.
            let mut previous = match days.next() {
                Some((_, rows)) => rows.iter().map(|row| row.balance).collect::<Vec<_>>(),
                None => vec![0.0],
            };
            previous.sort_unstable_by(f64::total_cmp);
            for row in latest {
                for &before in &previous {
                    breakdown.push((
                        row.balance,
                        service.entry(slug, row, before, &updated, payout_rates),
                    ));
                }
            }

            // get_earnings_summary chooses the greatest ID on the latest date.
            let current = latest.last().expect("populated date");
            let bonus = service.bonus();
            let usd = |amount: f64| {
                context.rates.to_usd(amount, &current.currency).or_else(|| {
                    current
                        .fx_rate_usd
                        .filter(|r| r.is_finite() && *r > 0.0)
                        .map(|r| r * amount)
                })
            };
            if current.currency != "USD" {
                if let Some(converted) = usd(current.balance) {
                    total = rounded(total + converted, 2);
                } else if !is_points(&current.currency) {
                    unpriced.push(slug);
                }
            }
            total_adjusted += usd((current.balance - bonus).max(0.0)).unwrap_or_default();
            if current.currency == "USD" || bonus > 0.0 {
                total_bonus += usd(bonus).unwrap_or_default();
            }
        }
        breakdown.sort_by(|a, b| b.0.total_cmp(&a.0));
        let total_bonus = rounded(total_bonus, 2);
        let total_adjusted = rounded(total_adjusted, 2);
        let shown = if total_bonus > 0.0 {
            total_adjusted
        } else {
            total
        };
        let payouts = server_totals(Some(shown), context.payouts);
        let summary = json!({
            "total": total,
            "month_change": null,
            "active_services": context.active_services,
            "has_readings": !history.is_empty(),
            "latest_reading": history.first().map(|r| &r.date),
            "unpriced_platforms": unpriced,
            "total_bonus": total_bonus,
            "total_adjusted": total_adjusted,
            "paid_out": payouts.paid_out,
            "earned_all_time": payouts.earned_all_time,
            "unpriced_payouts": payouts.unpriced_payouts,
        });
        Ok(Self {
            summary,
            per_day,
            breakdown: breakdown.into_iter().map(|(_, row)| row).collect(),
            history,
        })
    }

    fn earned(&self, day: Day) -> f64 {
        self.per_day.get(&day).copied().unwrap_or_default()
    }

    pub(super) fn render(&self, view: View, today: Day) -> Option<Response> {
        let now = date(today)?;
        Some(match view {
            View::Summary => {
                let first = today - i64::from(now.day0());
                let month = self.per_day.range(first..).map(|(_, amount)| amount).sum();
                let amount = self.earned(today);
                let yesterday = self.earned(today - 1);
                let change = if yesterday > 0.0 {
                    (amount - yesterday) / yesterday * 100.0
                } else {
                    0.0
                };
                let mut summary = self.summary.clone();
                summary["today"] = json!(rounded(amount, 2));
                summary["month"] = json!(rounded(month, 2));
                summary["today_change"] = json!(rounded(change, 1));
                Json(summary).into_response()
            }
            View::Daily(days) => {
                let mut points = Vec::new();
                for day in today - days + 1..=today {
                    points.push(json!({
                        "date": date(day)?.format("%b %d").to_string(),
                        "amount": rounded(self.earned(day), 2),
                    }));
                }
                Json(points).into_response()
            }
            View::Breakdown => Json(&self.breakdown).into_response(),
            View::History(window) => {
                let end = match window {
                    Some(days) => self.history.partition_point(|row| row.day >= today - days),
                    None => self.history.len().min(50_000),
                };
                Json(&self.history[..end]).into_response()
            }
        })
    }
}
