//! Faithfully-ported startup steps and lifecycle hooks wired to `ServerStore`.
//!
//! Unported `StartupStep` variants are excluded from [`crate::IMPLEMENTED_STARTUP_STEPS`]
//! and return `Err(Failed)` if called directly (never a silent `Ok(())`).

use cashpilot_collectors_live::fully_configured_slugs;
use cashpilot_scheduler::StartupStep;
use cashpilot_scheduler_runtime::{Failed, Step};
use cashpilot_store_server::format_setup_token_announcement;

use crate::ServerJobs;

pub async fn run_step(jobs: &ServerJobs, step: Step) -> Result<(), Failed> {
    match step {
        Step::Startup(StartupStep::VerifyKeyPersistence) => {
            // Key persistence was verified during `ServerStore::open`; verify handle is healthy.
            jobs.store.user_count().map(|_| ()).map_err(|_| Failed)
        }
        Step::Startup(StartupStep::VerifyKeyMatches) => {
            // Ensure legacy plaintext credentials (if any) are encrypted on boot.
            jobs.store
                .encrypt_legacy_plaintext_credentials()
                .map(|_| ())
                .map_err(|_| Failed)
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
            // R1-06 / app/main.py:3876-3882 + app/setup_token.py:
            // While zero users exist: seed from Umbrel token if set, reuse persisted `_setup_token`,
            // or generate `secrets.token_urlsafe(24)` equivalent, persist it, and log with `LOG_MARKER`.
            match jobs.store.ensure_setup_token_if_no_users(&jobs.settings) {
                Ok(Some(token)) => {
                    let line = format_setup_token_announcement(&token);
                    eprintln!("{line}");
                    if let Ok(mut health) = jobs.health.lock() {
                        health.setup_token = Some(token);
                        health.setup_token_log = Some(line);
                    }
                    Ok(())
                }
                Ok(None) => Ok(()),
                Err(_) => Err(Failed),
            }
        }
        // Cut/CARRIED startup steps must never silently return Ok(()).
        Step::Startup(_) => Err(Failed),
        // Runtime lifecycle hooks (not 3.x startup steps).
        Step::StartFleetListener
        | Step::StopFleetListener
        | Step::StopScheduler
        | Step::StopIpChecks
        | Step::CloseDatabase
        | Step::CloseCollectors => Ok(()),
    }
}
