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

/// Project 30 UTC days and calendar-month gains using current display quotes.
///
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
    project_with_payouts(rows, pools, &[], today, rates, display)
}

/// Like [`project`], also recovering earnings around confirmed Desktop payouts.
/// Each payout is allocated at most once per window across same-currency steps
/// whose closing reading advances past the opening reading.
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
    let mut payouts_by_platform: BTreeMap<&str, Vec<Payout>> = BTreeMap::new();
    for p in payouts {
        if p.amount.is_finite() && p.amount > 0.0 && !p.platform.trim().is_empty() {
            let unit = p.currency.trim();
            payouts_by_platform
                .entry(p.platform)
                .or_default()
                .push(Payout {
                    day: p.day,
                    amount: p.amount,
                    currency: if unit.is_empty() {
                        "USD".into()
                    } else {
                        unit.to_ascii_uppercase()
                    },
                });
        }
    }
    // A chart needs 32 windows. Reuse one index and borrow the pool rows.
    let retained = pools.iter().filter(|row| row.reading.day >= cutoff);
    let latest = closes
        .values()
        .filter_map(|h| h.last().map(|r| r.day))
        .chain(retained.clone().map(|r| r.reading.day))
        .max()
        .unwrap_or(today);
    let index = PeriodIndex::new(retained);

    let delta = |from: Day, to: Day| {
        struct Pending<'a> {
            since: Day,
            day: Day,
            unit: &'a str,
            open_bal: f64,
            close_bal: f64,
            start_disp: f64,
            end_disp: f64,
            tie_key: &'a str,
        }
        let mut sum = 0.0;
        let mut by_platform: BTreeMap<&str, Vec<Pending<'_>>> = BTreeMap::new();
        for (&(platform, account), history) in &closes {
            let (Some(open), Some(close)) = (as_of(history, from), as_of(history, to)) else {
                continue;
            };
            let platform_payouts = payouts_by_platform
                .get(platform)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let has_window_payout = open.day < close.day
                && platform_payouts
                    .iter()
                    .any(|p| open.day < p.day && p.day <= close.day);
            if has_window_payout {
                // Allocate confirmed payouts against the actual consecutive reading steps
                // inside [open.day, close.day] so a drop day recovers its payout even if the
                // balance later climbs above `open`, while late/duplicate payouts on rising
                // days cannot borrow an unrelated earlier drop.
                let start_idx = history.partition_point(|r| r.day < open.day);
                let end_idx = history.partition_point(|r| r.day <= close.day);
                let span = &history[start_idx..end_idx];
                let entry = by_platform.entry(platform).or_default();
                for pair in span.windows(2) {
                    let (prev, curr) = (pair[0], pair[1]);
                    if prev.day >= curr.day || prev.currency != curr.currency {
                        continue;
                    }
                    let Some(start) = rates.to_display(prev.balance, &prev.currency, display)
                    else {
                        continue;
                    };
                    let Some(end) = rates.to_display(curr.balance, &curr.currency, display) else {
                        continue;
                    };
                    entry.push(Pending {
                        since: prev.day,
                        day: curr.day,
                        unit: &prev.currency,
                        open_bal: prev.balance,
                        close_bal: curr.balance,
                        start_disp: start,
                        end_disp: end,
                        tie_key: account.unwrap_or(""),
                    });
                }
            } else {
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
        }
        for (platform, items) in by_platform {
            let platform_payouts = payouts_by_platform
                .get(platform)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let steps: Vec<PayoutStep<'_>> = items
                .iter()
                .map(|item| PayoutStep {
                    since: item.since,
                    day: item.day,
                    currency: item.unit,
                    raw_delta: item.close_bal - item.open_bal,
                    prefer_server: false,
                    tie_key: item.tie_key,
                })
                .collect();
            let allocated = allocate_payouts(&steps, platform_payouts);
            for (item, payout) in items.iter().zip(allocated) {
                if payout > 0.0 {
                    let native = balance_gain(item.open_bal, item.close_bal, payout);
                    if let Some(disp) = rates.to_display(native, item.unit, display) {
                        sum += disp;
                    }
                } else {
                    sum += (item.end_disp - item.start_disp).max(0.0);
                }
            }
        }
        sum + index.delta_with_payouts(from, to, &payouts_by_platform, |value, unit| {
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
