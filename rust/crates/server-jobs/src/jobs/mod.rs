//! Dispatch for faithfully-ported jobs.
//! Unported jobs are cut from [`crate::IMPLEMENTED_JOBS`] and return [`Outcome::Failed`]
//! if ever invoked directly (never a fake [`Outcome::Success`]).

pub mod activity_hourly;
pub mod claims_tick;
pub mod collect;
pub mod exchange_rates;
pub mod health_check;
pub mod ip_checks;
pub mod maintenance;
pub mod network;
pub mod obligations;
pub mod proxy_cap_resets;
pub mod retry_device_links;
pub mod stale_workers;
pub mod startup_sync;
pub mod update_check;
pub mod windowed_signals;

use cashpilot_scheduler::{Job, Outcome};

use crate::ServerJobs;

pub async fn dispatch(jobs: &ServerJobs, job: Job) -> Outcome {
    match job {
        Job::Collect => collect::run_collect(jobs, None).await,
        Job::RetryDeviceLinks => retry_device_links::run_retry_device_links(jobs).await,
        Job::HealthCheck => health_check::run_health_check(jobs).await,
        Job::StaleWorkers => stale_workers::run_stale_workers(jobs).await,
        Job::WindowedSignals => windowed_signals::run_windowed_signals(jobs).await,
        Job::DataRetention => maintenance::run_data_retention(jobs).await,
        Job::RateBackfill => maintenance::run_rate_backfill(jobs).await,
        Job::ActivityHourly => activity_hourly::run_activity_hourly(jobs).await,
        Job::IpChecksHourly => ip_checks::run_ip_checks_hourly(jobs).await,
        Job::DbVacuum => maintenance::run_db_vacuum(jobs).await,
        Job::UpdateCheck => update_check::run_update_check(jobs).await,
        Job::UpdateCheckAndroid => update_check::run_update_check_android(jobs).await,
        Job::UpdateCheckSecurity => update_check::run_update_check_security(jobs).await,
        Job::ProxyCapResets => proxy_cap_resets::run_proxy_cap_resets(jobs).await,
        Job::Obligations => obligations::run_obligations(jobs).await,
        Job::ClaimsTick => claims_tick::run_claims_tick(jobs).await,
        Job::ExchangeRates => exchange_rates::run_exchange_rates(jobs).await,
        Job::ActivityPurge => network::run_activity_purge(jobs).await,
        Job::PrivacyPurge => network::run_privacy_purge(jobs).await,
        Job::ImageUpdates => match jobs.image_tick.get() {
            Some(tick) => tick().await,
            None => Outcome::Failed,
        },
        _ => Outcome::Failed,
    }
}
