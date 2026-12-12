//! Per-row decisions for actions dispatched on an interval. All times are
//! supplied by the caller. No provider or database is touched here.
use crate::schedule::{DAY, HOUR, MINUTE};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateStamp {
    pub checked_at: Duration,
    pub failed: bool,
    pub last_success: Option<Duration>,
}

impl UpdateStamp {
    pub fn due(self, now: Duration) -> bool {
        let wait = if self.failed { HOUR } else { DAY };
        now.saturating_sub(self.checked_at) >= wait
    }
}

pub fn updates_enabled(setting: &str) -> bool {
    !matches!(
        setting.trim().to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceLink {
    pub first_at: Duration,
    pub next_at: Duration,
    pub attempts: u32,
    pub gave_up: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkDecision {
    Wait,
    Drop,
    Linked,
    Retry(DeviceLink),
    GiveUp(DeviceLink),
}

impl DeviceLink {
    /// A redeploy keeps a live retry window and reopens an exhausted one.
    pub fn pending(now: Duration, previous: Option<Self>) -> Self {
        let next_at = now.saturating_add(MINUTE * 6);
        match previous {
            Some(row) if !row.gave_up => Self {
                next_at: row.next_at.min(next_at),
                ..row
            },
            _ => Self {
                first_at: now,
                next_at,
                attempts: 0,
                gave_up: false,
            },
        }
    }

    pub fn suppress_notice(self, now: Duration) -> bool {
        !self.gave_up && now.saturating_sub(self.first_at) < DAY
    }

    /// Evaluate deployment and registration lazily. Even after 24 hours the
    /// final due attempt may succeed before the row is marked as given up.
    pub fn tick(
        self,
        now: Duration,
        deployed: impl FnOnce() -> bool,
        register: impl FnOnce() -> bool,
    ) -> LinkDecision {
        if self.gave_up || self.next_at > now {
            return LinkDecision::Wait;
        }
        if !deployed() {
            return LinkDecision::Drop;
        }
        if register() {
            return LinkDecision::Linked;
        }
        let attempts = self.attempts.saturating_add(1);
        if !self.suppress_notice(now) {
            return LinkDecision::GiveUp(Self {
                attempts,
                gave_up: true,
                ..self
            });
        }
        let wait = (MINUTE * 6 * (1 << attempts.min(6))).min(HOUR * 4);
        LinkDecision::Retry(Self {
            attempts,
            next_at: now.saturating_add(wait),
            ..self
        })
    }
}

/// Call after flushing unsaved rows on each image tick. Use the owner's
/// local day and hour. Only a completed, non-forced run consumes the day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageRun {
    day: i32,
    forced: bool,
}

impl ImageRun {
    pub fn due(
        day: i32,
        hour: u8,
        enabled: bool,
        scheduled_hour: Option<u8>,
        last_day: Option<i32>,
        forced: bool,
    ) -> Option<Self> {
        let at = scheduled_hour.filter(|h| *h < 24).unwrap_or(4);
        (forced || (enabled && hour >= at && last_day != Some(day))).then_some(Self { day, forced })
    }

    /// None means leave the stored day unchanged.
    pub fn stamp(self, completed: bool) -> Option<i32> {
        (completed && !self.forced).then_some(self.day)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimResult {
    /// Claimed or skipped. Calendar logic belongs to the reward definition.
    Satisfied {
        next_window: Duration,
    },
    NotDue,
    Failure {
        consecutive: u32,
        retry_after: Duration,
        posts_in_window: u32,
    },
    Paused,
}

const MAX_PROVIDER_WAIT: Duration = Duration::from_secs(31 * 86400);

/// Pass a deterministic jitter offset in the relevant window. Errors and
/// rate limits use the same policy. A paused service requires a resume.
pub fn next_claim(now: Duration, result: ClaimResult, jitter: Duration) -> Option<Duration> {
    let at = match result {
        ClaimResult::Satisfied { next_window } => {
            next_window.saturating_add(jitter.clamp(MINUTE * 15, HOUR * 6))
        }
        ClaimResult::NotDue => now.saturating_add(HOUR * 6 + jitter.min(HOUR)),
        ClaimResult::Failure {
            consecutive,
            retry_after,
            posts_in_window,
        } => {
            if posts_in_window >= 3 {
                return None;
            }
            let steps = consecutive.saturating_sub(1).min(6);
            let wait = (MINUTE * 30 * (1 << steps))
                .min(DAY)
                .max(retry_after.min(MAX_PROVIDER_WAIT));
            now.saturating_add(wait + jitter.min(MINUTE * 10))
        }
        ClaimResult::Paused => return None,
    };
    Some(at)
}

/// Later of the pending attempt and a provider hold, discarding impossible
/// future times after a clock rollback. None means due, subject to opt-in.
pub fn claim_wait_until(
    now: Duration,
    next_window: Duration,
    attempt: Option<Duration>,
    hold: Option<Duration>,
) -> Option<Duration> {
    let skew = MINUTE * 5;
    let latest = next_window
        .saturating_add(HOUR * 6)
        .max(now.saturating_add(MAX_PROVIDER_WAIT + MINUTE * 10));
    let attempt = attempt.filter(|at| *at > now && *at <= latest.saturating_add(skew));
    let hold = hold.filter(|at| *at > now && *at <= now.saturating_add(MAX_PROVIDER_WAIT + skew));
    attempt.max(hold)
}
