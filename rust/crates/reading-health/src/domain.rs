use std::collections::HashMap;

use chrono::NaiveDate;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct HealthCounts {
    pub restarts: u64,
    pub crashes: u64,
    pub stops: u64,
    pub uptime_checks: u64,
    pub total_checks: u64,
}

/// Round the original binary value to one decimal, including ties to even.
/// Multiplication by ten before rounding can turn near-ties into ties.
fn tenth(value: f64) -> f64 {
    format!("{value:.1}").parse().expect("formatted f64")
}

impl HealthCounts {
    fn uptime(&self) -> Option<f64> {
        (self.total_checks > 0)
            .then_some(self.uptime_checks as f64 / self.total_checks as f64 * 100.0)
    }

    pub fn uptime_pct(&self) -> Option<f64> {
        self.uptime().map(tenth)
    }

    pub fn score(&self) -> f64 {
        let mut score = 100.0
            - self.restarts as f64 * 5.0
            - self.crashes as f64 * 20.0
            - self.stops as f64 * 2.0;
        if let Some(pct) = self.uptime() {
            score = score * 0.4 + pct * 0.6;
        }
        tenth(score.clamp(0.0, 100.0))
    }
}

/// One daily close in the platform's native units, with a normalized currency.
#[derive(Debug)]
pub struct Reading {
    pub source: String,
    pub day: NaiveDate,
    pub balance: f64,
    pub currency: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct QuietVerdict {
    pub days_flat: i64,
    pub last_increase: Option<NaiveDate>,
    pub since: NaiveDate,
    pub usual_gap_days: Option<i64>,
}

const NEW_SERVICE_DAYS: i64 = 7;
const GAP_WINDOW_DAYS: i64 = 30;

/// Supply one platform's readings in ascending date order. Growth on any
/// source counts once per day. Drops and currency switches just reset the
/// baseline on that source. The HTTP view has no first deployment date.
pub fn quiet_verdict(
    readings: &[Reading],
    today: NaiveDate,
    quiet_days: Option<u32>,
    first_deployed: Option<NaiveDate>,
) -> Option<QuietVerdict> {
    if readings.last()?.day < today {
        return None;
    }

    let mut previous = HashMap::<&str, &Reading>::new();
    let mut recent = Vec::new();
    let mut last_increase = None;
    for row in readings {
        if let Some(before) = previous.insert(&row.source, row)
            && before.currency == row.currency
            && row.balance > before.balance
            && last_increase != Some(row.day)
        {
            last_increase = Some(row.day);
            if (today - row.day).num_days() <= GAP_WINDOW_DAYS {
                recent.push(row.day);
            }
        }
    }

    let quiet_days = quiet_days.filter(|&n| n > 0).map(i64::from);
    let (since, usual_gap_days, threshold) = if let Some(last) = last_increase {
        let mut gaps: Vec<_> = recent
            .windows(2)
            .map(|w| (w[1] - w[0]).num_days())
            .collect();
        // For an even number of gaps the server takes the higher middle gap.
        gaps.sort_unstable();
        let usual = gaps.get(gaps.len() / 2).copied();
        let floor = quiet_days.unwrap_or_default().max(3);
        (
            last,
            usual,
            floor.max(usual.map_or(NEW_SERVICE_DAYS, |gap| 3 * gap)),
        )
    } else {
        let first = readings[0].day;
        let start = first_deployed.unwrap_or(first).max(first);
        (start, None, quiet_days.unwrap_or(NEW_SERVICE_DAYS))
    };
    let days_flat = (today - since).num_days();
    (days_flat > threshold).then_some(QuietVerdict {
        days_flat,
        last_increase,
        since,
        usual_gap_days,
    })
}
