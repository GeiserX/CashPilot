//! B19d, earnings: the Desktop earnings bindings and jobs, ported line by line
//! from CashPilot-Desktop `9aeb83bc`.
//!
//! Rows: K01–K03 ([`credentials`]), E02 + E15 + E16 ([`summary`]), E03 + E09 +
//! E10 ([`collect`]), E04–E06 ([`payouts`]), E07–E08 ([`reminders`]),
//! E11 ([`exchange`]), E12 ([`stall`]), E13 ([`noderead`]), E18 ([`history`]). The bindings
//! run on B19a's [`DesktopApp`]: its readiness gate, its store and K06 for the
//! saved credentials.

#![deny(unsafe_code)]

pub mod catalog;
pub mod collect;
pub mod credentials;
pub mod exchange;
pub mod fields;
pub mod history;
pub mod in_use;
pub mod legacy_messages;
pub mod link;
pub mod live_catalog;
pub mod live_collectors;
pub mod maintenance;
pub mod mysterium;
pub mod noderead;
pub mod payouts;
pub mod reminders;
pub mod stall;
pub mod store;
pub mod summary;
#[cfg(any(test, feature = "fakes"))]
pub mod testing;

use cashpilot_desktop_app::DesktopApp;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub use catalog::{
    Cashout, EarningsCatalog, EmptyEarningsCatalog, EnvField, FakeEarningsCatalog, NodeReadSpec,
    ServiceMeta, is_custom_slug,
};
pub use collect::{
    CollectError, Collected, CollectorRegistry, EarningsEvents, NoopEarningsEvents, PostCycle,
    ProviderError, SchedulerState, account_selector, redact_url_secrets, scrub_credentials,
};
#[cfg(any(test, feature = "fakes"))]
pub use collect::{FakeCollectorRegistry, RecordingEarningsEvents};
#[cfg(any(test, feature = "fakes"))]
pub use credentials::FakeCredentialChecker;
pub use credentials::{CheckResult, CredentialChecker, CredentialView};
pub use exchange::{Exchange, HttpRateSource, RateSource, RatesSnapshot};
pub use legacy_messages::{DESKTOP_READER_SLUGS, current_message, has_reader, reader_slugs};
pub use link::EarningsLink;
pub use live_catalog::{
    DesktopOverlay, GuestPolicy, LiveEarningsCatalog, OVERLAY_ALLOWED_FIELDS, OverlayError,
    ServiceOverlay,
};
pub use live_collectors::{CHECK_TIMEOUT, DeviceState, LiveCollectorRegistry, PreviousBalanceFn};
pub use maintenance::{
    AnnounceDeploymentsFn, ContainerLister, DesktopPostCycle, FleetSweeper, RuntimeContainers,
};
pub use mysterium::{DetailSaverFn, MystNode, NodeReaderFn, collect_mysterium, with_node_readings};
pub use reminders::RemindersView;
pub use store::{Payout, StoredEarnings};
pub use summary::{
    AccountBalance, CashoutProgress, DailyPoint, EarningsSummary, PointsBalance, ServiceEarning,
};

/// Wall clock, swappable in tests (Go swaps `credentialCheckNow` and passes
/// `now` into `computeEarningsSummaryAt` and `recordPayout`).
pub trait Clock: Send + Sync {
    /// Unix milliseconds, UTC.
    fn now_ms(&self) -> i64;

    fn now_unix(&self) -> i64 {
        self.now_ms().div_euclid(1000)
    }
}

/// The system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
}

/// A clock tests set by hand.
#[derive(Debug, Default)]
pub struct ManualClock(std::sync::atomic::AtomicI64);

impl ManualClock {
    pub fn new(ms: i64) -> Self {
        Self(std::sync::atomic::AtomicI64::new(ms))
    }

    pub fn set_ms(&self, ms: i64) {
        self.0.store(ms, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn advance_ms(&self, ms: i64) {
        self.0.fetch_add(ms, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// What the earnings bindings are built from.
pub struct EarningsDeps {
    pub catalog: Arc<dyn EarningsCatalog>,
    pub exchange: Arc<Exchange>,
    pub collectors: Arc<dyn CollectorRegistry>,
    /// Go's optional `credentialChecker`; `None` answers every test `unsupported`.
    pub checker: Option<Arc<dyn CredentialChecker>>,
    pub clock: Arc<dyn Clock>,
}

/// The earnings half of Go's `App`.
pub struct EarningsApp {
    pub(crate) app: Arc<DesktopApp>,
    pub(crate) catalog: Arc<dyn EarningsCatalog>,
    pub(crate) exchange: Arc<Exchange>,
    pub(crate) collectors: Arc<dyn CollectorRegistry>,
    pub(crate) checker: Option<Arc<dyn CredentialChecker>>,
    pub(crate) clock: Arc<dyn Clock>,
    /// Go `credentialsMu` with each slug's `explicitSaves`.
    /// Go `credentialChecks.last`, Unix ms.
    pub(crate) credential_checks: Mutex<BTreeMap<String, i64>>,
    pub(crate) sched: collect::SchedulerState,
    /// Go `App.stalls`; every check also feeds the notification bell.
    pub(crate) stalls: stall::StallAlerts,
    /// Serializes `reminder_action`'s read, decide and write.
    pub(crate) reminder_action_mu: Mutex<()>,
}

impl EarningsApp {
    pub fn new(app: Arc<DesktopApp>, deps: EarningsDeps) -> Arc<Self> {
        Arc::new(Self {
            catalog: deps.catalog,
            exchange: deps.exchange,
            collectors: deps.collectors,
            checker: deps.checker,
            clock: deps.clock,
            credential_checks: Mutex::new(BTreeMap::new()),
            sched: collect::SchedulerState::default(),
            stalls: stall::StallAlerts::for_app(Arc::clone(&app)),
            reminder_action_mu: Mutex::new(()),
            app,
        })
    }

    /// The stall alerts that Go's usage sampler checks after each sample
    /// (`usage_sampler.go:72`); a check here reaches the bell. Their message
    /// data is retained so the bell can render the active locale on read.
    pub fn stalls(&self) -> &stall::StallAlerts {
        &self.stalls
    }

    pub fn app(&self) -> &Arc<DesktopApp> {
        &self.app
    }

    pub fn exchange(&self) -> &Arc<Exchange> {
        &self.exchange
    }

    /// The window's language, `en` before one is chosen.
    pub(crate) fn locale(&self) -> String {
        self.app.active_locale().unwrap_or_else(|| "en".to_owned())
    }

    pub(crate) fn t(&self, key: &str, args: &[(&str, &str)]) -> String {
        cashpilot_desktop_app::i18n::t(&self.locale(), key, args)
    }
}
