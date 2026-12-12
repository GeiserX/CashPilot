//! Offline Desktop earnings periods from successful cumulative balances.

use std::collections::BTreeMap;
use std::fmt;

use cashpilot_desktop_pools::PeriodIndex;
use cashpilot_earnings::{Day, Reading, Stream};
use cashpilot_pricing::Rates;
use cashpilot_readings::PoolRow;
use chrono::{DateTime, Datelike, NaiveDate};
use serde::{Deserialize, Serialize};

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
