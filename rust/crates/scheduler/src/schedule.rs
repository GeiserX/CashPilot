use std::num::NonZeroU32;
use std::time::Duration;

use Job::*;

pub(crate) const MINUTE: Duration = Duration::from_secs(60);
pub(crate) const HOUR: Duration = Duration::from_secs(3600);
pub(crate) const DAY: Duration = Duration::from_secs(86400);
pub(crate) const WEEK: Duration = Duration::from_secs(604800);
pub const MISFIRE_GRACE: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub collection_interval_minutes: NonZeroU32,
    pub collection_timeout: Option<Duration>,
    pub updates_enabled: bool,
    /// When `Some`, only jobs in this slice are registered, ticked, or stamped.
    /// When `None`, all 19 interval jobs and all startup background jobs are enabled.
    pub enabled_jobs: Option<&'static [Job]>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            collection_interval_minutes: NonZeroU32::new(60).unwrap(),
            collection_timeout: None,
            updates_enabled: true,
            enabled_jobs: None,
        }
    }
}

impl Config {
    pub fn is_job_enabled(self, job: Job) -> bool {
        match self.enabled_jobs {
            Some(list) => list.contains(&job),
            None => true,
        }
    }
    pub fn timeout(self) -> Duration {
        let interval = MINUTE * self.collection_interval_minutes.get();
        match self.collection_timeout {
            Some(limit) if !limit.is_zero() => limit.min(interval * 9 / 10),
            _ => (interval * 4 / 5).min(MINUTE * 10),
        }
    }

    pub fn stale_after(self) -> Duration {
        MINUTE * self.collection_interval_minutes.get() * 5 / 2
    }

    /// All interval jobs, in registration order. Each coalesces to the newest
    /// slot, allows one instance and uses the same five-minute grace.
    pub fn jobs(self) -> [Schedule; 19] {
        [
            Collect.every(MINUTE * self.collection_interval_minutes.get()),
            RetryDeviceLinks.every(MINUTE * 3),
            HealthCheck.every(MINUTE * 5).starting_at(330),
            StaleWorkers.every(MINUTE * 2),
            WindowedSignals.every(MINUTE * 30),
            DataRetention.every(DAY),
            RateBackfill.every(DAY),
            ActivityHourly.every(HOUR),
            IpChecksHourly.every(HOUR).starting_at(135),
            DbVacuum.every(WEEK),
            UpdateCheck.every(MINUTE * 15),
            UpdateCheckAndroid.every(MINUTE * 15),
            UpdateCheckSecurity.every(MINUTE * 15),
            ProxyCapResets.every(HOUR),
            Obligations.every(HOUR),
            ExchangeRates.every(MINUTE * 15),
            ImageUpdates.every(MINUTE * 5),
            ClaimsTick.every(MINUTE * 30).starting_at(165),
            RestoreSweep.every(MINUTE * 5),
        ]
    }
}

/// The host completes these before starting the scheduler. Each step includes
/// the source's own conditional checks and handling of best-effort failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupStep {
    VerifyKeyPersistence,
    VerifyKeyMatches,
    CheckCaptcha,
    InitDatabase,
    ConnectShared,
    ReadIpConfig,
    RestoreLocale,
    LoadNotificationPreferences,
    WarmSessionEpochs,
    WarmCollectorAlerts,
    RefreshActivityBell,
    TrackConfiguredServices,
    SetupIfNoUsers,
    CheckNotificationChannels,
    LoadCatalog,
    RegisterReload,
    BackfillIdentities,
    RestoreSweep,
}

pub const BEFORE_START: &[StartupStep] = {
    use StartupStep::*;
    &[
        VerifyKeyPersistence,
        VerifyKeyMatches,
        CheckCaptcha,
        InitDatabase,
        ConnectShared,
        ReadIpConfig,
        RestoreLocale,
        LoadNotificationPreferences,
        WarmSessionEpochs,
        WarmCollectorAlerts,
        RefreshActivityBell,
        TrackConfiguredServices,
        SetupIfNoUsers,
        CheckNotificationChannels,
        LoadCatalog,
        RegisterReload,
        BackfillIdentities,
        StartupStep::RestoreSweep,
    ]
};

pub(crate) const BACKGROUND: &[Job] = &[
    UpdateCheck,
    UpdateCheckAndroid,
    UpdateCheckSecurity,
    DataRetention,
    RateBackfill,
    DbVacuum,
    ActivityPurge,
    ProxyCapResets,
    ExchangeRates,
    WindowedSignals,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Job {
    Collect,
    RetryDeviceLinks,
    HealthCheck,
    StaleWorkers,
    WindowedSignals,
    DataRetention,
    RateBackfill,
    ActivityHourly,
    IpChecksHourly,
    DbVacuum,
    UpdateCheck,
    UpdateCheckAndroid,
    UpdateCheckSecurity,
    ProxyCapResets,
    Obligations,
    ExchangeRates,
    ImageUpdates,
    ClaimsTick,
    RestoreSweep,
    /// Startup purges addresses without running the rest of the hourly job.
    ActivityPurge,
    /// Hourly privacy purge (24 h raw activity + 30 d IP-check cache).
    /// Registered on its own for its saved stamp, whether or not `ActivityHourly` and
    /// `IpChecksHourly` are.
    PrivacyPurge,
}

impl Job {
    pub fn id(self) -> &'static str {
        match self {
            Collect => "collect",
            RetryDeviceLinks => "retry_device_links",
            HealthCheck => "health_check",
            StaleWorkers => "stale_workers",
            WindowedSignals => "windowed_signals",
            DataRetention => "data_retention",
            RateBackfill => "rate_backfill",
            ActivityHourly => "activity_hourly",
            IpChecksHourly => "ip_checks_hourly",
            DbVacuum => "db_vacuum",
            UpdateCheck => "update_check",
            UpdateCheckAndroid => "update_check_android",
            UpdateCheckSecurity => "update_check_security",
            ProxyCapResets => "proxy_cap_resets",
            Obligations => "obligations",
            ExchangeRates => "exchange_rates",
            ImageUpdates => "image_updates",
            ClaimsTick => "claims_tick",
            RestoreSweep => "restore_sweep",
            ActivityPurge => "activity_purge",
            PrivacyPurge => "privacy_purge",
        }
    }

    pub fn is_update(self) -> bool {
        matches!(self, UpdateCheck | UpdateCheckAndroid | UpdateCheckSecurity)
    }

    fn every(self, interval: Duration) -> Schedule {
        Schedule {
            job: self,
            interval,
            first: interval,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    pub job: Job,
    pub interval: Duration,
    /// Offset from scheduler start, independent of completion time.
    pub first: Duration,
}

impl Schedule {
    fn starting_at(mut self, seconds: u64) -> Self {
        self.first = Duration::from_secs(seconds);
        self
    }
}

pub(crate) struct Timer {
    pub spec: Schedule,
    pub next: Duration,
}

impl Timer {
    /// Advance over *all* elapsed slots, even if the newest will be skipped.
    /// The intervals are whole seconds, but the start time may be fractional.
    pub fn take_due(&mut self, wall: Duration) -> Option<Duration> {
        let elapsed = wall.checked_sub(self.next)?;
        let seconds = elapsed.as_secs();
        let latest =
            self.next + Duration::from_secs(seconds - seconds % self.spec.interval.as_secs());
        self.next = latest.saturating_add(self.spec.interval);
        Some(latest)
    }
}
