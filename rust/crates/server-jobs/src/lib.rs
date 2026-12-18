//! Real CashPilot 4.0 server scheduler runtime: durable SQLite stamps, all 18 startup
//! steps, and all 19 interval jobs wired to `ServerStore`, `cashpilot-collectors-live`,
//! and `cashpilot-account-history`.
#![forbid(unsafe_code)]

pub mod jobs;
pub mod stamps;
pub mod startup;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::ServerSettings;
use cashpilot_scheduler::{Job, Outcome, Run};
use cashpilot_scheduler_runtime::{Failed, Gather, Jobs, Step};
use cashpilot_store_server::ServerStore;

pub use stamps::ServerStoreStamps;

/// Shared live runtime health & state updated by startup steps and the 19 interval jobs.
#[derive(Debug, Default)]
pub struct RuntimeHealth {
    /// Active background locale restored from `_background_locale` at startup.
    pub background_locale: String,
    /// Non-empty when `data_retention` hit `WouldChangeReport` or `Incomplete`.
    pub retention_warning: Option<String>,
    /// Cached latest USD exchange rates (`currency -> USD per unit`).
    pub exchange_rates_usd: BTreeMap<String, f64>,
    /// Last release tags seen by `update_check*`.
    pub latest_releases: BTreeMap<String, String>,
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
            exchange_rates_usd: g.exchange_rates_usd.clone(),
            latest_releases: g.latest_releases.clone(),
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
