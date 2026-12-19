//! Dispatch for faithfully-ported jobs.
//! Unported jobs are cut from [`crate::IMPLEMENTED_JOBS`] and return [`Outcome::Failed`]
//! if ever invoked directly (never a fake [`Outcome::Success`]).

pub mod collect;
pub mod maintenance;
pub mod network;
pub mod ops;

use cashpilot_scheduler::{Job, Outcome};

use crate::ServerJobs;

pub async fn dispatch(jobs: &ServerJobs, job: Job) -> Outcome {
    match job {
        Job::Collect => collect::run_collect(jobs, None).await,
        Job::DataRetention => maintenance::run_data_retention(jobs).await,
        Job::RateBackfill => maintenance::run_rate_backfill(jobs).await,
        Job::ActivityPurge => network::run_activity_purge(jobs).await,
        Job::DbVacuum => maintenance::run_db_vacuum(jobs).await,
        Job::ClaimsTick => ops::run_claims_tick(jobs).await,
        _ => Outcome::Failed,
    }
}
