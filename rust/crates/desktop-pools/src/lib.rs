//! Desktop pool projections for one provider's successful rows in ascending
//! (UTC day, insert ID) order. Keep intraday readings and unassigned history.

use std::collections::BTreeMap;

use cashpilot_earnings::{Day, Step};
use cashpilot_readings::PoolRow;

/// Latest match across accounts. An empty selection never selects legacy rows.
pub fn active<'a>(rows: &'a [PoolRow], pool_hash: &str) -> Option<&'a PoolRow> {
    if pool_hash.is_empty() {
        return None;
    }
    rows.iter().rev().find(|row| row.pool_hash == pool_hash)
}

fn series(row: &PoolRow) -> (Option<&str>, &str) {
    (row.stream.account_id(), &row.pool_hash)
}

fn income_currency(currency: &str) -> String {
    match currency.trim() {
        "" => "USD".into(),
        unit => unit.to_uppercase(),
    }
}

/// Positive native steps in closing order. Supply earlier days for opening
/// balances and filter the resulting steps by closing day for a dated export.
pub fn income_steps(rows: &[PoolRow]) -> Vec<Step> {
    let mut previous = BTreeMap::new();
    let mut steps = Vec::new();
    for day in rows.chunk_by(|a, b| a.reading.day == b.reading.day) {
        // A second pass preserves insert order across interleaved series.
        let mut closes = BTreeMap::new();
        for row in day {
            closes.insert(series(row), row.id);
        }
        for row in day {
            let key = series(row);
            if closes[&key] != row.id {
                continue;
            }

            let close = &row.reading;
            let currency = income_currency(&close.currency);
            let Some(before) = previous.insert(key, close) else {
                continue;
            };
            let amount = close.balance - before.balance;
            if amount <= 0.0 || currency == "GRASS" || currency != income_currency(&before.currency)
            {
                continue;
            }
            let closing_rate_usd = if currency == "USD" {
                Some(1.0)
            } else {
                close
                    .fx_rate_usd
                    .filter(|price| price.is_finite() && *price > 0.0)
            };
            steps.push(Step {
                since: before.day,
                day: close.day,
                currency,
                amount,
                closing_rate_usd,
                usd: closing_rate_usd.map(|price| amount * price),
            });
        }
    }
    steps
}

/// Sum each account's net gains in (from_day, to_day], clamped separately
/// for each uninterrupted hash period. Convert both balances in the opening
/// unit. A missing conversion skips just that period.
pub fn period_delta(
    rows: &[PoolRow],
    from_day: Day,
    to_day: Day,
    to_display: impl FnMut(f64, &str) -> Option<f64>,
) -> f64 {
    PeriodIndex::new(rows).delta(from_day, to_day, to_display)
}

/// Group borrowed observations once for all daily and monthly windows.
/// Each provider and source-local account has an independent baseline.
#[derive(Default)]
pub struct PeriodIndex<'a> {
    histories: BTreeMap<(&'a str, Option<&'a str>), Vec<&'a PoolRow>>,
}

impl<'a> PeriodIndex<'a> {
    pub fn new(rows: impl IntoIterator<Item = &'a PoolRow>) -> Self {
        let mut index = Self::default();
        for row in rows {
            let key = (row.stream.platform(), row.stream.account_id());
            index.histories.entry(key).or_default().push(row);
        }
        index
    }

    pub fn delta(
        &self,
        from_day: Day,
        to_day: Day,
        mut to_display: impl FnMut(f64, &str) -> Option<f64>,
    ) -> f64 {
        if from_day >= to_day {
            return 0.0;
        }
        let mut total = 0.0;
        for (&(_, account), history) in &self.histories {
            let start = history.partition_point(|row| row.reading.day <= from_day);
            let end = history.partition_point(|row| row.reading.day <= to_day);
            // Include at most one prior close, even across a gap in sampling.
            let window = &history[start.saturating_sub(1)..end];
            let periods = window.chunk_by(|a, b| a.pool_hash == b.pool_hash);
            for (index, period) in periods.enumerate() {
                // Only a tagged account can establish its initial baseline
                // inside the window. Later switches always supply an opening.
                if index == 0 && start == 0 && account.is_none() {
                    continue;
                }
                let open = &period[0].reading;
                let close = &period[period.len() - 1].reading;
                let unit = if open.currency.is_empty() {
                    &history[history.len() - 1].reading.currency
                } else {
                    &open.currency
                };
                let Some(from) = to_display(open.balance, unit) else {
                    continue;
                };
                let Some(to) = to_display(close.balance, unit) else {
                    continue;
                };
                total += (to - from).max(0.0);
            }
        }
        total
    }
}
