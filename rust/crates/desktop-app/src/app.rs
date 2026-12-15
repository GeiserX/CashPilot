//! Core Desktop application context (`DesktopApp`) implementing B19a rows:
//! L01 (`startup`), L02 (`dom_ready`), L03 (`shutdown`), L08 (`get_language_state`),
//! L09 (`set_language`), L10 (`get_settings_state`), L11 (`save_settings`),
//! L12 (`complete_onboarding`), E01 (`get_app_state`), E14 (`notifications`),
//! D12 (`fail_start` / `app:error`), D15 (`logs_dir` / rotation), and K06
//! (`get_credentials` / `save_credentials` / `save_credentials_keeping` / `decrypt_column`).

use crate::credentials::{self, CredentialError};
use crate::events::{AppEvent, ERR_STILL_STARTING, EventSink};
use crate::i18n;
use crate::language::{
    LanguageState, build_language_state, resolve_active_locale, tray_labels_for,
    validate_language_code,
};
use crate::logs::{DEFAULT_LOG_CAP_BYTES, RotatingLogWriter, ensure_logs_dir, logs_dir};
use crate::notifications::{Notification, NotificationInputs, build_notifications};
use crate::settings::{
    CollectorSetting, IpChecksView, SettingsState, apply_settings, build_env_settings,
    effective_ip_checks_mode, first_lan_address, fleet_url_for, inspect_ip_quality_lists,
    join_host_port, supported_currencies, validate_server_url,
};
use crate::state::{
    AppState, DeploymentRecord, EarningsRecord, EarningsSummary, PendingDeviceLink, ReminderItem,
    RemindersView, RouteState,
};
use crate::traits::{
    CatalogProvider, ContainerRuntime, Firewall, FirewallRuleGuard, JoinRequest, Keychain,
    KeychainBackendAdapter, LanFence, PairingEnroller, SchedulerProvider, ServiceRegistrar,
    UpstreamProvider,
};
use crate::window_fit::{DomReadyPlan, fit_window};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, CONFIG_LOCK_FILE, DesktopConfig, PAIRING_FILE, Pairing, PairingCredential,
    carry_over_env_into_config, detect_desktop_1x, load_config, read_pairing, save_config,
};
use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey};
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_FLEET_KEY, ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER, ACCOUNT_PAIRING,
    ACCOUNT_PAIRING_ALT, FALLBACK_FLEET_KEY, FALLBACK_PAIRING, FALLBACK_PAIRING_ALT,
    KEYRING_SERVICE, Secret, read_secret, resolve_master_key_verified, write_secret,
};
use cashpilot_store_desktop::Store;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio_util::sync::CancellationToken;

thread_local! {
    static HELD_STORE_APPS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

struct StoreGuard<'a> {
    app_id: usize,
    guard: MutexGuard<'a, Option<Store>>,
}

impl Drop for StoreGuard<'_> {
    fn drop(&mut self) {
        HELD_STORE_APPS.with(|held| {
            let mut list = held.borrow_mut();
            if let Some(pos) = list.iter().rposition(|&id| id == self.app_id) {
                list.remove(pos);
            }
        });
    }
}

impl std::ops::Deref for StoreGuard<'_> {
    type Target = Option<Store>;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl std::ops::DerefMut for StoreGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

/// Bundle of the Wave 0 engine and domain provider trait objects.
#[derive(Clone)]
pub struct Engines {
    pub runtime: Arc<dyn ContainerRuntime>,
    pub lan_fence: Arc<dyn LanFence>,
    pub keychain: Arc<dyn Keychain>,
    pub registrar: Arc<dyn ServiceRegistrar>,
    pub firewall: Arc<dyn Firewall>,
    pub pairing: Arc<dyn PairingEnroller>,
    pub catalog: Arc<dyn CatalogProvider>,
    pub scheduler: Arc<dyn SchedulerProvider>,
    pub upstream: Arc<dyn UpstreamProvider>,
}

/// Catalog device-link metadata needed by E14 unlinked and gave-up notifications.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceLinkMeta {
    pub id_env: String,
    pub steps: String,
    pub url: String,
}

/// Catalog metadata supplied by Wave 1 crates (or tests) for `GetSettingsState`,
/// `GetAppState`, and E14 notification bell checks.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct CatalogEntryMeta {
    pub slug: String,
    pub name: String,
    pub image: String,
    pub collector_type: String,
    pub manual_only: bool,
    pub required_credential_keys: Vec<String>,
    pub device_link: Option<DeviceLinkMeta>,
}

/// Inputs to [`DesktopApp::startup`].
/// Custom `Debug` prints only the `env` keys, never their values.
#[derive(Clone)]
pub struct StartupOptions {
    pub app_dir: PathBuf,
    pub env: BTreeMap<String, String>,
    pub os_locales: Vec<String>,
    pub hostname: String,
    pub allow_mint_master_key: bool,
    pub catalog_meta: Vec<CatalogEntryMeta>,
    /// Optional per-locale translation overrides; when empty, embedded Desktop
    /// translations from `9aeb83bc` are used automatically.
    pub translations: BTreeMap<String, BTreeMap<String, String>>,
}

impl fmt::Debug for StartupOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env_keys: Vec<&str> = self.env.keys().map(String::as_str).collect();
        f.debug_struct("StartupOptions")
            .field("app_dir", &self.app_dir)
            .field("env_keys", &env_keys)
            .field("os_locales", &self.os_locales)
            .field("hostname", &self.hostname)
            .field("allow_mint_master_key", &self.allow_mint_master_key)
            .field("catalog_meta_len", &self.catalog_meta.len())
            .field("translations_len", &self.translations.len())
            .finish()
    }
}

impl StartupOptions {
    pub fn new(app_dir: impl Into<PathBuf>) -> Self {
        Self {
            app_dir: app_dir.into(),
            env: BTreeMap::new(),
            os_locales: Vec::new(),
            hostname: device_hostname(),
            allow_mint_master_key: true,
            catalog_meta: Vec::new(),
            translations: BTreeMap::new(),
        }
    }
}

/// Return this machine's hostname matching Go `runtime.DeviceHostname()`
/// (`internal/runtime/runtime.go:1629`): OS `gethostname()`, else `"desktop"`.
pub fn device_hostname() -> String {
    let raw = gethostname::gethostname();
    let trimmed = raw.to_string_lossy().trim().to_owned();
    if trimmed.is_empty() {
        "desktop".to_owned()
    } else {
        trimmed
    }
}

/// Split an OCI image reference into `(repo, tag, digest)`, matching Go
/// `internal/catalog/catalog.go` `splitImage`.
pub fn split_image(image: &str) -> (&str, &str, &str) {
    let (without_digest, digest) = match image.find('@') {
        Some(idx) => (&image[..idx], &image[idx + 1..]),
        None => (image, ""),
    };
    let last_slash = without_digest.rfind('/');
    let last_colon = without_digest.rfind(':');
    let (repo, tag) = match (last_colon, last_slash) {
        (Some(c), Some(s)) if c > s => (&without_digest[..c], &without_digest[c + 1..]),
        (Some(c), None) => (&without_digest[..c], &without_digest[c + 1..]),
        _ => (without_digest, ""),
    };
    (repo, tag, digest)
}

/// Report whether `deployed` is outdated relative to `catalog_image`, matching Go
/// `internal/catalog/catalog.go:1142` (`ImageOutdated`):
/// - `false` if either string is empty;
/// - `true` if the repository differs;
/// - `true` if both have non-empty digests and those digests differ;
/// - `false` for a tag-only difference of the same repository.
pub fn image_outdated(deployed: &str, catalog_image: &str) -> bool {
    if deployed.is_empty() || catalog_image.is_empty() {
        return false;
    }
    let (d_repo, _, d_digest) = split_image(deployed);
    let (c_repo, _, c_digest) = split_image(catalog_image);
    if d_repo != c_repo {
        return true;
    }
    !c_digest.is_empty() && !d_digest.is_empty() && c_digest != d_digest
}

struct RunningCore {
    app_dir: PathBuf,
    logs_dir: PathBuf,
    log_writer: Option<Arc<RotatingLogWriter>>,
    config: DesktopConfig,
    master_key: Arc<MasterKey>,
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
type PostSaveHook = Arc<dyn Fn(&crate::settings::SaveSettingsOutcome) + Send + Sync>;

/// Shared Desktop application context owned by the GUI and headless daemon.
///
/// `Store` lives behind its own `Mutex<Option<Store>>`, separate from `Mutex<Lifecycle>`,
/// and async engine calls (`runtime`, `lan_fence`, `firewall`) run with neither lock held.
pub struct DesktopApp {
    engines: Engines,
    events: Arc<dyn EventSink>,
    state: Mutex<Lifecycle>,
    store: Mutex<Option<Store>>,
    shutdown_hooks: Mutex<Vec<ShutdownHook>>,
    post_save_hooks: Mutex<Vec<PostSaveHook>>,
    cancel: CancellationToken,
}

impl DesktopApp {
    pub fn new(engines: Engines, events: Arc<dyn EventSink>) -> Self {
        Self {
            engines,
            events,
            state: Mutex::new(Lifecycle::Starting),
            store: Mutex::new(None),
            shutdown_hooks: Mutex::new(Vec::new()),
            post_save_hooks: Mutex::new(Vec::new()),
            cancel: CancellationToken::new(),
        }
    }

    /// Register a post-save hook invoked (with no locks held) after `save_settings` persists.
    pub fn register_post_save_hook(
        &self,
        hook: impl Fn(&crate::settings::SaveSettingsOutcome) + Send + Sync + 'static,
    ) {
        if let Ok(mut guard) = self.post_save_hooks.lock() {
            guard.push(Arc::new(hook));
        }
    }

    pub fn engines(&self) -> &Engines {
        &self.engines
    }

    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancel.child_token()
    }

    /// Signal cancellation to in-flight startup and background tasks without blocking.
    pub fn cancel(&self) {
        self.cancel.cancel();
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
    /// `Stopped` is terminal and is never overwritten by `Failed`.
    pub fn fail_start(&self, scope: &str, err: &str) -> String {
        self.emit_error(scope, err);
        let formatted = format!("{scope}: {err}");
        if let Ok(mut guard) = self.state.lock()
            && !matches!(*guard, Lifecycle::Stopped)
        {
            *guard = Lifecycle::Failed(formatted.clone());
        }
        formatted
    }

    /// Check whether `Startup` has completed.
    /// Returns `ERR_STILL_STARTING` while starting, or the stored `fail_start` error.
    pub fn ready(&self) -> Result<(), String> {
        let guard = self.lock_state()?;
        match &*guard {
            Lifecycle::Ready(_) => Ok(()),
            Lifecycle::Starting => Err(ERR_STILL_STARTING.to_owned()),
            Lifecycle::Failed(err) => Err(err.clone()),
            Lifecycle::Stopped => Err("app has stopped".to_owned()),
        }
    }

    /// Return the active locale if the app is ready, otherwise `None`.
    pub fn active_locale(&self) -> Option<String> {
        self.state.lock().ok().and_then(|guard| match &*guard {
            Lifecycle::Ready(core) => Some(core.active_locale.clone()),
            _ => None,
        })
    }

    /// L01: Initialize config, non-fatal logs folder, SQLite store, master key, and fleet key.
    pub fn startup(&self, opts: StartupOptions) -> Result<(), String> {
        {
            let guard = self.lock_state()?;
            if matches!(*guard, Lifecycle::Stopped) || self.cancel.is_cancelled() {
                return Err("app has stopped".to_owned());
            }
        }

        // D15: ensure <appDir>/logs non-fatally (Go never fails startup on logs).
        let logs_path = logs_dir(&opts.app_dir);
        let log_writer = match ensure_logs_dir(&opts.app_dir) {
            Ok(dir) => {
                let w = Arc::new(RotatingLogWriter::new(
                    dir.join("desktop.log"),
                    DEFAULT_LOG_CAP_BYTES,
                ));
                w.log_line("startup: initializing CashPilotClub Desktop");
                Some(w)
            }
            Err(err) => {
                eprintln!("CashPilotClub Desktop: could not create logs folder: {err}");
                None
            }
        };

        // Load config.json and check Desktop 1.x refusal + 6-var carry-over.
        let (mut cfg, existed) = match load_config(&opts.app_dir) {
            Ok(res) => res,
            Err(err) => {
                if let Some(ref w) = log_writer {
                    w.log_line(&format!("startup: config error: {err}"));
                }
                return Err(self.fail_start("config", &err));
            }
        };
        if let Some(reason) = detect_desktop_1x(&opts.app_dir, &cfg) {
            if let Some(ref w) = log_writer {
                w.log_line(&format!("startup: desktop 1.x refused: {reason}"));
            }
            return Err(self.fail_start("config", &reason));
        }
        let carried = carry_over_env_into_config(&mut cfg, &opts.env);
        if (!existed || !carried.is_empty())
            && let Err(err) = save_config(&opts.app_dir, &cfg)
        {
            if let Some(ref w) = log_writer {
                w.log_line(&format!("startup: config save error: {err}"));
            }
            return Err(self.fail_start("config", &err));
        }

        // Open SQLite store with accounts schema (B17c).
        let data_dir = opts.app_dir.join("data");
        let store = match Store::open_with_accounts(&data_dir) {
            Ok(st) => st,
            Err(err) => {
                if let Some(ref w) = log_writer {
                    w.log_line(&format!("startup: store error: {err}"));
                }
                return Err(self.fail_start("store", &err.to_string()));
            }
        };

        // Resolve master key using B17c's verified resolver (checks candidate keys against
        // stored ciphertext and enforces the no-mint rule).
        // Go reads MasterKey inside store.Open, so a master-key failure uses scope "store".
        let kc_adapter = KeychainBackendAdapter(self.engines.keychain.as_ref());
        let resolved_key = match resolve_master_key_verified(
            &kc_adapter,
            &opts.app_dir,
            Some(store.connection()),
            opts.allow_mint_master_key,
        ) {
            Ok(k) => k,
            Err(err) => {
                if let Some(ref w) = log_writer {
                    w.log_line(&format!("startup: master key error: {err}"));
                }
                let _ = store.close();
                return Err(self.fail_start("store", &err.to_string()));
            }
        };

        // Fleet API key is non-fatal (matches Go app.go:361-366).
        let fleet_key = match ensure_fleet_api_key(&kc_adapter, &opts.app_dir) {
            Ok(key) => key,
            Err(err) => {
                self.emit_error("fleet-api", &err);
                String::new()
            }
        };

        let (system_locale, active_locale) =
            resolve_active_locale(&cfg.language, &opts.os_locales, &[]);
        if let Some(ref w) = log_writer {
            w.log_line(&format!(
                "i18n: OS languages {:?}, matched {:?}, saved {:?}, using {}",
                opts.os_locales, system_locale, cfg.language, active_locale
            ));
            w.log_line("startup: ready");
        }

        let mut catalog_meta = opts.catalog_meta;
        if catalog_meta.is_empty() {
            catalog_meta = self.engines.catalog.entries();
        }
        let core = RunningCore {
            app_dir: opts.app_dir,
            logs_dir: logs_path,
            log_writer: log_writer.clone(),
            config: cfg,
            master_key: Arc::new(resolved_key.key),
            fleet_key,
            os_locales: opts.os_locales,
            active_locale,
            hostname: opts.hostname,
            catalog_meta,
            translations: opts.translations,
            unlinked_devices: BTreeMap::new(),
            reminders: Vec::new(),
        };

        // Publish store and Ready state atomically under a single state -> store lock transition,
        // only if still Starting and not cancelled. Otherwise close the store cleanly.
        let mut state_guard = self.lock_state()?;
        if !matches!(*state_guard, Lifecycle::Starting) || self.cancel.is_cancelled() {
            drop(state_guard);
            if let Some(ref w) = log_writer {
                let _ = w.close();
            }
            let _ = store.close();
            return Err("app has stopped".to_owned());
        }
        let mut store_guard = self.lock_store()?;
        *store_guard = Some(store);
        *state_guard = Lifecycle::Ready(Box::new(core));
        Ok(())
    }

    /// L02: Compute the `DomReady` window fit, primary-screen placement, and localized tray labels.
    pub fn dom_ready(&self, work_area: Option<(i32, i32)>) -> DomReadyPlan {
        let (work_w, work_h) = work_area.unwrap_or((0, 0));
        let (fit, resize_needed) = fit_window(work_w, work_h);
        let active_locale = self
            .active_locale()
            .unwrap_or_else(|| cashpilot_i18n::SOURCE.to_owned());
        let (show_label, quit_label) = tray_labels_for(&active_locale);
        DomReadyPlan {
            fit,
            resize_needed,
            show: true,
            position_primary: true,
            tray_show_label: show_label,
            tray_quit_label: quit_label,
        }
    }

    /// Register a background job stop/drain hook to be executed during `shutdown()` (L03).
    pub fn register_shutdown_hook(&self, hook: impl FnOnce() + Send + 'static) {
        if let Ok(mut guard) = self.shutdown_hooks.lock() {
            guard.push(Box::new(hook));
        }
    }

    /// L03: Cancel in-flight work, mark `Stopped` (terminal), drain registered hooks,
    /// flush logs, and close the store. Idempotent across repeated calls.
    pub fn shutdown(&self) -> Result<(), String> {
        self.cancel.cancel();

        // Transition to terminal Stopped under the state lock, drop it, then take the
        // store. Concurrent startup() checks Lifecycle::Stopped under the state lock
        // before publishing, and releasing the state lock first prevents AB-BA deadlocks
        // with with_store* callbacks that read lifecycle state (active_locale, ready).
        let prev = {
            let mut state_guard = self.lock_state()?;
            std::mem::replace(&mut *state_guard, Lifecycle::Stopped)
        };
        let taken_store = {
            let mut store_guard = self.lock_store()?;
            store_guard.take()
        };

        let hooks: Vec<ShutdownHook> = {
            let mut guard = self
                .shutdown_hooks
                .lock()
                .map_err(|_| "desktop app shutdown_hooks lock poisoned".to_owned())?;
            std::mem::take(&mut *guard)
        };
        for hook in hooks {
            hook();
        }

        if let Lifecycle::Ready(core) = prev
            && let Some(ref w) = core.log_writer
        {
            w.log_line("shutdown: closing desktop store");
            let _ = w.close();
        }
        if let Some(store) = taken_store {
            store
                .close()
                .map_err(|e| format!("failed to close desktop store: {e}"))?;
        }
        Ok(())
    }

    /// D15: Return `<appDir>/logs`.
    pub fn logs_dir(&self) -> Result<PathBuf, String> {
        let guard = self.lock_state()?;
        let core = require_ready(&guard)?;
        Ok(core.logs_dir.clone())
    }

    /// D15: Return the rotating log writer for `logs/desktop.log`, if writable.
    pub fn log_writer(&self) -> Result<Option<Arc<RotatingLogWriter>>, String> {
        let guard = self.lock_state()?;
        let core = require_ready(&guard)?;
        Ok(core.log_writer.clone())
    }

    /// L08: Return the active, saved, and system language state with full translations.
    pub fn get_language_state(&self, webview: &[String]) -> Result<LanguageState, String> {
        let mut guard = self.lock_state()?;
        let core = require_ready_mut(&mut guard)?;
        let (system, active) =
            resolve_active_locale(&core.config.language, &core.os_locales, webview);
        core.active_locale = active.clone();
        let override_msgs = core.translations.get(&active).cloned();
        Ok(build_language_state(
            &core.config.language,
            &system,
            &active,
            override_msgs,
        ))
    }

    /// L09: Validate, persist, and immediately apply a language preference.
    pub fn set_language(&self, code: &str, webview: &[String]) -> Result<LanguageState, String> {
        let (app_dir, active_locale) = {
            let guard = self.lock_state()?;
            let core = require_ready(&guard)?;
            (core.app_dir.clone(), core.active_locale.clone())
        };
        validate_language_code(&active_locale, code)?;
        let updated = with_config_lock(&app_dir, || {
            let (mut cfg, _) = load_config(&app_dir)?;
            cfg.language = code.to_owned();
            write_config_atomic(&app_dir, &cfg)?;
            Ok(cfg)
        })?;
        let mut guard = self.lock_state()?;
        let core = require_ready_mut(&mut guard)?;
        core.config = updated;
        let (system, active) =
            resolve_active_locale(&core.config.language, &core.os_locales, webview);
        core.active_locale = active.clone();
        let override_msgs = core.translations.get(&active).cloned();
        Ok(build_language_state(
            &core.config.language,
            &system,
            &active,
            override_msgs,
        ))
    }

    /// L10: Return the current Settings state (localized Go labels, dead settings dropped,
    /// `upstreamKey` + 6 §3.7 rows + `ipChecks.lists`, and K06 collector checks).
    pub fn get_settings_state(&self) -> Result<SettingsState, String> {
        let (app_dir, cfg, fleet_key, locale, catalog_meta, master_key) = {
            let guard = self.lock_state()?;
            let core = require_ready(&guard)?;
            (
                core.app_dir.clone(),
                core.config.clone(),
                core.fleet_key.clone(),
                core.active_locale.clone(),
                core.catalog_meta.clone(),
                Arc::clone(&core.master_key),
            )
        };

        let kc_adapter = KeychainBackendAdapter(self.engines.keychain.as_ref());
        let upstream_key = read_pairing(&app_dir, &kc_adapter)
            .ok()
            .flatten()
            .and_then(|(_, cred)| cred)
            .map(|c| c.enrolment)
            .unwrap_or_default();

        let listen = self
            .engines
            .upstream
            .fleet_listen_addr()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| join_host_port(&cfg.fleet_bind_address, cfg.fleet_port));
        let fleet_ui_url = fleet_url_for(&listen, first_lan_address);
        let environment = build_env_settings(
            &locale,
            &cfg,
            &app_dir,
            &fleet_key,
            &fleet_ui_url,
            &upstream_key,
        );

        let mut collectors = Vec::new();
        let mut cred_errors = Vec::new();
        {
            let store_guard = self.lock_store()?;
            let store = store_guard
                .as_ref()
                .ok_or_else(|| "desktop store is closed".to_owned())?;
            for entry in &catalog_meta {
                if entry.collector_type.is_empty() && !entry.manual_only {
                    continue;
                }
                let configured = match credentials::get_credentials(store, &master_key, &entry.slug)
                {
                    Ok(creds) => creds_configured(&creds, &entry.required_credential_keys),
                    Err(err) => {
                        cred_errors.push(err.to_string());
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
        }
        // Emit credential errors AFTER dropping the store lock (P1 #7).
        for err in cred_errors {
            self.emit_error("credentials", &err);
        }

        let ip_checks = IpChecksView {
            mode: effective_ip_checks_mode(&cfg.ip_checks).to_owned(),
            lists: inspect_ip_quality_lists(&app_dir.join("data")),
            networks: None,
        };

        Ok(SettingsState {
            environment,
            collectors,
            config: cfg,
            ip_checks,
        })
    }

    /// L11: Validate, persist, and apply settings changes (including `upstreamUrl` /
    /// `upstreamKey` pairing, `ipquality.CleanMode`, `miners.ParseTargetList`, and
    /// Go's `go.app.settings.error.*` messages).
    pub async fn save_settings(
        &self,
        values: &BTreeMap<String, String>,
    ) -> Result<SettingsState, String> {
        let (locale, app_dir, snapshot_cfg) = {
            let guard = self.lock_state()?;
            let core = require_ready(&guard)?;
            (
                core.active_locale.clone(),
                core.app_dir.clone(),
                core.config.clone(),
            )
        };

        // Pre-validate non-pairing settings before touching pairing or disk.
        let mut preview_cfg = snapshot_cfg.clone();
        let _ = apply_settings(&locale, &mut preview_cfg, values)?;

        let has_addr = values.contains_key("upstreamUrl");
        let has_key = values.contains_key("upstreamKey");
        let kc_adapter = KeychainBackendAdapter(self.engines.keychain.as_ref());

        // Evaluate Go's saveSettingsPairing branches in order before acquiring config lock.
        let pairing_plan = if has_addr || has_key {
            let addr = values
                .get("upstreamUrl")
                .map(|s| s.trim().trim_end_matches('/').to_owned())
                .unwrap_or_default();
            let key = values
                .get("upstreamKey")
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
            let (disk_cfg, _) = load_config(&app_dir)?;
            plan_settings_pairing(
                &locale,
                &app_dir,
                &kc_adapter,
                &disk_cfg,
                &addr,
                has_addr,
                &key,
                has_key,
            )?
        } else {
            PairingPlan::NoOp
        };

        // Step 1 (no locks held): if address + key were supplied, delegate to PairingEnroller.
        // Never publish an unconfirmed follower join or clobber a live worker identity.
        if let PairingPlan::Enrol { req, current } = pairing_plan {
            let cancel = self.cancellation_token();
            let res = self
                .engines
                .pairing
                .enrol(&req, current.as_ref(), None, cancel)
                .await
                .map_err(|e| e.to_string())?;
            if !res.ok {
                return Err(if res.message.is_empty() {
                    "pairing enrolment rejected".to_owned()
                } else {
                    res.message
                });
            }
            // Enroller owns pairing publication; reload config and apply any non-pairing settings.
            let (updated, outcome) = with_config_lock(&app_dir, || {
                let (mut disk_cfg, _) = load_config(&app_dir)?;
                let outcome = apply_settings(&locale, &mut disk_cfg, values)?;
                write_config_atomic(&app_dir, &disk_cfg)?;
                Ok((disk_cfg, outcome))
            })?;
            let collect_interval = updated.collect_interval_minutes;
            {
                let mut guard = self.lock_state()?;
                let core = require_ready_mut(&mut guard)?;
                core.config = updated;
            }
            self.run_post_save_effects(&locale, &app_dir, &outcome, collect_interval, None)
                .await;
            return self.get_settings_state();
        }

        // Step 2: atomically reload config, verify pairing revision, write pairing.json
        // (via temp+rename) and config.json under config.json.lock, rolling back pairing.json
        // on failure.
        let firewall_needed = self.engines.firewall.rule_needed();
        let (updated, outcome, new_pairing_rev) = with_config_lock(&app_dir, || {
            save_settings_locked_with(
                &app_dir,
                &locale,
                &kc_adapter,
                firewall_needed,
                values,
                &pairing_plan,
                write_file_atomic,
            )
        })?;

        let collect_interval = updated.collect_interval_minutes;
        {
            let mut guard = self.lock_state()?;
            let core = require_ready_mut(&mut guard)?;
            core.config = updated;
        }

        self.run_post_save_effects(
            &locale,
            &app_dir,
            &outcome,
            collect_interval,
            new_pairing_rev.as_deref(),
        )
        .await;
        self.get_settings_state()
    }

    async fn run_post_save_effects(
        &self,
        locale: &str,
        app_dir: &Path,
        outcome: &crate::settings::SaveSettingsOutcome,
        collect_interval_minutes: i32,
        new_pairing_rev: Option<&str>,
    ) {
        if outcome.pairing_left && self.engines.firewall.rule_needed() {
            let cancel = self.cancellation_token();
            let guard = new_pairing_rev.map(|rev| FirewallRuleGuard {
                pairing_path: app_dir.join(PAIRING_FILE),
                pairing_revision: rev.to_owned(),
            });
            if let Err(err) = self
                .engines
                .firewall
                .remove_rule("CashPilot.Desktop.ServerCommands", guard.as_ref(), cancel)
                .await
            {
                self.emit_notice("server-commands", &err.to_string());
            }
        }

        if outcome.fleet_restart_needed {
            self.emit_notice(
                "fleet-api",
                &i18n::t(locale, "go.app.notice.fleetRestart", &[]),
            );
        }
        if outcome.isolation_changed {
            let cancel = self.cancellation_token();
            if let Err(err) = self.engines.lan_fence.reconcile(cancel).await {
                self.emit_notice("isolation", &err.to_string());
            }
        }

        if let Err(err) = self
            .engines
            .scheduler
            .on_settings_saved(outcome, collect_interval_minutes, self.cancellation_token())
            .await
        {
            self.emit_notice("scheduler", &err);
        }
        if let Err(err) = self
            .engines
            .upstream
            .on_settings_saved(outcome, self.cancellation_token())
            .await
        {
            self.emit_notice("upstream", &err);
        }

        let hooks: Vec<PostSaveHook> = self
            .post_save_hooks
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        for hook in hooks {
            hook(outcome);
        }
    }

    /// L12: Mark first-run onboarding complete, infer `mode` if unset (`lead` or `follower`),
    /// and persist `config.json` atomically under the config lock.
    pub fn complete_onboarding(&self) -> Result<(), String> {
        let app_dir = {
            let guard = self.lock_state()?;
            require_ready(&guard)?.app_dir.clone()
        };
        let updated = with_config_lock(&app_dir, || {
            let (mut cfg, _) = load_config(&app_dir)?;
            cfg.first_run_complete = true;
            if cfg.mode.trim().is_empty() {
                cfg.mode = if cfg.upstream_url.trim().is_empty() {
                    "lead".to_owned()
                } else {
                    "follower".to_owned()
                };
            }
            write_config_atomic(&app_dir, &cfg)?;
            Ok(cfg)
        })?;
        let mut guard = self.lock_state()?;
        let core = require_ready_mut(&mut guard)?;
        core.config = updated;
        Ok(())
    }

    /// K06: Decrypt any encrypted Desktop column with the active master key (for Wave 1 crates).
    pub fn decrypt_column(
        &self,
        column: EncryptedColumn,
        encoded: &str,
    ) -> Result<Vec<u8>, CredentialError> {
        let key = self.master_key().map_err(CredentialError::Sqlite)?;
        credentials::decrypt_field(&key, column, encoded)
    }

    /// K06: Read and decrypt stored credentials for `slug`.
    pub fn get_credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, CredentialError> {
        let key = self.master_key().map_err(CredentialError::Sqlite)?;
        let store_guard = self.lock_store().map_err(CredentialError::Sqlite)?;
        let store = store_guard
            .as_ref()
            .ok_or_else(|| CredentialError::Sqlite("desktop store is closed".to_owned()))?;
        credentials::get_credentials(store, &key, slug)
    }

    /// K06: Encrypt and persist credentials for `slug`.
    pub fn save_credentials(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<(), CredentialError> {
        self.save_credentials_keeping(slug, values, "")
    }

    /// K06: Encrypt and persist credentials for `slug`, preserving `keep_key` atomically.
    pub fn save_credentials_keeping(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
        keep_key: &str,
    ) -> Result<(), CredentialError> {
        let key = self.master_key().map_err(CredentialError::Sqlite)?;
        let mut store_guard = self.lock_store().map_err(CredentialError::Sqlite)?;
        let store = store_guard
            .as_mut()
            .ok_or_else(|| CredentialError::Sqlite("desktop store is closed".to_owned()))?;
        credentials::save_credentials_keeping(store, &key, slug, values, keep_key)
    }

    /// K06: Delete stored credentials for `slug` using the active master key so no-op
    /// deletes do not advance `earnings_currency_cutoffs`.
    pub fn delete_credentials(&self, slug: &str) -> Result<(), CredentialError> {
        let key = self.master_key().map_err(CredentialError::Sqlite)?;
        let mut store_guard = self.lock_store().map_err(CredentialError::Sqlite)?;
        let store = store_guard
            .as_mut()
            .ok_or_else(|| CredentialError::Sqlite("desktop store is closed".to_owned()))?;
        credentials::delete_credentials_with_key(store, &key, slug)
    }

    /// Set unlinked device IDs reported by collectors (for E14 notification bell).
    pub fn set_unlinked_devices(
        &self,
        unlinked: BTreeMap<String, Vec<String>>,
    ) -> Result<(), String> {
        let mut guard = self.lock_state()?;
        let core = require_ready_mut(&mut guard)?;
        core.unlinked_devices = unlinked;
        Ok(())
    }

    /// Set evaluated reminder items (for E01 / E14 notification bell).
    pub fn set_reminders(&self, reminders: Vec<ReminderItem>) -> Result<(), String> {
        let mut guard = self.lock_state()?;
        let core = require_ready_mut(&mut guard)?;
        core.reminders = reminders;
        Ok(())
    }

    /// E14: Compute the notification bell entries asynchronously without holding
    /// the lifecycle or store mutexes across engine I/O.
    pub async fn notifications(&self) -> Result<Vec<Notification>, String> {
        self.ready()?;
        let runtime_status = self.engines.runtime.status(self.cancellation_token()).await;

        let (locale, joined, catalog_meta, unlinked_devices, reminders, master_key) = {
            let guard = self.lock_state()?;
            let core = require_ready(&guard)?;
            let joined = core.config.mode == "follower";
            let reminders = if joined {
                Vec::new()
            } else {
                core.reminders.clone()
            };
            (
                core.active_locale.clone(),
                joined,
                core.catalog_meta.clone(),
                core.unlinked_devices.clone(),
                reminders,
                Arc::clone(&core.master_key),
            )
        };

        let (deployments, earnings, pending_links, running_device_ids) = {
            let store_guard = self.lock_store()?;
            let store = store_guard
                .as_ref()
                .ok_or_else(|| "desktop store is closed".to_owned())?;
            let deployments = query_deployments(store)?;
            let earnings = query_latest_earnings(store)?;
            let pending_links = query_pending_device_links(store)?;
            let running =
                resolve_running_device_ids(store, &master_key, &deployments, &catalog_meta);
            (deployments, earnings, pending_links, running)
        };

        let outdated = outdated_services(&deployments, &catalog_meta);
        Ok(build_notifications(&NotificationInputs {
            locale: &locale,
            runtime: &runtime_status,
            joined,
            deployments: &deployments,
            outdated_slugs: &outdated,
            catalog_meta: &catalog_meta,
            earnings: &earnings,
            unlinked_devices: &unlinked_devices,
            running_device_ids: &running_device_ids,
            pending_device_links: &pending_links,
            reminders: &reminders,
        }))
    }

    /// E01: Assemble the full `AppState` snapshot asynchronously matching Go `GetAppState`.
    pub async fn get_app_state(&self) -> Result<AppState, String> {
        self.ready()?;
        let runtime_status = self.engines.runtime.status(self.cancellation_token()).await;
        let isolation = Some(
            self.engines
                .lan_fence
                .status(self.cancellation_token())
                .await,
        );

        let (locale, cfg, hostname, catalog_meta, unlinked_devices, reminders, master_key) = {
            let guard = self.lock_state()?;
            let core = require_ready(&guard)?;
            (
                core.active_locale.clone(),
                core.config.clone(),
                core.hostname.clone(),
                core.catalog_meta.clone(),
                core.unlinked_devices.clone(),
                core.reminders.clone(),
                Arc::clone(&core.master_key),
            )
        };

        let (deployments, earnings, service_details, pending_links, running_device_ids) = {
            let store_guard = self.lock_store()?;
            let store = store_guard
                .as_ref()
                .ok_or_else(|| "desktop store is closed".to_owned())?;
            let deployments = query_deployments(store)?;
            let earnings = query_latest_earnings(store)?;
            let service_details = query_service_details(store)?;
            let pending_links = query_pending_device_links(store)?;
            let running =
                resolve_running_device_ids(store, &master_key, &deployments, &catalog_meta);
            (
                deployments,
                earnings,
                service_details,
                pending_links,
                running,
            )
        };

        let outdated = outdated_services(&deployments, &catalog_meta);
        let joined = cfg.mode == "follower";
        let active_reminders = if joined { Vec::new() } else { reminders };

        let notifications = build_notifications(&NotificationInputs {
            locale: &locale,
            runtime: &runtime_status,
            joined,
            deployments: &deployments,
            outdated_slugs: &outdated,
            catalog_meta: &catalog_meta,
            earnings: &earnings,
            unlinked_devices: &unlinked_devices,
            running_device_ids: &running_device_ids,
            pending_device_links: &pending_links,
            reminders: &active_reminders,
        });

        let mut retrying_devices = BTreeMap::new();
        for link in &pending_links {
            if !link.gave_up
                && running_device_ids
                    .get(&link.slug)
                    .is_some_and(|id| id == &link.device_id)
            {
                retrying_devices.insert(link.slug.clone(), link.device_id.clone());
            }
        }

        let reminders_view = RemindersView {
            joined,
            server_url: if joined {
                cfg.upstream_url.trim_end_matches('/').to_owned()
            } else {
                String::new()
            },
            unknown: false,
            items: active_reminders,
            muted: Vec::new(),
        };

        let summary = EarningsSummary {
            display_currency: cfg.display_currency.clone(),
            ..EarningsSummary::default()
        };

        let route = RouteState {
            proxied_only: cfg.proxied_only.unwrap_or(false),
            ..RouteState::default()
        };

        Ok(AppState {
            config: cfg,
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
            hostname,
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
    ///
    /// Callbacks receive the borrowed `&Store` directly and must not re-enter `DesktopApp`
    /// store methods on the same thread (re-entrancy returns an error instead of deadlocking).
    pub fn with_store<T>(&self, f: impl FnOnce(&Store) -> T) -> Result<T, String> {
        self.ready()?;
        let store_guard = self.lock_store()?;
        let store = store_guard
            .as_ref()
            .ok_or_else(|| "desktop store is closed".to_owned())?;
        Ok(f(store))
    }

    /// Execute a mutable closure against the live SQLite store (for Wave 1 crates and tests).
    ///
    /// Callbacks receive `&mut Store` directly and must not re-enter `DesktopApp` store methods.
    pub fn with_store_mut<T>(&self, f: impl FnOnce(&mut Store) -> T) -> Result<T, String> {
        self.ready()?;
        let mut store_guard = self.lock_store()?;
        let store = store_guard
            .as_mut()
            .ok_or_else(|| "desktop store is closed".to_owned())?;
        Ok(f(store))
    }

    /// Execute a read-only closure with both the SQLite store and the master key
    /// (for Wave 1 crates reading `proxies.value`, `fleet_devices.api_key_enc`, etc.).
    ///
    /// Callbacks receive `(&Store, &MasterKey)` directly and must not re-enter `DesktopApp`
    /// store methods.
    pub fn with_store_and_key<T>(
        &self,
        f: impl FnOnce(&Store, &MasterKey) -> T,
    ) -> Result<T, String> {
        let key = self.master_key()?;
        let store_guard = self.lock_store()?;
        let store = store_guard
            .as_ref()
            .ok_or_else(|| "desktop store is closed".to_owned())?;
        Ok(f(store, &key))
    }

    /// Execute a mutable closure with both the SQLite store and the master key.
    ///
    /// Callbacks receive `(&mut Store, &MasterKey)` directly and must not re-enter `DesktopApp`
    /// store methods.
    pub fn with_store_and_key_mut<T>(
        &self,
        f: impl FnOnce(&mut Store, &MasterKey) -> T,
    ) -> Result<T, String> {
        let key = self.master_key()?;
        let mut store_guard = self.lock_store()?;
        let store = store_guard
            .as_mut()
            .ok_or_else(|| "desktop store is closed".to_owned())?;
        Ok(f(store, &key))
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, Lifecycle>, String> {
        self.state
            .lock()
            .map_err(|_| "desktop app lifecycle lock poisoned".to_owned())
    }

    fn lock_store(&self) -> Result<StoreGuard<'_>, String> {
        let app_id = self as *const Self as usize;
        let already_held = HELD_STORE_APPS.with(|held| held.borrow().contains(&app_id));
        if already_held {
            return Err(
                "re-entrant DesktopApp store access is not permitted; use the borrowed &Store directly"
                    .to_owned(),
            );
        }
        let guard = self
            .store
            .lock()
            .map_err(|_| "desktop app store lock poisoned".to_owned())?;
        HELD_STORE_APPS.with(|held| held.borrow_mut().push(app_id));
        Ok(StoreGuard { app_id, guard })
    }

    fn master_key(&self) -> Result<Arc<MasterKey>, String> {
        let guard = self.lock_state()?;
        let core = require_ready(&guard)?;
        Ok(Arc::clone(&core.master_key))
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

fn with_config_lock<T>(app_dir: &Path, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::fs::create_dir_all(app_dir).map_err(|e| format!("failed to create app dir: {e}"))?;
    let lock_path = app_dir.join(CONFIG_LOCK_FILE);
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("failed to open config.json.lock: {e}"))?;
    lock_file
        .lock()
        .map_err(|e| format!("failed to lock config.json.lock: {e}"))?;
    let res = f();
    let _ = lock_file.unlock();
    res
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("path has no parent directory: {}", path.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| format!("failed to create directory: {e}"))?;
    let mut suffix = [0u8; 6];
    let _ = getrandom::fill(&mut suffix);
    let hex: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let tmp_path = parent.join(format!(".{file_name}.{hex}.tmp"));

    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> Result<(), String> {
        use std::io::Write;
        let mut f = opts
            .open(&tmp_path)
            .map_err(|e| format!("failed to create temp file {}: {e}", tmp_path.display()))?;
        f.write_all(bytes)
            .map_err(|e| format!("failed to write temp file {}: {e}", tmp_path.display()))?;
        f.sync_all()
            .map_err(|e| format!("failed to sync temp file {}: {e}", tmp_path.display()))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to rename {} into place: {err}",
            path.display()
        ));
    }
    Ok(())
}

fn write_config_atomic(app_dir: &Path, cfg: &DesktopConfig) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(cfg)
        .map_err(|e| format!("failed to serialize config.json: {e}"))?;
    write_file_atomic(&app_dir.join(CONFIG_FILE), &bytes)
        .map_err(|e| format!("failed to write config.json: {e}"))
}

enum PairingPlan {
    NoOp,
    Enrol {
        req: JoinRequest,
        current: Option<Pairing>,
    },
    Publish {
        expected_revision: String,
        server_url: String,
        key: String,
        left: bool,
    },
}

fn read_legacy_enrolment_key(app_dir: &Path) -> String {
    std::fs::read_to_string(app_dir.join(".upstream_enrolment_key"))
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

/// Evaluate Go `saveSettingsPairing` (`mode.go:313-363`) branches in exact order.
#[allow(clippy::too_many_arguments)]
fn plan_settings_pairing(
    locale: &str,
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    cfg: &DesktopConfig,
    address: &str,
    has_address: bool,
    key: &str,
    has_key: bool,
) -> Result<PairingPlan, String> {
    let pairing_path = app_dir.join(PAIRING_FILE);
    let current_pairing: Option<Pairing> = match std::fs::read_to_string(&pairing_path) {
        Ok(raw) => {
            let p: Pairing =
                serde_json::from_str(&raw).map_err(|e| format!("invalid pairing.json: {e}"))?;
            if p.revision.is_empty() {
                return Err("pairing.json has an empty revision".to_owned());
            }
            Some(p)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("failed to read pairing.json: {e}")),
    };

    let mut key_err: Option<String> = None;
    let mut superseded = false;
    let mut stored_cred: Option<PairingCredential> = None;

    if let Some(ref p) = current_pairing {
        if cfg.pairing_revision != p.revision {
            superseded = true;
            key_err = Some("pairing superseded by config.json".to_owned());
        } else {
            match read_pairing(app_dir, backend) {
                Ok(Some((_, cred))) => {
                    stored_cred = cred;
                }
                Ok(None) => {}
                Err(err) => {
                    key_err = Some(err);
                }
            }
        }
    }

    if let Some(ref err) = key_err
        && current_pairing.is_none()
    {
        return Err(err.clone());
    }

    let before = match current_pairing.as_ref() {
        Some(p) if !p.revision.is_empty() && !superseded => p.server_url.clone(),
        _ => cfg.upstream_url.clone(),
    };

    let effective_addr = if has_address {
        address.to_owned()
    } else {
        before.clone()
    };

    if effective_addr != before && !effective_addr.is_empty() {
        validate_server_url(&effective_addr).map_err(|err| {
            format!(
                "{}: {err}",
                i18n::t(locale, "go.app.mode.pairingAddress", &[])
            )
        })?;
    }

    if effective_addr == before && !has_key {
        return Ok(PairingPlan::NoOp);
    }

    if let Some(ref err) = key_err
        && !has_key
        && !effective_addr.is_empty()
        && before.is_empty()
    {
        return Err(err.clone());
    }

    let prev_enrolment = if current_pairing.is_none() {
        read_legacy_enrolment_key(app_dir)
    } else {
        stored_cred
            .as_ref()
            .map(|c| c.enrolment.clone())
            .unwrap_or_default()
    };

    let effective_key = if !has_key && before.is_empty() {
        prev_enrolment.clone()
    } else {
        key.to_owned()
    };

    let current_suspended = current_pairing.as_ref().is_some_and(|p| p.suspended);
    let stored_worker = stored_cred
        .as_ref()
        .map(|c| c.worker.as_str())
        .unwrap_or("");

    // Identical live pairing with a worker: return early without re-enrolling or minting a revision.
    if effective_addr == before
        && effective_key == prev_enrolment
        && !current_suspended
        && !stored_worker.is_empty()
    {
        return Ok(PairingPlan::NoOp);
    }

    // With both an address and a key, delegate to PairingEnroller; never publish unconfirmed joins.
    if !effective_addr.is_empty() && !effective_key.is_empty() {
        return Ok(PairingPlan::Enrol {
            req: JoinRequest::new(effective_addr, effective_key),
            current: current_pairing,
        });
    }

    let left = effective_addr.is_empty()
        && (!before.is_empty()
            || current_pairing
                .as_ref()
                .is_some_and(|p| !p.server_url.is_empty()));

    let final_key = if left { String::new() } else { effective_key };

    let expected_revision = current_pairing
        .as_ref()
        .map(|p| p.revision.clone())
        .unwrap_or_default();

    Ok(PairingPlan::Publish {
        expected_revision,
        server_url: effective_addr,
        key: final_key,
        left,
    })
}

#[allow(clippy::too_many_arguments)]
fn save_settings_locked_with(
    app_dir: &Path,
    locale: &str,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    firewall_needed: bool,
    values: &BTreeMap<String, String>,
    pairing_plan: &PairingPlan,
    write_pairing: impl FnOnce(&Path, &[u8]) -> Result<(), String>,
) -> Result<
    (
        DesktopConfig,
        crate::settings::SaveSettingsOutcome,
        Option<String>,
    ),
    String,
> {
    let (disk_cfg, _) = load_config(app_dir)?;
    let mut next_cfg = disk_cfg.clone();
    let mut outcome = apply_settings(locale, &mut next_cfg, values)?;
    let mut published_rev: Option<String> = None;

    if let PairingPlan::Publish {
        expected_revision,
        server_url,
        key,
        left,
    } = pairing_plan
    {
        // P3-A: Publish pairing against a clone of the pre-apply disk config so a failed
        // pairing.json write leaves every non-pairing setting untouched on disk (mirrors
        // Go app.go:1556-1565, which writes non-pairing settings only after PublishPairing).
        let mut marker_cfg = disk_cfg;
        let rev = publish_pairing_locked_with(
            app_dir,
            backend,
            firewall_needed,
            &mut marker_cfg,
            expected_revision,
            server_url,
            key,
            *left,
            write_pairing,
        )?;
        next_cfg.upstream_url = marker_cfg.upstream_url;
        next_cfg.pairing_revision = marker_cfg.pairing_revision;
        next_cfg.mode = marker_cfg.mode;
        // Go applies this setting after publication, when Leave has switched back to lead.
        if next_cfg.mode == "follower" {
            next_cfg.fleet_server_enabled = false;
        } else if let Some(raw) = values.get("fleetServerEnabled") {
            next_cfg.fleet_server_enabled = raw.trim().eq_ignore_ascii_case("true");
        }
        write_config_atomic(app_dir, &next_cfg)?;
        outcome.pairing_left = *left;
        published_rev = Some(rev);
    } else {
        write_config_atomic(app_dir, &next_cfg)?;
    }

    Ok((next_cfg, outcome, published_rev))
}

#[allow(clippy::too_many_arguments)]
fn publish_pairing_locked_with(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    firewall_needed: bool,
    cfg: &mut DesktopConfig,
    expected_revision: &str,
    server_url: &str,
    key: &str,
    left: bool,
    write_pairing: impl FnOnce(&Path, &[u8]) -> Result<(), String>,
) -> Result<String, String> {
    let pairing_path = app_dir.join(PAIRING_FILE);
    let prev_bytes = match std::fs::read(&pairing_path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("failed to read pairing.json: {e}")),
    };
    let current_pairing: Option<Pairing> = match prev_bytes.as_deref() {
        Some(b) => {
            Some(serde_json::from_slice(b).map_err(|e| format!("invalid pairing.json: {e}"))?)
        }
        None => None,
    };
    let disk_rev = current_pairing
        .as_ref()
        .map(|p| p.revision.as_str())
        .unwrap_or("");
    if disk_rev != expected_revision {
        return Err(format!(
            "pairing changed concurrently (expected revision {:?}, found {:?})",
            expected_revision, disk_rev
        ));
    }

    let mut rev_bytes = [0u8; 8];
    getrandom::fill(&mut rev_bytes)
        .map_err(|e| format!("failed to generate pairing revision: {e}"))?;
    let next_rev: String = rev_bytes.iter().map(|b| format!("{b:02x}")).collect();
    // P3-2: Mirror Go `Alternate: !current.Alternate` (pairing.go:86), so the first
    // publication (where current is absent / alternate == false) uses the alternate slot.
    let alternate = !current_pairing.as_ref().is_some_and(|p| p.alternate);

    if !server_url.is_empty() || !key.is_empty() {
        let cred = PairingCredential {
            revision: next_rev.clone(),
            worker: String::new(),
            enrolment: key.to_owned(),
        };
        let cred_json = serde_json::to_string(&cred)
            .map_err(|e| format!("failed to serialize pairing credential: {e}"))?;
        let (account, fallback) = if alternate {
            (ACCOUNT_PAIRING_ALT, FALLBACK_PAIRING_ALT)
        } else {
            (ACCOUNT_PAIRING, FALLBACK_PAIRING)
        };
        write_secret(backend, app_dir, account, fallback, &Secret::new(cred_json))?;
    }

    let prev_remove_firewall = current_pairing
        .as_ref()
        .is_some_and(|p| p.remove_firewall || !p.firewall_program.is_empty());

    let pairing = Pairing {
        revision: next_rev.clone(),
        server_url: server_url.to_owned(),
        suspended: false,
        alternate,
        // P3-E: Drop `firewall_program` on every new revision (mirrors Go pairing.go:83-88);
        // `prev_remove_firewall` above already preserves the sticky removal signal.
        firewall_program: String::new(),
        remove_firewall: (left && firewall_needed) || prev_remove_firewall,
    };
    let pairing_bytes = serde_json::to_vec_pretty(&pairing)
        .map_err(|e| format!("failed to serialize pairing.json: {e}"))?;

    // P2-3: Write config.json marker FIRST (Go pairing.go:102-113), then pairing.json,
    // restoring the previous config fields if pairing.json fails to write.
    let prev_upstream_url = cfg.upstream_url.clone();
    let prev_pairing_revision = cfg.pairing_revision.clone();
    let prev_mode = cfg.mode.clone();
    let prev_fleet_server_enabled = cfg.fleet_server_enabled;

    cfg.upstream_url = server_url.to_owned();
    cfg.pairing_revision = next_rev.clone();
    if server_url.is_empty() {
        cfg.mode = "lead".to_owned();
    } else {
        cfg.mode = "follower".to_owned();
        cfg.fleet_server_enabled = false;
    }

    write_config_atomic(app_dir, cfg)?;

    if let Err(err) = write_pairing(&pairing_path, &pairing_bytes) {
        cfg.upstream_url = prev_upstream_url;
        cfg.pairing_revision = prev_pairing_revision;
        cfg.mode = prev_mode;
        cfg.fleet_server_enabled = prev_fleet_server_enabled;
        let _ = write_config_atomic(app_dir, cfg);
        return Err(format!("failed to write pairing.json: {err}"));
    }

    // P2-4: After a successful publish, delete the previous slot's credential, delete the
    // new slot too when empty (Leave), and retire legacy pre-revision credentials and files
    // (Go pairing.go:114-130).
    let clear_slot = |alt: bool| {
        let (account, fallback) = if alt {
            (ACCOUNT_PAIRING_ALT, FALLBACK_PAIRING_ALT)
        } else {
            (ACCOUNT_PAIRING, FALLBACK_PAIRING)
        };
        let _ = backend.delete(KEYRING_SERVICE, account);
        let _ = std::fs::remove_file(app_dir.join(fallback));
    };
    let prev_alt = current_pairing.as_ref().is_some_and(|p| p.alternate);
    clear_slot(prev_alt);
    if server_url.is_empty() && key.is_empty() {
        clear_slot(alternate);
    }
    for legacy_account in [ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER] {
        let _ = backend.delete(KEYRING_SERVICE, legacy_account);
    }
    for legacy_file in [
        ".upstream_worker_key",
        ".upstream_worker_key.generation",
        ".upstream_enrolment_key",
    ] {
        let _ = std::fs::remove_file(app_dir.join(legacy_file));
    }
    // B19e: Go's retireFirewallPrompt (pairing.go:88-95, 128-130, 348-366) locks
    // server-commands-firewall.json on first publication, writes `{}` before publishing,
    // sets removeFirewall on the new pairing, and deletes the file after publishing.
    // Leave the file untouched here until B19e implements the full retirement sequence.

    Ok(next_rev)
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

fn resolve_running_device_ids(
    store: &Store,
    key: &MasterKey,
    deployments: &[DeploymentRecord],
    meta: &[CatalogEntryMeta],
) -> BTreeMap<String, String> {
    let by_slug: BTreeMap<&str, &CatalogEntryMeta> =
        meta.iter().map(|m| (m.slug.as_str(), m)).collect();
    let mut out = BTreeMap::new();
    for dep in deployments {
        let Some(entry) = by_slug.get(dep.slug.as_str()) else {
            continue;
        };
        let Some(ref link) = entry.device_link else {
            continue;
        };
        if let Ok(creds) = credentials::get_credentials(store, key, &dep.slug)
            && let Some(id) = creds.get(&link.id_env)
        {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                out.insert(dep.slug.clone(), trimmed.to_owned());
            }
        }
    }
    out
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
        if image_outdated(&dep.image, want) {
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
            "SELECT e.platform, e.balance, e.currency, e.error, e.error_kind, e.fx_rate_usd, e.created_at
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
                platform: row.get(0)?,
                balance: row.get(1)?,
                currency: row.get(2)?,
                error: row.get(3)?,
                error_kind: row.get(4)?,
                fx_rate_usd: row.get(5)?,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::FakeKeychain;

    #[test]
    fn p2_03_publish_writes_config_marker_before_pairing_and_restores_on_crash() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = DesktopConfig {
            mode: "lead".to_owned(),
            upstream_url: String::new(),
            pairing_revision: "rev-old".to_owned(),
            fleet_server_enabled: true,
            ..DesktopConfig::default()
        };
        save_config(dir.path(), &cfg).unwrap();
        let initial_pairing = Pairing {
            revision: "rev-old".to_owned(),
            server_url: String::new(),
            suspended: false,
            alternate: false,
            firewall_program: String::new(),
            remove_firewall: false,
        };
        std::fs::write(
            dir.path().join(PAIRING_FILE),
            serde_json::to_vec_pretty(&initial_pairing).unwrap(),
        )
        .unwrap();

        let kc = FakeKeychain::default();
        let backend = KeychainBackendAdapter(&kc);
        let saw_config_marked_first = std::cell::Cell::new(false);

        let err = publish_pairing_locked_with(
            dir.path(),
            &backend,
            false,
            &mut cfg,
            "rev-old",
            "https://hub.example.test:8443",
            "",
            false,
            |_path, _bytes| {
                let (on_disk, _) = load_config(dir.path()).unwrap();
                if on_disk.pairing_revision != "rev-old"
                    && on_disk.mode == "follower"
                    && !on_disk.fleet_server_enabled
                {
                    saw_config_marked_first.set(true);
                }
                Err("simulated crash before pairing rename".to_owned())
            },
        )
        .unwrap_err();
        assert!(err.contains("simulated crash"));
        assert!(
            saw_config_marked_first.get(),
            "config.json marker must be written BEFORE pairing.json"
        );

        let (restored, _) = load_config(dir.path()).unwrap();
        assert_eq!(restored.pairing_revision, "rev-old");
        assert_eq!(restored.mode, "lead");
        assert_eq!(restored.upstream_url, "");
        assert!(restored.fleet_server_enabled);
        assert_eq!(cfg.pairing_revision, "rev-old");
    }

    #[test]
    fn p3_a_failed_pairing_write_leaves_other_settings_unchanged_on_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let orig = DesktopConfig {
            mode: "lead".to_owned(),
            language: "en".to_owned(),
            collect_interval_minutes: 60,
            upstream_url: String::new(),
            pairing_revision: "rev-old".to_owned(),
            fleet_server_enabled: true,
            ..DesktopConfig::default()
        };
        save_config(dir.path(), &orig).unwrap();
        let initial_pairing = Pairing {
            revision: "rev-old".to_owned(),
            server_url: String::new(),
            suspended: false,
            alternate: false,
            firewall_program: String::new(),
            remove_firewall: false,
        };
        std::fs::write(
            dir.path().join(PAIRING_FILE),
            serde_json::to_vec_pretty(&initial_pairing).unwrap(),
        )
        .unwrap();

        let kc = FakeKeychain::default();
        let backend = KeychainBackendAdapter(&kc);
        let mut values = BTreeMap::new();
        values.insert("language".to_owned(), "es".to_owned());
        values.insert("collectIntervalMinutes".to_owned(), "15".to_owned());
        let plan = PairingPlan::Publish {
            expected_revision: "rev-old".to_owned(),
            server_url: "https://hub.example.test:8443".to_owned(),
            key: String::new(),
            left: false,
        };

        let err = save_settings_locked_with(
            dir.path(),
            "en",
            &backend,
            false,
            &values,
            &plan,
            |_path, _bytes| Err("injected pairing.json write failure".to_owned()),
        )
        .unwrap_err();
        assert!(err.contains("injected pairing.json write failure"));

        let (on_disk, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            on_disk.language, "en",
            "non-pairing setting `language` must stay unchanged on failed pairing.json write"
        );
        assert_eq!(
            on_disk.collect_interval_minutes, 60,
            "non-pairing setting `collect_interval_minutes` must stay unchanged on failed pairing.json write"
        );
        assert_eq!(on_disk.pairing_revision, "rev-old");
        assert_eq!(on_disk.mode, "lead");
        assert_eq!(on_disk.upstream_url, "");
        assert!(on_disk.fleet_server_enabled);
    }
}
