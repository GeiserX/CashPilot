use crate::{Clock, Config, Outcome};
use std::time::Duration;

pub const COLLECTOR_CONCURRENCY: usize = 8;

#[derive(Debug, Default, Clone, Copy)]
pub struct Restored {
    pub last_collection_attempt: Option<bool>,
    pub has_alerts_or_earnings: bool,
    /// Missing or unreadable stamps are both due on startup.
    pub last_vacuum_at: Option<Duration>,
    /// Missing or unreadable stamps are due on startup; recent (< 1 h) stamps defer the first run.
    pub last_privacy_purge_at: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionAlert {
    CouldNotStart,
    Failed,
    TimedOut,
    RepeatedSkips(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectionHealth {
    pub collected: bool,
    /// Used for node settling. This latch is process-local, even on restore.
    pub collectors_ran_since_start: bool,
    pub last_finished_monotonic: Duration,
    pub last_success_wall: Option<Duration>,
    pub consecutive_skips: u64,
    pub alert: Option<CollectionAlert>,
}

impl CollectionHealth {
    pub(crate) fn new(boot: Clock, restored: Restored) -> Self {
        Self {
            collected: restored.last_collection_attempt.is_some()
                || restored.has_alerts_or_earnings,
            collectors_ran_since_start: false,
            last_finished_monotonic: boot.monotonic,
            last_success_wall: None,
            consecutive_skips: 0,
            alert: (restored.last_collection_attempt == Some(false))
                .then_some(CollectionAlert::Failed),
        }
    }

    pub fn age(self, now: Clock) -> Duration {
        now.monotonic.saturating_sub(self.last_finished_monotonic)
    }

    pub fn stale(self, now: Clock, config: Config) -> bool {
        self.age(now) > config.stale_after()
    }

    /// The bell truncates the age to seconds before comparing. Health uses the full age.
    pub fn bell_stale(self, now: Clock, config: Config) -> bool {
        self.age(now).as_secs() > config.stale_after().as_secs()
    }

    pub(crate) fn skip(&mut self) {
        self.consecutive_skips = self.consecutive_skips.saturating_add(1);
        if self.consecutive_skips >= 2 {
            self.alert = Some(CollectionAlert::RepeatedSkips(self.consecutive_skips));
        }
    }

    pub(crate) fn finish(&mut self, now: Clock, outcome: Outcome) -> bool {
        self.last_finished_monotonic = now.monotonic;
        self.collected = true;
        let success = match outcome {
            Outcome::Success | Outcome::Collection { .. } => {
                self.collectors_ran_since_start = true;
                self.consecutive_skips = 0;
                self.alert = None;
                // A normal gather rebuilds the bell even in a total outage.
                !matches!(outcome, Outcome::Collection { configured, platforms_ok: 0 } if configured > 0)
            }
            Outcome::Failed => {
                self.alert = Some(CollectionAlert::Failed);
                false
            }
            Outcome::TimedOut => {
                self.alert = Some(CollectionAlert::TimedOut);
                false
            }
            Outcome::Cancelled => false,
        };
        if success {
            self.last_success_wall = Some(now.wall);
        }
        success
    }
}
