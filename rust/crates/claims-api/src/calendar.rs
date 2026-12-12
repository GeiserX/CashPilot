//! Provider calendar and observed balance clocks. No system clock or storage.
use chrono::{Datelike, Duration, Months, NaiveDate as Date};
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Default, Debug, Deserialize)]
#[serde(default)]
pub struct Facts {
    pub readings: Vec<(Date, f64)>,
    pub payouts: Vec<Date>,
    pub balance: Option<f64>,
    pub currency: Option<String>,
    pub balance_usd: Option<f64>,
    pub minimum: Option<f64>,
    pub collected: bool,
    /// Expiry metadata only. Never supply a credential value.
    pub credentials: Vec<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clock {
    Unknown,
    Inactive,
    Active { start: Date, censored: bool },
}

pub fn clock_start(since: &str, facts: &Facts) -> Clock {
    let (Some(&(first, _)), Some(balance)) = (facts.readings.first(), facts.balance) else {
        return Clock::Unknown;
    };
    let paid = facts.payouts.iter().copied().max();
    if since == "over_minimum" {
        let Some(minimum) = facts.minimum else {
            return Clock::Unknown;
        };
        if balance <= 0. || balance < minimum {
            return Clock::Inactive;
        }
        for (i, &(start, b)) in facts.readings.iter().enumerate() {
            if paid.is_none_or(|p| start >= p) && b >= minimum {
                return Clock::Active {
                    start,
                    censored: i == 0,
                };
            }
        }
        return Clock::Active {
            start: facts.readings.last().unwrap().0,
            censored: false,
        };
    }
    if balance <= 0. {
        return Clock::Inactive;
    }
    let increased = facts
        .readings
        .windows(2)
        .rev()
        .find(|p| p[1].1 > p[0].1)
        .map(|p| p[1].0);
    let event = match since {
        "last_payout" => paid,
        "last_increase" => increased,
        _ => increased.max(paid),
    };
    Clock::Active {
        start: event.unwrap_or(first),
        censored: event.is_none(),
    }
}

pub fn merge_anchor(
    live: Date,
    censored: bool,
    stored: Option<Date>,
    stored_censored: bool,
) -> (Date, bool) {
    match stored {
        Some(old) if (censored && old <= live) || (!censored && !stored_censored && old > live) => {
            (old, stored_censored)
        }
        _ => (live, censored),
    }
}

pub fn date(v: &Value) -> Option<Date> {
    v.as_str()?.get(..10)?.parse().ok()
}

/// Oldest first. A fixed deadline stays visible on its closing day.
pub fn open_occurrences(rule: &Value, today: Date) -> Vec<(Date, Date)> {
    let when = &rule["when"];
    if let Some(value) = when.get("date") {
        return date(value)
            .filter(|d| *d >= today)
            .and_then(|d| Some((d, d.pred_opt()?)))
            .into_iter()
            .collect();
    }
    let (Some(day), Some(span)) = (
        when["on"].as_u64().filter(|d| (1..=28).contains(d)),
        when["due_days"].as_i64().and_then(Duration::try_days),
    ) else {
        return vec![];
    };
    let mut out = vec![];
    let mut cursor = today.with_day(day as u32);
    while let Some(start) = cursor {
        let Some(due) = start.checked_add_signed(span) else {
            break;
        };
        if due < today || start.year() < 1 {
            break;
        }
        if start <= today {
            out.push((start, due))
        }
        cursor = start.checked_sub_months(Months::new(1));
    }
    out.reverse();
    out
}

pub fn stage_for(left: i64, warnings: &[i64]) -> Option<String> {
    if left < 0 {
        return Some("overdue".into());
    }
    let threshold = warnings.iter().copied().filter(|w| *w >= left).min()?;
    Some(format!("d{}", if left == 0 { 0 } else { threshold }))
}
