//! Core Desktop application context (`DesktopApp`) implementing B19a rows:
//! L01 (`startup`), L02 (`dom_ready`), L03 (`shutdown`), L08 (`get_language_state`),
//! L09 (`set_language`), L10 (`get_settings_state`), L11 (`save_settings`),
//! L12 (`complete_onboarding`), E01 (`get_app_state`), E14 (`notifications`),
//! D12 (`fail_start` / `app:error`), D15 (`logs_dir` / rotation), and K06
//! (`get_credentials` / `save_credentials`).

use crate::credentials::{self, CredentialError};
use crate::events::{AppEvent, ERR_STILL_STARTING, EventSink};
use crate::language::{
    LanguageState, build_language_state, resolve_active_locale, tray_labels_for,
    validate_language_code,
};
use crate::logs::{DEFAULT_LOG_CAP_BYTES, RotatingLogWriter, ensure_logs_dir};
use crate::notifications::{Notification, NotificationInputs, build_notifications};
use crate::settings::{
    CollectorSetting, IpChecksView, SettingsState, apply_settings, build_env_settings,
    effective_isolation, supported_currencies,
};
use crate::state::{
    AppState, DeploymentRecord, EarningsRecord, EarningsSummary, PendingDeviceLink, ReminderItem,
    RemindersView, RouteState,
};
use crate::traits::{
    ContainerRuntime, Firewall, Keychain, KeychainBackendAdapter, ServiceRegistrar,
};
use crate::window_fit::{DomReadyPlan, fit_window};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use cashpilot_desktop_runtime::config::{
    DesktopConfig, carry_over_env_into_config, detect_desktop_1x, load_config, save_config,
};
use cashpilot_desktop_runtime::crypto::MasterKey;
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_FLEET_KEY, FALLBACK_FLEET_KEY, Secret, has_any_ciphertext, read_secret,
    resolve_master_key, write_secret,
};
use cashpilot_store_desktop::Store;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Bundle of the four Wave 0 engine trait objects.
#[derive(Clone)]
pub struct Engines {
    pub runtime: Arc<dyn ContainerRuntime>,
    pub keychain: Arc<dyn Keychain>,
    pub registrar: Arc<dyn ServiceRegistrar>,
    pub firewall: Arc<dyn Firewall>,
}

/// Optional catalog metadata supplied by Wave 1 crates (or tests) for `GetSettingsState`
/// and `GetAppState` / notification bell checks.
#[derive(Debug, Clone, Default)]
pub struct CatalogEntryMeta {
    pub slug: String,
    pub name: String,
    pub image: String,
    pub collector_type: String,
    pub manual_only: bool,
    pub required_credential_keys: Vec<String>,
}

/// Inputs to [`DesktopApp::startup`].
#[derive(Debug, Clone)]
pub struct StartupOptions {
    pub app_dir: PathBuf,
    pub env: BTreeMap<String, String>,
    pub os_locales: Vec<String>,
    pub hostname: String,
    pub allow_mint_master_key: bool,
    pub catalog_meta: Vec<CatalogEntryMeta>,
    pub translations: BTreeMap<String, BTreeMap<String, String>>,
}

impl StartupOptions {
    pub fn new(app_dir: impl Into<PathBuf>) -> Self {
        Self {
            app_dir: app_dir.into(),
            env: BTreeMap::new(),
            os_locales: Vec::new(),
            hostname: "localhost".to_owned(),
            allow_mint_master_key: true,
            catalog_meta: Vec::new(),
            translations: BTreeMap::new(),
        }
    }
}

struct RunningCore {
    app_dir: PathBuf,
    logs_dir: PathBuf,
    log_writer: Arc<RotatingLogWriter>,
    config: DesktopConfig,
    store: Store,
    master_key: MasterKey,
    fleet_key: String,
    os_locales: Vec<String>,
    active_locale: String,
    hostname: String,
    catalog_meta: Vec<CatalogEntryMeta>,
    translations: BTreeMap<String, BTreeMap<String, String>>,
    unlinked_devices: BTreeMap<String, Vec<String>>,
    reminders: Vec<ReminderItem>,
}

enum Lifecycle {
    Starting,
    Ready(Box<RunningCore>),
    Failed(String),
    Stopped,
}

type ShutdownHook = Box<dyn FnOnce() + Send>;

/// Shared Desktop application context owned by the GUI and headless daemon.
pub struct DesktopApp {
    engines: Engines,
    events: Arc<dyn EventSink>,
    state: Mutex<Lifecycle>,
    shutdown_hooks: Mutex<Vec<ShutdownHook>>,
}

impl DesktopApp {
    pub fn new(engines: Engines, events: Arc<dyn EventSink>) -> Self {
        Self {
            engines,
            events,
            state: Mutex::new(Lifecycle::Starting),
            shutdown_hooks: Mutex::new(Vec::new()),
        }
    }

    pub fn engines(&self) -> &Engines {
        &self.engines
    }

    /// Emit an `app:error` event (D12).
    pub fn emit_error(&self, scope: &str, err: &str) {
        self.events.emit(AppEvent::Error {
            scope: scope.to_owned(),
            error: err.to_owned(),
        });
    }

    /// Emit an advisory `app:notice` event (D12).
    pub fn emit_notice(&self, scope: &str, message: &str) {
        self.events.emit(AppEvent::Notice {
            scope: scope.to_owned(),
            message: message.to_owned(),
        });
    }

    /// Record a fatal startup failure, emit `app:error`, and store `"<scope>: <err>"`
    /// so every subsequent `ready()` call surfaces it immediately (D12).
    pub fn fail_start(&self, scope: &str, err: &str) -> String {
        self.emit_error(scope, err);
        let formatted = format!("{scope}: {err}");
        *self.state.lock().unwrap() = Lifecycle::Failed(formatted.clone());
        formatted
    }

    /// Check whether `Startup` has completed.
    /// Returns `ERR_STILL_STARTING` while starting, or the stored `fail_start` error.
    pub fn ready(&self) -> Result<(), String> {
        let guard = self.state.lock().unwrap();
        match &*guard {
            Lifecycle::Ready(_) => Ok(()),
            Lifecycle::Starting => Err(ERR_STILL_STARTING.to_owned()),
            Lifecycle::Failed(err) => Err(err.clone()),
            Lifecycle::Stopped => Err("app has stopped".to_owned()),
        }
    }

    /// L01: Initialize config, logs folder, SQLite store, master key, and fleet key.
    pub fn startup(&self, opts: StartupOptions) -> Result<(), String> {
        // D15: ensure <appDir>/logs exists with private permissions.
        let logs_dir = match ensure_logs_dir(&opts.app_dir) {
            Ok(dir) => dir,
            Err(err) => return Err(self.fail_start("logs", &err.to_string())),
        };
        let log_writer = Arc::new(RotatingLogWriter::new(
            logs_dir.join("desktop.log"),
            DEFAULT_LOG_CAP_BYTES,
        ));

        // Load config.json and check Desktop 1.x refusal + 6-var carry-over.
        let (mut cfg, existed) = match load_config(&opts.app_dir) {
            Ok(res) => res,
            Err(err) => return Err(self.fail_start("config", &err)),
        };
        if let Some(reason) = detect_desktop_1x(&opts.app_dir, &cfg) {
            return Err(self.fail_start("config", &reason));
        }
        let carried = carry_over_env_into_config(&mut cfg, &opts.env);
        if (!existed || !carried.is_empty())
            && let Err(err) = save_config(&opts.app_dir, &cfg)
        {
            return Err(self.fail_start("config", &err));
        }

        // Open SQLite store with accounts schema (B17c).
        let data_dir = opts.app_dir.join("data");
        let store = match Store::open_with_accounts(&data_dir) {
            Ok(st) => st,
            Err(err) => return Err(self.fail_start("store", &err.to_string())),
        };

        // Resolve master key with the B17c no-mint rule.
        let has_ct = match has_any_ciphertext(Some(store.connection()), &opts.app_dir) {
            Ok(v) => v,
            Err(err) => return Err(self.fail_start("keychain", &err)),
        };
        let kc_adapter = KeychainBackendAdapter(self.engines.keychain.as_ref());
        let resolved_key = match resolve_master_key(
            &kc_adapter,
            &opts.app_dir,
            has_ct,
            opts.allow_mint_master_key,
        ) {
            Ok(k) => k,
            Err(err) => return Err(self.fail_start("keychain", &err.to_string())),
        };

        // Fleet API key is non-fatal (matches Go app.go:361-366).
        let fleet_key = match ensure_fleet_api_key(&kc_adapter, &opts.app_dir) {
            Ok(key) => key,
            Err(err) => {
                self.emit_error("fleet-api", &err);
                String::new()
            }
        };

        let (_, active_locale) = resolve_active_locale(&cfg.language, &opts.os_locales, &[]);

        let core = RunningCore {
            app_dir: opts.app_dir,
            logs_dir,
            log_writer,
            config: cfg,
            store,
            master_key: resolved_key.key,
            fleet_key,
            os_locales: opts.os_locales,
            active_locale,
            hostname: opts.hostname,
            catalog_meta: opts.catalog_meta,
            translations: opts.translations,
            unlinked_devices: BTreeMap::new(),
            reminders: Vec::new(),
        };

        *self.state.lock().unwrap() = Lifecycle::Ready(Box::new(core));
        Ok(())
    }

    /// L02: Compute the `DomReady` window fit, primary-screen placement, and tray labels.
    pub fn dom_ready(&self, work_area: Option<(i32, i32)>) -> DomReadyPlan {
        let (work_w, work_h) = work_area.unwrap_or((0, 0));
        let (fit, resize_needed) = fit_window(work_w, work_h);
        let active_locale = {
            let guard = self.state.lock().unwrap();
            match &*guard {
                Lifecycle::Ready(core) => core.active_locale.clone(),
                _ => cashpilot_i18n::SOURCE.to_owned(),
            }
        };
        let (show_label, quit_label) = tray_labels_for(&active_locale);
        DomReadyPlan {
            fit,
            resize_needed,
            show: true,
            position_primary: true,
            tray_show_label: show_label.to_owned(),
            tray_quit_label: quit_label.to_owned(),
        }
    }

    /// Register a background job stop/drain hook to be executed during `shutdown()` (L03).
    pub fn register_shutdown_hook(&self, hook: impl FnOnce() + Send + 'static) {
        self.shutdown_hooks.lock().unwrap().push(Box::new(hook));
    }

    /// L03: Stop/drain all registered background jobs, flush logs, and close the store.
    /// Idempotent across repeated calls.
    pub fn shutdown(&self) -> Result<(), String> {
        let hooks: Vec<ShutdownHook> = {
            let mut guard = self.shutdown_hooks.lock().unwrap();
            std::mem::take(&mut *guard)
        };
        for hook in hooks {
            hook();
        }

        let prev = {
            let mut guard = self.state.lock().unwrap();
            std::mem::replace(&mut *guard, Lifecycle::Stopped)
        };
        if let Lifecycle::Ready(core) = prev {
            let _ = core.log_writer.close();
            core.store
                .close()
                .map_err(|e| format!("failed to close desktop store: {e}"))?;
        }
        Ok(())
    }

    /// D15: Return the initialized `<appDir>/logs` path and shared rotating log writer.
    pub fn logs_dir(&self) -> Result<PathBuf, String> {
        let guard = self.state.lock().unwrap();
        let core = require_ready(&guard)?;
        Ok(core.logs_dir.clone())
    }

    pub fn log_writer(&self) -> Result<Arc<RotatingLogWriter>, String> {
        let guard = self.state.lock().unwrap();
        let core = require_ready(&guard)?;
        Ok(Arc::clone(&core.log_writer))
    }

    /// L08: Return the active, saved, and system language state.
    pub fn get_language_state(&self, webview: &[String]) -> Result<LanguageState, String> {
        let mut guard = self.state.lock().unwrap();
        let core = require_ready_mut(&mut guard)?;
        let (system, active) =
            resolve_active_locale(&core.config.language, &core.os_locales, webview);
        core.active_locale = active.clone();
        let msgs = core.translations.get(&active).cloned();
        Ok(build_language_state(
            &core.config.language,
            &system,
            &active,
            msgs,
        ))
    }

    /// L09: Validate, persist, and immediately apply a language preference.
    pub fn set_language(&self, code: &str, webview: &[String]) -> Result<LanguageState, String> {
        validate_language_code(code)?;
        let mut guard = self.state.lock().unwrap();
        let core = require_ready_mut(&mut guard)?;
        let mut updated = core.config.clone();
        updated.language = code.to_owned();
        save_config(&core.app_dir, &updated)?;
        core.config = updated;
        let (system, active) =
            resolve_active_locale(&core.config.language, &core.os_locales, webview);
        core.active_locale = active.clone();
        let msgs = core.translations.get(&active).cloned();
        Ok(build_language_state(
            &core.config.language,
            &system,
            &active,
            msgs,
        ))
    }

    /// L10: Return the current Settings state (plain labels, dead settings dropped,
    /// collector credential presence checked via K06 decryption).
    pub fn get_settings_state(&self) -> Result<SettingsState, String> {
        let guard = self.state.lock().unwrap();
        let core = require_ready(&guard)?;
        let fleet_ui_url = format!(
            "http://{}:{}",
            core.config.fleet_bind_address, core.config.fleet_port
        );
        let environment =
            build_env_settings(&core.config, &core.app_dir, &core.fleet_key, &fleet_ui_url);

        let mut collectors = Vec::new();
        for entry in &core.catalog_meta {
            if entry.collector_type.is_empty() && !entry.manual_only {
                continue;
            }
            let configured =
                match credentials::get_credentials(&core.store, &core.master_key, &entry.slug) {
                    Ok(creds) => creds_configured(&creds, &entry.required_credential_keys),
                    Err(err) => {
                        self.emit_error("credentials", &err.to_string());
                        false
                    }
                };
            collectors.push(CollectorSetting {
                slug: entry.slug.clone(),
                name: entry.name.clone(),
                configured,
                collector: entry.collector_type.clone(),
            });
        }

        let ip_mode = if core.config.ip_checks.trim().is_empty() {
            "local".to_owned()
        } else {
            core.config.ip_checks.clone()
        };

        Ok(SettingsState {
            environment,
            collectors,
            config: core.config.clone(),
            ip_checks: IpChecksView {
                mode: ip_mode,
                lists: Vec::new(),
            },
        })
    }

    /// L11: Validate, persist, and apply settings changes, emitting `app:notice`
    /// when fleet listener settings require a restart.
    pub fn save_settings(
        &self,
        values: &BTreeMap<String, String>,
    ) -> Result<SettingsState, String> {
        let outcome = {
            let mut guard = self.state.lock().unwrap();
            let core = require_ready_mut(&mut guard)?;
            let mut updated = core.config.clone();
            let outcome = apply_settings(&mut updated, values)?;
            save_config(&core.app_dir, &updated)?;
            core.config = updated;
            outcome
        };

        if outcome.fleet_restart_needed {
            self.emit_notice(
                "fleet-api",
                "Restart CashPilotClub Desktop for the new fleet address or port to take effect.",
            );
        }
        if outcome.isolation_changed {
            let _ = self.engines.firewall.reconcile_fence();
        }
        self.get_settings_state()
    }

    /// L12: Mark first-run onboarding complete and persist `config.json`.
    pub fn complete_onboarding(&self) -> Result<(), String> {
        let mut guard = self.state.lock().unwrap();
        let core = require_ready_mut(&mut guard)?;
        let mut updated = core.config.clone();
        updated.first_run_complete = true;
        save_config(&core.app_dir, &updated)?;
        core.config = updated;
        Ok(())
    }

    /// K06: Read and decrypt stored credentials for `slug`.
    pub fn get_credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, CredentialError> {
        let guard = self.state.lock().unwrap();
        let core = require_ready(&guard).map_err(CredentialError::Sqlite)?;
        credentials::get_credentials(&core.store, &core.master_key, slug)
    }

    /// K06: Encrypt and persist credentials for `slug`.
    pub fn save_credentials(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<(), CredentialError> {
        let mut guard = self.state.lock().unwrap();
        let core = require_ready_mut(&mut guard).map_err(CredentialError::Sqlite)?;
        credentials::save_credentials(&mut core.store, &core.master_key, slug, values)
    }

    /// Set unlinked device IDs reported by collectors (for E14 notification bell).
    pub fn set_unlinked_devices(
        &self,
        unlinked: BTreeMap<String, Vec<String>>,
    ) -> Result<(), String> {
        let mut guard = self.state.lock().unwrap();
        let core = require_ready_mut(&mut guard)?;
        core.unlinked_devices = unlinked;
        Ok(())
    }

    /// Set evaluated reminder items (for E01 / E14 notification bell).
    pub fn set_reminders(&self, reminders: Vec<ReminderItem>) -> Result<(), String> {
        let mut guard = self.state.lock().unwrap();
        let core = require_ready_mut(&mut guard)?;
        core.reminders = reminders;
        Ok(())
    }

    /// E14: Compute the notification bell entries from live store, runtime, and reminders.
    pub fn notifications(&self) -> Result<Vec<Notification>, String> {
        let runtime_status = self.engines.runtime.status();
        let guard = self.state.lock().unwrap();
        let core = require_ready(&guard)?;
        let deployments = query_deployments(&core.store)?;
        let earnings = query_latest_earnings(&core.store)?;
        let pending_links = query_pending_device_links(&core.store)?;
        let outdated = outdated_services(&deployments, &core.catalog_meta);
        let names = service_name_map(&core.catalog_meta);
        let joined = core.config.mode == "follower";
        let reminders = if joined { &[][..] } else { &core.reminders[..] };

        Ok(build_notifications(&NotificationInputs {
            runtime: &runtime_status,
            joined,
            deployments: &deployments,
            outdated_slugs: &outdated,
            service_names: &names,
            earnings: &earnings,
            unlinked_devices: &core.unlinked_devices,
            pending_device_links: &pending_links,
            reminders,
        }))
    }

    /// E01: Assemble the full `AppState` snapshot matching Go `GetAppState`.
    pub fn get_app_state(&self) -> Result<AppState, String> {
        let runtime_status = self.engines.runtime.status();
        let isolation = Some(self.engines.firewall.fence_status());

        let guard = self.state.lock().unwrap();
        let core = require_ready(&guard)?;

        let deployments = query_deployments(&core.store)?;
        let earnings = query_latest_earnings(&core.store)?;
        let service_details = query_service_details(&core.store)?;
        let pending_links = query_pending_device_links(&core.store)?;
        let outdated = outdated_services(&deployments, &core.catalog_meta);
        let names = service_name_map(&core.catalog_meta);
        let joined = core.config.mode == "follower";
        let active_reminders = if joined {
            Vec::new()
        } else {
            core.reminders.clone()
        };

        let notifications = build_notifications(&NotificationInputs {
            runtime: &runtime_status,
            joined,
            deployments: &deployments,
            outdated_slugs: &outdated,
            service_names: &names,
            earnings: &earnings,
            unlinked_devices: &core.unlinked_devices,
            pending_device_links: &pending_links,
            reminders: &active_reminders,
        });

        let mut retrying_devices = BTreeMap::new();
        for link in &pending_links {
            if !link.gave_up {
                retrying_devices.insert(link.slug.clone(), link.device_id.clone());
            }
        }

        let reminders_view = RemindersView {
            joined,
            server_url: if joined {
                core.config.upstream_url.trim_end_matches('/').to_owned()
            } else {
                String::new()
            },
            unknown: false,
            items: active_reminders,
            muted: Vec::new(),
        };

        let summary = EarningsSummary {
            display_currency: core.config.display_currency.clone(),
            ..EarningsSummary::default()
        };

        let route = RouteState {
            proxied_only: core.config.proxied_only.unwrap_or(false),
            ..RouteState::default()
        };

        let mut cfg_view = core.config.clone();
        cfg_view.isolation = effective_isolation(&cfg_view.isolation).to_owned();

        Ok(AppState {
            config: core.config.clone(),
            runtime: runtime_status,
            services: Vec::new(),
            deployments,
            outdated_services: outdated,
            earnings,
            guides: Vec::new(),
            notifications,
            currencies: supported_currencies(),
            summary,
            health: BTreeMap::new(),
            producer_states: BTreeMap::new(),
            service_details,
            fleet: None,
            pairing: None,
            server_commands: None,
            hostname: core.hostname.clone(),
            collector_fields: BTreeMap::new(),
            credential_checks: Vec::new(),
            scaling: BTreeMap::new(),
            copies: BTreeMap::new(),
            added_devices: BTreeMap::new(),
            retrying_devices,
            state_backups: Vec::new(),
            drift: BTreeMap::new(),
            isolation,
            route,
            reminders: reminders_view,
            stalls: Vec::new(),
            stalls_server: String::new(),
            worker_targets: Vec::new(),
            release_notice: None,
        })
    }

    /// Execute a read-only closure against the live SQLite store (for Wave 1 crates and tests).
    pub fn with_store<T>(&self, f: impl FnOnce(&Store) -> T) -> Result<T, String> {
        let guard = self.state.lock().unwrap();
        let core = require_ready(&guard)?;
        Ok(f(&core.store))
    }

    /// Execute a mutable closure against the live SQLite store (for Wave 1 crates and tests).
    pub fn with_store_mut<T>(&self, f: impl FnOnce(&mut Store) -> T) -> Result<T, String> {
        let mut guard = self.state.lock().unwrap();
        let core = require_ready_mut(&mut guard)?;
        Ok(f(&mut core.store))
    }
}

fn require_ready(lifecycle: &Lifecycle) -> Result<&RunningCore, String> {
    match lifecycle {
        Lifecycle::Ready(core) => Ok(core),
        Lifecycle::Starting => Err(ERR_STILL_STARTING.to_owned()),
        Lifecycle::Failed(err) => Err(err.clone()),
        Lifecycle::Stopped => Err("app has stopped".to_owned()),
    }
}

fn require_ready_mut(lifecycle: &mut Lifecycle) -> Result<&mut RunningCore, String> {
    match lifecycle {
        Lifecycle::Ready(core) => Ok(core),
        Lifecycle::Starting => Err(ERR_STILL_STARTING.to_owned()),
        Lifecycle::Failed(err) => Err(err.clone()),
        Lifecycle::Stopped => Err("app has stopped".to_owned()),
    }
}

fn ensure_fleet_api_key(
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    app_dir: &Path,
) -> Result<String, String> {
    if let Some(secret) = read_secret(backend, app_dir, ACCOUNT_FLEET_KEY, FALLBACK_FLEET_KEY)
        .map_err(|e| e.to_string())?
    {
        let val = secret.expose().trim().to_owned();
        if !val.is_empty() {
            return Ok(val);
        }
    }
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| format!("failed to generate fleet key: {e}"))?;
    let key = URL_SAFE_NO_PAD.encode(raw);
    write_secret(
        backend,
        app_dir,
        ACCOUNT_FLEET_KEY,
        FALLBACK_FLEET_KEY,
        &Secret::new(key.clone()),
    )?;
    Ok(key)
}

fn creds_configured(creds: &BTreeMap<String, String>, required_keys: &[String]) -> bool {
    let has_any = creds.values().any(|v| !v.trim().is_empty());
    if !has_any {
        return false;
    }
    required_keys
        .iter()
        .all(|k| creds.get(k).is_some_and(|v| !v.trim().is_empty()))
}

fn service_name_map(meta: &[CatalogEntryMeta]) -> BTreeMap<String, String> {
    meta.iter()
        .map(|m| (m.slug.clone(), m.name.clone()))
        .collect()
}

fn outdated_services(deployments: &[DeploymentRecord], meta: &[CatalogEntryMeta]) -> Vec<String> {
    let by_slug: BTreeMap<&str, &CatalogEntryMeta> =
        meta.iter().map(|m| (m.slug.as_str(), m)).collect();
    let mut out = Vec::new();
    for dep in deployments {
        let Some(entry) = by_slug.get(dep.slug.as_str()) else {
            continue;
        };
        let want = if dep.custom_image.is_empty() {
            entry.image.as_str()
        } else {
            dep.custom_image.as_str()
        };
        if !dep.image.is_empty() && !want.is_empty() && dep.image != want {
            out.push(dep.slug.clone());
        }
    }
    out
}

fn query_deployments(store: &Store) -> Result<Vec<DeploymentRecord>, String> {
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT slug, container_id, name, image, status, runtime, cpu_percent, memory_mb,
                    custom_image, instances, wallet_address, created_at, updated_at
             FROM deployments ORDER BY slug ASC",
        )
        .map_err(|e| format!("failed to query deployments: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(DeploymentRecord {
                slug: row.get(0)?,
                container_id: row.get(1)?,
                name: row.get(2)?,
                image: row.get(3)?,
                status: row.get(4)?,
                runtime: row.get(5)?,
                cpu_percent: row.get(6)?,
                memory_mb: row.get(7)?,
                custom_image: row.get(8)?,
                instances: row.get(9)?,
                wallet_address: row.get(10)?,
                created_at: row.get(11)?,
                updated_at: row.get(12)?,
            })
        })
        .map_err(|e| format!("failed to map deployments: {e}"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| format!("failed to read deployment row: {e}"))?);
    }
    Ok(out)
}

fn query_latest_earnings(store: &Store) -> Result<Vec<EarningsRecord>, String> {
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT e.id, e.platform, e.balance, e.currency, e.error, e.error_kind, e.created_at
             FROM earnings e
             INNER JOIN (
                 SELECT platform, MAX(id) AS max_id FROM earnings GROUP BY platform
             ) latest ON e.id = latest.max_id
             ORDER BY e.platform ASC",
        )
        .map_err(|e| format!("failed to query latest earnings: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(EarningsRecord {
                id: row.get(0)?,
                platform: row.get(1)?,
                balance: row.get(2)?,
                currency: row.get(3)?,
                error: row.get(4)?,
                error_kind: row.get(5)?,
                created_at: row.get(6)?,
            })
        })
        .map_err(|e| format!("failed to map earnings: {e}"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| format!("failed to read earnings row: {e}"))?);
    }
    Ok(out)
}

fn query_service_details(store: &Store) -> Result<BTreeMap<String, String>, String> {
    let mut stmt = store
        .connection()
        .prepare("SELECT slug, detail FROM service_details ORDER BY slug ASC")
        .map_err(|e| format!("failed to query service_details: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| format!("failed to map service_details: {e}"))?;
    let mut out = BTreeMap::new();
    for r in rows {
        let (slug, detail) = r.map_err(|e| format!("failed to read service_detail row: {e}"))?;
        out.insert(slug, detail);
    }
    Ok(out)
}

fn query_pending_device_links(store: &Store) -> Result<Vec<PendingDeviceLink>, String> {
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT slug, device_id, attempts, first_at, next_at, gave_up
             FROM pending_device_links ORDER BY slug ASC, device_id ASC",
        )
        .map_err(|e| format!("failed to query pending_device_links: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(PendingDeviceLink {
                slug: row.get(0)?,
                device_id: row.get(1)?,
                attempts: row.get(2)?,
                first_at: row.get(3)?,
                next_at: row.get(4)?,
                gave_up: row.get::<_, i64>(5)? != 0,
            })
        })
        .map_err(|e| format!("failed to map pending_device_links: {e}"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| format!("failed to read pending_device_link row: {e}"))?);
    }
    Ok(out)
}
