//! Offline Desktop earnings periods from successful cumulative balances.

use std::collections::BTreeMap;
use std::fmt;

use cashpilot_desktop_pools::PeriodIndex;
use cashpilot_earnings::{
    Day, Payout, PayoutStep, Reading, Stream, allocate_payouts, balance_gain,
};
use cashpilot_pricing::Rates;
use cashpilot_readings::PoolRow;
use chrono::{DateTime, Datelike, NaiveDate};
use serde::{Deserialize, Serialize};

/// One confirmed payout for Desktop period projection.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopPayout<'a> {
    pub platform: &'a str,
    pub day: Day,
    pub amount: f64,
    pub currency: &'a str,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Periods {
    pub today: f64,
    pub today_change: f64,
    pub month: f64,
    pub month_change: f64,
    pub daily: Vec<Point>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Point {
    /// English UTC date label, e.g. "Jan 02".
    pub day: String,
    pub amount: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidWindow,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Desktop reporting window outside the supported calendar range")
    }
}

impl std::error::Error for Error {}

fn date(day: Day) -> Result<NaiveDate, Error> {
    let seconds = day.checked_mul(86_400).ok_or(Error::InvalidWindow)?;
    DateTime::from_timestamp(seconds, 0)
        .map(|utc| utc.date_naive())
        .ok_or(Error::InvalidWindow)
}

fn as_of<'a>(history: &[&'a Reading], day: Day) -> Option<&'a Reading> {
    let end = history.partition_point(|r| r.day <= day);
    history[..end].last().copied()
}

fn change(current: f64, previous: f64) -> f64 {
    if previous > 0.0 {
        (current - previous) / previous * 100.0
    } else {
        0.0
    }
}

fn normalize_currency(unit: &str) -> String {
    let trimmed = unit.trim();
    if trimmed.is_empty() {
        "USD".to_owned()
    } else {
        trimmed.to_ascii_uppercase()
    }
}

/// Project 30 UTC days and calendar-month gains using the Go 2.x net-endpoint rule.
///
/// Kept for the pinned Go 2.x compatibility replay (`desktop-periods-replay`).
/// Supply one Desktop installation's successful non-pool closes in day order.
/// Supply pool platforms exclusively in `pools`, retaining every observation
/// in ascending (day, insert ID) order per platform. An empty display means USD.
pub fn project(
    rows: &[(Stream, Reading)],
    pools: &[PoolRow],
    today: Day,
    rates: &Rates,
    display: &str,
) -> Result<Periods, Error> {
    let before_month = today - Day::from(date(today)?.day());
    let before_previous = before_month - Day::from(date(before_month)?.day());
    // Desktop fetches the previous month's baseline plus seven days of history.
    let cutoff = before_previous - 7;
    let display = if display.is_empty() { "USD" } else { display };

    let mut closes = BTreeMap::<_, Vec<_>>::new();
    for (stream, reading) in rows {
        if reading.day >= cutoff {
            closes
                .entry((stream.platform(), stream.account_id()))
                .or_default()
                .push(reading);
        }
    }
    let retained = pools.iter().filter(|row| row.reading.day >= cutoff);
    let latest = closes
        .values()
        .filter_map(|h| h.last().map(|r| r.day))
        .chain(retained.clone().map(|r| r.reading.day))
        .max()
        .unwrap_or(today);
    let index = PeriodIndex::new(retained);

    let delta = |from: Day, to: Day| {
        let mut sum = 0.0;
        for history in closes.values() {
            let (Some(open), Some(close)) = (as_of(history, from), as_of(history, to)) else {
                continue;
            };
            if open.currency != close.currency {
                continue;
            }
            let Some(start) = rates.to_display(open.balance, &open.currency, display) else {
                continue;
            };
            let Some(end) = rates.to_display(close.balance, &close.currency, display) else {
                continue;
            };
            sum += (end - start).max(0.0);
        }
        sum + index.delta(from, to, |value, unit| {
            rates.to_display(value, unit, display)
        })
    };

    let mut daily = Vec::with_capacity(30);
    for day in today - 29..=today {
        daily.push(Point {
            day: date(day)?.format("%b %d").to_string(),
            amount: delta(day - 1, day),
        });
    }
    let month = delta(before_month, latest);
    Ok(Periods {
        today: daily[29].amount,
        today_change: change(daily[29].amount, daily[28].amount),
        month,
        month_change: change(month, delta(before_previous, before_month)),
        daily,
    })
}

/// Project 30 UTC days and calendar-month gains using the unified 4.0 step-sum rule.
///
/// Allocates every confirmed payout ONCE per service over the full history of all
/// accounts and uninterrupted pool runs (preserving each pool run's opening intraday
/// gain), then sums the resulting per-step gains inside each reporting window.
/// Neither window boundaries nor ineligible payouts ever change the step calculation.
pub fn project_with_payouts(
    rows: &[(Stream, Reading)],
    pools: &[PoolRow],
    payouts: &[DesktopPayout<'_>],
    today: Day,
    rates: &Rates,
    display: &str,
) -> Result<Periods, Error> {
    let before_month = today - Day::from(date(today)?.day());
    let before_previous = before_month - Day::from(date(before_month)?.day());
    let _ = date(today - 29)?;
    let display = if display.is_empty() { "USD" } else { display };

    struct StepCandidate<'a> {
        since: Day,
        day: Day,
        unit: String,
        open_bal: f64,
        close_bal: f64,
        tie_key: &'a str,
    }

    let mut closes = BTreeMap::<(&str, Option<&str>), Vec<&Reading>>::new();
    let mut latest = today;
    for (stream, reading) in rows {
        latest = latest.max(reading.day);
        closes
            .entry((stream.platform(), stream.account_id()))
            .or_default()
            .push(reading);
    }

    let mut pool_histories = BTreeMap::<(&str, Option<&str>), Vec<&PoolRow>>::new();
    for row in pools {
        latest = latest.max(row.reading.day);
        pool_histories
            .entry((row.stream.platform(), row.stream.account_id()))
            .or_default()
            .push(row);
    }

    let mut payouts_by_platform: BTreeMap<&str, Vec<Payout>> = BTreeMap::new();
    for p in payouts {
        if p.amount.is_finite() && p.amount > 0.0 && !p.platform.trim().is_empty() {
            payouts_by_platform
                .entry(p.platform)
                .or_default()
                .push(Payout {
                    day: p.day,
                    amount: p.amount,
                    currency: normalize_currency(p.currency),
                });
        }
    }

    let mut steps_by_platform: BTreeMap<&str, Vec<StepCandidate<'_>>> = BTreeMap::new();

    // Non-pool streams: one step per consecutive daily close pair in the same normalized currency.
    for (&(platform, account), history) in &closes {
        let entry = steps_by_platform.entry(platform).or_default();
        for pair in history.windows(2) {
            let (prev, curr) = (pair[0], pair[1]);
            let prev_unit = normalize_currency(&prev.currency);
            let curr_unit = normalize_currency(&curr.currency);
            if prev.day >= curr.day || prev_unit != curr_unit {
                continue;
            }
            entry.push(StepCandidate {
                since: prev.day,
                day: curr.day,
                unit: curr_unit,
                open_bal: prev.balance,
                close_bal: curr.balance,
                tie_key: account.unwrap_or(""),
            });
        }
    }

    // Pool streams: split each account's history into uninterrupted `pool_hash` runs.
    // Retain the opening intraday step (first -> last on the run's first day) for tagged
    // accounts and post-switch runs, plus every consecutive daily close step. Compare two
    // balances only when both share the same normalized currency; a currency change starts
    // a new base and earns nothing.
    for (&(platform, account), history) in &pool_histories {
        let entry = steps_by_platform.entry(platform).or_default();
        for (run_idx, period) in history
            .chunk_by(|a, b| a.pool_hash == b.pool_hash)
            .enumerate()
        {
            let day_chunks: Vec<&[&PoolRow]> = period
                .chunk_by(|a, b| a.reading.day == b.reading.day)
                .collect();
            if let Some(first_chunk) = day_chunks.first()
                && first_chunk.len() >= 2
                && (account.is_some() || run_idx > 0)
            {
                let open = &first_chunk[0].reading;
                let close = &first_chunk[first_chunk.len() - 1].reading;
                let open_unit = normalize_currency(&open.currency);
                let close_unit = normalize_currency(&close.currency);
                if open_unit == close_unit {
                    entry.push(StepCandidate {
                        since: open.day,
                        day: close.day,
                        unit: close_unit,
                        open_bal: open.balance,
                        close_bal: close.balance,
                        tie_key: account.unwrap_or(""),
                    });
                }
            }
            for pair in day_chunks.windows(2) {
                let prev = &pair[0][pair[0].len() - 1].reading;
                let curr = &pair[1][pair[1].len() - 1].reading;
                if prev.day >= curr.day {
                    continue;
                }
                let prev_unit = normalize_currency(&prev.currency);
                let curr_unit = normalize_currency(&curr.currency);
                if prev_unit != curr_unit {
                    continue;
                }
                entry.push(StepCandidate {
                    since: prev.day,
                    day: curr.day,
                    unit: curr_unit,
                    open_bal: prev.balance,
                    close_bal: curr.balance,
                    tie_key: account.unwrap_or(""),
                });
            }
        }
    }

    // Allocate confirmed payouts ONCE per service over all its steps, then accumulate
    // each step's display gain onto its closing day.
    let mut per_day: BTreeMap<Day, f64> = BTreeMap::new();
    for (platform, items) in steps_by_platform {
        let platform_payouts = payouts_by_platform
            .get(platform)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let payout_steps: Vec<PayoutStep<'_>> = items
            .iter()
            .map(|item| PayoutStep {
                since: item.since,
                day: item.day,
                currency: &item.unit,
                raw_delta: item.close_bal - item.open_bal,
                prefer_server: false,
                tie_key: item.tie_key,
            })
            .collect();
        let allocated = allocate_payouts(&payout_steps, platform_payouts);
        for (item, payout) in items.iter().zip(allocated) {
            let native = balance_gain(item.open_bal, item.close_bal, payout);
            if native > 0.0
                && let Some(disp) = rates.to_display(native, &item.unit, display)
            {
                *per_day.entry(item.day).or_default() += disp;
            }
        }
    }

    let mut daily = Vec::with_capacity(30);
    for day in today - 29..=today {
        daily.push(Point {
            day: date(day)?.format("%b %d").to_string(),
            amount: per_day.get(&day).copied().unwrap_or(0.0),
        });
    }
    let month: f64 = per_day
        .range((before_month + 1)..=latest)
        .map(|(_, &amount)| amount)
        .sum();
    let prev_month: f64 = per_day
        .range((before_previous + 1)..=before_month)
        .map(|(_, &amount)| amount)
        .sum();
    Ok(Periods {
        today: daily[29].amount,
        today_change: change(daily[29].amount, daily[28].amount),
        month,
        month_change: change(month, prev_month),
        daily,
    })
}
