//! Faithfully-ported startup steps and lifecycle hooks wired to `ServerStore`.
//!
//! Unported `StartupStep` variants are excluded from [`crate::IMPLEMENTED_STARTUP_STEPS`]
//! and return `Err(Failed)` if called directly (never a silent `Ok(())`).

use std::collections::BTreeSet;

use cashpilot_collectors_live::fully_configured_slugs;
use cashpilot_notification_store::{HistoryRow, Store as NotificationStore};
use cashpilot_notifications::{CONFIG_KEY as NOTIFY_PREFS_KEY, Preferences};
use cashpilot_scheduler::StartupStep;
use cashpilot_scheduler_runtime::{Failed, Step};
use cashpilot_store_server::format_setup_token_announcement;
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::Value;

use crate::ServerJobs;
use crate::fleet_state::{LiveBellEntry, MissingBellEntry};
use crate::notify::device_masks;

const WARM_ALERT_LIMIT: u32 = 100;
const BALANCE_READ_KEY: &str = "_balance_read_at:";

pub(crate) fn parse_timestamp(raw: Option<&str>) -> Option<DateTime<Utc>> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f") {
        return Some(naive.and_utc());
    }
    let head = raw.get(..19)?;
    NaiveDateTime::parse_from_str(&head.replace(' ', "T"), "%Y-%m-%dT%H:%M:%S")
        .ok()
        .map(|n| n.and_utc())
}

fn balance_read_at(jobs: &ServerJobs, slug: &str) -> Option<DateTime<Utc>> {
    let observed = jobs
        .fleet
        .inner
        .lock()
        .ok()
        .and_then(|g| g.balance_reads.get(slug).copied());
    let saved = jobs
        .store
        .get_config(&format!("{BALANCE_READ_KEY}{slug}"))
        .ok()
        .flatten()
        .as_deref()
        .and_then(|s| parse_timestamp(Some(s)));
    match (observed, saved) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

/// Port of `app/main.py:_restore_account_disabled`.
fn restore_account_disabled(jobs: &ServerJobs, alert: &HistoryRow) -> bool {
    let slug = &alert.subject;
    if jobs.catalog.is_discontinued(slug) {
        if let Ok(mut g) = jobs.fleet.inner.lock() {
            g.account_disabled_clear_failed.insert(slug.clone());
        }
        return false;
    }
    let category = alert.category.as_deref();
    let evidence = alert
        .account_evidence
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let mut collector_at = evidence
        .as_ref()
        .and_then(|e| e.get("collector_at"))
        .and_then(Value::as_str)
        .and_then(|s| parse_timestamp(Some(s)));
    if collector_at.is_none() && category == Some("collector") {
        collector_at = parse_timestamp(Some(&alert.created_at));
    }
    let read_at = balance_read_at(jobs, slug);
    let collector_active = category == Some("collector")
        && (collector_at.is_none() || read_at.is_none() || collector_at >= read_at);

    let mut copies = std::collections::BTreeMap::new();
    if let Some(saved_copies) = evidence
        .as_ref()
        .and_then(|e| e.get("copies"))
        .and_then(Value::as_array)
    {
        for item in saved_copies {
            let Some([worker, name, ts, renewing]) = item.as_array().map(Vec::as_slice) else {
                continue;
            };
            let wid = if worker.is_null() {
                None
            } else if let Some(id) = worker.as_i64() {
                Some(id)
            } else {
                continue;
            };
            let Some(name_str) = name.as_str() else {
                continue;
            };
            let at = ts.as_str().and_then(|s| parse_timestamp(Some(s)));
            let is_renewing = renewing.as_bool() == Some(true);
            if is_renewing || at.is_none() || read_at.is_none() || at > read_at {
                copies.insert((wid, name_str.to_owned()), (at, is_renewing));
            }
        }
    } else if category == Some("log") || alert.refused_at.is_some() {
        let at = parse_timestamp(alert.refused_at.as_deref());
        if at.is_none() || read_at.is_none() || at > read_at {
            copies.insert((None, String::new()), (at, false));
        }
    }

    if let Ok(mut g) = jobs.fleet.inner.lock() {
        if collector_active {
            g.collector_says_disabled.insert(slug.clone(), collector_at);
        }
        if !copies.is_empty() {
            g.disabled_by_logs.insert(slug.clone(), copies.clone());
        }
        if category.is_none() {
            g.restored_account_disabled.insert(slug.clone());
        } else if !collector_active && copies.is_empty() {
            g.account_disabled_clear_failed.insert(slug.clone());
            return false;
        }
        g.account_disabled
            .entry(slug.clone())
            .or_insert_with(|| alert.message.clone());
    }
    true
}

/// Port of `app/main.py:_warm_collector_alerts` (`:2081-2197`).
pub fn warm_collector_alerts(jobs: &ServerJobs) {
    let masks = device_masks(&jobs.catalog, None);
    let stored = jobs
        .store
        .with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, &masks)?;
            ns.list_alerts(WARM_ALERT_LIMIT)
        })
        .unwrap_or_else(|err| {
            eprintln!("Could not restore persisted alerts: {err}");
            Vec::new()
        });

    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut restored_entries: Vec<LiveBellEntry> = Vec::new();
    let mut restored_count = 0usize;
    for alert in &stored {
        if !matches!(
            alert.kind.as_str(),
            "collector"
                | "payout"
                | "flatline"
                | "worker"
                | "notice"
                | "container"
                | "missing"
                | "account_disabled"
                | "proxied"
                | "docker"
                | "stall"
                | "retention"
        ) {
            continue;
        }
        if !seen.insert((alert.kind.clone(), alert.subject.clone())) {
            continue;
        }
        if alert.kind == "account_disabled" && !restore_account_disabled(jobs, alert) {
            continue;
        }
        if alert.kind == "missing"
            && let Ok(mut g) = jobs.fleet.inner.lock()
        {
            g.missing_bell
                .entry(alert.subject.clone())
                .or_insert_with(MissingBellEntry::default);
        }
        if matches!(alert.kind.as_str(), "collector" | "notice" | "flatline") {
            let message = if alert.kind == "notice" {
                let svc_masks = device_masks(&jobs.catalog, Some(&alert.subject));
                let known: Vec<String> = jobs
                    .catalog
                    .get(&alert.subject)
                    .and_then(|svc| svc.data().get("device_link"))
                    .and_then(|dl| dl.get("id_env"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|id_env| match jobs.store.get_deployed_env_values(&alert.subject, id_env) {
                        Ok(vals) => vals.into_iter().collect(),
                        Err(err) => {
                            eprintln!(
                                "Could not read deployed {} device ids while restoring bell: {}",
                                alert.subject,
                                svc_masks.redact(&err.to_string())
                            );
                            Vec::new()
                        }
                    })
                    .unwrap_or_default();
                let known_refs: Vec<&str> = known.iter().map(String::as_str).collect();
                let masked_ids = svc_masks.mask_device_ids(&alert.message, &known_refs);
                svc_masks.redact(&masked_ids)
            } else if alert.kind == "collector" {
                device_masks(&jobs.catalog, Some(&alert.subject)).redact(&alert.message)
            } else {
                alert.message.clone()
            };
            let mut entry =
                LiveBellEntry::simple(alert.kind.clone(), alert.subject.clone(), message);
            entry.category = alert.category.clone();
            restored_entries.push(entry);
        }
        restored_count += 1;
    }
    jobs.fleet
        .set_collector_alerts_with_disabled(restored_entries, &jobs.catalog);

    // Restore `_collection_has_run` (collection_status -> restored alerts -> earnings).
    let last_attempt = jobs
        .store
        .with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, &masks)?;
            ns.last_collection_attempt()
        })
        .ok()
        .flatten();
    let has_run = if last_attempt.is_some() || restored_count > 0 {
        true
    } else {
        jobs.store.has_any_earnings().unwrap_or(false)
    };
    if let Ok(mut g) = jobs.fleet.inner.lock() {
        g.collection_has_run = has_run;
    }
}

pub async fn run_step(jobs: &ServerJobs, step: Step) -> Result<(), Failed> {
    match step {
        Step::StopIpChecks => {
            // Drain in-flight background alert pushes AFTER all scheduled jobs have ended
            // so a push started late during shutdown is never orphaned.
            jobs.fleet
                .drain_pushes(std::time::Duration::from_secs(5))
                .await;
            Ok(())
        }
        Step::StartFleetListener
        | Step::StopFleetListener
        | Step::StopScheduler
        | Step::CloseDatabase
        | Step::CloseCollectors => Ok(()),
        other => {
            let jobs = jobs.clone();
            tokio::task::spawn_blocking(move || run_step_sync(&jobs, other))
                .await
                .unwrap_or(Err(Failed))
        }
    }
}

fn run_step_sync(jobs: &ServerJobs, step: Step) -> Result<(), Failed> {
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
        Step::Startup(StartupStep::ReadIpConfig) => {
            // Port of `app/ip_quality.py:read_config`: best-effort IP-check config read at boot.
            if crate::jobs::ip_checks::read_ip_config(jobs).is_err() {
                eprintln!("IP checks could not read the config at startup");
            }
            Ok(())
        }
        Step::Startup(StartupStep::RestoreLocale) => {
            // Read `_background_locale` at start and apply to runtime state.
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
        Step::Startup(StartupStep::WarmSessionEpochs) => {
            if let Err(err) = crate::jobs::startup_sync::warm_session_epochs(jobs) {
                eprintln!("Could not warm session epochs at startup: {err}");
            }
            Ok(())
        }
        Step::Startup(StartupStep::BackfillIdentities) => {
            let _ = crate::jobs::startup_sync::backfill_identities(jobs);
            Ok(())
        }
        Step::Startup(StartupStep::LoadNotificationPreferences) => {
            // Port of `app/main.py:_load_notification_prefs` (`:3658-3665`):
            // best-effort read; fall back to defaults on error.
            let stored = jobs
                .store
                .get_config(NOTIFY_PREFS_KEY)
                .unwrap_or_else(|err| {
                    eprintln!(
                        "Could not read the notification settings, using the defaults: {err}"
                    );
                    None
                });
            jobs.fleet
                .set_notification_prefs(Preferences::load(stored.as_deref()));
            Ok(())
        }
        Step::Startup(StartupStep::WarmCollectorAlerts) => {
            warm_collector_alerts(jobs);
            Ok(())
        }
        Step::Startup(StartupStep::RefreshActivityBell) => {
            crate::jobs::activity_hourly::refresh_activity_bell(jobs, Utc::now());
            Ok(())
        }
        Step::Startup(StartupStep::TrackConfiguredServices) => {
            // Port of `app/main.py:_track_fully_configured_services`:
            // Backfill external deployment rows for any fully-configured service that is
            // in the catalog, not tombstoned by `_removed_deployment:*`, and not waiting
            // on an import (`_import_waiting:*`). Bookkeeping must never block startup.
            let res: Result<(), String> = (|| {
                let cfg = jobs.store.get_all_config().map_err(|e| e.to_string())?;
                let waiting = jobs
                    .store
                    .import_waiting_slugs()
                    .map_err(|e| e.to_string())?;
                let configured = fully_configured_slugs(&cfg);
                let slugs: Vec<&str> = configured
                    .iter()
                    .map(String::as_str)
                    .filter(|slug| {
                        !waiting.contains(*slug)
                            && jobs
                                .catalog
                                .get(slug)
                                .is_some_and(|svc| !svc.is_discontinued())
                    })
                    .collect();
                jobs.store
                    .sync_discovered_deployments(&slugs)
                    .map_err(|e| e.to_string())?;
                Ok(())
            })();
            if let Err(err) = res {
                eprintln!("Could not backfill tracking for stored credentials: {err}");
            }
            Ok(())
        }
        Step::Startup(StartupStep::SetupIfNoUsers) => {
            // While zero users exist: seed from Umbrel token if set, reuse persisted `_setup_token`,
            // or generate `secrets.token_urlsafe(24)` equivalent, persist it, and log with `LOG_MARKER`
            // (matching 3.x, which announces whatever `_setup_token` is active whenever no users exist).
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
        Step::Startup(StartupStep::CheckNotificationChannels) => {
            // Port of `app/main.py:3883-3897`: warn once loudly if no channel is configured.
            if !jobs.notify.is_enabled() {
                eprintln!(
                    "No notification channel configured — alerts will only appear in the UI bell, \
                     which somebody has to open. Set CASHPILOT_NTFY_URL, CASHPILOT_WEBHOOK_URL or \
                     the CASHPILOT_TELEGRAM_* variables to get offline workers, container outages \
                     and fleet alerts pushed out-of-band."
                );
            }
            Ok(())
        }
        Step::Startup(StartupStep::RestoreSweep) => {
            crate::jobs::restore_sweep::run_restore_sweep(jobs);
            Ok(())
        }
        // Cut/CARRIED startup steps must never silently return Ok(()).
        Step::Startup(_) => Err(Failed),
        // Async lifecycle hooks are handled in `run_step` before `spawn_blocking`.
        Step::StartFleetListener
        | Step::StopFleetListener
        | Step::StopScheduler
        | Step::StopIpChecks
        | Step::CloseDatabase
        | Step::CloseCollectors => Ok(()),
    }
}
