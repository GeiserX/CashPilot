use super::View;
use axum::{
    Json,
    response::{IntoResponse, Response},
};
use cashpilot_earnings::{Amounts, Day, Ledger, Reading, RecordedValue, Report, Stream};
use cashpilot_payouts::{
    Cashout, Payout, Rates as PayoutRates, Tier, cashout_eligibility, server_totals,
};
use cashpilot_pricing::{Rates, is_points};
use chrono::{DateTime, Datelike, NaiveDate};
use serde::Serialize;
use serde_json::{Value, json};
use std::borrow::Borrow;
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
    through: Option<Day>,
    summary: Value,
    per_day: BTreeMap<Day, f64>,
    breakdown: Vec<Value>,
    history: Vec<HistoryRow>,
}

fn date(day: Day) -> Option<NaiveDate> {
    DateTime::from_timestamp(day.checked_mul(86_400)?, 0).map(|utc| utc.date_naive())
}

fn checked_date(day: Day) -> Result<NaiveDate, SnapshotError> {
    date(day)
        .filter(|day| (1..=9999).contains(&day.year()))
        .ok_or(SnapshotError::InvalidDate)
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

struct Balance<'a> {
    currency: &'a str,
    amount: f64,
    delta: f64,
    largest: f64,
}

impl Service<'_> {
    fn bonus(self) -> f64 {
        self.signup_bonus
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|n| n.is_finite())
            .unwrap_or_default()
    }

    fn entry(self, slug: &str, row: Balance<'_>, updated: &str, rates: PayoutRates<'_>) -> Value {
        let check = cashout_eligibility(
            Some(row.largest),
            self.cashout,
            row.currency,
            self.tier,
            rates,
        );
        let policy = self.cashout.unwrap_or_default();
        let unit = policy.currency.trim().to_ascii_uppercase();
        let bonus = self.bonus();
        json!({
            "platform": slug,
            "name": self.name.unwrap_or(slug),
            "balance": rounded(row.amount, 12),
            "balance_adjusted": rounded((row.amount - bonus).max(0.0), 12),
            "signup_bonus": rounded(bonus, 12),
            "currency": row.currency,
            "last_updated": updated,
            "delta": rounded(row.delta, 12),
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

// SQL uses a balance-weighted recorded rate only with complete coverage.
#[derive(Clone, Copy)]
enum Recorded {
    Rate(Option<f64>),
    Partial(f64),
}

impl Recorded {
    fn from_value(value: RecordedValue, balance: f64) -> Self {
        let Some(priced) = value.priced_usd else {
            return Self::Rate(None);
        };
        if value.missing_quote {
            return Self::Partial(priced);
        }
        if balance == 0.0 {
            return Self::Rate(value.maximum_rate);
        }
        let rate = priced / balance;
        if rate.is_finite() && rate > 0.0 {
            Self::Rate(Some(rate))
        } else {
            Self::Partial(priced)
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Revision {
    #[default]
    Baseline,
    Mapped,
}

// Round the USD subtotal first, then each converted holding in platform
// order. Legacy and v22 supply different selections of current balances.
#[derive(Default)]
struct Totals<'a> {
    revision: Revision,
    converted: Vec<f64>,
    adjusted: f64,
    bonus: f64,
    unpriced: BTreeSet<&'a str>,
}

impl<'a> Totals<'a> {
    fn add(
        &mut self,
        context: &Context<'_>,
        slug: &'a str,
        currency: &str,
        balance: f64,
        recorded: Recorded,
    ) {
        let bonus = context
            .services
            .get(slug)
            .copied()
            .unwrap_or_default()
            .bonus();
        let adjusted = (balance - bonus).max(0.0);
        let usd = |amount: f64| {
            context
                .rates
                .server_to_usd(amount, currency)
                .or_else(|| match recorded {
                    Recorded::Rate(Some(rate)) if rate.is_finite() && rate > 0.0 => {
                        Some(rate * amount)
                    }
                    _ => None,
                })
        };
        if currency != "USD" {
            if let Some(converted) = usd(balance) {
                self.converted.push(converted);
            } else if !is_points(currency) {
                self.unpriced.insert(slug);
                // With incomplete coverage, only the known portion contributes.
                // A partial price cannot value the whole signup bonus.
                if let Recorded::Partial(priced) = recorded {
                    self.converted.push(priced);
                    if balance > 0.0 {
                        let adjusted_partial = priced * adjusted / balance;
                        self.adjusted += adjusted_partial;
                        if self.revision == Revision::Mapped {
                            self.bonus += priced - adjusted_partial;
                        }
                    }
                }
            }
        }
        self.adjusted += usd(adjusted).unwrap_or_default();
        if currency == "USD" || bonus > 0.0 {
            self.bonus += usd(bonus).unwrap_or_default();
        }
    }

    fn summary(self, usd: f64, latest: Option<&str>, context: &Context<'_>) -> Value {
        let total = self
            .converted
            .into_iter()
            .fold(rounded(usd, 2), |sum, amount| rounded(sum + amount, 2));
        let total_bonus = rounded(self.bonus, 2);
        let total_adjusted = rounded(self.adjusted, 2);
        let shown = if total_bonus > 0.0 {
            total_adjusted
        } else {
            total
        };
        let payouts = server_totals(Some(shown), context.payouts);
        json!({
            "total": total,
            "month_change": null,
            "active_services": context.active_services,
            "has_readings": latest.is_some(),
            "latest_reading": latest,
            "unpriced_platforms": self.unpriced,
            "total_bonus": total_bonus,
            "total_adjusted": total_adjusted,
            "paid_out": payouts.paid_out,
            "earned_all_time": payouts.earned_all_time,
            "unpriced_payouts": payouts.unpriced_payouts,
        })
    }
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
            let day = checked_date(row.day)?;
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
        let usd = platforms.values().map(latest_usd).sum();
        let mut totals = Totals::default();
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
                        service.entry(
                            slug,
                            Balance {
                                currency: &row.currency,
                                amount: row.balance,
                                delta: row.balance - before,
                                largest: row.balance,
                            },
                            &updated,
                            payout_rates,
                        ),
                    ));
                }
            }

            // get_earnings_summary chooses the greatest ID on the latest date.
            let current = latest.last().expect("populated date");
            totals.add(
                &context,
                slug,
                &current.currency,
                current.balance,
                Recorded::Rate(current.fx_rate_usd),
            );
        }
        breakdown.sort_by(|a, b| b.0.total_cmp(&a.0));
        let latest = history.first().map(|r| r.date.as_str());
        Ok(Self {
            through: None,
            summary: totals.summary(usd, latest, &context),
            per_day,
            breakdown: breakdown.into_iter().map(|(_, row)| row).collect(),
            history,
        })
    }

    /// Project v22 reports for the selected platforms through an inclusive
    /// UTC day since 1970-01-01. This day also anchors all response windows.
    /// Rebuild the snapshot after changing the ledger, context or cutoff.
    pub fn from_ledger(
        ledger: &Ledger,
        platforms: &[&str],
        through: i64,
        context: Context<'_>,
    ) -> Result<Self, SnapshotError> {
        Self::project_ledger(ledger, platforms, through, context, Revision::Baseline)
    }

    /// Revised account mapping dashboard with comparable trends, individual
    /// payout balances and signup offsets on the priced share of holdings.
    pub fn from_mapped_ledger(
        ledger: &Ledger,
        platforms: &[&str],
        through: Day,
        context: Context<'_>,
    ) -> Result<Self, SnapshotError> {
        Self::project_ledger(ledger, platforms, through, context, Revision::Mapped)
    }

    fn project_ledger(
        ledger: &Ledger,
        platforms: &[&str],
        through: Day,
        context: Context<'_>,
        revision: Revision,
    ) -> Result<Self, SnapshotError> {
        let unique = platforms.iter().copied().collect::<BTreeSet<_>>();
        Self::project(
            unique
                .into_iter()
                .map(|slug| (slug, ledger.report(slug, through))),
            through,
            context,
            revision,
        )
    }

    /// Borrow the very same reports as the dashboard and exporter. The
    /// caller supplies a single inventory and its inclusive UTC cutoff.
    pub fn from_reports(
        reports: &BTreeMap<String, Report>,
        through: Day,
        context: Context<'_>,
    ) -> Result<Self, SnapshotError> {
        Self::project(
            reports.iter().map(|(slug, report)| (slug.as_str(), report)),
            through,
            context,
            Revision::Baseline,
        )
    }

    /// Use the same revised dashboard rules with already selected reports.
    pub fn from_mapped_reports(
        reports: &BTreeMap<String, Report>,
        through: Day,
        context: Context<'_>,
    ) -> Result<Self, SnapshotError> {
        Self::project(
            reports.iter().map(|(slug, report)| (slug.as_str(), report)),
            through,
            context,
            Revision::Mapped,
        )
    }

    fn project<'a, R: Borrow<Report>>(
        reports: impl IntoIterator<Item = (&'a str, R)>,
        through: Day,
        context: Context<'_>,
        revision: Revision,
    ) -> Result<Self, SnapshotError> {
        checked_date(through)?;
        let fiat = quotes(&context.rates.fiat);
        let tokens = quotes(&context.rates.crypto_usd);
        let payout_rates = PayoutRates {
            fiat_per_usd: &fiat,
            usd_per_token: &tokens,
        };
        let mut totals = Totals {
            revision,
            ..Default::default()
        };
        let mut usd = 0.0;
        let mut latest = None;
        let mut breakdown = Vec::new();
        let mut per_day = BTreeMap::new();
        let mut history = Vec::new();

        for (slug, report) in reports {
            let report = report.borrow();
            if report
                .days
                .last_key_value()
                .is_some_and(|(&day, _)| day > through)
            {
                return Err(SnapshotError::InvalidDate);
            }
            let service = context.services.get(slug).copied().unwrap_or_default();
            for (currency, &amount) in &report.total.balances {
                // Retired streams can still have newer rows in daily history.
                let day = report
                    .latest_day(currency)
                    .ok_or(SnapshotError::InvalidDate)?;
                let updated = checked_date(day)?;
                latest = latest.max(Some(updated));
                if currency == "USD" {
                    usd += amount;
                }
                let recorded = report.recorded_value(currency).unwrap_or_default();
                totals.add(
                    &context,
                    slug,
                    currency,
                    amount,
                    Recorded::from_value(recorded, amount),
                );
                let largest = *report
                    .largest
                    .get(currency)
                    .ok_or(SnapshotError::InvalidReading)?;
                let balance = Balance {
                    currency,
                    amount,
                    delta: match revision {
                        Revision::Baseline => {
                            amount
                                - *report
                                    .previous
                                    .get(currency)
                                    .ok_or(SnapshotError::InvalidReading)?
                        }
                        Revision::Mapped => report.delta.get(currency).copied().unwrap_or_default(),
                    },
                    largest,
                };
                let mut row = service.entry(slug, balance, &updated.to_string(), payout_rates);
                if revision == Revision::Mapped {
                    row["cashout"]["projection_balance"] = json!(rounded(largest, 12));
                }
                breakdown.push((amount, row));
            }
            for (&day, figures) in &report.days {
                let date = checked_date(day)?.to_string();
                if let Some(gain) = figures.accrued_usd {
                    *per_day.entry(day).or_insert(0.0) += gain;
                }
                for (currency, &balance) in &figures.balances {
                    history.push(HistoryRow {
                        day,
                        date: date.clone(),
                        platform: slug.to_owned(),
                        balance,
                        currency: currency.clone(),
                    });
                }
            }
        }
        // Stable ties keep platform and currency order. Every v22 history
        // window selects a prefix of the same 50,000 newest rows.
        history.sort_by_key(|row| std::cmp::Reverse(row.day));
        history.truncate(50_000);
        breakdown.sort_by(|a, b| b.0.total_cmp(&a.0));
        let latest = latest.map(|day| day.to_string());
        Ok(Self {
            through: Some(through),
            summary: totals.summary(usd, latest.as_deref(), &context),
            per_day,
            breakdown: breakdown.into_iter().map(|(_, row)| row).collect(),
            history,
        })
    }

    fn earned(&self, day: Day) -> f64 {
        self.per_day.get(&day).copied().unwrap_or_default()
    }

    pub(super) fn render(&self, view: View, today: Day) -> Option<Response> {
        let today = self.through.unwrap_or(today);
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
