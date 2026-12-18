//! Dispatch for all 19 interval jobs plus startup `ActivityPurge`.

pub mod collect;
pub mod device_links;
pub mod health;
pub mod maintenance;
pub mod network;
pub mod ops;
pub mod updates;

use cashpilot_scheduler::{Job, Outcome};

use crate::ServerJobs;

pub async fn dispatch(jobs: &ServerJobs, job: Job) -> Outcome {
    match job {
        Job::Collect => collect::run_collect(jobs, None).await,
        Job::RetryDeviceLinks => device_links::run_retry_device_links(jobs).await,
        Job::HealthCheck => health::run_health_check(jobs).await,
        Job::StaleWorkers => health::run_stale_workers(jobs).await,
        Job::WindowedSignals => health::run_windowed_signals(jobs).await,
        Job::DataRetention => maintenance::run_data_retention(jobs).await,
        Job::RateBackfill => maintenance::run_rate_backfill(jobs).await,
        Job::ActivityHourly => network::run_activity_hourly(jobs).await,
        Job::ActivityPurge => network::run_activity_purge(jobs).await,
        Job::IpChecksHourly => network::run_ip_checks_hourly(jobs).await,
        Job::DbVacuum => maintenance::run_db_vacuum(jobs).await,
        Job::UpdateCheck => updates::run_update_check(jobs, "cashpilot").await,
        Job::UpdateCheckAndroid => updates::run_update_check(jobs, "android").await,
        Job::UpdateCheckSecurity => updates::run_update_check_security(jobs).await,
        Job::ProxyCapResets => ops::run_proxy_cap_resets(jobs).await,
        Job::Obligations => ops::run_obligations(jobs).await,
        Job::ExchangeRates => ops::run_exchange_rates(jobs).await,
        Job::ImageUpdates => updates::run_image_updates(jobs).await,
        Job::ClaimsTick => ops::run_claims_tick(jobs).await,
        Job::RestoreSweep => ops::run_restore_sweep(jobs).await,
    }
}
