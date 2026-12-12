//! Reward windows and trusted timestamps. All decisions are in UTC.
use cashpilot_scheduler::retry::{ClaimResult, claim_wait_until, next_claim};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
use serde_json::Value;
use std::time::Duration as Span;

pub type Time = DateTime<Utc>;
pub const SKEW: Duration = Duration::minutes(5);
pub const COOLDOWN: Duration = Duration::minutes(5);
pub const TTL: Duration = Duration::hours(6);
const MAX_WAIT: Duration = Duration::days(31);

pub fn parse(value: &Value) -> Option<Time> {
    let s = value.as_str()?;
    s.parse::<Time>()
        .ok()
        .or_else(|| {
            s.replace(' ', "T")
                .parse::<NaiveDateTime>()
                .ok()
                .map(|d| d.and_utc())
        })
        .or_else(|| {
            s.parse::<NaiveDate>()
                .ok()?
                .and_hms_opt(0, 0, 0)
                .map(|d| d.and_utc())
        })
}

pub fn iso(t: Time) -> String {
    let precision = if t.timestamp_subsec_micros() == 0 {
        SecondsFormat::Secs
    } else {
        SecondsFormat::Micros
    };
    t.to_rfc3339_opts(precision, false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    Day,
    Month,
    Rolling(u16),
}

impl Window {
    pub fn from_reward(reward: &Value) -> Self {
        match reward["window"].as_str() {
            Some("day") => Self::Day,
            Some("month") => Self::Month,
            _ => Self::Rolling(
                reward["hours"]
                    .as_u64()
                    .filter(|n| (1..=744).contains(n))
                    .unwrap_or(24) as u16,
            ),
        }
    }

    pub fn start(self, now: Time) -> Option<Time> {
        let today = now.date_naive();
        match self {
            Self::Day => today,
            Self::Month => today.with_day(1)?,
            Self::Rolling(_) => return None,
        }
        .and_hms_opt(0, 0, 0)
        .map(|d| d.and_utc())
    }

    pub fn next(self, now: Time, last: Option<Time>) -> Option<Time> {
        match self {
            Self::Day => self.start(now)?.checked_add_signed(Duration::days(1)),
            Self::Month => self.start(now)?.checked_add_months(chrono::Months::new(1)),
            Self::Rolling(h) => last?.checked_add_signed(Duration::hours(h.into())),
        }
    }

    pub fn satisfied(self, now: Time, last: Option<Time>) -> bool {
        let Some(at) = last.filter(|t| *t <= now + SKEW) else {
            return false;
        };
        match self.start(now) {
            Some(start) => at >= start,
            None => self.next(now, Some(at)).is_some_and(|t| now < t),
        }
    }

    pub fn key(self, now: Time, last: Option<Time>) -> String {
        self.start(now)
            .or(last.filter(|t| *t <= now + SKEW))
            .map(iso)
            .unwrap_or_else(|| "first".into())
    }

    /// A deterministic fraction in [0,1] selects a point in the reference jitter range.
    pub fn next_attempt(
        self,
        now: Time,
        result: &str,
        failures: u32,
        retry_after: f64,
        fraction: f64,
    ) -> Option<Time> {
        let jitter = |seconds: f64| {
            Span::from_micros((seconds * 1e6 * fraction.clamp(0., 1.)).round_ties_even() as u64)
        };
        let (decision, offset) = match result {
            "claimed" | "skipped" => (
                ClaimResult::Satisfied {
                    next_window: (self.next(now, Some(now))? - now).to_std().ok()?,
                },
                Span::from_secs(900) + jitter(20700.),
            ),
            "not_due" => (ClaimResult::NotDue, jitter(3600.)),
            "rate_limited" | "error" => (failure(failures, retry_after), jitter(600.)),
            _ => return None,
        };
        now.checked_add_signed(Duration::from_std(next_claim(Span::ZERO, decision, offset)?).ok()?)
    }

    pub fn next_try(self, now: Time, row: &Value) -> Option<Time> {
        let next = (self.next(now, Some(now))? - now).to_std().ok()?;
        wait_until(
            now,
            next,
            parse(&row["next_attempt_at"]),
            parse(&row["hold_until"]),
        )
    }
}

// Supply relative offsets so the monotonic scheduler can also evaluate pre-epoch dates.
fn wait_until(now: Time, next: Span, attempt: Option<Time>, hold: Option<Time>) -> Option<Time> {
    let offset = |t: Time| (t - now).to_std().ok();
    let wait = claim_wait_until(
        Span::ZERO,
        next,
        attempt.and_then(offset),
        hold.and_then(offset),
    )?;
    now.checked_add_signed(Duration::from_std(wait).ok()?)
}

pub fn hold_until(now: Time, row: &Value) -> Option<Time> {
    wait_until(now, Span::ZERO, None, parse(&row["hold_until"]))
}

pub fn provider_wait(seconds: f64) -> Duration {
    if !seconds.is_finite() || seconds <= 0. {
        return Duration::zero();
    }
    Duration::microseconds(
        (seconds.min(MAX_WAIT.num_seconds() as f64) * 1e6).round_ties_even() as i64,
    )
}

fn failure(failures: u32, retry_after: f64) -> ClaimResult {
    ClaimResult::Failure {
        consecutive: failures,
        retry_after: provider_wait(retry_after).to_std().unwrap_or_default(),
        posts_in_window: 0,
    }
}

pub fn backoff(failures: u32, retry_after: f64) -> Duration {
    let delay = next_claim(Span::ZERO, failure(failures, retry_after), Span::ZERO)
        .expect("no posts in this window");
    Duration::from_std(delay).expect("bounded retry delay")
}
