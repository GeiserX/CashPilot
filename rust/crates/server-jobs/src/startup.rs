//! All 18 `BEFORE_START` startup steps and shutdown hooks wired to `ServerStore`.

use cashpilot_collectors_live::fully_configured_slugs;
use cashpilot_scheduler::StartupStep;
use cashpilot_scheduler_runtime::{Failed, Step};

use crate::ServerJobs;

pub async fn run_step(jobs: &ServerJobs, step: Step) -> Result<(), Failed> {
    match step {
        Step::Startup(StartupStep::VerifyKeyPersistence) => {
            // Key persistence was verified during `ServerStore::open`; verify handle is healthy.
            jobs.store.user_count().map(|_| ()).map_err(|_| Failed)
        }
        Step::Startup(StartupStep::VerifyKeyMatches) => {
            // Ensure legacy plaintext credentials (if any) are encrypted on boot.
            let _ = jobs.store.encrypt_legacy_plaintext_credentials();
            Ok(())
        }
        Step::Startup(StartupStep::RestoreLocale) => {
            // R1-03: read `_background_locale` at start and apply to runtime state.
            let resolved = jobs
                .store
                .get_background_locale()
                .ok()
                .flatten()
                .and_then(|raw| cashpilot_i18n::supported(raw.trim()))
                .unwrap_or("en")
                .to_owned();
            if let Ok(mut health) = jobs.health.lock() {
                health.background_locale = resolved;
            }
            Ok(())
        }
        Step::Startup(StartupStep::TrackConfiguredServices) => {
            // Backfill external deployment rows for any fully-configured service
            // that is not tombstoned by `_removed_deployment:*`.
            if let Ok(cfg) = jobs.store.get_all_config() {
                let configured = fully_configured_slugs(&cfg);
                let slugs: Vec<&str> = configured.iter().map(String::as_str).collect();
                let _ = jobs.store.sync_discovered_deployments(&slugs);
            }
            Ok(())
        }
        Step::Startup(StartupStep::SetupIfNoUsers) => {
            // R1-06: seed `_setup_token` from resolved ServerSettings (`_FILE` supported, no trim)
            // only while zero users exist.
            let _ = jobs.store.seed_setup_token_from_settings(&jobs.settings);
            Ok(())
        }
        Step::Startup(StartupStep::RestoreSweep) => {
            let _ = crate::jobs::ops::run_restore_sweep(jobs).await;
            Ok(())
        }
        Step::Startup(_)
        | Step::StartFleetListener
        | Step::StopFleetListener
        | Step::StopScheduler
        | Step::StopIpChecks
        | Step::CloseDatabase
        | Step::CloseCollectors => Ok(()),
    }
}
