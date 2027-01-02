//! Real CashPilot 4.0 server scheduler runtime: durable SQLite stamps,
//! faithfully-ported startup steps, and faithfully-ported interval jobs
//! wired to `ServerStore`, `cashpilot-collectors-live`, and `cashpilot-account-history`.
//!
//! Unported jobs and startup steps are intentionally excluded from
//! [`IMPLEMENTED_JOBS`] and [`IMPLEMENTED_STARTUP_STEPS`] so they are neither
//! registered nor stamped, and never return a fake `Success`.
#![forbid(unsafe_code)]

pub mod fleet_state;
pub mod identity_proof;
pub mod jobs;
pub mod network_state;
pub mod network_stats;
pub mod notify;
pub mod reward_snapshot;
pub mod stamps;
pub mod startup;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use cashpilot_catalog::Catalog;
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::ServerSettings;
use cashpilot_metrics_api::live as metrics;
use cashpilot_scheduler::{Action, Job, Outcome, Run, StartupStep};
use cashpilot_scheduler_runtime::{Failed, Gather, Jobs, Step};
use cashpilot_store_server::ServerStore;
use chrono::Utc;

pub use fleet_state::{CopyKey, FleetHealthState, LiveBellEntry, UnlinkedDeviceInfo};
pub use jobs::exchange_rates::{CRYPTO_IDS, ExchangeRatesCache, LiveRates};
pub use jobs::windowed_signals::{
    ProxiedStartError, WorkerCaller, WorkerJsonFuture, WorkerProxiedStartFuture,
    WorkerRestartFuture,
};
pub use network_state::{
    ActivityBellEntry, ActivityBellState, IpChecksState, UpdateCheckState, is_newer_release,
};
pub use network_stats::{NetworkStatsState, PoolHashrateReading};
pub use notify::NotifyConfig;
pub use stamps::ServerStoreStamps;

/// Jobs faithfully ported from 3.x and registered with the scheduler.
pub const IMPLEMENTED_JOBS: &[Job] = &[
    Job::Collect,
    Job::RetryDeviceLinks,
    Job::HealthCheck,
    Job::StaleWorkers,
    Job::WindowedSignals,
    Job::DataRetention,
    Job::RateBackfill,
    Job::ActivityHourly,
    Job::IpChecksHourly,
    Job::DbVacuum,
    Job::UpdateCheck,
    Job::UpdateCheckAndroid,
    Job::UpdateCheckSecurity,
    Job::ProxyCapResets,
    Job::Obligations,
    Job::ClaimsTick,
    Job::ExchangeRates,
    Job::ActivityPurge,
    Job::PrivacyPurge,
    Job::ImageUpdates,
    Job::RestoreSweep,
];

/// Startup steps faithfully ported from 3.x and executed before the scheduler starts,
/// in `BEFORE_START` order.
pub const IMPLEMENTED_STARTUP_STEPS: &[StartupStep] = &[
    StartupStep::VerifyKeyPersistence,
    StartupStep::VerifyKeyMatches,
    StartupStep::ReadIpConfig,
    StartupStep::RestoreLocale,
    StartupStep::LoadNotificationPreferences,
    StartupStep::WarmSessionEpochs,
    StartupStep::WarmCollectorAlerts,
    StartupStep::RefreshActivityBell,
    StartupStep::TrackConfiguredServices,
    StartupStep::SetupIfNoUsers,
    StartupStep::CheckNotificationChannels,
    StartupStep::BackfillIdentities,
    StartupStep::RestoreSweep,
];

/// Shared live runtime health & state updated by startup steps and implemented jobs.
#[derive(Debug, Default)]
pub struct RuntimeHealth {
    /// Active background locale restored from `_background_locale` at startup.
    pub background_locale: String,
    /// Non-empty when `data_retention` hit `WouldChangeReport` or `Incomplete`.
    pub retention_warning: Option<String>,
    /// Active first-run `_setup_token` (only populated when zero users exist at startup).
    pub setup_token: Option<String>,
    /// Full announcement line logged with `SETUP_TOKEN_LOG_MARKER` at startup.
    pub setup_token_log: Option<String>,
    /// Cached latest USD exchange rates (`currency -> USD per unit`).
    pub exchange_rates_usd: BTreeMap<String, f64>,
    /// Count of completed runs per job id (useful for diagnostics and tests).
    pub job_runs: BTreeMap<&'static str, u64>,
}

/// The server binds the same image runner used by HTTP once the fleet key is resolved.
pub type ImageTick =
    Arc<dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = Outcome> + Send>> + Send + Sync>;

/// The server binds the live restore-upload sweep once the HTTP router is constructed.
pub type RestoreSweepHook = Arc<dyn Fn() + Send + Sync>;

/// Real `Jobs` implementation wired to `ServerStore`, live HTTP collectors, and `RuntimeHealth`.
#[derive(Clone)]
pub struct ServerJobs {
    pub store: ServerStore,
    pub settings: Arc<ServerSettings>,
    pub client: HttpClient,
    pub overrides: EndpointOverrides,
    pub catalog: Arc<Catalog>,
    pub health: Arc<Mutex<RuntimeHealth>>,
    pub fleet: FleetHealthState,
    pub updates: UpdateCheckState,
    pub ip_checks: IpChecksState,
    pub activity_bell: ActivityBellState,
    pub session_epochs: Arc<Mutex<BTreeMap<i64, f64>>>,
    pub notify: NotifyConfig,
    pub rates: LiveRates,
    pub network_stats: NetworkStatsState,
    pub image_tick: Arc<OnceLock<ImageTick>>,
    pub worker_caller: Arc<OnceLock<Arc<dyn WorkerCaller>>>,
    /// Resolved fleet API key (`CASHPILOT_API_KEY` or `.fleet_key`), never logged.
    pub fleet_key: Arc<OnceLock<String>>,
    pub restore_sweep: Arc<OnceLock<RestoreSweepHook>>,
    /// Jobs that already printed an error line for their current run (so `observe`
    /// does not print a duplicate `Scheduler job ... failed` line for the same event).
    logged_job_errors: Arc<Mutex<std::collections::BTreeSet<Job>>>,
    /// Services named in the last log line about readings without a USD rate.
    logged_unpriced: Arc<Mutex<std::collections::BTreeSet<String>>>,
}

/// The service catalog compiled into the binary (`cashpilot-bundled-assets`),
/// never read from the source tree at run time.
fn load_default_catalog() -> Catalog {
    Catalog::load_entries(
        cashpilot_bundled_assets::service_entries().map(|(p, b)| (PathBuf::from(p), b)),
        cashpilot_bundled_assets::ratings_yml(),
    )
    .unwrap_or_default()
}

impl ServerJobs {
    pub fn new(
        store: ServerStore,
        settings: ServerSettings,
        client: HttpClient,
        overrides: EndpointOverrides,
    ) -> Self {
        let health = RuntimeHealth {
            background_locale: "en".to_owned(),
            ..RuntimeHealth::default()
        };
        let updates_enabled = settings.update_check;
        Self {
            store,
            settings: Arc::new(settings),
            client: client.clone(),
            overrides: overrides.clone(),
            catalog: Arc::new(load_default_catalog()),
            health: Arc::new(Mutex::new(health)),
            fleet: FleetHealthState::new(),
            updates: UpdateCheckState::new(updates_enabled),
            ip_checks: IpChecksState::new(),
            activity_bell: ActivityBellState::new(),
            session_epochs: Arc::new(Mutex::new(BTreeMap::new())),
            notify: NotifyConfig::default(),
            rates: LiveRates::with_provider(client, overrides),
            network_stats: NetworkStatsState::new(),
            image_tick: Default::default(),
            worker_caller: Default::default(),
            fleet_key: Default::default(),
            restore_sweep: Default::default(),
            logged_job_errors: Default::default(),
            logged_unpriced: Default::default(),
        }
    }

    pub fn with_fleet_key(self, key: impl Into<String>) -> Self {
        let k = key.into();
        if !k.is_empty() {
            let _ = self.fleet_key.set(k);
        }
        self
    }

    pub fn with_notify(mut self, notify: NotifyConfig) -> Self {
        self.notify = notify;
        self
    }

    pub fn with_catalog(mut self, catalog: Catalog) -> Self {
        self.catalog = Arc::new(catalog);
        self
    }

    /// Port of `app/catalog.py:payout_account_key(slug)`:
    /// returns `Some("{slug}_email")` when `cashout.min_after_first` is defined in the catalog.
    pub fn payout_account_key(&self, slug: &str) -> Option<String> {
        let svc = self.catalog.get(slug)?;
        let cashout = svc.data().get("cashout")?;
        if cashout.get("min_after_first").is_some_and(|v| !v.is_null()) {
            Some(format!("{slug}_email"))
        } else {
            None
        }
    }

    /// Whether the catalog marks `collector.account_setting_optional: true` for `slug`.
    pub fn account_setting_optional(&self, slug: &str) -> bool {
        self.catalog
            .get(slug)
            .is_some_and(|svc| svc.data()["collector"]["account_setting_optional"] == true)
    }

    pub fn health_snapshot(&self) -> RuntimeHealth {
        let g = self.health.lock().expect("health lock");
        RuntimeHealth {
            background_locale: g.background_locale.clone(),
            retention_warning: g.retention_warning.clone(),
            setup_token: g.setup_token.clone(),
            setup_token_log: g.setup_token_log.clone(),
            exchange_rates_usd: g.exchange_rates_usd.clone(),
            job_runs: g.job_runs.clone(),
        }
    }

    pub(crate) fn mark_job_error_logged(&self, job: Job) {
        if let Ok(mut set) = self.logged_job_errors.lock() {
            set.insert(job);
        }
    }

    fn clear_job_error_logged(&self, job: Job) {
        if let Ok(mut set) = self.logged_job_errors.lock() {
            set.remove(&job);
        }
    }

    fn take_job_error_logged(&self, job: Job) -> bool {
        self.logged_job_errors
            .lock()
            .map(|mut set| set.remove(&job))
            .unwrap_or(false)
    }

    fn record_run(&self, job: Job) {
        if let Ok(mut g) = self.health.lock() {
            *g.job_runs.entry(job.id()).or_insert(0) += 1;
        }
    }
}

impl Jobs for ServerJobs {
    async fn step(&self, step: Step) -> Result<(), Failed> {
        startup::run_step(self, step).await
    }

    async fn run(&self, run: Run) -> Outcome {
        self.clear_job_error_logged(run.job);
        let outcome = jobs::dispatch(self, run.job).await;
        self.record_run(run.job);
        outcome
    }

    async fn collect(&self, run: Run, gather: Gather) -> Outcome {
        self.clear_job_error_logged(run.job);
        let outcome = jobs::collect::run_collect(self, Some(gather)).await;
        self.record_run(run.job);
        outcome
    }

    fn observe(&self, action: Action) {
        self.observe_with(action, |line| eprintln!("{line}"));
    }
}

impl ServerJobs {
    pub fn observe_with(&self, action: Action, mut emit: impl FnMut(&str)) {
        match action {
            Action::CollectionSkipped { consecutive } => {
                let now_f = Utc::now().timestamp() as f64;
                metrics::inc("collection_lock_skips_total", &[], 1.0, now_f);
                if consecutive >= u64::from(jobs::collect::COLLECTION_LOCK_SKIP_ERROR_THRESHOLD) {
                    metrics::inc("collection_errors_total", &["collection"], 1.0, now_f);
                    emit(&format!(
                        "Collection already in progress ({consecutive} consecutive skips); previous run may be stuck"
                    ));
                }
            }
            Action::StopFleetListener | Action::StopScheduler => {
                self.fleet.mark_shutting_down();
            }
            Action::Cancel(run) if run.job == Job::Collect => {
                // Read the elapsed time first: raising the run number restarts the clock.
                let duration = self.fleet.current_collection_elapsed_secs();
                // Raise the run number immediately so any in-flight saving step stops before
                // starting further services. A started `spawn_blocking` item that already passed
                // the per-service run-ID check still finishes its own `save_earning` and side
                // effects, because Tokio cannot interrupt a running blocking closure and
                // cancellation does not take the database connection lock.
                self.fleet.begin_collection_run();
                if !self.fleet.is_shutting_down() {
                    let now_f = Utc::now().timestamp() as f64;
                    metrics::observe("collection_duration_seconds", &[], duration, now_f);
                    metrics::inc("collection_timeouts_total", &[], 1.0, now_f);
                    metrics::inc("collection_errors_total", &["collection"], 1.0, now_f);
                    metrics::inc("collection_runs_total", &["error"], 1.0, now_f);
                    metrics::set("collection_platforms_scraped", 0.0);
                    metrics::set(
                        "collection_collectors_configured",
                        self.fleet.last_collection_configured() as f64,
                    );
                    self.fleet.mark_collection_finished();
                    emit("Collection run timed out — a provider may be hanging");
                    self.mark_job_error_logged(Job::Collect);
                }
            }
            Action::Missed { job, .. } => {
                emit(&format!("Scheduler job {} missed", job.id()));
            }
            Action::Failed(run) if !self.take_job_error_logged(run.job) => {
                emit(&format!("Scheduler job {} failed", run.job.id()));
            }
            _ => {}
        }
    }
}
