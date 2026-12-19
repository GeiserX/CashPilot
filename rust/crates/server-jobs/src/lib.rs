//! Real CashPilot 4.0 server scheduler runtime: durable SQLite stamps,
//! faithfully-ported startup steps, and faithfully-ported interval jobs
//! wired to `ServerStore`, `cashpilot-collectors-live`, and `cashpilot-account-history`.
//!
//! Unported jobs and startup steps are intentionally excluded from
//! [`IMPLEMENTED_JOBS`] and [`IMPLEMENTED_STARTUP_STEPS`] (tracked as CARRIED in `PLAN.md`)
//! so they are neither registered nor stamped, and never return a fake `Success`.
#![forbid(unsafe_code)]

pub mod jobs;
pub mod stamps;
pub mod startup;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::ServerSettings;
use cashpilot_scheduler::{Job, Outcome, Run, StartupStep};
use cashpilot_scheduler_runtime::{Failed, Gather, Jobs, Step};
use cashpilot_store_server::ServerStore;

pub use stamps::ServerStoreStamps;

/// Jobs faithfully ported from 3.x and registered with the scheduler.
/// Every other `Job` variant is CARRIED in `PLAN.md` and excluded from registration.
pub const IMPLEMENTED_JOBS: &[Job] = &[
    Job::Collect,
    Job::DataRetention,
    Job::RateBackfill,
    Job::ActivityPurge,
    Job::DbVacuum,
    Job::ClaimsTick,
];

/// Startup steps faithfully ported from 3.x and executed before the scheduler starts.
/// Every other `StartupStep` variant is CARRIED in `PLAN.md` and excluded.
pub const IMPLEMENTED_STARTUP_STEPS: &[StartupStep] = &[
    StartupStep::VerifyKeyPersistence,
    StartupStep::VerifyKeyMatches,
    StartupStep::RestoreLocale,
    StartupStep::TrackConfiguredServices,
    StartupStep::SetupIfNoUsers,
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

/// Real `Jobs` implementation wired to `ServerStore`, live HTTP collectors, and `RuntimeHealth`.
#[derive(Clone)]
pub struct ServerJobs {
    pub store: ServerStore,
    pub settings: Arc<ServerSettings>,
    pub client: HttpClient,
    pub overrides: EndpointOverrides,
    pub health: Arc<Mutex<RuntimeHealth>>,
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
        Self {
            store,
            settings: Arc::new(settings),
            client,
            overrides,
            health: Arc::new(Mutex::new(health)),
        }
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
        let outcome = jobs::dispatch(self, run.job).await;
        self.record_run(run.job);
        outcome
    }

    async fn collect(&self, run: Run, gather: Gather) -> Outcome {
        let outcome = jobs::collect::run_collect(self, Some(gather)).await;
        self.record_run(run.job);
        outcome
    }
}
